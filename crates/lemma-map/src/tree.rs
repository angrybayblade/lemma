//! The clusters: every repository, service, operation, directory, file and
//! function of a workspace as one tree, and the relationships between the
//! tree's leaves.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use serde::Serialize;

use crate::facts::{Call, Facts, Operation, Route};

/// The id of the tree's root, the workspace.
const ROOT: &str = "workspace";

/// The service code outside every service belongs to.
const OUTSIDE_SERVICES: &str = "other";

/// What a node of the tree stands for. Children are listed in this order,
/// so a service's operations come before its code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// The root.
    Workspace,
    /// A repository the workspace names.
    Repository,
    /// A service, or the code outside every service of a repository.
    Service,
    /// A service's operations, grouped by path.
    Operations,
    /// The operations whose paths start with one prefix.
    PathGroup,
    /// One operation, `METHOD /path`.
    Operation,
    /// A directory, or a chain of directories each holding only the next.
    Directory,
    /// A source file.
    File,
    /// A function, method or other definition in a file.
    Function,
    /// Only in a view: the children of an open cluster that are not shown,
    /// as one node.
    Rest,
}

impl NodeKind {
    /// Whether a node of this kind only groups others, so a chain of them
    /// each holding one of the same kind reads better as one node.
    fn groups_by_path(self) -> bool {
        matches!(self, Self::Directory | Self::PathGroup)
    }
}

/// How two leaves of the tree are related. Combined into one relationship
/// between whatever a view shows of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipKind {
    /// A file imports another.
    Imports,
    /// Code calls an operation, as inference matched the request's
    /// method and path: a request to another host can match by mistake.
    Calls,
    /// Code calls an operation, as a description's link declares it.
    Links,
    /// An operation is handled by code in a file.
    HandledBy,
    /// Code calls a function, matched by name: approximate.
    CallsFunction,
    /// Code calls a function, as its language server reports: exact. Only
    /// in chains, which ask a server about the symbols near the pinned one.
    CallsExactly,
}

/// How many operations, files and functions a node holds, itself included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// Operations.
    pub operations: usize,
    /// Source files.
    pub files: usize,
    /// Functions.
    pub functions: usize,
}

impl Counts {
    fn of(kind: NodeKind) -> Self {
        Self {
            operations: usize::from(kind == NodeKind::Operation),
            files: usize::from(kind == NodeKind::File),
            functions: usize::from(kind == NodeKind::Function),
        }
    }

    /// Adds `other`'s counts to these.
    pub(crate) fn add(&mut self, other: Self) {
        self.operations += other.operations;
        self.files += other.files;
        self.functions += other.functions;
    }
}

/// One node: a cluster that can be opened, or a leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Stable within one set of facts: a Lemma name where one exists
    /// (`#web:api:src/client.ts`), and for groupings a name built from it.
    pub id: String,
    /// What it stands for.
    pub kind: NodeKind,
    /// What to show.
    pub label: String,
    /// Its parent's position; `None` for the root.
    pub parent: Option<usize>,
    /// Its children's positions, in display order.
    pub children: Vec<usize>,
    /// What it holds.
    pub counts: Counts,
    /// How many relationships touch what it holds, at either end.
    pub connections: usize,
}

/// A relationship between two leaves, by their positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Relationship {
    pub from: usize,
    pub to: usize,
    pub kind: RelationshipKind,
}

/// A workspace's nodes, each after its parent, and the relationships
/// between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    nodes: Vec<Node>,
    positions: BTreeMap<String, usize>,
    relationships: Vec<Relationship>,
    /// For each node, one past the position of its last descendant: a
    /// node's subtree is the positions from it up to this.
    subtree_ends: Vec<usize>,
    /// For each node, the relationships starting at it.
    outgoing: Vec<Vec<usize>>,
    /// For each node, the relationships ending at it.
    incoming: Vec<Vec<usize>>,
}

