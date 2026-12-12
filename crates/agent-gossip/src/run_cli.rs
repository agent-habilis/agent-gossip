use crate::cli;
use crate::cli::Cli;
use crate::cli::args::Commands;
use crate::cli_command::cli_command;
use crate::cli_error::CliError;
use crate::register_build_version::register_build_version;

/// Parse `argv` and run the selected CLI subcommand to completion.
///
/// This is the entire body of the `agent-gossip` binary; it is
/// public so the thin `src/main.rs` shim (which owns only
/// process-level concerns: tracing init, terminal echo) can call it.
/// The subcommand dispatch + per-command logic lives in `cli`.
///
/// # Errors
/// Propagates any error from the selected subcommand — mesh setup
/// failure, join timeout, IPC errors, invalid mesh-mode flags, etc.
pub async fn run_cli() -> Result<(), CliError> {
    register_build_version();
    // Parse through `cli_command()` (not `Cli::parse()`) so the `help`
    // subcommand blurb override in that builder applies at runtime too.
    let parsed = cli_command()
        .try_get_matches()
        .and_then(|matches| <Cli as clap::FromArgMatches>::from_arg_matches(&matches));
    // Before anything reads the runtime base, the migration's plug lock included.
    if let Ok(Cli {
        runtime_base: Some(base),
        ..
    }) = &parsed
    {
        crate::runtime_base::set_override(base.clone());
    }
    migrate_skills_before(&parsed);
    let cli = parsed.unwrap_or_else(|error| error.exit());
    // Box the single large await so it lives on the heap, not this frame —
    // the same lever the event loop uses (see `daemon::event_loop`); the
    // setup → run future is near clippy's `large_futures` budget.
    Box::pin(cli::dispatch(cli))
        .await
        .map_err(CliError::Command)
}

/// After `brew upgrade` from the skills release, the old skills are the only
/// callers of the new binary, and the first lines they run no longer parse,
/// so the migration runs before a parse error exits. `plug` and `unplug`
/// remove the skills themselves. A migration that does not complete never
/// touches the command: the next command tries again.
fn migrate_skills_before(parsed: &Result<Cli, clap::Error>) {
    if let Ok(Cli {
        command: Commands::Plug { .. } | Commands::Unplug { .. },
        ..
    }) = parsed
    {
        return;
    }
    cli::plug::migrate_skills();
}
