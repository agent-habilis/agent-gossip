//! The covers of a Kani run that no execution reaches.
//!
//! Kani 0.69 exits 0 when a `kani::cover!` is unsatisfiable or unreachable, so a harness whose
//! assumptions leave no execution passes. The run prints each check as a block: a `Check N: <name>`
//! line whose name holds `.cover.` for a cover, then its `Status:` and `Description:` lines. CBMC's own
//! line `SAT checker: instance is UNSATISFIABLE` is printed on every success and is not a check.

use std::collections::BTreeMap;

/// The start of the line with which Kani says that the contract of a harness checks nothing.
const VACUOUS: &str = "Vacuous harness: ";

/// The start of the line that ends the result of a harness.
const VERDICT: &str = "VERIFICATION:- ";

/// The start of the line with which a harness starts.
const CHECKING: &str = "Checking harness ";

/// The line above the result of a harness in the terse format. The full format has `RESULTS:` there.
const TERSE_RESULT: &str = "VERIFICATION RESULT:";

/// The name of the thread of a run whose lines name none.
const ONLY_THREAD: &str = "";

/// A cover that a run did not reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VacuousCover {
    /// The harness that holds the cover, as its path.
    pub(crate) harness: String,
    /// What the cover says it witnesses.
    pub(crate) description: String,
    /// What failed: `UNSATISFIABLE`, `UNREACHABLE`, `UNSATISFIED`, `NO COVER`, `NO SUMMARY`, `MISCOUNTED`, `NO COMPLETE LINE`,
    /// `UNKNOWN LINE`, `VACUOUS`, `FAILED`, `RESTARTED`, `NOT FINISHED` or `NOT ALL RUN`.
    pub(crate) status: String,
}

