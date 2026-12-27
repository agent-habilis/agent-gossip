use std::borrow::Cow;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use include_dir::Dir;

use super::plug_bin::PlugBin;
use super::presence::Presence;

/// Stands for the binary path in a plugin's files; `plug` writes the real path
/// in its place, so a plugin never depends on the harness's `PATH`.
const BIN_PLACEHOLDER: &str = "{{AGENT_GOSSIP_BIN}}";

/// One plugin folder embedded in the binary, and where `plug` installs it.
pub(crate) struct HarnessPlugin {
    embedded: &'static Dir<'static>,
    dest: PathBuf,
}

impl HarnessPlugin {
    pub(crate) fn new(embedded: &'static Dir<'static>, dest: PathBuf) -> Self {
        Self { embedded, dest }
    }

    pub(crate) fn dest(&self) -> &Path {
        &self.dest
    }

    /// Whether the folder in the plugin's place belongs to another plugin, by
    /// the `name` in its manifest: `plug` leaves such a folder
    /// alone. A plugin with no manifest (the pi extension) claims its folder
    /// by its path alone.
    pub(crate) fn foreign(&self) -> bool {
        let Some((manifest, ours)) = MANIFESTS.iter().find_map(|relative| {
            let file = self
                .embedded
                .get_file(self.embedded.path().join(relative))?;
            Some((*relative, manifest_name(file.contents())?))
        }) else {
            return false;
        };
        let present = self.dest.is_symlink() || self.dest.exists();
        let theirs = std::fs::read(self.dest.join(manifest))
            .ok()
            .and_then(|bytes| manifest_name(&bytes));
        present && theirs.as_deref() != Some(ours.as_str())
    }

    /// Only what `plug` writes must match: a file the harness adds in the
    /// folder (a cache, generated types) is not a difference.
    pub(crate) fn presence(&self, bin: &PlugBin) -> Presence {
        if !(self.dest.is_symlink() || self.dest.exists()) {
            Presence::Absent
        } else if dir_matches(self.embedded, &self.dest, bin) {
            Presence::Matches
        } else {
            Presence::Differs
        }
    }

    /// Replace the folder with a fresh copy, so a file a newer plugin dropped
    /// does not linger. The copy is written beside the folder and renamed into
    /// place, so the harness never loads a half-written plugin. The caller
    /// holds the plug lock ([`super::plug_lock::hold`]), so no other sync
    /// writes these folders meanwhile.
    ///
    /// # Errors
    /// The folder belongs to another plugin, or cannot be removed or written.
    pub(crate) fn install(&self, bin: &PlugBin) -> Result<()> {
        if self.foreign() {
            anyhow::bail!("{} belongs to another plugin", self.dest.display());
        }
        let staged = self.sibling("new");
        let _ = std::fs::remove_dir_all(&staged);
        write_dir(self.embedded, &staged, bin)?;
        let outcome = self.swap_in(&staged);
        let _ = std::fs::remove_dir_all(&staged);
        outcome
    }

    fn swap_in(&self, staged: &Path) -> Result<()> {
        let dest = &self.dest;
        if dest.is_symlink() || dest.is_file() {
            self.remove()?;
        }
        let old = self.sibling("old");
        let _ = std::fs::remove_dir_all(&old);
        match std::fs::rename(dest, &old) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("moving {} aside", dest.display()));
            }
        }
        std::fs::rename(staged, dest).with_context(|| format!("installing {}", dest.display()))?;
        let _ = std::fs::remove_dir_all(&old);
        Ok(())
    }

    /// A hidden folder beside the destination.
    fn sibling(&self, role: &str) -> PathBuf {
        let name = file_name(&self.dest).to_string_lossy();
        self.dest
            .with_file_name(format!(".{name}.agent-gossip.{role}"))
    }

    /// Returns whether the folder was there.
    ///
    /// # Errors
    /// The folder cannot be removed.
    pub(crate) fn remove(&self) -> Result<bool> {
        if self.foreign() {
            return Ok(false);
        }
        let path = &self.dest;
        if path.is_symlink() || path.is_file() {
            std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
            Ok(true)
        } else if path.is_dir() {
            std::fs::remove_dir_all(path)
                .with_context(|| format!("removing {}", path.display()))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// Where a plugin keeps the manifest that names it: Claude Code's, then agy's.
const MANIFESTS: &[&str] = &[".claude-plugin/plugin.json", "plugin.json"];

fn manifest_name(bytes: &[u8]) -> Option<String> {
    let manifest: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    Some(manifest.get("name")?.as_str()?.to_owned())
}

fn rendered<'bytes>(contents: &'bytes [u8], bin: &PlugBin) -> Cow<'bytes, [u8]> {
    match std::str::from_utf8(contents) {
        Ok(text) if text.contains(BIN_PLACEHOLDER) => {
            let pieces: Vec<&str> = text.split(BIN_PLACEHOLDER).collect();
            Cow::Owned(pieces.join(bin.as_str()).into_bytes())
        }
        Ok(_) | Err(_) => Cow::Borrowed(contents),
    }
}

