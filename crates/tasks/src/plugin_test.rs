use std::process::Command;

use crate::TaskOutcome;
use crate::util::output;

/// The Claude Code plugin and its companion, which draws the rows the plugin adds.
const PLUGIN_DIRS: &[&str] = &["plugins/claude-code", "plugins/claude-code-ui"];

pub(crate) fn run() -> TaskOutcome {
    run_strict(true)
}

pub(crate) fn run_if_claude_present() -> TaskOutcome {
    run_strict(false)
}

fn run_strict(require_binary: bool) -> TaskOutcome {
    let available = Command::new("claude")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !available {
        if require_binary {
            return Err(
                "`claude` CLI not found on PATH — install Claude Code to run plugin checks".into(),
            );
        }
        output::status("Skipping", "claude plugin checks (`claude` not on PATH)");
        return Ok(());
    }

    for dir in PLUGIN_DIRS {
        check_plugin(dir)?;
    }
    Ok(())
}

fn check_plugin(dir: &str) -> TaskOutcome {
    output::status("Validating", dir);
    let validate = Command::new("claude")
        .args(["plugin", "validate", "--strict", dir])
        .status()?;
    if !validate.success() {
        return Err(format!("`claude plugin validate --strict {dir}` failed").into());
    }

    output::status("Testing", dir);
    let test = Command::new("claude")
        .args(["plugin", "test", dir])
        .status()?;
    if !test.success() {
        return Err(format!("`claude plugin test {dir}` failed").into());
    }
    Ok(())
}
