use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::{error, fs};

use self::vacuous_cover::{VacuousCover, harness_total};
use crate::TaskOutcome;
use crate::util::{Invocation, output, repo_root};

mod vacuous_cover;

/// The crates that hold proofs.
const PROOF_CRATES: [&str; 2] = ["agent-gossip", "visage-tui"];

/// The unstable features of Kani that a run uses: the attributes of a contract need the first, `stub_verified`
/// needs the second, and `--cbmc-args` needs the third.
const UNSTABLE: &[&str] = &[
    "-Z",
    "function-contracts",
    "-Z",
    "stubbing",
    "-Z",
    "unstable-options",
];

/// The number of address bits that name an object in CBMC, where Kani takes 16.
///
/// The check of a contract allocates sets with an entry for each object that these bits can name, so fewer
/// bits make it faster. A harness with more objects than fit fails, so it cannot pass by mistake.
/// The largest harnesses of habilis-network need 11 bits, and 12 leave room.
const OBJECT_BITS: &[&str] = &["--cbmc-args", "--object-bits", "12"];

const INSTALL: &str = "cargo install --locked kani-verifier --version 0.69.0 && cargo kani setup";

/// What `cargo kani` prints when no harness has the name that `--harness` asks for.
const NO_HARNESS_MATCHED: &str = "Failed to match the following harness(es)";

/// The attribute lines that make a function a harness.
const PROOF_ATTRIBUTES: [&str; 2] = ["#[kani::proof]", "#[kani::proof_for_contract("];

/// Run the proofs, with `extra` passed to `cargo kani` as it is.
///
/// Kani exits 0 for a harness that proves nothing, so the output decides as well as the status.
pub(crate) fn run(extra: &[String]) -> TaskOutcome {
    let is_installed = Invocation::cargo(["kani", "--version"])
        .silent()
        .run()
        .is_ok();
    if !is_installed {
        return Err(format!("cargo kani is not installed; run: {INSTALL}").into());
    }
    output::status("Proving", &PROOF_CRATES.join(", "));
    let run = stream_kani(extra)?;
    if run.stdout.contains(NO_HARNESS_MATCHED) {
        return Err("the filter matched no harness: nothing was verified".into());
    }
    let mut findings = VacuousCover::in_output(&run.stdout, "cargo task kani");
    if !names_a_harness(extra) {
        let mut declared = 0;
        for name in PROOF_CRATES {
            declared += proofs_under(&sources_of(name))?;
        }
        let verified = harness_total(&run.stdout).unwrap_or(0);
        findings.extend(count_finding(declared, verified));
    }
    for finding in &findings {
        output::error(&format!(
            "{} · {} ({})",
            finding.harness, finding.description, finding.status
        ));
    }
    if !run.status.success() {
        return Err(format!("cargo kani failed: {}", run.status).into());
    }
    if !findings.is_empty() {
        return Err(format!(
            "{} finding(s) above: Kani exits 0 for them, and nothing is proved there",
            findings.len()
        )
        .into());
    }
    Ok(())
}

fn sources_of(name: &str) -> PathBuf {
    repo_root().join("crates").join(name).join("src")
}

struct KaniRun {
    stdout: String,
    status: ExitStatus,
}

/// Run `cargo kani` with its stdout shown as it comes and kept for the guard.
fn stream_kani(extra: &[String]) -> Result<KaniRun, Box<dyn error::Error>> {
    let mut command = Command::new("cargo");
    command.args(kani_arguments(extra));
    command.current_dir(repo_root()).stdout(Stdio::piped());
    let mut child = command.spawn()?;
    let mut kept = String::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let line = line?;
            anstream::println!("{line}");
            kept.push_str(&line);
            kept.push('\n');
        }
    }
    let status = child.wait()?;
    Ok(KaniRun {
        stdout: kept,
        status,
    })
}

/// The arguments of `cargo` for the run.
///
/// `--cbmc-args` takes every word after it, so it goes after `extra`, and a caller that sets it replaces the
/// default.
fn kani_arguments(extra: &[String]) -> Vec<String> {
    let object_bits = if extra.iter().any(|flag| sets_cbmc_arguments(flag)) {
        &[]
    } else {
        OBJECT_BITS
    };
    let owned =
        |words: &[&str]| -> Vec<String> { words.iter().map(|&word| word.to_owned()).collect() };
    [
        owned(&["kani"]),
        PROOF_CRATES.map(|name| owned(&["-p", name])).concat(),
        owned(UNSTABLE),
        owned(parallel(extra)),
        extra.to_vec(),
        owned(object_bits),
    ]
    .concat()
}

/// Whether `flag` is `--cbmc-args`, alone or with a value after `=`.
fn sets_cbmc_arguments(flag: &str) -> bool {
    flag.strip_prefix("--cbmc-args")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
}

/// The flags that verify the harnesses on every core, without the ones that `extra` sets itself. Kani
/// refuses a job count with any format but the terse one, so a caller that sets the format gets no jobs.
fn parallel(extra: &[String]) -> &'static [&'static str] {
    let sets = |names: &[&str]| {
        let mut flags = extra.iter();
        flags.any(|flag| names.iter().any(|name| flag.starts_with(name)))
    };
    if sets(&["--output-format"]) {
        &[]
    } else if sets(&["-j", "--jobs"]) {
        &["--output-format=terse"]
    } else {
        &["--jobs", "--output-format=terse"]
    }
}

fn names_a_harness(extra: &[String]) -> bool {
    extra
        .iter()
        .any(|flag| flag == "--harness" || flag.starts_with("--harness="))
}

