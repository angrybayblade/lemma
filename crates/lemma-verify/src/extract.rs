//! Facts for each repository, by its role, in the grammar's relations.
//!
//! Relations the grammar does not declare are skipped, so a grammar can use
//! a subset. A service's facts go to the base and head snapshots; other
//! repositories are read at one commit, so their facts are the same in both.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lemma_grammar::CompiledGrammar;
use lemma_http::{
    CodeFacts, CodeOptions, ListedFile, Operation, PathAliases, SourceFile, is_under_any,
};
use lemma_logic::Value;
use lemma_model::Language;
use lemma_syntax::ExtractorPool;

use crate::VerifyError;
use crate::clients::{
    ClientCode, ClientMethod, Clients, Imported, NamedOperation, Reach, starts_locally,
};
use crate::imports::{
    has_extension, imported_files, join, module_file, python_module, resolve_import,
};
use crate::manifest::{GeneratedDocument, Manifest, Repository, Role};
use crate::system::System;

/// A value for a fact, before interning.
#[derive(Clone, Copy)]
enum Arg<'a> {
    Text(&'a str),
    Number(i64),
    /// Text already interned.
    Symbol(Value),
}

/// Writes facts into the grammar's relations, interning text as it goes.
pub struct FactWriter<'g> {
    grammar: &'g mut CompiledGrammar,
    /// Facts written, by relation, for the summary.
    pub counts: BTreeMap<String, usize>,
    /// The grammar's input relation for each relation and snapshot asked
    /// about, `None` when it reads none: asked once per fact otherwise.
    inputs: BTreeMap<String, BTreeMap<String, Option<String>>>,
    /// The only relations facts are written for, when a run asks for some
    /// relations' rows and nothing else: the ones those depend on.
    needed: Option<BTreeSet<String>>,
    /// The names each operation requires in a request, by snapshot.
    required: crate::around::Required,
}

impl<'g> FactWriter<'g> {
    pub fn new(grammar: &'g mut CompiledGrammar) -> Self {
        Self {
            grammar,
            counts: BTreeMap::new(),
            inputs: BTreeMap::new(),
            needed: None,
            required: crate::around::Required::default(),
        }
    }

    /// A writer for a run that reads only `outputs`' rows: facts of
    /// relations those do not depend on are left unwritten, since they
    /// cannot change a row. A system's schemas are most of its facts, and
    /// who calls an operation rests on none of them.
    pub fn for_outputs(grammar: &'g mut CompiledGrammar, outputs: &[String]) -> Self {
        let outputs: BTreeSet<String> = outputs.iter().cloned().collect();
        let needed = grammar.program.needed_for(&outputs);
        Self {
            needed: Some(needed),
            ..Self::new(grammar)
        }
    }

    /// The grammar facts are written into.
    pub(crate) fn grammar(&self) -> &CompiledGrammar {
        self.grammar
    }

    /// Whether the grammar reads `relation` in `snapshot`, so facts for it
    /// there are worth reading.
    fn wants(&self, relation: &str, snapshot: &str) -> bool {
        self.grammar
            .input_relation(relation, snapshot)
            .is_some_and(|name| is_needed(self.needed.as_ref(), &name))
    }

    fn add(&mut self, relation: &str, snapshots: &[&str], args: &[Arg<'_>]) {
        let Self {
            grammar,
            counts,
            inputs,
            needed,
            required: _,
        } = self;
        for snapshot in snapshots {
            let Some(name) = input_relation(inputs, (grammar, needed.as_ref()), relation, snapshot)
            else {
                continue;
            };
            let row: Vec<Value> = args
                .iter()
                .map(|arg| match arg {
                    Arg::Text(text) => grammar.symbols.intern(text),
                    Arg::Number(number) => Value::Number(*number),
                    Arg::Symbol(value) => *value,
                })
                .collect();
            if grammar.facts.insert(name, row) {
                count(counts, relation);
            }
        }
    }
}

/// Whether facts of the program's relation `name` are written: all are
/// unless only some are `needed`.
fn is_needed(needed: Option<&BTreeSet<String>>, name: &str) -> bool {
    needed.is_none_or(|needed| needed.contains(name))
}

/// The grammar's input relation for `relation` in `snapshot`, if it reads
/// one whose facts are `needed`, remembered in `inputs` after the first
/// time it is asked.
fn input_relation<'i>(
    inputs: &'i mut BTreeMap<String, BTreeMap<String, Option<String>>>,
    (grammar, needed): (&CompiledGrammar, Option<&BTreeSet<String>>),
    relation: &str,
    snapshot: &str,
) -> Option<&'i str> {
    let is_known = inputs
        .get(relation)
        .is_some_and(|by_snapshot| by_snapshot.contains_key(snapshot));
    if !is_known {
        let name = grammar
            .input_relation(relation, snapshot)
            .filter(|name| is_needed(needed, name));
        inputs
            .entry(relation.to_owned())
            .or_default()
            .insert(snapshot.to_owned(), name);
    }
    inputs.get(relation)?.get(snapshot)?.as_deref()
}

/// Counts one more fact of `relation`.
fn count(counts: &mut BTreeMap<String, usize>, relation: &str) {
    if let Some(count) = counts.get_mut(relation) {
        *count += 1;
        return;
    }
    counts.insert(relation.to_owned(), 1);
}

/// Extracts every repository's facts.
pub fn extract_all(
    manifest: &Manifest,
    writer: &mut FactWriter<'_>,
    options: &crate::Options,
    listings: &Arc<lemma_http::Listings>,
    focus: &Focus<'_>,
) -> Result<Option<BTreeSet<String>>, VerifyError> {
    let warm = options.warm.as_deref();
    let memo = warm.map(crate::Warm::take).unwrap_or_default();
    let mut extractor = FactReader::new(options.facts_cache.clone(), options.also_keep.clone());
    extractor.read = memo.facts;
    extractor.readings = memo.readings;
    let specs = SpecCache {
        read: RefCell::new(memo.specs),
        parsed: RefCell::new(memo.parsed),
        listings: Arc::clone(listings),
        blobs: RefCell::new(memo.blobs),
        on_disk: RefCell::new(memo.on_disk),
        kept: options
            .facts_cache
            .as_ref()
            .map(crate::FactsCache::documents),
    };
    let extracted = extract_with(manifest, writer, &specs, &mut extractor, focus);
    if let Some(warm) = warm {
        warm.put(Memo {
            specs: specs.read.into_inner(),
            parsed: within_limit(specs.parsed.into_inner()),
            blobs: specs.blobs.into_inner(),
            on_disk: specs.on_disk.into_inner(),
            facts: std::mem::take(&mut extractor.read),
            readings: std::mem::take(&mut extractor.readings),
            facts_cache: options.facts_cache.clone(),
            also_keep: options.also_keep.clone(),
        });
    }
    extracted
}

/// [`extract_all`] with its caches, which a long-lived process carries from
/// one run to the next.
fn extract_with(
    manifest: &Manifest,
    writer: &mut FactWriter<'_>,
    specs: &SpecCache,
    extractor: &mut FactReader,
    focus: &Focus<'_>,
) -> Result<Option<BTreeSet<String>>, VerifyError> {
    check_files(manifest)?;
    let listings = &specs.listings;
    let started = std::time::Instant::now();
    listings.prefetch(&snapshot_listings(manifest));
    log::debug!("listed the repositories in {:.0?}", started.elapsed());
    let started = std::time::Instant::now();
    let system = read_system(manifest, specs)?;
    log::debug!("read the services' documents in {:.0?}", started.elapsed());
    let started = std::time::Instant::now();
    let clients = read_clients(manifest, &system, specs, extractor)?;
    log::debug!("read the generated clients in {:.0?}", started.elapsed());
    let started = std::time::Instant::now();
    // Services and clients first: in change-driven evaluation, their facts
    // say which operations findings can be about, and so which consumer
    // files to read.
    let (consumers, others): (Vec<_>, Vec<_>) = manifest
        .repositories
        .iter()
        .partition(|(_, repository)| repository.role == Role::Consumer);
    for (name, repository) in others {
        for snapshot in snapshots(manifest, repository, &system, &clients, specs) {
            match repository.role {
                Role::Service => service(name, repository, &snapshot, writer, extractor)?,
                _ => client(name, repository, &snapshot, writer)?,
            }
        }
    }
    log::debug!("read services and clients in {:.0?}", started.elapsed());
    let operations = match focus {
        Focus::Everything => None,
        Focus::Change(plan) => Some(crate::demand::operations(writer.grammar(), plan)?),
        Focus::Operations(operations, _) => Some((*operations).clone()),
    };
    let (reads_changed_files, import_depth) = match focus {
        Focus::Change(plan) => (plan.reads_changed_files, plan.import_depth),
        Focus::Operations(_, depth) => (false, *depth),
        Focus::Everything => (false, 0),
    };
    let selection = operations.as_ref().map(|operations| {
        let grammar = writer.grammar();
        Selection::of(
            operations,
            &clients,
            grammar,
            reads_changed_files,
            import_depth,
        )
    });
    let around = crate::around::Around::new(manifest, &writer.required);
    for (name, repository) in consumers {
        for mut snapshot in snapshots(manifest, repository, &system, &clients, specs) {
            snapshot.selection = selection.as_ref();
            consumer((name, repository), &snapshot, &around, writer, extractor)?;
        }
    }
    extractor.counts.log();
    Ok(operations)
}

/// Which consumer code to read.
pub(crate) enum Focus<'a> {
    /// All of it.
    Everything,
    /// What the change's findings can rest on, by the grammar's plan.
    Change(&'a crate::demand::Plan),
    /// The code that may call these operations (`METHOD /path`), and the
    /// files it imports to the depth given.
    Operations(&'a BTreeSet<String>, usize),
}

/// What change-driven evaluation reads of consumer code: the files that may
/// call an operation findings can be about (found by the terms their calls
/// are indexed by), the files those import, and, when a requirement holds
/// for edited code, the files the change edited.
pub(crate) struct Selection {
    terms: BTreeSet<String>,
    /// For each service, the terms of its operations no route declares,
    /// read in its own code only: that code registering them through a
    /// helper (`registerExecute(router, '/v1/execute')`) is where tracing
    /// finds their handlers.
    own_terms: BTreeMap<String, BTreeSet<String>>,
    reads_changed_files: bool,
    /// How many levels of imports the grammar's rules follow from a
    /// calling file: the files read beyond those selected.
    import_depth: usize,
}

impl Selection {
    /// The selection for `operations` (`METHOD /path`), reading the files a
    /// change edits too when `reads_changed_files`: their paths, the
    /// operation-table chains naming them, and the names client methods
    /// and generated functions give them.
    fn of(
        operations: &BTreeSet<String>,
        clients: &Clients,
        grammar: &CompiledGrammar,
        reads_changed_files: bool,
        import_depth: usize,
    ) -> Self {
        let own_terms = undeclared_operations(grammar)
            .into_iter()
            .map(|(service, operations)| (service, operation_terms(&operations, clients, grammar)))
            .collect();
        Self {
            terms: operation_terms(operations, clients, grammar),
            own_terms,
            reads_changed_files,
            import_depth,
        }
    }
}

/// The terms a call of one of `operations` (`METHOD /path`) is indexed by:
/// their paths, the operation-table chains naming them, and the names
/// client methods and generated functions give them.
fn operation_terms(
    operations: &BTreeSet<String>,
    clients: &Clients,
    grammar: &CompiledGrammar,
) -> BTreeSet<String> {
    let mut terms = BTreeSet::new();
    for operation in operations {
        let Some((method, path)) = operation.split_once(' ') else {
            continue;
        };
        terms.insert(crate::terms::path_term(path));
        terms.extend(clients.terms_calling(method, path));
    }
    let chains = table_chains(grammar, operations);
    terms.extend(chains.iter().map(|chain| crate::terms::chain_term(chain)));
    terms
}

/// What the system's services serve, from their specs at every commit they
/// are read at: the markers that make a string in code a path, and the path
/// prefixes each service owns.
fn read_system(manifest: &Manifest, specs: &SpecCache) -> Result<System, VerifyError> {
    let unknown = System::default();
    let no_clients = Clients::default();
    let mut paths: BTreeMap<String, crate::system::DocumentPaths> = BTreeMap::new();
    let mut declared = BTreeMap::new();
    let mut hosts = BTreeSet::new();
    let services = manifest
        .repositories
        .iter()
        .filter(|(_, repository)| repository.role == Role::Service);
    for (name, repository) in services {
        let service = repository.service.clone().unwrap_or_else(|| name.clone());
        let served = paths.entry(service.clone()).or_default();
        for snapshot in snapshots(manifest, repository, &unknown, &no_clients, specs) {
            for spec in &snapshot_documents(repository, &snapshot) {
                let operations = spec_operations(repository, &snapshot, spec)?;
                hosts.extend(
                    operations
                        .iter()
                        .flat_map(|operation| operation.served_at.clone()),
                );
                served
                    .entry(spec.clone())
                    .or_default()
                    .extend(operations.into_iter().map(|operation| operation.path));
            }
        }
        declared.insert(service, Vec::new());
    }
    Ok(System::new(&paths, &declared).served_at(hosts))
}

/// What the system's clients offer, from the code of each client that has
/// some: the methods that issue requests, and the packages the client is
/// published as. A changed client is read at the change's head.
fn read_clients(
    manifest: &Manifest,
    system: &System,
    specs: &SpecCache,
    extractor: &mut FactReader,
) -> Result<Clients, VerifyError> {
    let options = CodeOptions {
        path_markers: system.markers.clone(),
        own_hosts: system.hosts.clone(),
        ..CodeOptions::default()
    };
    let mut methods = Vec::new();
    let mut packages = BTreeSet::new();
    let mut code = Vec::new();
    let with_code = manifest.repositories.iter().filter(|(_, repository)| {
        repository.role == Role::Client && !repository.include.is_empty()
    });
    for (name, repository) in with_code {
        let commit = if is_changed(manifest, repository) {
            manifest.change.head.as_deref()
        } else {
            repository.commit.as_deref()
        };
        let files = specs.code_files(&repository.path, commit, &repository.include)?;
        let mut found = Vec::new();
        for (_, facts) in extractor.read(&repository.path, commit, &files, &options)? {
            let issuing = client_methods(name, &facts);
            found.extend(methods_calling(&issuing, &facts));
            found.extend(issuing);
        }
        let method_files: BTreeSet<String> =
            found.iter().map(|method| method.file.clone()).collect();
        packages.extend(package_names(repository, commit, &method_files, specs)?);
        let code_files: BTreeSet<String> = files.into_iter().map(|file| file.path).collect();
        let mut published = package_names(repository, commit, &code_files, specs)?;
        published.extend(go_packages(repository, commit, &code_files, specs)?);
        code.push(ClientCode {
            client: name.clone(),
            repository: repository.path.clone(),
            packages: published,
            files: code_files,
            functions: described_functions(manifest, repository, specs)?,
        });
        methods.extend(found);
    }
    Ok(Clients::new(methods, packages, generated_names(manifest, specs)?).with_code(code))
}

/// The functions a client's description names after operations (see
/// `call_names`), each with the requests it may make at any commit the
/// client is read at.
fn described_functions(
    manifest: &Manifest,
    repository: &Repository,
    specs: &SpecCache,
) -> Result<BTreeMap<String, BTreeSet<(String, String)>>, VerifyError> {
    let unknown = System::default();
    let no_clients = Clients::default();
    let templates = call_name_templates(repository);
    let mut functions: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for snapshot in snapshots(manifest, repository, &unknown, &no_clients, specs) {
        let mut operations = Vec::new();
        for document in &repository.generated_from {
            operations.extend(spec_operations(repository, &snapshot, document)?);
        }
        for operation in &operations {
            let Some(operation_id) = operation.operation_id.as_deref() else {
                continue;
            };
            let request = (operation.method.clone(), operation.path.clone());
            let named = templates
                .iter()
                .map(|template| call_name(template, operation_id));
            for function in named {
                functions
                    .entry(function)
                    .or_default()
                    .insert(request.clone());
            }
        }
    }
    Ok(functions)
}

/// How a client's description says its functions are named after
/// operations; the `operationId` itself where it says nothing.
fn call_name_templates(repository: &Repository) -> Vec<&str> {
    if repository.call_names.is_empty() {
        return vec![DEFAULT_CALL_NAME];
    }
    repository.call_names.iter().map(String::as_str).collect()
}

/// Adds a document's operations under each name a generated client may
/// give their functions.
fn add_generated_names(
    by_name: &mut BTreeMap<String, BTreeSet<NamedOperation>>,
    service: &str,
    document: &str,
    operations: &[Operation],
) {
    for operation in operations {
        let Some(operation_id) = operation.operation_id.as_deref() else {
            continue;
        };
        let named = NamedOperation {
            service: service.to_owned(),
            method: operation.method.clone(),
            path: operation.path.clone(),
            document: document.to_owned(),
        };
        for casing in GENERATED_CASINGS {
            by_name
                .entry(call_name(casing, operation_id))
                .or_default()
                .insert(named.clone());
        }
    }
}

/// The casings a client generator may give an operation's function.
const GENERATED_CASINGS: [&str; 4] = ["{operationId}", "{camel}", "{pascal}", "{snake}"];

/// Every service's operations by the names a generated client may give
/// their functions: each `operationId` as written and recased.
fn generated_names(
    manifest: &Manifest,
    specs: &SpecCache,
) -> Result<BTreeMap<String, BTreeSet<NamedOperation>>, VerifyError> {
    let unknown = System::default();
    let no_clients = Clients::default();
    let mut names = BTreeMap::new();
    let services = manifest
        .repositories
        .iter()
        .filter(|(_, repository)| repository.role == Role::Service);
    for (name, repository) in services {
        let service = repository.service.as_deref().unwrap_or(name);
        for snapshot in snapshots(manifest, repository, &unknown, &no_clients, specs) {
            for document in &snapshot_documents(repository, &snapshot) {
                let operations = spec_operations(repository, &snapshot, document)?;
                add_generated_names(&mut names, service, document, &operations);
            }
        }
    }
    Ok(names)
}

/// The requests a client's file issues from inside a function or method,
/// with their method known. A table describing operations (`{ method, path
/// }` objects, `Operation("get", "/v1/x")` rows of a constant) issues none.
fn client_methods(client: &str, facts: &CodeFacts) -> Vec<ClientMethod> {
    let mut names_by_function: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for mention in &facts.mentions {
        if let Some(function) = &mention.function {
            names_by_function
                .entry(function)
                .or_default()
                .insert(mention.name.clone());
        }
    }
    facts
        .path_references
        .iter()
        .filter(|reference| reference.method != "*")
        .filter_map(|reference| {
            let symbol = reference.location.function.clone()?;
            let names = names_by_function
                .get(symbol.as_str())
                .cloned()
                .unwrap_or_default();
            Some(ClientMethod {
                client: client.to_owned(),
                accessors: crate::clients::accessors(&symbol, &facts.held_classes),
                symbol,
                method: reference.method.clone(),
                path: reference.path.clone(),
                file: reference.location.file.clone(),
                line: reference.location.line,
                names,
                holder: None,
            })
        })
        .collect()
}

/// How many calls deep a method may be from the one issuing its request:
/// a generated client's method, the plain method it wraps, and the
/// function building the request.
const HOLDER_DEPTH: usize = 3;

/// The functions of a client's file that issue no request themselves and
/// call, by name, functions of the file that between them issue exactly
/// one: each is a method making that request, named as the function
/// `issuing` it (see `ClientMethod::holder`).
fn methods_calling(issuing: &[ClientMethod], facts: &CodeFacts) -> Vec<ClientMethod> {
    let mut called_by: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for called in &facts.called {
        if let Some(function) = &called.function {
            called_by
                .entry(function)
                .or_default()
                .insert(called.name.as_str());
        }
    }
    // Each function reaching a request, with the methods issuing it.
    let mut reaching: BTreeMap<String, Vec<&ClientMethod>> = BTreeMap::new();
    for method in issuing {
        reaching
            .entry(method.symbol.clone())
            .or_default()
            .push(method);
    }
    let mut found = Vec::new();
    for _ in 0..HOLDER_DEPTH {
        let mut next = Vec::new();
        for (function, names) in &called_by {
            if reaching.contains_key(*function) {
                continue;
            }
            let reached: Vec<&ClientMethod> = reaching
                .iter()
                .filter(|(symbol, _)| names.contains(simple_name(symbol)))
                .flat_map(|(_, methods)| methods.iter().copied())
                .collect();
            let requests: BTreeSet<(&str, &str)> = reached
                .iter()
                .map(|method| (method.method.as_str(), method.path.as_str()))
                .collect();
            let (1, Some(issuer)) = (requests.len(), reached.first()) else {
                continue;
            };
            next.push(((*function).to_owned(), *issuer));
        }
        if next.is_empty() {
            break;
        }
        for (function, issuer) in next {
            found.push(ClientMethod {
                accessors: crate::clients::accessors(&function, &facts.held_classes),
                symbol: function.clone(),
                names: BTreeSet::new(),
                holder: Some(
                    issuer
                        .holder
                        .clone()
                        .unwrap_or_else(|| issuer.symbol.clone()),
                ),
                ..issuer.clone()
            });
            reaching.insert(function, vec![issuer]);
        }
    }
    found
}

/// A symbol's own name, without the names enclosing it.
fn simple_name(symbol: &str) -> &str {
    symbol.rsplit('.').next().unwrap_or(symbol)
}

/// The import paths of the Go packages among the files `held`: the module
/// each `go.mod` declares, followed by the directory of each Go file below
/// it.
fn go_packages(
    repository: &Repository,
    commit: Option<&str>,
    held: &BTreeSet<String>,
    specs: &SpecCache,
) -> Result<BTreeSet<String>, VerifyError> {
    let is_module_file = |path: &str| path.rsplit('/').next().unwrap_or(path) == "go.mod";
    let mut packages = BTreeSet::new();
    for file in specs.read_files_where(&repository.path, commit, &is_module_file)? {
        let Some(module) = file
            .contents
            .lines()
            .find_map(|line| line.trim().strip_prefix("module "))
            .map(str::trim)
        else {
            continue;
        };
        let root = file.path.rsplit_once('/').map_or("", |(root, _)| root);
        let below = held
            .iter()
            .filter(|path| has_extension(path, "go"))
            .filter_map(|path| {
                path.rsplit_once('/')
                    .map_or(Some(""), |(directory, _)| Some(directory))
            })
            .filter_map(|directory| {
                if root.is_empty() {
                    return Some(directory);
                }
                if directory == root {
                    return Some("");
                }
                directory.strip_prefix(root)?.strip_prefix('/')
            });
        for directory in below {
            if directory.is_empty() {
                packages.insert(module.to_owned());
            } else {
                packages.insert(format!("{module}/{directory}"));
            }
        }
    }
    Ok(packages)
}

/// The package names a client is published as: the `name` of each
/// `package.json` and `pyproject.toml` whose directory holds some of the
/// files `held`, and a Python distribution's import name (`acme-client` is
/// imported as `acme_client`).
fn package_names(
    repository: &Repository,
    commit: Option<&str>,
    held: &BTreeSet<String>,
    specs: &SpecCache,
) -> Result<BTreeSet<String>, VerifyError> {
    let is_package_file = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name == "package.json" || name == "pyproject.toml"
    };
    let mut names = BTreeSet::new();
    for file in specs.read_files_where(&repository.path, commit, &is_package_file)? {
        let directory = file
            .path
            .rsplit_once('/')
            .map_or("", |(directory, _)| directory);
        let holds_some = held
            .iter()
            .any(|file| directory.is_empty() || file.starts_with(&format!("{directory}/")));
        if !holds_some {
            continue;
        }
        let Some(name) = declared_package_name(&file.path, &file.contents) else {
            continue;
        };
        if file.path.ends_with("pyproject.toml") {
            names.insert(name.replace('-', "_"));
        }
        names.insert(name);
    }
    Ok(names)
}

