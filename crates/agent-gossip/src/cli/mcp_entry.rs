use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, value};

use super::jsonc_text::JsoncText;
use super::plug_bin::PlugBin;
use super::presence::Presence;

const SERVER_NAME: &str = "agent-gossip";

/// How many symlinks a config path may pass through before its file: the
/// `ELOOP` limit of Linux, so a loop of links fails instead of spinning.
const MAX_LINKS: usize = 40;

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
    Json(JsonShape),
    /// `[mcp_servers.<name>]` with `command` and `args`: Codex.
    CodexToml,
}

#[derive(Clone, Copy, Debug)]
enum JsonShape {
    /// `{"mcpServers": {"<name>": {"command", "args"}}}`: Cursor, Claude Desktop.
    McpServers,
    /// `{"mcp": {"<name>": {"type": "local", "command": [...]}}}`: opencode.
    OpenCode,
}

/// What removing the entry leaves of the file.
#[cfg(test)]
enum Removal {
    Absent,
    Rest(String),
    /// Nothing else is in the file, so it goes; the text is what a file that
    /// must stay (a symlink's target) is left holding.
    Empty(String),
}

impl McpEntry {
    pub(crate) fn mcp_servers(path: PathBuf) -> Self {
        Self {
            path,
            format: Format::Json(JsonShape::McpServers),
        }
    }

    pub(crate) fn open_code(path: PathBuf) -> Self {
        Self {
            path,
            format: Format::Json(JsonShape::OpenCode),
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
            Format::Json(shape) => JsoncText::parse(&text)?
                .get(shape.container(), SERVER_NAME)?
                .map(|found| shape.launches(&found, bin)),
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
            Format::Json(shape) => upsert_json(&text, shape, bin),
            Format::CodexToml => upsert_toml(&text, bin),
        }
        .with_context(|| format!("editing {}", self.path.display()))?;
        write_atomic(&self.path, &updated)
    }

    /// Returns whether an entry was there to remove.
    ///
    /// # Errors
    /// The config cannot be read, does not parse, or cannot be written.
    #[cfg(test)]
    pub(crate) fn remove(&self) -> Result<bool> {
        let Some(text) = read_optional(&self.path)? else {
            return Ok(false);
        };
        let removal = match self.format {
            Format::Json(shape) => remove_json(&text, shape.container()),
            Format::CodexToml => remove_toml(&text),
        }
        .with_context(|| format!("editing {}", self.path.display()))?;
        match removal {
            Removal::Absent => Ok(false),
            Removal::Rest(rest) => write_atomic(&self.path, &rest).map(|()| true),
            // Removing a link would leave our entry in its target, a file in the user's dotfiles.
            Removal::Empty(rest) if self.path.is_symlink() => {
                write_atomic(&self.path, &rest).map(|()| true)
            }
            Removal::Empty(_) => {
                std::fs::remove_file(&self.path)
                    .with_context(|| format!("removing {}", self.path.display()))?;
                Ok(true)
            }
        }
    }
}

