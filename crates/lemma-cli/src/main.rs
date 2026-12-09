//! The `lemma` command-line tool.
//!
//! Commands run in a background daemon that keeps the index open and
//! language servers warm, so the command itself only forwards its arguments.
//! With `--no-daemon`, `LEMMA_NO_DAEMON=1`, on platforms without Unix
//! sockets, or if no daemon can be started, the command runs in-process.

mod addresses;
mod anchors;
mod check;
mod check_server;
mod cli;
mod cloning;
mod config;
#[cfg(unix)]
mod daemon;
mod duration;
mod engine;
mod history;
mod logging;
mod map;
mod mcp;
mod output;
mod runtime;
mod selection;
#[cfg(unix)]
mod sentry;
mod trace;
mod verify;
mod watched;
mod workspace;

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;

#[cfg(unix)]
use crate::cli::DaemonAction;
use crate::cli::{Cli, Command};
use crate::engine::{Engine, Invocation};

fn main() -> ExitCode {
    let mut cli = Cli::parse();
    let logger = logging::init(cli.logging);
    log::info!(
        "lemma {} ({})",
        env!("CARGO_PKG_VERSION"),
        executable_name()
    );
    if let Command::Daemon(args) = &cli.command {
        if matches!(args.action, Some(cli::DaemonAction::Lsp(_))) {
            return manage_servers(&cli);
        }
        if let Some(cli::DaemonAction::Sentry(sentry)) = &args.action {
            return control_sentry(sentry, cli.json);
        }
        return run_daemon(args, logger);
    }
    // Before asking about cloning: an editor's server reads its messages
    // from standard input, and never clones.
    if let Command::Lsp(args) = &cli.command {
        log::info!("serving check diagnostics over LSP on stdin and stdout");
        return check_server::run(args);
    }
    let declined_cloning = cloning::ask_before_cloning(&mut cli);
    if let Command::Verify(args) = &cli.command {
        let lsp = check::LanguageServers {
            asks_daemon: !cli.no_daemon && !daemon_disabled_by_environment(),
            providers_file: cli.providers.clone(),
        };
        return verify::run(args, &lsp, !cli.in_own_process, cli.json);
    }
    if let Command::Map(args) = &cli.command {
        let lsp = check::LanguageServers {
            asks_daemon: !cli.no_daemon && !daemon_disabled_by_environment(),
            providers_file: cli.providers.clone(),
        };
        return map::run(args, &lsp);
    }
    if let Command::Check(args) = &cli.command {
        let asks_daemon = !cli.no_daemon && !daemon_disabled_by_environment();
        return check::run(args, asks_daemon && !cli.in_own_process, cli.json);
    }
    if matches!(cli.command, Command::Mcp) {
        let uses_daemon = !cli.no_daemon && !daemon_disabled_by_environment();
        log::info!("serving MCP on stdin and stdout; daemon: {uses_daemon}");
        return run_mcp(uses_daemon);
    }
    let Ok(cwd) = std::env::current_dir() else {
        eprintln!("error: could not read the current directory");
        return ExitCode::FAILURE;
    };
    if let Some(reason) = in_process_reason(&cli) {
        log::info!("running in this process: {reason}");
        return run_in_process(cli, cwd);
    }
    if let Some(code) = forward(cwd.clone(), declined_cloning) {
        return code;
    }
    log::info!("no daemon serves this directory, and none was started; running in this process");
    run_in_process(cli, cwd)
}

/// Runs `lemma daemon lsp` in the daemon, whose servers it manages,
/// starting a daemon if none is running.
fn manage_servers(cli: &Cli) -> ExitCode {
    if cli.no_daemon || daemon_disabled_by_environment() {
        eprintln!("error: `lemma daemon lsp` manages the daemon's servers; it needs the daemon");
        return ExitCode::FAILURE;
    }
    let Ok(cwd) = std::env::current_dir() else {
        eprintln!("error: could not read the current directory");
        return ExitCode::FAILURE;
    };
    if let Some(code) = forward(cwd, false) {
        return code;
    }
    eprintln!(
        "error: no lemma daemon serves this directory, and none was started; \
         `lemma daemon start` starts its workspace's"
    );
    ExitCode::FAILURE
}

/// Why a command runs in this process rather than the daemon, if it does.
fn in_process_reason(cli: &Cli) -> Option<&'static str> {
    if cli.no_daemon {
        return Some("--no-daemon");
    }
    if daemon_disabled_by_environment() {
        return Some("LEMMA_NO_DAEMON is set");
    }
    None
}

/// The running executable, so a log says which `lemma` ran.
fn executable_name() -> String {
    std::env::current_exe().map_or_else(
        |_| "unknown executable".to_owned(),
        |path| path.display().to_string(),
    )
}

