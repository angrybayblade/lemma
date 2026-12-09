//! Whether a description still matches the code: one snapshot, compared with
//! what its repositories hold. See `.specs/16-verifying-descriptions.md`.
//!
//! `lemma verify` reports everything here. `lemma check --change` runs the
//! part a change can cause at both snapshots, and reports what it introduced.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use globset::Glob;
use lemma_logic::Engine;

use crate::GraphError;
use crate::address::Address;
use crate::check::{
    self, BASE, CheckOptions, Finding, HEAD, InferredLink, LinkList, NotChecked, Repo, Report,
    Severity,
};
use crate::config::{Level, Runtime, Service};
use crate::repos::{Checkout, tracked_files};

mod outside;
mod uncalled;

pub use outside::{CallsInTests, Candidate, UnreadFiles, WrittenCall};

/// One way a description does not match the code.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct DescriptionFinding {
    /// How serious it is.
    pub severity: Severity,
    /// What is described wrongly: a repository's service or link.
    pub location: String,
    /// The kind of finding, such as `document_missing`.
    pub name: String,
    /// What was found.
    pub message: String,
}

/// What `lemma verify` found.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DescriptionReport {
    /// Findings, most severe first.
    pub findings: Vec<DescriptionFinding>,
    /// Suspected gaps in the description. They never fail the command.
    pub candidates: Vec<Candidate>,
    /// Every link, declared and inferred.
    pub link_list: Option<LinkList>,
    /// Every operation the descriptions declare by name rather than read
    /// from a document, with the code it is: what a link's ends are made of.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub declared_operations: Vec<DeclaredOperation>,
    /// The rows of each derived relation asked for.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub relations: BTreeMap<String, Vec<Vec<String>>>,
    /// Repositories that are not here, so were not looked at.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_checked: Vec<NotChecked>,
    /// What the run read; `None` when the description is too wrong for the
    /// code to be read at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub looked_at: Option<LookedAt>,
}

/// An operation a description declares by name, such as a function another
/// service invokes, with the code it is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct DeclaredOperation {
    /// As links name it: `#repository:services.service.operation`.
    pub address: String,
    /// Where it is in code: `file:Symbol`, the file relative to its
    /// repository.
    pub code: String,
    /// Whether its service calls it (a `client operation`) rather than
    /// provides it.
    pub is_client: bool,
}

/// What a run read, and the requests it saw and could not read. No finding
/// means the code that was read agrees with the description; it says
/// nothing of a request that was not read.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LookedAt {
    /// How many repositories were read.
    pub repositories: usize,
    /// How many operations their services describe.
    pub operations: usize,
    /// How many places in code were read as a call of one of them.
    pub calls: usize,
    /// How many of the operations have at least one such place. The rest
    /// have no caller in what was read: a change to one gives no finding,
    /// whether nothing calls it or its callers were not read.
    pub called_operations: usize,
    /// The calls that look like requests and were not read as calls of a
    /// path, in the order of their files and lines.
    pub unread_requests: Vec<UnreadRequest>,
    /// The places in each repository's tests that write the path of a
    /// described operation: tests are never read as calls.
    pub calls_in_tests: Vec<CallsInTests>,
    /// The files each repository's services include in a language Lemma
    /// has no reader for: no request, route or name in them is read.
    pub unread_files: Vec<UnreadFiles>,
}

/// A call that looks like a request and was not read as a call of a path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct UnreadRequest {
    /// The file, as relations name it: `#web:web:src/api.ts`.
    pub file: String,
    /// The line.
    pub line: u32,
    /// Why it was not read: `joined`, `computed`, `unproven` or `wrapped`.
    pub reason: String,
    /// The path argument as the code writes it, shortened.
    pub written: String,
}

/// The relations [`LookedAt`] and the candidates are counted from, asked
/// of every run.
const LOOKED_AT_RELATIONS: [&str; 6] = [
    "operation",
    "served_at",
    "calls",
    "unread_request",
    "client_operation",
    "calls_client",
];

