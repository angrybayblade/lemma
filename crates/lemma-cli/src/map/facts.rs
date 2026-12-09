//! Reading what `lemma verify` reports as the facts of a map: relation rows
//! and inferred links become `lemma_map` types here, and go no further.

use std::collections::BTreeMap;

use lemma_graph::InferredLink;
use lemma_graph::description::{DeclaredOperation, DescriptionReport};
use lemma_map::{Call, Facts, Operation, Route};

/// The relations a map is built from, asked of the verify run.
pub(crate) const RELATIONS: [&str; 6] = [
    "operation",
    "route",
    "in_file",
    "imports",
    "calls_function",
    "named",
];

/// The facts of a map, from a verify report that holds [`RELATIONS`].
pub(crate) fn facts_of(report: &DescriptionReport) -> Facts {
    let rows = |name: &str| report.relations.get(name).map_or(&[][..], Vec::as_slice);
    let definitions = pairs(rows("in_file"));
    let files = FileIndex::of(&definitions);
    let inferred = report
        .link_list
        .as_ref()
        .map_or(&[][..], |list| list.inferred.as_slice());
    let declared_links = report
        .link_list
        .as_ref()
        .map_or(&[][..], |list| list.declared.as_slice());
    let declared = Declared::of(&report.declared_operations, declared_links, &files);
    Facts {
        operations: rows("operation")
            .iter()
            .filter_map(|row| operation(row))
            .chain(declared.operations)
            .collect(),
        routes: rows("route")
            .iter()
            .filter_map(|row| route(row, &files))
            .chain(declared.routes)
            .collect(),
        calls: inferred
            .iter()
            .filter_map(|link| call(link, &files))
            .chain(declared.calls)
            .collect(),
        imports: pairs(rows("imports")),
        function_calls: function_calls(&pairs(rows("calls_function")), &pairs(rows("named"))),
        definitions,
    }
}

/// Each name a body calls (`calls_function(scope, name)`), as the function
/// it names: the one function in the caller's repository with that short
/// name (`named(function, name)`), or, when several share it, the one in
/// the caller's own file. A name shared with no way to choose is left out,
/// as `lemma graph --source names` does.
fn function_calls(calls: &[(String, String)], named: &[(String, String)]) -> Vec<(String, String)> {
    let mut by_name: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for (function, name) in named {
        by_name
            .entry((repository_of(function), name.as_str()))
            .or_default()
            .push(function.as_str());
    }
    calls
        .iter()
        .filter_map(|(scope, name)| {
            let candidates = by_name.get(&(repository_of(scope), name.as_str()))?;
            let called = match candidates.as_slice() {
                [only] => *only,
                several => only_one_in(several, file_of(scope))?,
            };
            Some((scope.clone(), called.to_owned()))
        })
        .collect()
}

/// The one of `candidates` defined in `file`; `None` when none or several are.
fn only_one_in<'a>(candidates: &[&'a str], file: &str) -> Option<&'a str> {
    let mut in_file = candidates
        .iter()
        .filter(|candidate| file_of(candidate) == file);
    let first = in_file.next()?;
    in_file.next().is_none().then_some(*first)
}

fn repository_of(name: &str) -> &str {
    name.split_once(':')
        .map_or(name, |(repository, _)| repository)
}

/// The file a function is defined in, or the file itself for a file's top level.
fn file_of(scope: &str) -> &str {
    scope.split_once("::").map_or(scope, |(file, _)| file)
}

/// Rows of two names, each with its service's part folded in.
fn pairs(rows: &[Vec<String>]) -> Vec<(String, String)> {
    rows.iter()
        .filter_map(|row| match row.as_slice() {
            [first, second, ..] => Some((without_part(first), without_part(second))),
            _ => None,
        })
        .collect()
}

/// `operation(service, operation, method, path)`.
fn operation(row: &[String]) -> Option<Operation> {
    let [service, name, ..] = row else {
        return None;
    };
    Some(Operation {
        service: without_part(service),
        name: name.clone(),
    })
}

/// `route(service, method, path, file, line)`, its file relative to the
/// repository.
fn route(row: &[String], files: &FileIndex) -> Option<Route> {
    let [service, method, path, file, ..] = row else {
        return None;
    };
    let service = without_part(service);
    let (repository, _) = service.split_once(':')?;
    Some(Route {
        file: files.find(repository, file, &service),
        operation: format!("{method} {path}"),
        service,
        function: None,
    })
}

/// What descriptions declare by name rather than read from a document: an
/// operation a service provides is handled by the function it is, and each
/// declared link is a call from the client's function to the provider's
/// operation. A link to an operation no description declares any more is
/// kept, so the call shows with nothing handling it.
#[derive(Debug, Default)]
struct Declared {
    operations: Vec<Operation>,
    routes: Vec<Route>,
    calls: Vec<Call>,
}

