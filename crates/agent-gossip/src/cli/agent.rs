use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use include_dir::{Dir, include_dir};

use super::agy_grants::AgyGrants;
use super::harness_plugin::HarnessPlugin;
use super::mcp_entry::McpEntry;
use super::plug_bin::PlugBin;
use super::presence::Presence;

/// The Claude Code plugin: the mod (room header, task list, message push) and
/// its `.mcp.json`, from `plugins/claude-code/`.
pub(crate) static CLAUDE_CODE_PLUGIN: Dir<'_> = include_dir!("$OUT_DIR/claude-code-plugin");

/// The companion of the Claude Code plugin, from `plugins/claude-code-ui/`: it
/// draws the rows the `gossip` plugin adds from its watchers. The engine skips
/// every hook of a plugin on what that plugin's timer raised, so the `gossip`
/// plugin cannot draw them itself.
pub(crate) static CLAUDE_CODE_UI_PLUGIN: Dir<'_> = include_dir!("$OUT_DIR/claude-code-ui-plugin");

/// The agy plugin: its MCP config, the hook and the pusher, from `plugins/agy/`.
pub(crate) static AGY_PLUGIN: Dir<'_> = include_dir!("$OUT_DIR/agy-plugin");

/// The pi extension, from `plugins/pi/agent-gossip/`. It registers the MCP
/// server itself, since pi reads no MCP config file of ours.
pub(crate) static PI_EXTENSION: Dir<'_> = include_dir!("$OUT_DIR/pi-extension");

/// Ties this module's compilation to the staged plugins (fingerprint emitted
/// by `build.rs`), so editing a plugin re-expands the `include_dir!` embeds
/// above: `include_dir!` is otherwise untracked on stable.
const _: &str = env!("AGENT_GOSSIP_EMBED_FINGERPRINT");

/// A harness the gossip integration can be installed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Agent {
    /// Claude Code — the `gossip` plugin under `~/.claude/skills/gossip`.
    #[value(name = "claude-code")]
    ClaudeCode,
    /// agy (Antigravity CLI) — a plugin under `~/.gemini/config/plugins`.
    Agy,
    /// pi — an extension under `~/.pi/agent/extensions`.
    Pi,
    /// Codex — the MCP entry in `~/.codex/config.toml`.
    Codex,
    /// Cursor — the MCP entry in `~/.cursor/mcp.json`.
    Cursor,
    /// opencode — the MCP entry in `~/.config/opencode/opencode.json`.
    #[value(name = "opencode")]
    OpenCode,
    /// Claude Desktop — the MCP entry in `claude_desktop_config.json`.
    #[value(name = "claude-desktop")]
    ClaudeDesktop,
}

/// Whether the mesh integration is set up for an agent, as `doctor` reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentState {
    /// Set up, and the installed copy matches the one in this binary.
    UpToDate,
    /// Set up, but the installed copy differs: the binary moved or was
    /// upgraded past the install. `plug` refreshes it.
    OutOfDate,
    /// The agent's config at this path cannot be read or parsed, so `plug`
    /// leaves it alone.
    Unreadable(PathBuf),
    /// The agent is present on this machine, but the integration isn't set up.
    NotSetUp,
    /// The agent isn't present on this machine.
    Absent,
    /// A directory that `plug` did not install is in the place of the
    /// integration, so `plug` leaves it and installs nothing.
    Conflict(PathBuf),
}

/// What `plug` installs into one agent.
pub(crate) enum Integration {
    Plugin(HarnessPlugin),
    /// agy's plugin, plus the grants that stop agy asking before each of its
    /// MCP tools: a plugin cannot grant them itself.
    PluginWithGrants(HarnessPlugin, AgyGrants),
    /// Claude Code's plugin, plus its companion that draws the plugin's rows.
    PluginWithCompanion(HarnessPlugin, HarnessPlugin),
    Mcp(McpEntry),
}

