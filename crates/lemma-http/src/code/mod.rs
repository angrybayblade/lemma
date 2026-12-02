//! HTTP facts in TypeScript, JavaScript, Python, Go and Rust source, read
//! with Tree-sitter.
//!
//! The extractor reports what the code says, not what it means: an object
//! with `method` and `path` is an operation declaration in a service, an
//! operation table in a generated client and a request descriptor in a
//! consumer. The caller interprets it by the repository's role.

mod based;
mod fetch;
mod given;
mod go;
mod held;
mod joined;
mod nesting;
mod registration;
mod relative;
mod results;
mod routers;
mod rust;
mod zod;

use std::collections::{BTreeMap, BTreeSet};

pub use given::RequestArguments;
pub use held::HeldClass;
pub use relative::UnreadRequest;
pub use results::ResultRead;
pub use zod::{SchemaUnion, SchemaUse};

use lemma_model::{Language, SymbolKind};
use lemma_syntax::Extractor;
use tree_sitter::Node;

use crate::paths::{
    Base, canonical_method, canonical_path, canonical_route, has_marker, method_before_path,
};

/// Where in the code a fact was found.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Location {
    /// File path, relative to the repository root.
    pub file: String,
    /// Line, counting from 1.
    pub line: u32,
    /// The innermost definition containing it, by qualified name.
    pub symbol: Option<String>,
    /// The innermost function or method containing it, by qualified name;
    /// `None` outside functions, as in a table of constants.
    pub function: Option<String>,
}

/// An object or call naming an HTTP method and path together.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct MethodPath {
    /// Upper-case method, or `*` if not given.
    pub method: String,
    /// Canonical path.
    pub path: String,
    /// The path as written.
    pub template: String,
    /// Where.
    pub location: Location,
    /// Whether code registers it as a route it serves, with a handler
    /// (`app.post("/charges", handler)`), rather than describing a request
    /// or a route in data: never a call.
    #[serde(default)]
    pub is_registration: bool,
    /// The router a registration is made on, when this file does not
    /// mount it: a file that imports it may (`app.use("/v1/charges",
    /// charges)`), putting its prefix before the path.
    #[serde(default)]
    pub router: Option<String>,
}

/// A router mounted under a prefix that the file mounting it does not
/// make: `app.use("/v1/charges", charges)` with `charges` imported.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Mount {
    /// The full prefix, with those of the router it is mounted on.
    pub prefix: String,
    /// The router as written: `charges`, or `routers.charges`.
    pub target: String,
}

/// A string naming an API path outside a method-and-path object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct PathReference {
    /// Upper-case method if the surrounding call shows it, else `*`.
    pub method: String,
    /// Canonical path.
    pub path: String,
    /// Where.
    pub location: Location,
    /// Whether the code writes the path without its leading slash, as the
    /// first argument of a call named for an HTTP verb
    /// (`api.get('articles/' + slug)`): a call of the operation with that
    /// path, if there is one, and of nothing otherwise.
    #[serde(default)]
    pub is_relative: bool,
    /// The base the path is read under, when the code writes only what
    /// follows it (`get('/articles')` for `/api/articles`): `/api`, which
    /// `path` then starts with. A call only in a repository that names
    /// the base. Empty for a path read as written.
    #[serde(default)]
    pub base: String,
}

/// A call through a client object, such as `this.client.invoices.list()`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ClientCall {
    /// The chain after the client receiver: `invoices.list`.
    pub chain: String,
    /// Where.
    pub location: Location,
}

/// A call through a chain of at least three names, such as
/// `this.client.apiKeys.list()`, or through a name an import binds
/// (`api.listTools()`, `listTools()`): what a call through a client looks
/// like when the client is not known in advance.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct MemberCall {
    /// The names, root first: `["this", "client", "apiKeys", "list"]`.
    /// A chain starting from a call's result has `()` as its root.
    pub parts: Vec<String>,
    /// Where.
    pub location: Location,
}

/// A name an import binds, and where from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ImportBinding {
    /// The name the file uses: `c` in `import { b as c } from 'x'`.
    pub local: String,
    /// The name the module exports it as (`b`); `None` for a namespace or
    /// default import, which binds the module itself.
    pub imported: Option<String>,
    /// The module, as written.
    pub module: String,
}

/// A module re-exported whole under a name: `export * as api from './gen'`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Reexport {
    /// The name it is exported as.
    pub name: String,
    /// The module, as written.
    pub module: String,
}

/// A name the code uses as a field.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Mention {
    /// The name.
    pub name: String,
    /// The innermost function or method it is in, by qualified name; `None`
    /// outside functions, as in a schema, type or constant.
    pub function: Option<String>,
}

/// Everything found in one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodeFacts {
    /// Method-and-path objects and calls.
    pub method_paths: Vec<MethodPath>,
    /// Other strings naming API paths.
    pub path_references: Vec<PathReference>,
    /// Calls through client objects.
    pub client_calls: Vec<ClientCall>,
    /// Calls through chains of at least three names, or starting from an
    /// imported name.
    pub member_calls: Vec<MemberCall>,
    /// The names imports bind in the file. Sorted, unique.
    pub imported_names: Vec<String>,
    /// The names imports bind, with their modules. Sorted, unique.
    pub import_bindings: Vec<ImportBinding>,
    /// Modules re-exported whole under a name. Sorted, unique.
    pub reexports: Vec<Reexport>,
    /// Every module imported, as written, packages included
    /// (`@acme/client`, `acme_client.types`). Sorted, unique.
    pub imported_modules: Vec<String>,
    /// Names the file uses as object keys, member names, keyword arguments
    /// or dictionary keys: the fields it may send or read. Sorted, unique.
    pub mentions: Vec<Mention>,
    /// Functions called by their own name, in each function: `readPage(x)`,
    /// `this.readPage(x)`, `self.read_page(x)`, or `utils.readPage(x)` with
    /// `utils` imported. A method of another value (`JSON.parse`) is not
    /// one, so a function of the same name is not taken for called.
    /// Sorted, unique.
    #[serde(default)]
    pub called: Vec<Mention>,
    /// Import specifiers as written: relative ones (`../types/x`, `.models`)
    /// and, outside Python, bare ones that may be path aliases (`@/lib/x`).
    pub imports: Vec<String>,
    /// The schemas routes use for their request body and query.
    pub schema_uses: Vec<SchemaUse>,
    /// Schemas defined here that reject keys they do not list.
    pub strict_schemas: Vec<String>,
    /// Unions of schemas defined here.
    pub schema_unions: Vec<SchemaUnion>,
    /// Whether the file says it was generated (`auto-generated`, `DO NOT
    /// EDIT`): a generated client's request objects are not routes.
    #[serde(default)]
    pub is_generated: bool,
    /// Every string written as a path from `/`, canonical, when the options
    /// ask for them: in route code, the routes and router prefixes it
    /// names, whether or not Lemma reads a route from them. Sorted, unique.
    #[serde(default)]
    pub written_paths: Vec<String>,
    /// Routers mounted under a prefix that this file does not make.
    #[serde(default)]
    pub mounts: Vec<Mount>,
    /// Names read off what a call returned, deep enough to be fields of
    /// its body (see [`ResultRead`]). Sorted, unique.
    #[serde(default)]
    pub result_reads: Vec<ResultRead>,
    /// Names read one step off what a call returned: fields of its body
    /// if the call returned the body itself. Sorted, unique.
    #[serde(default)]
    pub direct_result_reads: Vec<ResultRead>,
    /// Calls that look like requests and were not read as calls of a path,
    /// each with why. Sorted, unique.
    #[serde(default)]
    pub unread_requests: Vec<UnreadRequest>,
    /// The bases among [`CodeOptions::bases`] the file names, as a base
    /// URL does (`'https://api.example.com/api'`), by prefix. Sorted,
    /// unique.
    #[serde(default)]
    pub named_bases: Vec<String>,
    /// The members of the file's classes that hold another class (see
    /// [`HeldClass`]). Sorted, unique.
    #[serde(default)]
    pub held_classes: Vec<HeldClass>,
    /// The requests made by a call whose arguments were read, each with
    /// what it is given that is not written out at the call (see
    /// [`RequestArguments`]). Sorted by line, one a line.
    #[serde(default)]
    pub request_arguments: Vec<RequestArguments>,
}

/// What to look for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeOptions {
    /// Names of client receivers, such as `client` or `_client`; calls
    /// through them are reported as client calls.
    pub client_receivers: Vec<String>,
    /// Modules of generated clients, such as `generated/billing`: functions
    /// imported from a module whose specifier ends with one are client
    /// methods, so calling them is a client call.
    pub client_modules: Vec<String>,
    /// What makes a string a path: leading segments the services being
    /// checked serve, such as `/v1/` (see [`crate::path_markers`]). Paths
    /// written beside a method, as in route declarations, need none.
    pub path_markers: Vec<String>,
    /// The hosts the services' documents name as theirs, such as
    /// `api.example.com` (see [`crate::Operation::served_at`]): a URL that
    /// writes another host out is no path of theirs.
    pub own_hosts: Vec<String>,
    /// Prefixes all of a document's paths share, which a consumer may keep
    /// in a base URL and leave out of each path it requests (see
    /// [`crate::document_bases`]). Empty where no such path is looked for.
    pub bases: Vec<Base>,
    /// Whether to keep every string written as a path from `/`
    /// ([`CodeFacts::written_paths`]), as a service's route code names the
    /// paths and prefixes it serves.
    pub keeps_written_paths: bool,
}

/// Why a file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CodeError {
    /// The parser or definition extractor could not be set up or failed.
    #[error("could not parse {file}")]
    Parse {
        /// The file.
        file: String,
        /// Why.
        #[source]
        source: lemma_syntax::SyntaxError,
    },
}

const VERBS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// The HTTP method a called name stands for: a verb, or `del`, as clients
/// name `delete` where it is a reserved word (`requests.del('/x')`).
fn called_method(called: &str) -> Option<String> {
    let called = called.to_ascii_lowercase();
    if called == "del" {
        return Some("DELETE".to_owned());
    }
    VERBS
        .contains(&called.as_str())
        .then(|| canonical_method(&called))
}

/// `facts` with its lists sorted and, where order carries no meaning,
/// without repeats, so the same file always gives the same facts. Member
/// calls keep source order.
fn sorted(mut facts: CodeFacts) -> CodeFacts {
    facts.method_paths.sort();
    facts.path_references.sort();
    facts.client_calls.sort();
    facts.mentions.sort();
    facts.mentions.dedup();
    facts.called.sort();
    facts.called.dedup();
    facts.result_reads.sort();
    facts.result_reads.dedup();
    facts.direct_result_reads.sort();
    facts.direct_result_reads.dedup();
    facts.unread_requests.sort();
    facts.unread_requests.dedup();
    facts.named_bases.sort();
    facts.named_bases.dedup();
    facts.held_classes.sort();
    facts.held_classes.dedup();
    facts.imports.sort();
    facts.imports.dedup();
    facts.imported_names = facts
        .import_bindings
        .iter()
        .map(|binding| binding.local.clone())
        .collect();
    facts.imported_names.sort();
    facts.imported_names.dedup();
    facts.import_bindings.sort();
    facts.import_bindings.dedup();
    facts.reexports.sort();
    facts.reexports.dedup();
    facts.imported_modules.sort();
    facts.imported_modules.dedup();
    facts.schema_uses.sort();
    facts.strict_schemas.sort();
    facts.strict_schemas.dedup();
    facts.schema_unions.sort();
    facts.written_paths.sort();
    facts.written_paths.dedup();
    facts.mounts.sort();
    facts.mounts.dedup();
    facts
}