impl JsonShape {
    fn container(self) -> &'static str {
        match self {
            JsonShape::McpServers => "mcpServers",
            JsonShape::OpenCode => "mcp",
        }
    }

    /// The keys that launch the server: what `plug` owns in the entry.
    fn launch(self, bin: &PlugBin) -> Map<String, Value> {
        let mut map = Map::new();
        match self {
            JsonShape::McpServers => {
                map.insert("command".to_owned(), bin.as_str().into());
                map.insert("args".to_owned(), Value::from(vec!["mcp"]));
            }
            JsonShape::OpenCode => {
                map.insert("type".to_owned(), "local".into());
                map.insert("command".to_owned(), Value::from(vec![bin.as_str(), "mcp"]));
            }
        }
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
            _ if matches!(self, JsonShape::OpenCode) => {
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
/// the link stays, even when the target does not exist yet. The temp file is
/// the user's alone until it takes the mode of the file it replaces: a config
/// can hold the secrets of a server's `env`.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<()> {
    use std::io::Write as _;

    let target = link_target(path)?;
    let parent = target
        .parent()
        .context("a config path has a parent folder")?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let (staged, mut file) = crate::private_file::create_scratch(&target)
        .with_context(|| format!("creating a temp file beside {}", target.display()))?;
    let filled = file.write_all(text.as_bytes());
    let written: Result<()> = filled
        .with_context(|| format!("writing {}", staged.display()))
        .and_then(|()| keep_mode(&file, &target));
    drop(file);
    let replaced = written.and_then(|()| {
        std::fs::rename(&staged, &target).with_context(|| format!("replacing {}", target.display()))
    });
    if replaced.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    replaced
}

/// Give `staged` the mode of `target`, the config it replaces; a new config
/// keeps the private mode it was made with.
fn keep_mode(staged: &std::fs::File, target: &Path) -> Result<()> {
    let Ok(metadata) = std::fs::metadata(target) else {
        return Ok(());
    };
    staged
        .set_permissions(metadata.permissions())
        .with_context(|| format!("copying the mode of {}", target.display()))
}

/// The file at the end of the symlinks from `path`, which need not exist.
fn link_target(path: &Path) -> Result<PathBuf> {
    let mut target = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        match std::fs::read_link(&target) {
            // A relative link is relative to its own folder; `join` keeps an absolute one whole.
            Ok(next) => {
                target = target
                    .parent()
                    .map_or_else(|| next.clone(), |folder| folder.join(&next));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                ) =>
            {
                return Ok(target);
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("reading the link {}", target.display()));
            }
        }
    }
    bail!(
        "{} passes through more than {MAX_LINKS} links",
        path.display()
    )
}

fn upsert_json(text: &str, shape: JsonShape, bin: &PlugBin) -> Result<String> {
    let mut config = JsoncText::parse(text)?;
    let existing = config.get(shape.container(), SERVER_NAME)?;
    let entry = shape.merged(existing, bin);
    config.set(shape.container(), SERVER_NAME, &entry)?;
    Ok(config.into_string())
}

#[cfg(test)]
fn remove_json(text: &str, container: &str) -> Result<Removal> {
    let mut config = JsoncText::parse(text)?;
    if !config.remove(container, SERVER_NAME)? {
        return Ok(Removal::Absent);
    }
    Ok(if config.is_empty() {
        Removal::Empty(config.into_string())
    } else {
        Removal::Rest(config.into_string())
    })
}

fn parse_toml(text: &str) -> Result<DocumentMut> {
    text.parse().context("the config is not valid TOML")
}

/// `mcp_servers` of a Codex config, as a table or an inline table; `None`
/// when the config has none.
fn toml_servers(doc: &DocumentMut) -> Result<Option<&dyn TableLike>> {
    doc.get("mcp_servers")
        .map(|servers| {
            servers
                .as_table_like()
                .context("`mcp_servers` is not a table")
        })
        .transpose()
}

fn toml_entry_matches(text: &str, bin: &PlugBin) -> Result<Option<bool>> {
    let doc = parse_toml(text)?;
    let Some(entry) = toml_servers(&doc)?.and_then(|servers| servers.get(SERVER_NAME)) else {
        return Ok(None);
    };
    let entry = entry
        .as_table_like()
        .context("the agent-gossip entry is not a table")?;
    let command = entry.get("command").and_then(Item::as_str);
    // An entry that is not a string makes the list another list, not a shorter one.
    let array = entry.get("args").and_then(Item::as_array);
    let args: Option<Vec<&str>> =
        array.and_then(|array| array.iter().map(toml_edit::Value::as_str).collect());
    Ok(Some(
        command == Some(bin.as_str()) && args.as_deref() == Some(&["mcp"][..]),
    ))
}

