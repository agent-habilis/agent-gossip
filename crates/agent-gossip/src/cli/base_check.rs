use std::io;
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use habilis_network::util::{RuntimeBaseCheck, check_runtime_base};

/// The one text of a refusal. The engine's error names the base and the way out, so this adds neither.
pub(super) fn refusal(error: &io::Error) -> anyhow::Error {
    anyhow!("The runtime base cannot be trusted: {error}")
}

/// Fail when the runtime base cannot be trusted. A client writes nothing into a base that another user can
/// change (a link, a file, a folder of another user, or one that group or others can write), because the
/// other user chose what is behind it. An absent base is fine: nothing is there, and this never makes it.
pub(super) fn trusted(base: &Path) -> Result<()> {
    match check_runtime_base(base) {
        Ok(RuntimeBaseCheck::Private | RuntimeBaseCheck::Absent) => Ok(()),
        Ok(RuntimeBaseCheck::Refused(error)) | Err(error) => Err(refusal(&error)),
        // The enum is `non_exhaustive`: a result that a later engine adds is refused until it is handled.
        Ok(_) => bail!(
            "The runtime base cannot be trusted: the check gave a result this version does not know"
        ),
    }
}

#[cfg(test)]
pub(super) mod fixtures {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::PathBuf;

    /// The three bases a client can meet: a link to a private folder, a folder that others can write, and
    /// a private folder of this user. All sit in one test folder that goes with the value.
    pub(in crate::cli) struct Bases {
        root: PathBuf,
        pub(in crate::cli) linked: PathBuf,
        pub(in crate::cli) open: PathBuf,
        pub(in crate::cli) private: PathBuf,
    }

    impl Bases {
        pub(in crate::cli) fn new(tag: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("base-check-{tag}-{}", std::process::id()));
            // A pid can come back, so a folder that an earlier run left goes first.
            let _ = std::fs::remove_dir_all(&root);
            let folder_with_mode = |name: &str, mode: u32| {
                let path = root.join(name);
                std::fs::create_dir_all(&path).expect("the temp dir is writable");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                    .expect("the folder is of this user");
                path
            };
            let target = folder_with_mode("target", 0o700);
            let open = folder_with_mode("open", 0o777);
            let private = folder_with_mode("private", 0o700);
            let linked = root.join("linked");
            symlink(&target, &linked).expect("the test folder is writable");
            Self {
                root,
                linked,
                open,
                private,
            }
        }
    }

    impl Drop for Bases {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}
