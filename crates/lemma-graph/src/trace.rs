//! Following a symbol's callers out of its repository: from the functions
//! that reach it, to the operations whose handlers are among them, to the
//! code in other repositories that calls those operations, and on up.
//!
//! The first step is given: the functions that reach the symbol in its own
//! repository, found by whoever asks (a language server, say). The rest is
//! inference over the system the workspace description composes, as
//! `lemma check` traces what a break affects.
//!
//! A trace can also go down: from the symbol and what it calls, to the
//! operations their code calls, to the code serving those in other
//! repositories, and on (see [`TracedSystem::descend`]). Both ways follow
//! the links descriptions declare as well as the calls inference finds: a
//! declared operation is served by its implementation, and a link is a call
//! from the client's.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lemma_logic::Engine;
use lemma_model::{GraphNode, Use};

use crate::GraphError;
use crate::address::Address;
use crate::affects::{self, Code, Walkable};
use crate::check::{self, CheckOptions, HEAD, Repo};
use crate::config::LemmaFile;
#[cfg(test)]
use crate::impact::LinkKind;
use crate::impact::{self, Affected, Link, Node, Start};
use crate::infer;
use crate::repos::resolve_commit;

/// A function already known to reach the traced symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    /// Its node id in the caller's graph.
    pub node: String,
    /// Its file, relative to the root of the index it came from.
    pub file: String,
    /// Its first line, counting from 1.
    pub line: u32,
    /// Its qualified name: a class is traced through its methods.
    pub name: String,
}

/// What a trace through the system adds to a graph: operations and code in
/// other repositories, and who uses whom among them and the reached
/// functions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemTrace {
    /// New nodes: operations and calling code.
    pub nodes: Vec<GraphNode>,
    /// Use relationships, from the reached functions' node ids and the new
    /// nodes' ids.
    pub relationships: Vec<Use>,
    /// What could not be traced, and why.
    pub notes: Vec<String>,
}

impl SystemTrace {
    /// The trace cut after `calls` calls from other code: following uses
    /// outward from `starts`, the reached functions, a `call` relationship
    /// (code calling an operation) is the only one that crosses into other
    /// code. With 1, the trace ends at the code calling the operations the
    /// starts' handlers serve, instead of climbing through that code to
    /// its own operations and their callers, and on.
    #[must_use]
    pub fn within_calls(self, starts: &BTreeSet<String>, calls: usize) -> SystemTrace {
        let mut crossed: BTreeMap<String, usize> =
            starts.iter().map(|start| (start.clone(), 0)).collect();
        let mut pending: Vec<String> = starts.iter().cloned().collect();
        let mut kept = Vec::new();
        while let Some(used) = pending.pop() {
            let at = crossed[&used];
            let incoming = self
                .relationships
                .iter()
                .filter(|relationship| relationship.to == used)
                .filter_map(|relationship| Some((relationship, step(relationship, at, calls)?)));
            for (relationship, next) in incoming {
                kept.push(relationship.clone());
                reach(&mut crossed, &mut pending, &relationship.from, next);
            }
        }
        lemma_model::dedup_uses(&mut kept);
        let used: BTreeSet<&str> = kept
            .iter()
            .flat_map(|relationship| [relationship.from.as_str(), relationship.to.as_str()])
            .collect();
        let nodes = self
            .nodes
            .into_iter()
            .filter(|node| used.contains(node.id.as_str()))
            .collect();
        SystemTrace {
            nodes,
            relationships: kept,
            notes: self.notes,
        }
    }
}

/// Records that `node` is reached having crossed `crossed_calls` calls,
/// and queues it to follow, when no shorter way to it is known.
fn reach(
    crossed: &mut BTreeMap<String, usize>,
    pending: &mut Vec<String>,
    node: &str,
    crossed_calls: usize,
) {
    let is_closer = crossed.get(node).is_none_or(|known| crossed_calls < *known);
    if is_closer {
        crossed.insert(node.to_owned(), crossed_calls);
        pending.push(node.to_owned());
    }
}

/// How many calls from other code a trace has crossed after following
/// `relationship` from a node `at` that many, or `None` past `calls`. Code
/// reached through its call at the last allowed hop is shown, but nothing
/// is followed through it.
fn step(relationship: &Use, at: usize, calls: usize) -> Option<usize> {
    if relationship.source == "call" {
        return (at < calls).then_some(at + 1);
    }
    (at < calls).then_some(at)
}