fn upsert_toml(text: &str, bin: &PlugBin) -> Result<String> {
    let mut doc = parse_toml(text)?;
    // Implicit, so the file gains `[mcp_servers.agent-gossip]` alone, with no empty
    // `[mcp_servers]` header above it.
    let servers = doc.entry("mcp_servers").or_insert_with(|| {
        let mut servers = Table::new();
        servers.set_implicit(true);
        Item::Table(servers)
    });
    // The entry takes the form of its parent: a `[table]` in a table, `{ ... }` in an inline one.
    let entry: &mut dyn TableLike = match servers {
        Item::Table(servers) => {
            let entry = servers.entry(SERVER_NAME);
            entry
                .or_insert_with(|| Item::Table(Table::new()))
                .as_table_like_mut()
        }
        Item::Value(toml_edit::Value::InlineTable(servers)) => {
            let entry = servers.entry(SERVER_NAME);
            let inline = entry.or_insert(toml_edit::Value::InlineTable(InlineTable::new()));
            inline
                .as_inline_table_mut()
                .map(|table| table as &mut dyn TableLike)
        }
        Item::None | Item::Value(_) | Item::ArrayOfTables(_) => {
            bail!("`mcp_servers` is not a table")
        }
    }
    .context("the agent-gossip entry is not a table")?;
    // Only the launch keys are set, so a user's own keys in the entry (`env`, `enabled`) stay.
    entry.insert("command", value(bin.as_str()));
    entry.insert("args", value(Array::from_iter(["mcp"])));
    Ok(doc.to_string())
}

