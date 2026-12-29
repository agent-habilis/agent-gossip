use std::error::Error;

use super::Invocation;

/// The paths that differ from the merge base with `origin/main`, relative to the repository root:
/// the committed, staged and unstaged changes (a rename counts as the delete and the add), then
/// the untracked files that git does not ignore.
pub(crate) fn changed_files() -> Result<Vec<String>, Box<dyn Error>> {
    let base = git(&["merge-base", "HEAD", "origin/main"])?;
    let tracked = git(&["diff", "--name-only", "--no-renames", "-z", base.trim()])?;
    let untracked = git(&[
        "ls-files",
        "--others",
        "--exclude-standard",
        "--full-name",
        "-z",
    ])?;
    let mut files = paths(&tracked);
    files.extend(paths(&untracked));
    Ok(files)
}

fn paths(list: &str) -> Vec<String> {
    let names = list.split_terminator('\0');
    names.map(str::to_owned).collect()
}

fn git(args: &[&str]) -> Result<String, Box<dyn Error>> {
    let at_root = Invocation::new("git")
        .args(["-C"])
        .args([super::repo_root()]);
    at_root.args(args).quiet().read()
}
