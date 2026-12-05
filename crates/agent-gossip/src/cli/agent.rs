//! The agent/integration model shared by `plug`, `unplug`, and `doctor`:
//! the embedded skill tree, which agents exist, where each one's integration
//! lives, and whether it's set up / up to date.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use include_dir::{Dir, include_dir};

/// The portable Agent Skills payload installed into each supported harness:
/// the tree `build.rs` renders from the multi-file `skills/` sources into
/// `$OUT_DIR/skills`: a `SKILL.md` per skill, and its `references/` files.
pub(crate) static SKILLS: Dir<'_> = include_dir!("$OUT_DIR/skills");

/// The Claude Code Plugin (Mod + MCP 2.0 `.mcp.json`) embedded at compile time
/// from `plugins/claude-code/` and installed into `~/.claude/skills/gossip/`.
pub(crate) static CLAUDE_CODE_PLUGIN: Dir<'_> = include_dir!("$OUT_DIR/claude-code-plugin");

/// The Antigravity CLI Plugin (MCP 2.0 `mcp_config.json` + Stop bell hook +
/// rules + thin MCP skills) embedded at compile time from `plugins/antigravity/`
/// and installed into `~/.gemini/config/plugins/agent-gossip/`.
pub(crate) static ANTIGRAVITY_PLUGIN: Dir<'_> = include_dir!("$OUT_DIR/antigravity-plugin");

pub(crate) const CLAUDE_CODE_PLUGIN_DIR_NAME: &str = "gossip";
const LEGACY_CLAUDE_CODE_PLUGIN_DIR_NAME: &str = "agent-gossip";

const ANTIGRAVITY_PLUGIN_FILE_PATHS: &[&str] = &[
    "plugin.json",
    "hooks.json",
    "mcp_config.json",
    "rules/gossip.md",
    "assets/logo.svg",
];

const ANTIGRAVITY_OWNED_SKILL_DIRS: &[&str] = &[
    "broadcast",
    "create",
    "discover",
    "doctor",
    "join",
    "leave",
    "meta",
    "msg",
    "orchestrate",
    "ping",
    "reattach",
    "review",
    "state",
    "status",
    "task",
    "topic",
    "topology",
];

const OWNED_SKILL_DIRS: &[&str] = &[
    "gossip-broadcast",
    "gossip-create",
    "gossip-discover",
    "gossip-doctor",
    "gossip-join",
    "gossip-leave",
    "gossip-meta",
    "gossip-msg",
    "gossip-orchestrate",
    "gossip-ping",
    "gossip-reattach",
    "gossip-review",
    "gossip-state",
    "gossip-status",
    "gossip-task",
    "gossip-topic",
    "gossip-topology",
];

/// Ties this module's compilation to the embedded artifacts' content
/// (fingerprint emitted by `build.rs`), so editing a skill file forces a
/// rebuild that re-expands the `include_dir!` embed above — `include_dir!` is
/// otherwise untracked on stable. Anonymous
/// `const _` so it's evaluated (the `env!` is the load-bearing part) but never
/// flagged as unused.
const _: &str = env!("AGENT_GOSSIP_EMBED_FINGERPRINT");

/// Directory/file names never materialized — build cruft and local deps.
/// The exact same fragment `build.rs` uses to filter staging + the fingerprint,
/// so the embedded set, the written-out set, and the in-sync check can never
/// disagree.
const SKIP: &[&str] = include!("embed_skip.rs");

fn antigravity_embedded_file(path: &str) -> &'static [u8] {
    ANTIGRAVITY_PLUGIN
        .get_file(path)
        .unwrap_or_else(|| panic!("embedded antigravity plugin is missing {path}"))
        .contents()
}

pub(crate) fn antigravity_skills_dir() -> &'static Dir<'static> {
    ANTIGRAVITY_PLUGIN
        .get_dir("skills")
        .expect("embedded antigravity plugin has a skills directory")
}

/// Whether `on_disk` is a plugin file that `plug` wrote, in this or an older
/// version. Ownership goes by marker, not by exact bytes: a user who has an
/// older copy must get the new one, or each change to the hook or manifest text
/// would strand them. Any user-edited file fails the check so `plug` and
/// `unplug` leave it untouched.
fn is_plugin_file_of_ours(name: &str, on_disk: &[u8]) -> bool {
    if name == "rules/gossip.md" {
        return std::str::from_utf8(on_disk)
            .is_ok_and(|text| text.contains("# agent-gossip (Antigravity)"));
    }
    if name == "assets/logo.svg" {
        return on_disk == antigravity_embedded_file("assets/logo.svg");
    }
    let Ok(serde_json::Value::Object(top_level)) = serde_json::from_slice(on_disk) else {
        return false;
    };
    match name {
        "hooks.json" => is_bell_hook_file(&top_level),
        "plugin.json" => {
            let named = top_level.get("name").and_then(serde_json::Value::as_str);
            let allowed_key = |key: &String| {
                matches!(
                    key.as_str(),
                    "name"
                        | "version"
                        | "description"
                        | "logo"
                        | "author"
                        | "homepage"
                        | "repository"
                )
            };
            named == Some("agent-gossip") && top_level.keys().all(allowed_key)
        }
        "mcp_config.json" => is_mcp_config_file(&top_level),
        _ => false,
    }
}

fn is_mcp_config_file(top_level: &serde_json::Map<String, serde_json::Value>) -> bool {
    let only_entry = top_level.len() == 1;
    let Some(serde_json::Value::Object(servers)) = top_level.get("mcpServers") else {
        return false;
    };
    let Some(serde_json::Value::Object(server)) = servers.get("agent-gossip") else {
        return false;
    };
    let command = server.get("command").and_then(serde_json::Value::as_str);
    only_entry && servers.len() == 1 && command == Some("agent-gossip")
}

pub(crate) fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())
}

/// Whether anything is at `path`, a broken symlink included: `Path::exists`
/// follows the link and says no for one whose target is gone.
pub(crate) fn is_present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_bell_hook_file(top_level: &serde_json::Map<String, serde_json::Value>) -> bool {
    let only_entry = top_level.len() == 1;
    let Some(serde_json::Value::Object(entry)) = top_level.get("agent-gossip") else {
        return false;
    };
    let Some(serde_json::Value::Array(handlers)) = entry.get("Stop") else {
        return false;
    };
    let [serde_json::Value::Object(handler)] = handlers.as_slice() else {
        return false;
    };
    let command = handler.get("command").and_then(serde_json::Value::as_str);
    only_entry
        && entry.len() == 1
        && command.is_some_and(|text| text.starts_with("agent-gossip bell-check"))
}

/// What the user must do about a plugin file in place that `plug` did not
/// write. The same words go to the `plug` warning and to `doctor`, so neither
/// tells the user to run `plug` again when that cannot change anything.
pub(crate) fn foreign_file_advice(name: &str) -> String {
    match name {
        "hooks.json" => format!(
            "the bell Stop hook is NOT installed, so agy will not refuse a turn that ends \
             with no bell armed. Merge this entry into your hooks.json, or move your file \
             away and run `agent-gossip plug` again: {}",
            stop_hook_entry()
        ),
        _ => format!(
            "the {name} stays yours, so agy loads the plugin under your manifest. Move your \
             file away and run `agent-gossip plug` again to use the one that plug writes"
        ),
    }
}

/// The `agent-gossip` entry of the bell hook, on one line, for a user to merge
/// into a `hooks.json` of their own.
fn stop_hook_entry() -> String {
    let parsed: serde_json::Value = serde_json::from_slice(antigravity_embedded_file("hooks.json"))
        .expect("the embedded bell hook text is valid JSON");
    parsed.to_string()
}

/// An agent the mesh integrations can be installed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Agent {
    /// Claude Code — skills under `~/.claude/skills`.
    #[value(name = "claude-code")]
    ClaudeCode,
    /// pi — skills under `~/.pi/agent/skills`.
    Pi,
    /// Codex — skills under `~/.codex/skills`.
    Codex,
    /// Cursor — skills under `~/.cursor/skills`.
    Cursor,
    /// opencode — skills under `~/.config/opencode/skills`.
    #[value(name = "opencode")]
    OpenCode,
    /// Antigravity CLI — skills in the `agent-gossip` plugin under
    /// `~/.gemini/config/plugins`.
    #[value(name = "antigravity", alias = "agy")]
    Antigravity,
}

/// Whether the mesh integration is set up for an agent, as `doctor` reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentState {
    /// Set up, and the installed copy matches the one embedded in this binary.
    UpToDate,
    /// Set up, but the installed copy differs from the embedded one — the
    /// binary was upgraded past the install. Re-run `plug` to refresh.
    OutOfDate,
    /// The agent is present on this machine, but the integration isn't set up.
    NotSetUp,
    /// The agent isn't present on this machine.
    Absent,
}

impl AgentState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            AgentState::UpToDate => "up to date",
            AgentState::OutOfDate => "out of date",
            AgentState::NotSetUp => "not set up",
            AgentState::Absent => "absent",
        }
    }
}

impl Agent {
    /// Every agent, in display order.
    pub(crate) const ALL: [Agent; 6] = [
        Agent::ClaudeCode,
        Agent::Pi,
        Agent::Codex,
        Agent::Cursor,
        Agent::OpenCode,
        Agent::Antigravity,
    ];