/// Where a descent starts.
#[derive(Debug, Clone, Copy)]
pub struct DescentStart<'a> {
    /// The root of the index the functions are in.
    pub index_root: &'a Path,
    /// The traced symbol, and what it calls in its repository.
    pub reached: &'a [Reached],
    /// How many operations to cross.
    pub across: usize,
}

/// Where a trace keeps what it reads between runs.
pub struct TraceCaches<'a> {
    /// Clones of `git` sources and worktrees.
    pub clones: &'a Path,
    /// Facts read from code, as `lemma check` keeps them; read afresh
    /// without.
    pub facts: Option<&'a lemma_verify::FactsCache>,
    /// What a long-lived process keeps of the workspace's repositories
    /// between traces, dropping what changed; everything is read without.
    pub warm: Option<&'a Arc<crate::Warm>>,
}

/// How a trace reads the system: at the head, all consumer code, no change.
fn trace_options(caches: &TraceCaches<'_>) -> CheckOptions {
    CheckOptions {
        pins: BTreeMap::new(),
        change: None,
        level: None,
        cache: caches.clones.to_path_buf(),
        // A trace answers a query, which must not start a clone.
        cloning: crate::repos::Cloning::Forbidden,
        explain: false,
        relations: Vec::new(),
        facts_cache: None,
        evaluation: lemma_verify::Evaluation::Full,
        list_links: false,
        run_checkers: true,
        runs_base_checkers: false,
        evaluates_behaviors: true,
        select: None,
        warm: caches.warm.cloned(),
        environment: None,
        runtime: None,
    }
}

/// Traces from `reached`, functions in the repository indexed at
/// `index_root`, through the system `workspace` composes. Inference rules
/// are evaluated with `engine`; clones, worktrees and facts read from code
/// are kept in `caches`.
pub fn trace_through_system<E: Engine>(
    workspace: &Path,
    index_root: &Path,
    reached: &[Reached],
    caches: &TraceCaches<'_>,
    engine: &E,
) -> Result<SystemTrace, GraphError> {
    TracedSystem::read(workspace, caches, engine)?.trace(index_root, reached, caches, engine)
}

/// A system as traces read it: its repositories, what inference found in
/// them, and the functions and calls traces have fetched so far. Traces
/// from different symbols share all of it, so a long-lived process keeps
/// one for as long as nothing the system is made of changes, and reads it
/// again when something does.
pub struct TracedSystem {
    workspace: PathBuf,
    repos: BTreeMap<String, Repo>,
    walkable: Walkable,
    routes: Vec<impact::Route>,
    /// Calls fetched for the operations traces reached.
    known: affects::KnownCalls,
    /// Calls the links descriptions declare stand for: from each client
    /// operation's implementation to the operation it links to.
    declared_calls: Vec<impact::Call>,
    /// The service serving each operation, declared ones among them.
    services: BTreeMap<String, String>,
    /// The functions of the repositories traces reached, indexed.
    tracing: impact::Tracing,
}

impl TracedSystem {
    /// Reads the system `workspace` composes, at the head: its
    /// descriptions, and the routes and operations inference finds.
    pub fn read<E: Engine>(
        workspace: &Path,
        caches: &TraceCaches<'_>,
        engine: &E,
    ) -> Result<Self, GraphError> {
        let repos = check::load(workspace, &trace_options(caches))?;
        let warm = verification_reads(caches);
        let listings = warm.listings();
        let reads = check::VerificationReads {
            facts: caches.facts,
            listings: &listings,
            warm: Some(&warm),
        };
        let walkable = current_inference(&repos, engine, &reads)?;
        let mut routes = affects::read_routes(&walkable.routes, &repos)?;
        let declared = declared_operations(&repos);
        let declared_calls = declared_calls(&repos, &declared)?;
        let mut services = walkable.services.clone();
        for operation in &declared {
            services.insert(
                operation.route.operation.clone(),
                operation.route.service.clone(),
            );
        }
        routes.extend(
            declared
                .into_iter()
                .filter(|operation| !operation.is_client)
                .map(|operation| operation.route),
        );
        Ok(Self {
            workspace: workspace.to_path_buf(),
            repos,
            walkable,
            routes,
            known: affects::KnownCalls::default(),
            declared_calls,
            services,
            tracing: impact::Tracing::default(),
        })
    }

