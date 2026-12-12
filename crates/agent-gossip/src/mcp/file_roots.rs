use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

/// The folders that the server attaches a file from. A peer writes the brief that an agent works
/// from, so a path in a tool call is not trusted.
pub(crate) struct FileRoots {
    /// One for each `--file-root`, so the command line bounds it.
    roots: Vec<PathBuf>,
    runtime_base: PathBuf,
}

impl FileRoots {
    /// The folders in `named`, or the working folder when `named` is empty.
    ///
    /// # Errors
    /// A folder does not exist.
    pub(crate) fn new(named: &[PathBuf]) -> Result<Self> {
        let working;
        let named = if named.is_empty() {
            working = [std::env::current_dir().context("no working folder")?];
            &working[..]
        } else {
            named
        };
        let roots: Result<Vec<PathBuf>> = named.iter().map(|root| real_root(root)).collect();
        let runtime_base = crate::ensure_runtime_base()?.canonicalize()?;
        Ok(Self {
            roots: roots?,
            runtime_base,
        })
    }

    /// The real path of `file`, with no symlink left in it. The caller reads this path and not
    /// `file`, so that a link cannot name one file here and another one there.
    ///
    /// # Errors
    /// The file does not exist, is under no root, has a dot name under its root or is in the
    /// runtime base.
    pub(crate) fn admit(&self, file: &Path) -> Result<PathBuf, String> {
        let refuse = |reason: &str| {
            format!(
                "refused to attach {}: {reason}. `agent-gossip mcp --file-root <dir>` names the \
                 folders that hold files to attach",
                file.display()
            )
        };
        let real = file
            .canonicalize()
            .map_err(|error| refuse(&format!("cannot read it ({error})")))?;
        if real.starts_with(&self.runtime_base) {
            return Err(refuse("it is a runtime file of agent-gossip"));
        }
        let under = |root: &PathBuf| real.strip_prefix(root).ok();
        if !self.roots.iter().any(|root| under(root).is_some()) {
            return Err(refuse("it is not under a file root"));
        }
        let shown = |relative: &Path| !relative.components().any(is_dot_name);
        if !self.roots.iter().filter_map(under).any(shown) {
            return Err(refuse("a name that starts with a dot is not attached"));
        }
        Ok(real)
    }
}

fn real_root(root: &Path) -> Result<PathBuf> {
    root.canonicalize()
        .with_context(|| format!("cannot use the file root {}", root.display()))
}

fn is_dot_name(component: Component<'_>) -> bool {
    component.as_os_str().as_encoded_bytes().starts_with(b".")
}
