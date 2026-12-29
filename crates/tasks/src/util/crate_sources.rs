use std::error::Error;
use std::fs;

use super::Invocation;

/// The text of every Rust file of the crates, in one string, without the file whose lists name the
/// files that no step reads.
pub(crate) fn crate_sources() -> Result<String, Box<dyn Error>> {
    let root = super::repo_root();
    let list = Invocation::new("git").args(["-C"]).args([&root]);
    let files = list
        .args(["ls-files", "-co", "--exclude-standard", "-z", "crates/*.rs"])
        .quiet()
        .read()?;
    let mut sources = String::new();
    for file in files.split_terminator('\0') {
        if file != "crates/tasks/src/selection.rs" {
            sources.push_str(&fs::read_to_string(root.join(file))?);
        }
    }
    Ok(sources)
}