/// The harnesses that the `.rs` files under `dir` declare, each by an attribute on its own line.
fn proofs_under(dir: &Path) -> Result<usize, Box<dyn error::Error>> {
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            count += proofs_under(&path)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            count += proofs_in(&fs::read_to_string(&path)?);
        }
    }
    Ok(count)
}

fn proofs_in(source: &str) -> usize {
    let declares = |line: &str| {
        PROOF_ATTRIBUTES
            .iter()
            .any(|attribute| line.trim().starts_with(attribute))
    };
    source.lines().filter(|line| declares(line)).count()
}

/// The finding when the run verified another number of harnesses than the sources declare: the
/// harness of a `mod proofs;` that went missing never runs, and no output tells of it.
fn count_finding(declared: usize, verified: usize) -> Option<VacuousCover> {
    (declared != verified).then(|| VacuousCover {
        harness: String::new(),
        description: format!(
            "the sources declare {declared} harness(es) and the run verified {verified}"
        ),
        status: "NOT ALL RUN".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        NO_HARNESS_MATCHED, PROOF_CRATES, count_finding, kani_arguments, names_a_harness, parallel,
        proofs_in, proofs_under, sources_of,
    };

    fn flags(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn both_kinds_of_harness_count_and_a_comment_does_not() {
        let source = "#[kani::proof]\nfn one() {}\n    #[kani::proof_for_contract(two)]\nfn check_two() {}\n// #[kani::proof]\n#[kani::unwind(3)]\n";
        assert_eq!(proofs_in(source), 2, "a harness is an attribute line");
    }

    #[test]
    fn the_scan_finds_the_proofs_of_each_crate() {
        for name in PROOF_CRATES {
            let found = proofs_under(&sources_of(name)).expect("the crate is in the repository");
            assert!(
                found > 0,
                "a scan of the wrong folder would expect no run: {name}"
            );
        }
    }

    #[test]
    fn a_run_that_misses_a_declared_harness_is_a_finding() {
        assert_eq!(count_finding(3, 3), None, "each harness ran");
        let status = count_finding(3, 2).map(|finding| finding.status);
        assert_eq!(
            status.as_deref(),
            Some("NOT ALL RUN"),
            "a proof that no build reaches proves nothing"
        );
    }

    #[test]
    fn a_caller_keeps_its_own_jobs_and_format() {
        for own in [&["-j4"][..], &["--jobs=1"], &["--jobs", "4"]] {
            assert_eq!(
                parallel(&flags(own)),
                ["--output-format=terse"],
                "Kani refuses a job count with its regular format: {own:?}"
            );
        }
        for own in [
            &["--output-format=regular"][..],
            &["--jobs=1", "--output-format=terse"],
        ] {
            assert!(
                parallel(&flags(own)).is_empty(),
                "Kani refuses a flag that is there 2 times: {own:?}"
            );
        }
        assert_eq!(
            parallel(&flags(&["--harness", "one"])),
            ["--jobs", "--output-format=terse"],
            "a filter alone still runs on every core"
        );
    }

    #[test]
    fn a_run_with_no_flag_of_the_caller_has_the_defaults_in_their_order() {
        assert_eq!(
            kani_arguments(&[]).join(" "),
            "kani -p agent-gossip -p visage-tui -Z function-contracts -Z stubbing -Z unstable-options --jobs --output-format=terse \
             --cbmc-args --object-bits 12",
            "`--cbmc-args` takes every word after it"
        );
    }

    #[test]
    fn the_flag_of_cbmc_comes_after_the_flags_of_the_caller() {
        let arguments = kani_arguments(&flags(&["--harness", "one"]));
        let after_the_defaults = flags(&["--harness", "one", "--cbmc-args", "--object-bits", "12"]);
        assert!(
            arguments.ends_with(&after_the_defaults),
            "CBMC would take the filter of the caller: {arguments:?}"
        );
    }

    #[test]
    fn a_caller_that_sets_the_flag_of_cbmc_replaces_the_default() {
        let own = flags(&["--cbmc-args", "--object-bits", "14"]);
        let arguments = kani_arguments(&own);
        assert!(
            arguments.ends_with(&own),
            "CBMC would read 2 values: {arguments:?}"
        );
        let mut words = arguments.iter();
        assert!(
            words.any(|word| word == "--cbmc-args") && !words.any(|word| word == "--cbmc-args"),
            "the second flag would go to CBMC as a word: {arguments:?}"
        );
    }

    #[test]
    fn a_caller_that_joins_the_flag_of_cbmc_to_its_value_replaces_the_default() {
        let own = flags(&["--cbmc-args=--trace"]);
        let arguments = kani_arguments(&own);
        assert!(
            arguments.ends_with(&own),
            "CBMC would get 12 bits that the caller did not ask for: {arguments:?}"
        );
    }

    #[test]
    fn both_forms_of_the_harness_flag_are_a_filter() {
        assert!(
            names_a_harness(&flags(&["--harness", "one"])),
            "2 words are a filter"
        );
        assert!(
            names_a_harness(&flags(&["--harness=one"])),
            "1 word is a filter"
        );
        assert!(
            !names_a_harness(&flags(&["--jobs=1"])),
            "a run with every harness checks their count"
        );
    }

    #[test]
    fn a_filter_that_matches_nothing_prints_the_text_that_the_task_reads() {
        assert!(
            include_str!("kani/real_no_match.txt").contains(NO_HARNESS_MATCHED),
            "the file holds the output of a real run"
        );
    }
}
