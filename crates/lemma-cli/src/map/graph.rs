//! The uses around a pinned function or operation, from `lemma graph` run
//! as this binary in the workspace with `--workspace`: it forwards to the
//! workspace's daemon, whose servers and traced system stay warm between
//! pins. Its JSON becomes a `lemma_map::UseGraph` named in the map's ids
//! here and goes no further.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use lemma_map::{NodeKind, RelationshipKind, Tree, Use, UseGraph, UseNode};

/// How many uses away from the symbol `lemma graph` goes in its own
/// repository.
const DEPTH: usize = 3;

/// How many operations it crosses into other repositories, each way.
const ACROSS: usize = 3;

/// The most nodes it includes.
const MAX_NODES: usize = 300;

/// How `lemma graph` finds the uses in a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// By name in the indexed code: instant once the daemon is warm.
    Names,
    /// From the language servers.
    Exact,
}

/// One definition `lemma symbols` found.
#[derive(serde::Deserialize)]
struct Symbol {
    /// `#repository:hex`, what `lemma graph` takes.
    qualified_id: String,
    /// With its container: `ToolRouterSession.tools`, as the map names it.
    qualified_name: String,
    /// `#repository:path`.
    path: String,
}

/// What `lemma graph --json` prints.
#[derive(serde::Deserialize)]
struct Graph {
    /// The id of the node the graph was asked about.
    root: String,
    nodes: Vec<GraphNode>,
    relationships: Vec<GraphUse>,
}

#[derive(serde::Deserialize)]
struct GraphNode {
    id: String,
    label: String,
    kind: String,
    /// Relative to the symbol's repository, or `#repository:path` for code
    /// in another; `#repository:service` for an operation.
    path: Option<String>,
}

#[derive(serde::Deserialize)]
struct GraphUse {
    /// The node that uses: `from` uses `to`.
    from: String,
    to: String,
    /// How the use was found, such as `lsp`, `names`, `call` or `route`.
    source: String,
}

/// Each file of the map by its repository and path, so a file `lemma graph`
/// names by path lands on the map's node for it.
pub(crate) struct FileLookup {
    by_path: BTreeMap<(String, String), String>,
}

impl FileLookup {
    /// Every file in `tree`.
    pub(crate) fn of(tree: &Tree) -> Self {
        let by_path = tree
            .nodes()
            .iter()
            .filter(|node| node.kind == NodeKind::File)
            .filter_map(|node| {
                let (repository, path) = repository_and_path(&node.id)?;
                Some(((repository.to_owned(), path.to_owned()), node.id.clone()))
            })
            .collect();
        Self { by_path }
    }

    fn file(&self, repository: &str, path: &str) -> Option<&str> {
        self.by_path
            .get(&(repository.to_owned(), path.to_owned()))
            .map(String::as_str)
    }
}

/// Where `lemma` runs from, and how to find the map's files.
pub(crate) struct Servers<'a> {
    /// The workspace's directory: where its `mod.lm` is.
    pub workspace: &'a Path,
    /// The workspace's description, which `--workspace` takes.
    pub module: &'a Path,
    pub files: &'a FileLookup,
}

