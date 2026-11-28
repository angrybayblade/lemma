//! Operations from an `OpenAPI` document: their parameters and the fields of
//! their request and success-response bodies.
//!
//! Body schemas are flattened to dotted field paths (`hooks[].handler.action`)
//! after resolving `$ref`s, with the union of `allOf`, `oneOf` and `anyOf`
//! branches, so a renamed or removed field shows up as one missing path.

use serde_json::Value as Json;

use crate::paths::{canonical_method, canonical_route};

/// How deep to follow nested schemas; contracts deeper than this are rare
/// and recursive schemas would otherwise never end.
const MAX_DEPTH: usize = 8;

/// One operation of a service.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Operation {
    /// Upper-case HTTP method.
    pub method: String,
    /// Canonical path; see [`crate::canonical_path`].
    pub path: String,
    /// The path as written in the spec.
    pub template: String,
    /// Its `operationId`, which generated clients name their functions after.
    pub operation_id: Option<String>,
    /// Path, query and header parameters.
    pub parameters: Vec<Parameter>,
    /// Fields of the JSON request body.
    pub request_fields: Vec<Field>,
    /// Whether the request body's schema forbids fields it does not list
    /// (`additionalProperties: false`), so a request sending one fails.
    pub rejects_unknown_fields: bool,
    /// Fields of the JSON bodies of 2xx responses.
    pub response_fields: Vec<String>,
    /// The path the document's `servers` URL (or Swagger's `basePath`)
    /// puts every operation under, such as `/api` for
    /// `https://example.test/api`: code may write its route as
    /// `/api/users` for the documented `/users`. `None` at the root, or
    /// when the servers name different paths.
    pub served_under: Option<String>,
    /// The hosts the document says serve it, in lower case: the host of
    /// each absolute `servers` URL (or Swagger's `host`), with its port if
    /// one is written, such as `api.example.test`. Code that writes one
    /// of them out in a URL writes a path of this service; another host
    /// written out is someone else's. Empty when the document names none.
    pub served_at: Vec<String>,
}

impl Operation {
    /// `GET /v1/users`: how findings name the operation.
    pub fn key(&self) -> String {
        format!("{} {}", self.method, self.template)
    }
}

/// A parameter of an operation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Parameter {
    /// Its name.
    pub name: String,
    /// `path`, `query`, `header` or `cookie`.
    pub location: String,
    /// Whether callers must send it.
    pub required: bool,
}

/// A field of a body, by dotted path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Field {
    /// Dotted path, with `[]` for array items.
    pub path: String,
    /// Whether a body that is sent must contain it: it and every object
    /// containing it are required.
    pub required: bool,
}

/// Whether a document's name says it is YAML (`.yaml` or `.yml`), not
/// JSON.
pub fn is_yaml_document(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml")
        })
}

/// Every operation in a document, sorted by method and path.
pub fn operations(document: &Json) -> Vec<Operation> {
    operations_where(document, |_| true)
}

/// The operations in a document that `wanted` accepts, by their method and
/// path as the document writes it (`POST /users/{id}`), sorted by method
/// and path: when only some changed, reading those is enough.
pub fn operations_where(document: &Json, wanted: impl Fn(&str) -> bool) -> Vec<Operation> {
    let mut found = Vec::new();
    let Some(paths) = document.get("paths").and_then(Json::as_object) else {
        return found;
    };
    let served_under = served_under(document);
    let served_at = served_at(document);
    for (template, item) in paths {
        let Some(canonical) = canonical_route(template) else {
            continue;
        };
        let Some(methods) = item.as_object() else {
            continue;
        };
        let shared = parameters(document, item.get("parameters"));
        for (method, operation) in methods {
            let method = canonical_method(method);
            if method == "*" {
                continue; // `parameters`, `summary` and other non-operation keys
            }
            if !wanted(&format!("{method} {template}")) {
                continue;
            }
            let mut operation_parameters = shared.clone();
            operation_parameters.extend(parameters(document, operation.get("parameters")));
            found.push(Operation {
                method,
                path: canonical.clone(),
                template: template.clone(),
                operation_id: operation
                    .get("operationId")
                    .and_then(Json::as_str)
                    .map(str::to_owned),
                parameters: operation_parameters,
                request_fields: request_fields(document, operation),
                rejects_unknown_fields: rejects_unknown_fields(document, operation),
                response_fields: response_fields(document, operation),
                served_under: served_under.clone(),
                served_at: served_at.clone(),
            });
        }
    }
    found.sort_by(|left, right| (&left.method, &left.path).cmp(&(&right.method, &right.path)));
    found
}

