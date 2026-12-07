//! A chain read from a graph of uses, as `lemma graph` answers one around a
//! symbol: the symbol, what reaches it and what it reaches, across a
//! workspace. The graph's nodes arrive named as the map names them where
//! the map holds them; the chain places them in steps from the symbol and
//! keeps each step readable.

use std::collections::{BTreeMap, BTreeSet};

use crate::chain::{Chain, ChainNode, LeftOut, NODES_PER_STEP, chain_node};
use crate::tree::{Counts, NodeKind, RelationshipKind, Tree};
use crate::view::ViewRelationship;

/// A graph of uses around one symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseGraph {
    /// The symbol the graph was asked about.
    pub root: String,
    /// Its nodes.
    pub nodes: Vec<UseNode>,
    /// Who uses whom: `from` uses `to`.
    pub uses: Vec<Use>,
    /// Whether its calls between functions came from a language server.
    pub is_exact: bool,
}

/// A node of a graph of uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseNode {
    /// The map's id for it, where the map holds it; otherwise an id of the
    /// graph's own.
    pub id: String,
    /// What to show.
    pub label: String,
    /// What it stands for.
    pub kind: NodeKind,
    /// Where it sits, outermost first, for a node the map does not hold.
    pub path: Vec<String>,
}

/// One use: `from` uses `to`, as `kind` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// The node that uses.
    pub from: String,
    /// The node used.
    pub to: String,
    /// How.
    pub kind: RelationshipKind,
}

/// The chain `graph` describes: each node at its shortest step from the
/// root (what the root uses after it, what uses the root before it), each
/// step's most connected nodes kept, and the uses that move one step along.
pub fn chain_of_uses(tree: &Tree, graph: &UseGraph) -> Chain {
    let mut steps: BTreeMap<&str, i32> = BTreeMap::from([(graph.root.as_str(), 0)]);
    let mut left_out = Vec::new();
    for sign in [1, -1] {
        walk(graph, sign, &mut steps, &mut left_out);
    }
    let by_id: BTreeMap<&str, &UseNode> = graph
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let mut placed: Vec<(i32, &str)> = steps.iter().map(|(id, step)| (*step, *id)).collect();
    placed.sort_unstable();
    let nodes = placed
        .into_iter()
        .map(|(step, id)| node_on_chain(tree, by_id.get(id).copied(), id, step))
        .collect();
    Chain {
        nodes,
        relationships: forward_uses(graph, &steps),
        left_out,
        is_exact: graph.is_exact,
    }
}

/// Places the nodes reached from the root along uses (`sign` 1) or
/// against them (-1), a step at a time, keeping each step's most connected.
fn walk<'g>(
    graph: &'g UseGraph,
    sign: i32,
    steps: &mut BTreeMap<&'g str, i32>,
    left_out: &mut Vec<LeftOut>,
) {
    let mut frontier: BTreeSet<&str> = BTreeSet::from([graph.root.as_str()]);
    let mut step = 0;
    while !frontier.is_empty() {
        step += sign;
        let mut reached: BTreeMap<&str, usize> = BTreeMap::new();
        for used in &graph.uses {
            let (near, far) = if sign > 0 {
                (used.from.as_str(), used.to.as_str())
            } else {
                (used.to.as_str(), used.from.as_str())
            };
            if frontier.contains(near) && !steps.contains_key(far) {
                *reached.entry(far).or_default() += 1;
            }
        }
        let mut ranked: Vec<(&str, usize)> = reached.into_iter().collect();
        ranked.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(right.0)));
        if ranked.len() > NODES_PER_STEP {
            left_out.push(LeftOut {
                step,
                count: ranked.len() - NODES_PER_STEP,
            });
        }
        frontier = ranked
            .into_iter()
            .take(NODES_PER_STEP)
            .map(|(id, _)| id)
            .collect();
        for id in &frontier {
            steps.insert(id, step);
        }
    }
}

