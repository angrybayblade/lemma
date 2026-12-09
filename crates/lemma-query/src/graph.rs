//! A use graph around one symbol: what uses it (callers) and what it uses
//! (callees), followed to a depth.
//!
//! Relationships come from one of two sources. The language server is
//! precise: callers are its references, and callees are where its
//! definitions of the names in the body point. Names are instant and need
//! no server: a symbol uses another if its body mentions the other's name.
//! Names that several symbols share are skipped as callees, since a mention
//! cannot say which one is meant.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use lemma_model::{GraphNode, Language, Outcome, Position, SymbolKind, Use, UseGraph};
use lemma_store::{FactStore, NameMatch, StoredSymbol, SymbolFilter, SymbolId};

use crate::QueryError;
use crate::languages::{self, Lexicon};
use crate::lookup::{Answered, LookupContext, LookupOptions};
use crate::navigation::find_definitions;
use crate::outside::OutsideFiles;
use crate::references::ask_references;
use crate::sessions::SessionPool;

/// Which way to follow uses from the symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// What uses it.
    Callers,
    /// What it uses.
    Callees,
    /// Both.
    Both,
}

/// Where relationships come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphSource {
    /// The language server: precise, slower on first use, cached.
    Lsp,
    /// Names in the indexed code: instant, approximate.
    Names,
}

impl GraphSource {
    fn name(self) -> &'static str {
        match self {
            Self::Lsp => "lsp",
            Self::Names => "names",
        }
    }
}

/// How far and how to follow uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphOptions {
    /// Which way.
    pub direction: Direction,
    /// How many uses away from the symbol to go; 1 is its direct callers
    /// or callees.
    pub depth: usize,
    /// Where relationships come from.
    pub source: GraphSource,
    /// The most nodes to include.
    pub max_nodes: usize,
    /// The most names in one body to ask the language server about; the
    /// calls through the names after them are left out, with a note.
    pub max_names: usize,
    /// The only kinds of symbol to include besides the root, such as
    /// functions and methods for the calls alone; empty for every kind.
    pub only: Vec<SymbolKind>,
    /// The most callers outside the snapshot to ask about in turn. Each is
    /// named either way; asking one finds its own callers, with a lookup
    /// in a file the index does not hold.
    pub outside: usize,
}

/// Symbols defined by more than this many symbols are not matched by name.
const MAX_DEFINITIONS: usize = 3;
/// The most names in one body asked about with the language server unless
/// the caller says otherwise. At 60, 5 of 109 sampled symbols in a
/// six-repository workspace had names left unasked; at 200 none had, at no
/// cost that could be measured. A longer body is met now and then, so the
/// limit is the caller's to raise.
pub const DEFAULT_MAX_NAMES: usize = 200;

/// The use graph around `root`, built from the snapshot in `context`.
pub fn symbol_graph(
    store: &mut dyn FactStore,
    context: &LookupContext<'_>,
    root: &StoredSymbol,
    options: &GraphOptions,
    pool: &mut SessionPool,
) -> Result<UseGraph, QueryError> {
    let snapshot = &context.snapshot;
    match options.source {
        GraphSource::Lsp => {
            let catalog = Catalog::lazy(snapshot.id, &snapshot.snapshot.root);
            // A caller in a file outside the snapshot is parsed when the
            // walk meets it, so the walk can ask about it if it may.
            let lookups = LookupOptions {
                reads_outside: options.outside > 0,
                ..*context.options
            };
            let context = &LookupContext {
                options: &lookups,
                ..*context
            };
            let mut neighbours = ServerNeighbours {
                store,
                context,
                pool,
                catalog,
                max_names: options.max_names.max(1),
                gave_way: BTreeSet::new(),
            };
            let mut graph = walk(root, options, &mut neighbours)?;
            graph.notes.extend(neighbours.gave_way);
            Ok(graph)
        }
        GraphSource::Names => {
            let catalog = Catalog::whole(&*store, snapshot.id, &snapshot.snapshot.root)?;
            let mut graph = walk(root, options, &mut NameNeighbours::new(catalog))?;
            if graph.relationships.is_empty() {
                graph
                    .notes
                    .push(empty_name_graph_note(root, options.direction));
            }
            Ok(graph)
        }
    }
}

/// Why a name graph found nothing. Names are read only from the indexed
/// files, so an empty graph does not mean nothing uses the symbol: tests
/// outside the index's `include` often do.
fn empty_name_graph_note(root: &StoredSymbol, direction: Direction) -> String {
    let name = &root.symbol.name;
    let unmentioned = format!("no indexed file mentions `{name}`");
    let names_nothing = format!("`{name}` names no indexed symbol");
    let found = match direction {
        Direction::Callers => unmentioned,
        Direction::Callees => names_nothing,
        Direction::Both => format!("{unmentioned}, and {names_nothing}"),
    };
    format!(
        "{found}; files outside the snapshot are not read, and `lemma refs` or `--source lsp` may find uses there"
    )
}

/// What is next to a symbol.
#[derive(Debug, Default)]
struct Found {
    neighbours: Vec<Neighbour>,
    /// Why the question could not be fully answered, if it could not.
    note: Option<String>,
}

/// The names in one body to ask the language server about.
#[derive(Debug, PartialEq)]
struct Candidates {
    /// Where to ask: the first use of each name.
    asked: Vec<Position>,
    /// How many more names the body has that are left unasked.
    left_unasked: usize,
}

impl Candidates {
    /// The first `limit` of `names`, and how many that leaves out.
    fn within(limit: usize, mut names: Vec<Position>) -> Self {
        let left_unasked = names.len().saturating_sub(limit);
        names.truncate(limit);
        Self {
            asked: names,
            left_unasked,
        }
    }
}

/// Says that a body named more symbols than were asked about, so a reader
/// does not take the callees listed for all of them.
fn unasked_note(asked: usize, left_unasked: usize) -> String {
    let all = asked + left_unasked;
    format!(
        "only the first {asked} of {all} names in its body were asked about, so calls through the \
         {left_unasked} after them are missing (`--max-names {all}` asks about them all; \
         `--source names` lists every call, less exactly)"
    )
}

