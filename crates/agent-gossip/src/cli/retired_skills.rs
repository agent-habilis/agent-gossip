use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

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
const SKILL_ROOTS: &[&str] = &[
    ".claude/skills",
    ".pi/agent/skills",
    ".codex/skills",
    ".cursor/skills",
    ".config/opencode/skills",
];

/// The Claude Code plugin folder of an older `plug`, before it was renamed to
/// `gossip`: both would load, and the old one carries the CLI skills.
const RETIRED_CLAUDE_CODE_PLUGIN: &str = ".claude/skills/agent-gossip";

/// Deletes every retired skill folder under `home`, one result per folder it
/// found: the folder deleted, or why it could not be. Only the named folders
/// go, so a user's own skills beside them stay, and one failure does not keep
/// the others.
pub(crate) fn remove(home: &Path) -> Vec<Result<PathBuf>> {
    retired_dirs(home)
        .filter(|dir| dir.is_dir())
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

/// Every retired skill folder is ours by its path; the old plugin folder only
/// by its manifest.
fn is_ours(home: &Path, dir: &Path) -> bool {
    *dir != home.join(RETIRED_CLAUDE_CODE_PLUGIN) || is_old_plug_plugin(dir)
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

fn retired_dirs(home: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    SKILL_ROOTS
        .iter()
        .flat_map(move |root| {
            RETIRED_SKILL_DIRS
                .iter()
                .map(move |name| home.join(root).join(name))
        })
        .chain(std::iter::once(home.join(RETIRED_CLAUDE_CODE_PLUGIN)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    #[test]
    fn only_the_retired_skills_are_deleted_and_a_second_run_finds_none() {
        let home =
            std::env::temp_dir().join(format!("agent-gossip-retired-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for dir in [
            ".pi/agent/skills/gossip-join",
            ".pi/agent/skills/gossip-topology",
            ".claude/skills/gossip-msg",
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

        let outcomes: anyhow::Result<Vec<_>> = super::remove(&home).into_iter().collect();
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
            super::remove(&home).is_empty(),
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
        std::fs::create_dir_all(&target).expect("the test temp directory is writable");
        std::fs::write(target.join("SKILL.md"), "mine")
            .expect("the test temp directory is writable");
        std::fs::create_dir_all(home.join(".claude/skills"))
            .expect("the test temp directory is writable");
        let link = home.join(".claude/skills/gossip-msg");
        symlink(&target, &link).expect("the test temp directory is writable");

        let outcomes: anyhow::Result<Vec<_>> = super::remove(&home).into_iter().collect();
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

        let removed = super::remove(&home);
        let kept = manifest.is_dir();
        let _ = std::fs::remove_dir_all(&home);
        assert!(
            removed.is_empty(),
            "no folder of ours was there: {removed:?}"
        );
        assert!(kept, "a plugin named by another manifest is the user's");
    }
}