impl Servers<'_> {
    /// The uses around the node `id`, found as `source` says: a function's
    /// own, or an operation's through the function handling it. `None` for
    /// any other node, or an operation with no handler found.
    pub(crate) fn uses_around(
        &self,
        tree: &Tree,
        id: &str,
        source: Source,
    ) -> anyhow::Result<Option<UseGraph>> {
        let Some(node) = tree.position(id).map(|position| &tree.nodes()[position]) else {
            return Ok(None);
        };
        let start = match node.kind {
            NodeKind::Function => id.to_owned(),
            // An operation registered in several places is followed from
            // the first of its handlers in id order; the others' own uses
            // are a pin of their own away.
            NodeKind::Operation => match tree.handlers_of(id).first() {
                Some(handler) => (*handler).to_owned(),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        let Some((file, name)) = start.split_once("::") else {
            return Ok(None);
        };
        let Some((repository, path)) = repository_and_path(file) else {
            return Ok(None);
        };
        let symbol = self.symbol_id(repository, path, name)?;
        let graph = self.graph(&symbol, source)?;
        let mut found = self.named_in_map(&graph, repository, &start, &|candidate| {
            tree.position(candidate).is_some()
        });
        found.is_exact = source == Source::Exact;
        if node.kind == NodeKind::Operation {
            root_at_operation(&mut found, id, &node.label);
        }
        Ok(Some(found))
    }

    /// The workspace id (`#repository:hex`) of the definition named
    /// `name` in `path`.
    fn symbol_id(&self, repository: &str, path: &str, name: &str) -> anyhow::Result<String> {
        let output = self.lemma(&["--json", "symbols", name, "--path", path, "--limit", "100"])?;
        let symbols: Vec<Symbol> =
            serde_json::from_slice(&output).context("reading what `lemma symbols` printed")?;
        let wanted = format!("{repository}:{path}");
        let Some(symbol) = symbols
            .iter()
            .find(|symbol| symbol.path == wanted && symbol.qualified_name == name)
        else {
            bail!("the index has no definition `{name}` in {wanted}");
        };
        Ok(symbol.qualified_id.clone())
    }

    fn graph(&self, symbol: &str, source: Source) -> anyhow::Result<Graph> {
        let depth = DEPTH.to_string();
        let across = ACROSS.to_string();
        let max_nodes = MAX_NODES.to_string();
        let module = self.module.to_string_lossy();
        let source = match source {
            Source::Names => "names",
            Source::Exact => "lsp",
        };
        let output = self.lemma(&[
            "--json",
            "graph",
            symbol,
            "--direction",
            "both",
            "--depth",
            &depth,
            "--source",
            source,
            "--workspace",
            &module,
            "--across",
            &across,
            "--only",
            // Constants too: a function is often reached through one, such
            // as a service layer built from it, or a route registered as one.
            "function,method,constant",
            "--max-nodes",
            &max_nodes,
        ])?;
        serde_json::from_slice(&output).context("reading what `lemma graph` printed")
    }

    /// `graph` named as the map names things; its root, a definition in
    /// `repository`, is the map's `root`. A definition the map does not
    /// hold (`is_held` says), such as a constant, stands as its file; one in
    /// a file the map does not hold, such as a test outside every service,
    /// is left out, with its uses.
    fn named_in_map(
        &self,
        graph: &Graph,
        repository: &str,
        root: &str,
        is_held: &dyn Fn(&str) -> bool,
    ) -> UseGraph {
        let mut ids: BTreeMap<&str, String> = BTreeMap::new();
        let mut nodes: BTreeMap<String, UseNode> = BTreeMap::new();
        for node in &graph.nodes {
            let named = if node.id == graph.root {
                Some(code_node(root, node))
            } else {
                self.map_node(node, repository, is_held)
            };
            let Some(named) = named else {
                continue;
            };
            ids.insert(node.id.as_str(), named.id.clone());
            nodes.entry(named.id.clone()).or_insert(named);
        }
        let uses: BTreeSet<(String, String, RelationshipKind)> = graph
            .relationships
            .iter()
            .filter_map(|used| {
                let from = ids.get(used.from.as_str())?;
                let to = ids.get(used.to.as_str())?;
                let kind = use_kind(used, nodes.get(from)?, nodes.get(to)?);
                (from != to).then(|| (from.clone(), to.clone(), kind))
            })
            .collect();
        UseGraph {
            root: root.to_owned(),
            nodes: nodes.into_values().collect(),
            uses: uses
                .into_iter()
                .map(|(from, to, kind)| Use { from, to, kind })
                .collect(),
            is_exact: false,
        }
    }

    /// The map's node for a graph node other than the root; `None` for one
    /// in a file the map does not hold.
    fn map_node(
        &self,
        node: &GraphNode,
        repository: &str,
        is_held: &dyn Fn(&str) -> bool,
    ) -> Option<UseNode> {
        if let Some(operation) = node.id.strip_prefix("operation:") {
            return Some(operation_node(operation, is_held));
        }
        let path = node.path.as_deref()?;
        let (repository, path) = match path.strip_prefix('#') {
            Some(_) => path.split_once(':')?,
            None => (repository, path),
        };
        let file = self.files.file(repository, path)?;
        let definition = format!("{file}::{}", node.label);
        if node.kind != "file" && !node.label.is_empty() && is_held(&definition) {
            return Some(code_node(&definition, node));
        }
        Some(UseNode {
            id: file.to_owned(),
            label: path.rsplit('/').next().unwrap_or(path).to_owned(),
            kind: NodeKind::File,
            path: Vec::new(),
        })
    }

    /// Runs this binary with `arguments` in the workspace and returns what it printed.
    fn lemma(&self, arguments: &[&str]) -> anyhow::Result<Vec<u8>> {
        let program = this_binary()?;
        let output = Command::new(&program)
            .args(arguments)
            .current_dir(self.workspace)
            .output()
            .with_context(|| format!("running {}", program.display()))?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr);
            bail!("`lemma {}` failed: {}", arguments.join(" "), said.trim());
        }
        Ok(output.stdout)
    }
}

