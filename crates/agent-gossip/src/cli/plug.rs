//! `agent-gossip plug` / `agent-gossip unplug`: install or remove the mesh integrations
//! across agents. Each artifact is embedded at compile time (like the manual),
//! so a brew/cargo-installed binary carries them with no repo or external
//! installer. Both act immediately; `plug` is reversible with `unplug`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use include_dir::Dir;

use super::agent::{
    self, Agent, AgentState, CLAUDE_CODE_PLUGIN, CLAUDE_CODE_PLUGIN_DIR_NAME, SKILLS, home_dir,
    owned_skill_dirs_under, skipped,
};
use crate::status::{home_path, status, status_warn, warn};

/// Which operation a default selection is for.
#[derive(Clone, Copy)]
enum Op {
    Install,
    Remove,
}

/// Install the embedded integrations into the selected agents and paths.
///
/// # Errors
/// `$HOME` unset, or a filesystem error.
pub(crate) fn plug(agents: &[Agent], paths: &[PathBuf]) -> Result<()> {
    let home = home_dir()?;
    // Agent installs are silent — the roster below is the authoritative report.
    for agent in resolve(&home, agents, paths, Op::Install) {
        install(agent, &home)?;
    }
    for path in dedup(paths) {
        install_root(&path)?;
        status("Installed", &format!("{} (path)", home_path(&path)));
    }
    // Always list every supported agent and where it landed.
    print_roster(&home);
    Ok(())
}

/// Remove the integrations from the selected agents and paths — symmetric to
/// [`plug`].
///
/// # Errors
/// `$HOME` unset, or a filesystem error while removing.
pub(crate) fn unplug(agents: &[Agent], paths: &[PathBuf]) -> Result<()> {
    let home = home_dir()?;
    let mut acted = 0;
    for agent in resolve(&home, agents, paths, Op::Remove) {
        if remove(agent, &home)? {
            acted += 1;
        }
    }
    for path in dedup(paths) {
        if remove_root(&path)? {
            status("Unplugging", &format!("{} (path)", home_path(&path)));
            acted += 1;
        } else {
            status_warn(
                "Skipping",
                &format!("{} (nothing installed)", home_path(&path)),
            );
        }
    }
    finish(acted);
    Ok(())
}

/// Decide which agents to act on. Explicit `--agent` flags win. With no
/// `--agent` and no `--path`, fall back to the default set for `op` (detected
/// agents to install into, agents that have it to remove from). When only
/// `--path` is given, act on no agents — an explicit path is not a request to
/// touch every detected agent too.
fn resolve(home: &Path, agents: &[Agent], paths: &[PathBuf], op: Op) -> Vec<Agent> {
    if !agents.is_empty() {
        return dedup(agents);
    }
    if !paths.is_empty() {
        return Vec::new();
    }
    Agent::ALL
        .into_iter()
        .filter(|agent| match op {
            Op::Install => agent.detected(home),
            Op::Remove => agent.installed(home),
        })
        .collect()
}