impl VacuousCover {
    /// The covers of `output` that fail the guard: one whose status is not `SATISFIED` (`UNSATISFIABLE`, `UNREACHABLE`, or a status that a later Kani adds), and a harness
    /// whose covers were not all read and satisfied. A harness that prints cover checks must print the
    /// summary `** X of Y cover properties satisfied` with `X == Y` and `Y` cover checks above it, so a
    /// change in the format of the output fails the guard instead of passing it. `command` is the
    /// task that ran the harnesses. The hint of a finding goes through it, so that a repeated harness gets the
    /// flags of the task.
    pub(crate) fn in_output(output: &str, command: &str) -> Vec<Self> {
        if output.lines().any(is_terse) {
            return Self::in_terse_output(output, command);
        }
        let mut found = Vec::new();
        let mut harness = String::new();
        let mut harnesses = 0_usize;
        let mut run_counts: Option<RunCounts> = None;
        let mut blocks = Blocks::default();
        let mut in_cover = false;
        let mut cover_status: Option<&str> = None;
        for line in output.lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix(CHECKING) {
                Self::close(&harness, &blocks, &mut found);
                name.trim_end_matches("...").clone_into(&mut harness);
                harnesses += 1;
                blocks = Blocks::default();
                in_cover = false;
                cover_status = None;
            } else if let Some(check) = line
                .strip_prefix("Check ")
                .and_then(|rest| rest.split_once(": "))
                .map(|(_, check)| check)
            {
                in_cover = check.contains(".cover.");
                cover_status = None;
                blocks.read += usize::from(in_cover);
            } else if let Some(status) = line.strip_prefix("- Status: ") {
                cover_status = in_cover.then_some(status);
                blocks.satisfied += usize::from(in_cover && status == "SATISFIED");
            } else if let Some(description) = line.strip_prefix("- Description: ")
                && let Some(status) = cover_status
                && status != "SATISFIED"
            {
                blocks.reported += 1;
                found.push(Self {
                    harness: harness.clone(),
                    description: description.trim_matches('"').to_owned(),
                    status: status.to_owned(),
                });
            } else if let Some(reason) = line.strip_prefix(VACUOUS) {
                found.push(Self {
                    harness: harness.clone(),
                    description: reason.to_owned(),
                    status: "VACUOUS".to_owned(),
                });
            } else if let Some(summary) = cover_summary(line) {
                blocks.summary = Some(summary);
            } else if let Some(verdict) = line.strip_prefix(VERDICT) {
                blocks.finished = true;
                found.extend(Self::of_verdict(&harness, verdict));
            } else if let Some(counts) = RunCounts::of(line) {
                run_counts = Some(counts);
            }
        }
        Self::close(&harness, &blocks, &mut found);
        Self::check_counts(run_counts.as_ref(), harnesses, &mut found);
        found
    }

    /// The covers of a run in the terse format, the only one that Kani prints with `--jobs`. Each worker thread runs
    /// one harness at a time, and each of its lines starts with `Thread N: `, which a run of 1 thread leaves out:
    /// `Checking harness <name>...`, then the
    /// result, which ends with `VERIFICATION:- `. The result names no cover, only the summary `** X of Y cover
    /// properties satisfied`, and has no summary at all for a harness with no cover. A result of a thread that
    /// started no harness fails the guard as a change of format.
    fn in_terse_output(output: &str, command: &str) -> Vec<Self> {
        let mut found = Vec::new();
        let mut running: BTreeMap<&str, Running> = BTreeMap::new();
        let mut harnesses = 0_usize;
        let mut run_counts: Option<RunCounts> = None;
        let format_change = |description: String, status: &str| Self {
            harness: String::new(),
            description,
            status: status.to_owned(),
        };
        for line in output.lines() {
            let of_only_thread = || {
                let is_of_harness = running.contains_key(ONLY_THREAD) || line.starts_with(CHECKING);
                is_of_harness.then(|| (ONLY_THREAD, line.trim()))
            };
            let Some((thread, rest)) = thread_line(line).or_else(of_only_thread) else {
                run_counts = RunCounts::of(line.trim()).or(run_counts);
                continue;
            };
            match TerseLine::of(rest) {
                TerseLine::Start(name) => {
                    let started = Running {
                        harness: name.to_owned(),
                        summary: None,
                    };
                    let displaced = running.insert(thread, started);
                    found.extend(displaced.map(|harness| harness.displaced_from(thread)));
                    harnesses += 1;
                }
                TerseLine::Covers(satisfied, total) => {
                    let harness = running.entry(thread);
                    harness.and_modify(|harness| harness.summary = Some((satisfied, total)));
                }
                TerseLine::End(verdict) => match running.remove(thread) {
                    Some(harness) => found.extend(harness.findings(verdict, command)),
                    None => found.push(format_change(
                        format!("thread {thread} printed a result and started no harness"),
                        "MISCOUNTED",
                    )),
                },
                TerseLine::Vacuous(reason) => {
                    let harness = running.get(thread);
                    found.push(Self {
                        harness: harness.map_or_default(|harness| harness.harness.clone()),
                        description: reason.to_owned(),
                        status: "VACUOUS".to_owned(),
                    });
                }
                TerseLine::Detail => {}
                TerseLine::Unknown => found.push(format_change(
                    format!(
                        "thread {thread} printed a line that this guard does not read: {rest:?}"
                    ),
                    "UNKNOWN LINE",
                )),
            }
        }
        for harness in running.into_values() {
            found.push(Self {
                harness: harness.harness,
                description: "the run ended before the harness printed its result".to_owned(),
                status: "NOT FINISHED".to_owned(),
            });
        }
        Self::check_counts(run_counts.as_ref(), harnesses, &mut found);
        found
    }

    /// The finding of a verdict that is no success. The exit status of Kani says it too, and the guard does not
    /// depend on it. A `should_panic` harness that panics ends with `SUCCESSFUL (encountered ...)`.
    fn of_verdict(harness: &str, verdict: &str) -> Option<Self> {
        (!verdict.starts_with("SUCCESSFUL")).then(|| Self {
            harness: harness.to_owned(),
            description: format!("the verdict of the harness is {verdict:?}"),
            status: "FAILED".to_owned(),
        })
    }

    /// The whole run must print its `Complete - ... total.` line, with as many harnesses as were read and no
    /// failure.
    fn check_counts(run_counts: Option<&RunCounts>, harnesses: usize, found: &mut Vec<Self>) {
        let whole_run = |description: String, status: &str| Self {
            harness: String::new(),
            description,
            status: status.to_owned(),
        };
        let Some(RunCounts { failures, total }) = run_counts else {
            found.push(whole_run(
                "the run printed no `Complete - ... total.` line".to_owned(),
                "NO COMPLETE LINE",
            ));
            return;
        };
        if *total != harnesses {
            found.push(whole_run(
                format!("the run says {total} harness(es) and {harnesses} were read"),
                "MISCOUNTED",
            ));
        }
        if *failures != 0 {
            found.push(whole_run(
                format!("the run says {failures} failure(s)"),
                "FAILED",
            ));
        }
    }

    /// The end of a harness: it must have at least one cover, and its cover checks must agree with its
    /// summary: as many read as it counts, and all of them satisfied.
    fn close(harness: &str, blocks: &Blocks, found: &mut Vec<Self>) {
        if harness.is_empty() {
            return;
        }
        let gap = |description: String, status: &str| Self {
            harness: harness.to_owned(),
            description,
            status: status.to_owned(),
        };
        if !blocks.finished {
            found.push(gap(
                "the harness printed no verdict".to_owned(),
                "NOT FINISHED",
            ));
        }
        match blocks.summary {
            None if blocks.read == 0 => found.push(gap(
                "the harness has no kani::cover!, so contradictory assumptions would pass it"
                    .to_owned(),
                "NO COVER",
            )),
            None => found.push(gap(
                format!(
                    "{} cover check(s) were read and no summary line",
                    blocks.read
                ),
                "NO SUMMARY",
            )),
            Some((satisfied, total)) if total != blocks.read || satisfied != blocks.satisfied => {
                found.push(gap(
                    format!(
                        "the summary counts {satisfied} of {total} and {} of {} were read satisfied",
                        blocks.satisfied, blocks.read
                    ),
                    "MISCOUNTED",
                ));
            }
            Some((satisfied, total)) if satisfied + blocks.reported != total => {
                found.push(gap(
                    format!(
                        "{satisfied} of {total} covers satisfied, and {} of the others were read whole",
                        blocks.reported
                    ),
                    "UNSATISFIED",
                ));
            }
            Some(_) => {}
        }
    }
}

