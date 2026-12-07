//! What a broken link affects further up: the operations whose handlers
//! reach the failing call, and the code in other repositories that calls
//! those operations, and so on.
//!
//! The call graph is read by name: a function calls another if its body
//! mentions the other's name. That is an approximation, so a trace is
//! reported as impact, never as a new problem. Names defined by several
//! functions in a repository are not followed, since a mention cannot say
//! which one is meant. Language servers can make this precise later.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use crate::functions::{Functions, Kind, NameId};
use crate::handlers::{Definition, Lookup, RouteSite, helper_called_at, resolve};

mod descend;

pub use descend::{Descending, descend_links};

/// A function or method in a repository, with the names its body mentions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    /// The file it is in, relative to the repository root.
    pub file: String,
    /// Its name, such as `execute`.
    pub name: String,
    /// Its name prefixed by its containers, such as `Tools.execute`.
    pub qualified_name: String,
    /// What it is: `function`, `method`, `constant` or `variable`; empty
    /// for a file's top-level code.
    pub kind: String,
    /// Its first and last lines, counting from 1.
    pub lines: (u32, u32),
    /// Every identifier its body mentions.
    pub mentions: BTreeSet<String>,
    /// Names its code binds without being definitions of their own, such
    /// as a file's top-level destructuring (`const { handler } = make()`):
    /// code mentioning them reaches it.
    pub binds: Vec<String>,
}

/// A route a service serves, where it is declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// The repository.
    pub repository: String,
    /// The operation, as `METHOD /path`.
    pub operation: String,
    /// The service's name in findings.
    pub service: String,
    /// The file declaring it.
    pub file: String,
    /// The line declaring it, counting from 1.
    pub line: u32,
    /// The names that line gives its handler, most likely first (see
    /// [`crate::handlers::handler_names`]).
    pub handler_names: Vec<String>,
    /// The path literal as written on that line, if there is one.
    pub template: Option<String>,
    /// The declaring file's text, to find the handler the way exports do.
    pub source: Arc<str>,
    /// For a handler written inline (`r.HandleFunc("/x", func(w, r) {...})`),
    /// the identifiers its code mentions.
    pub inline_mentions: Option<BTreeSet<String>>,
    /// Whether the line passes the route's path to a helper that registers
    /// it (`registerExecute(router, '/v1/execute')`) rather than declaring
    /// it: the helper is its handler.
    pub passed_to_helper: bool,
    /// The definition serving it when a description names one, by its
    /// qualified name: a declared operation's implementation.
    pub implementation: Option<String>,
}

/// A call from code to an operation, found by inference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// The calling repository.
    pub repository: String,
    /// The file the call is in.
    pub file: String,
    /// The calling function's qualified name, if the call is in one.
    pub function: Option<String>,
    /// The operation called, as `METHOD /path`.
    pub operation: String,
}

/// Where a trace starts: names in one repository whose callers are wanted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seed {
    /// The repository.
    pub repository: String,
    /// The names to look for.
    pub names: Vec<String>,
}

/// One thing a broken link affects.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Affected {
    /// An operation whose handler reaches the break.
    Operation {
        /// The service serving it.
        service: String,
        /// `METHOD /path`.
        operation: String,
    },
    /// Code in another repository that calls an affected operation.
    Caller {
        /// The repository.
        repository: String,
        /// `file::Function`, or the file for a call outside functions.
        location: String,
        /// The operation it calls.
        operation: String,
    },
}

/// How many operations deep a trace follows calls across repositories.
const MAX_OPERATION_HOPS: usize = 4;
/// How many calls deep a trace follows within one repository.
const MAX_FUNCTION_HOPS: usize = 16;
/// Names defined by more functions than this in a repository are not
/// followed.
const MAX_DEFINITIONS: usize = 3;
/// Names mentioned by more functions than this in a repository are not
/// followed: reaching something through a utility everything uses is no
/// evidence.
const MAX_MENTIONS: usize = 40;

/// Where a trace starts in its first repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// Callers of these names, found by name.
    Names(Seed),
    /// These functions, already known to reach what is traced, such as
    /// from a language server. Their callers are followed on by name, to
    /// the handlers of routes.
    Reached {
        /// The repository.
        repository: String,
        /// The functions.
        functions: Vec<Given>,
    },
}

/// A definition a trace starts from, as its asker knows it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Given {
    /// The file, relative to the repository root.
    pub file: String,
    /// Its first line, counting from 1.
    pub line: u32,
    /// Its qualified name: a class's, when a class is given, which a trace
    /// reads as its methods.
    pub name: String,
}

/// The functions `given` names: each one starting at its line, or, where
/// none does (a class, which tracing does not read as a function), the
/// methods of the class with its name in its file.
fn given_indices(functions: &Functions, given: &[Given]) -> Vec<usize> {
    let mut found = Vec::new();
    for definition in given {
        let Some(file) = functions.lookup(&definition.file) else {
            continue;
        };
        let in_file = |index: &usize| functions.file(*index) == file;
        let at_line: Vec<usize> = (0..functions.len())
            .filter(in_file)
            .filter(|index| functions.lines(*index).0 == definition.line)
            .collect();
        if at_line.is_empty() {
            found.extend(members_of(functions, file, &definition.name));
        }
        found.extend(at_line);
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// The methods of the class `class` in `file`.
fn members_of(functions: &Functions, file: NameId, class: &str) -> Vec<usize> {
    let prefix = format!("{class}.");
    (0..functions.len())
        .filter(|index| functions.file(*index) == file)
        .filter(|index| {
            functions
                .qualified_text(*index)
                .strip_prefix(&prefix)
                .is_some_and(|rest| !rest.contains('.'))
        })
        .collect()
}

/// A node a link joins: a function in the first repository, or something
/// affected.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Node {
    /// A function in the first repository.
    Function {
        /// The file, relative to the repository root.
        file: String,
        /// Its first line, counting from 1.
        line: u32,
        /// Its qualified name.
        name: String,
        /// What it is: `function`, `method`, `constant` or `variable`;
        /// empty for a file's top-level code.
        kind: String,
    },
    /// An affected operation or caller.
    Affected(Affected),
    /// A function in another repository, reached going down: a route's
    /// handler, or what it calls.
    Code {
        /// The repository.
        repository: String,
        /// The file, relative to the repository root.
        file: String,
        /// Its first line, counting from 1.
        line: u32,
        /// Its qualified name.
        name: String,
        /// What it is, as for [`Node::Function`].
        kind: String,
    },
}

/// One step of a trace: `user` uses `used`, directly or through calls
/// within its repository.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    /// The node that uses.
    pub user: Node,
    /// The node it uses.
    pub used: Node,
    /// How the link was found.
    pub kind: LinkKind,
}

