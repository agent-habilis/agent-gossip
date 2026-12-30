use std::error::Error;
use std::fs::{self, File, TryLockError};
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::{Invocation, Workspace, output, workspace};

/// Past this size, the workspace crates leave the target folder. The dependencies stay, because
/// they are the slow part of a build.
const MAX_KIB: u64 = 20 << 20;

/// A cleanup that leaves the folder past [`MAX_KIB`] would else run at each start, for nothing.
/// The next one waits until the folder grew by this much.
const STEP_KIB: u64 = 5 << 20;

/// `du` reads each file of a folder, so a start this soon after a check does not measure.
const CHECK_EVERY: Duration = Duration::from_mins(30);

/// A check that a held lock stopped from a cleanup counts as this old, so the next one comes 5
/// minutes later, not 30.
const BLOCKED_AGE: Duration = Duration::from_mins(25);

const CHECK_RECORD: &str = "tasks.checked";

/// Past this size each check names it: the limit moves up with the folder, and only a person
/// removes the dependencies.
const WARN_KIB: u64 = 2 * MAX_KIB;

/// What a task does with the target folder before it uses it.
#[derive(Clone, Copy)]
pub(crate) enum Claim {
    CleanFirst,
    Keep,
}

/// Returns the lock that says that this task uses the target folder, after the cleanup of a folder
/// past its limit, if no other task uses it. Cargo holds no lock while tests run, so a cleanup
/// without this lock could remove them. A plain `cargo test` takes no lock and is not protected.
pub(crate) fn claim_target(claim: Claim) -> Option<File> {
    let claimed = workspace().and_then(|workspace| lock_target(&workspace, claim));
    claimed.inspect_err(|error| warn(error.as_ref())).ok()
}

/// A cleanup is no check, so its failure stops nothing.
fn warn(error: &dyn Error) {
    output::status_on_stderr(
        "Warning",
        &format!("no cleanup of the target folder: {error}"),
    );
}

fn lock_target(workspace: &Workspace, claim: Claim) -> Result<File, Box<dyn Error>> {
    fs::create_dir_all(&workspace.target)?;
    let lock = File::create(workspace.target.join("tasks.lock"))?;
    if matches!(claim, Claim::CleanFirst) && check_is_due(&workspace.target) {
        match lock.try_lock() {
            Ok(()) => {
                // Not `?`: this task uses the folder also when the cleanup fails.
                if let Err(error) = clean_if_large(workspace) {
                    warn(error.as_ref());
                }
                lock.unlock()?;
            }
            // Tasks that overlap would else never name the size.
            Err(TryLockError::WouldBlock) => {
                match kib(&workspace.target) {
                    Ok(size) => warn_if_too_large(size),
                    Err(error) => warn(error.as_ref()),
                }
                note_check(&workspace.target, SystemTime::now() - BLOCKED_AGE);
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    // Waits only while another task cleans the folder.
    lock.lock_shared()?;
    Ok(lock)
}

/// The lock of the target folder, held alone: no task builds in it or runs its programs.
pub(crate) fn lock_alone(target: &Path) -> Result<File, Box<dyn Error>> {
    fs::create_dir_all(target)?;
    let lock = File::create(target.join("tasks.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            output::status_on_stderr("Waiting", "for another task that uses the target folder");
            lock.lock()?;
        }
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    Ok(lock)
}

/// Whether the last check is old enough, and if so, notes this one. A time in the future comes
/// from a clock that was wrong, so it counts as old.
fn check_is_due(target: &Path) -> bool {
    let record = fs::metadata(target.join(CHECK_RECORD)).ok();
    let checked: Option<SystemTime> = record
        .filter(fs::Metadata::is_file)
        .and_then(|record| record.modified().ok());
    let age: Option<Duration> = checked.and_then(|at| at.elapsed().ok());
    let young = age.is_some_and(|age| age < CHECK_EVERY);
    if !young {
        note_check(target, SystemTime::now());
    }
    !young
}

/// A record that cannot be written, as on a full disk, warns and stops nothing: that is when the
/// cleanup is needed most.
fn note_check(target: &Path, at: SystemTime) {
    let record = File::create(target.join(CHECK_RECORD));
    if let Err(error) = record.and_then(|record| record.set_modified(at)) {
        let text = format!("cannot write the time of this check: {error}");
        output::status_on_stderr("Warning", &text);
    }
}

fn clean_if_large(workspace: &Workspace) -> Result<(), Box<dyn Error>> {
    let target = &workspace.target;
    // The size that the last cleanup left.
    let record = target.join("tasks.cleaned");
    let before = kib(target)?;
    if before <= MAX_KIB {
        // The folder is small again, so the next growth starts from the limit.
        drop(fs::remove_file(&record));
        return Ok(());
    }
    let left = fs::read_to_string(&record).ok();
    let left: Option<u64> = left.and_then(|text| text.parse().ok());
    // A folder that a cleanup left at or below the limit keeps the limit where it is.
    let left = left.filter(|&left| left > MAX_KIB);
    let limit = left.map_or(MAX_KIB, |left| {
        // A person made the folder smaller: the growth counts from here.
        left.min(before) + STEP_KIB
    });
    if before <= limit {
        if left.is_some_and(|left| before < left) {
            fs::write(&record, before.to_string())?;
        }
        warn_if_too_large(before);
        return Ok(());
    }
    output::status(
        "Cleaning",
        &format!(
            "target folder: {}, past the limit of {}",
            gib(before),
            gib(limit)
        ),
    );
    // This program runs from the folder, so its own crate stays.
    let members: Vec<&String> = workspace
        .members
        .iter()
        .filter(|member| member.name != env!("CARGO_PKG_NAME"))
        .map(|member| &member.id)
        .collect();
    let clippy = target.join(crate::quick::CLIPPY_TARGET);
    for (profile, folder) in [("dev", target), ("ci", target), ("dev", &clippy)] {
        let packages = members.iter().flat_map(|member| ["-p", member]);
        let clean = Invocation::cargo(["clean", "--quiet", "--profile", profile, "--target-dir"]);
        clean.args([folder]).args(packages).quiet().run()?;
    }
    let after = kib(target)?;
    fs::write(&record, after.to_string())?;
    let rest = if after > MAX_KIB && after <= WARN_KIB {
        "; `cargo task clean` removes the dependencies too"
    } else {
        ""
    };
    output::status(
        "Cleaned",
        &format!(
            "target folder: {} before, {} after{rest}",
            gib(before),
            gib(after)
        ),
    );
    warn_if_too_large(after);
    Ok(())
}

fn warn_if_too_large(kib: u64) {
    if kib > WARN_KIB {
        output::status(
            "Warning",
            &format!(
                "target folder: {}; `cargo task clean` removes the dependencies too",
                gib(kib)
            ),
        );
    }
}

/// What `du` says: it counts a hard link 1 time, and a target folder is full of them.
/// `-H` measures the folder behind a `folder` that is a link, and not the link.
fn kib(folder: &Path) -> Result<u64, Box<dyn Error>> {
    let printed = Invocation::new("du").args(["-skH"]).args([folder]);
    let printed = printed.quiet().read()?;
    Ok(printed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .parse()?)
}

fn gib(kib: u64) -> String {
    let tenths = ((kib % (1 << 20)) * 10) >> 20;
    format!("{}.{tenths} GiB", kib >> 20)
}