/// The `name` a `package.json` or `pyproject.toml` declares.
fn declared_package_name(path: &str, contents: &str) -> Option<String> {
    if path.ends_with("package.json") {
        let json: serde_json::Value = serde_json::from_str(contents).ok()?;
        return json.get("name")?.as_str().map(str::to_owned);
    }
    contents.lines().find_map(|line| {
        let value = line
            .trim()
            .strip_prefix("name")?
            .trim_start()
            .strip_prefix('=')?;
        let name = value.trim().trim_matches(['"', '\'']);
        (!name.is_empty()).then(|| name.to_owned())
    })
}

/// Whether a repository's dependency manifests (`package.json`,
/// `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements*.txt`) name
/// one of the system's clients.
fn depends_on_a_client(
    repository: &Repository,
    commit: Option<&str>,
    snapshot: &Snapshot<'_>,
) -> Result<bool, VerifyError> {
    let clients = snapshot.clients;
    if clients.is_empty() {
        return Ok(false);
    }
    let is_dependency_file = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        matches!(
            name,
            "package.json" | "pyproject.toml" | "setup.py" | "setup.cfg"
        ) || (name.starts_with("requirements") && has_extension(name, "txt"))
    };
    let files = snapshot
        .specs
        .read_files_where(&repository.path, commit, &is_dependency_file)?;
    Ok(files
        .iter()
        .any(|file| clients.is_depended_on_in(&file.contents)))
}

/// Fails if a spec is missing at every commit its repository is
/// read at, which means the manifest names it wrongly. Missing at one of
/// the changed repository's two commits is fine: the change added or
/// removed it.
fn check_files(manifest: &Manifest) -> Result<(), VerifyError> {
    for (name, repository) in &manifest.repositories {
        let commits: Vec<Option<&str>> = if is_changed(manifest, repository) {
            vec![Some(&manifest.change.base), manifest.change.head.as_deref()]
        } else {
            vec![repository.commit.as_deref()]
        };
        for file in repository.specs.iter().chain(&repository.generated_from) {
            if !exists_at_any(&repository.path, &commits, file)? {
                return Err(VerifyError::MissingFile {
                    repository: name.clone(),
                    file: file.clone(),
                    commits: commits
                        .iter()
                        .map(|commit| commit.unwrap_or("the working directory"))
                        .collect::<Vec<_>>()
                        .join(" or "),
                });
            }
        }
    }
    Ok(())
}

fn exists_at_any(
    repository: &Path,
    commits: &[Option<&str>],
    file: &str,
) -> Result<bool, VerifyError> {
    for commit in commits {
        if lemma_http::file_exists(repository, *commit, file)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The commits to read a repository at. The changed repository, and any
/// other entry for the same clone without a commit of its own (one
/// repository can hold a service and its consumers), are read before and
/// with the change; every other repository once, for both snapshots.
fn snapshots<'m>(
    manifest: &'m Manifest,
    repository: &'m Repository,
    system: &'m System,
    clients: &'m Clients,
    specs: &'m SpecCache,
) -> Vec<Snapshot<'m>> {
    if !is_changed(manifest, repository) {
        return vec![Snapshot {
            commit: repository.commit.as_deref(),
            names: &BOTH,
            other: None,
            system,
            clients,
            specs,
            selection: None,
        }];
    }
    vec![
        Snapshot {
            commit: Some(&manifest.change.base),
            names: &["base"],
            other: Some(manifest.change.head.as_deref()),
            system,
            clients,
            specs,
            selection: None,
        },
        Snapshot {
            commit: manifest.change.head.as_deref(),
            names: &["head"],
            other: Some(Some(&manifest.change.base)),
            system,
            clients,
            specs,
            selection: None,
        },
    ]
}

/// Every repository and commit the snapshots of `manifest` read, to list
/// them all at once.
pub fn snapshot_listings(manifest: &Manifest) -> Vec<(PathBuf, Option<String>)> {
    let mut wanted = Vec::new();
    for repository in manifest.repositories.values() {
        let commits = if is_changed(manifest, repository) {
            vec![
                Some(manifest.change.base.clone()),
                manifest.change.head.clone(),
            ]
        } else {
            vec![repository.commit.clone()]
        };
        wanted.extend(
            commits
                .into_iter()
                .map(|commit| (repository.path.clone(), commit)),
        );
    }
    wanted
}

/// Whether a repository entry is read at the change's commits: the changed
/// one, and other entries for its clone unless they pin their own commit
/// (to ask how the change meets code from another time).
fn is_changed(manifest: &Manifest, repository: &Repository) -> bool {
    let Some(changed) = manifest.repositories.get(&manifest.change.repository) else {
        return false;
    };
    if std::ptr::eq(changed, repository) {
        return true;
    }
    changed.path == repository.path && repository.commit.is_none()
}

/// A commit to read and the snapshots its facts belong to.
/// A commit, or `None` for the working directory.
type Commit<'a> = Option<&'a str>;

struct Snapshot<'a> {
    commit: Commit<'a>,
    names: &'a [&'a str],
    /// The change's other commit, when reading the changed repository. A
    /// spec or table that exists at only one of the two commits is read
    /// from that one for both: a file added or deleted by the change, such
    /// as a spec moved elsewhere, does not mean its operations appeared or
    /// disappeared.
    other: Option<Commit<'a>>,
    /// What the system's services serve.
    system: &'a System,
    /// What the system's clients offer.
    clients: &'a Clients,
    /// Specs already read in this run.
    specs: &'a SpecCache,
    /// The consumer files to read, in change-driven evaluation; `None`
    /// reads them all.
    selection: Option<&'a Selection>,
}

/// A spec as read at one snapshot: the repository, the snapshot's commit
/// and the commit it falls back to, and the file read.
type SpecKey = (PathBuf, Option<String>, Option<Option<String>>, String);

/// The operations of each spec read in one run, so a spec several passes
/// read is parsed once.
#[derive(Default)]
struct SpecCache {
    read: RefCell<BTreeMap<SpecKey, Vec<Operation>>>,
    /// The operations of each document parsed, by its format and contents.
    parsed: RefCell<ParsedDocuments>,
    /// Each repository's files at a commit or in its working directory.
    listings: Arc<lemma_http::Listings>,
    /// Files read at a commit, by repository, commit and path: the entries
    /// and snapshots of one repository read many of the same files.
    blobs: RefCell<BTreeMap<(PathBuf, String, String), Arc<SourceFile>>>,
    /// Files read from a working directory, by repository and path.
    on_disk: RefCell<BTreeMap<(PathBuf, String), Arc<SourceFile>>>,
    /// Where documents' operations are kept between runs, by format and
    /// contents, for this build: documents run to megabytes and most do
    /// not change from one run to the next.
    kept: Option<PathBuf>,
}

/// One run's reads that the next run over the same repositories may reuse:
/// documents parsed, files read, and facts decoded. Everything read at a
/// commit, and facts keyed by their file's contents, stays true; what was
/// read from a working directory is dropped when it changes.
#[derive(Default)]
pub(crate) struct Memo {
    specs: BTreeMap<SpecKey, Vec<Operation>>,
    parsed: ParsedDocuments,
    blobs: BTreeMap<(PathBuf, String, String), Arc<SourceFile>>,
    on_disk: BTreeMap<(PathBuf, String), Arc<SourceFile>>,
    facts: BTreeMap<String, Arc<CodeFacts>>,
    /// How each repository's working directory was last read, so a file
    /// that changes can be read the same way before it is asked for.
    readings: Readings,
    facts_cache: Option<crate::FactsCache>,
    also_keep: Option<crate::AlsoKeep>,
}

/// The ways a working directory was read, by repository and options as
/// text.
type Readings = BTreeMap<(PathBuf, String), CodeOptions>;

/// The operations of documents parsed, by format and contents, so a
/// document that did not change is not parsed again. Never stale: the key
/// is the document.
type ParsedDocuments = BTreeMap<String, Vec<Operation>>;

/// How many parsed documents a long-lived process keeps.
const PARSED_DOCUMENTS_KEPT: usize = 64;

/// `parsed`, or nothing once it has outgrown what is worth keeping.
fn within_limit(parsed: ParsedDocuments) -> ParsedDocuments {
    if parsed.len() > PARSED_DOCUMENTS_KEPT {
        return ParsedDocuments::new();
    }
    parsed
}

impl Memo {
    /// Drops what was read from the working directory of the repository at
    /// `repository`: its documents and files. Facts stay, being keyed by
    /// contents.
    pub(crate) fn forget_working(&mut self, repository: &Path) {
        let is_it = |path: &Path| crate::warm::same_path(path, repository);
        self.specs.retain(|(path, commit, other, _), _| {
            !(is_it(path) && (commit.is_none() || matches!(other, Some(None))))
        });
        self.on_disk.retain(|(path, _), _| !is_it(path));
    }

    /// [`Memo::forget_working`] for a change to `changed` alone (relative
    /// to the repository, files or directories): the other files read
    /// stay, since their contents did not change.
    pub(crate) fn forget_paths(&mut self, repository: &Path, changed: &[String]) {
        let on_disk = std::mem::take(&mut self.on_disk);
        self.forget_working(repository);
        self.on_disk = on_disk;
        let is_it = |path: &Path| crate::warm::same_path(path, repository);
        self.on_disk.retain(|(path, file), _| {
            !is_it(path) || !changed.iter().any(|one| is_at_or_below(file, one))
        });
    }

    /// The documents read from the working directory of the repository at
    /// `repository`, as the description names them.
    pub(crate) fn documents_read(&self, repository: &Path) -> Vec<String> {
        self.specs
            .keys()
            .filter(|(path, commit, other, _)| {
                crate::warm::same_path(path, repository)
                    && (commit.is_none() || matches!(other, Some(None)))
            })
            .map(|(_, _, _, file)| file.clone())
            .collect()
    }

    /// Whether the last run read `file` from the working directory of the
    /// repository at `repository`.
    pub(crate) fn has_read(&self, repository: &Path, file: &str) -> bool {
        self.on_disk
            .keys()
            .any(|(path, read)| read == file && crate::warm::same_path(path, repository))
    }

    /// Reads `files` of the repository at `repository` as it was last
    /// read, so their facts are known when a check asks for them; how many
    /// files' facts were parsed or found kept. A file that cannot be read
    /// is left for that check to report.
    pub(crate) fn parse_changed(&mut self, repository: &Path, files: &[ListedFile]) -> usize {
        let readings: Vec<(PathBuf, CodeOptions)> = self
            .readings
            .iter()
            .filter(|((path, _), _)| crate::warm::same_path(path, repository))
            .map(|((path, _), options)| (path.clone(), options.clone()))
            .collect();
        if readings.is_empty() {
            return 0;
        }
        let mut reader = FactReader::new(self.facts_cache.clone(), self.also_keep.clone());
        reader.read = std::mem::take(&mut self.facts);
        for (path, options) in &readings {
            let _ = reader.read(path, None, files, options);
        }
        self.facts = std::mem::take(&mut reader.read);
        reader.counts.parsed + reader.counts.kept
    }
}

