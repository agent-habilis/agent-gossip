use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use super::jsonc_text::JsoncText;
use super::plug_bin::PlugBin;
use super::presence::Presence;

const SERVER_NAME: &str = "agent-gossip";

/// The `agent-gossip` entry in one harness's MCP config.
///
/// Every other entry of the file is kept as it was: a JSON or JSONC config is
/// edited by splicing the text of the entry alone, and a TOML config through
/// `toml_edit`, which keeps its comments and layout. Within the entry, only the
/// keys that launch the server are ours: a user's `env`, `enabled` or other
/// keys stay, and a difference in them is not a difference to sync.
pub(crate) struct McpEntry {
    path: PathBuf,
    format: Format,
}

#[derive(Clone, Copy, Debug)]
enum Format {
    /// `{"mcpServers": {"<name>": {"command", "args"}}}`: Cursor, Claude Desktop.
    McpServers,
    /// `{"mcp": {"<name>": {"type": "local", "command": [...]}}}`: opencode.
    OpenCode,
    /// `[mcp_servers.<name>]` with `command` and `args`: Codex.
    CodexToml,
}

/// What removing the entry leaves of the file.
enum Removal {
    Absent,
    Rest(String),
    /// Nothing else was in the file, so it goes.
    Empty,
}

impl McpEntry {
    pub(crate) fn mcp_servers(path: PathBuf) -> Self {
        Self {
            path,
            format: Format::McpServers,
        }
    }

    pub(crate) fn open_code(path: PathBuf) -> Self {
        Self {
            path,
            format: Format::OpenCode,
        }
    }

