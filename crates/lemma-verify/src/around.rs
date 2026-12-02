//! Whether a name a change newly requires is written anywhere in a
//! consumer's repository.
//!
//! A function passed its request (`axios.post(url, data)`) says nothing
//! about what is in it, so a newly required field it never names may be
//! set by a caller. But a name no file of the repository writes cannot be
//! set by any caller there, and the request lacks it for certain. So for
//! the few names a change newly requires, a consumer's repository is
//! searched for the word, outside the files that name it and send
//! nothing: every document the description names, the code of a
//! generated client, and the code of the service that requires it.
//!
//! The search reads every file of a clone, so it is made only where its
//! answer can change a finding (`extract::named_around`), and once for
//! all the names a service newly requires.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::manifest::{Manifest, Repository, Role};

/// The names each operation requires in a request, by snapshot, as the
/// services' documents are read.
#[derive(Default)]
pub(crate) struct Required {
    /// By service and operation: the names required at the base, and at
    /// the head.
    by_operation: BTreeMap<(String, String), [BTreeSet<String>; 2]>,
}

impl Required {
    /// Notes that `service`'s `operation` requires `name` in `snapshots`.
    /// A repository read once, for both snapshots, requires nothing newly.
    pub(crate) fn note(&mut self, service: &str, operation: &str, snapshots: &[&str], name: &str) {
        let at = match snapshots {
            ["base"] => 0,
            ["head"] => 1,
            _ => return,
        };
        let key = (service.to_owned(), operation.to_owned());
        self.by_operation.entry(key).or_default()[at].insert(name.to_owned());
    }

    /// For each service, the names an operation of it requires at the
    /// head and did not at the base.
    fn newly(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut newly: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for ((service, _), [base, head]) in &self.by_operation {
            let names: Vec<&String> = head.difference(base).collect();
            if !names.is_empty() {
                let of_service = newly.entry(service.clone()).or_default();
                of_service.extend(names.into_iter().cloned());
            }
        }
        newly
    }
}

/// One search: a clone, the commit read, and the service whose names
/// were looked for.
type Search = (PathBuf, Option<String>, String);

/// The newly required names, and which consumers' repositories write them.
pub(crate) struct Around<'m> {
    manifest: &'m Manifest,
    newly: BTreeMap<String, BTreeSet<String>>,
    /// The names each search found, since several consumers may share a
    /// clone.
    searched: RefCell<BTreeMap<Search, BTreeSet<String>>>,
}

impl<'m> Around<'m> {
    pub(crate) fn new(manifest: &'m Manifest, required: &Required) -> Self {
        Self {
            manifest,
            newly: required.newly(),
            searched: RefCell::default(),
        }
    }

    /// The newly required names some file of `repository` at `commit`
    /// writes, each with the service requiring it, the files that send
    /// nothing left out. A repository that cannot be searched is taken to
    /// write them all: what cannot be ruled out may be sent.
    pub(crate) fn named_in(
        &self,
        repository: &Repository,
        commit: Option<&str>,
    ) -> Vec<(String, String)> {
        let started = std::time::Instant::now();
        let mut named = Vec::new();
        for (service, names) in &self.newly {
            let Some(silent) = silent_paths(self.manifest, service, &repository.path) else {
                continue;
            };
            let written = self.written(repository, commit, (service, names), &silent);
            named.extend(
                names
                    .iter()
                    .filter(|name| written.contains(*name))
                    .map(|name| (service.clone(), name.clone())),
            );
        }
        if !self.newly.is_empty() {
            log::debug!(
                "searched {} for newly required names in {:.0?}: {} written there",
                repository.path.display(),
                started.elapsed(),
                named.len()
            );
        }
        named
    }

    /// Those of `names`, newly required by `service`, that a file of
    /// `repository` outside `silent` writes: one reading of its files for
    /// all of them.
    fn written(
        &self,
        repository: &Repository,
        commit: Option<&str>,
        (service, names): (&String, &BTreeSet<String>),
        silent: &[String],
    ) -> BTreeSet<String> {
        let search = (
            repository.path.clone(),
            commit.map(str::to_owned),
            service.clone(),
        );
        if let Some(found) = self.searched.borrow().get(&search) {
            return found.clone();
        }
        let found = lemma_http::written_words(&repository.path, commit, names, silent)
            .unwrap_or_else(|error| {
                // What cannot be ruled out may be sent: every name counts
                // as written, and the finding is a warning, not an error.
                log::debug!(
                    "could not search {} for newly required names, so each counts as written: {error}",
                    repository.path.display()
                );
                names.clone()
            });
        self.searched.borrow_mut().insert(search, found.clone());
        found
    }
}