/// How a trace link was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinkKind {
    /// An operation reaching the code that serves it, through its route.
    Route,
    /// Code calling an operation, read from the requests it sends.
    Call,
    /// One function reaching another by naming it in its body.
    Name,
    /// A function naming a method's type rather than the method: it may
    /// call another method of that type.
    Type,
}

impl LinkKind {
    /// Its name in output: `route`, `call`, `name` or `type`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Route => "route",
            Self::Call => "call",
            Self::Name => "name",
            Self::Type => "type",
        }
    }
}

/// Everything reachable from `seed`: affected operations and callers, each
/// with how many operations away from the break it is, nearest first.
/// `functions` gives a repository's functions, read on demand.
#[cfg(test)]
fn trace(
    seed: &Seed,
    functions: &mut dyn FnMut(&str) -> Functions,
    routes: &[Route],
    calls: &[Call],
) -> Vec<(usize, Affected)> {
    let mut tracing = Tracing::default();
    trace_links(
        &mut tracing,
        &Start::Names(seed.clone()),
        functions,
        routes,
        &mut known_calls(calls),
    )
    .0
}

/// Calls of operations a trace reaches, asked for a round at a time: the
/// operations of every route the round reached.
pub type CallsOf<'a> = dyn FnMut(&BTreeSet<String>) -> Vec<Call> + 'a;

/// Calls of operations from `calls`, all of which are known.
#[cfg(test)]
fn known_calls(calls: &[Call]) -> impl FnMut(&BTreeSet<String>) -> Vec<Call> + '_ {
    move |operations| {
        calls
            .iter()
            .filter(|call| operations.contains(&call.operation))
            .cloned()
            .collect()
    }
}

/// As [`trace`], from `start`, with the links between what it reaches:
/// operations to the handler (or caller) that reaches them, callers to the
/// operation they call, and, from reached functions, the calls from a
/// handler down to them.
pub fn trace_links(
    tracing: &mut Tracing,
    start: &Start,
    functions: &mut dyn FnMut(&str) -> Functions,
    routes: &[Route],
    calls: &mut CallsOf<'_>,
) -> (Vec<(usize, Affected)>, Vec<Link>) {
    let repositories = &mut tracing.repositories;
    let first = Step {
        start: start.clone(),
        hops: 0,
        via: None,
    };
    let mut tracer = Tracer {
        first: first.repository().to_owned(),
        ..Tracer::default()
    };
    tracer.pending.push_back(first);
    // A round walks every pending step, then asks for the calls of the
    // operations it reached at once; their callers are the next round.
    loop {
        while let Some(step) = tracer.pending.pop_front() {
            let name = step.repository().to_owned();
            let repository = repositories
                .entry(name.clone())
                .or_insert_with(|| Repository::read(functions(&name), routes, &name));
            tracer.walk(&step, repository);
        }
        if tracer.awaiting.is_empty() {
            break;
        }
        let awaiting = std::mem::take(&mut tracer.awaiting);
        let operations: BTreeSet<String> = awaiting
            .iter()
            .map(|reached| reached.name.clone())
            .collect();
        let found = calls(&operations);
        tracer.follow(&awaiting, &found);
    }
    tracer.finish()
}

/// An operation a round reached, waiting for its calls.
struct Awaiting {
    operation: Affected,
    /// Its name, `METHOD /path`.
    name: String,
    hops: usize,
}

/// What traces from several starts share: each repository's functions,
/// routes and name indexes, worked out once for all of them. A trace per
/// problem would otherwise index every repository again.
#[derive(Default)]
pub struct Tracing {
    repositories: BTreeMap<String, Repository>,
}

/// A repository's functions and routes, with each route's possible
/// handlers and the names its functions define and mention worked out
/// once.
struct Repository {
    functions: Functions,
    routes: Vec<(Route, Handler)>,
    names: NameIndex,
}

impl Repository {
    fn read(functions: Functions, routes: &[Route], name: &str) -> Self {
        let defined: BTreeSet<NameId> = (0..functions.len())
            .map(|index| functions.name(index))
            .collect();
        let routes: Vec<(Route, Handler)> = routes
            .iter()
            .filter(|route| route.repository == name)
            .map(|route| (route.clone(), Handler::of(route, &functions, &defined)))
            .collect();
        let mut names = NameIndex::of(&functions);
        names.registrations = registrations(&functions, &routes);
        Self {
            functions,
            routes,
            names,
        }
    }
}

/// Which function handles a route, once it is known what was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Handler {
    /// The definition the route's registration names, found as exports
    /// find it: a function, the constant holding a registration, or the
    /// file's top-level code.
    Definition(usize),
    /// A handler written inline: reached when its code mentions a reached
    /// function. Holds the mentions the repository's functions are
    /// reached by, sorted.
    Inline(Vec<NameId>),
    /// A registration (`r.POST("/x", h.execute)`): the function its line
    /// names after the path.
    Named(NameId),
    /// A route declared inside its handler (a file-based route): the
    /// function around its line.
    Enclosing(usize),
    /// A route outside functions: any function in its file, or the file's
    /// top-level code; `None` when no function is in the file.
    File(Option<NameId>),
    /// A declared operation implemented by a class: its methods.
    Members(Vec<usize>),
}

impl Handler {
    fn of(route: &Route, functions: &Functions, defined: &BTreeSet<NameId>) -> Self {
        if let Some(handler) = declared_implementation(route, functions) {
            return handler;
        }
        if let Some(mentions) = &route.inline_mentions {
            let mut known: Vec<NameId> = mentions
                .iter()
                .filter_map(|mention| functions.lookup(mention))
                .collect();
            known.sort_unstable();
            return Self::Inline(known);
        }
        if let Some(index) = resolved_handler(route, functions) {
            return Self::Definition(index);
        }
        let file = functions.lookup(&route.file);
        let enclosing = file.and_then(|file| {
            (0..functions.len()).find(|index| {
                let (first, last) = functions.lines(*index);
                functions.file(*index) == file && first <= route.line && route.line <= last
            })
        });
        let enclosing_name = enclosing.map(|index| functions.name(index));
        let named = route
            .handler_names
            .iter()
            .filter_map(|name| functions.lookup(name))
            .find(|name| defined.contains(name) && Some(*name) != enclosing_name);
        if let Some(name) = named {
            return Self::Named(name);
        }
        match enclosing {
            Some(index) => Self::Enclosing(index),
            None => Self::File(file),
        }
    }

