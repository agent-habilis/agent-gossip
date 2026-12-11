use std::path::{Path, PathBuf};

use anyhow::Result;

use super::agent::{self, Agent, AgentState, home_dir};
use super::plug_bin::PlugBin;
use super::presence::Presence;
use super::{plug_lock, retired_skills};
use crate::status::{home_path, status, status_warn, warn};

/// Install the embedded integrations into the selected agents, or the
/// detected ones, then print the roster.
///
/// # Errors
/// `$HOME` unset, the running binary has no usable path, or the plug lock
/// cannot be taken.
pub(crate) fn plug(agents: &[Agent]) -> Result<()> {
    let home = home_dir()?;
    let _lock = plug_lock::hold()?;
    let bin = PlugBin::resolve()?;
    for agent in targets(agents)
        .into_iter()
        .filter(|agent| agent.detected(&home))
    {
        let integration = agent.integration(&home);
        // Another plugin's folder stays; the roster reports the conflict.
        if integration.conflict().is_some() {
            continue;
        }
        // One broken config must not stop the others; the roster reports it.
        if let Err(error) = integration.install(&bin) {
            warn(&format!("{}: {error:#}", agent.label()));
        }
    }
    report_retired(&remove_retired(&home));
    print_roster(&home, &bin);
    Ok(())
}

/// Refresh the installed integrations that differ from this binary's, and
/// print the agents refreshed as one JSON line. The plugins call it at
/// session start; an agent with nothing installed is never touched.
///
/// # Errors
/// `$HOME` unset, the running binary has no usable path, or the plug lock
/// cannot be taken.
pub(crate) fn sync(agents: &[Agent]) -> Result<()> {
    let home = home_dir()?;
    let _lock = plug_lock::hold()?;
    let bin = PlugBin::resolve()?;
    let mut changed: Vec<&str> = Vec::new();
    for agent in targets(agents) {
        let integration = agent.integration(&home);
        if integration.conflict().is_some()
            || !matches!(integration.presence(&bin), Ok(Presence::Differs))
        {
            continue;
        }
        match integration.install(&bin) {
            Ok(()) => changed.push(agent.label()),
            Err(error) => warn(&format!("{}: {error:#}", agent.label())),
        }
    }
    // An upgrade reaches this before any manual `plug`, so the retired skills go here too.
    remove_retired(&home);
    println!("{}", serde_json::json!({ "changed": changed }));
    Ok(())
}

/// Remove the integrations from the selected agents, or every agent that has
/// one: the exact reverse of [`plug`].
///
/// # Errors
/// `$HOME` unset, or the plug lock cannot be taken.
pub(crate) fn unplug(agents: &[Agent]) -> Result<()> {
    let home = home_dir()?;
    let _lock = plug_lock::hold()?;
    let mut acted = 0;
    for agent in targets(agents) {
        let integration = agent.integration(&home);
        let path = home_path(integration.path());
        match integration.remove() {
            Ok(true) => {
                status("Unplugging", &format!("{} ({path})", agent.label()));
                acted += 1;
            }
            Ok(false) if !agents.is_empty() => {
                status_warn(
                    "Skipping",
                    &format!("{} (not present at {path})", agent.label()),
                );
            }
            Ok(false) => {}
            Err(error) => warn(&format!("{}: {error:#}", agent.label())),
        }
    }
    let retired = remove_retired(&home);
    report_retired(&retired);
    if !retired.is_empty() {
        acted += 1;
    }
    if acted == 0 {
        warn("nothing to unplug");
    } else {
        let noun = if acted == 1 { "agent" } else { "agents" };
        status("Finished", &format!("unplugging gossip · {acted} {noun}"));
    }
    Ok(())
}

/// Returns the folders deleted; one that cannot be is reported on stderr.
fn remove_retired(home: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for outcome in retired_skills::remove(home) {
        match outcome {
            Ok(dir) => removed.push(dir),
            Err(error) => warn(&format!("{error:#}")),
        }
    }
    removed
}

fn report_retired(removed: &[PathBuf]) {
    for dir in removed {
        status("Removed", &format!("retired skill {}", home_path(dir)));
    }
}

/// The agents named, each once, or every agent when none is.
fn targets(agents: &[Agent]) -> Vec<Agent> {
    if agents.is_empty() {
        return Agent::ALL.to_vec();
    }
    let mut out: Vec<Agent> = Vec::new();
    for agent in agents {
        if !out.contains(agent) {
            out.push(*agent);
        }
    }
    out
}

/// Every supported agent and its state after the install: the same state
/// `doctor` shows.
fn print_roster(home: &Path, bin: &PlugBin) {
    for (agent, path, state) in agent::states(home, bin) {
        let label = agent.label();
        let path = home_path(&path);
        match state {
            AgentState::UpToDate => status("Installed", &format!("{label} ({path})")),
            AgentState::OutOfDate => status_warn("Out of date", &format!("{label} ({path})")),
            AgentState::Unreadable(config) => {
                status_warn(
                    "Skipped",
                    &format!("{label} (cannot parse {})", home_path(&config)),
                );
            }
            AgentState::NotSetUp => {
                status_warn("Skipped", &format!("{label} (present, not installed)"));
            }
            AgentState::Absent => status_warn("Skipped", &format!("{label} (not detected)")),
            AgentState::Conflict(dest) => status_warn(
                "Skipped",
                &format!("{label} (conflict at {})", home_path(&dest)),
            ),
        }
    }
}
