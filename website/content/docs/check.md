# Check links between repositories

`lemma check` checks a change in one repository against every repository that depends on it, starting from `.lm` descriptions. Each repository describes itself in a root module, `mod.lm`; a workspace module, usually in a repository of its own, composes them. Lemma finds the operations that depend on each other, compares the schemas on both sides of each link, and traces what a broken link affects further up.

[`lemma verify`](verify.md) checks that a description still matches the code it describes, whatever a change does.

<!-- diagram: trace -->

## Example

A billing service's function takes a request and returns a response. A web service calls it through a Go client. The billing team adds a required `currency` field and stops returning `receipt_url`.

```text
$ lemma check --change billing --base main --head HEAD
1 links, 4 inferred, level check
  #billing       3f2a1c9e04..8b7d6e5f21
  #web           working directory
  self           working directory
error   request: the receiver requires `currency` at the root; the sender may leave it out
        [request] #web:services.web.create_charge -> #billing:services.api.create_charge  (introduced)
        affects 1 operation and 2 callers (traced by name):
          reached directly:
            #web:web: 1 operation
              POST /v1/checkout
                through src/checkout.go:Checkout -> src/charges.go:Charges.Create
          one call away:
            #storefront: 2 callers of 1 operation
              src/cart.ts::Cart.pay -> POST /v1/checkout
              src/quick-buy.ts::buy -> POST /v1/checkout
error   response: the receiver expects `receipt_url` at the root; the sender does not send it
        [response] #web:services.web.create_charge -> #billing:services.api.create_charge  (introduced)
2 errors, 0 warnings, 31 informational (--all lists them)
```

## Descriptions

Every repository has a root module, `mod.lm`, named after the repository. It says what the repository is: each service, what it is made of (`index`: the code Lemma reads for it), what it offers (`operations`, and any `operation` declared by hand) and, in a `graph`, the links Lemma cannot infer.

```lm
// billing/mod.lm
module billing

import * as http from lemma.http
import * as python from lemma.python

let handlers = python.file("billing/handlers.py")

export service api {
    runtime: { python: ".venv/bin/python" }
    index: { include: ["billing"] }
    operations: http.openapi("openapi.json") // calls to these operations are inferred

    // One Lemma cannot infer: a queue message handler.
    export operation create_charge {
        implementation: handlers.symbol("create_charge")
        request: handlers.type("CreateChargeRequest")
        response: handlers.type("CreateChargeResponse")
    }
}
```

```lm
// web/mod.lm
module web

import * as go from lemma.go
import { Link } from lemma.links
import { api } from billing

repo billing = git(url: "git@github.com:example/billing.git", rev: "3f2a1c9e04")

let charges = go.file("client/charges.go")

export service web {
    index: {
        include: ["src", "cmd", "client"]
        exclude: ["**/*_test.go"]
    }

    export client operation create_charge {
        implementation: charges.symbol("Charges.Create")
        sends: charges.type("CreateChargeRequest")
        accepts: charges.type("CreateChargeResponse")
    }
}

export graph links : Link {
    web.create_charge -> api.create_charge
}
```

```lm
// workspace/mod.lm: the entry point
module system

workspace {
    repo billing = local("../billing")
    repo web = local("../web")
    repo storefront = local("../storefront")
    config: { level: check }
}
```

Lemma reads the entry module, then every repository its `repo` declarations name, and theirs in turn. The first declaration of a name wins, so the workspace's pins override a repository's. A repository has one root module, and other modules sit below it by their place: `checks/replay.lm` in `billing` is `billing.checks.replay`, which the root module imports to include it.

### Repositories

| Written | Meaning |
| --- | --- |
| `repo billing = local("../billing")` | A local clone, relative to this file, read from its working directory. |
| `repo billing = local("../billing", rev: "3f2a1c9e04")` | The same clone, read at that commit. |
| `repo billing = git(url: "...", rev: "3f2a1c9e04")` | A repository cloned into Lemma's cache (`~/.cache/lemma/repos`), read at `rev`. A commit is preferred: it keeps checks reproducible. |

A repository's name is its root module's, so it is an identifier: a directory called `web-app` has the module `web_app`, and findings print `#web_app`. `--change` takes either the name or the directory's name (`web-app`), not a path to it.