impl AgentState {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            AgentState::UpToDate => "up to date",
            AgentState::OutOfDate => "out of date",
            AgentState::Unreadable(_) => "unreadable config",
            AgentState::NotSetUp => "not set up",
            AgentState::Absent => "absent",
            AgentState::Conflict(_) => "conflict",
        }
    }
}

impl Agent {
    /// Every agent, in display order.
    pub(crate) const ALL: [Agent; 7] = [
        Agent::ClaudeCode,
        Agent::Agy,
        Agent::Pi,
        Agent::Codex,
        Agent::Cursor,
        Agent::OpenCode,
        Agent::ClaudeDesktop,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude-code",
            Agent::Agy => "agy",
            Agent::Pi => "pi",
            Agent::Codex => "codex",
            Agent::Cursor => "cursor",
            Agent::OpenCode => "opencode",
            Agent::ClaudeDesktop => "claude-desktop",
        }
    }

    /// The agent's own folder. Its presence is the detection signal that
    /// gates `plug`: no install into an absent agent.
    fn agent_dir(self, home: &Path) -> PathBuf {
        let relative = match self {
            Agent::ClaudeCode => ".claude",
            Agent::Agy => ".gemini/antigravity-cli",
            Agent::Pi => ".pi",
            Agent::Codex => ".codex",
            Agent::Cursor => ".cursor",
            Agent::OpenCode => ".config/opencode",
            Agent::ClaudeDesktop => CLAUDE_DESKTOP_DIR,
        };
        home.join(relative)
    }

    pub(crate) fn detected(self, home: &Path) -> bool {
        self.agent_dir(home).exists()
    }

    pub(crate) fn integration(self, home: &Path) -> Integration {
        let under = |relative: &str| home.join(relative);
        match self {
            Agent::ClaudeCode => Integration::PluginWithCompanion(
                HarnessPlugin::new(&CLAUDE_CODE_PLUGIN, under(".claude/skills/gossip")),
                HarnessPlugin::new(&CLAUDE_CODE_UI_PLUGIN, under(".claude/skills/gossip-ui")),
            ),
            Agent::Agy => Integration::PluginWithGrants(
                HarnessPlugin::new(&AGY_PLUGIN, under(AGY_PLUGIN_DIR)),
                AgyGrants::new(
                    under(".gemini/antigravity-cli/settings.json"),
                    AGY_SERVER_NAME,
                    &crate::mcp::tool_names(),
                ),
            ),
            Agent::Pi => Integration::Plugin(HarnessPlugin::new(
                &PI_EXTENSION,
                under(".pi/agent/extensions/agent-gossip"),
            )),
            Agent::Codex => Integration::Mcp(McpEntry::codex(under(".codex/config.toml"))),
            Agent::Cursor => Integration::Mcp(McpEntry::mcp_servers(under(".cursor/mcp.json"))),
            Agent::OpenCode => Integration::Mcp(McpEntry::open_code(open_code_config(&under(
                ".config/opencode",
            )))),
            Agent::ClaudeDesktop => Integration::Mcp(McpEntry::mcp_servers(under(&format!(
                "{CLAUDE_DESKTOP_DIR}/claude_desktop_config.json"
            )))),
        }
    }

    pub(crate) fn state(self, home: &Path, bin: &PlugBin) -> AgentState {
        let integration = self.integration(home);
        if let Some(dest) = integration.conflict() {
            return AgentState::Conflict(dest.to_path_buf());
        }
        match integration.presence(bin) {
            Ok(Presence::Matches) => AgentState::UpToDate,
            Ok(Presence::Differs) => AgentState::OutOfDate,
            Err(config) => AgentState::Unreadable(config),
            Ok(Presence::Absent) if self.detected(home) => AgentState::NotSetUp,
            Ok(Presence::Absent) => AgentState::Absent,
        }
    }
}