/// Whether `path` is `changed`, or below it when `changed` is a directory.
pub(crate) fn is_at_or_below(path: &str, changed: &str) -> bool {
    path == changed
        || path
            .strip_prefix(changed)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a path names code Lemma extracts facts from.
pub fn is_code_path(path: &str) -> bool {
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    Language::is_code_extension(extension)
}

impl SpecCache {
    /// Every file of the repository at `repository` in `commit`, or in its
    /// working directory, with blobs, listed once per run.
    fn listing(
        &self,
        repository: &Path,
        commit: Option<&str>,
    ) -> Result<Arc<Vec<ListedFile>>, VerifyError> {
        Ok(self.listings.get(repository, commit)?)
    }

    /// The files `wanted` accepts at `commit`, each read from Git once per
    /// run. Sorted by path.
    fn commit_files(
        &self,
        repository: &Path,
        commit: &str,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<SourceFile>, VerifyError> {
        let listing = self.listing(repository, Some(commit))?;
        let paths: Vec<&String> = listing
            .iter()
            .map(|file| &file.path)
            .filter(|path| wanted(path))
            .collect();
        let key = |path: &str| (repository.to_owned(), commit.to_owned(), path.to_owned());
        let missing: Vec<String> = {
            let blobs = self.blobs.borrow();
            paths
                .iter()
                .filter(|path| !blobs.contains_key(&key(path)))
                .map(|path| (*path).clone())
                .collect()
        };
        if !missing.is_empty() {
            let read = lemma_http::read_paths(repository, commit, &missing)?;
            let mut blobs = self.blobs.borrow_mut();
            for file in read {
                blobs.insert(key(&file.path), Arc::new(file));
            }
        }
        let blobs = self.blobs.borrow();
        Ok(paths
            .iter()
            .filter_map(|path| blobs.get(&key(path)))
            .map(|file| (**file).clone())
            .collect())
    }

    /// The working directory's files `wanted` accepts, the directory listed
    /// and each file read once per run. Sorted by path.
    fn working_files(
        &self,
        repository: &Path,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<SourceFile>, VerifyError> {
        let listing = self.listing(repository, None)?;
        let paths: Vec<&String> = listing
            .iter()
            .map(|file| &file.path)
            .filter(|path| wanted(path))
            .collect();
        let key = |path: &str| (repository.to_owned(), path.to_owned());
        let missing: Vec<String> = {
            let on_disk = self.on_disk.borrow();
            paths
                .iter()
                .filter(|path| !on_disk.contains_key(&key(path)))
                .map(|path| (*path).clone())
                .collect()
        };
        if !missing.is_empty() {
            let read = lemma_http::read_from_disk(repository, &missing)?;
            let mut on_disk = self.on_disk.borrow_mut();
            for file in read {
                on_disk.insert(key(&file.path), Arc::new(file));
            }
        }
        let on_disk = self.on_disk.borrow();
        Ok(paths
            .iter()
            .filter_map(|path| on_disk.get(&key(path)))
            .map(|file| (**file).clone())
            .collect())
    }

    /// The code files under `prefixes`, listed with their blobs but not
    /// read: their facts may already be known. Sorted by path.
    fn code_files(
        &self,
        repository: &Path,
        commit: Option<&str>,
        prefixes: &[String],
    ) -> Result<Vec<ListedFile>, VerifyError> {
        let is_code = |path: &str| {
            let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
            Language::is_code_extension(extension) && is_under_any(path, prefixes)
        };
        let listing = self.listing(repository, commit)?;
        Ok(listing
            .iter()
            .filter(|file| is_code(&file.path))
            .cloned()
            .collect())
    }

    /// [`lemma_http::read_files_where`], reading a commit's files once per
    /// run.
    fn read_files_where(
        &self,
        repository: &Path,
        commit: Option<&str>,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<SourceFile>, VerifyError> {
        let wanted = |path: &str| wanted(path) && !path.contains("node_modules/");
        match commit {
            Some(commit) => self.commit_files(repository, commit, &wanted),
            None => self.working_files(repository, &wanted),
        }
    }

    /// [`lemma_http::list_files`], listing a commit once per run.
    fn list_files(
        &self,
        repository: &Path,
        commit: Option<&str>,
    ) -> Result<Vec<String>, VerifyError> {
        let listing = self.listing(repository, commit)?;
        Ok(listing.iter().map(|file| file.path.clone()).collect())
    }
}

/// The code a service's routes and the schemas they use are in.
fn route_and_schema_files(
    repository: &Repository,
    snapshot: &Snapshot<'_>,
) -> Result<Vec<ListedFile>, VerifyError> {
    let directories: Vec<String> = repository
        .routes
        .iter()
        .chain(&repository.schemas)
        .cloned()
        .collect();
    snapshot
        .specs
        .code_files(&repository.path, snapshot.commit, &directories)
}

fn service(
    name: &str,
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    writer: &mut FactWriter<'_>,
    extractor: &mut FactReader,
) -> Result<(), VerifyError> {
    let (commit, snapshots) = (snapshot.commit, snapshot.names);
    let service_name = repository.service.as_deref().unwrap_or(name);
    if repository.rejects_unknown_fields {
        writer.add(
            "rejects_unknown_fields",
            snapshots,
            &[Arg::Text(service_name)],
        );
    }
    let (documents, served_under) = write_operations(service_name, repository, snapshot, writer)?;
    // Without route directories there is no route code to read; an empty
    // list would otherwise mean the whole repository.
    let code_snapshots = service_code_snapshots(snapshots, writer);
    if repository.routes.is_empty() || code_snapshots.is_empty() {
        return Ok(());
    }
    let files = route_and_schema_files(repository, snapshot)?;
    let options = CodeOptions {
        keeps_written_paths: true,
        ..CodeOptions::default()
    };
    let read = extractor.read(&repository.path, commit, &files, &options)?;
    let is_route_file = |path: &str| {
        repository
            .routes
            .iter()
            .any(|directory| path.starts_with(directory.as_str()))
    };
    let known: BTreeSet<String> = files.iter().map(|file| file.path.clone()).collect();
    let imports = read_import_aliases(repository, commit, snapshot.specs)?;
    let route_files: Vec<(&str, &CodeFacts)> = read
        .iter()
        .filter(|(path, _)| is_route_file(path))
        .map(|(path, facts)| (path.as_str(), &**facts))
        .collect();
    let routes = mounted_routes(&route_files, &known, &imports);
    let written = routes
        .iter()
        .map(|(_, route)| (route.method.clone(), route.path.clone()))
        .collect();
    let route_aliases = lemma_http::implied_aliases(&documents, &written, &served_under);
    let scope = ServiceScope {
        name,
        service: service_name,
        snapshots: &code_snapshots,
        known,
        route_aliases: &route_aliases,
        imports,
    };
    let route_facts_read = route_files.iter().map(|(_, facts)| *facts);
    named_path_facts(&scope, &documents, route_facts_read, writer);
    for (path, facts) in &read {
        schema_facts(&scope, path, facts, writer);
    }
    for (file, route) in &routes {
        route_facts(&scope, file, route, writer);
    }
    Ok(())
}

/// Each of a service's documents' operations as method and canonical
/// path, and the paths their servers put them under.
type DocumentRoutes = (Vec<Vec<(String, String)>>, BTreeSet<String>);

/// Writes the operations of each of a service's specs, and returns them by
/// spec as method and canonical path, with the paths their servers put
/// them under.
fn write_operations(
    service_name: &str,
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    writer: &mut FactWriter<'_>,
) -> Result<DocumentRoutes, VerifyError> {
    let mut documents = Vec::new();
    let mut served_under = BTreeSet::new();
    for spec in &snapshot_documents(repository, snapshot) {
        let operations = spec_operations(repository, snapshot, spec)?;
        for operation in &operations {
            operation_facts(service_name, operation, snapshot.names, writer);
        }
        let hosts: BTreeSet<&String> = operations
            .iter()
            .flat_map(|operation| &operation.served_at)
            .collect();
        for host in hosts {
            let args = [Arg::Text(service_name), Arg::Text(host)];
            writer.add("served_at", snapshot.names, &args);
        }
        served_under.extend(
            operations
                .iter()
                .filter_map(|operation| operation.served_under.clone()),
        );
        documents.push(
            operations
                .into_iter()
                .map(|operation| (operation.method, operation.path))
                .collect(),
        );
    }
    Ok((documents, served_under))
}

/// The routes a route file's code serves. In a generated file only those
/// it registers with a handler: its other method-and-path objects are a
/// generated client's, describing another service's routes, while a
/// generated server (tsoa's routes, a gateway) registers its own.
fn served_routes(facts: &CodeFacts) -> impl Iterator<Item = &lemma_http::MethodPath> {
    facts
        .method_paths
        .iter()
        .filter(|item| item.method != "*")
        .filter(|item| item.is_registration || !facts.is_generated)
}

/// The routes route files serve, by file, each under the prefix another
/// file mounts its router at (`app.use("/v1/charges", charges)` with
/// `charges` imported from the file).
pub fn mounted_routes(
    route_files: &[(&str, &CodeFacts)],
    known: &BTreeSet<String>,
    imports: &PathAliases,
) -> Vec<(String, lemma_http::MethodPath)> {
    let prefixes = mount_prefixes(route_files, known, imports);
    let mut routes = Vec::new();
    for (file, facts) in route_files {
        for route in served_routes(facts) {
            let mut route = route.clone();
            let mounted = route.router.clone().and_then(|router| {
                let file = (*file).to_owned();
                prefixes
                    .get(&(file.clone(), Some(router)))
                    .or_else(|| prefixes.get(&(file, None)))
            });
            let path = mounted
                .and_then(|prefix| lemma_http::canonical_route(&format!("{prefix}{}", route.path)));
            if let Some(path) = path {
                route.path = path;
            }
            routes.push(((*file).to_owned(), route));
        }
    }
    routes
}

/// The prefixes route files mount routers made in other files under, by
/// the file making the router and its name there (`None` for the file's
/// default export, which may be any router it leaves unmounted).
fn mount_prefixes(
    route_files: &[(&str, &CodeFacts)],
    known: &BTreeSet<String>,
    imports: &PathAliases,
) -> BTreeMap<(String, Option<String>), String> {
    let mut prefixes = BTreeMap::new();
    for (file, facts) in route_files {
        if has_extension(file, "go") {
            go_mount_prefixes(file, facts, route_files, &mut prefixes);
            continue;
        }
        for mount in &facts.mounts {
            let targets = mounted_modules(facts, &mount.target)
                .into_iter()
                .filter_map(|(module, router)| {
                    let target = resolve_import(file, &module, known, imports)
                        .or_else(|| python_module_file(&module, known))?;
                    Some((target, router))
                });
            for target in targets {
                prefixes
                    .entry(target)
                    .or_insert_with(|| mount.prefix.clone());
            }
        }
    }
    prefixes
}

/// The prefixes a Go file passes routers under to functions registering
/// routes on them (`users.Register(v1.Group("/users"))`): by each file of
/// the package the call names, `users` (the directory of that name), or of
/// the calling file's own package, and the function's name.
fn go_mount_prefixes(
    file: &str,
    facts: &CodeFacts,
    route_files: &[(&str, &CodeFacts)],
    prefixes: &mut BTreeMap<(String, Option<String>), String>,
) {
    let directory = |path: &str| {
        path.rsplit_once('/')
            .map_or("", |(parent, _)| parent)
            .to_owned()
    };
    for mount in &facts.mounts {
        let (package, function) = match mount.target.rsplit_once('.') {
            Some((package, function)) => (Some(package), function),
            None => (None, mount.target.as_str()),
        };
        let in_package = |candidate: &str| match package {
            Some(package) => {
                let parent = directory(candidate);
                parent == package || parent.ends_with(&format!("/{package}"))
            }
            None => directory(candidate) == directory(file),
        };
        for (candidate, _) in route_files
            .iter()
            .filter(|(candidate, _)| in_package(candidate))
        {
            prefixes
                .entry(((*candidate).to_owned(), Some(function.to_owned())))
                .or_insert_with(|| mount.prefix.clone());
        }
    }
}

/// The modules a mounted router may be made in, each with its name there:
/// `charges` imported from `./charges` (its default export, `None`), or
/// `charges.router` with `charges` a module or a Python package's module.
fn mounted_modules(facts: &CodeFacts, target: &str) -> Vec<(String, Option<String>)> {
    let (local, member) = match target.split_once('.') {
        Some((local, member)) => (local, Some(member.to_owned())),
        None => (target, None),
    };
    let Some(binding) = facts
        .import_bindings
        .iter()
        .find(|binding| binding.local == local)
    else {
        return Vec::new();
    };
    let module = binding.module.clone();
    match (member, &binding.imported) {
        (None, imported) => vec![(module, imported.clone())],
        (Some(member), None) => vec![(module, Some(member))],
        (Some(member), Some(imported)) => {
            let separator = if module.ends_with('.') { "" } else { "." };
            let submodule = format!("{module}{separator}{imported}");
            vec![(submodule, Some(member.clone())), (module, Some(member))]
        }
    }
}

/// The file an absolute Python module names (`app.api.charges`), wherever
/// the package root is: the one known file ending in its path.
fn python_module_file(module: &str, known: &BTreeSet<String>) -> Option<String> {
    if module.starts_with('.') || module.contains('/') {
        return None;
    }
    let path = module.replace('.', "/");
    let endings = [format!("{path}.py"), format!("{path}/__init__.py")];
    let mut found = known.iter().filter(|file| {
        endings
            .iter()
            .any(|ending| *file == ending || file.ends_with(&format!("/{ending}")))
    });
    let file = found.next()?;
    found.next().is_none().then(|| file.clone())
}

/// The snapshots a service's code facts are written to: the head, and the
/// base too when the grammar reads them there (a requirement over routes
/// telling what was there before the change).
fn service_code_snapshots<'a>(snapshots: &[&'a str], writer: &FactWriter<'_>) -> Vec<&'a str> {
    snapshots
        .iter()
        .copied()
        .filter(|snapshot| {
            *snapshot == "head"
                || SERVICE_CODE_RELATIONS
                    .iter()
                    .any(|relation| writer.wants(relation, snapshot))
        })
        .collect()
}

/// Which of a service's spec paths its route files name.
fn named_path_facts<'a>(
    scope: &ServiceScope<'_>,
    documents: &[Vec<(String, String)>],
    route_files: impl Iterator<Item = &'a CodeFacts>,
    writer: &mut FactWriter<'_>,
) {
    let written: BTreeSet<String> = route_files
        .flat_map(|facts| &facts.written_paths)
        .flat_map(|path| scope.route_paths(path))
        .collect();
    for path in named_spec_paths(documents, &written) {
        let args = [Arg::Text(scope.service), Arg::Text(path)];
        writer.add("code_names_path", scope.snapshots, &args);
    }
}

/// The paths of a service's specs its route code names: whole, or as a
/// prefix and the rest of the path, as a router mounted under a prefix
/// writes them (`app.use("/v1/charges", charges)`, `charges.get("/{id}")`).
/// Naming a path is no proof of serving it, but a path no code names is
/// surely not served.
fn named_spec_paths<'a>(
    documents: &'a [Vec<(String, String)>],
    written: &BTreeSet<String>,
) -> BTreeSet<&'a str> {
    let is_named = |path: &str| {
        written.contains(path)
            || path
                .match_indices('/')
                .skip(1)
                .any(|(at, _)| written.contains(&path[..at]) && written.contains(&path[at..]))
    };
    documents
        .iter()
        .flatten()
        .map(|(_, path)| path.as_str())
        .filter(|path| is_named(path))
        .collect()
}

/// What every route file of one service shares.
/// The relations a service's route and schema code is written to.
const SERVICE_CODE_RELATIONS: [&str; 7] = [
    "route",
    "code_names_path",
    "route_schema",
    "inline_strict_route",
    "strict_schema",
    "union_member",
    "imports",
];

struct ServiceScope<'a> {
    name: &'a str,
    service: &'a str,
    /// The snapshots the service's code facts are written to.
    snapshots: &'a [&'a str],
    known: BTreeSet<String>,
    route_aliases: &'a BTreeMap<String, String>,
    imports: PathAliases,
}

impl ServiceScope<'_> {
    /// A route's path and the paths its prefixes are aliased to.
    fn route_paths(&self, path: &str) -> Vec<String> {
        let mut paths = vec![path.to_owned()];
        for (from, to) in self.route_aliases {
            if let Some(rest) = path.strip_prefix(from.as_str()) {
                paths.push(format!("{to}{rest}"));
            }
        }
        paths
    }
}

