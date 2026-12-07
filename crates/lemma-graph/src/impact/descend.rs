//! Following a symbol's callees down and out of its repository: from the
//! functions known to be reached going down (the symbol, and what it calls
//! there), to the operations their code calls, to the code serving those
//! operations in other repositories, and on down through what that code
//! calls.
//!
//! The mirror of [`super::trace_links`], which climbs from a function to the
//! code calling it. Below a route's handler, calls are followed by name, as
//! there: only names few functions define and few mention, within one
//! language.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{
    Affected, Call, Given, Handler, Link, LinkKind, MAX_DEFINITIONS, Node, Repository, Route,
    Start, Tracing, function_node, given_indices, language,
};
use crate::functions::{Functions, Kind};

/// How many calls deep a descent follows by name in a repository it entered
/// through an operation: far enough to reach what a handler delegates to,
/// short of everything the repository holds.
const MAX_DESCENT_HOPS: usize = 3;

/// How many functions a descent reaches in one repository it entered.
const MAX_DESCENT_FUNCTIONS: usize = 60;

/// What a descent reads of the system.
pub struct Descending<'a> {
    /// The routes services serve, declared operations' among them.
    pub routes: &'a [Route],
    /// Every call the system's code makes to an operation.
    pub calls: &'a [Call],
    /// The service serving each operation.
    pub services: &'a BTreeMap<String, String>,
    /// How many operations to cross: 1 stops at the code serving the
    /// operations the start calls.
    pub across: usize,
}

/// Functions a descent has reached in one repository, and how.
enum Entry {
    /// Given by whoever asked.
    Given(Vec<Given>),
    /// The handlers of a route the descent crossed, by index.
    Handlers(Vec<usize>),
}

/// A repository a descent is to walk down from.
struct Pending {
    repository: String,
    entry: Entry,
    /// How many operations crossed to get here.
    hops: usize,
}

/// The links a descent from `start`, functions in the first repository,
/// follows: calls from code to operations, operations to the code serving
/// them, and calls by name below that code.
pub fn descend_links(
    tracing: &mut Tracing,
    start: &Start,
    functions: &mut dyn FnMut(&str) -> Functions,
    descending: &Descending<'_>,
) -> Vec<Link> {
    let Start::Reached {
        repository: first,
        functions: given,
    } = start
    else {
        return Vec::new();
    };
    let calls_by = calls_by_caller(descending.calls);
    let mut links = BTreeSet::new();
    let mut crossed: BTreeSet<String> = BTreeSet::new();
    let mut pending = VecDeque::from([Pending {
        repository: first.clone(),
        entry: Entry::Given(given.clone()),
        hops: 0,
    }]);
    while let Some(next) = pending.pop_front() {
        let repository = read(tracing, &next.repository, functions, descending.routes);
        let reached = match &next.entry {
            Entry::Given(list) => given_indices(&repository.functions, list),
            Entry::Handlers(handlers) => {
                walk_down(repository, handlers, &next.repository, first, &mut links)
            }
        };
        let place = Place {
            repository,
            name: &next.repository,
            first,
        };
        let called = record_calls(&place, &reached, &calls_by, descending, &mut links);
        let to_cross: Vec<String> = called
            .into_iter()
            .filter(|_| next.hops < descending.across)
            .filter(|operation| crossed.insert(operation.clone()))
            .collect();
        for operation in to_cross {
            let routes = descending
                .routes
                .iter()
                .filter(|route| route.operation == operation);
            for route in routes {
                let crossing = Crossing {
                    route,
                    operation: operation_node(&operation, descending),
                    first,
                };
                let entered = cross(tracing, &crossing, functions, descending, &mut links);
                pending.extend(entered.map(|entry| Pending {
                    repository: route.repository.clone(),
                    entry,
                    hops: next.hops + 1,
                }));
            }
        }
    }
    links.into_iter().collect()
}

/// A repository's functions, read once per trace and kept.
fn read<'t>(
    tracing: &'t mut Tracing,
    name: &str,
    functions: &mut dyn FnMut(&str) -> Functions,
    routes: &[Route],
) -> &'t Repository {
    tracing
        .repositories
        .entry(name.to_owned())
        .or_insert_with(|| Repository::read(functions(name), routes, name))
}

/// A repository being walked, as nodes name its functions.
struct Place<'a> {
    repository: &'a Repository,
    name: &'a str,
    /// The first repository, whose functions keep the ids the asker's
    /// graph gave them.
    first: &'a str,
}

impl Place<'_> {
    fn node(&self, index: usize) -> Node {
        node_of(&self.repository.functions, self.name, self.first, index)
    }
}

