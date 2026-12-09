# JSON output

Add `--json` to a command for output meant for scripts and agents. The commands that manage the daemon print text either way, except `lemma daemon lsp` and `lemma daemon sentry events`. The shapes below are the output contract. New fields may be added; existing fields keep their meaning.

## Positions

JSON positions differ from text output:

- `line` and `column` count from **0**.
- `column` counts **UTF-8 bytes** from the start of the line, not characters.
- A `span` runs from `start` (inclusive) to `end` (exclusive).
- `path` is relative to the indexed directory, with `/` separators, unless it is outside that directory (then it is absolute).
- From a workspace's directory, a symbol's `path` and `qualified_id` carry its repository: `#orders:orders/billing.py`, `#orders:1b2bf84963323329`.

```json
{ "start": { "line": 0, "column": 4 }, "end": { "line": 0, "column": 9 } }
```

## Symbol

Used by `symbols`, `refs`, and ambiguous results.

```json
{
  "id": "6d0a51c3e98f2b47",
  "qualified_id": "#6d0a51c3e98f2b47",
  "name": "greet",
  "qualified_name": "greet",
  "kind": "function",
  "language": "python",
  "path": "lib.py",
  "span": { "start": { "line": 0, "column": 0 }, "end": { "line": 1, "column": 23 } },
  "name_span": { "start": { "line": 0, "column": 4 }, "end": { "line": 0, "column": 9 } }
}
```

`span` covers the whole definition, `name_span` only its name. `kind` is one of `function`, `method`, `class`, `interface`, `struct`, `enum`, `type_alias`, `constant`, `variable`, `field` (a class attribute, a class field or interface property, a struct field).

## `lemma --json index`

```json
{
  "database": "/Users/me/code/my-project/.lemma/index.ls",
  "snapshot_id": 1,
  "root": "/Users/me/code/my-project",
  "revision": "4f2c1e9a...",
  "is_dirty": false,
  "fingerprint": "a8bef98b...",
  "is_unchanged": false,
  "files_by_language": { "python": 2 },
  "symbol_count": 1,
  "files_with_syntax_errors": [],
  "unreadable_files": [],
  "exports": { "operations": 0, "endpoints": 0, "endpoints_at_handlers": 0, "handlers_found_by": {}, "symbols": 0, "links": 0 }
}
```

`revision` is `null` outside a Git repository. `is_dirty` is `true` when supported source files differ from `revision`, including untracked ones. `is_unchanged` is `true` when no file's contents changed since the previous index.

## `lemma --json symbols`