/// A harness that a worker thread runs.
struct Running {
    /// The harness, as its path.
    harness: String,
    /// The cover summary that it printed, `(satisfied, total)`.
    summary: Option<(usize, usize)>,
}

impl Running {
    /// The finding when `thread` starts another harness before this one printed its result.
    fn displaced_from(self, thread: &str) -> VacuousCover {
        VacuousCover {
            harness: self.harness,
            description: format!(
                "thread {thread} started another harness before it printed the result"
            ),
            status: "RESTARTED".to_owned(),
        }
    }

    /// The findings at the end of the harness: its verdict must be a success, and its covers satisfied.
    fn findings(self, verdict: &str, command: &str) -> impl Iterator<Item = VacuousCover> {
        let failed = VacuousCover::of_verdict(&self.harness, verdict);
        failed.into_iter().chain(self.cover_finding(command))
    }

    /// The finding of the covers: the harness must have one, and all of them satisfied.
    fn cover_finding(self, command: &str) -> Option<VacuousCover> {
        let Self { harness, summary } = self;
        match summary {
            None => Some(VacuousCover {
                harness,
                description:
                    "the harness has no kani::cover!, so contradictory assumptions would pass it"
                        .to_owned(),
                status: "NO COVER".to_owned(),
            }),
            Some((satisfied, total)) if satisfied != total => Some(VacuousCover {
                description: format!(
                    "{satisfied} of {total} covers satisfied; run `{command} --output-format=regular --harness {harness}` to see which"
                ),
                harness,
                status: "UNSATISFIED".to_owned(),
            }),
            Some(_) => None,
        }
    }
}

