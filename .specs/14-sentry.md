# Sentry: warm paths for checks

**Status: experimental, 2026-11-09.** Built as far as [Rollout](#rollout) records, opt-in and labelled experimental: its answers matched fresh checks, but agent runs showed no time or cost benefit. The rows marked *decided* under [Decisions](#decisions) were settled in the design discussion that followed the November agent benchmark. Everything else is proposal. Measurements come from the `hill-climb` branch (commit 50ff30f), on a five-repository workspace of TypeScript, Python and Go services with their dependencies installed. Agent runs come from a private benchmark on the same workspace, whose figures are not recorded here.

## Problem

An agent checks one change many times. The verification skill (`skills/lemma-verify`) asks for a check at the end of each unit of work. The opt-in Stop hook then checks every edited repository again before the agent may stop. In the benchmark, agents following that skill ran several checks per task.

Every check is a new process that starts from disk. Here is `lemma check --change` on the repository whose links use schema resolvers:

| Run | Time | Where the time goes |
| --- | --- | --- |
| First, cold | 6.8 s | 4.9 s on declared links, most of it running resolvers once; 1.7 s inference |
| Again, nothing changed | 2.7 s | 0.16 s starting; 0.73 s declared links; 1.5 s listing files, decoding the kept facts of 3,404 files and reading 1,166 of 10,650 consumer files; 0.3 s Soufflé |
| After a one-line edit | 3.0 s | the same, plus one file parsed |
| Each other repository, again | 2.4–2.8 s | |

Almost none of a repeat run's work is new. It rediscovers that nothing changed:

- It lists and hashes files whose contents it already knows.
- It decodes facts it decoded seconds ago.
- It asks Git for the state of every repository.
- It evaluates the rules over the same inputs as last time.

At 100k files a warm check takes 2.2 s (the pre-release scale gate). Most of that is decoding and indexing data that did not change ([spec 12](12-segments-and-shared-storage.md)).

The daemon already keeps state warm for lookups: language servers, and a live symbol index per indexed directory ([spec 7](07-semantic-providers-and-indexing.md)). `lemma check` never uses that state, because it always runs in its own process.

The benchmark also showed what long-lived state costs when its lifecycle is wrong:

- **Leaked indexes.** The daemon kept every index it had opened, with its database files and watcher, until it ran out of file descriptors. After a day of short-lived workspaces it held 644 deleted files and 116 watchers. This was fixed in 50ff30f: the maintenance tick now lets go of indexes whose directory is gone.
- **Watch limits.** The watcher registers every directory under a root. A workspace with dependencies installed has 90,148 directories, 90% of them under `node_modules` and `.venv`. Three such workspaces exceed the machine's limit of 259,504 watches per user. When registration fails, the live index silently walks the whole tree on every run.

## Goal

An *ask*, a check that sentry answers, should cost what the change costs, not what the system costs. It should return the same report a fresh check would.

Between asks, sentry listens to file changes and prepares the check's inputs in small batches. It never evaluates rules, runs resolvers or runs checkers ahead of an ask. All of that happens when an ask arrives.

**Targets** (unmeasured):

- On the five-repository workspace, an ask with nothing changed in under 0.1 s, and an ask after a one-file edit in under 1 s.
- At 100k files (the scale gate), under 1 s after a one-file edit.
- A first, cold ask at most 10% slower than an in-process check.
- Watches registered in proportion to the directories Lemma reads, not the directories on disk.

**Not in v1:**

- Lookups that know the working copy, such as `refs` or `search` saying "you removed that symbol". These come next.
- More than one workspace per daemon.
- Incremental Datalog.
- Running anything ahead of an ask.
- CI, where nothing lives long enough to be warm.

## Decisions

| Decision | Status |
| --- | --- |
| Sentry runs inside the daemon, attached to one workspace at a time | decided |
| It attaches only to a daemon that is already running; it never starts one | decided; revised 2026-11-15: `lemma lsp` starts one, since turning it on in an editor is the user's opt-in. `lemma check` still never does |
| Sentry is the one headless node for every client: `lemma check`, the MCP `check` tool and `lemma lsp` all ask it, and none keeps a workspace warm of its own while it serves | decided, 2026-11-15 |
| Automatic attachment is opt-in, by the user | decided |
| Sentry listens and prepares; asks evaluate. No rule evaluation, resolver or checker runs ahead of an ask | decided |
| v1 serves checks only | decided |
| The name is sentry | decided |
| Everything below | proposal |

## Shape

```text
file changes ──▶ watcher ──▶ batches ──▶ preparation ──▶ prepared inputs
            (one per daemon)  (fast, slow, bulk)                 │
                                                                 ▼
lemma check, check tool, Stop hook ──▶ daemon ──▶ ask ──▶ change-driven evaluation ──▶ report
                                                   └── same inputs and options ──▶ the answer already given
```

Inputs are set as they change, and results are computed only when asked for. This is the model of salsa (rust-analyzer) and of Gradle's retained file system state, adapted to a check that spans repositories.

## 1. Prepared inputs: the warm path

| Input | A fresh check | Sentry keeps | Refreshed when |
| --- | --- | --- | --- |
| Each repository's state: its Git tree and the digests of changed paths | runs `git rev-parse HEAD^{tree}` and `git status --untracked-files=all` once in every repository an adapter, a resolver or a checker reads | the state, asked of Git again after a batch | a batch touches the repository, files no check reads included, or HEAD moves |
| Manifests (`lemma.yaml`, `mod.lm`) and their composition | parsed and composed | parsed and composed | one changes (slow batch) |
| Documents (OpenAPI, JSON Schema) | read and parsed | parsed | one changes (slow batch) |
| Code facts per file | lists every file, hashes it, decodes kept unit records, parses misses | decoded facts by content hash, in memory | a batch reports the file |
| Index terms for change-driven selection | reads kept term segments | in memory | with the file's facts |
| The base side | reads the repository at the merge-base | kept | the merge-base moves |
| Resolver outputs | read from the on-disk cache by repository state; run on a miss, in a [warm runtime](20-warm-runtimes.md) when the daemon has one | nothing ahead; read the same way at the ask | — |
| Answers | — | the report of each recent ask, by the fingerprint of its inputs | — |

Preparation writes the same unit records and segments a fresh check would ([spec 12](12-segments-and-shared-storage.md)). None of that work is wasted: an in-process check after a batch also starts warmer.

**Fast and slow batches.**

- A batch of source edits is **fast**: parse those files, then update their facts, their terms and their repository's state.
- A batch is **slow** if it touches a manifest, a document, a grammar or an ignore file, or if it moves the merge-base. Then sentry composes again, reads the documents again and rebuilds the base side.
- A newer batch cancels a preparation it would replace, and the two are prepared together. Sorbet cancels its slow path the same way.
- An ask never cancels preparation. It waits for it, since it needs the same work.
- Status counts fast, slow, bulk and cancelled batches.

## 2. Watching

Rollout step 0 replaces the recursive watcher per indexed directory with one watcher per daemon, shared by sentry and the live symbol indexes. That means one inotify instance on Linux and one FSEvents stream on macOS.

- **Only what Lemma reads.** Sentry watches directories in the index's selection, with ignore files respected. It also watches Git's metadata: `HEAD`, the refs, `index.lock`, rebase and merge state, and, for a worktree, the directory its `.git` file names.
  - A directory created later is watched when it appears, if it is selected.
  - `node_modules`, `.venv` and build output are not watched. Their changes do not change what a check reads today either, because resolver outputs are cached by the repository's Git state, which ignores them.
  - Hidden directories Git does not ignore are watched too, such as `.github`, because a check reads what Git lists. `.git` is followed separately, and `.lemma` never is, since a check writes to it.
  - A package installed into a virtual environment is not seen as a file change. An answer records the stamps of the interpreters it read, and is given again only while they hold.
- **Events are hints.** Before an ask, the watcher's barrier confirms that every change made before the ask has been reported. The barrier writes a marker file and waits for its event; reports arrive in order, so every earlier change has been seen. Reported paths are then read and hashed again. A full walk of the repository happens at the next ask when:
  - an event was lost;
  - the queue filled up (`IN_Q_OVERFLOW`);
  - FSEvents asked for a rescan;
  - or the barrier did not arrive in time.

  That ask is slower, but never wrong.
- **Limits are visible.** Registrations count against the per-user limits, `max_user_watches` and `max_user_instances`. When registration fails, sentry and the live indexes walk the tree instead, and `lemma daemon status` says so rather than hiding it.
- **Network file systems** such as NFS, SMB and FUSE report changes unreliably. Sentry does not attach there, and says why. Git's fsmonitor daemon refuses them by default too.

## 3. Batches and bulk state

- **Settling.** Changes coalesce until 200 ms pass without a new one. They are prepared at most 2 s after the first.
- **Bulk state.** A repository is in bulk state while Git is busy, or when one batch holds more than 1,000 paths. Git counts as busy when its `index.lock` is held, when HEAD or the refs are moving, or when a rebase or merge is in progress.
  - In bulk state, paths accumulate and nothing is prepared file by file.
  - When Git lets go and changes settle, one refresh runs. A very large refresh is left to the next ask, as a full walk that reuses kept unit records.
  - Watchman lets version control tools announce such states (`state-enter`, `state-leave`). Git sends no such signal, so sentry infers it.
- **Base.** When HEAD or the default branch moves, sentry asks Git for the merge-base again. If it changed, the base side is rebuilt as a slow batch.

## 4. Asks

**Routing.**

- `lemma check` asks the daemon only if it is already running. It never starts one for sentry.
- If sentry is attached to the workspace the command names (the same manifest, by canonical path), the daemon serves the ask.
- Otherwise the daemon's reply says so, and the command runs in its own process, as today.
- Commands that need language servers (`--anchors`) run in their own process in v1.
- `--no-daemon` and `LEMMA_SENTRY=off` always run in-process.
- The MCP `check` tool runs `lemma check`, so it follows the same route.

**The caller's environment.** Resolvers and checkers that an ask runs must see the caller's environment. The daemon's own environment may come from another shell or virtualenv. Today the resolver cache keys on `PATH`, `VIRTUAL_ENV` and `PYTHONPATH` as the process sees them (`inherited_environment`), and resolvers and checkers inherit the process's whole environment. So an ask carries its working directory and its environment, and the check code takes the environment as a parameter instead of reading the process's.

**Serving.** The daemon serves one request at a time today. It hands an ask, with its connection, to sentry's worker thread, so lookups keep being answered while a check runs.

**Steps.**

1. Wait for the barrier, then prepare whatever is pending.
2. Fingerprint the ask. The fingerprint covers:
   - the manifests;
   - each repository's state at the base and the head;
   - the options that change what is evaluated or reported, such as `--change`, `--base`, `--head`, `--level`, `--select`, `--no-run` and `--run-base` (options that only change how an answer is printed, such as `--json`, apply when it is rendered);
   - the environment variables the resolver cache already keys on;
   - Lemma's build.
3. If an answer with that fingerprint is kept, use it. Otherwise evaluate on the prepared inputs, using change-driven evaluation, with resolvers and checkers run on demand through their existing caches.
4. Render the result with the same code an in-process run uses.

**Output.** The report is the same as an in-process run's: the same findings, in the same order, with the same exit code. When sentry served the ask:

- JSON output adds a `sentry` object: the token, whether the answer was reused, and the batch it reflects.
- Text output adds one last line with the token, so an agent can ask for a delta next time.

Checks are deterministic (see CONTRIBUTING), so a reused answer is the answer a fresh run would give. Reusing answers is a local, in-memory form of the receipts in [spec 10](10-native-datastore.md). It is exactly as strict as the resolver and evidence caches a fresh check already relies on.

## 5. Tokens, deltas and events

- **Token.** A token is an opaque string naming sentry's instance and a position in its journal. Consumers must not parse it.
  - A token from another instance (sentry restarted or attached again) gets a full answer marked `reset`. So does a token older than the journal keeps.
  - Opaque tokens rather than timestamps follow Git's fsmonitor protocol, whose second version replaced timestamps because they raced with the watcher.
- **Deltas.** `lemma check --since <token>`, and `since` on the MCP `check` tool, report what changed since the answer at that token, for the same options. That means findings introduced since then, and findings that were there and are gone. Agents re-read whole reports today; one reached 117,000 characters.
- **Events.** `lemma daemon sentry events [--since <token>] [--wait <duration>] [--json]` lists the journal after the token:
  - **batches**: the repository, how many paths, whether fast, slow or bulk, and whether prepared or cancelled;
  - **state changes**: attached, warm, bulk entered and left, degraded (and why), detached (and why);
  - **answers**: the options, the counts of errors, warnings and informational findings, whether reused or evaluated, and how long they took.

  With `--wait`, the command blocks until there is an entry or the time runs out. This is pull with a cursor, like Watchman's clocks. Neither Claude Code's hooks nor MCP clients can receive a message pushed to them in the middle of a turn, but a hook or a script can long-poll.
- **Retention.** Sentry keeps the last 1,000 journal entries, and the last 8 answers per set of options.

## 6. Lifecycle and configuration

- **Attaching by hand.** `lemma daemon sentry start [MANIFEST]` attaches sentry to a workspace's `lemma.yaml` or `mod.lm`, by default the `lemma.yaml` in the current directory. It fails in two cases:
  - No daemon is running. The daemon starts with the first lookup.
  - Another workspace is attached. The error names it.
- **Attaching automatically.** This happens only if the user opted in, with `auto_attach = true` under `[sentry]` in `~/.config/lemma/config.toml`.
  - Then the first `lemma check` in a workspace, while the daemon runs and nothing is attached, attaches sentry and becomes its first ask. Its warm-up is that check, done once instead of twice.
  - A project's own configuration cannot turn this on, since opting in is the user's choice.
  - Never automatic when `CI` is set. Nx turns its daemon off in CI by default for the same reason.
- **Detaching.** Sentry detaches:
  - on `lemma daemon sentry stop`;
  - when the workspace's directory disappears (the maintenance tick from 50ff30f);
  - when the daemon exits or is replaced by a new build.

  Attachment does not survive the daemon. With `auto_attach`, the next check attaches again. Sentry's own activity does not count as requests for the daemon's idle exit.
- **Status.** `lemma daemon sentry status [--json]`, and a section in `lemma daemon status`, show:
  - the workspace;
  - its state: warming, warm, bulk or degraded;
  - pending paths;
  - batches by kind;
  - watches used against the limits;
  - memory held;
  - the last answer's token, whether it was reused, and how long it took.
- **Off.** `LEMMA_SENTRY=off` turns off both routing and attaching. Rails' Spring preloader shows why a cheap, obvious switch matters: when its warm state went stale, users reached for `spring stop` and `DISABLE_SPRING`.
- **Keys** under `[sentry]`:
  - `auto_attach`, default `false`;
  - `settle`, default `"200ms"`;
  - `max_delay`, default `"2s"`;
  - `bulk_paths`, default `1000`.

  Unknown keys stay errors, as they are under `[daemon]` and `[servers]`.

## 7. Where the code goes

- **`lemma-graph`** holds prepared inputs as a value. It offers `load` (everything, cold), `refresh` (changed paths per repository, and Git state) and a check over the prepared inputs.
  - The in-process `lemma check` becomes "load, then check". The warm path and the oracle therefore share one evaluation. They can differ only through stale prepared inputs, which the refresh rules and the differential gate guard against.
  - The environment becomes a parameter here.
- **`lemma-index`** holds the shared watcher: subscribers by root, the barrier, registration that follows the selection, and limits with their fallback.
- **`lemma-cli`** holds the daemon's sentry worker (its thread, batching, journal, routing and configuration) and the commands. Rendering stays unchanged.

## Correctness argument

1. Warm and fresh checks run the same evaluation code, over inputs of the same type.
2. Every prepared input is derived from file contents and recorded with their hash. The barrier guarantees that every change made before an ask was reported. Reported paths are hashed again, and any doubt falls back to a full walk.
3. An answer is reused only for an identical fingerprint, and checks are deterministic.
4. Sentry runs nothing ahead of an ask, so it causes no side effects between asks. Resolvers and checkers run at the ask, with the caller's environment and their existing caches, exactly as in a fresh check.

**Gate.** This follows the pattern `--evaluation both` set for change-driven evaluation.

- A differential mode replays each case's change as file edits into an attached sentry, asks, and compares the report with a fresh in-process check. Any difference fails the gate.
- It runs over the replay cases, the mutation cases, the fixtures, and the 10k and 100k systems.
- Seeded randomized sequences add what replays miss: edits and reverts, a Git checkout mid-sequence, a deleted directory, and simulated lost events.
- Resource tests check that watches and descriptors return to their baseline after detaching, and after a workspace is deleted.

**Landed, 2026-11-08.** A seeded sequence in `sentry.rs` compares every answer with a check run with nothing kept, and fails if hidden directories go unwatched. The private gate makes each case's change in the working tree of an attached workspace and compares JSON reports. On the final build it ran 384 cases (54 replays, 120 asks on mutations, 180 seeded steps, 20 asks on fixtures, 10 on 10k and 100k systems), plus 214 on the build before preparation: no differences, and every case answered by sentry. Lost events and resource limits are not simulated yet.

## Rollout

0. **Watcher.** This step is worth doing even without sentry.
   - One instance per daemon, with registration that follows the selection.
   - Limits and fallback reported; network file systems refused.
   - Per-event timestamps in the agent benchmark, to split an agent's time between the model, Lemma's answers, checks and hooks.

   Measure the watches per workspace, which should be near the 9,200 of the measured workspace's 90,148 directories that are not under dependencies, and confirm no change in behaviour.

   **Landed, 2026-11-08.** On Linux each live index watches only the directories its selection enters, one by one, and follows new ones when changes are collected. A failure is kept and shown by `lemma daemon status`. On the measured workspace the daemon holds 1,684 watches (90,148 directories on disk), and preparing a workspace for agents (index plus language servers) fell from about 95 s to 53 s, since registering every directory had been slow too. Still to do: an index still has its own watcher instance (5 for this workspace, against a limit of 128); one instance per daemon waits until that matters. Refusing network file systems waits for a way to ask the file system type. Sentry needs a watch scope covering what a check reads, which is wider than a symbol index's selection.
   Measured as well: a fresh clone's Git index makes `git diff-files` hash every file again (its entries are "racily clean"), 0.36 s on one repository against 0.013 s once the index is refreshed; the benchmark refreshes each clone's index before a run, as a developer's long-lived clone already is.
1. **Prepared inputs** in `lemma-graph`.
   - The in-process check rebuilt on them, with the environment as a parameter.
   - The differential gate.
   - A profile of the 0.73 s declared-links phase, to see how much of it is Git, documents and schema comparison.
2. **Hosting in the daemon.** Start, stop and status; batches, bulk state and cancellation; routing; reused answers; configuration. Measure against the targets.

   **Landed, 2026-11-08 (steps 1 and 2).** `lemma_graph::Warm` and `lemma_verify::Warm` keep a check's reads, and a test checks a warm check against a fresh one after an edit. The daemon hosts one sentry: `lemma daemon sentry start|stop|status`, `[sentry] auto_attach`, `LEMMA_SENTRY=off`, and `LEMMA_DAEMON_SOCKET` for separate daemons. Its worker collects reported changes every 200 ms and drops the kept reads of each repository that changed; an ask waits for every watcher's barrier, then reuses the last answer when its fingerprint (command, directory, environment, each repository's generation, the workspace's manifests, the date) is unchanged, or checks. Commands an ask runs get the asking process's environment (`CheckOptions::environment`; adapters get it under their runtime's variables). On the five-repository workspace: an unchanged ask takes 0.00 s, an ask after an edit 1.5 s (2.5 s in its own process), with the same report. Differences from the plan: settling, the maximum delay, bulk state and fast or slow batches are not built (a fixed 200 ms collection has sufficed so far); a change drops its whole repository's working-directory reads, not one file's; asks with `-l` or `--anchors` run in their own process; the worker's log lines are not shown.
