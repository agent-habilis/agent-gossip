use std::error::Error;
use std::path::Path;

use super::Invocation;

/// The paths that differ from the merge base with `base`, relative to the repository root:
/// the committed, staged and unstaged changes (a rename counts as the delete and the add), then
/// the untracked files that git does not ignore.
pub(crate) fn changed_files(base: &str) -> Result<Vec<String>, Box<dyn Error>> {
    changed_in(&super::repo_root(), base)
}

fn changed_in(root: &Path, base: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let base = git(root, &["merge-base", "HEAD", base])?;
    let tracked = git(
        root,
        &["diff", "--name-only", "--no-renames", "-z", base.trim()],
    )?;
    let untracked = git(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
        ],
    )?;
    let mut files = paths(&tracked);
    files.extend(paths(&untracked));
    Ok(files)
}

fn paths(list: &str) -> Vec<String> {
    let names = list.split_terminator('\0');
    names.map(str::to_owned).collect()
}

fn git(root: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let at_root = Invocation::new("git").args(["-C"]).args([root]);
    at_root.args(args).quiet().read()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::{env, fs, process};

    use super::{changed_in, git};

    /// A repository in a temporary folder with 1 commit on `main`, removed on drop.
    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let root = env::temp_dir().join(format!("tasks-changed-{}-{name}", process::id()));
            fs::create_dir_all(&root).expect("the temporary folder is writable");
            let scratch = Self { root };
            scratch.git(&["init", "--quiet", "--initial-branch=main"]);
            for file in ["edit.rs", "staged.rs", "delete.rs", "rename.rs"] {
                scratch.write(file, file);
            }
            scratch.write(".gitignore", "ignored\n");
            scratch.commit("first");
            scratch
        }

        fn write(&self, file: &str, text: &str) {
            fs::write(self.root.join(file), text).expect("the scratch folder is writable");
        }

        fn commit(&self, message: &str) {
            self.git(&["add", "--all"]);
            self.git(&["commit", "--quiet", "--message", message]);
        }

        /// The settings of the user who runs the test stay out: no hook and no signature.
        fn git(&self, args: &[&str]) {
            let mut all = vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ];
            all.extend_from_slice(args);
            git(&self.root, &all).expect("git accepts each command of the test");
        }

        fn changed(&self, base: &str) -> Vec<String> {
            let mut files = changed_in(&self.root, base).expect("the base is a commit");
            files.sort();
            files
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.root));
        }
    }

    #[test]
    fn each_kind_of_change_is_listed_with_its_exact_name() {
        let repo = Scratch::new("kinds");
        repo.write("edit.rs", "new");
        repo.write("staged.rs", "new");
        repo.git(&["add", "staged.rs"]);
        fs::remove_file(repo.root.join("delete.rs")).expect("the first commit holds the file");
        repo.git(&["mv", "rename.rs", "renamed.rs"]);
        repo.write("with space é \"q\".rs", "untracked");
        repo.write("ignored", "no step reads it");

        assert_eq!(
            repo.changed("main"),
            [
                "delete.rs",
                "edit.rs",
                "rename.rs",
                "renamed.rs",
                "staged.rs",
                "with space é \"q\".rs"
            ],
            "a rename is the old name and the new one"
        );
    }

    #[test]
    fn the_base_ref_sets_where_the_diff_starts() {
        let repo = Scratch::new("base");
        repo.git(&["switch", "--quiet", "--create", "branch"]);
        repo.write("early.rs", "1");
        repo.commit("early");
        repo.git(&["tag", "green"]);
        repo.write("late.rs", "2");
        repo.commit("late");

        assert_eq!(
            repo.changed("main"),
            ["early.rs", "late.rs"],
            "from the fork"
        );
        assert_eq!(repo.changed("green"), ["late.rs"], "from the given commit");
    }
}