/// A symbol next to another, or a file's top-level code.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Neighbour {
    Symbol(StoredSymbol),
    /// The top level of an indexed file.
    File(String),
    /// A definition in a file the language server read but the snapshot
    /// does not include, read from the file when the walk met it.
    Outside(StoredSymbol),
    /// The top level of such a file, or one that could not be read.
    Unindexed(String),
}

/// A source of relationships. There are two: the language server and names.
trait Neighbours {
    fn callers(&mut self, of: &StoredSymbol) -> Result<Found, QueryError>;
    fn callees(&mut self, of: &StoredSymbol) -> Result<Found, QueryError>;
    /// The function or value `of` is defined inside, if it is inside one.
    fn around(&mut self, of: &StoredSymbol) -> Result<Option<Neighbour>, QueryError>;
}

/// Follows uses breadth first from `root`, each way the options ask.
fn walk(
    root: &StoredSymbol,
    options: &GraphOptions,
    neighbours: &mut dyn Neighbours,
) -> Result<UseGraph, QueryError> {
    let mut graph = Builder::new(root, options);
    let ways: &[Way] = match options.direction {
        Direction::Both => &[Way::Up, Way::Down],
        Direction::Callers => &[Way::Up],
        Direction::Callees => &[Way::Down],
    };
    for way in ways {
        follow(*way, root, options.depth, neighbours, &mut graph)?;
    }
    Ok(graph.finish())
}

/// One way to follow uses: up to callers, or down to callees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Up,
    Down,
}

impl Way {
    fn name(self) -> &'static str {
        match self {
            Self::Up => "callers",
            Self::Down => "callees",
        }
    }
}

fn follow(
    way: Way,
    root: &StoredSymbol,
    max_depth: usize,
    neighbours: &mut dyn Neighbours,
    graph: &mut Builder,
) -> Result<(), QueryError> {
    let mut seen = BTreeSet::new();
    let mut pending = VecDeque::new();
    for start in with_holders(way, root.clone(), neighbours, graph)? {
        seen.insert(start.id);
        pending.push_back((start, 0usize));
    }
    while let Some((symbol, depth)) = pending.pop_front() {
        if depth >= max_depth || !graph.asks_about(&symbol) {
            continue;
        }
        let found = match way {
            Way::Up => neighbours.callers(&symbol)?,
            Way::Down => neighbours.callees(&symbol)?,
        };
        let mut reached = Vec::new();
        for next in graph.record(way, &symbol, found) {
            reached.extend(with_holders(way, next, neighbours, graph)?);
        }
        for next in reached.into_iter().filter(|next| seen.insert(next.id)) {
            pending.push_back((next, depth + 1));
        }
    }
    Ok(())
}

/// `symbol`, and on the way up what it is defined inside, and what that is
/// defined inside. What a function or a value is written around is part
/// of it, so it uses that without being a step further away: a use in a
/// function given to a local reaches as far as it would if the local were
/// not a symbol. Read from the file's symbols, with nothing to ask.
fn with_holders(
    way: Way,
    symbol: StoredSymbol,
    neighbours: &mut dyn Neighbours,
    graph: &mut Builder,
) -> Result<Vec<StoredSymbol>, QueryError> {
    let mut together = vec![symbol];
    let mut inner = 0;
    while way == Way::Up && inner < together.len() {
        let around = Found {
            neighbours: neighbours.around(&together[inner])?.into_iter().collect(),
            note: None,
        };
        let holder = graph.record(way, &together[inner], around);
        together.extend(holder);
        inner += 1;
    }
    Ok(together)
}

/// A graph as it is built.
struct Builder {
    nodes: Vec<GraphNode>,
    ids: BTreeSet<String>,
    relationships: BTreeSet<Use>,
    notes: Vec<String>,
    truncated: bool,
    max_nodes: usize,
    root: String,
    source: GraphSource,
    only: Vec<SymbolKind>,
    /// The symbols added that are outside the snapshot.
    outside: BTreeSet<SymbolId>,
    /// How many more of them the walk may ask about, and how many it has
    /// left unasked.
    outside_left: usize,
    outside_unasked: usize,
}

impl Builder {
    fn new(root: &StoredSymbol, options: &GraphOptions) -> Self {
        let mut builder = Self {
            nodes: Vec::new(),
            ids: BTreeSet::new(),
            relationships: BTreeSet::new(),
            notes: Vec::new(),
            truncated: false,
            max_nodes: options.max_nodes.max(1),
            root: node_id(root),
            source: options.source,
            only: options.only.clone(),
            outside: BTreeSet::new(),
            outside_left: options.outside,
            outside_unasked: 0,
        };
        builder.add(&Neighbour::Symbol(root.clone()));
        builder
    }

    /// Adds a node unless it is already there; its id, or `None` if the
    /// graph is full.
    fn add(&mut self, neighbour: &Neighbour) -> Option<String> {
        let node = graph_node(neighbour);
        if self.ids.contains(&node.id) {
            return Some(node.id);
        }
        if self.nodes.len() >= self.max_nodes {
            self.truncated = true;
            return None;
        }
        let id = node.id.clone();
        self.ids.insert(id.clone());
        self.nodes.push(node);
        Some(id)
    }

    /// Whether the walk asks what is next to `symbol`: always, unless it
    /// is outside the snapshot and as many of those as the options allow
    /// have been asked about. Asking about one is a lookup in a file the
    /// index does not hold, which is slow the first time.
    fn asks_about(&mut self, symbol: &StoredSymbol) -> bool {
        if !self.outside.contains(&symbol.id) {
            return true;
        }
        if self.outside_left == 0 {
            self.outside_unasked += 1;
            return false;
        }
        self.outside_left -= 1;
        true
    }

    /// Whether `neighbour` is of a kind the graph shows. The top level of a
    /// file is code that runs, so it counts as a caller of any kind.
    fn includes(&self, neighbour: &Neighbour) -> bool {
        match neighbour {
            Neighbour::Symbol(symbol) | Neighbour::Outside(symbol) => {
                self.only.is_empty() || self.only.contains(&symbol.symbol.kind)
            }
            Neighbour::File(_) | Neighbour::Unindexed(_) => true,
        }
    }