3. **Tokens, deltas and events.** Add `since` to the MCP tool, and have the Stop hook and the skills read warm answers and deltas.

   **Landed, 2026-11-08.** A token is `<attachment>-<position>`: the attachment is a name drawn when sentry attaches, the position an answer's place in the journal; a reused answer keeps its token. Text answers end with `sentry token: <token>` and JSON gains a `sentry` object; `lemma check --since <token>` (and `since` on the MCP tool) prints the findings new and gone since that answer, for the same options, then the counts. `lemma daemon sentry events [--since] [--wait]` lists batches and answers; a wait is held by the worker and answered when an event comes or the time is up. The journal keeps 1,000 events and 8 answers per set of options. The Stop hook needed no change: its checks reach sentry like any other.
4. **An agent benchmark round** of verification-mode agents with and without sentry.
   - Each run gets its own daemon, through its own `TMPDIR`: the daemon's socket lives there, and a daemon attaches only one workspace.
   - Compare time and cost with the same agents before sentry.

   **Ran, 2026-11-08 (build df02198).** Agents with sentry took no less time and cost no less than agents without it. Time spent in checks fell slightly, and the model took most of every run in both arms. Differences in how many runs were done right are not attributed to sentry: some of the misses came from the benchmark's permissions blocking a code generator.

