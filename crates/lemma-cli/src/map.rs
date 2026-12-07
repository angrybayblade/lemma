//! `lemma map`: reads a workspace as `lemma verify` does and serves it as
//! nested clusters to a browser on this machine. The page asks for a view
//! with the clusters it has open, and gets back what shows and the
//! relationships between it.

mod exact;
mod facts;

use std::collections::BTreeSet;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use lemma_map::{DEFAULT_MATCHES, SearchIndex, Tree, chain, exact_chain, view};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::check::LanguageServers;
use crate::cli::MapArgs;

/// The largest request read: a list of open cluster ids at most.
const LARGEST_REQUEST_BYTES: u64 = 1 << 20;

/// The page and its script, built from `map-ui/` into `assets/map/`.
const ASSETS: [(&str, &str, &[u8]); 2] = [
    (
        "/",
        "text/html; charset=utf-8",
        include_bytes!("../assets/map/index.html"),
    ),
    (
        "/map.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/map/map.js"),
    ),
];

/// A request asking for a view.
#[derive(serde::Deserialize)]
struct ViewRequest {
    /// The ids of the open clusters.
    open: BTreeSet<String>,
}

/// A request searching for nodes by name.
#[derive(serde::Deserialize)]
struct SearchRequest {
    /// What was typed.
    query: String,
    /// The most matches to return.
    limit: Option<usize>,
}

/// A request asking for the chain through a node.
#[derive(serde::Deserialize)]
struct ChainRequest {
    /// The pinned node's id.
    id: String,
    /// Whether to ask the language servers about calls between functions
    /// near it, rather than match them by name.
    #[serde(default)]
    exact: bool,
}

/// What the server answers from: the workspace's tree and its search index.
struct ServedMap {
    tree: Tree,
    index: SearchIndex,
    files: exact::FileLookup,
    /// The workspace's directory, where `lemma` is run to ask its servers.
    workspace: PathBuf,
}

type Answer = Response<Cursor<Vec<u8>>>;

/// Serves the map `args` asks for until the process is stopped.
pub(crate) fn run(args: &MapArgs, lsp: &LanguageServers) -> ExitCode {
    match serve(args, lsp) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn serve(args: &MapArgs, lsp: &LanguageServers) -> anyhow::Result<()> {
    eprintln!("reading {}", args.module.display());
    let relations = facts::RELATIONS.map(str::to_owned).to_vec();
    let report = crate::verify::describe(&args.module, relations, lsp)?;
    let tree = Tree::build(&facts::facts_of(&report));
    let index = SearchIndex::new(&tree);
    let files = exact::FileLookup::of(&tree);
    let workspace = std::path::absolute(module_directory(&args.module))
        .context("finding the workspace's directory")?;
    let address = format!("127.0.0.1:{}", args.port);
    let server = Server::http(&address)
        .map_err(|error| anyhow!(error))
        .with_context(|| format!("could not serve on {address}"))?;
    eprintln!(
        "map of {} nodes at http://{address} (Ctrl-C to stop)",
        tree.nodes().len()
    );
    let map = Arc::new(ServedMap {
        tree,
        index,
        files,
        workspace,
    });
    // Each request on its own thread: asking a language server can take
    // seconds, and a search typed meanwhile should not wait behind it.
    for request in server.incoming_requests() {
        let map = Arc::clone(&map);
        std::thread::spawn(move || answer(request, &map));
    }
    Ok(())
}

fn answer(mut request: Request, map: &ServedMap) {
    let response = match (request.method(), request.url()) {
        (Method::Post, "/api/view") => view_answer(&mut request, &map.tree),
        (Method::Post, "/api/search") => search_answer(&mut request, map),
        (Method::Post, "/api/chain") => chain_answer(&mut request, map),
        (Method::Get, url) => asset_answer(url),
        _ => text_answer(405, "method not allowed"),
    };
    if let Err(error) = request.respond(response) {
        log::warn!("could not answer a map request: {error}");
    }
}

fn view_answer(request: &mut Request, tree: &Tree) -> Answer {
    let Some(asked) = read_json::<ViewRequest>(request) else {
        return text_answer(400, "expected {\"open\": [ids]}");
    };
    json_answer(&view(tree, &asked.open))
}

fn search_answer(request: &mut Request, map: &ServedMap) -> Answer {
    let Some(asked) = read_json::<SearchRequest>(request) else {
        return text_answer(400, "expected {\"query\": text}");
    };
    let limit = asked.limit.unwrap_or(DEFAULT_MATCHES);
    json_answer(&map.index.search(&map.tree, &asked.query, limit))
}

fn chain_answer(request: &mut Request, map: &ServedMap) -> Answer {
    let Some(asked) = read_json::<ChainRequest>(request) else {
        return text_answer(400, "expected {\"id\": id}");
    };
    let exact = if asked.exact {
        let servers = exact::Servers {
            workspace: &map.workspace,
            files: &map.files,
        };
        match servers.exact_calls(&map.tree, &asked.id) {
            Ok(exact) => exact,
            Err(error) => return text_answer(502, &format!("{error:#}")),
        }
    } else {
        None
    };
    let found = match &exact {
        Some(exact) => exact_chain(&map.tree, &asked.id, exact),
        None => chain(&map.tree, &asked.id),
    };
    match found {
        Some(found) => json_answer(&found),
        None => text_answer(404, "no such node"),
    }
}

/// The directory holding `module`: `.` for a bare file name.
fn module_directory(module: &Path) -> &Path {
    match module.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory,
        _ => Path::new("."),
    }
}

/// The request's body read as `T`; `None` when it cannot be read or parsed.
fn read_json<T: serde::de::DeserializeOwned>(request: &mut Request) -> Option<T> {
    let mut body = String::new();
    request
        .as_reader()
        .take(LARGEST_REQUEST_BYTES)
        .read_to_string(&mut body)
        .ok()?;
    serde_json::from_str(&body).ok()
}

fn json_answer(value: &impl serde::Serialize) -> Answer {
    match serde_json::to_vec(value) {
        Ok(json) => typed_answer(200, "application/json", json),
        Err(_) => text_answer(500, "could not write the answer"),
    }
}

fn asset_answer(url: &str) -> Answer {
    let path = url.split('?').next().unwrap_or(url);
    let Some((_, content_type, bytes)) = ASSETS.iter().find(|(served, _, _)| *served == path)
    else {
        return text_answer(404, "not found");
    };
    typed_answer(200, content_type, bytes.to_vec())
}

fn text_answer(status: u16, message: &str) -> Answer {
    typed_answer(
        status,
        "text/plain; charset=utf-8",
        message.as_bytes().to_vec(),
    )
}

fn typed_answer(status: u16, content_type: &str, body: Vec<u8>) -> Answer {
    let response = Response::from_data(body).with_status_code(status);
    match Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()) {
        Ok(header) => response.with_header(header),
        Err(()) => response,
    }
}
