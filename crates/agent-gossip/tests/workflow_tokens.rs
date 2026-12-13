//! A write token does not reach a step that runs the code of a dependency.

use std::path::Path;

fn workflows() -> Vec<(String, String)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let listed = std::fs::read_dir(folder).expect("the repository holds its workflows");
    listed
        .map(|entry| {
            let path = entry.expect("a listed workflow can be read").path();
            let text = std::fs::read_to_string(&path).expect("a workflow is UTF-8 text");
            (path.display().to_string(), text)
        })
        .collect()
}

/// The text of each job: a key at an indent of two spaces, and all lines under it.
fn jobs(workflow: &str) -> Vec<String> {
    let body = workflow
        .split_once("\njobs:\n")
        .map_or("", |(_, body)| body);
    let mut found: Vec<String> = Vec::new();
    for line in body.lines() {
        let indent = line.len() - line.trim_start().len();
        if indent == 2 && line.ends_with(':') && !line.trim_start().starts_with('#') {
            found.push(String::new());
        }
        if let Some(job) = found.last_mut() {
            job.push_str(line);
            job.push('\n');
        }
    }
    found
}

fn title(job: &str) -> &str {
    job.lines().next().unwrap_or_default()
}

/// It reads each line that is not a comment, so `cargo` in a step name counts too. It does not
/// see a script of the repository that runs cargo.
fn compiles(job: &str) -> bool {
    let code = job
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'));
    let mut words = code.flat_map(str::split_whitespace);
    words.any(|word| word == "cargo" || word.contains("upload-rust-binary-action"))
}

#[test]
fn a_job_compiles_when_cargo_is_in_a_block_or_after_another_command() {
    let jobs = [
        "  build:\n      - run: |\n          set -e\n          cargo build\n",
        "  build:\n      - run: rustup show && cargo build\n",
    ];

    let missed: Vec<&str> = jobs.into_iter().filter(|job| !compiles(job)).collect();

    assert!(
        missed.is_empty(),
        "the check does not see these: {missed:?}"
    );
}

/// A build runs the build scripts and the macros of every dependency.
#[test]
fn no_job_compiles_with_a_write_token() {
    let mut exposed = Vec::new();
    for (path, text) in workflows() {
        let writers = jobs(&text)
            .into_iter()
            .filter(|job| job.contains("contents: write") && compiles(job));
        let named = writers.map(|job| format!("{path}: {}", title(&job)));
        exposed.extend(named);
    }
    assert!(
        exposed.is_empty(),
        "these jobs can change the repository: {exposed:?}"
    );
}

/// A token that a checkout keeps is in the git config, where each later step can read it.
#[test]
fn the_release_job_gives_its_app_token_to_the_push_only() {
    let mut listed = workflows().into_iter();
    let release = listed.find(|(path, _)| path.ends_with("auto-release.yml"));
    let (_, text) = release.expect("the release workflow exists");
    assert!(
        text.contains("persist-credentials: false"),
        "the checkout keeps its token"
    );
    let lines = text.lines().map(str::trim);
    let token_uses: Vec<&str> = lines
        .filter(|line| line.contains("steps.app-token.outputs.token"))
        .collect();
    assert_eq!(
        token_uses,
        ["GH_TOKEN: ${{ steps.app-token.outputs.token }}"],
        "the token reaches more than the push"
    );
    let knope = text
        .find("knope-dev/action")
        .expect("the job installs knope");
    let prepare = text
        .find("run: knope release")
        .expect("the job prepares the release");
    let mint = text
        .find("create-github-app-token")
        .expect("the job mints the token");
    assert!(
        knope < mint && prepare < mint,
        "the token exists while knope runs"
    );
}

fn release_jobs() -> Vec<String> {
    let mut listed = workflows().into_iter();
    let release = listed.find(|(path, _)| path.ends_with("auto-release.yml"));
    let (_, text) = release.expect("the release workflow exists");
    jobs(&text)
}

/// knope can put a program of its own on the `PATH` of its job, and a later step of that job would
/// give it the token that can push past the rules of `main`.
#[test]
fn the_job_with_the_app_token_runs_no_knope() {
    let minting: Vec<String> = release_jobs()
        .into_iter()
        .filter(|job| job.contains("create-github-app-token"))
        .collect();
    assert_eq!(minting.len(), 1, "one job mints the token");
    assert!(
        !minting[0].contains("knope-dev/action") && !minting[0].contains("run: knope"),
        "knope runs in the job of the token: {}",
        minting[0]
    );
}

/// The action downloads the binary and checks nothing, so the workflow holds its SHA-256.
#[test]
fn each_knope_binary_is_checked_before_it_runs() {
    let installing: Vec<String> = release_jobs()
        .into_iter()
        .filter(|job| job.contains("knope-dev/action"))
        .collect();
    assert!(!installing.is_empty(), "a job installs knope");
    for job in installing {
        let (_, after) = job
            .split_once("knope-dev/action")
            .expect("the job installs knope");
        let (before_use, _) = after.split_once("run: knope ").expect("the job runs knope");
        assert!(
            before_use.contains("sha256sum --check"),
            "{} runs a binary that nothing checked",
            title(&job)
        );
    }
}