A missing `local(...)` repository is an error. A `git(...)` repository that is not cloned follows [the `clone` setting](commands.md#repositories-that-are-not-cloned).

### Operations

An operation is something a service provides or calls, with a request and a response. A `client operation` is one the service calls: its schemas are `sends` and `accepts` where a provider's are `request` and `response`. Each one names where it is in code (`implementation`, which is checked to resolve when a declared link names the operation) and where its schemas come from:

| Schema source | Example | Read by |
| --- | --- | --- |
| A type in code | `request: charges.type("CreateChargeRequest")` | Tree-sitter for Go, TypeScript and Rust; Pydantic for Python, falling back to Tree-sitter |
| A command's output | `let spec = json.command("{python} scripts/spec.py")` and `request: spec.at("$.create_charge.request")` | The command, run in the repository at the commit; the location is a JSON path into its output |
| A document | `let spec = json.document("spec.json")` and `request: spec.at("$.create_charge.request")` | The file; `format: "openapi"` on `json.document` converts OpenAPI 3.0's `nullable` |

Lemma keeps a command's output, and a Python type read with Pydantic, in its cache for the commit they were produced at, by the code's Git tree, the command and its environment, the interpreter and its installed packages when Python runs, and `PATH`, `VIRTUAL_ENV` and `PYTHONPATH`; a commit not checked out runs in one worktree Lemma reuses per repository. Pass `cache: false` to a `json.command` whose output depends on anything else, such as a running service or files Git ignores.

When the code changed and Python has to run, a running daemon keeps the interpreter warm: it has imported the repository's dependencies already, and each run starts from there. A command written as `{python} -m module` or `{python} script.py`, with plain arguments, runs that way; one with a pipe, a quote or another program in front runs in a new interpreter each time. See [warm runtimes](commands.md#settings).

`{python}`, `{node}`, `{go}` and `{cargo}` in a command are the service's `runtime`, which defaults to `python3`, `node`, `go` and `cargo`. A relative interpreter such as `.venv/bin/python` is the repository's own environment. `runtime: { env: { PYTHONPATH: "src" } }` sets environment variables for every command.

Each language's reader follows its serializer's rules, because a type is read differently on the sending and receiving sides:

| Language | Sent | Received |
| --- | --- | --- |
| Go (`encoding/json`) | Fields without `omitempty` are present; pointers, slices and maps may be `null` | Nothing is required; every field accepts `null` |
| Rust (serde) | Fields are present unless `skip_serializing_if`; `Option` is `null` when empty | Fields are required unless `Option` or `default`; only `Option` accepts `null`; `deny_unknown_fields` rejects others |
| Python, TypeScript | The same schema both ways: Pydantic's for Python; for TypeScript, `?` and `undefined` make a field optional and `null` makes it nullable | |

Lemma leaves types it cannot follow, such as a type from another package, open and reports them as informational; it does not compare the fields under them.

### Inferred links

`lemma verify --links` lists every link, declared and inferred:

```text
$ lemma verify --links
declared links: 1
  #web:services.web.create_charge -> #billing:services.api.create_charge
inferred links: 521
  #dashboard -> #platform:gateway: 203 calls to 123 operations
    src/server/clients/session.ts::createSession -> POST /api/v3/sessions
    ...
```

A service that declares its OpenAPI documents (`operations: http.openapi(...)`) needs no links: Lemma finds and checks calls to its operations from any repository's code. Lemma reads a service's code (`index.include`) for its route code and searches it for calls to others, unless the service is itself a generated client (`client`); for a service alone in its repository that declares nothing else, it searches the whole repository.

Calls through clients need no declaration. A call through a client library (`client.apiKeys.list()`) reaches the client method its names spell, where the code imports the client's package or its repository depends on it; the client's own code says what that method requests. A short call reaches a client's method too where its first name is imported from the client, from its package or from one of its files in the same repository: a function called itself (`createCharge()`), a method called on an imported class (`ChargesService.create()`), or a function called on the imported module. Where the client's code does not say what a function requests, a function the client's `call_names` name after an operation is reached the same way. A client's method that only calls the one issuing its request stands for that request too, as a generated method wrapping the function that builds it does. In Go, where a client's method is called on a value (`api.GetTaskWithResponse(ctx, id)`), the call reaches the method of that name in a client whose package the file imports. Lemma recognizes a client generated at build time by its imports, a module inside the repository that no file holds (or a module re-exporting it), and its functions by the `operationId`s they are named after.

| Field of a service | Meaning |
| --- | --- |
| `index: { include: [...] }` | Directories or files the service is made of, relative to the repository root. |
| `index: { exclude: [...] }` | Glob patterns never read, such as `**/generated/**`. |
| `index: { languages: [...] }` | Only files in these languages (`typescript`, `tsx`, `python`, `go`, `rust`). |
| `operations: http.openapi("openapi.json")` | OpenAPI documents the service serves. Each operation with an `operationId` also becomes one of its operations, so a link can name it. |
| `operations: [http.openapi("openapi.json"), http.openapi("openapi-internal.json")]` | A service that serves several documents lists them. The list takes any of the sources in this table, mixed: documents, and the adapters and commands below. |
| `operation` declarations | Operations declared where documents do not describe them (above). |
| `symbols: [...]` | Files whose definitions are the service's public interface, as a library's entry modules. |
| `operations: http.openapi("openapi.json", command: ...)`, or `hono.app(...)`, `fastapi.app(...)`, `http.adapter(...)` or `command(...)` alone | Reads the service's operations from its code instead of trusting committed documents: an adapter imports the code and writes the OpenAPI document the framework describes for it. The code's operations are laid over any committed documents in the same list (or stand alone without them), so consumers are checked against what the code serves, and each indexed operation sits at the code registering it (`found_by: adapter`). An adapter that cannot read the code, or reads only part of it, is reported as a warning, never passed silently. See [Reading operations from code](adapters.md). |
| `routes: { register: [...], define: [...] }` | The calls the service's code writes routes with, so each documented operation's handler is found by what is declared rather than guessed from the code: `register` (calls that take a route and its handler, such as `Handle` for `r.Handle("/x", NewHandler(db))` or `openapi` for `router.openapi(DEF, handler)`) and `define` (calls that only describe a route, whose value a `register` call passes, such as `createRoute`). Routes written another way are still found by reading the code; each stored operation records which way (`found_by`: `directive`, `code`, or `adapter`). A service with an adapter rarely needs these: its adapter says where each route is registered. |
| `rejects_unknown_fields: true` | Requests with fields the service does not know fail, as with strict validation, even where its documents and schemas do not say so. |
| `client: http.generated_client(generated_from: [...])` | Set when the service is itself a client of another: `generated_from` (documents it makes one function per operation from), `call_names` (how it names each function from the `operationId`: `{operationId}`, `{camel}`, `{pascal}` or `{snake}`, with any fixed text around it), and `specs` (its copy of the documents, whose declared parameters are checked). Its code is read for what each of its methods requests, and not searched for calls: it is the client, not a caller. |

## Checks

For each declared link, cheapest first:

1. **The link persists.** Both operations are declared at head, and their code anchors resolve. An operation removed while a link still names it is a `link` finding, marked introduced, so `lemma check` exits with 4 and goes on to check the other repositories.
2. **The schemas agree.** For the request, what the caller sends is compared with what the provider accepts; for the response, what the provider sends with what the caller reads. A field the receiver requires and the sender may leave out, a value the receiver does not accept, and a response field the caller expects and the provider dropped are problems.

Lemma reports a change that deletes a document a service exports, or leaves an `include` matching nothing, as `document_missing` or `include_matches_nothing`. [`lemma verify`](verify.md) finds those without a change.

With a change, only problems the change introduced count; what was already there is informational. Without one, every problem counts. The level decides what a problem is: a warning at `audit` (the default), an error at `check`, which exits with 4.

[`lemma.http`'s requirements](#lemmahttp-requirements) check inferred links. Its errors are problems; its warnings stay warnings. Inference reads only the code that may call an operation the change touches, with the files it imports and the files the change edits (see `--evaluation` in [Commands](commands.md#lemma-check-modlm)), so the count of inferred links is of calls to those operations. A trace asks for the callers of each further operation it reaches as it reaches it.

### Wiring

A change that adds to a service breaks nothing, so the checks above stay quiet even when it is only half done. Three requirements of `lemma.http` look at what a change adds, and only at that, so a system's older gaps stay out of the report:

| Requirement | Warns when |
| --- | --- |
| `operation_without_route` | The change adds an operation to a spec, and no route in the service's code serves it. Only for services whose routes Lemma reads (`index.include` holding route code it recognizes), and only when the service's route code never writes the path, whole or as a router's prefix and a path under it: a route Lemma cannot read, such as one registered in a helper, is given the benefit of the doubt. |
| `route_without_operation` | The change adds a route its service's spec does not declare. |
| `operation_without_consumer` | The change adds an operation that no code in the workspace calls, directly or through a generated client. |

A call in another repository's working directory counts, so a feature built across a service and its consumer checks clean once both halves are written, committed or not. An operation meant for callers outside the workspace is stated in a graph, and then needs no caller:

```lm
import { public_operation, public_service } from lemma.http

graph public : public_operation {
    "GET /v1/charges/{}"
}
```

Operations are written as the findings print them: the method, then the path with each parameter as `{}`. `public_service` marks every operation of a service (`"#billing:api"`). A call the change adds to an operation no spec declares is `consumer_calls_unserved_operation`, an error.

### Impact

Each problem lists what it affects further up, nearest first: the operations whose handlers reach the failing call, the code in other repositories that calls those operations, and so on. Lemma reads the call graph by name: a function calls another if its body mentions the other's name, and a method is reached through its type. Lemma does not follow names that several functions share, or names so many functions mention that reaching one through them is no evidence (an error helper every handler uses). A route's handler is found as exports find it: the call its registration names, the constant holding the registration, a helper its path is passed to, or an inline function, which counts only if its own code reaches the failing call. A walk stops at a route's registration (the code declaring the route, or a constant holding it): code that collects or documents routes, such as an OpenAPI generator, reads them without calling their handlers, and each route's operation is reached through the route itself. A trace is an approximation, so it is shown with a problem and never raises one.

## `lemma.http` inputs

`lemma.http` is the standard library's module of requirements for HTTP contracts. It is always loaded. Its facts come from the repositories' documents and code:

| From | Facts |
| --- | --- |
| A service's OpenAPI documents, at both commits | operations, parameters (and whether required), request and response fields as dotted paths (`items[].lines.amount`), whether the request rejects unknown fields; the path the `servers` URL (or Swagger's `basePath`) puts every operation under, so a route written as `/api/users` serves the documented `/users` of a document served at `https://example.test/api`; the hosts its absolute `servers` URLs name (or Swagger's `host`) |
| A service's route code | routes declared with a method and path (TypeScript objects and calls; Express, Fastify, Hono and Koa routers given a handler, as in `app.post("/charges", handler)`, a router known by how it is made or typed (`express.Router()`, `r: Router`) whatever its name; FastAPI and Flask decorators; each route under its router's prefix, whether the router is made with one (`APIRouter(prefix=...)`, `Blueprint(url_prefix=...)`, `new Router({ prefix })`, `basePath`) or mounted under one (`app.use("/v1", charges)`, `app.route`, `register(..., { prefix })`, `include_router(..., prefix=...)`, `register_blueprint`), in the same file or one importing the router; in a file its generator's banner marks as generated, only routes registered with a handler; Go `net/http`, gorilla/mux, chi, gin and echo, with a group passed to a function in another package (`users.Register(v1.Group("/users"))`) serving that function's routes under its prefix; Rust axum, actix-web and Rocket); which request schemas are zod `.strict()`, in the route's file, a file it imports, or a union of them |
| A generated client's documents | the functions it exposes, named by `call_names`; the parameters it declares |
| A service's code (TypeScript, JavaScript, Python, Go, Rust) | paths in strings and requests, with the HTTP method where the call shows it; calls through clients (`this.client.invoices.list()`) and functions imported from generated clients; the field names each function and file uses, and the names it reads off a call's result; the calls that look like requests and were not read as calls of a path, each with why (`unread_request`: the path may go on past what is written, it is computed elsewhere, or what it is given to is not known to make requests); imports, including `tsconfig.json` path aliases |

A string in code counts as a path only if it contains a leading segment some service in the workspace serves, such as `/v1/`; everything before it (a base URL, `${API}`) is dropped. A URL that writes its host out (`https://api.example.com/v1/users`) counts only when a service's document names that host, in an absolute `servers` URL or Swagger's `host`, with its port if one is written: the same path at another host (`https://partner.example/v1/users`) is another service's. A host the code computes (`https://${HOST}/v1/users`) counts, since it may be the service's. A path written without its leading slash counts too when it is the first argument of a call named for an HTTP verb (`api.get('articles/' + slug)`, `axios.post('users')`, `requests.del(...)`) and an operation has that path; a single word counts only on an HTTP library, a module named `api`, or a receiver the file calls with a longer path. Pieces joined with `+` make one path where slashes set the computed pieces apart. When every path of a document starts with the same prefix (`/api`, `/api/v1`), a consumer may keep that prefix in a base URL and write only the rest: a path written from the segment after the prefix counts under it (`http.get('/articles')` for `/api/articles`) where the code plainly makes a request (a call named for a verb, one given a verb or a `method`, `fetch`, or an object naming a method beside its path), and only in a repository where some string names the base (`'https://api.example.com/api'`, `'/api'`), whatever host it is at, since a consumer's base URL is often another deployment's. Read under two bases the repository names, it is a call of neither. A prefix only some of a document's paths share (`/api/v1` in a document that also has `/api/v2`, or `/health`) is not a base: a request written under it is not read, and is not listed as unread. A `fetch` written with no `method` is a `GET`, as the Fetch standard has it, unless its options are a variable, spread one, or compute the method: then the call shows none and counts for every operation on the path. Paths compare in one form, so `{id}`, `${id}`, `:id`, `[id]` and `%s` are the same parameter, and renaming a path parameter changes nothing a caller sends. A query written into the path string (`/users?limit=10`) sends its keys. Lemma does not search test files for calls.

## `lemma.http` requirements

| Requirement | Severity | Meaning |
| --- | --- | --- |
| `consumer_calls_removed_operation` | error | Code calls an operation the change removed. |
| `consumer_calls_unserved_operation` | error | A change adds a call to a path under a service's prefixes that no service serves, such as an operation not yet deployed. |
| `consumer_misses_new_required_parameter` | error | An operation the code calls now requires a query parameter its code never names. Where the request is passed in from elsewhere (`{ params: options }`, a query put into the path, a path no call of a known method is given), only if no other file of the consumer's repository writes the name either: then no caller can be setting it. |
| `consumer_may_miss_new_required_parameter` | warning | As above, where the request is passed in from elsewhere and some other file of the consumer's repository writes the name: a caller may set it there, which Lemma does not follow. |
| `consumer_may_miss_new_required_header` | warning | An operation now requires a header the calling code never names. Never an error: a client sets headers where it is made, and a gateway may add one, which no call shows. |
| `consumer_misses_new_required_field` | error | An operation now requires a request field the calling code never names. Where the request is passed in from elsewhere (`axios.post('/v1/users', data)`, `{ body: data }`, `{ name, ...rest }`, or `profile: data` with `profile.email` now required), only if no other file of the consumer's repository writes the name either. |
| `consumer_may_miss_new_required_field` | warning | As above, where the request is passed in from elsewhere and some other file of the consumer's repository writes the name: a caller may set it there. |
| `consumer_sends_removed_parameter` | error | Code names a parameter the change removed, and the operation rejects parameters it does not know. |
| `consumer_sends_ignored_parameter` | warning | As above, where the operation ignores unknown parameters. |
| `consumer_sends_rejected_field` | error | Code names a request field the change removed, and the operation rejects fields it does not know: its spec says `additionalProperties: false`, its route's zod schema is `.strict()`, or its service sets `rejects_unknown_fields`. |
| `consumer_uses_removed_request_field` | warning | Code names a request field the change removed or renamed; the operation now ignores it, so whatever it set no longer takes effect. |
| `consumer_reads_removed_response_field` | error | Code reads a response field the change removed or renamed off the call's result, so it fails at run time: two or more steps past the result (`body.status` after `const body = await res.json()`, `res.data.items`, `resp.json()["items"]`), or one step past it for a field at the top of the response (`invoice.amount` after `const invoice = await client.invoices.retrieve(id)`, `const { items } = await listInvoices()`). |
| `consumer_uses_removed_response_field` | warning | Code names a response field the change removed or renamed, without reading it off the call's body. One step off the result, a name a response object or an envelope around a body has too (`res.status`, `result.data`, `result.error`) may be its own property, so a removed field of that name stays here; and a common name can be the caller's own field. |
| `client_declares_removed_parameter` | error | A generated client still declares a parameter the service removed. |
| `client_code_sends_removed_parameter` | error | A generated client's code still sends a parameter the service removed, though its copy of the document no longer declares it. |
| `client_calls_removed_operation` | error | A client function calls an operation the change removed. |
| `consumer_calls_changed_operation` | info | Code calls an operation whose request changed, but never names the changed field. |
| `consumer_calls_unrouted_operation` | error | Code calls an operation the spec still declares whose route the change removed: a deleted handler. Only for services whose routes are read. A path the code still writes counts as served some way Lemma cannot read, unless a route for another method on that path explains it. |
| `operation_without_route` | warning | The change adds an operation to a spec, and no route in the service's code serves it. Only for services whose routes are read. |
| `route_without_operation` | warning | The change adds a route its spec does not declare. |
| `operation_without_consumer` | warning | The change adds an operation no code calls, directly or through a generated client. An operation stated in `public_operation`, or of a service in `public_service`, is exempt. |
| `change_adds_unread_request` | info | The change adds a call that looks like a request and that Lemma could not read as a call of a path (its path is computed, may go on past what is written, or is given to something not known to make requests). No other finding says anything about such a request, so it is listed for whoever reviews the change; `lemma verify` lists every one in the workspace. |
| `route_not_in_spec` | info | The service serves a route its spec does not declare. Public specs often leave internal routes out on purpose. A route the change adds is also warned about by `route_without_operation`. |

A field removed with the fields under it is one change. Removing or renaming `customer` takes `customer.email` with it, and each call is told once, about `customer`: an error where the code reads `customer` or a field that went with it off the call's body, a warning where it names `customer`. A field removed under a field that stays is reported on its own.

"Names a field" means the field's last name appears as an object key, member, keyword argument, dictionary key, struct field or JSON tag, in the calling function itself, in a function it calls by name in its file or in a file it imports (an SDK's `transformListResponse`), or in declarations outside functions (schemas, types, constants) in its file or a file it imports. Functions it does not call do not count, since they often reuse common names for other things. Findings that rest on a name being absent, such as a new required field the code never sets, search the whole file and its imports instead. It is evidence, not proof: code that builds requests dynamically can use a field without naming it, and a common name can appear for another reason. Without that evidence a field change is informational, so a change most consumers never touch does not produce a wall of errors.