fn node_of(functions: &Functions, repository: &str, first: &str, index: usize) -> Node {
    if repository == first {
        return function_node(functions, index);
    }
    Node::Code {
        repository: repository.to_owned(),
        file: functions.file_text(index).to_owned(),
        line: functions.lines(index).0,
        name: functions.qualified_text(index).to_owned(),
        kind: functions.kind(index).as_str().to_owned(),
    }
}

/// From `handlers`, the functions they call by name, a few calls deep, as
/// links; returns the handlers and everything reached.
fn walk_down(
    repository: &Repository,
    handlers: &[usize],
    name: &str,
    first: &str,
    links: &mut BTreeSet<Link>,
) -> Vec<usize> {
    let functions = &repository.functions;
    let mut reached: Vec<usize> = handlers.to_vec();
    let mut frontier = handlers.to_vec();
    for _ in 0..MAX_DESCENT_HOPS {
        let mut next = Vec::new();
        for &caller in &frontier {
            let room = MAX_DESCENT_FUNCTIONS.saturating_sub(reached.len());
            let callees: Vec<usize> = callees_of(repository, caller)
                .into_iter()
                .filter(|callee| !reached.contains(callee))
                .take(room)
                .collect();
            links.extend(callees.iter().map(|callee| Link {
                user: node_of(functions, name, first, caller),
                used: node_of(functions, name, first, *callee),
                kind: LinkKind::Name,
            }));
            reached.extend(&callees);
            next.extend(callees);
        }
        frontier = next;
    }
    reached
}

/// The functions and methods `caller`'s body names, in its language and
/// not itself: by a name a walk may follow, or by one defined in its own
/// file, which a definition there shadows wherever else it is defined.
/// Constants and other values a body names are what it reads, not what it
/// calls; a destructuring is what binds the functions it names.
fn callees_of(repository: &Repository, caller: usize) -> Vec<usize> {
    let functions = &repository.functions;
    let own = functions.callable_names(caller);
    let file = functions.file(caller);
    let language_of_caller = language(functions.file_text(caller));
    let mut callees: Vec<usize> = functions
        .mentions(caller)
        .iter()
        .filter(|name| !own.contains(name))
        .flat_map(|name| {
            let definers = repository
                .names
                .definers(*name)
                .iter()
                .map(|index| *index as usize);
            let is_followable = repository.names.is_followable(*name);
            definers.filter(move |callee| is_followable || functions.file(*callee) == file)
        })
        .filter(|callee| {
            *callee != caller && language(functions.file_text(*callee)) == language_of_caller
        })
        .filter(|callee| {
            matches!(
                functions.kind(*callee),
                Kind::Function | Kind::Method | Kind::Destructuring
            )
        })
        .collect();
    callees.sort_unstable();
    callees.dedup();
    callees
}

/// Every call, by the repository, file and function making it (`None` for
/// a file's top-level code).
type CallsByCaller<'a> = BTreeMap<(&'a str, &'a str, Option<&'a str>), Vec<&'a Call>>;

fn calls_by_caller(calls: &[Call]) -> CallsByCaller<'_> {
    let mut by_caller: CallsByCaller<'_> = BTreeMap::new();
    for call in calls {
        let key = (
            call.repository.as_str(),
            call.file.as_str(),
            call.function.as_deref(),
        );
        by_caller.entry(key).or_default().push(call);
    }
    by_caller
}

/// Links each reached function to the operations its code calls; returns
/// those operations, in the order first called.
fn record_calls(
    place: &Place<'_>,
    reached: &[usize],
    calls_by: &CallsByCaller<'_>,
    descending: &Descending<'_>,
    links: &mut BTreeSet<Link>,
) -> Vec<String> {
    let functions = &place.repository.functions;
    let mut called = Vec::new();
    for &index in reached {
        let function = match functions.kind(index) {
            Kind::TopLevel => None,
            _ => Some(functions.qualified_text(index)),
        };
        let key = (place.name, functions.file_text(index), function);
        for call in calls_by.get(&key).into_iter().flatten() {
            links.insert(Link {
                user: place.node(index),
                used: Node::Affected(operation_node(&call.operation, descending)),
                kind: LinkKind::Call,
            });
            if !called.contains(&call.operation) {
                called.push(call.operation.clone());
            }
        }
    }
    called
}

fn operation_node(operation: &str, descending: &Descending<'_>) -> Affected {
    let service = descending
        .services
        .get(operation)
        .cloned()
        .or_else(|| {
            descending
                .routes
                .iter()
                .find(|route| route.operation == operation)
                .map(|route| route.service.clone())
        })
        .unwrap_or_default();
    Affected::Operation {
        service,
        operation: operation.to_owned(),
    }
}

