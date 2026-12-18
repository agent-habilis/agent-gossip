use std::process::Command;

use crate::TaskOutcome;
use crate::util::{output, repo_root};

/// The Claude Code plugin and its companion, which draws the rows the plugin adds.
const PLUGIN_DIRS: &[&str] = &["plugins/claude-code", "plugins/claude-code-ui"];

/// The bun suites of the pi extension and the agy plugin, which `claude plugin test` does not run.
const BUN_TEST_DIRS: &[&str] = &["plugins/pi/tests", "plugins/agy/tests"];

pub(crate) fn run() -> TaskOutcome {
    run_strict(true)
}

pub(crate) fn run_if_claude_present() -> TaskOutcome {
    run_strict(false)
}

fn run_strict(require_binary: bool) -> TaskOutcome {
    if on_path("claude") {
        for dir in PLUGIN_DIRS {
            check_plugin(dir)?;
        }
    } else if require_binary {
        return Err(
            "`claude` CLI not found on PATH — install Claude Code to run plugin checks".into(),
        );
    } else {
        output::status("Skipping", "claude plugin checks (`claude` not on PATH)");
    }
    if on_path("bun") {
        bun_tests()
    } else if require_binary {
        Err("`bun` not found on PATH — install bun to run the pi and agy plugin tests".into())
    } else {
        output::status("Skipping", "pi and agy plugin tests (`bun` not on PATH)");
        Ok(())
    }
}

fn on_path(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// The plugin paths are relative to the repo root, and `cargo task` can run from any folder in it.
fn claude(args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    Command::new("claude")
        .args(args)
        .current_dir(repo_root())
        .status()
}

fn check_plugin(dir: &str) -> TaskOutcome {
    output::status("Validating", dir);
    if !claude(&["plugin", "validate", "--strict", dir])?.success() {
        return Err(format!("`claude plugin validate --strict {dir}` failed").into());
    }

    output::status("Testing", dir);
    if !claude(&["plugin", "test", dir])?.success() {
        return Err(format!("`claude plugin test {dir}` failed").into());
    }
    Ok(())
}

fn bun_tests() -> TaskOutcome {
    let dirs = BUN_TEST_DIRS.join(" ");
    output::status("Testing", &dirs);
    let test = Command::new("bun")
        .arg("test")
        .args(BUN_TEST_DIRS)
        .current_dir(repo_root())
        .status()?;
    if !test.success() {
        return Err(format!("`bun test {dirs}` failed").into());
    }
    Ok(())
}
