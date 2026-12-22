use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::agent::Agent;

/// The markdown skills an older `plug` wrote, which told an agent to drive the
/// CLI. Left in place they compete with the MCP tools, and the agent follows
/// whichever it reads first, so `plug`, `plug --sync` and `unplug` delete them.
const RETIRED_SKILL_DIRS: &[&str] = &[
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

/// Where an older `plug` wrote those skills, one root per agent.
const SKILL_ROOTS: &[(&str, Agent)] = &[
    (".claude/skills", Agent::ClaudeCode),
    (".pi/agent/skills", Agent::Pi),
    (".codex/skills", Agent::Codex),
    (".cursor/skills", Agent::Cursor),
    (".config/opencode/skills", Agent::OpenCode),
];

/// The Claude Code plugin folder of an older `plug`, before it was renamed to
/// `gossip`: both would load, and the old one carries the CLI skills.
const RETIRED_CLAUDE_CODE_PLUGIN: &str = ".claude/skills/agent-gossip";

/// Deletes the retired skill folders of one agent under `home`, one result per
/// folder it found: the folder deleted, or why it could not be. Only folders of
/// ours go, so a user's own skills beside them stay, and one failure does not
/// keep the others.
pub(crate) fn remove_of(home: &Path, agent: Agent) -> Vec<Result<PathBuf>> {
    let dirs = retired_dirs(home)
        .filter(|(owner, _)| *owner == agent)
        .map(|(_, dir)| dir);
    remove_dirs(home, dirs)
}

/// The agents that hold a retired folder of ours, each once, in the order of
/// [`Agent::ALL`]. Only a folder that exists is read, so a machine with none
/// costs one `stat` per retired path.
pub(crate) fn agents(home: &Path) -> Vec<Agent> {
    let holds = |agent: Agent| {
        retired_dirs(home).any(|(owner, dir)| owner == agent && dir.is_dir() && is_ours(home, &dir))
    };
    Agent::ALL
        .into_iter()
        .filter(|agent| holds(*agent))
        .collect()
}

fn remove_dirs(home: &Path, dirs: impl Iterator<Item = PathBuf>) -> Vec<Result<PathBuf>> {
    dirs.filter(|dir| dir.is_dir())
        .filter(|dir| is_ours(home, dir))
        .map(|dir| {
            // A linked skill (a dotfiles repo) loses its link; its target is the user's.
            // `remove_dir_all` cannot take a link: it fails with `ENOTDIR`.
            let linked = dir.symlink_metadata().is_ok_and(|meta| meta.is_symlink());
            let removed = if linked {
                std::fs::remove_file(&dir)
            } else {
                std::fs::remove_dir_all(&dir)
            };
            removed
                .with_context(|| format!("cannot delete the retired skill {}", dir.display()))?;
            Ok(dir)
        })
        .collect()
}

/// The old plugin folder is ours by its manifest, a skill folder by its
/// `SKILL.md`: a user's own folder under one of these names stays.
fn is_ours(home: &Path, dir: &Path) -> bool {
    if *dir == home.join(RETIRED_CLAUDE_CODE_PLUGIN) {
        is_old_plug_plugin(dir)
    } else {
        is_rendered_skill(dir)
    }
}

/// Whether the `SKILL.md` in `dir` is one the old skill renderer wrote. Every
/// one it wrote names its own folder in the renderer's `when_to_use` wording
/// and runs the CLI on a line of its own; a skill a user wrote under the same
/// name has no reason to carry both.
fn is_rendered_skill(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(dir.join("SKILL.md")) else {
        return false;
    };
    let trigger = format!("when_to_use: The user invokes the {name} command");
    let names_itself = text.lines().any(|line| line.starts_with(&trigger));
    let runs_the_cli = text.lines().any(|line| line.starts_with("agent-gossip "));
    names_itself && runs_the_cli
}

/// Whether the folder at the old plugin path is the plugin an older `plug`
/// wrote, by the `name` in its manifest: a user's own plugin there stays.
fn is_old_plug_plugin(dir: &Path) -> bool {
    let Ok(bytes) = std::fs::read(dir.join(".claude-plugin/plugin.json")) else {
        return false;
    };
    let manifest: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
    let name = manifest
        .as_ref()
        .and_then(|manifest| manifest.get("name")?.as_str());
    name.is_some_and(|name| name == "agent-gossip" || name == "gossip")
}

/// Each retired folder under `home`, with the agent whose root holds it.
fn retired_dirs(home: &Path) -> impl Iterator<Item = (Agent, PathBuf)> + '_ {
    SKILL_ROOTS
        .iter()
        .flat_map(move |(root, agent)| {
            RETIRED_SKILL_DIRS
                .iter()
                .map(move |name| (*agent, home.join(root).join(name)))
        })
        .chain(std::iter::once((
            Agent::ClaudeCode,
            home.join(RETIRED_CLAUDE_CODE_PLUGIN),
        )))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use include_dir::{Dir, include_dir};

    use crate::cli::agent::Agent;

    /// The head of each `SKILL.md` the old renderer wrote, up to its first CLI
    /// call, as `plug` 0.20.0 installed it.
    static RENDERED: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/tests/fixtures/retired-skills");

    /// The retired folders of every agent, as `unplug` with no agent named removes them.
    fn remove_all(home: &Path) -> Vec<anyhow::Result<std::path::PathBuf>> {
        Agent::ALL
            .into_iter()
            .flat_map(|agent| super::remove_of(home, agent))
            .collect()
    }

    fn plant_rendered(dir: &Path) {
        let name = dir
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .expect("a planted skill folder has a UTF-8 name");
        let skill = RENDERED
            .get_file(format!("{name}/SKILL.md"))
            .expect("every retired skill has a rendered fixture");
        std::fs::create_dir_all(dir).expect("the test temp directory is writable");
        std::fs::write(dir.join("SKILL.md"), skill.contents())
            .expect("the test temp directory is writable");
    }

    fn fixture_name<'dir>(dir: &'dir Dir<'_>) -> Option<&'dir str> {
        dir.path().to_str()
    }

    #[test]
    fn every_rendered_skill_is_ours() {
        let mut fixtures: Vec<&str> = RENDERED.dirs().filter_map(fixture_name).collect();
        fixtures.sort_unstable();
        assert_eq!(
            fixtures,
            super::RETIRED_SKILL_DIRS,
            "one rendered fixture per retired name"
        );
        let home =
            std::env::temp_dir().join(format!("agent-gossip-rendered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let not_ours: Vec<&str> = super::RETIRED_SKILL_DIRS
            .iter()
            .copied()
            .filter(|name| {
                let dir = home.join(name);
                plant_rendered(&dir);
                !super::is_rendered_skill(&dir)
            })
            .collect();
        let _ = std::fs::remove_dir_all(&home);
        assert!(not_ours.is_empty(), "rendered but not ours: {not_ours:?}");
    }

    #[test]
    fn each_agent_owns_the_retired_skills_under_its_own_root() {
        let home = std::env::temp_dir().join(format!(
            "agent-gossip-retired-agents-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        plant_rendered(&home.join(".claude/skills/gossip-join"));
        plant_rendered(&home.join(".codex/skills/gossip-msg"));
        std::fs::create_dir_all(home.join(".cursor/skills/gossip-ping"))
            .expect("the test temp directory is writable");

        let holding = super::agents(&home);
        let removed: anyhow::Result<Vec<_>> =
            super::remove_of(&home, Agent::Codex).into_iter().collect();
        let claude_kept = home.join(".claude/skills/gossip-join").is_dir();
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(
            holding,
            [Agent::ClaudeCode, Agent::Codex],
            "a cursor folder the renderer did not write names no agent"
        );
        assert_eq!(
            removed.expect("the codex skill is deletable"),
            [home.join(".codex/skills/gossip-msg")],
            "only the named agent's skills go"
        );
        assert!(
            claude_kept,
            "another agent's skills wait for its own install"
        );
    }

    #[test]
    fn a_user_skill_under_a_retired_name_stays() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-retired-user-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let skills = home.join(".claude/skills");
        let own = [
            (
                "gossip-join",
                "---\nname: gossip-join\n---\n\n```bash\nagent-gossip join --gossip mine\n```\n",
            ),
            (
                "gossip-msg",
                "---\nname: gossip-msg\nwhen_to_use: The user invokes the gossip-msg command.\n---\n\nSay hello.\n",
            ),
            (
                "gossip-ping",
                "---\nwhen_to_use: The user invokes the gossip-join command.\n---\nagent-gossip ping\n",
            ),
        ];
        for (name, text) in own {
            let dir = skills.join(name);
            std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
            std::fs::write(dir.join("SKILL.md"), text)
                .expect("the test temp directory is writable");
        }
        std::fs::create_dir_all(skills.join("gossip-task"))
            .expect("the test temp directory is writable");

        let removed = remove_all(&home);
        let kept: Vec<bool> = ["gossip-join", "gossip-msg", "gossip-ping", "gossip-task"]
            .map(|name| skills.join(name).is_dir())
            .to_vec();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            removed.is_empty(),
            "no folder of ours was there: {removed:?}"
        );
        assert_eq!(
            kept, [true; 4],
            "a skill the renderer did not write is the user's"
        );
    }

    #[test]
    fn only_the_retired_skills_are_deleted_and_a_second_run_finds_none() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-retired-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for dir in [
            ".pi/agent/skills/gossip-join",
            ".pi/agent/skills/gossip-topology",
            ".claude/skills/gossip-msg",
        ] {
            plant_rendered(&home.join(dir));
        }
        for dir in [
            ".claude/skills/agent-gossip/hooks",
            ".pi/agent/skills/my-own-skill",
            ".claude/skills/gossip",
        ] {
            std::fs::create_dir_all(home.join(dir)).expect("the test temp directory is writable");
        }
        std::fs::create_dir_all(home.join(".claude/skills/agent-gossip/.claude-plugin"))
            .expect("the test temp directory is writable");
        std::fs::write(
            home.join(".claude/skills/agent-gossip/.claude-plugin/plugin.json"),
            br#"{"name":"agent-gossip"}"#,
        )
        .expect("the test temp directory is writable");

        let outcomes: anyhow::Result<Vec<_>> = remove_all(&home).into_iter().collect();
        let mut removed = outcomes.expect("the planted folders are deletable");
        removed.sort();
        let expected = [
            ".claude/skills/agent-gossip",
            ".claude/skills/gossip-msg",
            ".pi/agent/skills/gossip-join",
            ".pi/agent/skills/gossip-topology",
        ]
        .map(|dir| home.join(dir));
        assert_eq!(removed, expected, "exactly the planted retired folders go");
        assert!(
            home.join(".pi/agent/skills/my-own-skill").is_dir(),
            "a user's own skill beside the retired ones stays"
        );
        assert!(
            home.join(".claude/skills/gossip").is_dir(),
            "the current Claude Code plugin is not a retired skill"
        );
        assert!(
            remove_all(&home).is_empty(),
            "a second run has nothing to do"
        );
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn a_linked_retired_skill_loses_its_link_and_keeps_its_target() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-retired-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let target = home.join("dotfiles/gossip-msg");
        plant_rendered(&target);
        std::fs::create_dir_all(home.join(".claude/skills"))
            .expect("the test temp directory is writable");
        let link = home.join(".claude/skills/gossip-msg");
        symlink(&target, &link).expect("the test temp directory is writable");

        let outcomes: anyhow::Result<Vec<_>> = remove_all(&home).into_iter().collect();
        let removed = outcomes.expect("a link is removed, not failed with ENOTDIR");
        let link_left = link.symlink_metadata().is_ok();
        let target_kept = target.join("SKILL.md").is_file();
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(removed, [link], "the link goes");
        assert!(!link_left, "nothing is left at the retired path");
        assert!(target_kept, "the folder the link named is the user's");
    }

    #[test]
    fn a_user_plugin_at_the_old_plugin_path_stays() {
        let home = std::env::temp_dir().join(format!(
            "agent-gossip-retired-foreign-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let manifest = home.join(".claude/skills/agent-gossip/.claude-plugin");
        std::fs::create_dir_all(&manifest).expect("the test temp directory is writable");
        std::fs::write(manifest.join("plugin.json"), br#"{"name":"someone-else"}"#)
            .expect("the test temp directory is writable");

        let removed = remove_all(&home);
        let kept = manifest.is_dir();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            removed.is_empty(),
            "no folder of ours was there: {removed:?}"
        );
        assert!(kept, "a plugin named by another manifest is the user's");
    }
}