/// Which schemas a route file's routes use, which schemas it defines strict
/// or as unions, and the files it imports, where its schemas may be defined.
fn schema_facts(
    scope: &ServiceScope<'_>,
    path: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
) {
    let file_id = file_id(scope.name, path);
    for used in &facts.schema_uses {
        for path in scope.route_paths(&used.path) {
            schema_use_facts(scope, &file_id, used, &path, writer);
        }
    }
    for schema in &facts.strict_schemas {
        writer.add(
            "strict_schema",
            scope.snapshots,
            &[Arg::Text(&file_id), Arg::Text(schema)],
        );
    }
    for union in &facts.schema_unions {
        for member in &union.members {
            let args = [
                Arg::Text(&file_id),
                Arg::Text(&union.name),
                Arg::Text(member),
            ];
            writer.add("union_member", scope.snapshots, &args);
        }
    }
    for specifier in &facts.imports {
        if let Some(target) = resolve_import(path, specifier, &scope.known, &scope.imports) {
            let target_id = format!("{}:{target}", scope.name);
            writer.add(
                "imports",
                scope.snapshots,
                &[Arg::Text(&file_id), Arg::Text(&target_id)],
            );
        }
    }
}

/// The schema one route part uses, at one of the route's paths.
fn schema_use_facts(
    scope: &ServiceScope<'_>,
    file_id: &str,
    used: &lemma_http::SchemaUse,
    path: &str,
    writer: &mut FactWriter<'_>,
) {
    let route = [
        Arg::Text(scope.service),
        Arg::Text(&used.method),
        Arg::Text(path),
        Arg::Text(&used.part),
    ];
    if let Some(schema) = &used.schema {
        let mut args = route.to_vec();
        args.extend([Arg::Text(file_id), Arg::Text(schema)]);
        writer.add("route_schema", scope.snapshots, &args);
    } else if used.is_inline_strict {
        writer.add("inline_strict_route", scope.snapshots, &route);
    }
}

/// A route a service serves, at its path and any aliased path.
fn route_facts(
    scope: &ServiceScope<'_>,
    file: &str,
    route: &lemma_http::MethodPath,
    writer: &mut FactWriter<'_>,
) {
    let line = i64::from(route.location.line);
    for path in scope.route_paths(&route.path) {
        let args = [
            Arg::Text(scope.service),
            Arg::Text(&route.method),
            Arg::Text(&path),
            Arg::Text(file),
            Arg::Number(line),
        ];
        writer.add("route", scope.snapshots, &args);
    }
}

fn operation_facts(
    service: &str,
    operation: &Operation,
    snapshots: &[&str],
    writer: &mut FactWriter<'_>,
) {
    let key = operation_key(&operation.method, &operation.path);
    let op = key.as_str();
    writer.add(
        "operation",
        snapshots,
        &[
            Arg::Text(service),
            Arg::Text(op),
            Arg::Text(&operation.method),
            Arg::Text(&operation.path),
        ],
    );
    if operation.rejects_unknown_fields {
        writer.add("strict_request", snapshots, &[Arg::Text(op)]);
    }
    for parameter in &operation.parameters {
        let args = [
            Arg::Text(op),
            Arg::Text(&parameter.name),
            Arg::Text(&parameter.location),
        ];
        writer.add("parameter", snapshots, &args);
        if parameter.required {
            writer.add("required_parameter", snapshots, &args);
            writer
                .required
                .note(service, op, snapshots, &parameter.name);
        }
    }
    for field in &operation.request_fields {
        let args = [
            Arg::Text(op),
            Arg::Text(&field.path),
            Arg::Text(leaf(&field.path)),
        ];
        writer.add("request_field", snapshots, &args);
        if field.required {
            writer.add("required_request_field", snapshots, &args);
            writer
                .required
                .note(service, op, snapshots, leaf(&field.path));
        }
        write_fields_above(&field.path, snapshots, writer);
    }
    for field in &operation.response_fields {
        writer.add(
            "response_field",
            snapshots,
            &[Arg::Text(op), Arg::Text(field), Arg::Text(leaf(field))],
        );
        write_fields_above(field, snapshots, writer);
    }
}

/// Says which field paths `field` is under, so a rule can tell a field
/// that was removed from one that went with a field above it, and the
/// name of the field it sits directly in, so a rule can tell it from
/// another field of its name.
fn write_fields_above(field: &str, snapshots: &[&str], writer: &mut FactWriter<'_>) {
    let above = fields_above(field);
    for above in &above {
        writer.add(
            "field_under",
            snapshots,
            &[Arg::Text(field), Arg::Text(above)],
        );
    }
    if let Some(nearest) = above.last() {
        writer.add(
            "field_in",
            snapshots,
            &[Arg::Text(field), Arg::Text(leaf(nearest))],
        );
    }
}

fn client(
    name: &str,
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    writer: &mut FactWriter<'_>,
) -> Result<(), VerifyError> {
    let both = snapshot.names;
    for method in snapshot.clients.methods_of(name) {
        let key = method.key();
        let file = file_id(name, &method.file);
        let args = [
            Arg::Text(name),
            Arg::Text(&key),
            Arg::Text(&method.method),
            Arg::Text(&method.path),
            Arg::Text(&file),
            Arg::Number(i64::from(method.line)),
        ];
        writer.add("client_operation", both, &args);
        client_method_names(name, method, writer, both);
    }
    let templates = call_name_templates(repository);
    for spec in &repository.generated_from {
        for operation in spec_operations(repository, snapshot, spec)? {
            let Some(operation_id) = operation.operation_id.as_deref() else {
                continue;
            };
            let file = file_id(name, spec);
            for template in &templates {
                let function = call_name(template, operation_id);
                let args = [
                    Arg::Text(name),
                    Arg::Text(&function),
                    Arg::Text(&operation.method),
                    Arg::Text(&operation.path),
                    Arg::Text(&file),
                    Arg::Number(0),
                ];
                writer.add("client_operation", both, &args);
            }
        }
    }
    let methods: Vec<&ClientMethod> = snapshot.clients.methods_of(name).collect();
    for spec in &repository.specs {
        for operation in spec_operations(repository, snapshot, spec)? {
            let places = parameter_places(spec, &operation, &methods);
            client_parameters(name, &operation, &places, writer, both);
        }
    }
    Ok(())
}

/// The names `method`'s body uses, so a parameter its code still sends is
/// found even when the client's copy of the spec no longer declares it.
fn client_method_names(
    client: &str,
    method: &ClientMethod,
    writer: &mut FactWriter<'_>,
    snapshots: &[&str],
) {
    let file = file_id(client, &method.file);
    for used in &method.names {
        let args = [
            Arg::Text(client),
            Arg::Text(&method.method),
            Arg::Text(&method.path),
            Arg::Text(used),
            Arg::Text(&file),
            Arg::Number(i64::from(method.line)),
        ];
        writer.add("client_method_name", snapshots, &args);
    }
}

/// Where a client declares `operation`'s parameters: every client method
/// sending it, or `spec` without one.
fn parameter_places<'a>(
    spec: &'a str,
    operation: &Operation,
    methods: &[&'a ClientMethod],
) -> Vec<(&'a str, u32)> {
    let places: Vec<(&str, u32)> = declaring_methods(methods, &operation.method, &operation.path)
        .map(|method| (method.file.as_str(), method.line))
        .collect();
    if places.is_empty() {
        return vec![(spec, 0)];
    }
    places
}

/// The parameters `client`'s spec declares for `operation`, each at every
/// one of `places`.
fn client_parameters(
    client: &str,
    operation: &Operation,
    places: &[(&str, u32)],
    writer: &mut FactWriter<'_>,
    snapshots: &[&str],
) {
    for parameter in &operation.parameters {
        for (file, line) in places {
            let file = file_id(client, file);
            let args = [
                Arg::Text(client),
                Arg::Text(&operation.method),
                Arg::Text(&operation.path),
                Arg::Text(&parameter.name),
                Arg::Text(&parameter.location),
                Arg::Text(&file),
                Arg::Number(i64::from(*line)),
            ];
            writer.add("client_parameter", snapshots, &args);
        }
    }
}

/// The client methods that send `method` `path`, where a parameter they
/// declare is written: one per language a client is generated in, say.
/// Without one, a finding points at the client's spec.
fn declaring_methods<'m, 'a>(
    methods: &'a [&'m ClientMethod],
    method: &'a str,
    path: &'a str,
) -> impl Iterator<Item = &'m ClientMethod> + 'a {
    methods
        .iter()
        .filter(move |candidate| candidate.method == method && candidate.path == path)
        .copied()
}

/// What every file of one consumer shares.
struct ConsumerScope<'a> {
    name: &'a str,
    /// The repository its files are in.
    repository: &'a Path,
    /// The service this consumer's code belongs to, whose own operations
    /// it does not consume.
    service: Option<&'a str>,
    /// The snapshots this reading of the repository belongs to.
    snapshots: &'a [&'a str],
    known: BTreeSet<String>,
    options: CodeOptions,
    /// What the system's services serve.
    system: &'a System,
    /// What the system's clients offer.
    clients: &'a Clients,
    /// Whether the repository depends on one of the system's clients.
    depends_on_a_client: bool,
    /// Every file in the repository, to tell a module generated at build
    /// time (imported, but in no file) from one that exists.
    every_file: BTreeSet<String>,
    /// Files re-exporting a generated module whole, with the names they
    /// export it as and the module.
    reexports: BTreeMap<String, Vec<(String, String)>>,
    /// Path aliases from the repository's `tsconfig` files.
    imports: PathAliases,
    /// The bases the repository's files name: a path read under another
    /// base is no call.
    named_bases: BTreeSet<String>,
    /// The names the change newly requires that some file of the
    /// repository writes, each with the service requiring it.
    named_around: Vec<(String, String)>,
}

const BOTH: [&str; 2] = ["base", "head"];

fn consumer(
    (name, repository): (&str, &Repository),
    snapshot: &Snapshot<'_>,
    around: &crate::around::Around<'_>,
    writer: &mut FactWriter<'_>,
    extractor: &mut FactReader,
) -> Result<(), VerifyError> {
    let files =
        snapshot
            .specs
            .code_files(&repository.path, snapshot.commit, &repository.include)?;
    let scope = ConsumerScope {
        name,
        repository: &repository.path,
        service: repository.service.as_deref(),
        snapshots: snapshot.names,
        known: files.iter().map(|file| file.path.clone()).collect(),
        options: CodeOptions {
            client_receivers: Vec::new(),
            client_modules: Vec::new(),
            path_markers: snapshot.system.markers.clone(),
            own_hosts: snapshot.system.hosts.clone(),
            bases: snapshot.system.bases.clone(),
            keeps_written_paths: false,
        },
        system: snapshot.system,
        clients: snapshot.clients,
        depends_on_a_client: depends_on_a_client(repository, snapshot.commit, snapshot)?,
        every_file: snapshot
            .specs
            .list_files(&repository.path, snapshot.commit)?
            .into_iter()
            .collect(),
        reexports: BTreeMap::new(),
        imports: read_import_aliases(repository, snapshot.commit, snapshot.specs)?,
        named_bases: BTreeSet::new(),
        named_around: Vec::new(),
    };
    let listed = files.len();
    let to_read = if snapshot.selection.is_some() {
        selected_files(&files, repository, snapshot, &scope, extractor)?
    } else {
        files
    };
    extractor.counts.consumer_files += listed;
    extractor.counts.chosen_files += to_read.len();
    let read = extractor.read(&repository.path, snapshot.commit, &to_read, &scope.options)?;
    let scope = ConsumerScope {
        reexports: generated_reexports(&scope, &read),
        named_bases: read
            .iter()
            .flat_map(|(_, facts)| facts.named_bases.iter().cloned())
            .collect(),
        named_around: named_around(around, repository, snapshot, &read, writer),
        ..scope
    };
    for (path, facts) in &read {
        consumer_file(&scope, path, facts, writer);
    }
    Ok(())
}

/// The newly required names some file of `repository` writes, searched
/// for only where the answer can change a finding: the run reads
/// `named_around`, and a file read passes a request a value built
/// elsewhere. A repository whose requests are all written out where they
/// are sent, or that calls nothing the change touches, is not searched.
fn named_around(
    around: &crate::around::Around<'_>,
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    read: &[(String, Arc<CodeFacts>)],
    writer: &FactWriter<'_>,
) -> Vec<(String, String)> {
    let is_read = snapshot
        .names
        .iter()
        .any(|name| writer.wants("named_around", name));
    if !is_read || !any_passes_a_value(read) {
        return Vec::new();
    }
    around.named_in(repository, snapshot.commit)
}

/// Whether a request in one of the files `read` is passed a value built
/// elsewhere.
fn any_passes_a_value(read: &[(String, Arc<CodeFacts>)]) -> bool {
    read.iter().any(|(_, facts)| passes_a_value(facts))
}

/// Whether a request of `facts` is passed a value built elsewhere.
fn passes_a_value(facts: &CodeFacts) -> bool {
    facts
        .request_arguments
        .iter()
        .any(|request| !request.built_elsewhere.is_empty())
}

/// Each service's operations (`METHOD /path`) that no route declares,
/// from the specs' and routes' facts written so far.
fn undeclared_operations(grammar: &CompiledGrammar) -> BTreeMap<String, BTreeSet<String>> {
    let display = |value: &Value| grammar.symbols.display(*value);
    let declared: BTreeSet<(String, String)> = grammar
        .facts
        .rows("route")
        .filter_map(|row| {
            // `service, method, path, file, line`.
            let [service, method, path, ..] = &row[..] else {
                return None;
            };
            Some((
                display(service),
                operation_key(&display(method), &display(path)),
            ))
        })
        .collect();
    let mut undeclared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in grammar.facts.rows("operation") {
        // `service, operation, method, path`.
        let [service, operation, ..] = &row[..] else {
            continue;
        };
        let key = (display(service), display(operation));
        if !declared.contains(&key) {
            let (service, operation) = key;
            undeclared.entry(service).or_default().insert(operation);
        }
    }
    undeclared
}

/// The operation-table chains that request one of `operations`, from the
/// clients' facts written so far.
fn table_chains(grammar: &CompiledGrammar, operations: &BTreeSet<String>) -> Vec<String> {
    let display = |value: &Value| grammar.symbols.display(*value);
    ["client_operation", "client_operation@base"]
        .iter()
        .flat_map(|relation| grammar.facts.rows(relation))
        .filter_map(|row| {
            // `client, chain, method, path, file, line`.
            let [_, chain, method, path, ..] = &row[..] else {
                return None;
            };
            let operation = operation_key(&display(method), &display(path));
            operations.contains(&operation).then(|| display(chain))
        })
        .collect()
}

/// The consumer files change-driven evaluation reads at `snapshot`: those
/// that may call an operation findings can be about, those the change
/// edited when a requirement holds for edited code, and the files these
/// import, whose declarations their code may use.
fn selected_files(
    files: &[ListedFile],
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    scope: &ConsumerScope<'_>,
    extractor: &mut FactReader,
) -> Result<Vec<ListedFile>, VerifyError> {
    let Some(selection) = snapshot.selection else {
        return Ok(files.to_vec());
    };
    let mut terms = selection.terms.clone();
    if let Some(own) = scope
        .service
        .and_then(|service| selection.own_terms.get(service))
    {
        terms.extend(own.iter().cloned());
    }
    // A path under a base is a call only where the repository names the
    // base: the files naming one are read whichever operations are asked.
    let bases = &scope.options.bases;
    terms.extend(
        bases
            .iter()
            .map(|base| crate::terms::base_term(&base.prefix)),
    );
    let edited = if selection.reads_changed_files {
        edited_paths(repository, snapshot)?
    } else {
        BTreeSet::new()
    };
    let here = Candidates {
        repository,
        commit: snapshot.commit,
        files,
        known: &scope.known,
        imports: &scope.imports,
        options: &scope.options,
    };
    let mut chosen = chosen_paths(&here, &terms, &edited, selection.import_depth, extractor)?;
    // In the changed repository both commits read the same files: a file
    // read at one only (imported by an edited file, say) would have facts
    // there and none at the other, which reads as a change.
    if let Some(other) = snapshot.other {
        let there_files =
            snapshot
                .specs
                .code_files(&repository.path, other, &repository.include)?;
        let there_known: BTreeSet<String> =
            there_files.iter().map(|file| file.path.clone()).collect();
        let there_imports = read_import_aliases(repository, other, snapshot.specs)?;
        let there = Candidates {
            repository,
            commit: other,
            files: &there_files,
            known: &there_known,
            imports: &there_imports,
            options: &scope.options,
        };
        chosen.extend(chosen_paths(
            &there,
            &terms,
            &edited,
            selection.import_depth,
            extractor,
        )?);
    }
    Ok(files
        .iter()
        .filter(|file| chosen.contains(&file.path))
        .cloned()
        .collect())
}

/// One commit's consumer files to choose among, and how their imports
/// resolve there.
struct Candidates<'a> {
    repository: &'a Repository,
    commit: Commit<'a>,
    files: &'a [ListedFile],
    known: &'a BTreeSet<String>,
    imports: &'a PathAliases,
    options: &'a CodeOptions,
}