/// Compares the description at `entry` with the code it describes.
/// Language servers, through `references`, say which anchors nothing calls.
pub fn verify_description<E: Engine>(
    entry: &Path,
    options: &CheckOptions,
    engine: &E,
    references: &mut dyn crate::anchors::References,
) -> Result<DescriptionReport, GraphError> {
    let repos = check::load_manifests(entry, options)?;
    let mut findings = configuration_findings(&repos);
    findings.extend(renames_still_present(&repos));
    findings.extend(client_operations_without_links(&repos));
    let mut relations = options.relations.clone();
    let also_asked = LOOKED_AT_RELATIONS
        .into_iter()
        .filter(|name| !options.relations.iter().any(|asked| asked == name));
    relations.extend(also_asked.map(str::to_owned));
    let listed = CheckOptions {
        list_links: true,
        level: Some(Level::Check),
        relations,
        ..options.clone()
    };
    // A description this wrong can stop inference from reading the code at
    // all; what is wrong with it is then the answer.
    let report = match check::check(entry, &listed, engine, Some(references)) {
        Ok(report) => Some(report),
        Err(_) if has_error(&findings) => None,
        Err(error) => return Err(error),
    };
    if let Some(report) = &report {
        findings.extend(named_findings(report));
        findings.extend(report.link_list.iter().flat_map(redundant_links));
    }
    findings.sort();
    findings.dedup();
    let mut outside = match &report {
        Some(report) => outside::written_outside(&repos, report)?,
        None => outside::Outside::default(),
    };
    if let Some(report) = &report {
        outside
            .candidates
            .extend(uncalled::clients_without_callers(&report.relations));
        outside.candidates.sort();
    }
    let looked_at = report.as_ref().map(|report| LookedAt {
        calls_in_tests: outside.calls_in_tests,
        unread_files: outside::unread_files(&repos),
        ..looked_at(report)
    });
    let (link_list, mut relations, not_checked) = report.map_or_else(
        || (None, BTreeMap::new(), Vec::new()),
        |report| (report.link_list, report.relations, report.not_checked),
    );
    relations.retain(|name, _| options.relations.contains(name));
    Ok(DescriptionReport {
        findings,
        candidates: outside.candidates,
        declared_operations: declared_operations(&repos),
        link_list,
        relations,
        not_checked,
        looked_at,
    })
}

/// Each operation the repositories' descriptions declare by name, at the
/// head, in the order of their addresses.
fn declared_operations(repos: &BTreeMap<String, Repo>) -> Vec<DeclaredOperation> {
    let mut declared = Vec::new();
    for (repository, repo) in repos {
        let local = repo.files[HEAD]
            .services
            .iter()
            .filter(|(service, _)| !service.starts_with('#'));
        for (service, described) in local {
            declared.extend(
                described
                    .exports
                    .operations
                    .iter()
                    .map(|(name, operation)| {
                        let address = Address {
                            repository: (repository != check::SELF).then(|| repository.clone()),
                            service: service.clone(),
                            operation: name.clone(),
                        };
                        DeclaredOperation {
                            address: address.to_string(),
                            code: operation.path.clone(),
                            is_client: operation.is_client,
                        }
                    }),
            );
        }
    }
    declared.sort();
    declared
}

/// What `report`'s run read, from the relations asked of it.
fn looked_at(report: &Report) -> LookedAt {
    let rows = |name: &str| report.relations.get(name).map_or(&[][..], Vec::as_slice);
    // One place in code may be a call of several operations, when the code
    // shows no method: it is still one place.
    let calls: BTreeSet<(&String, &String)> = rows("calls")
        .iter()
        .filter_map(|row| Some((row.get(2)?, row.get(3)?)))
        .collect();
    let mut unread_requests: Vec<UnreadRequest> = rows("unread_request")
        .iter()
        .filter_map(|row| {
            Some(UnreadRequest {
                file: row.first()?.clone(),
                line: row.get(1)?.parse().ok()?,
                reason: row.get(2)?.clone(),
                written: row.get(3)?.clone(),
            })
        })
        .collect();
    unread_requests.sort();
    unread_requests.dedup();
    let described: BTreeSet<&String> = rows("operation")
        .iter()
        .filter_map(|row| row.get(1))
        .collect();
    let called: BTreeSet<&String> = rows("calls")
        .iter()
        .filter_map(|row| row.get(1))
        .filter(|operation| described.contains(operation))
        .collect();
    LookedAt {
        repositories: report.repositories.len(),
        operations: rows("operation").len(),
        calls: calls.len(),
        called_operations: called.len(),
        unread_requests,
        calls_in_tests: Vec::new(),
        unread_files: Vec::new(),
    }
}