5. **After that round.**
   - One answer is held per ask, up to 16, instead of only the last.
   - A batch drops only the files it touched. Once changes settle, it lists the repository and parses the changed code as the last check read it, and attaching lists each repository. Nothing is evaluated ahead of an ask. Changes settle after 200 ms, or at 2 s; a batch of more than 1,000 paths, or one that lost events, only lists.

   On a five-repository workspace, an ask after an edit takes a median of 1.9 s against 2.7 s for a fresh check, and 2.1 s before this work. An unchanged ask takes 0.01 s. Whether the batch had settled makes no measurable difference (1.94 s settled, 1.92 s raced), since parsing one file takes milliseconds; the gain comes from keeping what did not change. A traced ask after an edit (2.0 s) spends 0.23 s parsing OpenAPI documents as it loads, 0.13 s on declared links, 0.28 s before listing, 0.23 s reading documents, 0.08 s on services and clients, 0.25 s in the reference engine, 0.39 s choosing consumer files and reading their facts, and 0.34 s in Soufflé. Preparation covers listings and facts only: the fast and slow batches of section 1 and cancellation are not built. On a generated 100k-file system the first ask after attaching took 16 s and the first after an edit 11 s (a fresh check, run second, took 0.5 s and 2.4 s), and later asks about 1.4 s, so the memory it fills is paid for once per attachment.