/// A definition the map holds, as `id`.
fn code_node(id: &str, node: &GraphNode) -> UseNode {
    UseNode {
        id: id.to_owned(),
        label: node.label.clone(),
        kind: NodeKind::Function,
        path: Vec::new(),
    }
}

/// The map's node for the operation `lemma graph` names
/// `#repository:service NAME`, where a declared operation's name is its
/// address, `#repository:services.service.name`; the map writes both
/// `#repository:service[NAME]` with the declared one's last part.
fn operation_node(operation: &str, is_held: &dyn Fn(&str) -> bool) -> UseNode {
    let (service, name) = operation.split_once(' ').unwrap_or((operation, ""));
    let name = match name.strip_prefix('#') {
        Some(address) if address.contains(":services.") => {
            address.rsplit('.').next().unwrap_or(name)
        }
        _ => name,
    };
    let id = format!("{service}[{name}]");
    let path = if is_held(&id) {
        Vec::new()
    } else {
        vec![service.to_owned()]
    };
    UseNode {
        id,
        label: name.to_owned(),
        kind: NodeKind::Operation,
        path,
    }
}

/// How the map draws a use `lemma graph` found. One found through a
/// method's type, such as a Go route registered with the constructor of
/// its handler's type, is drawn as a call by name.
fn use_kind(used: &GraphUse, from: &UseNode, to: &UseNode) -> RelationshipKind {
    if from.kind == NodeKind::Operation {
        return RelationshipKind::HandledBy;
    }
    if to.kind == NodeKind::Operation && used.source == "declared" {
        return RelationshipKind::Links;
    }
    if to.kind == NodeKind::Operation {
        return RelationshipKind::Calls;
    }
    if used.source == "lsp" {
        return RelationshipKind::CallsExactly;
    }
    RelationshipKind::CallsFunction
}

/// Makes the pinned operation `id`, labelled `label`, the root of a graph
/// asked of the function handling it.
fn root_at_operation(graph: &mut UseGraph, id: &str, label: &str) {
    let handler = std::mem::replace(&mut graph.root, id.to_owned());
    if !graph.nodes.iter().any(|node| node.id == id) {
        graph.nodes.push(UseNode {
            id: id.to_owned(),
            label: label.to_owned(),
            kind: NodeKind::Operation,
            path: Vec::new(),
        });
    }
    let is_handled = graph
        .uses
        .iter()
        .any(|used| used.from == id && used.to == handler);
    if !is_handled {
        graph.uses.push(Use {
            from: id.to_owned(),
            to: handler,
            kind: RelationshipKind::HandledBy,
        });
    }
}

fn this_binary() -> anyhow::Result<PathBuf> {
    std::env::current_exe().context("finding the lemma binary to ask the language servers through")
}

