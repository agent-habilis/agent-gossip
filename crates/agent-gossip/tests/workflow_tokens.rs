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

/// A build runs the build scripts and the macros of every dependency.
#[test]
fn no_job_compiles_with_a_write_token() {
    let compiles =
        |job: &str| job.contains("upload-rust-binary-action") || job.contains("run: cargo ");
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