/// The paths among `candidates` that may make a call `terms` name, or that
/// those import, `depth` levels down, and those `edited`. Edited files'
/// imports are not followed: requirements holding for edited code read
/// only facts of the edited file itself.
fn chosen_paths(
    candidates: &Candidates<'_>,
    terms: &BTreeSet<String>,
    edited: &BTreeSet<String>,
    depth: usize,
    extractor: &mut FactReader,
) -> Result<BTreeSet<String>, VerifyError> {
    let place = (candidates.repository.path.as_path(), candidates.commit);
    let mut chosen = extractor.select(place, candidates.files, candidates.options, terms)?;
    // The files they import, as far down as the grammar's rules follow
    // imports, each level read for the next.
    let mut frontier = chosen.clone();
    for _ in 0..depth {
        let level: Vec<ListedFile> = candidates
            .files
            .iter()
            .filter(|file| frontier.contains(&file.path))
            .cloned()
            .collect();
        let read = extractor.read(place.0, place.1, &level, candidates.options)?;
        frontier = read
            .iter()
            .flat_map(|(path, facts)| {
                imported_files(path, facts, candidates.known, candidates.imports)
            })
            .filter(|path| !chosen.contains(path))
            .collect();
        chosen.extend(frontier.iter().cloned());
    }
    chosen.extend(
        candidates
            .files
            .iter()
            .filter(|file| edited.contains(&file.path))
            .map(|file| file.path.clone()),
    );
    Ok(chosen)
}

/// The files the change edited in the changed repository: those whose
/// contents differ between its two commits, added and deleted ones among
/// them, or that Git cannot vouch for. The same at either commit, so both
/// read the same files. None in a repository the change leaves alone.
fn edited_paths(
    repository: &Repository,
    snapshot: &Snapshot<'_>,
) -> Result<BTreeSet<String>, VerifyError> {
    let Some(other) = snapshot.other else {
        return Ok(BTreeSet::new());
    };
    let here = snapshot.specs.listing(&repository.path, snapshot.commit)?;
    let there = snapshot.specs.listing(&repository.path, other)?;
    let mut edited = differing_paths(&here, &there);
    edited.extend(differing_paths(&there, &here));
    Ok(edited)
}

/// The paths in `listing` whose contents `other` lacks or holds otherwise,
/// or that Git cannot vouch for.
fn differing_paths(listing: &[ListedFile], other: &[ListedFile]) -> BTreeSet<String> {
    let blobs: BTreeMap<&str, Option<&String>> = other
        .iter()
        .map(|file| (file.path.as_str(), file.blob.as_ref()))
        .collect();
    listing
        .iter()
        .filter(|file| {
            file.blob.is_none()
                || blobs.get(file.path.as_str()).copied().flatten() != file.blob.as_ref()
        })
        .map(|file| file.path.clone())
        .collect()
}

/// The names `facts` read off call results, at every line of each call,
/// so a rule finds them at whichever line the call's own facts name.
fn write_result_reads(
    scope: &ConsumerScope<'_>,
    file_id: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
) {
    for read in &facts.result_reads {
        for line in read.first_line..=read.last_line {
            let read_under = [
                Arg::Text(file_id),
                Arg::Number(i64::from(line)),
                Arg::Text(&read.name),
                Arg::Text(&read.under),
            ];
            writer.add("reads_result", scope.snapshots, &read_under);
            if read.is_at_top {
                writer.add("reads_result_at_top", scope.snapshots, &read_under);
            }
        }
    }
    for read in &facts.direct_result_reads {
        for line in read.first_line..=read.last_line {
            writer.add(
                "reads_result_directly",
                scope.snapshots,
                &[
                    Arg::Text(file_id),
                    Arg::Number(i64::from(line)),
                    Arg::Text(&read.name),
                ],
            );
        }
    }
}

/// Under which keys each request of `facts` is passed a value built
/// elsewhere, and the newly required names the file's repository writes
/// somewhere.
fn write_request_arguments(
    scope: &ConsumerScope<'_>,
    file_id: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
) {
    for request in &facts.request_arguments {
        let line = i64::from(request.line);
        for key in &request.built_elsewhere {
            writer.add(
                "passes_value",
                scope.snapshots,
                &[Arg::Text(file_id), Arg::Number(line), Arg::Text(key)],
            );
        }
    }
    if !passes_a_value(facts) {
        return;
    }
    for (service, name) in &scope.named_around {
        writer.add(
            "named_around",
            scope.snapshots,
            &[Arg::Text(file_id), Arg::Text(service), Arg::Text(name)],
        );
    }
}

fn consumer_file(
    scope: &ConsumerScope<'_>,
    path: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
) {
    let file_id = file_id(scope.name, path);
    let mut scopes = BTreeSet::from([file_id.clone()]);
    write_calls(scope, &file_id, facts, writer, &mut scopes);
    // A file mentions many names from few functions: each function's id is
    // made and interned once, not once per mention.
    let mut functions = FunctionIds::new(&file_id);
    for mention in &facts.mentions {
        let mention_scope = functions.symbol(mention.function.as_ref(), writer);
        writer.add(
            "mentions",
            scope.snapshots,
            &[Arg::Symbol(mention_scope), Arg::Text(&mention.name)],
        );
    }
    for called in &facts.called {
        let caller = functions.symbol(called.function.as_ref(), writer);
        writer.add(
            "calls_function",
            scope.snapshots,
            &[Arg::Symbol(caller), Arg::Text(&called.name)],
        );
    }
    write_result_reads(scope, &file_id, facts, writer);
    for unread in &facts.unread_requests {
        writer.add(
            "unread_request",
            scope.snapshots,
            &[
                Arg::Text(&file_id),
                Arg::Number(i64::from(unread.location.line)),
                Arg::Text(&unread.reason),
                Arg::Text(&unread.written),
            ],
        );
    }
    scopes.extend(functions.into_ids());
    for function_scope in &scopes {
        writer.add(
            "in_file",
            scope.snapshots,
            &[Arg::Text(function_scope), Arg::Text(&file_id)],
        );
        let simple_name = function_scope
            .strip_prefix(&file_id)
            .and_then(|symbol| symbol.strip_prefix("::"))
            .and_then(|symbol| symbol.rsplit('.').next());
        if let Some(simple_name) = simple_name {
            writer.add(
                "named",
                scope.snapshots,
                &[Arg::Text(function_scope), Arg::Text(simple_name)],
            );
        }
    }
    write_imports(scope, path, &file_id, facts, writer);
    if let Some(service) = scope.service {
        writer.add(
            "part_of_service",
            scope.snapshots,
            &[Arg::Text(&file_id), Arg::Text(service)],
        );
    }
}

/// The consumer ids of one file's functions, each made and interned once.
struct FunctionIds<'a> {
    file_id: &'a str,
    ids: BTreeMap<Option<&'a str>, (String, Value)>,
}

impl<'a> FunctionIds<'a> {
    fn new(file_id: &'a str) -> Self {
        Self {
            file_id,
            ids: BTreeMap::new(),
        }
    }

    /// The interned consumer id of `function`, or of the file outside
    /// functions.
    fn symbol(&mut self, function: Option<&'a String>, writer: &mut FactWriter<'_>) -> Value {
        let key = function.map(String::as_str);
        if let Some((_, value)) = self.ids.get(&key) {
            return *value;
        }
        let id = consumer_id(self.file_id, function);
        let value = writer.grammar.symbols.intern(&id);
        self.ids.insert(key, (id, value));
        value
    }

    /// The ids made.
    fn into_ids(self) -> impl Iterator<Item = String> {
        self.ids.into_values().map(|(id, _)| id)
    }
}

/// A file as facts name it, whoever it belongs to: the repository and
/// service it is of, then its path from the repository's root
/// (`#web:app:src/a.ts`). A consumer's, a client's and a document's file
/// are written the same way, so whatever reads a finding's file reads one
/// form.
fn file_id(owner: &str, path: &str) -> String {
    format!("{owner}:{path}")
}

/// A consumer's id: the function a fact is in, or the file outside functions.
fn consumer_id(file_id: &str, symbol: Option<&String>) -> String {
    symbol.map_or_else(
        || file_id.to_owned(),
        |symbol| format!("{file_id}::{symbol}"),
    )
}

/// Calls by path and through clients, adding each caller to `scopes`, and
/// what the call of each request read is passed.
fn write_calls(
    scope: &ConsumerScope<'_>,
    file_id: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
    scopes: &mut BTreeSet<String>,
) {
    let ambiguous = ambiguous_lines(scope, facts);
    let calls = facts
        .path_references
        .iter()
        .filter(|reference| {
            reference.base.is_empty()
                || (scope.named_bases.contains(&reference.base)
                    && !ambiguous.contains(&reference.location.line))
        })
        .map(|reference| {
            let call = (&reference.method, &reference.path, &reference.location);
            // A path under a base is, like one written without its slash,
            // a call only of an operation that has it.
            (call, reference.is_relative || !reference.base.is_empty())
        });
    // A route the file registers is served, not called.
    let descriptors = facts
        .method_paths
        .iter()
        .filter(|item| !item.is_registration)
        .map(|item| ((&item.method, &item.path, &item.location), false));
    for ((method, call_path, location), is_relative) in calls.chain(descriptors) {
        let consumer = consumer_id(file_id, location.symbol.as_ref());
        let args = [
            Arg::Text(&consumer),
            Arg::Text(method),
            Arg::Text(call_path),
            Arg::Text(file_id),
            Arg::Number(i64::from(location.line)),
        ];
        writer.add("calls_path", scope.snapshots, &args);
        // A path written without its slash is a call only of an operation
        // that has it: unlike a path under a service's prefix, it is not
        // known to be addressed to the service when none does.
        let addressed = if is_relative {
            Vec::new()
        } else {
            scope.system.addressed_to(call_path)
        };
        for service in addressed {
            writer.add(
                "addressed_to",
                scope.snapshots,
                &[Arg::Text(call_path), Arg::Text(service)],
            );
        }
        scopes.insert(consumer);
    }
    for call in &facts.client_calls {
        let consumer = consumer_id(file_id, call.location.symbol.as_ref());
        let args = [
            Arg::Text(&consumer),
            Arg::Text(&call.chain),
            Arg::Text(file_id),
            Arg::Number(i64::from(call.location.line)),
        ];
        writer.add("calls_client", scope.snapshots, &args);
        scopes.insert(consumer);
    }
    write_client_method_calls(scope, file_id, facts, writer, scopes);
    write_generated_calls(scope, file_id, facts, writer, scopes);
    write_request_arguments(scope, file_id, facts, writer);
}

/// The lines of `facts` where a path is read under more than one of the
/// bases the repository names: which base the request goes to cannot be
/// told, so none of the paths is a call.
fn ambiguous_lines(scope: &ConsumerScope<'_>, facts: &CodeFacts) -> BTreeSet<u32> {
    let mut bases: BTreeMap<u32, BTreeSet<&str>> = BTreeMap::new();
    for reference in &facts.path_references {
        if scope.named_bases.contains(&reference.base) {
            let at_line = bases.entry(reference.location.line).or_default();
            at_line.insert(reference.base.as_str());
        }
    }
    bases
        .into_iter()
        .filter(|(_, bases)| bases.len() > 1)
        .map(|(line, _)| line)
        .collect()
}

/// Files re-exporting a generated module whole (`export * as api from
/// '../generated/api'`), with each name and module.
fn generated_reexports(
    scope: &ConsumerScope<'_>,
    read: &[(String, Arc<CodeFacts>)],
) -> BTreeMap<String, Vec<(String, String)>> {
    let mut found = BTreeMap::new();
    for (path, facts) in read {
        let generated: Vec<(String, String)> = facts
            .reexports
            .iter()
            .filter(|reexport| is_generated_module(scope, path, &reexport.module))
            .map(|reexport| (reexport.name.clone(), reexport.module.clone()))
            .collect();
        if !generated.is_empty() {
            found.insert(path.clone(), generated);
        }
    }
    found
}

/// Whether an import names a module inside the repository that no file
/// holds: a client generated at build time. Packages and existing modules
/// are not.
fn is_generated_module(scope: &ConsumerScope<'_>, file: &str, specifier: &str) -> bool {
    if has_extension(file, "rs") {
        return false;
    }
    let bases = if specifier.starts_with('.') {
        let directory = Path::new(file).parent().unwrap_or(Path::new(""));
        let base = if has_extension(file, "py") {
            python_module(directory, specifier)
        } else {
            join(directory, specifier.trim_end_matches(".js"))
        };
        base.into_iter().collect()
    } else {
        scope.imports.candidates(file, specifier)
    };
    !bases.is_empty()
        && bases
            .iter()
            .all(|base| module_file(base, &scope.every_file).is_none())
}

/// Calls of functions a generated client exports, through a name imported
/// from it or from a module re-exporting it, as calls of the operations
/// they are named after.
fn write_generated_calls(
    scope: &ConsumerScope<'_>,
    file_id: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
    scopes: &mut BTreeSet<String>,
) {
    let path = consumer_path(scope, file_id);
    for call in &facts.member_calls {
        let Some((function, module)) = generated_function(scope, path, facts, &call.parts) else {
            continue;
        };
        let Some(operation) = scope.clients.named_operation(function, module) else {
            continue;
        };
        let client = format!("{} (generated)", operation.service);
        let key = format!("{}:{function}", operation.service);
        let document = self::file_id(&operation.service, &operation.document);
        let declared = [
            Arg::Text(&client),
            Arg::Text(&key),
            Arg::Text(&operation.method),
            Arg::Text(&operation.path),
            Arg::Text(&document),
            Arg::Number(0),
        ];
        writer.add("client_operation", scope.snapshots, &declared);
        let consumer = consumer_id(file_id, call.location.symbol.as_ref());
        let called = [
            Arg::Text(&consumer),
            Arg::Text(&key),
            Arg::Text(file_id),
            Arg::Number(i64::from(call.location.line)),
        ];
        writer.add("calls_client", scope.snapshots, &called);
        scopes.insert(consumer);
    }
}

/// The generated function a call names, and the generated module it is
/// from: `listTools` in `listTools()` imported from it, or in
/// `api.listTools()` where `api` is the module or a re-export of it.
/// Change-driven evaluation finds such calls by the call's last name and
/// the names a file imports (`terms.rs`), for calls of at most two names
/// rooted at an import; a call resolved here must stay within that.
fn generated_function<'f>(
    scope: &'f ConsumerScope<'_>,
    path: &str,
    facts: &'f CodeFacts,
    parts: &'f [String],
) -> Option<(&'f str, &'f str)> {
    let root = parts.first()?;
    let binding = facts
        .import_bindings
        .iter()
        .find(|binding| &binding.local == root)?;
    let is_generated = is_generated_module(scope, path, &binding.module);
    match (&binding.imported, parts) {
        (None, [_, function]) if is_generated => Some((function, &binding.module)),
        (Some(function), [_]) if is_generated => Some((function, &binding.module)),
        (Some(name), [_, function]) => {
            let target = resolve_import(path, &binding.module, &scope.known, &scope.imports)?;
            let (_, module) = scope
                .reexports
                .get(&target)?
                .iter()
                .find(|(exported, _)| exported == name)?;
            Some((function, module))
        }
        _ => None,
    }
}

/// A name a file imports from one of the system's clients.
struct ClientImport<'f> {
    /// The name the file uses.
    local: &'f str,
    /// The name the client exports it as; `None` for the module itself.
    exported: Option<&'f str>,
    /// The client.
    client: &'f str,
    /// The client's file the import names, in the file's own repository;
    /// `None` where it names the client's package.
    file: Option<String>,
}

/// A consumer file's path in its repository, from its id.
fn consumer_path<'f>(scope: &ConsumerScope<'_>, file_id: &'f str) -> &'f str {
    // The consumer's name may hold a colon itself (`#platform:api (code)`).
    file_id
        .strip_prefix(scope.name)
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or(file_id)
}

/// The names a file imports from the system's clients: from a client's
/// package, or from one of its code files in the file's own repository. A
/// client's own files import one another; that is its code, not a use of
/// it.
fn client_imports<'f>(
    scope: &'f ConsumerScope<'_>,
    file_id: &str,
    facts: &'f CodeFacts,
) -> Vec<ClientImport<'f>> {
    if !scope.clients.has_code() {
        return Vec::new();
    }
    let path = consumer_path(scope, file_id);
    let own = scope.clients.client_of_file(scope.repository, path);
    facts
        .import_bindings
        .iter()
        .filter_map(|binding| {
            let (client, file) = imported_client(scope, path, &binding.module)?;
            (Some(client) != own).then_some(ClientImport {
                local: &binding.local,
                exported: binding.imported.as_deref(),
                client,
                file,
            })
        })
        .collect()
}

/// The client a module specifier names, and the client's file it names
/// where that is a file of the importing file's own repository rather than
/// the client's package.
fn imported_client<'f>(
    scope: &'f ConsumerScope<'_>,
    path: &str,
    module: &str,
) -> Option<(&'f str, Option<String>)> {
    if let Some(client) = scope.clients.client_of_module(module) {
        return Some((client, None));
    }
    let target = resolve_import(path, module, &scope.every_file, &scope.imports)?;
    let client = scope.clients.client_of_file(scope.repository, &target)?;
    Some((client, Some(target)))
}

