# Pre-release checklist

Lemma 0.1 is in release candidates. This page lists what each candidate is and is not ready for: what was measured, what is known to be wrong or missing, and what must be true before 0.1.0. It doubles as the release notes. Each candidate updates it.

Install: see [Onboarding](onboarding.md#1-install). Report problems with the description, the command and its output.

## Status by release candidate

| Candidate | Focus | State |
| --- | --- | --- |
| 0.1.0-rc0 | Internal launch: code intelligence in four languages, contract checks across repositories, install script, agent skills | Released |
| 0.1.0-rc1 | Internal release: a general framework with no assumptions about any one API's layout; `lemma check` with inferred links, tracing and change-driven evaluation; `.lm` modules with behaviors and allowances, and the `lm` command; checks that a feature is wired up; one store file in place of SQLite; one daemon per workspace, with sentry; evidence kept by the files a checker's run read; source contracts, experimental (see [New in rc1](#new-in-rc1)) | Released |
| 0.1.0-rc2 | Fixes from the first outside trial of rc1; layouts met in public repositories read; requests under a base URL read; a removed response field read off the body an error; `lemma verify` says what a clean result covers and lists code a description leaves out (see [New in rc2](#new-in-rc2)) | Released |
| 0.1.0-rc3 | Fixes from the first team's use of rc2 ([Checklist for rc3](#checklist-for-rc3)); callers of generated clients read in TypeScript and Go, and a clean result that says how many operations it speaks for (see [New in rc3](#new-in-rc3)) | Released |
| 0.1.0-rc4 | Fixes from the first team's use of rc3 ([Checklist for rc4](#checklist-for-rc4)): an error where the code shows the break and a warning where it only may be there; a repository's past contract changes checked in one command (see [New in rc4](#new-in-rc4)) | Released |
| Later candidates | A request and a response followed through the function that passes them on, to its callers; a response body read through a callback's parameter; a family of operations declared from one document; Vue and Svelte files read; links other than HTTP; behavior simulation scaffolded for TypeScript and Go; a recorder for macOS, so evidence is kept by the files a run read there too; items below as they are resolved | Planned |

## Feature surfaces

What Lemma does falls into four surfaces. Each is at a different level in this candidate.

| Surface | Commands | Level in rc4 | What that means |
| --- | --- | --- | --- |
| Code discovery | `lemma symbols`, `outline`, `refs`, `definition`, `implementations`, `signature`, the MCP tools | Ready | Daily use. The first lookup in a repository waits for its language server to load the project |
| Code impact | `lemma check --change`, `lemma graph` | Ready for HTTP contracts | Every finding on the replayed changes below, and every known caller of the synthetic breaks. Links other than HTTP with OpenAPI are declared by hand |
| Behavior simulation | behaviors and checkers in `.lm`, `lm new behavior` | [Beta](#behaviors-beta) | Runs real code in any language a command can run. The scaffold writes a complete checker only for Python |
| Source contracts | a checker with `engine: "proof"` | Experimental | Checks a small, explicit subset of TypeScript, Python and Go against a contract, with an SMT solver you install. Code it cannot read gives `unknown`, never a pass ([source contracts](source-contracts.md)) |
| Verification loop | `lemma check` on work in progress, sentry, the MCP `check` tool, the `lemma-verify` skill's stop hook | Experimental | Sentry's answers equalled a fresh check in every replayed case. How much the loop helps an agent is not yet measured on public tasks |

## Ready

| Area | Ready for | Evidence |
| --- | --- | --- |
| Code intelligence: TypeScript, TSX, Python, Go, Rust | Daily use by people and agents | Symbols, outlines, references, definitions, implementations and signatures, each through the language's own server. Across 241 random symbols in five repositories, 96% of reported lines were real references ([comparison](comparison.md)); 1-3 ms once cached ([performance](performance.md)). |
| MCP server | Agents in Claude Code and other MCP clients | Agent benchmark rounds r0-r6 ([results](agent-benchmark.md)) |
| `lemma.http` requirements for HTTP contracts | Internal use, errors gating CI after a reporting period | In rc0, 318 historical changes replayed on a production system of ten repositories with no false error; every error matched a real break. |
| `lemma check` across a system's repositories | Internal use, errors gating CI after a reporting period | On a production system of six repositories, for rc1, rc2, rc3 and again for rc4: 54 past contract changes replayed with every finding, severity and trace as reviewed; synthetic breaks found every known caller (47 of 47 for new required fields, 29 of 29 for removed operations) and no other; change-driven evaluation gave the same findings as reading all code on 54 changes and 30 breaks, in about 60% of the time; sentry gave the same findings as a fresh check in 214 cases, each asked once the files had settled and once while they were still changing. On a generated system of 100,000 files, a warm change-driven check took 2.7 s and 365 MB. The times are rc2's; rc3 and rc4 were checked for the same findings, not timed again. Removed operations had 33 known callers until rc3: four of them were URLs at another host, which rc4 does not read as calls ([New in rc4](#new-in-rc4)). |
| `.lm` modules and `lm` | Describing systems, requirements and allowances; behaviors are in [beta](#behaviors-beta) | The tutorials run as written in CI; a production system of six repositories is described and checked in `.lm`. Editor support through `lm lsp`. |
| Requirements and rules in `.lm` | Teams adding, removing and tuning checks | [Requirements and rules](grammar.md) |

## Known limitations

Each item says what goes wrong, how much it matters, and what to do until it is fixed.

### Contract checks

| Limitation | Effect | Severity for rc0 | Until fixed |
| --- | --- | --- | --- |
| "Names a field" is evidence, not proof: a common name (`id`, `slug`) used for a consumer's own objects counts as using the field | False **warnings** when a service drops a common field; in rc0's replays, 8 in 156 changes to one service, all in commits that also updated the caller. No false errors seen there; in rc3 a team's replay of another system's history found one, a newly required field set by the caller of the function holding the request, which is a warning since rc4 ([New in rc4](#new-in-rc4)) | Low: warnings do not fail CI | Keep warnings advisory; review them in the pull request |
| A request passed to the function that sends it is not followed to where it is built (`axios.post(url, data)`, `{ body: data }`, a spread, a generated client's own functions) | A newly required field or parameter missing there is a **warning** (`consumer_may_miss_new_required_field`, `consumer_may_miss_new_required_parameter`) whenever some other file of the consumer's repository writes the name, whether or not that file is a caller: a common name (`name`, `id`), or one written only in a test or a comment, is enough. The documents the description names and a generated client's code do not count. It is an error where no other file writes it | Medium where CI fails on errors only | Have the gate send warnings back too. To fail CI on them, raise the requirements in the workspace's `check main` (`run lemma.http.consumer_may_miss_new_required_field { severity: error }`); they then also fail where a caller does set the name |
| A response the calling function returns or hands on is not followed to where it is read | A removed field read in a caller of that function is a **warning** where the caller names it, and nothing otherwise | Medium: most wrapper functions return the result | As for callbacks, below |
| Two or more steps off a call's result, a name is read as a field only under the name of the step before it, and at the top of the response only past `data`, `body` or a `.json()` call | A removed field read through an envelope of the code's own (`called.val.id`), or through a call on a value inside the body (`body.items.find(f).id`), is a **warning** | Low | As for callbacks, below |
| One step off a call's result, a name a response object or an envelope has too (`status`, `statusText`, `ok`, `data`, `error`, `response`, `body`, `url`, `type` and the like) is not taken for a field of the body, and neither is a name from deeper in the response | A removed top-level field of such a name read as `result.status` stays a **warning**, also where the call returns the body itself | Low | As for callbacks, below |
| A response body received as a callback's parameter (`.then((body) => ...)`, an option such as `map:` or `onSuccess:`) is not followed as the body | A removed field read there is a **warning** (`consumer_uses_removed_response_field`), where the same read off an awaited result is an error | Medium where CI fails on errors only | Have the gate send warnings back too, as the stop gate does by default, or read the result with `await`. To fail CI on it, raise the requirement in the workspace's `check main`: `run lemma.http.consumer_uses_removed_response_field { severity: error }`. It then fails wherever the code names the removed field, a common name such as `id` used for something else included; allow those ([Requirements and rules](grammar.md#recipes)) |
| Field changes compare names, not types or allowed values | A field whose type or allowed values change is not reported | Medium | Review enum and type changes by hand |
| A path under a base URL is read only where every path of the service's document starts with that base | Where a document mixes prefixes (`/api/v1` beside `/api/v2`, or beside `/health`) and a consumer keeps one of them in a base URL, its requests under it are not read as calls, and are not listed as unread either | Medium for such documents | Compare `lemma verify --relation calls` with the consumer's requests; where they are missing, write the full path at the call |
| A whole URL written at a host no document names is not read as a call | A script that writes the service's host and path in one string (`fetch('https://api.example.com/v1/users')`) is missed where the document has no absolute `servers` URL, or names another host (production where the code says staging or `localhost`) | Low: most consumers keep the host in a base URL or a variable, which is read | Name each host in the document's `servers`, or keep the host in a base URL constant or an environment variable |
| URLs built at run time from values the code does not show are not matched | Those calls are missed, so their breaks are too | Medium for code that builds URLs dynamically | Check coverage with `lemma verify --relation calls` ([Onboarding](onboarding.md#4-describe-the-system)) |
| Strictness is read from TypeScript zod `.strict()` and specs' `additionalProperties: false` only | In Go and Rust services, sending a removed field is a warning even where the service rejects it | Low | Declare `rejects_unknown_fields: true` on the service |
| Only HTTP with OpenAPI specs | gRPC, GraphQL, queues, events and other RPC (such as serverless function invocations) are not checked | High outside HTTP | Declare those links in a `.lm` description |
| Only contract breaks, not behaviour | A change that keeps the contract but changes what it does (rate limits, defaults, ordering) is not caught | High for incidents caused by behaviour changes | Test what matters with a [behavior](tutorials/4-behaviors.md) (beta) |
| Rust consumers (code calling HTTP from Rust) are tested only by unit tests | Real-world gaps in reqwest call detection may exist | Low | Report missed calls |
| A call through a client is followed where it names the client's resource in a chain (`client.invoices.list()`) or starts at a name imported from the client (`listInvoices()`, `InvoicesService.list()`); in Go, where the file imports the client's package and calls a method of its name | A client reached through a value made in another file (`api.listInvoices()` where `api` is created elsewhere) is not followed. In Go a caller that does not import the client's package is missed, and a method of the same name on another type is taken for the client's. Callers of a generated Python client are not followed | Medium for such callers | `lemma verify` lists a client none of whose calls was read as a candidate (`client_without_callers`) and says how many operations have a call read |
| Consumers are matched to the operation they were written for (the base snapshot) | A call that only exists after the change is checked by `consumer_calls_unserved_operation`, not the field rules | Low | None needed |
| A description is written by hand | Setup takes an afternoon for a few repositories | Medium | [Onboarding](onboarding.md#4-describe-the-system); the `lemma-onboarding` skill helps an agent write it |
| `lemma verify` looks for two kinds of thing a description leaves out: code that writes described paths, and a client no read call reaches, each reported as a candidate | An OpenAPI document no service exports, route code no service includes, or a repository the workspace does not compose stays unnoticed | Medium | The `lemma-audit` skill looks by hand |
| Vue and Svelte files are not read | No request, route or name in them is seen; a frontend that keeps its calls there has few operations with a call read | High for such frontends | `lemma verify` counts the files and says how many operations have a call read |

### Checking links (`lemma check`)

Links Lemma cannot infer (queues, function runtimes) can be declared, and Lemma traces a break through the services that pass it along. `lemma check` is new in this release candidate.

| Limitation | Effect | Until fixed |
| --- | --- | --- |
| One commit per repository | Services in one repository cannot be checked at different commits, as when one deploys before another | Check each deploy order with its own workspace module |
| Types are followed within the files read (Go and Rust: the anchored file's directory; TypeScript: relative imports; Python without Pydantic: the anchored file's directory) | Fields under types from elsewhere are not compared; each such type is reported as informational | Anchor schemas where their types are defined |
| Tracing reads the call graph by name | `affects` can list functions that only share a name with a caller, and misses routes whose paths are built at run time | Treat `affects` as where to look |
| Language servers are not used yet | Schemas and the call graph come from Tree-sitter and each language's own resolver | None needed for now |
| Routes are read from Express, Fastify, Hono and Koa routers, FastAPI and Flask decorators, route objects, Go and Rust routers; NestJS and other class-decorator frameworks are not | Such a service's routes are not compared with its spec (`operation_without_route`, `route_without_operation` stay quiet) | Declare its operations from the spec only; report the framework |
| A route Lemma cannot read is given the benefit of the doubt | An operation counts as still served while any route code writes its path, so a removal next to a leftover path string is missed | Review route removals in the pull request |
| A `{ method, path }` object in a service's route code counts as a route, as `createRoute({ method, path, request })` defines one | A table of another service's endpoints kept in route code reads as routes the spec leaves out (informational, or a warning when added) | Keep such tables outside the service's `routes` directories |
| Memory on large systems | One internal report saw a check of six repositories peak near 6.7 GB; measured runs of the same system stay under 1 GB, and a 100,000-file system under 1.5 GB reading all code | Report the command and system size if a check uses more |

### Behaviors (beta)

Behaviors run your code through checkers. They work end to end, and the tutorial runs as written in CI, but their `.lm` syntax, the checker protocol and how evidence is kept may change between releases.

| Limitation | Effect | Until fixed |
| --- | --- | --- |
| `lm new behavior` writes a complete checker script only for Python | For TypeScript it leaves replacing the outbound call to you; for Go it writes a placeholder; for other languages it writes none | Write the checker by hand: any command that reads `LEMMA_INPUT` and writes `LEMMA_OUTPUT` works |
| Evidence is kept by the files a run read only where Lemma can watch the run: Linux with `strace` installed, for a checker run in a working directory | On macOS, at a commit, and without `strace`, any change to a repository a checker reads runs it again | Install `strace` on Linux; keep checkers fast elsewhere |
| A run that lists a directory rests on that listing | A new file in a directory the run listed runs it again, even when nothing uses the file | None |
| A checker's cases run one after another unless it says `concurrent: true` | A check with many cases takes as long as all of them together | Mark a checker whose runs write only where `LEMMA_OUTPUT` says `concurrent: true` ([language](language.md)) |
| Behaviors read stated graphs only | Facts Lemma reads from code (`calls` and the rest of `lemma.http`) are not available to them | Declare the links a behavior needs |
| Evidence stays on the machine that ran the checker | CI and each developer run checkers themselves | Copy the cache's `evidence/` directory |

### Code intelligence

| Limitation | Effect | Until fixed |
| --- | --- | --- |
| Answers come from language servers, which must be installed and can be slow on first use | First lookups in a large repository take seconds; servers without dependencies installed miss references through imports | Install dependencies; the daemon keeps servers warm |
| Some large TypeScript files do not parse whole (four in zod's sources) | `lemma index` names each such file; symbols after the point of failure may be missing from `symbols` and `outline` | Look the symbol up by a file that uses it, or use text search |
| `lemma index` reads no JavaScript files (`.js`, `.jsx`, `.mjs`, `.cjs`) | What they define cannot be looked up by `lemma symbols`, `refs` or `graph`; `lemma check` still reads them for calls to operations | Ask about the TypeScript that uses them, or use text search |
| pyright and ty do not answer implementation lookups | `lemma implementations` says the server does not support it for Python | Use `lemma refs` |
| gopls finds references only within one module without `go.work` | Cross-module references are missed | Add a `go.work` |
| "No references found" means the server saw none, not that a symbol is unused | Deleting on that basis can break dynamic uses | Cross-check with text search before deleting |

### Release and install

| Limitation | Effect | Until fixed |
| --- | --- | --- |
| Binaries are unstripped | Larger downloads | Fine for now |
| No Windows build | Does not run natively on Windows | Use WSL |
| Soufflé is optional and not bundled | `lemma check` is about six times slower without it, same results | `brew install souffle` |

## New since rc4, not yet released

From the first team's use of rc4.

- **A change that newly requires many names is checked in seconds again.** To tell whether a caller may be setting a newly required name, Lemma searches the consumer's repository for the word. It searched every consumer for every name, once while reading the change and again each time it traced what a problem affects, where the answer is not used. On a consumer with very many files, a change that newly required dozens of names took many minutes, nearly all of it this search. A repository is now searched only when a request Lemma read in it is passed a value built elsewhere, and only while reading the change. The findings are the same.
- **A newly required name that only a document or a generated client writes is an error again.** rc4 made a missing newly required field or parameter a warning where the request is passed in and some other file of the consumer's repository writes the name. Any file counted, the OpenAPI documents kept in that repository among them, so a change that added one field to two services' documents turned its own errors into warnings. The search now leaves out every document the description names, a client's copy included, and the code of a generated client, which names each field of its document and sets none. Other files still count, whatever they are: a test, a comment, a page of documentation.
- **A path in a cache key is not a call.** `queryClient.invalidateQueries({ queryKey: ["get", "/v1/invoices"] })` names a cached response to drop, and sends nothing. Lemma read the path as a call of every operation at it, whatever its method, so removing `POST /v1/invoices` reported the code that only refreshes the list. A path given to such a method (`invalidateQueries`, `setQueryData`, `getQueryData` and the like), or under a `queryKey` beside the `queryFn` that makes the request, is now skipped. The request in that `queryFn` is read as before, and so is a `queryKey` with no `queryFn` beside it, which a client's default query function may request.
- **A removed response field is read by a name only under the field it sits in.** Two or more steps off a call's result, Lemma took a name for any removed field of that name, wherever it sat: `created.settings.id` read a removed top-level `id`, and `called.val.data`, with `val` a wrapper's own envelope, a removed `data`. Those were errors, and false ones. A name is now the field of that name under the step before it: `invoice.customer.email` reads `customer.email` and no other `email`. It is a field at the top of the response only where the step before it gives the body: a call that parses it (`(await res.json()).id`) or the part of a response that holds it (`res.data.id`, `res.body.id`). Elsewhere the removal is still reported where the code names the field, as a warning.
- **A result assigned to a variable declared earlier is followed in TypeScript.** `let log: Log; try { log = await fetchLog(id) } catch ...; log.totalDuration` reads `totalDuration` off the result, as `const log = await fetchLog(id)` does, so a removed field read this way is an error and not a warning. A variable later given something that is no call's result holds the result no longer, in TypeScript and Python.
- **`--last` reports nothing from behaviors, as documented.** A past change is checked with no checker run, and rc4 still evaluated the workspace's behaviors for it. One in which no assertion then ran was listed under every change as a warning the change introduced, and counted in the summary, so a history with no contract finding read as `introduced warnings only`. No behavior is evaluated for a past change now, which also takes that step's time off each one.

## New in rc4

Most of it came from the first team's use of rc3, and is about which findings are errors: an error where the code shows the break, a warning where the break may be there and the code read does not show it.

- **`lemma check --change <repository> --last N` checks history.** The repository's last N contract changes are checked one by one, each against the other repositories at their last commit before it, which [onboarding](onboarding.md#6-calibrate-on-history) had you do by hand. Each error and warning a change introduced is followed forward: the first later commit that changed the lines naming the field or parameter in the file it rests on, and how many days later. It fails on no finding and runs no checkers, so it reports nothing from behaviors.
- **A newly required field or parameter a caller may be setting is a warning, not an error.** `consumer_misses_new_required_field` and `consumer_misses_new_required_parameter` rested on the calling function never naming the new name. That says nothing where the function is passed its request: `axios.post(url, data)` with `data` a parameter, `{ body: data }`, a spread, a query put into the path, or a path no call of a known method is given. A caller may set the name there, and rc3 reported an error all the same; a team's replay of its history found one. Lemma now searches the consumer's repository for the name, as a whole word in any file outside the documents and code of the service requiring it. Where the request is passed in and some other file writes the name, the finding is a warning, `consumer_may_miss_new_required_field` or `consumer_may_miss_new_required_parameter`. Where no file writes it, no caller can be setting it, and the error stands however the request is passed. A newly required header is a warning of its own, `consumer_may_miss_new_required_header`: a client sets headers where it is made, which no call shows. Counted on nine public systems: with every field and parameter that is required today made newly required, so that each error is a false one, rc3 reported 509 errors and this build 2, both at mock handlers read as calls; with a required name no code writes added to every operation, all 4,226 calls stay errors ([Known limitations](#contract-checks)).
- **A removed response field read one step off a result is an error at the top of the response.** `invoice.amount` after `const invoice = await client.invoices.retrieve(id)`, and `const { items } = await listInvoices()`, read a field of the body where the call returns the body itself, as a generated client's method or a wrapper does. It was a warning, since one step off `fetch` or axios is the response object. Names a response object or an envelope has too (`status`, `data`, `error`, `ok`) stay warnings one step off a result, and so does a name from deeper in the response ([Known limitations](#contract-checks)).
- **A URL at another host is not a call.** Lemma dropped the host of a URL written in code and matched its path, so `https://slack.com/api` in a consumer was a call of a service's own `GET /api`, and a mock's `https://idp.example.com/oauth2/authorize` a call of its `/oauth2/authorize`. A URL that writes its host out now counts only when a service's document names that host, in an absolute `servers` URL or Swagger's `host`. A host the code computes still counts, and a base URL (`const API = 'https://staging.example.com/api'`) names its base at any host, as before. The hosts are in the new relation `served_at`. Counted on nine public systems: of 3,125 calls, 10 rested on a URL with its host written out, all of them strings in mock data and none a request; all 10 are gone, and no other call changed. On eight public frontends that keep their host in a base URL, four of them at a host their document no longer names, the calls read are the same ([Known limitations](#contract-checks)).
- **Code that cannot be read no longer looks like removed operations.** A service whose document comes from its code alone (`http.openapi(command: ...)`, or an adapter with no committed document) was taken to serve nothing when its generator failed, as on a syntax error in the middle of an edit, and every caller was reported as calling an operation that no longer exists. It is now reported once, as an error saying the service was not checked and why, and its callers are left alone. A service with a committed document is checked against that document, with a warning, as before ([Code locations](adapters.md#code-locations)).
- **A command given to one of a service's documents is compared with that document.** A service with three committed documents and a generator for one of them was told on every check that its code matched only some of its committed operations, since the generator's document was compared with all three; an operation the code added went unseen for the same reason. The code's operations are now laid over the documents that name the command, and the others stay as committed ([Adapters](adapters.md)).
- **A severity given after `run lemma.http.*` applies.** A `check main` that ran the whole module and then one requirement with a severity, the order [Requirements and rules](grammar.md#recipes) shows, ran that requirement with its own severity. The last run that gives a severity now decides, wherever it stands. In rc3, write the requirement's run before the module's.
- **A key set by a call counts as named.** `params.set("team", team)`, `query.Set("team", team)` and `form.append("file", file)` name `team` and `file` as an object's key does, so a request that sets its query or form this way is not told it lacks them.
- **A Swagger 2.0 request body is not a parameter.** The `in: body` parameter of a Swagger 2.0 operation was read as a parameter named as the document names it, usually `body`, as well as for its fields. Marking the body `required: true`, or adding a required one, then reported every caller that does not write the word `body` as lacking a required parameter, an error, although it sends a body. The body parameter now gives the request fields only.
- **A Swagger 2.0 document is no longer said to be unread.** Every check of a service with a Swagger 2.0 document warned that Lemma does not read it and that calls to its operations are not checked. That has been wrong since rc3, which reads its operations, parameters and fields, and reported findings on them beside the warning. The warning is gone.
- **Every finding names its file the same way.** A client finding's file was a bare path (`src/generated/sdk.gen.ts`) beside the client's name, where a consumer finding's is `#repository:service:path`. Both are now the second form, in the message and in `values.f` of `--json`, so a script reading findings splits one form.
- **The behaviors step is logged.** With `-l info`, a line says how many behaviors were evaluated and how long it took. The step runs after tracing and logged nothing, so a slow one showed only as time before `check done`.
- **The generator recipe says more.** How to leave a committed document as it was when the generator writes to a fixed path, why `setup` should be the CI job's install command whole, and why a build that writes into `inputs` runs the generator once more ([A service's own generator](adapters.md#a-services-own-generator)).

## New in rc3

Most of it is about what a result with no findings can be taken to mean: more callers are read, and the output says how far it reaches.

- **A field removed with the fields under it is reported once.** Renaming `customer` removed `customer`, `customer.email` and every other field under it, and a call was told about each one whose last name its code used, common names such as `id` among them. A call is now told once, about `customer`: an error where its code reads `customer` or a field that went with it off the call's body, a warning where it names `customer`. A call whose code names only a field under the removed one is no longer warned. Over 155 such renames in nine public systems, findings fell from 17,453 to 596 and the call sites told from 752 to 402, with no error lost or made a warning; of the sites no longer told, the 19 read by hand had matched on `id`, `name`, `path` or the like, and none touched the renamed field.
- **A client operation linked to nothing is reported.** A `client operation` exists to be one end of a link. Declared with no link, it checked nothing and nothing said so; `lemma verify` now warns (`client_operation_without_link`).
- **A service's own generator, shown.** A service that commits generated documents can name its generator as a document's command, with the placeholder values its CI job runs it with, so a schema edit is checked before the document is regenerated. That was possible and not shown ([A service's own generator](adapters.md#a-services-own-generator)).
- **`lemma graph --max-names`.** A body naming more than 200 symbols lost the calls after the first 200, with a note. The note now gives the number that asks about them all, and `--max-names` (`max_names` over MCP) takes it.
- **Callers of a committed generated client are read.** A function imported from a client and called itself (`createCharge()`), or a method called on an imported class (`ChargesService.create()`), reaches the client's method where the import names the client's package or one of its files in the same repository. The client's own code says what each method requests, so no generator needs naming; where the code does not say, the functions the client's `call_names` name are reached the same way. On a public project with a committed client, 17 of 17 callers are tied to their operation; on another, 113 where none was. A module named from a `tsconfig`'s `baseUrl` resolves, which on a third ties 30.
- **Callers of a generated Go client are read.** A Go request given a path bound to a variable earlier (`path := fmt.Sprintf(...)`) is read with its method. A client's method that only calls the function issuing its request stands for that request. A call is tied to the client by the package its file imports and the method's name ([Known limitations](#contract-checks)). On a public project, 156 calls of its generated Go client are tied to it where none was, each checked against the source.
- **A call given a `url` object takes the verb of the call.** `client.post({ url: '/v1/x' })` was read with no method, so the function holding it stood for every operation of the path.
- **A clean result says how many operations it speaks for.** `lemma verify` prints, before its closing counts, how many operations have a call read, how many requests were not read and how many candidates there are (`called_operations` under `looked_at` in JSON). On nine public systems with no findings it reads from 2 of 157 to 157 of 157.
- **A client no read call reaches is reported.** `lemma verify` lists it as a candidate (`client_without_callers`): its callers are outside every service, in a file type with no reader, or written in a way calls are not followed through.
- **Swagger 2.0 fields are read.** Request and response fields of a Swagger 2.0 document were not read, so a change to one gave no finding.
- **A document split across files says so.** Where a document keeps whole paths in other files, their operations are not read: `lemma verify` reports it as an error, and as a warning where only parts below a path are elsewhere. Export the document bundled into one file.
- **Files in languages Lemma does not read are counted.** `lemma verify` says how many included files are in a language it has no reader for, per repository and language.
- **Imports resolve as the compiler resolves them.** An aliased import of a compiled name (`@/commands/auth.js`) names its TypeScript source.
- **Plain JavaScript functions are read for tracing.**

## New in rc2

Most of it came from the first trial of rc1 outside the project; the rest from layouts met in public repositories.

- **The stop gate checks where it used to pass.** It read repositories from the directories beside `mod.lm` that hold a `.git` directory, so a Git worktree, or a repository beside the workspace, was never checked and the agent finished with errors in place. It reads them from the workspace's module now, finds the workspace from inside a repository too (or from `LEMMA_WORKSPACE`), checks commits a task made as well as uncommitted edits, and when `lemma check` fails or does not finish it sends the agent back with the reason.
- **The stop gate sends an agent back for warnings too.** A response field a change removed that the caller still reads is a warning, and in the trial it was a real failure at run time. `LEMMA_GATE_LEVEL=error` restores errors only ([`lemma-verify`](../skills/lemma-verify/SKILL.md)).
- **A removed response field the code reads off the body is an error.** `body.status` after `const body = await res.json()`, `res.data.items`, or `resp.json()["items"]` fails at run time once the field is gone, so `consumer_reads_removed_response_field` reports it as an error. A name the code only mentions near the call, or reads off the response object itself (`res.status`, `res.headers`), stays the warning `consumer_uses_removed_response_field` ([check](check.md#lemmahttp-requirements)).
- **Routes are placed as public services write them.** A route written under the path an OpenAPI document's `servers` URL (or Swagger's `basePath`) puts its operations, as `/api/articles` for a document served at `https://example.test/api`, serves the documented `/articles`. Gin and echo routes registered by a function in another package are placed under the group passed to it. A YAML document is read where a route's operation is placed. Renaming a path parameter, or sending a required query parameter in the path string, is no longer reported, and a route removed beside another method's route on the same path is.
- **A graph says when it is not whole.** `lemma graph` asked the language server about the first 60 names in a body; a longer body lost the calls after them with no sign. The limit is 200 now, which no sampled symbol reached, and past it a note gives how many names were left unasked.
- **A type Lemma cannot follow is no longer compared.** A request type from another package, or written `z.infer<typeof X>`, was read as "anything" and failed the check with errors that were not known to be true. It is reported by name and its place left out, as these notes had said.
- **The stop gate checks committed work, from wherever the agent runs.** A repository with commits not on its default branch is checked as well as one with uncommitted edits, so an orchestrator that commits each task is held to the check. An agent started inside a repository is checked from the workspace above it, or the one `LEMMA_WORKSPACE` names.
- **Nothing passes quietly.** A plain `lemma check` names the repositories with uncommitted edits it could not judge and the `--change` that would. A behavior says why its evidence was not kept (`not_kept` in JSON), as when a repository it reads is not a Git repository where no run can be watched. A failed command's message says how it ended and keeps its first and last lines. `lm check` reports rules that cannot run, which used to surface only when links were inferred.
- **A path under a base is read.** Where every path of a document starts with the same prefix (`/api`, `/api/v1`) and a consumer keeps that prefix in a base URL, its requests write only the rest (`http.get('/articles')`), and none of them was read. They are now calls of the document's operations, where the code plainly makes a request and the repository names the base. Paths written without their leading slash, joined with `+`, or given to `del` are read too. A `fetch` written with no `method` is read as a `GET`, where it used to count for every operation on its path.
- **A clean result says what it covers.** `lemma verify` ends with what it looked at: repositories, operations, the calls of them read from code, and every request it saw and could not read, with why. `lemma check` notes the unread requests a change adds (`change_adds_unread_request`, informational).
- **Code a description leaves out is reported.** `lemma verify` lists each directory no service includes whose code writes the paths of described operations, as a candidate (`calls_outside_services`): it never fails the command, and an `include` or an `exclude` settles it. It also says how many places in tests write such paths, since tests are never read as calls.
- **A `tests` directory at a repository's root is test code.** Files under it were read as a service's code and its calls; a `tests` directory below the root already was not.
- **`lemma verify` runs no behavior's checker.** It reported none of them, and running them only cost time.
- **Contracts from code are shown at the entry.** A service needs no OpenAPI document: its functions and types, or its routes, are the contract ([Onboarding](onboarding.md#4-describe-the-system)). The entry pages had shown only documents.

## New in rc1

- **`lemma check`**: `.lm` modules describe a system; links between services are declared or inferred from specs and calling code, their schemas compared, and what a break affects traced up through the services that pass it on. Lemma reads only the code a change's findings can rest on. With `--change <repository>` and no `--base`, it checks the work in progress since the branch left the default branch.
- **Is it wired up?** Warnings for an operation a change adds that no route serves or no code calls, and a route a change adds that its spec leaves out; an error for a call of an operation whose route the change removed.
- **Adapters** read a service's operations from its code (built in: Hono with zod-openapi, FastAPI, Express, Flask and Go routers; any other through a script), remember a failure per clone and environment, and fail a `--level strict` check when they cannot run.
- **`.lm` modules and `lm`**: typed modules for services, links, rules, requirements, behaviors (requirements checked by running checkers) and allowances; `lm check`, `lm fmt`, `lm new behavior` to scaffold a behavior and its checker, and `lm lsp` with VS Code and Zed extensions.
- **Code intelligence**: `lemma graph` shows what uses a symbol and what it uses, across a workspace; warnings where a language server leaves files out of references; workspaces index each repository and answer by name or export address from the workspace's root.
- **MCP**: `check` and `graph` tools, and guidance for agents to check their edits as they build.
- **Python references across a `src` layout.** In a project that keeps its package under `src/`, references from outside that directory, its tests among them, were missing without a warning. They are found now.
- **One store file.** `.lemma/index.ls` replaces the SQLite index and `lemma check`'s separate cache: files, symbols, cached answers and what checks keep between runs, in one append-only file. rc0's index (`.lemma/index.db`) is not read: after upgrading, a command says to run `lemma index`, which builds the new file; the old `index.db` files can be deleted. Stop rc0's daemon first with `lemma daemon stop`: the two builds' daemons do not see each other.
- **Symbol ids** are 128-bit hashes of a symbol's identity, shown as 16 hexadecimal digits (`#8bce55e22bc817fe`), and stay the same while a symbol keeps its path, name, kind and position among same-named symbols.
- **One parse per file in a check.** Each file is parsed once per check, for its code facts and for tracing together, rather than three times.
- **Generated documents.** `http.openapi("openapi.json", command: ...)` names the command that generates a document, so a handler edit is checked against consumers before the document is regenerated; a command's `inputs` decide when it runs again (see [Read operations from code](adapters.md)). `http.adapter_command(...)` is removed: write `command(...)`.
- **Adapters outside TypeScript run on every change.** A change to a Python or Go handler under an adapter, or to code a command reads, used to reuse the base commit's document. Documents kept that way are dropped the first time rc1 runs.
- **A repository's own adapter script.** `http.adapter("tools/lemma-adapter.ts", ...)` names a script in the repository, run with the interpreter its extension calls for. A `.ts` script is patched on a TypeScript edit as a built-in adapter is, where the same script under `command(...)` runs every time.
- **Evidence by what a run read.** On Linux with `strace`, Lemma watches a checker's run and keeps its evidence until a file that run read, listed or looked for changes, so an edit elsewhere in the repository runs nothing again. Over 72 one-file changes in six public repositories, no reused evidence was contradicted by a fresh run, and the share of cases run again fell from all of them to between 11% and 100%, depending on how much each test imports ([spec 13](../.specs/13-lm-grammar.md), section 10).
- **Source contracts (experimental).** A checker with `engine: "proof"` reads a TypeScript, Python or Go function and checks it against a contract with an SMT solver ([source contracts](source-contracts.md)). It needs Z3 installed and reads a subset of each language: what it cannot read, and a call the contract gives no model for, make the case `unknown`.
- **One daemon per workspace, with sentry.** Commands run in a background daemon that `lemma` starts on first use. Its sentry watches the workspace's repositories and keeps a check's inputs prepared, so a check after an edit reads only what changed. Sentry is experimental ([`lemma daemon`](commands.md#lemma-daemon)).
- **Checkers and warm runtimes.** `concurrent: true` on a checker lets its cases run at once. While the daemon runs, a repository's Python resolvers and type reads run in a process that has already imported its dependencies ([`lemma daemon`](commands.md#lemma-daemon)).

## Checklist for rc4

What rc4 changes comes from the first team's use of rc3, which included replaying a second system's history. Each item was reported from a real system, and is done when the report is reproduced and then shown fixed, on that system where it could be.

- [x] A newly required field set by the caller of the function that sends the request is not an error. Counted on public code (see [New in rc4](#new-in-rc4)) and shown on the reporting system's history: the reported false error is a warning. The cost shows there too: real misses of one change, where the request is passed in and another file of the repository writes the name, are warnings as well, and that change is still caught by its other errors ([Known limitations](#contract-checks)).
- [x] A removed response field read one step off a call's result is an error where the call returns the body. Counted before it was built, on public code and on the reporting system, where the call sites with such a read outnumber those that had a read before. Most of the sites still warned return the result or hand it on, which is the later candidate below.
- [x] A URL at another host is not a call of a service that has the same path. Counted on public code (see [New in rc4](#new-in-rc4)) and shown on the reporting system: the reported calls are gone, its scripts' calls at the host its documents name are kept, and no other call changed.
- [x] A repository's past contract changes are checked in one command (`lemma check --change <repository> --last N`). Shown on the reporting system: where a change is also among the reviewed replays, every error and warning agrees, and what the command says happened afterwards is true at each error read by hand.
- [x] A command given to one of a service's documents is compared with that document. Shown on the reporting system: the same findings as before, without the warning that the code matched only some of the committed operations.
- [x] A finding's file is written one way (`#repository:service:path`). Shown on the reporting system's replays, whose client findings carry it.
- [x] A service whose code cannot be read is reported once as not checked, and its callers are left alone. Reproduced and shown fixed on a small system written for it, not on the reporting system.
- [x] A severity given after `run lemma.http.*` applies, and a Swagger 2.0 document is read without a warning that it is not. Both were found while reproducing reports, and each is covered by a test.
- [x] The behaviors step of a check is logged, where a report showed seconds with no line. Not shown on the reporting system: the description checked there has no behaviors.

Moved to a later candidate: following a request and a response through the function that passes them on, to its callers. It is what would make an error of a real miss that is a warning today, for a newly required field and for a removed response field alike. A removed response field read off a callback's parameter stays a later candidate too.

Before the tag:

- [x] CI green on Linux and macOS for the tagged commit; the four release builds (macOS arm64 and x86_64, Linux x86_64 and arm64) passed a dry run on the commit before it, which differs only in this line.
- [x] The replays above pass on this candidate's code: findings, recall, change-driven against full, and sentry against a fresh check. They ran on the last commit that changed code; the commit after it changes the version and the documentation.
- [x] Calls read on public code are as they were for rc2: against eight public frontends of one API, labelled by hand, 143 of 151 repository and operation pairs are read with none wrong, and 142 of 151 where the document keeps `/api` in every path.
- [x] The whole test suite, and the tutorials as written, on Linux.
- [x] This page lists everything since rc3.
- [ ] The documentation site serves this page on the day of the release.
- [ ] All of rc1's checklist from a cold start on macOS.
- [ ] Install script run on a clean macOS and Linux machine, after the tag.

## Checklist for rc3

What rc3 changes comes from the first team's use of rc2. Each item was reported from a real system, and is done when the report is reproduced there and then shown fixed.

- [x] A removed field is reported once, and not again for each field below it. Measured on public code (see [New in rc3](#new-in-rc3)) and shown on the reporting system: the reported rename gives one finding, where rc2 gave one for the field and one more for each field under it whose name the code used.
- [x] A handler or schema edit in a service whose document is committed is seen before the document is regenerated. The trial found that nothing new is needed: the service's own generator, named as the document's command with the placeholder values its CI job gives it, does it ([A service's own generator](adapters.md#a-services-own-generator)). Shown on the reporting system: the reported rename, made in the route's code alone, gave no finding against the committed documents and gives the consumer's finding with the command named. Reading route schemas by syntax, with nothing run, was tried as well: on two public projects it gave the fields of all 68 responses as their committed documents have them. It stays a later candidate, for a service whose generator cannot run.
- [x] `lemma graph` takes the number of names it asks about as a flag (`--max-names`). Shown on the reporting system: the note on the reported function gives the number to pass, and with it every name is asked about.
- [x] A service's `operations` given as a list of documents is shown in [check](check.md) and the [language reference](language.md), as it is in [Onboarding](onboarding.md).
- [x] `lemma verify` reports a declared client operation that no link starts from (`client_operation_without_link`). Shown on the reporting system: with one link taken out of its description, rc2 said nothing and this build warns at the operation.

Moved to a later candidate: a removed response field read off a callback's parameter (`map: (response) => response.items`, `.then`, `onSuccess`) as an error, the way a read off the body is. Counted on 30 public systems first: a `.then` callback reading a field follows a request in 363 places in 10 of them, most in Vue files, which are not read yet, and no request there takes its callback as an option such as `map:`. Until then it is a warning ([Known limitations](#contract-checks)).

Before the tag:

- [x] CI green on Linux and macOS for the tagged commit; the four release builds (macOS arm64 and x86_64, Linux x86_64 and arm64) passed a dry run on the commit before it, which differs only in this line.
- [x] The replays above pass on this candidate's code: findings, recall, change-driven against full, and sentry against a fresh check. They ran on the last commit that changed code; the commits after it change the version and the documentation.
- [x] The whole test suite, and the tutorials as written, on Linux.
- [x] This page lists everything since rc2.
- [ ] The documentation site serves this page on the day of the release.
- [ ] All of rc1's checklist from a cold start on macOS.
- [ ] Install script run on a clean macOS and Linux machine, after the tag.

## Checklist for rc2

- [x] CI green on Linux and macOS for the tagged commit; the four release builds (macOS arm64 and x86_64, Linux x86_64 and arm64) passed a dry run on the commit before it, which differs only in this line.
- [x] The replays above pass on the build that is tagged: findings, recall, change-driven against full, and sentry against a fresh check.
- [x] Calls read on public code: against eight public frontends of one API, labelled by hand, 143 of 151 repository and operation pairs are read with none wrong, and 142 of 151 where the document keeps `/api` in every path and the frontends keep it in a base URL. All but one of those not read are listed as requests not read.
- [x] Candidates on public code: with each of those frontends' code taken out of its description, `lemma verify` reports every one, with 152 of the 175 places read when the code is included; on the descriptions as written it reports none.
- [x] The whole test suite, and the tutorials as written, on Linux.
- [ ] All of rc1's checklist from a cold start on macOS.
- [ ] Install script run on a clean macOS and Linux machine, after the tag.

## Before 0.1.0

- [ ] CI green on every pull request for two weeks.
- [ ] Release builds checked on macOS arm64, macOS x86_64, Linux x86_64 and Linux arm64.
- [ ] Install script run on a clean macOS and Linux machine.
- [ ] `lemma check` reporting on real pull requests for two weeks; every error checked by hand; no false error.
- [ ] Read-versus-write evidence for response fields, from what internal use shows: a field read off a call's body is an error (rc2); whether any other read should be.
- [ ] Field type and enum value changes compared, or kept out of 0.1 explicitly.
- [ ] The `.lm` language frozen for 0.1.
- [ ] Documentation reviewed by someone who did not write it: [Onboarding](onboarding.md), [Requirements and rules](grammar.md), [Verifying descriptions](verify.md).
- [x] License chosen and added: Apache-2.0.
