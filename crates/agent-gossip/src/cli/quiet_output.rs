use std::fs::File;

use anyhow::{Context, Result};

fn dev_null() -> Result<File> {
    File::options()
        .write(true)
        .open("/dev/null")
        .context("opening /dev/null")
}

/// Send this process's stdout to `/dev/null`. The caller needs no shell
/// redirect, and a command line with no redirect stays whole for a rule that
/// matches it by prefix.
pub(super) fn stdout_to_null() -> Result<()> {
    rustix::stdio::dup2_stdout(dev_null()?).context("sending stdout to /dev/null")
}

pub(super) fn stderr_to_null() -> Result<()> {
    rustix::stdio::dup2_stderr(dev_null()?).context("sending stderr to /dev/null")
}
