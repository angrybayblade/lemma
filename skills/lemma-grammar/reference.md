# Grammar reference

## Input relations

`lemma check` fills these input relations of `lemma.http`, in both snapshots unless noted. Operations are named `METHOD /path` with path parameters as `{}`; consumers are `repository:file::Function` (or `repository:file` outside functions); files are `repository:file`.

| Relation | Columns | From |
| --- | --- | --- |
| `operation` | service, operation, method, path | service specs |
| `parameter` | operation, name, location | service specs |
| `required_parameter` | operation, name, location | service specs |
| `request_field` | operation, field path (`hooks[].handler.action`), last name | service specs |
| `required_request_field` | operation, field path, last name | service specs: required in every enclosing object and every union branch |
| `response_field` | operation, field path, last name | service specs, 2xx responses |
| `field_under` | field path, a field path above it | service specs |
| `field_in` | field path, name | service specs: the name of the field it sits directly in (`owner` for `team.owner.id`); none for a field at the top |
| `strict_request` | operation | service specs: `additionalProperties: false` |
| `route` | service, method, path, file, line | service route code (head only) |
| `route_schema` | service, method, path, part (`body`/`query`), file, schema | service route code (head only) |
| `inline_strict_route` | service, method, path, part | a route's own schema is `.strict()` (head only) |
| `strict_schema` | file, name | `const name = z.object(..).strict()` (head only) |
| `union_member` | file, union, member | `z.union`/`z.discriminatedUnion` members; `*` for a non-strict inline member (head only) |
| `client_operation` | client, function, method, path, file, line | `generated_from` documents of `http.generated_client`, functions named by `call_names` |
| `client_parameter` | client, method, path, name, location, file, line | client specs; the file and line of the client method sending the operation, or the spec with line 0 |
| `calls_path` | consumer, method (`*` if unknown), path, file, line | service code: path strings and request calls |
| `calls_client` | consumer, chain, file, line | service code: calls through client receivers and imported client functions |
| `mentions` | scope, name | names used as fields: object keys, members, keyword arguments, dictionary keys, struct fields, JSON tags, and keys set by a call (`params.set("limit", n)`) |
| `reads_result` | file, line, name, under | a name read two or more steps off what the call at the line returned, with the name of the step before it (`customer` for `email` in `body.customer.email`; empty where that step is a call) |
| `reads_result_at_top` | file, line, name, past | such a name where the step before it gives the body: past a call that parses it (`past` empty) or past the `data` or `body` of a response object |
| `reads_result_directly` | file, line, name | a name read one step off what the call at the line returned (names a response object has too, such as `status`, left out) |
| `passes_value` | file, line, key | the request at the line is passed a value built elsewhere under the key; the empty key for a whole argument or a spread, and for a request no call was read for |
| `named_around` | file, service, name | some file of the file's repository writes a name the service newly requires; the documents the description names and a generated client's code do not count |
| `in_file` | scope, file | which file a consumer or function is in |
| `imports` | file, imported file | relative and alias imports; for Go, files of one package |
| `addressed_to` | path, service | a path called in code that is under a prefix the service owns, derived from its documents |
| `part_of_service` | file, service | a service's own files |
| `rejects_unknown_fields` | service | `rejects_unknown_fields: true` on the service |
| `public_operation`, `public_service` | operation; service | stated in a graph |

## Derived relations in `lemma.http`

These come from the rules in the standard library's `lemma.http`; any can be printed with `lemma verify --relation <name>` (at one snapshot, so those comparing snapshots are empty there) and used in new requirements.

| Relation | Columns | Holds when |
| --- | --- | --- |
| `calls` | consumer, operation, file, line | A consumer calls an operation of the base snapshot, by path (with or without a method) or through a client function, and the operation is not its own service's |
| `uses` | consumer, name | The name appears in the consumer's function, or outside functions in its file or a file it imports |
| `sends` | consumer, name | The consumer uses the name, or a function of its file that it calls names it |
| `removed_operation` | operation | In the base snapshot, not the head |
| `kept_operation` | operation | In both snapshots |
| `removed_parameter` | operation, name, location | A kept operation lost a parameter |
| `new_required_parameter` | operation, name, location | A kept operation now requires a parameter |
| `removed_request_field` | operation, field, leaf | A kept operation's request lost a field |
| `new_required_request_field` | operation, field, leaf | A kept operation's request now requires a field |
| `removed_response_field` | operation, field, leaf | A kept operation's response lost a field |
| `outermost_removed_request_field`, `outermost_removed_response_field` | operation, field, leaf | A removed field with no removed field above it: what findings rest on, so a field removed with those under it is reported once |
| `reads_removed_response_field` | file, line, operation, field | The call at the line reads an outermost removed field, or one that went with it, off its body; one step off its result, only a removed field at the top of the response |
| `field_may_be_set_elsewhere`, `parameter_may_be_set_elsewhere` | file, line, operation, field or parameter | The request at the line is passed a value that may hold the newly required name, and other code of the repository writes the name: a name the calling code never writes is then no proof the request lacks it |
| `strict_route` | service, method, path, part | A route's body or query schema rejects unknown keys (zod `.strict()`) |
| `rejects_unknown` | operation | Requests sending an unknown field fail, after the change |
| `rejects_unknown_parameter` | operation | Requests sending an unknown query parameter fail, after the change |
| `unserved_call` | consumer, method, path, file, line | A changed consumer adds a call to a path under a service's prefixes that no service serves |
| `specified`, `routed`, `specified_route` | service, method, path (file, line) | Spec against code |

Helper relations used by these: `called_before`, `loose_union`, `own_operation`, `references_operation`, `served`, `served_path`, `strict_definition`, `strict_in_scope`.

## Requirement variables

A requirement's variables, in the order they first appear in a positive atom of `when`, become the finding's values (`--json` shows them by name) and fill `{name}` placeholders in `message`.