impl Integration {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Integration::Plugin(plugin)
            | Integration::PluginWithGrants(plugin, _)
            | Integration::PluginWithCompanion(plugin, _) => plugin.dest(),
            Integration::Mcp(entry) => entry.path(),
        }
    }

    /// The folder of another plugin in the place of ours, which `plug`
    /// leaves alone and reports.
    pub(crate) fn conflict(&self) -> Option<&Path> {
        match self {
            Integration::Plugin(plugin) | Integration::PluginWithGrants(plugin, _) => {
                plugin.foreign().then(|| plugin.dest())
            }
            Integration::PluginWithCompanion(plugin, companion) => [plugin, companion]
                .into_iter()
                .find(|each| each.foreign())
                .map(HarnessPlugin::dest),
            Integration::Mcp(_) => None,
        }
    }

    /// # Errors
    /// The path of the agent's config, which cannot be read or parsed: a
    /// plugin's own folder is never the one.
    pub(crate) fn presence(&self, bin: &PlugBin) -> Result<Presence, PathBuf> {
        match self {
            Integration::Plugin(plugin) => Ok(plugin.presence(bin)),
            Integration::PluginWithGrants(plugin, grants) => {
                let granted = grants.presence().map_err(|_| grants.path().to_path_buf())?;
                Ok(both(plugin.presence(bin), granted))
            }
            Integration::PluginWithCompanion(plugin, companion) => {
                Ok(both(plugin.presence(bin), companion.presence(bin)))
            }
            Integration::Mcp(entry) => entry.presence(bin).map_err(|_| entry.path().to_path_buf()),
        }
    }

    /// Rewrite an install that differs from this binary's, and return whether
    /// one did. A refresh runs with nobody asking for it, so it brings back
    /// nothing the person took away: neither a grant of agy's nor a companion.
    /// Only a `plug` they run does.
    ///
    /// # Errors
    /// As [`Self::install`].
    pub(crate) fn refresh(&self, bin: &PlugBin) -> Result<bool> {
        match self {
            Integration::Plugin(plugin) | Integration::PluginWithGrants(plugin, _) => {
                refresh_plugin(plugin, bin)
            }
            Integration::PluginWithCompanion(plugin, companion) => {
                if plugin.presence(bin) == Presence::Absent {
                    return Ok(false);
                }
                let plugin_differed = refresh_plugin(plugin, bin)?;
                let companion_differed = refresh_plugin(companion, bin)?;
                Ok(plugin_differed || companion_differed)
            }
            Integration::Mcp(entry) => {
                let differs = matches!(entry.presence(bin), Ok(Presence::Differs));
                if differs {
                    entry.install(bin)?;
                }
                Ok(differs)
            }
        }
    }

    /// # Errors
    /// The plugin folder or the config cannot be written, or the config does
    /// not parse.
    pub(crate) fn install(&self, bin: &PlugBin) -> Result<()> {
        match self {
            Integration::Plugin(plugin) => plugin.install(bin),
            // The grants first: they parse the person's settings, and a plugin installed
            // before a parse failure would ask before every tool call.
            Integration::PluginWithGrants(plugin, grants) => {
                grants.install()?;
                plugin.install(bin)
            }
            Integration::PluginWithCompanion(plugin, companion) => {
                plugin.install(bin)?;
                companion.install(bin)
            }
            Integration::Mcp(entry) => entry.install(bin),
        }
    }
}

fn refresh_plugin(plugin: &HarnessPlugin, bin: &PlugBin) -> Result<bool> {
    let differs = plugin.presence(bin) == Presence::Differs;
    if differs {
        plugin.install(bin)?;
    }
    Ok(differs)
}

/// The folder of agy's plugin, which names its MCP server ([`AGY_SERVER_NAME`]).
const AGY_PLUGIN_DIR: &str = ".gemini/config/plugins/gossip";

/// agy names a plugin's MCP server `<plugin folder>_<server>`: the folder of
/// [`AGY_PLUGIN_DIR`] and the server of the plugin's `mcp_config.json`.
const AGY_SERVER_NAME: &str = "gossip_agent-gossip";

