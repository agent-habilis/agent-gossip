use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// An absolute path to this binary that survives an upgrade, and that is safe
/// to splice into a JSON string, a TOML string and a single-quoted TypeScript
/// string.
///
/// Homebrew runs a binary from its versioned Cellar folder, which the next
/// `brew upgrade` deletes. The path a user's `PATH` reaches it by (the
/// `/opt/homebrew/bin` symlink, or `~/.cargo/bin`) keeps working, so that one
/// is preferred. A harness started from the Dock or an IDE has a `PATH`
/// without it, but it runs `plug --sync` by the path a config holds, so that
/// path, `argv[0]`, comes next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlugBin(String);

impl PlugBin {
    /// The stable path of the running binary.
    ///
    /// # Errors
    /// The running binary has no path, or its path holds a character that
    /// cannot go into a config string (see [`PlugBin::new`]).
    pub(crate) fn resolve() -> Result<Self> {
        let exe = std::env::current_exe().context("finding the running binary")?;
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let arg0 = std::env::args_os().next().map(PathBuf::from);
        Self::new(&stable_path(&exe, arg0.as_deref(), &path_var))
    }

    /// Check `path` for a config string.
    ///
    /// # Errors
    /// The path is relative, is not UTF-8, or holds a quote, a backslash or a
    /// control character, which would need escaping in one of the formats.
    pub(crate) fn new(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            bail!("the binary path {} is not absolute", path.display());
        }
        let Some(text) = path.to_str() else {
            bail!("the binary path {} is not UTF-8", path.display());
        };
        let unsafe_char = text
            .chars()
            .find(|character| matches!(character, '"' | '\'' | '\\') || character.is_control());
        if let Some(character) = unsafe_char {
            bail!(
                "the binary path {text} holds {character:?}, which a config string cannot hold unescaped"
            );
        }
        Ok(Self(text.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// The first `agent-gossip` on `path_var` that resolves to the same file as
/// `exe`, else `arg0` when it is an absolute link to that file, else `exe`.
fn stable_path(exe: &Path, arg0: Option<&Path>, path_var: &OsStr) -> PathBuf {
    let Ok(target) = exe.canonicalize() else {
        return exe.to_path_buf();
    };
    let name = exe
        .file_name()
        .unwrap_or_else(|| OsStr::new("agent-gossip"));
    let on_path = std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name));
    // `argv[0]` that is the file itself names it no better than `exe` does.
    let invoked = arg0
        .filter(|arg0| arg0.is_absolute() && *arg0 != exe && *arg0 != target)
        .map(Path::to_path_buf);
    let mut candidates = on_path.chain(invoked);
    candidates
        .find(|candidate| {
            candidate
                .canonicalize()
                .is_ok_and(|resolved| resolved == target)
        })
        .unwrap_or_else(|| exe.to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use super::{PlugBin, stable_path};

    #[test]
    fn a_path_symlink_to_the_binary_wins_over_its_versioned_folder() {
        let root =
            std::env::temp_dir().join(format!("agent-gossip-plug-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cellar = root.join("Cellar/agent-gossip/1.2.3/bin");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&cellar).expect("the test temp directory is writable");
        std::fs::create_dir_all(&bin_dir).expect("the test temp directory is writable");
        let exe = cellar.join("agent-gossip");
        std::fs::write(&exe, "binary").expect("the test temp directory is writable");
        symlink(&exe, bin_dir.join("agent-gossip")).expect("the test temp directory is writable");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("the test temp directory is writable");
        std::fs::write(elsewhere.join("agent-gossip"), "another binary")
            .expect("the test temp directory is writable");

        let path_var =
            std::env::join_paths([&elsewhere, &bin_dir]).expect("the test paths hold no separator");
        assert_eq!(
            stable_path(&exe, None, &path_var),
            bin_dir.join("agent-gossip"),
            "the PATH entry that reaches the same file is the stable path"
        );
        let no_match =
            std::env::join_paths([&elsewhere]).expect("the test path holds no separator");
        assert_eq!(
            stable_path(&exe, None, &no_match),
            exe,
            "with no PATH entry for the binary, its own path stays"
        );
        let link = bin_dir.join("agent-gossip");
        assert_eq!(
            stable_path(&exe, Some(&link), &no_match),
            link,
            "a harness with a bare PATH runs the binary by its link, which stays"
        );
        assert_eq!(
            stable_path(&exe, Some(&exe), &no_match),
            exe,
            "the versioned path as argv[0] is no better"
        );
        assert_eq!(
            stable_path(&exe, Some(&elsewhere.join("agent-gossip")), &no_match),
            exe,
            "argv[0] naming another binary is not this one"
        );
        assert_eq!(
            stable_path(&exe, Some(Path::new("agent-gossip")), &no_match),
            exe,
            "a bare name is no path a config can hold"
        );
        std::fs::remove_dir_all(&root).expect("the test temp directory is writable");
    }

    #[test]
    fn a_path_that_needs_escaping_is_refused() {
        assert!(
            PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip")).is_ok(),
            "a plain absolute path needs no escaping in any config format"
        );
        assert!(
            PlugBin::new(Path::new("relative/agent-gossip")).is_err(),
            "a relative path breaks once the harness starts in another folder"
        );
        for bad in [
            "/a\"b/agent-gossip",
            "/a'b/agent-gossip",
            "/a\\b/agent-gossip",
            "/a\nb/agent-gossip",
        ] {
            assert!(
                PlugBin::new(Path::new(bad)).is_err(),
                "{bad:?} would break the quoting of a config string"
            );
        }
    }
}
