use std::error::Error;
use std::fs::{self, File, TryLockError};
use std::path::Path;

use super::{Invocation, output, target_dir};

/// Past this size, the workspace crates leave the target folder. The dependencies stay, because
/// they are the slow part of a build.
const MAX_KIB: u64 = 20 << 20;

/// Cleans a target folder past its limit, if no other task uses it, and returns the lock that says
/// that this task uses it. Cargo holds no lock while tests run, so a cleanup without this lock
/// could remove them. A plain `cargo test` takes no lock and is not protected.
pub(crate) fn claim_target() -> Option<File> {
    let claimed = claim(&target_dir());
    claimed.inspect_err(|error| warn(error.as_ref())).ok()
}

/// A cleanup is no check, so its failure stops nothing.
fn warn(error: &dyn Error) {
    output::status_on_stderr(
        "Warning",
        &format!("no cleanup of the target folder: {error}"),
    );
}

fn claim(target: &Path) -> Result<File, Box<dyn Error>> {
    fs::create_dir_all(target)?;
    let lock = File::create(target.join("tasks.lock"))?;
    match lock.try_lock() {
        Ok(()) => {
            // Not `?`: this task uses the folder also when the cleanup fails.
            if let Err(error) = clean_if_large(target) {
                warn(error.as_ref());
            }
            lock.unlock()?;
        }
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    // Waits only while another task cleans the folder.
    lock.lock_shared()?;
    Ok(lock)
}

fn clean_if_large(target: &Path) -> Result<(), Box<dyn Error>> {
    let before = kib(target)?;
    if before <= MAX_KIB {
        return Ok(());
    }
    let members = members()?;
    let clippy = target.join(crate::quick::CLIPPY_TARGET);
    for (profile, folder) in [("dev", target), ("ci", target), ("dev", &clippy)] {
        let packages = members.iter().flat_map(|member| ["-p", member]);
        let clean = Invocation::cargo(["clean", "--quiet", "--profile", profile, "--target-dir"]);
        clean.args([folder]).args(packages).quiet().run()?;
    }
    let after = kib(target)?;
    output::status(
        "Cleaned",
        &format!(
            "target folder: {} before, {} after",
            gib(before),
            gib(after)
        ),
    );
    Ok(())
}

/// What `du` says: it counts a hard link 1 time, and a target folder is full of them.
fn kib(folder: &Path) -> Result<u64, Box<dyn Error>> {
    let printed = Invocation::new("du").args(["-sk"]).args([folder]);
    let printed = printed.quiet().read()?;
    Ok(printed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .parse()?)
}

/// The crates of the workspace without this one, whose program is running.
fn members() -> Result<Vec<String>, Box<dyn Error>> {
    let printed = Invocation::cargo(["metadata", "--no-deps", "--format-version", "1"])
        .quiet()
        .read()?;
    let metadata: serde_json::Value = serde_json::from_str(&printed)?;
    let packages = metadata["packages"].as_array().ok_or("no package list")?;
    let names = packages
        .iter()
        .filter_map(|package| package["name"].as_str());
    let others = names.filter(|name| *name != env!("CARGO_PKG_NAME"));
    Ok(others.map(str::to_owned).collect())
}

fn gib(kib: u64) -> String {
    let tenths = ((kib % (1 << 20)) * 10) >> 20;
    format!("{}.{tenths} GiB", kib >> 20)
}
