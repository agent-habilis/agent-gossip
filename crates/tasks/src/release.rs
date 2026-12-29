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

    /// The build script of the app takes opt-level 3 for a release build, and only such a build
    /// names its commit.
    #[test]
    fn only_the_release_profile_has_opt_level_3() {
        let manifest = fs::read_to_string(util::repo_root().join("Cargo.toml"))
            .expect("the workspace has its manifest");
        assert!(
            matches!(opt_level(&manifest, "release"), None | Some("3")),
            "else a released binary names no commit"
        );
        assert!(
            opt_level(&manifest, "ci").is_some_and(|level| level != "3"),
            "else each commit compiles the app again in the tests; ci takes 3 from release"
        );
    }
}