    /// Adds what was found next to `symbol`; the symbols to follow on.
    fn record(&mut self, way: Way, symbol: &StoredSymbol, found: Found) -> Vec<StoredSymbol> {
        if let Some(note) = found.note {
            let asked = way.name();
            let name = &symbol.symbol.qualified_name;
            self.notes.push(format!("{asked} of {name}: {note}"));
        }
        let mut next = Vec::new();
        for neighbour in found.neighbours {
            if !self.includes(&neighbour) {
                continue;
            }
            let Some(id) = self.add(&neighbour) else {
                continue;
            };
            let (from, to) = match way {
                Way::Down => (node_id(symbol), id),
                Way::Up => (id, node_id(symbol)),
            };
            self.relationships.insert(Use {
                from,
                to,
                source: self.source.name().to_owned(),
            });
            match neighbour {
                Neighbour::Symbol(symbol) => next.push(symbol),
                Neighbour::Outside(symbol) => {
                    self.outside.insert(symbol.id);
                    next.push(symbol);
                }
                Neighbour::File(_) | Neighbour::Unindexed(_) => {}
            }
        }
        next
    }

    fn finish(mut self) -> UseGraph {
        if self.outside_unasked > 0 {
            let unasked = self.outside_unasked;
            let allowed = self.outside.len();
            self.notes.push(format!(
                "callers outside the snapshot not followed: {unasked}; `--outside {allowed}` follows them, a lookup each in a file the index does not hold"
            ));
        }
        UseGraph {
            nodes: self.nodes,
            relationships: self.relationships.into_iter().collect(),
            root: Some(self.root),
            source: self.source.name().to_owned(),
            notes: self.notes,
            truncated: self.truncated,
        }
    }
}

fn node_id(symbol: &StoredSymbol) -> String {
    format!("symbol:{}", symbol.id)
}

fn graph_node(neighbour: &Neighbour) -> GraphNode {
    match neighbour {
        Neighbour::Symbol(symbol) => GraphNode {
            id: node_id(symbol),
            label: symbol.symbol.qualified_name.clone(),
            kind: symbol.symbol.kind.as_str().to_owned(),
            path: Some(symbol.path.clone()),
            line: Some(symbol.symbol.span.start.line + 1),
        },
        // The id it would have if its file were indexed.
        Neighbour::Outside(symbol) => GraphNode {
            id: node_id(symbol),
            label: format!("{} (outside the snapshot)", symbol.symbol.qualified_name),
            kind: symbol.symbol.kind.as_str().to_owned(),
            path: Some(symbol.path.clone()),
            line: Some(symbol.symbol.span.start.line + 1),
        },
        Neighbour::File(path) => GraphNode {
            id: format!("file:{path}"),
            label: format!("{path} (top level)"),
            kind: "file".to_owned(),
            path: Some(path.clone()),
            line: None,
        },
        Neighbour::Unindexed(path) => GraphNode {
            id: format!("file:{path}"),
            label: format!("{path} (outside the snapshot)"),
            kind: "file".to_owned(),
            path: Some(path.clone()),
            line: None,
        },
    }
}

/// A snapshot's symbols by file and by name, and the source text of files
/// as they are read. A name graph reads every symbol at once; a language
/// server graph asks the store about only the files and names it meets,
/// and keeps what it was told.
struct Catalog {
    root: PathBuf,
    snapshot_id: i64,
    /// Whether every file and name is already here.
    is_whole: bool,
    /// Each file's symbols in source order; `None` for a path not indexed.
    by_file: BTreeMap<String, Option<Vec<StoredSymbol>>>,
    /// The usable symbols bearing each name.
    by_name: BTreeMap<String, Vec<StoredSymbol>>,
    sources: BTreeMap<String, Option<String>>,
    /// The files outside the snapshot the walk met uses in.
    outside: OutsideFiles,
}

/// The most symbols of one name read to learn whether any is usable.
const NAMED_READ: u32 = 1_000;

impl Catalog {
    /// Every symbol of the snapshot.
    fn whole(store: &dyn FactStore, snapshot_id: i64, root: &str) -> Result<Self, QueryError> {
        let mut catalog = Self::lazy(snapshot_id, root);
        catalog.is_whole = true;
        for (path, symbols) in store.symbols_by_file(snapshot_id)? {
            for symbol in symbols.iter().filter(|symbol| is_usable(symbol)) {
                catalog
                    .by_name
                    .entry(symbol.symbol.name.clone())
                    .or_default()
                    .push(symbol.clone());
            }
            catalog.by_file.insert(path, Some(symbols));
        }
        Ok(catalog)
    }

    /// Nothing yet: files and names are read from the store when asked.
    fn lazy(snapshot_id: i64, root: &str) -> Self {
        Self {
            root: PathBuf::from(root),
            snapshot_id,
            is_whole: false,
            by_file: BTreeMap::new(),
            by_name: BTreeMap::new(),
            sources: BTreeMap::new(),
            outside: OutsideFiles::new(root, snapshot_id),
        }
    }

    /// The symbols of the file at `path` in source order, or `None` when it
    /// is not indexed.
    fn file(
        &mut self,
        store: &dyn FactStore,
        path: &str,
    ) -> Result<Option<&[StoredSymbol]>, QueryError> {
        if !self.is_whole && !self.by_file.contains_key(path) {
            let symbols = match store.file_hash(self.snapshot_id, path)? {
                Some(_) => Some(store.symbols_in_file(self.snapshot_id, path)?),
                None => None,
            };
            self.by_file.insert(path.to_owned(), symbols);
        }
        Ok(self.by_file.get(path).and_then(Option::as_deref))
    }

    /// Whether some usable symbol bears `name`.
    fn names_a_symbol(&mut self, store: &dyn FactStore, name: &str) -> Result<bool, QueryError> {
        if !self.is_whole && !self.by_name.contains_key(name) {
            let filter = SymbolFilter {
                text: name.to_owned(),
                name_match: NameMatch::Exact,
                kind: None,
                language: None,
                path_contains: None,
                limit: NAMED_READ,
            };
            let named: Vec<StoredSymbol> = store
                .find_symbols(self.snapshot_id, &filter)?
                .into_iter()
                .filter(|symbol| symbol.symbol.name == name && is_usable(symbol))
                .collect();
            self.by_name.insert(name.to_owned(), named);
        }
        Ok(self
            .by_name
            .get(name)
            .is_some_and(|named| !named.is_empty()))
    }