Add requirements of your own, or change which of these run, in a module: see [Requirements and rules](grammar.md).

## Command

```sh
lemma check [mod.lm] [--change <name or directory> [--base <commit>] [--head <commit>]] [--level audit|check|strict] [--all] [--explain] [--evaluation demand|full|both] [--engine souffle|reference] [--json]
```

`--change` names the changed repository as the workspace names it, by its directory's name, or `self` for the entry module's own repository. `--base` is read from Git; `--head` too when given, and otherwise the working directory is the head, uncommitted changes included. Every other repository is read at its `rev`, or its working directory. Without a change, inferred links are checked only where a service reads its operations from code: its committed documents are compared with the code. A check without a change reads uncommitted edits as they are and compares them with nothing, so it cannot say what they break; it ends with a note naming each repository that has them and the `lemma check --change <repository>` that would.

When a commit predates the repository's `mod.lm`, Lemma uses the working directory's and skips documents it names that did not exist then; the report says so. History from before a team adopted Lemma replays this way.

Every option and exit code is in [Commands](commands.md#lemma-check-modlm).

## Limits

- One commit is read per repository, so services in one repository cannot be checked at different commits, as when one deploys before another.
- Types are followed within the files read: Go and Rust in the anchored file's directory, TypeScript through relative imports, Python in the anchored file's directory when Pydantic is not available.
- Routes whose paths are built at run time are not found, so tracing cannot pass through them.
- Tracing reads the call graph by name and can include functions that only share a name with a caller.
- The working directory is read as Git sees it: files it ignores (a `.venv`, build output) are not code. Links to directories are followed.
- Field changes compare names, not types or enum values: a field whose allowed values change is not reported.
- Calls whose URL is built at run time from values the code does not show are not matched to an operation.
- A call through a client is followed where it names the client's resource in a chain (`client.invoices.list()`) or starts at a name imported from the client (`listInvoices()`, `InvoicesService.list()`). A client reached through a value made in another file (`api.listInvoices()` where `api` is created elsewhere) is not followed, and `lemma verify` lists a client none of whose calls was read as a candidate. Go is the exception: there a call is tied to a client by the package its file imports and the method's name alone, so a file that calls the client without importing its package is missed, and a method of the same name on another type is taken for the client's. Calls from Vue and Svelte files are not read.
- "Names a field" cannot tell a field read from a response apart from the calling code's own object that reuses the name, so warnings about common names (`id`, `slug`) can be wrong.
- Only HTTP contracts described by OpenAPI are inferred; declare other links in a `graph`.

See the [pre-release checklist](pre-release.md) for the full list.