    /// Traces from `reached`, functions in the repository indexed at
    /// `index_root`. What it fetches stays for the next trace. After an
    /// error the system holds what the failed read left, and must be read
    /// again rather than traced further.
    pub fn trace<E: Engine>(
        &mut self,
        index_root: &Path,
        reached: &[Reached],
        caches: &TraceCaches<'_>,
        engine: &E,
    ) -> Result<SystemTrace, GraphError> {
        let Some((repository, offset)) = owning_repository(&self.repos, index_root) else {
            let note = format!(
                "{} is not inside any repository {} composes",
                index_root.display(),
                self.workspace.display()
            );
            return Ok(SystemTrace {
                notes: vec![note],
                ..SystemTrace::default()
            });
        };
        let start = Start::Reached {
            repository,
            functions: given(reached, &offset),
        };
        let links = self.links_from(&start, caches, engine)?;
        Ok(to_graph(&links, &reached_ids(reached, &offset), &offset))
    }

    /// Descends from `from`'s functions (the traced symbol and what it
    /// calls in its repository): to the operations their code calls, the
    /// code serving those, and on, crossing at most `from.across`
    /// operations. Asks once for every call the system
    /// makes, which a long-lived process keeps for the next descent.
    pub fn descend<E: Engine>(
        &mut self,
        from: &DescentStart<'_>,
        caches: &TraceCaches<'_>,
        engine: &E,
    ) -> Result<SystemTrace, GraphError> {
        let DescentStart {
            index_root,
            reached,
            across,
        } = *from;
        let Some((repository, offset)) = owning_repository(&self.repos, index_root) else {
            let note = format!(
                "{} is not inside any repository {} composes",
                index_root.display(),
                self.workspace.display()
            );
            return Ok(SystemTrace {
                notes: vec![note],
                ..SystemTrace::default()
            });
        };
        let start = Start::Reached {
            repository,
            functions: given(reached, &offset),
        };
        let calls = self.every_call(caches, engine)?;
        let reading = affects::CodeReading {
            facts: caches.facts,
            listings: &verification_reads(caches).listings(),
        };
        let mut code = Code::new(&self.repos, &reading);
        let mut functions = |name: &str| code.functions(name);
        let descending = impact::Descending {
            routes: &self.routes,
            calls: &calls,
            services: &self.services,
            across,
        };
        let links = impact::descend_links(&mut self.tracing, &start, &mut functions, &descending);
        if let Some(error) = code.into_failure() {
            return Err(error);
        }
        Ok(to_graph(&links, &reached_ids(reached, &offset), &offset))
    }

    /// Every call the system's code makes: inference's, fetched for every
    /// operation the first time, and the declared links'.
    fn every_call<E: Engine>(
        &mut self,
        caches: &TraceCaches<'_>,
        engine: &E,
    ) -> Result<Vec<impact::Call>, GraphError> {
        let warm = verification_reads(caches);
        let listings = warm.listings();
        let reads = check::VerificationReads {
            facts: caches.facts,
            listings: &listings,
            warm: Some(&warm),
        };
        let walkable = &self.walkable;
        let mut fetch = |operations: &BTreeSet<String>| {
            check::fetch_calls(walkable.partial.as_ref(), operations, engine, &reads)
        };
        let mut source = affects::CallSource {
            walkable,
            fetch: &mut fetch,
        };
        let operations: BTreeSet<String> = walkable.services.keys().cloned().collect();
        let mut calls = self.known.of(&operations, &mut source);
        if let Some(error) = self.known.failure.take() {
            return Err(error);
        }
        calls.extend(self.declared_calls.iter().cloned());
        Ok(calls)
    }
}

/// The reached functions as a trace is given them, their files relative to
/// the repository root.
fn given(reached: &[Reached], offset: &str) -> Vec<impact::Given> {
    reached
        .iter()
        .map(|function| impact::Given {
            file: join(offset, &function.file),
            line: function.line,
            name: function.name.clone(),
        })
        .collect()
}

/// The node ids the asker's graph gave the reached functions, which links
/// to them keep.
#[derive(Debug, Default)]
struct ReachedIds<'a> {
    /// By file in the repository and first line.
    by_line: BTreeMap<(String, u32), &'a str>,
    /// By file and qualified name, for a class: a trace reads it as its
    /// methods, which then stand for it.
    by_name: BTreeMap<(String, String), &'a str>,
}