    /// A symbol's body: the lines it spans, with the first line's number
    /// (counting from 0).
    fn body(&mut self, symbol: &StoredSymbol) -> Option<(String, u32)> {
        let root = self.root.clone();
        let source = self
            .sources
            .entry(symbol.path.clone())
            .or_insert_with(|| read_source(&root, &symbol.path))
            .as_deref()?;
        let span = symbol.symbol.span;
        let lines: Vec<&str> = source
            .lines()
            .skip(span.start.line as usize)
            .take((span.end.line - span.start.line) as usize + 1)
            .collect();
        Some((lines.join("\n"), span.start.line))
    }

    /// Whether a line belongs to an import: `use`, `import`, `from ...
    /// import`, or a re-export, including one written over several lines.
    fn is_import(&mut self, path: &str, line: u32) -> bool {
        let root = self.root.clone();
        let Some(source) = self
            .sources
            .entry(path.to_owned())
            .or_insert_with(|| read_source(&root, path))
            .as_deref()
        else {
            return false;
        };
        let lines: Vec<&str> = source.lines().collect();
        let mut start = (line as usize).min(lines.len().saturating_sub(1));
        // Back to the line the statement starts on: the first after one that
        // ends a statement or block. Only top-level code is asked about, so
        // a line ending in `{` opens the statement (`use a::{`), not a body.
        while start > 0 {
            let previous = lines[start - 1].trim_end();
            if previous.is_empty() || previous.ends_with([';', '}']) {
                break;
            }
            start -= 1;
        }
        let text = lines.get(start).copied().unwrap_or_default().trim_start();
        let text = text.strip_prefix("pub ").unwrap_or(text);
        ["use ", "import ", "from ", "export {", "export *"]
            .iter()
            .any(|keyword| text.starts_with(keyword))
    }

    /// The innermost symbol in `path` whose definition contains `position`.
    fn enclosing(
        &mut self,
        store: &dyn FactStore,
        path: &str,
        position: Position,
    ) -> Result<Option<StoredSymbol>, QueryError> {
        let Some(symbols) = self.file(store, path)? else {
            return Ok(None);
        };
        Ok(innermost_around(symbols, position))
    }

    /// The function or value `symbol` is defined inside, among the symbols
    /// of its file read so far.
    fn holder_around(&self, symbol: &StoredSymbol) -> Option<Neighbour> {
        if let Some(indexed) = self.by_file.get(&symbol.path).and_then(Option::as_deref) {
            return holder_around(indexed, symbol).map(Neighbour::Symbol);
        }
        holder_around(self.outside.known(&symbol.path), symbol).map(Neighbour::Outside)
    }

    /// The symbols a name may mean, if few enough share it.
    fn defined(&self, name: &str) -> Option<&[StoredSymbol]> {
        self.by_name
            .get(name)
            .filter(|symbols| symbols.len() <= MAX_DEFINITIONS)
            .map(Vec::as_slice)
    }
}

/// The innermost of `symbols` whose definition contains `position`.
fn innermost_around(symbols: &[StoredSymbol], position: Position) -> Option<StoredSymbol> {
    symbols
        .iter()
        .filter(|symbol| symbol.symbol.span.start <= position && position < symbol.symbol.span.end)
        .max_by_key(|symbol| symbol.symbol.span.start)
        .cloned()
}

/// The function or value among `symbols` that `inner` is defined inside:
/// the innermost symbol around it, unless that is a type, whose members
/// are not uses of it.
fn holder_around(symbols: &[StoredSymbol], inner: &StoredSymbol) -> Option<StoredSymbol> {
    let innermost = symbols
        .iter()
        .filter(|outer| outer.symbol.span != inner.symbol.span && contains(outer, inner))
        .max_by_key(|outer| outer.symbol.span.start)?;
    let holds_code = matches!(
        innermost.symbol.kind,
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Constant | SymbolKind::Variable
    );
    holds_code.then(|| innermost.clone())
}

/// Symbols a use can point at. Variables are left out: their names are too
/// often reused for unrelated local values.
fn is_usable(symbol: &StoredSymbol) -> bool {
    symbol.symbol.kind != SymbolKind::Variable
}

fn read_source(root: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(root.join(path)).ok()
}

/// Relationships from the language server.
struct ServerNeighbours<'a, 'b> {
    store: &'a mut dyn FactStore,
    context: &'a LookupContext<'b>,
    pool: &'a mut SessionPool,
    catalog: Catalog,
    /// The most names in one body to ask about.
    max_names: usize,
    /// Which server answered in place of one that was too slow, for the
    /// graph's notes: once each, however many symbols it was asked about.
    gave_way: BTreeSet<String>,
}

impl Neighbours for ServerNeighbours<'_, '_> {
    fn around(&mut self, of: &StoredSymbol) -> Result<Option<Neighbour>, QueryError> {
        self.catalog.file(&*self.store, &of.path)?;
        Ok(self.catalog.holder_around(of))
    }

    fn callers(&mut self, of: &StoredSymbol) -> Result<Found, QueryError> {
        let report = ask_references(&mut *self.store, self.context, of.clone(), false, self.pool)?;
        note_gave_way(&mut self.gave_way, &report.answer);
        let references = match report.answer.outcome {
            Outcome::Found(references) => references,
            Outcome::Empty => return Ok(Found::default()),
            other => {
                return Ok(Found {
                    neighbours: Vec::new(),
                    note: Some(other.state().replace('_', " ")),
                });
            }
        };
        let mut neighbours = Vec::new();
        for reference in references.iter().filter(|reference| !reference.is_external) {
            let enclosing =
                self.catalog
                    .enclosing(&*self.store, &reference.path, reference.span.start)?;
            let neighbour = match enclosing {
                Some(symbol) if symbol.id == of.id => continue,
                Some(symbol) => Neighbour::Symbol(symbol),
                // An import names the symbol without using it.
                None if self
                    .catalog
                    .is_import(&reference.path, reference.span.start.line) =>
                {
                    continue;
                }
                None if self.catalog.file(&*self.store, &reference.path)?.is_none() => {
                    let position = reference.span.start;
                    let outside = &mut self.catalog.outside;
                    match outside.definition_at(&mut *self.store, &reference.path, position)? {
                        Some(symbol) if symbol.id == of.id => continue,
                        Some(symbol) => Neighbour::Outside(symbol),
                        None => Neighbour::Unindexed(reference.path.clone()),
                    }
                }
                None => Neighbour::File(reference.path.clone()),
            };
            if !neighbours.contains(&neighbour) {
                neighbours.push(neighbour);
            }
        }
        Ok(Found {
            neighbours,
            note: None,
        })
    }

