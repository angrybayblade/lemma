//! Finding nodes by name as a person types: every repository, service,
//! operation, directory, file and function, ranked so the likeliest match
//! comes first.

use serde::Serialize;

use crate::tree::{NodeKind, Tree};

/// How many matches a search returns when not told.
pub const DEFAULT_MATCHES: usize = 30;

/// A node found by a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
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
}

/// Every searchable node's name and longer text, lowercased once, so a
/// search per keystroke only compares.
#[derive(Debug, Clone)]
pub struct SearchIndex {
    entries: Vec<Entry>,
}

#[derive(Debug, Clone)]
struct Entry {
    position: usize,
    kind: NodeKind,
    /// The label, lowercased.
    name: String,
    /// What else it is known by, lowercased: an operation's whole
    /// `METHOD /path`, a file's or directory's path.
    text: String,
}

/// How well an entry matches, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    WholeName,
    WholeText,
    NameStart,
    WordStart,
    InName,
    InText,
}

impl SearchIndex {
    /// Indexes every node of `tree` worth finding.
    pub fn new(tree: &Tree) -> Self {
        let entries = tree
            .nodes()
            .iter()
            .enumerate()
            .filter(|(_, node)| is_searchable(node.kind))
            .map(|(position, node)| Entry {
                position,
                kind: node.kind,
                name: node.label.to_lowercase(),
                text: known_as(&node.id, node.kind).to_lowercase(),
            })
            .collect();
        Self { entries }
    }

    /// The nodes matching `query`, ignoring case, at most `limit`, best
    /// first: a whole name, a whole path, then a name's start, a word's start, anywhere
    /// in a name, and anywhere in a path; then repositories and services
    /// before code, shorter names first.
    pub fn search(&self, tree: &Tree, query: &str, limit: usize) -> Vec<SearchHit> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<((Match, u8, usize, usize), usize)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let quality = match_of(entry, &query)?;
                let key = (
                    quality,
                    kind_rank(entry.kind),
                    entry.name.len(),
                    entry.position,
                );
                Some((key, entry.position))
            })
            .collect();
        if found.len() > limit && limit > 0 {
            found.select_nth_unstable(limit - 1);
            found.truncate(limit);
        }
        found.sort_unstable();
        found
            .into_iter()
            .take(limit)
            .map(|(_, position)| hit(tree, position))
            .collect()
    }
}

fn is_searchable(kind: NodeKind) -> bool {
    !matches!(
        kind,
        NodeKind::Workspace | NodeKind::Operations | NodeKind::Rest
    )
}

/// What a node is known by besides its label, from its id: the part after
/// `#repository:service:` for code, the `METHOD /path` for an operation.
fn known_as(id: &str, kind: NodeKind) -> &str {
    match kind {
        NodeKind::Operation | NodeKind::PathGroup => id
            .split_once('[')
            .and_then(|(_, rest)| rest.strip_suffix(']'))
            .unwrap_or(id),
        NodeKind::Directory | NodeKind::File | NodeKind::Function => {
            id.splitn(3, ':').nth(2).unwrap_or(id)
        }
        _ => id,
    }
}

fn match_of(entry: &Entry, query: &str) -> Option<Match> {
    if entry.name == query {
        return Some(Match::WholeName);
    }
    if entry.text == query {
        return Some(Match::WholeText);
    }
    if entry.name.starts_with(query) {
        return Some(Match::NameStart);
    }
    if starts_a_word(&entry.name, query) {
        return Some(Match::WordStart);
    }
    if entry.name.contains(query) {
        return Some(Match::InName);
    }
    entry.text.contains(query).then_some(Match::InText)
}

/// Whether `query` appears in `name` right after a character that is not
/// a letter or digit: `pay` in `create_payment` or `Billing.pay`.
fn starts_a_word(name: &str, query: &str) -> bool {
    name.match_indices(query).any(|(at, _)| {
        name[..at]
            .chars()
            .next_back()
            .is_some_and(|before| !before.is_alphanumeric())
    })
}

