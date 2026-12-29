/// The files that no step of the gate reads.
const UNREAD_FILES: &[&str] = &["AGENTS.md", "CHANGELOG.md", "CLAUDE.md"];
const UNREAD_DIR: &str = ".changeset/";
/// A `.rs` file directly in this folder is one test target, and no other file includes it.
const TEST_DIR: &str = "crates/agent-gossip/tests/";

/// What a diff asks `--changed` to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    /// No file that a step reads changed.
    Nothing,
    /// Only integration test files changed: their test targets, sorted by name.
    TestTargets(Vec<String>),
    /// Every step.
    Everything,
}

impl Selection {
    /// Map the changed paths (relative to the repository root, `/`-separated) to a selection.
    /// `exists` says whether a path is still a file. `sources` is the text of every Rust file of
    /// the crates: a file that one of them names is an input of it, whatever this list says.
    pub(crate) fn of(changed: &[String], exists: impl Fn(&str) -> bool, sources: &str) -> Self {
        let mut targets = Vec::new();
        for path in changed {
            if names(sources, path) {
                return Self::Everything;
            }
            if UNREAD_FILES.contains(&path.as_str()) || path.starts_with(UNREAD_DIR) {
                continue;
            }
            match test_target(path) {
                Some(name) if exists(path) => targets.push(name.to_owned()),
                Some(_) | None => return Self::Everything,
            }
        }
        if targets.is_empty() {
            return Self::Nothing;
        }
        targets.sort();
        Self::TestTargets(targets)
    }
}

/// Whether a string of `sources` ends in the file name of `path`, as in
/// `include_str!("../../CHANGELOG.md")` or `root.join("CHANGELOG.md")`.
fn names(sources: &str, path: &str) -> bool {
    if path.starts_with(UNREAD_DIR) {
        return sources.contains(UNREAD_DIR.trim_end_matches('/'));
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    sources.contains(&format!("\"{name}\"")) || sources.contains(&format!("/{name}\""))
}

fn test_target(path: &str) -> Option<&str> {
    let name = path.strip_prefix(TEST_DIR)?.strip_suffix(".rs")?;
    (!name.contains('/')).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::Selection;

    fn of(paths: &[&str]) -> Selection {
        let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
        Selection::of(&paths, |_| true, "")
    }

    fn targets(names: &[&str]) -> Selection {
        Selection::TestTargets(names.iter().map(|name| (*name).to_owned()).collect())
    }

    #[test]
    fn a_path_that_no_rule_knows_selects_everything() {
        for path in [
            "crates/agent-gossip/src/lib.rs",
            "crates/agent-gossip/build.rs",
            "crates/agent-gossip/tests/fixtures/retired-skills/gossip-msg/SKILL.md",
            "crates/agent-gossip-test-fixtures/src/node.rs",
            "crates/tasks/src/ci.rs",
            "docs/manual.txt",
            "README.md",
            "plugins/agy/rules/a.md",
            "Cargo.lock",
            "a/new/folder.txt",
        ] {
            assert_eq!(
                of(&[path]),
                Selection::Everything,
                "{path} narrowed the run"
            );
        }
    }

    #[test]
    fn a_test_file_selects_its_target_only() {
        assert_eq!(
            of(&[
                "crates/agent-gossip/tests/task.rs",
                "crates/agent-gossip/tests/blob.rs",
                "CHANGELOG.md",
            ]),
            targets(&["blob", "task"]),
            "the change log is no input, so only the 2 test files count"
        );
    }

    #[test]
    fn a_test_file_beside_a_source_file_selects_everything() {
        assert_eq!(
            of(&[
                "crates/agent-gossip/tests/task.rs",
                "crates/agent-gossip/src/lib.rs",
            ]),
            Selection::Everything,
            "a source file reaches every test binary"
        );
    }

    #[test]
    fn a_removed_test_file_selects_everything() {
        let paths = ["crates/agent-gossip/tests/gone.rs".to_owned()];
        assert_eq!(
            Selection::of(&paths, |_| false, ""),
            Selection::Everything,
            "cargo refuses `--test` for a target with no file"
        );
    }

    #[test]
    fn a_file_that_a_crate_source_names_selects_everything() {
        let sources = "const LOG: &str = include_str!(\n    \"../../../CHANGELOG.md\"\n);\n\
            root.join(\"tests\").join(\"task.rs\"); read_dir(root.join(\".changeset\"));";
        for path in [
            "CHANGELOG.md",
            ".changeset/a-change.md",
            "crates/agent-gossip/tests/task.rs",
        ] {
            let paths = [path.to_owned()];
            assert_eq!(
                Selection::of(&paths, |_| true, sources),
                Selection::Everything,
                "{path} is an input of the source that names it"
            );
        }
    }

    #[test]
    fn a_name_that_only_ends_like_the_file_is_no_read() {
        let paths = ["crates/agent-gossip/tests/task.rs".to_owned()];
        assert_eq!(
            Selection::of(&paths, |_| true, "include_str!(\"cli_task.rs\")"),
            targets(&["task"]),
            "cli_task.rs is another file"
        );
    }

    #[test]
    fn files_that_no_step_reads_select_nothing() {
        assert_eq!(
            of(&[
                "CHANGELOG.md",
                "CLAUDE.md",
                "AGENTS.md",
                ".changeset/a-change.md",
            ]),
            Selection::Nothing,
            "no step of the gate reads these"
        );
        assert_eq!(of(&[]), Selection::Nothing, "a clean tree has no diff");
    }
}
