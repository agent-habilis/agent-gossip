use std::os::unix::fs::MetadataExt;

/// The longest `/etc/passwd` or `/etc/group` read to find a private group. A
/// file past it is a directory service mirror, and the group is taken as
/// shared rather than the file buffered.
const MAX_ACCOUNT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Whether no other user can swap a file in the folder `meta` describes:
/// this user or root owns it, and only its owner can write in it, or the
/// sticky bit keeps each user to their own files.
///
/// A group may write when the group is this user's private group, the one
/// account managers on Debian, Ubuntu and Fedora make for each user and pair
/// with `umask 0002`: there every folder the user makes is `0775`, and no one
/// else is in the group.
pub(super) fn is_private(meta: &std::fs::Metadata) -> bool {
    let euid = rustix::process::geteuid().as_raw();
    let mode = meta.mode();
    let owned = meta.uid() == euid || meta.uid() == 0;
    let sticky = mode & 0o1000 != 0;
    let others_write = mode & 0o002 != 0;
    let group_writes = mode & 0o020 != 0;
    let shared_group = group_writes && !(meta.uid() == euid && is_private_group(meta.gid(), euid));
    owned && (sticky || !(others_write || shared_group))
}

fn is_private_group(gid: u32, uid: u32) -> bool {
    let (Some(passwd), Some(group)) = (
        read_account_file("/etc/passwd"),
        read_account_file("/etc/group"),
    ) else {
        return false;
    };
    private_group_in(&passwd, &group, gid, uid)
}

fn read_account_file(path: &str) -> Option<String> {
    use std::io::Read as _;

    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_ACCOUNT_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (u64::try_from(text.len()).ok()? <= MAX_ACCOUNT_FILE_BYTES).then_some(text)
}

/// Whether, by the account files' text, group `gid` is the private group of
/// user `uid`: named after the user, with no member and no other user whose
/// primary group it is. An account the files do not list (a directory
/// service) proves nothing, so the answer is no.
fn private_group_in(passwd: &str, group: &str, gid: u32, uid: u32) -> bool {
    let users = records(passwd);
    let Some(name) = users
        .iter()
        .find(|fields| fields[2].parse() == Ok(uid))
        .map(|fields| fields[0])
    else {
        return false;
    };
    let others_primary = users
        .iter()
        .any(|fields| fields[2].parse() != Ok(uid) && fields[3].parse() == Ok(gid));
    let groups = records(group);
    let entry = groups.iter().find(|fields| fields[2].parse() == Ok(gid));
    entry.is_some_and(|fields| {
        let members_are_the_user = fields[3]
            .split(',')
            .filter(|member| !member.is_empty())
            .all(|member| member == name);
        fields[0] == name && members_are_the_user && !others_primary
    })
}

/// The lines of an account file split at `:`, each with the four fields
/// that both files open with.
fn records(text: &str) -> Vec<Vec<&str>> {
    let mut records = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 4 {
            records.push(fields);
        }
    }
    records
}

#[cfg(test)]
mod tests {

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\nada:x:1000:1000:Ada:/home/ada:/bin/bash\nbob:x:1001:100:Bob:/home/bob:/bin/bash\n";
    const GROUP: &str = "root:x:0:\nusers:x:100:ada\nada:x:1000:\ndev:x:1002:ada,bob\n";

    #[test]
    fn a_folder_others_write_in_is_private_only_with_the_sticky_bit() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("private-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        let private_with = |mode: u32| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode))
                .expect("the test folder is the user's");
            super::is_private(&std::fs::metadata(&dir).expect("the test folder exists"))
        };
        let verdicts = [
            private_with(0o700),
            private_with(0o755),
            private_with(0o777),
            private_with(0o1777),
        ];
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            verdicts,
            [true, true, false, true],
            "0700 and 0755 are the user's, 0777 is anyone's, and 1777 keeps each to their own"
        );
    }

    #[test]
    fn only_the_users_own_group_with_no_one_else_in_it_is_private() {
        assert!(
            super::private_group_in(PASSWD, GROUP, 1000, 1000),
            "ada's group of her name, with no member, is hers alone"
        );
        assert!(
            !super::private_group_in(PASSWD, GROUP, 100, 1000),
            "bob's primary group lets him write"
        );
        assert!(
            !super::private_group_in(PASSWD, GROUP, 1002, 1000),
            "a group with another member lets him write"
        );
        assert!(
            !super::private_group_in(PASSWD, GROUP, 1000, 4242),
            "a user the files do not list proves nothing"
        );
        let shared_primary = format!("{PASSWD}eve:x:1003:1000::/home/eve:/bin/sh\n");
        assert!(
            !super::private_group_in(&shared_primary, GROUP, 1000, 1000),
            "a user whose primary group it is can write"
        );
    }
}
