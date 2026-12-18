use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Numbers the scratch files of this process, so two threads that write one
/// path at once never share a scratch file.
static SCRATCH_COUNT: AtomicU64 = AtomicU64::new(0);

/// How many scratch names a write tries. A name that exists is a leftover of a
/// crash with the same pid, or a file planted in a shared folder; neither is
/// ours to remove, so the next name is tried.
const SCRATCH_TRIES: u32 = 8;

/// Write `text` to `path` as one file that only the user reads, in one step: a
/// reader sees the old file or the new one, never half of it. The scratch file
/// beside it is named `<file>.<pid>.<count>.tmp` and made new, so two writers
/// never share one, and a sweep can tell it by its `tmp` extension.
///
/// # Errors
/// The scratch file cannot be made or written, or renamed over `path`.
pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let (scratch, mut file) = create_scratch(path)?;
    let filled = file.write_all(text.as_bytes());
    drop(file);
    let written = filled.and_then(|()| std::fs::rename(&scratch, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&scratch);
    }
    written
}

/// A new scratch file beside `path` that only the user reads, for a write
/// that renames it over `path`.
///
/// # Errors
/// No scratch name is free, or the folder cannot be written.
pub(crate) fn create_scratch(path: &Path) -> std::io::Result<(PathBuf, File)> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut last = None;
    for _ in 0..SCRATCH_TRIES {
        let count = SCRATCH_COUNT.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}.{count}.tmp", std::process::id()));
        let scratch = PathBuf::from(name);
        match options.open(&scratch) {
            Ok(file) => return Ok((scratch, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::AlreadyExists)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-gossip-private-file-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        dir
    }

    fn names(dir: &std::path::Path) -> Vec<std::ffi::OsString> {
        let entries = std::fs::read_dir(dir).expect("the folder exists");
        let mut names: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
        names.sort();
        names
    }

    #[test]
    fn the_file_is_private_whole_and_leaves_no_scratch() {
        let dir = scratch_dir("whole");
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
        assert_eq!(names(&dir), ["doc.json"], "no scratch file is left");
        std::fs::remove_dir_all(&dir).expect("the test temp directory is writable");
    }

    /// Threads of one process share its pid, so a scratch name made of the pid
    /// alone let one thread remove or rename the half-written file of another.
    #[test]
    fn threads_that_write_one_path_at_once_each_land_a_whole_file() {
        let dir = scratch_dir("threads");
        let path = dir.join("doc.json");
        let texts: Vec<String> = (0..16)
            .map(|index| format!("{index}").repeat(4096))
            .collect();
        let write_often = |text: &String| {
            for _ in 0..20 {
                super::write(&path, text).expect("each write has its own scratch file");
            }
        };
        std::thread::scope(|scope| {
            for text in &texts {
                scope.spawn(move || write_often(text));
            }
        });
        let landed = std::fs::read_to_string(&path).expect("the file was written");
        assert!(
            texts.contains(&landed),
            "the file is one whole write, never a mix"
        );
        assert_eq!(names(&dir), ["doc.json"], "no scratch file is left");
        std::fs::remove_dir_all(&dir).expect("the test temp directory is writable");
    }

    /// A file at the scratch name is not ours: a planted one in a shared folder
    /// must neither be removed nor stop the write.
    #[test]
    fn a_file_at_the_scratch_name_is_left_and_another_name_is_used() {
        let dir = scratch_dir("planted");
        let path = dir.join("doc.json");
        let next = super::SCRATCH_COUNT.load(Ordering::Relaxed);
        let planted: Vec<PathBuf> = (next..next + 4)
            .map(|count| dir.join(format!("doc.json.{}.{count}.tmp", std::process::id())))
            .collect();
        for file in &planted {
            std::fs::write(file, "theirs").expect("the test temp directory is writable");
        }
        super::write(&path, "ours").expect("a free scratch name is found");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file was written"),
            "ours",
            "the write lands"
        );
        for file in &planted {
            assert_eq!(
                std::fs::read_to_string(file).expect("the planted file stays"),
                "theirs",
                "a file this write did not make is left alone"
            );
        }
        std::fs::remove_dir_all(&dir).expect("the test temp directory is writable");
    }
}