fn kind_rank(kind: NodeKind) -> u8 {
    match kind {
        NodeKind::Repository => 0,
        NodeKind::Service => 1,
        NodeKind::Function => 2,
        NodeKind::Operation => 3,
        NodeKind::File => 4,
        NodeKind::PathGroup => 5,
        _ => 6,
    }
}

fn hit(tree: &Tree, position: usize) -> SearchHit {
    let nodes = tree.nodes();
    let node = &nodes[position];
    let above = tree.ancestors(position);
    SearchHit {
        id: node.id.clone(),
        kind: node.kind,
        label: node.label.clone(),
        path: above.iter().map(|&at| nodes[at].label.clone()).collect(),
        ancestors: above.iter().map(|&at| nodes[at].id.clone()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{Facts, Operation};

    fn tree() -> Tree {
        let definition = |function: &str, file: &str| (function.to_owned(), file.to_owned());
        Tree::build(&Facts {
            definitions: vec![
                definition("#web:app:src/pay.ts::pay", "#web:app:src/pay.ts"),
                definition("#web:app:src/pay.ts::create_payment", "#web:app:src/pay.ts"),
                definition("#web:app:src/payroll.ts::repay", "#web:app:src/payroll.ts"),
            ],
            operations: vec![Operation {
                service: "#api:billing".to_owned(),
                name: "POST /v1/payments".to_owned(),
            }],
            ..Facts::default()
        })
    }

    fn ids(hits: &[SearchHit]) -> Vec<&str> {
        hits.iter().map(|hit| hit.id.as_str()).collect()
    }

    #[test]
    fn a_whole_name_comes_before_a_name_that_starts_with_it() {
        let tree = tree();
        let index = SearchIndex::new(&tree);

        let hits = index.search(&tree, "pay", 3);

        assert_eq!(
            ids(&hits),
            [
                "#web:app:src/pay.ts::pay",
                "#web:app:src/pay.ts",
                "#web:app:src/payroll.ts"
            ]
        );
    }

    #[test]
    fn a_word_inside_a_name_comes_before_a_match_mid_word() {
        let tree = tree();
        let index = SearchIndex::new(&tree);

        let hits = index.search(&tree, "pay", 10);

        let order = ids(&hits);
        let word = order.iter().position(|id| id.ends_with("::create_payment"));
        let mid_word = order.iter().position(|id| id.ends_with("::repay"));
        assert!(word < mid_word, "{order:?}");
    }

    #[test]
    fn an_operation_is_found_by_its_whole_path() {
        let tree = tree();
        let index = SearchIndex::new(&tree);

        let hits = index.search(&tree, "post /v1/pay", 5);

        assert_eq!(ids(&hits), ["#api:billing[POST /v1/payments]"]);
    }

    #[test]
    fn a_whole_operation_comes_before_operations_under_it() {
        let tree = Tree::build(&Facts {
            operations: ["GET /v1/tools", "GET /v1/tools/{}"]
                .map(|name| Operation {
                    service: "#api:core".to_owned(),
                    name: name.to_owned(),
                })
                .to_vec(),
            ..Facts::default()
        });
        let index = SearchIndex::new(&tree);

        let hits = index.search(&tree, "GET /v1/tools", 2);

        assert_eq!(hits[0].id, "#api:core[GET /v1/tools]");
    }

    #[test]
    fn a_hit_says_what_to_open_to_show_it() {
        let tree = tree();
        let index = SearchIndex::new(&tree);

        let hits = index.search(&tree, "create_payment", 1);

        assert_eq!(
            hits[0].ancestors,
            ["#web", "#web:app", "#web:app:src/", "#web:app:src/pay.ts"]
        );
    }

    #[test]
    fn an_empty_query_finds_nothing() {
        let tree = tree();
        let index = SearchIndex::new(&tree);

        let hits = index.search(&tree, "  ", 5);

        assert_eq!(hits, []);
    }
}
