//! Running commands, with whatever a long-lived process can keep warm
//! between them: open databases and running language servers.
//!
//! The same code runs a command in this process or inside the daemon. Paths
//! and the executable search path come from the [`Invocation`], never from
//! the process environment, because the daemon serves commands started from
//! many directories and shells.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use lemma_index::LiveIndex;
use lemma_index::retention::Retention;
use lemma_model::{Language, Outcome, Position, SymbolKind};
use lemma_providers::ProviderRegistry;
use lemma_query::{
    IdlePolicy, LookupContext, LookupOptions, ServerState, SessionPool, SymbolResolution,
    SymbolSearch, SymbolSelector, UsesAnswer, WarmUp, WhenSlow,
};
use lemma_store::{
    FactStore, IdPrefix, NameMatch, Store, StoreError, StoredMember, StoredSnapshot, StoredSymbol,
    SymbolFilter,
};

mod lsp;

use crate::addresses;
use crate::anchors::UsesRequest;
use crate::cli::{
    Cli, Command, DaemonAction, DaemonArgs, DefinitionArgs, GraphArgs, GraphDirection,
    GraphDrawing, GraphSourceArg, LookupArgs, RefsArgs, SymbolLookupArgs, SymbolTarget,
    SymbolsArgs,
};
use crate::config::Prepare;
use crate::output::{self, Format};
use crate::selection;

/// Directory, relative to an indexed root, where Lemma keeps its files.
const LEMMA_DIRECTORY: &str = ".lemma";
const INDEX_FILE: &str = "index.ls";
const PROVIDERS_FILE: &str = "providers.toml";

/// Exit code when a name matches several symbols.
pub(crate) const EXIT_AMBIGUOUS: u8 = 2;
/// Exit code when a lookup ran but could not produce an answer.
pub(crate) const EXIT_NO_ANSWER: u8 = 3;

/// How long a server started ahead of time may take to load its project.
const WARM_UP_TIMEOUT: Duration = Duration::from_secs(300);

/// Where a command was started from.
#[derive(Clone, PartialEq)]
pub(crate) struct Invocation {
    /// The caller's working directory, for relative paths.
    pub cwd: PathBuf,
    /// The caller's `PATH`, for finding language servers.
    pub path_env: Option<OsString>,
}

impl Invocation {
    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            return path.to_owned();
        }
        self.cwd.join(path)
    }
}

/// Runs commands, keeping databases open and servers warm when long-lived.
pub(crate) struct Engine {
    stores: HashMap<PathBuf, OpenStore>,
    /// Indexes kept up to date between runs, by database and root.
    live_indexes: LiveIndexes,
    pool: SessionPool,
    /// Whether to start language servers right after indexing, so the first
    /// lookup finds them ready. Only worth it in a long-lived process.
    warms_up_after_index: bool,
    /// In-memory symbol name search, by database, built in the background.
    searches: Searches,
    /// Where each indexed directory was last indexed from, by database and
    /// root, so its servers can be started again later with the same `PATH`
    /// and provider configuration.
    origins: HashMap<(PathBuf, PathBuf), Origin>,
    /// Workspaces graphs have been traced through, by description, each
    /// watched so the next trace reads only what changed since. `None` for
    /// one that could not be watched.
    traced_workspaces: HashMap<PathBuf, Option<crate::trace::TracedWorkspace>>,
    /// How many watches those workspaces may take between them, where each
    /// directory takes one. `None` sets no limit.
    graph_watches: Option<usize>,
    /// The graphs last asked through each of those workspaces, by
    /// description, the latest first and no more than
    /// `graphs_kept_ready`: what to be ready for when its files change.
    graph_asks: HashMap<PathBuf, Vec<GraphAsk>>,
    /// How many of those graphs are kept, and answered ahead where graphs
    /// are: one is kept even at none, for what bringing its index up to
    /// date gets ready.
    graphs_kept_ready: usize,
    /// The asks still to get ready for, by workspace, after its files
    /// changed: all of them until each is done, and those left when a
    /// command arrived meanwhile.
    unprepared: HashMap<PathBuf, VecDeque<GraphAsk>>,
    /// Says whether a command is waiting for this engine: getting ready
    /// for a graph gives way to it.
    is_command_waiting: Option<CommandWaiting>,
    /// How often and for how long this process got ready for graphs
    /// through each workspace, for status: what being ready costs.
    got_ready: HashMap<PathBuf, GotReady>,
    /// The workspace the graph being answered was traced through, if it
    /// was traced through one this process keeps.
    traced_through: Option<PathBuf>,
    /// The repository and language the last lookup answered from the
    /// index was about, for whoever runs the engine to have that
    /// repository's server started; see [`Engine::take_touched`].
    touched: Option<Touched>,
    /// What building exports read, so building them again after an edit
    /// parses only what changed. Made when exports are first built: routes
    /// are kept on disk too, in a directory found then.
    kept_for_exports: Option<lemma_graph::exports::Kept>,
}

/// What getting ready for graphs through one workspace has taken.
#[derive(Default)]
struct GotReady {
    /// How many times files changed and settled.
    changes: u32,
    /// How long getting ready took in all.
    took: Duration,
    /// How many times it stopped for a command.
    gave_way: u32,
}

/// Says whether a command is waiting to be served.
pub(crate) type CommandWaiting = Arc<dyn Fn() -> bool + Send + Sync>;

/// A graph asked through a workspace this process keeps: enough to do
/// again, unasked, what answering it did.
#[derive(Clone)]
struct GraphAsk {
    invocation: Invocation,
    db: Option<PathBuf>,
    providers_file: Option<PathBuf>,
    args: GraphArgs,
    /// How the index was brought up to date for it.
    indexing: Indexing,
}

impl GraphAsk {
    /// Whether `other` asks the same graph from the same place: how its
    /// index was brought up to date follows from that.
    fn is_same_as(&self, other: &Self) -> bool {
        self.invocation == other.invocation
            && self.db == other.db
            && self.providers_file == other.providers_file
            && self.args == other.args
    }
}

/// Puts `ask` first among `asks`, the graphs last asked, in place of the
/// same graph asked earlier, and lets go of those past the `most` kept.
fn keep_ask(asks: &mut Vec<GraphAsk>, ask: GraphAsk, most: usize) {
    asks.retain(|kept| !kept.is_same_as(&ask));
    asks.insert(0, ask);
    asks.truncate(most);
}

/// What building exports keeps: in this process, and each file's routes
/// also on disk beside this build's facts, when those have a place.
fn kept_for_exports() -> lemma_graph::exports::Kept {
    match crate::verify::facts_cache() {
        Some(facts) => lemma_graph::exports::Kept::stored_in(facts.directory.join("routes")),
        None => lemma_graph::exports::Kept::default(),
    }
}

/// The parts of a command that decide which language servers it can use.
#[derive(Debug, Clone)]
struct Origin {
    path_env: Option<OsString>,
    cwd: PathBuf,
    providers_file: Option<PathBuf>,
}

impl Origin {
    /// Built-in providers plus the given file or the project's own,
    /// resolving executables on the caller's `PATH`.
    fn registry(&self, root: &Path) -> anyhow::Result<ProviderRegistry> {
        let registry = match &self.providers_file {
            Some(file) => {
                if !file.is_file() {
                    bail!("provider configuration {} does not exist", file.display());
                }
                ProviderRegistry::load(file)?
            }
            None => ProviderRegistry::load(&root.join(LEMMA_DIRECTORY).join(PROVIDERS_FILE))?,
        };
        Ok(match &self.path_env {
            Some(path) => registry.with_search_path(path.clone(), self.cwd.clone()),
            None => registry,
        })
    }
}

/// The indexes a process keeps up to date between runs, by database and
/// root. Engines of one process share them, so that a directory is watched
/// and read once however many of them answer about it.
type LiveIndexes = Arc<Mutex<HashMap<(PathBuf, PathBuf), LiveIndex>>>;

/// The in-memory symbol name searches of a process, by database, shared
/// by its engines as its [`LiveIndexes`] are: one copy however many search.
type Searches = Arc<Mutex<HashMap<PathBuf, Arc<Mutex<SearchSlot>>>>>;

/// The slot for `db_path`'s search in `searches`, empty until one is built.
fn search_slot(searches: &Searches, db_path: &Path) -> Arc<Mutex<SearchSlot>> {
    Arc::clone(lock(searches).entry(db_path.to_path_buf()).or_default())
}

/// A database's in-memory search: the one ready to use, and the snapshot
/// fingerprint of one being built.
#[derive(Default)]
struct SearchSlot {
    ready: Option<SymbolSearch>,
    building: Option<String>,
}

/// A database connection, reopened if the file is replaced, as `lemma index`
/// does when rebuilding an index written by another version.
struct OpenStore {
    store: Store,
    inode: Option<u64>,
}

/// A repository's code in one language, which a lookup was about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Touched {
    /// The repository's directory.
    pub root: PathBuf,
    pub language: Language,
}

impl Engine {
    /// An engine for a single command.
    pub fn one_shot() -> Self {
        Self {
            stores: HashMap::new(),
            live_indexes: LiveIndexes::default(),
            pool: SessionPool::for_one_lookup(),
            warms_up_after_index: false,
            searches: Searches::default(),
            origins: HashMap::new(),
            traced_workspaces: HashMap::new(),
            graph_watches: None,
            graph_asks: HashMap::new(),
            graphs_kept_ready: 1,
            unprepared: HashMap::new(),
            is_command_waiting: None,
            got_ready: HashMap::new(),
            traced_through: None,
            touched: None,
            kept_for_exports: None,
        }
    }

    /// An engine that serves many commands over time, as in the daemon.
    pub fn long_lived() -> Self {
        Self {
            stores: HashMap::new(),
            live_indexes: LiveIndexes::default(),
            pool: SessionPool::long_lived(),
            warms_up_after_index: true,
            searches: Searches::default(),
            origins: HashMap::new(),
            traced_workspaces: HashMap::new(),
            graph_watches: None,
            graph_asks: HashMap::new(),
            graphs_kept_ready: 1,
            unprepared: HashMap::new(),
            is_command_waiting: None,
            got_ready: HashMap::new(),
            traced_through: None,
            touched: None,
            kept_for_exports: None,
        }
    }

    /// Sets how many watches the workspaces graphs are traced through may
    /// take between them (`None` for no limit). A change lets go of the
    /// workspaces watched so far: each is watched again, within the new
    /// number, when a graph is next traced through it.
    pub fn set_graph_watches(&mut self, watches: Option<usize>) {
        if self.graph_watches == watches {
            return;
        }
        self.graph_watches = watches;
        self.traced_workspaces.clear();
        self.graph_asks.clear();
        self.unprepared.clear();
        self.got_ready.clear();
    }

    /// Sets what lookups do about a language server that does not answer
    /// in time.
    pub fn set_when_slow(&mut self, when_slow: WhenSlow) {
        self.pool.set_when_slow(when_slow);
    }

    /// Sets how many of the graphs last asked through a workspace are kept
    /// and, where graphs are answered ahead, answered once its files
    /// change. Fewer lets go of the oldest kept now.
    pub fn set_graphs_kept_ready(&mut self, kept_ready: usize) {
        self.graphs_kept_ready = kept_ready;
        for asks in self.graph_asks.values_mut() {
            asks.truncate(kept_ready.max(1));
        }
    }

    /// An engine beside this one in the same process, for lookups that
    /// ask no provider: it shares this one's indexes, and so answers from
    /// an index that is up to date while this one waits for a provider.
    pub fn beside(&self) -> Self {
        let mut engine = Self::long_lived();
        engine.live_indexes = Arc::clone(&self.live_indexes);
        engine.searches = Arc::clone(&self.searches);
        engine
    }

    /// The repository and language the last symbol search or outline was
    /// about, once. Such a lookup is answered from the index, and is
    /// usually followed by one that asks the repository's language server:
    /// started now, the server loads the project while the answer is being
    /// read. A long-lived engine records it; one made for a single command
    /// would not be there for the next.
    pub fn take_touched(&mut self) -> Option<Touched> {
        self.touched.take()
    }

    /// Has getting ready for graphs give way to commands: `is_waiting`
    /// says whether one is waiting to be served.
    pub fn give_way_when(&mut self, is_waiting: CommandWaiting) {
        self.is_command_waiting = Some(is_waiting);
    }

    /// Gets ready for the next graph through each workspace whose files
    /// changed and have settled, as far as `prepare` says, by doing ahead
    /// what the graphs last asked through it would do when asked again. A
    /// workspace no graph was asked through within `asked_within` (`None`
    /// for however long ago) is left alone. It stops when a command is
    /// waiting, and goes on from there when next called. Whether any
    /// workspace is being kept ready, so the caller knows to look again
    /// soon.
    pub fn prepare_graphs(
        &mut self,
        prepare: Prepare,
        asked_within: Option<Duration>,
        now: Instant,
    ) -> bool {
        if prepare == Prepare::Off {
            return false;
        }
        let mut is_any_kept_ready = false;
        for (manifest, traced) in &mut self.traced_workspaces {
            let Some(traced) = traced else {
                continue;
            };
            if asked_within.is_some_and(|within| traced.idle_for(now) >= within) {
                continue;
            }
            is_any_kept_ready = true;
            if !traced.has_settled_changes(now) {
                continue;
            }
            // Every ask kept is to be answered again, whatever was left of
            // an earlier change.
            let asks = self.graph_asks.get(manifest).cloned().unwrap_or_default();
            self.unprepared.insert(manifest.clone(), asks.into());
            self.got_ready.entry(manifest.clone()).or_default().changes += 1;
        }
        let mut manifests: Vec<PathBuf> = self.unprepared.keys().cloned().collect();
        manifests.sort();
        for manifest in manifests {
            self.prepare_graph(&manifest, prepare);
        }
        is_any_kept_ready
    }

    /// Whether a command is waiting for this engine.
    fn is_command_waiting(&self) -> bool {
        self.is_command_waiting
            .as_ref()
            .is_some_and(|is_waiting| is_waiting())
    }

