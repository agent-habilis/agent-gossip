use crate::cli;
use crate::cli::Cli;
use crate::cli::args::Commands;
use crate::cli_command::cli_command;
use crate::cli_error::CliError;
use crate::register_build_version::register_build_version;
use crate::register_client_identity::register_client_identity;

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
    register_client_identity();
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
    // The flag takes the place of the variable, and the manual is where the rule is written.
    if let Ok(parsed) = &parsed
        && parsed.runtime_base.is_none()
        && !matches!(parsed.command, Commands::Man)
    {
        crate::runtime_base::refuse_relative_variable().map_err(CliError::Command)?;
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

/// The one line an old skill's call gets. The user upgraded with `brew
/// upgrade` alone and the session still holds the old skills, so it says what
/// changed and what to do. It goes to stderr, because stdout is the command's
/// own product.
const UPGRADED: &str = "agent-gossip was upgraded: the gossip-* skills are replaced by the gossip plugin and MCP server. Start a new session (Claude Code: /reload-plugins), then ask the agent to join a gossip; if it has no gossip tools, run `agent-gossip plug`. Rooms from before the upgrade must be joined again.";

/// The words of every 0.20.0 skill's session start and bell re-arm, which this
/// binary no longer has.
const OLD_SKILL_ARGS: [&str; 2] = ["session-file", "--owner-pid"];

/// After `brew upgrade` from the skills release, the old skills are the only
/// callers of the new binary, and the first lines they run no longer parse,
/// so the migration runs before a parse error exits. `plug` removes the
/// skills itself. A migration that does not complete never
/// touches the command: the next command tries again.
///
/// The line goes with the old skill's failing call, not with the run that
/// moved the install: that run may be the old Stop hook, whose stderr no one
/// sees, or another session's, so each failing call explains itself.
fn migrate_skills_before(parsed: &Result<Cli, clap::Error>) {
    if let Ok(Cli {
        command: Commands::Plug { .. },
        ..
    }) = parsed
    {
        return;
    }
    cli::plug::migrate_skills();
    let old_skill_call =
        std::env::args_os().any(|arg| OLD_SKILL_ARGS.iter().any(|old| arg == *old));
    if parsed.is_err() && old_skill_call {
        use std::io::Write as _;

        // A failed write is dropped: the line is advice, never the command's error.
        let _ = writeln!(std::io::stderr(), "{UPGRADED}");
    }
}
