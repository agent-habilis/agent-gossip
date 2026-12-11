use std::fs::File;
use std::path::{Path, PathBuf};

/// Write `text` to `path` as one file that only the user reads, in one step: a
/// reader sees the old file or the new one, never half of it. The scratch file
/// beside it is named `<file>.<pid>.tmp` and made new, so two processes that
/// write at once never share one, and a sweep can tell it by its `tmp`
/// extension.
///
/// # Errors
/// The scratch file cannot be made or written, or renamed over `path`.
pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let scratch = PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    // A scratch file of this pid that an earlier crash left would make `create_new` fail.
    let _ = std::fs::remove_file(&scratch);
    let filled: std::io::Result<File> = options.open(&scratch).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        Ok(file)
    });
    let written = filled.and_then(|_| std::fs::rename(&scratch, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&scratch);
    }
    written
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_file_is_private_whole_and_leaves_no_scratch() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir =
            std::env::temp_dir().join(format!("agent-gossip-private-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        let path = dir.join("doc.json");
        super::write(&path, "one").expect("the first write lands");
        super::write(&path, "two").expect("a second write replaces the first");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file was written"),
            "two",
            "the newest text is there"
        );
        let metadata = std::fs::metadata(&path).expect("the file was written");
        let mode = metadata.permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "only the user reads it");
        let entries = std::fs::read_dir(&dir).expect("the folder exists");
        let names: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(names, ["doc.json"], "no scratch file is left");
        std::fs::remove_dir_all(&dir).expect("the test temp directory is writable");
    }
}
