use crate::TaskOutcome;
use crate::util::{Invocation, output};

pub(crate) fn run() -> TaskOutcome {
    output::status("Building", "release binary");
    Invocation::cargo(["build", "-p", "agent-gossip", "--release"])
        .quiet()
        .run()?;
    output::status("Built", "target/release/agent-gossip");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::util;

    fn opt_level<'manifest>(manifest: &'manifest str, profile: &str) -> Option<&'manifest str> {
        let header = format!("[profile.{profile}]");
        let after = manifest.lines().skip_while(|line| *line != header).skip(1);
        let mut section = after.take_while(|line| !line.starts_with('['));
        section.find_map(|line| line.strip_prefix("opt-level = "))
    }

    /// The build script of the app names the commit unless the opt-level is 0 or 1.
    #[test]
    fn only_a_build_that_can_ship_has_an_opt_level_above_1() {
        let manifest = fs::read_to_string(util::repo_root().join("Cargo.toml"))
            .expect("the workspace has its manifest");
        assert!(
            !matches!(opt_level(&manifest, "release"), Some("0" | "1")),
            "else a released binary names no commit"
        );
        assert!(
            matches!(opt_level(&manifest, "ci"), Some("0" | "1")),
            "else each commit compiles the app again in the tests; ci takes 3 from release"
        );
    }
}
