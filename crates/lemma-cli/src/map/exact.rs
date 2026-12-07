//! Asking the workspace's language servers which functions a pinned one
//! calls and which call it, through `lemma symbols` and `lemma graph` run
//! as this binary, which forward to the workspace's daemon and its warm
//! servers. Their JSON becomes `lemma_map::ExactCalls` here and goes no
//! further.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use lemma_map::{ExactCalls, NodeKind, Tree};

/// How many calls out `lemma graph` follows each way.
pub(crate) const DEPTH: usize = 3;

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
    relationships: Vec<GraphRelationship>,
}

#[derive(serde::Deserialize)]
struct GraphNode {
    id: String,
    label: String,
    kind: String,
    /// Relative to the symbol's repository.
    path: String,
}

#[derive(serde::Deserialize)]
struct GraphRelationship {
    /// The caller: `from` uses `to`.
    from: String,
    to: String,
}

/// Each file of the map by its repository and path, so a file a language
/// server names by path lands on the map's node for it.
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
    pub files: &'a FileLookup,
}

impl Servers<'_> {
    /// The calls a language server reports around the function `id`;
    /// `None` for a node that is not a function.
    pub(crate) fn exact_calls(&self, tree: &Tree, id: &str) -> anyhow::Result<Option<ExactCalls>> {
        let Some(node) = tree.position(id).map(|position| &tree.nodes()[position]) else {
            return Ok(None);
        };
        if node.kind != NodeKind::Function {
            return Ok(None);
        }
        let Some((file, _)) = id.split_once("::") else {
            return Ok(None);
        };
        let Some((repository, path)) = repository_and_path(file) else {
            return Ok(None);
        };
        let symbol = self.symbol_id(repository, path, &node.label)?;
        let graph = self.graph(&symbol)?;
        let uses = self.map_ids(repository, &graph, id, &|candidate| {
            tree.position(candidate).is_some()
        });
        Ok(Some(ExactCalls::new(id, &uses, DEPTH)))
    }

    /// The workspace id (`#repository:hex`) of the definition named
    /// `label` in `path`.
    fn symbol_id(&self, repository: &str, path: &str, label: &str) -> anyhow::Result<String> {
        let output = self.lemma(&["--json", "symbols", label, "--path", path, "--limit", "100"])?;
        let symbols: Vec<Symbol> =
            serde_json::from_slice(&output).context("reading what `lemma symbols` printed")?;
        let wanted = format!("{repository}:{path}");
        let Some(symbol) = symbols
            .iter()
            .find(|symbol| symbol.path == wanted && symbol.qualified_name == label)
        else {
            bail!("the index has no definition `{label}` in {wanted}");
        };
        Ok(symbol.qualified_id.clone())
    }

    fn graph(&self, symbol: &str) -> anyhow::Result<Graph> {
        let depth = DEPTH.to_string();
        let output = self.lemma(&[
            "--json",
            "graph",
            symbol,
            "--direction",
            "both",
            "--depth",
            &depth,
            "--only",
            // Constants too: a function is often reached through one, such
            // as a service layer built from it.
            "function,method,constant",
            "--max-nodes",
            "300",
        ])?;
        serde_json::from_slice(&output).context("reading what `lemma graph` printed")
    }

    /// The graph's calls as `(caller, callee)` map ids; the graph's root is
    /// `root`. A definition the map does not hold (`is_held` says), such as
    /// a constant, stands as its file; one in a file the map does not hold,
    /// such as a test outside every service, is left out.
    fn map_ids(
        &self,
        repository: &str,
        graph: &Graph,
        root: &str,
        is_held: &dyn Fn(&str) -> bool,
    ) -> Vec<(String, String)> {
        let ids: BTreeMap<&str, String> = graph
            .nodes
            .iter()
            .filter_map(|node| {
                if node.id == graph.root {
                    return Some((node.id.as_str(), root.to_owned()));
                }
                let file = self.files.file(repository, &node.path)?;
                let definition = format!("{file}::{}", node.label);
                let id = if node.kind != "file" && is_held(&definition) {
                    definition
                } else {
                    file.to_owned()
                };
                Some((node.id.as_str(), id))
            })
            .collect();
        graph
            .relationships
            .iter()
            .filter_map(|relationship| {
                Some((
                    ids.get(relationship.from.as_str())?.clone(),
                    ids.get(relationship.to.as_str())?.clone(),
                ))
            })
            .collect()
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

    #[test]
    fn a_file_is_split_into_its_repository_and_path() {
        let split = repository_and_path("#web:app:src/pay.ts");

        assert_eq!(split, Some(("#web", "src/pay.ts")));
    }

    #[test]
    fn graph_nodes_become_map_ids_through_their_files() {
        let tree = Tree::build(&lemma_map::Facts {
            definitions: vec![
                (
                    "#web:app:a.ts::start".to_owned(),
                    "#web:app:a.ts".to_owned(),
                ),
                (
                    "#web:app:b.ts::helper".to_owned(),
                    "#web:app:b.ts".to_owned(),
                ),
            ],
            ..lemma_map::Facts::default()
        });
        let files = FileLookup::of(&tree);
        let servers = Servers {
            workspace: Path::new("."),
            files: &files,
        };
        let node = |id: &str, label: &str, path: &str| GraphNode {
            id: id.to_owned(),
            label: label.to_owned(),
            kind: "function".to_owned(),
            path: path.to_owned(),
        };
        let graph = Graph {
            root: "symbol:1".to_owned(),
            nodes: vec![
                node("symbol:1", "start", "a.ts"),
                node("symbol:2", "helper", "b.ts"),
                node("symbol:3", "unseen", "tests/x.ts"),
            ],
            relationships: vec![
                GraphRelationship {
                    from: "symbol:1".to_owned(),
                    to: "symbol:2".to_owned(),
                },
                GraphRelationship {
                    from: "symbol:3".to_owned(),
                    to: "symbol:1".to_owned(),
                },
            ],
        };

        let uses = servers.map_ids("#web", &graph, "#web:app:a.ts::start", &|id| {
            tree.position(id).is_some()
        });

        assert_eq!(
            uses,
            [(
                "#web:app:a.ts::start".to_owned(),
                "#web:app:b.ts::helper".to_owned()
            )]
        );
    }
}