/// One state for a plugin and the piece beside it (its grants or its companion).
/// The plugin is the integration: without it, what is left is no install.
fn both(plugin: Presence, beside: Presence) -> Presence {
    match (plugin, beside) {
        (Presence::Absent, _) => Presence::Absent,
        (Presence::Matches, Presence::Matches) => Presence::Matches,
        (Presence::Matches | Presence::Differs, _) => Presence::Differs,
    }
}

/// Claude Desktop keeps its config in the app-support folder of the OS.
#[cfg(target_os = "macos")]
const CLAUDE_DESKTOP_DIR: &str = "Library/Application Support/Claude";
#[cfg(not(target_os = "macos"))]
const CLAUDE_DESKTOP_DIR: &str = ".config/Claude";

/// opencode reads `opencode.json`, or `opencode.jsonc` when that is the file
/// the user keeps; a new install writes `opencode.json`.
fn open_code_config(dir: &Path) -> PathBuf {
    let jsonc = dir.join("opencode.jsonc");
    let json = dir.join("opencode.json");
    if jsonc.exists() && !json.exists() {
        jsonc
    } else {
        json
    }
}

pub(crate) fn home_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("`$HOME` is not set")?;
    Ok(PathBuf::from(home))
}

/// Each agent, where its integration lives, and its state, in display order.
/// Drives the `plug` roster and `doctor`'s Integrations section.
pub(crate) fn states(home: &Path, bin: &PlugBin) -> Vec<(Agent, PathBuf, AgentState)> {
    Agent::ALL
        .into_iter()
        .map(|agent| {
            let path = agent.integration(home).path().to_path_buf();
            (agent, path, agent.state(home, bin))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Agent, AgentState, states};
    use crate::cli::plug_bin::PlugBin;

    #[test]
    fn every_integration_lives_under_home_and_is_absent_on_a_bare_machine() {
        let home = std::env::temp_dir().join(format!("agent-gossip-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("the test temp directory is writable");
        let bin = PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip"))
            .expect("the test path is plain and absolute");
        let rows = states(&home, &bin);
        assert_eq!(rows.len(), Agent::ALL.len(), "one row per agent");
        for (agent, path, state) in rows {
            assert!(
                path.starts_with(&home),
                "{}: {} is outside home",
                agent.label(),
                path.display()
            );
            assert_eq!(
                state,
                AgentState::Absent,
                "{}: nothing is on a bare machine",
                agent.label()
            );
        }
        std::fs::create_dir_all(home.join(".codex")).expect("the test temp directory is writable");
        assert_eq!(
            Agent::Codex.state(&home, &bin),
            AgentState::NotSetUp,
            "a present agent with no entry is not set up"
        );
        std::fs::write(home.join(".codex/config.toml"), "not = [toml")
            .expect("the test temp directory is writable");
        assert_eq!(
            Agent::Codex.state(&home, &bin),
            AgentState::Unreadable(home.join(".codex/config.toml")),
            "a broken config is reported, never rewritten"
        );
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// A plugin with no grants would make agy ask before every tool call, so
    /// broken settings stop the install before the plugin lands, and the
    /// report names the settings, not the plugin folder.
    #[test]
    fn broken_agy_settings_install_no_plugin_and_are_named() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agent-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let settings = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(settings.parent().expect("the test path has a parent"))
            .expect("the test temp directory is writable");
        std::fs::write(&settings, "not json").expect("the test temp directory is writable");
        let bin = PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip"))
            .expect("the test path is plain and absolute");

        let installed = Agent::Agy.integration(&home).install(&bin);
        let plugin_landed = home.join(".gemini/config/plugins/gossip").exists();
        let state = Agent::Agy.state(&home, &bin);
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            installed.is_err(),
            "settings that do not parse fail the install"
        );
        assert!(!plugin_landed, "no plugin without its grants");
        assert_eq!(
            state,
            AgentState::Unreadable(settings),
            "the settings are what cannot be read"
        );
    }
}
