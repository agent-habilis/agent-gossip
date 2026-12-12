use std::path::Path;

/// The longest state file read. A daemon writes a few hundred bytes; a longer
/// file is no state file of ours, and is not buffered.
const MAX_STATE_FILE_BYTES: u64 = 64 * 1024;

/// The JSON of a daemon's state file, or `None` when it is missing, is no
/// plain file, is longer than [`MAX_STATE_FILE_BYTES`], or is not JSON. A
/// record in the registry can name any path, so the open neither follows a
/// link nor waits on a FIFO, whose read never returns.
pub(super) fn read(path: &Path) -> Option<serde_json::Value> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let no_link = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits();
    let flags = i32::try_from(no_link).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_STATE_FILE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("state-document-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        dir
    }

    #[test]
    fn a_plain_state_file_reads_and_anything_else_is_none() {
        let dir = scratch("kinds");
        let plain = dir.join("plain.json");
        std::fs::write(&plain, r#"{"name":"room"}"#).expect("the temp dir is writable");
        let link = dir.join("link.json");
        symlink(&plain, &link).expect("the temp dir is writable");
        let fifo = dir.join("fifo.json");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo is on PATH on every unix host");
        assert!(made.success(), "a FIFO can be made in the temp dir");
        let huge = dir.join("huge.json");
        // 10 times the cap: the read stops past the cap and buffers no more.
        let padding = " ".repeat(usize::try_from(super::MAX_STATE_FILE_BYTES * 10).expect("fits"));
        std::fs::write(&huge, format!("{{{padding}}}")).expect("the temp dir is writable");

        let read = [&plain, &link, &fifo, &huge].map(|path| super::read(path));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            read[0],
            Some(serde_json::json!({"name": "room"})),
            "a regular file of JSON is a state file"
        );
        assert_eq!(read[1], None, "a link is not followed");
        assert_eq!(read[2], None, "a FIFO is not waited on");
        assert_eq!(read[3], None, "a file past the cap is not a state file");
    }
}