    /// The reached function that handles the route, if one does.
    fn resolve(&self, functions: &Functions, walked: &Walked) -> Option<usize> {
        match self {
            Self::Definition(index) | Self::Enclosing(index) => {
                walked.is_reached[*index].then_some(*index)
            }
            Self::Inline(mentions) => walked.order.iter().copied().find(|index| {
                functions
                    .callable_names(*index)
                    .iter()
                    .any(|name| mentions.binary_search(name).is_ok())
            }),
            Self::Named(name) => walked
                .order
                .iter()
                .copied()
                .find(|index| functions.name(*index) == *name),
            Self::Members(members) => walked
                .order
                .iter()
                .copied()
                .find(|index| members.contains(index)),
            Self::File(file) => {
                let file = (*file)?;
                walked
                    .order
                    .iter()
                    .copied()
                    .find(|index| functions.file(*index) == file)
            }
        }
    }
}

/// The definition a description names as the route's implementation: a
/// function, or a class, which serves the route through its methods.
fn declared_implementation(route: &Route, functions: &Functions) -> Option<Handler> {
    let implementation = route.implementation.as_deref()?;
    let file = functions.lookup(&route.file)?;
    let function = (0..functions.len()).find(|index| {
        functions.file(*index) == file && functions.qualified_text(*index) == implementation
    });
    if let Some(index) = function {
        return Some(Handler::Definition(index));
    }
    let members = members_of(functions, file, implementation);
    (!members.is_empty()).then_some(Handler::Members(members))
}

/// The definition a route's registration names, found with the resolver
/// exports use, over the functions the trace reads.
fn resolved_handler(route: &Route, functions: &Functions) -> Option<usize> {
    let template = route.template.as_deref()?;
    let definition = |index: usize| Definition {
        path: functions.file_text(index).to_owned(),
        qualified: functions.qualified_text(index).to_owned(),
        kind: functions.kind(index).as_str().to_owned(),
    };
    let unique = |name: &str, from: &str| {
        let name = functions.lookup(name)?;
        let mut named = (0..functions.len()).filter(|index| {
            functions.name(*index) == name
                && language(functions.file_text(*index)) == language(from)
        });
        let first = named.next()?;
        named.next().is_none().then(|| definition(first))
    };
    let enclosing = |file: &str, line: u32| {
        let file = functions.lookup(file)?;
        (0..functions.len())
            .filter(|index| {
                let (first, last) = functions.lines(*index);
                functions.file(*index) == file
                    && functions.kind(*index) != Kind::TopLevel
                    && first <= line
                    && line <= last
            })
            .min_by_key(|index| {
                let (first, last) = functions.lines(*index);
                last - first
            })
            .map(definition)
    };
    let lookup = Lookup {
        unique: &unique,
        enclosing: &enclosing,
    };
    let site = RouteSite {
        file: &route.file,
        text: &route.source,
        line: route.line,
        template,
    };
    let (path, symbol) = if route.passed_to_helper {
        let helper = helper_called_at(&site, &lookup)?;
        (Some(helper.path), Some(helper.qualified))
    } else {
        resolve(&site, &lookup)
    };
    let path = functions.lookup(&path?)?;
    (0..functions.len()).find(|index| {
        functions.file(*index) == path
            && match &symbol {
                Some(symbol) => functions.qualified_text(*index) == symbol,
                None => functions.kind(*index) == Kind::TopLevel,
            }
    })
}

/// A route whose handler a walk reached.
struct Handled<'a> {
    route: &'a Route,
    handler: usize,
    functions: &'a Functions,
    walked: &'a Walked,
}

/// What a trace has found so far, and where it has yet to look.
#[derive(Default)]
struct Tracer {
    /// The repository the trace started in, whose functions are named as
    /// its own.
    first: String,
    /// Traced breadth first, so the first distance recorded is the shortest.
    affected: BTreeMap<Affected, usize>,
    links: BTreeSet<Link>,
    seen_operations: BTreeSet<String>,
    pending: VecDeque<Step>,
    /// Operations this round reached, whose callers come next.
    awaiting: Vec<Awaiting>,
}

impl Tracer {
    /// Walks from `step` in `repository`, visiting each route whose handler
    /// it reaches.
    fn walk(&mut self, step: &Step, repository: &Repository) {
        let walked = step.walk(&repository.functions, &repository.names);
        for (route, handler) in &repository.routes {
            if let Some(found) = handler.resolve(&repository.functions, &walked) {
                let handled = Handled {
                    route,
                    handler: found,
                    functions: &repository.functions,
                    walked: &walked,
                };
                self.visit(step, &handled);
            }
        }
    }

    /// Records a route whose handler was reached, and sets its operation
    /// aside for the round's calls to be asked for.
    fn visit(&mut self, step: &Step, handled: &Handled<'_>) {
        let route = handled.route;
        let operation = Affected::Operation {
            service: route.service.clone(),
            operation: route.operation.clone(),
        };
        self.affected.entry(operation.clone()).or_insert(step.hops);
        let used = if let Some(caller) = &step.via {
            self.chain_to_caller(step.repository(), caller, handled)
        } else {
            self.chain_in_first(handled)
        };
        self.links.insert(Link {
            user: Node::Affected(operation.clone()),
            used,
            kind: LinkKind::Route,
        });
        if step.hops >= MAX_OPERATION_HOPS || !self.seen_operations.insert(route.operation.clone())
        {
            return;
        }
        self.awaiting.push(Awaiting {
            operation,
            name: route.operation.clone(),
            hops: step.hops,
        });
    }

    /// Records the functions between a reached handler and the function the
    /// trace started from, and returns the handler's node.
    fn chain_in_first(&mut self, handled: &Handled<'_>) -> Node {
        let functions = handled.functions;
        let node = |index: usize| function_node(functions, index);
        self.links
            .extend(handled.walked.chain(handled.handler, &node));
        function_node(functions, handled.handler)
    }

