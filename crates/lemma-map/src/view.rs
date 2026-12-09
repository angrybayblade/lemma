//! A view: the nodes shown when some clusters are open, and every
//! relationship of the tree drawn between the nearest shown node at each
//! end, counted.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::tree::{Counts, NodeKind, RelationshipKind, Tree};

/// What shows for one set of open clusters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct View {
    /// The nodes shown, each after its parent.
    pub nodes: Vec<ViewNode>,
    /// The relationships between them.
    pub relationships: Vec<ViewRelationship>,
}

/// A node shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ViewNode {
    /// The node's id.
    pub id: String,
    /// The open cluster it is shown in; `None` at the top.
    pub parent: Option<String>,
    /// What it stands for.
    pub kind: NodeKind,
    /// What to show.
    pub label: String,
    /// Whether its children are shown.
    pub is_open: bool,
    /// How many children it has, shown or not.
    pub child_count: usize,
    /// What it holds.
    pub counts: Counts,
}

/// Relationships of one kind between two shown nodes, standing for every
/// relationship between what each holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ViewRelationship {
    /// The shown node at the start.
    pub from: String,
    /// The shown node at the end.
    pub to: String,
    /// Their kind.
    pub kind: RelationshipKind,
    /// How many relationships between the two nodes' contents it stands for.
    pub count: usize,
}

/// How many children of an open cluster show before the rest are gathered
/// into one node: past this many, a layout stops being readable.
pub const CHILDREN_SHOWN: usize = 24;

/// Added to a cluster's id, the id of the node holding its children that
/// are not shown. Opening that node shows them all.
pub const REST_SUFFIX: &str = "+rest";

/// Where a node of the tree is drawn in a view: as itself, or inside the
/// rest of an open cluster's children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Node(usize),
    RestOf(usize),
}

/// The view of `tree` with the clusters `open` names open. The workspace
/// is always open; an id naming a cluster inside a closed one is ignored.
/// An open cluster shows its [`CHILDREN_SHOWN`] most connected children,
/// and all of them when `open` also names its rest.
pub fn view(tree: &Tree, open: &BTreeSet<String>) -> View {
    let is_open = opened(tree, open);
    let places = places(tree, &is_open, open);
    View {
        nodes: shown_nodes(tree, &places, &is_open),
        relationships: combined_relationships(tree, &places),
    }
}

/// For each node, whether it is open: the root, and every node `open`
/// names.
fn opened(tree: &Tree, open: &BTreeSet<String>) -> Vec<bool> {
    tree.nodes()
        .iter()
        .map(|node| node.parent.is_none() || open.contains(&node.id))
        .collect()
}

/// For each node, where it is drawn. A node is drawn as itself when its
/// parent is drawn, open, and shows it; otherwise where its parent is, or
/// in its open parent's rest.
fn places(tree: &Tree, is_open: &[bool], open: &BTreeSet<String>) -> Vec<Place> {
    let nodes = tree.nodes();
    let mut places = vec![Place::Node(0); nodes.len()];
    let mut is_shown = vec![false; nodes.len()];
    is_shown[0] = true;
    for (position, node) in nodes.iter().enumerate() {
        if places[position] != Place::Node(position) || !is_open[position] {
            continue;
        }
        let shows_all = open.contains(&format!("{}{REST_SUFFIX}", node.id));
        for child in children_shown(tree, position, shows_all) {
            is_shown[child] = true;
        }
        for &child in &node.children {
            places[child] = if is_shown[child] {
                Place::Node(child)
            } else {
                Place::RestOf(position)
            };
        }
    }
    inherit_places(tree, &mut places, &is_shown);
    places
}

/// Gives every node below one drawn closed, or inside a rest, its
/// ancestor's place. Parents come first, so one pass is enough.
fn inherit_places(tree: &Tree, places: &mut [Place], is_shown: &[bool]) {
    for (position, node) in tree.nodes().iter().enumerate() {
        let Some(parent) = node.parent else {
            continue;
        };
        let decided_by_parent = is_shown[position] || places[position] == Place::RestOf(parent);
        if !decided_by_parent {
            places[position] = places[parent];
        }
    }
}

/// The children of `position` that show: all of them when `shows_all` or
/// when there are few, otherwise the most connected, then the largest.
fn children_shown(tree: &Tree, position: usize, shows_all: bool) -> Vec<usize> {
    let nodes = tree.nodes();
    let children = &nodes[position].children;
    if shows_all || children.len() <= CHILDREN_SHOWN {
        return children.clone();
    }
    let mut ranked = children.clone();
    ranked.sort_by_key(|child| {
        let node = &nodes[*child];
        let size = node.counts.operations + node.counts.files + node.counts.functions;
        (Reverse(node.connections), Reverse(size), *child)
    });
    ranked.truncate(CHILDREN_SHOWN);
    ranked.sort_unstable();
    ranked
}

fn shown_nodes(tree: &Tree, places: &[Place], is_open: &[bool]) -> Vec<ViewNode> {
    let nodes = tree.nodes();
    let mut shown = Vec::new();
    let mut rests: BTreeMap<usize, (usize, Counts)> = BTreeMap::new();
    for (position, node) in nodes.iter().enumerate().skip(1) {
        match places[position] {
            Place::Node(drawn) if drawn == position => {
                shown.push(view_node(tree, position, is_open[position]));
            }
            Place::RestOf(parent) if node.parent == Some(parent) => {
                let (count, counts) = rests.entry(parent).or_default();
                *count += 1;
                counts.add(node.counts);
            }
            _ => {}
        }
    }
    for (parent, (count, counts)) in rests {
        shown.push(ViewNode {
            id: id_of(tree, Place::RestOf(parent)),
            parent: shown_parent(tree, parent),
            kind: NodeKind::Rest,
            label: format!("{count} more"),
            is_open: false,
            child_count: count,
            counts,
        });
    }
    shown
}