/// Reads one source file. Files in other languages give no facts.
pub fn extract(
    file: &str,
    source: &str,
    options: &CodeOptions,
    extractor: &mut Extractor,
) -> Result<CodeFacts, CodeError> {
    let Some(language) = facts_language(file) else {
        return Ok(CodeFacts::default());
    };
    let parsed = extractor
        .parse(language, source)
        .map_err(|source| CodeError::Parse {
            file: file.to_owned(),
            source,
        })?;
    Ok(facts_of(file, source, options, &parsed))
}

/// The language a file's code facts are read in, by its extension: plain
/// JavaScript is read as TSX. `None` for a file in no language Lemma reads.
pub fn facts_language(file: &str) -> Option<Language> {
    let extension = file.rsplit_once('.').map_or("", |(_, extension)| extension);
    Language::parsing(extension)
}

/// One source file's code facts, read from its parse, so a caller wanting
/// more from the file parses it once.
pub fn facts_of(
    file: &str,
    source: &str,
    options: &CodeOptions,
    parsed: &lemma_syntax::Parsed,
) -> CodeFacts {
    let (tree, symbols, language) = (&parsed.tree, &parsed.extraction.symbols, parsed.language);
    let mut walk = Walk {
        file,
        source,
        symbols: nesting::Nesting::new(symbols, |_| true),
        functions: nesting::Nesting::new(symbols, |symbol| {
            matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
        }),
        options,
        dialect: Dialect::of(language),
        facts: CodeFacts::default(),
        consumed: Vec::new(),
        prefixes: BTreeMap::new(),
        client_functions: BTreeMap::new(),
        examples: 0,
        bound_paths: BTreeMap::new(),
        standard_packages: Vec::new(),
        routers: routers::Routers::new(),
        mounts: Vec::new(),
        registered: Vec::new(),
        results: BTreeMap::new(),
        relative: relative::Relative::default(),
        written: BTreeMap::new(),
        request_arguments: BTreeMap::new(),
        read_path_lines: BTreeSet::new(),
    };
    walk.visit(tree.root_node());
    walk.finish_routers();
    walk.finish_relative();
    walk.collect_strings(tree.root_node());
    walk.finish_arguments();
    walk.facts.is_generated = says_generated(source);
    sorted(walk.facts)
}

/// Whether a file's opening comments say a tool wrote it, as generators
/// do: Go's `// Code generated by ogen, DO NOT EDIT.`, `@generated`, or a
/// banner such as `This file is auto-generated by @hey-api/openapi-ts` or
/// openapi-generator's `NOTE: This class is auto generated`. A comment that
/// only uses the word (`ids generated by the scheduler`) is not one.
fn says_generated(source: &str) -> bool {
    opening_comments(source).any(|comment| {
        let lower = comment.to_ascii_lowercase();
        let says_what_wrote_it = [
            "code generated",
            "auto-generated",
            "autogenerated",
            "auto generated",
            "automatically generated",
            "generated by",
        ]
        .iter()
        .any(|banner| lower.starts_with(banner));
        let says_this_file_was_generated =
            ["file", "code", "class", "module"].iter().any(|thing| {
                ["is", "was"].iter().any(|verb| {
                    [
                        "generated",
                        "auto-generated",
                        "auto generated",
                        "automatically generated",
                    ]
                    .iter()
                    .any(|how| lower.contains(&format!("{thing} {verb} {how}")))
                })
            });
        lower.contains("do not edit")
            || lower.contains("@generated")
            || says_what_wrote_it
            || says_this_file_was_generated
    })
}

/// The text of the comments among a file's first lines, each without its
/// comment marker: line comments, and the lines of a block comment or a
/// leading Python docstring.
fn opening_comments(source: &str) -> impl Iterator<Item = &str> {
    let mut in_block = None;
    source.lines().take(25).filter_map(move |line| {
        let trimmed = line.trim();
        if let Some(end) = in_block {
            if trimmed.contains(end) {
                in_block = None;
            }
            return Some(trimmed.trim_start_matches('*').trim_end_matches(end).trim());
        }
        if let Some((rest, close)) = block_opening(trimmed) {
            if !rest.contains(close) {
                in_block = Some(close);
            }
            return Some(rest.trim_start_matches('*').trim_end_matches(close).trim());
        }
        ["//", "#"]
            .iter()
            .find_map(|marker| trimmed.strip_prefix(marker))
            .map(|rest| rest.trim_start_matches(['/', '!', ' ']))
    })
}

/// The rest of a line that opens a block comment or docstring, and what
/// closes it.
fn block_opening(line: &str) -> Option<(&str, &'static str)> {
    [("/*", "*/"), ("\"\"\"", "\"\"\""), ("'''", "'''")]
        .into_iter()
        .find_map(|(open, close)| Some((line.strip_prefix(open)?, close)))
}

/// Which family of syntax a file is in, for the few node kinds and fields
/// that differ between grammars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    /// TypeScript, TSX and JavaScript.
    Script,
    Python,
    Go,
    Rust,
}

impl Dialect {
    fn of(language: Language) -> Self {
        match language {
            Language::Python => Self::Python,
            Language::Go => Self::Go,
            Language::Rust => Self::Rust,
            Language::TypeScript | Language::Tsx => Self::Script,
        }
    }
}

struct Walk<'a> {
    file: &'a str,
    source: &'a str,
    /// Every symbol of the file, for the innermost holding a location.
    symbols: nesting::Nesting<'a>,
    /// The file's functions and methods, for the innermost holding a name.
    functions: nesting::Nesting<'a>,
    options: &'a CodeOptions,
    dialect: Dialect,
    facts: CodeFacts,
    /// Strings already reported as part of a method-and-path or call.
    consumed: Vec<usize>,
    /// Go router variables and the path prefix each adds, from
    /// `api := r.PathPrefix("/api").Subrouter()`.
    prefixes: BTreeMap<String, String>,
    /// Functions imported from a generated client's module, by local name,
    /// with the name the client exports them under.
    client_functions: BTreeMap<String, String>,
    /// How many `example` or `examples` values the walk is inside: their
    /// objects are sample data in a document, not routes or requests.
    examples: usize,
    /// Paths assigned to local variables (`url = f"{base}/v1/users/{id}"`),
    /// by enclosing function and variable, so a request passed the
    /// variable (`requests.get(url)`) gets its method.
    bound_paths: BTreeMap<(Option<String>, String), BoundPath>,
    /// The names a Go file gives the standard-library packages it imports:
    /// a call on one (`fmt.Println`) is of nothing Lemma checks.
    standard_packages: Vec<String>,
    /// Routers made or typed in this file, with the prefix each was made
    /// with.
    routers: routers::Routers,
    /// Routers this file mounts under a prefix.
    mounts: Vec<routers::WrittenMount>,
    /// Routes registered on a router, by their place in the facts' method
    /// paths, with the router.
    registered: Vec<(usize, String)>,
    /// Variables holding a call's result or a value read off one, by
    /// enclosing function and variable.
    results: BTreeMap<(Option<String>, String), results::ResultValue>,
    /// Paths read without a leading slash.
    relative: relative::Relative,
    /// What variables assigned an object, an array or a literal are given
    /// that is built elsewhere, by the start of the function they are
    /// assigned in (`None` outside functions) and their name.
    written: BTreeMap<(Option<usize>, String), BTreeSet<String>>,
    /// What each request's call is given that is built elsewhere, by the
    /// request's line.
    request_arguments: BTreeMap<u32, BTreeSet<String>>,
    /// The lines of the paths a call was read for.
    read_path_lines: BTreeSet<u32>,
}

/// A path string assigned to a variable: its node, as consumed strings
/// are tracked, its text, and where it is.
#[derive(Clone)]
struct BoundPath {
    node: usize,
    template: String,
    location: Location,
}

/// Whether `node` is a statement made of a string alone.
fn is_bare_string_statement(node: Node<'_>) -> bool {
    if node.kind() != "expression_statement" || node.named_child_count() != 1 {
        return false;
    }
    node.named_child(0)
        .is_some_and(|child| is_string_kind(child.kind()))
}

/// Methods that search or compare text, in the languages Lemma reads: a
/// path passed to one is looked for (`message.includes('/v1/users')`), not
/// requested. Methods that build text, such as `replace`, are left out.
const TEXT_SEARCHES: [&str; 22] = [
    // TypeScript and JavaScript
    "includes",
    "startsWith",
    "endsWith",
    "indexOf",
    "lastIndexOf",
    "match",
    "matchAll",
    "search",
    // Python
    "startswith",
    "endswith",
    "find",
    "rfind",
    // Go's strings package
    "Contains",
    "HasPrefix",
    "HasSuffix",
    "Index",
    "EqualFold",
    // Rust
    "contains",
    "starts_with",
    "ends_with",
    "strip_prefix",
    "strip_suffix",
];

/// Methods that set one key of a query string, a form or a set of
/// headers to a value, in the languages Lemma reads (`URLSearchParams`,
/// `FormData`, `Headers`, Go's `url.Values` and `http.Header`).
const KEY_SETTERS: [&str; 4] = ["set", "append", "Set", "Add"];

/// Operators comparing two values, or testing whether one is in the other.
const COMPARISONS: [&str; 5] = ["==", "===", "!=", "!==", "in"];

/// Names HTTP clients usually go by, for telling `requests.get(url)` from
/// `cache.get(url)`.
const HTTP_CLIENTS: [&str; 13] = [
    "requests",
    "httpx",
    "aiohttp",
    "session",
    "client",
    "http",
    "https",
    "axios",
    "api",
    "ky",
    "got",
    "superagent",
    "request",
];

/// TypeScript nodes holding a type, where a string is part of the type.
const TYPE_POSITIONS: [&str; 6] = [
    "type_alias_declaration",
    "interface_declaration",
    "type_annotation",
    "type_arguments",
    "lookup_type",
    "literal_type",
];

/// Keys whose value is sample data in an API document.
const EXAMPLE_KEYS: [&str; 2] = ["example", "examples"];

/// Keys whose value names an entry of a client-side cache of responses,
/// written as the request that fills it (`queryKey: ["get", "/v1/users"]`).
/// Beside a `queryFn`, which makes the request, the key only names it;
/// alone, the client's default query function may request the key itself.
const CACHE_KEYS: [&str; 1] = ["queryKey"];

/// The key beside a cache key that makes the request it names.
const CACHE_FETCHERS: [&str; 1] = ["queryFn"];

/// Methods of a client-side cache that read, refresh or drop entries named
/// by their keys, and request nothing themselves: what they are given
/// names a request, and is not one.
const CACHE_METHODS: [&str; 10] = [
    "invalidateQueries",
    "refetchQueries",
    "removeQueries",
    "resetQueries",
    "cancelQueries",
    "getQueryData",
    "setQueryData",
    "getQueriesData",
    "setQueriesData",
    "getQueryState",
];

/// Keys that give a route object the code serving it: an object with a
/// method, a `url` and one of them is a Fastify route, without one a
/// request.
const HANDLER_KEYS: [&str; 7] = [
    "handler",
    "handlers",
    "action",
    "controller",
    "resolver",
    "middleware",
    "preHandler",
];