/// `items` with duplicates removed, preserving order.
fn dedup<T: Clone + PartialEq>(items: &[T]) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for item in items {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

/// The `unplug` summary line — `plug` reports via [`print_roster`] instead.
fn finish(acted: usize) {
    if acted == 0 {
        warn(
            "nothing to do (try --agent claude-code|pi|codex|cursor|opencode|antigravity or --path DIR)",
        );
    } else {
        let noun = if acted == 1 { "target" } else { "targets" };
        status("Finished", &format!("unplugging gossip · {acted} {noun}"));
    }
}

/// Install for one agent — silently; [`print_roster`] reports the outcome.
/// `plug` overwrites an existing agent's install but never creates config dirs
/// for an absent agent, even when selected explicitly with `--agent`.
fn install(agent: Agent, home: &Path) -> Result<()> {
    if !agent.detected(home) {
        return Ok(());
    }
    remove_owned(agent, home)?;
    match agent {
        Agent::ClaudeCode => {
            let dest = agent.install_path(home).join(CLAUDE_CODE_PLUGIN_DIR_NAME);
            write_dir(&CLAUDE_CODE_PLUGIN, &dest)?;
        }
        Agent::Antigravity => {
            install_antigravity_plugin(agent, home)?;
        }
        Agent::Pi | Agent::Codex | Agent::Cursor | Agent::OpenCode => {
            write_dir(&SKILLS, &agent.install_path(home))?;
        }
    }
    Ok(())
}

fn install_antigravity_plugin(agent: Agent, home: &Path) -> Result<()> {
    write_dir(agent::antigravity_skills_dir(), &agent.install_path(home))?;
    let Some(root) = agent.plugin_root(home) else {
        return Ok(());
    };
    for (name, contents) in agent.plugin_files() {
        write_antigravity_plugin_file(&root, name, contents)?;
    }
    Ok(())
}

fn write_antigravity_plugin_file(root: &Path, name: &str, contents: &[u8]) -> Result<()> {
    let target = root.join(name);
    if agent::is_present(&target) {
        // `remove_owned` just deleted every copy that is ours, so one
        // that is still here, a symlink included, belongs to the user.
        warn(&format!(
            "not overwriting {}: it is not a file that plug wrote, so {}",
            home_path(&target),
            agent::foreign_file_advice(name)
        ));
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&target, contents).with_context(|| format!("writing {}", target.display()))?;
    Ok(())
}

/// Remove the integration for one agent — logs each removal for `unplug`.
/// Returns whether it acted (`false` = a logged skip), so the summary counts
/// only real removals.
fn remove(agent: Agent, home: &Path) -> Result<bool> {
    let path = agent.install_path(home);
    if !agent.installed(home) {
        status_warn(
            "Skipping",
            &format!("{} (not present at {})", agent.label(), path.display()),
        );
        return Ok(false);
    }
    status(
        "Unplugging",
        &format!("{} ({})", agent.label(), path.display()),
    );
    remove_owned(agent, home)?;
    Ok(true)
}

/// Install into an explicit directory as a skill root: clear the skill dirs
/// we own under it, then write fresh. No detection gate — the path is intent.
fn install_root(root: &Path) -> Result<()> {
    for dir in owned_skill_dirs_under(root) {
        remove_existing(&dir)?;
    }
    write_dir(&SKILLS, root)?;
    Ok(())
}

/// Remove the skill dirs we own under an explicit directory, leaving the folder
/// and anything else in it untouched. Returns whether anything was removed.
fn remove_root(root: &Path) -> Result<bool> {
    let mut removed = false;
    for dir in owned_skill_dirs_under(root) {
        removed |= remove_existing(&dir)?;
    }
    Ok(removed)
}

fn remove_owned(agent: Agent, home: &Path) -> Result<bool> {
    let mut removed = false;
    for path in agent.owned_plugin_files(home) {
        removed |= remove_existing(&path)?;
    }
    for path in agent.owned_skill_dirs(home) {
        removed |= remove_existing(&path)?;
    }
    if let Some(root) = agent.plugin_root(home) {
        remove_dir_if_empty(&root.join("assets"))?;
        remove_dir_if_empty(&root.join("rules"))?;
        remove_dir_if_empty(&agent.install_path(home))?;
        remove_dir_if_empty(&root)?;
    }
    Ok(removed)
}

/// Remove `path` only when it holds nothing: the folder is shared with the
/// user, so an empty one is the only one that is certainly ours to delete.
fn remove_dir_if_empty(path: &Path) -> Result<()> {
    let Ok(mut entries) = std::fs::read_dir(path) else {
        return Ok(());
    };
    if entries.next().is_none() {
        std::fs::remove_dir(path).with_context(|| format!("removing {}", path.display()))?;
    }
    Ok(())
}

/// List every supported agent and whether the integration is now installed for
/// it — the `plug` summary. Reads the same post-operation state `doctor` shows.
fn print_roster(home: &Path) {
    for (agent, path, state) in agent::states(home) {
        match state {
            AgentState::UpToDate => status(
                "Installed",
                &format!("{} ({})", agent.label(), home_path(&path)),
            ),
            AgentState::OutOfDate => status_warn(
                "Out of date",
                &format!("{} ({})", agent.label(), home_path(&path)),
            ),
            AgentState::NotSetUp => status_warn(
                "Skipped",
                &format!("{} (present, not installed)", agent.label()),
            ),
            AgentState::Absent => {
                status_warn("Skipped", &format!("{} (not detected)", agent.label()));
            }
        }
    }
}

/// Recursively write an embedded `Dir` to `dest`, skipping [`skipped`] names.
fn write_dir(dir: &Dir<'_>, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;
    for file in dir.files() {
        if skipped(file.path()) {
            continue;
        }
        let target = dest.join(file.path().file_name().expect("embedded file has a name"));
        std::fs::write(&target, file.contents())
            .with_context(|| format!("writing {}", target.display()))?;
    }
    for sub in dir.dirs() {
        if skipped(sub.path()) {
            continue;
        }
        let name = sub.path().file_name().expect("embedded dir has a name");
        write_dir(sub, &dest.join(name))?;
    }
    Ok(())
}

/// Delete `path` if it exists, whatever it is. A symlink/file is unlinked
/// without touching its target; a real directory is removed recursively.
fn remove_existing(path: &Path) -> Result<bool> {
    if path.is_symlink() || path.is_file() {
        std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        Ok(true)
    } else if path.is_dir() {
        std::fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use super::{Agent, AgentState, install, install_root, remove, remove_root};

    /// `--path` install writes the skill tree into the directory as a root, and
    /// `--path` unplug removes only the skill dirs — never the folder or files
    /// the user keeps beside them.
    #[test]
    fn path_target_install_and_owned_only_removal() {
        let root = std::env::temp_dir().join(format!("agent-gossip-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");

        // A file the user keeps in the same folder — must survive unplug.
        let sentinel = root.join("keep.txt");
        std::fs::write(&sentinel, "mine").expect("the test temp directory is writable");

        // A *directory* the user keeps beside the skills. `--path` can point at
        // any folder, so anything that is not an owned `gossip-*` dir belongs to
        // the user — including one named `shared/`, which the renderer never
        // emits (partials are inlined at build time).
        std::fs::create_dir_all(root.join("shared")).expect("the test temp directory is writable");
        std::fs::write(root.join("shared/old.md"), "mine too")
            .expect("the test temp directory is writable");

        install_root(&root).expect("the test root is writable");
        assert!(
            root.join("gossip-create/SKILL.md").is_file(),
            "install writes the per-command skills under the path"
        );
        assert!(
            !root.join("shared/SKILL.md").exists(),
            "install never renders shared/ as a skill"
        );

        let removed = remove_root(&root).expect("the test root is writable");
        assert!(removed, "unplug reports it removed something");
        assert!(
            !root.join("gossip-create").exists(),
            "unplug removes the owned skill dirs"
        );
        assert!(sentinel.is_file(), "unplug leaves the user's own files");
        assert!(
            root.join("shared/old.md").is_file(),
            "unplug leaves unowned directories alone"
        );
        assert!(root.is_dir(), "unplug leaves the folder itself");

        // A second unplug is a no-op (nothing owned remains).
        assert!(
            !remove_root(&root).expect("the test root is writable"),
            "a second unplug finds nothing to remove"
        );

        std::fs::remove_dir_all(&root).expect("the test temp directory is writable");
    }

    /// agy loads skills and hooks only from a plugin folder, so `plug` writes
    /// the manifest and the bell Stop hook beside the skills, and `unplug`
    /// removes what `plug` wrote and then the folder, once it is empty.
    #[test]
    fn antigravity_plugs_a_plugin_and_unplugs_the_whole_folder() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-plug-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");

        install(Agent::Antigravity, &home).expect("the temp home is writable");

        let manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("plugin.json")).expect("plug wrote plugin.json"),
        )
        .expect("agy rejects a plugin whose manifest is not JSON");
        assert_eq!(
            manifest["name"], "agent-gossip",
            "agy keys a plugin by its name"
        );
        assert_eq!(
            manifest["version"],
            env!("CARGO_PKG_VERSION"),
            "agy does not list a plugin with no version, and a release changes the file"
        );
        let hooks: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("hooks.json")).expect("plug wrote hooks.json"),
        )
        .expect("agy drops a hooks file that is not JSON");
        let command = hooks["agent-gossip"]["Stop"][0]["command"]
            .as_str()
            .expect("the Stop hook carries a command");
        assert!(
            command.contains(r#"bell-check --session-pid "$PPID" --protocol antigravity"#),
            "the hook asks for the agy protocol: {command}"
        );
        assert!(
            root.join("skills/join/SKILL.md").is_file(),
            "the skills sit inside the plugin"
        );
        assert!(
            root.join("mcp_config.json").is_file(),
            "the MCP 2.0 server config sits inside the plugin"
        );
        assert!(
            root.join("rules/gossip.md").is_file(),
            "the always-on gossip rule sits inside the plugin"
        );
        assert_eq!(
            Agent::Antigravity.state(&home),
            AgentState::UpToDate,
            "a fresh plug is up to date"
        );

        std::fs::write(root.join("hooks.json"), "{}").expect("the test temp directory is writable");
        assert_eq!(
            Agent::Antigravity.state(&home),
            AgentState::OutOfDate,
            "an edited hooks.json is drift, since it carries the bell contract"
        );
        std::fs::remove_file(root.join("hooks.json")).expect("the test temp directory is writable");

        let removed =
            remove(Agent::Antigravity, &home).expect("the plugin folder is ours to delete");
        assert!(removed, "unplug reports that it acted");
        assert!(
            !root.exists(),
            "unplug removes the plugin folder once nothing else is in it"
        );
        assert_eq!(
            Agent::Antigravity.state(&home),
            AgentState::NotSetUp,
            "agy is still present but no longer set up"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    fn plugin_file_we_write(name: &str) -> &'static [u8] {
        let files = Agent::Antigravity.plugin_files();
        let found = files.iter().find(|&&(file, _)| file == name);
        found
            .map(|&(_, contents)| contents)
            .expect("the agy plugin writes this file")
    }

    /// The agy plugin folder can hold the user's own rules, MCP servers and
    /// skills. `plug` and `unplug` touch only the `gossip-*` skills and the
    /// plugin files that carry the `agent-gossip` marker, and never overwrite
    /// a manifest or hooks file that holds more.
    #[test]
    fn antigravity_plug_and_unplug_keep_the_user_files_in_the_plugin_folder() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-user-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(root.join("rules")).expect("the test temp directory is writable");
        std::fs::create_dir_all(root.join("skills/my-skill"))
            .expect("the test temp directory is writable");
        let user_files = [
            ("plugin.json", r#"{"name":"mine"}"#),
            ("hooks.json", r#"{"mine":{}}"#),
            ("rules/AGENTS.md", "be kind"),
            ("mcp_config.json", "{}"),
            ("skills/my-skill/SKILL.md", "my skill"),
        ];
        for (name, contents) in user_files {
            std::fs::write(root.join(name), contents).expect("the test temp directory is writable");
        }

        install(Agent::Antigravity, &home).expect("the temp home is writable");

        for (name, contents) in user_files {
            assert_eq!(
                std::fs::read_to_string(root.join(name)).expect("plug left the user file in place"),
                contents,
                "plug must not overwrite or delete {name}"
            );
        }
        assert!(
            root.join("skills/join/SKILL.md").is_file(),
            "the gossip skills are still installed beside the user's"
        );

        let removed = remove(Agent::Antigravity, &home).expect("the home is writable");
        assert!(removed, "unplug removed the gossip skills");
        for (name, contents) in user_files {
            assert_eq!(
                std::fs::read_to_string(root.join(name))
                    .expect("unplug left the user file in place"),
                contents,
                "unplug must not delete {name}"
            );
        }
        assert!(
            !root.join("skills/gossip-join").exists(),
            "unplug removes the gossip skills it wrote"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// A user who deletes the skills by hand leaves the Stop hook behind. It
    /// still counts as installed, so `unplug` removes it, and the folder with it.
    #[test]
    fn antigravity_unplug_removes_a_lone_stop_hook_and_the_empty_folder() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-lone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");
        std::fs::write(root.join("hooks.json"), plugin_file_we_write("hooks.json"))
            .expect("the test temp directory is writable");

        assert!(
            Agent::Antigravity.installed(&home),
            "a hooks.json that plug wrote is part of the install"
        );
        let removed = remove(Agent::Antigravity, &home).expect("the home is writable");
        assert!(removed, "unplug acts on a lone Stop hook");
        assert!(!root.exists(), "an empty plugin folder is removed");

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// Ownership goes by marker, not by exact bytes: a user who has an older
    /// `hooks.json` or `plugin.json` of ours must get the new one, or every
    /// change to the hook text would strand them. A file that names agent-gossip
    /// and holds nothing else is ours. A file with a second hook, or a key
    /// that `plug` does not write, is the user's.
    #[test]
    fn antigravity_plug_upgrades_an_older_plugin_file_and_unplug_removes_it() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");
        let older = [
            (
                "hooks.json",
                r#"{"agent-gossip":{"Stop":[{"type":"command","command":"agent-gossip bell-check --session-pid \"$PPID\" || true","timeout":30}]}}"#,
            ),
            (
                "plugin.json",
                r#"{"name":"agent-gossip","description":"An older description."}"#,
            ),
        ];
        let write_older = || {
            for (name, contents) in older {
                std::fs::write(root.join(name), contents)
                    .expect("the test temp directory is writable");
            }
        };

        write_older();
        assert_eq!(
            Agent::Antigravity.state(&home),
            AgentState::OutOfDate,
            "an older file of ours counts as installed and out of date"
        );
        install(Agent::Antigravity, &home).expect("the temp home is writable");
        for (name, _) in older {
            assert_eq!(
                std::fs::read(root.join(name)).expect("plug wrote the file"),
                plugin_file_we_write(name),
                "plug upgrades {name} to the current text"
            );
        }

        write_older();
        let removed = remove(Agent::Antigravity, &home).expect("the home is writable");
        assert!(removed, "unplug acts on an older install");
        assert!(
            !root.exists(),
            "unplug removes an older hooks.json and plugin.json of ours, and the empty folder"
        );

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn antigravity_keeps_a_plugin_file_that_holds_more_than_ours() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-more-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");
        let user_files = [
            (
                "hooks.json",
                r#"{"agent-gossip":{"Stop":[]},"mine":{"Stop":[]}}"#,
            ),
            (
                "plugin.json",
                r#"{"name":"agent-gossip","description":"mine","suggestedPrompts":["hi"]}"#,
            ),
        ];
        for (name, contents) in user_files {
            std::fs::write(root.join(name), contents).expect("the test temp directory is writable");
        }

        install(Agent::Antigravity, &home).expect("the temp home is writable");
        remove(Agent::Antigravity, &home).expect("the home is writable");

        for (name, contents) in user_files {
            assert_eq!(
                std::fs::read_to_string(root.join(name)).expect("the user file is still there"),
                contents,
                "{name} holds more than plug writes, so plug and unplug leave it"
            );
        }

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// A plugin file that is a symlink is the user's, even when its target
    /// looks like ours: `plug` must not write through it and `unplug` must not
    /// delete it, or the user's own link is replaced by a regular file.
    #[cfg(unix)]
    #[test]
    fn antigravity_leaves_a_symlink_to_an_owned_looking_file_alone() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-link-ours-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");
        let elsewhere = home.join("dotfiles");
        std::fs::create_dir_all(&elsewhere).expect("the test temp directory is writable");
        for (name, contents) in Agent::Antigravity.plugin_files() {
            let target = elsewhere.join(name);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).expect("the test temp directory is writable");
            }
            std::fs::write(&target, contents).expect("the test temp directory is writable");
            let link = root.join(name);
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).expect("the test temp directory is writable");
            }
            symlink(&target, &link).expect("the test temp directory is writable");
        }

        install(Agent::Antigravity, &home).expect("the temp home is writable");
        remove(Agent::Antigravity, &home).expect("the home is writable");

        for (name, contents) in Agent::Antigravity.plugin_files() {
            let link = root.join(name);
            assert!(
                link.is_symlink(),
                "{name} is the user's symlink, so plug and unplug keep it a symlink"
            );
            assert_eq!(
                std::fs::read(elsewhere.join(name))
                    .expect("plug and unplug leave the link target on disk"),
                contents,
                "{name}: nothing is written through the link"
            );
        }

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// A symlink whose target is missing reports as absent to `exists`, so a
    /// plain write would fail on it. It is the user's file: `plug` reports it
    /// like any other foreign file and does not fail.
    #[cfg(unix)]
    #[test]
    fn antigravity_reports_a_broken_symlink_as_a_foreign_file() {
        let home = std::env::temp_dir().join(format!(
            "agent-gossip-agy-link-broken-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");
        for (name, _) in Agent::Antigravity.plugin_files() {
            let link = root.join(name);
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).expect("the test temp directory is writable");
            }
            symlink(home.join("missing").join(name), &link)
                .expect("the test temp directory is writable");
        }

        install(Agent::Antigravity, &home).expect("plug warns about a foreign file and goes on");

        let names: Vec<&str> = Agent::Antigravity
            .plugin_files()
            .iter()
            .map(|&(name, _)| name)
            .collect();
        assert_eq!(
            Agent::Antigravity.foreign_plugin_files(&home),
            names,
            "every broken symlink is reported as a foreign file"
        );
        for name in names {
            assert!(
                root.join(name).is_symlink(),
                "{name} is still the user's symlink"
            );
        }

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// The marker is the whole shape of the hook, not only the name: a user who
    /// adds a `PreToolUse` hook, a second `Stop` handler, or a `Stop` handler
    /// that runs something else under the `agent-gossip` key has edited the
    /// file, and the next `plug` must not delete that work.
    #[test]
    fn antigravity_keeps_a_hooks_file_whose_agent_gossip_entry_holds_more() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-agy-shape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli"))
            .expect("the test temp directory is writable");
        let root = home.join(".gemini/config/plugins/agent-gossip");
        std::fs::create_dir_all(&root).expect("the test temp directory is writable");
        let bell = r#"{"type":"command","command":"agent-gossip bell-check --session-pid \"$PPID\"","timeout":15}"#;
        let user_hooks = [
            format!(r#"{{"agent-gossip":{{"Stop":[{bell}],"PreToolUse":[{bell}]}}}}"#),
            format!(r#"{{"agent-gossip":{{"Stop":[{bell},{bell}]}}}}"#),
            r#"{"agent-gossip":{"Stop":[{"type":"command","command":"my-own-script"}]}}"#
                .to_owned(),
        ];
        for contents in user_hooks {
            std::fs::write(root.join("hooks.json"), &contents)
                .expect("the test temp directory is writable");
            install(Agent::Antigravity, &home).expect("the temp home is writable");
            remove(Agent::Antigravity, &home).expect("the home is writable");
            assert_eq!(
                std::fs::read_to_string(root.join("hooks.json"))
                    .expect("the user file is still there"),
                contents,
                "plug and unplug must leave a hooks.json that holds more than the one bell hook"
            );
        }

        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }
}