    pub(crate) fn codex(path: PathBuf) -> Self {
        Self {
            path,
            format: Format::CodexToml,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// # Errors
    /// The config cannot be read, or does not parse.
    pub(crate) fn presence(&self, bin: &PlugBin) -> Result<Presence> {
        let Some(text) = read_optional(&self.path)? else {
            return Ok(Presence::Absent);
        };
        let matches = match self.format {
            Format::McpServers | Format::OpenCode => JsoncText::parse(&text)?
                .get(self.format.container(), SERVER_NAME)?
                .map(|found| self.format.launches(&found, bin)),
            Format::CodexToml => toml_entry_matches(&text, bin)?,
        };
        Ok(match matches {
            None => Presence::Absent,
            Some(true) => Presence::Matches,
            Some(false) => Presence::Differs,
        })
    }

    /// # Errors
    /// The config cannot be read, does not parse, or cannot be written.
    pub(crate) fn install(&self, bin: &PlugBin) -> Result<()> {
        let text = read_optional(&self.path)?.unwrap_or_default();
        let updated = match self.format {
            Format::McpServers | Format::OpenCode => upsert_json(&text, self.format, bin),
            Format::CodexToml => upsert_toml(&text, bin),
        }
        .with_context(|| format!("editing {}", self.path.display()))?;
        write_atomic(&self.path, &updated)
    }

    /// Returns whether an entry was there to remove.
    ///
    /// # Errors
    /// The config cannot be read, does not parse, or cannot be written.
    pub(crate) fn remove(&self) -> Result<bool> {
        let Some(text) = read_optional(&self.path)? else {
            return Ok(false);
        };
        let removal = match self.format {
            Format::McpServers | Format::OpenCode => remove_json(&text, self.format.container()),
            Format::CodexToml => remove_toml(&text),
        }
        .with_context(|| format!("editing {}", self.path.display()))?;
        match removal {
            Removal::Absent => Ok(false),
            Removal::Rest(rest) => write_atomic(&self.path, &rest).map(|()| true),
            Removal::Empty => {
                std::fs::remove_file(&self.path)
                    .with_context(|| format!("removing {}", self.path.display()))?;
                Ok(true)
            }
        }
    }
}

impl Format {
    fn container(self) -> &'static str {
        match self {
            Format::McpServers | Format::CodexToml => "mcpServers",
            Format::OpenCode => "mcp",
        }
    }

    /// The keys that launch the server: what `plug` owns in the entry.
    fn launch(self, bin: &PlugBin) -> Map<String, Value> {
        let launch = match self {
            Format::McpServers | Format::CodexToml => {
                json!({"command": bin.as_str(), "args": ["mcp"]})
            }
            Format::OpenCode => json!({"type": "local", "command": [bin.as_str(), "mcp"]}),
        };
        let Value::Object(map) = launch else {
            unreachable!("the launch keys are written as an object")
        };
        map
    }

    /// Whether `entry` launches this binary, whatever else it holds.
    fn launches(self, entry: &Value, bin: &PlugBin) -> bool {
        self.launch(bin)
            .iter()
            .all(|(key, value)| entry.get(key) == Some(value))
    }

    /// `existing` with the launch keys set, its other keys kept; a new entry
    /// for opencode is also turned on.
    fn merged(self, existing: Option<Value>, bin: &PlugBin) -> Value {
        let mut entry = match existing {
            Some(Value::Object(map)) => map,
            _ if matches!(self, Format::OpenCode) => {
                let mut map = Map::new();
                map.insert("enabled".to_owned(), Value::Bool(true));
                map
            }
            _ => Map::new(),
        };
        entry.extend(self.launch(bin));
        Value::Object(entry)
    }
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Write through a temp file and a rename, so a crash never leaves a half
/// config. A symlinked config (a dotfiles repo) is written at its target, so
/// the link stays.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let target: PathBuf = if path.is_symlink() {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let parent = target
        .parent()
        .context("a config path has a parent folder")?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let name = target
        .file_name()
        .context("a config path names a file")?
        .to_string_lossy();
    let staged = parent.join(format!(".{name}.agent-gossip-{}.tmp", std::process::id()));
    std::fs::write(&staged, text).with_context(|| format!("writing {}", staged.display()))?;
    if let Ok(metadata) = std::fs::metadata(&target) {
        std::fs::set_permissions(&staged, metadata.permissions())
            .with_context(|| format!("copying the mode of {}", target.display()))?;
    }
    std::fs::rename(&staged, &target).with_context(|| format!("replacing {}", target.display()))
}

fn upsert_json(text: &str, format: Format, bin: &PlugBin) -> Result<String> {
    let mut config = JsoncText::parse(text)?;
    let existing = config.get(format.container(), SERVER_NAME)?;
    let entry = format.merged(existing, bin);
    config.set(format.container(), SERVER_NAME, &entry)?;
    Ok(config.into_string())
}

fn remove_json(text: &str, container: &str) -> Result<Removal> {
    let mut config = JsoncText::parse(text)?;
    if !config.remove(container, SERVER_NAME)? {
        return Ok(Removal::Absent);
    }
    Ok(if config.is_empty() {
        Removal::Empty
    } else {
        Removal::Rest(config.into_string())
    })
}

fn parse_toml(text: &str) -> Result<DocumentMut> {
    text.parse().context("the config is not valid TOML")
}

fn toml_entry_matches(text: &str, bin: &PlugBin) -> Result<Option<bool>> {
    let doc = parse_toml(text)?;
    let Some(entry) = doc
        .get("mcp_servers")
        .and_then(|servers| servers.get(SERVER_NAME))
    else {
        return Ok(None);
    };
    let command = entry.get("command").and_then(Item::as_str);
    let array = entry.get("args").and_then(Item::as_array);
    let args: Option<Vec<&str>> =
        array.map(|array| array.iter().filter_map(toml_edit::Value::as_str).collect());
    Ok(Some(
        command == Some(bin.as_str()) && args.as_deref() == Some(&["mcp"][..]),
    ))
}

fn upsert_toml(text: &str, bin: &PlugBin) -> Result<String> {
    let mut doc = parse_toml(text)?;
    if !doc.contains_key("mcp_servers") {
        // Implicit, so the file gains `[mcp_servers.agent-gossip]` alone, with no empty
        // `[mcp_servers]` header above it.
        let mut servers = Table::new();
        servers.set_implicit(true);
        doc.insert("mcp_servers", Item::Table(servers));
    }
    let servers = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_mut)
        .context("`mcp_servers` is not a table")?;
    // Only the launch keys are set, so a user's own keys in the entry (`env`, `enabled`) stay.
    let entry = servers
        .entry(SERVER_NAME)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .context("the agent-gossip entry is not a table")?;
    entry.insert("command", value(bin.as_str()));
    entry.insert("args", value(Array::from_iter(["mcp"])));
    Ok(doc.to_string())
}

