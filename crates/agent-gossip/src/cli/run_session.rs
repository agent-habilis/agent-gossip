use std::path::{self, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, anyhow, bail};
use habilis_network::protocol::Nickname;
use habilis_network::runtime::{
    EventLoopConfig, Resolved, SetupError, SetupKind, SetupParams, run as run_event_loop,
    setup_mesh,
};
use habilis_network::util::{logging, mesh_runtime_dir};

use super::args::SharedServerOpts;
use super::daemon_ownership::DaemonOwnership;
use super::session_claim::SessionClaim;
use super::{detach, leftovers, owned_daemon, start_failure};
use crate::a2a::a2a_app::{A2aApp, Startup, SurfacedIo};
use crate::a2a::task_list_file::{StatePathKind, TaskListFile};
use crate::a2a::{a2a_binding, ipc_command};
use crate::api;
use crate::emission::{Output, OutputMode};
use crate::process_ref::ProcessRef;

/// Validate an operator-supplied `--state-file` path at startup: it must be valid UTF-8 (so the
/// daemon record and CLI commands can round-trip it) and its parent directory, if named, must
/// exist as a directory.
fn validate_state_file(path: &Path) -> Result<()> {
    if path.to_str().is_none() {
        bail!("--state-file path must be valid UTF-8: {}", path.display());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.is_dir()
    {
        if parent.exists() {
            bail!(
                "--state-file parent is not a directory: {}",
                parent.display()
            );
        }
        bail!(
            "--state-file parent directory does not exist: {}",
            parent.display()
        );
    }
    Ok(())
}

/// The owner this daemon records in its state file, read once with its start time. It runs before the
/// launcher detaches and before the mesh is set up, so a bad pid fails the start with one line and
/// leaves no endpoint, lock or key behind.
fn ownership(shared: &SharedServerOpts) -> Result<DaemonOwnership> {
    let live = |pid: u32| {
        // Init outlives every session, so a daemon owned by it would never stop.
        if pid <= 1 {
            bail!(
                "--session-pid {pid} is init or invalid: give the pid of a live process greater than 1"
            );
        }
        ProcessRef::live(pid)
            .ok_or_else(|| anyhow::anyhow!("--session-pid {pid} names no live process"))
    };
    Ok(DaemonOwnership {
        owner: shared.session_pid.map(live).transpose()?,
    })
}

/// Build the output sink, set up the mesh, and run the event loop. The
/// shared spine of `create` and `join` — `resolved` carries the
/// already-resolved [`SetupKind`], author,
/// and advertise directory (see [`habilis_network::runtime::Resolved`]).
pub(super) async fn run_session(
    resolved: Resolved,
    shared: SharedServerOpts,
    stdin_secret: Option<&str>,
) -> Result<()> {
    if let Some(state_file) = shared.state_file.as_deref() {
        validate_state_file(state_file)?;
    }
    let ownership = ownership(&shared)?;
    detach::detach_if_asked(&shared, stdin_secret).await?;
    // The daemon claims its session, not the `--detach` launcher: a launcher that is killed while it
    // waits would let the claim go while its daemon still starts.
    let claim = ownership.owner.map(SessionClaim::take).transpose()?;
    leftovers::sweep_dead_members(&crate::runtime_base());
    leftovers::sweep_logs(&crate::runtime_base());
    let state_file = shared.state_file.clone();
    let ready_seen = Arc::new(AtomicBool::new(false));
    if let Some(claim) = claim {
        tokio::spawn(claim.release_when_ready(Arc::clone(&ready_seen)));
    }
    let result = serve(resolved, shared, ownership, &ready_seen).await;
    // Only an error before `Ready` is a failed start. The engine takes the lock of the member inside
    // the event loop, before `Ready`, so the line is not the end of the setup. An error after `Ready`
    // comes when the daemon has removed its own state file, and a record then would read as the
    // failure of the next start.
    let before_ready = !ready_seen.load(Ordering::Acquire);
    if let (Err(error), Some(state_file), true) = (&result, &state_file, before_ready) {
        start_failure::record(state_file, error);
    }
    result
}

/// The mesh of one session: the setup, then the event loop until it ends. `ready_seen` is set when the
/// engine emits `Ready`.
async fn serve(
    resolved: Resolved,
    shared: SharedServerOpts,
    ownership: DaemonOwnership,
    ready_seen: &Arc<AtomicBool>,
) -> Result<()> {
    let Resolved {
        kind,
        author,
        advertise_directory,
        ..
    } = resolved;
    // Absolute: a replaced session names the path in texts that its agent acts on from any folder.
    let named_state_file = shared
        .state_file
        .as_deref()
        .map(path::absolute)
        .transpose()?;
    // The advertiser reaches the directory over this mesh's own lookups
    // (only `create` advertises, so only `Create` carries them).
    let directory_lookups = if let SetupKind::Create { config, .. } = &kind {
        Some(config.lookups.clone())
    } else {
        None
    };
    // The task list is the one file of the app beside the state path: the engine checks the others.
    let path_kind = StatePathKind::of(named_state_file.as_deref());
    if let Some(state_file) = state_file_before_setup(named_state_file.as_deref(), &kind, &author) {
        TaskListFile::check_state_name(&state_file)?;
        TaskListFile::check(&TaskListFile::beside(&state_file), path_kind)?;
    }
    let out = Output::new(OutputMode::Json, shared.filter_self);
    // The CLI owns the a2a application state. Tap its output so surfaced events
    // reach the app-side `poll`/`fetch` ring; the engine emits `NodeEvent`s
    // through `io.sink()` (`cfg.sink`) and the app's own `Output` render the
    // same tap.
    // `--a2a-serve`: bind the localhost JSON-RPC binding here (the app owns it).
    // Bound *before* the sink is built, because the resolved (possibly
    // ephemeral-assigned) port is one of the two startup diagnostics the sink
    // splices into `ready`; only handing the app its request channel has to
    // wait for the app to exist.
    tracing::info!(target: "habilis_network::lifecycle", phase = "a2a_bind", "daemon startup phase started");
    let binding = match shared.a2a_serve {
        Some(port) => Some(a2a_binding::bind(port).await?),
        None => None,
    };
    tracing::info!(target: "habilis_network::lifecycle", phase = "a2a_bind", "daemon startup phase completed");
    let a2a_serve_port = binding.as_ref().map(|bound| bound.port);
    let io = SurfacedIo::new(out).set_startup(Startup {
        a2a_port: a2a_serve_port,
        ready_seen: Arc::clone(ready_seen),
        cli_daemon: true,
        state_file: named_state_file.clone(),
    });
    let sink = io.sink();
    let runtime_base = crate::runtime_base();
    let mut app = A2aApp::new_with_io(io, runtime_base.clone());
    let http_rx = binding.map(|bound| app.serve_a2a(bound));
    // Advertising needs a live-peer counter shared with the re-broadcast task.
    // Built before setup so the config is complete when it is returned, rather
    // than patched afterwards.
    let advertising = advertise_directory.as_ref().zip(directory_lookups.as_ref());
    let live_count = advertising.map(|_| api::initial_live_count());
    // The mesh mints its own endpoint and serves no extra ALPNs on its
    // Router: the A2A binding stands up a separate endpoint of its own
    // (see `tunnel::expose`), so there is no accept() loop to share.
    let mut setup_params = SetupParams::new(author, sink)
        .max_connections(shared.max_connections)
        .runtime_base(runtime_base.clone())
        // The CLI daemon writes its status file to the default state path, and keeps its member key and its
        // run counter there too: a restart after a crash is the same member. The in-process sessions do not.
        .keys_in_default_state(true);
    setup_params.state_file = named_state_file.clone();
    setup_params.live_count = live_count.clone();
    tracing::info!(target: "habilis_network::lifecycle", phase = "setup_mesh", "daemon startup phase started");
    let config = setup_mesh(kind, setup_params)
        .await
        .map_err(|error| with_advice(error, named_state_file.as_deref()))?;
    tracing::info!(target: "habilis_network::lifecycle", phase = "setup_mesh", "daemon startup phase completed");
    let config = match shared.session_pid {
        Some(owner) => config.set_owner_pid(owner)?,
        None => config,
    };
    app.set_member(config.member_key());
    app.set_ownership(ownership);
    if let Some(state_file) = state_file_of(named_state_file.as_deref(), &config) {
        let list = TaskListFile::beside(&state_file);
        app.set_task_list(TaskListFile::new(list, path_kind));
    }
    // Advertising (`create --advertise`): start the re-broadcast task. It
    // reaches the directory over this mesh's own lookups. The app holds the
    // handle and stops it when this run leaves its mesh.
    app.advertiser = advertise_directory
        .zip(directory_lookups)
        .zip(live_count)
        .map(|((directory, lookups), counter)| {
            let route = api::DirectoryRoute {
                directory,
                lookups,
                base: runtime_base,
            };
            api::spawn_advertiser(&config, counter, route)
        });
    // First point where mesh id + nickname are known — attach the
    // buffered log sink here (see `logging`).
    logging::attach(config.mesh_id(), config.author());
    // Boxed for the same reason `create` boxes the session future: it carries
    // the whole `EventLoopConfig` and sits just over clippy's `large_futures`
    // budget on 64-bit Linux (it fits under it on aarch64 macOS).
    Box::pin(run_event_loop(config, app, None, http_rx))
        .await
        .map_err(anyhow::Error::from)
}

/// The engine says that a replaced run holds the path. What to do about it is for the app to say: its reader can
/// be an agent, and the choice to take a member back is for its user. The refusal can come from the state file alone,
/// so the nickname of this start can differ from the one of the member.
fn with_advice(error: SetupError, state_file: Option<&Path>) -> anyhow::Error {
    if matches!(error, SetupError::HolderReplaced { .. }) {
        anyhow!(
            "{error}. To take the member back, {}. Or use another --state-file.",
            ipc_command::take_back_words(None, state_file)
        )
    } else {
        error.into()
    }
}

/// [`state_file_of`] before the setup. A `create` with no named file has none: its mesh is new, so no file is
/// at its default path.
fn state_file_before_setup(
    named: Option<&Path>,
    kind: &SetupKind,
    author: &Nickname,
) -> Option<PathBuf> {
    if let Some(named) = named {
        return Some(named.to_path_buf());
    }
    let (SetupKind::Join { mesh, .. } | SetupKind::Topic { mesh, .. }) = kind else {
        return None;
    };
    let mesh_dir = mesh_runtime_dir(&crate::runtime_base(), &mesh.to_string());
    Some(owned_daemon::default_state_file(&mesh_dir, author.as_str()))
}

/// The state file the engine writes for this daemon: the one named by `--state-file`, else the
/// default `<mesh folder>/<nickname>.state.json`. `None` when the mesh folder cannot be made, and
/// then the daemon keeps no task list either.
fn state_file_of(named: Option<&Path>, config: &EventLoopConfig) -> Option<PathBuf> {
    if let Some(named) = named {
        return Some(named.to_path_buf());
    }
    let mesh_dir = crate::ensure_mesh_runtime_dir(config.mesh_id().as_str()).ok()?;
    Some(owned_daemon::default_state_file(
        &mesh_dir,
        config.author().as_str(),
    ))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn missing_state_file_parent_directory_names_the_folder() {
        let missing = Path::new("/tmp/agent-gossip-no-such-parent-dir-99999/session.json");
        let error = super::validate_state_file(missing)
            .expect_err("a daemon cannot write a state file into a nonexistent folder");
        let text = format!("{error:#}");
        assert!(
            text.contains("/tmp/agent-gossip-no-such-parent-dir-99999"),
            "operator needs the missing folder path to fix the flag: {text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_state_file_is_rejected_at_start() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let raw = OsStr::from_bytes(b"/tmp/agent-gossip-bad-\xff.json");
        let error = super::validate_state_file(Path::new(raw))
            .expect_err("daemon record JSON requires UTF-8 paths");
        let text = format!("{error:#}");
        assert!(
            text.contains("UTF-8"),
            "operator needs to know why the path was refused: {text}"
        );
    }

    #[test]
    fn valid_state_file_and_relative_filename_are_accepted() {
        assert!(
            super::validate_state_file(Path::new("daemon.json")).is_ok(),
            "a bare filename lives in the current working directory"
        );
        let in_tmp = std::env::temp_dir().join("agent-gossip-valid-state.json");
        assert!(
            super::validate_state_file(&in_tmp).is_ok(),
            "an existing temp folder lets the daemon create its state file"
        );
    }
}
