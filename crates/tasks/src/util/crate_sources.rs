use std::error::Error;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

use super::Invocation;

/// The text of every Rust file of the crates, in one string, without the file whose lists name the
/// files that no step reads.
pub(crate) fn crate_sources() -> Result<String, Box<dyn Error>> {
    let root = super::repo_root();
    let files = Invocation::git(&root)
        .args(["ls-files", "-co", "--exclude-standard", "-z", "crates/*.rs"])
        .quiet()
        .read()?;
    Ok(read_all(&root, files.split_terminator('\0'))?)
}

fn read_all<'a>(root: &Path, files: impl Iterator<Item = &'a str>) -> Result<String, io::Error> {
    let mut sources = String::new();
    for file in files {
        if file != "crates/tasks/src/selection.rs" {
            // `git ls-files` still lists a file that is deleted and not staged.
            match fs::read_to_string(root.join(file)) {
                Ok(text) => sources.push_str(&text),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn the_sources_of_this_repository_are_read() {
        let sources = super::crate_sources().expect("the tests run in a clone");
        assert!(
            sources.contains("fn read_all"),
            "this file is a crate source"
        );
    }

    #[test]
    fn a_listed_file_that_is_gone_is_skipped() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let listed = ["Cargo.toml", "src/no_such_file.rs"];
        let sources = super::read_all(root, listed.into_iter())
            .expect("a file that git lists and the tree lost is no error");
        assert!(
            sources.contains("[package]"),
            "the file that is there was read"
        );
    }
}