impl<'a> ReachedIds<'a> {
    /// The id of the reached function at `file` and `line`, or of the
    /// reached class whose method `name` is.
    fn of(&self, file: &str, line: u32, name: &str) -> Option<&'a str> {
        if let Some(id) = self.by_line.get(&(file.to_owned(), line)) {
            return Some(id);
        }
        let (class, _) = name.rsplit_once('.')?;
        self.by_name
            .get(&(file.to_owned(), class.to_owned()))
            .copied()
    }
}

fn reached_ids<'a>(reached: &'a [Reached], offset: &str) -> ReachedIds<'a> {
    let mut ids = ReachedIds::default();
    for function in reached {
        let file = join(offset, &function.file);
        let id = function.node.as_str();
        ids.by_line.insert((file.clone(), function.line), id);
        ids.by_name.insert((file, function.name.clone()), id);
    }
    ids
}

impl TracedSystem {
    /// The links a trace from `start` follows, fetching the functions and
    /// calls no earlier trace did.
    fn links_from<E: Engine>(
        &mut self,
        start: &Start,
        caches: &TraceCaches<'_>,
        engine: &E,
    ) -> Result<Vec<Link>, GraphError> {
        // Calls fetched as the trace goes share inference's reads.
        let warm = verification_reads(caches);
        let listings = warm.listings();
        let reads = check::VerificationReads {
            facts: caches.facts,
            listings: &listings,
            warm: Some(&warm),
        };
        let reading = affects::CodeReading {
            facts: caches.facts,
            listings: &listings,
        };
        let walkable = &self.walkable;
        let mut code = Code::new(&self.repos, &reading);
        let mut functions = |name: &str| code.functions(name);
        let mut fetch = |operations: &BTreeSet<String>| {
            check::fetch_calls(walkable.partial.as_ref(), operations, engine, &reads)
        };
        let mut source = affects::CallSource {
            walkable,
            fetch: &mut fetch,
        };
        let known = &mut self.known;
        let declared = &self.declared_calls;
        let mut calls = |operations: &BTreeSet<String>| {
            let mut found = known.of(operations, &mut source);
            let linked = declared
                .iter()
                .filter(|call| operations.contains(&call.operation));
            found.extend(linked.cloned());
            found
        };
        let (_, links) = impact::trace_links(
            &mut self.tracing,
            start,
            &mut functions,
            &self.routes,
            &mut calls,
        );
        if let Some(error) = self.known.failure.take().or_else(|| code.into_failure()) {
            return Err(error);
        }
        Ok(links)
    }
}

/// An operation a description declares by name, as the route serving it:
/// its implementation is its handler, and its address is its name.
struct DeclaredOperation {
    route: impact::Route,
    /// Whether its service calls it rather than serves it.
    is_client: bool,
}

/// Every operation the repositories' descriptions declare, at the head.
fn declared_operations(repos: &BTreeMap<String, Repo>) -> Vec<DeclaredOperation> {
    repos
        .iter()
        .flat_map(|(repository, repo)| {
            repo.files[HEAD]
                .services
                .iter()
                .filter(|(service, _)| !service.starts_with('#'))
                .flat_map(move |(service, described)| {
                    declared_in(repository, service, &described.exports.operations)
                })
        })
        .collect()
}

/// The operations one service declares, each with code (`file:Symbol`).
fn declared_in(
    repository: &str,
    service: &str,
    operations: &BTreeMap<String, crate::config::Operation>,
) -> Vec<DeclaredOperation> {
    operations
        .iter()
        .filter_map(|(name, operation)| {
            let (file, implementation) = operation.path.split_once(':')?;
            // Addresses as declared links name them, every end with its
            // repository.
            let address = Address {
                repository: Some(repository.to_owned()),
                service: service.to_owned(),
                operation: name.clone(),
            };
            Some(DeclaredOperation {
                route: impact::Route {
                    repository: repository.to_owned(),
                    operation: address.to_string(),
                    service: format!("{repository}:{service}"),
                    file: file.to_owned(),
                    line: 0,
                    handler_names: Vec::new(),
                    template: None,
                    source: Arc::from(""),
                    inline_mentions: None,
                    passed_to_helper: false,
                    implementation: Some(implementation.to_owned()),
                },
                is_client: operation.is_client,
            })
        })
        .collect()
}