    /// Records the functions between a reached handler and `caller`, the
    /// function in `repository` a walk started from, and returns the
    /// handler's node. They are kept, as they are in the first repository:
    /// without them a route many calls away would sit as near the caller as
    /// its own handler.
    fn chain_to_caller(
        &mut self,
        repository: &str,
        caller: &Affected,
        handled: &Handled<'_>,
    ) -> Node {
        let walked = handled.walked;
        let first = &self.first;
        // The functions the walk started from stand for the caller.
        let node = |index: usize| {
            if walked.given.contains(&index) {
                return Node::Affected(caller.clone());
            }
            node_in(handled.functions, repository, first, index)
        };
        self.links.extend(walked.chain(handled.handler, &node));
        // A function reached through a name several functions share does
        // not know which it came from; it mentions the caller's name.
        let end = walked.chain_end(handled.handler);
        if !walked.given.contains(&end) {
            self.links.insert(Link {
                user: node(end),
                used: Node::Affected(caller.clone()),
                kind: LinkKind::Name,
            });
        }
        node(handled.handler)
    }

    /// Records the callers among `calls` of the operations a round reached,
    /// and queues each to be walked from.
    fn follow(&mut self, awaiting: &[Awaiting], calls: &[Call]) {
        for reached in awaiting {
            for call in calls.iter().filter(|call| call.operation == reached.name) {
                let caller = caller(call);
                self.affected
                    .entry(caller.clone())
                    .or_insert(reached.hops + 1);
                self.links.insert(Link {
                    user: Node::Affected(caller.clone()),
                    used: Node::Affected(reached.operation.clone()),
                    kind: LinkKind::Call,
                });
                self.pending.push_back(Step {
                    start: Start::Names(call_seed(call)),
                    hops: reached.hops + 1,
                    via: Some(caller),
                });
            }
        }
    }

    fn finish(self) -> (Vec<(usize, Affected)>, Vec<Link>) {
        let mut nearest: Vec<(usize, Affected)> = self
            .affected
            .into_iter()
            .map(|(item, distance)| (distance, item))
            .collect();
        nearest.sort();
        (nearest, self.links.into_iter().collect())
    }
}

fn function_node(functions: &Functions, index: usize) -> Node {
    Node::Function {
        file: functions.file_text(index).to_owned(),
        line: functions.lines(index).0,
        name: functions.qualified_text(index).to_owned(),
        kind: functions.kind(index).as_str().to_owned(),
    }
}

