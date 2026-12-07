//! The end-to-end chain through one node: what it reaches, step by step,
//! and what reaches it, read from every relationship in the workspace
//! rather than from what a view shows.
//!
//! The chain is told at the pinned node's own grain: pin a repository and
//! the chain is of repositories, pin a service and it is of services, pin
//! anything finer and it is of functions, files and operations. Calls to
//! operations, the code handling them and calls between functions are
//! followed; imports are not, as nearly every file reaches most others
//! through them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::exact::ExactCalls;
use crate::tree::{Counts, NodeKind, RelationshipKind, Tree};
use crate::view::ViewRelationship;

/// How many steps a chain follows each way.
pub const CHAIN_STEPS: usize = 8;

/// How many nodes one step of a chain keeps, the most connected first.
pub const NODES_PER_STEP: usize = 16;

/// The chain through a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Chain {
    /// Its nodes, by step and then by place in the tree.
    pub nodes: Vec<ChainNode>,
    /// The relationships between them that move one step along the chain.
    pub relationships: Vec<ViewRelationship>,
    /// For each step that kept fewer nodes than it reached, how many it left out.
    pub left_out: Vec<LeftOut>,
    /// Whether calls between functions near the pinned node came from a
    /// language server; otherwise all were matched by name.
    pub is_exact: bool,
}

/// One node of a chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChainNode {
    /// The node's id.
    pub id: String,
    /// What it stands for.
    pub kind: NodeKind,
    /// What to show.
    pub label: String,
    /// The labels of the nodes above it, outermost first: where it sits.
    pub path: Vec<String>,
    /// The ids of the nodes above it, outermost first: what to open to show it.
    pub ancestors: Vec<String>,
    /// Negative for what reaches the pinned node, positive for what it reaches, 0 for itself.
    pub step: i32,
    /// What it holds.
    pub counts: Counts,
    /// How many children it has.
    pub child_count: usize,
}

/// Nodes a step reached but left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LeftOut {
    /// The step.
    pub step: i32,
    /// How many it left out.
    pub count: usize,
}

/// The grain a chain is told at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grain {
    Repository,
    Service,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Downstream,
    Upstream,
}

/// What a chain gathers as it walks.
#[derive(Debug, Default)]
struct Walked {
    steps: BTreeMap<usize, i32>,
    counted: BTreeMap<(usize, usize, RelationshipKind), usize>,
    left_out: Vec<LeftOut>,
}

/// The chain through the node `id`; `None` when the tree has no such node.
/// Each node is placed once, at its shortest step, so a cycle (a service
/// calling one that calls it back) does not fold the chain over itself.
pub fn chain(tree: &Tree, id: &str) -> Option<Chain> {
    chain_reading(tree, id, None)
}

/// The chain through `id`, taking calls between functions from `exact`
/// wherever a language server was asked about a node, and by name beyond.
pub fn exact_chain(tree: &Tree, id: &str, exact: &ExactCalls) -> Option<Chain> {
    chain_reading(tree, id, Some(exact))
}

fn chain_reading(tree: &Tree, id: &str, exact: Option<&ExactCalls>) -> Option<Chain> {
    let start = tree.position(id)?;
    let grain = grain_of(tree.nodes()[start].kind);
    let mut walked = Walked {
        steps: BTreeMap::from([(start, 0)]),
        ..Walked::default()
    };
    for direction in [Direction::Downstream, Direction::Upstream] {
        let walk = Walk {
            tree,
            start,
            grain,
            direction,
            exact,
        };
        walk.run(&mut walked);
    }
    let mut found = finish(tree, walked);
    found.is_exact = exact.is_some();
    Some(found)
}

fn grain_of(kind: NodeKind) -> Grain {
    match kind {
        NodeKind::Workspace | NodeKind::Repository => Grain::Repository,
        NodeKind::Service => Grain::Service,
        _ => Grain::Detail,
    }
}

/// One direction of a chain's walk: what it starts from and how it reads.
#[derive(Debug, Clone, Copy)]
struct Walk<'a> {
    tree: &'a Tree,
    start: usize,
    grain: Grain,
    direction: Direction,
    exact: Option<&'a ExactCalls>,
}