/// A route a descent crosses into, from the operation it serves.
struct Crossing<'a> {
    route: &'a Route,
    operation: Affected,
    first: &'a str,
}

/// Links the operation to the code serving it, and returns where the
/// descent goes on from: `None` when no handler is found.
fn cross(
    tracing: &mut Tracing,
    crossing: &Crossing<'_>,
    functions: &mut dyn FnMut(&str) -> Functions,
    descending: &Descending<'_>,
    links: &mut BTreeSet<Link>,
) -> Option<Entry> {
    let route = crossing.route;
    let provider = read(tracing, &route.repository, functions, descending.routes);
    let handlers = handlers_of(provider, route);
    for &handler in &handlers {
        links.insert(Link {
            user: Node::Affected(crossing.operation.clone()),
            used: node_of(
                &provider.functions,
                &route.repository,
                crossing.first,
                handler,
            ),
            kind: LinkKind::Route,
        });
    }
    (!handlers.is_empty()).then_some(Entry::Handlers(handlers))
}

/// The functions serving `route` in `repository`, found as a climb finds
/// the handler it reaches, without needing to have reached it.
fn handlers_of(repository: &Repository, route: &Route) -> Vec<usize> {
    let Some((_, handler)) = repository.routes.iter().find(|(candidate, _)| {
        candidate.file == route.file
            && candidate.line == route.line
            && candidate.operation == route.operation
    }) else {
        return Vec::new();
    };
    let functions = &repository.functions;
    let definers = |name: crate::functions::NameId| -> Vec<usize> {
        let found = repository.names.definers(name);
        if found.len() > MAX_DEFINITIONS {
            return Vec::new();
        }
        found.iter().map(|index| *index as usize).collect()
    };
    match handler {
        Handler::Definition(index) | Handler::Enclosing(index) => vec![*index],
        Handler::Named(name) => definers(*name),
        Handler::Inline(mentions) => mentions.iter().flat_map(|name| definers(*name)).collect(),
        Handler::File(Some(file)) => (0..functions.len())
            .filter(|index| {
                functions.file(*index) == *file && functions.kind(*index) == Kind::TopLevel
            })
            .collect(),
        Handler::File(None) => Vec::new(),
        Handler::Members(members) => members.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::impact::Function;

    fn function(file: &str, name: &str, lines: (u32, u32), body: &str) -> Function {
        Function {
            file: file.to_owned(),
            name: name.rsplit('.').next().unwrap_or(name).to_owned(),
            qualified_name: name.to_owned(),
            kind: "function".to_owned(),
            lines,
            mentions: crate::impact::identifiers(body),
            binds: Vec::new(),
        }
    }

    /// `web`'s `pay` calls `POST /charges`, which `billing` serves with
    /// `Charges.create`, which calls `ledger.record`.
    fn system(repository: &str) -> Vec<Function> {
        match repository {
            "#web" => vec![function("src/pay.ts", "pay", (1, 5), "fetch('/charges')")],
            "#billing" => vec![
                function(
                    "api/routes.go",
                    "Routes",
                    (1, 4),
                    "r.Post(\"/charges\", Create)",
                ),
                function("api/charges.go", "Create", (1, 9), "record(amount)"),
                function("api/ledger.go", "record", (1, 3), "save()"),
            ],
            _ => Vec::new(),
        }
    }

    fn charges_route() -> Route {
        Route {
            repository: "#billing".to_owned(),
            operation: "POST /charges".to_owned(),
            service: "#billing:api".to_owned(),
            file: "api/routes.go".to_owned(),
            line: 2,
            handler_names: vec!["Create".to_owned()],
            template: None,
            source: Arc::from(""),
            inline_mentions: None,
            passed_to_helper: false,
            implementation: None,
        }
    }

    fn pay_call() -> Call {
        Call {
            repository: "#web".to_owned(),
            file: "src/pay.ts".to_owned(),
            function: Some("pay".to_owned()),
            operation: "POST /charges".to_owned(),
        }
    }

    fn descend(routes: &[Route], calls: &[Call], across: usize) -> Vec<Link> {
        let services = BTreeMap::new();
        let descending = Descending {
            routes,
            calls,
            services: &services,
            across,
        };
        let start = Start::Reached {
            repository: "#web".to_owned(),
            functions: vec![Given {
                file: "src/pay.ts".to_owned(),
                line: 1,
                name: "pay".to_owned(),
            }],
        };
        let mut read = |name: &str| Functions::from_functions(&system(name));
        descend_links(&mut Tracing::default(), &start, &mut read, &descending)
    }

    fn label(node: &Node) -> String {
        match node {
            Node::Function { name, .. } => name.clone(),
            Node::Code {
                repository, name, ..
            } => format!("{repository}:{name}"),
            Node::Affected(Affected::Operation { operation, .. }) => operation.clone(),
            Node::Affected(Affected::Caller { location, .. }) => location.clone(),
        }
    }

    fn pairs(links: &[Link]) -> Vec<(String, String, &'static str)> {
        links
            .iter()
            .map(|link| (label(&link.user), label(&link.used), link.kind.as_str()))
            .collect()
    }

    #[test]
    fn a_descent_crosses_an_operation_to_its_handler_and_on_by_name() {
        let links = descend(&[charges_route()], &[pay_call()], 1);

        assert_eq!(
            pairs(&links),
            [
                ("pay".to_owned(), "POST /charges".to_owned(), "call"),
                (
                    "POST /charges".to_owned(),
                    "#billing:Create".to_owned(),
                    "route"
                ),
                (
                    "#billing:Create".to_owned(),
                    "#billing:record".to_owned(),
                    "name"
                ),
            ]
        );
    }

    #[test]
    fn a_descent_stops_at_the_operation_it_may_not_cross() {
        let links = descend(&[charges_route()], &[pay_call()], 0);

        assert_eq!(
            pairs(&links),
            [("pay".to_owned(), "POST /charges".to_owned(), "call")]
        );
    }

    #[test]
    fn a_handler_bound_in_its_own_file_is_followed_though_others_share_its_name() {
        let destructuring = Function {
            kind: "destructuring".to_owned(),
            binds: vec!["def".to_owned(), "handler".to_owned()],
            ..function("api/charges.ts", "def", (1, 5), "createRoute(charge)")
        };
        let elsewhere = |file: &str| function(file, "handler", (1, 2), "");
        let functions = vec![
            destructuring,
            function(
                "api/charges.ts",
                "Route",
                (6, 6),
                "router.openapi(def, handler)",
            ),
            function("api/charge.ts", "charge", (1, 3), "save()"),
            elsewhere("api/a.ts"),
            elsewhere("api/b.ts"),
            elsewhere("api/c.ts"),
            elsewhere("api/d.ts"),
        ];
        let repository = Repository::read(Functions::from_functions(&functions), &[], "#billing");
        let mut links = BTreeSet::new();

        let reached = walk_down(&repository, &[1], "#billing", "#web", &mut links);

        let names: Vec<&str> = reached
            .iter()
            .map(|index| repository.functions.qualified_text(*index))
            .collect();
        assert_eq!(names, ["Route", "def", "charge"]);
    }

    #[test]
    fn a_declared_operation_implemented_by_a_class_is_served_by_its_methods() {
        let route = Route {
            implementation: Some("Ledger".to_owned()),
            file: "api/ledger.go".to_owned(),
            line: 0,
            handler_names: Vec::new(),
            ..charges_route()
        };
        let functions = vec![
            function("api/ledger.go", "Ledger.record", (2, 4), ""),
            function("api/ledger.go", "Ledger.balance", (5, 7), ""),
            function("api/ledger.go", "Other.record", (8, 9), ""),
        ];
        let repository = Repository::read(
            Functions::from_functions(&functions),
            std::slice::from_ref(&route),
            "#billing",
        );

        let handlers = handlers_of(&repository, &route);

        let names: Vec<&str> = handlers
            .iter()
            .map(|index| repository.functions.qualified_text(*index))
            .collect();
        assert_eq!(names, ["Ledger.record", "Ledger.balance"]);
    }

    #[test]
    fn a_class_given_to_start_from_is_its_methods() {
        let functions = Functions::from_functions(&[
            function("api/ledger.py", "Ledger.record", (3, 4), ""),
            function("api/ledger.py", "record", (9, 10), ""),
        ]);
        let given = [Given {
            file: "api/ledger.py".to_owned(),
            line: 1,
            name: "Ledger".to_owned(),
        }];

        let found = super::super::given_indices(&functions, &given);

        assert_eq!(found, [0]);
    }

    #[test]
    fn a_declared_operation_is_served_by_its_implementation() {
        let declared = Route {
            implementation: Some("record".to_owned()),
            file: "api/ledger.go".to_owned(),
            line: 0,
            handler_names: Vec::new(),
            ..charges_route()
        };

        let links = descend(&[declared], &[pay_call()], 1);

        assert_eq!(
            pairs(&links)[1],
            (
                "POST /charges".to_owned(),
                "#billing:record".to_owned(),
                "route"
            )
        );
    }
}