#[cfg(test)]
fn remove_toml(text: &str) -> Result<Removal> {
    let mut doc = parse_toml(text)?;
    // What `presence` reports unreadable, removal does not call absent: it is not ours to judge.
    let Some(servers) = doc.get_mut("mcp_servers") else {
        return Ok(Removal::Absent);
    };
    let servers = servers
        .as_table_like_mut()
        .context("`mcp_servers` is not a table")?;
    let Some(entry) = servers.get(SERVER_NAME) else {
        return Ok(Removal::Absent);
    };
    if !entry.is_table_like() {
        bail!("the agent-gossip entry is not a table");
    }
    servers.remove(SERVER_NAME);
    if servers.is_empty() {
        doc.remove("mcp_servers");
    }
    let rest = doc.to_string();
    Ok(if rest.trim().is_empty() {
        Removal::Empty(rest)
    } else {
        Removal::Rest(rest)
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use super::{
        JsonShape, McpEntry, Removal, remove_json, remove_toml, toml_entry_matches, upsert_json,
        upsert_toml,
    };
    use crate::cli::plug_bin::PlugBin;
    use crate::cli::presence::Presence;

    fn bin() -> PlugBin {
        PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip"))
            .expect("the test path is plain and absolute")
    }

    fn rest(removal: Removal) -> String {
        match removal {
            Removal::Rest(text) => text,
            Removal::Absent | Removal::Empty(_) => {
                panic!("the other entries stay, so the file stays")
            }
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
        let added = upsert_json(CURSOR, JsonShape::McpServers, &bin())
            .expect("the test config is valid JSON");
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
        let again = upsert_json(&added, JsonShape::McpServers, &bin())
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
        let created = upsert_json("", JsonShape::McpServers, &bin())
            .expect("an empty file is an empty config");
        assert!(
            matches!(
                remove_json(&created, "mcpServers").expect("the written config is valid JSON"),
                Removal::Empty(_)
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
            let added = upsert_json(before, JsonShape::McpServers, &bin())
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
        let added = upsert_json("// my servers\n{}\n", JsonShape::OpenCode, &bin())
            .expect("a JSONC file is edited in place");
        assert!(
            added.starts_with("// my servers\n"),
            "the comment stays:\n{added}"
        );
        assert!(
            upsert_json(r#"{"mcp": []}"#, JsonShape::OpenCode, &bin()).is_err(),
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

    #[test]
    fn a_toml_entry_with_a_non_string_arg_differs() {
        let entry = "[mcp_servers.agent-gossip]\ncommand = \"/opt/homebrew/bin/agent-gossip\"\nargs = [\"mcp\", 123]\n";
        assert_eq!(
            toml_entry_matches(entry, &bin()).expect("the test config is valid TOML"),
            Some(false),
            "a number in `args` is passed to the server, so the entry is not ours"
        );
    }

    /// `presence` and `install` agree on what `mcp_servers` may be: a
    /// value that is no table is an error for both, never "not set up" for one.
    #[test]
    fn mcp_servers_as_an_inline_table_is_edited_and_as_a_value_refused() {
        let inline = "mcp_servers = { other = { command = \"other\" } }\n";
        assert_eq!(
            toml_entry_matches(inline, &bin()).expect("TOML lets `mcp_servers` be written inline"),
            None,
            "no entry yet"
        );
        let added = upsert_toml(inline, &bin()).expect("an inline table takes the entry");
        assert_eq!(
            toml_entry_matches(&added, &bin()).expect("the written config is valid TOML"),
            Some(true),
            "the entry reads back:\n{added}"
        );
        assert_eq!(
            rest(remove_toml(&added).expect("the written config is valid TOML")),
            inline,
            "removing gives back the file"
        );
        for broken in ["mcp_servers = 1\n", "[mcp_servers]\nagent-gossip = \"x\"\n"] {
            assert!(
                toml_entry_matches(broken, &bin()).is_err(),
                "presence reports {broken:?} as unreadable"
            );
            assert!(
                upsert_toml(broken, &bin()).is_err(),
                "install refuses {broken:?}"
            );
            assert!(
                remove_toml(broken).is_err(),
                "removal reports {broken:?} too, never calls it absent"
            );
        }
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
                "{}: removal restores the file, or removes a file plug created",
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
        assert!(
            McpEntry::mcp_servers(link.clone())
                .remove()
                .expect("the test config is writable"),
            "the entry was there"
        );
        assert!(
            link.is_symlink(),
            "removal keeps the link of a dotfiles repo"
        );
        let left = std::fs::read_to_string(&real).expect("the target is readable");
        assert!(
            !left.contains("agent-gossip"),
            "the entry leaves the target, not just the link:\n{left}"
        );
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    #[test]
    fn a_link_to_a_config_not_made_yet_stays_a_link() {
        let home = temp_home("dangling");
        let real = home.join("dotfiles/codex.toml");
        std::fs::create_dir_all(real.parent().expect("the test path has a parent"))
            .expect("the test temp directory is writable");
        let link = home.join("config.toml");
        symlink("dotfiles/codex.toml", &link).expect("the test temp directory is writable");
        McpEntry::codex(link.clone())
            .install(&bin())
            .expect("the test config is writable");
        assert!(link.is_symlink(), "the link is not replaced by a file");
        assert!(
            std::fs::read_to_string(&real)
                .expect("the relative link's target was made")
                .contains("[mcp_servers.agent-gossip]"),
            "the target holds the entry"
        );
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }

    /// A config can hold a server's `env` secrets: a rewrite keeps the mode
    /// the user gave it, and a new one is the user's alone.
    #[test]
    fn a_rewrite_keeps_a_private_mode_and_a_new_config_is_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let home = temp_home("mode");
        let kept = home.join("mcp.json");
        std::fs::write(&kept, "{}\n").expect("the test temp directory is writable");
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o640))
            .expect("the test file is the user's");
        let fresh = home.join("new/mcp.json");
        for path in [&kept, &fresh] {
            McpEntry::mcp_servers(path.clone())
                .install(&bin())
                .expect("the test config is writable");
        }
        let mode = |path: &Path| {
            std::fs::metadata(path)
                .expect("the config was written")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&kept), 0o640, "the user's mode stays");
        assert_eq!(mode(&fresh), 0o600, "no other user reads a new config");
        std::fs::remove_dir_all(&home).expect("the test temp directory is writable");
    }
}
