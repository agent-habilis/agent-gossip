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
        // One broken config must not stop the others; the roster reports it,
        // and a conflict too.
        if let Install::Failed(error) = install(agent, &home, &bin) {
            warn(&format!("{}: {error:#}", agent.label()));
        }
    }
    // An agent's retired skills go only once its plugin is in, so none is left with neither.
    let current = retired_skills::agents(&home).into_iter().filter(|agent| {
        matches!(
            agent.integration(&home).presence(&bin),
            Ok(Presence::Matches)
        )
    });
    report_retired(&remove_retired(&home, current));
    print_roster(&home, &bin);
    Ok(())
}

/// Refresh the installed integrations that differ from this binary's, and
/// print the agents refreshed as one JSON line. The plugins call it at
/// session start. An agent with nothing installed is touched only when it
/// holds retired skills of ours, which move to its integration as on any
/// other command.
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
    // An upgrade reaches this before any manual `plug`, so the retired skills move here too.
    migrate_in(&home, &bin);
    println!("{}", serde_json::json!({ "changed": changed }));
    Ok(())
}

/// Move an install of the retired skills to the plugins and MCP entries, for
/// the first command an upgraded binary runs: Homebrew keeps `brew upgrade`
/// out of `$HOME`, so nothing else can, and the old skills call the binary.
/// It prints nothing, since the command it runs before owns stdout and stderr.
///
/// It acts only on the agents whose skill root holds a retired skill of ours,
/// so it never writes a config that an older `plug` did not touch. Each agent
/// is installed first and loses its retired skills only once that succeeded.
/// No `$HOME`, another `plug` holding the lock or a failed install leaves the
/// skills in place, and the next command tries again. Once the skills are gone
/// the check is a `stat` per retired path.
///
/// Two cases keep a retired skill for good, and every command checks it again:
/// a folder that cannot be deleted, where the agent's install is already up
/// to date and is not written again, and another plugin's folder in the place
/// of ours, which `plug` reports as a conflict for the user to settle.
pub(crate) fn migrate_skills() {
    let Ok(home) = home_dir() else {
        return;
    };
    if retired_skills::agents(&home).is_empty() {
        return;
    }
    // The lock's holder is a `plug` or a migration, which removes the skills itself.
    let Ok(Some(_lock)) = plug_lock::try_hold() else {
        return;
    };
    let Ok(bin) = PlugBin::resolve() else {
        return;
    };
    migrate_in(&home, &bin);
}

fn migrate_in(home: &Path, bin: &PlugBin) {
    for agent in retired_skills::agents(home) {
        // Commands run every few seconds while a session is open, and an install
        // swaps the plugin folder under the harness: an agent already up to date
        // is not written again, so a skill that cannot be deleted costs a check.
        let up_to_date = matches!(agent.integration(home).presence(bin), Ok(Presence::Matches));
        if up_to_date || matches!(install(agent, home, bin), Install::Done) {
            retired_skills::remove_of(home, agent);
        }
    }
}

/// What installing one agent's integration came to.
enum Install {
    Done,
    /// Another plugin's folder holds the place of ours, so it stays.
    Conflict,
    Failed(anyhow::Error),
}

fn install(agent: Agent, home: &Path, bin: &PlugBin) -> Install {
    let integration = agent.integration(home);
    if integration.conflict().is_some() {
        return Install::Conflict;
    }
    match integration.install(bin) {
        Ok(()) => Install::Done,
        Err(error) => Install::Failed(error),
    }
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
    let retired = remove_retired(&home, targets(agents));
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

/// Returns the folders of `agents` deleted; one that cannot be is reported on stderr.
fn remove_retired(home: &Path, agents: impl IntoIterator<Item = Agent>) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for outcome in agents
        .into_iter()
        .flat_map(|agent| retired_skills::remove_of(home, agent))
    {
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use crate::cli::plug_bin::PlugBin;

    fn bin() -> PlugBin {
        PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip")).expect("the path is absolute")
    }

    /// A home with Claude Code, Codex and Cursor, and the retired skills under
    /// Claude Code's root only.
    fn planted_home(tag: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("agent-gossip-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for agent in [".codex", ".cursor"] {
            std::fs::create_dir_all(home.join(agent)).expect("the test temp directory is writable");
        }
        for name in ["gossip-join", "gossip-msg"] {
            let dir = home.join(".claude/skills").join(name);
            std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
            let skill = format!(
                "---\nname: {name}\nwhen_to_use: The user invokes the {name} command.\n---\n\n```bash\nagent-gossip peers\n```\n"
            );
            std::fs::write(dir.join("SKILL.md"), skill)
                .expect("the test temp directory is writable");
        }
        home
    }

    #[test]
    fn a_migration_installs_only_the_agents_that_held_retired_skills() {
        let home = planted_home("migrate-scope");
        super::migrate_in(&home, &bin());
        let plugin = home
            .join(".claude/skills/gossip/.claude-plugin/plugin.json")
            .is_file();
        let companion = home.join(".claude/skills/gossip-ui").is_dir();
        let skills_left = home.join(".claude/skills/gossip-join").exists();
        let codex = home.join(".codex/config.toml").exists();
        let cursor = home.join(".cursor/mcp.json").exists();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            plugin && companion,
            "Claude Code gets its plugin and companion"
        );
        assert!(!skills_left, "the retired skills go once the plugin is in");
        assert!(
            !codex && !cursor,
            "an agent with no retired skill gets no config"
        );
    }

    #[test]
    fn a_failed_install_keeps_the_retired_skills_for_the_next_run() {
        let home = planted_home("migrate-retry");
        // The plugin is staged here before it is renamed into place; a read-only
        // folder in the way, with a file in it, fails the install.
        let staging = home.join(".claude/skills/.gossip.agent-gossip.new");
        std::fs::create_dir_all(&staging).expect("the test temp directory is writable");
        std::fs::write(staging.join("stuck"), "").expect("the test temp directory is writable");
        let read_only = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(&staging, read_only).expect("the test owns the folder");

        super::migrate_in(&home, &bin());
        let kept = home.join(".claude/skills/gossip-join").is_dir();
        let writable = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&staging, writable).expect("the test owns the folder");
        super::migrate_in(&home, &bin());
        let gone = !home.join(".claude/skills/gossip-join").exists();
        let _ = std::fs::remove_dir_all(&home);
        assert!(kept, "the skills stay until the plugin replaces them");
        assert!(gone, "the next run completes the move");
    }
}