/// Each declared link as a call: from its client operation's implementation
/// to the operation it links to. A link whose client operation is not
/// declared with code is left out.
fn declared_calls(
    repos: &BTreeMap<String, Repo>,
    declared: &[DeclaredOperation],
) -> Result<Vec<impact::Call>, GraphError> {
    let clients: BTreeMap<&str, &impact::Route> = declared
        .iter()
        .filter(|operation| operation.is_client)
        .map(|operation| (operation.route.operation.as_str(), &operation.route))
        .collect();
    let links = check::collect_links(repos)?;
    Ok(links
        .iter()
        .filter_map(|link| {
            let client = clients.get(link.caller.to_string().as_str())?;
            Some(impact::Call {
                repository: client.repository.clone(),
                file: client.file.clone(),
                function: client.implementation.clone(),
                operation: link.provider.to_string(),
            })
        })
        .collect())
}

/// What verification keeps of its reads: a long-lived process's, shared by
/// its traces, or a new one for this trace's inference and fetches alone.
fn verification_reads(caches: &TraceCaches<'_>) -> Arc<lemma_verify::Warm> {
    caches.warm.map_or_else(Arc::default, |warm| warm.verify())
}

/// The repository whose clone contains `index_root`, and where the index
/// root is inside it (`""` for the root itself). The deepest clone wins.
fn owning_repository(
    repos: &BTreeMap<String, Repo>,
    index_root: &Path,
) -> Option<(String, String)> {
    let index_root = std::fs::canonicalize(index_root).unwrap_or_else(|_| index_root.to_path_buf());
    repos
        .iter()
        .filter_map(|(name, repo)| {
            let root = &repo.checkouts[HEAD].root;
            let inside = index_root.strip_prefix(root).ok()?;
            Some((root.components().count(), name, inside.to_path_buf()))
        })
        .max_by_key(|(depth, _, _)| *depth)
        .map(|(_, name, inside)| (name.clone(), path_text(&inside)))
}