/// What a line of a worker thread says, without its `Thread N: `.
enum TerseLine<'line> {
    /// The thread starts the harness of this name.
    Start(&'line str),
    /// The cover summary, `(satisfied, total)`.
    Covers(usize, usize),
    /// The verdict, which ends the result.
    End(&'line str),
    /// The contract of the harness checks nothing, and why.
    Vacuous(&'line str),
    /// A line that Kani 0.69 prints and that says nothing about a cover.
    Detail,
    /// Any other line: a change of format.
    Unknown,
}

impl<'line> TerseLine<'line> {
    /// The starts of the lines that are a [`TerseLine::Detail`].
    const DETAILS: [&'static str; 11] = [
        TERSE_RESULT,
        "Verification Time: ",
        "- Stub: ",
        "- Verified stub: ",
        "** WARNING: ",
        "[Kani] ",
        "Failed Checks: ",
        "File: ",
        "CBMC failed",
        "CBMC timed out",
        "CBMC appears to have run out of memory",
    ];

    fn of(rest: &'line str) -> Self {
        if let Some(name) = rest.strip_prefix(CHECKING) {
            Self::Start(name.trim_end_matches("..."))
        } else if let Some((satisfied, total)) = cover_summary(rest) {
            Self::Covers(satisfied, total)
        } else if let Some(verdict) = rest.strip_prefix(VERDICT) {
            Self::End(verdict)
        } else if let Some(reason) = rest.strip_prefix(VACUOUS) {
            Self::Vacuous(reason)
        } else if rest.is_empty()
            || is_check_summary(rest)
            || Self::DETAILS.iter().any(|detail| rest.starts_with(detail))
        {
            Self::Detail
        } else {
            Self::Unknown
        }
    }
}

/// The harness count that a call printed in its `Complete - ..., N total.` line, if it printed one.
pub(crate) fn harness_total(output: &str) -> Option<usize> {
    let mut lines = output.lines().rev();
    let counts = lines.find_map(|line| RunCounts::of(line.trim()))?;
    Some(counts.total)
}

/// Whether only the terse format prints `line`.
fn is_terse(line: &str) -> bool {
    thread_line(line).is_some() || line.trim() == TERSE_RESULT
}

/// A line of a run with `--jobs`, `Thread N: <rest>`, as the thread number and the rest.
fn thread_line(line: &str) -> Option<(&str, &str)> {
    let (thread, rest) = line.strip_prefix("Thread ")?.split_once(':')?;
    let is_number = !thread.is_empty() && thread.bytes().all(|byte| byte.is_ascii_digit());
    is_number.then(|| (thread, rest.trim()))
}

/// The summary `** X of Y cover properties satisfied`, as `(X, Y)`. Kani adds ` (N unreachable)` to it.
fn cover_summary(line: &str) -> Option<(usize, usize)> {
    let (satisfied, rest) = line.strip_prefix("** ")?.split_once(" of ")?;
    let (total, rest) = rest.split_once(' ')?;
    rest.starts_with("cover properties satisfied")
        .then_some(())?;
    Some((satisfied.parse().ok()?, total.parse().ok()?))
}

/// Whether `line` is the summary `** X of Y failed` of the checks that are no cover.
fn is_check_summary(line: &str) -> bool {
    let counts = line
        .strip_prefix("** ")
        .and_then(|rest| rest.split_once(" of "));
    let Some((_, rest)) = counts else {
        return false;
    };
    rest.split_once(' ')
        .is_some_and(|(_, verdict)| verdict.starts_with("failed"))
}

/// The counts of the line `Complete - ..., N failures, M total.`.
#[derive(Debug)]
struct RunCounts {
    /// The harnesses that failed.
    failures: usize,
    /// All harnesses of the run.
    total: usize,
}

impl RunCounts {
    fn of(line: &str) -> Option<Self> {
        let (head, total) = line.strip_prefix("Complete - ")?.rsplit_once(", ")?;
        let (_, failures) = head.rsplit_once(", ")?;
        let failures = failures.strip_suffix(" failures")?.parse().ok()?;
        let total = total.strip_suffix(" total.")?.parse().ok()?;
        Some(Self { failures, total })
    }
}

/// What one harness showed of its covers.
#[derive(Debug, Default)]
struct Blocks {
    /// The cover checks read.
    read: usize,
    /// Those read with the status `SATISFIED`.
    satisfied: usize,
    /// Those with a finding of their own, which needs their status and their description.
    reported: usize,
    /// The summary line, `(satisfied, total)`.
    summary: Option<(usize, usize)>,
    /// Whether the harness printed its verdict.
    finished: bool,
}

#[cfg(test)]
mod tests {
    use super::VacuousCover;

    const COMPLETE: &str = "Complete - 1 successfully verified harnesses, 0 failures, 1 total.\n";

    const COMMAND: &str = "cargo task kani";

    const PASSING: &str = r#"
Checking harness demo::proofs::a_harness...
Check 1: demo::proofs::a_harness.assertion.1
	 - Status: SUCCESS
	 - Description: "the sum is usable"

Check 2: demo::proofs::a_harness.cover.1
	 - Status: SATISFIED
	 - Description: "a sum that saturates"

 ** 1 of 1 cover properties satisfied

SAT checker: instance is UNSATISFIABLE
VERIFICATION:- SUCCESSFUL
Complete - 1 successfully verified harnesses, 0 failures, 1 total.
"#;

    const UNSATISFIABLE: &str = r#"
Checking harness demo::proofs::a_harness...
Check 2: demo::proofs::a_harness.cover.1
	 - Status: SATISFIED
	 - Description: "a reachable witness"

Check 3: demo::proofs::a_harness.cover.2
	 - Status: UNSATISFIABLE
	 - Description: "a witness that no input gives"

 ** 1 of 2 cover properties satisfied
VERIFICATION:- SUCCESSFUL
Complete - 1 successfully verified harnesses, 0 failures, 1 total.
"#;

    const UNREACHABLE: &str = r#"
Checking harness demo::proofs::other...
Check 4: std::time::Duration::new.assertion.1
	 - Status: UNREACHABLE
	 - Description: "attempt to divide by zero"

Check 5: demo::proofs::other.cover.1
	 - Status: UNREACHABLE
	 - Description: "code that the assumptions cut off"

 ** 0 of 1 cover properties satisfied
VERIFICATION:- SUCCESSFUL
Complete - 1 successfully verified harnesses, 0 failures, 1 total.
"#;

    #[test]
    fn a_passing_run_has_no_vacuous_cover() {
        assert_eq!(
            VacuousCover::in_output(PASSING, COMMAND),
            Vec::new(),
            "the CBMC line and satisfied covers are no finding"
        );
    }

    #[test]
    fn an_unsatisfiable_cover_is_named_with_its_harness() {
        assert_eq!(
            VacuousCover::in_output(UNSATISFIABLE, COMMAND),
            [VacuousCover {
                harness: "demo::proofs::a_harness".to_owned(),
                description: "a witness that no input gives".to_owned(),
                status: "UNSATISFIABLE".to_owned(),
            }],
            "only the unsatisfiable cover is reported"
        );
    }

    #[test]
    fn a_run_whose_cover_checks_are_not_read_fails_closed() {
        let unread = "Checking harness demo::proofs::a_harness...\n ** 2 of 2 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n";
        assert_eq!(
            statuses(unread),
            ["MISCOUNTED", "NO COMPLETE LINE"],
            "a summary of two covers with none read is a change of format"
        );
        let no_summary = "Checking harness demo::proofs::a_harness...\nCheck 1: demo::proofs::a_harness.cover.1\n\t - Status: SATISFIED\n\t - Description: \"a witness\"\nVERIFICATION:- SUCCESSFUL\n";
        assert_eq!(
            statuses(no_summary),
            ["NO SUMMARY", "NO COMPLETE LINE"],
            "a cover read with no summary is a change of format"
        );
    }

    /// The harness and the status of each finding of a run.
    fn harness_statuses(run: &str) -> Vec<(String, String)> {
        VacuousCover::in_output(run, COMMAND)
            .into_iter()
            .map(|cover| (cover.harness, cover.status))
            .collect()
    }

    fn finding(harness: &str, status: &str) -> (String, String) {
        (harness.to_owned(), status.to_owned())
    }

    /// A real run of two harnesses with one thread and the full output: the first has no cover, the second is
    /// clean.
    #[test]
    fn a_real_run_flags_the_harness_with_no_cover_and_only_it() {
        assert_eq!(
            harness_statuses(include_str!("real_run.txt")),
            [finding("proofs::no_cover", "NO COVER")],
            "a captured run of Kani 0.69 reads clean except for the harness that has no cover"
        );
    }

    /// A real run of four harnesses with `--jobs --output-format=terse`: one has an unreachable cover, one has
    /// an unsatisfiable cover, one has no cover, and one is clean. Kani exits 0 for all four.
    #[test]
    fn a_real_parallel_run_flags_each_bad_harness_and_not_the_clean_one() {
        assert_eq!(
            harness_statuses(include_str!("real_terse_run.txt")),
            [
                finding("proofs::unreachable_cover", "UNSATISFIED"),
                finding("proofs::unsatisfied", "UNSATISFIED"),
                finding("proofs::no_cover", "NO COVER"),
            ],
            "a captured parallel run of Kani 0.69 reads clean except for the three bad harnesses"
        );
    }

    #[test]
    fn a_parallel_result_from_a_thread_with_no_harness_fails_closed() {
        let run = "Thread 1: \nThread 1: VERIFICATION RESULT:\nThread 1:  ** 1 of 1 cover properties satisfied\nThread 1: VERIFICATION:- SUCCESSFUL\nComplete - 0 successfully verified harnesses, 0 failures, 0 total.\n";
        assert_eq!(
            statuses(run),
            ["MISCOUNTED"],
            "a result that no started harness owns is a change of format"
        );
    }

    #[test]
    fn a_parallel_run_that_counts_more_harnesses_than_it_shows_fails() {
        let run = "Thread 0: Checking harness demo::proofs::a_harness...\nThread 0: \nThread 0: VERIFICATION RESULT:\nThread 0:  ** 1 of 1 cover properties satisfied\nThread 0: VERIFICATION:- SUCCESSFUL\nComplete - 2 successfully verified harnesses, 0 failures, 2 total.\n";
        assert_eq!(
            statuses(run),
            ["MISCOUNTED"],
            "the run says two harnesses and one was read"
        );
    }

    #[test]
    fn a_cover_block_with_no_status_is_not_counted_satisfied() {
        let run = "Checking harness demo::proofs::a_harness...\nCheck 1: demo::proofs::a_harness.cover.1\n\t - Status: SATISFIED\n\t - Description: \"one\"\nCheck 2: demo::proofs::a_harness.cover.2\n\t - Description: \"two\"\n ** 2 of 2 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\nComplete - 1 successfully verified harnesses, 0 failures, 1 total.\n";
        assert_eq!(
            statuses(run),
            ["MISCOUNTED"],
            "a summary of two satisfied covers with one read satisfied is a change of format"
        );
    }

    /// A cover that fails and whose block has no status or no description, in a run that agrees with itself.
    #[test]
    fn a_failed_cover_is_a_finding_with_half_of_its_block() {
        for half in ["- Status: UNSATISFIABLE", "- Description: \"a witness\""] {
            let run = format!(
                "Checking harness demo::proofs::a_harness...\nCheck 1: demo::proofs::a_harness.cover.1\n\t {half}\n ** 0 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n{COMPLETE}"
            );
            assert_eq!(
                statuses(&run),
                ["UNSATISFIED"],
                "the summary alone says that no execution reaches the cover: {half}"
            );
        }
    }

    #[test]
    fn a_run_that_counts_more_harnesses_than_it_shows_fails() {
        let run = "Checking harness demo::proofs::a_harness...\nCheck 1: demo::proofs::a_harness.cover.1\n\t - Status: SATISFIED\n\t - Description: \"one\"\n ** 1 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\nComplete - 2 successfully verified harnesses, 0 failures, 2 total.\n";
        assert_eq!(
            statuses(run),
            ["MISCOUNTED"],
            "the run says two harnesses and one was read: the output has another format"
        );
    }

    #[test]
    fn an_unreachable_cover_is_found_and_an_unreachable_assertion_is_not() {
        assert_eq!(
            VacuousCover::in_output(UNREACHABLE, COMMAND),
            [VacuousCover {
                harness: "demo::proofs::other".to_owned(),
                description: "code that the assumptions cut off".to_owned(),
                status: "UNREACHABLE".to_owned(),
            }],
            "an unreachable assertion check of the standard library is not a cover"
        );
    }

    /// The statuses of the findings of a terse run.
    fn statuses(run: &str) -> Vec<String> {
        VacuousCover::in_output(run, COMMAND)
            .into_iter()
            .map(|cover| cover.status)
            .collect()
    }

    #[test]
    fn a_thread_line_that_is_neither_a_start_nor_a_result_fails_closed() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 0: A new kind of line
Thread 0: 
Thread 0:  ** 1 of 1 cover properties satisfied
Thread 0: VERIFICATION:- SUCCESSFUL
Complete - 1 successfully verified harnesses, 0 failures, 1 total.
";
        assert_eq!(
            statuses(run),
            ["UNKNOWN LINE"],
            "a new kind of thread line is a change of format, not noise"
        );
    }

    #[test]
    fn a_harness_that_never_prints_its_result_is_not_finished() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 1: Checking harness demo::proofs::b...
Thread 1: 
Thread 1:  ** 1 of 1 cover properties satisfied
Thread 1: VERIFICATION:- SUCCESSFUL
Complete - 2 successfully verified harnesses, 0 failures, 2 total.
";
        assert_eq!(
            harness_statuses(run),
            [finding("demo::proofs::a", "NOT FINISHED")],
            "the harness of thread 0 started and its result never came"
        );
    }

    #[test]
    fn a_thread_that_starts_a_second_harness_before_the_first_prints_fails() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 0: Checking harness demo::proofs::b...
Thread 0: 
Thread 0:  ** 1 of 1 cover properties satisfied
Thread 0: VERIFICATION:- SUCCESSFUL
Complete - 2 successfully verified harnesses, 0 failures, 2 total.
";
        assert_eq!(
            harness_statuses(run),
            [finding("demo::proofs::a", "RESTARTED")],
            "the first harness of the thread was displaced before its result"
        );
    }

    /// A real run of one harness with `--jobs --output-format=terse`, captured from Kani 0.69.
    #[test]
    fn a_real_single_harness_terse_run_is_clean() {
        assert_eq!(
            statuses(include_str!("real_terse_single.txt")),
            Vec::<String>::new(),
            "a captured run of one harness reads clean"
        );
    }

    /// A real run with `--jobs=1 --output-format=terse`: with 1 thread, Kani prints no `Thread N: `.
    #[test]
    fn a_real_terse_run_of_one_thread_is_clean() {
        assert_eq!(
            statuses(include_str!("real_terse_one_thread.txt")),
            Vec::<String>::new(),
            "a captured run of 2 clean harnesses reads clean"
        );
    }

    #[test]
    fn a_terse_run_of_one_thread_flags_each_bad_harness() {
        let run = "Checking harness demo::proofs::a...

VERIFICATION RESULT:
 ** 1 of 2 cover properties satisfied

VERIFICATION:- SUCCESSFUL
Verification Time: 0.1s

Checking harness demo::proofs::b...

VERIFICATION RESULT:
A new kind of line
VERIFICATION:- SUCCESSFUL
Complete - 2 successfully verified harnesses, 0 failures, 2 total.
";
        assert_eq!(
            harness_statuses(run),
            [
                finding("demo::proofs::a", "UNSATISFIED"),
                finding("", "UNKNOWN LINE"),
                finding("demo::proofs::b", "NO COVER"),
            ],
            "a run of 1 thread gets the checks of a run of many"
        );
    }

    #[test]
    fn the_hint_of_a_finding_repeats_the_harness_through_the_task() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 0: 