impl Declared {
    fn of(operations: &[DeclaredOperation], links: &[String], files: &FileIndex) -> Self {
        let mut declared = Self::default();
        let mut clients: BTreeMap<&str, (String, String)> = BTreeMap::new();
        for operation in operations {
            let Some((service, name)) = service_and_name(&operation.address) else {
                continue;
            };
            let Some((file, function)) = code_of(&operation.code, &service, files) else {
                continue;
            };
            if operation.is_client {
                clients.insert(operation.address.as_str(), (file, function));
                continue;
            }
            declared.operations.push(Operation {
                service: service.clone(),
                name: name.clone(),
            });
            declared.routes.push(Route {
                service,
                operation: name,
                file,
                function: Some(function),
            });
        }
        for link in links {
            let Some((caller, provider)) = link.split_once(" -> ") else {
                continue;
            };
            let Some((file, function)) = clients.get(caller) else {
                continue;
            };
            let Some((service, operation)) = service_and_name(provider) else {
                continue;
            };
            declared.calls.push(Call {
                file: file.clone(),
                function: Some(function.clone()),
                service,
                operation,
                is_declared: true,
            });
        }
        declared
    }
}

/// `#repository:services.service.operation` as the service
/// (`#repository:service`) and the operation's name.
fn service_and_name(address: &str) -> Option<(String, String)> {
    let (repository, path) = address.split_once(':')?;
    let (service, name) = path.strip_prefix("services.")?.rsplit_once('.')?;
    Some((format!("{repository}:{service}"), name.to_owned()))
}

/// An operation's code, `path:Symbol` in `service`'s repository, as the
/// map's file and the function in it.
fn code_of(code: &str, service: &str, files: &FileIndex) -> Option<(String, String)> {
    let (path, symbol) = code.split_once(':')?;
    let file = files.find(repository_of(service), path, service);
    let function = format!("{file}::{symbol}");
    Some((file, function))
}

/// An inferred link: a call from `file::Function`, or from a file outside
/// functions, to an operation a known service serves.
fn call(link: &InferredLink, files: &FileIndex) -> Option<Call> {
    let service = link.service.as_deref()?;
    let (path, function) = match link.location.split_once("::") {
        Some((path, function)) => (path, Some(function)),
        None => (link.location.as_str(), None),
    };
    let outside_services = format!("{}:other", link.repository);
    let file = files.find(&link.repository, path, &outside_services);
    Some(Call {
        function: function.map(|function| format!("{file}::{function}")),
        file,
        service: without_part(service),
        operation: link.operation.clone(),
        is_declared: false,
    })
}

/// Each file's full name by its repository and path, so a fact naming a
/// file by path alone lands on the same node as its definitions.
struct FileIndex {
    by_path: BTreeMap<(String, String), String>,
}

impl FileIndex {
    fn of(definitions: &[(String, String)]) -> Self {
        let mut by_path = BTreeMap::new();
        for (_, file) in definitions {
            let Some((repository, rest)) = file.split_once(':') else {
                continue;
            };
            let Some((_, path)) = rest.split_once(':') else {
                continue;
            };
            by_path.insert((repository.to_owned(), path.to_owned()), file.clone());
        }
        Self { by_path }
    }

    /// The file at `path` in `repository`, or the same path under
    /// `service` when no definition names it.
    fn find(&self, repository: &str, path: &str, service: &str) -> String {
        self.by_path
            .get(&(repository.to_owned(), path.to_owned()))
            .cloned()
            .unwrap_or_else(|| format!("{service}:{path}"))
    }
}