fn view_node(tree: &Tree, position: usize, is_open: bool) -> ViewNode {
    let node = &tree.nodes()[position];
    ViewNode {
        id: node.id.clone(),
        parent: node.parent.and_then(|parent| shown_parent(tree, parent)),
        kind: node.kind,
        label: node.label.clone(),
        is_open: is_open && !node.children.is_empty(),
        child_count: node.children.len(),
        counts: node.counts,
    }
}

/// The id a child of `parent` names as its parent; `None` for the root,
/// which is not drawn.
fn shown_parent(tree: &Tree, parent: usize) -> Option<String> {
    let node = &tree.nodes()[parent];
    node.parent.map(|_| node.id.clone())
}

fn id_of(tree: &Tree, place: Place) -> String {
    match place {
        Place::Node(position) => tree.nodes()[position].id.clone(),
        Place::RestOf(parent) => format!("{}{REST_SUFFIX}", tree.nodes()[parent].id),
    }
}

/// Every relationship moved to where each end is drawn, and counted; one
/// between two things drawn in the same place is left out.
fn combined_relationships(tree: &Tree, places: &[Place]) -> Vec<ViewRelationship> {
    let mut counted: BTreeMap<(Place, Place, RelationshipKind), usize> = BTreeMap::new();
    for relationship in tree.relationships() {
        let from = places[relationship.from];
        let to = places[relationship.to];
        if from == to {
            continue;
        }
        *counted.entry((from, to, relationship.kind)).or_default() += 1;
    }
    counted
        .into_iter()
        .map(|((from, to, kind), count)| ViewRelationship {
            from: id_of(tree, from),
            to: id_of(tree, to),
            kind,
            count,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{Call, Facts};

    fn open(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn call(file: &str, operation: &str) -> Call {
        Call {
            file: file.to_owned(),
            function: None,
            service: "#api:billing".to_owned(),
            operation: operation.to_owned(),
            is_declared: false,
        }
    }

    fn two_callers() -> Tree {
        Tree::build(&Facts {
            calls: vec![
                call("#web:app:pay.ts", "POST /charges"),
                call("#web:app:refund.ts", "POST /refunds"),
            ],
            ..Facts::default()
        })
    }

    #[test]
    fn with_nothing_open_only_repositories_show() {
        let tree = two_callers();

        let shown = view(&tree, &BTreeSet::new());

        let ids: Vec<&str> = shown.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["#api", "#web"]);
    }

    #[test]
    fn calls_between_closed_repositories_are_one_counted_relationship() {
        let tree = two_callers();

        let shown = view(&tree, &BTreeSet::new());

        assert_eq!(
            shown.relationships,
            [ViewRelationship {
                from: "#web".to_owned(),
                to: "#api".to_owned(),
                kind: RelationshipKind::Calls,
                count: 2,
            }]
        );
    }

    #[test]
    fn opening_a_repository_moves_its_end_to_its_services() {
        let tree = two_callers();

        let shown = view(&tree, &open(&["#web"]));

        let [relationship] = shown.relationships.as_slice() else {
            panic!("expected one relationship");
        };
        assert_eq!(relationship.from, "#web:app");
        assert_eq!(relationship.to, "#api");
    }

    #[test]
    fn a_cluster_inside_a_closed_one_stays_hidden() {
        let tree = two_callers();

        let shown = view(&tree, &open(&["#web:app"]));

        assert!(shown.nodes.iter().all(|node| node.id != "#web:app"));
    }

    #[test]
    fn relationships_inside_one_shown_node_are_left_out() {
        let tree = Tree::build(&Facts {
            imports: vec![("#web:app:a.ts".to_owned(), "#web:app:b.ts".to_owned())],
            ..Facts::default()
        });

        let shown = view(&tree, &BTreeSet::new());

        assert_eq!(shown.relationships, []);
    }

    fn many_callers(count: usize) -> Tree {
        let calls = (0..count)
            .map(|index| call(&format!("#web:app:{index:03}.ts"), "POST /charges"))
            .collect();
        let mut facts = Facts {
            calls,
            ..Facts::default()
        };
        facts.imports.push((
            "#web:app:quiet.ts".to_owned(),
            "#web:app:other_quiet.ts".to_owned(),
        ));
        Tree::build(&facts)
    }

    #[test]
    fn a_crowded_cluster_gathers_its_least_connected_children() {
        let tree = many_callers(CHILDREN_SHOWN);

        let shown = view(&tree, &open(&["#web", "#web:app"]));

        let rest = shown.nodes.iter().find(|node| node.kind == NodeKind::Rest);
        assert_eq!(rest.map(|node| node.label.as_str()), Some("2 more"));
    }

    #[test]
    fn opening_the_rest_shows_every_child() {
        let tree = many_callers(CHILDREN_SHOWN);

        let shown = view(&tree, &open(&["#web", "#web:app", "#web:app+rest"]));

        let children = shown
            .nodes
            .iter()
            .filter(|node| node.parent.as_deref() == Some("#web:app"))
            .count();
        assert_eq!(children, CHILDREN_SHOWN + 2);
    }

    #[test]
    fn relationships_of_gathered_children_end_at_the_rest() {
        let tree = many_callers(CHILDREN_SHOWN);

        let shown = view(&tree, &open(&["#web", "#web:app"]));

        let calls_from_shown = shown
            .relationships
            .iter()
            .filter(|relationship| relationship.kind == RelationshipKind::Calls)
            .count();
        assert_eq!(calls_from_shown, CHILDREN_SHOWN);
    }
}