impl Tree {
    /// Builds the tree `facts` describe.
    pub fn build(facts: &Facts) -> Self {
        let mut builder = Builder::new();
        for (function, file) in &facts.definitions {
            builder.add_definition(function, file);
        }
        for operation in &facts.operations {
            builder.add_documented_operation(operation);
        }
        for (file, imported) in &facts.imports {
            builder.add_import(file, imported);
        }
        for route in &facts.routes {
            builder.add_route(route);
        }
        for call in &facts.calls {
            builder.add_call(call);
        }
        for (caller, callee) in &facts.function_calls {
            builder.add_function_call(caller, callee);
        }
        builder.merge_chains();
        builder.freeze()
    }

    /// Every node, each after its parent; the root is first.
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// The position of the node with `id`.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.positions.get(id).copied()
    }

    pub(crate) fn relationships(&self) -> &[Relationship] {
        &self.relationships
    }

    /// The positions of the node at `position` and everything under it.
    pub(crate) fn subtree(&self, position: usize) -> Range<usize> {
        position
            ..self
                .subtree_ends
                .get(position)
                .copied()
                .unwrap_or(position + 1)
    }

    /// The relationships starting at the node at `position`.
    pub(crate) fn outgoing(&self, position: usize) -> &[usize] {
        self.outgoing.get(position).map_or(&[], Vec::as_slice)
    }

    /// The relationships ending at the node at `position`.
    pub(crate) fn incoming(&self, position: usize) -> &[usize] {
        self.incoming.get(position).map_or(&[], Vec::as_slice)
    }

    /// Whether the node `id` sits in a repository's code outside every
    /// service, such as its examples and scripts.
    pub fn is_outside_services(&self, id: &str) -> bool {
        let Some(position) = self.position(id) else {
            return false;
        };
        let nodes = &self.nodes;
        let is_outside = |at: usize| {
            nodes[at].kind == NodeKind::Service
                && nodes[at].id.rsplit(':').next() == Some(OUTSIDE_SERVICES)
        };
        is_outside(position) || self.ancestors(position).into_iter().any(is_outside)
    }

    /// The ids of the functions handling the operation `id`, in id order;
    /// empty for a node that is not an operation or has no handler found.
    pub fn handlers_of(&self, id: &str) -> Vec<&str> {
        let Some(position) = self.position(id) else {
            return Vec::new();
        };
        let mut handlers: Vec<&str> = self.outgoing[position]
            .iter()
            .map(|&index| self.relationships[index])
            .filter(|relationship| relationship.kind == RelationshipKind::HandledBy)
            .map(|relationship| self.nodes[relationship.to].id.as_str())
            .collect();
        handlers.sort_unstable();
        handlers.dedup();
        handlers
    }

    /// The nodes above the one at `position`, outermost first, the root left out.
    pub(crate) fn ancestors(&self, position: usize) -> Vec<usize> {
        let mut above = Vec::new();
        let mut current = self.nodes.get(position).and_then(|node| node.parent);
        while let Some(parent) = current {
            let node = &self.nodes[parent];
            if node.parent.is_some() {
                above.push(parent);
            }
            current = node.parent;
        }
        above.reverse();
        above
    }
}

/// A node while the tree is being built, found by id.
#[derive(Debug)]
struct Draft {
    kind: NodeKind,
    label: String,
    parent: Option<String>,
    children: BTreeSet<String>,
}

/// Collects nodes by id, so a node named by several facts is added once.
#[derive(Debug)]
struct Builder {
    drafts: BTreeMap<String, Draft>,
    relationships: BTreeSet<(String, String, RelationshipKind)>,
}

impl Builder {
    fn new() -> Self {
        let root = Draft {
            kind: NodeKind::Workspace,
            label: ROOT.to_owned(),
            parent: None,
            children: BTreeSet::new(),
        };
        Self {
            drafts: BTreeMap::from([(ROOT.to_owned(), root)]),
            relationships: BTreeSet::new(),
        }
    }

    fn add(&mut self, id: &str, kind: NodeKind, label: &str, parent: &str) {
        if self.drafts.contains_key(id) {
            return;
        }
        let draft = Draft {
            kind,
            label: label.to_owned(),
            parent: Some(parent.to_owned()),
            children: BTreeSet::new(),
        };
        self.drafts.insert(id.to_owned(), draft);
        if let Some(parent) = self.drafts.get_mut(parent) {
            parent.children.insert(id.to_owned());
        }
    }