fn path_text(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// `file` (relative to the index root) relative to the repository root.
fn join(offset: &str, file: &str) -> String {
    if offset.is_empty() {
        return file.to_owned();
    }
    format!("{offset}/{file}")
}

/// Inference over the system as it is now: the routes every repository's
/// code shows, and how to ask for the calls of each operation a trace
/// reaches, reading only the code that may make them. One repository is
/// named as changed, at the same commit before and after, because
/// inference reads a change; a pinned one is preferred, so working
/// directories are read as they are.
fn current_inference<E: Engine>(
    repos: &BTreeMap<String, Repo>,
    engine: &E,
    reads: &check::VerificationReads<'_>,
) -> Result<Walkable, GraphError> {
    let files = repos
        .values()
        .map(check::inference_file)
        .collect::<Result<Vec<LemmaFile>, GraphError>>()?;
    let sources: Vec<infer::Source<'_>> = repos
        .iter()
        .zip(&files)
        .map(|((name, repo), file)| infer::Source {
            name,
            root: &repo.checkouts[HEAD].root,
            commit: repo.checkouts[HEAD].commit.as_deref(),
            file,
        })
        .collect();
    let mut candidates: Vec<(&String, &Repo)> = repos.iter().collect();
    candidates.sort_by_key(|(_, repo)| repo.checkouts[HEAD].commit.is_none());
    for (name, repo) in candidates {
        let checkout = &repo.checkouts[HEAD];
        let commit = match &checkout.commit {
            Some(commit) => commit.clone(),
            None => match resolve_commit(&checkout.root, "HEAD") {
                Ok(commit) => commit,
                Err(_) => continue,
            },
        };
        let changed = infer::Changed {
            name,
            base: &commit,
            head: Some(&commit),
        };
        let Some(inferred) = infer::manifest(&sources, &changed) else {
            continue;
        };
        let options = lemma_verify::Options {
            explain: false,
            relations: affects::TRACED_RELATIONS.map(str::to_owned).to_vec(),
            facts_cache: reads.facts.cloned(),
            evaluation: lemma_verify::Evaluation::Demand,
            warm: reads.warm.cloned(),
            also_keep: None,
        };
        // The calls of no operation: routes and operations, with calls
        // fetched as the trace reaches their operations.
        let report = lemma_verify::calls_of(
            &inferred.manifest,
            engine,
            &options,
            reads.listings,
            &BTreeSet::new(),
        )
        .map_err(|source| GraphError::Inference { source })?;
        let mut walkable = affects::walkable(&report.relations, &inferred.repositories);
        walkable.partial = report.covered.map(|covered| affects::PartialCalls {
            covered: covered.into_iter().collect(),
            manifest: inferred.manifest.clone(),
            owners: inferred.repositories.clone(),
        });
        return Ok(walkable);
    }
    Ok(Walkable::default())
}

/// The links as graph nodes and relationships. A reached function keeps
/// the id it has in the caller's graph.
fn to_graph(links: &[Link], reached: &ReachedIds<'_>, offset: &str) -> SystemTrace {
    let mut trace = SystemTrace::default();
    for link in links {
        let from = node_id(&link.user, reached, offset, &mut trace);
        let to = node_id(&link.used, reached, offset, &mut trace);
        trace.relationships.push(Use {
            from,
            to,
            source: link.kind.as_str().to_owned(),
        });
    }
    lemma_model::dedup_uses(&mut trace.relationships);
    trace
}

/// A link's node as a graph node id, adding the node if it is new.
fn node_id(node: &Node, reached: &ReachedIds<'_>, offset: &str, trace: &mut SystemTrace) -> String {
    let graph_node = match node {
        Node::Function {
            file, line, name, ..
        } => {
            if let Some(id) = reached.of(file, *line, name) {
                return id.to_owned();
            }
            function_node(node, offset)
        }
        Node::Affected(affected) => affected_node(affected),
        Node::Code {
            repository,
            file,
            line,
            name,
            kind,
        } => code_node(repository, file, *line, name, kind),
    };
    let id = graph_node.id.clone();
    if !trace.nodes.iter().any(|existing| existing.id == id) {
        trace.nodes.push(graph_node);
    }
    id
}

/// A function found on the way to a route's handler, with its path
/// relative to the index root, as the graph's other functions are.
fn function_node(node: &Node, offset: &str) -> GraphNode {
    let Node::Function {
        file,
        line,
        name,
        kind,
    } = node
    else {
        unreachable!("function_node is called with functions only");
    };
    let relative = file
        .strip_prefix(offset)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|_| !offset.is_empty())
        .unwrap_or(file);
    // A file's top-level code has no name of its own: named as a symbol
    // graph names a use at the top of a file.
    let label = if kind.is_empty() {
        format!("{relative} (top level)")
    } else {
        name.clone()
    };
    GraphNode {
        id: format!("function:{file}:{line}"),
        label,
        kind: if kind.is_empty() { "code" } else { kind }.to_owned(),
        path: Some(relative.to_owned()),
        line: Some(*line),
    }
}

/// A function in another repository, reached going down. Its id is the one
/// calling code found there gets, so the two meet in one node.
fn code_node(repository: &str, file: &str, line: u32, name: &str, kind: &str) -> GraphNode {
    let (label, location) = if kind.is_empty() {
        (format!("{file} (top level)"), file.to_owned())
    } else {
        (name.to_owned(), format!("{file}::{name}"))
    };
    GraphNode {
        id: format!("code:{repository}:{location}"),
        label,
        kind: if kind.is_empty() { "code" } else { kind }.to_owned(),
        path: Some(format!("{repository}:{file}")),
        line: Some(line),
    }
}