6. **After the trace.**
   - Parsed OpenAPI documents are kept by their content, so a batch that does not touch one does not parse it again.
   - A batch touching only test code or prose leaves answers standing, unless the last check read one of those files or ran a behavior. This assumes a schema or adapter command does not depend on test code or prose.

   An ask after an edit now takes a median of 1.65–1.69 s. Every answer across 982 differential cases on all builds equalled a check with nothing kept, and none fell back. Lost events and resource limits were not simulated.

   **A second round, stopped early (build 0359bd6),** showed the same. The tasks that finished differ between the arms, so it gives no like-for-like comparison. Checks are a small part of an agent's run and the model most of it, which is the ceiling on what sentry can save an agent.

7. **Graph traces read through what is kept (2026-11-13).** A `lemma graph` in a workspace follows callers across it by the same inference a check runs, and read everything for it on every ask: listing each repository through Git, the services' documents, the generated clients and the consumer files' facts. In the daemon it now reads through a `lemma_graph::Warm` of its own, kept per workspace with a watcher on each repository (`watched.rs`, which sentry's worker uses too). An ask waits for every watcher's barrier and drops what changed, as a check asked of sentry does; nothing is answered from memory, so the trace is evaluated each time over what is kept. It needs no sentry attached and keeps no answers. A repository that cannot be watched is checked with Git at each ask instead (see the watches below). On a six-repository workspace a repeated ask went from a median of 0.63 s to 0.34 s, with the same output, and edits made between asks gave the answer of a process that keeps nothing.

   **The system a trace read is kept too.** With the reads kept, a repeated ask still evaluated the inference again (0.13 s of 0.25 s), fetched the callers of each operation it reached, and decoded the functions of every repository it entered (0.6 s of a 0.95 s ask that crosses four repositories). Traces from different symbols share all of that, as one check's traces do, so the daemon keeps the system as last read (`lemma_graph::TracedSystem`: descriptions, routes and operations, fetched calls, indexed functions) with the workspace's state: each repository's generation and the description's stamp. A trace uses it while the state is the same and reads it again otherwise; an error drops it. This is an answer's inputs held, not an answer: the walk from the asked symbol runs every time. The median went from 0.34 s to 0.14 s and the mean from 0.51 s to 0.18 s, with the same output and the same answers after edits.

   **The index refresh before a graph uses the kept working states.** Every query refreshes the workspace's index first, and for each member with an adapter that asked Git for the working directory's state (`git status`, 50 ms on the largest repository) to find the document kept for it: by then most of an ask that stays in one repository. Once a workspace is traced, the refresh takes each watched member's state from what the trace keeps (`Warm::states`), which a change to that repository drops. A member indexed elsewhere, such as a worktree at a pin, is not watched and is asked about every time. Median 0.13 s to 0.08 s, mean 0.17 s to 0.11 s.

   **After an edit.** The first graph after an edit took a median of 5.2 s on the same workspace (six kinds of edit, four each, base documents kept), nearly all of it building the edited repository's exports again: finding the routes its services' code writes parsed each of 2,300 files in turn. They are parsed on every core (2.5 s), and the daemon keeps each file's routes with the digest of the contents they were read from, so an edit parses the file it changed (1.8 s). It keeps each service's documents too, parsed and laid over each other, with a digest of the texts they were made from: 0.2 s of megabytes of JSON read again after an edit that touched none of it (1.5 s). What is left is 0.7 s reading the traced system again (the inference and two rounds of fetching callers, each a rule evaluation), 0.3 s of the rest of the exports, and, when the edited file holds the asked symbol, the language server resolving its references again (3.5 s for TypeScript and Python here).

   **What it costs, and when it is let go.** After the same 33 asks the daemon held 188 MB where it held 761 MB before (it no longer reads megabyte documents on every ask), and 11,003 inotify watches where the index's own took 1,841: a watch per directory Git lists in every repository of the workspace. A workspace no graph has been traced through for the servers' `stop_after`, or whose description is gone, is let go with its watches (`Engine::maintain`), and `lemma daemon status` lists what is watched.

   **Without a daemon (2026-11-14).** A trace has rounds: the inference, then each fetch of callers. In a process that does not stay, each round listed the repositories through Git and read the services' documents and the generated clients again, 0.3 s of a 1.5 s ask. One trace now reads through a `Warm` of its own, dropped with it (`trace_once`). With `--no-daemon`, three asks that cross repositories went from 1.5–1.65 s to 1.1–1.2 s and one from 0.92 s to 0.72 s; two that stay in one repository took 0.65 s before and after.

   **Routes on disk (2026-11-14).** The routes kept per file lived in the daemon, so the first edit after a daemon started, and every edit without one, parsed every file of the edited repository again. Each repository's are now also written beside the build's facts (`exports::Kept::stored_in`: one file per repository, by path and the digest of the contents read), taken in when a process first builds that repository's exports and written again when a file's routes were read from its code. A build of Lemma reads only its own. Without a daemon the first graph after an edit went from 4.0–4.2 s to 3.2–3.3 s, the trace's kept rounds included; what is left there is the language server starting (1.1 s), the trace (0.85 s) and the edited repository's documents parsed again (0.3 s).

   **How many watches, and a repository without one (2026-11-14).** The watches are the one cost a machine may be unable to pay: inotify limits them per user (8,192 on older kernels), and the live indexes, sentry and an editor draw on the same number. `[graph] watches` is how many the traced workspaces may take between them (`Config::graph_watches`, `Engine::set_graph_watches`): a quarter of the system's limit unless set, `0` for none, `"none"` for no limit. Within it the largest repositories that fit are watched (`chosen_to_watch`, counted beforehand by `lemma_index::watches_needed`), because the repositories left out are checked at the same time and an ask waits for the slowest of them, which is the largest.

   A repository left out, or one the system refuses to watch, used to be read in full for every ask, and it moved the workspace's state every time, so the kept system never held either. It is now checked when a collection confirms (`seen_unwatched`): Git's state of its working directory (the tree and a digest of each file that differs, untracked ones included), with the size and time of each file kept reads hold by name, since Git may ignore one. A directory outside Git, such as one that holds only the workspace's description, is checked by the size and time of its `.lm` files. While the check gives what it gave before, what is kept of the repository stays and its generation does not move. Git is asked once per ask (`TracedWorkspace::begin_ask`), about all such repositories at once. Sentry's worker gets the same check for a repository it could not watch, when a collection confirms; its periodic collection leaves such a repository alone.

   On the six-repository workspace (9,155 directories, 5,672 of them in one repository) a repeated ask took a median of 57 ms with every repository watched, 110 ms with `watches = 6000` (the largest and one small repository watched, 5,895 watches, four left to Git), 293 ms with `watches = 4000` (the largest left to Git, 3,483 watches) and 330 ms with no watches, against 622 ms before this item. Git takes 0.21 s over the largest repository and 0.04 s over the next, which is why watching the largest first matters. The first graph after an edit took a median of 1.6 s with every repository watched, as before, and 2.0 s with none. The output was the same in each, edits made between asks gave the answers `--no-daemon` gives, and the daemon held the same memory (186 MB). Changing the setting lets go of the workspaces watched, and each is watched again, within the new number, at its next graph. `lemma daemon status` says how many watches are taken and how many are allowed.

   Not done: the watches are not shared. A workspace with sentry attached and graphs traced through it is watched twice, and a member's indexed directories are watched by its live index and by the trace. Rollout step 0's one watcher per daemon would end both.

   **Ready before the ask (2026-11-14).** The first graph after an edit read what changed when asked: the edited repository's index and exports, an adapter's document, the traced system, and the language server's references when the edited file holds the asked symbol. All of it can be read as soon as the edit settles. The engine keeps the graph last asked through each traced workspace (`GraphAsk`: its arguments and where it was asked from), and a second timer in the daemon (`send_prepare_ticks`, every 0.25 s while a workspace is kept ready and every 2 s otherwise) has it look for changes that have settled (`TracedWorkspace::has_settled_changes`, by the rules sentry prepares by: 0.2 s after the last change or 2 s after the first, and not while Git holds the index lock). For each such workspace it does ahead what that graph would do if asked now (`Engine::prepare_graphs`), as far as `[graph] prepare` says: `index` brings the index up to date as the ask did, `graph` also answers the ask again with nothing shown, `off` does nothing. The default is `graph`.

   It runs in the daemon's one loop, like every command, so nothing is read by two threads; a command that arrives meanwhile waits, and an ask for the same graph would have done the same work itself. An ask that arrives before the change settles reads what changed, and leaves nothing to prepare. Getting ready does not count as being asked: the workspace is let go, and no longer kept ready (after the servers' `pause_after`), by when a graph was last asked for. A repository checked with Git rather than watched is not prepared, since nothing reports its changes between asks.

   This also closes the gap of the missing base document: a repository whose working directory is at its commit when it is prepared, as it is right after a commit, gets its adapter's document for that commit, which later edits are patched from. Before, someone who only asked for graphs, and first asked with files already edited, ran the adapter for every edit (3 s on the workspace measured).

   Measured on the workspace of six repositories, the first graph after an edit, asked 6 s after it (median of six edits, each asked three or four times):

   | `prepare` | The graph last asked | Another graph asked last |
   | --- | --- | --- |
   | `off` | 1.33 s | 1.25 s |
   | `index` | 1.11 s | 1.14 s |
   | `graph` | 0.08 s | 0.39 s |

   `index` saves little, because most of an ask after an edit is reading the traced system again and, when the edited file holds the symbol, the language server's references (3.8 to 4.4 s for a TypeScript or Python symbol). `graph` has both ready for the graph it answered (0.05 and 0.13 s for those two), and for another graph the traced system and the index but not that symbol's references (3.0 to 3.5 s). That is why `graph` is the default, chosen by the user on these numbers on 2026-11-14: it is the one point with a large gain, and what it costs is work after every settled change (what the ask would have taken, 0.4 to 4.4 s here) during which other commands wait. Asked right after the edit, before it settles, a graph took 1.7 to 1.9 s at every setting. Every answer was the one `--no-daemon` gives, at `index` and `graph`, asked at once and after 6 s. A repeated graph took 55 to 59 ms as before, and the timer took 0.08 s of processor time a minute while a workspace was kept ready and nothing changed. A scratch repository whose adapter is a command showed the base document: after a commit with nothing asked, the adapter ran once more at `index` and not at `off`.

   **More than one graph, and giving way (2026-11-14).** Two things the first version left. Only the graph last asked was answered ahead, and an edit retires every answer the edited repository's language servers gave (`Store::update_snapshot` raises the snapshot's generation), so any other graph asked next paid for its servers again: 3.4 to 4.2 s for a TypeScript or Python symbol on the workspace measured. And getting ready ran to its end in the daemon's one loop, so a command arriving meanwhile waited, up to 4.4 s there.

   The engine now keeps the graphs last asked through a workspace, the latest first and each once (`keep_ask`), as many as `[graph] kept_ready` says, four by default, and answers each ahead in that order (`Engine::prepare_graph`, from the asks left in `unprepared`). Measured locally on two public repositories, asking by hand after an edit showed why the number is a setting: a server's work after an edit is paid by symbol, not once (5 to 7 s for one Python method whether asked first or second), and the four graphs kept took 11 to 17 s of one TypeScript server's time where the last took 5 s.

   Getting ready gives way to a command at three places. The daemon gives the engine a function that says whether a caller has connected to its socket and not been accepted (`has_caller_waiting`, a `poll` of the listener), and the engine asks it between asks and before reading the system. While asks are answered ahead it also gives it to the session pool (`SessionPool::interrupt_when`), which ends a lookup with `QueryError::Interrupted` before a server is asked, and to each server's client (`LspClient::interrupt_when`), which stops waiting for an answer, or for a server that has just started to load its workspace, within 10 ms. The request is not cancelled: the server goes on, and the same request made again before the server is told of a change waits for the answer already on its way (`Connection::left_unanswered`), so a graph asked during a prepare neither waits for the whole of it nor asks twice. The asks not done stay in `unprepared` and are taken up at the next tick. One of the daemon's own timers connecting looks like a command and stops a prepare the same way; it costs one tick.

   A repository without a watcher, one past `[graph] watches`, reported nothing between asks and so was never got ready. `WatchedWorkspace::look_at_unwatched` now asks Git about those from the same timer, no more often than every 2 s and leaving fifty times what asking took in between, and a repository that is not as Git last saw it counts as a settled change. `lemma daemon status` says, for each workspace, after how many changes the daemon got ready, how long that took in all and how often it gave way (`GotReady`): what being ready costs, where it can be read.

   Measured on the workspace of six repositories, 6 s after an edit, median of six edits: the graph asked last 0.08 s as before; with another graph asked last, 0.41 s before and 0.05 s now (the TypeScript symbol in the edited file 4.18 s to 0.04 s, the Python one 3.44 s to 0.08 s). Every answer was the one `--no-daemon` gives (18 edits over three settings), a repeated graph took 52 to 54 ms against 53 to 64 ms before, and the other commands gave the same output (28 of 28). A `lemma symbols` sent 0.8 s after an edit to a TypeScript file waited 3.1 to 4.5 s before and 0.04 to 0.07 s now; after the first edit since the daemon started, when the server had yet to load its workspace, 15.8 s before and 0.04 s now. With no watches at all (`watches = 0`), the first graph 15 s after an edit took 1.83 s before and 0.77 s now (4.15 s to 0.32 s for the TypeScript symbol), bounded by how seldom Git is asked. With a language server made to take 6 s, the graph asked after a `symbols` that had interrupted a prepare took 5.2 s, the rest of the one answer, and the server was asked once.

   **Where an ask right after an edit spends its time.** A graph asked before the change settles reads what changed itself, 1.4 to 1.6 s for a Go handler there, and nothing here changes that. Logged at `debug`, one such ask spent 0.39 s building the edited repository's exports again (0.16 s reading every file of its two services for routes, though one file changed, and 0.23 s finding the handlers of the first service's operations), 0.23 s asking the language server, and 0.9 s reading the system and tracing through it in three rounds, each reading the generated clients and the services again (40 to 110 ms) and running Soufflé (60 to 110 ms). No one step is a quarter of it. Left as they are: exports kept by service rather than by repository, a file's routes kept by its size and time rather than by reading it, and inference that takes a change rather than the whole system ("Incremental Datalog" below).

   Not done: the graphs kept are the ones asked, not the ones an edit touches, so a symbol never asked about is still read when asked; bringing the index up to date, adapters included, does not give way; a command for the same server waits for the answer on its way; and a server being started in the background is waited for to the end.