    /// Adds `service` and its repository; `None` when it is not named
    /// `#repository:service`.
    fn add_service(&mut self, service: &str) -> Option<()> {
        let (repository, name) = service.split_once(':')?;
        self.add(repository, NodeKind::Repository, repository, ROOT);
        let label = if name == OUTSIDE_SERVICES {
            "outside services"
        } else {
            name
        };
        self.add(service, NodeKind::Service, label, repository);
        Some(())
    }

    /// Adds `file` and the directories above it; `None` when it is not
    /// named `#repository:service:path`.
    fn add_file(&mut self, file: &str) -> Option<()> {
        let (service, path) = split_file(file)?;
        self.add_service(service)?;
        let mut parent = service.to_owned();
        let mut segments: Vec<&str> = path.split('/').collect();
        let name = segments.pop().unwrap_or(path);
        let mut directory = String::new();
        for segment in segments {
            directory.push_str(segment);
            directory.push('/');
            let id = format!("{service}:{directory}");
            self.add(&id, NodeKind::Directory, segment, &parent);
            parent = id;
        }
        self.add(file, NodeKind::File, name, &parent);
        Some(())
    }

    fn add_definition(&mut self, function: &str, file: &str) {
        if self.add_file(file).is_none() || function == file {
            return;
        }
        let label = function
            .strip_prefix(file)
            .and_then(|rest| rest.strip_prefix("::"))
            .unwrap_or(function);
        self.add(function, NodeKind::Function, label, file);
    }

    fn add_documented_operation(&mut self, operation: &Operation) {
        self.add_operation(&operation.service, &operation.name);
    }

    /// Adds the operation `name` of `service` under its path's groups and
    /// returns its id.
    fn add_operation(&mut self, service: &str, name: &str) -> Option<String> {
        self.add_service(service)?;
        let operations = format!("{service}[]");
        self.add(&operations, NodeKind::Operations, "operations", service);
        let id = format!("{service}[{name}]");
        // An operation named rather than routed (a function another
        // service invokes) has no path to group it by.
        let Some((method, path)) = name.split_once(' ') else {
            self.add(&id, NodeKind::Operation, name, &operations);
            return Some(id);
        };
        let mut segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let last = segments.pop().unwrap_or_default();
        let mut parent = operations;
        let mut prefix = String::new();
        for segment in segments {
            prefix.push('/');
            prefix.push_str(segment);
            let id = format!("{service}[{prefix}/]");
            self.add(&id, NodeKind::PathGroup, segment, &parent);
            parent = id;
        }
        self.add(
            &id,
            NodeKind::Operation,
            &format!("{method} /{last}"),
            &parent,
        );
        Some(id)
    }

    fn add_import(&mut self, file: &str, imported: &str) {
        if self.add_file(file).is_none() || self.add_file(imported).is_none() {
            return;
        }
        self.relate(file, imported, RelationshipKind::Imports);
    }

    fn add_route(&mut self, route: &Route) {
        if self.add_file(&route.file).is_none() {
            return;
        }
        let Some(operation) = self.add_operation(&route.service, &route.operation) else {
            return;
        };
        let handler = match &route.function {
            Some(function) => {
                self.add_definition(function, &route.file);
                function
            }
            None => &route.file,
        };
        self.relate(&operation, handler, RelationshipKind::HandledBy);
    }

    fn add_call(&mut self, call: &Call) {
        if self.add_file(&call.file).is_none() {
            return;
        }
        let caller = match &call.function {
            Some(function) => {
                self.add_definition(function, &call.file);
                function
            }
            None => &call.file,
        };
        let Some(operation) = self.add_operation(&call.service, &call.operation) else {
            return;
        };
        let kind = if call.is_declared {
            RelationshipKind::Links
        } else {
            RelationshipKind::Calls
        };
        self.relate(caller, &operation, kind);
    }

    /// Relates `calling` to `called` when both are already in the tree:
    /// both come from definitions, so a name that matched nothing is left out.
    fn add_function_call(&mut self, calling: &str, called: &str) {
        if calling == called
            || !self.drafts.contains_key(calling)
            || !self.drafts.contains_key(called)
        {
            return;
        }
        self.relate(calling, called, RelationshipKind::CallsFunction);
    }

