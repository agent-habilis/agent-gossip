use std::error::Error;
use std::path::PathBuf;

use super::Invocation;

/// What cargo says about the workspace. It reads its configs, so no variable and no default here
/// can name another target folder than the one that it builds in.
pub(crate) struct Workspace {
    pub(crate) target: PathBuf,
    pub(crate) members: Vec<String>,
}

pub(crate) fn workspace() -> Result<Workspace, Box<dyn Error>> {
    let printed = Invocation::cargo(["metadata", "--no-deps", "--format-version", "1"])
        .quiet()
        .read()?;
    let metadata: serde_json::Value = serde_json::from_str(&printed)?;
    let target = metadata["target_directory"].as_str();
    let packages = metadata["packages"].as_array().ok_or("no package list")?;
    let names = packages
        .iter()
        .filter_map(|package| package["name"].as_str());
    Ok(Workspace {
        target: target.ok_or("no target folder")?.into(),
        members: names.map(str::to_owned).collect(),
    })
}
