#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::SystemTime;

use agent_gossip_test_fixtures::bin;

/// The line an old skill's failing call prints on stderr, word for word: the
/// user reads it in the harness after an upgrade they made with brew alone.
const UPGRADED: &str = "agent-gossip was upgraded: the gossip-* skills are replaced by the gossip plugin and MCP server. Start a new session (Claude Code: /reload-plugins), then ask the agent to join a gossip; if it has no gossip tools, run `agent-gossip plug`. Rooms from before the upgrade must be joined again.";

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/retired-skills");

/// The folder of the Claude Desktop config, as the binary looks for it.
#[cfg(target_os = "macos")]
const CLAUDE_DESKTOP_DIR: &str = "Library/Application Support/Claude";
#[cfg(not(target_os = "macos"))]
const CLAUDE_DESKTOP_DIR: &str = ".config/Claude";

/// A temp `$HOME` and runtime base of their own, so the plug lock and every
/// file a run writes belong to this test alone.
struct Machine {
    home: PathBuf,
    base: PathBuf,
}

impl Machine {
    /// A machine with Claude Code, Codex, Cursor and Claude Desktop, and
    /// nothing installed.
    fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("agent-gossip-migrate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        for agent in [".claude", ".codex", ".cursor", CLAUDE_DESKTOP_DIR] {
            std::fs::create_dir_all(home.join(agent)).expect("the temp dir is writable");
        }
        Self {
            home,
            base: root.join("run"),
        }
    }

    /// The same machine with the 17 skills that `plug` 0.20.0 wrote under
    /// Claude Code's skill root.
    fn with_old_install(tag: &str) -> Self {
        let machine = Self::new(tag);
        for entry in std::fs::read_dir(FIXTURES).expect("the fixtures are checked in") {
            let name = entry.expect("the fixtures folder lists").file_name();
            let dir = machine.skills().join(&name);
            std::fs::create_dir_all(&dir).expect("the temp dir is writable");
            std::fs::copy(
                Path::new(FIXTURES).join(&name).join("SKILL.md"),
                dir.join("SKILL.md"),
            )
            .expect("the fixture copies");
        }
        machine
    }

    fn skills(&self) -> PathBuf {
        self.home.join(".claude/skills")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(bin());
        command
            .env("HOME", &self.home)
            .env("AGENT_GOSSIP_RUNTIME_DIR", &self.base)
            .args(args);
        command
    }

    fn spawn(&self, args: &[&str]) -> Child {
        let mut command = self.command(args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().expect("the test binary runs")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("the test binary runs")
    }

    fn retired_left(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(self.skills()) else {
            return 0;
        };
        entries
            .filter_map(Result::ok)
            .filter(|entry| is_retired_name(&entry.file_name()))
            .count()
    }

    fn claude_code_plugin(&self) -> bool {
        let plugin = self.skills().join("gossip");
        plugin.join(".claude-plugin/plugin.json").is_file() && plugin.join(".mcp.json").is_file()
    }

    /// Every path under `$HOME` with its length and modification time.
    fn snapshot(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let mut found = Vec::new();
        walk(&self.home, &mut found);
        found.sort();
        found
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(root) = self.home.parent() {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

/// How many times the run printed the upgrade line on stderr.
fn announced(output: &Output) -> usize {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| *line == UPGRADED)
        .count()
}

fn is_retired_name(name: &std::ffi::OsStr) -> bool {
    Path::new(FIXTURES).join(name).is_dir()
}

fn walk(dir: &Path, found: &mut Vec<(PathBuf, u64, SystemTime)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let modified = meta
            .modified()
            .expect("the platform keeps modification times");
        found.push((path.clone(), meta.len(), modified));
        if meta.is_dir() {
            walk(&path, found);
        }
    }
}

/// The old skills open with `agent-gossip session-file`, which this binary no
/// longer has: the migration runs anyway, and the command fails as it would
/// with no skills at all.
#[test]
fn a_command_that_no_longer_parses_still_migrates() {
    let machine = Machine::with_old_install("unparsed");
    let output = machine.run(&["session-file", "--session-pid", "1"]);

    assert_eq!(
        output.status.code(),
        Some(2),
        "a parse error exits as clap does: {output:?}"
    );
    assert_eq!(
        announced(&output),
        1,
        "the old skill's call explains itself: {output:?}"
    );
    assert_eq!(machine.retired_left(), 0, "the retired skills are gone");
    assert!(
        machine.claude_code_plugin(),
        "the Claude Code plugin and its MCP server are in"
    );
    assert!(
        !machine.home.join(".codex/config.toml").exists(),
        "codex held no retired skill, so its config is not written"
    );
    assert!(
        !machine.home.join(".cursor/mcp.json").exists(),
        "cursor held no retired skill, so its config is not written"
    );
    assert!(
        !machine
            .home
            .join(CLAUDE_DESKTOP_DIR)
            .join("claude_desktop_config.json")
            .exists(),
        "Claude Desktop never had skills, so its config is not written"
    );
}

/// Every call of an old skill that no longer parses explains itself, also
/// once the move is done, from another session, or again; any other parse
/// error is clap's alone.
#[test]
fn every_failing_old_skill_call_prints_the_line_and_nothing_else_does() {
    let machine = Machine::new("nothing-to-move");
    let pid = std::process::id().to_string();
    let first = machine.run(&["session-file", "--session-pid", &pid]);
    let again = machine.run(&["session-file", "--session-pid", &pid]);
    let rejoin = machine.run(&["join", "room", "--owner-pid", &pid]);
    let nonsense = machine.run(&["nonsense"]);

    assert_eq!(
        announced(&first),
        1,
        "nothing was left to move, and the call still explains itself"
    );
    assert_eq!(announced(&again), 1, "a later call explains itself as well");
    assert_eq!(
        announced(&rejoin),
        1,
        "an old join with --owner-pid explains itself"
    );
    assert_eq!(
        announced(&nonsense),
        0,
        "a parse error of no old skill is clap's alone: {nonsense:?}"
    );
    assert_eq!(
        nonsense.status.code(),
        Some(2),
        "clap still exits as it does"
    );
}

/// A command the old skills run, which still parses, keeps its own output and
/// exit code: the same as on a machine with nothing to migrate.
#[test]
fn a_parsed_command_migrates_and_keeps_its_own_result() {
    let clean = Machine::new("parsed-clean");
    let planted = Machine::with_old_install("parsed-planted");
    let pid = std::process::id().to_string();
    for args in [
        vec!["peers", "--gossip", "nowhere", "--nickname", "nobody"],
        vec!["bell-check", "--session-pid", pid.as_str()],
    ] {
        let expected = clean.run(&args);
        let got = planted.run(&args);
        assert_eq!(
            String::from_utf8_lossy(&got.stderr),
            String::from_utf8_lossy(&expected.stderr),
            "`{args:?}` is no old skill's call, so the move adds nothing to its stderr"
        );
        assert_eq!(
            got.stdout, expected.stdout,
            "`{args:?}` prints what it prints anyway"
        );
        assert_eq!(
            got.status.code(),
            expected.status.code(),
            "`{args:?}` exits as it does anyway"
        );
    }
    assert_eq!(
        planted.retired_left(),
        0,
        "the first command moved the install"
    );
    assert!(
        planted.claude_code_plugin(),
        "the first command installed the plugin that carries the MCP server"
    );
}

#[test]
fn a_run_after_the_migration_writes_nothing() {
    let machine = Machine::with_old_install("second");
    let pid = std::process::id().to_string();
    machine.run(&["bell-check", "--session-pid", &pid]);
    let before = machine.snapshot();
    let output = machine.run(&["bell-check", "--session-pid", &pid]);
    assert!(
        output.status.success(),
        "bell-check with no daemon succeeds: {output:?}"
    );
    assert!(
        output.stderr.is_empty(),
        "a run that moved nothing says nothing: {output:?}"
    );
    assert_eq!(
        machine.snapshot(),
        before,
        "nothing is left to migrate, so nothing is written"
    );
}

/// A skill of the user under a retired name is not ours: the silent run and
/// `plug` both leave it.
#[test]
fn a_users_namesake_survives_the_migration_and_plug() {
    let machine = Machine::with_old_install("namesake");
    let own = machine.skills().join("gossip-join/SKILL.md");
    std::fs::write(&own, "My own join, which runs `agent-gossip join`.\n")
        .expect("the temp dir is writable");
    let pid = std::process::id().to_string();
    machine.run(&["bell-check", "--session-pid", &pid]);
    let after_migration = std::fs::read_to_string(&own).ok();
    let roster = machine.run(&["plug"]);
    let after_plug = std::fs::read_to_string(&own).ok();

    assert!(
        roster.status.success(),
        "plug finishes beside a namesake: {roster:?}"
    );
    assert_eq!(
        machine.retired_left(),
        1,
        "every retired skill but the user's goes"
    );
    assert_eq!(
        after_migration, after_plug,
        "plug leaves it as the migration did"
    );
    assert_eq!(
        after_plug.as_deref(),
        Some("My own join, which runs `agent-gossip join`.\n"),
        "the user's skill is kept as written"
    );
}

/// The plugins call the CLI every few seconds. A retired skill that cannot be
/// deleted must not make each of those calls swap the plugin folder under the
/// running harness.
#[test]
fn an_undeletable_skill_leaves_the_installed_plugin_alone() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let machine = Machine::with_old_install("undeletable");
    let stuck = machine.skills().join("gossip-msg");
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o555))
        .expect("the test owns the folder");
    let pid = std::process::id().to_string();
    let plugin = machine.skills().join("gossip");

    machine.run(&["bell-check", "--session-pid", &pid]);
    let inode = plugin.metadata().map(|meta| meta.ino()).ok();
    let before = machine.snapshot();
    machine.run(&["bell-check", "--session-pid", &pid]);
    let inode_after = plugin.metadata().map(|meta| meta.ino()).ok();
    let after = machine.snapshot();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o755))
        .expect("the test owns the folder");

    assert!(inode.is_some(), "the first run installed the plugin");
    assert_eq!(
        machine.retired_left(),
        1,
        "only the undeletable skill is left"
    );
    assert_eq!(
        inode_after, inode,
        "the up-to-date plugin folder is not swapped"
    );
    assert_eq!(
        after, before,
        "a run that can only retry the delete writes nothing"
    );
}