/// The path every server of the document puts its operations under:
/// Swagger's `basePath`, or the path of each `servers` URL, absolute or
/// relative, when they all agree. A URL with a variable in its path is not
/// read, since the path is not known; nor is a root path, which adds
/// nothing.
pub fn served_under(document: &Json) -> Option<String> {
    let written: Vec<&str> = match document.get("basePath").and_then(Json::as_str) {
        Some(base_path) => vec![base_path],
        None => document
            .get("servers")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|server| server.get("url").and_then(Json::as_str))
            .collect(),
    };
    let mut paths = std::collections::BTreeSet::new();
    for url in written {
        let path = canonical_route(url).filter(|path| !path.contains('{'))?;
        paths.insert(path);
    }
    let [path] = Vec::from_iter(paths).try_into().ok()?;
    (path != "/").then_some(path)
}

/// The hosts a document says serve it (see [`Operation::served_at`]). A
/// `servers` URL that is relative names none, and neither does one whose
/// host holds a variable (`https://{tenant}.example.test`).
fn served_at(document: &Json) -> Vec<String> {
    let swagger_host = document.get("host").and_then(Json::as_str);
    let server_hosts = document
        .get("servers")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|server| server.get("url").and_then(Json::as_str))
        .filter_map(|url| url.split_once("://"))
        .map(|(_, after_scheme)| after_scheme.split('/').next().unwrap_or(after_scheme));
    let hosts: std::collections::BTreeSet<String> = swagger_host
        .into_iter()
        .chain(server_hosts)
        .filter(|host| !host.is_empty() && !host.contains('{'))
        .map(str::to_ascii_lowercase)
        .collect();
    hosts.into_iter().collect()
}