    fn callees(&mut self, of: &StoredSymbol) -> Result<Found, QueryError> {
        let Some((body, first_line)) = self.catalog.body(of) else {
            return Ok(unreadable(of));
        };
        let candidates = self.candidates(of, &body, first_line)?;
        let asked = candidates.asked.len();
        let mut neighbours = Vec::new();
        let mut unanswered = BTreeSet::new();
        for position in candidates.asked {
            match self.defined_at(of, position)? {
                Ok(symbols) => push_new(&mut neighbours, symbols, of),
                Err(state) => {
                    unanswered.insert(state);
                }
            }
        }
        let mut notes: Vec<String> = unanswered.into_iter().collect();
        if candidates.left_unasked > 0 {
            notes.push(unasked_note(asked, candidates.left_unasked));
        }
        let note = (!notes.is_empty()).then(|| notes.join(", "));
        Ok(Found { neighbours, note })
    }
}

impl ServerNeighbours<'_, '_> {
    /// Where to ask: the first use of each name in the body that names an
    /// indexed symbol, after the symbol's own name.
    fn candidates(
        &mut self,
        of: &StoredSymbol,
        body: &str,
        first_line: u32,
    ) -> Result<Candidates, QueryError> {
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        for word in code_words(body, first_line, of.language) {
            let is_candidate = word.name != of.symbol.name
                && word.position > of.symbol.name_span.start
                && !seen.contains(&word.name)
                && self.catalog.names_a_symbol(&*self.store, &word.name)?;
            if is_candidate {
                seen.insert(word.name);
                names.push(word.position);
            }
        }
        Ok(Candidates::within(self.max_names, names))
    }

    /// The indexed symbols the name at `position` is defined as, or why the
    /// server could not say.
    fn defined_at(
        &mut self,
        of: &StoredSymbol,
        position: Position,
    ) -> Result<Result<Vec<StoredSymbol>, String>, QueryError> {
        let report = find_definitions(
            &mut *self.store,
            self.context,
            &of.path,
            position,
            self.pool,
        )?;
        note_gave_way(&mut self.gave_way, &report.answer);
        Ok(match report.answer.outcome {
            Outcome::Found(targets) => Ok(targets
                .into_iter()
                .filter_map(|target| target.symbol)
                .collect()),
            Outcome::Empty => Ok(Vec::new()),
            other => Err(other.state().replace('_', " ")),
        })
    }
}

/// Notes which server gave `answer` when it was not the first one asked,
/// the first having been too slow.
fn note_gave_way<T>(gave_way: &mut BTreeSet<String>, answer: &Answered<T>) {
    let Some(provenance) = &answer.provenance else {
        return;
    };
    for slow in &answer.slow_providers {
        let answered = &provenance.provider_id;
        gave_way.insert(format!("{answered} answered in place of {slow}"));
    }
}

/// Adds the symbols not already there, other than `of` itself and its own
/// members (a type does not use its methods).
fn push_new(neighbours: &mut Vec<Neighbour>, symbols: Vec<StoredSymbol>, of: &StoredSymbol) {
    let others = symbols
        .into_iter()
        .filter(|symbol| symbol.id != of.id && !contains(of, symbol));
    for symbol in others {
        let neighbour = Neighbour::Symbol(symbol);
        if !neighbours.contains(&neighbour) {
            neighbours.push(neighbour);
        }
    }
}

fn unreadable(symbol: &StoredSymbol) -> Found {
    Found {
        neighbours: Vec::new(),
        note: Some(format!("{} could not be read", symbol.path)),
    }
}

/// Relationships from names: a symbol uses another if its body mentions the
/// other's name.
struct NameNeighbours {
    catalog: Catalog,
    /// Every symbol that can call, with the names its body mentions; read
    /// when first needed. A constant or variable can: its initializer runs,
    /// and code often calls through one, such as a service layer built from
    /// anonymous functions.
    mentions: Option<Vec<(StoredSymbol, Mentions)>>,
}

impl NameNeighbours {
    fn new(catalog: Catalog) -> Self {
        Self {
            catalog,
            mentions: None,
        }
    }

    fn mentions(&mut self) -> &[(StoredSymbol, Mentions)] {
        if self.mentions.is_none() {
            let callers: Vec<StoredSymbol> = self
                .catalog
                .by_file
                .values()
                .flatten()
                .flatten()
                .filter(|symbol| {
                    matches!(
                        symbol.symbol.kind,
                        SymbolKind::Function
                            | SymbolKind::Method
                            | SymbolKind::Constant
                            | SymbolKind::Variable
                    )
                })
                .cloned()
                .collect();
            let mut read = Vec::with_capacity(callers.len());
            for symbol in callers {
                let names = names_in(&mut self.catalog, &symbol);
                read.push((symbol, names));
            }
            self.mentions = Some(read);
        }
        self.mentions.as_deref().unwrap_or_default()
    }
}

impl Neighbours for NameNeighbours {
    fn around(&mut self, of: &StoredSymbol) -> Result<Option<Neighbour>, QueryError> {
        Ok(self.catalog.holder_around(of))
    }