fn file_name(path: &Path) -> &std::ffi::OsStr {
    path.file_name()
        .expect("an embedded entry below the root has a name")
}

fn dir_matches(dir: &Dir<'_>, dest: &Path, bin: &PlugBin) -> bool {
    let files_match: bool = dir.files().all(|file| {
        std::fs::read(dest.join(file_name(file.path())))
            .is_ok_and(|on_disk| on_disk == *rendered(file.contents(), bin))
    });
    files_match
        && dir
            .dirs()
            .all(|sub| dir_matches(sub, &dest.join(file_name(sub.path())), bin))
}

fn write_dir(dir: &Dir<'_>, dest: &Path, bin: &PlugBin) -> Result<()> {
    std::fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;
    for file in dir.files() {
        let target = dest.join(file_name(file.path()));
        std::fs::write(&target, rendered(file.contents(), bin))
            .with_context(|| format!("writing {}", target.display()))?;
    }
    for sub in dir.dirs() {
        write_dir(sub, &dest.join(file_name(sub.path())), bin)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::HarnessPlugin;
    use crate::cli::agent::{AGY_PLUGIN, CLAUDE_CODE_PLUGIN, CLAUDE_CODE_UI_PLUGIN, PI_EXTENSION};
    use crate::cli::plug_bin::PlugBin;
    use crate::cli::presence::Presence;

    fn bin() -> PlugBin {
        PlugBin::new(Path::new("/opt/homebrew/bin/agent-gossip"))
            .expect("the test path is plain and absolute")
    }

    #[test]
    fn every_plugin_installs_with_the_binary_path_and_no_placeholder() {
        let root = std::env::temp_dir().join(format!(
            "agent-gossip-harness-plugin-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let plugins = [
            (
                HarnessPlugin::new(&CLAUDE_CODE_PLUGIN, root.join("claude")),
                Some(".mcp.json"),
            ),
            // The companion only draws rows: it runs no binary.
            (
                HarnessPlugin::new(&CLAUDE_CODE_UI_PLUGIN, root.join("claude-ui")),
                None,
            ),
            (
                HarnessPlugin::new(&AGY_PLUGIN, root.join("agy")),
                Some("mcp_config.json"),
            ),
            (
                HarnessPlugin::new(&PI_EXTENSION, root.join("pi")),
                Some("gossip-core.ts"),
            ),
        ];
        for (plugin, bin_file) in plugins {
            let name = plugin.dest().display().to_string();
            assert_eq!(
                plugin.presence(&bin()),
                Presence::Absent,
                "{name}: nothing installed yet"
            );
            plugin
                .install(&bin())
                .expect("the test temp directory is writable");
            assert_eq!(
                plugin.presence(&bin()),
                Presence::Matches,
                "{name}: a fresh install matches"
            );
            if let Some(bin_file) = bin_file {
                let text = std::fs::read_to_string(plugin.dest().join(bin_file))
                    .expect("the plugin carries the file");
                assert!(
                    text.contains("/opt/homebrew/bin/agent-gossip"),
                    "{bin_file} names the binary:\n{text}"
                );
                assert!(
                    !text.contains("{{AGENT_GOSSIP_BIN}}"),
                    "{bin_file} keeps no placeholder"
                );
                let other = PlugBin::new(Path::new("/usr/local/bin/agent-gossip"))
                    .expect("the test path is plain and absolute");
                assert_eq!(
                    plugin.presence(&other),
                    Presence::Differs,
                    "{bin_file}: another binary path is a difference"
                );
            }
            std::fs::write(plugin.dest().join("cache.json"), "{}")
                .expect("the test temp directory is writable");
            assert_eq!(
                plugin.presence(&bin()),
                Presence::Matches,
                "{name}: a file the harness adds is no difference"
            );
            assert!(
                plugin
                    .remove()
                    .expect("the test temp directory is writable"),
                "{name}: removed"
            );
            assert_eq!(plugin.presence(&bin()), Presence::Absent, "{name}: gone");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Syncs that run at once, each under the plug lock as `plug` takes it,
    /// land a whole copy, drop the stale files of the old one, and leave no
    /// staging folder behind. The lock is in a runtime folder of the test, so
    /// the test neither waits on a live session's sync nor leaves `plug.lock`
    /// in the live runtime folder.
    #[test]
    fn concurrent_installs_leave_one_whole_copy() {
        let root =
            std::env::temp_dir().join(format!("agent-gossip-harness-swap-{}", std::process::id()));
        let runtime = std::env::temp_dir().join(format!(
            "agent-gossip-harness-swap-runtime-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&runtime);
        let dest = root.join("gossip");
        std::fs::create_dir_all(&dest).expect("the test temp directory is writable");
        std::fs::write(dest.join("stale.ts"), "old").expect("the test temp directory is writable");
        // An older install of ours carries our manifest; a folder without it is another plugin's.
        std::fs::create_dir_all(dest.join(".claude-plugin"))
            .expect("the test temp directory is writable");
        std::fs::write(
            dest.join(".claude-plugin/plugin.json"),
            r#"{"name":"gossip"}"#,
        )
        .expect("the test temp directory is writable");
        let install = || {
            let _lock = super::super::plug_lock::hold_in(&runtime)
                .expect("the test temp directory is writable");
            HarnessPlugin::new(&CLAUDE_CODE_PLUGIN, dest.clone())
                .install(&bin())
                .expect("each concurrent install succeeds");
        };
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(install);
            }
        });
        let plugin = HarnessPlugin::new(&CLAUDE_CODE_PLUGIN, dest.clone());
        assert_eq!(
            plugin.presence(&bin()),
            Presence::Matches,
            "a whole copy is in place"
        );
        assert!(
            !dest.join("stale.ts").exists(),
            "the old copy's file is gone"
        );
        let entries = std::fs::read_dir(&root).expect("the install keeps the root folder");
        let names = entries.flatten().map(|entry| entry.file_name());
        let leftovers: Vec<_> = names.filter(|name| name != "gossip").collect();
        assert!(
            leftovers.is_empty(),
            "no staging folder is left: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&runtime);
    }

    #[test]
    fn the_embedded_plugins_hold_no_tests_docs_or_type_stubs() {
        for (name, dir) in [
            ("claude-code", &CLAUDE_CODE_PLUGIN),
            ("claude-code-ui", &CLAUDE_CODE_UI_PLUGIN),
            ("agy", &AGY_PLUGIN),
            ("pi", &PI_EXTENSION),
        ] {
            for skipped in [
                "tests",
                "README.md",
                "tsconfig.json",
                "node_modules",
                ".claude-plugin/types",
            ] {
                assert!(
                    dir.get_entry(skipped).is_none(),
                    "{name}: the binary must not carry {skipped}"
                );
            }
        }
    }

    /// A harness tells an upgraded plugin by its version, so every manifest
    /// carries the version of the binary that installs it.
    #[test]
    fn every_embedded_manifest_carries_the_binary_version() {
        for (name, dir, manifest) in [
            (
                "claude-code",
                &CLAUDE_CODE_PLUGIN,
                ".claude-plugin/plugin.json",
            ),
            (
                "claude-code-ui",
                &CLAUDE_CODE_UI_PLUGIN,
                ".claude-plugin/plugin.json",
            ),
            ("agy", &AGY_PLUGIN, "plugin.json"),
        ] {
            let text = dir
                .get_file(manifest)
                .and_then(|file| file.contents_utf8())
                .unwrap_or_else(|| panic!("{name} carries {manifest}"));
            let parsed: serde_json::Value =
                serde_json::from_str(text).expect("a staged manifest is JSON");
            assert_eq!(
                parsed.get("version").and_then(serde_json::Value::as_str),
                Some(env!("CARGO_PKG_VERSION")),
                "{name}: build.rs stamps {manifest}"
            );
        }
    }

    #[test]
    fn the_plugins_that_deliver_messages_start_the_server_in_plugin_push_mode() {
        for (name, dir, file) in [
            ("claude-code", &CLAUDE_CODE_PLUGIN, ".mcp.json"),
            ("agy", &AGY_PLUGIN, "mcp_config.json"),
            ("pi", &PI_EXTENSION, "index.ts"),
        ] {
            let text = dir
                .get_file(file)
                .and_then(|file| file.contents_utf8())
                .unwrap_or_else(|| panic!("{name} carries {file}"));
            assert!(
                text.contains("--plugin-push"),
                "{name}: without --plugin-push the agent gets a bell too and wakes twice per message"
            );
        }
    }
}