8. **A headless node for every client (2026-11-15).** `lemma lsp` ([spec 5](05-lsp-and-integrations.md#change-diagnostics-experimental)) kept a watched workspace of its own, so an editor and an agent on the same workspace watched it, read it and checked it twice, and never shared an answer. It is now a client of sentry, as `lemma check` and the MCP tool are:

   ```text
   lemma_graph::Warm            kept reads
          │
   sentry (daemon)              watches, collects, prepares, answers asks, keeps answers and the journal
          │
     ┌────┼──────────┐
    CLI  MCP     lemma lsp      each renders the same report its own way
   ```

   - `lemma lsp` attaches sentry to its workspace (`daemon::attach_sentry`), starting a daemon, or replacing one of another build, if none serves. Attaching is idempotent for the workspace already attached. It follows the journal with `events --wait` on a thread of its own, and checks a repository once its batches have been quiet for 0.3 s, by asking `check --change <repo> --json`, as `lemma check` would. When sentry is attached to another workspace, turned off, or goes away, it watches the workspace itself, as before; it never re-attaches by itself, so two builds cannot keep replacing each other's daemon.
   - A batch says how many of the repository's own paths changed, and whether it was bulk. A workspace's directory no longer counts its repositories' files as its own (on macOS one recursive watch reports them), and a batch of Git's files alone, which a check's own `git status` rewrites in a superproject's `.git/modules`, counts none. A client then checks only what changed.
   - The JSON report gives each finding's bound `values`, which say where its code is, and the `sentry` object says whether the answer was reused and how long evaluating it took (`evaluation_ms`). The rest of an ask's time is what asking costs, which `lemma lsp` logs with each check.

   Measured on the fixture workspace of eleven repositories, before any work on the transport: an ask answered from a held answer took a median of 168 ms from `lemma check` (8 ms of it starting the process) and 166 ms from the MCP tool, which runs `lemma check` as a child. `lemma lsp` spent 88 to 262 ms asking per check. Nearly all of it is the barrier: an ask waits for each of the eleven watchers' markers in turn.

   **The transport, 2026-11-15.** What an ask costs besides evaluating, on the fixture workspace (medians of 60 asks per client answered from a held answer; for `lemma lsp`, 20 checks of an edit):

   | Step | `lemma check` | MCP `check` | `lemma lsp` asking | Agent after the editor |
   | --- | --- | --- | --- | --- |
   | Before | 173.9 ms | 170.1 ms | 87.9 ms | 664 ms |
   | Every watcher's barrier begun before any is awaited | 34.8 ms | 34.2 ms | 12.8 ms | |
   | The MCP server asks sentry itself, without a child process | | 12.4 ms | | |
   | A journal follower asks as of a token, and is answered without collecting | | | 0.8 ms | |
   | Answers held under what is evaluated; Git's index rewrites are no change | 29.8 ms | 12.5 ms | 0.7 ms | 21.8 ms |

   - Starting any process from the measuring harness takes about 10 ms (`/usr/bin/true` 10.5 ms, `lemma --version` 11.2 ms), so a `lemma check` answered from a held answer is that, the barrier, and about 2 ms.
   - The barrier is what is left, and it is FSEvents': with latency 0 and `NoDefer`, the marker's event takes a median of 12 to 14 ms to arrive when the stream has been idle, and 5 to 7 ms when it is busy, whether one repository is watched or eleven. `FSEventStreamFlushSync` is no barrier: it returned in 0.2 ms, but the write's event had arrived by then in 1 of 40 trials. Linux's inotify queue has no such delay.
   - An ask from `lemma lsp` follows a change sentry already collected, so it needs no barrier; `lemma check` and MCP asks still confirm, since a file may have been saved a moment before.
   - "Agent after the editor" is `lemma check --change ctx` right after `lemma lsp` checked the same edit. It was a fresh evaluation, since answers were held under the command line, directory and whole environment, and since each check's own `git status` rewrote the submodules' indexes under the workspace's `.git/modules`, which moved the workspace directory's generation. Answers are now held under the workspace, the options that change findings and the toolchain variables, with printing done per ask; an answer that ran a behavior is given again only for the same whole environment. A change only to Git's index, lock files or objects counts as none. Different `PATH`s, as between an editor started from the Dock and a shell, still keep answers apart, as they should.

9. **Graph traces go down too, and through declared links (2026-12-06).** A workspace graph followed callers only: `--workspace` added nothing to callees, so a symbol's graph stopped at the HTTP calls its code makes, and a lambda function another service invokes by a declared link was an island in both directions. Two changes, both in the trace a check's inference already serves:

   - **Down.** From the symbol and the callees found in its repository, the trace follows the operations their code calls to the code serving each in another repository (its route's handler, found as the climb finds it), and below that by name, three calls deep and functions and methods only. A name defined in the caller's own file means that definition even when other files define it too, and a destructuring is the definer of what it binds, which is how a route constant registering `handler` reaches the code `createRoute({ ... })` was given. `--across` counts operations crossed, as it does going up. The calls of every operation are fetched once per traced system: on the six-repository workspace the trace took 33 s cold, almost all of it the inference a climb pays too, and 0.8 s of it the fetch.
   - **Declared links.** A declared operation becomes a route served by its implementation, and a declared link a call from the client operation's implementation; operations are keyed by address. An implementation that is a class (a Python lambda registered by a metaclass) is served by its methods, and a class given to start from is read as its methods, whose nodes take the class's id.

   From the functions service's `execute_action` class, the climb now reaches the worker's generated client for it, the route that invokes that client, and the code in four other repositories calling that route; before, it reached nothing. When `--direction both`, the climb starts from the symbol and its callers only, and the descent from the symbol and its callees: the callers of a callee are not callers of the symbol.

   **The functions between, in other repositories too.** A climb linked each route it reached in another repository straight to the caller its walk started from, so a route whose handler was eight calls from that caller sat beside one a call away, and a shared helper made dozens of routes look like direct callers. It now keeps the functions between the handler and the caller there, as it always did in the first repository, ending at the caller's node.

**Later:**

- Lookups that know the working copy.
- Edit hints from agent hooks, as `dmypy recheck --update` takes them.
- A Watchman backend for very large repositories. Buck2 uses Watchman for those and `notify` otherwise.
- More than one workspace.
- Incremental Datalog, if evaluation comes to dominate ([spec 10](10-native-datastore.md)).

**Parked (2026-11-15),** settings rather than design, left as `TODO`s where each goes:

- Keeping watchers awake between asks, to trade battery for the FSEvents wake-up a confirming ask waits for (`Watch::begin_barrier`).
- Naming the variables answers are shared across, so an editor started with another `PATH` than the shell can share them when both find the same tools (`Worker::fingerprint`).
- Taking a daemon's build identity once, when it starts, so a daemon whose binary a build replaced in place does not answer as the new build (`daemon::build_id`).

## Prior art

| System | What it does | What sentry takes |
| --- | --- | --- |
| Gradle file system watching | Keeps a virtual file system in the daemon between builds, kept current by file system events. Uses one inotify watch per directory and one instance per daemon. Gives no benefit when the daemon dies after each build. | One watcher instance per daemon; watch only what is read; warm state lives as long as the daemon |
| Bazel `--watchfs` | Off by default. The watcher supplies candidate changes, and Skyframe's dependency tracking decides. Skyfocus keeps incremental state only for declared working directories. | Events are hints; correctness comes from contents; one attached workspace |
| salsa, and Buck2's DICE | Inputs are set when they change, and derived queries are computed on demand. A pending write cancels queries on the old revision. Unchanged results stop propagation (early cutoff). | Prepare inputs, evaluate on ask; cancel stale preparation |
| dmypy | Keeps type-checking state in memory. Takes changed files from a watcher or the client (`recheck --update`, `--remove`), so unchanged files are not even stat'd. | Changed paths from the watcher; client hints later |
| Sorbet | A fast path for small edits, such as inside method bodies, and a slow path otherwise. A new edit cancels a running slow path. It counts both. | Fast and slow batches, cancellation, counters in status |
| Flow lazy mode | Focuses files its watcher reports. Saved state hashes each file, so only modified files are parsed. A lazy start from saved state does not recheck, so new errors stay hidden until a file is focused. | A hash per file; warm must never mean skipped |
| Watchman | Clocks and `since` queries, and subscriptions that settle. `state-enter` and `state-leave` hold or drop notifications while version control works. | Tokens; bulk state |
| Git fsmonitor | An opt-in daemon (`core.fsmonitor`) with start, run, stop and status, on a Unix socket. Refuses network file systems by default. Its hook protocol moved from timestamps to opaque tokens. | Opt-in; opaque tokens; network file systems refused |
| Nx daemon | Keeps the project graph in memory, with a file watcher. Off in CI by default; an environment variable overrides that. | Never automatic in CI; an environment switch |
| Rails' Spring | A preloader that polls for changes. It is known for stale code, CPU use and inotify limits on CI. Users reach for `spring stop` and `DISABLE_SPRING`. | Staleness impossible by construction; a cheap off switch |
| Incremental Datalog: Soufflé research, IncA, DBSP | Upstream Soufflé recomputes from scratch. Research engines evaluate incrementally, with proofs that the results match. | Not in v1: Soufflé takes 0.3 s here, and change-driven evaluation already shrinks its input |

None of these check agreement across repositories; that part is Lemma's. The mechanics beneath it are well understood.

## Open questions

- **Declared links.** What the warm 0.73 s is made of decides what sentry keeps for it. Rollout step 1 profiles it.
- **Memory.** How much decoded facts take at 100k files, and whether one workspace needs a budget or only a number in status.
- **The token in text output.** Whether to print it whenever sentry serves an ask, or only once `--since` has been used.
- **Environment in fingerprints.** The resolver cache keys on `PATH`, `VIRTUAL_ENV` and `PYTHONPATH`. Should answers key on more, given that checkers' evidence does not either?
- **macOS.** Whether one FSEvents stream keeps the barrier's ordering across roots, and how coalesced events map onto batches.
- **Worktrees and submodules.** Which Git metadata to watch when `.git` is a file.
- **The first automatic ask.** Whether it is served by sentry, so its warm-up is the check itself (proposed), or run in-process while sentry warms beside it.

## References

- Gradle: [file system watching](https://docs.gradle.org/current/userguide/file_system_watching.html), [introducing file system watching](https://blog.gradle.org/introducing-file-system-watching)
- Bazel: [filesystem watching](https://bazel.virtuslab.com/book/5~9~5/), [Skyframe and incrementality](https://bazel.virtuslab.com/book/2~4~1/) (a third-party book)
- salsa: [cancellation, PR #265](https://github.com/salsa-rs/salsa/pull/265), [`cancelled.rs`](https://docs.rs/crate/salsa/latest/source/src/cancelled.rs); Buck2: [Modern DICE](https://buck2.build/docs/insights_and_knowledge/modern_dice/), [Watchman or notify, issue #59](https://github.com/facebook/buck2/issues/59)
- mypy: [`dmypy recheck --update`, PR #5745](https://github.com/python/mypy/pull/5745)
- Sorbet: [server status](https://sorbet.org/docs/server-status), [making Sorbet more incremental](https://blog.jez.io/making-sorbet-more-incremental/)
- Flow: [lazy modes](https://flow.org/en/docs/lang/lazy-modes), [saved state and rechecks](https://github.com/facebook/flow/blob/2f02130fe8fdc195b41fb6ee4c2c97aae9f35268/tests/saved_state_init_recheck/test.sh)
- Watchman: [subscribe](https://facebook.github.io/watchman/docs/cmd/subscribe.html), [state-enter](https://sources.debian.org/src/watchman/4.9.0-9/website/_docs/cmd.state-enter.markdown)
- Git: [git-fsmonitor--daemon](https://man7.org/linux/man-pages/man1/git-fsmonitor--daemon.1.html), [hook protocol version 2 and opaque tokens](https://googlers.googlesource.com/jrn/git/+/8da2c57629a16e148b0f94282ac787c1503e4779)
- Nx: [the Nx daemon](https://nx.dev/docs/concepts/nx-daemon)
- Spring: [README](https://github.com/andrew/spring), [reliability discussion](https://discuss.rubyonrails.org/t/spring-fails-to-notice-changes-and-reload-frequently-enough-that-it-is-a-constant-hindrance/74496)
- Incremental Datalog: [incremental Soufflé](https://comp.anu.edu.au/sapling/2019/abstracts/zhao-abstract.pdf), [IncA](https://voelter.de/data/pub/inca-oopsla2018.pdf), [incrementalizing static analyses in Datalog](https://openscience.ub.uni-mainz.de/handle/20.500.12030/5617), [a DBSP-based Datalog compared with Soufflé and DDlog](https://ceur-ws.org/Vol-3801/paper1.pdf)