    /// Does ahead what the graphs last asked through the workspace
    /// described at `manifest`, and not yet got ready for, would do if
    /// asked now, the latest first: bring the index up to date, and, when
    /// `prepare` says so, answer them, for what that reads and keeps.
    /// Nothing is shown, and a failure is left for the ask to meet. A
    /// command that arrives stops it before the next language server is
    /// asked, and the asks not done are kept for the next call.
    fn prepare_graph(&mut self, manifest: &Path, prepare: Prepare) {
        let Some(mut asks) = self.unprepared.remove(manifest) else {
            return;
        };
        let traced_at = self.traced_at(manifest);
        let started = Instant::now();
        for traced in self.traced_workspaces.values_mut().flatten() {
            traced.begin_ask();
        }
        self.pool.interrupt_when(self.is_command_waiting.clone());
        while let Some(ask) = asks.front() {
            if self.is_command_waiting() {
                break;
            }
            let prepared = self.prepare_ask(ask, prepare);
            if self.is_command_waiting() {
                break;
            }
            let symbol = &ask.args.target.symbol;
            if let Err(error) = prepared {
                log::debug!("not ready for graph {symbol}: {error:#}");
            }
            asks.pop_front();
        }
        self.pool.interrupt_when(None);
        // Getting ready is not being asked: the workspace is let go, and
        // no longer kept ready, by when a graph was last asked for.
        let traced = self.traced_workspaces.get_mut(manifest);
        if let (Some(at), Some(traced)) = (traced_at, traced.and_then(Option::as_mut)) {
            traced.set_traced_at(at);
        }
        let took = started.elapsed();
        let left = asks.len();
        log::debug!(
            "got ready for graphs through {} for {took:.0?}; {left} left",
            manifest.display()
        );
        let got_ready = self.got_ready.entry(manifest.to_path_buf()).or_default();
        got_ready.took += took;
        if !asks.is_empty() {
            got_ready.gave_way += 1;
            self.unprepared.insert(manifest.to_path_buf(), asks);
        }
    }

    /// Does ahead what answering `ask` would do now, as far as `prepare`
    /// says, showing nothing.
    fn prepare_ask(&mut self, ask: &GraphAsk, prepare: Prepare) -> anyhow::Result<()> {
        let request = Request {
            invocation: &ask.invocation,
            db: ask.db.clone(),
            providers_file: ask.providers_file.clone(),
            format: Format::Text,
        };
        self.refresh_index(&request, ask.indexing, &mut io::sink())?;
        if prepare == Prepare::Graph && self.graphs_kept_ready > 0 {
            self.graph(&request, ask.args.clone(), &mut io::sink())?;
        }
        Ok(())
    }

    /// When a graph was last traced through the workspace described at
    /// `manifest`, if this process keeps it.
    fn traced_at(&self, manifest: &Path) -> Option<Instant> {
        let traced = self.traced_workspaces.get(manifest)?.as_ref()?;
        Some(traced.traced_at())
    }

    /// Stops every language server.
    pub fn shutdown(self) {
        self.pool.shutdown();
    }

    /// Runs one command, writing its output to `out`. Returns the exit code.
    pub fn execute(
        &mut self,
        cli: Cli,
        invocation: &Invocation,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let request = Request::new(&cli, invocation);
        for traced in self.traced_workspaces.values_mut().flatten() {
            traced.begin_ask();
        }
        match cli.command {
            Command::Index {
                path,
                keep,
                ttl,
                no_clone,
            } => {
                let path = invocation.resolve(&path);
                let indexing = command_indexing(keep, &ttl, no_clone, &path)?;
                self.index(&request, &path, indexing, out)
            }
            Command::Symbols(args) => {
                self.refresh_index(&request, Indexing::FilesOnly, out)?;
                self.symbols(&request, args, out)
            }
            Command::Outline { path } => {
                self.refresh_index(&request, Indexing::FilesOnly, out)?;
                self.outline(&request, &path, out)
            }
            Command::Refs(args) => {
                self.refresh_index(&request, refresh_for(&args.target), out)?;
                self.references(&request, args, out)
            }
            Command::Definition(args) => {
                self.refresh_index(&request, Indexing::FilesOnly, out)?;
                self.definition(&request, &args, out)
            }
            Command::Implementations(args) => {
                self.refresh_index(&request, refresh_for(&args.target), out)?;
                self.implementations(&request, args, out)
            }
            Command::Signature(args) => {
                self.refresh_index(&request, refresh_for(&args.target), out)?;
                self.signature(&request, args, out)
            }
            Command::Graph(args) => self.asked_graph(&request, args, out),
            Command::Providers => self.providers(&request, out),
            Command::Daemon(DaemonArgs {
                action: Some(DaemonAction::Lsp(args)),
                ..
            }) => self.lsp(&request, args, out),
            Command::Daemon(_)
            | Command::Mcp
            | Command::Verify(_)
            | Command::Map(_)
            | Command::Check(_)
            | Command::Lsp(_) => {
                bail!("this command runs in its own process, not in the daemon")
            }
        }
    }

    /// Answers a graph asked for, after bringing the index up to date for
    /// it, and, in a process that stays, keeps the ask by the workspace it
    /// was traced through: what to be ready for once files change there.
    fn asked_graph(
        &mut self,
        request: &Request<'_>,
        args: GraphArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        // Callers read the exports only as `refs` does, for what links to
        // the symbol; callees follow every export's links.
        let indexing = match args.direction {
            GraphDirection::Callers => refresh_for(&args.target),
            _ => Indexing::Refresh,
        };
        // A drawing is piped to a renderer, which a warning would break.
        if matches!(args.format, GraphDrawing::Tree) {
            self.refresh_index(request, indexing, out)?;
        } else {
            self.refresh_index(request, indexing, &mut io::sink())?;
        }
        let ask = self.warms_up_after_index.then(|| GraphAsk {
            invocation: request.invocation.clone(),
            db: request.db.clone(),
            providers_file: request.providers_file.clone(),
            args: args.clone(),
            indexing,
        });
        self.traced_through = None;
        let answered = self.graph(request, args, out);
        if let (Some(ask), Some(manifest)) = (ask, self.traced_through.take()) {
            let most = self.graphs_kept_ready.max(1);
            keep_ask(self.graph_asks.entry(manifest).or_default(), ask, most);
        }
        answered
    }

    /// Brings the index a query reads up to date with its files first, so a
    /// query never answers from, or refuses over, a file edited since
    /// `lemma index`. Files whose size and times are unchanged cost a `stat`
    /// each. An index given with `--db` is left as it is: what it indexes is
    /// not known from its location.
    fn refresh_index(
        &mut self,
        request: &Request<'_>,
        indexing: Indexing,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        if request.db.is_some() {
            return Ok(());
        }
        // Without an index the query reports that itself.
        let Ok(db_path) = request.find_index() else {
            return Ok(());
        };
        let Some(root) = db_path.parent().and_then(Path::parent) else {
            return Ok(());
        };
        let root = root.to_path_buf();
        // A refresh that fails (a description mid-edit, a pin that needs a
        // fetch while offline) leaves the index as it was: the query still
        // answers from it, and says why it may be out of date.
        let Err(error) = self.index(request, &root, indexing, &mut io::sink()) else {
            return Ok(());
        };
        log::warn!(
            "could not refresh the index of {}: {error:#}",
            root.display()
        );
        // JSON output has no place for a note, so it stays in the log.
        if request.format == Format::Json {
            return Ok(());
        }
        writeln!(out, "{}", stale_index_warning(&format!("{error:#}")))
    }

    fn index(
        &mut self,
        request: &Request<'_>,
        path: &Path,
        indexing: Indexing,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let (root, lemma_path) = selection::locate(path)?;
        let source = lemma_path
            .as_deref()
            .map(|file| selection::read_description(file, indexing.cloning()))
            .transpose()?;
        if let (Some(source), Some(lemma_path)) = (&source, &lemma_path) {
            if selection::is_workspace(source) {
                return self.index_workspace(request, lemma_path, indexing, out);
            }
        }
        let db_path = match &request.db {
            Some(db) => db.clone(),
            None => default_index_path(&root)?,
        };
        if matches!(indexing, Indexing::FilesOnly) {
            self.index_files(&db_path, &root, source.as_ref())?;
            return Ok(0);
        }
        let indexed = self.index_repository(&db_path, &root, source.as_ref(), None)?;
        if let Indexing::Command(retention, _) = indexing {
            self.apply_retention(&db_path, &root, retention)?;
        }
        let mut warnings: Vec<String> = source
            .is_none()
            .then(|| selection::MISSING_DESCRIPTION.to_owned())
            .into_iter()
            .collect();
        warnings.extend(indexed.exports.warnings.iter().cloned());
        let report = output::IndexReport {
            summary: &indexed.summary,
            exports: &indexed.exports,
            warnings: &warnings,
        };
        output::index_summary(out, &report, &db_path, request.format)?;
        if self.warms_up_after_index {
            let origin = request.origin();
            let summary = &indexed.summary;
            // A query's refresh starts no servers: the query starts the one it
            // needs.
            if matches!(indexing, Indexing::Command(..)) {
                let languages: Vec<Language> = summary.files_by_language.keys().copied().collect();
                self.warm_up(&db_path, &root, &languages, &origin)?;
            }
            self.origins.insert((db_path.clone(), root), origin);
            let slot = search_slot(&self.searches, &db_path);
            build_search(&slot, &db_path, &summary.snapshot.fingerprint);
        }
        Ok(0)
    }

    /// Indexes the code `source`'s services are made of under `root` into
    /// `db_path`, with their exports; without a description, every
    /// supported file, with no exports.
    fn index_repository(
        &mut self,
        db_path: &Path,
        root: &Path,
        source: Option<&lemma_graph::config::LemmaFile>,
        states: Option<&lemma_graph::adapters::States>,
    ) -> anyhow::Result<Indexed> {
        let summary = self.index_files(db_path, root, source)?;
        let store = store_for_writing(&mut self.stores, db_path)?;
        let exports = match source {
            Some(source) => {
                let kept = self.kept_for_exports.get_or_insert_with(kept_for_exports);
                let reading = ExportReading {
                    states,
                    kept: Some(kept),
                };
                update_exports(store, &summary, (source, root), reading)?
            }
            None => clear_exports(store, &summary)?,
        };
        Ok(Indexed { summary, exports })
    }

    /// Indexes the files `source`'s services are made of under `root` into
    /// `db_path`, leaving exports alone.
    fn index_files(
        &mut self,
        db_path: &Path,
        root: &Path,
        source: Option<&lemma_graph::config::LemmaFile>,
    ) -> anyhow::Result<lemma_index::IndexSummary> {
        let selection = match source {
            Some(source) => selection::repository_selection(source)?,
            None => lemma_index::Selection::everything(),
        };
        let key = (db_path.to_path_buf(), root.to_path_buf());
        // A changed selection starts a fresh index, whose first run walks
        // the whole tree and so drops files no longer selected.
        // Held while the index is brought up to date, and no longer: an
        // engine beside this one waits for that, never for a provider.
        let mut live_indexes = lock(&self.live_indexes);
        let is_current = live_indexes
            .get(&key)
            .is_some_and(|live| live.selection().description() == selection.description());
        if !is_current {
            // Only a long-lived engine benefits from watching the tree.
            let live = if self.warms_up_after_index {
                LiveIndex::watched(root, selection)?
            } else {
                LiveIndex::selecting(root, selection)?
            };
            live_indexes.insert(key.clone(), live);
        }
        let store = store_for_writing(&mut self.stores, db_path)?;
        let live = live_indexes
            .get_mut(&key)
            .context("the live index was lost")?;
        Ok(live.index(store)?)
    }

    /// Indexes every repository a workspace composes into its own index,
    /// then records the members and their exports and links in the
    /// workspace's index.
    fn index_workspace(
        &mut self,
        request: &Request<'_>,
        lemma_path: &Path,
        indexing: Indexing,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let root = lemma_path.parent().unwrap_or(Path::new("."));
        let cache = lemma_graph::repos::cache_directory();
        let composition =
            lemma_graph::compose::composition(lemma_path, &cache, indexing.cloning())?;
        let members = composition.members;
        if matches!(indexing, Indexing::FilesOnly) {
            let mut located = Vec::new();
            for member in &members {
                let indexed_root = member_root(member, &cache)?;
                let db_path = default_index_path(&member.root)?;
                self.index_files(&db_path, &indexed_root, Some(&member.file))?;
                located.push(stored_member(member, &indexed_root, &db_path));
            }
            if request.db.is_none() {
                self.mount_moved_members(&default_index_path(root)?, &located)?;
            }
            return Ok(0);
        }
        let mut workspace = WorkspaceIndex::default();
        let kept = self.kept_working_states(lemma_path);
        for member in &members {
            let result = self.index_member(member, &cache, kept.as_ref());
            if let (Ok(_), Indexing::Command(retention, _)) = (&result, indexing) {
                self.apply_retention(&default_index_path(&member.root)?, &member.root, retention)?;
            }
            workspace.record(member, result);
        }
        for missing in &composition.unavailable {
            workspace.lines.push(output::MemberLine::skipped(
                &missing.name,
                format!("not cloned ({})", missing.url),
            ));
        }
        let db_path = match &request.db {
            Some(db) => db.clone(),
            None => default_index_path(root)?,
        };
        let store = store_for_writing(&mut self.stores, &db_path)?;
        store.mount_workspace(&workspace.members)?;
        // A workspace's index holds its members, not code of its own: drop
        // any snapshot left from indexing the directory before it composed
        // repositories.
        for stale in store.snapshots()? {
            store.delete_snapshot(stale.id)?;
        }
        output::workspace_summary(out, &workspace.lines, &db_path, request.format)?;
        Ok(0)
    }

    /// Drops the commit snapshots `retention` no longer keeps from the index
    /// at `db_path`, whose own directory is `own_root`, and their worktrees.
    fn apply_retention(
        &mut self,
        db_path: &Path,
        own_root: &Path,
        retention: Retention,
    ) -> anyhow::Result<()> {
        let store = store_for_writing(&mut self.stores, db_path)?;
        let snapshots = store.snapshots()?;
        let kept: Vec<lemma_index::retention::Kept> = snapshots
            .iter()
            .map(|stored| lemma_index::retention::Kept {
                id: stored.id,
                root: stored.snapshot.root.clone(),
                indexed_at_ns: stored.indexed_at_ns,
            })
            .collect();
        let own = own_root
            .canonicalize()
            .unwrap_or_else(|_| own_root.to_path_buf());
        let dropped =
            lemma_index::retention::to_drop(&kept, &own.display().to_string(), retention, now_ns());
        let worktrees = lemma_graph::repos::cache_directory().join("worktrees");
        for id in dropped {
            let Some(root) = snapshots.iter().find(|stored| stored.id == id) else {
                continue;
            };
            let root = PathBuf::from(&root.snapshot.root);
            store.delete_snapshot(id)?;
            lock(&self.live_indexes).remove(&(db_path.to_path_buf(), root.clone()));
            if root.starts_with(&worktrees) && root.exists() {
                lemma_graph::repos::remove_worktree(&own, &root)?;
            }
        }
        Ok(())
    }

    /// The working states kept of the repositories of the workspace
    /// described at `workspace`, once graphs are traced through it: an
    /// index of it then asks Git about a repository only after it changed.
    fn kept_working_states(&mut self, workspace: &Path) -> Option<crate::trace::WorkingStates> {
        let manifest = workspace.canonicalize().ok()?;
        let traced = self.traced_workspaces.get_mut(&manifest)?.as_mut()?;
        Some(traced.working_states())
    }