/// What a short call rooted at a name imported from a client reaches
/// (`addPet()`, `PetService.add()`), as `client_operation` names it: the
/// method the client's code holds (see `Clients::imported`), or else the
/// function its description names (see `Clients::declared`).
fn short_call_target(
    scope: &ConsumerScope<'_>,
    call: &lemma_http::MemberCall,
    imports: &[ClientImport<'_>],
) -> Option<String> {
    let root = call.parts.first()?;
    let import = imports.iter().find(|import| import.local == root)?;
    let imported = import.exported.map_or(Imported::Module, Imported::Name);
    let reach = import.file.as_deref().map_or(Reach::Package, Reach::File);
    let clients = scope.clients;
    clients
        .imported(import.client, reach, imported, &call.parts)
        .map(ClientMethod::key)
        .or_else(|| {
            clients
                .declared(import.client, imported, &call.parts)
                .map(str::to_owned)
        })
}

/// What a Go call reaches by its name: the one method a client exports
/// under the call's last name, among the clients whose package the file
/// imports (see `Clients::exported`). A file that defines a function of
/// that name calls its own.
fn exported_method_target(
    scope: &ConsumerScope<'_>,
    path: &str,
    facts: &CodeFacts,
    call: &lemma_http::MemberCall,
    imports: &[ClientImport<'_>],
) -> Option<String> {
    if !has_extension(path, "go") {
        return None;
    }
    let name = call.parts.last()?;
    let is_defined_here = facts
        .called
        .iter()
        .chain(&facts.mentions)
        .filter_map(|inside| inside.function.as_deref())
        .any(|function| simple_name(function) == name);
    if is_defined_here {
        return None;
    }
    let imported: BTreeSet<&str> = imports.iter().map(|import| import.client).collect();
    let reached: BTreeSet<String> = imported
        .into_iter()
        .filter_map(|client| scope.clients.exported(client, name))
        .map(ClientMethod::key)
        .collect();
    match reached.len() {
        1 => reached.into_iter().next(),
        _ => None,
    }
}

/// Calls that reach a client's method (see `clients`), as calls of that
/// method: through a chain naming its resource, a short call rooted at a
/// name imported from the client, or in Go a call of a method the client's
/// package exports.
fn write_client_method_calls(
    scope: &ConsumerScope<'_>,
    file_id: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
    scopes: &mut BTreeSet<String>,
) {
    let imports = client_imports(scope, file_id, facts);
    if scope.clients.is_empty() && imports.is_empty() {
        return;
    }
    let imports_a_client = !imports.is_empty()
        || facts
            .imported_modules
            .iter()
            .any(|module| scope.clients.is_client_module(module));
    for call in &facts.member_calls {
        let target = if call.parts.len() < 3 {
            short_call_target(scope, call, &imports)
        } else {
            let uses_a_client = imports_a_client
                || (scope.depends_on_a_client && starts_locally(call, &facts.imported_names));
            uses_a_client
                .then(|| scope.clients.resolve(call))
                .flatten()
                .map(ClientMethod::key)
        };
        let path = consumer_path(scope, file_id);
        let Some(key) =
            target.or_else(|| exported_method_target(scope, path, facts, call, &imports))
        else {
            continue;
        };
        let consumer = consumer_id(file_id, call.location.symbol.as_ref());
        let args = [
            Arg::Text(&consumer),
            Arg::Text(&key),
            Arg::Text(file_id),
            Arg::Number(i64::from(call.location.line)),
        ];
        writer.add("calls_client", scope.snapshots, &args);
        scopes.insert(consumer);
    }
}

/// Path aliases from every `tsconfig*.json` in a repository.
fn read_import_aliases(
    repository: &Repository,
    commit: Option<&str>,
    specs: &SpecCache,
) -> Result<PathAliases, VerifyError> {
    let is_tsconfig = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.starts_with("tsconfig") && has_extension(name, "json")
    };
    let files = specs.read_files_where(&repository.path, commit, &is_tsconfig)?;
    Ok(PathAliases::from_files(&files))
}

/// The files a file imports, and for Go the other files of its package.
fn write_imports(
    scope: &ConsumerScope<'_>,
    path: &str,
    file_id: &str,
    facts: &CodeFacts,
    writer: &mut FactWriter<'_>,
) {
    for target in imported_files(path, facts, &scope.known, &scope.imports) {
        let target_id = format!("{}:{target}", scope.name);
        writer.add(
            "imports",
            scope.snapshots,
            &[Arg::Text(file_id), Arg::Text(&target_id)],
        );
    }
}

/// The documents a service is read from at a snapshot, by name: those
/// built from its code for that snapshot, if Lemma ran an adapter,
/// otherwise its committed specs.
fn snapshot_documents(repository: &Repository, snapshot: &Snapshot<'_>) -> Vec<String> {
    generated_at(repository, snapshot).map_or_else(
        || repository.specs.clone(),
        |documents| {
            documents
                .iter()
                .map(|document| document.name.clone())
                .collect()
        },
    )
}

/// The documents built from a service's code for a snapshot of this
/// repository.
fn generated_at<'r>(
    repository: &'r Repository,
    snapshot: &Snapshot<'_>,
) -> Option<&'r Vec<GeneratedDocument>> {
    let role = match snapshot.names {
        ["base"] => "base",
        ["head"] => "head",
        _ => "both",
    };
    repository
        .generated
        .get(role)
        .or_else(|| repository.generated.get("both"))
}

/// A spec's operations at a snapshot, parsed once per run.
fn spec_operations(
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    spec: &str,
) -> Result<Vec<Operation>, VerifyError> {
    let generated = generated_at(repository, snapshot)
        .and_then(|documents| documents.iter().find(|document| document.name == spec));
    let file = generated.map_or_else(|| spec.to_owned(), |found| found.path.display().to_string());
    let key = (
        repository.path.clone(),
        snapshot.commit.map(str::to_owned),
        snapshot.other.map(|other| other.map(str::to_owned)),
        file,
    );
    if let Some(found) = snapshot.specs.read.borrow().get(&key) {
        return Ok(found.clone());
    }
    let operations = read_spec_operations(repository, snapshot, spec)?;
    snapshot
        .specs
        .read
        .borrow_mut()
        .insert(key, operations.clone());
    Ok(operations)
}

fn read_spec_operations(
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    spec: &str,
) -> Result<Vec<Operation>, VerifyError> {
    let generated = generated_at(repository, snapshot)
        .and_then(|documents| documents.iter().find(|document| document.name == spec));
    let text = if let Some(generated) = generated {
        Some(
            std::fs::read_to_string(&generated.path).map_err(|source| VerifyError::Generated {
                file: generated.path.display().to_string(),
                source,
            })?,
        )
    } else {
        read_at_snapshot(repository, snapshot, spec)?
    };
    let Some(text) = text else {
        return Ok(Vec::new());
    };
    let is_yaml = generated.is_none() && lemma_http::is_yaml_document(spec);
    let key = operations_key(&text, is_yaml);
    if let Some(found) = snapshot.specs.parsed.borrow().get(&key) {
        return Ok(found.clone());
    }
    let kept = snapshot.specs.kept.as_deref();
    let operations = kept_or_parsed(spec, (&text, is_yaml), kept, &key)?;
    snapshot
        .specs
        .parsed
        .borrow_mut()
        .insert(key, operations.clone());
    Ok(operations)
}

/// The operations a service document declares, given its file name and
/// `text`: kept in the directory `kept` by the text, as a check's
/// verification keeps them, so a document is parsed once across runs.
pub fn document_operations(
    file: &str,
    text: &str,
    kept: Option<&Path>,
) -> Result<Vec<Operation>, VerifyError> {
    let is_yaml = lemma_http::is_yaml_document(file);
    let key = operations_key(text, is_yaml);
    kept_or_parsed(file, (text, is_yaml), kept, &key)
}

/// Keeps the operations of a JSON service document patched from another,
/// in the directory `kept` where [`document_operations`] and verification
/// look for them: the base document's operations, kept for `base_text`,
/// with those `patched` names (`POST /users/{id}`, as the document writes
/// it) read again from the patched `document`, whose text is `text`. Reading
/// every operation of a large document again costs more than parsing it, so
/// nothing is kept when the base's operations are not.
pub fn keep_patched_operations(
    kept: &Path,
    (base_text, text): (&str, &str),
    document: &serde_json::Value,
    patched: &BTreeSet<String>,
) {
    let base = kept.join(format!("{}.json", operations_key(base_text, false)));
    let Some(operations) = read_kept_operations(&base) else {
        return;
    };
    let mut fresh: BTreeMap<String, Operation> =
        lemma_http::operations_where(document, |key| patched.contains(key))
            .into_iter()
            .map(|operation| {
                (
                    format!("{} {}", operation.method, operation.template),
                    operation,
                )
            })
            .collect();
    let operations: Vec<Operation> = operations
        .into_iter()
        .map(|operation| {
            let key = format!("{} {}", operation.method, operation.template);
            fresh.remove(&key).unwrap_or(operation)
        })
        .collect();
    let key = operations_key(text, false);
    keep_operations(&kept.join(format!("{key}.json")), &operations);
}

/// What a document's operations are kept under: its text, and whether it
/// is read as YAML.
fn operations_key(text: &str, is_yaml: bool) -> String {
    format!("{is_yaml}{}", lemma_model::content_hash(text.as_bytes()))
}

/// The operations of the document `spec`, its text read as YAML or JSON:
/// kept in `kept` under `key` by an earlier run, or parsed now and kept.
fn kept_or_parsed(
    spec: &str,
    (text, is_yaml): (&str, bool),
    kept: Option<&Path>,
    key: &str,
) -> Result<Vec<Operation>, VerifyError> {
    let kept = kept.map(|directory| directory.join(format!("{key}.json")));
    if let Some(found) = kept.as_deref().and_then(read_kept_operations) {
        return Ok(found);
    }
    let document: serde_json::Value = if is_yaml {
        yaml_serde::from_str(text).map_err(|source| VerifyError::YamlSpec {
            file: spec.to_owned(),
            source,
        })?
    } else {
        serde_json::from_str(text).map_err(|source| VerifyError::Spec {
            file: spec.to_owned(),
            source,
        })?
    };
    let operations = lemma_http::operations(&document);
    if let Some(kept) = &kept {
        keep_operations(kept, &operations);
    }
    Ok(operations)
}

/// A document's operations an earlier run kept at `path`.
fn read_kept_operations(path: &Path) -> Option<Vec<Operation>> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Keeps a document's operations at `path`; a failure only means parsing
/// the document again.
fn keep_operations(path: &Path, operations: &[Operation]) {
    let Ok(text) = serde_json::to_string(operations) else {
        return;
    };
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let _ = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&partial, text))
        .and_then(|()| std::fs::rename(&partial, path));
}

/// A file at the snapshot's commit, or at the change's other commit if the
/// change added or deleted it.
fn read_at_snapshot(
    repository: &Repository,
    snapshot: &Snapshot<'_>,
    file: &str,
) -> Result<Option<String>, VerifyError> {
    if let Some(text) = lemma_http::read_file(&repository.path, snapshot.commit, file)? {
        return Ok(Some(text));
    }
    let Some(other) = snapshot.other else {
        return Ok(None);
    };
    Ok(lemma_http::read_file(&repository.path, other, file)?)
}

/// A file's facts, read with this thread's extractor from `extractors`.
/// A file's code facts, from one parse, and what `also` keeps from the same
/// parse.
fn extracted(
    file: &SourceFile,
    named: &[u8],
    options: &CodeOptions,
    extractors: &ExtractorPool,
    also: Option<&crate::AlsoKeep>,
) -> Result<(CodeFacts, Option<KeptValue>), VerifyError> {
    let Some(language) = lemma_http::facts_language(&file.path) else {
        return Ok((lemma_http::CodeFacts::default(), None));
    };
    let parsed = extractors
        .with(|extractor| extractor.parse(language, &file.contents))
        .map_err(|source| VerifyError::Syntax { source })?
        .map_err(|source| lemma_http::CodeError::Parse {
            file: file.path.clone(),
            source,
        })?;
    let facts = lemma_http::facts_of(&file.path, &file.contents, options, &parsed);
    let more = also.and_then(|also| (also.0)(file, named, &parsed));
    Ok((facts, more))
}

/// The key a file's facts are kept under, in memory and between runs: the
/// build of Lemma, the path, the options (as their key text gives them)
/// and what names the contents ([`lemma_http::contents_key`]).
fn unit_key(build: &str, path: &str, options: &str, contents: &[u8]) -> String {
    let mut described = format!("{build}\0facts\0{path}\0{options}\0").into_bytes();
    described.extend_from_slice(contents);
    lemma_model::content_hash(&described)
}

/// The terms segment of the files `keys` name, each file's terms taken
/// from `fresh`, else from `stored`, else none.
/// The name a selection's latest terms segment is recorded under. What sets
/// a selection apart from the repository's others: its options, commit or
/// working directory, and the span of its files, which edits leave alone.
/// A clash only loses the head start a previous segment gives.
fn latest_segment_name(
    segment: &lemma_store::SegmentKey,
    files: &[ListedFile],
    options: &CodeOptions,
    commit: Option<&str>,
) -> String {
    let first = files.first().map_or("", |file| file.path.as_str());
    let last = files.last().map_or("", |file| file.path.as_str());
    let selection = format!("{options:?}\0{}\0{first}\0{last}", commit.is_some());
    crate::term_segments::latest_name(&segment.group, &selection)
}

fn term_segment(
    keys: &[String],
    stored: &BTreeMap<String, Vec<String>>,
    fresh: &BTreeMap<String, Vec<String>>,
) -> Vec<u8> {
    let none = Vec::new();
    let file_terms: Vec<&[String]> = keys
        .iter()
        .map(|key| {
            fresh
                .get(key)
                .or_else(|| stored.get(key))
                .unwrap_or(&none)
                .as_slice()
        })
        .collect();
    crate::term_segments::encode(&file_terms)
}

/// Files with their unit keys, and the contents read to key those Git
/// cannot vouch for.
type Keyed = (Vec<(ListedFile, String)>, BTreeMap<String, SourceFile>);

/// A parsed file's facts, their encoding when they should be kept, and
/// what else to keep from the same parse.
type ReadFacts = (CodeFacts, Option<Vec<u8>>, Option<KeptValue>);

/// A value to keep in the facts cache, under its key.
type KeptValue = (String, Vec<u8>);

/// A file to parse: its contents, its unit key, and the text naming its
/// contents.
type ToParse<'a> = (&'a SourceFile, &'a String, Vec<u8>);

/// Reads files' code facts, each once per run for the same contents and
/// options (a file a change leaves alone has one blob at both its
/// commits), and keeps them between runs when given a cache.
/// What a [`FactReader`] keeps between runs, for one build of Lemma:
/// each file's facts and terms as units, and each repository's terms as a
/// segment.
struct Kept {
    build: String,
    units: lemma_store::Cache,
    /// Where `units` is, for a thread reading it on its own.
    units_path: PathBuf,
    /// Segments being built and written, waited for when this is dropped.
    writing: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for Kept {
    fn drop(&mut self) {
        for writer in self.writing.drain(..) {
            // A writer only fails by panicking, which loses one segment.
            let _ = writer.join();
        }
    }
}

struct FactReader {
    extractors: ExtractorPool,
    /// What is kept between runs, when facts are kept.
    kept: Option<Kept>,
    /// What else to keep from each file parsed.
    also_keep: Option<crate::AlsoKeep>,
    /// Facts read in this run, by unit key.
    read: BTreeMap<String, Arc<CodeFacts>>,
    /// How working directories were read.
    readings: Readings,
    /// Units whose terms this run has sent to the cache, which its writer
    /// may not have stored yet.
    termed: BTreeSet<String>,
    /// How much was read, and how, for the log.
    counts: ReadCounts,
}

/// How much code a run read and where its facts came from, logged at the
/// end of extraction.
#[derive(Debug, Default)]
struct ReadCounts {
    /// Files whose facts came from the cache.
    kept: usize,
    /// Files parsed.
    parsed: usize,
    /// Consumer files listed, and of those chosen to read.
    consumer_files: usize,
    chosen_files: usize,
    /// Repositories whose consumer files were chosen from a terms segment,
    /// and those looked up file by file.
    segments_hit: usize,
    segments_missed: usize,
}

impl ReadCounts {
    fn log(&self) {
        log::info!(
            "read code: {} files' facts kept, {} parsed; {} of {} consumer files read",
            self.kept,
            self.parsed,
            self.chosen_files,
            self.consumer_files
        );
        if self.segments_hit + self.segments_missed > 0 {
            log::info!(
                "chose consumer files from {} kept terms segments, looked up {} repositories",
                self.segments_hit,
                self.segments_missed
            );
        }
    }
}

impl FactReader {
    /// A reader keeping facts in `cache`, if given. A cache that cannot be
    /// opened only means every file is parsed.
    fn new(cache: Option<crate::FactsCache>, also_keep: Option<crate::AlsoKeep>) -> Self {
        let kept = cache.and_then(|cache| {
            std::fs::create_dir_all(&cache.directory).ok()?;
            let units_path = cache.directory.join("index.ls");
            let units = lemma_store::Cache::open(&units_path).ok()?;
            Some(Kept {
                build: cache.build,
                units,
                units_path,
                writing: Vec::new(),
            })
        });
        Self {
            extractors: ExtractorPool::new(),
            kept,
            also_keep,
            read: BTreeMap::new(),
            readings: Readings::new(),
            termed: BTreeSet::new(),
            counts: ReadCounts::default(),
        }
    }

