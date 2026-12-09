//! What a map is built from.
//!
//! Names follow the relations of `lemma.http`: a file is
//! `#repository:service:path`, a function is its file and `::Name`, and a
//! service is `#repository:service`. Code outside any service belongs to the
//! service `other`. The caller folds a service's parts (`#web:api (code)`)
//! into the service before building.

/// The facts one map is built from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// The operations services serve.
    pub operations: Vec<Operation>,
    /// Where operations' handlers are registered.
    pub routes: Vec<Route>,
    /// Calls from code to operations.
    pub calls: Vec<Call>,
    /// Each function and the file defining it. A file listed as defined in
    /// itself is a file with no function in it.
    pub definitions: Vec<(String, String)>,
    /// A file and a file it imports.
    pub imports: Vec<(String, String)>,
    /// A function, or a file's top level, and a function its body calls,
    /// matched by name: approximate, as two functions can share a name.
    pub function_calls: Vec<(String, String)>,
}

/// An operation a service serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    /// The serving service, `#repository:service`.
    pub service: String,
    /// `METHOD /path`, with path parameters written `{}`, for an HTTP
    /// operation; the name a description gives it otherwise, such as a
    /// function another service invokes.
    pub name: String,
}

/// Where an operation's handler is registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// The serving service.
    pub service: String,
    /// The operation, as [`Operation::name`].
    pub operation: String,
    /// The file registering the handler.
    pub file: String,
    /// The function handling it, where known: a declared operation names
    /// the function it is.
    pub function: Option<String>,
}

/// A call from code to an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// The file making the call.
    pub file: String,
    /// The function making it, or `None` for a call outside functions.
    pub function: Option<String>,
    /// The service serving the operation.
    pub service: String,
    /// The operation, `METHOD /path`.
    pub operation: String,
    /// Whether a description's link declares it, rather than inference
    /// finding it.
    pub is_declared: bool,
}
