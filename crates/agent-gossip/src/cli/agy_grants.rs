use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::value::RawValue;

use super::jsonc_text::JsoncText;
use super::mcp_entry;
use super::presence::Presence;

/// agy asks before every MCP tool call, in every conversation, and ignores an
/// `allow` from a plugin's own hook; a grant in the person's `settings.json`
/// is the one thing that stops the prompt. It takes no wildcard, so each tool
/// gets its own `mcp(<server>/<tool>)` entry.
pub(crate) struct AgyGrants {
    path: PathBuf,
    /// `mcp(<server>/`, the start of every grant of ours, so a grant for a
    /// tool the server no longer has is found and dropped.
    prefix: String,
    wanted: Vec<String>,
}

impl AgyGrants {
    /// `server` is the name agy gives the plugin's MCP server:
    /// `<plugin folder>_agent-gossip`.
    pub(crate) fn new(path: PathBuf, server: &str, tools: &[String]) -> Self {
        let prefix = format!("mcp({server}/");
        let wanted = tools
            .iter()
            .map(|tool| format!("{prefix}{tool})"))
            .collect();
        Self {
            path,
            prefix,
            wanted,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// # Errors
    /// The settings cannot be read, or do not parse.
    pub(crate) fn presence(&self) -> Result<Presence> {
        let Some(text) = mcp_entry::read_optional(&self.path)? else {
            return Ok(Presence::Absent);
        };
        let mut ours: Vec<String> = Vec::new();
        for grant in allow_list(&text)? {
            if self.is_ours(&grant) {
                ours.push(grant.text);
            }
        }
        let all_wanted = self.wanted.iter().all(|grant| ours.contains(grant));
        Ok(if ours.is_empty() {
            Presence::Absent
        } else if all_wanted && ours.len() == self.wanted.len() {
            Presence::Matches
        } else {
            Presence::Differs
        })
    }

    /// Adds the missing grants and drops ours that name a tool no longer
    /// served; every other entry and key stays as it was.
    ///
    /// # Errors
    /// The settings cannot be read, do not parse, or cannot be written.
    pub(crate) fn install(&self) -> Result<()> {
        let text = mcp_entry::read_optional(&self.path)?.unwrap_or_default();
        let mut allow = self.others(&text)?;
        for grant in &self.wanted {
            allow.push(Grant::new(grant)?);
        }
        let updated = with_allow(&text, &allow)
            .with_context(|| format!("editing {}", self.path.display()))?;
        mcp_entry::write_atomic(&self.path, &updated)
    }

    /// Returns whether any grant of ours was there to remove. Settings left
    /// with nothing in them go, as a file `install` made holds only our grants;
    /// a symlinked one keeps its link.
    ///
    /// # Errors
    /// The settings cannot be read, do not parse, or cannot be written.
    pub(crate) fn remove(&self) -> Result<bool> {
        let Some(text) = mcp_entry::read_optional(&self.path)? else {
            return Ok(false);
        };
        let total = allow_list(&text)?.len();
        let kept = self.others(&text)?;
        if kept.len() == total {
            return Ok(false);
        }
        let updated =
            with_allow(&text, &kept).with_context(|| format!("editing {}", self.path.display()))?;
        if JsoncText::parse(&updated)?.is_empty() && !self.path.is_symlink() {
            std::fs::remove_file(&self.path)
                .with_context(|| format!("removing {}", self.path.display()))?;
            return Ok(true);
        }
        mcp_entry::write_atomic(&self.path, &updated).map(|()| true)
    }

    fn is_ours(&self, grant: &Grant) -> bool {
        grant.text.starts_with(&self.prefix)
    }

    /// The grants that are not ours, as the file has them.
    fn others(&self, text: &str) -> Result<Vec<Grant>> {
        let allow = allow_list(text)?;
        Ok(allow
            .into_iter()
            .filter(|grant| !self.is_ours(grant))
            .collect())
    }
}

/// One entry of `permissions.allow`: its text, and the JSON it was written
/// as, so an entry that is not ours is written back byte for byte (agy
/// escapes `<`, `>` and `&` as `\u003c`, `\u003e` and `\u0026`, serde does not).
struct Grant {
    text: String,
    raw: Box<RawValue>,
}

impl Grant {
    fn new(text: &str) -> Result<Self> {
        let raw = RawValue::from_string(serde_json::to_string(text)?)?;
        Ok(Self {
            text: text.to_owned(),
            raw,
        })
    }
}

fn allow_list(text: &str) -> Result<Vec<Grant>> {
    let config = JsoncText::parse(text)?;
    let Some(allow) = config.get_plain("permissions", "allow")? else {
        return Ok(Vec::new());
    };
    let entries: Vec<Box<RawValue>> =
        serde_json::from_str(&allow).context("`permissions.allow` is not a list")?;
    entries
        .into_iter()
        .map(|raw| {
            let grant: String = serde_json::from_str(raw.get())
                .context("`permissions.allow` holds an entry that is not a string")?;
            Ok(Grant { text: grant, raw })
        })
        .collect()
}

/// `text` with `permissions.allow` set to `allow`, every other byte as it
/// was, comments included. An empty list goes, and so does a `permissions`
/// left empty, so removing every grant of ours gives back a file that had
/// none.
fn with_allow(text: &str, allow: &[Grant]) -> Result<String> {
    let mut config = JsoncText::parse(text)?;
    if allow.is_empty() {
        config.remove("permissions", "allow")?;
    } else {
        let list = raw_list(allow, config.indent(), config.newline());
        config.set_raw("permissions", "allow", &list)?;
    }
    Ok(config.into_string())
}

/// The list at the depth of `permissions.allow`, each entry as it was
/// written.
fn raw_list(allow: &[Grant], indent: &str, newline: &str) -> String {
    let items: Vec<&str> = allow.iter().map(|grant| grant.raw.get()).collect();
    let item_indent = indent.repeat(3);
    format!(
        "[{newline}{item_indent}{}{newline}{}]",
        items.join(&format!(",{newline}{item_indent}")),
        indent.repeat(2)
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::AgyGrants;
    use crate::cli::presence::Presence;

    const SETTINGS: &str = r#"{
  "model": "Gemini 4 Carbon (Medium)",
  "permissions": {
    "allow": [
      "command(ls)",
      "command(make 2\u003e/dev/null \u0026\u0026 echo ok)",
      "mcp(github/list_issues)"
    ]
  },
  "trustedWorkspaces": [
    "/Users/me"
  ]
}
"#;

    fn temp_settings(tag: &str, text: Option<&str>) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("agent-gossip-agy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        let path = dir.join("settings.json");
        if let Some(text) = text {
            std::fs::write(&path, text).expect("the test temp directory is writable");
        }
        path
    }

    fn grants(path: PathBuf, tools: &[&str]) -> AgyGrants {
        let tools: Vec<String> = tools.iter().map(|tool| (*tool).to_owned()).collect();
        AgyGrants::new(path, "gossip_agent-gossip", &tools)
    }

    #[test]
    fn install_then_remove_gives_back_the_settings_byte_for_byte() {
        let path = temp_settings("round-trip", Some(SETTINGS));
        let gossip = grants(path.clone(), &["join_gossip", "ping"]);
        assert_eq!(
            gossip.presence().expect("the settings parse"),
            Presence::Absent,
            "no grant yet"
        );

        gossip.install().expect("the settings are writable");
        let installed = std::fs::read_to_string(&path).expect("the settings were written");
        assert!(
            installed.contains("\"mcp(gossip_agent-gossip/join_gossip)\""),
            "{installed}"
        );
        assert!(
            installed.contains("\"command(ls)\""),
            "the person's grants stay: {installed}"
        );
        assert!(
            installed.contains("\"trustedWorkspaces\""),
            "other keys stay: {installed}"
        );
        assert_eq!(
            gossip.presence().expect("the settings parse"),
            Presence::Matches,
            "all granted"
        );

        gossip.install().expect("the settings are writable");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the settings were written"),
            installed,
            "a second install changes nothing"
        );

        assert!(
            gossip.remove().expect("the settings are writable"),
            "there were grants to remove"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("the settings were written"),
            SETTINGS,
            "remove undoes install exactly"
        );
        assert!(
            !gossip.remove().expect("the settings parse"),
            "nothing left to remove"
        );
    }

    /// A settings file with comments keeps them: only the allow list changes.
    #[test]
    fn comments_in_the_settings_survive_install_and_remove() {
        let commented = "{\n  // my agy settings\n  \"model\": \"auto\", /* pinned */\n  \"permissions\": {\n    \"allow\": [\n      \"command(ls)\", // safe\n    ],\n  },\n}\n";
        let path = temp_settings("comments", Some(commented));
        let gossip = grants(path.clone(), &["ping"]);
        gossip.install().expect("the settings are writable");
        let installed = std::fs::read_to_string(&path).expect("the settings were written");
        assert!(installed.contains("// my agy settings"), "{installed}");
        assert!(installed.contains("/* pinned */"), "{installed}");
        assert!(
            installed.contains("\"mcp(gossip_agent-gossip/ping)\""),
            "{installed}"
        );
        assert_eq!(
            gossip.presence().expect("the settings parse"),
            Presence::Matches,
            "the grant reads back"
        );
        assert!(
            gossip.remove().expect("the settings are writable"),
            "there was a grant to remove"
        );
        let removed = std::fs::read_to_string(&path).expect("the settings were written");
        assert!(removed.contains("// my agy settings"), "{removed}");
        assert!(removed.contains("\"command(ls)\""), "{removed}");
        assert!(!removed.contains("gossip_agent-gossip"), "{removed}");
    }

    #[test]
    fn a_grant_for_a_tool_no_longer_served_is_dropped_and_shows_as_out_of_date() {
        let path = temp_settings("stale", Some(SETTINGS));
        grants(path.clone(), &["join_gossip", "old_tool"])
            .install()
            .expect("the settings are writable");
        let current = grants(path.clone(), &["join_gossip", "ping"]);
        assert_eq!(
            current.presence().expect("the settings parse"),
            Presence::Differs,
            "old_tool is stale"
        );

        current.install().expect("the settings are writable");
        let text = std::fs::read_to_string(&path).expect("the settings were written");
        assert!(!text.contains("old_tool"), "the stale grant goes: {text}");
        assert_eq!(
            current.presence().expect("the settings parse"),
            Presence::Matches,
            "now current"
        );
    }

    #[test]
    fn settings_with_no_permissions_get_them_and_lose_them_again() {
        let bare = "{\n  \"model\": \"auto\"\n}\n";
        let path = temp_settings("bare", Some(bare));
        let gossip = grants(path.clone(), &["ping"]);
        gossip.install().expect("the settings are writable");
        assert_eq!(
            gossip.presence().expect("the settings parse"),
            Presence::Matches,
            "granted"
        );
        gossip.remove().expect("the settings are writable");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the settings were written"),
            bare,
            "the permissions the install added go with it"
        );

        let missing = temp_settings("missing", None);
        let made = grants(missing.clone(), &["ping"]);
        assert_eq!(
            made.presence().expect("no file is no grant"),
            Presence::Absent,
            "no file"
        );
        made.install().expect("the settings are writable");
        assert!(
            made.remove().expect("the settings are writable"),
            "there was a grant to remove"
        );
        assert!(
            !missing.exists(),
            "settings that held only our grants go with them"
        );
    }

    #[test]
    fn settings_that_are_not_json_are_refused() {
        let path = temp_settings("broken", Some("not json"));
        let gossip = grants(path.clone(), &["ping"]);
        assert!(gossip.presence().is_err(), "a broken file is reported");
        assert!(gossip.install().is_err(), "and never rewritten");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the file is there"),
            "not json",
            "left alone"
        );
    }
}
