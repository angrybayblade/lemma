# Onboarding

Set Lemma up for a team: agents find code, trace it and check their changes as they work, and every pull request is checked against the repositories that depend on it. This guide assumes several repositories that talk over HTTP: services with OpenAPI specs, generated clients, and the code that calls them.

| Step | Gets you |
| --- | --- |
| [1. Install](#1-install) | The `lemma` binary, and optionally the agent skills |
| [2. Set up code navigation](#2-set-up-code-navigation) | Symbols, references, definitions and implementations in each repository |
| [3. Connect agents](#3-connect-agents) | The same questions as MCP tools for coding agents |
| [4. Describe the system](#4-describe-the-system) | A `mod.lm` for each repository and a workspace that composes them |
| [5. Check a change](#5-check-a-change) | Findings for one change, with evidence |
| [6. Calibrate on history](#6-calibrate-on-history) | Confidence that findings mean something in your codebase |
| [7. Run in CI](#7-run-in-ci) | Every pull request checked against the repositories that depend on it |

Before relying on Lemma, read the [pre-release checklist](pre-release.md): it lists what this release does not do yet.

## 1. Install

Install `lemma`, and `lm` for `.lm` modules. Releases support macOS and Linux on arm64 and x86_64:

```sh
curl -fsSL https://raw.githubusercontent.com/angrybayblade/lemma/main/install.sh | sh
```

The script installs the newest release, pre-releases included, into `~/.local/bin`. Set `LEMMA_VERSION=v0.1.0-rc4` to pin a version, `LEMMA_INSTALL_DIR` to change where it goes, and `LEMMA_SKILLS=1` to also install the agent skills into `~/.claude/skills` (see [Agent skills](#agent-skills)). If GitHub's API rate limit stops the script finding the newest release, set `LEMMA_VERSION` or `GITHUB_TOKEN`.

To build from source, run `cargo install --path crates/lemma-cli --locked`, which installs `lemma` and `lm` (Rust 1.85 or later).

Install [Soufflé](https://souffle-lang.github.io) for `lemma check` (`brew install souffle` on macOS). Without it Lemma uses its built-in engine, which gives the same results about six times slower.

Verify the install:

```sh
lemma --version
lemma providers      # which language servers Lemma found
```

## 2. Set up code navigation

Install the language server for each language your code uses:

| Language | Install | Command Lemma runs |
| --- | --- | --- |
| TypeScript, TSX | `npm install -g typescript typescript-language-server` | `typescript-language-server` |
| Python | `uv tool install ty` (fastest) or `npm install -g pyright` | `ty` or `pyright-langserver` |
| Go | `go install golang.org/x/tools/gopls@latest` | `gopls` |
| Rust | `rustup component add rust-analyzer` | `rust-analyzer` |

Install each project's dependencies too (`npm install`, a Python virtual environment, `go mod download`, `cargo fetch`): servers resolve imports from them.

Give each repository a `mod.lm` at its root naming its services and the code each is made of (`index: { include: [...] }`; see [Check links](check.md#descriptions)), then index it once; the background daemon keeps it current as files change:

```sh
cd ~/code/billing
lemma index .                  # writes .lemma/index.ls
lemma symbols Router           # find symbols by name
lemma refs Router.delete       # every reference, from the language server
lemma definition src/app.ts:12:5
lemma implementations Shape.area
lemma signature Router.delete
```

Add `.lemma/` to each repository's `.gitignore`. Every command and option is in [Commands](commands.md); server-specific notes are in [Language servers](providers.md).

## 3. Connect agents

Serve the same questions to agents as MCP tools with `lemma mcp`. In Claude Code, run this from the repository:

```sh
claude mcp add lemma -- lemma mcp
```

Configure other MCP clients with the same command (`lemma mcp`, over stdin and stdout). Guide your agents explicitly: in Lemma's benchmark they used the tools mostly when guided to. Install the `lemma-usage` skill (below), or add this line to your agent instructions: "Lemma is your IDE here: use it for symbols, references, callers and implementations, and text search for strings and configuration. Run `lemma check --change <repository>` before calling a change done."

For a change other code depends on, have the agent work in [Lemma mode](lemma-mode.md): it maps what the change reaches, checks each unit, and reports what it proved.

### Agent skills

The release includes these skills for agents that support them (Claude Code reads `~/.claude/skills` and a project's `.claude/skills`):

| Skill | For |
| --- | --- |
| `lemma-mode` | `/lemma-mode`: the workflow for a change other code depends on, ending in proof. See [Lemma mode](lemma-mode.md) |
| `lemma-impact` | Mapping every use and caller before a change |
| `lemma-verify` | Proving a change with `lemma check`, and the opt-in stop gate (experimental) |
| `lemma-behavior` | Proving a runtime claim by running the real handler (beta) |
| `lemma-usage` | Choosing between Lemma and text search, navigating code, reading `lemma check` findings |
| `lemma-onboarding` | Setting Lemma up for a set of repositories: install, index, write the descriptions, add CI |
| `lemma-grammar` | Writing and changing relations, rules and requirements |
| `lemma-audit` | Auditing a description against the code and closing the gaps |

Install them with the binary (`LEMMA_SKILLS=1`), or copy `skills/*` from this repository into `.claude/skills/` of the repository where agents work.

## 4. Describe the system

`lemma check` needs a description of which repositories make up the system and what each one is. Give each repository a `mod.lm`. Compose them in a workspace module, in a repository every service can reach, with clones of the others beside it.

Build the description one repository at a time. The examples below describe a billing service, a users service that calls it, a generated SDK client and a web app.

**Start with one service.** Name the OpenAPI files it publishes. If they are generated, commit them, or a change cannot be read at both commits. `billing/mod.lm`:

```lm
module billing

import * as http from lemma.http

export service api {
    index: { include: ["src"] }
    operations: http.openapi("openapi.json")
}
```

A service that serves several documents lists them: `operations: [http.openapi("openapi.json"), http.openapi("openapi-internal.json")]`.

**No OpenAPI file? The code is the contract.** Lemma does not need a document. Use whichever of these the service already has:

| The service has | Write | Lemma compares |
| --- | --- | --- |
| Request and response types in code | An `operation` with its function and types (below) | The caller's types with the provider's, field by field, in both directions |
| Routes in a framework (Hono, FastAPI, Express, Flask, Go routers) | `operations: hono.app(...)`, `fastapi.app(...)` or `http.adapter(...)` ([Read operations from code](adapters.md)) | Callers with the routes as the code defines them now |
| A script that prints its schemas | `json.command("...")` and `request: spec.at("$.path")` ([Check links](check.md#operations)) | Callers with what the script prints at each commit |

With types, the provider declares the operation by the function that implements it:

```lm
module billing

import * as typescript from lemma.typescript

let charges = typescript.file("src/charges.ts")

export service api {
    index: { include: ["src"] }

    export operation create_charge {
        implementation: charges.symbol("createCharge")
        request: charges.type("ChargeRequest")
        response: charges.type("ChargeResponse")
    }
}
```

The caller declares the call the same way, with `sends` and `accepts` where the provider has `request` and `response`, and a link joins the two ([Declare a link](tutorials/1-links.md)). `lemma check` then reports `the receiver requires \`currency\` at the root; the sender may leave it out` when the two sets of types disagree, with no document anywhere. The same works in Python, Go and Rust, and across them: a Go struct on one side and a Python model on the other.

**Compose it.** Name each repository in the workspace's `mod.lm`:

```lm
module system

workspace {
    repo billing = local("../billing")
    repo web = local("../web")
    repo users = local("../users")
    repo billing_sdk = local("../billing-sdk")
    config: { level: check }
}
```

Name each repository's root module with an identifier: the directory `billing-sdk` holds `module billing_sdk`, and findings print `#billing_sdk`. Run `lm check` after every edit. It reports each mistake in a module with its file, line and column:

```sh
lm check
```

**Read route code.** Point `index.include` at the code that holds the service's routes. Lemma then reports routes the spec leaves out (`route_not_in_spec`, informational), and reads which request schemas are zod `.strict()`. If routes import shared schemas from elsewhere, include those directories too. Do not declare which paths a service owns: Lemma derives them from its documents.

**Add the generated clients.** Mark a client generated from a document with `http.generated_client`. Set `call_names` to match the generator's function names: `{operationId}` as written, or recased as `{camel}`, `{pascal}` or `{snake}`, with any fixed text around it. Lemma reads this code for what each method requests, and does not search it for calls.

```lm
module billing_sdk

import * as http from lemma.http

export service client {
    index: { include: ["src"] }
    client: http.generated_client(generated_from: ["openapi.json"], call_names: ["{camel}"]) // createInvoice stays createInvoice; {snake} would be create_invoice
}
```

**Add the code that calls them.** Point `include` at source directories, not the whole repository, to keep tests, scripts and fixtures out. A service that also calls another service is one repository with one `mod.lm`; its own route declarations are not counted as calls to itself.

```lm
module web

export service web {
    index: { include: ["src"] }
}
```

Do not declare calls through clients: a call through a client library reaches the client method its names spell, where the code imports the client's package, and a function imported from the client and called itself reaches it too. A string in code counts as a path only if it contains a leading segment some service in the workspace serves (`/v1/` here), so add every service a repository calls before you check its coverage. A request that writes only what follows a base URL (`http.get('/invoices')` in code that keeps `/v1` in a `baseURL`) is read where every path of the service's document starts with that base ([what Lemma reads](check.md#lemmahttp-inputs)). Imports through `tsconfig.json` `paths` aliases are followed.

**Declare what code does not show.** Set `rejects_unknown_fields: true` on a service whose code rejects unknown fields without saying so in its documents or zod schemas (Go's `DisallowUnknownFields`, serde's `deny_unknown_fields`), so sending a removed field is an error rather than a warning. For a call inference cannot see, such as over a queue or a function runtime, declare an operation on each side and a link: see [Check links](check.md#descriptions).

**Verify the description against the code.** A description is done when this reports nothing:

```sh
lemma verify
```

It reports what the description says that the code does not bear out: an `include` matching nothing, a document that does not exist, an `implementation` that does not resolve, and the rest of [its findings](verify.md#findings). Fix each one until none remain.

Then read the rest of the report, which says what the result covers. A `candidate` line names a directory no service includes whose code writes the paths of described operations: add it to a service's `include` if it is a consumer, or to an `exclude` if it is left out on purpose ([Candidates](verify.md#candidates)). The `looked at` block at the end lists each request Lemma saw and could not read as a call, with why, and says how many places in tests write a described path, since tests are never read as calls ([What was looked at](verify.md#what-was-looked-at)).

`lemma verify` looks for only that one kind of gap, so check coverage too. Confirm that Lemma sees the calls you know about:

```sh
lemma verify --relation calls --json | jq -r '.relations.calls[] | "\(.[1])\t\(.[2])"' | sort -u | less
```

Each row is an operation and the file calling it. If a call is missing, check for three causes: an `include` directory is missing (look for it among the candidates), a generated client's `call_names` does not match the generator, or URLs are built at run time from values the code does not show (look for the request under `looked at`; see the [pre-release checklist](pre-release.md)). Run the `lemma-audit` skill to work through what a description may leave out.

## 5. Check a change

Pass the changed repository and its commits before and after:

```sh
lemma check --change billing --base main --head my-branch
lemma check --change billing --base main --head my-branch --explain     # with the facts behind each finding
```

Lemma reads commits from Git without a checkout, so pass any revisions to `--base` and `--head`: `main` and a branch, a merge commit and its parent (`abc123^`), or two tags. Without them, `lemma check --change billing` checks the work in progress since the branch left the default branch. Repositories other than the changed one are read at their `rev`, or their working directory if they have none.

Pass a service as the changed repository to see what its change breaks for callers, or a caller to see whether the calls it adds exist. Pin a repository in the workspace to an older commit, `local("../web", rev: "...")`, to test the change against code from before it, as when a service deploys before its callers.

Findings come in three severities. Exit code 4 means at least one error.

| Severity | Means | Example |
| --- | --- | --- |
| error | A request will fail | Code calls a removed operation; sends a field a strict schema now rejects; never sends a newly required field |
| warning | Behaviour changes without failing | Code reads a removed response field, or sends a field the service now ignores |
| info | Worth knowing | Code calls an operation whose request changed but never names the changed field; a route missing from the spec |

Debug a finding with `--explain`. Each line is a fact or rule, indented under what it supports, down to facts from documents and code. Look near the bottom first: a wrong finding usually rests on one wrong fact, such as a call matched to the wrong operation or a common name counted as using a field.

## 6. Calibrate on history

Before you gate merges, check changes your team already made and compare the findings with what happened:

```sh
lemma check --change billing --last 50
```

This checks the last 50 commits that changed `billing`'s contracts, one by one, each against the other repositories at their last commit before it. A contract change is a commit that touched one of a service's committed documents. For a service that commits no document it is a commit that touched its generator's `inputs`, which also selects commits that changed code and no operation.

```text
3f2a1c9e04 2026-03-02 remove search from the invoice list
  error   #web:app:src/invoices.ts::listInvoices calls GET /v1/invoices and uses `search`, a query parameter that was removed and that GET /v1/invoices now rejects (#web:app:src/invoices.ts:84)
          [consumer_sends_removed_parameter] #web:app:src/invoices.ts::listInvoices -> GET /v1/invoices
          afterwards: 81d04be2aa changed the lines naming `search` in src/invoices.ts (2 removed, 0 added), 7 days later (stop sending search)
9c1e55d0b7 2026-02-27 add a due date to invoices
  introduced no error or warning

2 changes: 1 introduced errors, 0 introduced warnings only, 1 introduced neither, 0 not checked
```

Only errors and warnings a change introduced are listed, at level `check` unless you pass `--level`. The `afterwards` line is evidence, not a verdict. It names the first later commit that removed or added a line naming the field or parameter in that file, which usually means someone fixed the caller; a commit that only moves such a line does not count, and one that edits another use of the same name does. Read the pull request for every error. An error with no such commit is either still broken, was never a break, or was fixed somewhere else. A finding has no `afterwards` line when its file does not write the name itself, as when the caller reads it in a function it imports. `--json` prints the same per change, with the commit each other repository was read at.

The command never fails on a finding and runs no checkers, so it says nothing about [behaviors](language.md#behaviors-and-checkers): a change listed as introducing no error or warning may still be one a behavior would have failed. A hundred changes take a few minutes; a service whose documents come from a [generator](adapters.md#a-services-own-generator) runs it for each commit it has not kept a document for.

Keep the changes that found real breaks as regression cases for upgrades of Lemma or your requirements.

## 7. Run in CI

Run `lemma check` on pull requests to each service, with the other repositories at their default branches. A GitHub Actions job, in the service's repository:

```yaml
jobs:
  contracts:
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
        with: { path: billing, fetch-depth: 0 }
      - uses: actions/checkout@v4
        with: { repository: your-org/workspace, path: workspace, token: ${{ secrets.READ_TOKEN }} }
      - uses: actions/checkout@v4
        with: { repository: your-org/web, path: web, token: ${{ secrets.READ_TOKEN }} }
      - name: Install lemma
        env: { LEMMA_VERSION: v0.1.0-rc4 }
        run: |
          curl -fsSL https://raw.githubusercontent.com/angrybayblade/lemma/main/install.sh | sh
          echo "$HOME/.local/bin" >> "$GITHUB_PATH"
      - name: Check the change
        run: |
          lemma check workspace/mod.lm --change billing \
            --base "${{ github.event.pull_request.base.sha }}" \
            --head "${{ github.event.pull_request.head.sha }}"
```

The workspace's `local(...)` paths are relative to its `mod.lm`, so check out the repositories where it expects them. Set `fetch-depth: 0` on the service's clone: it needs the history between the commits. Repositories named by `git(...)` are cloned in CI, which has no one to ask.

Run `lemma verify` too, whenever a pull request touches a `.lm` file, and on a schedule, since code can drift from a description without touching it.

Start with the job reporting only (`continue-on-error: true`), read its findings on real pull requests for a few weeks, then let errors fail the check. Keep warnings advisory in this release: they rest on name evidence that can be wrong for common names.

## Fix common problems

| Symptom | Likely cause | What to do |
| --- | --- | --- |
| A call you know about is missing | Directory not in `include`, `call_names` does not match the generator, URL built at run time | `lemma verify`: a directory left out is a `candidate`, a request that could not be read is listed under `looked at` with why. `lemma verify --relation calls` lists what was read |
| A finding names the wrong operation | Two operations share a path and the call shows no method | Check the call site; the method is taken from the call when written there |
| A warning about a common field name (`id`, `slug`) | The code uses the name for its own objects | Ignore it; see the [pre-release checklist](pre-release.md) |
| Every operation looks removed | A spec moved to a new file | Name the new file in `operations` |
| `no file ... at` | A document path is wrong at every commit read | `lemma verify` reports it as `document_missing`; fix the path |
| Slow runs | No Soufflé | `brew install souffle` |

More in [Troubleshooting](troubleshooting.md).