impl Walk<'_> {
    /// Follows relationships from `start` one step at a time in `direction`.
    fn run(&self, walked: &mut Walked) {
        let sign = if self.direction == Direction::Downstream {
            1
        } else {
            -1
        };
        let mut frontier = vec![self.start];
        for distance in 1..=CHAIN_STEPS {
            let step = sign * i32::try_from(distance).unwrap_or(i32::MAX);
            let found = self.step_from(&frontier, &walked.steps);
            let kept = keep_most_connected(&found, step, &mut walked.left_out);
            self.count_kept(&found, &kept, &mut walked.counted);
            frontier = kept.iter().copied().collect();
            for &node in &kept {
                walked.steps.insert(node, step);
            }
            if frontier.is_empty() {
                break;
            }
        }
    }

    /// Counts each relationship `found` that leads to a node the step
    /// `kept`, written in its own direction.
    fn count_kept(
        &self,
        found: &[(usize, usize, RelationshipKind)],
        kept: &BTreeSet<usize>,
        counted: &mut BTreeMap<(usize, usize, RelationshipKind), usize>,
    ) {
        for &(near, far, kind) in found.iter().filter(|(_, far, _)| kept.contains(far)) {
            let (from, to) = match self.direction {
                Direction::Downstream => (near, far),
                Direction::Upstream => (far, near),
            };
            *counted.entry((from, to, kind)).or_default() += 1;
        }
    }

    /// Every relationship leaving the frontier in this direction, as
    /// (near node, far node at the chain's grain, kind).
    fn step_from(
        &self,
        frontier: &[usize],
        steps: &BTreeMap<usize, i32>,
    ) -> Vec<(usize, usize, RelationshipKind)> {
        frontier
            .iter()
            .flat_map(|&near| {
                let exactly = self.exact_neighbours(near);
                let by_tree = reading_from(self.tree, near, self.direction)
                    .into_iter()
                    .flat_map(|position| self.leaving(position))
                    .filter_map(move |&index| self.far_end(index, steps))
                    .filter(move |(_, kind)| {
                        exactly.is_none() || *kind != RelationshipKind::CallsFunction
                    });
                let by_server = exactly
                    .unwrap_or_default()
                    .iter()
                    .filter_map(move |id| self.exact_far_end(id, steps));
                by_tree
                    .chain(by_server)
                    .map(move |(far, kind)| (near, far, kind))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The functions a language server says `near` calls (or is called by,
    /// upstream); `None` when it was not asked about `near`.
    fn exact_neighbours(&self, near: usize) -> Option<&[String]> {
        let exact = self.exact?;
        let id = &self.tree.nodes()[near].id;
        match self.direction {
            Direction::Downstream => exact.callees_of(id),
            Direction::Upstream => exact.callers_of(id),
        }
    }

    /// Where an exact call to or from the node `id` leads, at the chain's
    /// grain; `None` for a node the map does not hold, or one already on the
    /// chain or inside the pinned node.
    fn exact_far_end(
        &self,
        id: &str,
        steps: &BTreeMap<usize, i32>,
    ) -> Option<(usize, RelationshipKind)> {
        let far = at_grain(self.tree, self.tree.position(id)?, self.grain);
        let is_known = steps.contains_key(&far) || self.tree.subtree(self.start).contains(&far);
        (!is_known).then_some((far, RelationshipKind::CallsExactly))
    }

    fn leaving(&self, position: usize) -> &[usize] {
        match self.direction {
            Direction::Downstream => self.tree.outgoing(position),
            Direction::Upstream => self.tree.incoming(position),
        }
    }

    /// Where the relationship at `index` leads, at the chain's grain; `None`
    /// for an import, or for a node already on the chain or inside the
    /// pinned node.
    fn far_end(
        &self,
        index: usize,
        steps: &BTreeMap<usize, i32>,
    ) -> Option<(usize, RelationshipKind)> {
        let relationship = self.tree.relationships()[index];
        if relationship.kind == RelationshipKind::Imports {
            return None;
        }
        let far_leaf = match self.direction {
            Direction::Downstream => relationship.to,
            Direction::Upstream => relationship.from,
        };
        let far = at_grain(self.tree, far_leaf, self.grain);
        let is_known = steps.contains_key(&far) || self.tree.subtree(self.start).contains(&far);
        (!is_known).then_some((far, relationship.kind))
    }
}

/// The nodes whose relationships a step from `near` reads: `near` and
/// everything under it, and, walking upstream from a function, its file
/// too, since an operation is handled by a file and reaches the functions
/// in it through that.
fn reading_from(tree: &Tree, near: usize, direction: Direction) -> Vec<usize> {
    let mut positions: Vec<usize> = tree.subtree(near).collect();
    let node = &tree.nodes()[near];
    if direction == Direction::Upstream && node.kind == NodeKind::Function {
        positions.extend(
            node.parent
                .filter(|&parent| tree.nodes()[parent].kind == NodeKind::File),
        );
    }
    positions
}

/// The far nodes a step keeps: the [`NODES_PER_STEP`] reached most often.
/// Records how many it left out.
fn keep_most_connected(
    found: &[(usize, usize, RelationshipKind)],
    step: i32,
    left_out: &mut Vec<LeftOut>,
) -> BTreeSet<usize> {
    let mut reached: BTreeMap<usize, usize> = BTreeMap::new();
    for &(_, far, _) in found {
        *reached.entry(far).or_default() += 1;
    }
    let mut ranked: Vec<(usize, usize)> = reached.into_iter().collect();
    ranked.sort_by_key(|&(node, count)| (Reverse(count), node));
    if ranked.len() > NODES_PER_STEP {
        left_out.push(LeftOut {
            step,
            count: ranked.len() - NODES_PER_STEP,
        });
    }
    ranked
        .into_iter()
        .take(NODES_PER_STEP)
        .map(|(node, _)| node)
        .collect()
}

/// The node standing for `position` at `grain`: its repository, its
/// service, or itself.
fn at_grain(tree: &Tree, position: usize, grain: Grain) -> usize {
    let wanted = match grain {
        Grain::Repository => NodeKind::Repository,
        Grain::Service => NodeKind::Service,
        Grain::Detail => return position,
    };
    let mut current = position;
    loop {
        let node = &tree.nodes()[current];
        if node.kind == wanted {
            return current;
        }
        let Some(parent) = node.parent else {
            return position;
        };
        current = parent;
    }
}

fn finish(tree: &Tree, walked: Walked) -> Chain {
    let nodes = tree.nodes();
    let mut placed: Vec<(i32, usize)> = walked
        .steps
        .iter()
        .map(|(&position, &step)| (step, position))
        .collect();
    placed.sort_unstable();
    let chain_nodes = placed
        .into_iter()
        .map(|(step, position)| {
            let node = &nodes[position];
            let above = tree.ancestors(position);
            ChainNode {
                id: node.id.clone(),
                kind: node.kind,
                label: node.label.clone(),
                path: above.iter().map(|&at| nodes[at].label.clone()).collect(),
                ancestors: above.iter().map(|&at| nodes[at].id.clone()).collect(),
                step,
                counts: node.counts,
                child_count: node.children.len(),
            }
        })
        .collect();
    let relationships = walked
        .counted
        .into_iter()
        .map(|((from, to, kind), count)| ViewRelationship {
            from: nodes[from].id.clone(),
            to: nodes[to].id.clone(),
            kind,
            count,
        })
        .collect();
    Chain {
        nodes: chain_nodes,
        relationships,
        left_out: walked.left_out,
        is_exact: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exact::ExactCalls;
    use crate::facts::{Call, Facts, Route};

    fn call(function: &str, file: &str, service: &str, operation: &str) -> Call {
        Call {
            file: file.to_owned(),
            function: Some(function.to_owned()),
            service: service.to_owned(),
            operation: operation.to_owned(),
        }
    }

    fn route(service: &str, operation: &str, file: &str) -> Route {
        Route {
            service: service.to_owned(),
            operation: operation.to_owned(),
            file: file.to_owned(),
            function: None,
        }
    }

    /// A web page calls the gateway, whose handler calls billing.
    fn two_hops() -> Tree {
        Tree::build(&Facts {
            calls: vec![
                call(
                    "#web:app:pay.ts::pay",
                    "#web:app:pay.ts",
                    "#gw:api",
                    "POST /pay",
                ),
                call(
                    "#gw:api:pay.go::Pay",
                    "#gw:api:pay.go",
                    "#billing:core",
                    "POST /charges",
                ),
            ],
            routes: vec![
                route("#gw:api", "POST /pay", "#gw:api:pay.go"),
                route("#billing:core", "POST /charges", "#billing:core:charges.go"),
            ],
            ..Facts::default()
        })
    }

    fn steps(chain: &Chain) -> Vec<(i32, &str)> {
        chain
            .nodes
            .iter()
            .map(|node| (node.step, node.id.as_str()))
            .collect()
    }

    #[test]
    fn a_function_chain_runs_through_handlers_to_the_end() {
        let tree = two_hops();

        let found = chain(&tree, "#web:app:pay.ts::pay").unwrap();

        assert_eq!(
            steps(&found),
            [
                (0, "#web:app:pay.ts::pay"),
                (1, "#gw:api[POST /pay]"),
                (2, "#gw:api:pay.go"),
                (3, "#billing:core[POST /charges]"),
                (4, "#billing:core:charges.go"),
            ]
        );
    }

    #[test]
    fn an_operation_chain_reaches_back_to_its_callers() {
        let tree = two_hops();

        let found = chain(&tree, "#billing:core[POST /charges]").unwrap();

        let upstream: Vec<&str> = found
            .nodes
            .iter()
            .filter(|node| node.step < 0)
            .map(|node| node.id.as_str())
            .collect();
        assert_eq!(
            upstream,
            [
                "#web:app:pay.ts::pay",
                "#gw:api[POST /pay]",
                "#gw:api:pay.go::Pay"
            ]
        );
    }

    #[test]
    fn a_repository_chain_is_told_in_repositories() {
        let tree = two_hops();

        let found = chain(&tree, "#gw").unwrap();

        assert_eq!(steps(&found), [(-1, "#web"), (0, "#gw"), (1, "#billing")]);
    }

    #[test]
    fn each_node_on_a_chain_says_where_it_sits() {
        let tree = two_hops();

        let found = chain(&tree, "#web:app:pay.ts::pay").unwrap();

        let handler = &found.nodes[2];
        assert_eq!(handler.path, ["#gw", "api"]);
        assert_eq!(handler.ancestors, ["#gw", "#gw:api"]);
    }

    #[test]
    fn exact_calls_stand_in_for_names_as_far_as_a_server_was_asked() {
        let function = |name: &str| (format!("#web:app:a.ts::{name}"), "#web:app:a.ts".to_owned());
        let id = |name: &str| format!("#web:app:a.ts::{name}");
        let tree = Tree::build(&Facts {
            definitions: ["start", "guessed", "exact", "beyond"]
                .map(function)
                .to_vec(),
            function_calls: vec![(id("start"), id("guessed")), (id("exact"), id("beyond"))],
            ..Facts::default()
        });
        let exact = ExactCalls::new(&id("start"), &[(id("start"), id("exact"))], 1);

        let found = exact_chain(&tree, &id("start"), &exact).unwrap();

        let kinds: Vec<RelationshipKind> = found
            .relationships
            .iter()
            .map(|relationship| relationship.kind)
            .collect();
        assert_eq!(
            (steps(&found), kinds),
            (
                vec![
                    (0, id("start").as_str()),
                    (1, id("exact").as_str()),
                    (2, id("beyond").as_str())
                ],
                vec![
                    RelationshipKind::CallsFunction,
                    RelationshipKind::CallsExactly
                ],
            )
        );
    }

    #[test]
    fn an_unknown_node_has_no_chain() {
        let tree = two_hops();

        let found = chain(&tree, "#nowhere");

        assert_eq!(found, None);
    }
}