/// The parameters a request names. Swagger 2.0's `in: body` parameter is
/// not one: it is the request body, whose name (`body`, `payload`) no
/// request carries, and its schema gives the request fields.
fn parameters(document: &Json, list: Option<&Json>) -> Vec<Parameter> {
    list.and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|parameter| {
            let parameter = resolve(document, parameter);
            let location = parameter.get("in")?.as_str()?;
            if location == "body" {
                return None;
            }
            Some(Parameter {
                name: parameter.get("name")?.as_str()?.to_owned(),
                location: location.to_owned(),
                required: parameter
                    .get("required")
                    .and_then(Json::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

fn request_fields(document: &Json, operation: &Json) -> Vec<Field> {
    // A field the schema requires must be in any body sent, whether or not
    // the body itself is (`requestBody.required`): generators such as
    // zod-openapi leave that flag out even where the schema requires fields.
    let mut fields = Vec::new();
    if let Some(schema) = request_schema(document, operation) {
        flatten(document, schema, &Place::root(true), &mut fields);
    }
    dedupe(fields)
}

/// The schema of an operation's JSON request body: under `requestBody`, or
/// on the parameter `in: body` where Swagger 2.0 keeps it.
fn request_schema<'a>(document: &'a Json, operation: &'a Json) -> Option<&'a Json> {
    if let Some(body) = operation.get("requestBody") {
        return json_schema(resolve(document, body));
    }
    operation
        .get("parameters")?
        .as_array()?
        .iter()
        .map(|parameter| resolve(document, parameter))
        .find(|parameter| parameter.get("in").and_then(Json::as_str) == Some("body"))?
        .get("schema")
}

/// The schema of a response's JSON body: under `content`, or on the
/// response itself where Swagger 2.0 keeps it.
fn response_schema(response: &Json) -> Option<&Json> {
    if response.get("content").is_some() {
        return json_schema(response);
    }
    response.get("schema")
}

/// Whether the request body's schema, or every branch of a union, sets
/// `additionalProperties: false`.
fn rejects_unknown_fields(document: &Json, operation: &Json) -> bool {
    let Some(schema) = request_schema(document, operation).map(|schema| resolve(document, schema))
    else {
        return false;
    };
    let is_closed = |schema: &Json| schema.get("additionalProperties") == Some(&Json::Bool(false));
    let branches: Vec<&Json> = ["anyOf", "oneOf"]
        .iter()
        .filter_map(|key| schema.get(*key).and_then(Json::as_array))
        .flatten()
        .map(|branch| resolve(document, branch))
        .collect();
    if branches.is_empty() {
        return is_closed(schema);
    }
    branches.into_iter().all(is_closed)
}

fn response_fields(document: &Json, operation: &Json) -> Vec<String> {
    let mut fields = Vec::new();
    let responses = operation.get("responses").and_then(Json::as_object);
    for (status, response) in responses.into_iter().flatten() {
        if !status.starts_with('2') {
            continue;
        }
        if let Some(schema) = response_schema(resolve(document, response)) {
            flatten(document, schema, &Place::root(true), &mut fields);
        }
    }
    let mut paths: Vec<String> = dedupe(fields).into_iter().map(|field| field.path).collect();
    paths.dedup();
    paths
}

fn json_schema(holder: &Json) -> Option<&Json> {
    let content = holder.get("content")?.as_object()?;
    content
        .iter()
        .find(|(media, _)| media.contains("json"))
        .and_then(|(_, media)| media.get("schema"))
}

/// Where in a body schema flattening has reached.
struct Place {
    prefix: String,
    required: bool,
    depth: usize,
}

impl Place {
    fn root(required: bool) -> Self {
        Self {
            prefix: String::new(),
            required,
            depth: 0,
        }
    }

    fn child(&self, prefix: String, required: bool) -> Self {
        Self {
            prefix,
            required,
            depth: self.depth + 1,
        }
    }
}

/// Adds every field path under `schema` to `out`.
fn flatten(document: &Json, schema: &Json, place: &Place, out: &mut Vec<Field>) {
    if place.depth > MAX_DEPTH {
        return;
    }
    let schema = resolve(document, schema);
    flatten_branches(document, schema, place, out);
    if let Some(items) = schema.get("items") {
        flatten(
            document,
            items,
            &place.child(format!("{}[]", place.prefix), place.required),
            out,
        );
    }
    let Some(properties) = schema.get("properties").and_then(Json::as_object) else {
        return;
    };
    let required_names: Vec<&str> = schema
        .get("required")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(Json::as_str)
        .collect();
    for (name, property) in properties {
        let path = if place.prefix.is_empty() {
            name.clone()
        } else {
            format!("{}.{name}", place.prefix)
        };
        let property_required = place.required && required_names.contains(&name.as_str());
        out.push(Field {
            path: path.clone(),
            required: property_required,
        });
        flatten(
            document,
            property,
            &place.child(path, property_required),
            out,
        );
    }
}

/// Follows a local `$ref` (`#/components/schemas/X`) one or more times.
fn resolve<'a>(document: &'a Json, value: &'a Json) -> &'a Json {
    let mut current = value;
    for _ in 0..MAX_DEPTH {
        let Some(reference) = current.get("$ref").and_then(Json::as_str) else {
            return current;
        };
        let Some(pointer) = reference.strip_prefix('#') else {
            return current;
        };
        match document.pointer(pointer) {
            Some(target) => current = target,
            None => return current,
        }
    }
    current
}

/// The fields of a schema's `allOf`, `oneOf` and `anyOf` branches.
fn flatten_branches(document: &Json, schema: &Json, place: &Place, out: &mut Vec<Field>) {
    // `allOf` branches all apply, so each keeps its requiredness.
    for branch in schema
        .get("allOf")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        flatten(
            document,
            branch,
            &place.child(place.prefix.clone(), place.required),
            out,
        );
    }
    // Only one `oneOf` or `anyOf` branch need apply, so a field is surely
    // required only if every branch requires it.
    for key in ["oneOf", "anyOf"] {
        let branches: Vec<Vec<Field>> = schema
            .get(key)
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .map(|branch| {
                let mut fields = Vec::new();
                flatten(
                    document,
                    branch,
                    &place.child(place.prefix.clone(), place.required),
                    &mut fields,
                );
                dedupe(fields)
            })
            .collect();
        out.extend(required_in_every_branch(branches));
    }
}

/// Every field of any branch, required only where every branch requires it.
fn required_in_every_branch(branches: Vec<Vec<Field>>) -> Vec<Field> {
    let count = branches.len();
    let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for field in branches.iter().flatten().filter(|field| field.required) {
        *seen.entry(field.path.clone()).or_default() += 1;
    }
    branches
        .into_iter()
        .flatten()
        .map(|field| Field {
            required: seen.get(&field.path) == Some(&count),
            path: field.path,
        })
        .collect()
}

/// One field per path; required if any occurrence is.
fn dedupe(mut fields: Vec<Field>) -> Vec<Field> {
    fields.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(right.required.cmp(&left.required))
    });
    fields.dedup_by(|later, earlier| later.path == earlier.path);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document() -> Json {
        serde_json::json!({
            "paths": {
                "/v1/users": {
                    "get": {
                        "parameters": [
                            { "name": "search", "in": "query", "required": false },
                            { "$ref": "#/components/parameters/Limit" }
                        ],
                        "responses": { "200": { "content": { "application/json": {
                            "schema": { "$ref": "#/components/schemas/Page" } } } } }
                    },
                    "post": {
                        "requestBody": { "required": true, "content": { "application/json": { "schema": {
                            "type": "object", "required": ["name"], "additionalProperties": false,
                            "properties": {
                                "name": { "type": "string" },
                                "hooks": { "type": "array", "items": { "type": "object", "required": ["action"],
                                    "properties": { "action": { "type": "string" } } } }
                            } } } } },
                        "responses": { "201": { "description": "created" } }
                    }
                }
            },
            "components": {
                "parameters": { "Limit": { "name": "limit", "in": "query" } },
                "schemas": { "Page": { "allOf": [
                    { "type": "object", "properties": { "items": { "type": "array",
                        "items": { "type": "object", "properties": { "id": { "type": "string" } } } } } },
                    { "type": "object", "properties": { "next_cursor": { "type": "string" } } }
                ] } }
            }
        })
    }

    fn served_under_of(servers: Json) -> Option<String> {
        let mut document = servers;
        document["paths"] = serde_json::json!({ "/users": { "get": {} } });
        operations(&document).remove(0).served_under
    }

    #[test]
    fn operations_are_served_under_the_path_their_servers_share() {
        let servers = serde_json::json!({ "servers": [
            { "url": "https://example.test/api/" },
            { "url": "/api" }
        ] });

        assert_eq!(served_under_of(servers), Some("/api".to_owned()));
    }

    #[test]
    fn the_hosts_of_absolute_servers_are_where_operations_are_served_at() {
        let document = serde_json::json!({
            "servers": [
                { "url": "https://API.example.test/v1" },
                { "url": "http://localhost:8080" },
                { "url": "/v1" },
                { "url": "https://{tenant}.example.test/v1" }
            ],
            "paths": { "/users": { "get": {} } }
        });

        let served_at = operations(&document).remove(0).served_at;

        assert_eq!(served_at, ["api.example.test", "localhost:8080"]);
    }

    #[test]
    fn a_swagger_host_is_where_operations_are_served_at() {
        let document = serde_json::json!({
            "swagger": "2.0", "host": "api.example.test",
            "paths": { "/users": { "get": {} } }
        });

        let served_at = operations(&document).remove(0).served_at;

        assert_eq!(served_at, ["api.example.test"]);
    }

    #[test]
    fn a_swagger_base_path_is_what_operations_are_served_under() {
        let document = serde_json::json!({ "basePath": "/v2" });

        assert_eq!(served_under_of(document), Some("/v2".to_owned()));
    }

    #[test]
    fn servers_at_the_root_on_different_paths_or_with_variables_serve_under_nothing() {
        let at_root = serde_json::json!({ "servers": [{ "url": "https://example.test" }] });
        let different = serde_json::json!({ "servers": [{ "url": "/v1" }, { "url": "/v2" }] });
        let variable = serde_json::json!({ "servers": [{ "url": "https://example.test/{base}" }] });

        let found = [at_root, different, variable].map(served_under_of);

        assert_eq!(found, [None, None, None]);
    }

    #[test]
    fn parameters_are_read_through_references() {
        let found = operations(&document());

        let get = &found[0];
        assert_eq!(get.key(), "GET /v1/users");
        let names: Vec<&str> = get.parameters.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["search", "limit"]);
    }

    #[test]
    fn response_bodies_flatten_to_field_paths() {
        let found = operations(&document());

        assert_eq!(
            found[0].response_fields,
            ["items", "items[].id", "next_cursor"]
        );
    }

    #[test]
    fn closed_request_schemas_reject_unknown_fields() {
        let found = operations(&document());

        let rejects: Vec<bool> = found
            .iter()
            .map(|operation| operation.rejects_unknown_fields)
            .collect();

        assert_eq!(rejects, [false, true]);
    }

    #[test]
    fn request_fields_know_what_is_required() {
        let found = operations(&document());

        let post = &found[1];
        let required: Vec<(&str, bool)> = post
            .request_fields
            .iter()
            .map(|f| (f.path.as_str(), f.required))
            .collect();
        assert_eq!(
            required,
            [("hooks", false), ("hooks[].action", false), ("name", true)]
        );
    }

    #[test]
    fn a_union_requires_only_what_every_branch_requires() {
        let document = serde_json::json!({ "paths": { "/api/x": { "patch": {
            "requestBody": { "content": { "application/json": { "schema": { "anyOf": [
                { "type": "object", "required": ["id", "a"],
                  "properties": { "id": {}, "a": {} } },
                { "type": "object", "required": ["id", "b"],
                  "properties": { "id": {}, "b": {} } }
            ] } } } }
        } } } });

        let found = operations(&document);

        let required: Vec<(&str, bool)> = found[0]
            .request_fields
            .iter()
            .map(|field| (field.path.as_str(), field.required))
            .collect();
        assert_eq!(required, [("a", false), ("b", false), ("id", true)]);
    }

    /// A Swagger 2.0 document: the request body is a parameter, a response
    /// holds its schema itself, and schemas are under `definitions`.
    fn swagger_document() -> Json {
        serde_json::json!({
            "swagger": "2.0",
            "paths": { "/users": { "post": {
                "parameters": [
                    { "name": "trace", "in": "header" },
                    { "$ref": "#/parameters/NewUser" }
                ],
                "responses": {
                    "201": { "schema": { "$ref": "#/definitions/User" } },
                    "400": { "schema": { "type": "object",
                        "properties": { "error": { "type": "string" } } } }
                }
            } } },
            "parameters": { "NewUser": { "name": "body", "in": "body", "schema": {
                "type": "object", "required": ["name"], "additionalProperties": false,
                "properties": { "name": { "type": "string" }, "email": { "type": "string" } }
            } } },
            "definitions": { "User": { "type": "object", "properties": {
                "id": { "type": "string" },
                "team": { "$ref": "#/definitions/Team" }
            } }, "Team": { "type": "object", "properties": { "slug": { "type": "string" } } } }
        })
    }

    #[test]
    fn a_swagger_body_parameter_gives_the_request_fields() {
        let operation = operations(&swagger_document()).remove(0);

        let fields: Vec<(&str, bool)> = operation
            .request_fields
            .iter()
            .map(|field| (field.path.as_str(), field.required))
            .collect();
        assert_eq!(fields, [("email", false), ("name", true)]);
        assert!(operation.rejects_unknown_fields);
    }

    #[test]
    fn a_swagger_body_parameter_is_not_a_parameter_a_request_names() {
        let operation = operations(&swagger_document()).remove(0);

        let names: Vec<&str> = operation
            .parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect();
        assert_eq!(names, ["trace"]);
    }

    #[test]
    fn a_swagger_response_schema_gives_the_response_fields() {
        let operation = operations(&swagger_document()).remove(0);

        assert_eq!(operation.response_fields, ["id", "team", "team.slug"]);
    }
}
