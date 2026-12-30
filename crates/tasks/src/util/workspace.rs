use std::error::Error;
use std::path::{Path, PathBuf};

use super::{Invocation, repo_root};

/// What cargo says about the workspace. It reads its configs, so no variable and no default here
/// can name another target folder than the one that it builds in.
pub(crate) struct Workspace {
    pub(crate) target: PathBuf,
    /// Where the intermediate builds are: the target folder, unless a config names another one.
    pub(crate) build: PathBuf,
    pub(crate) members: Vec<Member>,
}

pub(crate) struct Member {
    pub(crate) name: String,
    /// What `-p` of cargo takes with 1 meaning. A name that a dependency has too has 2.
    pub(crate) id: String,
}

/// The workspace of this checkout, as the builds of this task see it: cargo runs in the folder of
/// the caller, as each of those does.
pub(crate) fn workspace() -> Result<Workspace, Box<dyn Error>> {
    read(metadata(&repo_root(), "--no-deps"))
}

/// The workspace of the checkout at `root`. Cargo reads its configs from its working folder, not
/// from `--manifest-path`, so it runs there.
///
/// The members are the packages with no source: with `--no-deps` those of the workspace, and with
/// `--locked` also each crate that it reaches by path, from a lock file that fits.
pub(crate) fn workspace_of(root: &Path, scope: &str) -> Result<Workspace, Box<dyn Error>> {
    read(metadata(root, scope).current_dir(root))
}

fn metadata(root: &Path, scope: &str) -> Invocation {
    let flags = [
        "metadata",
        scope,
        "--format-version",
        "1",
        "--manifest-path",
    ];
    Invocation::cargo(flags).args([root.join("Cargo.toml")])
}

fn read(asked: Invocation) -> Result<Workspace, Box<dyn Error>> {
    let printed = asked.quiet().read()?;
    let metadata: serde_json::Value = serde_json::from_str(&printed)?;
    let target = metadata["target_directory"].as_str();
    let packages = metadata["packages"].as_array().ok_or("no package list")?;
    let members: Vec<Member> = packages
        .iter()
        .filter(|package| package["source"].is_null())
        .filter_map(|package| {
            Some(Member {
                name: package["name"].as_str()?.to_owned(),
                id: package["id"].as_str()?.to_owned(),
            })
        })
        .collect();
    let target: PathBuf = target.ok_or("no target folder")?.into();
    let build = metadata["build_directory"].as_str();
    Ok(Workspace {
        build: build.map_or_else(|| target.clone(), PathBuf::from),
        target,
        members,
    })
}
