//! A URL that writes its host out is a call of a service only when the
//! service's document names that host: a path another host serves is not
//! the service's, however alike the two paths are.

#![allow(clippy::unwrap_used, reason = "test setup should fail loudly")]

use std::path::Path;
use std::process::Command;

use lemma_graph::config::Level;
use lemma_graph::{Change, CheckOptions, Report, Severity, check};
use lemma_logic::ReferenceEngine;
use lemma_verify::Evaluation;

const SERVED_AT_BILLING: &str = r#""servers": [{ "url": "https://api.billing.test" }], "#;

// Reads `status` off an invoice of billing, at the host its document names.
const OWN: &str = "export async function ownStatus(id: string) {\n  const res = await fetch(`https://api.billing.test/v1/invoices/${id}`)\n  const body = await res.json()\n  return body.status\n}\n";
// The same path at a partner's host: another service's invoice.
const PARTNER: &str = "export async function partnerStatus(id: string) {\n  const res = await fetch(`https://api.partner.test/v1/invoices/${id}`)\n  const body = await res.json()\n  return body.status\n}\n";
// The same path at a host the code computes, which may be billing's.
const COMPUTED: &str = "export async function computedStatus(host: string, id: string) {\n  const res = await fetch(`https://${host}/v1/invoices/${id}`)\n  const body = await res.json()\n  return body.status\n}\n";

fn git(directory: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn commit_all(repository: &Path) {
    git(repository, &["init", "-q"]);
    git(repository, &["add", "."]);
    git(repository, &["commit", "-q", "-m", "base"]);
}

/// Billing's document, with `servers` written before its paths, whose
/// invoice has an `id` and, if `with_status`, a `status`.
fn document(servers: &str, with_status: bool) -> String {
    let status = if with_status {
        r#", "status": { "type": "string" }"#
    } else {
        ""
    };
    format!(
        r#"{{ "openapi": "3.0.0", "info": {{ "title": "B", "version": "1" }}, {servers}"paths": {{
  "/v1/invoices/{{id}}": {{ "get": {{ "operationId": "getInvoice",
    "parameters": [{{ "name": "id", "in": "path", "required": true, "schema": {{ "type": "string" }} }}],
    "responses": {{ "200": {{ "description": "ok", "content": {{ "application/json": {{ "schema": {{
      "type": "object", "properties": {{ "id": {{ "type": "string" }}{status} }} }} }} }} }} }} }} }} }} }}"#
    )
}

/// Billing, whose last commit removes the invoice's `status`, and web,
/// which reads it at three hosts.
fn workspace(servers: &str) -> tempfile::TempDir {
    let workspace = tempfile::tempdir().unwrap();
    let billing = workspace.path().join("billing");
    write(
        &billing.join("mod.lm"),
        "module billing\n\nimport * as http from lemma.http\n\nexport service api {\n    operations: http.openapi(\"openapi.json\")\n}\n",
    );
    write(&billing.join("openapi.json"), &document(servers, true));
    commit_all(&billing);
    write(&billing.join("openapi.json"), &document(servers, false));
    git(&billing, &["commit", "-q", "-am", "remove status"]);

    let web = workspace.path().join("web");
    write(
        &web.join("mod.lm"),
        "module web\n\nexport service web {\n    index: { include: [\"src\"] }\n}\n",
    );
    write(&web.join("src/own.ts"), OWN);
    write(&web.join("src/partner.ts"), PARTNER);
    write(&web.join("src/computed.ts"), COMPUTED);
    commit_all(&web);

    write(
        &workspace.path().join("mod.lm"),
        "module system\n\nworkspace {\n    repo billing = local(\"billing\")\n    repo web = local(\"web\")\n}\n",
    );
    workspace
}

fn run(workspace: &Path, evaluation: Evaluation) -> Report {
    let options = CheckOptions {
        pins: std::collections::BTreeMap::new(),
        change: Some(Change {
            repository: "#billing".to_owned(),
            base: Some("HEAD~1".to_owned()),
            head: Some("HEAD".to_owned()),
        }),
        level: Some(Level::Check),
        cache: workspace.join("cache"),
        cloning: lemma_graph::repos::Cloning::Allowed,
        explain: false,
        relations: Vec::new(),
        facts_cache: None,
        evaluation,
        list_links: false,
        run_checkers: true,
        runs_base_checkers: false,
        evaluates_behaviors: true,
        select: None,
        warm: None,
        environment: None,
        runtime: None,
    };
    check(&workspace.join("mod.lm"), &options, &ReferenceEngine, None).unwrap()
}

/// The files of web with an error about the removed field, the same in
/// change-driven and full evaluation.
fn files_reading_the_removed_field(workspace: &Path) -> Vec<&'static str> {
    let read = |evaluation| {
        let report = run(workspace, evaluation);
        let reads = |file: &&str| {
            report.findings.iter().any(|finding| {
                finding.severity == Severity::Error
                    && finding.check == "consumer_reads_removed_response_field"
                    && finding.message.contains(file)
            })
        };
        let files: Vec<&'static str> = ["computed.ts", "own.ts", "partner.ts"]
            .into_iter()
            .filter(reads)
            .collect();
        files
    };
    let change_driven = read(Evaluation::Demand);
    assert_eq!(change_driven, read(Evaluation::Full));
    change_driven
}

#[test]
fn a_url_is_a_call_at_a_host_the_document_names_and_not_at_another() {
    let workspace = workspace(SERVED_AT_BILLING);

    let found = files_reading_the_removed_field(workspace.path());

    assert_eq!(found, ["computed.ts", "own.ts"]);
}

#[test]
fn a_url_with_a_host_is_no_call_of_a_document_that_names_none() {
    let workspace = workspace("");

    let found = files_reading_the_removed_field(workspace.path());

    assert_eq!(found, ["computed.ts"]);
}