    fn relate(&mut self, from: &str, to: &str, kind: RelationshipKind) {
        self.relationships
            .insert((from.to_owned(), to.to_owned(), kind));
    }

    /// Makes each run of directories (or path groups) that each hold only
    /// the next one node: `src/server/routes` instead of three clicks.
    fn merge_chains(&mut self) {
        let groupings: Vec<String> = self
            .drafts
            .iter()
            .filter(|(_, draft)| draft.kind.groups_by_path())
            .map(|(id, _)| id.clone())
            .collect();
        for id in groupings {
            while self.absorb_only_child(&id) {}
        }
    }

    /// Takes `id`'s only child into it when that child is the same kind of
    /// grouping; whether it did.
    fn absorb_only_child(&mut self, id: &str) -> bool {
        let Some(child_id) = self.only_child_of_same_kind(id) else {
            return false;
        };
        let Some(child) = self.drafts.remove(&child_id) else {
            return false;
        };
        for grandchild in &child.children {
            if let Some(draft) = self.drafts.get_mut(grandchild) {
                draft.parent = Some(id.to_owned());
            }
        }
        let Some(draft) = self.drafts.get_mut(id) else {
            return false;
        };
        draft.label = format!("{}/{}", draft.label, child.label);
        draft.children = child.children;
        true
    }

    fn only_child_of_same_kind(&self, id: &str) -> Option<String> {
        let draft = self.drafts.get(id)?;
        if draft.children.len() != 1 {
            return None;
        }
        let child_id = draft.children.first()?;
        let child = self.drafts.get(child_id)?;
        (child.kind == draft.kind).then(|| child_id.clone())
    }

    /// Lays the drafts out from the root, each node after its parent and
    /// children in display order, and counts what each holds.
    fn freeze(self) -> Tree {
        let mut nodes: Vec<Node> = Vec::with_capacity(self.drafts.len());
        let mut positions = BTreeMap::new();
        let mut pending: Vec<(&str, Option<usize>)> = vec![(ROOT, None)];
        while let Some((id, parent)) = pending.pop() {
            let Some(draft) = self.drafts.get(id) else {
                continue;
            };
            let position = nodes.len();
            positions.insert(id.to_owned(), position);
            if let Some(parent) = parent.and_then(|parent| nodes.get_mut(parent)) {
                parent.children.push(position);
            }
            nodes.push(Node {
                id: id.to_owned(),
                kind: draft.kind,
                label: draft.label.clone(),
                parent,
                children: Vec::new(),
                counts: Counts::of(draft.kind),
                connections: 0,
            });
            let children = self.children_in_order(draft);
            pending.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|child| (child, Some(position))),
            );
        }
        let relationships = self.positioned_relationships(&positions);
        for relationship in &relationships {
            nodes[relationship.from].connections += 1;
            nodes[relationship.to].connections += 1;
        }
        count_held(&mut nodes);
        let mut outgoing = vec![Vec::new(); nodes.len()];
        let mut incoming = vec![Vec::new(); nodes.len()];
        for (index, relationship) in relationships.iter().enumerate() {
            outgoing[relationship.from].push(index);
            incoming[relationship.to].push(index);
        }
        Tree {
            subtree_ends: subtree_ends(&nodes),
            nodes,
            positions,
            relationships,
            outgoing,
            incoming,
        }
    }

    fn children_in_order<'a>(&'a self, draft: &'a Draft) -> Vec<&'a str> {
        let mut children: Vec<(NodeKind, &str, &str)> = draft
            .children
            .iter()
            .filter_map(|id| {
                let child = self.drafts.get(id)?;
                Some((child.kind, child.label.as_str(), id.as_str()))
            })
            .collect();
        children.sort_unstable();
        children.into_iter().map(|(_, _, id)| id).collect()
    }

    fn positioned_relationships(&self, positions: &BTreeMap<String, usize>) -> Vec<Relationship> {
        self.relationships
            .iter()
            .filter_map(|(from, to, kind)| {
                Some(Relationship {
                    from: *positions.get(from)?,
                    to: *positions.get(to)?,
                    kind: *kind,
                })
            })
            .collect()
    }
}

