use std::path::{Path, PathBuf};

/// The folder where `a2a fetch --nickname` puts the files of a member, in the folder of its mesh. Its daemon keeps
/// the files fresh while it runs.
pub(crate) fn received_folder(mesh_dir: &Path, nickname: &str) -> PathBuf {
    mesh_dir.join(format!("{nickname}.recv"))
}
