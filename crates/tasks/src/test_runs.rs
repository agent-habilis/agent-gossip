use crate::selection::Selection;

pub(crate) const ADVERSARIAL: &str = "adversarial";

/// The `cargo test` runs of a selection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TestRuns<'selection> {
    /// The run of the workspace, with its `--test` filters. No filter runs each test.
    pub(crate) workspace: Option<Vec<&'selection str>>,
    pub(crate) adversarial: bool,
    pub(crate) tasks: bool,
}

impl<'selection> TestRuns<'selection> {
    pub(crate) fn of(selection: &'selection Selection) -> Self {
        match selection {
            Selection::Everything => Self {
                workspace: Some(Vec::new()),
                adversarial: true,
                tasks: true,
            },
            Selection::Nothing => Self {
                workspace: None,
                adversarial: false,
                tasks: false,
            },
            Selection::TestTargets(names) => {
                let others = names.iter().filter(|name| *name != ADVERSARIAL);
                // `--test` narrows the run and keeps `--workspace`, so that cargo resolves the
                // features of a full run and builds nothing again.
                let only: Vec<&str> = others.flat_map(|name| ["--test", name]).collect();
                Self {
                    workspace: (!only.is_empty()).then_some(only),
                    adversarial: names.iter().any(|name| name == ADVERSARIAL),
                    tasks: false,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TestRuns;
    use crate::selection::Selection;

    fn targets(names: &[&str]) -> Selection {
        Selection::TestTargets(names.iter().map(|name| (*name).to_owned()).collect())
    }

    #[test]
    fn everything_runs_each_of_the_3_runs_with_no_filter() {
        let expected = TestRuns {
            workspace: Some(Vec::new()),
            adversarial: true,
            tasks: true,
        };
        assert_eq!(
            TestRuns::of(&Selection::Everything),
            expected,
            "the gate leaves no run out"
        );
    }

    #[test]
    fn the_adversarial_target_runs_in_its_own_run_only() {
        let selection = targets(&["adversarial"]);
        let expected = TestRuns {
            workspace: None,
            adversarial: true,
            tasks: false,
        };
        assert_eq!(
            TestRuns::of(&selection),
            expected,
            "no run of the workspace"
        );
    }

    #[test]
    fn the_adversarial_target_beside_others_is_split_off() {
        let selection = targets(&["adversarial", "blob", "task"]);
        let expected = TestRuns {
            workspace: Some(vec!["--test", "blob", "--test", "task"]),
            adversarial: true,
            tasks: false,
        };
        assert_eq!(TestRuns::of(&selection), expected, "2 runs");
    }
}