    /// The agent's CLI label, for display.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude-code",
            Agent::Pi => "pi",
            Agent::Codex => "codex",
            Agent::Cursor => "cursor",
            Agent::OpenCode => "opencode",
            Agent::Antigravity => "antigravity",
        }
    }

    /// The agent's home dir — its presence is the detection signal that gates
    /// `plug` (default selection AND explicit `--agent`: no install into an
    /// absent agent).
    pub(crate) fn agent_dir(self, home: &Path) -> PathBuf {
        let part = match self {
            Agent::ClaudeCode => ".claude",
            Agent::Pi => ".pi",
            Agent::Codex => ".codex",
            Agent::Cursor => ".cursor",
            Agent::OpenCode => ".config/opencode",
            Agent::Antigravity => ".gemini/antigravity-cli",
        };
        home.join(part)
    }

    pub(crate) fn detected(self, home: &Path) -> bool {
        self.agent_dir(home).exists()
    }

    /// The skill root this agent reads once installed.
    pub(crate) fn install_path(self, home: &Path) -> PathBuf {
        let relative = match self {
            Agent::ClaudeCode => ".claude/skills",
            Agent::Pi => ".pi/agent/skills",
            Agent::Codex => ".codex/skills",
            Agent::Cursor => ".cursor/skills",
            Agent::OpenCode => ".config/opencode/skills",
            Agent::Antigravity => ".gemini/config/plugins/agent-gossip/skills",
        };
        home.join(relative)
    }

    /// The folder an agent loads as one plugin. agy also loads bare skills from
    /// `~/.gemini/config/skills`, but the plugin keeps the skills and the Stop
    /// hook in one unit that installs and uninstalls together. The user can
    /// keep their own files in it, so `plug` and `unplug` touch only what
    /// `plug` wrote.
    pub(crate) fn plugin_root(self, home: &Path) -> Option<PathBuf> {
        match self {
            Agent::Antigravity => Some(home.join(".gemini/config/plugins/agent-gossip")),
            Agent::ClaudeCode | Agent::Pi | Agent::Codex | Agent::Cursor | Agent::OpenCode => None,
        }
    }

    /// The files `plug` writes beside the skills inside [`Self::plugin_root`].
    pub(crate) fn plugin_files(self) -> Vec<(&'static str, &'static [u8])> {
        match self {
            Agent::Antigravity => ANTIGRAVITY_PLUGIN_FILE_PATHS
                .iter()
                .map(|&name| (name, antigravity_embedded_file(name)))
                .collect(),
            Agent::ClaudeCode | Agent::Pi | Agent::Codex | Agent::Cursor | Agent::OpenCode => {
                Vec::new()
            }
        }
    }

    /// The plugin files on disk that `plug` wrote, in this or an older version.
    /// A file that fails [`is_plugin_file_of_ours`] is the user's, and `plug`
    /// and `unplug` leave it alone. So is a symlink, whatever its target holds:
    /// `plug` never writes through a link and `unplug` never deletes one.
    pub(crate) fn owned_plugin_files(self, home: &Path) -> Vec<PathBuf> {
        let Some(root) = self.plugin_root(home) else {
            return Vec::new();
        };
        let is_ours = |&(name, _): &(&str, &[u8])| {
            let path = root.join(name);
            !is_symlink(&path)
                && std::fs::read(&path).is_ok_and(|on_disk| is_plugin_file_of_ours(name, &on_disk))
        };
        let files = self.plugin_files();
        let ours = files.into_iter().filter(is_ours);
        ours.map(|(name, _)| root.join(name)).collect()
    }

    /// The plugin files in place that `plug` did not write and will not touch.
    pub(crate) fn foreign_plugin_files(self, home: &Path) -> Vec<&'static str> {
        let Some(root) = self.plugin_root(home) else {
            return Vec::new();
        };
        let owned = self.owned_plugin_files(home);
        let is_foreign = |&(name, _): &(&str, &[u8])| {
            let path = root.join(name);
            is_present(&path) && !owned.contains(&path)
        };
        let files = self.plugin_files();
        files
            .into_iter()
            .filter(is_foreign)
            .map(|(name, _)| name)
            .collect()
    }

    pub(crate) fn installed(self, home: &Path) -> bool {
        let dirs = self.owned_skill_dirs(home);
        let has_skills = dirs
            .into_iter()
            .any(|path| path.is_symlink() || path.exists());
        has_skills || !self.owned_plugin_files(home).is_empty()
    }

    /// Does the installed copy match the embedded one?
    fn in_sync(self, home: &Path) -> bool {
        match self {
            Agent::ClaudeCode => {
                let root = self.install_path(home);
                let plugin_ok =
                    dir_in_sync(&CLAUDE_CODE_PLUGIN, &root.join(CLAUDE_CODE_PLUGIN_DIR_NAME));
                let legacy_plugin = root.join(LEGACY_CLAUDE_CODE_PLUGIN_DIR_NAME);
                let legacy_skills = owned_skill_dirs_under(&root);
                let legacy_skill_present = legacy_skills
                    .into_iter()
                    .any(|path| path.is_symlink() || path.exists());
                let legacy_present =
                    legacy_plugin.is_symlink() || legacy_plugin.exists() || legacy_skill_present;
                plugin_ok && !legacy_present
            }
            Agent::Antigravity => {
                let skills_root = self.install_path(home);
                let legacy_dirs = owned_skill_dirs_under(&skills_root);
                let legacy_skill_present = legacy_dirs
                    .into_iter()
                    .any(|path| path.is_symlink() || path.exists());
                self.plugin_files_in_sync(home)
                    && dir_in_sync(antigravity_skills_dir(), &skills_root)
                    && !legacy_skill_present
            }
            Agent::Pi | Agent::Codex | Agent::Cursor | Agent::OpenCode => {
                dir_in_sync(&SKILLS, &self.install_path(home))
            }
        }
    }

    fn plugin_files_in_sync(self, home: &Path) -> bool {
        let Some(root) = self.plugin_root(home) else {
            return true;
        };
        let matches = |(name, contents): (&str, &[u8])| {
            std::fs::read(root.join(name)).is_ok_and(|on_disk| on_disk == contents)
        };
        self.plugin_files().into_iter().all(matches)
    }

    pub(crate) fn owned_skill_dirs(self, home: &Path) -> Vec<PathBuf> {
        let root = self.install_path(home);
        let mut dirs = owned_skill_dirs_under(&root);
        if matches!(self, Agent::ClaudeCode) {
            dirs.push(root.join(CLAUDE_CODE_PLUGIN_DIR_NAME));
            dirs.push(root.join(LEGACY_CLAUDE_CODE_PLUGIN_DIR_NAME));
        }
        if matches!(self, Agent::Antigravity) {
            dirs.extend(
                ANTIGRAVITY_OWNED_SKILL_DIRS
                    .iter()
                    .map(|name| root.join(name)),
            );
        }
        dirs
    }

    /// Up to date / out of date / not set up / absent for this agent.
    pub(crate) fn state(self, home: &Path) -> AgentState {
        if self.installed(home) {
            if self.in_sync(home) {
                AgentState::UpToDate
            } else {
                AgentState::OutOfDate
            }
        } else if self.detected(home) {
            AgentState::NotSetUp
        } else {
            AgentState::Absent
        }
    }
}

/// The `gossip-*` dirs `plug` writes under a skill root — the set an agent
/// install owns, and the set `plug --path` writes/removes under an explicit
/// directory. Only these are removed on `unplug`, so a custom `--path` folder
/// keeps anything else it holds.
pub(crate) fn owned_skill_dirs_under(root: &Path) -> Vec<PathBuf> {
    OWNED_SKILL_DIRS
        .iter()
        .map(|name| root.join(name))
        .collect()
}

/// Is this embedded path's final component in the skip list? Shared by the
/// `plug` writer and the `in_sync` comparison so both filter identically.
pub(crate) fn skipped(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| SKIP.contains(&name))
}

/// True iff every embedded file under `dir` (skipping [`SKIP`], recursing
/// subdirs) exists on disk at `dest` with identical bytes. Extra on-disk files
/// are ignored — only what `plug` would have written must match.
fn dir_in_sync(dir: &Dir<'_>, dest: &Path) -> bool {
    for file in dir.files() {
        if skipped(file.path()) {
            continue;
        }
        let target = dest.join(file.path().file_name().expect("embedded file has a name"));
        if std::fs::read(&target).is_ok_and(|on_disk| on_disk == file.contents()) {
            continue;
        }
        return false;
    }
    for sub in dir.dirs() {
        if skipped(sub.path()) {
            continue;
        }
        let name = sub.path().file_name().expect("embedded dir has a name");
        if !dir_in_sync(sub, &dest.join(name)) {
            return false;
        }
    }
    true
}

/// `$HOME` as a path.
///
/// # Errors
/// `$HOME` is unset.
pub(crate) fn home_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("`$HOME` is not set")?;
    Ok(PathBuf::from(home))
}

/// Each agent, its install path, and its state — in display order. Drives
/// `agent-gossip doctor`'s Integrations section.
pub(crate) fn states(home: &Path) -> Vec<(Agent, PathBuf, AgentState)> {
    let paths = Agent::ALL
        .into_iter()
        .map(|agent| (agent, agent.install_path(home)));
    paths
        .map(|(agent, path)| (agent, path, agent.state(home)))
        .collect()
}