/// Keys that name the host a request goes to: an object with one describes
/// a request to another server (such as one being signed), never a route.
const HOST_KEYS: [&str; 4] = ["host", "hostname", "protocol", "port"];

impl Walk<'_> {
    fn visit(&mut self, node: Node<'_>) {
        match node.kind() {
            "object" => {
                let before = self.recorded();
                self.object(node);
                self.note_object_arguments(node, &before);
            }
            "variable_declarator" => {
                self.bind_written(node);
                self.bind_path(node);
                self.bind_result(node);
                self.router_definition(node);
                self.zod_definition(node);
            }
            "assignment" => {
                self.bind_written(node);
                self.bind_path(node);
                self.bind_result(node);
                self.router_definition(node);
            }
            "assignment_expression" => self.bind_result(node),
            "class_declaration" | "abstract_class_declaration" => self.hold_classes(node),
            "required_parameter" | "optional_parameter" | "typed_parameter" => {
                self.router_parameter(node);
            }
            "call_expression" | "call" => {
                self.called_function(node);
                let before = self.recorded();
                self.call(node);
                self.note_call_arguments(node, &before);
            }
            "import_statement" | "import_from_statement" => self.import(node),
            "import_spec" => self.go_import(node),
            "export_statement" => self.export(node),
            "short_var_declaration" | "assignment_statement" => {
                self.bind_written(node);
                self.go_router_prefix(node);
                self.go_bind_path(node);
            }
            "attribute_item" if self.dialect == Dialect::Rust => self.rust_route_attribute(node),
            "use_declaration" => self.rust_use(node),
            _ => {}
        }
        self.mention(node);
        self.read_result(node);
        let is_example = self.is_example_pair(node);
        self.examples += usize::from(is_example);
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.visit(child);
        }
        self.examples -= usize::from(is_example);
    }

    /// Whether `node` is a pair whose key is `example` or `examples`.
    fn is_example_pair(&self, node: Node<'_>) -> bool {
        self.is_pair_keyed(node, &EXAMPLE_KEYS)
    }

    /// Whether `node` is a cache key beside the function that makes its
    /// request.
    fn is_named_cache_key(&self, node: Node<'_>) -> bool {
        if !self.is_pair_keyed(node, &CACHE_KEYS) {
            return false;
        }
        let Some(object) = node.parent() else {
            return false;
        };
        let mut cursor = object.walk();
        object
            .named_children(&mut cursor)
            .any(|sibling| self.is_pair_keyed(sibling, &CACHE_FETCHERS))
    }

    /// Whether `node` calls a method of a client-side cache that only names
    /// requests (see [`CACHE_METHODS`]).
    fn is_cache_call(&self, node: Node<'_>) -> bool {
        if node.kind() != "call_expression" {
            return false;
        }
        node.child_by_field_name("function")
            .filter(|function| function.kind() == "member_expression")
            .and_then(|function| function.child_by_field_name("property"))
            .is_some_and(|method| CACHE_METHODS.contains(&self.text(method)))
    }

    /// Whether `node` is a pair whose key is one of `keys`.
    fn is_pair_keyed(&self, node: Node<'_>, keys: &[&str]) -> bool {
        if node.kind() != "pair" {
            return false;
        }
        node.child_by_field_name("key")
            .is_some_and(|key| keys.contains(&self.text(key).trim_matches(['"', '\''])))
    }

    /// `{ method: 'get', path: '/v1/users' }`: a route declaration in a
    /// service, a request descriptor in a consumer.
    fn object(&mut self, node: Node<'_>) {
        if self.examples > 0 {
            return;
        }
        let mut method = None;
        let mut path = None;
        let mut request = None;
        let mut names_a_host = false;
        let mut names_a_version = false;
        let mut names_a_url = false;
        let mut has_handler = false;
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        // `{ method, url, handler }`: a handler written by its name alone.
        has_handler |= children.iter().any(|child| {
            child.kind() == "shorthand_property_identifier"
                && HANDLER_KEYS.contains(&self.text(*child))
        });
        for pair in children.iter().filter(|child| child.kind() == "pair") {
            let (Some(key), Some(value)) = (
                pair.child_by_field_name("key"),
                pair.child_by_field_name("value"),
            ) else {
                continue;
            };
            match self.text(key).trim_matches(['"', '\'']) {
                "method" => method = self.string_value(value),
                "path" => path = Some(value),
                "url" => {
                    path = Some(value);
                    names_a_url = true;
                }
                "request" => request = Some(value),
                "version" | "apiVersion" | "api_version" => names_a_version = true,
                key if HANDLER_KEYS.contains(&key) => has_handler = true,
                key => names_a_host |= HOST_KEYS.contains(&key),
            }
        }
        // `{ method, version: 'v3', path: '/tools' }` is a path relative to a
        // versioned base this object does not spell, as in a table of routes
        // an API key may call: recorded as a route, it would never match
        // the spec.
        if names_a_version {
            return;
        }
        let Some(path_node) = path else { return };
        let Some(template) = self.string_value(path_node) else {
            return;
        };
        if names_a_url && method.is_none() {
            method = self.verb_called_with(node);
        }
        // With neither a handler nor a request schema, nor another host,
        // the object may describe a request a client sends under a base.
        if !names_a_host && !has_handler && request.is_none() {
            self.add_described_request(method.as_deref(), &template, path_node);
        }
        // `{ method, url }` is a request, as a generated client sends:
        // `__request(OpenAPI, { method: 'POST', url: '/v1/x' })`. With a
        // handler it is a Fastify route. `{ method, path }` stays a route
        // without one, as `createRoute({ method, path, request })` defines
        // a route whose handler is attached elsewhere.
        if names_a_host || (names_a_url && !has_handler) {
            let method = method
                .as_deref()
                .map_or_else(|| "*".to_owned(), canonical_method);
            self.add_reference(&method, &template, path_node);
            return;
        }
        if let (Some(method), Some(request)) = (method.as_deref(), request) {
            self.zod_route_request(method, &template, request);
        }
        self.add_method_path(method.as_deref(), &template, path_node);
    }

    /// `client.post({ url: '/v1/x' })`: the verb whose call `object` is an
    /// argument of. A generated client names the method this way and
    /// leaves it out of the object.
    fn verb_called_with(&self, object: Node<'_>) -> Option<String> {
        let arguments = object
            .parent()
            .filter(|parent| parent.kind() == "arguments")?;
        let function = arguments.parent()?.child_by_field_name("function")?;
        called_method(self.chain_parts(function).last()?)
    }

    /// `client.GET('/v1/x')`, `requests.post(url)`, `fetch(url, { method })`,
    /// `http.NewRequest("POST", url)`, and calls through clients.
    fn call(&mut self, node: Node<'_>) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        let Some(arguments) = node.child_by_field_name("arguments") else {
            return;
        };
        let parts = self.chain_parts(function);
        if self.loads_module(function, arguments) {
            return;
        }
        self.member_call(function, &parts, node);
        self.client_call(&parts, node);
        self.router_mount(&parts, arguments);
        // `message.includes('/v1/x')` looks for a path; it requests nothing.
        if self.is_text_search(node) {
            return;
        }
        if self.dialect == Dialect::Go && self.go_call(&parts, function, arguments) {
            return;
        }
        if self.dialect == Dialect::Rust && self.rust_call(&parts, arguments) {
            return;
        }
        if let Some((methods, path_node)) = self.route_registration(node, &parts, arguments) {
            let template = self.string_value(path_node).unwrap_or_default();
            let receiver = parts.len().checked_sub(2).and_then(|at| parts.get(at));
            for method in methods {
                self.add_registered_route(&method, &template, path_node, receiver);
            }
            return;
        }
        let strings: Vec<Node<'_>> = {
            let mut cursor = arguments.walk();
            arguments
                .named_children(&mut cursor)
                .filter(|argument| self.string_value(*argument).is_some())
                .collect()
        };
        if self.joined_request(&parts, arguments, &strings) {
            return;
        }
        let path_argument = strings
            .iter()
            .copied()
            .find(|argument| {
                self.string_value(*argument).is_some_and(|text| {
                    has_marker(&text, &self.options.path_markers, &self.options.own_hosts)
                })
            })
            .or_else(|| self.nested_path_argument(arguments));
        let Some(path_node) = path_argument.filter(|node| !self.consumed.contains(&node.id()))
        else {
            self.request_without_a_marker(&parts, arguments, &strings);
            return;
        };
        let template = self.string_value(path_node).unwrap_or_default();
        let method = self.request_method(&parts, arguments, &strings);
        self.add_reference(&method, &template, path_node);
    }

    /// The method of a request call: a method argument beside the path
    /// (`http.NewRequest("POST", url)`, `request("GET", "/v1/x")`), the
    /// called name (`requests.get`), or a `method` option; `GET` for a
    /// `fetch` that can name none; `*` otherwise.
    fn request_method(
        &self,
        parts: &[String],
        arguments: Node<'_>,
        strings: &[Node<'_>],
    ) -> String {
        let verb_argument = strings
            .iter()
            .filter_map(|argument| self.string_value(*argument))
            .find(|text| VERBS.contains(&text.to_ascii_lowercase().as_str()))
            .or_else(|| self.go_method_constant(arguments))
            .or_else(|| self.rust_method_constant(arguments));
        if let Some(verb) = verb_argument {
            return canonical_method(&verb);
        }
        let called = parts.last().map(String::as_str).unwrap_or_default();
        if let Some(method) = called_method(called) {
            return method;
        }
        if let Some(method) = self.method_option(arguments) {
            return canonical_method(&method);
        }
        if self.is_get_by_default(parts, arguments) {
            return "GET".to_owned();
        }
        "*".to_owned()
    }

    /// The method of a call that is plainly a request: a method argument or
    /// option, or a verb called on an HTTP client (`requests.get`,
    /// `self.session.post`, a configured client receiver).
    fn plain_request_method(
        &self,
        parts: &[String],
        arguments: Node<'_>,
        strings: &[Node<'_>],
    ) -> Option<String> {
        let method = self.request_method(parts, arguments, strings);
        if method == "*" {
            return None;
        }
        let called = parts.last().map(String::as_str).unwrap_or_default();
        if called_method(called).is_none() {
            return Some(method);
        }
        let receiver = parts
            .len()
            .checked_sub(2)
            .and_then(|position| parts.get(position))
            .map_or("", |part| part.trim_start_matches('_'));
        let is_client = HTTP_CLIENTS.contains(&receiver.to_ascii_lowercase().as_str())
            || self
                .options
                .client_receivers
                .iter()
                .any(|configured| configured.trim_start_matches('_') == receiver);
        is_client.then_some(method)
    }

    /// A call no argument of which holds a marker: a request of a path
    /// under a base, of one written without its slash, or of one a
    /// variable holds; or else, if it is a request, one whose path is
    /// computed.
    fn request_without_a_marker(
        &mut self,
        parts: &[String],
        arguments: Node<'_>,
        strings: &[Node<'_>],
    ) {
        if !self.based_request(parts, arguments, strings)
            && !self.relative_request(parts, arguments)
            && !self.call_with_bound_path(parts, arguments, strings)
        {
            self.computed_request(parts, arguments);
        }
    }

    /// A request passed a variable holding a path assigned earlier in the
    /// same function (`url = f"{base}/v1/users/{id}"; requests.get(url)`),
    /// or what a call on such a variable gives (`target.String()`):
    /// the path is reported with the call's method, rather than later as a
    /// string whose method is unknown. Whether a variable held a path.
    fn call_with_bound_path(
        &mut self,
        parts: &[String],
        arguments: Node<'_>,
        strings: &[Node<'_>],
    ) -> bool {
        let function = self.location(arguments).function;
        let mut cursor = arguments.walk();
        let bound = arguments
            .named_children(&mut cursor)
            .filter_map(Self::handed_variable)
            .find_map(|variable| {
                let key = (function.clone(), self.text(variable).to_owned());
                self.bound_paths.get(&key)
            });
        let Some(bound) = bound else {
            return false;
        };
        let (node, template, location) =
            (bound.node, bound.template.clone(), bound.location.clone());
        // Only a call that is plainly a request names the method: a `get`
        // on a cache or map is not. Any other call (`print(url)`) leaves the
        // path to a later request, or to be reported with no method.
        let Some(method) = self.plain_request_method(parts, arguments, strings) else {
            return true;
        };
        self.consumed.push(node);
        let Some(path) = canonical_path(
            &template,
            &self.options.path_markers,
            &self.options.own_hosts,
        ) else {
            let under_bases = self.based_references(&method, &template, &location, false);
            self.facts.path_references.extend(under_bases);
            return true;
        };
        self.facts.path_references.push(PathReference {
            method,
            path,
            location,
            is_relative: false,
            base: String::new(),
        });
        true
    }

    /// The variable an argument hands over: the argument itself, or the
    /// variable a call with no arguments is made on (`target.String()`).
    fn handed_variable(argument: Node<'_>) -> Option<Node<'_>> {
        if argument.kind() == "identifier" {
            return Some(argument);
        }
        if !matches!(argument.kind(), "call_expression" | "call") {
            return None;
        }
        let is_given_something = argument
            .child_by_field_name("arguments")
            .is_some_and(|arguments| arguments.named_child_count() > 0);
        if is_given_something {
            return None;
        }
        let function = argument.child_by_field_name("function")?;
        ["object", "operand", "value"]
            .iter()
            .find_map(|field| function.child_by_field_name(field))
            .filter(|receiver| receiver.kind() == "identifier")
    }

    /// Remembers a path string assigned to a plain variable, by the function
    /// it is assigned in.
    fn bind_path(&mut self, node: Node<'_>) {
        let (name, value) = match node.kind() {
            "assignment" => (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            ),
            _ => (
                node.child_by_field_name("name"),
                node.child_by_field_name("value"),
            ),
        };
        let (Some(name), Some(value)) = (name, value) else {
            return;
        };
        if name.kind() != "identifier" {
            return;
        }
        let Some(template) = self.string_value(value).filter(|text| {
            has_marker(text, &self.options.path_markers, &self.options.own_hosts)
                || self.is_under_a_base(text)
        }) else {
            return;
        };
        let location = self.location(value);
        let key = (location.function.clone(), self.text(name).to_owned());
        self.bound_paths.insert(
            key,
            BoundPath {
                node: value.id(),
                template,
                location,
            },
        );
    }

    /// Records a call through a chain of at least three names, a shorter
    /// one rooted at an import, or in Go a method another package may
    /// export, called on any value.
    fn member_call(&mut self, function: Node<'_>, parts: &[String], node: Node<'_>) {
        let mut chain = Vec::with_capacity(parts.len() + 1);
        if Self::starts_from_call(function) {
            chain.push("()".to_owned());
        }
        chain.extend_from_slice(parts);
        let starts_from_import = chain.first().is_some_and(|root| {
            self.facts
                .import_bindings
                .iter()
                .any(|binding| &binding.local == root)
        });
        if chain.len() < 3 && !starts_from_import && !self.is_go_exported_method(&chain) {
            return;
        }
        let location = self.location(node);
        self.facts.member_calls.push(MemberCall {
            parts: chain,
            location,
        });
    }

    /// Whether the leftmost object of a member chain is a call's result.
    fn starts_from_call(node: Node<'_>) -> bool {
        let mut current = node;
        loop {
            let inner = ["object", "operand", "value"]
                .iter()
                .find_map(|field| current.child_by_field_name(field));
            let Some(inner) = inner else {
                return matches!(current.kind(), "call_expression" | "call");
            };
            current = inner;
        }
    }

    /// Whether a call is `import('./x')` or `require('./x')`, which loads a
    /// module rather than requesting a path; its arguments are consumed.
    fn loads_module(&mut self, function: Node<'_>, arguments: Node<'_>) -> bool {
        if !matches!(self.text(function), "import" | "require") {
            return false;
        }
        let mut cursor = arguments.walk();
        let loaded: Vec<usize> = arguments
            .named_children(&mut cursor)
            .map(|argument| argument.id())
            .collect();
        self.consumed.extend(loaded);
        true
    }

    fn client_call(&mut self, parts: &[String], node: Node<'_>) {
        if let [name] = parts {
            if let Some(exported) = self.client_functions.get(name) {
                let location = self.location(node);
                self.facts.client_calls.push(ClientCall {
                    chain: exported.clone(),
                    location,
                });
                return;
            }
        }
        let receiver = parts
            .iter()
            .position(|part| self.options.client_receivers.contains(part));
        let Some(receiver) = receiver else { return };
        let chain = &parts[receiver + 1..];
        // `client.GET('/v1/x')` is a typed fetch, reported as a path reference.
        let is_typed_fetch =
            chain.len() == 1 && VERBS.contains(&chain[0].to_ascii_lowercase().as_str());
        if chain.is_empty() || is_typed_fetch {
            return;
        }
        let location = self.location(node);
        self.facts.client_calls.push(ClientCall {
            chain: chain.join("."),
            location,
        });
    }

    fn add_method_path(&mut self, method: Option<&str>, template: &str, path_node: Node<'_>) {
        let method = method.map_or_else(|| "*".to_owned(), canonical_method);
        // A path written beside its method is surely a path; alone it needs
        // a marker, since objects with a `path` or `url` are common.
        let path = if method == "*" {
            canonical_path(
                template,
                &self.options.path_markers,
                &self.options.own_hosts,
            )
        } else {
            canonical_route(template)
        };
        let Some(path) = path else {
            return;
        };
        self.consumed.push(path_node.id());
        let location = self.location(path_node);
        self.facts.method_paths.push(MethodPath {
            method,
            path,
            template: template.to_owned(),
            location,
            is_registration: false,
            router: None,
        });
    }

    /// A route the code registers with its handler, at any path written
    /// from `/`: a path beside a router needs no marker.
    fn add_registered_route(
        &mut self,
        method: &str,
        template: &str,
        path_node: Node<'_>,
        receiver: Option<&String>,
    ) {
        let Some(path) = canonical_route(template) else {
            return;
        };
        self.consumed.push(path_node.id());
        let location = self.location(path_node);
        if let Some(receiver) = receiver {
            let index = self.facts.method_paths.len();
            self.registered.push((index, receiver.clone()));
        }
        self.facts.method_paths.push(MethodPath {
            method: canonical_method(method),
            path,
            template: template.to_owned(),
            location,
            is_registration: true,
            router: None,
        });
    }

    fn add_reference(&mut self, method: &str, template: &str, node: Node<'_>) {
        let Some(path) = canonical_path(
            template,
            &self.options.path_markers,
            &self.options.own_hosts,
        ) else {
            return;
        };
        self.consumed.push(node.id());
        let location = self.location(node);
        self.facts.path_references.push(PathReference {
            method: method.to_owned(),
            path,
            location,
            is_relative: false,
            base: String::new(),
        });
    }

    /// Records a name used as a field: object keys, member names, keyword
    /// arguments, dictionary keys and subscripts.
    fn mention(&mut self, node: Node<'_>) {
        let name = match node.kind() {
            "pair" => node
                .child_by_field_name("key")
                .map(|key| self.text(key).trim_matches(['"', '\'']).to_owned()),
            "shorthand_property_identifier" | "shorthand_property_identifier_pattern" => {
                Some(self.text(node).to_owned())
            }
            "member_expression" => node
                .child_by_field_name("property")
                .map(|property| self.text(property).to_owned()),
            "attribute" => node
                .child_by_field_name("attribute")
                .map(|attribute| self.text(attribute).to_owned()),
            "keyword_argument" => node
                .child_by_field_name("name")
                .map(|name| self.text(name).to_owned()),
            // `readPage(body)`: a function called by name, as `x.readPage()`
            // is mentioned through its member, so rules can follow the call
            // into the function.
            "call_expression" | "call" => node
                .child_by_field_name("function")
                .filter(|function| function.kind() == "identifier")
                .map(|function| self.text(function).to_owned())
                .or_else(|| self.set_key(node)),
            "subscript" | "subscript_expression" => {
                let index = node.child_by_field_name(if self.dialect == Dialect::Python {
                    "subscript"
                } else {
                    "index"
                });
                index.and_then(|index| self.string_value(index))
            }
            _ if self.dialect == Dialect::Rust => self.rust_field_name(node),
            "field_declaration" | "keyed_element" => self.go_field_name(node),
            _ => None,
        };
        if let Some(name) = name.filter(|name| is_identifier(name)) {
            let function = self.enclosing_function(node);
            self.facts.mentions.push(Mention { name, function });
        }
    }

    /// The key a call sets on what it is called on: `limit` in
    /// `params.set("limit", n)`, `query.Set("limit", n)` or
    /// `form.append("limit", n)`, as query strings, forms and headers are
    /// filled. The name is sent as surely as an object's key is.
    fn set_key(&self, call: Node<'_>) -> Option<String> {
        let function = call.child_by_field_name("function")?;
        let parts = self.chain_parts(function);
        let called = parts.last().filter(|_| parts.len() > 1)?;
        if !KEY_SETTERS.contains(&called.as_str()) {
            return None;
        }
        let arguments = Self::children(call.child_by_field_name("arguments")?);
        let [key, _value] = arguments.as_slice() else {
            return None;
        };
        self.string_value(*key)
    }

    /// Records the function a call names, if it names one of its own: by
    /// name, through `this`, `self` or `cls`, or through an imported module.
    fn called_function(&mut self, node: Node<'_>) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        let name = match function.kind() {
            "identifier" => Some(function),
            "member_expression" | "attribute" => {
                let object = function.child_by_field_name("object");
                let is_own = object.is_some_and(|object| {
                    let receiver = self.text(object);
                    object.kind() == "this"
                        || matches!(receiver, "self" | "cls")
                        || self
                            .facts
                            .import_bindings
                            .iter()
                            .any(|binding| binding.local == receiver)
                });
                let property = if self.dialect == Dialect::Python {
                    "attribute"
                } else {
                    "property"
                };
                function.child_by_field_name(property).filter(|_| is_own)
            }
            "selector_expression" => self.go_own_method(function),
            _ => None,
        };
        let Some(name) = name.map(|name| self.text(name).to_owned()) else {
            return;
        };
        if is_identifier(&name) {
            let function = self.enclosing_function(node);
            self.facts.called.push(Mention { name, function });
        }
    }

    /// A relative import's specifier: `'../types/x'` or `.models`. Names
    /// imported from a generated client's module are remembered as client
    /// functions.
    fn import(&mut self, node: Node<'_>) {
        self.consume_source(node);
        let specifier = if self.dialect == Dialect::Python {
            node.child_by_field_name("module_name")
                .map(|module| self.text(module).to_owned())
        } else {
            node.child_by_field_name("source")
                .and_then(|source| self.string_value(source))
        };
        // `import m.n as o` names its modules in its bindings.
        self.import_bindings(node, specifier.as_deref().unwrap_or_default());
        let Some(specifier) = specifier else { return };
        self.facts.imported_modules.push(specifier.clone());
        let is_client_module = self
            .options
            .client_modules
            .iter()
            .any(|module| specifier.ends_with(module.as_str()));
        if is_client_module {
            self.client_imports(node);
        }
        // Python imports outside the package are other packages; a script's
        // bare specifier may be a path alias (`tsconfig` `paths`), resolved
        // or dropped when the repository's files are known.
        if specifier.starts_with('.') || self.dialect != Dialect::Python {
            self.facts.imports.push(specifier);
        }
    }

    /// `export * as api from './gen'` re-exports a module; any export with a
    /// source names a module, not a request.
    fn export(&mut self, node: Node<'_>) {
        self.consume_source(node);
        let Some(module) = node
            .child_by_field_name("source")
            .and_then(|source| self.string_value(source))
        else {
            return;
        };
        let mut cursor = node.walk();
        let namespace = node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "namespace_export")
            .and_then(|namespace| namespace.named_child(0));
        if let Some(name) = namespace {
            let name = self.text(name).trim_matches(['"', '\'']).to_owned();
            self.facts.reexports.push(Reexport { name, module });
        }
    }

    /// The names an import binds, with what each is in `module`: `a`
    /// (default), `c` (`b`) and `ns` (the module) in `import a, { b as c }
    /// from 'x'` and `import * as ns from 'y'`; `p` and `q` (`r`) in
    /// `from z import p, r as q`.
    fn import_bindings(&mut self, node: Node<'_>, module: &str) {
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            if let Some(binding) = self.binding(current, node, module) {
                self.facts.import_bindings.push(binding);
            }
            let mut cursor = current.walk();
            stack.extend(current.named_children(&mut cursor));
        }
    }

    /// The binding a node of an import statement makes. An import without a
    /// `from` (`import m.n as o`) binds the module its node names.
    fn binding(
        &self,
        current: Node<'_>,
        statement: Node<'_>,
        module: &str,
    ) -> Option<ImportBinding> {
        let (local, imported) = self.bound_name(current, statement)?;
        if module.is_empty() {
            return Some(ImportBinding {
                local,
                module: imported.unwrap_or_default(),
                imported: None,
            });
        }
        Some(ImportBinding {
            local,
            imported,
            module: module.to_owned(),
        })
    }

    /// The name a node of an import statement binds, and what it is in the
    /// module (`None` for the module itself).
    fn bound_name(
        &self,
        current: Node<'_>,
        statement: Node<'_>,
    ) -> Option<(String, Option<String>)> {
        let named = |node: Node<'_>| self.text(node).to_owned();
        match current.kind() {
            "import_specifier" | "aliased_import" => {
                let name = current.child_by_field_name("name")?;
                let local = current.child_by_field_name("alias").unwrap_or(name);
                Some((last_segment(&named(local)), Some(named(name))))
            }
            "namespace_import" => Some((named(current.named_child(0)?), None)),
            "import_clause" => {
                let mut cursor = current.walk();
                let default = current
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "identifier")?;
                Some((named(default), None))
            }
            "dotted_name"
                if current
                    .parent()
                    .is_some_and(|parent| parent.id() == statement.id()) =>
            {
                let is_module = statement
                    .child_by_field_name("module_name")
                    .is_some_and(|module| module.id() == current.id());
                if is_module {
                    return None;
                }
                let local = last_segment(&named(current));
                // `from z import p` binds `p` as exported; `import m.n` the module.
                let imported = (statement.kind() == "import_from_statement").then(|| local.clone());
                Some((local, imported))
            }
            _ => None,
        }
    }

    /// Marks a module specifier (`from './internal/x'`) as no request.
    fn consume_source(&mut self, node: Node<'_>) {
        if let Some(source) = node.child_by_field_name("source") {
            self.consumed.push(source.id());
        }
    }

    /// `import { a, b as c } from '...'`: `a` and `c` call `a` and `b`.
    fn client_imports(&mut self, node: Node<'_>) {
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            if current.kind() == "import_specifier" {
                self.client_import(current);
                continue;
            }
            let mut cursor = current.walk();
            stack.extend(current.named_children(&mut cursor));
        }
    }

    fn client_import(&mut self, specifier: Node<'_>) {
        let Some(name) = specifier.child_by_field_name("name") else {
            return;
        };
        let exported = self.text(name).to_owned();
        let local = specifier
            .child_by_field_name("alias")
            .map_or_else(|| exported.clone(), |alias| self.text(alias).to_owned());
        self.client_functions.insert(local, exported);
    }

    /// Strings naming API paths that no object or call claimed, outside
    /// types.
    fn collect_strings(&mut self, node: Node<'_>) {
        // A statement that is only a string does nothing: a docstring, or a
        // directive such as "use strict". Its text is prose, never a call.
        // Sample data in an API document is not code calling anything.
        if is_bare_string_statement(node) || self.is_example_pair(node) {
            return;
        }
        // A cache key names the request whose response an entry holds, to
        // read or drop the entry: the request is sent where it is made.
        if self.is_named_cache_key(node) || self.is_cache_call(node) {
            return;
        }
        // A type names a path to describe it, as `paths["/v1/x"]["post"]`
        // does for a generated client's types; types request nothing.
        if TYPE_POSITIONS.contains(&node.kind()) {
            return;
        }
        if is_string_kind(node.kind()) {
            self.keep_written_path(node);
            self.note_named_bases(node);
            self.mention_query_keys(node);
            // A path searched for or compared against (an error message
            // checked for the path it names, a request routed by its
            // path) is looked for, not requested.
            if !self.consumed.contains(&node.id()) && !self.is_matched_text(node) {
                self.add_path_string(node);
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.collect_strings(child);
        }
    }

    /// Records the keys of a query string written out in a string
    /// (`/articles/feed?limit=10`, `limit=${count}&offset=0`) as names the
    /// code uses, as an object's keys are: the request sends them.
    fn mention_query_keys(&mut self, node: Node<'_>) {
        let Some(text) = self.string_value(node) else {
            return;
        };
        let keys = query_keys(&text);
        if keys.is_empty() {
            return;
        }
        let function = self.enclosing_function(node);
        for name in keys {
            self.facts.mentions.push(Mention {
                name,
                function: function.clone(),
            });
        }
    }

    /// Keeps a string written as a path from `/`, when the options ask.
    fn keep_written_path(&mut self, node: Node<'_>) {
        if !self.options.keeps_written_paths {
            return;
        }
        let path = self
            .string_value(node)
            .filter(|text| text.starts_with('/') && !text.starts_with("//"))
            .and_then(|text| canonical_route(&text));
        if let Some(path) = path {
            self.facts.written_paths.push(path);
        }
    }

    /// Reports a string naming an API path as a reference to it, with the
    /// method written before the path when there is one.
    fn add_path_string(&mut self, node: Node<'_>) {
        let Some(text) = self
            .string_value(node)
            .filter(|text| has_marker(text, &self.options.path_markers, &self.options.own_hosts))
        else {
            return;
        };
        let method = method_before_path(&text, &self.options.path_markers, &self.options.own_hosts)
            .unwrap_or_else(|| "*".to_owned());
        self.add_reference(&method, &text, node);
        // A request written out whole names its fields in the same string,
        // so updating the example is what answers a finding about it.
        let function = self.enclosing_function(node);
        for name in example_keys(&text) {
            self.facts.mentions.push(Mention {
                name,
                function: function.clone(),
            });
        }
    }

    /// Whether a string is text being searched for or compared against:
    /// an argument of a method that searches text (`message.includes(s)`,
    /// `strings.Contains(m, s)`), or an operand of an equality or `in`
    /// comparison (`s in message`, `url === s`).
    fn is_matched_text(&self, node: Node<'_>) -> bool {
        let Some(parent) = node.parent() else {
            return false;
        };
        match parent.kind() {
            "arguments" | "argument_list" => parent
                .parent()
                .is_some_and(|call| self.is_text_search(call)),
            "binary_expression" | "comparison_operator" => self.compares(parent),
            _ => false,
        }
    }

    /// Whether `call` calls a method that searches or compares text.
    fn is_text_search(&self, call: Node<'_>) -> bool {
        if !matches!(call.kind(), "call_expression" | "call") {
            return false;
        }
        let Some(function) = call.child_by_field_name("function") else {
            return false;
        };
        let name = match function.kind() {
            "member_expression" => function.child_by_field_name("property"),
            "attribute" => function.child_by_field_name("attribute"),
            "selector_expression" | "field_expression" => function.child_by_field_name("field"),
            _ => None,
        };
        name.is_some_and(|name| TEXT_SEARCHES.contains(&self.text(name)))
    }

    /// Whether an expression compares its operands for equality, or tests
    /// whether one is in the other.
    fn compares(&self, expression: Node<'_>) -> bool {
        let mut cursor = expression.walk();
        for child in expression.children(&mut cursor) {
            if !child.is_named() && COMPARISONS.contains(&self.text(child)) {
                return true;
            }
        }
        false
    }

    /// `this.client.invoices.list` as its identifiers.
    fn chain_parts(&self, node: Node<'_>) -> Vec<String> {
        match node.kind() {
            "selector_expression" => {
                let mut parts = node
                    .child_by_field_name("operand")
                    .map(|operand| self.chain_parts(operand))
                    .unwrap_or_default();
                if let Some(field) = node.child_by_field_name("field") {
                    parts.push(self.text(field).to_owned());
                }
                parts
            }
            "member_expression" | "attribute" => {
                let property_field = if self.dialect == Dialect::Python {
                    "attribute"
                } else {
                    "property"
                };
                let mut parts = node
                    .child_by_field_name("object")
                    .map(|object| self.chain_parts(object))
                    .unwrap_or_default();
                if let Some(property) = node.child_by_field_name(property_field) {
                    parts.push(self.text(property).to_owned());
                }
                parts
            }
            "field_expression" => {
                let mut parts = node
                    .child_by_field_name("value")
                    .map(|value| self.chain_parts(value))
                    .unwrap_or_default();
                if let Some(field) = node.child_by_field_name("field") {
                    parts.push(self.text(field).to_owned());
                }
                parts
            }
            "scoped_identifier" => {
                let mut parts = node
                    .child_by_field_name("path")
                    .map(|path| self.chain_parts(path))
                    .unwrap_or_default();
                if let Some(name) = node.child_by_field_name("name") {
                    parts.push(self.text(name).to_owned());
                }
                parts
            }
            "identifier" | "this" | "self" | "property_identifier" => {
                vec![self.text(node).to_owned()]
            }
            _ => Vec::new(),
        }
    }

    /// The text of a string or template string, without quotes.
    fn string_value(&self, node: Node<'_>) -> Option<String> {
        match node.kind() {
            kind if is_string_kind(kind) => {
                let text = self.text(node);
                let text = text.trim_start_matches(['r', 'b', 'f', 'u', 'R', 'B', 'F', 'U']);
                Some(text.trim_matches(['"', '\'', '`']).to_owned())
            }
            _ => None,
        }
    }

    /// `method: 'POST'` in an options object passed to a call.
    fn method_option(&self, arguments: Node<'_>) -> Option<String> {
        let mut cursor = arguments.walk();
        let options = arguments
            .named_children(&mut cursor)
            .find(|argument| argument.kind() == "object")?;
        let mut pairs = options.walk();
        let pair = options.named_children(&mut pairs).find(|pair| {
            pair.kind() == "pair"
                && pair
                    .child_by_field_name("key")
                    .is_some_and(|key| self.text(key) == "method")
        })?;
        self.string_value(pair.child_by_field_name("value")?)
    }

    fn location(&self, node: Node<'_>) -> Location {
        let line = u32::try_from(node.start_position().row).unwrap_or(u32::MAX);
        let column = u32::try_from(node.start_position().column).unwrap_or(u32::MAX);
        let point = lemma_model::Position { line, column };
        let symbol = self
            .symbols
            .innermost(point)
            .map(|symbol| symbol.qualified_name.clone());
        Location {
            file: self.file.to_owned(),
            line: line + 1,
            symbol,
            function: self.enclosing_function(node),
        }
    }

    /// The innermost function or method containing a node.
    fn enclosing_function(&self, node: Node<'_>) -> Option<String> {
        let line = u32::try_from(node.start_position().row).unwrap_or(u32::MAX);
        let column = u32::try_from(node.start_position().column).unwrap_or(u32::MAX);
        let point = lemma_model::Position { line, column };
        self.functions
            .innermost(point)
            .map(|symbol| symbol.qualified_name.clone())
    }

    fn text(&self, node: Node<'_>) -> &str {
        node.utf8_text(self.source.as_bytes()).unwrap_or_default()
    }
}

