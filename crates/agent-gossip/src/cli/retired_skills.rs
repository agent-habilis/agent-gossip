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
        .map(|dir| {
            std::fs::remove_dir_all(&dir)
                .with_context(|| format!("cannot delete the retired skill {}", dir.display()))?;
            Ok(dir)
        })
        .collect()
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
}
