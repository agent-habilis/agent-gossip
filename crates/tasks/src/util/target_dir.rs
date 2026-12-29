use std::env;
use std::path::PathBuf;

use super::repo_root;

/// The target folder that cargo uses, so that `CARGO_TARGET_DIR` moves it.
pub(crate) fn target_dir() -> PathBuf {
    let target = env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from);
    repo_root().join(target)
}
