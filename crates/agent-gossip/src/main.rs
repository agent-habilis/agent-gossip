//! Thin binary shim. All CLI logic lives in the library
//! ([`agent_gossip::run_cli`]); `main` owns only process-level
//! concerns the library must not: tracing init.

use anyhow::Result;
use habilis_network::ClientIdentity;

/// Compact global allocator, Linux only. The roughly halved anonymous RSS that
/// justified it was measured on the aarch64 Pi fleet against musl's own malloc,
/// back when the fleet shipped a static-musl binary; it ships glibc now, so
/// treat that number as stale and re-measure before leaning on it. Not on macOS:
/// Apple's libmalloc is already lean there, so mimalloc is pure overhead
/// (measured ~1.6 MB worse), and the OS keeps its default.
#[cfg(target_os = "linux")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Single-threaded runtime: the daemon is I/O-bound (awaits sockets + timers),
// so a worker-per-core pool only spends RSS on idle thread stacks and per-thread
// malloc arenas. current_thread keeps one thread; spawn_blocking still offloads
// the rare blocking call to the blocking pool.
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    #[cfg(panic = "unwind")]
    abort_on_panic();
    // Tracing buffers until create/join resolve mesh+nick, then
    // flushes to the per-member file; else stderr. The filter + sink
    // both live in the crate's `logging` module.
    // A failed log write is dropped, not reported: the report is an
    // `eprintln!` to stderr, which on a full disk is a file that fails too,
    // and `eprintln!` then panics. Under `panic = "abort"` that killed the
    // daemon with exit 134, an empty stderr, and no farewell to its peers.
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(agent_gossip::log_filter())
        .with_writer(agent_gossip::install_log_sink());
    subscriber
        .with_ansi(false)
        .log_internal_errors(false)
        .init();
    // The relays of agent-habilis.com read this name and version from the User-Agent.
    habilis_network::set_client_identity(client_identity()?);
    let result = agent_gossip::run_cli().await;
    agent_gossip::flush_log_if_pending();
    Ok(result?)
}

/// An invalid identity stops every start, so a test pins that this version is valid.
fn client_identity() -> Result<ClientIdentity> {
    Ok(ClientIdentity::new(
        "agent-gossip",
        env!("CARGO_PKG_VERSION"),
    )?)
}

/// Keep the crash semantics of a release build where the profile unwinds (`profile.ci`, dev): a
/// panic in a detached tokio task must end the daemon, as `panic = "abort"` does in release, and
/// not leave it serving with that task gone. The default hook still prints the panic first.
#[cfg(panic = "unwind")]
fn abort_on_panic() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        std::process::abort();
    }));
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_identity_of_this_version_is_valid() {
        super::client_identity().expect("a version the relays refuse would stop every start");
    }
}