    fn callers(&mut self, of: &StoredSymbol) -> Result<Found, QueryError> {
        let name = of.symbol.name.clone();
        let needs_call = is_callable(of);
        let is_shared = self.catalog.defined(&name).is_none();
        // A name many symbols share must come with its type's name too.
        let container = of
            .symbol
            .qualified_name
            .rsplit_once('.')
            .map(|(container, _)| container.rsplit('.').next().unwrap_or(container).to_owned())
            .filter(|_| is_shared);
        let matching: Vec<StoredSymbol> = self
            .mentions()
            .iter()
            .filter(|(symbol, mentions)| {
                symbol.id != of.id
                    && same_language(symbol, of)
                    && mentions.uses(&name, needs_call)
                    && container
                        .as_ref()
                        .is_none_or(|container| mentions.uses(container, false))
            })
            .map(|(symbol, _)| symbol.clone())
            .collect();
        let neighbours = innermost(matching)
            .into_iter()
            .filter(|symbol| !contains(symbol, of))
            .map(Neighbour::Symbol)
            .collect();
        let note = (is_shared && container.is_none()).then(|| {
            format!(
                "`{name}` names more than {MAX_DEFINITIONS} symbols, so callers may be unrelated"
            )
        });
        Ok(Found { neighbours, note })
    }

    fn callees(&mut self, of: &StoredSymbol) -> Result<Found, QueryError> {
        let Some((body, first_line)) = self.catalog.body(of) else {
            return Ok(unreadable(of));
        };
        let mut neighbours = Vec::new();
        let mentions = Mentions::of(&code_words(&body, first_line, of.language));
        for (name, called) in &mentions.0 {
            if name == &of.symbol.name {
                continue;
            }
            let Some(defined) = self.catalog.defined(name) else {
                continue;
            };
            let used = defined.iter().filter(|symbol| {
                symbol.id != of.id
                    && same_language(symbol, of)
                    && !contains(of, symbol)
                    && (*called || !is_callable(symbol))
            });
            neighbours.extend(used.cloned().map(Neighbour::Symbol));
        }
        Ok(Found {
            neighbours,
            note: None,
        })
    }
}

/// The names a symbol's code mentions.
fn names_in(catalog: &mut Catalog, symbol: &StoredSymbol) -> Mentions {
    let Some((body, line)) = catalog.body(symbol) else {
        return Mentions::default();
    };
    Mentions::of(&code_words(&body, line, symbol.language))
}

/// The names some code mentions, each with whether it is ever called.
#[derive(Debug, Default)]
struct Mentions(BTreeMap<String, bool>);

impl Mentions {
    fn of(words: &[Word]) -> Self {
        let mut names = BTreeMap::new();
        for word in words {
            *names.entry(word.name.clone()).or_insert(false) |= word.is_call;
        }
        Self(names)
    }

    /// Whether the code uses `name`: calls it, when `as_call`.
    fn uses(&self, name: &str, as_call: bool) -> bool {
        self.0.get(name).is_some_and(|called| *called || !as_call)
    }
}

/// Whether two symbols are in one language, as far as a use by name goes:
/// TypeScript with and without JSX count as one.
fn same_language(left: &StoredSymbol, right: &StoredSymbol) -> bool {
    left.language.family() == right.language.family()
}

/// Whether a symbol is used by calling it, so only a call counts as a use.
fn is_callable(symbol: &StoredSymbol) -> bool {
    matches!(
        symbol.symbol.kind,
        SymbolKind::Function | SymbolKind::Method
    )
}

/// Whether `outer`'s definition contains `inner`'s.
fn contains(outer: &StoredSymbol, inner: &StoredSymbol) -> bool {
    outer.path == inner.path
        && outer.symbol.span.start <= inner.symbol.span.start
        && inner.symbol.span.end <= outer.symbol.span.end
}

/// Symbols that contain none of the others: a method mentioning a name is
/// the caller, not also the class around it.
fn innermost(symbols: Vec<StoredSymbol>) -> Vec<StoredSymbol> {
    let kept: Vec<bool> = symbols
        .iter()
        .map(|outer| {
            !symbols
                .iter()
                .any(|inner| inner.id != outer.id && contains(outer, inner))
        })
        .collect();
    symbols
        .into_iter()
        .zip(kept)
        .filter_map(|(symbol, keep)| keep.then_some(symbol))
        .collect()
}

/// An identifier in code, where it starts, and whether it is called.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    name: String,
    position: Position,
    is_call: bool,
}

/// The identifiers in `text`'s code, outside comments and string literals.
/// `first_line` is the line `text` starts on, counting from 0; columns are
/// UTF-8 bytes, as positions are.
fn code_words(text: &str, first_line: u32, language: Language) -> Vec<Word> {
    let mut found = Vec::new();
    let mut open_block = None;
    for (offset, line) in text.lines().enumerate() {
        let line_number = first_line + u32::try_from(offset).unwrap_or(u32::MAX);
        let code = mask_comments_and_strings(line, language, &mut open_block);
        for (column, word) in words(&code) {
            let after = code[column + word.len()..].trim_start();
            found.push(Word {
                name: word.to_owned(),
                position: Position {
                    line: line_number,
                    column: u32::try_from(column).unwrap_or(u32::MAX),
                },
                is_call: after.starts_with('(') || after.starts_with("::<"),
            });
        }
    }
    found
}