/// The one canonical "skill out of date" nag, shared by the `ready`-event
/// drift warning (below) and the MCP `gossip_version` tool — one source of
/// truth so the two can't drift apart. `agent-gossip plug` refreshes every
/// installed integration, so the message names no specific one.
pub(crate) const SKILL_DRIFT_MSG: &str = "💬️ run `agent-gossip plug` to update skills";

/// A one-line drift warning if any installed integration has fallen behind the
/// binary (`OutOfDate`), else `None`. The daemon folds this into its `ready`
/// event so a stale skill nags the agent at mesh start; `agent-gossip doctor` is the
/// on-demand counterpart.
fn drift_warning(home: &Path) -> Option<String> {
    let any_stale = states(home)
        .into_iter()
        .any(|(_, _, state)| state == AgentState::OutOfDate);
    any_stale.then(|| SKILL_DRIFT_MSG.to_owned())
}

/// [`drift_warning`] for the home directory of this user. `None` when `$HOME` is not set: with no
/// home directory, no integration is installed.
pub(crate) fn home_drift_warning() -> Option<String> {
    home_dir().ok().and_then(|home| drift_warning(&home))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use include_dir::Dir;

    use super::{Agent, OWNED_SKILL_DIRS, SKILLS};

    /// The embedded tree is the *generated* one: a `SKILL.md` per skill dir and
    /// at most a `references/` folder of markdown files beside it. No `shared/`,
    /// no partials, and no leftover directives or runtime reads of the sources.
    #[test]
    fn embedded_skills_are_a_skill_file_plus_references() {
        for skill in OWNED_SKILL_DIRS {
            let dir = SKILLS
                .get_dir(skill)
                .unwrap_or_else(|| panic!("{skill} is embedded"));
            let files: Vec<_> = dir.files().collect();
            let file_paths: Vec<&Path> = files.iter().map(|file| file.path()).collect();
            assert_eq!(
                file_paths,
                [Path::new(&format!("{skill}/SKILL.md"))],
                "{skill}: the skill dir holds the SKILL.md and nothing else loose"
            );
            let subdirs: Vec<&Path> = dir.dirs().map(Dir::path).collect();
            assert!(
                subdirs.iter().all(|path| path.ends_with("references")),
                "{skill}: only a references folder may sit beside the SKILL.md: {subdirs:?}"
            );
            for file in skill_files(skill) {
                let body = file
                    .contents_utf8()
                    .unwrap_or_else(|| panic!("{:?} is embedded utf-8", file.path()));
                assert!(
                    !body.contains("Read `../shared/") && !body.contains("Read `workflow.md`"),
                    "{:?}: a generated file must not point at the sources",
                    file.path()
                );
                assert!(
                    !body.contains("<!-- include")
                        && !body.contains("<!-- slot")
                        && !body.contains("<!-- reference"),
                    "{:?}: a generated file carries an unrendered directive",
                    file.path()
                );
            }
            if let Some(references) = dir.get_dir(format!("{skill}/references")) {
                let no_subdirs = references.dirs().next().is_none();
                assert!(
                    no_subdirs && references.files().all(is_markdown),
                    "{skill}: references holds markdown files only"
                );
            }
        }
        assert!(
            SKILLS.get_dir("shared").is_none(),
            "the renderer must not emit a shared skill dir"
        );
        // The loop above only catches a name OWNED_SKILL_DIRS claims but the
        // renderer didn't emit. This catches the other direction — a build.rs
        // prefix filter wide enough to sweep in a dir nobody owns, which plug
        // would then install and never clean up.
        let dir_paths: Vec<&Path> = SKILLS.dirs().map(Dir::path).collect();
        assert_eq!(
            SKILLS.dirs().count(),
            OWNED_SKILL_DIRS.len(),
            "embedded skill tree and OWNED_SKILL_DIRS disagree: {dir_paths:?}"
        );
    }

    /// A reference no `SKILL.md` names is never read, and a name that no file
    /// answers sends the agent to a path that is not there.
    #[test]
    fn every_reference_is_named_by_its_skill_and_exists() {
        for skill in OWNED_SKILL_DIRS {
            let mentions = skill_body(skill).split("references/").skip(1);
            let candidates = mentions.filter_map(|rest| rest.split_once(".md"));
            let is_name = |name: &&str| name.chars().all(|ch| ch.is_ascii_lowercase() || ch == '-');
            let mentioned: Vec<&str> = candidates.map(|(name, _)| name).filter(is_name).collect();
            let files = skill_files(skill);
            let present: Vec<String> = files.iter().skip(1).map(|file| stem_of(file)).collect();
            for name in &mentioned {
                assert!(
                    present.iter().any(|have| have == name),
                    "{skill}: the SKILL.md names references/{name}.md, which is not rendered"
                );
            }
            for have in &present {
                assert!(
                    mentioned.iter().any(|name| name == have),
                    "{skill}: references/{have}.md is rendered but the SKILL.md never names it"
                );
            }
        }
    }

    /// The rules that moved out of a `SKILL.md` stay reachable only if the
    /// body says which file holds them and when to read it. A skill that sends
    /// or answers tasks, asks the user, or handles events needs those three.
    #[test]
    fn skills_name_the_references_that_hold_their_rules() {
        let standard = ["event-handling", "decisions", "reattach"];
        let starters = ["gossip-create", "gossip-join", "gossip-topic"];
        let pickers = ["gossip-task", "gossip-review", "gossip-orchestrate"];
        for skill in OWNED_SKILL_DIRS {
            let body = skill_body(skill);
            let wants_standard =
                !["gossip-discover", "gossip-doctor", "gossip-leave"].contains(skill);
            for name in standard {
                assert_eq!(
                    body.contains(&format!("references/{name}.md")),
                    wants_standard,
                    "{skill}: the SKILL.md must name references/{name}.md exactly when the skill handles events"
                );
            }
            let extras = [
                ("pi", starters.contains(skill)),
                ("meta", starters.contains(skill)),
                ("pick-peers", pickers.contains(skill)),
            ];
            for (name, wanted) in extras {
                assert_eq!(
                    body.contains(&format!("references/{name}.md")),
                    wanted,
                    "{skill}: references/{name}.md is named by the wrong skills"
                );
            }
            if wants_standard {
                let flat: Vec<&str> = body.split_whitespace().collect();
                assert!(
                    flat.join(" ")
                        .contains("before you handle the first batch of events"),
                    "{skill}: the SKILL.md must say when to read the event rules"
                );
            }
        }
    }

    /// agy loads only the first 24000 bytes of a skill body, so the text after
    /// that is never read: a rule past the cut does not exist for the agent.
    /// Every harness gets the same rendered tree, so the limit binds them all.
    #[test]
    fn every_skill_body_fits_the_agy_load_limit() {
        const LOAD_LIMIT: usize = 24_000;
        let mut over: Vec<String> = Vec::new();
        for skill in OWNED_SKILL_DIRS {
            let body = without_frontmatter(skill_body(skill));
            if body.len() >= LOAD_LIMIT {
                over.push(format!("{skill}: {} bytes", body.len()));
            }
        }
        assert!(
            over.is_empty(),
            "skill bodies over {LOAD_LIMIT} bytes:\n{}",
            over.join("\n")
        );
    }

    /// The *source* layout the renderer consumes: templates + partials.
    #[test]
    fn skill_sources_are_templates_plus_partials() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        for skill in OWNED_SKILL_DIRS {
            let skill_dir = root.join(skill);
            assert!(skill_dir.join("SKILL.md").is_file(), "{skill} template");
            assert!(skill_dir.join("workflow.md").is_file(), "{skill} workflow");
            // Templates are self-describing: each declares its sources with
            // include directives instead of a wiring table in build.rs.
            let template = std::fs::read_to_string(skill_dir.join("SKILL.md"))
                .unwrap_or_else(|error| panic!("{skill}/SKILL.md: {error}"));
            assert!(
                template.contains("<!-- include "),
                "{skill}: template declares no includes"
            );
        }
        for partial in [
            "daemon-session.md",
            "decisions.md",
            "events.md",
            "guard.md",
            "invocation.md",
            "meta.md",
            "pick-peers.md",
            "quiet.md",
            "reattach.md",
            "receive-loop.md",
            "bell-hook.yaml",
            "agy-sandbox.md",
            "daemon-session-pi.md",
            "event-handling.md",
            "meta-pointer.md",
            "receive-loop-details.md",
            "references.md",
        ] {
            assert!(root.join("shared").join(partial).is_file(), "{partial}");
        }
        // `create`/`join`/`topic` share ONE daemon flow (the parameterized
        // `shared/daemon-session.md` partial): every harness starts the daemon
        // and polls the same way, so no per-skill or per-harness adapters. A
        // Claude-Code-specific adapter is what carried the Monitor event path,
        // which truncated message bodies at 500 chars and persisted them to
        // disk. `discover` still needs Monitor — it streams until killed and
        // has no poll equivalent.
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            assert!(
                !root.join(skill).join("adapters").exists(),
                "{skill} must not reintroduce per-skill adapters"
            );
        }
        assert!(
            root.join("gossip-discover/adapters/claude-code.md")
                .is_file(),
            "gossip-discover still has a Monitor adapter (tracked follow-up)"
        );
        assert!(
            !root.join("shared/SKILL.md").exists(),
            "the shared partials dir must not hold a SKILL.md"
        );
    }

    /// The `SKILL.md` first, then every file under `references/` by name.
    fn skill_files(skill: &str) -> Vec<&'static include_dir::File<'static>> {
        let dir = SKILLS
            .get_dir(skill)
            .unwrap_or_else(|| panic!("{skill} is embedded"));
        let main = dir
            .get_file(format!("{skill}/SKILL.md"))
            .unwrap_or_else(|| panic!("{skill}/SKILL.md is embedded"));
        let folder = dir.get_dir(format!("{skill}/references"));
        let mut references: Vec<_> = folder
            .map(|found| found.files().collect())
            .unwrap_or_default();
        references.sort_by_key(|file| file.path());
        let mut files = vec![main];
        files.extend(references);
        files
    }

    fn is_markdown(file: &include_dir::File<'_>) -> bool {
        file.path().extension().is_some_and(|ext| ext == "md")
    }

    fn stem_of(file: &include_dir::File<'_>) -> String {
        let stem = file.path().file_stem().unwrap_or_default();
        stem.to_string_lossy().into_owned()
    }

    /// The `SKILL.md` alone: what an agent has before it reads a reference.
    fn skill_body(skill: &str) -> &'static str {
        skill_files(skill)[0]
            .contents_utf8()
            .unwrap_or_else(|| panic!("{skill}/SKILL.md is embedded utf-8"))
    }

    /// The `SKILL.md` and its references joined: what an agent has read by the
    /// end of a run, so a rule counts wherever the skill put it.
    fn rendered(skill: &str) -> &'static str {
        let mut whole = String::new();
        for file in skill_files(skill) {
            whole.push_str(
                file.contents_utf8()
                    .unwrap_or_else(|| panic!("{:?} is embedded utf-8", file.path())),
            );
            whole.push('\n');
        }
        Box::leak(whole.into_boxed_str())
    }

    fn without_frontmatter(file: &str) -> &str {
        let after_open = file.strip_prefix("---\n").unwrap_or(file);
        after_open
            .split_once("\n---\n")
            .map_or(file, |(_, body)| body)
    }

    fn is_bell(line: &str) -> bool {
        let command = line
            .strip_prefix(r#"S=$(agent-gossip session-file --session-pid "$PPID") && "#)
            .unwrap_or(line);
        command.starts_with("agent-gossip poll ") && command.contains("--long")
    }

    fn frontmatter(body: &str) -> &str {
        body.strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .map_or("", |(front, _)| front)
    }

    const BELL_HOOK_SKILLS: [&str; 4] = [
        "gossip-create",
        "gossip-join",
        "gossip-topic",
        "gossip-reattach",
    ];

    /// Only the model enforced the one-bell contract, and a model that forgot
    /// left the gossip deaf. Every skill that starts or recovers a session
    /// registers the Stop hook that refuses a turn ending with no bell. The
    /// `|| true` keeps a missing or too-old binary from blocking every turn.
    #[test]
    fn session_starting_skills_carry_the_bell_stop_hook() {
        for skill in OWNED_SKILL_DIRS {
            let front = frontmatter(rendered(skill));
            let has_hook = front.contains("hooks:")
                && front.contains("Stop:")
                && front.contains(r#"agent-gossip bell-check --session-pid "$PPID" || true"#);
            assert_eq!(
                has_hook,
                BELL_HOOK_SKILLS.contains(skill),
                "{skill}: bell Stop hook presence is wrong:\n{front}"
            );
        }
    }

    /// The skills that include the shared events partial, and so its Task
    /// widget section. A skill that stops including it turns this red.
    const TASK_WIDGET_SKILLS: [&str; 14] = [
        "gossip-broadcast",
        "gossip-create",
        "gossip-join",
        "gossip-meta",
        "gossip-msg",
        "gossip-orchestrate",
        "gossip-ping",
        "gossip-reattach",
        "gossip-review",
        "gossip-state",
        "gossip-status",
        "gossip-task",
        "gossip-topic",
        "gossip-topology",
    ];

    /// A todo subject is the one place a model writes a counterparty by hand,
    /// and a bare nickname there breaks the widget's match on the row. Every
    /// skill that carries the Claude Code Task widget section states the rule
    /// in both adapters, with the right and the wrong row.
    #[test]
    fn task_widget_skills_carry_the_counterparty_rule() {
        const RULE: &str = "**The counterparty is always `<nick>`, in angle brackets.**";
        const RIGHT_ROW: &str =
            "| Right | `💬 <yard-lore> · waiting · summarize the diff · 02bd5883` |";
        const WRONG_ROW: &str =
            "| Wrong | `💬 yard-lore · waiting · summarize the diff · 02bd5883` |";
        for skill in OWNED_SKILL_DIRS {
            let body = rendered(skill);
            let has_section = body.contains("#### Task widget — Claude Code");
            assert_eq!(
                has_section,
                TASK_WIDGET_SKILLS.contains(skill),
                "{skill}: Task widget section presence is wrong"
            );
            if !has_section {
                continue;
            }
            assert_eq!(
                body.matches(RULE).count(),
                2,
                "{skill}: the rule belongs once in each adapter"
            );
            assert_eq!(
                body.matches(RIGHT_ROW).count(),
                2,
                "{skill}: the right row belongs once in each adapter"
            );
            assert_eq!(
                body.matches(WRONG_ROW).count(),
                2,
                "{skill}: the wrong row belongs once in each adapter"
            );
        }
    }

    /// Patterns the skills replaced and must not bring back: a shell `sleep`
    /// before the bell leaves no bell process for its length, so the Stop hook
    /// would refuse every topic turn; `pgrep` matching broke on quoting and on
    /// several sessions, where the daemon's `bell` flag does not.
    #[test]
    fn skills_use_the_bell_flag_and_settle_flag() {
        for skill in OWNED_SKILL_DIRS {
            for (banned, instead) in [
                ("sleep 5; agent-gossip poll", "--settle-secs"),
                ("pgrep", "the session's bell flag"),
            ] {
                assert!(
                    !rendered(skill).contains(banned),
                    "{skill}: `{banned}` is back; use {instead}"
                );
            }
        }
        assert!(
            rendered("gossip-topic").contains("--long --settle-secs 5 > /dev/null 2>&1"),
            "gossip-topic must poll with a long settle wait and silence its output"
        );
    }

    /// agy reaches its shell through `run_command`, which has no `timeout` and
    /// no background flag. Its parameters decide whether the bell is a bell,
    /// and the Standard Sandbox cannot reach the daemon socket.
    #[test]
    fn agy_text_names_the_run_command_parameters_and_the_sandbox() {
        for skill in [
            "gossip-create",
            "gossip-join",
            "gossip-topic",
            "gossip-reattach",
        ] {
            let flat: Vec<&str> = rendered(skill).split_whitespace().collect();
            let body = flat.join(" ");
            for needle in [
                "`WaitMsBeforeAsync`",
                "`IsDaemon`",
                "`NotificationTimeoutSeconds`",
                "`BypassSandbox` true",
                "exits with code 1 within seconds is the sandbox",
            ] {
                assert!(
                    body.contains(needle),
                    "{skill}: agy gets a wrong or missing parameter unless the text says {needle}"
                );
            }
            // Only the skills that launch the daemon run a foreground command
            // that agy can move to the background. agy 1.5.12 has no
            // `command_status` tool: it delivers a completion message by itself
            // and offers `manage_task` for a check on demand.
            let waits = body.contains("`manage_task`") && body.contains("completion message");
            assert!(
                skill == "gossip-reattach" || waits,
                "{skill}: a command that agy backgrounds is awaited by its completion message, or checked with `manage_task`"
            );
            assert!(
                !body.contains("command_status"),
                "{skill}: agy has no command_status tool"
            );
            assert!(
                !body.contains("give the background bell the longest timeout that it accepts"),
                "{skill}: agy has no timeout parameter to give"
            );
            assert!(
                !body.contains("On Claude Code and Antigravity, a background task ends"),
                "{skill}: only Claude Code stops a background task at its timeout"
            );
        }
        assert!(
            rendered("gossip-leave").contains("`BypassSandbox` true"),
            "gossip-leave runs agent-gossip too, so the sandbox must be off"
        );
        let discover = rendered("gossip-discover");
        assert!(
            discover.contains("`manage_task`")
                && discover.contains("completion message")
                && discover.contains("`BypassSandbox` true")
                && !discover.contains("command_status"),
            "gossip-discover waits 25 s, longer than agy keeps a command in the foreground"
        );
    }

    /// The words that mark a fence for a harness: ```` ```bash claude agy ````
    /// is for Claude Code and for agy. A fence with no mark is for the others.
    fn fence_marks(opening: &str) -> Vec<&str> {
        opening
            .trim_start_matches('`')
            .split_whitespace()
            .skip(1)
            .collect()
    }

    /// The command lines that a skill gives to one harness: the lines of the
    /// fences that carry its mark.
    fn harness_command_lines(skill: &str, harness: &str) -> Vec<&'static str> {
        let mut lines: Vec<&'static str> = Vec::new();
        let mut in_fence = false;
        let mut marked = false;
        for line in rendered(skill).lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                marked = !in_fence && fence_marks(trimmed).contains(&harness);
                in_fence = !in_fence;
            } else if marked && !trimmed.is_empty() {
                lines.push(trimmed);
            }
        }
        lines
    }

    fn agy_command_lines(skill: &str) -> Vec<&'static str> {
        harness_command_lines(skill, "agy")
    }

    /// The lines of a skill outside the fences that a harness mark claims. The
    /// rules for a command that a harness runs as a background task (a
    /// redirect, a time bound) are about the unmarked fences: agy and Claude
    /// Code have `--quiet` and their own tests.
    fn lines_outside_harness_fences(skill: &str) -> Vec<&'static str> {
        let mut lines: Vec<&'static str> = Vec::new();
        let mut in_fence = false;
        let mut marked = false;
        for line in rendered(skill).lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                marked = !in_fence && !fence_marks(trimmed).is_empty();
                in_fence = !in_fence;
            } else if !marked {
                lines.push(line);
            }
        }
        lines
    }

    /// agy matches an Always Allow rule against the start of a command line, and
    /// a `$(...)` substitution defeats the match, so an agy command line has no
    /// shell construct: no substitution, no `&&` or `||` chain, no redirect. A
    /// `$VAR` that the agent splices in before it runs is no construct.
    #[test]
    fn the_agy_command_lines_hold_no_shell_construct() {
        let lines: Vec<(&str, &str)> = OWNED_SKILL_DIRS
            .iter()
            .flat_map(|&skill| {
                agy_command_lines(skill)
                    .into_iter()
                    .map(move |line| (skill, line))
            })
            .collect();
        for (skill, line) in &lines {
            let found = ["$(", "${", "&&", "||", ">"]
                .into_iter()
                .find(|construct| line.contains(construct));
            assert_eq!(
                found, None,
                "{skill}: the agy command `{line}` holds a shell construct"
            );
        }
        assert!(
            lines.len() >= 8,
            "the test must see the agy command lines of the skills, saw {}",
            lines.len()
        );
    }

    /// The command lines that agy runs: the fences marked for agy, and the
    /// unmarked fences, which every harness runs. The generic session start
    /// lines of the unmarked fences are for the other harnesses: they hold
    /// `$PPID` and `$(id -u)`, and the skill tells agy to skip that block.
    fn agy_run_lines(skill: &str) -> Vec<&'static str> {
        let unmarked = unmarked_command_lines(skill)
            .into_iter()
            .filter(|line| !line.contains("PPID") && !line.contains("$(id -u)"));
        let mut lines = agy_command_lines(skill);
        lines.extend(unmarked);
        lines
    }

    /// The names of the `$VAR` words in a command line.
    fn variable_names(line: &str) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for part in line.split('$').skip(1) {
            let end = part
                .find(|letter: char| !(letter.is_ascii_uppercase() || letter == '_'))
                .unwrap_or(part.len());
            if end > 0 {
                names.push(&part[..end]);
            }
        }
        names
    }

    /// agy stops an Always Allow match on a `$VAR`, by the rule of agy itself
    /// (`<terminal_sandbox>`, read by an agent that runs in agy). A placeholder
    /// in an agy command is fine only when the skill tells the agent to write
    /// the literal value in its place. One general sentence says that for every
    /// placeholder, so the test needs no sentence per name.
    #[test]
    fn every_variable_in_an_agy_command_is_a_placeholder_that_the_text_replaces() {
        let mut uses = 0;
        for skill in OWNED_SKILL_DIRS {
            let names: usize = agy_run_lines(skill)
                .into_iter()
                .map(|line| variable_names(line).len())
                .sum();
            uses += names;
            let flat: Vec<&str> = rendered(skill).split_whitespace().collect();
            assert!(
                names == 0
                    || flat
                        .join(" ")
                        .contains("in place of every `$NAME` placeholder"),
                "{skill}: an agy command holds {names} placeholders, and no sentence says that the agent writes the literal value in place of every `$NAME` placeholder"
            );
        }
        assert!(
            uses >= 8,
            "the test must see the variables of the agy command lines, saw {uses}"
        );
    }

    fn claude_command_lines(skill: &str) -> Vec<&'static str> {
        harness_command_lines(skill, "claude")
    }

    /// Claude Code runs a command through its own permission rules, and a
    /// `$PPID` or a `$(id -u)` in a line makes a rule that names the command
    /// fail to match. The session needs none: the binary finds the agent.
    #[test]
    fn the_claude_code_command_lines_hold_no_shell_construct() {
        let lines: Vec<(&str, &str)> = OWNED_SKILL_DIRS
            .iter()
            .flat_map(|&skill| {
                claude_command_lines(skill)
                    .into_iter()
                    .map(move |line| (skill, line))
            })
            .collect();
        for (skill, line) in &lines {
            let found = ["$(", "${", "$PPID", "&&", "||", ">"]
                .into_iter()
                .find(|construct| line.contains(construct));
            assert_eq!(
                found, None,
                "{skill}: the Claude Code command `{line}` holds a shell construct"
            );
        }
        assert!(
            lines.len() >= 8,
            "the test must see the Claude Code command lines of the skills, saw {}",
            lines.len()
        );
    }

    /// Each step that a skill runs in a shell has a shell-free form for Claude Code.
    #[test]
    fn every_claude_code_step_has_a_command_with_no_shell() {
        let has = |skill: &str, needle: &str| {
            claude_command_lines(skill)
                .iter()
                .any(|line| line.contains(needle))
        };
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            for needle in [
                "--managed --detach",
                "agent-gossip poll --managed --long",
                "--quiet --max-secs 7000",
                "agent-gossip ready --managed --model",
            ] {
                assert!(
                    has(skill, needle),
                    "{skill}: no Claude Code command holds {needle}"
                );
            }
        }
        for &skill in OWNED_SKILL_DIRS {
            if matches!(skill, "gossip-leave" | "gossip-discover" | "gossip-doctor") {
                continue;
            }
            assert!(
                has(
                    skill,
                    r#"agent-gossip poll --gossip "$GOSSIP" --nickname "$NICKNAME" --long"#
                ) && has(skill, "--quiet --max-secs 7000"),
                "{skill}: the Claude Code bell re-arm has no redirect and no shell"
            );
        }
        assert!(
            claude_command_lines("gossip-leave").contains(&"agent-gossip leave"),
            "gossip-leave: Claude Code leaves with no pid"
        );
        assert!(
            claude_command_lines("gossip-reattach").contains(&"agent-gossip session"),
            "gossip-reattach: Claude Code finds its session with no pid"
        );
    }

    /// Each step that a skill runs in a shell has a shell-free form for agy.
    #[test]
    fn every_agy_step_has_a_command_with_no_shell() {
        let has = |skill: &str, needle: &str| {
            agy_command_lines(skill)
                .iter()
                .any(|line| line.contains(needle))
        };
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            for needle in [
                "--session $CONVERSATION --detach",
                "agent-gossip poll --session $CONVERSATION --long",
                "--quiet --max-secs 7000",
                "agent-gossip ready --session $CONVERSATION --model",
            ] {
                assert!(has(skill, needle), "{skill}: no agy command holds {needle}");
            }
        }
        for &skill in OWNED_SKILL_DIRS {
            if matches!(skill, "gossip-leave" | "gossip-discover" | "gossip-doctor") {
                continue;
            }
            assert!(
                has(
                    skill,
                    r#"agent-gossip poll --gossip "$GOSSIP" --nickname "$NICKNAME" --long"#
                ) && has(skill, "--quiet --max-secs 7000"),
                "{skill}: the agy bell re-arm has no redirect and no shell"
            );
        }
        assert!(
            has("gossip-leave", "agent-gossip leave --session $CONVERSATION"),
            "gossip-leave: agy leaves by key"
        );
        assert!(
            has(
                "gossip-reattach",
                "agent-gossip session --session $CONVERSATION"
            ),
            "gossip-reattach: agy finds its session by key"
        );
    }

    /// Every skill runs `agent-gossip` in a shell, and in agy the Standard
    /// Sandbox cannot reach the daemon. A one-shot skill such as ping or
    /// status never carries the daemon launch text, so the rule has to ride
    /// in every skill, or its commands fail with no daemon found.
    #[test]
    fn every_skill_tells_agy_to_bypass_the_sandbox() {
        for skill in OWNED_SKILL_DIRS {
            let flat: Vec<&str> = rendered(skill).split_whitespace().collect();
            let body = flat.join(" ");
            assert!(
                body.contains("`BypassSandbox` true")
                    && body.contains("No active gossip server running"),
                "{skill}: its agent-gossip commands fail in the agy sandbox unless the text says so"
            );
            assert!(
                body.contains("Without it the command already runs outside the sandbox"),
                "{skill}: agy with --dangerously-skip-permissions has no BypassSandbox parameter, and the text must say the command then runs outside the sandbox"
            );
        }
    }

    /// agy 1.5.12 with `--dangerously-skip-permissions` gives `run_command` no
    /// `BypassSandbox` parameter, and the command already runs outside the
    /// sandbox. So no skill may order the parameter without that condition.
    #[test]
    fn every_bypass_sandbox_rule_is_conditional_on_the_parameter() {
        const RULE: &str = "`BypassSandbox` true";
        const CONDITIONAL: &str = "`BypassSandbox` true when `run_command` has that parameter";
        for skill in OWNED_SKILL_DIRS {
            let flat: Vec<&str> = rendered(skill).split_whitespace().collect();
            let body = flat.join(" ");
            assert_eq!(
                body.matches(RULE).count(),
                body.matches(CONDITIONAL).count(),
                "{skill}: every `BypassSandbox` true rule needs `when run_command has that parameter`"
            );
        }
    }

    /// The settle window delays the bell so that a turn ends before the next
    /// wake and the printed lines render. The three places that mention it
    /// must agree on which harnesses carry it.
    #[test]
    fn the_settle_window_text_agrees_for_agy() {
        assert!(
            rendered("gossip-topic").contains("## Settle bell — Claude Code and Antigravity"),
            "the topic skill must give agy the bell that its daemon text gives it"
        );
        assert!(
            rendered("gossip-topic").contains("a topic gossip on Claude Code and Antigravity"),
            "the receive loop must name agy beside Claude Code for the settle flag"
        );
        let flat: Vec<&str> = rendered("gossip-topic").split_whitespace().collect();
        assert!(
            flat.join(" ")
                .contains("a topic gossip's settle window on Claude Code and Antigravity"),
            "the daemon text must not say that the settle window is for Claude Code only"
        );
    }

    /// agy 1.5.12 slash expansion matches only the namespaced form of a plugin
    /// skill, so a bare `/gossip-join` does nothing there. The prefix text names
    /// `/agent-gossip:` for agy and keeps the bare `/` for the others.
    #[test]
    fn agy_commands_carry_the_plugin_namespace() {
        for skill in OWNED_SKILL_DIRS {
            if *skill == "gossip-doctor" {
                continue;
            }
            let flat: Vec<&str> = rendered(skill).split_whitespace().collect();
            let body = flat.join(" ");
            assert!(
                body.contains("Antigravity (agy): `/agent-gossip:gossip-*`")
                    && body.contains("`/agent-gossip:` for Antigravity"),
                "{skill}: the prefix text must give agy the namespaced command"
            );
            for line in rendered(skill)
                .lines()
                .filter(|line| line.contains("/gossip-"))
            {
                assert!(
                    line.contains("All other harnesses"),
                    "{skill}: a bare /gossip- command that agy cannot run: {line}"
                );
            }
        }
    }

    /// `agy --print` runs the `run_command` calls of one message in order, and
    /// the interactive TUI runs the allowed ones at the same time, so the text
    /// must not promise an order: `poll` and `ready` wait for the daemon, which
    /// makes both safe.
    #[test]
    fn agy_text_says_that_the_calls_run_at_once_or_in_order_and_both_are_safe() {
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let flat: Vec<&str> = rendered(skill).split_whitespace().collect();
            let text = flat.join(" ");
            assert!(
                text.contains("can run at the same time or in order")
                    && text.contains("`poll` and `ready` wait for the daemon")
                    && !text.contains("one after the other, in order"),
                "{skill}: the agy text must say the three calls run at once or in order, and why both are safe"
            );
        }
    }

    /// A reference read before a context compaction is gone after it, so the
    /// body must say to read it again.
    #[test]
    fn skills_say_to_read_a_reference_again_after_a_compaction() {
        for skill in OWNED_SKILL_DIRS {
            if ["gossip-discover", "gossip-doctor", "gossip-leave"].contains(skill) {
                continue;
            }
            let flat: Vec<&str> = skill_body(skill).split_whitespace().collect();
            assert!(
                flat.join(" ").contains("again after a context compaction"),
                "{skill}: the SKILL.md must say to read a reference again after a compaction"
            );
        }
    }

    /// The pointer for the agy parameters names the section that holds the
    /// sandbox rule, and that section is in every skill.
    #[test]
    fn the_bell_pointer_names_the_section_that_holds_the_sandbox_rule() {
        let flat: Vec<&str> = rendered("gossip-ping").split_whitespace().collect();
        let body = flat.join(" ");
        assert!(
            body.contains("as **Running commands in Antigravity** says")
                && !body.contains("as the Daemon session section says"),
            "ping has no Daemon session section, so the pointer must name the shared section"
        );
    }

    /// agy has the detached daemon, so `leave` takes the detached path there
    /// too, and the wording of the generic text must not name another
    /// harness's tools.
    #[test]
    fn leave_and_generic_text_fit_agy() {
        assert!(
            rendered("gossip-leave")
                .contains("On Claude Code and Antigravity, the daemon is detached"),
            "agy has the detached daemon, so its leave is the detached leave"
        );
        let join = rendered("gossip-join");
        let generic = join
            .split_once("#### Task widget — Claude Code")
            .map_or(join, |(head, _)| head);
        assert!(
            !generic.contains("`TaskGet`"),
            "the generic task text must not name a Claude Code tool"
        );
        assert!(
            join.contains("`ask_question`") && join.contains("no description field"),
            "agy's question widget takes strings, so what an option does goes in its label"
        );
        assert!(
            join.contains("`Pi`, `Antigravity CLI`"),
            "the harness list names the product as the README and the manual do"
        );
    }

    /// The Monitor prohibition, pinned on the *generated* content: the daemon
    /// starters must never tell an agent to use a watch/push tool (it
    /// truncates message bodies and persists them to disk).
    #[test]
    fn generated_daemon_starters_never_mention_monitor() {
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let body = rendered(skill);
            assert!(
                !body.contains("Monitor"),
                "{skill}: generated skill must not route through a Monitor/watch tool"
            );
        }
    }

    /// The generic launch keeps `exec` so Pi, Codex and Cursor do not change.
    fn assert_launch_shape(path: &str, line: &str) {
        assert!(
            line.contains("exec agent-gossip"),
            "{path}: the generic launch must stay `exec agent-gossip`: {line}"
        );
    }

    /// A harness writes a background command's output to a file. The daemon's
    /// `--output json` stdout carries every message body, so the
    /// `> /dev/null` on each such line is the only thing keeping bodies
    /// off disk; dropping one would reintroduce the leak silently, so pin
    /// it here rather than trust review. stderr must never land in a
    /// harness-persisted file either: bells discard it (`2>&1`), and the
    /// daemon launch routes it to the session's own `.stderr` file —
    /// agent-gossip's private path, errors only, never message bodies.
    ///
    /// Backgrounding leaves no trace in the rendered text to match on — the
    /// harness's background facility owns it, and the launches carry no trailing
    /// `&`. So key off what is still visible: the two commands that run long, and
    /// are therefore the only ones ever handed to that facility.
    #[test]
    fn long_running_gossip_commands_discard_stdout_and_stderr() {
        fn is_daemon_launch(line: &str) -> bool {
            ["create", "join", "topic"].iter().any(|sub| {
                line.contains(&format!("agent-gossip {sub} ")) && line.contains("--state-file")
            })
        }
        fn assert_launch_shapes(path: &str, long_running: &[&str]) {
            let launches = long_running.iter().filter(|line| is_daemon_launch(line));
            for line in launches {
                assert_launch_shape(path, line);
            }
        }

        let mut daemon_starters_checked = 0;
        for skill in OWNED_SKILL_DIRS {
            let path = format!("{skill}/SKILL.md");
            // `trim`, not `trim_end`: the re-armed bell sits inside a numbered
            // list, so it is indented in every skill that runs the receive loop.
            let long_running: Vec<&str> = lines_outside_harness_fences(skill)
                .into_iter()
                .map(str::trim)
                .filter(|line| is_daemon_launch(line) || is_bell(line))
                .collect();

            for line in &long_running {
                let discards = line.ends_with("> /dev/null 2>&1")
                    || (is_daemon_launch(line)
                        && line.contains("> /dev/null 2> ")
                        && line.ends_with(r#".stderr""#));
                assert!(
                    discards,
                    "{path}: a long-running command must discard stdout and keep \
                     stderr out of harness files (`> /dev/null 2>&1`, or the daemon \
                     launch's `> /dev/null 2> …/<pid>.stderr`), or the harness \
                     writes message bodies and the gossip id to a file: {line}"
                );
            }

            if ["gossip-create", "gossip-join", "gossip-topic"].contains(skill) {
                assert_eq!(
                    long_running
                        .iter()
                        .filter(|line| is_daemon_launch(line))
                        .count(),
                    1,
                    "{path}: expected one daemon launch (the generic one: Claude Code and \
                     agy have their own fences), found {long_running:?}"
                );
                assert_launch_shapes(&path, &long_running);
                assert!(
                    long_running.iter().any(|line| is_bell(line)),
                    "{path}: expected a poll bell, found {long_running:?}"
                );
                // A relaunch truncates the stderr file, which erased the only
                // trace of a daemon that died. The launch keeps the previous
                // file as `.stderr.prev`.
                assert!(
                    long_running
                        .iter()
                        .filter(|line| is_daemon_launch(line))
                        .all(|line| line.contains(".stderr.prev")),
                    "{path}: the daemon launch must keep the previous stderr file: {long_running:?}"
                );
                // A move that fails must stop the launch: carrying on lets the
                // `2>` below truncate the file the move was meant to keep.
                assert!(
                    long_running
                        .iter()
                        .filter(|line| is_daemon_launch(line))
                        .all(|line| !line.contains("|| true")),
                    "{path}: a failed stderr move must not be swallowed: {long_running:?}"
                );
                daemon_starters_checked += 1;
            }
        }
        assert_eq!(
            daemon_starters_checked, 3,
            "three skills start a daemon, so all three must be checked"
        );
    }

    /// Pi, Codex and Cursor must keep the launch text they have today, so the
    /// snapshot covers only the Daemon session section, with the Claude Code
    /// block cut out.
    #[test]
    fn generic_and_pi_daemon_text_is_unchanged() {
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let body = rendered(skill);
            let start = body
                .find("## Daemon session")
                .unwrap_or_else(|| panic!("{skill}: no Daemon session section"));
            let end = body[start..]
                .find("## Meta channel")
                .map_or(body.len(), |offset| start + offset);
            let section = &body[start..end];
            let shared = match section.find("### Claude Code") {
                Some(block) => {
                    let after = section[block..]
                        .find("**Tool call 1 — the daemon**")
                        .unwrap_or_else(|| panic!("{skill}: Claude Code block has no end"));
                    format!("{}{}", &section[..block], &section[block + after..])
                }
                None => section.to_owned(),
            };
            insta::assert_snapshot!(skill, shared);
        }
    }

    /// The harness stops a Claude Code background task at its `timeout`, with a
    /// notice the agent must not see. Every Claude Code bell therefore ends
    /// itself first with `--max-secs 7000`. The worst case is 7000 s, plus one
    /// 60 s park, plus the 1 s minimum cycle: under the 7200000 ms limit. The
    /// generic bell keeps its old text.
    #[test]
    fn claude_code_bells_end_before_the_harness_limit() {
        let bells: fn(&str) -> Vec<&'static str> = |skill| {
            claude_command_lines(skill)
                .into_iter()
                .filter(|line| is_bell(line))
                .collect()
        };
        for skill in OWNED_SKILL_DIRS {
            for line in bells(skill) {
                assert!(
                    line.ends_with("--quiet --max-secs 7000"),
                    "{skill}: a Claude Code bell must end with `--max-secs 7000`: {line}"
                );
            }
        }
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let ending = bells(skill);
            assert!(
                ending.iter().any(|line| line.contains("--managed")),
                "{skill}: the first Claude Code bell has no --max-secs 7000: {ending:?}"
            );
            assert!(
                ending.iter().any(|line| line.contains("--gossip")),
                "{skill}: the Claude Code re-arm has no --max-secs 7000: {ending:?}"
            );
        }
        assert!(
            bells("gossip-reattach")
                .iter()
                .any(|line| line.contains("--gossip") && line.contains("--max-secs 7000")),
            "gossip-reattach: the Claude Code re-arm has no --max-secs 7000"
        );
    }

    /// The detached Claude Code launch must not `exec`, or the foreground call
    /// would never return.
    #[test]
    fn the_claude_code_launch_detaches_and_does_not_exec() {
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let launches: Vec<&str> = claude_command_lines(skill)
                .into_iter()
                .filter(|line| line.contains("--managed --detach"))
                .collect();
            assert_eq!(
                launches.len(),
                1,
                "{skill}: one Claude Code launch detaches: {launches:?}"
            );
            assert!(
                !launches[0].contains("exec "),
                "{skill}: a launch that execs never returns to the foreground call: {launches:?}"
            );
        }
    }

    /// The command lines of the fences that carry no harness mark: the lines
    /// that Codex, Pi and Cursor run.
    fn unmarked_command_lines(skill: &str) -> Vec<&'static str> {
        let mut lines: Vec<&'static str> = Vec::new();
        let mut in_fence = false;
        let mut unmarked = false;
        for line in rendered(skill).lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                unmarked = !in_fence && trimmed.trim_start_matches('`').trim() == "bash";
                in_fence = !in_fence;
            } else if unmarked && !trimmed.is_empty() {
                lines.push(trimmed);
            }
        }
        lines
    }

    /// Codex runs a command in a read-only sandbox where `ps` fails, so the
    /// binary cannot walk to the agent there (measured by the orchestrator, 1
    /// run). The Codex, Pi and Cursor lines keep `$PPID` until their process
    /// trees are measured.
    /// A daemon that does not answer makes `leave` exit 1 and keep the state
    /// file. The skill must tell the agent the way out, or the agent loops.
    #[test]
    fn leave_names_the_way_out_for_a_daemon_that_does_not_answer() {
        let flat: Vec<&str> = rendered("gossip-leave").split_whitespace().collect();
        let text = flat.join(" ");
        assert!(
            text.contains("`kill -9 <pid>`") && text.contains("run leave again"),
            "gossip-leave must name `kill -9 <pid>` and the retry for a daemon that does not answer"
        );
    }

    /// `ready` prints `not ready within N s` when the daemon is missing, and
    /// that line explains nothing. The skill must not tell the agent to show it
    /// to the user as the reason a session is gone.
    #[test]
    fn reattach_says_that_a_bare_not_ready_line_is_no_reason() {
        let flat: Vec<&str> = rendered("gossip-reattach").split_whitespace().collect();
        let text = flat.join(" ");
        assert!(
            text.contains("prints only `not ready within`") && text.contains("is not a reason"),
            "gossip-reattach must say that a bare `not ready within` line is not a reason"
        );
    }

    #[test]
    fn the_generic_command_lines_keep_ppid() {
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let lines = unmarked_command_lines(skill);
            for (what, needle) in [
                ("launch", "mkdir -p"),
                ("bell", "agent-gossip poll --state-file"),
                ("gate", "session-file --session-pid \"$PPID\") || exit 1"),
            ] {
                let line = lines
                    .iter()
                    .find(|line| line.contains(needle))
                    .expect("the skill has a generic command line for each step");
                assert!(
                    line.contains("--session-pid \"$PPID\""),
                    "{skill}: the generic {what} line drops $PPID, which Codex and Pi need: {line}"
                );
            }
        }
        for (skill, command) in [
            ("gossip-reattach", "agent-gossip session"),
            ("gossip-leave", "agent-gossip leave"),
        ] {
            let lines = unmarked_command_lines(skill);
            let line = lines
                .iter()
                .find(|line| line.contains(command))
                .expect("the skill has a generic command line");
            assert!(
                line.contains("--session-pid \"$PPID\""),
                "{skill}: the generic line drops $PPID, which Codex and Pi need: {line}"
            );
        }
    }

    /// The binary never self-reports `cwd`; only the ready gate's merge puts it
    /// in meta, and `gossip-status` only shows what meta holds.
    #[test]
    fn peer_cwd_is_reported_and_shown() {
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let merge = ready_gate_merge(skill);
            assert!(
                merge.contains("\"cwd\":"),
                "{skill}: merge must report cwd: {merge}"
            );
        }
        assert!(
            rendered("gossip-status").contains("| host | cwd |"),
            "gossip-status must print a host and cwd column"
        );
    }

    fn ready_gate_merge(skill: &str) -> &'static str {
        let is_merge =
            |line: &&str| line.starts_with("agent-gossip meta merge ") && line.contains("\"host\"");
        rendered(skill)
            .lines()
            .find(is_merge)
            .unwrap_or_else(|| panic!("{skill}: no ready-gate meta merge"))
    }

    /// The merge JSON is spliced together in shell, so a quote or backslash in
    /// the working directory must be escaped, or the merge is rejected.
    #[cfg(unix)]
    #[test]
    fn ready_gate_merge_is_valid_json_for_any_cwd() {
        let home = std::env::temp_dir()
            .canonicalize()
            .expect("temp dir resolves")
            .join(format!("ag-cwd-{}", std::process::id()));
        let cwd = home.join("we\"ird\\dir");
        std::fs::create_dir_all(&cwd).expect("create the odd cwd");
        for skill in ["gossip-create", "gossip-join", "gossip-topic"] {
            let (before_model, after_model) = ready_gate_merge(skill)
                .split_once("{MODEL}")
                .unwrap_or_else(|| panic!("{skill}: the merge has no {{MODEL}} slot"));
            let (between, after_harness) = after_model
                .split_once("{HARNESS}")
                .unwrap_or_else(|| panic!("{skill}: the merge has no {{HARNESS}} slot"));
            let merge = format!("{before_model}m{between}h{after_harness}");
            let script = format!(
                "agent-gossip() {{ printf '%s' \"${{@: -1}}\"; }}; nick=n; gossip=g; {merge}"
            );
            let mut command = std::process::Command::new("bash");
            command.args(["-c", &script]).current_dir(&cwd);
            let out: std::process::Output = command.env("HOME", &home).output().expect("run bash");
            let json: serde_json::Value =
                serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
                    panic!(
                        "{skill}: merge is not JSON ({error}): {}",
                        String::from_utf8_lossy(&out.stdout)
                    )
                });
            assert_eq!(json["cwd"], "~/we\"ird\\dir", "{skill}");
            assert_eq!(
                json["nickname"], "n",
                "{skill}: the nickname is a label inside the own entry"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The roster never includes self, so without a row of its own a lone
    /// peer sees no table at all, and never its own model, host, or cwd.
    #[test]
    fn status_table_lists_self() {
        let body = rendered("gossip-status");
        assert!(
            body.contains("`$NICKNAME (you)`"),
            "the status table must list the own peer as `you`"
        );
        assert!(
            !body.contains("no peers yet"),
            "the status table must not say there are no peers when self is listed"
        );
    }

    /// A printed line is chat markdown, so a command left outside backticks
    /// renders as prose the user cannot tell apart from the sentence.
    #[test]
    fn printed_skill_commands_are_code() {
        for skill in OWNED_SKILL_DIRS {
            let body = rendered(skill);
            for line in body.lines().filter(|line| line.starts_with('💬')) {
                let bare_command = line
                    .split('`')
                    .step_by(2)
                    .any(|prose| prose.contains("SKILL_PREFIX}gossip-"));
                assert!(!bare_command, "{skill}: command outside backticks: {line}");
            }
        }
    }

    #[test]
    fn install_paths_are_under_home() {
        let home = Path::new("/home/x");
        assert!(
            Agent::ClaudeCode
                .install_path(home)
                .ends_with(".claude/skills"),
            "Claude Code must install under .claude/skills"
        );
        assert!(
            Agent::Pi.install_path(home).ends_with(".pi/agent/skills"),
            "Pi must install under .pi/agent/skills"
        );
        assert!(
            Agent::Codex.install_path(home).ends_with(".codex/skills"),
            "Codex must install under .codex/skills"
        );
        assert!(
            Agent::Cursor.install_path(home).ends_with(".cursor/skills"),
            "Cursor must install under .cursor/skills"
        );
        let opencode = Agent::OpenCode.install_path(home);
        assert!(
            opencode.ends_with(".config/opencode/skills"),
            "OpenCode must install under .config/opencode/skills, got {opencode:?}"
        );
    }

    /// The plugin is the unit for the skills and the Stop hook, so the skill
    /// root sits inside the plugin folder. Only `~/.gemini/antigravity-cli`
    /// proves agy is here: `~/.gemini` alone also belongs to other Gemini tools.
    #[test]
    fn antigravity_installs_into_a_plugin_and_is_detected_by_its_cli_dir() {
        let home = std::env::temp_dir().join(format!("agent-gossip-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(
            Agent::Antigravity.install_path(&home),
            home.join(".gemini/config/plugins/agent-gossip/skills"),
            "agy skills live in the agent-gossip plugin"
        );
        assert_eq!(
            Agent::Antigravity.label(),
            "antigravity",
            "the --agent value and the roster line use the full name"
        );

        std::fs::create_dir_all(home.join(".gemini")).expect("the test temp directory is writable");
        assert!(
            !Agent::Antigravity.detected(&home),
            "a bare ~/.gemini is not agy"
        );
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        assert!(
            Agent::Antigravity.detected(&home),
            "~/.gemini/antigravity-cli marks agy as present"
        );
        assert_eq!(
            Agent::ALL.last(),
            Some(&Agent::Antigravity),
            "agy is listed last, after the agents that already shipped"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn codex_in_sync_only_when_skill_tree_matches_embedded() {
        let home = std::env::temp_dir().join(format!("agent-gossip-insync-{}", std::process::id()));
        let dir = Agent::Codex.install_path(&home);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");

        assert!(
            !Agent::Codex.in_sync(&home),
            "a home with no skills must count as out of sync"
        );

        write_embedded_dir(&SKILLS, &dir);
        assert!(
            Agent::Codex.in_sync(&home),
            "a tree written from the embedded skills must count as in sync"
        );

        let file = dir.join("gossip-create/SKILL.md");
        let mut contents = std::fs::read_to_string(&file).expect("the test file is readable");
        contents.push('\n');
        std::fs::write(&file, contents).expect("the test temp directory is writable");
        assert!(
            !Agent::Codex.in_sync(&home),
            "an edited skill file must count as out of sync"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn cursor_in_sync_only_when_skill_tree_matches_embedded() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-cursor-insync-{}", std::process::id()));
        let dir = Agent::Cursor.install_path(&home);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");

        assert!(
            !Agent::Cursor.in_sync(&home),
            "a home with no skills must count as out of sync"
        );

        write_embedded_dir(&SKILLS, &dir);
        assert!(
            Agent::Cursor.in_sync(&home),
            "a tree written from the embedded skills must count as in sync"
        );

        // A stale `shared/` dir from a pre-single-file install is extra
        // content, not drift — the embedded files all still match.
        std::fs::create_dir_all(dir.join("shared")).expect("the test temp directory is writable");
        std::fs::write(dir.join("shared/extra.md"), "extra")
            .expect("the test temp directory is writable");
        assert!(
            Agent::Cursor.in_sync(&home),
            "an extra file must not count as drift"
        );
        std::fs::remove_file(dir.join("gossip-join/SKILL.md"))
            .expect("the test temp directory is writable");
        assert!(
            !Agent::Cursor.in_sync(&home),
            "a missing skill file must count as out of sync"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn drift_warning_fires_only_for_a_diverged_install() {
        let home = std::env::temp_dir().join(format!("agent-gossip-drift-{}", std::process::id()));
        let dir = Agent::Codex.install_path(&home);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");

        write_embedded_dir(&SKILLS, &dir);
        assert!(
            super::drift_warning(&home).is_none(),
            "a matching install must not warn"
        );

        std::fs::write(dir.join("gossip-join/SKILL.md"), "stale")
            .expect("the test temp directory is writable");
        let warning = super::drift_warning(&home).expect("diverged install warns");
        assert_eq!(
            warning,
            super::SKILL_DRIFT_MSG,
            "a drift warning must use the shared drift message"
        );
        assert!(
            warning.contains("agent-gossip plug"),
            "the drift warning must name the plug command, got: {warning}"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    fn write_embedded_dir(dir: &Dir<'_>, dest: &Path) {
        std::fs::create_dir_all(dest).expect("the test temp directory is writable");
        for file in dir.files() {
            let target = dest.join(file.path().file_name().expect("embedded file has a name"));
            std::fs::write(target, file.contents()).expect("the test temp directory is writable");
        }
        for subdir in dir.dirs() {
            let name = subdir.path().file_name().expect("embedded dir has a name");
            write_embedded_dir(subdir, &dest.join(name));
        }
    }

    /// The embedded Antigravity plugin must stay in sync with
    /// `ANTIGRAVITY_OWNED_SKILL_DIRS`, never cite removed flags or wrong MCP
    /// parameter names, and every `agent-gossip poll` line it shows must parse
    /// through the real CLI.
    #[test]
    fn antigravity_plugin_skills_and_commands_stay_valid() {
        let skills_dir = super::antigravity_skills_dir();
        let mut embedded_names: Vec<&str> = Vec::new();
        for dir in skills_dir.dirs() {
            let file_name = dir.path().file_name();
            let name = file_name
                .and_then(|segment| segment.to_str())
                .expect("every plugin directory on disk carries a UTF-8 name");
            embedded_names.push(name);
        }
        for skill in super::ANTIGRAVITY_OWNED_SKILL_DIRS {
            assert!(
                embedded_names.contains(skill),
                "ANTIGRAVITY_OWNED_SKILL_DIRS claims `{skill}`, missing from plugins/antigravity/skills"
            );
            let skill_file = skills_dir
                .get_file(format!("skills/{skill}/SKILL.md"))
                .unwrap_or_else(|| panic!("plugins/antigravity/skills/{skill}/SKILL.md missing"));
            let body = skill_file.contents_utf8().unwrap_or_else(|| {
                panic!("markdown files in the plugin must decode as UTF-8: {skill}")
            });
            assert_antigravity_doc_clean(&format!("skills/{skill}/SKILL.md"), body);
        }
        assert_eq!(
            embedded_names.len(),
            super::ANTIGRAVITY_OWNED_SKILL_DIRS.len(),
            "embedded Antigravity skills and ANTIGRAVITY_OWNED_SKILL_DIRS disagree: {embedded_names:?}"
        );

        let rule_text = std::str::from_utf8(super::antigravity_embedded_file("rules/gossip.md"))
            .expect("the bundled markdown rule must decode cleanly as UTF-8");
        assert_antigravity_doc_clean("rules/gossip.md", rule_text);
    }

    fn assert_antigravity_doc_clean(source: &str, text: &str) {
        const SAMPLE_GOSSIP: &str =
            "3HUwLw2tgo15FvgqRBckue6iTFfSwuAXidiQuA6vrpoYZpSug11nR6g5rzaEsLjyLnD2wctm";
        for (banned, why) in [
            ("--settle-ms", "poll takes --settle-secs, not --settle-ms"),
            ("long_poll", "fetch_messages takes `long`, not `long_poll`"),
        ] {
            assert!(
                !text.contains(banned),
                "{source}: found banned token `{banned}` ({why})"
            );
        }
        for line in text.lines().map(str::trim) {
            if !line.starts_with("agent-gossip poll ") {
                continue;
            }
            let tokens = line.split_whitespace();
            let argv: Vec<&str> = tokens
                .map(|token| match token {
                    "$GOSSIP" => SAMPLE_GOSSIP,
                    "$NICKNAME" => "swift-cedar",
                    other => other,
                })
                .collect();
            let parsed = crate::cli_command().try_get_matches_from(&argv);
            assert!(
                parsed.is_ok(),
                "{source}: `{line}` does not parse through the real CLI: {:?}",
                parsed.err()
            );
        }
    }
}