fn is_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "string"
            | "template_string"
            | "interpreted_string_literal"
            | "raw_string_literal"
            | "string_literal"
    )
}

/// The last dot-separated part of a name: `n` in `m.n`.
fn last_segment(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_owned()
}

/// The keys of a request written out in a string: `origin` in
/// `POST /v1/x {"origin": "sdk"}`. Splitting on quotes leaves a key just
/// before the piece starting with its colon.
fn example_keys(text: &str) -> Vec<String> {
    let pieces: Vec<&str> = text.split('"').collect();
    pieces
        .windows(2)
        .filter(|pair| pair[1].trim_start().starts_with(':') && is_identifier(pair[0]))
        .map(|pair| pair[0].to_owned())
        .collect()
}

/// The keys of a query string in `text`: what follows its `?`, or the
/// whole text when it starts as a query does (`limit=10&offset=0`). Text
/// that is neither yields nothing, so prose with an `=` in it is not read.
fn query_keys(text: &str) -> Vec<String> {
    let query = match text.split_once('?') {
        Some((_, query)) => query,
        None if text
            .split_once('=')
            .is_some_and(|(key, _)| is_identifier(key)) =>
        {
            text
        }
        None => return Vec::new(),
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, _)| key)
        .filter(|key| is_identifier(key))
        .map(str::to_owned)
        .collect()
}