/// The paths in the clone at `path` whose files name a field of
/// `service` and send nothing: every document the description names
/// there, a service's or a client's copy alike; the code of a generated
/// client, which names each field of its document and sets none; and
/// `service`'s own route and schema code, with the code described as its
/// own. `None` when the whole clone is the service's, so nothing in it is
/// another's code.
fn silent_paths(manifest: &Manifest, service: &str, path: &Path) -> Option<Vec<String>> {
    let mut silent = Vec::new();
    for (name, repository) in &manifest.repositories {
        if repository.path != path {
            continue;
        }
        silent.extend(repository.specs.iter().cloned());
        silent.extend(repository.generated_from.iter().cloned());
        match repository.role {
            Role::Service if repository.service.as_deref().unwrap_or(name) == service => {
                silent.extend(repository.routes.iter().cloned());
                silent.extend(repository.schemas.iter().cloned());
            }
            Role::Consumer if repository.service.as_deref() == Some(service) => {
                if repository.include.is_empty() {
                    return None;
                }
                silent.extend(repository.include.iter().cloned());
            }
            Role::Client => silent.extend(repository.include.iter().cloned()),
            _ => {}
        }
    }
    silent.sort();
    silent.dedup();
    Some(silent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Change;

    fn repository(path: &str, role: Role) -> Repository {
        Repository {
            path: PathBuf::from(path),
            commit: None,
            role,
            service: None,
            specs: Vec::new(),
            generated: BTreeMap::new(),
            rejects_unknown_fields: false,
            routes: Vec::new(),
            schemas: Vec::new(),
            generated_from: Vec::new(),
            call_names: Vec::new(),
            include: Vec::new(),
        }
    }

    fn manifest(repositories: Vec<(&str, Repository)>) -> Manifest {
        Manifest {
            change: Change {
                repository: "billing".to_owned(),
                base: "HEAD~1".to_owned(),
                head: None,
            },
            repositories: repositories
                .into_iter()
                .map(|(name, repository)| (name.to_owned(), repository))
                .collect(),
            lowered: None,
        }
    }

    #[test]
    fn every_document_and_a_generated_clients_code_send_nothing() {
        let billing = Repository {
            specs: vec!["billing/openapi.json".to_owned()],
            routes: vec!["billing/routes".to_owned()],
            ..repository("/mono", Role::Service)
        };
        let ledger = Repository {
            specs: vec!["ledger/openapi.json".to_owned()],
            routes: vec!["ledger/routes".to_owned()],
            ..repository("/mono", Role::Service)
        };
        let client = Repository {
            specs: vec!["client/openapi.json".to_owned()],
            include: vec!["client/src".to_owned()],
            ..repository("/mono", Role::Client)
        };
        let elsewhere = Repository {
            specs: vec!["openapi.json".to_owned()],
            ..repository("/other", Role::Service)
        };
        let manifest = manifest(vec![
            ("billing", billing),
            ("ledger", ledger),
            ("client", client),
            ("elsewhere", elsewhere),
        ]);

        let silent = silent_paths(&manifest, "billing", Path::new("/mono"));

        // Ledger's document names a field billing requires when one
        // commit adds it to both, and sends nothing; ledger's routes are
        // another service's code, which may call billing.
        let expected = [
            "billing/openapi.json",
            "billing/routes",
            "client/openapi.json",
            "client/src",
            "ledger/openapi.json",
        ];
        assert_eq!(silent.unwrap(), expected);
    }

    #[test]
    fn a_clone_that_is_all_the_requiring_services_code_is_not_searched() {
        let own = Repository {
            service: Some("billing".to_owned()),
            ..repository("/billing", Role::Consumer)
        };
        let manifest = manifest(vec![("billing-code", own)]);

        let silent = silent_paths(&manifest, "billing", Path::new("/billing"));

        assert_eq!(silent, None);
    }

    #[test]
    fn a_name_is_newly_required_where_an_operation_requires_it_only_at_the_head() {
        let mut required = Required::default();
        required.note("api", "POST /v1/users", &["base"], "name");
        required.note("api", "POST /v1/users", &["head"], "name");
        required.note("api", "POST /v1/users", &["head"], "email");
        required.note("api", "GET /v1/users", &["base"], "email");
        required.note("api", "GET /v1/users", &["head"], "email");
        required.note("billing", "POST /v1/charges", &["base", "head"], "currency");

        let newly = required.newly();

        let expected = BTreeMap::from([("api".to_owned(), BTreeSet::from(["email".to_owned()]))]);
        assert_eq!(newly, expected);
    }
}