    /// Indexes one member into the index in its clone: at its pin through a
    /// worktree, or its working directory. `kept` holds the working states
    /// of the members that are watched.
    fn index_member(
        &mut self,
        member: &lemma_graph::compose::Member,
        cache: &Path,
        kept: Option<&crate::trace::WorkingStates>,
    ) -> anyhow::Result<(StoredMember, Indexed)> {
        let indexed_root = member_root(member, cache)?;
        let db_path = default_index_path(&member.root)?;
        let states = kept.and_then(|kept| kept.of(&indexed_root));
        let indexed = self.index_repository(&db_path, &indexed_root, Some(&member.file), states)?;
        Ok((stored_member(member, &indexed_root, &db_path), indexed))
    }

    /// Mounts a workspace's members where they are now, when its index at
    /// `db_path` still has one of them somewhere else.
    ///
    /// The index records each member's directory, so a workspace that was
    /// renamed, or copied with its index, names directories that are gone or
    /// are another workspace's. Lookups read members from that record:
    /// left alone, they would find nothing, or answer about the other
    /// workspace's code.
    fn mount_moved_members(
        &mut self,
        db_path: &Path,
        located: &[StoredMember],
    ) -> anyhow::Result<()> {
        // Nothing is mounted before the first `lemma index` of a workspace.
        if !db_path.exists() {
            return Ok(());
        }
        let mounted = open_store(&mut self.stores, db_path)?.workspace_members()?;
        if !any_member_moved(&mounted, located) {
            return Ok(());
        }
        store_for_writing(&mut self.stores, db_path)?.mount_workspace(located)?;
        Ok(())
    }

    fn symbols(
        &mut self,
        request: &Request<'_>,
        args: SymbolsArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let db_path = request.find_index()?;
        let members = open_store(&mut self.stores, &db_path)?.workspace_members()?;
        let filter = SymbolFilter {
            text: args.query,
            name_match: if args.exact {
                NameMatch::Exact
            } else {
                NameMatch::Contains
            },
            kind: args.filters.kind,
            language: args.filters.language,
            path_contains: args.filters.path,
            limit: args.limit,
        };
        if !members.is_empty() {
            let found = self.workspace_symbols(&members, &filter)?;
            self.touched = found
                .first()
                .filter(|_| self.warms_up_after_index)
                .and_then(|best| touched_member(&members, best));
            output::symbols(out, &found, request.format)?;
            return Ok(0);
        }
        let (store, snapshot) = index_at(&mut self.stores, &db_path)?;
        let in_memory = match filter.name_match {
            NameMatch::Contains if self.warms_up_after_index => {
                let slot = search_slot(&self.searches, &db_path);
                search_in_memory(&slot, &db_path, store, &snapshot, &filter)?
            }
            _ => None,
        };
        let found = match in_memory {
            Some(found) => found,
            None => store.find_symbols(snapshot.id, &filter)?,
        };
        self.touched = found
            .first()
            .filter(|_| self.warms_up_after_index)
            .map(|best| Touched {
                root: PathBuf::from(&snapshot.snapshot.root),
                language: best.language,
            });
        output::symbols(out, &found, request.format)?;
        Ok(0)
    }

    fn outline(
        &mut self,
        request: &Request<'_>,
        path: &Path,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let file = request.invocation.resolve(path);
        let found = self.index_of_file(request.find_index()?, &file)?;
        let store = open_store(&mut self.stores, &found.db_path)?;
        let mut symbols = lemma_query::symbols_in_file(store, found.snapshot.id, &found.relative)?;
        self.touched = symbols
            .first()
            .filter(|_| self.warms_up_after_index)
            .map(|first| Touched {
                root: PathBuf::from(&found.snapshot.snapshot.root),
                language: first.language,
            });
        let Some(member) = found.member else {
            output::outline(out, &found.relative, &symbols, request.format)?;
            return Ok(0);
        };
        // Ids are numbered per repository, so in a workspace they name it.
        for symbol in &mut symbols {
            symbol.path = format!("{member}:{}", symbol.path);
        }
        let shown = format!("{member}:{}", found.relative);
        output::outline(out, &shown, &symbols, request.format)?;
        Ok(0)
    }

    /// The index, snapshot and snapshot-relative path to look `file` up
    /// in. From a workspace that is the index of the member holding it: the
    /// workspace's own index has no source snapshot.
    fn index_of_file(&mut self, db_path: PathBuf, file: &Path) -> anyhow::Result<FileIndex> {
        let members = open_store(&mut self.stores, &db_path)?.workspace_members()?;
        let in_member = file_in_one_member(&members, &db_path, file);
        let file = in_member.as_deref().unwrap_or(file);
        if let Some((member, relative)) = member_file(&members, file) {
            let member_db = PathBuf::from(&member.database);
            let store = open_store(&mut self.stores, &member_db)?;
            let Some(snapshot) = store.snapshot_for_root(&member.indexed_root)? else {
                bail!(
                    "{} has no index of {}; run `lemma index` on the workspace",
                    member.name,
                    member.indexed_root
                );
            };
            return Ok(FileIndex {
                db_path: member_db,
                snapshot,
                relative,
                member: Some(member.name.clone()),
            });
        }
        if let Some(first) = members.first() {
            bail!(
                "{} is in no repository of this workspace: name a file from the workspace \
                 directory, such as `{}/...`, or from inside one repository when only it has it",
                file.display(),
                Path::new(&first.root).file_name().map_or_else(
                    || first.name.clone(),
                    |name| name.to_string_lossy().into_owned()
                )
            );
        }
        let (_, snapshot) = index_at(&mut self.stores, &db_path)?;
        let relative = relative_to_root(&snapshot, file)?;
        Ok(FileIndex {
            db_path,
            snapshot,
            relative,
            member: None,
        })
    }

    fn references(
        &mut self,
        request: &Request<'_>,
        args: RefsArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let Some(located) = self.locate(request, args.target, out)? else {
            return Ok(EXIT_AMBIGUOUS);
        };
        let Located {
            db_path,
            snapshot,
            symbol: target,
            linked,
            workspace: _,
            repository,
        } = located;
        let store = open_store(&mut self.stores, &db_path)?;
        let root = snapshot.snapshot.root.clone();
        let registry = request.registry(Path::new(&root))?;
        let options = lookup_options(&args.lookup);
        let context = LookupContext {
            snapshot: &snapshot,
            registry: &registry,
            options: &options,
        };
        let mut report = lemma_query::find_references(
            store,
            &context,
            target,
            args.include_declaration,
            &mut self.pool,
        )?;
        label_with_repository(&mut report.symbol, repository.as_deref());
        output::reference_report(out, &report, &linked, &root, request.format)?;
        Ok(exit_code(&report.answer.outcome))
    }

    fn definition(
        &mut self,
        request: &Request<'_>,
        args: &DefinitionArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let (path, position) = parse_location(&args.location)?;
        let file = request.invocation.resolve(&path);
        let FileIndex {
            db_path,
            snapshot,
            relative,
            member: _,
        } = self.index_of_file(request.find_index()?, &file)?;
        let store = open_store(&mut self.stores, &db_path)?;
        let registry = request.registry(Path::new(&snapshot.snapshot.root))?;
        let options = lookup_options(&args.lookup);
        let context = LookupContext {
            snapshot: &snapshot,
            registry: &registry,
            options: &options,
        };
        let report =
            lemma_query::find_definitions(store, &context, &relative, position, &mut self.pool)?;
        output::definition_report(out, &report, request.format)?;
        Ok(exit_code(&report.answer.outcome))
    }

    fn implementations(
        &mut self,
        request: &Request<'_>,
        mut args: SymbolLookupArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        args.target.filters.prefers_implementable = true;
        let Some(located) = self.locate(request, args.target, out)? else {
            return Ok(EXIT_AMBIGUOUS);
        };
        let Located {
            db_path,
            snapshot,
            symbol: target,
            linked: _,
            workspace: _,
            repository,
        } = located;
        let store = open_store(&mut self.stores, &db_path)?;
        let registry = request.registry(Path::new(&snapshot.snapshot.root))?;
        let options = lookup_options(&args.lookup);
        let context = LookupContext {
            snapshot: &snapshot,
            registry: &registry,
            options: &options,
        };
        let mut report =
            lemma_query::find_implementations(store, &context, target, &mut self.pool)?;
        label_with_repository(&mut report.symbol, repository.as_deref());
        if let lemma_model::Outcome::Found(targets) = &mut report.answer.outcome {
            for symbol in targets
                .iter_mut()
                .filter_map(|target| target.symbol.as_mut())
            {
                label_with_repository(symbol, repository.as_deref());
            }
        }
        output::implementation_report(out, &report, request.format)?;
        Ok(exit_code(&report.answer.outcome))
    }

    fn signature(
        &mut self,
        request: &Request<'_>,
        args: SymbolLookupArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let Some(located) = self.locate(request, args.target, out)? else {
            return Ok(EXIT_AMBIGUOUS);
        };
        let Located {
            db_path,
            snapshot,
            symbol: target,
            linked: _,
            workspace: _,
            repository,
        } = located;
        let store = open_store(&mut self.stores, &db_path)?;
        let registry = request.registry(Path::new(&snapshot.snapshot.root))?;
        let options = lookup_options(&args.lookup);
        let context = LookupContext {
            snapshot: &snapshot,
            registry: &registry,
            options: &options,
        };
        let mut report = lemma_query::signature_of(store, &context, target, &mut self.pool)?;
        label_with_repository(&mut report.symbol, repository.as_deref());
        output::signature_report(out, &report, request.format)?;
        let is_described = report.declaration.is_some() || report.hover.outcome.is_answered();
        Ok(if is_described { 0 } else { EXIT_NO_ANSWER })
    }

    /// Symbols matching `filter` in every member of a workspace, each path
    /// prefixed with its repository (`#billing:src/charges.go`), up to the
    /// filter's limit.
    fn workspace_symbols(
        &mut self,
        members: &[StoredMember],
        filter: &SymbolFilter,
    ) -> anyhow::Result<Vec<StoredSymbol>> {
        let mut found = Vec::new();
        // A path naming a member (`platform/apps/api`, `#platform`) searches
        // that member, the rest of the path inside it.
        let scoped: Vec<(&StoredMember, SymbolFilter)> = members
            .iter()
            .filter_map(|member| Some((member, member_filter(member, filter)?)))
            .collect();
        let searched: Vec<(&StoredMember, SymbolFilter)> = if scoped.is_empty() {
            members
                .iter()
                .map(|member| (member, filter.clone()))
                .collect()
        } else {
            scoped
        };
        for (member, filter) in &searched {
            let Some((store, snapshot)) = self.member_index(member)? else {
                continue;
            };
            for mut symbol in store.find_symbols(snapshot.id, filter)? {
                symbol.path = format!("{}:{}", member.name, symbol.path);
                found.push(symbol);
            }
        }
        Ok(best_across_members(found, &filter.text, filter.limit))
    }

    /// A member's index and its snapshot of the member, if it has been
    /// indexed.
    fn member_index(
        &mut self,
        member: &StoredMember,
    ) -> anyhow::Result<Option<(&Store, StoredSnapshot)>> {
        let db_path = PathBuf::from(&member.database);
        if !db_path.exists() {
            return Ok(None);
        }
        let store = open_store(&mut self.stores, &db_path)?;
        let snapshot = store.snapshot_for_root(&member.indexed_root)?;
        Ok(snapshot.map(|snapshot| (&*store, snapshot)))
    }

    fn graph(
        &mut self,
        request: &Request<'_>,
        args: GraphArgs,
        out: &mut dyn Write,
    ) -> anyhow::Result<u8> {
        let graph_options = graph_options(&args);
        let Some(located) = self.locate(request, args.target, out)? else {
            return Ok(EXIT_AMBIGUOUS);
        };
        let Located {
            db_path,
            snapshot,
            symbol: target,
            linked,
            workspace,
            repository: _,
        } = located;
        let store = open_store(&mut self.stores, &db_path)?;
        let registry = request.registry(Path::new(&snapshot.snapshot.root))?;
        let options = lookup_options(&args.lookup);
        let context = LookupContext {
            snapshot: &snapshot,
            registry: &registry,
            options: &options,
        };
        let mut graph =
            lemma_query::symbol_graph(store, &context, &target, &graph_options, &mut self.pool)?;
        addresses::add_root_links(&mut graph, &linked, graph_options.direction);
        if graph_options.direction != lemma_query::Direction::Callers {
            let exports = store.exports(snapshot.id)?;
            let links = store.export_links(snapshot.id)?;
            addresses::add_links(&mut graph, &exports, &links);
        }
        // Run from a workspace, a graph follows callers across it unasked.
        let workspace = args
            .workspace
            .as_ref()
            .map(|workspace| request.invocation.resolve(workspace))
            .or(workspace);
        let across = Across {
            direction: graph_options.direction,
            calls: args.across,
        };
        let root = PathBuf::from(&snapshot.snapshot.root);
        // A graph answered ahead of being asked stops here too, before
        // the system is read, when a command is waiting.
        if self.pool.is_interrupted() {
            return Err(lemma_query::QueryError::Interrupted.into());
        }
        let is_trace_skipped = match &workspace {
            Some(workspace) => {
                let tracing = self.tracing(workspace, &root);
                follow_workspace(&mut graph, tracing, across, args.workspace.is_some())?
            }
            None => false,
        };
        output::use_graph(out, &graph, drawing_for(args.format), request.format)?;
        Ok(if is_unanswered(&graph, is_trace_skipped) {
            EXIT_NO_ANSWER
        } else {
            0
        })
    }