/// `name` with its service's part removed: `#web:api (code):src/a.ts`
/// becomes `#web:api:src/a.ts`. Inference names a service's documents and
/// its code apart; the map shows the service once.
fn without_part(name: &str) -> String {
    let Some((repository, rest)) = name.split_once(':') else {
        return name.to_owned();
    };
    let (service, tail) = match rest.split_once(':') {
        Some((service, tail)) => (service, Some(tail)),
        None => (rest, None),
    };
    let service = match service.rfind(" (") {
        Some(start) if service.ends_with(')') => &service[..start],
        _ => service,
    };
    match tail {
        Some(tail) => format!("{repository}:{service}:{tail}"),
        None => format!("{repository}:{service}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn a_services_code_part_is_folded_into_the_service() {
        let name = "#platform:api (code):src/a.ts::load";

        let folded = without_part(name);

        assert_eq!(folded, "#platform:api:src/a.ts::load");
    }

    #[test]
    fn a_plain_service_name_is_kept() {
        let folded = without_part("#platform:api");

        assert_eq!(folded, "#platform:api");
    }

    #[test]
    fn a_route_names_its_file_as_definitions_do() {
        let files = FileIndex::of(&[(
            "#platform:api:src/routes.ts".to_owned(),
            "#platform:api:src/routes.ts".to_owned(),
        )]);

        let found = route(
            &row(&["#platform:api", "GET", "/v1/{}", "src/routes.ts", "3"]),
            &files,
        );

        assert_eq!(
            found,
            Some(Route {
                service: "#platform:api".to_owned(),
                operation: "GET /v1/{}".to_owned(),
                file: "#platform:api:src/routes.ts".to_owned(),
                function: None,
            })
        );
    }

    #[test]
    fn a_call_from_a_function_names_the_function_in_its_file() {
        let files = FileIndex::of(&[(
            "#web:app:pay.ts::pay".to_owned(),
            "#web:app:pay.ts".to_owned(),
        )]);
        let link = InferredLink {
            repository: "#web".to_owned(),
            location: "pay.ts::pay".to_owned(),
            operation: "POST /charges".to_owned(),
            service: Some("#api:billing".to_owned()),
        };

        let found = call(&link, &files);

        assert_eq!(
            found.and_then(|call| call.function),
            Some("#web:app:pay.ts::pay".to_owned())
        );
    }

    fn pair(first: &str, second: &str) -> (String, String) {
        (first.to_owned(), second.to_owned())
    }

    #[test]
    fn a_called_name_is_the_one_function_with_that_name() {
        let named = [pair("#web:app:b.ts::fetch", "fetch")];

        let found = function_calls(&[pair("#web:app:a.ts::load", "fetch")], &named);

        assert_eq!(found, [pair("#web:app:a.ts::load", "#web:app:b.ts::fetch")]);
    }

    #[test]
    fn a_shared_name_is_the_one_in_the_callers_file() {
        let named = [
            pair("#web:app:a.ts::fetch", "fetch"),
            pair("#web:app:b.ts::fetch", "fetch"),
        ];

        let found = function_calls(&[pair("#web:app:a.ts::load", "fetch")], &named);

        assert_eq!(found, [pair("#web:app:a.ts::load", "#web:app:a.ts::fetch")]);
    }

    #[test]
    fn a_shared_name_with_no_way_to_choose_is_left_out() {
        let named = [
            pair("#web:app:b.ts::fetch", "fetch"),
            pair("#web:app:c.ts::fetch", "fetch"),
        ];

        let found = function_calls(&[pair("#web:app:a.ts::load", "fetch")], &named);

        assert_eq!(found, []);
    }

    #[test]
    fn a_name_in_another_repository_is_not_matched() {
        let named = [pair("#api:core:b.go::fetch", "fetch")];

        let found = function_calls(&[pair("#web:app:a.ts::load", "fetch")], &named);

        assert_eq!(found, []);
    }

    fn declared_operation(address: &str, code: &str, is_client: bool) -> DeclaredOperation {
        DeclaredOperation {
            address: address.to_owned(),
            code: code.to_owned(),
            is_client,
        }
    }

    #[test]
    fn a_declared_operation_is_handled_by_the_function_it_is() {
        let operations = [declared_operation(
            "#jobs:services.serverless.execute_action",
            "tools.py:execute_action",
            false,
        )];

        let declared = Declared::of(&operations, &[], &FileIndex::of(&[]));

        assert_eq!(
            declared.routes,
            [Route {
                service: "#jobs:serverless".to_owned(),
                operation: "execute_action".to_owned(),
                file: "#jobs:serverless:tools.py".to_owned(),
                function: Some("#jobs:serverless:tools.py::execute_action".to_owned()),
            }]
        );
    }

    #[test]
    fn a_declared_link_is_a_call_from_the_clients_function() {
        let operations = [declared_operation(
            "#api:services.worker.execute_action",
            "client/execute.go:ExecuteAction.Invoke",
            true,
        )];
        let links = [
            "#api:services.worker.execute_action -> #jobs:services.serverless.execute_action"
                .to_owned(),
        ];

        let declared = Declared::of(&operations, &links, &FileIndex::of(&[]));

        assert_eq!(
            declared.calls,
            [Call {
                file: "#api:worker:client/execute.go".to_owned(),
                function: Some("#api:worker:client/execute.go::ExecuteAction.Invoke".to_owned()),
                service: "#jobs:serverless".to_owned(),
                operation: "execute_action".to_owned(),
                is_declared: true,
            }]
        );
    }

    #[test]
    fn a_call_to_no_known_service_is_left_out() {
        let link = InferredLink {
            repository: "#web".to_owned(),
            location: "pay.ts".to_owned(),
            operation: "POST /charges".to_owned(),
            service: None,
        };

        let found = call(&link, &FileIndex::of(&[]));

        assert_eq!(found, None);
    }
}
