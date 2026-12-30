use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf, absolute};

use crate::TaskOutcome;
use crate::quick::CLIPPY_TARGET;
use crate::util::{self, Invocation, Member, output};

/// The folders that `cargo clean` reaches in a target folder. Each other folder can keep a build
/// of a crate of this repository, as `doc` or the folder of a triple, so it leaves the copy.
const CLEANED: [&str; 4] = ["debug", "ci", "release", CLIPPY_TARGET];

/// The records of the cleanup and the locks are of the folder that they are in.
const OWN_RECORDS: [&str; 4] = [
    "tasks.lock",
    "tasks.cleaned",
    "tasks.checked",
    "quick-clippy.lock",
];

/// Gives `checkout` a copy of the target folder of this one, without what was built of this
/// repository: cargo trusts the age of a file, so such a build could count as one of the other
/// checkout's, whose sources differ.
pub(crate) fn run(checkout: &Path) -> TaskOutcome {
    let checkout = absolute(checkout)?;
    let root = util::repo_root();
    if fs::canonicalize(&checkout).ok() == fs::canonicalize(&root).ok() {
        return Err("this checkout is the source: name the checkout to warm".into());
    }
    refuse_a_stranger(&root, &checkout)?;
    let source = util::workspace_of(&root, "--locked")?;
    // Read before the copy, so that a failure leaves no folder.
    let new = util::workspace_of(&checkout, "--locked")?;
    // `cargo clean` of the copy would remove the builds in that folder, which is not copied.
    for asked in [&source, &new] {
        if asked.build != asked.target {
            let build = asked.build.display();
            return Err(format!("cargo has the build folder {build}: warm cannot copy it").into());
        }
    }
    let same = fs::canonicalize(&new.target).ok() == fs::canonicalize(&source.target).ok();
    if new.target == source.target || (new.target.exists() && same) {
        let name = new.target.display();
        return Err(format!("both checkouts build in {name}: nothing to warm").into());
    }
    let mut half = OsString::from(&new.target);
    half.push(".tmp");
    let half = PathBuf::from(half);
    if let Some(taken) = [&new.target, &half].into_iter().find(|path| path.exists()) {
        let taken = taken.display();
        return Err(format!("the checkout already has {taken}; delete it first").into());
    }
    let _alone = util::lock_alone(&source.target)?;
    refuse_a_link(&source.target, LINK_DEPTH)?;
    output::status("Warming", &new.target.display().to_string());
    fs::create_dir_all(
        half.parent()
            .expect("a target folder of cargo is below a root"),
    )?;
    copy(&source.target, &half)?;
    remove_what_clean_misses(&half)?;
    // A crate that was renamed or deleted here can still be in the other checkout, and the other
    // way round, so both lists go.
    for (manifest_folder, members) in [(&root, &source.members), (&checkout, &new.members)] {
        clean(manifest_folder, &half, members)?;
    }
    fs::rename(&half, &new.target)?;
    Ok(())
}

/// The levels of folders in which a link to a folder is refused: the deepest one that a removal
/// goes through is a folder in `quick-clippy/debug/build`.
const LINK_DEPTH: u8 = 4;

/// `cp` copies a link as a link, so a removal in the copy would follow it out of the copy.
fn refuse_a_link(folder: &Path, depth: u8) -> TaskOutcome {
    if folder.is_symlink() {
        let name = folder.display();
        return Err(format!("{name} is a link to a folder: warm copies no link").into());
    }
    let Some(below) = depth.checked_sub(1) else {
        return Ok(());
    };
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.is_dir() {
            refuse_a_link(&path, below)?;
        }
    }
    Ok(())
}

/// Refuses a folder that is not the top of a checkout of this repository.
fn refuse_a_stranger(root: &Path, checkout: &Path) -> TaskOutcome {
    let asked = |folder: &Path| {
        let flags = [
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
        ];
        let (stdout, _, ran) = Invocation::git(folder).args(flags).hold();
        ran.ok()?;
        let printed = String::from_utf8(stdout).ok()?;
        let (common, top) = printed.trim_end().split_once('\n')?;
        Some((common.to_owned(), PathBuf::from(top)))
    };
    let own = asked(root).ok_or("this folder is no git checkout")?;
    let is_top = |top: &Path| {
        top == checkout || fs::canonicalize(top).ok() == fs::canonicalize(checkout).ok()
    };
    if asked(checkout).is_some_and(|(common, top)| common == own.0 && is_top(&top)) {
        return Ok(());
    }
    let name = checkout.display();
    Err(format!("{name} is no checkout of this repository").into())
}

#[cfg(target_os = "macos")]
const CLONE_FLAGS: [&str; 3] = ["-c", "-R", "-p"];
#[cfg(not(target_os = "macos"))]
const CLONE_FLAGS: [&str; 2] = ["-a", "--reflink=auto"];

/// A clone on APFS and on Btrfs: it takes almost no time and no space.
fn copy(from: &Path, to: &Path) -> TaskOutcome {
    let copy = Invocation::new("cp").args(CLONE_FLAGS);
    copy.args([from, to]).quiet().run()
}

/// The programs at the top of a profile folder stay through `cargo clean -p`, and a test or e2e
/// runs them by path.
fn remove_what_clean_misses(target: &Path) -> TaskOutcome {
    for record in OWN_RECORDS {
        match fs::remove_file(target.join(record)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            Ok(()) | Err(_) => {}
        }
    }
    for entry in fs::read_dir(target)? {
        let entry = entry?;
        let is_cleaned = CLEANED.iter().any(|name| entry.file_name() == *name);
        if entry.file_type()?.is_dir() && !is_cleaned {
            fs::remove_dir_all(entry.path())?;
        }
    }
    let clippy = target.join(CLIPPY_TARGET);
    for profile in [
        target.join("debug"),
        target.join("ci"),
        target.join("release"),
        clippy.join("debug"),
    ] {
        remove_files(&profile)?;
        // `cargo clean -p` leaves the builds of a build script here, and only local crates have any.
        match fs::remove_dir_all(profile.join("incremental")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            Ok(()) | Err(_) => {}
        }
    }
    Ok(())
}

fn remove_files(folder: &Path) -> TaskOutcome {
    if !folder.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn clean(checkout: &Path, target: &Path, members: &[Member]) -> TaskOutcome {
    let manifest = checkout.join("Cargo.toml");
    let clippy = target.join(CLIPPY_TARGET);
    for (profile, folder) in [
        ("dev", target),
        ("ci", target),
        ("release", target),
        ("dev", &clippy),
    ] {
        let flags = ["clean", "--quiet", "--locked", "--manifest-path"];
        let packages = members.iter().flat_map(|member| ["-p", &member.id]);
        let clean = Invocation::cargo(flags)
            .args([&manifest])
            .current_dir(checkout)
            // It wins over a config, so no `build.build-dir` sends the removal to another folder.
            .env("CARGO_BUILD_BUILD_DIR", folder);
        let clean = clean.args(["--profile", profile, "--target-dir"]);
        clean.args([folder]).args(packages).quiet().run()?;
    }
    Ok(())
}