/// `#repository:service:path` as (`#repository`, `path`).
fn repository_and_path(file: &str) -> Option<(&str, &str)> {
    let (repository, rest) = file.split_once(':')?;
    let (_, path) = rest.split_once(':')?;
    Some((repository, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Tree {
        Tree::build(&lemma_map::Facts {
            definitions: vec![
                (
                    "#web:app:a.ts::start".to_owned(),
                    "#web:app:a.ts".to_owned(),
                ),
                (
                    "#web:app:b.ts::helper".to_owned(),
                    "#web:app:b.ts".to_owned(),
                ),
                (
                    "#api:server:routes.ts::handle".to_owned(),
                    "#api:server:routes.ts".to_owned(),
                ),
            ],
            ..lemma_map::Facts::default()
        })
    }

    fn node(id: &str, label: &str, kind: &str, path: &str) -> GraphNode {
        GraphNode {
            id: id.to_owned(),
            label: label.to_owned(),
            kind: kind.to_owned(),
            path: Some(path.to_owned()),
        }
    }

    fn used(from: &str, to: &str, source: &str) -> GraphUse {
        GraphUse {
            from: from.to_owned(),
            to: to.to_owned(),
            source: source.to_owned(),
        }
    }

    fn uses_named(graph: &Graph) -> Vec<(String, String, RelationshipKind)> {
        let tree = tree();
        let files = FileLookup::of(&tree);
        let servers = Servers {
            workspace: Path::new("."),
            module: Path::new("mod.lm"),
            files: &files,
        };
        let named = servers.named_in_map(graph, "#web", "#web:app:a.ts::start", &|id| {
            tree.position(id).is_some()
        });
        named
            .uses
            .into_iter()
            .map(|used| (used.from, used.to, used.kind))
            .collect()
    }

    #[test]
    fn a_file_is_split_into_its_repository_and_path() {
        let split = repository_and_path("#web:app:src/pay.ts");

        assert_eq!(split, Some(("#web", "src/pay.ts")));
    }

    #[test]
    fn uses_in_the_symbols_repository_land_on_the_maps_functions() {
        let graph = Graph {
            root: "symbol:1".to_owned(),
            nodes: vec![
                node("symbol:1", "start", "function", "a.ts"),
                node("symbol:2", "helper", "function", "b.ts"),
                node("symbol:3", "unseen", "function", "tests/x.ts"),
            ],
            relationships: vec![
                used("symbol:1", "symbol:2", "lsp"),
                used("symbol:3", "symbol:1", "lsp"),
            ],
        };

        let uses = uses_named(&graph);

        assert_eq!(
            uses,
            [(
                "#web:app:a.ts::start".to_owned(),
                "#web:app:b.ts::helper".to_owned(),
                RelationshipKind::CallsExactly
            )]
        );
    }

    #[test]
    fn a_crossing_lands_on_the_operation_and_the_code_serving_it() {
        let operation = "operation:#api:server POST /v1/charges";
        let handler = "code:#api:routes.ts::handle";
        let graph = Graph {
            root: "symbol:1".to_owned(),
            nodes: vec![
                node("symbol:1", "start", "function", "a.ts"),
                node(operation, "POST /v1/charges", "operation", "#api:server"),
                node(handler, "handle", "function", "#api:routes.ts"),
            ],
            relationships: vec![
                used("symbol:1", operation, "call"),
                used(operation, handler, "route"),
            ],
        };

        let uses = uses_named(&graph);

        assert_eq!(
            uses,
            [
                (
                    "#api:server[POST /v1/charges]".to_owned(),
                    "#api:server:routes.ts::handle".to_owned(),
                    RelationshipKind::HandledBy
                ),
                (
                    "#web:app:a.ts::start".to_owned(),
                    "#api:server[POST /v1/charges]".to_owned(),
                    RelationshipKind::Calls
                ),
            ]
        );
    }

    #[test]
    fn a_declared_operation_is_named_by_the_last_part_of_its_address() {
        let named = operation_node(
            "#jobs:serverless #jobs:services.serverless.execute_action",
            &|_| true,
        );

        assert_eq!(named.id, "#jobs:serverless[execute_action]");
    }

    #[test]
    fn a_use_through_a_type_is_drawn_as_a_call_by_name() {
        let graph = Graph {
            root: "symbol:1".to_owned(),
            nodes: vec![
                node("symbol:1", "start", "function", "a.ts"),
                node("symbol:2", "helper", "function", "b.ts"),
            ],
            relationships: vec![used("symbol:2", "symbol:1", "type")],
        };

        let uses = uses_named(&graph);

        assert_eq!(
            uses,
            [(
                "#web:app:b.ts::helper".to_owned(),
                "#web:app:a.ts::start".to_owned(),
                RelationshipKind::CallsFunction
            )]
        );
    }

    #[test]
    fn a_pinned_operation_roots_the_graph_of_its_handler() {
        let mut graph = UseGraph {
            root: "#api:server:routes.ts::handle".to_owned(),
            nodes: Vec::new(),
            uses: Vec::new(),
            is_exact: false,
        };

        root_at_operation(&mut graph, "#api:server[GET /v1]", "GET /v1");

        assert_eq!(graph.root, "#api:server[GET /v1]");
        assert_eq!(graph.uses[0].to, "#api:server:routes.ts::handle");
    }
}
