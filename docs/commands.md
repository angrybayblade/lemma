# Commands

```text
lemma [--db <file>] [--providers <file>] [--json] [--no-daemon] <command>
```

## Global options

These work with every command.

| Option | Meaning |
| --- | --- |
| `--db <file>` | Index file to use. By default, `lemma index` writes `<path>/.lemma/index.ls`, and the other commands use the nearest `.lemma/index.ls` in the current directory or a parent. |
| `--providers <file>` | Language server configuration to use instead of the project's `.lemma/providers.toml`. Built-in servers stay available. See [Language servers](providers.md). |
| `--json` | Print JSON instead of text. See [JSON output](json-output.md). |
| `--no-daemon` | Run in this process instead of the background daemon. Slower, but nothing stays running. Setting `LEMMA_NO_DAEMON=1` does the same. |
| `-l`, `--logging <level>` | Log what Lemma is doing to stderr: `error`, `warn`, `info`, `debug` or `trace`. Off by default. `info` shows each step and the choice made in it: whether the command ran in this process or the daemon (and why), which repositories and commits were read, what came from a cache and what was run, and the engines and language servers used, with timings. A command the daemon runs sends its lines back, marked `daemon`. Logs never go to stdout, so `--json` output stays parseable. |

Every command runs in a background daemon that keeps the index open, watches indexed directories for changes, and keeps language servers warm; `lemma` itself only forwards the command. Each workspace has a daemon of its own, which the first command in the workspace starts. See [`lemma daemon`](#lemma-daemon).

## `lemma index [path]`

`path` is a directory holding a `mod.lm`, or a module itself. Reads the source files that `path`'s description (default: the current directory's `mod.lm`) says its services are made of, and records their definitions in a snapshot. Re-indexing is incremental: it reads and parses only new or changed files, so running it after every edit is cheap (see [Concepts](concepts.md#re-indexing-is-incremental)).

- Without a `mod.lm`, the command indexes every supported file and warns; exports, links and workspaces need one. With one, each service's `index` selects files: under `include`, not matching `exclude`, in `languages` if given. A file any service selects is indexed. A description where no service names its code, or with no services at all, has every supported file indexed, keeps its exports, and warns; a workspace reports that warning under the member. Changing the selection (adding, editing or removing `mod.lm`) re-indexes from scratch on the next run, dropping files no longer selected, and a removed `mod.lm` takes its exports and links with it.
- The command stores each service's exports with the snapshot: declared operations at their code anchors, operations its OpenAPI documents describe at their route handlers (the function a route's line names, or the function around the route), and the top-level definitions of its public modules (`symbols`). It stores links in a graph of `Link` too, and rebuilds them when the description or the code changes, including an edit to a module the root module imports. The summary counts them, including how many documented operations a handler was found for; routes whose paths are built at run time are not found.
- A `mod.lm` with a `workspace` block composes repositories. Each repository is indexed into its own `.lemma/index.ls`: at its pinned `rev` through a Git worktree in `~/.cache/lemma/worktrees` (the cache keeps the 8 most recently used worktrees, and checks at past commits use the same ones; kept beside its working-directory snapshot, so language servers read the pinned code), or as its working directory. The workspace's own `.lemma/index.ls` then records the members and every member's exports and links, with addresses made absolute (`#platform:services.worker.submit_task`). Symbols stay in the members' indexes; `lemma symbols` run from the workspace's directory searches them all, each path prefixed with its repository.
- A repository's index keeps its working directory's snapshot always, and snapshots of pinned commits while they are among the `--keep` most recently indexed (default 5) and were indexed within `--ttl` (default `14d`; `never` to keep them until `--keep` pushes them out). A dropped snapshot's worktree is removed too.
- Supported files: `.ts`, `.mts`, `.cts`, `.tsx`, `.py`, `.pyi`, `.go`, `.rs`.
- Skipped even when selected: anything matched by `.gitignore`, hidden files and directories (including `.lemma/`), and `node_modules`.
- If no file's contents changed since the last run, the command reports the snapshot as `unchanged` and cached answers stay valid.
- Otherwise the command rewrites only the changed files and drops cached answers for the snapshot.
- Lemma rebuilds an index written by an older version from scratch.

`revision` is the checked-out commit; "uncommitted changes" means supported source files differ from it, including new untracked ones.

The summary mentions files Lemma could only partly read: files with syntax errors (their symbols are still indexed, but some may be missing) and files that are not valid UTF-8 (skipped).

A `mod.lm` that does not load fails `lemma index` with exit 1. Queries index first, and a query whose refresh fails answers from the last index and prints a warning, so a half-edited description does not stop navigation. With `--json`, and `lemma graph --format dot` or `mermaid`, the warning goes to the log instead (`-l warn`). `lemma graph` run from a workspace follows uses across it and turns a failure there into a note on the graph; with `--workspace`, it is an error.

`--no-clone` never clones a repository: see [Repositories that are not cloned](#repositories-that-are-not-cloned).

## `lemma symbols <query>`

Searches indexed symbols by name or qualified name.

| Option | Meaning |
| --- | --- |
| `--exact` | Match the whole name or qualified name instead of any part of it. |
| `--kind <kind>` | Only one kind: `function`, `method`, `class`, `interface`, `struct`, `enum`, `type_alias`, `constant`, `variable`, `field`. |
| `--language <language>` | Only one language: `typescript`, `tsx`, `python`, `go`, `rust`. |
| `--path <text>` | Only symbols whose file path contains this text. |
| `--limit <n>` | At most this many results (default 50). |

Qualified names join enclosing definitions with dots: a method `delete` in class `Router` is `Router.delete`. For Go methods the receiver type is used: `func (s *Server) Start()` is `Server.Start`.

Ids (`#31919f572763121e`) name a definition for as long as it keeps its file, name and kind: editing its file, even moving it within the file, keeps the id. Any unique prefix of six or more digits names it too (`#31919f57`). In a workspace each repository's ids are its own, so ids are written with the repository, `#billing:31919f572763121e`; pass them as shown.

## `lemma outline <file>`

Lists the symbols defined in one file, in source order, indented by nesting. Needs no language server. `<file>` is relative to the current directory and must be inside the indexed directory.

## `lemma refs <symbol>`

Finds references to one symbol by asking a language server for its language.

`<symbol>` is one of:

- a name, such as `delete`;
- a qualified name, such as `Router.delete`;
- an id from `lemma symbols`, such as `'#f256e26e20067a8c'`, or a unique prefix of it, such as `'#f256e26e'`. Quote it, because `#` starts a comment in most shells;
- an export's address from a description, such as `services.worker.submit_task` (a declared operation) or `services.gateway.listProducts` (an `operationId`): the symbol implementing it. An address in another repository (`'#functions:services.serverless.submit_task'`) is resolved from inside a workspace's directory, through its index, in the member's index at its pin. From a workspace's directory, a plain name is looked up in every member: one match is used, and a name several members define is listed with each one's repository (`#platform:apps/...`); narrow it with `--path`.

When the symbol implements an export that a graph of `Link` links to or from, `refs` lists those links after the server's references (`linked by the description`, and `linked` in JSON), resolved to the code on the other end when a workspace index knows it.

Names must match exactly. The same filters as `lemma symbols` narrow a name: `--kind`, `--language`, `--path`.

| Option | Meaning |
| --- | --- |
| `--include-declaration` | Also count the definition itself. |
| `--refresh` | Ask the language server again instead of using a cached answer. |
| `--timeout-secs <n>` | How long to wait for the server to start and to answer (default 60). Large projects can take a while on the first lookup. |

Language servers the daemon keeps running answer lookups, so only the first lookup per language pays the server's start-up cost, and `lemma index` starts them in the background ahead of that.

A TypeScript or Python import statement counts as a reference, since it names the symbol.

Each reference shows its location and, when it sits inside an indexed definition, the name of that definition (`in remove_route`). `refs` marks references outside the indexed directory, such as in installed dependencies, as `(external)`.

### Results

| Result | Meaning |
| --- | --- |
| *N* references | The server found these. |
| no references found | The server answered with nothing. This covers only what it could see and does not prove the symbol is unused. |
| does not support reference lookup | The server answered but cannot find references. |
| changed since it was indexed | The file changed after indexing, so the stored position may be wrong. Queries re-index first, so this only appears with `--db`; run `lemma index` on that index. |
| no provider is installed | No server for this language is on `PATH`. |
| lookup failed | A server started but failed, or none could start. The message says why. |

Lines starting with `skipped` name servers that could not start before one did.

## `lemma definition <file:line:column>`

Finds where the symbol used at a position is defined, such as the function a call goes to. Lines and columns count from 1, as editors show them: `lemma definition src/app.py:12:5`. From a workspace's directory, a file inside a member (`repos/platform/apps/api/handler.go:229:43`) is looked up in that member's index, at its pin when it has one.

Each definition shows its location and, when it is an indexed symbol, its qualified name and id, so you can ask about it next (`lemma refs '#f256e26e'`). It takes `--refresh` and `--timeout-secs` like `refs`, and exits with 3 when no server could answer.

## `lemma implementations <symbol>`

Finds what implements an interface, or an interface or abstract method, and what overrides a method. `<symbol>` and its filters (`--kind`, `--language`, `--path`) work as for `refs`, and so do `--refresh` and `--timeout-secs`. When a name is ambiguous, only symbols that can have implementations count (interfaces, classes, structs, enums, type aliases and methods), so a field named after its type (`store Store`) does not make `Store` ambiguous. Implementations in the repository are listed before those in libraries.

Lemma indexes interface methods as symbols qualified by their interface (`Shape.area`), so `<symbol>` names them directly. Support varies by server: gopls, rust-analyzer, the TypeScript servers and ty answer; pyright says it does not support it (`does not support implementation lookup`), which is not the same as finding none. Pyright is tried first for Python, so list ty first in `.lemma/providers.toml` to get implementations there.

## `lemma signature <symbol>`

Shows a symbol's declaration and what its language server says about it. These come from two places and are kept apart:

- The **declaration** is the definition's header as written, without its body, such as `def delete(self, id: str) -> None:`. It comes from the index and needs no server. It is left out if the file changed since it was indexed.
- The **description** is the server's hover text, usually Markdown: the signature with inferred types, and the documentation comment. It is display text; Lemma does not parse it into types.

`<symbol>` and its filters (`--kind`, `--language`, `--path`) work as for `refs`, and so do `--refresh` and `--timeout-secs`, which apply to the description. It exits with 0 if either part was found, and 3 if neither was.

## `lemma graph <symbol>`

Shows what uses a symbol and what it uses, followed to a depth: as indented trees to read in a terminal, or as Graphviz DOT or Mermaid to draw.

```text
$ lemma graph find_definitions --direction callers --depth 3
find_definitions  (function, lemma-query/src/navigation.rs:38)
  used by
  ├─ Engine.definition  (method, lemma-cli/src/engine.rs:311)
  │  └─ Engine.execute  (method, lemma-cli/src/engine.rs:158)
  │     ├─ run  (function, lemma-cli/src/daemon.rs:253)
  │     └─ run_in_process  (function, lemma-cli/src/main.rs:71)
  └─ ServerNeighbours.defined_at  (method, lemma-query/src/graph.rs:483)
6 nodes, 5 relationships (lsp)
```

| Option | Meaning |
| --- | --- |
| `--direction <way>` | `callers` (what uses it), `callees` (what it uses), or `both` (the default). |
| `--depth <n>` | How many uses away to go. Default: 2. |
| `--source <source>` | Where relationships come from. `lsp` (the default) asks the language server: callers are its references, callees are where its definitions of the names in the body point. Lemma caches answers in the index, so a second run is fast. `names` matches names in the indexed code: instant and needs no server, but a name several symbols share can join unrelated ones, and files outside the snapshot, such as tests left out of `include`, are not read; an empty graph says so. |
| `--format <format>` | `tree` (the default), `dot`, or `mermaid`. With `--json`, the graph is printed as data: `nodes`, `relationships` (`from` uses `to`, and the `source` it was found by), `notes` and `truncated`. |
| `--max-nodes <n>` | The most nodes to include. Default: 200. |
| `--max-names <n>` | The most names in one body to ask the language server about. A longer body gets a note with how many were left out and the number that asks about them all. Default: 200. |
| `--outside <n>` | How many callers in files outside the snapshot to follow. Default: 0. See below. |
| `--only <kinds>` | Only symbols of these kinds besides the symbol itself, comma-separated: `--only function,method` shows the calls without the fields, types and constants a body uses. The top level of a file always counts as a caller. |
| `--workspace <mod.lm>` | Follow uses out of the repository. Up: through the operations whose handlers the callers reach, to the code in other repositories that calls those operations. Down: through the operations the callees' code calls, to the code in other repositories serving them. See below. |
| `--across <calls>` | Across a workspace, how many operations to cross. Up, `1` (the default) stops at the code calling the operations the handlers serve, and each more goes on through that code to its own operations and their callers. Down, `1` stops at the code serving the operations the callees call, and each more goes on through what that code calls. |
| `--kind`, `--language`, `--path` | Narrow an ambiguous `<symbol>`, as for `lemma refs`. |
| `--refresh`, `--timeout-secs <n>` | As for `lemma refs`. |

References from a file's top-level code appear as the file; imports are left out. For what a symbol uses, the language server is asked about at most 200 names in its body; when the body names more, a note says how many were left unasked, `--max-names` asks about more, and `--source names` lists every call, less exactly. A function defined inside another is a caller under its own name, and what it is defined inside comes next without counting as a use further away. A symbol implementing an export that a graph of `Link` links to another operation uses that operation, which appears by address (`linked operation`). The graph lists questions the server could not answer, such as a stale file or a missing server, as notes. Exits with 2 when the name matches several symbols, and 3 when nothing could be answered.

The language server reads files the snapshot leaves out, such as tests and scripts outside `include`, so a caller can be in one. Lemma reads that file and names the definition the use sits in, marked `(outside the snapshot)`; a use at the file's top level appears as the file. The graph stops there unless `--outside <n>` says how many such callers to follow: each one followed is a lookup in a file the index does not hold, which takes seconds the first time, and most turn out to be tests and entry points that nothing calls. A note counts the callers left unfollowed.

```text
$ lemma graph charge --direction callers --depth 3 --outside 5
charge  (function, src/billing/charge.ts:1)
  used by
  ├─ backfill (outside the snapshot)  (function, scripts/backfill.ts:2)
  │  └─ nightly (outside the snapshot)  (function, scripts/nightly.ts:2)
  │     └─ main (outside the snapshot)  (function, scripts/nightly.ts:3)
  ├─ refund  (function, src/billing/charge.ts:10)
  ├─ Ledger.post  (method, src/billing/charge.ts:13)
  └─ tests/charge.test.ts (outside the snapshot)  (file, tests/charge.test.ts)
7 nodes, 6 relationships (lsp)
```

### Across repositories

Run from a workspace's directory, `lemma graph` follows uses across repositories without `--workspace`. With `--workspace`, the callers found in the symbol's repository are followed on to the routes they handle, using the workspace's `mod.lm` (see [Check links](check.md)): each route's operation becomes a node and the code in other repositories that calls it comes next. There the tree stops; `--across 2` goes on to the operations that code serves and their callers, and so on, with the functions between each operation's handler and the caller it reaches, so a route many calls away from that caller shows as far as it is.

Going down is the mirror: the symbol and the callees found in its repository are followed on to the operations their code calls, each operation to the code serving it in another repository (its route's handler), and from that code to what it calls by name, three calls deep. `--across 2` crosses the operations that code calls in turn. Links a description declares are followed both ways like calls found in code: a client operation's implementation calls the operation it links to, and a declared operation is served by its implementation, which appears by its address.

```text
$ lemma graph DispatchTask --direction callers --workspace ../workspace/mod.lm --across 2
DispatchTask  (function, lib/tools/execute.go:50)
  used by
  └─ DispatchTaskHandler.handleTaskDispatch  (method, handlers/tools/execute.go:98)
     └─ DispatchTaskHandler.handle  (method, handlers/tools/execute.go:78)
        └─ NewDispatchTaskHandler  (function, handlers/tools/execute.go:214)
           └─ POST /api/tasks_/{}/execute  (operation, #platform:worker)
              └─ dispatchTask  (caller, #platform:apps/gateway/src/lib/task_dispatch/dispatch_task.ts)
                 └─ POST /api/v3/task_router/session/{}/execute  (operation, #platform:gateway)
                    └─ executeOnce  (caller, #dashboard:src/server/clients/task-router/build-session-tasks.ts)
```

Code reached in other repositories is a `caller`: it was found by the requests it sends, without reading what kind of definition it is. The last line counts relationships by how they were found when there is more than one way: `lsp` or `names` for the symbol's own repository, `route` from an operation to the code serving it, `call` from code to an operation it requests, `name` from one function to another whose name its body mentions (an approximation, as in [Check links](check.md#impact)), `type` when the body names only a method's type (it may call another method of that type; the tree marks these `through its type`, and a use found only by `name` `by name`), and `declared` for links a description declares.

- The index's directory must be inside one of the repositories the workspace composes.
- Within the symbol's repository, callers and callees come from `--source`. From there to a route's handler (a constructor registered for a handler type, say), and within every other repository, they are followed by name: approximate, within one language, skipping names several functions share.
- Going down, every call the system makes is read the first time, as `lemma check` reads them; the daemon keeps them for the next graph until a file changes.
- Operations and their callers come from inference over the whole system, as `lemma check` finds them, so the command takes about as long. It runs in the workspace's daemon like any other graph. Routes whose paths are built at run time are not found, and the trace stops there.

Render a drawing with Graphviz (`lemma graph X --format dot | dot -Tsvg > graph.svg`) or paste Mermaid into a Markdown file.

## `lemma providers`

Lists every configured language server, whether its command was found, and the order they are tried in for each language. It reads the configuration of the indexed project if there is one, otherwise `.lemma/providers.toml` in the current directory. A server that is not found says how to install it; one installed where `PATH` does not reach (`~/go/bin`, `~/.cargo/bin`, `~/.local/bin`, `~/.bun/bin`, `~/.npm-global/bin`, `/opt/homebrew/bin`, `/usr/local/bin`) says where, and which directory to add to `PATH`. A project's own providers can give `install` too.

## `lemma mcp`

Serves Lemma to agents as an [MCP](https://modelcontextprotocol.io) server over stdin and stdout. Run it from the project directory, or have the agent's client start it there. Tool calls run in the daemon like any other command, so language servers stay warm across tool calls and terminal use. When it starts, the server asks the workspace's daemon for [sentry](#lemma-daemon), which then stays attached for as long as the server runs; `[sentry] autostart = "never"` or `LEMMA_SENTRY=off` keeps it from asking, and it does not ask when `CI` is set or where no `mod.lm` is above its directory.

| Tool | Command it runs | Arguments |
| --- | --- | --- |
| `index` | `lemma index` | `path` (optional) |
| `search_symbols` | `lemma symbols` | `query`, `exact`, `kind`, `language`, `path`, `limit` |
| `outline` | `lemma outline` | `file` |
| `references` | `lemma refs` | `symbol`, `kind`, `language`, `path`, `include_declaration`, `refresh` |
| `definition` | `lemma definition` | `file`, `line`, `column` (from 1), `refresh` |
| `implementations` | `lemma implementations` | `symbol`, `kind`, `language`, `path`, `refresh` |
| `signature` | `lemma signature` | `symbol`, `kind`, `language`, `path`, `refresh` |
| `graph` | `lemma graph` | `symbol`, `kind`, `language`, `path`, `refresh`, `direction`, `depth`, `source`, `max_nodes`, `max_names`, `only`, `workspace`, `across`, `outside` |
| `check` | `lemma check` | `manifest` (the entry module), `change`, `base`, `head`, `level`, `no_run`, `select`, `all`, `since` |
| `verify` | `lemma verify` | `module`, `all`, `links` |

Each tool returns the command's text output, as the terminal shows it: the same facts and ids as its [JSON output](json-output.md), in a fraction of the size. A command that ran but found no answer (an ambiguous name, a stale file, no server) is a normal result that says why, and so is a check that found errors; only a command that failed, such as a missing index, is returned as an error. `check` can run behaviors' checkers, which run code, so it is not marked read-only.

To add it to Claude Code for a project:

```sh
claude mcp add lemma -- lemma mcp
```

Other clients take the same command, `lemma mcp`, started in the project directory.

## `lemma verify [mod.lm]`

Compares a description with the code at one snapshot: patterns that match no file, documents that do not exist, anchors that do not resolve, links that no longer hold. It does not compare commits or report contract disagreements. See [Verifying descriptions](verify.md).

Like `lemma check`, it is answered by the workspace's daemon, in a short-lived process the daemon runs for it, and in the command's own process with `--no-daemon`, with `--logging`, or when no daemon serves the workspace and none may be started. The report is the same either way.

| Option | Meaning |
| --- | --- |
| `--all` | List every informational finding, every candidate and every request that was not read, not just the first ten of each. |
| `--links` | Also list every link: those declared, then the calls inference found from code to documented operations, by calling repository and the service called, with each group's count and first ten calls (`--all` lists every call). With `--json`, the list is `link_list`: `declared` (`caller -> provider`) and `inferred` (`repository`, `location`, `operation`, `service`). |
| `--relation <name>` | Also print every row of a derived relation, such as `calls`. Repeatable. |

After the findings come candidates: suspected gaps in the description, such as a directory no service includes whose code writes the paths of described operations ([Candidates](verify.md#candidates)). A candidate never changes the exit code. With `--json` they are `candidates`.

Every report ends with what was looked at: the repositories and operations read, how many places in code were read as calls of them, how many places in tests write a described path (tests are not read as calls), and the requests Lemma saw and could not read as calls of a path, each with why ([What was looked at](verify.md#what-was-looked-at)). With `--json` this is `looked_at`.

Exits with 0 when no finding is an error, 4 when one is, and 1 on failure.

## `lemma map [mod.lm]`

Experimental. Reads a workspace as `lemma verify` does, in the command's own process, then serves it as a map to open in a browser on this machine. At first only its repositories show. Nodes are laid out in layers by what uses what: code that calls sits left of what it calls, whatever kind each node is. An open cluster's nodes take adjacent layers, laid out by the uses between them, so uses between clusters run one way, left to right; of two that use each other, the one a description's link says calls the other sits on the left, or else the one using the other more. Double-clicking one opens it: its services, a service's operations (grouped by path) and code, then directories, files and functions take its place in that order beside everything else, each with an eyebrow above its box naming the open clusters it sits in, such as `#platform › apollo`. Clicking a part of the eyebrow closes that cluster. Calls from code to operations, the code handling each operation, calls between functions and imports between files are drawn between whatever is shown at each end, counted. A call a description's link declares is drawn apart as "calls (declared)"; other calls to operations are inferred from the method and path a request names, so a request to another host that shares a path with a workspace operation shows as a call to it. Calls between functions are matched by name, as `lemma graph --source names` matches them: a called name is the one function in the caller's repository with that name, or the one in the caller's own file, and a name several functions share with no way to choose is left out; they are approximate, and drawn apart as "calls (by name)". clicking a node lights up its own. Typing in the search box (`/` focuses it) lists the repositories, services, operations, directories, files and functions whose names match, an operation also by its whole `METHOD /path`; choosing one pins it. Right-clicking a node opens its menu, which can pin it too. A pinned node is shown with only the chain through it, end to end, in a line: what reaches it, step by step, on the left, and what it reaches on the right, each node captioned with where it sits. The chain is read from every call, call between functions and handler in the workspace, whatever is open, at the pinned node's grain: repositories for a repository, services for a service, and functions, files and operations for anything finer. Imports are not followed. Each step keeps 16 nodes and says how many it left out: first those fewest uses from code in another repository than the step before it, so the code at each crossing and the branches leading to one come before branches that stay in one repository, with one of each repository before a second of any; then code in a service before code outside every service, such as examples; then the most connected. Pinning a function, or an operation whose handler the map found, shows that chain at once, then replaces it with `lemma graph`'s across the workspace (`--workspace`, three operations across each way), run through the daemon, with uses from the language servers ("calls (exact)"), or matched by name when they cannot answer. That chain goes where the map's own facts stop: through calls made through a value, into the code serving each operation a callee calls in another repository, and through links a description declares. An operation's chain is its handler's, with the operation at its centre. A definition the map does not hold, such as a constant, stands as its file. The first answer can take half a minute while the daemon reads the workspace; if `lemma graph` cannot answer, the chain stays as it was and says why. Escape returns to the tree, opened to show the node. An open node with more than 24 children shows its most connected ones and gathers the rest into one node, which opens to show them all. The open nodes, and the pinned one, are kept in the page's address, so a view can be linked to.

| Option | Meaning |
| --- | --- |
| `--port <port>` | The port to serve on, on `127.0.0.1` only. Default: 7700. |

Runs until stopped. Exits with 1 when the workspace cannot be read or the port cannot be used.

## `lemma check [mod.lm]`

Checks a change against every repository the entry module composes: declared links (persistence and schema agreement), links inferred from OpenAPI documents and code, and what each problem affects further up. See [Check links](check.md). The entry module's own requirements run beside the HTTP contracts, its behaviors run (with their checkers), and its allowances apply, as its `check main` selects them. See [The `.lm` language](language.md).

The check is answered by the daemon of the workspace the entry module is in, which it starts as any command does ([`autostart`](#settings)): through sentry when sentry is attached, and otherwise in a short-lived process the daemon runs for it, with the directory and environment of whoever asked. Lookups asked meanwhile are not held up. It runs in the command's own process instead with `--no-daemon`, with `--logging`, whose lines only that process can print, or when no daemon serves the workspace and none may be started. The report and the exit code are the same either way.

| Option | Meaning |
| --- | --- |
| `--change <name>` | The changed repository: its name (`billing`), its directory (`web-app`, for the repository named `web_app`), or `self`. |
| `--base <commit>`, `--head <commit>` | The commits before and with the change. Without `--head`, the working directory, uncommitted edits included. Without `--base`, where the checked-out commit left the repository's default branch (the branch a remote's `HEAD` names, else `main`, `master`, `develop`, `trunk` or `init.defaultBranch` on a remote, `origin` first, then locally): on a feature branch, everything the branch adds; on the default branch, only uncommitted edits. When no such branch shares the commit's history, as in a shallow CI checkout, a merge commit's first parent is the base (CI checks a pull request out as a merge); otherwise a clean checkout is an error naming `--base`, since the change would be empty and pass unchecked. So `lemma check --change billing` checks the work in progress. |
| `--last <N>` | With `--change`, instead of one change: check the repository's last N changes to its contracts one by one, each against the other repositories as they stood then. A change is a commit on the checked-out history that touched one of the repository's committed documents, or, for a service that commits none, its generator's `inputs`; any commit when there is no such file. Its base is its first parent. Every other repository is read at its last commit before the change, and a change older than another repository's first commit is listed as not checked. Under each change: the errors and warnings it introduced, and for each whose file names the field or parameter, the first later commit that changed the lines naming it there, and how many days later. Runs at level `check` unless `--level` says otherwise, runs no checkers, so it reports nothing from behaviors, and exits 0 whatever it finds: 1 only when a change could not be checked. Not with `--base`, `--head`, `--since` or `--run-base`. See [Calibrate on history](onboarding.md#6-calibrate-on-history). |
| `--level <level>` | `audit` (problems are warnings), `check` (problems and violated behaviors are errors) or `strict` (error-severity behaviors that are unknown or stale are errors too, and so is code an adapter or schema resolver could not read, whole or in part: in CI, a job without the dependencies an adapter or resolver needs fails instead of checking committed documents only; below `strict` that is a warning, `[adapter]` or `[resolver]`). Overrides the workspace's `level`. |
| `--all` | List informational findings too, not just their count. |
| `--select <name>` | Run this check of a parent `mod.lm` instead of its `check main`; or, when no check has the name, just the behavior or requirement it names, by address (`checks::retries`, `lemma.http.operation_without_consumer`) or by name alone when only one thing has it. A behavior that takes arguments runs only from a check. From a description with no program, it names one requirement of the built-in HTTP checks and lists only its findings. |
| `--since <token>` | With the daemon's sentry attached to the workspace: list only the findings that came and went since the answer the token names (the `sentry token:` line under an earlier answer with the same options), then the counts. A token sentry no longer keeps gets the whole report, saying so. |
| `--no-run` | Run no checkers: behaviors use the evidence already kept in Lemma's cache. A case whose inputs changed since is `stale`, and where Lemma watched its last run it names the first file that changed, appeared or went; one never run is `unknown`. |
| `--run-base` | With `--change`, also run checkers at the base, so a case that ended violated before the change and holds after it is reported as fixed: the behavior's line ends with `N fixed by this change`, and each fixed case follows with how it ended at the base, its operands' values there included. Without it, the base uses kept evidence only and a fix is reported only when that evidence was kept. Doubles the checkers' runs when nothing is kept. |
| `--engine <name>` | The rule engine for inferred links: `souffle` or `reference`. Default: Soufflé if installed. |
| `--evaluation <how>` | `demand` (the default) reads only the consumer code inferred findings can rest on, asking for more callers as traces reach further operations; `full` reads everything; `both` runs the two and fails if their findings differ. |
| `--explain` | Show why each inferred finding holds, down to the facts it rests on. |
| `--no-clone` | Never clone a repository: check those that are here, and exit 5 if that is not all of them. |

Prints each behavior as `behavior <identity>: <outcome> (<held> of <cases> cases held, <reused> of <n> evidence reused)`, evidence reused being what checkers kept from an earlier run with the same inputs. When what a checker observed cannot be kept, a line under the behavior says why (`not kept for 2 cases, so the next check runs them again: ...`), such as a repository it reads that is not a Git repository where no run can be watched. Each case that did not hold is a finding naming the expression, its file and line, each operand's value and the `because` text. A finding an allowance covers ends with `(allowed: <reason>)` and is informational. With `--json`, `behaviors` lists every behavior with its cases (`identity`, `outcome`, `problem`, `introduced`, `fixed`, `at_base` for a fixed case, `allowed`) and the evidence each used (`checker`, `case`, `key`, `reused`, `unavailable`, and `not_kept` with why what was observed was not kept); `requirement_changes` lists what a change added, removed or changed; findings carry `allowed`.

An operation a link still names that the change removed is a `link` finding (introduced, exit 4), and the other repositories are still checked. The command reports a change that deletes a document a service exports, or leaves an `include` matching nothing (`document_missing`, `include_matches_nothing`).

Exits with 0 when no finding is an error, 4 when one is, 5 when it finished but a `git(...)` repository was not cloned, and 1 on failure.

## `lemma lsp [mod.lm]`

Experimental. A language server for editors that shows what saved changes break, in every repository of the workspace. It speaks the Language Server Protocol over stdin and stdout; an editor starts it, and `lm lsp` serves `.lm` modules instead.

When it starts it asks the workspace's daemon for sentry, starting the daemon if none runs, and sentry stays attached for as long as the server runs. So the editor, `lemma check` and the MCP `check` tool share one watched workspace and each other's answers. Where no daemon may serve it (`[daemon] autostart = "never"`, or `LEMMA_SENTRY=off`) it watches the workspace itself. When a repository's saved files change, it is checked as `lemma check --change` would, and each finding the change introduced becomes a diagnostic on the line of code it names, in whichever repository that is. Each file the working directory changed gets a summary linking to those lines. Findings that were there before the change are not shown. It reads files from disk, so it follows saves, by an editor or anything else, not typing.

The workspace is the module given, or else the editor's `manifest` initialization option, or else the nearest `mod.lm` above the editor's folder that declares a workspace. The VS Code extension runs it with `lemma.checkOnChange.enabled`.

| Option | Meaning |
| --- | --- |
| `--level <level>` | `audit`, `check` or `strict`, as for `lemma check`. |
| `--no-run` | Run no checkers, as for `lemma check`. |
| `--engine <name>` | `souffle` or `reference`, as for `lemma check`. |

## `lemma daemon`

Runs commands for `lemma` with warm state: open databases, watchers on indexed directories, running language servers, and symbol names in memory. Every command starts it automatically; `lemma daemon` on its own runs it in the foreground. Language servers start when a lookup needs one, in the background when `lemma symbols` or `lemma outline` finds code of theirs or `lemma index` runs on a repository, or with `lemma daemon lsp start`; there is one per indexed root and language, and the settings below pause and stop idle ones.

**One daemon for each workspace.** A workspace is the nearest directory above a command with a `mod.lm` that declares a `workspace`, together with the repositories it names; otherwise the Git checkout the command runs in; otherwise the directory itself. A command walks up from where it runs to the nearest running daemon that serves it. If there is none, it starts one at the workspace's root, wherever in the workspace it was run, so the first command's directory does not matter.

A daemon answers only about its own workspace. It serves a directory when that directory's Git checkout is the workspace's own or one of the repositories its `mod.lm` names. A Git worktree placed inside a checkout is a different checkout, so it gets a daemon of its own and is never answered about the files around it. `index <path>`, `check <mod.lm>` and `daemon lsp ... <path>` go to the daemon of the directory they name, not of the one they run in.

A repository the `mod.lm` names outside the workspace's root (`local("../billing")`) is served, but commands run there walk up without reaching the daemon and start their own. `lemma daemon status` warns about each one; start Lemma from a directory that holds both, or move the repository under the root.

`LEMMA_DAEMON_SOCKET` names one daemon's socket instead: that daemon serves every directory, and no walking up happens. It is for a benchmark or a test that wants a daemon to itself.

| Command | Meaning |
| --- | --- |
| `lemma daemon start` | Start the daemon of the workspace the current directory belongs to, in the background, and return once it listens. It says which workspace the daemon serves, or that one already serves it. |
| `lemma daemon status [--all]` | The workspace the daemon serving this directory serves, with a warning for each repository it names outside its root; then its language servers: starting, running or paused, how long idle, and memory, and any passed over for being too slow (`[servers] when_slow`), or, while the daemon is answering a lookup that may ask a language server, which command that is, for how long, and how many wait behind it; and for each watched directory, how many directories it watches, or why every index walks it instead (such as the limit on watches). On Linux only the directories Lemma indexes are watched, one by one, not `node_modules`, hidden or Git-ignored ones. With `--all`, every daemon of the user. |
| `lemma daemon stop [--all]` | Stop the daemon serving this directory, or with `--all` every daemon of the user; it returns once each daemon and its language servers have stopped. A daemon answers the lookup it is on before it stops. |
| `lemma daemon lsp [path]`, or `lemma daemon lsp list [path]` | The language servers for the code indexed at `path` (a repository, or a workspace's members; the current directory by default): for each language, the server it uses and what it is doing (`stopped`, `starting`, `running`, `paused`, `failed` and why, or `not installed` and how to install one), then servers running elsewhere. `--json` prints the rows. |
| `lemma daemon lsp start [path] [--language <l>] [--provider <id>] [--wait]` | Start those servers in the daemon, in the background, or with `--wait` until each has loaded its project, reporting how long after the command it was ready or why it failed (exit 1). The servers are started together, so the wait is the slowest one's. A language's providers are tried in order, as a lookup tries them: when the first cannot start (typescript-language-server without a TypeScript it can use), the next serves. |
| `lemma daemon lsp stop [path] [--language <l>] [--provider <id>]` | Stop those servers. |
| `lemma daemon sentry start [manifest]` | Attach the daemon's sentry to a workspace (its `mod.lm`, by default the one in this directory). Sentry watches the workspace's repositories, and the daemon then answers `lemma check` on that workspace through it: what earlier checks read is kept and only what changed is read again, and a check is answered again at once when nothing it read changed. The report is the same as without sentry. It starts the workspace's daemon if none serves it. Asked for this way, sentry stays until `sentry stop`, or until no client holds it and no check has used it for `[servers] stop_after`. |
| `lemma daemon sentry stop` | Detach sentry. It also detaches when the workspace's directory is gone and when the daemon exits. |
| `lemma daemon sentry status` | The workspace, the directories watched in each repository, and how many checks sentry answered and reused. |
| `lemma daemon sentry events [--since <token>] [--wait <duration>]` | What happened since a token, a line each: repositories whose files changed, and checks answered (reused or checked, how long, and their counts), then the latest token. With `--wait`, it waits that long for an event when there is none yet, for a hook or a script to follow sentry. `--json` prints the events. |
| `lemma daemon --idle-secs <n>` | Run in the foreground, exiting after this many seconds without a command instead of the configured `idle_exit`. |
| `lemma daemon --root <directory>` | Run in the foreground for the workspace rooted at this directory, in place of the one the current directory belongs to. |

Sentry is experimental: its answers match a fresh check, but it can change or go away between releases. It is attached when a client asks for it and no longer than that. The MCP server and the editor's server ask when they start, and it is let go once every such client has gone. A command asks too unless [`[sentry] autostart`](#settings) says otherwise, as `lemma daemon sentry start` does by hand, and sentry asked for by commands is let go once none has used it for `[servers] stop_after`. `lemma daemon status` says who keeps it. A daemon has one sentry, for one entry module.

The daemon serves every later command, so it does not keep the environment of the command that happened to start it. It keeps only `HOME`, `USER`, `LOGNAME`, `PATH`, `SHELL`, the locale (`LANG`, `LANGUAGE`, `LC_*`), `XDG_CONFIG_HOME`, `XDG_RUNTIME_DIR`, `SSH_AUTH_SOCK`, the proxy variables and `LEMMA_*`. A shell's `GOCACHE`, `XDG_CACHE_HOME` or `TMPDIR` would otherwise redirect every later build and cache, and break them once that shell's directories are gone. Adapters and checkers that need a variable get it from their `env` settings. Set `LEMMA_NO_DAEMON=1` to run a command in its own process, with its own environment.

### Settings

The daemon reads `~/.config/lemma/config.toml` (or `$XDG_CONFIG_HOME/lemma/config.toml`, or the file named by `LEMMA_CONFIG`), and reads it again whenever it changes. Every setting is optional:

```toml
[daemon]
autostart = "always"       # who may start a daemon: "always", "clients" or "never"
idle_exit = "never"        # stop the daemon after this long without a command, whatever it holds

[servers]
pause_after = "10m"        # pause idle language servers
stop_after = "2h"          # stop idle language servers
memory_budget = "none"     # e.g. "2GB": stop the least recently used servers beyond this
when_slow = "report"       # a server that does not answer in time: "report" it, or ask the "next"
give_way_after = "60s"     # with "next": how long a server gets before the next is asked
try_again_after = "30m"    # with "next": how long the slow server is passed over in that repository

[sentry]
autostart = "always"       # who asks for sentry unasked: "always", "clients" or "never"
servers = true             # start a project's servers again when its files change
graphs = "graph"           # after an edit, get ready for the next graph: "off", "index" or "graph"
kept_ready = 4             # how many of the graphs last asked are answered ahead after an edit
watches = 16384            # directories watched for graphs: 0 watches none, "none" sets no limit

[runtime]
memory = "512MB"           # what warm runtimes may hold: "0" keeps none, "none" sets no limit
stop_after = "30m"         # stop an idle warm runtime
```

**Who starts a daemon.** `autostart` says what may start a daemon for a workspace that has none. A daemon that is already running is used by every command, whatever the setting, and `lemma daemon start` always starts one.

| `autostart` | A command run from a shell | The MCP server and the editor's server (`lemma lsp`) |
| --- | --- | --- |
| `"always"` (the default) | Starts a daemon. | Start a daemon. |
| `"clients"` | Does its work in its own process: the same answers, with nothing kept warm for the next command. | Start a daemon. |
| `"never"` | Does its work in its own process. | Do their work in their own process. |

`"clients"` is for a person who wants a daemon only where an agent or an editor is at work; `"never"` for a machine where nothing should stay in the background, such as CI. `--no-daemon` and `LEMMA_NO_DAEMON=1` are different: they keep one command out of a daemon that is running.

**When a daemon exits.** A daemon exits by itself once it holds nothing warm (no language server running or starting, no warm runtime, no sentry, no workspace watched for graphs) and no command has come for as long as `[servers] stop_after`. So a workspace nobody is using has no daemon; its next command starts one. With `stop_after = "never"` servers are kept, and so is the daemon. `idle_exit` is a limit of its own: the daemon exits after that long without a command, whatever it holds.

**What waits for what.** A daemon answers the lookups that may ask a language server (`refs`, `definition`, `implementations`, `signature`, `graph`) one at a time, in the order they came. Nothing else waits behind them: `symbols` and `outline`, which are answered from the index, `lemma daemon status`, and `check` and `verify` are answered at once, even while a lookup waits for a language server that is still loading. `symbols` and `outline` bring the index up to date first, as they always did, so a name added a moment ago is found.

**A server too slow for a question.** A lookup waits `--timeout-secs` (60 unless given) for a language server, whether the lookup started the server or the daemon had it running already; a server that does not answer in that time is stopped, and the next lookup starts it again. With `when_slow = "report"` one that does not answer in time fails the lookup, as any other failure does. With `"next"` the next installed server for the language is asked once the first has had `give_way_after` (the lookup's own wait unless set), and once it answers the slow one is passed over in that repository for `try_again_after`: `"0s"` asks it first every time, `"never"` leaves it for as long as the daemon runs. It is for very large repositories, where a server can be too slow for the most widely used names every time; the next server may hold much more memory. [Language servers](providers.md#when-a-server-is-too-slow) has the measurements and what the output shows. A command run in its own process reads these three settings too.

**Warm runtimes.** While the daemon runs, `lemma check` asks it to run a repository's Python (a `json.command("{python} -m …")` or `{python} script.py` resolver, or a type read with Pydantic) in a process that has already imported the repository's dependencies, so a run pays only for the repository's own modules. It prints what a new interpreter would, and anything that goes wrong runs the command as before. `memory` is the trade: the more a runtime may hold, the less a run waits. On one service with about 1,700 dependency modules, a 1.6 s resolver ran in 1.2 s with `"24MB"`, 0.7 s with `"96MB"` and 0.2 s once it could hold all 140 MB. A project's `.lemma/config.toml` may set `[runtime]` too, and overrides this file setting by setting. `LEMMA_RUNTIME=off` keeps none warm. `lemma daemon status` lists each one with the memory it holds. A check never starts the daemon for this.

**Who asks for sentry.** `[sentry] autostart` says who asks for sentry without being told to, in the words `[daemon] autostart` uses. `lemma daemon sentry start` always attaches it.

| `autostart` | A command run from a shell | The MCP server and the editor's server |
| --- | --- | --- |
| `"always"` (the default) | Asks, for the workspace of the nearest `mod.lm` that declares one, or else the nearest `mod.lm`. | Ask when they start. |
| `"clients"` | Does not ask: a check is answered with nothing kept, and a graph across the workspace asks Git about every repository. | Ask when they start. |
| `"never"` | Does not ask. | Do not ask. |

No command asks with `LEMMA_SENTRY=off` or when `CI` is set. On a workspace of six repositories, a graph asked after an edit took 0.03 to 0.10 s with sentry and 3.2 to 4.6 s without, because without it the daemon learns only that a repository changed and reads all of it again.

**What sentry does ahead of a request.** Watching a workspace for graphs, getting ready for the next graph, and starting stopped servers again are sentry's: they happen while sentry is attached and not otherwise. Without sentry the answers are the same, and each graph asks Git about every repository, as with `watches = 0` below.

**Graphs across a workspace.** With sentry attached, the first `lemma graph` in a workspace has the daemon watch each of its repositories and keep what following callers across them reads: file listings, API documents, and the routes and calls found in them. The next graph reads only what changed since, and `lemma daemon status` lists what is watched. On Linux a watcher takes one watch for each directory Git lists, out of a number the system limits per user (`fs.inotify.max_user_watches`) and that the indexes and your editor draw on too. `watches` is how many the daemon may take for graphs, over all workspaces: a quarter of the system's limit unless you set it, so the value above is only an example. The largest repositories that fit are watched. One that does not fit, or that the system will not watch, is checked when a graph is asked for: Git says whether its working directory is as it was at the last ask, and what was read of it is kept while it is. That costs one `git status` per such repository on every graph, so `watches` trades watches for time. On a workspace of six repositories and 9,155 directories, 5,672 of them in one repository, a repeated graph took 0.06 s with every repository watched, 0.11 s with `watches = 6000` (the largest watched, most of the others left to Git), 0.29 s with `watches = 4000` (the largest left to Git) and 0.33 s with `watches = 0`; with nothing kept it took 0.62 s. A workspace no graph has gone through for `[servers] stop_after` is let go, its watches included.

**Ready before the next graph.** Once a graph has been asked through a workspace, the daemon gets ready for the next one whenever the workspace's files change and settle: 0.2 s after the last change, or 2 s into a run of them. `[sentry] graphs` says how far, and trades work after every settled change for time at the next ask:

| `graphs` | What the daemon does once a change settles | First graph after an edit: the graph asked last | Another of the graphs kept ready |
| --- | --- | --- | --- |
| `"off"` | Nothing: the ask reads what changed. | 1.33 s | 1.25 s |
| `"index"` | Brings the index up to date as the graphs last asked did: the changed files, the exports, and each adapter's document. | 1.11 s | 1.14 s |
| `"graph"` (the default) | Also answers the graphs last asked again, unseen, the latest first, which leaves the traced system, the callers fetched and the language servers' answers as the files now have them. | 0.08 s | 0.05 s |

The times are medians over six edits in a workspace of six repositories, asked 6 s after the edit; a graph asked before the change settles reads what changed itself, at any setting (1.5 to 1.9 s there). An edit retires every answer the edited repository's language servers gave, whichever graph they were for, so a graph that was not answered ahead asks them again: 3.4 to 4.2 s there for a TypeScript or Python symbol, against 0.04 to 0.08 s for one kept ready. `kept_ready` says how many of the graphs last asked are kept, four unless you say. Each one more is a graph that costs nothing when asked next and one more to answer after every change: on one repository the four took 11 to 17 s of its language server's time, where the last one took 5 s. `kept_ready = 0` answers none, which leaves `"graph"` doing what `"index"` does.

For a working directory that is at its commit when it is prepared, as right after a commit, the adapter's document is the one later edits are patched from, so an adapter does not run again for each of them.

Getting ready takes the time the asks would have taken, after every settled change, and gives way to any command: the daemon stops at the next language server it would ask, or stops waiting for the one it is asking, serves the command, and goes on after it. The server is not interrupted, so a graph asked meanwhile waits only for the answer already on its way. Between changes the daemon looks four times a second, which took 0.1% of one core. A repository past the watches graphs may take reports no changes, so the daemon asks Git about it instead, no more often than every 2 s and with fifty times what asking took in between. A workspace no graph was asked through for `[servers] pause_after` is no longer kept ready. `lemma daemon status` shows the graphs kept ready for each workspace, and how often and for how long the daemon got ready for them.

Under each report it answers, sentry adds a line `sentry token: <token>`, and JSON output a `sentry` object; the findings and the exit code are the same as a check run on its own. A token stays the same while nothing a check reads changes. A check that asks for logs (`-l`) runs in its own process, and with `LEMMA_SENTRY=off` the daemon answers a check without sentry, keeping nothing from earlier ones. A check the daemon answers, with sentry or without, runs resolvers, adapters and checkers with the environment of the process that asked, as a check run in its own process does. `LEMMA_DAEMON_SOCKET` names another socket for the daemon, to run a separate one.

Durations take `s`, `m`, `h` or `d`, or `never`; sizes take `MB` or `GB`, or `none`. The values above are the defaults, except `watches`, and `give_way_after`, which is the lookup's `--timeout-secs` unless set. The daemon rejects unknown settings, so a typo shows up instead of being ignored; a file that stops parsing while the daemon runs leaves the previous settings in force.

The daemon pauses a server, and every process it started, with `SIGSTOP`: it uses no CPU, and the operating system can compress or swap out its memory under pressure. The next lookup resumes it, which took about 45 ms for gopls in testing, against seconds to start a server again.

Each workspace's daemon talks to `lemma` over a Unix socket of its own that only your user can open, in `$XDG_RUNTIME_DIR/lemma`, or in `/tmp/lemma-<uid>` where that is not set, and finds language servers on the `PATH` of each command it runs. A daemon started by a different build of Lemma is replaced automatically. The daemon is not available on Windows; commands there always run in-process.

### Repositories that are not cloned

`lemma index` and `lemma check` need the repositories a description names. A `local(...)` repository that is missing is an error. A `git(...)` repository that is not cloned follows the `clone` setting, read from `.lemma/config.toml` beside the description and then from the file above:

```toml
[repositories]
clone = "ask"              # "ask", "always" or "never"
```

`ask`, the default, asks in an interactive terminal and clones otherwise. `never`, or `--no-clone` on the command, or answering no, stops at the repositories that are here: `lemma index` warns, and `lemma check` lists what it could not reach and exits `5`. Queries and MCP tools never clone.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success. For `refs`, the server answered, including "no references found". |
| `1` | Error, such as no index, an unknown symbol, or an invalid configuration file. The message is printed to stderr. |
| `2` | `refs`, `implementations`, `signature` and `graph`: the name matches several symbols. The matching symbols are printed. Also any command given an option or a value Lemma does not know: the usage message is printed to stderr. |
| `3` | `refs`, `definition`, `implementations`, `signature` and `graph`: no answer. The file is stale, no server is installed, the server failed, or it does not support the question. |
| `4` | `verify` and `check` only: a finding is an error. |
| `5` | `check` only: it finished, but a `git(...)` repository was not cloned, so what reaches it was not checked. A finding that is an error exits `4` instead. |

## `lm`

`.lm` modules have their own command, `lm`, installed beside `lemma`. It checks and formats modules and serves them to editors; `lemma check` and `lemma verify` use what they declare. Every `lm` command runs in its own process, without Lemma's daemon or index.

```text
lm [--json] [--logging <level>] <command>
```

See [The `.lm` language](language.md).

| Command | Meaning |
| --- | --- |
| `lm check [mod.lm]` | Loads a module and everything it imports, and prints every problem as `file:line:column: severity: message`, then a summary. With `--json`, `diagnostics` lists each with its `module`, `path`, `line` and `column`. Exits with 1 if any is an error. |
| `lm fmt [paths...]` | Rewrites `.lm` files in the canonical layout ([spec 13, Layout](../.specs/13-lm-grammar.md#layout)): four-space indentation by brackets and continued lines, one space around operators and after `,` and `:`, at most one blank line in a row. Line breaks and comments are kept. Each path is a file or a directory to search; with none, the current directory is searched, skipping hidden directories, `target` and `node_modules`. A file with syntax errors is left alone and its errors are printed; a fragment without a `module` line is formatted. `--check` lists the files that are not formatted instead of rewriting them. Exits with 1 if a file has syntax errors or, with `--check`, is not formatted. |
| `lm new behavior <name> --handler <operation> [--through <link>] [--module mod.lm]` | Beta. Adds a checker named `<name>_run` and a behavior named `<name>` to the module, and writes the checker's script under the module's `tools/`. `--handler` is one of the module's operations with an `implementation`, as the module names it (`orders.place_order`); `--through` is a link a graph of the module holds (`"orders.charge -> api.createCharge"`), whose call the script replaces. The script follows the handler's language: Python runs the handler in place with the call replaced, with the service's `runtime.python` when it declares one; TypeScript runs it with Bun; Go gets a script saying which test to write. What a case sends and what the replaced call answers are marked `TODO`, and the behavior starts at `severity: warning`. Refuses a name already declared, a script that exists, and a module with errors, and leaves the module as it was if the result does not check. |
| `lm lsp` | Serves `.lm` modules to an editor over the Language Server Protocol, on standard input and output. |