fn run_mcp(uses_daemon: bool) -> ExitCode {
    match mcp::serve(uses_daemon) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn daemon_disabled_by_environment() -> bool {
    std::env::var_os("LEMMA_NO_DAEMON").is_some_and(|value| value != "0")
}

fn run_in_process(cli: Cli, cwd: std::path::PathBuf) -> ExitCode {
    let invocation = Invocation {
        cwd,
        path_env: None,
    };
    let mut engine = Engine::one_shot();
    match config::when_slow_for_one_process() {
        Ok(when_slow) => engine.set_when_slow(when_slow),
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::FAILURE;
        }
    }
    let mut stdout = std::io::stdout().lock();
    let result = engine.execute(cli, &invocation, &mut stdout);
    engine.shutdown();
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn forward(cwd: std::path::PathBuf, declined_cloning: bool) -> Option<ExitCode> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if declined_cloning {
        args.push("--no-clone".to_owned());
    }
    let finished = daemon::forward(args, cwd, daemon::Asker::Command)?;
    // Output that cannot be written (a closed pipe) is not worth reporting.
    let _ = std::io::stdout().write_all(finished.stdout.as_bytes());
    let _ = std::io::stderr().write_all(finished.stderr.as_bytes());
    Some(ExitCode::from(finished.exit_code))
}

#[cfg(not(unix))]
fn forward(_cwd: std::path::PathBuf, _declined_cloning: bool) -> Option<ExitCode> {
    None
}

#[cfg(unix)]
fn run_daemon(args: &cli::DaemonArgs, logger: &'static logging::Logger) -> ExitCode {
    let Ok(cwd) = std::env::current_dir() else {
        eprintln!("error: could not read the current directory");
        return ExitCode::FAILURE;
    };
    let result = match args.action {
        // `main` forwards these to the daemon before getting here.
        Some(DaemonAction::Lsp(_)) => Err(anyhow::anyhow!("`lemma daemon lsp` needs the daemon")),
        Some(DaemonAction::Sentry(_)) => {
            Err(anyhow::anyhow!("`lemma daemon sentry` needs the daemon"))
        }
        Some(DaemonAction::Start) => {
            daemon::start(&cwd).map(|started| println!("{}", said_of(&started)))
        }
        Some(DaemonAction::Stop { all }) => daemon::stop(&cwd, all).map(|stopped| {
            if stopped == 0 {
                eprintln!("{}", none_running(&cwd, all));
            }
        }),
        Some(DaemonAction::Status { all }) => daemon::status(&cwd, all).map(|reports| {
            if reports.is_empty() {
                println!("{}", none_running(&cwd, all));
            }
            print!("{}", reports.join("\n"));
        }),
        None => daemon::serve(
            args.root.as_deref(),
            args.idle_secs.map(std::time::Duration::from_secs),
            logger,
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// What `lemma daemon start` says of a daemon's workspace root, if it has
/// one, and whether it was already serving.
#[cfg(unix)]
fn said_of(started: &(Option<std::path::PathBuf>, bool)) -> String {
    let serves = match &started.0 {
        Some(root) => format!("serves {}", root.display()),
        None => "serves every directory (LEMMA_DAEMON_SOCKET)".to_owned(),
    };
    if started.1 {
        return format!("a lemma daemon already {serves}");
    }
    format!("started a lemma daemon: it {serves}")
}

/// What `status` and `stop` say when they find no daemon: for `cwd`, with
/// the workspace one would be started for.
#[cfg(unix)]
fn none_running(cwd: &std::path::Path, all: bool) -> String {
    if all {
        return "no lemma daemon is running".to_owned();
    }
    format!(
        "no lemma daemon serves this directory; `lemma daemon start` starts one for the \
         workspace {}",
        daemon::workspace_root_of(cwd).display()
    )
}

#[cfg(unix)]
fn control_sentry(args: &cli::SentryArgs, json: bool) -> ExitCode {
    let Ok(cwd) = std::env::current_dir() else {
        eprintln!("error: could not read the current directory");
        return ExitCode::FAILURE;
    };
    let action = match &args.action {
        cli::SentryCommand::Start { manifest } => daemon::SentryAction::Start {
            manifest: check::entry_manifest_in(&cwd, manifest),
        },
        cli::SentryCommand::Stop => daemon::SentryAction::Stop,
        cli::SentryCommand::Status => daemon::SentryAction::Status,
        cli::SentryCommand::Events { since, wait } => {
            let wait = match wait.as_deref().map(duration::parse_duration) {
                None => None,
                Some(Ok(wait)) => wait,
                Some(Err(error)) => {
                    eprintln!("error: --wait: {error:#}");
                    return ExitCode::FAILURE;
                }
            };
            daemon::SentryAction::Events {
                since: since.clone(),
                wait_ms: wait.map_or(0, |wait| {
                    u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
                }),
                json,
            }
        }
    };
    let place = match &action {
        daemon::SentryAction::Start { manifest } => manifest.parent().unwrap_or(&cwd),
        _ => &cwd,
    }
    .to_path_buf();
    match daemon::sentry_control(&place, action) {
        Ok(Some((stdout, stderr, exit_code))) => {
            print!("{stdout}");
            eprint!("{stderr}");
            ExitCode::from(exit_code)
        }
        Ok(None) => {
            eprintln!(
                "error: no lemma daemon serves this directory; `lemma daemon sentry start` \
                 starts one unless `[daemon] autostart` keeps commands from it"
            );
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn control_sentry(_args: &cli::SentryArgs, _json: bool) -> ExitCode {
    eprintln!("error: sentry runs in the lemma daemon, which needs Unix sockets");
    ExitCode::FAILURE
}

#[cfg(not(unix))]
fn run_daemon(_args: &cli::DaemonArgs, _logger: &'static logging::Logger) -> ExitCode {
    eprintln!("error: the lemma daemon needs Unix sockets");
    ExitCode::FAILURE
}