#[test]
fn a_failed_install_keeps_the_skills_and_the_next_run_completes() {
    use std::os::unix::fs::PermissionsExt as _;

    let machine = Machine::with_old_install("failed");
    // The plugin is staged here before it is renamed into place; a read-only
    // folder in the way, with a file in it, fails the install.
    let staging = machine.skills().join(".gossip.agent-gossip.new");
    std::fs::create_dir_all(&staging).expect("the temp dir is writable");
    std::fs::write(staging.join("stuck"), "").expect("the temp dir is writable");
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o555))
        .expect("the test owns the folder");
    let pid = std::process::id().to_string();

    let failed = machine.run(&["bell-check", "--session-pid", &pid]);
    let kept = machine.retired_left();
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
        .expect("the test owns the folder");
    machine.run(&["bell-check", "--session-pid", &pid]);

    assert!(
        failed.status.success(),
        "the command is not the migration's: {failed:?}"
    );
    assert_eq!(kept, 17, "the skills stay while the plugin cannot go in");
    assert_eq!(machine.retired_left(), 0, "the next run completes the move");
    assert!(
        machine.claude_code_plugin(),
        "the plugin is in once the install works"
    );
}

/// A run that finds the plug lock taken leaves the migration to the holder,
/// and ends as its command would.
#[test]
fn a_run_that_finds_the_lock_taken_skips_and_runs_its_command() {
    let machine = Machine::with_old_install("locked");
    std::fs::create_dir_all(&machine.base).expect("the temp dir is writable");
    let lock = File::create(machine.base.join("plug.lock")).expect("the temp dir is writable");
    lock.lock().expect("nothing else holds this test's lock");
    let pid = std::process::id().to_string();

    let skipped = machine.run(&["bell-check", "--session-pid", &pid]);
    let old_call = machine.run(&["session-file", "--session-pid", &pid]);
    let kept = machine.retired_left();
    drop(lock);

    assert!(
        skipped.status.success(),
        "a busy lock does not stop the command: {skipped:?}"
    );
    assert_eq!(kept, 17, "the holder of the lock does the move");
    assert_eq!(
        announced(&old_call),
        1,
        "an old skill's call that lost the lock still explains itself: {old_call:?}"
    );
    assert_eq!(old_call.status.code(), Some(2), "it fails as clap fails it");
    assert!(
        !machine.claude_code_plugin(),
        "a run that skipped installs nothing"
    );
}