fn remove_toml(text: &str) -> Result<Removal> {
    let mut doc = parse_toml(text)?;
    let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) else {
        return Ok(Removal::Absent);
    };
    if servers.remove(SERVER_NAME).is_none() {
        return Ok(Removal::Absent);
    }
    if servers.is_empty() {
        doc.remove("mcp_servers");
    }
    let rest = doc.to_string();
    Ok(if rest.trim().is_empty() {
        Removal::Empty
    } else {
        Removal::Rest(rest)
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use super::{Format, McpEntry, Removal, remove_json, remove_toml, upsert_json, upsert_toml};
    use crate::cli::plug_bin::PlugBin;
    use crate::cli::presence::Presence;

    fn bin() -> PlugBin {
        PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip"))
            .expect("the test path is plain and absolute")
    }

    fn rest(removal: Removal) -> String {
        match removal {
            Removal::Rest(text) => text,
            Removal::Absent | Removal::Empty => panic!("the other entries stay, so the file stays"),
        }
    }

    const CURSOR: &str = r#"{
    "mcpServers": {
        "other": {
            "command": "other-server",
            "env": {"Z": "1", "A": "2"}
        }
    },
    "zeta": true,
    "alpha": [1, 2]
}
"#;

    #[test]
    fn a_json_config_round_trips_byte_for_byte() {
        let added =
            upsert_json(CURSOR, Format::McpServers, &bin()).expect("the test config is valid JSON");
        assert!(
            added.contains("        \"agent-gossip\": {\n            \"args\""),
            "the entry takes the file's 4-space indent:\n{added}"
        );
        assert!(
            added.find("\"zeta\"") < added.find("\"alpha\""),
            "the key order stays:\n{added}"
        );
        assert!(
            added.contains(r#"{"Z": "1", "A": "2"}"#),
            "an untouched value stays raw text:\n{added}"
        );
        let again = upsert_json(&added, Format::McpServers, &bin())
            .expect("the written config is valid JSON");
        assert_eq!(again, added, "a second install changes nothing");
        let removed =
            rest(remove_json(&added, "mcpServers").expect("the written config is valid JSON"));
        assert_eq!(
            removed, CURSOR,
            "removing the entry gives back the file as it was"
        );
    }

    #[test]
    fn a_config_that_held_only_the_entry_goes_away() {
        let created =
            upsert_json("", Format::McpServers, &bin()).expect("an empty file is an empty config");
        assert!(
            matches!(
                remove_json(&created, "mcpServers").expect("the written config is valid JSON"),
                Removal::Empty
            ),
            "a file that only held our entry is removed"
        );
        assert!(
            matches!(
                remove_json(CURSOR, "mcpServers").expect("the test config is valid JSON"),
                Removal::Absent
            ),
            "a config without the entry is left alone"
        );
    }

    /// A comment is the user's: a file that holds one after our entry leaves
    /// is not empty, so it stays.
    #[test]
    fn a_config_left_with_only_comments_stays() {
        for before in [
            "{\n  // my servers go here\n}\n",
            "{\n  \"mcpServers\": {\n    // add yours\n  }\n}\n",
        ] {
            let added = upsert_json(before, Format::McpServers, &bin())
                .expect("the test config is valid JSONC");
            assert_eq!(
                rest(remove_json(&added, "mcpServers").expect("the written config is valid JSONC")),
                before,
                "the comments and the file stay"
            );
        }
    }

    #[test]
    fn a_jsonc_config_is_edited_and_a_non_object_container_refused() {
        let added = upsert_json("// my servers\n{}\n", Format::OpenCode, &bin())
            .expect("a JSONC file is edited in place");
        assert!(
            added.starts_with("// my servers\n"),
            "the comment stays:\n{added}"
        );
        assert!(
            upsert_json(r#"{"mcp": []}"#, Format::OpenCode, &bin()).is_err(),
            "a non-object container is not replaced"
        );
    }

    /// A user's own keys in the entry are theirs: they never make the entry
    /// differ, and an install that moves the binary keeps them.
    #[test]
    fn the_users_own_keys_in_the_entry_stay() {
        let home = temp_home("own-keys");
        let other = PlugBin::new(Path::new("/usr/local/bin/agent-gossip"))
            .expect("the test path is plain and absolute");
        let cases = [
            (
                McpEntry::mcp_servers(home.join("mcp.json")),
                r#"{"mcpServers": {"agent-gossip": {"command": "/usr/local/bin/agent-gossip", "args": ["mcp"], "env": {"A": "1"}}}}"#,
                r#""env": {"#,
            ),
            (
                McpEntry::open_code(home.join("opencode.json")),
                r#"{"mcp": {"agent-gossip": {"type": "local", "command": ["/usr/local/bin/agent-gossip", "mcp"], "enabled": false}}}"#,
                r#""enabled": false"#,
            ),
            (
                McpEntry::codex(home.join("config.toml")),
                "[mcp_servers.agent-gossip]\ncommand = \"/usr/local/bin/agent-gossip\"\nargs = [\"mcp\"]\nenabled = false\n",
                "enabled = false",
            ),
        ];
        for (mcp_entry, before, kept) in cases {
            std::fs::write(mcp_entry.path(), before).expect("the test temp directory is writable");
            let name = mcp_entry.path().display().to_string();
            assert_eq!(
                mcp_entry.presence(&other).expect("the config parses"),
                Presence::Matches,
                "{name}: an extra key is not a difference"
            );
            assert_eq!(
                mcp_entry.presence(&bin()).expect("the config parses"),
                Presence::Differs,
                "{name}: another binary is"
            );
            mcp_entry
                .install(&bin())
                .expect("the test config is writable");
            let after = std::fs::read_to_string(mcp_entry.path()).expect("the config is there");
            assert!(
                after.contains(kept),
                "{name}: the user's key stays:\n{after}"
            );
            assert_eq!(
                mcp_entry.presence(&bin()).expect("the config parses"),
                Presence::Matches,
                "{name}: the launch keys moved to the new binary"
            );
        }
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    const CODEX: &str = r#"# my codex config
model = "gpt-6"

[mcp_servers.other]
command = "other-server" # keep me
args = ["serve"]
"#;

    #[test]
    fn a_toml_config_keeps_its_comments_and_round_trips() {
        let added = upsert_toml(CODEX, &bin()).expect("the test config is valid TOML");
        assert!(added.contains("# keep me"), "comments stay:\n{added}");
        assert!(added.contains("[mcp_servers.agent-gossip]\ncommand = \"/opt/homebrew/bin/agent-gossip\"\nargs = [\"mcp\"]"), "the entry is a table of its own:\n{added}");
        assert_eq!(
            upsert_toml(&added, &bin()).expect("the written config is valid TOML"),
            added,
            "a second install changes nothing"
        );
        assert_eq!(
            rest(remove_toml(&added).expect("the written config is valid TOML")),
            CODEX,
            "removing gives back the file"
        );
        let fresh =
            upsert_toml("model = \"gpt-6\"\n", &bin()).expect("the test config is valid TOML");
        assert!(
            !fresh.contains("[mcp_servers]\n"),
            "no empty parent header:\n{fresh}"
        );
        assert_eq!(
            rest(remove_toml(&fresh).expect("the written config is valid TOML")),
            "model = \"gpt-6\"\n",
            "the parent table goes with its last entry"
        );
    }

    fn temp_home(tag: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "agent-gossip-mcp-entry-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("the test temp directory is writable");
        home
    }

    #[test]
    fn install_and_remove_restore_each_format_on_disk() {
        let home = temp_home("disk");
        let cases = [
            (
                McpEntry::mcp_servers(home.join("cursor/mcp.json")),
                Some(CURSOR),
            ),
            (
                McpEntry::open_code(home.join("opencode/opencode.json")),
                Some("{\n  \"theme\": \"dark\"\n}\n"),
            ),
            (McpEntry::codex(home.join("codex/config.toml")), Some(CODEX)),
            (
                McpEntry::mcp_servers(home.join("desktop/claude_desktop_config.json")),
                None,
            ),
        ];
        for (mcp_entry, before) in cases {
            if let Some(text) = before {
                std::fs::create_dir_all(
                    mcp_entry
                        .path()
                        .parent()
                        .expect("the test path has a parent"),
                )
                .expect("the test temp directory is writable");
                std::fs::write(mcp_entry.path(), text)
                    .expect("the test temp directory is writable");
            }
            assert_eq!(
                mcp_entry.presence(&bin()).expect("the config parses"),
                Presence::Absent,
                "{}: nothing installed yet",
                mcp_entry.path().display()
            );
            mcp_entry
                .install(&bin())
                .expect("the test config is writable");
            assert_eq!(
                mcp_entry.presence(&bin()).expect("the config parses"),
                Presence::Matches,
                "{}: installed",
                mcp_entry.path().display()
            );
            let other = PlugBin::new(Path::new("/usr/local/bin/agent-gossip"))
                .expect("the test path is plain and absolute");
            assert_eq!(
                mcp_entry.presence(&other).expect("the config parses"),
                Presence::Differs,
                "{}: another binary path differs",
                mcp_entry.path().display()
            );
            assert!(
                mcp_entry.remove().expect("the test config is writable"),
                "{}: the entry was there",
                mcp_entry.path().display()
            );
            let after = std::fs::read_to_string(mcp_entry.path()).ok();
            assert_eq!(
                after.as_deref(),
                before,
                "{}: unplug restores the file, or removes a file plug created",
                mcp_entry.path().display()
            );
            assert!(
                !mcp_entry.remove().expect("the test config is writable"),
                "{}: a second remove finds nothing",
                mcp_entry.path().display()
            );
        }
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn a_symlinked_config_is_written_at_its_target() {
        let home = temp_home("link");
        let real = home.join("dotfiles/mcp.json");
        std::fs::create_dir_all(real.parent().expect("the test path has a parent"))
            .expect("the test temp directory is writable");
        std::fs::write(&real, "{}\n").expect("the test temp directory is writable");
        let link = home.join("mcp.json");
        symlink(&real, &link).expect("the test temp directory is writable");
        McpEntry::mcp_servers(link.clone())
            .install(&bin())
            .expect("the test config is writable");
        assert!(link.is_symlink(), "the link stays a link");
        assert!(
            std::fs::read_to_string(&real)
                .expect("the target is readable")
                .contains("agent-gossip"),
            "the target holds the entry"
        );
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }
}