Thread 0:  ** 1 of 2 cover properties satisfied
Thread 0: VERIFICATION:- SUCCESSFUL
Complete - 1 successfully verified harnesses, 0 failures, 1 total.
";
        let found = VacuousCover::in_output(run, "cargo task kani");
        assert_eq!(
            found.first().map(|cover| cover.description.as_str()),
            Some(
                "1 of 2 covers satisfied; run `cargo task kani --output-format=regular --harness demo::proofs::a` to see which"
            ),
            "the hint can be run as it stands"
        );
    }

    /// Two threads that print at the same time: each line belongs to the harness of its own thread.
    #[test]
    fn the_lines_of_two_threads_that_mix_stay_with_their_harness() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 1: Checking harness demo::proofs::b...
Thread 0: VERIFICATION RESULT:
Thread 1: VERIFICATION RESULT:
Thread 1:  ** 2 of 2 cover properties satisfied
Thread 0:  ** 1 of 2 cover properties satisfied
Thread 1: VERIFICATION:- SUCCESSFUL
Thread 0: VERIFICATION:- SUCCESSFUL
Complete - 2 successfully verified harnesses, 0 failures, 2 total.
";
        assert_eq!(
            harness_statuses(run),
            [finding("demo::proofs::a", "UNSATISFIED")],
            "the summary of a thread is the summary of the harness that it runs"
        );
    }

    #[test]
    fn a_cover_summary_with_an_unreachable_count_is_read() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 0:  ** 1 of 2 cover properties satisfied (1 unreachable)