/// `line` with comments and string literals blanked out, byte for byte, so
/// columns still match. `open_block` carries a block comment or Python
/// triple-quoted string from one line to the next, as its closing text.
fn mask_comments_and_strings(
    line: &str,
    language: Language,
    open_block: &mut Option<&'static str>,
) -> String {
    let lexicon = languages::lexicon(language);
    let mut code = line.as_bytes().to_vec();
    let mut index = 0;
    while index < line.len() {
        let rest = &line[index..];
        let masked = if let Some(end) = *open_block {
            rest.find(end).map_or(rest.len(), |at| {
                *open_block = None;
                at + end.len()
            })
        } else if rest.starts_with(lexicon.line_comment) {
            rest.len()
        } else if let Some((opener, closer)) = block_opener(rest, lexicon) {
            *open_block = Some(closer);
            opener.len()
        } else if let Some(length) = string_length(rest, lexicon) {
            length
        } else {
            index += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        code[index..index + masked].fill(b' ');
        index += masked;
    }
    String::from_utf8(code).unwrap_or_default()
}

/// A block comment or triple-quoted string starting here: what opened it
/// and what closes it.
fn block_opener(rest: &str, lexicon: Lexicon) -> Option<(&'static str, &'static str)> {
    lexicon
        .blocks
        .iter()
        .find(|(opener, _)| rest.starts_with(opener))
        .copied()
}

/// The length of a string literal starting here, through its closing quote
/// or the end of the line.
fn string_length(rest: &str, lexicon: Lexicon) -> Option<usize> {
    let quote = rest.chars().next()?;
    let is_quote =
        quote == '"' || quote == '`' || (quote == '\'' && lexicon.quotes_with_apostrophe);
    if !is_quote {
        return None;
    }
    let mut escaped = false;
    for (offset, character) in rest.char_indices().skip(1) {
        match character {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            _ if character == quote => return Some(offset + 1),
            _ => {}
        }
    }
    Some(rest.len())
}

/// The identifiers in one line, with the byte column each starts at.
fn words(line: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut start = None;
    for (column, character) in line.char_indices().chain([(line.len(), ' ')]) {
        let is_part = character.is_alphanumeric() || character == '_';
        match (start, is_part) {
            (None, true) => start = Some(column),
            (Some(begin), false) => {
                let word = &line[begin..column];
                if word.chars().next().is_some_and(|first| !first.is_numeric()) {
                    found.push((begin, word));
                }
                start = None;
            }
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemma_model::{Language, Span, Symbol};
    use lemma_store::SymbolId;

    fn symbol(id: u128, qualified: &str, path: &str, lines: (u32, u32)) -> StoredSymbol {
        let name = qualified.rsplit('.').next().unwrap_or(qualified);
        let start = Position {
            line: lines.0,
            column: 0,
        };
        let end = Position {
            line: lines.1,
            column: 0,
        };
        StoredSymbol {
            id: SymbolId::from(id),
            path: path.to_owned(),
            language: Language::Python,
            symbol: Symbol {
                name: name.to_owned(),
                qualified_name: qualified.to_owned(),
                kind: SymbolKind::Function,
                span: Span { start, end },
                name_span: Span { start, end: start },
            },
        }
    }

    /// `charge` is called by `checkout`, which `main` calls; `charge` calls
    /// `send`.
    struct Fixed {
        symbols: Vec<StoredSymbol>,
        /// The symbols that are in files outside the snapshot.
        outside: Vec<u128>,
    }

    impl Neighbours for Fixed {
        fn around(&mut self, of: &StoredSymbol) -> Result<Option<Neighbour>, QueryError> {
            let around = holder_around(&self.symbols, of);
            Ok(around.map(|symbol| self.neighbour(symbol)))
        }

        fn callers(&mut self, of: &StoredSymbol) -> Result<Found, QueryError> {
            let callers: &[u128] = if of.id == SymbolId::from(1) {
                &[2]
            } else if of.id == SymbolId::from(2) {
                &[3]
            } else {
                &[]
            };
            Ok(self.found(callers))
        }

        fn callees(&mut self, of: &StoredSymbol) -> Result<Found, QueryError> {
            Ok(self.found(if of.id == SymbolId::from(1) {
                &[4]
            } else {
                &[]
            }))
        }
    }

    impl Fixed {
        fn neighbour(&self, symbol: StoredSymbol) -> Neighbour {
            let is_outside = |id: &u128| SymbolId::from(*id) == symbol.id;
            if self.outside.iter().any(is_outside) {
                return Neighbour::Outside(symbol);
            }
            Neighbour::Symbol(symbol)
        }

        fn found(&self, ids: &[u128]) -> Found {
            let neighbours = self
                .symbols
                .iter()
                .filter(|symbol| ids.iter().any(|id| SymbolId::from(*id) == symbol.id))
                .cloned()
                .map(|symbol| self.neighbour(symbol))
                .collect();
            Found {
                neighbours,
                note: None,
            }
        }
    }

    fn fixed() -> Fixed {
        Fixed {
            symbols: vec![
                symbol(1, "charge", "pay.py", (0, 3)),
                symbol(2, "checkout", "cart.py", (0, 3)),
                symbol(3, "main", "app.py", (0, 3)),
                symbol(4, "send", "mail.py", (0, 3)),
            ],
            outside: Vec::new(),
        }
    }

    fn options(direction: Direction, depth: usize) -> GraphOptions {
        GraphOptions {
            direction,
            depth,
            source: GraphSource::Names,
            max_nodes: 100,
            max_names: DEFAULT_MAX_NAMES,
            only: Vec::new(),
            outside: 0,
        }
    }

    #[test]
    fn a_caller_outside_the_snapshot_is_asked_about_only_when_allowed() {
        let mut neighbours = fixed();
        neighbours.outside = vec![2];
        let root = neighbours.symbols[0].clone();
        let mut allowed = options(Direction::Callers, 2);
        allowed.outside = 1;

        let named = walk(&root, &options(Direction::Callers, 2), &mut neighbours).unwrap();
        let followed = walk(&root, &allowed, &mut neighbours).unwrap();

        let labels = |graph: &UseGraph| -> Vec<String> {
            graph.nodes.iter().map(|node| node.label.clone()).collect()
        };
        assert_eq!(
            labels(&named),
            ["charge", "checkout (outside the snapshot)"]
        );
        assert!(named.notes[0].starts_with(
            "callers outside the snapshot not followed: 1; `--outside 1` follows them"
        ));
        assert_eq!(
            labels(&followed),
            ["charge", "checkout (outside the snapshot)", "main"]
        );
        assert_eq!(followed.notes, [] as [String; 0]);
    }

    #[test]
    fn what_a_caller_is_defined_inside_is_no_further_away_than_the_caller() {
        let mut neighbours = fixed();
        neighbours.symbols[1] = symbol(2, "main.checkout", "app.py", (1, 2));
        let root = neighbours.symbols[0].clone();

        let graph = walk(&root, &options(Direction::Callers, 1), &mut neighbours).unwrap();

        let labels: Vec<&str> = graph.nodes.iter().map(|node| node.label.as_str()).collect();
        assert_eq!(labels, ["charge", "main.checkout", "main"]);
    }

    #[test]
    fn a_class_is_not_a_user_of_its_methods() {
        let mut neighbours = fixed();
        neighbours.symbols[1] = symbol(2, "Cart.checkout", "app.py", (1, 2));
        neighbours.symbols[2].symbol.kind = SymbolKind::Class;
        let root = neighbours.symbols[0].clone();

        let graph = walk(&root, &options(Direction::Callers, 1), &mut neighbours).unwrap();

        let labels: Vec<&str> = graph.nodes.iter().map(|node| node.label.as_str()).collect();
        assert_eq!(labels, ["charge", "Cart.checkout"]);
    }

    #[test]
    fn a_definition_outside_the_snapshot_is_labelled_so() {
        let node = graph_node(&Neighbour::Outside(symbol(
            2,
            "backfill",
            "scripts/backfill.py",
            (1, 3),
        )));

        assert_eq!(node.label, "backfill (outside the snapshot)");
    }

    #[test]
    fn an_empty_caller_graph_says_the_indexed_files_do_not_mention_the_symbol() {
        let root = symbol(1, "Billing.charge", "pay.py", (0, 3));

        let note = empty_name_graph_note(&root, Direction::Callers);

        assert!(note.starts_with("no indexed file mentions `charge`; files outside the snapshot"));
    }

    #[test]
    fn a_reference_outside_the_snapshot_is_labelled_so() {
        let node = graph_node(&Neighbour::Unindexed("tests/test_pay.py".to_owned()));

        assert_eq!(node.label, "tests/test_pay.py (outside the snapshot)");
    }

    #[test]
    fn only_the_kinds_asked_for_are_shown() {
        let mut neighbours = fixed();
        neighbours.symbols[3].symbol.kind = SymbolKind::Field;
        let root = neighbours.symbols[0].clone();
        let mut only_calls = options(Direction::Callees, 1);
        only_calls.only = vec![SymbolKind::Function, SymbolKind::Method];

        let graph = walk(&root, &only_calls, &mut neighbours).unwrap();

        assert_eq!(graph.nodes.len(), 1);
    }

    #[test]
    fn uses_are_followed_both_ways_to_the_depth_asked() {
        let mut neighbours = fixed();
        let root = neighbours.symbols[0].clone();

        let shallow = walk(&root, &options(Direction::Both, 1), &mut neighbours).unwrap();
        let deep = walk(&root, &options(Direction::Callers, 2), &mut neighbours).unwrap();

        let pairs = |graph: &UseGraph| -> Vec<(String, String)> {
            graph
                .relationships
                .iter()
                .map(|relationship| (relationship.from.clone(), relationship.to.clone()))
                .collect()
        };
        let node = |id: u128| format!("symbol:{}", SymbolId::from(id));
        assert_eq!(pairs(&shallow), [(node(1), node(4)), (node(2), node(1))]);
        assert_eq!(pairs(&deep), [(node(2), node(1)), (node(3), node(2))]);
        assert_eq!(shallow.root, Some(node(1)));
    }

    #[test]
    fn a_body_naming_more_symbols_than_are_asked_about_says_how_many_are_left() {
        let count = u32::try_from(DEFAULT_MAX_NAMES).unwrap() + 40;
        let names: Vec<Position> = (0..count)
            .map(|line| Position { line, column: 0 })
            .collect();

        let candidates = Candidates::within(DEFAULT_MAX_NAMES, names);

        assert_eq!(candidates.asked.len(), DEFAULT_MAX_NAMES);
        assert_eq!(candidates.asked[0], Position { line: 0, column: 0 });
        assert_eq!(candidates.left_unasked, 40);
        let note = unasked_note(candidates.asked.len(), candidates.left_unasked);
        assert!(note.contains("40 after them are missing"), "{note}");
        assert!(
            note.contains("`--max-names 240` asks about them all"),
            "{note}"
        );
    }

    #[test]
    fn a_raised_limit_asks_about_every_name_of_a_long_body() {
        let names: Vec<Position> = (0..207).map(|line| Position { line, column: 0 }).collect();

        let candidates = Candidates::within(207, names);

        assert_eq!(candidates.asked.len(), 207);
        assert_eq!(candidates.left_unasked, 0);
    }

    #[test]
    fn a_body_within_the_limit_is_asked_about_in_full() {
        let names = vec![
            Position { line: 3, column: 4 },
            Position { line: 5, column: 2 },
        ];

        let candidates = Candidates::within(DEFAULT_MAX_NAMES, names.clone());

        assert_eq!(
            candidates,
            Candidates {
                asked: names,
                left_unasked: 0
            }
        );
    }

    #[test]
    fn a_full_graph_is_marked_truncated() {
        let mut neighbours = fixed();
        let root = neighbours.symbols[0].clone();
        let mut small = options(Direction::Callers, 3);
        small.max_nodes = 2;

        let graph = walk(&root, &small, &mut neighbours).unwrap();

        assert_eq!(graph.nodes.len(), 2);
        assert!(graph.truncated);
    }

    #[test]
    fn words_skip_comments_and_strings_and_mark_calls() {
        let rust = "fn run() {\n    send(\"definition\", to); // calls definition\n    /* old(\n    gone() */ keep\n}";
        let python = "def run():\n    \"\"\"Docs about send.\"\"\"\n    send(to)  # not this(";

        let words = |text: &str, language| -> Vec<(String, u32, u32, bool)> {
            code_words(text, 10, language)
                .into_iter()
                .map(|word| {
                    (
                        word.name,
                        word.position.line,
                        word.position.column,
                        word.is_call,
                    )
                })
                .collect()
        };

        assert_eq!(
            words(rust, Language::Rust),
            [
                ("fn".to_owned(), 10, 0, false),
                ("run".to_owned(), 10, 3, true),
                ("send".to_owned(), 11, 4, true),
                ("to".to_owned(), 11, 23, false),
                ("keep".to_owned(), 13, 14, false),
            ]
        );
        let python_names: Vec<String> = words(python, Language::Python)
            .into_iter()
            .map(|(name, ..)| name)
            .collect();
        assert_eq!(python_names, ["def", "run", "send", "to"]);
    }

    #[test]
    fn a_class_around_a_calling_method_is_not_a_caller_too() {
        let class = symbol(1, "Cart", "cart.py", (0, 9));
        let method = symbol(2, "Cart.pay", "cart.py", (2, 5));

        let kept = innermost(vec![class, method.clone()]);

        assert_eq!(kept, [method]);
    }
}