    /// Where a trace through the workspace described at `workspace` starts,
    /// from the index rooted at `index_root`, with what this process keeps
    /// of the workspace.
    fn tracing<'a>(&'a mut self, workspace: &'a Path, index_root: &'a Path) -> Tracing<'a> {
        Tracing {
            workspace,
            index_root,
            kept: self.traced_workspace(workspace),
        }
    }

    /// What this process keeps of the workspace described at `workspace`
    /// for traces through it, if it is long-lived and can watch it: watched
    /// from the first trace on.
    fn traced_workspace(&mut self, workspace: &Path) -> Option<&mut crate::trace::TracedWorkspace> {
        if !self.warms_up_after_index {
            return None;
        }
        let manifest = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf());
        let taken: usize = self
            .traced_workspaces
            .values()
            .flatten()
            .map(crate::trace::TracedWorkspace::watches)
            .sum();
        let left = self.graph_watches.map(|most| most.saturating_sub(taken));
        self.traced_through = Some(manifest.clone());
        self.traced_workspaces
            .entry(manifest)
            .or_insert_with_key(|manifest| {
                crate::trace::TracedWorkspace::start(manifest, left)
                    .inspect_err(|error| {
                        log::warn!("not watching {}: {error:#}", manifest.display());
                    })
                    .ok()
            })
            .as_mut()
    }

    /// The symbol a command is about, the index holding it, and what
    /// the description links it to. In a workspace's index the symbol is named by
    /// an export's address and found in its member's index. `None` when a
    /// name matches several symbols, which are printed.
    fn locate(
        &mut self,
        request: &Request<'_>,
        target: SymbolTarget,
        out: &mut dyn Write,
    ) -> anyhow::Result<Option<Located>> {
        let db_path = request.find_index()?;
        let members = open_store(&mut self.stores, &db_path)?.workspace_members()?;
        if !members.is_empty() {
            return self.locate_in_workspace(request, &members, &target, out);
        }
        let (store, snapshot) = index_at(&mut self.stores, &db_path)?;
        let Some(symbol) = choose_symbol(store, &snapshot, target, request.format, out)? else {
            return Ok(None);
        };
        let linked = addresses::repository_links(store, &snapshot, &symbol)?;
        Ok(Some(Located {
            db_path,
            snapshot,
            symbol,
            linked,
            workspace: None,
            repository: None,
        }))
    }

    /// In a workspace's index: an export's address is found in its
    /// member's index, and a name in whichever member defines it. A name
    /// several members define is printed with each one's repository.
    fn locate_in_workspace(
        &mut self,
        request: &Request<'_>,
        members: &[StoredMember],
        target: &SymbolTarget,
        out: &mut dyn Write,
    ) -> anyhow::Result<Option<Located>> {
        let workspace_db = request.find_index()?;
        let workspace = workspace_file(&workspace_db);
        let text = target.symbol.clone();
        let Some(address) =
            addresses::as_address(&text).filter(|address| address.repository.is_some())
        else {
            return match self.locate_name_in_workspace(members, target, workspace)? {
                InWorkspace::Found(located) => Ok(Some(*located)),
                InWorkspace::Several(candidates) => {
                    output::ambiguous(out, &text, &candidates, request.format)?;
                    Ok(None)
                }
            };
        };
        let repository = address.repository.clone().unwrap_or_default();
        let Some(member) = members.iter().find(|member| member.name == repository) else {
            bail!("the workspace composes no repository `{repository}`");
        };
        let (exports, links) = {
            let store = open_store(&mut self.stores, &workspace_db)?;
            (store.workspace_exports()?, store.workspace_links()?)
        };
        let db_path = PathBuf::from(&member.database);
        let store = open_store(&mut self.stores, &db_path)?;
        let Some(snapshot) = store.snapshot_for_root(&member.indexed_root)? else {
            bail!(
                "{repository} has no index of {}; run `lemma index` on the workspace",
                member.indexed_root
            );
        };
        let local = lemma_graph::address::Address {
            repository: None,
            ..address.clone()
        };
        let SymbolResolution::Resolved(symbol) =
            addresses::resolve_export(store, &snapshot, &local)?
        else {
            bail!("`{address}` resolves to no indexed symbol");
        };
        let linked = addresses::workspace_links(&address.to_string(), &exports, &links);
        Ok(Some(Located {
            db_path,
            snapshot,
            symbol,
            linked,
            workspace,
            repository: Some(repository),
        }))
    }

    /// A name, found in the one member of a workspace that defines it.
    fn locate_name_in_workspace(
        &mut self,
        members: &[StoredMember],
        target: &SymbolTarget,
        workspace: Option<PathBuf>,
    ) -> anyhow::Result<InWorkspace> {
        let mut resolved = Vec::new();
        let mut candidates = Vec::new();
        // A repository-qualified id (`#billing:607`) names a symbol in that
        // member only: ids are numbered per repository, so a bare one can
        // match a different symbol in every member.
        let qualified = qualified_id(&target.symbol)
            .map(|(repository, id)| (repository, format!("#{id}")))
            .or_else(|| member_qualified_name(members, &target.symbol));
        let (wanted, symbol) = match &qualified {
            Some((repository, symbol)) => (Some(repository.as_str()), symbol.clone()),
            None => (None, target.symbol.clone()),
        };
        for member in members {
            if wanted.is_some_and(|repository| repository != member.name) {
                continue;
            }
            let Some((store, snapshot)) = self.member_index(member)? else {
                continue;
            };
            let found = select_symbol(store, &snapshot, &symbol, target.filters.clone())?;
            let labelled = |mut symbol: StoredSymbol| {
                symbol.path = format!("{}:{}", member.name, symbol.path);
                symbol
            };
            match found {
                SymbolResolution::Resolved(symbol) => {
                    candidates.push(labelled(symbol.clone()));
                    resolved.push((member, snapshot, symbol));
                }
                SymbolResolution::Ambiguous(several) => {
                    candidates.extend(several.into_iter().map(labelled));
                }
                SymbolResolution::Unresolved => {}
            }
        }
        if candidates.is_empty() {
            bail!(
                "no repository in the workspace has an indexed symbol matching `{}`",
                target.symbol
            );
        }
        let [(member, snapshot, symbol)] = &resolved[..] else {
            return Ok(InWorkspace::Several(candidates));
        };
        if candidates.len() > 1 {
            return Ok(InWorkspace::Several(candidates));
        }
        let db_path = PathBuf::from(&member.database);
        let store = open_store(&mut self.stores, &db_path)?;
        let linked = addresses::repository_links(store, snapshot, symbol)?;
        Ok(InWorkspace::Found(Box::new(Located {
            db_path,
            snapshot: snapshot.clone(),
            symbol: symbol.clone(),
            linked,
            workspace,
            repository: Some(member.name.clone()),
        })))
    }

    fn providers(&mut self, request: &Request<'_>, out: &mut dyn Write) -> anyhow::Result<u8> {
        // Without an index, fall back to the current directory's project file.
        let indexed_root = match request.find_index() {
            Ok(db_path) => self
                .store(&db_path)?
                .latest_snapshot()?
                .map(|stored| PathBuf::from(stored.snapshot.root)),
            Err(_) => None,
        };
        let root = indexed_root.unwrap_or_else(|| request.invocation.cwd.clone());
        let registry = request.registry(&root)?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        output::providers(out, &registry, home.as_deref(), request.format)?;
        Ok(0)
    }

    /// Starts, in the background, the server each indexed language would use,
    /// so the first lookup does not wait for it to load the project.
    fn warm_up(
        &mut self,
        db_path: &Path,
        root: &Path,
        languages: &[Language],
        origin: &Origin,
    ) -> anyhow::Result<()> {
        let store = self.store(db_path)?;
        let Some(snapshot) = store.snapshot_for_root(&root.display().to_string())? else {
            return Ok(());
        };
        let registry = origin.registry(root)?;
        for language in languages {
            self.pool.warm_up(WarmUp {
                db_path: db_path.to_owned(),
                snapshot: snapshot.clone(),
                providers: registry.installed(*language),
                language: *language,
                request_timeout: WARM_UP_TIMEOUT,
            });
        }
        Ok(())
    }

    /// Where a symbol is used under a root that need not be indexed, asked of
    /// the pool's servers so they stay warm for the next question.
    pub fn uses(&mut self, question: &UsesRequest, invocation: &Invocation) -> UsesAnswer {
        let origin = Origin {
            path_env: invocation.path_env.clone(),
            cwd: invocation.cwd.clone(),
            providers_file: question.providers_file.clone(),
        };
        let registry = match origin.registry(&question.root) {
            Ok(registry) => registry,
            Err(error) => {
                return UsesAnswer::Failed {
                    message: format!("{error:#}"),
                };
            }
        };
        crate::anchors::uses_in(&mut self.pool, &registry, question)
    }

    /// Pauses and stops idle servers by `policy`, and, with
    /// `warms_up_on_activity`, starts servers again for directories whose
    /// files are changing, so they are ready by the next lookup.
    pub fn maintain(&mut self, policy: &IdlePolicy, warms_up_on_activity: bool) {
        self.forget_vanished();
        self.pool.maintain(policy, Instant::now());
        self.forget_untraced(policy, Instant::now());
        let traced = &self.traced_workspaces;
        self.graph_asks
            .retain(|manifest, _| traced.contains_key(manifest));
        self.unprepared
            .retain(|manifest, _| traced.contains_key(manifest));
        self.got_ready
            .retain(|manifest, _| traced.contains_key(manifest));
        if !warms_up_on_activity {
            return;
        }
        let active: Vec<((PathBuf, PathBuf), Vec<Language>)> = lock(&self.live_indexes)
            .iter()
            .filter(|(_, live)| live.has_unindexed_changes() && !self.pool.serves_root(live.root()))
            .map(|(key, live)| (key.clone(), live.languages()))
            .collect();
        for ((db_path, root), languages) in active {
            let Some(origin) = self.origins.get(&(db_path.clone(), root.clone())).cloned() else {
                continue;
            };
            // Best effort: a failure here shows up again on the next lookup.
            let _ = self.warm_up(&db_path, &root, &languages, &origin);
        }
    }

    /// Stops watching the workspaces no graph has been traced through for
    /// as long as an unused language server is kept, and lets go of what
    /// was kept of them: the next trace reads everything, and watches again.
    fn forget_untraced(&mut self, policy: &IdlePolicy, now: Instant) {
        let Some(stop_after) = policy.stop_after else {
            return;
        };
        self.traced_workspaces.retain(|_, traced| {
            traced
                .as_ref()
                .is_none_or(|traced| traced.idle_for(now) < stop_after)
        });
    }

    /// Lets go of indexes whose database or directory is gone, such as a
    /// worktree deleted after use: their connections, watchers and servers.
    /// A long-lived daemon serving many short-lived directories otherwise
    /// keeps their files open until it runs out of file descriptors.
    pub fn forget_vanished(&mut self) {
        let is_present = |db_path: &Path, root: &Path| db_path.exists() && root.exists();
        lock(&self.live_indexes).retain(|(db_path, root), _| is_present(db_path, root));
        self.origins
            .retain(|(db_path, root), _| is_present(db_path, root));
        self.stores.retain(|db_path, _| db_path.exists());
        lock(&self.searches).retain(|db_path, _| db_path.exists());
        self.traced_workspaces
            .retain(|manifest, _| manifest.exists());
        self.pool.stop_vanished();
    }

    /// A line per running language server: what it serves, how long it has
    /// been idle, whether it is paused, and its memory.
    /// Whether nothing is kept warm: no language server runs or is
    /// starting, and no workspace is watched for graphs.
    pub fn holds_nothing_warm(&self) -> bool {
        let is_watching = self.traced_workspaces.values().any(Option::is_some);
        self.pool.is_empty() && !self.pool.is_warming() && !is_watching
    }

    /// The memory the language servers hold, as far as it can be read.
    pub fn servers_memory_bytes(&mut self) -> u64 {
        self.pool
            .status(Instant::now())
            .iter()
            .filter_map(|server| server.memory_bytes)
            .sum()
    }

    pub fn status(&mut self) -> String {
        let mut text = self.server_status();
        text.push_str(&self.watch_status());
        text.push_str(&self.trace_status());
        text
    }

    /// A line per live index: how many directories it watches, or why it
    /// walks the whole tree instead.
    fn watch_status(&self) -> String {
        let mut lines: Vec<String> = lock(&self.live_indexes)
            .values()
            .filter_map(|live| {
                let report = live.watch_report()?;
                let root = live.root().display();
                Some(match report {
                    lemma_index::WatchReport::Watching {
                        directories: Some(count),
                    } => format!("watching {root}: {count} directories"),
                    lemma_index::WatchReport::Watching { directories: None } => {
                        format!("watching {root}")
                    }
                    lemma_index::WatchReport::Walking { reason } => {
                        format!("walking {root} on every index: {reason}")
                    }
                })
            })
            .collect();
        lines.sort();
        let mut text = String::new();
        for line in lines {
            text.push_str(&line);
            text.push('\n');
        }
        text
    }

    /// A line per workspace graphs are traced through, and under it one
    /// per repository watched to keep what traces read.
    fn trace_status(&self) -> String {
        let mut workspaces: Vec<(&PathBuf, &crate::trace::TracedWorkspace)> = self
            .traced_workspaces
            .iter()
            .filter_map(|(manifest, traced)| Some((manifest, traced.as_ref()?)))
            .collect();
        workspaces.sort_by_key(|(manifest, _)| *manifest);
        let mut text = String::new();
        let mut taken = 0;
        for (manifest, traced) in &workspaces {
            let _ = writeln!(text, "graphs traced through {}:", manifest.display());
            for line in traced.status_lines() {
                let _ = writeln!(text, "  {line}");
            }
            if let Some(asks) = self.graph_asks.get(*manifest) {
                let symbols: Vec<&str> = asks
                    .iter()
                    .map(|ask| ask.args.target.symbol.as_str())
                    .collect();
                let _ = writeln!(text, "  kept ready for: graph {}", symbols.join(", graph "));
            }
            if let Some(got_ready) = self.got_ready.get(*manifest) {
                let _ = writeln!(
                    text,
                    "  got ready after {} changes, in {:.1} s in all; gave way to a command {} times",
                    got_ready.changes,
                    got_ready.took.as_secs_f64(),
                    got_ready.gave_way
                );
            }
            taken += traced.watches();
        }
        if !workspaces.is_empty() {
            let most = self
                .graph_watches
                .map_or_else(|| "no limit".to_owned(), |most| format!("{most} allowed"));
            let _ = writeln!(text, "  watches taken for graphs: {taken} ({most})");
        }
        text
    }

    fn server_status(&mut self) -> String {
        let now = Instant::now();
        let statuses = self.pool.status(now);
        let passed_over = self.pool.passed_over(now);
        if statuses.is_empty() && passed_over.is_empty() {
            return "no language servers\n".to_owned();
        }
        let mut text = String::new();
        for slow in passed_over {
            let tried_again = slow.tried_again_in.map_or_else(
                || "not tried again".to_owned(),
                |wait| format!("tried again in {}", format_duration(wait)),
            );
            let _ = writeln!(
                text,
                "{:<28} passed over: it did not answer in time {} ago; {tried_again}  {}",
                slow.provider_id,
                format_duration(slow.since),
                slow.root.display()
            );
        }
        for status in statuses {
            let memory = status.memory_bytes.map_or_else(
                || "?".to_owned(),
                |bytes| format!("{} MB", bytes / (1024 * 1024)),
            );
            let state = match status.state {
                ServerState::Starting => "starting",
                ServerState::Running => "running",
                ServerState::Paused => "paused",
                ServerState::Failed => "failed",
            };
            let _ = writeln!(
                text,
                "{:<28} {:<8} idle {:>6}  {:>8}  {}",
                status.provider_id,
                state,
                format_duration(status.idle),
                memory,
                status.root.display()
            );
        }
        text
    }

    fn store(&mut self, db_path: &Path) -> anyhow::Result<&mut Store> {
        open_store(&mut self.stores, db_path)
    }
}