/// The function at `index` of `repository`'s `functions`: as the first
/// repository's functions are named, or as code elsewhere.
fn node_in(functions: &Functions, repository: &str, first: &str, index: usize) -> Node {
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

/// A repository to look for routes in, and how it was reached.
struct Step {
    start: Start,
    hops: usize,
    /// The caller in this repository that led here, after the first.
    via: Option<Affected>,
}

impl Step {
    fn repository(&self) -> &str {
        match &self.start {
            Start::Names(seed) => &seed.repository,
            Start::Reached { repository, .. } => repository,
        }
    }

    fn walk(&self, functions: &Functions, lookup: &NameIndex) -> Walked {
        match &self.start {
            Start::Names(seed) => {
                // A name no function mentions or defines has no callers.
                let named: Vec<NameId> = seed
                    .names
                    .iter()
                    .filter_map(|name| functions.lookup(name))
                    .collect();
                // Functions named by the seed are reached themselves, and a
                // name only one of them has comes from it, so a chain from a
                // handler runs back to the function the trace came in by.
                let reached: Vec<usize> = (0..functions.len())
                    .filter(|index| named.contains(&functions.name(*index)))
                    .collect();
                let seeds = named
                    .iter()
                    .map(|name| (*name, only_one_named(functions, &reached, *name)))
                    .collect();
                Walked::from_names(functions, lookup, seeds, reached)
            }
            Start::Reached {
                functions: given, ..
            } => {
                let given = given_indices(functions, given);
                // The walk that found them may stop short of a route's
                // handler (a constructor registered for a method's type), so
                // it goes on by name from them.
                let reached: Vec<(usize, Option<usize>)> =
                    given.iter().map(|index| (*index, None)).collect();
                let seeds = next_names(functions, &reached, lookup, &BTreeSet::new())
                    .into_iter()
                    .collect();
                Walked::from_names(functions, lookup, seeds, given)
            }
        }
    }
}

/// The one function among `candidates` named `name`; `None` when several are.
fn only_one_named(functions: &Functions, candidates: &[usize], name: NameId) -> Option<usize> {
    let mut named = candidates
        .iter()
        .copied()
        .filter(|index| functions.name(*index) == name);
    let first = named.next()?;
    named.next().is_none().then_some(first)
}

/// The functions a walk reached, in order, each with the reached function
/// it calls that led to it.
struct Walked {
    order: Vec<usize>,
    is_reached: Vec<bool>,
    /// The function each reached one was reached through: the one it calls.
    callee: BTreeMap<usize, usize>,
    /// Functions reached before walking, which a chain stops at.
    given: BTreeSet<usize>,
    /// Functions reached by naming the type of the function they were
    /// reached through, not the function itself.
    through_type: BTreeSet<usize>,
}

/// A function a walk reaches: its index, the function it was reached
/// through, and whether through that function's type.
type Reached = (usize, Option<usize>, bool);

impl Walked {
    /// Walks upwards from `seeds` (names, each with the function it came
    /// from), after the `given` functions, which are reached already.
    fn from_names(
        functions: &Functions,
        names: &NameIndex,
        seeds: Vec<(NameId, Option<usize>)>,
        given: Vec<usize>,
    ) -> Self {
        let mut walked = Self {
            order: Vec::new(),
            is_reached: vec![false; functions.len()],
            callee: BTreeMap::new(),
            given: given.iter().copied().collect(),
            through_type: BTreeSet::new(),
        };
        for index in given {
            walked.add(index, None, false);
        }
        // Ids follow their names' text, so these iterate as the names
        // would.
        let mut frontier: BTreeMap<NameId, Option<usize>> = BTreeMap::new();
        for (name, from) in seeds {
            frontier.entry(name).or_insert(from);
        }
        let mut followed: BTreeSet<NameId> = BTreeSet::new();
        for _ in 0..MAX_FUNCTION_HOPS {
            let next = walked.callers(functions, names, &frontier);
            if next.is_empty() {
                break;
            }
            followed.extend(frontier.keys().copied());
            let onward: Vec<(usize, Option<usize>)> = next
                .iter()
                .filter(|(index, _, _)| !names.registrations.contains(index))
                .map(|(index, from, _)| (*index, *from))
                .collect();
            let next_frontier = next_names(functions, &onward, names, &followed);
            for (index, from, through_type) in next {
                walked.add(index, from, through_type);
            }
            frontier = next_frontier;
        }
        walked
    }

    /// Functions not yet reached that mention a name in `frontier`, other
    /// than their own or their type's: each with the function the name came
    /// from, and whether the name was that function's type.
    fn callers(
        &self,
        functions: &Functions,
        names: &NameIndex,
        frontier: &BTreeMap<NameId, Option<usize>>,
    ) -> Vec<Reached> {
        // Only functions that mention a frontier name can be callers, and
        // the name index says which mention each name: reading it costs
        // one step per mention of a frontier name, where reading each
        // candidate's mentions cost one per name it mentions at all. The
        // sort keeps each function's names in the frontier's order, which
        // is the order of its own mentions, and takes the functions in
        // index order, as a scan of every function would.
        let mut mentioning: Vec<(usize, NameId, Option<usize>)> = frontier
            .iter()
            .flat_map(|(name, from)| {
                let mentioners = names.mentioners(*name).iter();
                mentioners.map(move |index| (*index as usize, *name, *from))
            })
            .filter(|(index, _, _)| !self.is_reached[*index])
            .collect();
        mentioning.sort_by_key(|(index, _, _)| *index);
        let mut found = Vec::new();
        for mentioned in mentioning.chunk_by(|one, other| one.0 == other.0) {
            let index = mentioned[0].0;
            let own = functions.callable_names(index);
            let file = functions.file_text(index);
            // A call by name stays within one language.
            let same_language = |from: &Option<usize>| {
                from.is_none_or(|from| language(functions.file_text(from)) == language(file))
            };
            let matched: Vec<(NameId, Option<usize>)> = mentioned
                .iter()
                .map(|(_, name, from)| (*name, *from))
                .filter(|(name, _)| !own.contains(name))
                .filter(|(_, from)| same_language(from))
                .collect();
            let through_type = |(name, from): &(NameId, Option<usize>)| {
                from.is_some_and(|from| names_only_type(functions, from, *name))
            };
            // A function naming the method itself as well as its type
            // reaches it directly.
            let chosen = matched
                .iter()
                .find(|reached| !through_type(reached))
                .or_else(|| matched.first());
            if let Some(reached) = chosen {
                found.push((index, reached.1, through_type(reached)));
            }
        }
        found
    }

    fn add(&mut self, index: usize, callee: Option<usize>, through_type: bool) {
        if self.is_reached[index] {
            return;
        }
        self.is_reached[index] = true;
        self.order.push(index);
        if through_type {
            self.through_type.insert(index);
        }
        if let Some(callee) = callee {
            self.callee.insert(index, callee);
        }
    }

    /// The calls from `handler` down to a given function, as links.
    /// Where the chain from `handler` stops: a given function, or the first
    /// with no recorded callee.
    fn chain_end(&self, handler: usize) -> usize {
        let mut current = handler;
        while !self.given.contains(&current) {
            let Some(&callee) = self.callee.get(&current) else {
                break;
            };
            current = callee;
        }
        current
    }

    fn chain(&self, handler: usize, node: &dyn Fn(usize) -> Node) -> Vec<Link> {
        let mut links = Vec::new();
        let mut current = handler;
        while !self.given.contains(&current) {
            let Some(&callee) = self.callee.get(&current) else {
                break;
            };
            let kind = if self.through_type.contains(&current) {
                LinkKind::Type
            } else {
                LinkKind::Name
            };
            links.push(Link {
                user: node(current),
                used: node(callee),
                kind,
            });
            current = callee;
        }
        links
    }
}

/// The names to look for next: those of the functions just reached, unless
/// followed already or shared by several functions, each with the function
/// it belongs to.
fn next_names(
    functions: &Functions,
    reached: &[(usize, Option<usize>)],
    lookup: &NameIndex,
    followed: &BTreeSet<NameId>,
) -> BTreeMap<NameId, Option<usize>> {
    let mut names = BTreeMap::new();
    for (index, _) in reached {
        let candidates = functions
            .callable_names(*index)
            .iter()
            .filter(|name| lookup.is_followable(**name) && !followed.contains(*name));
        for name in candidates {
            names.entry(*name).or_insert(Some(*index));
        }
    }
    names
}

/// The functions reached from `names` by following mentions upwards, by
/// their position in `index`.
#[cfg(test)]
fn reach<'a>(index: &'a [Function], names: &[String]) -> Vec<&'a Function> {
    let seed = Seed {
        repository: String::new(),
        names: names.to_vec(),
    };
    let step = Step {
        start: Start::Names(seed),
        hops: 0,
        via: None,
    };
    let functions = Functions::from_functions(index);
    step.walk(&functions, &NameIndex::of(&functions))
        .order
        .into_iter()
        .map(|position| &index[position])
        .collect()
}

/// Whether `name` is the type `function` is a method of, rather than the
/// function's own name.
fn names_only_type(functions: &Functions, function: usize, name: NameId) -> bool {
    let names = functions.callable_names(function);
    !functions.is_unnamed(function)
        && functions.name(function) != name
        && names.get(1) == Some(&name)
}

/// A file's language, as far as calls by name go: its extension, with
/// JavaScript and TypeScript as one.
fn language(file: &str) -> &str {
    match file.rsplit_once('.').map_or("", |(_, extension)| extension) {
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => "typescript",
        other => other,
    }
}