fn has_error(findings: &[DescriptionFinding]) -> bool {
    findings
        .iter()
        .any(|finding| finding.severity == Severity::Error)
}

/// The findings a check made that are about the description, which it marks
/// with their names. Contract disagreements have none: they are for
/// `lemma check`.
fn named_findings(report: &Report) -> Vec<DescriptionFinding> {
    report
        .findings
        .iter()
        .filter_map(|finding| {
            Some(DescriptionFinding {
                severity: finding.severity,
                location: finding.link.clone(),
                name: finding.description_name?.to_owned(),
                message: finding.message.clone(),
            })
        })
        .collect()
}

/// Every problem with what `repos` say about themselves at head.
fn configuration_findings(repos: &BTreeMap<String, Repo>) -> Vec<DescriptionFinding> {
    let mut findings = Vec::new();
    for (name, repo) in repos {
        let checkout = &repo.checkouts[HEAD];
        let tracked = tracked_files(checkout);
        let tracked: Option<Vec<&str>> = tracked
            .as_ref()
            .map(|files| files.iter().map(String::as_str).collect());
        for (service_name, service) in &repo.files[HEAD].services {
            let location = format!("{name}:{service_name}");
            if service_name.starts_with('#') {
                findings.extend(unpinned(&location, service));
                continue;
            }
            findings.extend(empty_service(&location, service));
            findings.extend(selection_findings(&location, service, tracked.as_deref()));
            findings.extend(document_findings(&location, service, checkout));
            findings.extend(missing_runtimes(&location, &service.runtime, checkout));
        }
    }
    findings
}

fn finding(severity: Severity, location: &str, name: &str, message: String) -> DescriptionFinding {
    DescriptionFinding {
        severity,
        location: location.to_owned(),
        name: name.to_owned(),
        message,
    }
}

fn unpinned(location: &str, service: &Service) -> Option<DescriptionFinding> {
    let url = service.git.as_ref()?;
    service.reference.is_none().then(|| {
        finding(
            Severity::Warning,
            location,
            "external_unpinned",
            format!("{url} has no pinned commit, so what it is read at can change"),
        )
    })
}

fn empty_service(location: &str, service: &Service) -> Option<DescriptionFinding> {
    (!service.defines_anything()).then(|| {
        finding(
            Severity::Error,
            location,
            "service_empty",
            "reads no files and offers nothing".to_owned(),
        )
    })
}

/// `pattern`'s matches among `files`: a directory or file, or a glob.
fn matches_any(pattern: &str, files: &[&str]) -> bool {
    let directory = format!("{}/", pattern.trim_end_matches('/'));
    if files
        .iter()
        .any(|file| *file == pattern || file.starts_with(&directory))
    {
        return true;
    }
    Glob::new(pattern).is_ok_and(|glob| {
        let matcher = glob.compile_matcher();
        files.iter().any(|file| matcher.is_match(file))
    })
}

fn selection_findings(
    location: &str,
    service: &Service,
    tracked: Option<&[&str]>,
) -> Vec<DescriptionFinding> {
    let Some(tracked) = tracked else {
        return Vec::new();
    };
    let index = &service.index;
    index
        .include
        .iter()
        .chain(&index.exclude)
        .filter(|pattern| !matches_any(pattern, tracked))
        .map(|pattern| {
            finding(
                Severity::Error,
                location,
                "include_matches_nothing",
                format!("`{pattern}` matches no tracked file"),
            )
        })
        .collect()
}

