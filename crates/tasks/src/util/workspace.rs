use std::error::Error;
use std::path::PathBuf;

use super::Invocation;

/// What cargo says about the workspace. It reads its configs, so no variable and no default here
/// can name another target folder than the one that it builds in.
pub(crate) struct Workspace {
    pub(crate) target: PathBuf,
    pub(crate) members: Vec<Member>,
}

pub(crate) struct Member {
    pub(crate) name: String,
    /// What `-p` of cargo takes with 1 meaning. A name that a dependency has too has 2.
    pub(crate) id: String,
}

pub(crate) fn workspace() -> Result<Workspace, Box<dyn Error>> {
    let printed = Invocation::cargo(["metadata", "--no-deps", "--format-version", "1"])
        .quiet()
        .read()?;
    let metadata: serde_json::Value = serde_json::from_str(&printed)?;
    let target = metadata["target_directory"].as_str();
    let packages = metadata["packages"].as_array().ok_or("no package list")?;
    let members: Vec<Member> = packages
        .iter()
        .filter_map(|package| {
            Some(Member {
                name: package["name"].as_str()?.to_owned(),
                id: package["id"].as_str()?.to_owned(),
            })
        })
        .collect();
    Ok(Workspace {
        target: target.ok_or("no target folder")?.into(),
        members,
    })
}