/// What a walk looks names up in: which it may follow, and which functions
/// mention each, by their index, all by name id.
struct NameIndex {
    /// How many functions define each name, or bind it.
    definitions: Vec<u32>,
    /// Where each name's mentioners end in `mentioners`.
    mentioner_ends: Vec<u32>,
    /// The functions mentioning each name, in index order.
    mentioners: Vec<u32>,
    /// Where each name's definers end in `definers`.
    definer_ends: Vec<u32>,
    /// The functions defining each name, in index order.
    definers: Vec<u32>,
    /// Functions holding a route's registration, whose names a walk does
    /// not follow on: what mentions a registration (a router collecting
    /// routes, a generator documenting them) reads the route, it does not
    /// call its handler, and the route's operation is reached through the
    /// route itself.
    registrations: BTreeSet<usize>,
}

impl NameIndex {
    fn of(functions: &Functions) -> Self {
        let name_count = functions.name_count();
        let mut definitions = vec![0u32; name_count];
        let mut mentioner_ends = vec![0u32; name_count];
        for index in 0..functions.len() {
            definitions[functions.name(index) as usize] += 1;
            for name in functions.binds(index) {
                definitions[*name as usize] += 1;
            }
            for name in functions.mentions(index) {
                mentioner_ends[*name as usize] += 1;
            }
        }
        // Counts become ends, then each name's run is filled from its
        // start, in index order.
        let mut total = 0u32;
        for end in &mut mentioner_ends {
            total += *end;
            *end = total;
        }
        let mut next: Vec<u32> = std::iter::once(0)
            .chain(mentioner_ends.iter().copied())
            .take(name_count)
            .collect();
        let mut mentioners = vec![0u32; total as usize];
        for index in 0..functions.len() {
            for name in functions.mentions(index) {
                let slot = &mut next[*name as usize];
                mentioners[*slot as usize] = u32::try_from(index).unwrap_or(u32::MAX);
                *slot += 1;
            }
        }
        let (definer_ends, definers) = definers_of(functions);
        Self {
            definitions,
            mentioner_ends,
            mentioners,
            definer_ends,
            definers,
            registrations: BTreeSet::new(),
        }
    }

    /// The functions defining `name`, in index order.
    fn definers(&self, name: NameId) -> &[u32] {
        let name = name as usize;
        let start = if name == 0 {
            0
        } else {
            self.definer_ends[name - 1] as usize
        };
        &self.definers[start..self.definer_ends[name] as usize]
    }

    /// The functions mentioning `name`, in index order.
    fn mentioners(&self, name: NameId) -> &[u32] {
        let name = name as usize;
        let start = if name == 0 {
            0
        } else {
            self.mentioner_ends[name - 1] as usize
        };
        &self.mentioners[start..self.mentioner_ends[name] as usize]
    }

    /// Whether a walk may follow `name`: defined by few functions, so a
    /// mention says which is meant, and mentioned by few, so reaching a
    /// function through one is evidence (`errorToHTTPException`, which
    /// every handler mentions, is not). A type's name, which no function
    /// defines, is held to the second only.
    fn is_followable(&self, name: NameId) -> bool {
        let defining = self.definitions[name as usize] as usize;
        let mentioning = self.mentioners(name).len();
        defining <= MAX_DEFINITIONS && mentioning <= MAX_MENTIONS
    }
}

/// For each name, where its definers end, and the functions defining each
/// name in index order, those binding it among them: what a walk down looks
/// a mentioned name up in.
fn definers_of(functions: &Functions) -> (Vec<u32>, Vec<u32>) {
    let defined = |index: usize| {
        std::iter::once(functions.name(index)).chain(functions.binds(index).iter().copied())
    };
    let mut ends = vec![0u32; functions.name_count()];
    for index in 0..functions.len() {
        for name in defined(index) {
            ends[name as usize] += 1;
        }
    }
    let mut total = 0u32;
    for end in &mut ends {
        total += *end;
        *end = total;
    }
    let mut next: Vec<u32> = std::iter::once(0)
        .chain(ends.iter().copied())
        .take(functions.name_count())
        .collect();
    let mut definers = vec![0u32; total as usize];
    for index in 0..functions.len() {
        for name in defined(index) {
            let slot = &mut next[name as usize];
            definers[*slot as usize] = u32::try_from(index).unwrap_or(u32::MAX);
            *slot += 1;
        }
    }
    (ends, definers)
}

/// The definitions that register `routes`: those whose code holds a route's
/// declaring line, and a handler that is a value rather than a function
/// (`const send = router.openapi(def, async (c) => ...)`), which code
/// reads as part of a route table but never calls.
fn registrations(functions: &Functions, routes: &[(Route, Handler)]) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    for (route, handler) in routes {
        if let Some(file) = functions.lookup(&route.file) {
            let holding = (0..functions.len()).filter(|index| {
                let (first, last) = functions.lines(*index);
                functions.file(*index) == file && first <= route.line && route.line <= last
            });
            found.extend(holding);
        }
        if let Handler::Definition(index) | Handler::Enclosing(index) = handler {
            let is_value = matches!(functions.kind(*index), Kind::Constant | Kind::Variable);
            if is_value {
                found.insert(*index);
            }
        }
    }
    found
}

fn caller(call: &Call) -> Affected {
    let location = match &call.function {
        Some(function) => format!("{}::{function}", call.file),
        None => call.file.clone(),
    };
    Affected::Caller {
        repository: call.repository.clone(),
        location,
        operation: call.operation.clone(),
    }
}

/// A call's function as the next place to look for callers: its own name
/// (a method's last segment).
fn call_seed(call: &Call) -> Seed {
    let names = call
        .function
        .as_deref()
        .map(|function| function.rsplit('.').next().unwrap_or(function).to_owned())
        .into_iter()
        .collect();
    Seed {
        repository: call.repository.clone(),
        names,
    }
}

/// The identifiers in some source text. A `$` is part of one, as JavaScript
/// allows: split there, a name such as `$ZodType` would be mentioned by
/// nothing, and a change to it would reach nothing.
pub(crate) fn identifiers(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut current = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() || character == '_' || character == '$' {
            current.push(character);
            continue;
        }
        take_identifier(&mut current, &mut found);
    }
    take_identifier(&mut current, &mut found);
    found
}

