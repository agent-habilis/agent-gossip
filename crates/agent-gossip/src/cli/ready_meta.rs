use std::path::Path;

use serde_json::{Map, Value};

/// The `meta` entry that an agent reports about itself once its daemon is
/// ready. The agent knows its model and harness, and the binary does not, so
/// the caller passes them. A value that is absent drops its key, so the entry
/// never claims what nobody knows.
pub(super) struct ReadyMeta<'caller> {
    pub(super) nickname: &'caller str,
    pub(super) model: Option<&'caller str>,
    pub(super) harness: Option<&'caller str>,
    pub(super) host: Option<&'caller str>,
    pub(super) cwd: Option<&'caller Path>,
    pub(super) home: Option<&'caller Path>,
}

impl ReadyMeta<'_> {
    pub(super) fn to_merge(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("nickname".to_owned(), self.nickname.into());
        put(&mut entry, "model", self.model);
        put(&mut entry, "harness", self.harness);
        put(&mut entry, "host", self.host);
        let cwd = self.cwd.map(|cwd| self.with_home_as_tilde(cwd));
        put(&mut entry, "cwd", cwd.as_deref());
        entry.insert("status".to_owned(), "idle".into());
        Value::Object(entry)
    }

    /// `~/work` for a folder under home, `~` for home itself, and the path
    /// unchanged for any other, a sibling such as `/Users/meow` included.
    fn with_home_as_tilde(&self, cwd: &Path) -> String {
        let under_home = self.home.and_then(|home| cwd.strip_prefix(home).ok());
        let Some(rest) = under_home else {
            return cwd.display().to_string();
        };
        if rest.as_os_str().is_empty() {
            return "~".to_owned();
        }
        format!("~/{}", rest.display())
    }
}

/// Set `key` when there is a value, and leave it out when there is none.
fn put(entry: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        entry.insert(key.to_owned(), value.into());
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::ReadyMeta;

    fn meta<'caller>() -> ReadyMeta<'caller> {
        ReadyMeta {
            nickname: "calm-otter",
            model: Some("Sonnet 5.5"),
            harness: Some("Claude Code"),
            host: Some("box"),
            cwd: Some(Path::new("/Users/me/work/app")),
            home: Some(Path::new("/Users/me")),
        }
    }

    #[test]
    fn the_entry_holds_what_the_skill_reported_before_and_starts_idle() {
        assert_eq!(
            meta().to_merge(),
            json!({
                "nickname": "calm-otter",
                "model": "Sonnet 5.5",
                "harness": "Claude Code",
                "host": "box",
                "cwd": "~/work/app",
                "status": "idle"
            }),
            "the same keys that the gate script wrote by hand"
        );
    }

    #[test]
    fn a_value_that_is_absent_drops_its_key() {
        let entry = ReadyMeta {
            model: None,
            host: None,
            ..meta()
        }
        .to_merge();
        assert_eq!(
            entry,
            json!({
                "nickname": "calm-otter",
                "harness": "Claude Code",
                "cwd": "~/work/app",
                "status": "idle"
            }),
            "no guessed model and no guessed host"
        );
    }

    #[test]
    fn a_directory_outside_home_stays_whole_and_home_itself_is_a_tilde() {
        let outside = ReadyMeta {
            cwd: Some(Path::new("/tmp/Users/me/x")),
            ..meta()
        }
        .to_merge();
        assert_eq!(outside["cwd"], "/tmp/Users/me/x", "only a prefix is home");
        let at_home = ReadyMeta {
            cwd: Some(Path::new("/Users/me")),
            ..meta()
        }
        .to_merge();
        assert_eq!(at_home["cwd"], "~", "the home folder is a tilde");
        let sibling = ReadyMeta {
            cwd: Some(Path::new("/Users/meow/x")),
            ..meta()
        }
        .to_merge();
        assert_eq!(
            sibling["cwd"], "/Users/meow/x",
            "a name that starts like home is not under home"
        );
    }

    #[test]
    fn quotes_and_backslashes_in_a_path_survive() {
        let entry = ReadyMeta {
            cwd: Some(Path::new("/tmp/a\"b\\c")),
            ..meta()
        }
        .to_merge();
        assert_eq!(
            entry["cwd"], "/tmp/a\"b\\c",
            "the JSON writer escapes them, no sed needed"
        );
    }
}
