//! A checksum file is the output of a build, and a build runs the code of each dependency. The
//! job that reads it has the token of the tap.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, id};

const TARGETS: [&str; 4] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
];

/// The script of the step of the release workflow that writes the formula.
fn bump_script() -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/release.yml");
    let workflow = std::fs::read_to_string(file).expect("the release workflow is UTF-8 text");
    let (_, step) = workflow
        .split_once("- name: Bump Formula")
        .expect("the workflow has the step");
    let (_, block) = step.split_once("run: |\n").expect("the step has a script");
    let indented = |line: &&str| line.is_empty() || line.starts_with("          ");
    let body = block.lines().take_while(indented);
    let lines: Vec<&str> = body.map(str::trim_start).collect();
    lines.join("\n")
}

struct Tap {
    folder: PathBuf,
    version: String,
}

impl Drop for Tap {
    fn drop(&mut self) {
        for target in TARGETS {
            let _ = std::fs::remove_file(sum_file(&self.version, target));
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// The step reads the checksum files from `/tmp`.
fn sum_file(version: &str, target: &str) -> PathBuf {
    PathBuf::from(format!("/tmp/agent-gossip-v{version}-{target}.sha256"))
}

fn formula(version: &str, sum: &str) -> String {
    let entry = |target: &&str| format!("    url \"x/{target}.tar.gz\"\n    sha256 \"{sum}\"\n");
    let entries: String = TARGETS.iter().map(entry).collect();
    format!("class AgentGossip\n  version \"{version}\"\n{entries}end\n")
}

/// Run the step with `sum` in each checksum file. It gives whether the step passed, and the tap.
fn bump(case: &str, sum: &str) -> (bool, Tap) {
    let version = format!("0.0.0-{case}-{}", id());
    let folder = std::env::temp_dir().join(format!("agent-gossip-formula-{version}"));
    let tap = Tap { folder, version };
    std::fs::create_dir_all(tap.folder.join("Formula")).expect("the tap folder is made");
    std::fs::write(
        tap.folder.join("Formula/agent-gossip.rb"),
        formula("0.0.0", &"0".repeat(64)),
    )
    .expect("the old formula is written");
    for target in TARGETS {
        std::fs::write(sum_file(&tap.version, target), format!("{sum}  archive\n"))
            .expect("the checksum file is written");
    }
    let download = tap.folder.join("gh");
    std::fs::write(&download, "#!/bin/sh\n").expect("the stand-in of gh is written");
    std::fs::set_permissions(&download, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in of gh can run");
    let path = std::env::var("PATH").expect("a test has a PATH");
    let release = [
        ("PATH", format!("{}:{path}", tap.folder.display())),
        ("TAG", format!("v{}", tap.version)),
        ("GITHUB_REPOSITORY", "o/r".to_owned()),
    ];
    let mut step = Command::new("bash");
    step.args(["-e", "-c", &bump_script()]);
    step.current_dir(&tap.folder).envs(release);
    let status = step.status().expect("bash runs the step");
    (status.success(), tap)
}

fn written(tap: &Tap) -> String {
    std::fs::read_to_string(tap.folder.join("Formula/agent-gossip.rb"))
        .expect("the formula is still there")
}

#[test]
fn a_checksum_goes_into_the_formula() {
    let sum = "a1".repeat(32);

    let (passed, tap) = bump("good", &sum);

    assert!(passed, "the step refused a SHA-256");
    assert_eq!(
        written(&tap),
        formula(&tap.version, &sum),
        "the version and each SHA-256 are the ones of this release"
    );
}

#[test]
fn a_checksum_file_runs_no_code_and_changes_no_formula() {
    let (passed, tap) = bump("evil", "@{[system(q(touch),q(pwned))]}");

    assert!(
        !tap.folder.join("pwned").exists(),
        "the text of a checksum file ran as a program"
    );
    assert!(!passed, "the step took text that is no SHA-256");
    assert!(
        written(&tap).contains(&"0".repeat(64)),
        "a text that is no SHA-256 reached the formula"
    );
}
