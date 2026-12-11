use std::env::consts;
use std::path::{Path, PathBuf};

use crate::TaskOutcome;
use crate::util::{Invocation, output, repo_root};

/// The manifest every bundle shares; `manifest_for` fills in what differs per bundle.
const MANIFEST_TEMPLATE: &str = include_str!("../../../packaging/mcpb/manifest.json");

/// Pack `binary` into `target/mcpb/agent-gossip-v<version>-<target>.mcpb`, a Claude Desktop
/// extension. One bundle holds one binary, so each target gets its own: the manifest can name
/// a platform but not an architecture.
pub(crate) fn run(binary: Option<&Path>, target: Option<&str>) -> TaskOutcome {
    let root = repo_root();
    let target = target.map_or_else(host_target, str::to_owned);
    let platform = platform_of(&target)?;
    let binary_name = if platform == "win32" {
        "agent-gossip.exe"
    } else {
        "agent-gossip"
    };
    let binary = binary.map_or_else(
        || root.join("target/release").join(binary_name),
        Path::to_path_buf,
    );
    if !binary.is_file() {
        return Err(format!(
            "no binary at {}: build it first (cargo task release, or cargo task build --target)",
            binary.display()
        )
        .into());
    }
    // The CLI's version adds the build's commit after a space; a bundle version is plain semver.
    let cli = agent_gossip::cli_command();
    let full_version = cli
        .get_version()
        .ok_or("the agent-gossip command carries the crate version")?;
    let version = full_version
        .split_whitespace()
        .next()
        .ok_or("the agent-gossip version is not blank")?
        .to_owned();

    let out_dir = root.join("target/mcpb");
    let stage = out_dir.join(format!("stage-{target}"));
    if stage.exists() {
        std::fs::remove_dir_all(&stage)?;
    }
    std::fs::create_dir_all(stage.join("server"))?;
    let manifest = manifest_for(&version, platform, binary_name)?;
    std::fs::write(stage.join("manifest.json"), manifest)?;
    std::fs::copy(&binary, stage.join("server").join(binary_name))?;
    std::fs::copy(root.join("LICENSE"), stage.join("LICENSE")).ok();

    let bundle: PathBuf = out_dir.join(format!("agent-gossip-v{version}-{target}.mcpb"));
    if bundle.exists() {
        std::fs::remove_file(&bundle)?;
    }
    // `zip` keeps the binary's exec bit, which Claude Desktop needs to start it; both release
    // runners and every dev Mac ship it.
    let license = stage.join("LICENSE").is_file().then_some("LICENSE");
    let zip = Invocation::new("zip")
        .args(["-q", "-r", "-X"])
        .args([&bundle])
        .args(["manifest.json", "server"]);
    zip.args(license).current_dir(&stage).run()?;
    std::fs::remove_dir_all(&stage)?;
    output::status("Packed", &bundle.display().to_string());
    Ok(())
}

fn manifest_for(
    version: &str,
    platform: &str,
    binary_name: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut manifest: serde_json::Value = serde_json::from_str(MANIFEST_TEMPLATE)?;
    let entry_point = format!("server/{binary_name}");
    let command = format!("${{__dirname}}/{entry_point}");
    manifest["version"] = version.into();
    manifest["server"]["entry_point"] = entry_point.into();
    manifest["server"]["mcp_config"]["command"] = command.into();
    manifest["compatibility"]["platforms"] = serde_json::json!([platform]);
    Ok(format!("{}\n", serde_json::to_string_pretty(&manifest)?))
}

fn host_target() -> String {
    let os = match consts::OS {
        "macos" => "apple-darwin",
        "windows" => "pc-windows-msvc",
        _ => "unknown-linux-gnu",
    };
    format!("{}-{os}", consts::ARCH)
}

/// The MCPB platform name of a target triple.
fn platform_of(target: &str) -> Result<&'static str, String> {
    if target.contains("apple-darwin") {
        Ok("darwin")
    } else if target.contains("linux") {
        Ok("linux")
    } else if target.contains("windows") {
        Ok("win32")
    } else {
        Err(format!("no Claude Desktop platform for target {target}"))
    }
}

#[cfg(test)]
mod tests {
    use super::{manifest_for, platform_of};

    #[test]
    fn each_release_target_maps_to_a_desktop_platform() {
        for (target, platform) in [
            ("aarch64-apple-darwin", "darwin"),
            ("x86_64-apple-darwin", "darwin"),
            ("x86_64-unknown-linux-gnu", "linux"),
            ("aarch64-unknown-linux-gnu", "linux"),
        ] {
            assert_eq!(
                platform_of(target).as_deref(),
                Ok(platform),
                "the release matrix packs a bundle for {target}"
            );
        }
    }

    #[test]
    fn the_filled_manifest_starts_the_bundled_mcp_server() {
        let filled = manifest_for("1.2.3", "darwin", "agent-gossip")
            .expect("the template in packaging/mcpb is valid JSON");
        let manifest: serde_json::Value =
            serde_json::from_str(&filled).expect("the filled manifest was just serialized");
        assert_eq!(
            manifest["version"], "1.2.3",
            "Claude Desktop shows and compares this version"
        );
        assert_eq!(
            manifest["server"]["mcp_config"]["command"], "${__dirname}/server/agent-gossip",
            "Claude Desktop starts the bundled binary, wherever it unpacked the bundle"
        );
        assert_eq!(
            manifest["server"]["mcp_config"]["args"],
            serde_json::json!(["mcp"]),
            "the binary serves MCP only under its mcp command"
        );
        assert_eq!(
            manifest["compatibility"]["platforms"],
            serde_json::json!(["darwin"]),
            "a bundle holds one binary, so it offers itself on one platform"
        );
    }
}