/// Nanoseconds since the Unix epoch, for deciding which snapshots are old
/// enough to drop; it never affects what an index holds.
fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
        })
}

/// A symbol a command is about, where it is indexed, and the symbols
/// the description links it to.
struct Located {
    db_path: PathBuf,
    snapshot: StoredSnapshot,
    symbol: StoredSymbol,
    linked: Vec<output::Linked>,
    /// The workspace description, when the symbol was found through a
    /// workspace's index.
    workspace: Option<PathBuf>,
    /// The workspace member the symbol is in, such as `#billing`, so
    /// answers show the id to pass back (`#billing:607`).
    repository: Option<String>,
}

/// Labels an answer's symbol with the workspace member it is in, as
/// workspace searches label theirs, once the lookup no longer reads its
/// path.
fn label_with_repository(symbol: &mut StoredSymbol, repository: Option<&str>) {
    if let Some(repository) = repository {
        symbol.path = format!("{repository}:{}", symbol.path);
    }
}

/// What a name means across a workspace: one symbol, or several, each
/// labelled with its repository.
enum InWorkspace {
    Found(Box<Located>),
    Several(Vec<StoredSymbol>),
}

/// The description a workspace's index at `db_path`
/// (`<root>/.lemma/index.ls`) was built from, if it is there.
fn workspace_file(db_path: &Path) -> Option<PathBuf> {
    selection::description_in(db_path.parent()?.parent()?)
}

/// What a query says when it answers from an index it could not refresh.
fn stale_index_warning(reason: &str) -> String {
    let reason = shortened(reason);
    format!("warning: answering from the last index, which could not be refreshed: {reason}")
}

/// `reason`, without the lines past the first few: it is printed on every
/// query until the description is fixed, and `lm check` lists them all.
fn shortened(reason: &str) -> String {
    const SHOWN_LINES: usize = 4;
    let lines: Vec<&str> = reason.lines().collect();
    if lines.len() <= SHOWN_LINES {
        return reason.to_owned();
    }
    let hidden = lines.len() - SHOWN_LINES;
    format!("{}\n  and {hidden} more", lines[..SHOWN_LINES].join("\n"))
}

/// Where a member is indexed: a worktree at its pin, or its clone.
fn member_root(member: &lemma_graph::compose::Member, cache: &Path) -> anyhow::Result<PathBuf> {
    let Some(commit) = &member.commit else {
        return Ok(member.root.clone());
    };
    let checkout = lemma_graph::repos::Checkout {
        root: member.root.clone(),
        commit: Some(commit.clone()),
    };
    Ok(checkout.worktree(cache)?)
}

/// How to refresh before a query about `target`: an export's address is
/// resolved through the exports, so they are brought up to date too. A
/// symbol named otherwise leaves them as the last refresh did, sparing a
/// query after an edit the adapters' run; what `refs` lists as linked is
/// then as of that refresh, which only a description or adapter change
/// makes out of date.
fn refresh_for(target: &SymbolTarget) -> Indexing {
    if addresses::as_address(&target.symbol).is_some() {
        return Indexing::Refresh;
    }
    Indexing::FilesOnly
}

/// Why an index is being brought up to date.
#[derive(Clone, Copy)]
enum Indexing {
    /// `lemma index`: drops snapshots `retention` no longer keeps, and in the
    /// daemon starts language servers for what it indexed. Only this may
    /// clone a repository, as the `Cloning` says.
    Command(Retention, lemma_graph::repos::Cloning),
    /// Before a query: indexes changed files and nothing more, keeping
    /// whatever snapshots the last `lemma index` kept.
    Refresh,
    /// Before a query that reads no exports (an outline, a definition):
    /// as `Refresh`, but leaves exports as they were, sparing the adapters
    /// a changed file would run. The next query that reads them updates
    /// them.
    FilesOnly,
}

/// How `lemma index` on `path` indexes.
fn command_indexing(
    keep: usize,
    ttl: &str,
    no_clone: bool,
    path: &Path,
) -> anyhow::Result<Indexing> {
    let retention = lemma_index::retention::Retention {
        keep,
        ttl: crate::duration::parse_duration(ttl)?,
    };
    let cloning = crate::cloning::permitted(no_clone, path)?;
    Ok(Indexing::Command(retention, cloning))
}

impl Indexing {
    /// Whether this indexing may clone: a query must never start one.
    fn cloning(self) -> lemma_graph::repos::Cloning {
        match self {
            Indexing::Command(_, cloning) => cloning,
            Indexing::Refresh | Indexing::FilesOnly => lemma_graph::repos::Cloning::Forbidden,
        }
    }
}

/// A member as a workspace's index records it: where its files and its
/// own index are.
fn stored_member(
    member: &lemma_graph::compose::Member,
    indexed_root: &Path,
    db_path: &Path,
) -> StoredMember {
    StoredMember {
        name: member.name.clone(),
        root: member.root.display().to_string(),
        revision: member.commit.clone(),
        indexed_root: indexed_root.display().to_string(),
        database: db_path.display().to_string(),
    }
}

/// The member a symbol found in a workspace is in, and the symbol's
/// language. `None` for a member pinned to a commit: nobody is working in
/// its worktree, so its server is started when one is asked, not ahead.
fn touched_member(members: &[StoredMember], symbol: &StoredSymbol) -> Option<Touched> {
    let member = members.iter().find(|member| {
        symbol
            .path
            .strip_prefix(member.name.as_str())
            .is_some_and(|rest| rest.starts_with(':'))
    })?;
    if member.revision.is_some() {
        return None;
    }
    Some(Touched {
        root: PathBuf::from(&member.indexed_root),
        language: symbol.language,
    })
}

/// Whether a member a workspace's index has `mounted` is now `located`
/// somewhere else. A member only one side names has not moved: adding and
/// dropping members is the full index's to record, with their exports.
fn any_member_moved(mounted: &[StoredMember], located: &[StoredMember]) -> bool {
    mounted
        .iter()
        .any(|was| located.iter().any(|now| now.name == was.name && now != was))
}

/// What indexing one repository produced.
struct Indexed {
    summary: lemma_index::IndexSummary,
    exports: output::ExportCounts,
}

/// A workspace index as its members are indexed.
#[derive(Default)]
struct WorkspaceIndex {
    members: Vec<StoredMember>,
    lines: Vec<output::MemberLine>,
}

impl WorkspaceIndex {
    /// Records a member's index, or why it has none.
    fn record(
        &mut self,
        member: &lemma_graph::compose::Member,
        result: anyhow::Result<(StoredMember, Indexed)>,
    ) {
        let (stored, indexed) = match result {
            Ok(found) => found,
            Err(error) => {
                self.lines.push(output::MemberLine::skipped(
                    &member.name,
                    format!("{error:#}"),
                ));
                return;
            }
        };
        self.lines.push(output::MemberLine::indexed(
            &stored,
            &indexed.summary,
            &indexed.exports,
        ));
        self.members.push(stored);
    }
}

/// Clears exports and links a description since removed left behind.
fn clear_exports(
    store: &mut Store,
    summary: &lemma_index::IndexSummary,
) -> anyhow::Result<output::ExportCounts> {
    const NO_DESCRIPTION: &str = "no description";
    let snapshot_id = summary.snapshot_id;
    if store.exports_fingerprint(snapshot_id)?.as_deref() != Some(NO_DESCRIPTION) {
        store.replace_exports(snapshot_id, NO_DESCRIPTION, &[], &[])?;
    }
    Ok(output::ExportCounts::default())
}

/// What a process that stays has kept for building a repository's exports.
#[derive(Clone, Copy)]
struct ExportReading<'a> {
    /// The working directory's state, of a watched repository.
    states: Option<&'a lemma_graph::adapters::States>,
    /// What building the repository's exports read before.
    kept: Option<&'a lemma_graph::exports::Kept>,
}

/// Rebuilds the snapshot's exports and links unless they were built from
/// this description and snapshot already; how many there are.
fn update_exports(
    store: &mut Store,
    summary: &lemma_index::IndexSummary,
    (source, root): (&lemma_graph::config::LemmaFile, &Path),
    reading: ExportReading<'_>,
) -> anyhow::Result<output::ExportCounts> {
    let snapshot_id = summary.snapshot_id;
    let mut warnings: Vec<String> = selection::whole_repository_warning(source)
        .into_iter()
        .collect();
    // Read every time: a document kept for the code as it is costs a file
    // read, and its warnings are shown on every index, not only the one
    // that rebuilt the exports.
    warnings.extend(selection::not_cloned_warnings(source));
    let from_code = documents_from_code(source, root, reading.states, &mut warnings);
    let from_code_digests: Vec<String> = from_code
        .iter()
        .map(|(service, generated)| format!("{service} {}", generated.digest))
        .collect();
    let fingerprint = lemma_model::content_hash(
        // The parsed file, not its text: a workspace member's file is loaded
        // rather than read, and both must give one fingerprint, or moving
        // between the workspace and the member rebuilds the exports each time.
        format!(
            "{}\n{source:?}\n{}\n{}",
            lemma_graph::exports::VERSION,
            summary.snapshot.fingerprint,
            from_code_digests.join("\n")
        )
        .as_bytes(),
    );
    if store.exports_fingerprint(snapshot_id)?.as_deref() != Some(fingerprint.as_str()) {
        let (exports, links) = {
            let unique = |name: &str, from: &str| unique_definition(store, snapshot_id, name, from);
            let enclosing =
                |path: &str, line: u32| enclosing_definition(store, snapshot_id, path, line);
            let top_level = |path: &str| top_level_definitions(store, snapshot_id, path);
            let symbols = lemma_graph::exports::IndexedSymbols {
                lookup: lemma_graph::handlers::Lookup {
                    unique: &unique,
                    enclosing: &enclosing,
                },
                top_level: &top_level,
            };
            lemma_graph::exports::exports(source, root, &symbols, &from_code, reading.kept)?
        };
        store.replace_exports(snapshot_id, &fingerprint, &exports, &links)?;
        log::debug!("exports of {}: built again", root.display());
    }
    let exports = store.exports(snapshot_id)?;
    let count =
        |kind: lemma_model::ExportKind| exports.iter().filter(|export| export.kind == kind).count();
    Ok(output::ExportCounts {
        operations: count(lemma_model::ExportKind::Operation),
        endpoints: count(lemma_model::ExportKind::Endpoint),
        endpoints_at_handlers: exports
            .iter()
            .filter(|export| {
                export.kind == lemma_model::ExportKind::Endpoint && export.symbol.is_some()
            })
            .count(),
        handlers_found_by: handlers_found_by(&exports),
        symbols: count(lemma_model::ExportKind::Symbol),
        links: store.export_links(snapshot_id)?.len(),
        warnings,
    })
}

/// How the handlers of documented operations were found, with how many
/// each: an endpoint found by `code` was guessed from how routes look.
fn handlers_found_by(exports: &[lemma_model::Export]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let found = exports.iter().filter(|export| {
        export.kind == lemma_model::ExportKind::Endpoint && export.symbol.is_some()
    });
    for export in found {
        let how = export
            .found_by
            .map_or("unknown", lemma_model::FoundBy::as_str);
        *counts.entry(how.to_owned()).or_insert(0) += 1;
    }
    counts
}

/// The documents each local service's adapter generates from the code at
/// `root`, by service; what failed or went unread becomes a warning.
fn documents_from_code(
    file: &lemma_graph::config::LemmaFile,
    root: &Path,
    states: Option<&lemma_graph::adapters::States>,
    warnings: &mut Vec<String>,
) -> BTreeMap<String, lemma_graph::adapters::Generated> {
    let cache = lemma_graph::repos::cache_directory();
    let mut from_code = BTreeMap::new();
    // Without kept states Git is asked about the working directory now.
    let asked_now = lemma_graph::adapters::States::default();
    let keeping = lemma_graph::adapters::Keeping {
        cache: &cache,
        states: states.unwrap_or(&asked_now),
    };
    for (service, generated) in lemma_graph::adapters::from_working_directory(file, root, keeping) {
        match generated {
            Ok(generated) => {
                warnings.extend(unread_warning(&service, &generated.unread));
                from_code.insert(service, generated);
            }
            Err(error) => warnings.push(format!(
                "{service}: could not read its operations from its code, so its committed documents were used: {:#}",
                anyhow::Error::from(error)
            )),
        }
    }
    from_code
}

/// What `service`'s adapter said it could not read, as one warning.
fn unread_warning(service: &str, unread: &[String]) -> Option<String> {
    let first = unread.first()?;
    Some(format!(
        "{service}: its adapter could not read {} part(s) of the code, such as {first}; operations it missed keep their committed definitions",
        unread.len()
    ))
}

/// The function, method or type named `name`, if exactly one is, in the
/// language of `from` and outside tests.
fn unique_definition(
    store: &Store,
    snapshot_id: i64,
    name: &str,
    from: &str,
) -> Option<lemma_graph::handlers::Definition> {
    let filter = SymbolFilter {
        text: name.to_owned(),
        name_match: NameMatch::Exact,
        kind: None,
        language: None,
        path_contains: None,
        limit: 50,
    };
    let family = |path: &str| {
        let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
        Language::from_extension(extension).map(Language::family)
    };
    let wanted = family(from);
    let found = store.find_symbols(snapshot_id, &filter).ok()?;
    let mut matching = found.into_iter().filter(|symbol| {
        symbol.symbol.name == name
            && !matches!(
                symbol.symbol.kind,
                lemma_model::SymbolKind::Variable | lemma_model::SymbolKind::Constant
            )
            && !lemma_http::is_test_file(&symbol.path)
            && family(&symbol.path) == wanted
    });
    let only = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    Some(lemma_graph::handlers::Definition {
        path: only.path,
        qualified: only.symbol.qualified_name,
        kind: only.symbol.kind.as_str().to_owned(),
    })
}

/// The innermost definition around a line (counting from 1) of a file.
fn enclosing_definition(
    store: &Store,
    snapshot_id: i64,
    path: &str,
    line: u32,
) -> Option<lemma_graph::handlers::Definition> {
    let zero_based = line.checked_sub(1)?;
    store
        .symbols_in_file(snapshot_id, path)
        .ok()?
        .into_iter()
        .filter(|symbol| {
            symbol.symbol.span.start.line <= zero_based && zero_based <= symbol.symbol.span.end.line
        })
        .max_by_key(|symbol| symbol.symbol.span.start)
        .map(|symbol| lemma_graph::handlers::Definition {
            path: symbol.path,
            qualified: symbol.symbol.qualified_name,
            kind: symbol.symbol.kind.as_str().to_owned(),
        })
}

