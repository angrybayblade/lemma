//! Calls between functions as a language server reported them around one
//! symbol: exact where names are approximate, but only as far out as the
//! server was asked.

use std::collections::{BTreeMap, BTreeSet};

/// The calls a language server reported around one symbol, followed a
/// number of steps each way from it, by map id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExactCalls {
    /// For each node, the functions it calls.
    downstream: BTreeMap<String, Vec<String>>,
    /// For each node, what calls it.
    upstream: BTreeMap<String, Vec<String>>,
    /// The nodes whose callees the server was asked for.
    read_downstream: BTreeSet<String>,
    /// The nodes whose callers the server was asked for.
    read_upstream: BTreeSet<String>,
}

impl ExactCalls {
    /// The calls in `uses` (each `(caller, callee)`) found by following
    /// callers and callees `depth` steps out from `root`, as `lemma graph
    /// --direction both --depth` does: a node nearer than `depth` had its
    /// callers (or callees) read in full; one at `depth` did not.
    pub fn new(root: &str, uses: &[(String, String)], depth: usize) -> Self {
        let mut downstream: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut upstream: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (caller, callee) in uses {
            downstream
                .entry(caller.clone())
                .or_default()
                .push(callee.clone());
            upstream
                .entry(callee.clone())
                .or_default()
                .push(caller.clone());
        }
        Self {
            read_downstream: nearer_than(root, &downstream, depth),
            read_upstream: nearer_than(root, &upstream, depth),
            downstream,
            upstream,
        }
    }

    /// The functions `id` calls, when the server was asked; `None` when it
    /// was not, so names must stand in.
    pub(crate) fn callees_of(&self, id: &str) -> Option<&[String]> {
        read(&self.read_downstream, &self.downstream, id)
    }

    /// What calls `id`, when the server was asked; `None` when it was not.
    pub(crate) fn callers_of(&self, id: &str) -> Option<&[String]> {
        read(&self.read_upstream, &self.upstream, id)
    }
}

fn read<'a>(
    asked: &BTreeSet<String>,
    next: &'a BTreeMap<String, Vec<String>>,
    id: &str,
) -> Option<&'a [String]> {
    asked
        .contains(id)
        .then(|| next.get(id).map_or(&[][..], Vec::as_slice))
}

/// The nodes fewer than `depth` steps from `root` along `next`.
fn nearer_than(root: &str, next: &BTreeMap<String, Vec<String>>, depth: usize) -> BTreeSet<String> {
    let mut reached = BTreeSet::from([root.to_owned()]);
    let mut frontier = vec![root.to_owned()];
    for _ in 1..depth {
        let further: Vec<String> = frontier
            .iter()
            .flat_map(|id| next.get(id).map_or(&[][..], Vec::as_slice))
            .filter(|neighbour| !reached.contains(*neighbour))
            .cloned()
            .collect();
        reached.extend(further.iter().cloned());
        frontier = further;
    }
    reached
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(caller, callee)| ((*caller).to_owned(), (*callee).to_owned()))
            .collect()
    }

    #[test]
    fn nodes_nearer_than_the_depth_were_read() {
        let calls = ExactCalls::new("a", &uses(&[("a", "b"), ("b", "c")]), 2);

        let read = (calls.callees_of("a"), calls.callees_of("b"));

        assert_eq!(
            read,
            (Some(&["b".to_owned()][..]), Some(&["c".to_owned()][..]))
        );
    }

    #[test]
    fn a_node_at_the_depth_was_not_read() {
        let calls = ExactCalls::new("a", &uses(&[("a", "b"), ("b", "c")]), 2);

        let read = calls.callees_of("c");

        assert_eq!(read, None);
    }

    #[test]
    fn a_read_node_with_no_callers_has_none_rather_than_unknown() {
        let calls = ExactCalls::new("a", &uses(&[("a", "b")]), 2);

        let read = calls.callers_of("a");

        assert_eq!(read, Some(&[][..]));
    }
}