#[test]
fn two_runs_at_once_each_end_as_their_command_would() {
    let machine = Machine::with_old_install("concurrent");
    let pid = std::process::id().to_string();
    let args = ["bell-check", "--session-pid", pid.as_str()];
    let first = machine.spawn(&args);
    let second = machine.spawn(&args);
    let outputs = [first, second].map(|child| child.wait_with_output().expect("the child exits"));

    for output in &outputs {
        assert!(
            output.status.success(),
            "the run that lost the lock ends as bell-check would: {output:?}"
        );
        assert!(
            output.stdout.is_empty(),
            "bell-check with no daemon prints nothing: {output:?}"
        );
    }
    let told: usize = outputs.iter().map(announced).sum();
    assert_eq!(
        told, 0,
        "bell-check parses, so neither run is an old skill's failing call"
    );
    assert_eq!(
        machine.retired_left(),
        0,
        "one of the two moved the install"
    );
    assert!(
        machine.claude_code_plugin(),
        "whichever run held the lock installed the plugin"
    );
}

/// `plug` and `unplug` do the work themselves, for the agents they are given:
/// no silent migration installs Claude Code before them.
#[test]
fn plug_and_unplug_run_no_silent_migration() {
    let machine = Machine::with_old_install("explicit");
    let plugged = machine.run(&["plug", "--agent", "codex"]);
    let plugin_after_plug = machine.claude_code_plugin();
    let unplugged = machine.run(&["unplug", "--agent", "codex"]);

    assert!(
        plugged.status.success(),
        "an explicit plug finishes: {plugged:?}"
    );
    assert!(
        unplugged.status.success(),
        "an explicit unplug finishes: {unplugged:?}"
    );
    assert_eq!(
        announced(&plugged) + announced(&unplugged),
        0,
        "plug and unplug report in their own words"
    );
    assert!(
        !plugin_after_plug,
        "plug --agent codex installs no Claude Code plugin"
    );
    assert!(
        !machine.claude_code_plugin(),
        "unplug installs nothing either"
    );
}