/// For each node, one past its last descendant's position. Descendants
/// follow their node without a gap, so each node's end is the furthest
/// end among its children, or itself plus one.
fn subtree_ends(nodes: &[Node]) -> Vec<usize> {
    let mut ends: Vec<usize> = (1..=nodes.len()).collect();
    for position in (0..nodes.len()).rev() {
        if let Some(parent) = nodes[position].parent {
            ends[parent] = ends[parent].max(ends[position]);
        }
    }
    ends
}

/// Adds each node's counts and connections to its parent's. Children come
/// after their parent, so going backwards finishes a node before its parent.
fn count_held(nodes: &mut [Node]) {
    for position in (0..nodes.len()).rev() {
        let node = &nodes[position];
        let (counts, connections, parent) = (node.counts, node.connections, node.parent);
        if let Some(parent) = parent.and_then(|parent| nodes.get_mut(parent)) {
            parent.counts.add(counts);
            parent.connections += connections;
        }
    }
}

/// Splits `#repository:service:path` into `#repository:service` and the
/// path.
fn split_file(file: &str) -> Option<(&str, &str)> {
    let (repository, rest) = file.split_once(':')?;
    let (service, path) = rest.split_once(':')?;
    let service_length = repository.len() + 1 + service.len();
    Some((file.get(..service_length)?, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels_under(tree: &Tree, id: &str) -> Vec<String> {
        let position = tree.position(id).unwrap();
        tree.nodes()[position]
            .children
            .iter()
            .map(|child| tree.nodes()[*child].label.clone())
            .collect()
    }

    fn definition(function: &str, file: &str) -> (String, String) {
        (function.to_owned(), file.to_owned())
    }

    #[test]
    fn files_sit_under_their_service_and_repository() {
        let facts = Facts {
            definitions: vec![definition("#web:app:src/a.ts::load", "#web:app:src/a.ts")],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        assert_eq!(labels_under(&tree, "workspace"), ["#web"]);
        assert_eq!(labels_under(&tree, "#web"), ["app"]);
        assert_eq!(labels_under(&tree, "#web:app"), ["src"]);
        assert_eq!(labels_under(&tree, "#web:app:src/a.ts"), ["load"]);
    }

    #[test]
    fn a_chain_of_single_directories_is_one_node() {
        let facts = Facts {
            definitions: vec![definition("#web:app:a/b/c/d.ts", "#web:app:a/b/c/d.ts")],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        assert_eq!(labels_under(&tree, "#web:app"), ["a/b/c"]);
        assert_eq!(labels_under(&tree, "#web:app:a/"), ["d.ts"]);
    }

    #[test]
    fn operations_are_grouped_by_path_before_the_code() {
        let operation = |name: &str| Operation {
            service: "#api:billing".to_owned(),
            name: name.to_owned(),
        };
        let facts = Facts {
            operations: vec![operation("GET /v1/invoices"), operation("POST /v1/refunds")],
            definitions: vec![definition("#api:billing:main.go", "#api:billing:main.go")],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        assert_eq!(
            labels_under(&tree, "#api:billing"),
            ["operations", "main.go"]
        );
        assert_eq!(labels_under(&tree, "#api:billing[]"), ["v1"]);
        assert_eq!(
            labels_under(&tree, "#api:billing[/v1/]"),
            ["GET /invoices", "POST /refunds"]
        );
    }

    #[test]
    fn a_repository_counts_everything_it_holds() {
        let facts = Facts {
            operations: vec![Operation {
                service: "#api:billing".to_owned(),
                name: "GET /v1".to_owned(),
            }],
            definitions: vec![
                definition("#api:billing:a.go::A", "#api:billing:a.go"),
                definition("#api:billing:a.go::B", "#api:billing:a.go"),
            ],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        let repository = &tree.nodes()[tree.position("#api").unwrap()];
        assert_eq!(
            repository.counts,
            Counts {
                operations: 1,
                files: 1,
                functions: 2
            }
        );
    }

    #[test]
    fn a_call_between_known_functions_relates_them() {
        let facts = Facts {
            definitions: vec![
                definition("#web:app:a.ts::load", "#web:app:a.ts"),
                definition("#web:app:b.ts::fetch", "#web:app:b.ts"),
            ],
            function_calls: vec![
                (
                    "#web:app:a.ts::load".to_owned(),
                    "#web:app:b.ts::fetch".to_owned(),
                ),
                (
                    "#web:app:a.ts::load".to_owned(),
                    "#web:app:c.ts::missing".to_owned(),
                ),
            ],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        let kinds: Vec<RelationshipKind> = tree
            .relationships()
            .iter()
            .map(|relationship| relationship.kind)
            .collect();
        assert_eq!(kinds, [RelationshipKind::CallsFunction]);
    }

    #[test]
    fn a_named_operation_is_labelled_by_its_name_and_handled_by_its_function() {
        let facts = Facts {
            routes: vec![Route {
                service: "#jobs:serverless".to_owned(),
                operation: "execute_action".to_owned(),
                file: "#jobs:serverless:tools.py".to_owned(),
                function: Some("#jobs:serverless:tools.py::execute_action".to_owned()),
            }],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        assert_eq!(
            labels_under(&tree, "#jobs:serverless[]"),
            ["execute_action"]
        );
        let [relationship] = tree.relationships() else {
            panic!("expected one relationship");
        };
        assert_eq!(
            tree.nodes()[relationship.to].id,
            "#jobs:serverless:tools.py::execute_action"
        );
    }

    #[test]
    fn code_outside_every_service_is_known_as_such() {
        let facts = Facts {
            definitions: vec![
                definition("#web:other:scripts/a.ts::seed", "#web:other:scripts/a.ts"),
                definition("#web:app:src/a.ts::load", "#web:app:src/a.ts"),
            ],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        assert!(tree.is_outside_services("#web:other:scripts/a.ts::seed"));
        assert!(!tree.is_outside_services("#web:app:src/a.ts::load"));
    }

    #[test]
    fn an_operation_is_handled_by_the_functions_its_routes_name() {
        let facts = Facts {
            routes: vec![Route {
                service: "#jobs:serverless".to_owned(),
                operation: "execute_action".to_owned(),
                file: "#jobs:serverless:tools.py".to_owned(),
                function: Some("#jobs:serverless:tools.py::execute_action".to_owned()),
            }],
            ..Facts::default()
        };
        let tree = Tree::build(&facts);

        let handlers = tree.handlers_of("#jobs:serverless[execute_action]");

        assert_eq!(handlers, ["#jobs:serverless:tools.py::execute_action"]);
    }

    #[test]
    fn code_outside_services_is_labelled_so() {
        let facts = Facts {
            definitions: vec![definition("#web:other:x.ts", "#web:other:x.ts")],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        assert_eq!(labels_under(&tree, "#web"), ["outside services"]);
    }

    fn pay_call(is_declared: bool) -> Call {
        Call {
            file: "#web:app:pay.ts".to_owned(),
            function: Some("#web:app:pay.ts::pay".to_owned()),
            service: "#api:billing".to_owned(),
            operation: "POST /charges".to_owned(),
            is_declared,
        }
    }

    #[test]
    fn a_call_relates_its_function_to_the_operation() {
        let facts = Facts {
            calls: vec![pay_call(false)],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        let [relationship] = tree.relationships() else {
            panic!("expected one relationship");
        };
        assert_eq!(tree.nodes()[relationship.from].id, "#web:app:pay.ts::pay");
        assert_eq!(
            tree.nodes()[relationship.to].id,
            "#api:billing[POST /charges]"
        );
        assert_eq!(relationship.kind, RelationshipKind::Calls);
    }

    #[test]
    fn a_declared_call_is_a_link() {
        let facts = Facts {
            calls: vec![pay_call(true)],
            ..Facts::default()
        };

        let tree = Tree::build(&facts);

        let kinds: Vec<RelationshipKind> = tree
            .relationships()
            .iter()
            .map(|relationship| relationship.kind)
            .collect();
        assert_eq!(kinds, [RelationshipKind::Links]);
    }
}