fn take_identifier(current: &mut String, found: &mut BTreeSet<String>) {
    let word = std::mem::take(current);
    if word.chars().next().is_some_and(|first| !first.is_numeric()) {
        found.insert(word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(file: &str, name: &str, lines: (u32, u32), body: &str) -> Function {
        Function {
            file: file.to_owned(),
            name: name.to_owned(),
            qualified_name: name.to_owned(),
            kind: "function".to_owned(),
            lines,
            mentions: identifiers(body),
            binds: Vec::new(),
        }
    }

    fn route(repository: &str, operation: &str, file: &str, line: u32, text: &str) -> Route {
        Route {
            repository: repository.to_owned(),
            operation: operation.to_owned(),
            service: repository.to_owned(),
            file: file.to_owned(),
            line,
            handler_names: crate::handlers::handler_names(text),
            template: None,
            source: Arc::from(""),
            inline_mentions: None,
            passed_to_helper: false,
            implementation: None,
        }
    }

    /// Two repositories: `tools` runs the failing call from one handler,
    /// `gateway` calls that handler's operation from its own.
    fn fixture_functions(repository: &str) -> Vec<Function> {
        match repository {
            "tools" => vec![
                function(
                    "lib/run.go",
                    "Run",
                    (1, 9),
                    "functions.Charge.InvokeWithEnv(ctx)",
                ),
                function(
                    "handlers/execute.go",
                    "Execute",
                    (1, 9),
                    "lib.Run(ctx, req)",
                ),
                function("handlers/list.go", "List", (1, 9), "lib.Search(ctx)"),
                function(
                    "handlers/routes.go",
                    "Register",
                    (1, 9),
                    "r.POST(h.Execute) r.GET(h.List)",
                ),
            ],
            "gateway" => vec![function(
                "api/execute.ts",
                "handler",
                (1, 20),
                "tools.execute(body)",
            )],
            _ => Vec::new(),
        }
    }

    fn fixture_routes() -> Vec<Route> {
        vec![
            route(
                "tools",
                "POST /execute",
                "handlers/routes.go",
                2,
                "r.POST(\"/execute\", h.Execute)",
            ),
            route(
                "tools",
                "GET /list",
                "handlers/routes.go",
                3,
                "r.GET(\"/list\", h.List)",
            ),
            route(
                "gateway",
                "POST /v1/execute",
                "api/execute.ts",
                5,
                "case \"POST\":",
            ),
        ]
    }

    fn fixture_calls() -> Vec<Call> {
        vec![
            Call {
                repository: "gateway".to_owned(),
                file: "api/execute.ts".to_owned(),
                function: Some("handler".to_owned()),
                operation: "POST /execute".to_owned(),
            },
            Call {
                repository: "web".to_owned(),
                file: "src/run.ts".to_owned(),
                function: Some("Runner.run".to_owned()),
                operation: "POST /v1/execute".to_owned(),
            },
        ]
    }

    #[test]
    fn a_break_reaches_operations_and_callers_across_repositories() {
        let mut functions = |name: &str| Functions::from_functions(&fixture_functions(name));
        let routes = fixture_routes();
        let calls = fixture_calls();
        let seed = Seed {
            repository: "tools".to_owned(),
            names: vec!["Charge".to_owned()],
        };

        let affected = trace(&seed, &mut functions, &routes, &calls);

        let operations: Vec<&str> = affected
            .iter()
            .filter_map(|(_, item)| match item {
                Affected::Operation { operation, .. } => Some(operation.as_str()),
                Affected::Caller { .. } => None,
            })
            .collect();
        // Nearest first; `GET /list` is not reached.
        assert_eq!(operations, ["POST /execute", "POST /v1/execute"]);
        assert!(affected.contains(&(
            2,
            Affected::Caller {
                repository: "web".to_owned(),
                location: "src/run.ts::Runner.run".to_owned(),
                operation: "POST /v1/execute".to_owned(),
            }
        )));
    }

    #[test]
    fn a_trace_from_reached_functions_links_handlers_operations_and_callers() {
        let mut functions = |name: &str| Functions::from_functions(&fixture_functions(name));
        let start = Start::Reached {
            repository: "tools".to_owned(),
            functions: vec![Given {
                file: "handlers/execute.go".to_owned(),
                line: 1,
                name: "Execute".to_owned(),
            }],
        };

        let mut tracing = Tracing::default();
        let (_, links) = trace_links(
            &mut tracing,
            &start,
            &mut functions,
            &fixture_routes(),
            &mut known_calls(&fixture_calls()),
        );

        let execute = Node::Affected(Affected::Operation {
            service: "tools".to_owned(),
            operation: "POST /execute".to_owned(),
        });
        assert!(links.contains(&Link {
            user: execute.clone(),
            used: Node::Function {
                file: "handlers/execute.go".to_owned(),
                line: 1,
                name: "Execute".to_owned(),
                kind: "function".to_owned(),
            },
            kind: LinkKind::Route,
        }));
        let gateway_handler = Node::Affected(Affected::Caller {
            repository: "gateway".to_owned(),
            location: "api/execute.ts::handler".to_owned(),
            operation: "POST /execute".to_owned(),
        });
        assert!(links.contains(&Link {
            user: gateway_handler.clone(),
            used: execute,
            kind: LinkKind::Call,
        }));
        assert!(links.contains(&Link {
            user: Node::Affected(Affected::Operation {
                service: "gateway".to_owned(),
                operation: "POST /v1/execute".to_owned(),
            }),
            used: gateway_handler,
            kind: LinkKind::Route,
        }));
    }

    #[test]
    fn a_climb_keeps_the_functions_between_a_handler_and_the_caller_elsewhere() {
        let mut functions = |name: &str| {
            let mut found = fixture_functions(name);
            if name == "gateway" {
                found.push(function("api/server.ts", "serve", (1, 9), "handler(body)"));
            }
            Functions::from_functions(&found)
        };
        let mut routes = fixture_routes();
        routes.retain(|route| route.service != "gateway");
        routes.push(route(
            "gateway",
            "POST /v1/execute",
            "api/server.ts",
            2,
            "case \"POST\":",
        ));
        let start = Start::Reached {
            repository: "tools".to_owned(),
            functions: vec![Given {
                file: "handlers/execute.go".to_owned(),
                line: 1,
                name: "Execute".to_owned(),
            }],
        };

        let (_, links) = trace_links(
            &mut Tracing::default(),
            &start,
            &mut functions,
            &routes,
            &mut known_calls(&fixture_calls()),
        );

        let serve = Node::Code {
            repository: "gateway".to_owned(),
            file: "api/server.ts".to_owned(),
            line: 1,
            name: "serve".to_owned(),
            kind: "function".to_owned(),
        };
        let caller = Node::Affected(Affected::Caller {
            repository: "gateway".to_owned(),
            location: "api/execute.ts::handler".to_owned(),
            operation: "POST /execute".to_owned(),
        });
        let route_to_serve = Link {
            user: Node::Affected(Affected::Operation {
                service: "gateway".to_owned(),
                operation: "POST /v1/execute".to_owned(),
            }),
            used: serve.clone(),
            kind: LinkKind::Route,
        };
        let serve_to_caller = Link {
            user: serve,
            used: caller,
            kind: LinkKind::Name,
        };
        assert!(links.contains(&route_to_serve), "{links:#?}");
        assert!(links.contains(&serve_to_caller), "{links:#?}");
    }

    #[test]
    fn naming_only_a_methods_type_is_marked_as_reaching_it_through_the_type() {
        let mut invoke = function("action.go", "Invoke", (1, 3), "");
        invoke.qualified_name = "SubmitTask.Invoke".to_owned();
        let index = vec![
            invoke,
            function(
                "tools.go",
                "DispatchTask",
                (1, 5),
                "SubmitTask.InvokeWithRuntimeEnv()",
            ),
            function("jobs.go", "RunJob", (1, 5), "action.Invoke()"),
            function(
                "direct.go",
                "Direct",
                (1, 5),
                "a := SubmitTask{}; a.Invoke()",
            ),
        ];
        let table = Functions::from_functions(&index);
        let names = NameIndex::of(&table);
        let seeds = ["Invoke", "SubmitTask"]
            .iter()
            .filter_map(|name| Some((table.lookup(name)?, Some(0))))
            .collect();

        let walked = Walked::from_names(&table, &names, seeds, vec![0]);

        assert_eq!(walked.through_type, BTreeSet::from([1]));
        assert!(walked.is_reached[2] && walked.is_reached[3]);
    }

    #[test]
    fn a_walk_stops_at_a_route_registration() {
        let index = vec![
            function("tools.ts", "dispatchTask", (1, 3), "run()"),
            function("tools.ts", "routes", (5, 9), "[{ handler: dispatchTask }]"),
            function("openapi.ts", "generateDoc", (1, 4), "describe(routes)"),
        ];
        let route = route("api", "POST /tools", "tools.ts", 6, "handler: dispatchTask");
        let table = Functions::from_functions(&index);
        let mut names = NameIndex::of(&table);
        names.registrations = registrations(&table, &[(route, Handler::Definition(0))]);
        let step = Step {
            start: Start::Names(Seed {
                repository: String::new(),
                names: vec!["dispatchTask".to_owned()],
            }),
            hops: 0,
            via: None,
        };

        let mut reached: Vec<&str> = step
            .walk(&table, &names)
            .order
            .into_iter()
            .map(|position| index[position].name.as_str())
            .collect();

        reached.sort_unstable();
        assert_eq!(reached, ["dispatchTask", "routes"]);
    }

    #[test]
    fn names_many_functions_share_are_not_followed() {
        let index = vec![
            function("a.go", "Invoke", (1, 2), "Charge"),
            function("b.go", "Invoke", (1, 2), ""),
            function("c.go", "Invoke", (1, 2), ""),
            function("d.go", "Invoke", (1, 2), ""),
            function("e.go", "Handler", (1, 2), "x.Invoke()"),
        ];

        let reached = reach(&index, &["Charge".to_owned()]);

        let names: Vec<&str> = reached
            .iter()
            .map(|function| function.file.as_str())
            .collect();
        assert_eq!(names, ["a.go"]);
    }

    #[test]
    fn a_method_is_reached_through_its_type() {
        let mut handle = function("h.go", "handle", (1, 5), "lib.Run()");
        handle.qualified_name = "ExecuteHandler.handle".to_owned();
        let index = vec![
            handle,
            function("h.go", "NewExecuteHandler", (6, 9), "&ExecuteHandler{}"),
        ];

        let reached = reach(&index, &["Run".to_owned()]);

        let names: Vec<&str> = reached
            .iter()
            .map(|function| function.name.as_str())
            .collect();
        assert_eq!(names, ["handle", "NewExecuteHandler"]);
    }

    #[test]
    fn sibling_methods_are_not_reached_through_their_type() {
        let mut run = function("a.ts", "run", (1, 3), "client.execute()");
        run.qualified_name = "Action.run".to_owned();
        let mut rename = function("a.ts", "rename", (4, 6), "this.store as Action");
        rename.qualified_name = "Action.rename".to_owned();
        let index = vec![run, rename];

        let reached = reach(&index, &["execute".to_owned()]);

        let names: Vec<&str> = reached
            .iter()
            .map(|function| function.name.as_str())
            .collect();
        assert_eq!(names, ["run"]);
    }

    #[test]
    fn a_dollar_is_part_of_an_identifier() {
        assert_eq!(
            identifiers("core.$constructor($ZodType, `${total$}`)"),
            BTreeSet::from([
                "$".to_owned(),
                "$ZodType".to_owned(),
                "$constructor".to_owned(),
                "core".to_owned(),
                "total$".to_owned()
            ])
        );
    }

    #[test]
    fn identifiers_skip_numbers_and_punctuation() {
        assert_eq!(
            identifiers("x.Run(2, \"y\") + _z9"),
            BTreeSet::from([
                "Run".to_owned(),
                "_z9".to_owned(),
                "x".to_owned(),
                "y".to_owned()
            ])
        );
    }

    #[test]
    fn a_name_too_many_functions_mention_is_not_followed() {
        let mut index = vec![
            function("lib/refresh.ts", "refresh", (1, 2), "charge()"),
            function("lib/errors.ts", "toHttpError", (1, 2), "refresh()"),
            function("routes/one.ts", "one", (1, 2), "toHttpError()"),
        ];
        for number in 0..=MAX_MENTIONS {
            let name = format!("other{number}");
            index.push(function(
                &format!("routes/{name}.ts"),
                &name,
                (1, 2),
                "toHttpError()",
            ));
        }

        let reached = reach(&index, &["charge".to_owned()]);

        let names: Vec<&str> = reached
            .iter()
            .map(|function| function.name.as_str())
            .collect();
        assert_eq!(names, ["refresh", "toHttpError"]);
    }
}