fn document_findings(
    location: &str,
    service: &Service,
    checkout: &Checkout,
) -> Vec<DescriptionFinding> {
    let mut findings = Vec::new();
    for document in &service.exports.openapi {
        let Ok(Some(text)) = checkout.read(document) else {
            findings.push(missing_document(location, document));
            continue;
        };
        let parsed = crate::adapters::parse_document(document, &text).ok();
        let Some(parsed) = parsed.filter(describes_operations) else {
            findings.push(finding(
                Severity::Error,
                location,
                "document_unreadable",
                format!("{document} does not parse, or describes no operations"),
            ));
            continue;
        };
        findings.extend(references_not_followed(location, document, &parsed));
    }
    findings
}

/// A finding for a document that refers to other files or URLs: only
/// references within the document (`#/...`) are followed, so what the
/// others hold is not read. It is an error where a whole path is kept
/// elsewhere, since that path's operations are then missing from every
/// check, and a warning where only parts of an operation are.
fn references_not_followed(
    location: &str,
    name: &str,
    document: &serde_json::Value,
) -> Option<DescriptionFinding> {
    let outside = references_outside(document);
    if outside == 0 {
        return None;
    }
    let paths = document
        .get("paths")
        .and_then(serde_json::Value::as_object)
        .map_or(0, |paths| {
            paths.values().filter(|item| refers_outside(item)).count()
        });
    let (severity, lost) = if paths == 0 {
        (Severity::Warning, "what they hold is not read")
    } else {
        (
            Severity::Error,
            "the operations of those paths are not read",
        )
    };
    Some(finding(
        severity,
        location,
        "document_references_not_followed",
        format!(
            "{name} has {outside} references to other files, {paths} of them for a whole path; they are not followed, so {lost}: export the document bundled into one file"
        ),
    ))
}

/// Whether `value` is a reference to something outside its document.
fn refers_outside(value: &serde_json::Value) -> bool {
    value
        .get("$ref")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|reference| !reference.starts_with('#'))
}

/// How many references under `value` point outside its document.
fn references_outside(value: &serde_json::Value) -> usize {
    let nested: usize = match value {
        serde_json::Value::Object(map) => map.values().map(references_outside).sum(),
        serde_json::Value::Array(items) => items.iter().map(references_outside).sum(),
        _ => 0,
    };
    nested + usize::from(refers_outside(value))
}

fn missing_document(location: &str, document: &str) -> DescriptionFinding {
    finding(
        Severity::Error,
        location,
        "document_missing",
        format!("exports `{document}`, which does not exist"),
    )
}

fn describes_operations(document: &serde_json::Value) -> bool {
    document
        .get("paths")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|paths| !paths.is_empty())
}

fn missing_runtimes(
    location: &str,
    runtime: &Runtime,
    checkout: &Checkout,
) -> Vec<DescriptionFinding> {
    [
        &runtime.python,
        &runtime.node,
        &runtime.bun,
        &runtime.go,
        &runtime.cargo,
    ]
    .into_iter()
    .flatten()
    .filter(|program| !program_exists(program, &checkout.root))
    .map(|program| {
        finding(
            Severity::Error,
            location,
            "runtime_missing",
            format!("`{program}` does not exist"),
        )
    })
    .collect()
}

