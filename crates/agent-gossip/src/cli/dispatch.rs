use anyhow::Result;
use habilis_network::runtime::tuning;
use habilis_network::runtime::tuning::Tuning;
use habilis_network::util::logs;
use habilis_network::util::logs::LogConfig;

use super::a2a::a2a;
use super::ack::ack;
use super::args::{self, Cli, Commands};
use super::create::create;
use super::dashboard_cmd::dashboard_cmd;
use super::install_tuning::install_tuning;
use super::invite::invite;
use super::join::join;
use super::meta::meta;
use super::peers::peers;
use super::ping::ping;
use super::poll::poll;
use super::ready_state_file;
use super::state::state;
use super::topic::topic;
use super::topology_cmd::topology_cmd;
use crate::a2a::tuning as a2a_tuning;
use crate::a2a::tuning::Tuning as A2aTuning;

/// Run the selected subcommand to completion.
///
/// # Errors
/// Propagates any error from the selected subcommand — mesh setup
/// failure, join timeout, IPC errors, invalid mesh-mode flags, etc.
pub(crate) async fn dispatch(cli: Cli) -> Result<()> {
    // Install the log-path config from the global flags before any
    // subcommand resolves its log file (the buffered sink flushes at
    // `logging::attach`, after this). Replaces the old AHS_LOG_DIR /
    // AHS_LOG_MAX_BYTES env reads.
    let mut log_config = LogConfig::default();
    log_config.base = Some(crate::runtime_base());
    log_config.dir = cli.log_dir;
    log_config.max_bytes = cli.log_max_bytes;
    log_config.raw = cli.log_raw;
    logs::configure(log_config);
    // Source the process tuning from the (hidden) flags before any handler
    // resolution reads it — e.g. `create --advertise` checks the
    // `directory_private` guard while building its `SetupKind`, before the
    // event loop. Replaces the former env-var overrides.
    match cli.command {
        // The event-loop futures (`create`/`join`/`discover`/`mcp::run`) are
        // boxed: each holds a full `EventLoopState`/session, so they sit right at
        // clippy's `large_futures` 16 KiB threshold — boxing keeps the dispatch
        // future small and the size off the knife's edge as those types grow.
        Commands::Create { options } => {
            install_tuning(&options.shared.tuning);
            Box::pin(create(options)).await
        }
        Commands::Join { options } => {
            install_tuning(&options.shared.tuning);
            let env_room = std::env::var(args::DEFAULT_ROOM_ENV).ok();
            let target = args::resolve_target(
                options.gossip.and_then(args::GossipArg::into_target),
                env_room.as_deref(),
            )
            .map_err(anyhow::Error::msg)?;
            Box::pin(join(
                target,
                options.nickname,
                options.password,
                options.shared,
            ))
            .await
        }
        Commands::Topic { options } => {
            install_tuning(&options.shared.tuning);
            Box::pin(topic(options)).await
        }
        Commands::Leave { options } => super::session::leave(options).await,
        Commands::Session { options } => super::session::session(&options),
        Commands::BellCheck { options } => {
            if super::session::bell_check(&options).await? {
                // 3, not 1 or 2: clap's usage error is 2, and 1 is any error.
                std::io::Write::flush(&mut std::io::stdout())?;
                std::process::exit(3);
            }
            Ok(())
        }
        Commands::Poll { options } => poll(options).await,
        Commands::Ack { options } => ack(options).await,
        Commands::Ping { options } => ping(options).await,
        Commands::A2a { action } => Box::pin(a2a(action)).await,
        Commands::Peers { options } => peers(options).await,
        Commands::Invite { options } => invite(options).await,
        Commands::State { action } => state(action).await,
        Commands::Meta { action } => meta(action).await,
        Commands::Dashboard { options } => dashboard_cmd(options).await,
        Commands::Topology { options } => topology_cmd(options).await,
        Commands::Ready { options } => ready_state_file::ready(options).await,
        Commands::Discover { options } => {
            install_tuning(&options.tuning);
            Box::pin(super::discover::discover(options)).await
        }
        Commands::Mcp {
            directory_private,
            ping_window_secs,
            longpoll_max_ms,
            plugin_push,
            instructions,
        } => {
            if instructions {
                // One text for every delivery mode, so `--plugin-push` changes nothing here.
                print!("{}", crate::mcp::MCP_INSTRUCTIONS);
                return Ok(());
            }
            // The MCP server holds no `SharedServerOpts`; install just the
            // hidden knobs the suite varies (loopback directory, short ping
            // window, short long-poll park) over the production defaults.
            let mut mcp_tuning = Tuning::DEFAULTS;
            mcp_tuning.ping_window = std::time::Duration::from_secs(ping_window_secs);
            mcp_tuning.directory_private = directory_private;
            tuning::init(mcp_tuning);
            a2a_tuning::init(A2aTuning {
                longpoll_max_ms,
                ..A2aTuning::DEFAULTS
            });
            let daemon_tuning = crate::mcp::DaemonTuning {
                directory_private,
                ping_window_secs,
                longpoll_max_ms,
            };
            let delivery = if plugin_push {
                crate::mcp::Delivery::Plugin
            } else {
                crate::mcp::Delivery::Pull
            };
            Box::pin(crate::mcp::run(daemon_tuning, delivery)).await
        }
        // The manual is embedded at compile time (`include_str!`), so the
        // binary documents itself with no repo checkout.
        Commands::Man => {
            print!("{}", include_str!("../../../../docs/manual.txt"));
            Ok(())
        }
        // The embedded harness plugins and MCP entries written into each agent —
        // self-contained, no repo checkout needed (like `Man`).
        Commands::Plug { sync } => {
            if sync {
                super::plug::sync()
            } else {
                super::plug::plug()
            }
        }
        Commands::Doctor { options } => super::doctor::run(options).await,
    }
}