fn is_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_keys_are_read_after_the_question_mark() {
        assert_eq!(
            query_keys("/articles/feed?limit=10&offset=0"),
            ["limit", "offset"]
        );
    }

    #[test]
    fn query_keys_are_read_from_a_bare_query() {
        assert_eq!(
            query_keys("limit=${count}&offset=${page}"),
            ["limit", "offset"]
        );
    }

    #[test]
    fn text_that_is_not_a_query_has_no_query_keys() {
        assert_eq!(query_keys("a + b = c"), Vec::<String>::new());
        assert_eq!(query_keys("/articles/{slug}"), Vec::<String>::new());
    }

    #[test]
    fn query_keys_in_a_path_string_are_mentioned() {
        let found = facts(
            "src/agent.ts",
            "const feed = () => get('/v1/feed?limit=10&offset=0');",
        );
        assert!(names(&found).contains(&"limit"));
    }

    #[test]
    fn a_key_set_on_a_query_a_form_or_headers_is_mentioned() {
        let script = facts(
            "src/agent.ts",
            "export function feed(team: string) {\n  const query = new URLSearchParams()\n  query.set('team', team)\n  seen.add('visited')\n  return get(`/v1/feed?${query}`)\n}\n",
        );
        let go = facts(
            "client/feed.go",
            "package client\n\nfunc feed(q url.Values, team string) {\n\tq.Set(\"team_id\", team)\n}\n",
        );

        assert!(names(&script).contains(&"team"));
        assert!(!names(&script).contains(&"visited"));
        assert!(names(&go).contains(&"team_id"));
    }

    fn names(found: &CodeFacts) -> Vec<&str> {
        found
            .mentions
            .iter()
            .map(|mention| mention.name.as_str())
            .collect()
    }

    fn facts(file: &str, source: &str) -> CodeFacts {
        let options = CodeOptions {
            client_receivers: vec!["client".to_owned(), "_client".to_owned()],
            client_modules: vec!["generated/billing".to_owned()],
            path_markers: vec!["/v1/".to_owned()],
            ..CodeOptions::default()
        };
        extract(file, source, &options, &mut Extractor::new().unwrap()).unwrap()
    }

    #[test]
    fn a_path_searched_for_in_text_is_not_a_call() {
        let typescript = "if (error.message.includes('/v1/links')) { throw retired }\n";
        let python = "if \"/v1/links\" in message:\n    raise Retired()\n";
        let go = "func f(m string) bool { return strings.HasPrefix(m, \"/v1/links\") }\n";

        let found = [
            facts("errors.ts", typescript),
            facts("errors.py", python),
            facts("errors.go", go),
        ];

        for facts in found {
            assert_eq!(facts.path_references, []);
        }
    }

    #[test]
    fn a_path_in_a_cache_key_is_not_a_call() {
        let source = "export function refresh(queryClient: QueryClient) {\n  return queryClient.invalidateQueries({ queryKey: ['get', '/v1/links'] })\n}\n";

        let found = facts("links.tsx", source);

        assert_eq!(found.path_references, []);
    }

    #[test]
    fn a_path_given_to_a_cache_method_is_not_a_call() {
        let source = "export function seed(queryClient: QueryClient, links: Link[]) {\n  queryClient.setQueryData(['get', '/v1/links'], links)\n}\n";

        let found = facts("links.tsx", source);

        assert_eq!(found.path_references, []);
    }

    #[test]
    fn a_cache_key_with_no_query_function_beside_it_is_still_a_call() {
        // The client's default query function requests the key.
        let source = "export const links = () => useQuery({ queryKey: ['/v1/links'] })\n";

        let found = facts("links.tsx", source);

        assert_eq!(found.path_references.len(), 1);
        assert_eq!(found.path_references[0].path, "/v1/links");
    }

    #[test]
    fn a_request_beside_its_cache_key_is_still_a_call() {
        let source = "export const links = () => useQuery({\n  queryKey: ['get', '/v1/links'],\n  queryFn: () => fetch('/v1/links'),\n})\n";

        let found = facts("links.tsx", source);

        assert_eq!(found.path_references.len(), 1);
        assert_eq!(found.path_references[0].location.line, 3);
    }

    #[test]
    fn a_path_compared_with_a_request_url_is_not_a_call() {
        let source = "if (request.url === '/v1/links') { route() }\n";

        let found = facts("router.ts", source);

        assert_eq!(found.path_references, []);
    }

    #[test]
    fn a_path_passed_to_a_request_is_still_a_call() {
        let source = "await fetch(base + '/v1/links', { method: 'POST' })\n";

        let found = facts("client.ts", source);

        assert_eq!(found.path_references.len(), 1);
        assert_eq!(found.path_references[0].path, "/v1/links");
    }

    #[test]
    fn method_and_path_objects_are_method_paths() {
        let source = "export const ROUTES = [\n  { method: 'get', path: '/v1/users' },\n]\n";

        let found = facts("ops.ts", source);

        let item = &found.method_paths[0];
        assert_eq!(
            (item.method.as_str(), item.path.as_str()),
            ("GET", "/v1/users")
        );
        assert_eq!(found.path_references, []);
    }

    fn routes(found: &CodeFacts) -> Vec<(&str, &str, bool)> {
        found
            .method_paths
            .iter()
            .map(|route| {
                (
                    route.method.as_str(),
                    route.path.as_str(),
                    route.is_registration,
                )
            })
            .collect()
    }

    #[test]
    fn an_express_route_with_its_handler_is_a_registration() {
        let source = "app.post(\"/charges\", (req, res) => res.json({}));\nv1Router.get(\"/charges/:id\", auth, getCharge);\n";

        let found = facts("server.ts", source);

        assert_eq!(
            routes(&found),
            [("GET", "/charges/{}", true), ("POST", "/charges", true)]
        );
        assert_eq!(found.path_references, []);
    }

    #[test]
    fn a_request_with_a_body_is_not_a_registration() {
        let source =
            "await axios.post(\"/v1/charges\", body);\nawait api.get(\"/v1/charges\", (r) => r);\n";

        let found = facts("client.ts", source);

        assert_eq!(routes(&found), []);
        assert_eq!(found.path_references.len(), 2);
    }

    #[test]
    fn python_decorators_register_routes() {
        let source = "@router.post(\"/charges\")\nasync def create():\n    pass\n\n@app.route(\"/refunds\", methods=[\"GET\", \"POST\"])\ndef refunds():\n    pass\n";

        let found = facts("api.py", source);

        assert_eq!(
            routes(&found),
            [
                ("GET", "/refunds", true),
                ("POST", "/charges", true),
                ("POST", "/refunds", true)
            ]
        );
    }

    #[test]
    fn a_function_called_by_name_is_mentioned_in_its_caller() {
        let source = "export function charge(body) {\n  return readPage(body);\n}\n";

        let found = facts("charge.ts", source);

        let mentioned: Vec<(&str, Option<&str>)> = found
            .mentions
            .iter()
            .map(|mention| (mention.name.as_str(), mention.function.as_deref()))
            .collect();
        assert!(
            mentioned.contains(&("readPage", Some("charge"))),
            "{mentioned:?}"
        );
    }

    #[test]
    fn a_method_and_url_object_is_a_request_not_a_route() {
        let source = "export const getCharge = () => __request(OpenAPI, { method: 'GET', url: '/v1/charges/{id}' });\n";

        let found = facts("services.gen.ts", source);

        assert_eq!(routes(&found), []);
        assert_eq!(found.path_references.len(), 1);
    }

    #[test]
    fn a_url_object_passed_to_a_verb_call_takes_the_verb_as_its_method() {
        let source = "export const createCharge = (options) => (options.client ?? client).post<Created, Failed>({ responseType: 'json', url: '/v1/charges', ...options });\nexport const readCharge = (options) => client.get({ url: '/v1/charges/{id}', ...options });\n";

        let found = facts("sdk.gen.ts", source);

        let mut requests: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        requests.sort_unstable();
        assert_eq!(
            requests,
            [("GET", "/v1/charges/{}"), ("POST", "/v1/charges")]
        );
    }

    #[test]
    fn a_url_object_passed_to_another_call_has_no_known_method() {
        let source = "export const send = (options) => client.request({ url: '/v1/charges', ...options });\n";

        let found = facts("sdk.gen.ts", source);

        assert_eq!(found.path_references[0].method, "*");
    }

    #[test]
    fn a_go_request_given_a_path_bound_earlier_takes_its_method() {
        let source = "package rest\n\nfunc NewTaskGetRequest(server string, task string) (*http.Request, error) {\n\toperationPath := fmt.Sprintf(\"/v1/tasks/%s\", task)\n\tqueryURL, err := serverURL.Parse(operationPath)\n\tif err != nil {\n\t\treturn nil, err\n\t}\n\treturn http.NewRequest(\"GET\", queryURL.String(), nil)\n}\n\nfunc send(base string, id string) (*http.Request, error) {\n\turl := fmt.Sprintf(\"%s/v1/users/%s\", base, id)\n\treturn http.NewRequest(http.MethodPost, url, nil)\n}\n";

        let found = facts("client/gen.go", source);

        let mut requests: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        requests.sort_unstable();
        assert_eq!(
            requests,
            [("GET", "/v1/tasks/{}"), ("POST", "/v1/users/{}")]
        );
    }

    #[test]
    fn a_go_path_extended_after_it_is_bound_is_not_the_requests_path() {
        let source = "package sdk\n\nfunc archive(c *Client, id string, on bool) error {\n\tu := fmt.Sprintf(\"/v1/versions/%s\", id)\n\tif on {\n\t\tu += \"/archive\"\n\t}\n\t_, err := c.Request(ctx, http.MethodPost, u, nil)\n\treturn err\n}\n\nfunc list(c *Client, id string) error {\n\tu := fmt.Sprintf(\"/v1/templates/%s/versions\", id)\n\tu += \"?\" + query.Encode()\n\t_, err := c.Request(ctx, http.MethodGet, u, nil)\n\treturn err\n}\n";

        let found = facts("sdk/versions.go", source);

        let mut requests: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        requests.sort_unstable();
        assert_eq!(
            requests,
            [
                ("*", "/v1/versions/{}"),
                ("GET", "/v1/templates/{}/versions")
            ]
        );
    }

    #[test]
    fn a_go_file_names_the_packages_it_imports_but_not_the_standard_library() {
        let source = "package cli\n\nimport (\n\t\"fmt\"\n\t\"net/http\"\n\n\t\"example.com/acme/api/v1/client/rest\"\n\tcloud \"example.com/acme/cloud/v2\"\n)\n\nfunc show(api *rest.ClientWithResponses) {\n\tfmt.Println(api.GetTaskWithResponse(ctx, id))\n\tapi.close()\n}\n";

        let found = facts("cmd/show.go", source);

        let bound: Vec<(&str, &str)> = found
            .import_bindings
            .iter()
            .map(|binding| (binding.local.as_str(), binding.module.as_str()))
            .collect();
        assert_eq!(
            bound,
            [
                ("cloud", "example.com/acme/cloud/v2"),
                ("rest", "example.com/acme/api/v1/client/rest")
            ]
        );
        assert_eq!(found.path_references, []);
        let called: Vec<String> = found
            .member_calls
            .iter()
            .map(|call| call.parts.join("."))
            .collect();
        assert_eq!(called, ["api.GetTaskWithResponse"]);
    }

    #[test]
    fn a_go_path_no_request_is_given_keeps_no_method() {
        let source = "package rest\n\nfunc link(id string) string {\n\tpath := fmt.Sprintf(\"/v1/tasks/%s\", id)\n\tlog.Println(path)\n\treturn path\n}\n";

        let found = facts("client/links.go", source);

        assert_eq!(found.path_references.len(), 1);
        assert_eq!(found.path_references[0].method, "*");
    }

    #[test]
    fn a_fastify_route_object_with_a_handler_is_a_route() {
        let source = "fastify.route({ method: 'GET', url: '/v1/charges', handler: list });\n";

        let found = facts("server.ts", source);

        assert_eq!(routes(&found), [("GET", "/v1/charges", false)]);
    }

    #[test]
    fn a_router_mounted_under_a_prefix_serves_its_routes_beneath_it() {
        let source = "const app = express();\nconst charges = express.Router();\ncharges.post(\"/\", create);\ncharges.get(\"/:id\", show);\napp.use(\"/v1/charges\", auth, charges);\n";

        let found = facts("server.ts", source);

        assert_eq!(
            routes(&found),
            [
                ("GET", "/v1/charges/{}", true),
                ("POST", "/v1/charges", true)
            ]
        );
    }

    #[test]
    fn a_router_made_with_a_prefix_serves_its_routes_beneath_it() {
        let source = "router = APIRouter(prefix=\"/charges\")\n\n@router.get(\"/{charge_id}\")\ndef show(charge_id: str):\n    return {}\n\napp = FastAPI()\napp.include_router(router, prefix=\"/v1\")\n";

        let found = facts("charges.py", source);

        assert_eq!(routes(&found), [("GET", "/v1/charges/{}", true)]);
    }

    #[test]
    fn a_router_is_known_by_how_it_is_made_or_typed_not_its_name() {
        let source = "const api = express();\napi.post(\"/v1/charges\", create);\nexport function mount(r: Router) {\n  r.get(\"/v1/charges/:id\", show);\n}\n";

        let found = facts("server.ts", source);

        assert_eq!(
            routes(&found),
            [
                ("GET", "/v1/charges/{}", true),
                ("POST", "/v1/charges", true)
            ]
        );
    }

    #[test]
    fn a_mount_of_a_router_made_elsewhere_is_kept_for_its_file() {
        let source = "import charges from \"./charges\";\nconst app = express();\nconst v1 = express.Router();\nv1.use(\"/charges\", charges);\napp.use(\"/v1\", v1);\n";

        let found = facts("server.ts", source);

        assert_eq!(
            found.mounts,
            [Mount {
                prefix: "/v1/charges".to_owned(),
                target: "charges".to_owned()
            }]
        );
    }

    #[test]
    fn a_fastify_route_object_with_a_shorthand_handler_is_a_route() {
        let source = "fastify.route({ method: 'POST', url: '/v1/charges', handler });\n";

        let found = facts("server.ts", source);

        assert_eq!(routes(&found), [("POST", "/v1/charges", false)]);
    }

    #[test]
    fn a_file_a_tool_wrote_says_so() {
        assert!(says_generated(
            "// This file is auto-generated by @hey-api/openapi-ts\n"
        ));
        assert!(says_generated(
            "// Code generated by ogen, DO NOT EDIT.\npackage api\n"
        ));
        assert!(!says_generated(
            "// Generates the charges report.\nexport function x() {}\n"
        ));
    }

    #[test]
    fn a_comment_only_using_the_word_generated_is_no_banner() {
        let source = "// Charges, including those generated by the subscription scheduler.\napp.post(\"/v1/charges\", create);\n";

        assert!(!says_generated(source));
    }

    #[test]
    fn a_banner_in_a_block_comment_or_docstring_is_found() {
        let block = "/**\n * Billing API\n * The version of the OpenAPI document: 1\n *\n * NOTE: This class is auto generated by OpenAPI Generator.\n */\n";
        let docstring =
            "\"\"\"\n    Billing API\n\n    Generated by: https://openapi-generator.tech\n\"\"\"\n";

        assert!(says_generated(block));
        assert!(says_generated(docstring));
    }

    #[test]
    fn a_path_in_a_type_is_not_a_request() {
        let source = "type Body = NonNullable<\n  paths[\"/api/v3.1/task_router/session\"][\"post\"][\"requestBody\"]\n>[\"content\"];\n";

        let found = facts("types.ts", source);

        assert_eq!(found.path_references, []);
    }

    #[test]
    fn a_path_beside_an_api_version_is_not_a_route() {
        let source = "export const EXTRA = [\n  { method: 'POST', version: 'v3', path: '/tools/execute/proxy' },\n]\n";

        let found = facts("restrictions.ts", source);

        assert_eq!(found.method_paths, []);
    }

    #[test]
    fn a_request_passed_a_path_variable_gets_the_request_method() {
        let source = "def get_connection(id):\n    url = f\"{BASE}/v1/connections/{id}\"\n    print(url)\n    return requests.get(url)\n";

        let found = facts("client.py", source);

        let calls: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        assert_eq!(calls, [("GET", "/v1/connections/{}")]);
    }

    #[test]
    fn a_cache_lookup_by_path_variable_is_not_a_request() {
        let source = "async function load(id) {\n  const url = `${base}/v1/users/${id}`\n  if (cache.get(url)) return cache.get(url)\n  return fetch(url, { method: 'POST' })\n}\n";

        let found = facts("load.ts", source);

        let methods: Vec<&str> = found
            .path_references
            .iter()
            .map(|reference| reference.method.as_str())
            .collect();
        assert_eq!(methods, ["POST"]);
    }

    #[test]
    fn docstrings_naming_a_route_are_not_calls() {
        let source = "class Detailed(TypedDict):\n    \"\"\"Matching GET /v1/connections/{id} response.\"\"\"\n    id: str\n";

        let found = facts("models.py", source);

        assert_eq!(found.path_references, []);
    }

    #[test]
    fn objects_in_examples_are_sample_data_not_method_paths() {
        let source = "export const route = createRoute({\n  method: 'patch',\n  path: '/v1/configs/{id}',\n  examples: { enable: { path: '/v1/configs/ac_1a2b/ENABLED', method: 'PATCH' } },\n})\n";

        let found = facts("route.ts", source);

        let paths: Vec<&str> = found
            .method_paths
            .iter()
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(paths, ["/v1/configs/{}"]);
        assert_eq!(found.path_references, []);
    }

    #[test]
    fn a_request_to_another_host_is_a_call_not_a_method_path() {
        let source = "const request = await signer.sign({\n  method: 'GET',\n  protocol: 'http:',\n  hostname: host,\n  path: '/v1/token',\n})\n";

        let found = facts("iam.ts", source);

        assert_eq!(found.method_paths, []);
        let calls: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        assert_eq!(calls, [("GET", "/v1/token")]);
    }

    #[test]
    fn typed_fetch_calls_carry_their_method_and_symbol() {
        let source = "export async function createSession(api) {\n  return api.POST(\"/v1/sessions\", { body: {} })\n}\n";

        let found = facts("a.ts", source);

        let reference = &found.path_references[0];
        assert_eq!(reference.method, "POST");
        assert_eq!(reference.path, "/v1/sessions");
        assert_eq!(reference.location.symbol.as_deref(), Some("createSession"));
        assert_eq!(reference.location.line, 2);
    }

    #[test]
    fn templates_and_fetch_options_are_understood() {
        let source =
            "const submit = (t) => fetch(`${BASE}/v1/accounts/${t}/link`, { method: 'POST' })\n";

        let found = facts("a.ts", source);

        let reference = &found.path_references[0];
        assert_eq!(reference.method, "POST");
        assert_eq!(reference.path, "/v1/accounts/{}/link");
    }

    #[test]
    fn javascript_modules_are_read() {
        let source = "export async function provision(api) {\n  return api('/v1/invoices', { method: 'POST' })\n}\n";

        let found = facts("scripts/provision.mjs", source);

        let reference = &found.path_references[0];
        assert_eq!(reference.path, "/v1/invoices");
        assert_eq!(reference.location.symbol.as_deref(), Some("provision"));
    }

    #[test]
    fn go_routes_join_subrouter_prefixes_and_methods() {
        let source = r#"package tools

func SetupToolRoutes(r *mux.Router) {
	api := r.PathPrefix("/v1/tools").Subrouter()
	api.Handle("/{slug}/execute", NewExecute()).Methods("POST")
	api.Handle("/enums", NewEnums()).Methods(http.MethodGet, "HEAD")
	r.HandleFunc("GET /v1/health", health)
	r.Get("/v1/skills", listSkills)
}
"#;

        let found = facts("router.go", source);

        let routes: Vec<(&str, &str)> = found
            .method_paths
            .iter()
            .map(|route| (route.method.as_str(), route.path.as_str()))
            .collect();
        assert_eq!(
            routes,
            [
                ("GET", "/v1/health"),
                ("GET", "/v1/skills"),
                ("GET", "/v1/tools/enums"),
                ("HEAD", "/v1/tools/enums"),
                ("POST", "/v1/tools/{}/execute"),
            ]
        );
        assert_eq!(found.path_references, []);
    }

    #[test]
    fn go_subrouter_prefix_keeps_the_literal_after_a_configured_base() {
        let source = r#"package shop

func NewRouter(cfg Config) *mux.Router {
	r := mux.NewRouter()
	api := r.PathPrefix(cfg.BasePath + "/api" + "/v1").Subrouter()
	api.HandleFunc("/items", listItems).Methods("GET")
	return r
}
"#;

        let found = facts("router.go", source);

        let paths: Vec<&str> = found
            .method_paths
            .iter()
            .map(|route| route.path.as_str())
            .collect();
        assert_eq!(paths, ["/api/v1/items"]);
    }

    #[test]
    fn go_requests_carry_their_method_and_json_names_are_mentions() {
        let source = r#"package callbacks

type Payload struct {
	MonitorID string `json:"monitor_id"`
	Ignored   string `json:"-"`
}

func notify(ctx context.Context, base string) error {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, fmt.Sprintf("%s/v1/monitors/%s/callback", base, id), nil)
	_, err = http.Get(base + "/v1/status")
	return err
}
"#;

        let found = facts("callbacks/notify.go", source);

        let references: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        assert_eq!(
            references,
            [("GET", "/v1/status"), ("POST", "/v1/monitors/{}/callback")]
        );
        assert_eq!(
            found.path_references[1].location.symbol.as_deref(),
            Some("notify")
        );
        assert_eq!(names(&found), ["monitor_id"]);
    }

    #[test]
    fn rust_routes_from_axum_and_attributes() {
        let source = r#"
pub fn router() -> Router {
    Router::new()
        .route("/v1/tools", get(list_tools).post(create_tool))
        .route("/v1/tools/{slug}", routing::delete(delete_tool))
}

#[get("/v1/health")]
async fn health() -> &'static str { "ok" }
"#;

        let found = facts("src/routes.rs", source);

        let routes: Vec<(&str, &str)> = found
            .method_paths
            .iter()
            .map(|route| (route.method.as_str(), route.path.as_str()))
            .collect();
        assert_eq!(
            routes,
            [
                ("DELETE", "/v1/tools/{}"),
                ("GET", "/v1/health"),
                ("GET", "/v1/tools"),
                ("POST", "/v1/tools"),
            ]
        );
        assert_eq!(found.path_references, []);
    }

    #[test]
    fn rust_requests_fields_and_crate_imports() {
        let source = r#"
use crate::models::{Tool, Product};
use serde::Serialize;

#[derive(Serialize)]
struct Execute {
    task_slug: String,
    #[serde(rename = "customerAccountId")]
    account: String,
}

impl Client {
    pub async fn execute(&self, id: &str) -> Result<()> {
        self.http.post(format!("{}/v1/tools/{}/execute", self.base, id)).json(&json!({ "arguments": 1 })).send().await?;
        self.http.request(Method::DELETE, &format!("{}/v1/tools/{id}", self.base)).send().await?;
        Ok(())
    }
}
"#;

        let found = facts("src/client.rs", source);

        let references: Vec<(&str, &str)> = found
            .path_references
            .iter()
            .map(|reference| (reference.method.as_str(), reference.path.as_str()))
            .collect();
        assert_eq!(
            references,
            [("DELETE", "/v1/tools/{}"), ("POST", "/v1/tools/{}/execute")]
        );
        assert_eq!(
            found.path_references[1].location.symbol.as_deref(),
            Some("Client.execute")
        );
        for name in ["task_slug", "customerAccountId", "arguments"] {
            assert!(names(&found).contains(&name), "{name}");
        }
        assert_eq!(found.imports, ["crate::models"]);
    }

    #[test]
    fn zod_strictness_and_route_schemas() {
        let source = r"
const Lenient = z.object({ a: z.string() })
const Strict = z.object({ a: z.string() }).strict().openapi('Strict')
const Loosened = z.object({}).strict().passthrough()
const Either = z.discriminatedUnion('kind', [Strict, z.object({}).strict()])
const Mixed = z.union([Strict, z.object({})])
const Route = router.createRoute({
  method: 'patch',
  path: '/v1/x/{id}',
  request: {
    body: { content: { 'application/json': { schema: Either } } },
    query: z.object({ q: z.string() }).strict(),
  },
})
";

        let found = facts("routes.ts", source);

        assert_eq!(found.strict_schemas, ["Strict"]);
        let unions: Vec<(&str, Vec<&str>)> = found
            .schema_unions
            .iter()
            .map(|union| {
                (
                    union.name.as_str(),
                    union.members.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            unions,
            [("Either", vec!["Strict"]), ("Mixed", vec!["Strict", "*"])]
        );
        let uses: Vec<(&str, &str, Option<&str>, bool)> = found
            .schema_uses
            .iter()
            .map(|used| {
                (
                    used.path.as_str(),
                    used.part.as_str(),
                    used.schema.as_deref(),
                    used.is_inline_strict,
                )
            })
            .collect();
        assert_eq!(
            uses,
            [
                ("/v1/x/{}", "body", Some("Either"), false),
                ("/v1/x/{}", "query", None, true)
            ]
        );
    }

    #[test]
    fn functions_imported_from_a_generated_client_are_client_calls() {
        let source = "import { listInvoices as list, OpenAPI } from '../../generated/billing'\nexport const load = (id) => list({ customerId: id })\n";

        let found = facts("a.ts", source);

        assert_eq!(found.client_calls.len(), 1);
        assert_eq!(found.client_calls[0].chain, "listInvoices");
    }

    #[test]
    fn calls_through_clients_are_chains() {
        let source = "class Invoices {\n  async list(p) {\n    return this.client.invoices.list(p)\n  }\n}\n";

        let found = facts("SessionOptions.ts", source);

        let call = &found.client_calls[0];
        assert_eq!(call.chain, "invoices.list");
        assert_eq!(call.location.symbol.as_deref(), Some("Invoices.list"));
    }

    #[test]
    fn python_client_calls_are_chains() {
        let source = "def run(self):\n    return self._client.invoices.list()\n";

        let found = facts("a.py", source);

        assert_eq!(found.client_calls[0].chain, "invoices.list");
    }

    #[test]
    fn field_names_and_relative_imports_are_recorded() {
        let source = "import { Params } from '../types/configs'\nimport z from 'zod'\nconst p = { search: 'x', limit }\nconsole.log(p.cursor, p['archived'])\n";

        let found = facts("a.ts", source);

        for name in ["search", "limit", "cursor", "archived"] {
            assert!(names(&found).contains(&name), "{name}");
        }
        assert_eq!(found.imports, ["../types/configs", "zod"]);
    }

    #[test]
    fn a_request_written_out_in_a_string_names_its_fields() {
        let source = "function Detail() {\n  return <Block code={`POST /v1/session\n\n{\n  \"origin\": \"sdk\",\n  \"note\": \"a: b\"\n}`} />;\n}\n";

        let found = facts("a.tsx", source);

        assert_eq!(found.path_references[0].method, "POST");
        assert_eq!(
            found.path_references[0].location.function.as_deref(),
            Some("Detail")
        );
        let in_detail: Vec<&str> = found
            .mentions
            .iter()
            .filter(|mention| mention.function.as_deref() == Some("Detail"))
            .map(|mention| mention.name.as_str())
            .collect();
        assert!(in_detail.contains(&"origin"), "{in_detail:?}");
        assert!(in_detail.contains(&"note"), "{in_detail:?}");
        assert!(!in_detail.contains(&"sdk"), "{in_detail:?}");
    }

    #[test]
    fn python_keywords_and_relative_imports_are_recorded() {
        let source = "from .models import Hook\n\ndef f(client):\n    client.create(on_conflict='skip', **{'note': 'x'})\n";

        let found = facts("a.py", source);

        assert!(names(&found).contains(&"on_conflict"));
        assert_eq!(found.imports, [".models"]);
    }

    #[test]
    fn other_strings_with_api_paths_are_references_of_unknown_method() {
        let source = "const PATH = \"/v1/accounts/link\";\nconst LOGO = \"/static/logo.svg\";\n";

        let found = facts("a.ts", source);

        assert_eq!(found.path_references[0].method, "*");
    }

    #[test]
    fn module_specifiers_are_not_requests() {
        let source = "import { a } from './v1/a'\nexport { b } from './v1/b'\nconst c = await import('./v1/c')\nconst d = require('/v1/d')\nfetch('/v1/users')\n";

        let found = facts("a.ts", source);

        let paths: Vec<&str> = found
            .path_references
            .iter()
            .map(|reference| reference.path.as_str())
            .collect();
        assert_eq!(paths, ["/v1/users"]);
    }

    #[test]
    fn a_path_built_inside_a_call_takes_the_calls_method() {
        let typescript = "client.get(path`/v1/users/${id}`, options)\n";
        let python =
            "self._client._request(\"patch\", build_path(\"/v1/users/{id}\", {\"id\": id}))\n";

        let typed = facts("a.ts", typescript);
        let python = facts("a.py", python);

        assert_eq!(typed.path_references[0].method, "GET");
        assert_eq!(typed.path_references[0].path, "/v1/users/{}");
        assert_eq!(python.path_references[0].method, "PATCH");
    }

    #[test]
    fn calls_through_long_chains_and_imported_names_are_recorded() {
        let typescript = "import a, { b as c } from 'x'\nimport * as ns from 'y'\nthis.client.apiKeys.list()\nthis.client.withOptions({}).mcp.generate.url()\nconsole.log(1)\n";
        let python = "from z import p, r as q\nimport m.n as o\nself._client.api_keys.list()\n";

        let typed = facts("a.ts", typescript);
        let python = facts("a.py", python);

        let chains: Vec<String> = typed
            .member_calls
            .iter()
            .map(|call| call.parts.join("."))
            .collect();
        assert_eq!(
            chains,
            [
                "this.client.apiKeys.list",
                "().mcp.generate.url",
                "this.client.withOptions"
            ]
        );
        assert_eq!(typed.imported_names, ["a", "c", "ns"]);
        assert_eq!(python.imported_names, ["o", "p", "q"]);
        assert_eq!(
            python.member_calls[0].parts,
            ["self", "_client", "api_keys", "list"]
        );
    }

    #[test]
    fn bindings_reexports_and_calls_through_imports_are_recorded() {
        let source = "import * as api from '../generated/api'\nimport { listTools as list } from '../generated/api'\nexport * as client from '../generated/api'\napi.listTools()\nlist()\nlocal()\n";

        let found = facts("a.ts", source);

        let bindings: Vec<(&str, Option<&str>)> = found
            .import_bindings
            .iter()
            .map(|binding| (binding.local.as_str(), binding.imported.as_deref()))
            .collect();
        assert_eq!(bindings, [("api", None), ("list", Some("listTools"))]);
        assert_eq!(found.reexports[0].name, "client");
        let chains: Vec<String> = found
            .member_calls
            .iter()
            .map(|call| call.parts.join("."))
            .collect();
        assert_eq!(chains, ["api.listTools", "list"]);
    }
}