An array of [symbols](#symbol), possibly empty.

## `lemma --json outline`

```json
{ "path": "src/router.py", "symbols": [ { "id": "31919f572763121e", "qualified_name": "Router", "...": "..." } ] }
```

`symbols` holds [symbols](#symbol) in source order.

## `lemma --json refs`

```json
{
  "symbol": { "id": "6d0a51c3e98f2b47", "name": "greet", "...": "..." },
  "provenance": {
    "provider_id": "pyright",
    "provider_version": null,
    "config_fingerprint": "fb4121bd..."
  },
  "from_cache": false,
  "skipped_providers": [],
  "slow_providers": [],
  "outcome": {
    "state": "found",
    "references": [
      {
        "path": "app.py",
        "span": { "start": { "line": 1, "column": 6 }, "end": { "line": 1, "column": 11 } },
        "is_external": false,
        "enclosing_symbol": "main"
      }
    ]
  },
  "warnings": []
}
```

| Field | Meaning |
| --- | --- |
| `provenance` | Which server answered. `null` when none did. `provider_version` is `null` if the server did not report one. |
| `from_cache` | Whether this answer came from the cache. |
| `skipped_providers` | Servers that failed to start before one did, as `"<id>: <reason>"`. |
| `slow_providers` | Servers that did not answer in time, now or earlier, so that the next one was asked, as `"<id>: <what happened>"`. Empty unless `[servers] when_slow = "next"` is set (see [Language servers](providers.md#when-a-server-is-too-slow)), and for an answer read from the cache. |
| `outcome.state` | One of the states below. |
| `warnings` | Where the answer may be incomplete because the server does not read some indexed files: Go files behind custom build tags, or modules that tests and code name in `import()`, `vi.mock()` or `jest.mock()`. Empty when there are none. |

References are sorted by path and position. `enclosing_symbol` is the qualified name of the innermost indexed definition containing the reference, or `null`. `is_external` is `true` for references outside the indexed directory.

### Outcome states

| `state` | Extra fields | Exit code |
| --- | --- | --- |
| `found` | `references` | 0 |
| `empty` | | 0 |
| `unsupported` | | 3 |
| `stale` | | 3 |
| `provider_unavailable` | `candidates`: provider ids configured for the language | 3 |
| `provider_failed` | `message` | 3 |

Treat only `found` and `empty` as answers. `empty` means the server found nothing it could see, not that the symbol is unused.

Every command that asks a language server (`refs`, `definition`, `implementations`, and the `hover` part of `signature`) shares this shape: `provenance`, `from_cache`, `skipped_providers`, `slow_providers`, and an `outcome` whose `state` is one of those above. When the state is `found`, the answer is under a field named for it: `references`, `definitions`, `implementations`, or `text`.

### Ambiguous names

When the name matches several symbols, `refs`, `implementations`, `signature` and `graph` print this and exit with 2:

```json
{
  "state": "ambiguous",
  "query": "delete",
  "candidates": [ { "id": "f256e26e20067a8c", "qualified_name": "Router.delete", "...": "..." } ]
}
```

Pick one and run `lemma --json refs '#f256e26e'`.

## `lemma --json definition`

```json
{
  "path": "main.py",
  "position": { "line": 2, "column": 6 },
  "provenance": { "provider_id": "pyright", "...": "..." },
  "from_cache": false,
  "skipped_providers": [],
  "slow_providers": [],
  "outcome": {
    "state": "found",
    "definitions": [
      {
        "path": "shapes.py",
        "span": { "start": { "line": 17, "column": 4 }, "end": { "line": 17, "column": 14 } },
        "is_external": false,
        "symbol": { "id": "a4e1c07b5d3f9862", "qualified_name": "total_area", "...": "..." }
      }
    ]
  }
}
```

`position` is the zero-based position asked about (the command line counts from 1). Each definition's `symbol` is the indexed symbol whose name is at that location, or `null`, as for definitions in installed packages (`is_external: true`).

## `lemma --json implementations`

The same shape as `refs`, with `outcome.implementations` holding entries like `definitions` above.

## `lemma --json signature`

```json
{
  "symbol": { "id": "0c7d2e94f1a6b385", "qualified_name": "Square.area", "...": "..." },
  "declaration": "def area(self) -> float:",
  "hover": {
    "provenance": { "provider_id": "pyright", "...": "..." },
    "from_cache": false,
    "skipped_providers": [],
    "slow_providers": [],
    "outcome": { "state": "found", "text": "```python\n(method) def area(self: Self@Square) -> float\n```" }
  }
}
```

`declaration` is `null` when the file changed since it was indexed. `hover.outcome.text` is the server's display text, usually Markdown.

## `lemma --json providers`

```json
[
  {
    "id": "pyright",
    "languages": ["python"],
    "command": "pyright-langserver",
    "executable": "/usr/local/bin/pyright-langserver"
  }
]
```

`executable` is `null` when the command is not on `PATH`; the entry then has `install`, how to install it, when one is configured, or `off_path`, where it was found outside `PATH`. Entries are in the order they are tried.

## `lemma --json check`

```json
{
  "level": "check",
  "links": 13,
  "inferred_links": 42,
  "repositories": [
    { "name": "#billing", "root": "/work/billing", "base": "3f2a1c9e04b7d6a5c8e1f2093a4b5c6d7e8f9012", "head": null, "manifest_from_working_directory": false }
  ],
  "findings": [
    { "severity": "error", "link": "#web:services.web.pay -> #billing:services.api.charge", "check": "link", "message": "the provider operation #billing:services.api.charge no longer exists", "introduced": true }
  ],
  "not_checked": [
    { "repository": "#ledger", "links": 3 }
  ]
}
```

| Field | Meaning |
| --- | --- |
| `level` | `audit`, `check` or `strict`. |
| `links` | Declared links checked. |
| `inferred_links` | Calls from code that were found and checked; `null` when inference did not run. |
| `repositories` | Every repository read. `base` and `head` are commits, `null` for the working directory. |
| `findings[].severity` | `error`, `warning` or `info`. |
| `findings[].link` | The link, or the name of what was found. |
| `findings[].check` | Which check found it: `link`, `request`, `response`, `schema`, or a requirement's name. |
| `findings[].introduced` | Whether the change introduced it. |
| `findings[].affects` | For a problem: what reaches it, nearest first. Absent when empty. |
| `findings[].allowed` | The reason of the `allow` covering it. Absent when none does. |
| `findings[].derivation` | With `--explain`: why an inferred finding holds. |
| `behaviors` | Every behavior with its `outcome`, `severity`, `cases` and the `evidence` each case used; see [`lemma check`](commands.md#lemma-check-modlm). |
| `sentry` | Present when sentry answered: its `token`, whether the answer was `reused`, and `evaluation_ms`. |
| `not_checked` | Repositories that are not cloned, and how many links reach each. Absent when empty; when present, `lemma check` exits 5 unless a finding is an error. |

## `lemma --json verify`

```json
{
  "findings": [
    { "severity": "error", "location": "#billing:api", "name": "document_missing", "message": "exports `openapi.json`, which does not exist" }
  ],
  "candidates": [
    { "name": "calls_outside_services", "location": "#web:scripts", "files": 1, "operations": 2,
      "places": [{ "file": "scripts/seed.ts", "line": 1, "method": "GET", "path": "/v1/invoices/{}" }] }
  ],
  "link_list": { "declared": [], "inferred": [] }
}
```

| Field | Meaning |
| --- | --- |
| `findings[].severity` | `error`, `warning` or `info`. |
| `findings[].location` | What is described wrongly: a repository and service, or a link. |
| `findings[].name` | The kind of finding; [Verifying descriptions](verify.md) lists them. |
| `candidates[]` | Suspected gaps in the description ([Candidates](verify.md#candidates)): the kind, the directory left out as `#repo:directory`, how many `files` there write described paths, how many `operations` including it would add calls of, and each place with its `file`, `line`, `method` (`*` when the code shows none) and `path`. Always present; empty when there are none. A `client_without_callers` candidate is about a client instead: `location` names it, `files` counts the files holding its functions, `operations` the operations they request, and `places` is empty. |
| `looked_at` | What the run read ([What was looked at](verify.md#what-was-looked-at)). Absent when the description is too wrong for the code to be read. |
| `link_list` | Every link, declared and inferred; `null` when a description too broken to read stopped inference. |
| `declared_operations` | Every operation a description declares by name rather than reads from a document, such as a function another service invokes: its `address` as links name it (`#repo:services.service.operation`), its `code` (`file:Symbol`, the file relative to its repository) and `is_client`, whether its service calls it rather than provides it. Absent when there are none. |
| `relations` | With `--relation`: the rows of each relation. Absent otherwise. |
| `not_checked` | Repositories that are not cloned. Absent when empty. |

## Errors

Lemma prints errors such as a missing index or an unknown symbol as text on stderr, even with `--json`, and exits with `1`.