    /// The facts of `files` in `repository` at `commit` (the working
    /// directory when `None`), less test files and files no longer there,
    /// by path in `files`' order. A file is read from disk or Git only when
    /// its facts are not known by its blob: Git names files it can vouch
    /// for without their being read.
    fn read(
        &mut self,
        repository: &Path,
        commit: Option<&str>,
        files: &[ListedFile],
        options: &CodeOptions,
    ) -> Result<Vec<(String, Arc<CodeFacts>)>, VerifyError> {
        if commit.is_none() {
            let reading = (repository.to_owned(), format!("{options:?}"));
            self.readings.insert(reading, options.clone());
        }
        let (keyed, mut contents) = self.keyed(repository, commit, files, options)?;
        let unknown: Vec<(&ListedFile, &String)> = keyed
            .iter()
            .filter(|(_, key)| !self.read.contains_key(key))
            .map(|(file, key)| (file, key))
            .collect();
        let kept = self.kept_facts(&unknown);
        let to_read: Vec<String> = unknown
            .iter()
            .filter(|(file, key)| !kept.contains_key(*key) && !contents.contains_key(&file.path))
            .map(|(file, _)| file.path.clone())
            .collect();
        for file in lemma_http::read_listed(repository, commit, &to_read)? {
            contents.insert(file.path.clone(), file);
        }
        let to_parse: Vec<ToParse<'_>> = unknown
            .iter()
            .filter(|(_, key)| !kept.contains_key(*key))
            .filter_map(|(file, key)| {
                let source = contents.get(&file.path)?;
                let named = lemma_http::contents_key(file, Some(source))?;
                Some((source, *key, named))
            })
            .collect();
        let parsed = self.parse(&to_parse, options)?;
        self.counts.kept += kept.len();
        self.counts.parsed += parsed.len();
        self.read.extend(kept);
        self.read.extend(parsed);
        Ok(keyed
            .iter()
            .filter_map(|(file, key)| Some((file.path.clone(), Arc::clone(self.read.get(key)?))))
            .collect())
    }

    /// `files` less test files and files no longer there, each with its unit
    /// key, and the contents read to key the files Git cannot vouch for.
    fn keyed(
        &self,
        repository: &Path,
        commit: Option<&str>,
        files: &[ListedFile],
        options: &CodeOptions,
    ) -> Result<Keyed, VerifyError> {
        use rayon::prelude::*;
        let code: Vec<&ListedFile> = files
            .iter()
            .filter(|file| !lemma_http::is_test_file(&file.path))
            .collect();
        // A file Git has no blob for is named by its contents, so those are
        // read first.
        let unvouched: Vec<String> = code
            .iter()
            .filter(|file| file.blob.is_none())
            .map(|file| file.path.clone())
            .collect();
        let contents: BTreeMap<String, SourceFile> =
            lemma_http::read_listed(repository, commit, &unvouched)?
                .into_iter()
                .map(|file| (file.path.clone(), file))
                .collect();
        let build = self.kept.as_ref().map_or("", |kept| kept.build.as_str());
        let options_text = format!("{options:?}");
        // Keying is a digest per file, worth spreading over threads in a
        // large repository; the order is kept. A file gone between listing
        // and reading has no key.
        let keyed = code
            .into_par_iter()
            .filter_map(|file| {
                let named = lemma_http::contents_key(file, contents.get(&file.path))?;
                let key = unit_key(build, &file.path, &options_text, &named);
                Some((file.clone(), key))
            })
            .collect();
        Ok((keyed, contents))
    }

    /// The paths of those of `files` whose facts may write a call that one
    /// of `terms` names, or that re-export a module whole, found by their
    /// indexed terms without reading the others' facts. A file whose terms
    /// are not indexed yet is read and indexed now; without a cache every
    /// file is read.
    fn select(
        &mut self,
        (repository, commit): (&Path, Option<&str>),
        files: &[ListedFile],
        options: &CodeOptions,
        terms: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, VerifyError> {
        let (keyed, _) = self.keyed(repository, commit, files, options)?;
        let mut wanted = terms.clone();
        wanted.insert(crate::terms::REEXPORTS.to_owned());
        let keys: Vec<String> = keyed.iter().map(|(_, key)| key.clone()).collect();
        let segment = self
            .kept
            .as_ref()
            .map(|kept| crate::term_segments::key(&kept.build, repository, &keys));
        let place = (repository, commit);
        if let Some(found) = self.chosen_from_segment(segment.as_ref(), &wanted, &keyed, place) {
            return Ok(found);
        }
        let latest = segment
            .as_ref()
            .map(|segment| latest_segment_name(segment, files, options, commit));
        let (known, remaining) = self.known_before(segment.as_ref(), latest.as_deref(), &keys);
        let (indexed, hits) = self.indexed_and_hits(&remaining, &wanted);
        let is_chosen = |key: &String| match known.get(key) {
            Some(terms) => terms.iter().any(|term| wanted.contains(term)),
            None => indexed.contains(key) && hits.contains(key),
        };
        let mut chosen: BTreeSet<String> = keyed
            .iter()
            .filter(|(_, key)| is_chosen(key))
            .map(|(file, _)| file.path.clone())
            .collect();
        let unindexed: Vec<ListedFile> = keyed
            .iter()
            .filter(|(_, key)| !known.contains_key(key) && !indexed.contains(key))
            .map(|(file, _)| file.clone())
            .collect();
        let key_of: BTreeMap<&str, &String> = keyed
            .iter()
            .map(|(file, key)| (file.path.as_str(), key))
            .collect();
        let mut fresh: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (path, facts) in self.read(repository, commit, &unindexed, options)? {
            let file_terms = crate::terms::code_terms(&facts);
            if file_terms.iter().any(|term| wanted.contains(term)) {
                chosen.insert(path.clone());
            }
            if let Some(key) = key_of.get(path.as_str()) {
                fresh.insert((*key).clone(), file_terms);
            }
        }
        let backfill: Vec<(String, Vec<String>)> = fresh
            .iter()
            .filter(|(key, _)| self.termed.insert((*key).clone()))
            .map(|(key, terms)| (key.clone(), terms.clone()))
            .collect();
        if let Some(kept) = &mut self.kept {
            kept.units.put_terms_later(backfill);
        }
        // Every file's terms are known once each indexed file's are read
        // back, so the next run can skip the lookups above.
        let is_complete = fresh.len() == unindexed.len();
        if let (Some(segment), Some(latest), true) = (segment, latest, is_complete) {
            fresh.extend(known);
            self.put_term_segment((segment, latest), keys, indexed, fresh);
        }
        Ok(chosen)
    }

    /// The terms of those of `keys` the repository's previous segment, of
    /// nearly the same files, holds, and the keys left to look up: a unit
    /// key names the contents, so a shared key means the same terms.
    fn known_before(
        &self,
        segment: Option<&lemma_store::SegmentKey>,
        latest: Option<&str>,
        keys: &[String],
    ) -> (BTreeMap<String, Vec<String>>, Vec<String>) {
        let known = segment
            .zip(latest)
            .map(|(segment, latest)| self.previous_terms(&segment.group, latest, keys))
            .unwrap_or_default();
        let remaining: Vec<String> = keys
            .iter()
            .filter(|key| !known.contains_key(*key))
            .cloned()
            .collect();
        if !known.is_empty() {
            log::debug!(
                "{} files' terms from the previous segment; looking up {}",
                known.len(),
                remaining.len()
            );
        }
        (known, remaining)
    }

    /// The terms of those of `keys` the segment of `group` recorded as
    /// `latest` holds, by key; none when there is no such segment or it does
    /// not check, which only means looking those files up.
    fn previous_terms(
        &self,
        group: &str,
        latest: &str,
        keys: &[String],
    ) -> BTreeMap<String, Vec<String>> {
        let Some(kept) = &self.kept else {
            return BTreeMap::new();
        };
        let Ok(Some(record)) = kept.units.named(latest) else {
            return BTreeMap::new();
        };
        let Ok((inputs, previous_keys)) = crate::term_segments::decode_latest(&record) else {
            return BTreeMap::new();
        };
        let key = lemma_store::SegmentKey {
            group: group.to_owned(),
            inputs,
        };
        let Ok(Some(bytes)) = kept.units.segment(&key) else {
            return BTreeMap::new();
        };
        let Ok(by_file) = crate::term_segments::file_terms(&bytes, previous_keys.len()) else {
            return BTreeMap::new();
        };
        let wanted: std::collections::HashSet<&str> = keys.iter().map(String::as_str).collect();
        previous_keys
            .into_iter()
            .zip(by_file)
            .filter(|(key, _)| wanted.contains(key.as_str()))
            .collect()
    }

    /// The paths among `keyed` any of `wanted` indexes, from the terms
    /// segment under `key`; `None` when it is missing or does not check.
    fn chosen_from_segment(
        &mut self,
        key: Option<&lemma_store::SegmentKey>,
        wanted: &BTreeSet<String>,
        keyed: &[(ListedFile, String)],
        (repository, commit): (&Path, Option<&str>),
    ) -> Option<BTreeSet<String>> {
        let at = commit.unwrap_or("the working directory");
        let Some(found) = self.kept_term_files(key, wanted, keyed.len()) else {
            self.counts.segments_missed += 1;
            log::debug!(
                "{} at {at}: no kept terms segment; looking up {} files",
                repository.display(),
                keyed.len()
            );
            return None;
        };
        self.counts.segments_hit += 1;
        log::debug!(
            "{} at {at}: chose {} of {} files from a kept terms segment",
            repository.display(),
            found.len(),
            keyed.len()
        );
        Some(
            found
                .into_iter()
                .map(|position| keyed[position].0.path.clone())
                .collect(),
        )
    }

    /// Those of `keys` whose terms the cache holds, and those of them any
    /// of `wanted` indexes. A cache that cannot be read, in either lookup,
    /// only means reading every file: none counts as indexed.
    fn indexed_and_hits(
        &self,
        keys: &[String],
        wanted: &BTreeSet<String>,
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let Some(kept) = &self.kept else {
            return (BTreeSet::new(), BTreeSet::new());
        };
        let among: BTreeSet<String> = keys.iter().cloned().collect();
        let wanted: Vec<String> = wanted.iter().cloned().collect();
        match (
            kept.units.indexed(keys),
            kept.units.units_with(&wanted, &among),
        ) {
            (Ok(indexed), Ok(hits)) => (indexed, hits),
            _ => (BTreeSet::new(), BTreeSet::new()),
        }
    }

    /// The positions of files any of `wanted` indexes, from the terms
    /// segment under `key`; `None` when it is missing or does not check,
    /// which only means looking each file up.
    fn kept_term_files(
        &self,
        key: Option<&lemma_store::SegmentKey>,
        wanted: &BTreeSet<String>,
        file_count: usize,
    ) -> Option<BTreeSet<usize>> {
        let bytes = self.kept.as_ref()?.units.segment(key?).ok()??;
        crate::term_segments::files_with(&bytes, wanted, file_count).ok()
    }

    /// Keeps the terms segment of the files `keys` name, from the terms of
    /// those `indexed`, read back from the cache, and of the others in
    /// `fresh`, and records it under `latest` for the selection's next run. Built in the background: reading the indexed files' terms
    /// back takes a while in a large repository, and nothing in this run
    /// reads the segment. Keeping is best effort: a segment that cannot be
    /// built or written only means looking files up again next run.
    fn put_term_segment(
        &mut self,
        (segment, latest): (lemma_store::SegmentKey, String),
        keys: Vec<String>,
        indexed: BTreeSet<String>,
        fresh: BTreeMap<String, Vec<String>>,
    ) {
        let Some(kept) = &mut self.kept else {
            return;
        };
        let units_path = kept.units_path.clone();
        let writer = std::thread::Builder::new().spawn(move || {
            let Ok(mut units) = lemma_store::Cache::open(&units_path) else {
                return;
            };
            let indexed: Vec<String> = indexed.into_iter().collect();
            let Ok(stored) = units.terms_of(&indexed) else {
                return;
            };
            let bytes = term_segment(&keys, &stored, &fresh);
            units.put_segment_later(&segment, bytes);
            // The next run of nearly the same files starts from this one.
            let record = crate::term_segments::encode_latest(&segment.inputs, &keys);
            units.put_named_later(&latest, record);
        });
        kept.writing.extend(writer.ok());
    }

    /// The facts the cache keeps for `files`, decoded in parallel. A cache
    /// that cannot be read, or an entry that does not decode, only means
    /// parsing.
    fn kept_facts(&self, files: &[(&ListedFile, &String)]) -> BTreeMap<String, Arc<CodeFacts>> {
        let Some(Kept { units, .. }) = &self.kept else {
            return BTreeMap::new();
        };
        let keys: Vec<String> = files.iter().map(|(_, key)| (*key).clone()).collect();
        let decoded = units.get_decoded(&keys, |bytes| {
            serde_json::from_slice::<CodeFacts>(bytes).ok()
        });
        decoded
            .unwrap_or_default()
            .into_iter()
            .map(|(key, facts)| (key, Arc::new(facts)))
            .collect()
    }

    /// Parses `files` in parallel and keeps the new facts, by key. The
    /// results keep the files' order, so the first failure in that order
    /// is the one reported, whatever thread hit it.
    fn parse(
        &mut self,
        files: &[ToParse<'_>],
        options: &CodeOptions,
    ) -> Result<Vec<(String, Arc<CodeFacts>)>, VerifyError> {
        use rayon::prelude::*;
        let is_keeping = self.kept.is_some();
        let extractors = &self.extractors;
        let also = self.also_keep.as_ref().filter(|_| is_keeping);
        let read: Vec<Result<ReadFacts, VerifyError>> = files
            .par_iter()
            .with_min_len(8)
            .map(|(file, _, named)| {
                let (facts, more) = extracted(file, named, options, extractors, also)?;
                let encoded = is_keeping
                    .then(|| serde_json::to_vec(&facts).ok())
                    .flatten();
                Ok((facts, encoded, more))
            })
            .collect();
        let mut parsed = Vec::new();
        let mut new_units = Vec::new();
        let mut new_terms = Vec::new();
        for ((_, key, _), result) in files.iter().zip(read) {
            let (facts, encoded, more) = result?;
            new_units.extend(more);
            if let Some(encoded) = encoded {
                new_units.push(((*key).clone(), encoded));
                new_terms.push(((*key).clone(), crate::terms::code_terms(&facts)));
                self.termed.insert((*key).clone());
            }
            parsed.push(((*key).clone(), Arc::new(facts)));
        }
        if let Some(Kept { units, .. }) = &mut self.kept {
            units.put_later(new_units);
            units.put_terms_later(new_terms);
        }
        Ok(parsed)
    }
}

/// `GET /v1/users/{}`: how rules name an operation.
pub fn operation_key(method: &str, path: &str) -> String {
    format!("{method} {path}")
}

/// The last name in a field path: `hooks[].handler.action` → `action`.
fn leaf(field: &str) -> &str {
    field
        .rsplit('.')
        .next()
        .unwrap_or(field)
        .trim_end_matches("[]")
}

/// The field paths above a field path, nearest last: `hooks[].handler.action`
/// → `hooks`, `hooks[].handler`. An array's elements are not a field of
/// their own, so `hooks[]` is `hooks`.
fn fields_above(field: &str) -> Vec<&str> {
    field
        .match_indices('.')
        .map(|(dot, _)| field[..dot].trim_end_matches("[]"))
        .filter(|above| !above.is_empty())
        .collect()
}

/// The call name a client is assumed to use when the manifest gives none:
/// the `operationId` as written.
const DEFAULT_CALL_NAME: &str = "{operationId}";

/// A generated client's name for an operation, from a template naming its
/// `operationId` as written (`{operationId}`) or recased: `{camel}`
/// (`listUsers`), `{pascal}` (`ListUsers`) or `{snake}` (`list_users`).
/// Generators differ, so the manifest says which (`call_names`).
fn call_name(template: &str, operation_id: &str) -> String {
    let words = words(operation_id);
    let capitalized: Vec<String> = words.iter().map(|word| capitalize(word)).collect();
    let camel = match capitalized.split_first() {
        Some((first, rest)) => first.to_lowercase() + &rest.concat(),
        None => String::new(),
    };
    template
        .replace("{operationId}", operation_id)
        .replace("{camel}", &camel)
        .replace("{pascal}", &capitalized.concat())
        .replace("{snake}", &words.join("_"))
}

/// An identifier's words, split at `_`, `-`, `.`, spaces and lower-to-upper
/// case changes, in lower case: `get_pollExportJob` is `get poll export job`.
fn words(identifier: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut previous_lower = false;
    for character in identifier.chars() {
        if matches!(character, '_' | '-' | '.' | ' ') {
            words.extend((!current.is_empty()).then(|| std::mem::take(&mut current)));
            previous_lower = false;
            continue;
        }
        if character.is_uppercase() && previous_lower {
            words.push(std::mem::take(&mut current));
        }
        previous_lower = character.is_lowercase() || character.is_ascii_digit();
        current.extend(character.to_lowercase());
    }
    words.extend((!current.is_empty()).then_some(current));
    words
}

fn capitalize(word: &str) -> String {
    let mut characters = word.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_file(path: &str) -> Arc<SourceFile> {
        Arc::new(SourceFile {
            path: path.to_owned(),
            contents: String::new(),
        })
    }

    #[test]
    fn only_a_request_passed_a_value_makes_its_repository_worth_searching() {
        let request = |built_elsewhere: &[&str]| lemma_http::RequestArguments {
            line: 3,
            built_elsewhere: built_elsewhere
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
        };
        let file = |requests: Vec<lemma_http::RequestArguments>| {
            let facts = CodeFacts {
                request_arguments: requests,
                ..CodeFacts::default()
            };
            ("src/calls.ts".to_owned(), Arc::new(facts))
        };
        let written_out = [file(vec![request(&[])]), file(Vec::new())];
        let passed = [file(vec![request(&[])]), file(vec![request(&["body"])])];

        assert!(!any_passes_a_value(&written_out));
        assert!(any_passes_a_value(&passed));
    }

    #[test]
    fn a_patched_documents_operations_are_the_bases_with_the_patched_read_again() {
        let directory = tempfile::tempdir().unwrap();
        let body = |fields: &[&str]| {
            let properties: serde_json::Map<String, serde_json::Value> = fields
                .iter()
                .map(|field| ((*field).to_owned(), serde_json::json!({ "type": "string" })))
                .collect();
            serde_json::json!({ "content": { "application/json": { "schema": {
                "type": "object", "properties": properties, "required": fields
            } } } })
        };
        let document = |link: &[&str]| {
            serde_json::json!({ "paths": {
                "/v1/links/{id}": { "post": { "operationId": "link", "requestBody": body(link) } },
                "/v1/charges": { "post": { "operationId": "charge", "requestBody": body(&["amount"]) } }
            } })
        };
        let (base, head) = (document(&["id"]), document(&["id", "uuid"]));
        let (base_text, head_text) = (base.to_string(), head.to_string());
        document_operations("openapi.json", &base_text, Some(directory.path())).unwrap();

        let patched = BTreeSet::from(["POST /v1/links/{id}".to_owned()]);
        keep_patched_operations(directory.path(), (&base_text, &head_text), &head, &patched);
        let kept = directory
            .path()
            .join(format!("{}.json", operations_key(&head_text, false)));

        assert_eq!(
            read_kept_operations(&kept),
            Some(lemma_http::operations(&head))
        );
        assert_ne!(lemma_http::operations(&base), lemma_http::operations(&head));
    }

    #[test]
    fn kept_operations_read_back_as_parsed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("documents").join("key.json");
        let document = serde_json::json!({ "paths": { "/v1/charges": { "post": {
            "operationId": "createCharge",
            "parameters": [{ "name": "id", "in": "query", "required": true }],
            "requestBody": { "content": { "application/json": { "schema": {
                "type": "object", "required": ["amount"],
                "properties": { "amount": { "type": "integer" } }
            } } } },
            "responses": { "200": { "content": { "application/json": { "schema": {
                "type": "object", "properties": { "id": { "type": "string" } }
            } } } } }
        } } } });
        let operations = lemma_http::operations(&document);

        keep_operations(&path, &operations);
        let read = read_kept_operations(&path);

        assert_eq!(read, Some(operations));
    }

    #[test]
    fn a_change_to_some_paths_forgets_only_those_and_what_is_below_them() {
        let repository = PathBuf::from("/nonexistent/repository");
        let kept = |path: &str| (repository.clone(), path.to_owned());
        let mut memo = Memo::default();
        for path in ["src/a.ts", "src/gen/b.ts", "src/genesis.ts"] {
            memo.on_disk.insert(kept(path), read_file(path));
        }

        memo.forget_paths(&repository, &["src/gen".to_owned()]);

        assert!(memo.on_disk.contains_key(&kept("src/a.ts")));
        assert!(memo.on_disk.contains_key(&kept("src/genesis.ts")));
        assert!(!memo.on_disk.contains_key(&kept("src/gen/b.ts")));
    }

    #[test]
    fn a_spec_path_is_named_whole_or_as_a_prefix_and_the_rest() {
        let operation = |path: &str| ("GET".to_owned(), path.to_owned());
        let documents = [vec![
            operation("/v1/charges"),
            operation("/v1/charges/{}"),
            operation("/v1/refunds/{}"),
        ]];
        let written: BTreeSet<String> = ["/v1/charges", "/{}", "/v1"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        let named = named_spec_paths(&documents, &written);

        assert_eq!(
            named.into_iter().collect::<Vec<_>>(),
            ["/v1/charges", "/v1/charges/{}"]
        );
    }

    #[test]
    fn a_method_that_only_calls_the_one_issuing_its_request_is_named_as_it() {
        let source = "package rest\n\nfunc NewGetTaskRequest(server string, task string) (*http.Request, error) {\n\toperationPath := fmt.Sprintf(\"/v1/tasks/%s\", task)\n\tqueryURL, err := serverURL.Parse(operationPath)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\treturn http.NewRequest(\"GET\", queryURL.String(), nil)\n}\n\nfunc (c *Client) GetTask(ctx context.Context, task string) (*http.Response, error) {\n\treq, err := NewGetTaskRequest(c.Server, task)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\treturn c.Client.Do(req)\n}\n\nfunc (c *ClientWithResponses) GetTaskWithResponse(ctx context.Context, task string) (*GetTaskResponse, error) {\n\trsp, err := c.GetTask(ctx, task)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\treturn ParseGetTaskResponse(rsp)\n}\n";
        let options = CodeOptions {
            path_markers: vec!["/v1/".to_owned()],
            ..CodeOptions::default()
        };
        let facts = lemma_http::extract(
            "pkg/rest/gen.go",
            source,
            &options,
            &mut lemma_syntax::Extractor::new().unwrap(),
        )
        .unwrap();
        let issuing = client_methods("sdk", &facts);

        let calling = methods_calling(&issuing, &facts);

        let issued: Vec<&str> = issuing
            .iter()
            .map(|method| method.symbol.as_str())
            .collect();
        assert_eq!(issued, ["NewGetTaskRequest"]);
        let mut named: Vec<(&str, String)> = calling
            .iter()
            .map(|method| (method.symbol.as_str(), method.key()))
            .collect();
        named.sort();
        assert_eq!(named.len(), 2, "{named:?}");
        assert!(
            named
                .iter()
                .all(|(_, key)| key == "pkg/rest/gen.go:NewGetTaskRequest"),
            "{named:?}"
        );
        assert!(named[0].0.ends_with("GetTask"), "{named:?}");
        assert!(named[1].0.ends_with("GetTaskWithResponse"), "{named:?}");
    }

    #[test]
    fn a_parameter_is_placed_at_the_client_method_sending_its_operation() {
        let method = |http: &str, path: &str, line: u32| ClientMethod {
            client: "client".to_owned(),
            symbol: "SessionOptions.list".to_owned(),
            method: http.to_owned(),
            path: path.to_owned(),
            file: "resources/session_options.py".to_owned(),
            line,
            names: BTreeSet::new(),
            holder: None,
            accessors: BTreeSet::new(),
        };
        let get = method("GET", "/v3/session_options", 96);
        let post = method("POST", "/v3/session_options", 140);
        let methods = [&post, &get];

        let found: Vec<u32> = declaring_methods(&methods, "GET", "/v3/session_options")
            .map(|method| method.line)
            .collect();

        assert_eq!(found, [96]);
    }

    fn http_contracts() -> CompiledGrammar {
        crate::built_in_grammar().unwrap()
    }

    fn derive(grammar: &CompiledGrammar, relation: &str) -> Vec<Vec<String>> {
        let request = lemma_logic::Request::default();
        let derived = lemma_logic::evaluate(
            &lemma_logic::ReferenceEngine,
            &grammar.program,
            &grammar.facts,
            &request,
        )
        .unwrap();
        derived
            .rows(relation)
            .map(|row| {
                row.iter()
                    .map(|value| grammar.symbols.display(*value))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_run_asking_for_some_relations_writes_only_the_facts_they_rest_on() {
        let mut grammar = http_contracts();
        let outputs = ["operation".to_owned()];
        let mut writer = FactWriter::for_outputs(&mut grammar, &outputs);
        let operation = [
            Arg::Text("billing"),
            Arg::Text("GET /api/a"),
            Arg::Text("GET"),
            Arg::Text("/api/a"),
        ];
        let field = [
            Arg::Text("GET /api/a"),
            Arg::Text("name"),
            Arg::Text("name"),
        ];

        writer.add("operation", &["head"], &operation);
        writer.add("request_field", &["head"], &field);

        assert!(writer.wants("operation", "head"));
        assert!(!writer.wants("request_field", "head"));
        assert_eq!(writer.counts.get("operation"), Some(&1));
        assert_eq!(writer.counts.get("request_field"), None);
    }

    #[test]
    fn a_removed_operation_does_not_also_report_its_fields() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        let kept = [
            Arg::Text("billing"),
            Arg::Text("GET /api/a"),
            Arg::Text("GET"),
            Arg::Text("/api/a"),
        ];
        let gone = [
            Arg::Text("billing"),
            Arg::Text("POST /api/b"),
            Arg::Text("POST"),
            Arg::Text("/api/b"),
        ];
        writer.add("operation", &["base", "head"], &kept);
        writer.add("operation", &["base"], &gone);
        for op in ["GET /api/a", "POST /api/b"] {
            let field = [Arg::Text(op), Arg::Text("name"), Arg::Text("name")];
            writer.add("request_field", &["base"], &field);
        }

        let removed = derive(&grammar, "removed_request_field");

        assert_eq!(removed, [["GET /api/a", "name", "name"]]);
        assert_eq!(derive(&grammar, "removed_operation"), [["POST /api/b"]]);
    }

    #[test]
    fn sending_a_removed_field_is_an_error_only_where_unknown_fields_fail() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        for op in ["PATCH /api/strict", "PATCH /api/lenient"] {
            let path = op.split(' ').nth(1).unwrap();
            let operation = [
                Arg::Text("billing"),
                Arg::Text(op),
                Arg::Text("PATCH"),
                Arg::Text(path),
            ];
            writer.add("operation", &BOTH, &operation);
            let field = [Arg::Text(op), Arg::Text("old"), Arg::Text("old")];
            writer.add("request_field", &["base"], &field);
            let call = [
                Arg::Text("d:f::c"),
                Arg::Text("PATCH"),
                Arg::Text(path),
                Arg::Text("d:f"),
                Arg::Number(1),
            ];
            writer.add("calls_path", &BOTH, &call);
        }
        writer.add(
            "strict_request",
            &["head"],
            &[Arg::Text("PATCH /api/strict")],
        );
        writer.add("mentions", &BOTH, &[Arg::Text("d:f"), Arg::Text("old")]);
        writer.add("in_file", &BOTH, &[Arg::Text("d:f::c"), Arg::Text("d:f")]);

        let errors = derive(&grammar, "requirement:consumer_sends_rejected_field");
        let warnings = derive(&grammar, "requirement:consumer_uses_removed_request_field");

        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0][1], "PATCH /api/strict");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0][1], "PATCH /api/lenient");
    }