/// The qualified names of a file's top-level definitions.
fn top_level_definitions(store: &Store, snapshot_id: i64, path: &str) -> Vec<String> {
    store
        .symbols_in_file(snapshot_id, path)
        .unwrap_or_default()
        .into_iter()
        .map(|symbol| symbol.symbol.qualified_name)
        .filter(|qualified| !qualified.contains('.'))
        .collect()
}

/// Opens the index for writing. One written by another version of Lemma is
/// deleted and started afresh: an index can always be rebuilt.
fn store_for_writing<'a>(
    stores: &'a mut HashMap<PathBuf, OpenStore>,
    db_path: &Path,
) -> anyhow::Result<&'a mut Store> {
    match Store::open(db_path) {
        Err(StoreError::UnsupportedVersion { .. } | StoreError::NotAStore { .. }) => {
            stores.remove(db_path);
            remove_database(db_path)?;
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not open index {}", db_path.display()));
        }
        Ok(_) => {}
    }
    open_store(stores, db_path)
}

/// Searches the in-memory names if they match the snapshot. Otherwise
/// starts building them in the background and returns `None`, so this query
/// falls back to SQLite.
fn search_in_memory(
    slot: &Arc<Mutex<SearchSlot>>,
    db_path: &Path,
    store: &Store,
    snapshot: &StoredSnapshot,
    filter: &SymbolFilter,
) -> anyhow::Result<Option<Vec<StoredSymbol>>> {
    let state = lock(slot);
    if let Some(search) = state
        .ready
        .as_ref()
        .filter(|search| search.is_for(snapshot))
    {
        return Ok(Some(search.find(store, filter)?));
    }
    drop(state);
    build_search(slot, db_path, &snapshot.snapshot.fingerprint);
    Ok(None)
}

/// Builds the in-memory search for the database's newest snapshot on a
/// background thread with its own connection, unless one is already being
/// built for this fingerprint.
fn build_search(slot: &Arc<Mutex<SearchSlot>>, db_path: &Path, fingerprint: &str) {
    let mut state = lock(slot);
    if state.building.as_deref() == Some(fingerprint) {
        return;
    }
    state.building = Some(fingerprint.to_owned());
    drop(state);
    let slot = Arc::clone(slot);
    let db_path = db_path.to_owned();
    thread::spawn(move || {
        let built = Store::open(&db_path).ok().and_then(|store| {
            let snapshot = store.latest_snapshot().ok()??;
            SymbolSearch::load(&store, &snapshot).ok()
        });
        let mut state = lock(&slot);
        state.building = None;
        if built.is_some() {
            state.ready = built;
        }
    });
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The database and the snapshot of the directory it belongs to: the one
/// holding `.lemma/`, whose index may also hold snapshots of worktrees at
/// pinned commits. The newest snapshot for a database kept elsewhere.
fn index_at<'a>(
    stores: &'a mut HashMap<PathBuf, OpenStore>,
    db_path: &Path,
) -> anyhow::Result<(&'a mut Store, StoredSnapshot)> {
    let store = open_store(stores, db_path)?;
    let own_root = db_path
        .parent()
        .filter(|directory| directory.ends_with(LEMMA_DIRECTORY))
        .and_then(Path::parent)
        .and_then(|root| root.canonicalize().ok());
    let own = match own_root {
        Some(root) => store.snapshot_for_root(&root.display().to_string())?,
        None => None,
    };
    let Some(snapshot) = own.map_or_else(|| store.latest_snapshot(), |found| Ok(Some(found)))?
    else {
        bail!(
            "{} has no snapshot; run `lemma index` first",
            db_path.display()
        );
    };
    Ok((store, snapshot))
}

/// The open connection to a database, reopened if the file was replaced.
fn open_store<'a>(
    stores: &'a mut HashMap<PathBuf, OpenStore>,
    db_path: &Path,
) -> anyhow::Result<&'a mut Store> {
    let inode = inode_of(db_path);
    let is_current = stores.get(db_path).is_some_and(|open| open.inode == inode);
    if !is_current {
        let store = Store::open(db_path)
            .with_context(|| format!("could not open index {}", db_path.display()))?;
        let inode = inode_of(db_path);
        stores.insert(db_path.to_owned(), OpenStore { store, inode });
    }
    stores
        .get_mut(db_path)
        .map(|open| &mut open.store)
        .context("the index connection was lost")
}

/// The parts of a command every subcommand needs.
struct Request<'a> {
    invocation: &'a Invocation,
    db: Option<PathBuf>,
    providers_file: Option<PathBuf>,
    format: Format,
}

impl<'a> Request<'a> {
    /// A request from the command line's global options, with paths
    /// resolved against the invocation's directory.
    fn new(cli: &Cli, invocation: &'a Invocation) -> Self {
        Self {
            invocation,
            db: cli.db.as_ref().map(|db| invocation.resolve(db)),
            providers_file: cli.providers.as_ref().map(|file| invocation.resolve(file)),
            format: if cli.json { Format::Json } else { Format::Text },
        }
    }

    /// The given database, or the nearest `.lemma/index.ls` from the working
    /// directory upwards.
    fn find_index(&self) -> anyhow::Result<PathBuf> {
        if let Some(db_path) = &self.db {
            return Ok(db_path.clone());
        }
        self.invocation
            .cwd
            .ancestors()
            .map(|directory| directory.join(LEMMA_DIRECTORY).join(INDEX_FILE))
            .find(|candidate| candidate.is_file())
            .context("no index found here or in any parent directory; run `lemma index` first")
    }

    /// Built-in providers plus the given file or the project's own,
    /// resolving executables on the caller's `PATH`.
    fn registry(&self, root: &Path) -> anyhow::Result<ProviderRegistry> {
        self.origin().registry(root)
    }

    fn origin(&self) -> Origin {
        Origin {
            path_env: self.invocation.path_env.clone(),
            cwd: self.invocation.cwd.clone(),
            providers_file: self.providers_file.clone(),
        }
    }
}

/// The symbol a command is about. Prints the candidates and returns
/// `None` when the name matches several.
fn choose_symbol(
    store: &Store,
    snapshot: &StoredSnapshot,
    target: SymbolTarget,
    format: output::Format,
    out: &mut dyn Write,
) -> anyhow::Result<Option<StoredSymbol>> {
    let name = target.symbol;
    match select_symbol(store, snapshot, &name, target.filters)? {
        SymbolResolution::Resolved(symbol) => Ok(Some(symbol)),
        SymbolResolution::Ambiguous(candidates) => {
            output::ambiguous(out, &name, &candidates, format)?;
            Ok(None)
        }
        SymbolResolution::Unresolved => bail!("no indexed symbol matches `{name}`"),
    }
}

/// An export's address selects the symbol implementing it, a `#<id>` one
/// symbol directly; anything else is resolved by name.
fn select_symbol(
    store: &Store,
    snapshot: &StoredSnapshot,
    symbol: &str,
    filters: crate::cli::Filters,
) -> anyhow::Result<SymbolResolution> {
    if let Some(address) = addresses::as_address(symbol) {
        return addresses::resolve_export(store, snapshot, &address);
    }
    // A member's ids are its own index's, so `#billing:9f3c0a12` copied
    // from the workspace names the same symbol inside billing, and nothing
    // in another repository.
    if let Some((repository, id)) = qualified_id(symbol) {
        let root = Path::new(&snapshot.snapshot.root);
        let here = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !is_same_repository(&repository, &here) && !is_composed_as(root, &repository) {
            bail!(
                "`{symbol}` is an id in {repository}, but this index is of `{here}`: ask from \
                 the workspace or inside {repository}, or use an id this repository's \
                 `lemma symbols` shows"
            );
        }
        // An id names one symbol already: a filter given with it is about
        // something else, such as where its uses are, and must not hide it.
        return symbols_with_id(store, snapshot, symbol, &id);
    }
    if let Some(id) = symbol.strip_prefix('#') {
        return symbols_with_id(store, snapshot, symbol, id);
    }
    let prefers_implementable = filters.prefers_implementable;
    let selector = SymbolSelector {
        name: symbol.to_owned(),
        kind: filters.kind,
        language: filters.language,
        path_contains: filters.path,
    };
    let resolution = lemma_query::resolve_symbol(store, snapshot.id, &selector)?;
    if !prefers_implementable {
        return Ok(resolution);
    }
    Ok(narrow_to_implementable(resolution))
}

/// An ambiguous name narrowed to the symbols that can have implementations:
/// interfaces, classes, structs, enums, type aliases and methods. A field
/// named after its type (`store Store`) then no longer hides the type.
/// Unchanged when that leaves nothing.
fn narrow_to_implementable(resolution: SymbolResolution) -> SymbolResolution {
    let SymbolResolution::Ambiguous(candidates) = resolution else {
        return resolution;
    };
    let can_be_implemented = |symbol: &StoredSymbol| {
        matches!(
            symbol.symbol.kind,
            SymbolKind::Interface
                | SymbolKind::Class
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::TypeAlias
                | SymbolKind::Method
        )
    };
    let mut kept: Vec<StoredSymbol> = candidates
        .iter()
        .filter(|s| can_be_implemented(s))
        .cloned()
        .collect();
    // An interface is what implementations are asked about: a struct or
    // class of the same name beside it (Go's `Backend` in the package of
    // `type Backend interface`) implements, rather than is implemented.
    // One elsewhere is unrelated, and the name stays ambiguous.
    let directory = |symbol: &StoredSymbol| {
        Path::new(&symbol.path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    };
    let interface_directories: Vec<PathBuf> = kept
        .iter()
        .filter(|symbol| symbol.symbol.kind == SymbolKind::Interface)
        .map(directory)
        .collect();
    let is_beside_its_interface = |symbol: &StoredSymbol| {
        symbol.symbol.kind == SymbolKind::Interface
            || interface_directories.contains(&directory(symbol))
    };
    if !interface_directories.is_empty() && kept.iter().all(is_beside_its_interface) {
        kept.retain(|symbol| symbol.symbol.kind == SymbolKind::Interface);
    }
    match kept.len() {
        0 => SymbolResolution::Ambiguous(candidates),
        1 => SymbolResolution::Resolved(kept.remove(0)),
        _ => SymbolResolution::Ambiguous(kept),
    }
}

/// Whether a workspace's name for a member (`#web_app`) names the
/// repository in directory `directory` (`web-app`): workspaces write
/// names with `_` where directories often have `-`.
fn is_same_repository(name: &str, directory: &str) -> bool {
    let normal = |text: &str| {
        text.trim_start_matches('#')
            .to_ascii_lowercase()
            .replace('-', "_")
    };
    normal(name) == normal(directory)
}

/// Whether a workspace in a directory above `root` composes the repository
/// at `root` under `name`, as `repo billing = local("../billing-service")`
/// does, whatever its directory is called. A worktree of the member's
/// clone is the same repository.
fn is_composed_as(root: &Path, name: &str) -> bool {
    let wanted = name.trim_start_matches('#');
    let cache = lemma_graph::repos::cache_directory();
    let manifests = root
        .ancestors()
        .skip(1)
        .take(4)
        .flat_map(|directory| std::iter::once(directory.join(lemma_lang::load::MODULE_FILE)))
        .filter(|file| file.exists());
    for manifest in manifests {
        let composition = lemma_graph::compose::composition(
            &manifest,
            &cache,
            lemma_graph::repos::Cloning::Forbidden,
        );
        let Ok(lemma_graph::compose::Composition { members, .. }) = composition else {
            continue;
        };
        let member = members
            .iter()
            .find(|member| member.name.trim_start_matches('#') == wanted);
        if let Some(member) = member {
            return same_clone(&member.root, root);
        }
    }
    false
}

/// Whether two directories are one clone, or worktrees of one clone.
fn same_clone(left: &Path, right: &Path) -> bool {
    let common = |directory: &Path| {
        lemma_graph::repos::git_common_directory(directory)
            .ok()
            .and_then(|common| std::fs::canonicalize(common).ok())
    };
    let canonical = |directory: &Path| std::fs::canonicalize(directory).ok();
    canonical(left).is_some_and(|left| Some(left) == canonical(right))
        || common(left).is_some_and(|left| Some(left) == common(right))
}

/// `filter` for searching inside `member` when its path starts with the
/// member's directory or name, the rest of the path applied inside it;
/// `None` when the path names no member.
fn member_filter(member: &StoredMember, filter: &SymbolFilter) -> Option<SymbolFilter> {
    let path = filter.path_contains.as_deref()?;
    let path = path.trim_start_matches("./");
    let directory = Path::new(&member.root)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = member.name.trim_start_matches('#');
    [directory.as_str(), name, member.name.as_str()]
        .into_iter()
        .filter(|prefix| !prefix.is_empty())
        .find_map(|prefix| {
            let rest = path.strip_prefix(prefix)?;
            let rest = match rest.strip_prefix(['/', ':']) {
                Some(rest) => rest,
                None if rest.is_empty() => rest,
                None => return None,
            };
            Some(SymbolFilter {
                path_contains: (!rest.is_empty()).then(|| rest.to_owned()),
                ..filter.clone()
            })
        })
}

/// The best `limit` of symbols found across a workspace's members, ranked as
/// one member's search ranks them: those named `text` exactly first, then
/// shorter qualified names, then by path and line. Each member returns its
/// own best; without ranking them together, the members listed first would
/// fill the limit with weaker matches and hide exact ones in the rest.
fn best_across_members(mut found: Vec<StoredSymbol>, text: &str, limit: u32) -> Vec<StoredSymbol> {
    found.sort_by_cached_key(|stored| {
        let symbol = &stored.symbol;
        let is_exact = symbol.name == text || symbol.qualified_name == text;
        (
            !is_exact,
            symbol.qualified_name.len(),
            stored.path.clone(),
            symbol.span.start.line,
            symbol.span.start.column,
        )
    });
    found.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    found
}

/// A name inside one member, written `#billing:Charges.create` as a member's
/// ids are: the member, with its `#`, and the name.
fn member_qualified_name(members: &[StoredMember], text: &str) -> Option<(String, String)> {
    let (repository, name) = text.split_once(':')?;
    let is_member = members.iter().any(|member| member.name == repository);
    (is_member && !name.is_empty()).then(|| (repository.to_owned(), name.to_owned()))
}

/// A repository-qualified symbol id: `#billing:607`, also written
/// `#billing:#607` or `#billing#607`. The repository keeps its `#`.
fn qualified_id(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('#')?;
    let split = rest.find([':', '#'])?;
    let (name, id) = (&rest[..split], &rest[split + 1..]);
    let id = id.strip_prefix('#').unwrap_or(id);
    IdPrefix::parse(id)?;
    (!name.is_empty()).then(|| (format!("#{name}"), id.to_owned()))
}

/// The symbols whose ids begin with the digits `id`, as `symbol` wrote them.
fn symbols_with_id(
    store: &Store,
    snapshot: &StoredSnapshot,
    symbol: &str,
    id: &str,
) -> anyhow::Result<SymbolResolution> {
    let Some(prefix) = IdPrefix::parse(id) else {
        bail!(
            "`{symbol}` is not a symbol id: ids are written as `lemma symbols` shows them, \
             such as `#9f3c0a12d4e5b6a7`, or at least their first six digits, and \
             `#billing:9f3c0a12` for a workspace member"
        );
    };
    let mut found = store.symbols_with_id_prefix(snapshot.id, prefix)?;
    Ok(match found.len() {
        0 => SymbolResolution::Unresolved,
        1 => SymbolResolution::Resolved(found.remove(0)),
        _ => SymbolResolution::Ambiguous(found),
    })
}

fn drawing_for(format: GraphDrawing) -> output::Drawing {
    match format {
        GraphDrawing::Tree => output::Drawing::Tree,
        GraphDrawing::Dot => output::Drawing::Dot,
        GraphDrawing::Mermaid => output::Drawing::Mermaid,
    }
}

/// Follows `graph`'s callers across `workspace`; whether that was skipped.
/// Asked for by `--workspace`, a failure is an error. Otherwise the trace is
/// an extra, and a description mid-edit must not cost the callers the index
/// already knows, so the failure becomes a note.
fn follow_workspace(
    graph: &mut lemma_model::UseGraph,
    tracing: Tracing<'_>,
    across: Across,
    is_requested: bool,
) -> anyhow::Result<bool> {
    let Err(error) = add_system_trace(graph, tracing, across) else {
        return Ok(false);
    };
    if is_requested {
        return Err(error);
    }
    graph.notes.push(format!(
        "callers were not followed across the workspace: {}",
        shortened(&format!("{error:#}"))
    ));
    Ok(true)
}

/// Whether a graph has nothing to show because something stopped it from
/// looking. A skipped workspace trace is not that: the callers within the
/// repository were still looked for, and there may be none.
fn is_unanswered(graph: &lemma_model::UseGraph, is_trace_skipped: bool) -> bool {
    graph.relationships.is_empty() && graph.notes.len() > usize::from(is_trace_skipped)
}

/// Where a graph's trace through a workspace starts and what it reads.
struct Tracing<'a> {
    /// The workspace's description.
    workspace: &'a Path,
    /// The root of the index the graph's symbols are in.
    index_root: &'a Path,
    /// What a process that stays keeps of the workspace between traces.
    kept: Option<&'a mut crate::trace::TracedWorkspace>,
}

