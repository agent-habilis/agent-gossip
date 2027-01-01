use std::io::Write;
use std::path::PathBuf;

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
    gitcl.at_path(folder);
    Emitter::default().add_instructions(&gitcl)?.emit_to(out)?;
    Ok(())
}
