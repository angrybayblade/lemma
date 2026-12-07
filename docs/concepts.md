# Concepts

Lemma separates two kinds of facts about code:

- **What is defined where.** Lemma works this out itself by parsing each file with [Tree-sitter](https://tree-sitter.github.io/). This is fast, needs no setup, and always gives the same result for the same files.
- **What refers to what.** This depends on imports, types, and project configuration, so Lemma asks a language server. These answers are only as complete as the server's view of the project.

## Snapshots

`lemma index` records a *snapshot*: the indexed files, a hash of each file's contents, and the definitions found in them. A snapshot also records the Git commit and whether supported source files differ from it, but it is identified by its file contents, not by Git. Two runs over identical files produce the same snapshot fingerprint.

The index keeps one snapshot per indexed directory, and indexing again updates it in place.

## Re-indexing is incremental

Agents re-index after every edit, so a re-index costs roughly what changed, not the size of the repository:

- Lemma parses files on every core.
- Lemma does not read a file again if its size, modification time, change time and inode are the same as last time. It always re-reads files written while the previous index was running, so an edit within the same timestamp tick cannot be missed.
- Lemma does not parse a touched file again if its contents are the same.
- Lemma rewrites only new, changed and deleted files in the index. Symbols in other files keep their ids.
- Lemma asks Git about every source file only on the first index or after the commit changes, and otherwise only about the files that changed.

The daemon watches each indexed directory, so it knows which paths changed without walking the tree, and keeps the indexed files in memory:

- Before indexing it confirms that every change made so far has been reported, by writing a marker file to a watched directory and waiting for its event. If that fails, or the operating system dropped events, it walks everything.
- It lists only directories with changes again, with the usual ignore rules. A changed `.gitignore` means a full walk.
- If nothing changed and the commit has not moved, it returns the stored snapshot without reading or writing anything.

In a workspace, `lemma graph` follows callers and callees into other repositories, which reads their file listings, API documents and code. While sentry is attached ([`lemma daemon`](commands.md#lemma-daemon)) the daemon watches the workspace's repositories too and keeps what it read, so the next graph reads only what changed since. A repository it does not watch, because the watches it may take are used up (`[sentry] watches`), it asks Git about instead.

On a 73,000-file repository a re-index with nothing changed takes about 32 ms, and one after a small edit about 85 ms. See [Performance](performance.md).

## Stale results

Positions in the index refer to the files as they were when indexed. Before asking a language server about a symbol, Lemma checks that the symbol's file still has the same contents. If it changed, the result is *stale* and Lemma asks no server, because the stored position could point at the wrong code. Queries re-index before they run, as the MCP server does, so this only happens with an index given by `--db`.

Only the symbol's own file is checked. A server started for the lookup reads other files as they are on disk. A warm server sees edits to them once they are indexed, which every query does first.

## "No references" is not "unused"

Lemma keeps four situations apart:

| Situation | What it tells you |
| --- | --- |
| References found | The server found these places. There may be more it cannot see, such as dynamic calls, reflection, or code outside the project. |
| No references found | The server looked and found nothing within its view. |
| Unsupported | The server cannot answer this kind of question. |
| No answer (stale, no server, server failed) | Nothing was learned about the code. |

Only the first three are real answers from a server, and Lemma caches only those. It never stores a failed lookup as "no references", so it cannot later be mistaken for one.

## Caching

Lemma stores each answer with:

- the snapshot it was computed against;
- the provider that produced it, and the version the server reported;
- a fingerprint of the provider's configuration;
- whether the declaration was included.

Lemma reuses a cached answer only when all of these match. Re-indexing after a content change, or changing a provider's configuration, makes the next lookup ask again: an edit in one file can change the references to a symbol defined in another, so Lemma drops every cached answer for the snapshot. Re-indexing with no content change keeps them. `--refresh` always asks again.

## Daemon, sentry and clients

Three things take part in every answer, and each has one job:

| Role | What it is | What it does |
| --- | --- | --- |
| **Client** | The `lemma` command, the MCP server (`lemma mcp`), or the editor's server (`lemma lsp`) | Asks, and shows the answer. It does no lookup or check of its own while a daemon serves it. |
| **Daemon** | One background process for each workspace | Runs the language servers, holds the index, and answers every lookup, graph, check and verify for that workspace and no other. |
| **Sentry** | The daemon's watcher for its workspace, attached while something asks for it | Does work ahead of a request: keeps what checks read, gets ready for the next graph after an edit, and starts stopped language servers again. It never changes what an answer says, only how soon it comes. |

```text
workspace A:  command, MCP server, editor's server  ──ask──▶  daemon A  ◀──prepares ahead──  sentry A
workspace B:  command, MCP server, editor's server  ──ask──▶  daemon B  ◀──prepares ahead──  sentry B
```

A **workspace** is what one daemon serves: the directory of a `mod.lm` that declares a `workspace`, with the repositories it names, or else one Git checkout. A command finds its workspace's daemon by walking up from where it runs, and starts one at the workspace's root if none is running. A Git worktree inside a checkout is a checkout of its own, so it has a daemon of its own.

What a user decides, and where:

| Question | Setting | Default |
| --- | --- | --- |
| May a command start a daemon? | `[daemon] autostart`: `"always"`, `"clients"` (only the MCP server and the editor's server), `"never"` | `"always"` |
| Does a command ask for sentry? | `[sentry] autostart`, with the same three values | `"always"` |
| Keep one command out of the daemon | `--no-daemon`, or `LEMMA_NO_DAEMON=1` | off |
| Keep sentry out of one command | `LEMMA_SENTRY=off` | off |

Inside a daemon, lookups that may ask a language server are answered one at a time; searching symbols, outlining a file, status and checks do not wait behind them. Without a daemon, a command does the same work in its own process and prints the same answer, more slowly. Without sentry, the daemon gives the same answer, and the first one after an edit pays for what changed. `lemma daemon status` shows the workspace a directory's daemon serves, its language servers, and who keeps sentry attached. The commands and settings are in [`lemma daemon`](commands.md#lemma-daemon).

Three commands have "lsp" in their name, and they are different things: `lemma lsp` is Lemma serving an editor, `lemma daemon lsp` lists and manages the language servers Lemma itself uses, and `lm lsp` serves `.lm` modules to an editor.

## The daemon and warm language servers

Starting a language server and letting it load a large project takes seconds; asking one that has loaded takes milliseconds. So every command runs in a background daemon, one for each workspace ([`lemma daemon`](commands.md#lemma-daemon)), which keeps servers running between lookups. After `lemma index` it starts the server for each indexed language in the background, opening a file from the densest part of the tree so the server loads the project most lookups will need. A lookup that arrives while a server is still starting waits for it.

Before reusing a server, the daemon tells it which files were created, changed or deleted since its last lookup, using the differences between snapshots. Edits become visible to a warm server when you run `lemma index`. Files a server has open for earlier lookups are kept open, and updated or closed when they change.

The daemon also keeps every symbol name in memory for substring search, rebuilt in the background after each index.

The daemon manages idle servers: it pauses a server nobody has used for 10 minutes, so the server uses no CPU and its memory can be compressed, and stops one idle for 2 hours. While sentry is attached, when files change in a project whose servers were stopped, it starts them again, so they are usually ready by the next lookup. A daemon that holds nothing warm and has had no command for those 2 hours exits; the workspace's next command starts one. All of this is configurable; see [`lemma daemon`](commands.md#lemma-daemon). `lemma daemon stop` stops the daemon, and `--no-daemon` runs a command in-process.

## Index file

`.lemma/index.ls` is Lemma's store: one append-only file holding the snapshot, files, symbols with their syntax digests, cached answers, each service's exports and links, and what `lemma check` keeps between runs. Writes only ever append, so a reader never waits and an interrupted write leaves the last complete one. It is safe to delete; `lemma index` recreates it. Indexing a workspace adds snapshots of the commits it pins to each repository's database, beside its working directory's, until retention drops them (see [`lemma index`](commands.md#lemma-index-path)); the workspace's own database records its members and their links. It contains absolute paths from your machine, so do not commit it.

## Limits

- Supported languages are TypeScript, TSX, Python, Go, and Rust.
- The semantic questions are references, definitions, implementations, and hover text. Which of them a server supports varies; Lemma reports an unsupported question as such.
- Lemma waits for a server to finish loading the project before asking. It waits exactly for servers that announce it (pyright, basedpyright, typescript-language-server); for others it uses signals such as diagnostics and quiet periods. A server that is still loading when it answers can give an incomplete result; `--refresh` asks again.
- A daemon answers one lookup at a time; lookups asked meanwhile queue, so a quick one waits behind a slow one in the same workspace. A check or a verify does not hold lookups up, and neither does another workspace, which has a daemon of its own.
- Language servers keep their memory while paused; the operating system reclaims it only under memory pressure. Set `memory_budget` or a shorter `stop_after` to bound it.