/// How far a graph follows uses across a workspace.
#[derive(Clone, Copy)]
struct Across {
    direction: lemma_query::Direction,
    /// Operations to cross (`--across`): up, calls from other code; down,
    /// operations the code calls.
    calls: usize,
}

/// Adds to `graph` what it reaches beyond its repository: up, the
/// operations its callers' handlers serve and the code elsewhere calling
/// them; down, the operations its callees' code calls and the code serving
/// them. Each way only as `across.direction` asks.
fn add_system_trace(
    graph: &mut lemma_model::UseGraph,
    mut tracing: Tracing<'_>,
    across: Across,
) -> anyhow::Result<()> {
    let ways = [
        (lemma_query::Direction::Callees, crate::trace::Way::Up),
        (
            lemma_query::Direction::Callers,
            crate::trace::Way::Down {
                across: across.calls,
            },
        ),
    ];
    for (excluded, way) in ways {
        if across.direction == excluded {
            continue;
        }
        let reached = reached_going(graph, way);
        let start = crate::trace::Start {
            workspace: tracing.workspace,
            index_root: tracing.index_root,
            reached: &reached,
            way,
        };
        let trace = match tracing.kept.as_deref_mut() {
            Some(kept) => kept.trace(&start)?,
            None => crate::trace::trace_once(&start)?,
        };
        let trace = match way {
            crate::trace::Way::Up => {
                let starts = reached
                    .iter()
                    .map(|function| function.node.clone())
                    .collect();
                trace.within_calls(&starts, across.calls)
            }
            // A descent is cut where it is made, at its last operation.
            crate::trace::Way::Down { .. } => trace,
        };
        merge_trace(graph, trace);
    }
    Ok(())
}

/// The graph's symbols a trace starts from going `way`: the root, and those
/// that reach it (up) or that it reaches (down) through the graph's uses.
fn reached_going(
    graph: &lemma_model::UseGraph,
    way: crate::trace::Way,
) -> Vec<lemma_graph::Reached> {
    let mut found: BTreeSet<&str> = graph.root.iter().map(String::as_str).collect();
    let mut pending: Vec<&str> = found.iter().copied().collect();
    while let Some(node) = pending.pop() {
        for relationship in &graph.relationships {
            let next = match way {
                crate::trace::Way::Up => (relationship.to == node).then_some(&relationship.from),
                crate::trace::Way::Down { .. } => {
                    (relationship.from == node).then_some(&relationship.to)
                }
            };
            if let Some(next) = next.filter(|next| found.insert(next.as_str())) {
                pending.push(next);
            }
        }
    }
    graph
        .nodes
        .iter()
        .filter(|node| node.id.starts_with("symbol:") && found.contains(node.id.as_str()))
        .filter_map(|node| {
            Some(lemma_graph::Reached {
                node: node.id.clone(),
                file: node.path.clone()?,
                line: node.line?,
                name: node.label.clone(),
            })
        })
        .collect()
}

/// Adds a trace's nodes, relationships and notes to `graph`.
fn merge_trace(graph: &mut lemma_model::UseGraph, trace: lemma_graph::SystemTrace) {
    for node in trace.nodes {
        if !graph.nodes.iter().any(|existing| existing.id == node.id) {
            graph.nodes.push(node);
        }
    }
    graph.relationships.extend(trace.relationships);
    lemma_model::dedup_uses(&mut graph.relationships);
    graph.notes.extend(trace.notes);
}

fn graph_options(args: &GraphArgs) -> lemma_query::GraphOptions {
    lemma_query::GraphOptions {
        direction: match args.direction {
            GraphDirection::Callers => lemma_query::Direction::Callers,
            GraphDirection::Callees => lemma_query::Direction::Callees,
            GraphDirection::Both => lemma_query::Direction::Both,
        },
        depth: args.depth,
        source: match args.source {
            GraphSourceArg::Lsp => lemma_query::GraphSource::Lsp,
            GraphSourceArg::Names => lemma_query::GraphSource::Names,
        },
        max_nodes: args.max_nodes,
        max_names: args.max_names,
        only: args.only.clone(),
        outside: args.outside,
    }
}

fn lookup_options(args: &LookupArgs) -> LookupOptions {
    LookupOptions {
        refresh: args.refresh,
        request_timeout: Duration::from_secs(args.timeout_secs),
        reads_outside: false,
    }
}

/// 0 when a provider answered, with something or nothing.
fn exit_code<T>(outcome: &Outcome<T>) -> u8 {
    if outcome.is_answered() {
        0
    } else {
        EXIT_NO_ANSWER
    }
}

/// A file as the index names it: relative to the snapshot root, with `/`.
/// Where to look a file up: an index, its snapshot, the file's path in it,
/// and, from a workspace, the member holding it.
struct FileIndex {
    db_path: PathBuf,
    snapshot: StoredSnapshot,
    relative: String,
    member: Option<String>,
}

/// The workspace member holding `file`, in its clone or in the worktree it
/// is indexed in, and the file's path inside it. The deepest root wins, as
/// members can be nested.
fn member_file<'m>(members: &'m [StoredMember], file: &Path) -> Option<(&'m StoredMember, String)> {
    let file = file.canonicalize().ok()?;
    members
        .iter()
        .flat_map(|member| [(member, &member.indexed_root), (member, &member.root)])
        .filter_map(|(member, root)| {
            let root = Path::new(root).canonicalize().ok()?;
            let inside = file.strip_prefix(&root).ok()?;
            let parts: Vec<String> = inside
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            Some((root.components().count(), member, parts.join("/")))
        })
        .max_by_key(|(depth, _, _)| *depth)
        .map(|(_, member, relative)| (member, relative))
}

/// A path written from a workspace directory as if from inside one of its
/// members (`python/app.py` for `billing/python/app.py`), when the
/// workspace has no such file and exactly one member does.
fn file_in_one_member(members: &[StoredMember], db_path: &Path, file: &Path) -> Option<PathBuf> {
    if members.is_empty() || file.exists() {
        return None;
    }
    let workspace = db_path.parent()?.parent()?;
    let relative = file.strip_prefix(workspace).ok()?;
    let mut found = members
        .iter()
        .map(|member| Path::new(&member.root).join(relative))
        .filter(|candidate| candidate.exists());
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

fn relative_to_root(snapshot: &StoredSnapshot, file: &Path) -> anyhow::Result<String> {
    let file = file
        .canonicalize()
        .with_context(|| format!("cannot read {}", file.display()))?;
    let root = Path::new(&snapshot.snapshot.root);
    // Never answered from a file of the same name here: the file's own
    // repository has its own index, and its own daemon.
    let relative = file.strip_prefix(root).ok().with_context(|| {
        format!(
            "{} is outside the indexed directory {}; run the command in the repository that \
             file is in",
            file.display(),
            root.display()
        )
    })?;
    let parts: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    Ok(parts.join("/"))
}

/// Splits `file:line:column`, counted from 1, into a path and a zero-based
/// position.
fn parse_location(location: &str) -> anyhow::Result<(PathBuf, Position)> {
    let invalid = || format!("`{location}` is not `file:line:column`");
    let (rest, column) = location.rsplit_once(':').with_context(invalid)?;
    let (path, line) = rest.rsplit_once(':').with_context(invalid)?;
    let line: u32 = line.parse().with_context(invalid)?;
    let column: u32 = column.parse().with_context(invalid)?;
    if path.is_empty() || line == 0 || column == 0 {
        bail!("{}; lines and columns count from 1", invalid());
    }
    let position = Position {
        line: line - 1,
        column: column - 1,
    };
    Ok((PathBuf::from(path), position))
}

/// `45s`, `12m`, `3h`: the largest whole unit.
fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

/// `.lemma/index.ls` under the indexed directory, creating the directory.
fn default_index_path(root: &Path) -> anyhow::Result<PathBuf> {
    let directory = root.join(LEMMA_DIRECTORY);
    fs::create_dir_all(&directory)
        .with_context(|| format!("could not create {}", directory.display()))?;
    Ok(directory.join(INDEX_FILE))
}

fn remove_database(db_path: &Path) -> anyhow::Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = db_path.as_os_str().to_owned();
        file.push(suffix);
        let file = PathBuf::from(file);
        if file.exists() {
            fs::remove_file(&file)
                .with_context(|| format!("could not remove {}", file.display()))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn inode_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|metadata| metadata.ino())
}

