use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use vergen_gitcl::{Emitter, GitclBuilder};

/// Writes the lines that give cargo the commit of `folder`, and whether a tracked file differs.
///
/// An untracked file does not count: `cargo install --git` puts a `.cargo-ok` of its own into the
/// checkout, and that is no change of the source.
pub(crate) fn write(
    folder: PathBuf,
    out: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let with_untracked = false;
    let mut stamp = GitclBuilder::default();
    let mut gitcl = stamp.sha(true).dirty(with_untracked).build()?;
    gitcl.at_path(folder.clone());
    Emitter::default().add_instructions(&gitcl)?.emit_to(out)?;
    watch_tracked_files(&folder, out)
}

/// Makes cargo stamp again when a tracked file changes, and when it changes back.
///
/// Cargo reads the time of each file at each build, and runs the script only after a change. A
/// tracked file that is missing runs it each time until the file is back or the commit drops it.
fn watch_tracked_files(
    folder: &Path,
    out: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut git = Command::new("git");
    let listed = git.args(["ls-files", "-z", ":/"]).current_dir(folder);
    let files = String::from_utf8(listed.output()?.stdout)?;
    for file in files.split_terminator('\0') {
        writeln!(out, "cargo:rerun-if-changed={file}")?;
    }
    Ok(())
}
