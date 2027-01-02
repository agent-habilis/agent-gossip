//! `--version` says `dirty:true` only for a change of a file that git tracks.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[path = "../build/git_stamp.rs"]
mod git_stamp;

struct Checkout(PathBuf);

impl Checkout {
    /// 1 commit with 1 file, `tracked.txt`.
    fn new(tag: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("agent-gossip-stamp-{tag}-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("the temp dir takes a new folder");
        let checkout = Self(folder);
        checkout.git(&["init", "--quiet"]);
        checkout.write("tracked.txt", "committed");
        checkout.git(&["add", "tracked.txt"]);
        checkout.git(&["commit", "--quiet", "--message", "first"]);
        checkout
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).expect("the checkout is ours to write");
    }

    fn git(&self, args: &[&str]) {
        let mut git = Command::new("git");
        git.args(["-c", "user.name=test", "-c", "user.email=test@example.com"]);
        // A hook or a signing key of the developer must not reach this commit.
        git.env("GIT_CONFIG_GLOBAL", "/dev/null");
        let ran = git.args(args).current_dir(&self.0).status();
        let ran = ran.expect("the tests need git on the PATH");
        assert!(ran.success(), "the checkout is not set up: git {args:?}");
    }

    fn stamp(&self) -> String {
        let mut out = Vec::new();
        git_stamp::write(self.0.clone(), &mut out).expect("the checkout has a commit to name");
        String::from_utf8(out).expect("cargo reads these lines as text")
    }

    fn assert_dirty(&self, dirty: bool, why: &str) {
        let lines = self.stamp();
        let wanted = format!("cargo:rustc-env=VERGEN_GIT_DIRTY={dirty}");
        assert!(lines.lines().any(|line| line == wanted), "{why}: {lines}");
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_file_that_git_does_not_track_leaves_the_stamp_clean() {
    let checkout = Checkout::new("untracked");
    checkout.assert_dirty(false, "nothing changed since the commit");
    checkout.write(".cargo-ok", "{\"v\":1}");
    checkout.assert_dirty(false, "cargo install --git writes this file itself");
}

#[test]
fn a_changed_tracked_file_makes_the_stamp_dirty_staged_or_not() {
    let checkout = Checkout::new("tracked");
    checkout.write("tracked.txt", "edited");
    checkout.assert_dirty(true, "the edit is in no commit");
    checkout.git(&["add", "tracked.txt"]);
    checkout.assert_dirty(true, "a staged edit is in no commit either");
}

#[test]
fn cargo_stamps_again_for_a_tracked_file_only() {
    let checkout = Checkout::new("watched");
    checkout.write(".cargo-ok", "{\"v\":1}");
    let lines = checkout.stamp();
    let watched = |name: &str| {
        let wanted = format!("cargo:rerun-if-changed={name}");
        lines.lines().any(|line| line == wanted)
    };
    assert!(
        watched("tracked.txt"),
        "an edit must reach the stamp: {lines}"
    );
    assert!(
        !watched(".cargo-ok"),
        "an untracked file is no part of the stamp: {lines}"
    );
}
