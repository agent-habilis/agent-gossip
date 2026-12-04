use std::process::Command;

use crate::TaskOutcome;
use crate::util::output;

const PLUGIN_DIR: &str = "plugins/claude-code";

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

    output::status("Validating", PLUGIN_DIR);
    let validate = Command::new("claude")
        .args(["plugin", "validate", "--strict", PLUGIN_DIR])
        .status()?;
    if !validate.success() {
        return Err(format!("`claude plugin validate --strict {PLUGIN_DIR}` failed").into());
    }

    output::status("Testing", PLUGIN_DIR);
    let test = Command::new("claude")
        .args(["plugin", "test", PLUGIN_DIR])
        .status()?;
    if !test.success() {
        return Err(format!("`claude plugin test {PLUGIN_DIR}` failed").into());
    }
    Ok(())
}