Thread 0: VERIFICATION:- SUCCESSFUL
Complete - 1 successfully verified harnesses, 0 failures, 1 total.
";
        assert_eq!(
            statuses(run),
            ["UNSATISFIED"],
            "the harness has 2 covers, so it is not a harness with no cover"
        );
    }

    #[test]
    fn the_lines_of_a_failed_harness_are_known() {
        let run = "Thread 0: Checking harness demo::proofs::a...
Thread 0: 
Thread 0: VERIFICATION RESULT:
Thread 0:  ** 1 of 4 failed
Thread 0: 
Thread 0:  ** 1 of 1 cover properties satisfied
Thread 0: 
Thread 0: Failed Checks: attempt to add with overflow
Thread 0:  File: \"src/proofs.rs\", line 9, in demo::proofs::a
Thread 0: 
Thread 0: VERIFICATION:- FAILED
Thread 0: [Kani] info: Verification output shows one or more unwinding failures.
Thread 0: Verification Time: 0.1s
Complete - 0 successfully verified harnesses, 1 failures, 1 total.
";
        assert_eq!(
            statuses(run),
            ["FAILED", "FAILED"],
            "the verdict of the harness and the count of the run each say it, and no line is unknown"
        );
    }

    /// A real run of Kani 0.69 of three contract harnesses: one that holds, one whose `requires` no input
    /// satisfies, and one that uses the contract of the first with `stub_verified`.
    #[test]
    fn a_real_contract_run_flags_only_the_vacuous_contract() {
        let mut found = harness_statuses(include_str!("real_contract_run.txt"));
        found.sort();
        assert_eq!(
            found,
            [
                finding("", "FAILED"),
                finding("contracts::never_is_vacuous", "FAILED"),
                finding("contracts::never_is_vacuous", "UNSATISFIED"),
                finding("contracts::never_is_vacuous", "VACUOUS"),
            ],
            "a verified stub is no finding, and a contract that checks nothing is one"
        );
    }

    #[test]
    fn a_vacuous_harness_is_named_in_the_full_output_too() {
        let checks = PASSING.trim_end_matches(COMPLETE);
        let run = format!(
            "{checks}Vacuous harness: the precondition of the function under verification is never satisfied.\n{COMPLETE}"
        );
        assert_eq!(
            harness_statuses(&run),
            [finding("demo::proofs::a_harness", "VACUOUS")],
            "Kani says why the contract checks nothing, and the finding names the harness"
        );
    }

    /// A real run of Kani 0.69 with a harness that overflows and a `should_panic` harness that panics. The guard
    /// reads only the text, so the exit status of Kani plays no part.
    #[test]
    fn a_real_failed_run_names_the_failed_harness_and_not_the_expected_panic() {
        assert_eq!(
            harness_statuses(include_str!("real_failed_run.txt")),
            [
                finding("contracts::overflows", "FAILED"),
                finding("", "FAILED"),
            ],
            "a harness that should panic and does is no finding"
        );
    }

    /// A real run of Kani 0.69 with `--object-bits 3`: CBMC stops before it checks anything, and the terse result
    /// gives no reason.
    #[test]
    fn a_real_run_with_too_few_object_bits_is_a_failed_harness() {
        let statuses = harness_statuses(include_str!("real_too_few_object_bits.txt"));
        let harness = "chunk_map::proofs::a_push_panics_exactly_for_a_misplaced_or_too_long_chunk";
        assert!(
            statuses.contains(&finding(harness, "FAILED")),
            "a harness that CBMC did not check is no proof: {statuses:?}"
        );
    }

    /// The full output of a harness with 1 satisfied cover, then the lines `end`.
    fn full_run(end: &str) -> String {
        format!(
            "Checking harness demo::proofs::a_harness...\nCheck 1: demo::proofs::a_harness.cover.1\n\t - Status: SATISFIED\n\t - Description: \"one\"\n ** 1 of 1 cover properties satisfied\n{end}"
        )
    }

    #[test]
    fn a_failed_verdict_in_the_full_output_is_a_finding() {
        let run = full_run(&format!("VERIFICATION:- FAILED\n{COMPLETE}"));
        assert_eq!(
            statuses(&run),
            ["FAILED"],
            "the verdict alone fails the run"
        );
    }

    #[test]
    fn a_harness_with_no_verdict_in_the_full_output_is_not_finished() {
        assert_eq!(
            statuses(&full_run(COMPLETE)),
            ["NOT FINISHED"],
            "no verdict is no success"
        );
    }

    #[test]
    fn a_failure_count_above_zero_is_a_finding_without_a_failed_verdict() {
        let run = full_run(
            "VERIFICATION:- SUCCESSFUL\nComplete - 1 successfully verified harnesses, 1 failures, 1 total.\n",
        );
        assert_eq!(statuses(&run), ["FAILED"], "the count alone fails the run");
    }

    #[test]
    fn a_failure_count_that_is_not_a_number_is_no_complete_line() {
        let run = full_run(
            "VERIFICATION:- SUCCESSFUL\nComplete - 1 successfully verified harnesses, no failures, 1 total.\n",
        );
        assert_eq!(
            statuses(&run),
            ["NO COMPLETE LINE"],
            "a count that the guard cannot read is not zero"
        );
    }
}