fn affected_node(affected: &Affected) -> GraphNode {
    match affected {
        Affected::Operation { service, operation } => GraphNode {
            id: format!("operation:{service} {operation}"),
            label: operation.clone(),
            kind: "operation".to_owned(),
            path: Some(service.clone()),
            line: None,
        },
        Affected::Caller {
            repository,
            location,
            ..
        } => {
            let (file, function) = location
                .split_once("::")
                .map_or((location.as_str(), None), |(file, function)| {
                    (file, Some(function))
                });
            GraphNode {
                id: format!("code:{repository}:{location}"),
                label: function.unwrap_or(file).to_owned(),
                // Code found by the requests it sends: what kind of
                // definition it is was not read.
                kind: if function.is_some() { "caller" } else { "file" }.to_owned(),
                path: Some(format!("{repository}:{file}")),
                line: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_become_relationships_between_reached_and_new_nodes() {
        let operation = Affected::Operation {
            service: "#billing:api".to_owned(),
            operation: "POST /v1/charges".to_owned(),
        };
        let caller = Affected::Caller {
            repository: "#web".to_owned(),
            location: "src/pay.ts::Checkout.pay".to_owned(),
            operation: "POST /v1/charges".to_owned(),
        };
        let links = [
            Link {
                user: Node::Affected(operation.clone()),
                used: Node::Function {
                    file: "api/charges.go".to_owned(),
                    line: 12,
                    name: "Charges.Create".to_owned(),
                    kind: "method".to_owned(),
                },
                kind: LinkKind::Route,
            },
            Link {
                user: Node::Affected(caller),
                used: Node::Affected(operation),
                kind: LinkKind::Call,
            },
        ];
        let reached = ReachedIds {
            by_line: BTreeMap::from([(("api/charges.go".to_owned(), 12), "symbol:7")]),
            by_name: BTreeMap::new(),
        };

        let trace = to_graph(&links, &reached, "");

        let pairs: Vec<(&str, &str)> = trace
            .relationships
            .iter()
            .map(|relationship| (relationship.from.as_str(), relationship.to.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                (
                    "code:#web:src/pay.ts::Checkout.pay",
                    "operation:#billing:api POST /v1/charges"
                ),
                ("operation:#billing:api POST /v1/charges", "symbol:7"),
            ]
        );
        assert_eq!(trace.nodes[1].label, "Checkout.pay");
        assert_eq!(trace.nodes[1].path.as_deref(), Some("#web:src/pay.ts"));
    }

    fn uses(pairs: &[(&str, &str, &str)]) -> Vec<Use> {
        pairs
            .iter()
            .map(|(from, to, source)| Use {
                from: (*from).to_owned(),
                to: (*to).to_owned(),
                source: (*source).to_owned(),
            })
            .collect()
    }

    #[test]
    fn a_trace_ends_at_the_code_calling_the_first_operations() {
        let relationships = uses(&[
            ("function:handler", "symbol:1", "name"),
            ("operation:execute", "function:handler", "route"),
            ("code:gateway:run", "operation:execute", "call"),
            ("function:gateway:route_handler", "code:gateway:run", "name"),
            (
                "operation:gateway route",
                "function:gateway:route_handler",
                "route",
            ),
            ("code:dashboard:page", "operation:gateway route", "call"),
        ]);
        let ids = [
            "function:handler",
            "operation:execute",
            "code:gateway:run",
            "function:gateway:route_handler",
            "operation:gateway route",
            "code:dashboard:page",
        ];
        let trace = SystemTrace {
            nodes: ids
                .iter()
                .map(|id| GraphNode {
                    id: (*id).to_owned(),
                    label: (*id).to_owned(),
                    kind: "code".to_owned(),
                    path: None,
                    line: None,
                })
                .collect(),
            relationships,
            notes: Vec::new(),
        };
        let starts = BTreeSet::from(["symbol:1".to_owned()]);

        let first = trace.clone().within_calls(&starts, 1);
        let second = trace.within_calls(&starts, 2);

        let froms = |trace: &SystemTrace| -> Vec<String> {
            trace
                .relationships
                .iter()
                .map(|relationship| relationship.from.clone())
                .collect()
        };
        assert_eq!(
            froms(&first),
            ["code:gateway:run", "function:handler", "operation:execute"]
        );
        assert_eq!(first.nodes.len(), 3);
        assert_eq!(froms(&second).len(), 6);
    }

    #[test]
    fn the_top_level_code_of_a_file_is_labelled_by_the_file() {
        let top_level = Node::Function {
            file: "services/api/routes.ts".to_owned(),
            line: 0,
            name: String::new(),
            kind: String::new(),
        };

        let node = function_node(&top_level, "services");

        assert_eq!(node.label, "api/routes.ts (top level)");
        assert_eq!(node.kind, "code");
    }

    #[test]
    fn files_in_an_index_below_the_repository_root_are_prefixed() {
        assert_eq!(join("", "src/a.rs"), "src/a.rs");
        assert_eq!(join("crates", "lemma/src/a.rs"), "crates/lemma/src/a.rs");
    }
}
