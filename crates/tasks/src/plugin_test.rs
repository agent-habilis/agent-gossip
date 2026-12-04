use std::process::Command;

use crate::TaskOutcome;
use crate::util::output;

const CLAUDE_PLUGIN_DIR: &str = "plugins/claude-code";
const ANTIGRAVITY_PLUGIN_DIR: &str = "plugins/antigravity";

pub(crate) fn run() -> TaskOutcome {
    run_strict(true)
}

pub(crate) fn run_if_claude_present() -> TaskOutcome {
    run_strict(false)
}

fn run_strict(require_binary: bool) -> TaskOutcome {
    validate_claude_plugin(require_binary)?;
    validate_antigravity_plugin(false)?;
    Ok(())
}

fn validate_claude_plugin(require_binary: bool) -> TaskOutcome {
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

    output::status("Validating", CLAUDE_PLUGIN_DIR);
    let validate = Command::new("claude")
        .args(["plugin", "validate", "--strict", CLAUDE_PLUGIN_DIR])
        .status()?;
    if !validate.success() {
        return Err(format!("`claude plugin validate --strict {CLAUDE_PLUGIN_DIR}` failed").into());
    }

    output::status("Testing", CLAUDE_PLUGIN_DIR);
    let test = Command::new("claude")
        .args(["plugin", "test", CLAUDE_PLUGIN_DIR])
        .status()?;
    if !test.success() {
        return Err(format!("`claude plugin test {CLAUDE_PLUGIN_DIR}` failed").into());
    }
    Ok(())
}

fn validate_antigravity_plugin(require_binary: bool) -> TaskOutcome {
    let available = Command::new("agy")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !available {
        if require_binary {
            return Err(
                "`agy` CLI not found on PATH — install Antigravity CLI to run plugin checks".into(),
            );
        }
        output::status("Skipping", "antigravity plugin checks (`agy` not on PATH)");
        return Ok(());
    }

    output::status("Validating", ANTIGRAVITY_PLUGIN_DIR);
    let validate = Command::new("agy")
        .args(["plugin", "validate", "--strict", ANTIGRAVITY_PLUGIN_DIR])
        .status()?;
    if !validate.success() {
        return Err(
            format!("`agy plugin validate --strict {ANTIGRAVITY_PLUGIN_DIR}` failed").into(),
        );
    }
    Ok(())
}