/// The uses between placed nodes that go one step forward, counted.
fn forward_uses(graph: &UseGraph, steps: &BTreeMap<&str, i32>) -> Vec<ViewRelationship> {
    let mut counted: BTreeMap<(&str, &str, RelationshipKind), usize> = BTreeMap::new();
    for used in &graph.uses {
        let (Some(from), Some(to)) = (steps.get(used.from.as_str()), steps.get(used.to.as_str()))
        else {
            continue;
        };
        if *to == *from + 1 {
            *counted
                .entry((used.from.as_str(), used.to.as_str(), used.kind))
                .or_default() += 1;
        }
    }
    counted
        .into_iter()
        .map(|((from, to, kind), count)| ViewRelationship {
            from: from.to_owned(),
            to: to.to_owned(),
            kind,
            count,
        })
        .collect()
}

/// A placed node: as the map holds it, or as the graph gave it.
fn node_on_chain(tree: &Tree, node: Option<&UseNode>, id: &str, step: i32) -> ChainNode {
    if let Some(position) = tree.position(id) {
        return chain_node(tree, position, step);
    }
    ChainNode {
        id: id.to_owned(),
        kind: node.map_or(NodeKind::Function, |node| node.kind),
        label: node.map_or_else(|| id.to_owned(), |node| node.label.clone()),
        path: node.map(|node| node.path.clone()).unwrap_or_default(),
        ancestors: Vec::new(),
        step,
        counts: Counts::default(),
        child_count: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::Facts;

    fn node(id: &str) -> UseNode {
        UseNode {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: NodeKind::Function,
            path: vec!["#outside".to_owned()],
        }
    }

    fn uses(pairs: &[(&str, &str)]) -> Vec<Use> {
        pairs
            .iter()
            .map(|(from, to)| Use {
                from: (*from).to_owned(),
                to: (*to).to_owned(),
                kind: RelationshipKind::CallsExactly,
            })
            .collect()
    }

    fn graph(pairs: &[(&str, &str)]) -> UseGraph {
        let mut ids: Vec<&str> = pairs.iter().flat_map(|(from, to)| [*from, *to]).collect();
        ids.sort_unstable();
        ids.dedup();
        UseGraph {
            root: "root".to_owned(),
            nodes: ids.into_iter().map(node).collect(),
            uses: uses(pairs),
            is_exact: true,
        }
    }

    fn steps(chain: &Chain) -> Vec<(i32, &str)> {
        chain
            .nodes
            .iter()
            .map(|node| (node.step, node.id.as_str()))
            .collect()
    }

    #[test]
    fn callers_come_before_the_root_and_callees_after() {
        let found = chain_of_uses(
            &Tree::build(&Facts::default()),
            &graph(&[("caller", "root"), ("root", "callee"), ("callee", "deeper")]),
        );

        assert_eq!(
            steps(&found),
            [(-1, "caller"), (0, "root"), (1, "callee"), (2, "deeper")]
        );
    }

    #[test]
    fn a_use_back_along_the_chain_is_not_drawn() {
        let found = chain_of_uses(
            &Tree::build(&Facts::default()),
            &graph(&[("root", "callee"), ("callee", "root")]),
        );

        let drawn: Vec<(&str, &str)> = found
            .relationships
            .iter()
            .map(|relationship| (relationship.from.as_str(), relationship.to.as_str()))
            .collect();
        assert_eq!(drawn, [("root", "callee")]);
    }

    #[test]
    fn a_node_the_map_holds_is_described_by_the_map() {
        let tree = Tree::build(&Facts {
            definitions: vec![("#web:app:a.ts::root".to_owned(), "#web:app:a.ts".to_owned())],
            ..Facts::default()
        });
        let around = UseGraph {
            root: "#web:app:a.ts::root".to_owned(),
            nodes: vec![node("#web:app:a.ts::root")],
            uses: Vec::new(),
            is_exact: false,
        };

        let found = chain_of_uses(&tree, &around);

        assert_eq!(found.nodes[0].path, ["#web", "app", "a.ts"]);
    }
}