#[cfg(not(unix))]
fn inode_of(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use lemma_store::SymbolId;

    use super::*;

    #[test]
    fn a_long_reason_is_cut_and_says_how_much_was_left_out() {
        let reason = "one\ntwo\nthree\nfour\nfive\nsix";

        assert_eq!(shortened(reason), "one\ntwo\nthree\nfour\n  and 2 more");
    }

    fn graph_with_one_note() -> lemma_model::UseGraph {
        lemma_model::UseGraph {
            notes: vec!["a note".to_owned()],
            ..lemma_model::UseGraph::default()
        }
    }

    #[test]
    fn a_skipped_trace_alone_does_not_make_a_graph_unanswered() {
        assert!(!is_unanswered(&graph_with_one_note(), true));
    }

    #[test]
    fn a_note_about_a_provider_still_makes_an_empty_graph_unanswered() {
        assert!(is_unanswered(&graph_with_one_note(), false));
    }

    #[test]
    fn a_short_reason_is_kept_whole() {
        assert_eq!(shortened("one\ntwo"), "one\ntwo");
    }

    fn candidate(id: u128, name: &str, kind: SymbolKind) -> StoredSymbol {
        let position = Position { line: 0, column: 0 };
        let span = lemma_model::Span {
            start: position,
            end: position,
        };
        StoredSymbol {
            id: SymbolId::from(id),
            path: "store.go".to_owned(),
            language: Language::Go,
            symbol: lemma_model::Symbol {
                name: name.rsplit('.').next().unwrap_or(name).to_owned(),
                qualified_name: name.to_owned(),
                kind,
                span,
                name_span: span,
            },
        }
    }

    fn in_member(member: &str, id: u128, name: &str) -> StoredSymbol {
        let mut symbol = candidate(id, name, SymbolKind::Class);
        symbol.path = format!("{member}:store.go");
        symbol
    }

    #[test]
    fn exact_matches_in_later_members_outrank_partial_matches_in_earlier_ones() {
        let found = vec![
            in_member("#alpha", 1, "tool"),
            in_member("#alpha", 2, "Tools"),
            in_member("#beta", 3, "Tool"),
            in_member("#gamma", 4, "Tool"),
        ];

        let best = best_across_members(found, "Tool", 2);

        let paths: Vec<&str> = best.iter().map(|symbol| symbol.path.as_str()).collect();
        assert_eq!(paths, ["#beta:store.go", "#gamma:store.go"]);
    }

    #[test]
    fn partial_matches_across_members_rank_shorter_qualified_names_first() {
        let found = vec![
            in_member("#alpha", 1, "Registry.ToolSchema"),
            in_member("#beta", 2, "ToolSet"),
        ];

        let best = best_across_members(found, "Tool", 50);

        let names: Vec<&str> = best
            .iter()
            .map(|symbol| symbol.symbol.qualified_name.as_str())
            .collect();
        assert_eq!(names, ["ToolSet", "Registry.ToolSchema"]);
    }

    #[test]
    fn an_id_names_its_symbol_whatever_filters_come_with_it() {
        let mut store = Store::open_in_memory().unwrap();
        let snapshot = lemma_model::Snapshot {
            root: "/repo".to_owned(),
            revision: None,
            is_dirty: false,
            fingerprint: "fp".to_owned(),
        };
        let execute = candidate(0, "Tools.execute", SymbolKind::Method).symbol;
        let files = [lemma_store::StampedFile {
            path: "src/models/tools.py".to_owned(),
            record: lemma_store::FileRecord::from_symbols(
                "hash",
                Language::Python,
                false,
                vec![execute],
            ),
            stamp: lemma_store::FileStamp::default(),
        }];
        store
            .replace_snapshot(&lemma_store::NewSnapshot {
                snapshot: &snapshot,
                extractor_version: "1",
                indexed_at_ns: 0,
                files: &files,
                uncommitted_paths: &[],
            })
            .unwrap();
        let stored = store.snapshot_for_root("/repo").unwrap().unwrap();
        let id = store.symbol_keys(stored.id).unwrap()[0].id;
        let filters = crate::cli::Filters {
            kind: None,
            language: None,
            path: Some("test".to_owned()),
            prefers_implementable: false,
        };

        let short = &id.short()[..8];
        let found = select_symbol(&store, &stored, &format!("#{short}"), filters).unwrap();

        assert!(matches!(found, SymbolResolution::Resolved(symbol) if symbol.id == id));
    }

    #[test]
    fn a_long_lived_engine_lets_go_of_an_index_whose_directory_is_gone() {
        let kept = tempfile::tempdir().unwrap();
        let gone = tempfile::tempdir().unwrap();
        let kept_db = kept.path().join(".lemma/index.ls");
        let gone_db = gone.path().join(".lemma/index.ls");
        let mut engine = Engine::long_lived();
        for db_path in [&kept_db, &gone_db] {
            std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            open_store(&mut engine.stores, db_path).unwrap();
        }
        let gone_path = gone.path().to_owned();
        drop(gone);

        engine.maintain(&IdlePolicy::default(), false);

        assert!(!gone_path.exists());
        assert_eq!(engine.stores.keys().collect::<Vec<_>>(), [&kept_db]);
    }

    /// A workspace of one committed repository under `root`; its
    /// description.
    fn workspace_of_one(root: &Path) -> PathBuf {
        let web = root.join("web");
        std::fs::create_dir_all(web.join("src")).unwrap();
        std::fs::write(web.join("src/charge.ts"), "export const charge = 1;\n").unwrap();
        std::fs::write(
            web.join("mod.lm"),
            "module web\n\nexport service web {\n    index: { include: [\"src\"] }\n}\n",
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "web",
            ],
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&web)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
        std::fs::write(
            root.join("mod.lm"),
            "module shop\n\nworkspace {\n    repo web = local(\"web\")\n}\n",
        )
        .unwrap();
        root.join("mod.lm").canonicalize().unwrap()
    }

    #[test]
    fn a_long_lived_engine_lets_go_of_a_traced_workspace_that_is_gone_or_unused() {
        let kept = tempfile::tempdir().unwrap();
        let gone = tempfile::tempdir().unwrap();
        let kept_manifest = workspace_of_one(kept.path());
        let gone_manifest = workspace_of_one(gone.path());
        let mut engine = Engine::long_lived();
        assert!(engine.traced_workspace(&kept_manifest).is_some());
        assert!(engine.traced_workspace(&gone_manifest).is_some());
        drop(gone);
        let keeps_two_hours = IdlePolicy {
            pause_after: None,
            stop_after: Some(Duration::from_secs(2 * 60 * 60)),
            memory_budget_bytes: None,
        };
        let keeps_nothing = IdlePolicy {
            stop_after: Some(Duration::ZERO),
            ..keeps_two_hours
        };

        engine.maintain(&keeps_two_hours, false);
        let after_one_vanished: Vec<PathBuf> = engine.traced_workspaces.keys().cloned().collect();
        engine.maintain(&keeps_nothing, false);

        assert_eq!(after_one_vanished, [kept_manifest]);
        assert!(engine.traced_workspaces.is_empty());
    }

    #[test]
    fn workspaces_traced_share_the_watches_graphs_may_take() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first_manifest = workspace_of_one(first.path());
        let second_manifest = workspace_of_one(second.path());
        let mut engine = Engine::long_lived();
        let unlimited = engine.traced_workspace(&first_manifest).unwrap().watches();

        engine.set_graph_watches(Some(unlimited));
        let within = engine.traced_workspace(&first_manifest).unwrap().watches();
        let with_none_left = engine.traced_workspace(&second_manifest).unwrap().watches();

        assert_eq!(within, unlimited);
        assert_eq!(with_none_left, 0);
    }

    /// The graph of `symbol`, asked from `cwd`.
    fn graph_ask(cwd: &Path, symbol: &str) -> GraphAsk {
        let cli = <Cli as clap::Parser>::try_parse_from(["lemma", "graph", symbol]).unwrap();
        let Command::Graph(args) = cli.command else {
            panic!("not a graph");
        };
        GraphAsk {
            invocation: Invocation {
                cwd: cwd.to_path_buf(),
                path_env: None,
            },
            db: None,
            providers_file: None,
            args,
            indexing: Indexing::Refresh,
        }
    }

    fn symbols_of(asks: &[GraphAsk]) -> Vec<&str> {
        let symbols = asks.iter().map(|ask| ask.args.target.symbol.as_str());
        symbols.collect()
    }

    #[test]
    fn the_graphs_kept_are_the_last_asked_each_once_and_the_latest_first() {
        let cwd = Path::new("/shop");
        let mut asks = Vec::new();

        for symbol in ["a", "b", "a", "c", "d", "e"] {
            keep_ask(&mut asks, graph_ask(cwd, symbol), 4);
        }

        assert_eq!(symbols_of(&asks), ["e", "d", "c", "a"]);
    }

    #[test]
    fn getting_ready_gives_way_to_a_command_and_goes_on_after_it() {
        let root = tempfile::tempdir().unwrap();
        let manifest = workspace_of_one(root.path());
        let mut engine = Engine::long_lived();
        assert!(engine.traced_workspace(&manifest).is_some());
        let asks = [graph_ask(root.path(), "a"), graph_ask(root.path(), "b")];
        engine.unprepared.insert(manifest.clone(), asks.into());
        let is_waiting = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let waiting = Arc::clone(&is_waiting);
        engine.give_way_when(Arc::new(move || {
            waiting.load(std::sync::atomic::Ordering::Relaxed)
        }));

        engine.prepare_graphs(Prepare::Graph, None, Instant::now());
        let left_while_waited_on = engine.unprepared.get(&manifest).map_or(0, VecDeque::len);
        is_waiting.store(false, std::sync::atomic::Ordering::Relaxed);
        engine.prepare_graphs(Prepare::Graph, None, Instant::now());

        assert_eq!(left_while_waited_on, 2);
        assert!(!engine.unprepared.contains_key(&manifest));
    }

    #[test]
    fn changing_the_watches_graphs_may_take_lets_go_of_the_workspaces_watched() {
        let root = tempfile::tempdir().unwrap();
        let manifest = workspace_of_one(root.path());
        let mut engine = Engine::long_lived();
        assert!(engine.traced_workspace(&manifest).is_some());

        engine.set_graph_watches(None);
        let after_the_same = engine.traced_workspaces.len();
        engine.set_graph_watches(Some(0));
        let after_another = engine.traced_workspaces.len();

        assert_eq!(after_the_same, 1);
        assert_eq!(after_another, 0);
        assert_eq!(engine.traced_workspace(&manifest).unwrap().watches(), 0);
    }

    #[test]
    fn a_field_named_after_its_type_does_not_hide_the_type() {
        let ambiguous = SymbolResolution::Ambiguous(vec![
            candidate(1, "Store", SymbolKind::Interface),
            candidate(2, "Server.Store", SymbolKind::Field),
        ]);

        let narrowed = narrow_to_implementable(ambiguous);

        assert!(
            matches!(narrowed, SymbolResolution::Resolved(symbol) if symbol.id == SymbolId::from(1))
        );
    }

    #[test]
    fn a_members_name_matches_its_directory_with_dashes_or_underscores() {
        assert!(is_same_repository("#web_app", "web-app"));
        assert!(is_same_repository("#functions", "functions"));
        assert!(!is_same_repository("#platform", "functions"));
    }

    #[test]
    fn an_interface_wins_over_a_struct_of_the_same_name() {
        let ambiguous = SymbolResolution::Ambiguous(vec![
            candidate(1, "Backend", SymbolKind::Struct),
            candidate(2, "Backend", SymbolKind::Interface),
        ]);

        let narrowed = narrow_to_implementable(ambiguous);

        assert!(
            matches!(narrowed, SymbolResolution::Resolved(symbol) if symbol.id == SymbolId::from(2))
        );
    }

    #[test]
    fn a_struct_in_another_package_leaves_the_name_ambiguous() {
        let mut elsewhere = candidate(1, "Backend", SymbolKind::Struct);
        elsewhere.path = "storage/backend.go".to_owned();
        let ambiguous = SymbolResolution::Ambiguous(vec![
            elsewhere,
            candidate(2, "Backend", SymbolKind::Interface),
        ]);

        let narrowed = narrow_to_implementable(ambiguous);

        assert!(matches!(narrowed, SymbolResolution::Ambiguous(several) if several.len() == 2));
    }

    #[test]
    fn a_name_with_no_implementable_symbol_stays_ambiguous() {
        let ambiguous = SymbolResolution::Ambiguous(vec![
            candidate(1, "A.store", SymbolKind::Field),
            candidate(2, "B.store", SymbolKind::Field),
        ]);

        let narrowed = narrow_to_implementable(ambiguous);

        assert!(matches!(narrowed, SymbolResolution::Ambiguous(several) if several.len() == 2));
    }

    #[test]
    fn repository_qualified_ids_are_read_in_every_written_form() {
        let forms = [
            "#billing:9f3c0a12",
            "#billing:#9f3c0a12",
            "#billing#9f3c0a12",
        ];

        let read: Vec<Option<(String, String)>> =
            forms.iter().map(|form| qualified_id(form)).collect();

        assert!(
            read.iter()
                .all(|id| *id == Some(("#billing".to_owned(), "9f3c0a12".to_owned())))
        );
        assert_eq!(qualified_id("#9f3c0a12"), None);
        assert_eq!(qualified_id("#billing:services.api.create"), None);
    }

    #[test]
    fn a_member_is_known_by_the_workspace_composing_it_whatever_its_directory() {
        let workspace = tempfile::tempdir().unwrap();
        let git = |directory: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(directory)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        let billing = workspace.path().join("billing-service");
        std::fs::create_dir_all(&billing).unwrap();
        std::fs::write(billing.join("mod.lm"), "module billing\n").unwrap();
        git(&billing, &["init", "-q"]);
        git(&billing, &["add", "."]);
        git(&billing, &["commit", "-q", "-m", "billing"]);
        let worktree = workspace.path().join("billing-feature");
        let target = worktree.display().to_string();
        git(&billing, &["worktree", "add", "-q", "--detach", &target]);
        std::fs::write(
            workspace.path().join("mod.lm"),
            "module shop\n\nworkspace {\n    repo billing = local(\"billing-service\")\n}\n",
        )
        .unwrap();

        assert!(is_composed_as(&billing, "#billing"));
        assert!(is_composed_as(&worktree, "#billing"));
        assert!(!is_composed_as(&billing, "#web"));
    }

    #[test]
    fn a_search_path_naming_a_member_searches_inside_it() {
        let member = StoredMember {
            name: "#platform".to_owned(),
            root: "/work/platform".to_owned(),
            revision: None,
            indexed_root: "/work/platform".to_owned(),
            database: String::new(),
        };
        let filter = |path: &str| SymbolFilter {
            text: "Session".to_owned(),
            name_match: lemma_store::NameMatch::Contains,
            kind: None,
            language: None,
            path_contains: Some(path.to_owned()),
            limit: 10,
        };
        let inside = |path: &str| member_filter(&member, &filter(path)).map(|f| f.path_contains);

        assert_eq!(inside("platform"), Some(None));
        assert_eq!(
            inside("platform/apps/api"),
            Some(Some("apps/api".to_owned()))
        );
        assert_eq!(inside("#platform:apps"), Some(Some("apps".to_owned())));
        assert_eq!(inside("apps/api"), None);
        assert_eq!(inside("platforms"), None);
    }

    #[test]
    fn a_path_from_inside_one_member_is_found_from_the_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let db_path = workspace.path().join(".lemma/index.ls");
        let member = |name: &str| {
            let root = workspace.path().join(name);
            std::fs::create_dir_all(root.join("src")).unwrap();
            StoredMember {
                name: format!("#{name}"),
                root: root.display().to_string(),
                revision: None,
                indexed_root: root.display().to_string(),
                database: String::new(),
            }
        };
        let members = [member("web"), member("api")];
        std::fs::write(workspace.path().join("api/src/app.py"), "").unwrap();
        std::fs::write(workspace.path().join("web/src/main.ts"), "").unwrap();
        std::fs::write(workspace.path().join("api/src/main.ts"), "").unwrap();
        let from_workspace =
            |path: &str| file_in_one_member(&members, &db_path, &workspace.path().join(path));

        assert_eq!(
            from_workspace("src/app.py"),
            Some(workspace.path().join("api/src/app.py"))
        );
        assert_eq!(from_workspace("src/main.ts"), None);
        assert_eq!(from_workspace("api/src/app.py"), None);
        assert_eq!(from_workspace("src/gone.py"), None);
    }

    #[test]
    fn a_name_qualified_by_a_member_names_it_inside_that_member() {
        let member = StoredMember {
            name: "#platform".to_owned(),
            root: String::new(),
            revision: None,
            indexed_root: String::new(),
            database: String::new(),
        };
        let members = [member];

        let found = member_qualified_name(&members, "#platform:registerActionExecute");

        assert_eq!(
            found,
            Some(("#platform".to_owned(), "registerActionExecute".to_owned()))
        );
        assert_eq!(member_qualified_name(&members, "#web:charge"), None);
        assert_eq!(member_qualified_name(&members, "Router.delete"), None);
    }

    #[test]
    fn a_workspace_path_maps_onto_the_member_holding_it() {
        let workspace = tempfile::tempdir().unwrap();
        let platform = workspace.path().join("repos/platform");
        let worktree = workspace.path().join("worktrees/platform");
        std::fs::create_dir_all(platform.join("apps/worker")).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        let file = platform.join("apps/worker/execute.go");
        std::fs::write(&file, "package worker\n").unwrap();
        let member = |name: &str, root: &Path, indexed: &Path| StoredMember {
            name: name.to_owned(),
            root: root.display().to_string(),
            revision: None,
            indexed_root: indexed.display().to_string(),
            database: String::new(),
        };
        let members = [
            member(
                "#web",
                &workspace.path().join("repos/web"),
                &workspace.path().join("repos/web"),
            ),
            member("#platform", &platform, &worktree),
        ];

        let (found, relative) = member_file(&members, &file).unwrap();

        assert_eq!(found.name, "#platform");
        assert_eq!(relative, "apps/worker/execute.go");
        assert!(member_file(&members, workspace.path()).is_none());
    }

    #[test]
    fn locations_count_from_one() {
        let (path, position) = parse_location("src/app.py:12:5").unwrap();

        assert_eq!(path, PathBuf::from("src/app.py"));
        assert_eq!(
            position,
            Position {
                line: 11,
                column: 4
            }
        );
    }

    #[test]
    fn locations_need_a_line_and_column() {
        assert!(parse_location("src/app.py:12").is_err());
        assert!(parse_location("src/app.py:0:1").is_err());
    }
}
