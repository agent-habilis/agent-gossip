//! Contract test for `docs/agentic-installation.md` — the prompt agents
//! fetch from the raw `GitHub` URL and execute against a user's machine. Nothing
//! compiles it and no one runs it locally, so a renamed subcommand or a sixth
//! harness would leave it quietly wrong for every new user. These tests pin it
//! to the CLI it drives.

use agent_gossip_test_fixtures as common;

const DOC: &str = include_str!("../../../docs/agentic-installation.md");
const README: &str = include_str!("../../../README.md");
const URL: &str = "https://raw.githubusercontent.com/agent-habilis/agent-gossip/main/docs/agentic-installation.md";

/// Everything the doc presents as something to type: fenced-block lines plus
/// inline code spans.
fn typed_lines(doc: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut fenced = false;
    for line in doc.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
        } else if fenced {
            lines.push(line.trim());
        } else {
            // Odd segments of a backtick split are the code spans.
            lines.extend(line.split('`').skip(1).step_by(2));
        }
    }
    lines
}

/// Parse a line through the real CLI. Checking the subcommand name alone would
/// let a renamed flag rot the doc unnoticed.
fn cli_accepts(argv: &[&str]) -> Result<(), clap::Error> {
    match agent_gossip::cli_command().try_get_matches_from(argv) {
        Ok(_) => Ok(()),
        // `--version` and `--help` "fail" by design: clap hands back the text
        // to print as an error. The CLI accepts the line either way.
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayVersion | clap::error::ErrorKind::DisplayHelp
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[test]
fn every_command_the_doc_runs_parses() {
    let mut checked = 0;

    for line in typed_lines(DOC) {
        if !line.starts_with("agent-gossip ") {
            continue;
        }
        let argv: Vec<&str> = line.split_whitespace().collect();
        if let Err(error) = cli_accepts(&argv) {
            panic!("installation doc runs `{line}`, which the CLI rejects:\n{error}");
        }
        checked += 1;
    }

    // A scanner that matches nothing would pass vacuously forever.
    assert!(
        checked >= 4,
        "expected the doc to run several agent-gossip commands, found {checked}"
    );
}

/// The step-3 table tells the user how to load the integration into their
/// harness, one row per harness `plug` installs into. `doctor`'s Integrations
/// section is the same list, rendered — so a new harness fails here until the
/// doc grows its row.
#[test]
fn reload_table_covers_every_harness() {
    let output = common::test_cmd()
        .args(["doctor", "--no-probe", "--output", "json"])
        .output()
        .expect("failed to run `agent-gossip doctor`");
    assert!(
        output.status.success(),
        "`agent-gossip doctor --no-probe` should exit 0, got {:?}",
        output.status
    );

    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("doctor --output json emits JSON");
    let sections = report["sections"].as_array().expect("report has sections");
    let integrations: &serde_json::Value = sections
        .iter()
        .find(|section| section["title"] == "Integrations")
        .expect("machine report has an Integrations section");
    let checks = integrations["checks"]
        .as_array()
        .expect("Integrations has checks");

    for check in checks {
        let detail = check["detail"]
            .as_str()
            .expect("integration check has detail");
        // `<state> (<path>)`, sometimes trailed by a remediation hint.
        let (path, _) = detail
            .split_once('(')
            .and_then(|(_, rest)| rest.split_once(')'))
            .unwrap_or_else(|| panic!("no install path in integration detail {detail:?}"));
        assert!(
            DOC.contains(path),
            "installation doc never mentions the {} install path {path}",
            check["name"]
        );
    }

    let is_harness_row = |line: &&str| line.starts_with("| ") && line.contains("| `~/");
    let rows: usize = DOC.lines().filter(is_harness_row).count();
    assert_eq!(
        rows,
        checks.len(),
        "the doc's harness table has {rows} rows but agent-gossip supports {} harnesses",
        checks.len()
    );
}

/// The closing banner is the doc's only output template, and it is presented
/// inside a fence it must not reproduce: an agent that copies the block
/// verbatim prints literal backticks instead of inline code. Three ways that
/// breaks, all asserted against the banner section alone so a doc-wide match
/// elsewhere cannot stand in for the real thing: the disclaimer disappears, box
/// art returns whose fixed width a real version string would overrun, or a
/// placeholder re-grows the `/` prefix that only Claude Code and Cursor use.
#[test]
fn the_banner_template_forbids_fencing() {
    let banner = DOC
        .rsplit_once("\n---\n")
        .expect("the doc separates its closing banner with a rule")
        .1;

    assert!(
        banner.contains("only delimits the template inside this document"),
        "the banner section must disclaim its own fence"
    );
    assert!(
        !banner.contains(['│', '─', '┌', '┐', '└', '┘']),
        "the closing banner should be plain markdown, not fixed-width box art"
    );
    assert!(
        !banner.contains("`/<"),
        "the banner's placeholders must not hardcode the `/` command prefix"
    );
}

/// The doc is only reachable through the URL baked into the README and into its
/// own footer; nothing else ties that string to this file's path.
#[test]
fn the_published_url_resolves_to_this_doc() {
    assert!(README.contains(URL), "README does not link the install doc");
    assert!(DOC.contains(URL), "the doc does not cite its own URL");

    let (_, path) = URL
        .rsplit_once("/main/")
        .expect("the URL pins the main branch");
    assert_eq!(
        path, "docs/agentic-installation.md",
        "the installation doc is the one the README points at"
    );
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert!(
        root.join(path).is_file(),
        "the published URL points at {path}, which does not exist"
    );
}

/// A fresh `$HOME` under the temp dir. `agent::home_dir` reads `$HOME` and
/// nothing else, so it is a complete and risk-free stand-in for a machine: the
/// operator's own configs are never touched.
fn fresh_home(tag: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("agent-gossip-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("the temp dir is writable");
    home
}

/// Run the binary with `home` as `$HOME`, and hand back its stdout once it
/// exits 0.
fn run_in(home: &std::path::Path, args: &[&str]) -> String {
    let output = common::test_cmd()
        .env("HOME", home)
        .args(args)
        .output()
        .expect("the test binary runs");
    assert!(output.status.success(), "`{args:?}` failed: {output:?}");
    String::from_utf8(output.stdout).expect("the binary writes UTF-8")
}

/// The `doctor` Integrations detail of `harness` under `home`.
fn integration_state(home: &std::path::Path, harness: &str) -> String {
    let doctor = run_in(home, &["doctor", "--no-probe", "--output", "json"]);
    let report: serde_json::Value =
        serde_json::from_str(&doctor).expect("the machine report is one JSON object");
    let sections = report["sections"].as_array().expect("report has sections");
    let integrations = sections
        .iter()
        .find(|section| section["title"] == "Integrations");
    let checks: &Vec<serde_json::Value> = integrations
        .and_then(|section| section["checks"].as_array())
        .expect("the plug report lists every integration under one section");
    let row = checks.iter().find(|check| check["name"] == harness);
    row.and_then(|check| check["detail"].as_str())
        .unwrap_or_else(|| panic!("no {harness} row in the Integrations section"))
        .to_owned()
}

const CURSOR_BEFORE: &str =
    "{\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"other\"\n    }\n  }\n}\n";

/// Step 2 of the doc, run for real against a machine with three harnesses and
/// nothing installed, then run again.
#[test]
fn plug_populates_a_clean_machine_and_a_second_run_changes_nothing() {
    let home = fresh_home("clean");
    std::fs::create_dir_all(home.join(".claude")).expect("seeding a fake claude code");
    std::fs::create_dir_all(home.join(".cursor")).expect("seeding a fake cursor");
    std::fs::write(home.join(".cursor/mcp.json"), CURSOR_BEFORE).expect("seeding a cursor config");
    // The user's own extension beside ours must survive both commands.
    std::fs::create_dir_all(home.join(".pi/agent/extensions")).expect("seeding pi extensions");
    std::fs::write(home.join(".pi/agent/extensions/statusline.ts"), "mine")
        .expect("seeding a user extension");

    let roster = run_in(&home, &["plug"]);
    // The doc teaches the agent to read these exact roster lines and branch on
    // them, so pin the wording, not just the harness names.
    for (harness, path) in [
        ("claude-code", "~/.claude/skills/gossip"),
        ("pi", "~/.pi/agent/extensions/agent-gossip"),
        ("cursor", "~/.cursor/mcp.json"),
    ] {
        assert!(
            roster.contains(&format!("Installed {harness} ({path})")),
            "roster should report {harness} installed:\n{roster}"
        );
        assert!(
            integration_state(&home, harness).starts_with("up to date"),
            "step 4 of the doc expects {harness} up to date"
        );
    }
    for absent in ["agy", "codex", "opencode", "claude-desktop"] {
        assert!(
            roster.contains(&format!("Skipped {absent} (not detected)")),
            "roster should skip the absent harness {absent}:\n{roster}"
        );
    }
    let claude_plugin = home.join(".claude/skills/gossip");
    for file in [
        ".claude-plugin/plugin.json",
        "hooks/hooks.json",
        "hooks/register.ts",
    ] {
        assert!(
            claude_plugin.join(file).is_file(),
            "the Claude Code plugin needs its {file}"
        );
    }
    let companion = home.join(".claude/skills/gossip-ui");
    assert!(
        companion.join("hooks/register.ts").is_file(),
        "the companion that draws the pushed prompt rows collapsed comes with the plugin"
    );
    let mcp = std::fs::read_to_string(claude_plugin.join(".mcp.json"))
        .expect("the plugin carries its MCP config");
    assert!(
        !mcp.contains("{{AGENT_GOSSIP_BIN}}"),
        "a placeholder left in would start no server:\n{mcp}"
    );
    let cursor =
        std::fs::read_to_string(home.join(".cursor/mcp.json")).expect("the cursor config stays");
    assert!(
        cursor.contains("\"other\"") && cursor.contains("\"agent-gossip\""),
        "plug adds its entry beside the user's:\n{cursor}"
    );
    assert!(
        !home.join(".codex").exists(),
        "plug scaffolded a config dir for an absent harness"
    );

    let synced = run_in(&home, &["plug", "--sync"]);
    assert_eq!(
        synced.trim(),
        r#"{"changed":[]}"#,
        "an install that is current is not written again"
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".pi/agent/extensions/statusline.ts"))
            .expect("the user's extension stays"),
        "mine",
        "plug leaves the user's own extension"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// The plugins run `plug --sync` at session start: it must rewrite only an
/// install that differs from the binary's copy, and say which.
#[test]
fn plug_sync_refreshes_only_the_install_that_differs() {
    let home = fresh_home("sync");
    std::fs::create_dir_all(home.join(".claude")).expect("seeding a fake claude code");
    std::fs::create_dir_all(home.join(".codex")).expect("seeding a fake codex");
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":[]}"#,
        "sync never installs into an agent that has nothing installed"
    );
    run_in(&home, &["plug"]);
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":[]}"#,
        "a sync right after plug has nothing to refresh"
    );
    let module = home.join(".claude/skills/gossip/hooks/register.ts");
    std::fs::write(&module, "stale").expect("the plugin folder is writable");
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":["claude-code"]}"#,
        "a sync names the one agent it rewrote, so only its harness is asked to reload"
    );
    assert_ne!(
        std::fs::read_to_string(&module).expect("sync rewrote the module"),
        "stale",
        "sync restores the plugin"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// What the user took away stays away: a sync runs at session start with nobody asking for it, so it
/// brings back no deleted plugin from what is left beside it, and gives agy no grant.
#[test]
fn plug_sync_restores_neither_a_deleted_plugin_nor_a_revoked_grant() {
    let home = fresh_home("sync-removed");
    std::fs::create_dir_all(home.join(".claude")).expect("seeding a fake claude code");
    std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).expect("seeding a fake agy");
    run_in(&home, &["plug"]);
    let claude = home.join(".claude/skills/gossip");
    let agy = home.join(".gemini/config/plugins/gossip");
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    assert!(
        claude.is_dir() && agy.is_dir() && settings.is_file(),
        "plug set both agents up, or the test proves nothing"
    );

    let revoked = "{}\n";
    std::fs::write(&settings, revoked).expect("the settings are writable");
    let module = agy.join("push.ts");
    std::fs::write(&module, "stale").expect("the plugin folder is writable");
    std::fs::remove_dir_all(&claude).expect("the companion stays, the plugin goes");
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":["agy"]}"#,
        "only the plugin that is still installed is refreshed"
    );
    assert!(!claude.exists(), "the plugin is gone and stays gone");
    assert_ne!(
        std::fs::read_to_string(&module).expect("sync rewrote the module"),
        "stale",
        "a missing grant does not keep the plugin from its refresh"
    );
    assert_eq!(
        std::fs::read_to_string(&settings).expect("the settings are still there"),
        revoked,
        "a sync grants nothing"
    );

    run_in(&home, &["plug"]);
    let companion = home.join(".claude/skills/gossip-ui");
    std::fs::remove_dir_all(&companion).expect("plug installed the companion");
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":[]}"#,
        "a plugin whose companion was deleted has nothing to refresh"
    );
    assert!(!companion.exists(), "the sync brought the companion back");

    run_in(&home, &["plug"]);
    assert!(
        std::fs::read_to_string(&settings)
            .expect("plug wrote the settings")
            .contains("mcp(gossip_agent-gossip/"),
        "a plug that the user runs grants again"
    );
    std::fs::remove_dir_all(&agy).expect("the grants stay, the plugin goes");
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":[]}"#,
        "the grants alone are no install"
    );
    assert!(!agy.exists(), "the deleted plugin stays deleted");

    let leftover = companion.join("hooks/register.ts");
    std::fs::write(&leftover, "stale").expect("the companion folder is writable");
    std::fs::remove_dir_all(&claude).expect("the last plug installed the plugin again");
    assert_eq!(
        run_in(&home, &["plug", "--sync"]).trim(),
        r#"{"changed":[]}"#,
        "a stale companion alone is no install"
    );
    assert_eq!(
        std::fs::read_to_string(&leftover).expect("the leftover is still there"),
        "stale",
        "a sync does not touch what it does not count as an install"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// A skill of the user that happens to be named `gossip` is not ours: `plug`
/// reports the conflict, and neither `plug` nor `plug --sync` touches the skill.
#[test]
fn plug_leaves_a_foreign_gossip_skill_alone() {
    let home = fresh_home("foreign-gossip");
    let foreign = home.join(".claude/skills/gossip");
    std::fs::create_dir_all(&foreign).expect("the temp dir is writable");
    std::fs::write(foreign.join("SKILL.md"), "mine").expect("the temp dir is writable");

    let roster = run_in(&home, &["plug"]);
    assert!(
        roster.contains("claude-code (conflict at ~/.claude/skills/gossip)"),
        "plug reports the foreign skill as a conflict:\n{roster}"
    );
    let synced = run_in(&home, &["plug", "--sync"]);
    assert!(
        !synced.contains("claude-code"),
        "a sync at session start does not take the folder over either: {synced}"
    );
    let kept = std::fs::read_to_string(foreign.join("SKILL.md")).ok();
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(
        kept.as_deref(),
        Some("mine"),
        "a skill that plug did not install survives plug and plug --sync"
    );
}

/// A retired `gossip-*` skill goes only when its `SKILL.md` is one the old
/// renderer wrote: a user's own skill under a retired name survives `plug`.
#[test]
fn plug_deletes_a_rendered_retired_skill_and_keeps_a_users_namesake() {
    let home = fresh_home("retired-namesake");
    let skills = home.join(".claude/skills");
    let rendered = skills.join("gossip-msg");
    std::fs::create_dir_all(&rendered).expect("the temp dir is writable");
    std::fs::write(
        rendered.join("SKILL.md"),
        include_str!("fixtures/retired-skills/gossip-msg/SKILL.md"),
    )
    .expect("the temp dir is writable");
    let own = skills.join("gossip-join");
    std::fs::create_dir_all(&own).expect("the temp dir is writable");
    std::fs::write(own.join("SKILL.md"), "Run `agent-gossip join` for me.\n")
        .expect("the temp dir is writable");

    run_in(&home, &["plug"]);
    let rendered_left = rendered.exists();
    let kept = std::fs::read_to_string(own.join("SKILL.md")).ok();
    let _ = std::fs::remove_dir_all(&home);
    assert!(
        !rendered_left,
        "plug deletes the skill the old renderer wrote"
    );
    assert_eq!(
        kept.as_deref(),
        Some("Run `agent-gossip join` for me.\n"),
        "a user's skill under a retired name survives plug"
    );
}

/// An agent keeps its retired skills until its own integration is in: an agent
/// whose config cannot be written keeps them, so it is never left with neither.
#[test]
fn plug_keeps_the_retired_skills_of_an_agent_it_could_not_install() {
    let home = fresh_home("retired-scope");
    let plant = |root: &str| {
        let dir = home.join(root).join("gossip-msg");
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        std::fs::write(
            dir.join("SKILL.md"),
            include_str!("fixtures/retired-skills/gossip-msg/SKILL.md"),
        )
        .expect("the temp dir is writable");
        dir
    };
    let claude = plant(".claude/skills");
    let cursor = plant(".cursor/skills");
    // A config that does not parse is left alone, so Cursor's install fails.
    std::fs::write(home.join(".cursor/mcp.json"), "not json").expect("the temp dir is writable");

    run_in(&home, &["plug"]);
    let claude_gone = !claude.exists();
    let cursor_kept = cursor.is_dir();
    let _ = std::fs::remove_dir_all(&home);
    assert!(
        claude_gone,
        "Claude Code's plugin replaced its retired skills"
    );
    assert!(
        cursor_kept,
        "Cursor's config could not take the entry, so its retired skills stay"
    );
}