/// Whether `program`, a path from `root` or a name on `PATH`, exists.
fn program_exists(program: &str, root: &Path) -> bool {
    if program.contains('/') {
        return root.join(program).exists();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
}

/// Renames whose old name still exists, so the claim of a rename is false.
fn renames_still_present(repos: &BTreeMap<String, Repo>) -> Vec<DescriptionFinding> {
    let mut findings = Vec::new();
    for (name, repo) in repos {
        let services = &repo.files[HEAD].services;
        let operations = services.iter().flat_map(|(service_name, service)| {
            service
                .exports
                .operations
                .iter()
                .map(move |(operation, found)| (service_name, operation, found))
        });
        for (service_name, operation_name, operation) in operations {
            let stale = operation
                .previously
                .iter()
                .filter(|old| still_declared(old, services));
            findings.extend(stale.map(|old| {
                finding(
                    Severity::Warning,
                    &format!("{name}:services.{service_name}.{operation_name}"),
                    "previously_still_present",
                    format!("says it was `{old}`, which still exists"),
                )
            }));
        }
    }
    findings
}

/// Client operations no link starts from. A `client operation` says what a
/// service sends and accepts so that a link can compare it with a
/// provider's operation; with no link, nothing reads it, and the call it
/// describes goes unchecked without a sign.
fn client_operations_without_links(repos: &BTreeMap<String, Repo>) -> Vec<DescriptionFinding> {
    let mut linked: BTreeSet<(String, String, String)> = BTreeSet::new();
    for (name, repo) in repos {
        let callers = repo.files[HEAD]
            .graph
            .links
            .iter()
            .filter_map(|link| crate::address::parse_link(link).ok())
            .map(|link| link.caller);
        for caller in callers {
            let repository = caller.repository.unwrap_or_else(|| name.clone());
            linked.insert((repository, caller.service, caller.operation));
        }
    }
    let mut findings = Vec::new();
    for (name, repo) in repos {
        for (service_name, service) in &repo.files[HEAD].services {
            let unlinked = service
                .exports
                .operations
                .iter()
                .filter(|(_, operation)| operation.is_client)
                .filter(|(operation_name, _)| {
                    let key = (
                        name.clone(),
                        service_name.clone(),
                        (*operation_name).clone(),
                    );
                    !linked.contains(&key)
                });
            findings.extend(unlinked.map(|(operation_name, _)| {
                finding(
                    Severity::Warning,
                    &format!("{name}:services.{service_name}.{operation_name}"),
                    "client_operation_without_link",
                    "no link starts from it, so nothing compares what it sends and accepts with a provider".to_owned(),
                )
            }));
        }
    }
    findings
}

/// Whether `old`, written `service.operation`, is still declared.
fn still_declared(old: &str, services: &BTreeMap<String, Service>) -> bool {
    old.rsplit_once('.').is_some_and(|(service, operation)| {
        services
            .get(service)
            .is_some_and(|found| found.exports.operations.contains_key(operation))
    })
}

/// Declared links that inference finds too, and say nothing more.
fn redundant_links(list: &LinkList) -> Vec<DescriptionFinding> {
    let inferred: BTreeSet<(&str, &str)> = list
        .inferred
        .iter()
        .map(
            |InferredLink {
                 repository,
                 operation,
                 ..
             }| { (repository.as_str(), operation.as_str()) },
        )
        .collect();
    list.declared
        .iter()
        .filter(|declared| is_inferred(declared, &inferred))
        .map(|declared| {
            finding(
                Severity::Info,
                declared,
                "link_redundant",
                "inference finds this call too, so the link says nothing more".to_owned(),
            )
        })
        .collect()
}

/// Whether a declared link, `caller -> provider`, names by method and path a
/// call inference found in the caller's repository.
fn is_inferred(declared: &str, inferred: &BTreeSet<(&str, &str)>) -> bool {
    let Ok(link) = crate::address::parse_link(declared) else {
        return false;
    };
    let Some(repository) = link.caller.repository.as_deref() else {
        return false;
    };
    crate::address::is_route(&link.provider.operation)
        && inferred.contains(&(repository, link.provider.operation.as_str()))
}

/// What a change did to the description that `lemma check` must report:
/// documents it deleted and `include`s it emptied.
pub(crate) fn introduced_by_change(
    repos: &BTreeMap<String, Repo>,
    listings: &lemma_http::Listings,
    level: Level,
) -> Vec<Finding> {
    let severity = match level {
        Level::Audit => Severity::Warning,
        Level::Check | Level::Strict => Severity::Error,
    };
    // A repository outside the change reads the same at both snapshots, so
    // it can introduce nothing.
    let changed: Vec<(&String, &Repo)> = repos
        .iter()
        .filter(|(_, repo)| repo.checkouts[BASE] != repo.checkouts[HEAD])
        .collect();
    let at = |snapshot: usize| -> BTreeSet<DescriptionFinding> {
        changed
            .iter()
            .flat_map(|&(name, repo)| change_findings(name, repo, snapshot, listings))
            .collect()
    };
    let after = at(HEAD);
    if after.is_empty() {
        return Vec::new();
    }
    let before = at(BASE);
    after
        .into_iter()
        .filter(|found| !before.contains(found))
        .map(|found| Finding {
            severity,
            link: found.location,
            check: found.name,
            message: found.message,
            introduced: true,
            affects: Vec::new(),
            allowed: None,
            values: BTreeMap::new(),
            derivation: None,
            description_name: None,
        })
        .collect()
}

/// The findings of `repo` at `snapshot` a change to it can cause. Its
/// tracked files come from `listings`, where the check's other passes have
/// listed them already: a large repository takes Git long to list again.
fn change_findings(
    name: &str,
    repo: &Repo,
    snapshot: usize,
    listings: &lemma_http::Listings,
) -> Vec<DescriptionFinding> {
    let checkout = &repo.checkouts[snapshot];
    let listed = listed_tracked(checkout, listings);
    let tracked: Option<Vec<&str>> = listed.as_ref().map(ListedTracked::paths);
    let mut findings = Vec::new();
    for (service_name, service) in &repo.files[snapshot].services {
        if service_name.starts_with('#') {
            continue;
        }
        let location = format!("{name}:{service_name}");
        findings.extend(selection_findings(&location, service, tracked.as_deref()));
        for document in &service.exports.openapi {
            if matches!(checkout.has(document), Ok(false)) {
                findings.push(missing_document(&location, document));
            }
        }
    }
    findings
}

/// A checkout's listing, and the untracked files in it.
struct ListedTracked {
    files: std::sync::Arc<Vec<lemma_http::ListedFile>>,
    untracked: std::sync::Arc<Vec<String>>,
}

impl ListedTracked {
    /// The files Git tracks among those listed.
    fn paths(&self) -> Vec<&str> {
        let untracked: BTreeSet<&str> = self.untracked.iter().map(String::as_str).collect();
        self.files
            .iter()
            .map(|file| file.path.as_str())
            .filter(|path| !untracked.contains(path))
            .collect()
    }
}

/// The listing of `checkout`, with what in it Git does not track; `None`
/// where it cannot be listed.
fn listed_tracked(checkout: &Checkout, listings: &lemma_http::Listings) -> Option<ListedTracked> {
    let commit = checkout.commit.as_deref();
    let files = listings.get(&checkout.root, commit).ok()?;
    let untracked = match commit {
        Some(_) => std::sync::Arc::default(),
        None => listings.untracked(&checkout.root).ok()?,
    };
    Some(ListedTracked { files, untracked })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_kept_in_another_file_is_an_error() {
        let document = serde_json::json!({
            "paths": {
                "/users": { "$ref": "./paths/users.yaml" },
                "/teams": { "get": { "responses": { "200": { "content": { "application/json": {
                    "schema": { "$ref": "schemas.yaml#/Team" } } } } } } },
                "/health": { "get": { "responses": { "200": {
                    "$ref": "#/components/responses/Ok" } } } }
            }
        });

        let found = references_not_followed("#api:api", "openapi.yaml", &document).unwrap();

        assert_eq!(found.severity, Severity::Error);
        assert_eq!(found.name, "document_references_not_followed");
        assert!(
            found.message.starts_with(
                "openapi.yaml has 2 references to other files, 1 of them for a whole path"
            ),
            "{}",
            found.message
        );
    }

    #[test]
    fn a_schema_kept_in_another_file_is_a_warning() {
        let document = serde_json::json!({
            "paths": {
                "/teams": { "get": { "responses": { "200": { "content": { "application/json": {
                    "schema": { "$ref": "schemas.yaml#/Team" } } } } } } }
            }
        });

        let found = references_not_followed("#api:api", "openapi.yaml", &document).unwrap();

        assert_eq!(found.severity, Severity::Warning);
        assert!(
            found.message.starts_with(
                "openapi.yaml has 1 references to other files, 0 of them for a whole path"
            ),
            "{}",
            found.message
        );
    }

    #[test]
    fn a_document_referring_only_to_itself_has_nothing_unfollowed() {
        let document = serde_json::json!({
            "paths": { "/health": { "get": { "responses": { "200": {
                "$ref": "#/components/responses/Ok" } } } } }
        });

        assert_eq!(
            references_not_followed("#api:api", "openapi.yaml", &document),
            None
        );
    }
}