    #[test]
    fn strict_schemas_reach_routes_through_imports_and_unions() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        let route = |path, part, schema| {
            [
                Arg::Text("billing"),
                Arg::Text("POST"),
                Arg::Text(path),
                Arg::Text(part),
                Arg::Text("p:routes.ts"),
                Arg::Text(schema),
            ]
        };
        writer.add(
            "route_schema",
            &["head"],
            &route("/api/a", "body", "Imported"),
        );
        writer.add(
            "route_schema",
            &["head"],
            &route("/api/b", "body", "Either"),
        );
        writer.add("route_schema", &["head"], &route("/api/c", "body", "Mixed"));
        writer.add(
            "imports",
            &["head"],
            &[Arg::Text("p:routes.ts"), Arg::Text("p:_schemas.ts")],
        );
        writer.add(
            "strict_schema",
            &["head"],
            &[Arg::Text("p:_schemas.ts"), Arg::Text("Imported")],
        );
        for (union, member) in [
            ("Either", "Imported"),
            ("Mixed", "Imported"),
            ("Mixed", "*"),
        ] {
            writer.add(
                "union_member",
                &["head"],
                &[
                    Arg::Text("p:routes.ts"),
                    Arg::Text(union),
                    Arg::Text(member),
                ],
            );
        }

        let strict = derive(&grammar, "strict_route");

        let paths: Vec<&str> = strict.iter().map(|row| row[2].as_str()).collect();
        assert_eq!(paths, ["/api/a", "/api/b"]);
    }

    #[test]
    fn a_name_in_another_function_of_the_file_is_not_a_use() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        for (scope, name) in [
            ("d:f::caller", "own"),
            ("d:f::other", "elsewhere"),
            ("d:f", "shape"),
        ] {
            writer.add("mentions", &BOTH, &[Arg::Text(scope), Arg::Text(name)]);
            writer.add("in_file", &BOTH, &[Arg::Text(scope), Arg::Text("d:f")]);
        }

        let uses = derive(&grammar, "uses");

        let caller_uses: Vec<&str> = uses
            .iter()
            .filter(|row| row[0] == "d:f::caller")
            .map(|row| row[1].as_str())
            .collect();
        assert_eq!(caller_uses, ["own", "shape"]);
    }

    #[test]
    fn a_caller_sends_what_the_functions_it_calls_in_its_file_name() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        for (scope, name) in [
            ("d:f::Api.update", "build_body"),
            ("d:f::Api.build_body", "connection_id"),
            ("d:f::unrelated", "region"),
        ] {
            writer.add("mentions", &BOTH, &[Arg::Text(scope), Arg::Text(name)]);
            writer.add("in_file", &BOTH, &[Arg::Text(scope), Arg::Text("d:f")]);
        }
        writer.add(
            "calls_function",
            &BOTH,
            &[Arg::Text("d:f::Api.update"), Arg::Text("build_body")],
        );
        writer.add(
            "named",
            &BOTH,
            &[Arg::Text("d:f::Api.build_body"), Arg::Text("build_body")],
        );
        writer.add(
            "named",
            &BOTH,
            &[Arg::Text("d:f::unrelated"), Arg::Text("unrelated")],
        );

        let sends = derive(&grammar, "sends");

        let sent: Vec<&str> = sends
            .iter()
            .filter(|row| row[0] == "d:f::Api.update")
            .map(|row| row[1].as_str())
            .collect();
        assert_eq!(sent, ["build_body", "connection_id"]);
    }

    #[test]
    fn a_service_does_not_call_its_own_operations() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        for (service, path) in [("billing", "/v1/invoices"), ("users", "/v1/users")] {
            let op = format!("GET {path}");
            writer.add(
                "operation",
                &BOTH,
                &[
                    Arg::Text(service),
                    Arg::Text(&op),
                    Arg::Text("GET"),
                    Arg::Text(path),
                ],
            );
            let call = [
                Arg::Text("a:route.ts"),
                Arg::Text("GET"),
                Arg::Text(path),
                Arg::Text("a:route.ts"),
                Arg::Number(1),
            ];
            writer.add("calls_path", &BOTH, &call);
        }
        writer.add(
            "part_of_service",
            &BOTH,
            &[Arg::Text("a:route.ts"), Arg::Text("billing")],
        );

        let calls = derive(&grammar, "calls");

        let operations: Vec<&str> = calls.iter().map(|row| row[1].as_str()).collect();
        assert_eq!(operations, ["GET /v1/users"]);
    }

    #[test]
    fn only_new_calls_under_a_service_prefix_are_unserved() {
        let mut grammar = http_contracts();
        let mut writer = FactWriter::new(&mut grammar);
        let operation = [
            Arg::Text("billing"),
            Arg::Text("GET /v1/billing/a"),
            Arg::Text("GET"),
            Arg::Text("/v1/billing/a"),
        ];
        writer.add("operation", &BOTH, &operation);
        let call = |path| {
            [
                Arg::Text("d:f::c"),
                Arg::Text("GET"),
                Arg::Text(path),
                Arg::Text("d:f"),
                Arg::Number(3),
            ]
        };
        writer.add("calls_path", &BOTH, &call("/v1/billing/old"));
        for path in ["/v1/billing/old", "/v1/billing/new", "/v1/other/x"] {
            writer.add("calls_path", &["head"], &call(path));
        }
        for path in ["/v1/billing/old", "/v1/billing/new"] {
            writer.add(
                "addressed_to",
                &BOTH,
                &[Arg::Text(path), Arg::Text("billing")],
            );
        }

        let unserved = derive(&grammar, "unserved_call");

        assert_eq!(unserved, [["d:f::c", "GET", "/v1/billing/new", "d:f", "3"]]);
    }

    #[test]
    fn call_names_follow_the_template_a_generator_uses() {
        assert_eq!(
            call_name("{camel}", "get_pollExportJob"),
            "getPollExportJob"
        );
        assert_eq!(
            call_name("{pascal}.Invoke", "list-users"),
            "ListUsers.Invoke"
        );
        assert_eq!(call_name("{snake}", "ListUsersByOrg"), "list_users_by_org");
        assert_eq!(call_name("{operationId}", "users.list"), "users.list");
    }

    #[test]
    fn field_leaves_drop_containers_and_array_marks() {
        assert_eq!(leaf("hooks[].handler.action"), "action");
        assert_eq!(leaf("items[]"), "items");
    }

    #[test]
    fn the_fields_above_a_path_skip_array_elements() {
        assert_eq!(
            fields_above("hooks[].handler.action"),
            ["hooks", "hooks[].handler"]
        );
        assert_eq!(fields_above("team"), Vec::<&str>::new());
        assert_eq!(fields_above("[].id"), Vec::<&str>::new());
    }
}
