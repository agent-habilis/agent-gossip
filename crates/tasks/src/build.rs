//! `cargo task build [--target TRIPLE | --arch ARCH] [--release]` — build the
//! `agent-gossip` binary, cross-compiling for a foreign target through a **project-
//! pinned** zig + cargo-zigbuild toolchain. zig is vendored into
//! `target/tooling/` on first use (never the dev's global/brew zig);
//! cargo-zigbuild is a regular crate dependency driven as a *library*, not a
//! global `cargo install`. So the cross build is self-contained and
//! reproducible. `--arch` is sugar for a glibc Linux target — the shape we
//! deploy to the Raspberry Pi fleet.

use crate::TaskOutcome;
#[cfg(feature = "cross")]
use crate::cross;
use crate::util::Invocation;
#[cfg(not(feature = "cross"))]
use crate::util::reexec_with_feature;

/// glibc floor for `--arch`, as the `.<version>` suffix cargo-zigbuild reads.
/// Debian 11 Bullseye, so a fleet member on an older image still runs the
/// binary — zig carries every stub set, so reaching back costs nothing.
const GLIBC_FLOOR: &str = "2.31";

pub(crate) fn run(target: Option<&str>, arch: Option<&str>, release: bool) -> TaskOutcome {
    let triple = match (target, arch) {
        (Some(_), Some(_)) => return Err("pass only one of --target / --arch".into()),
        (Some(triple), None) => Some(triple.to_owned()),
        // `--arch aarch64` ⇒ `aarch64-unknown-linux-gnu.2.31`.
        (None, Some(arch)) => Some(format!("{arch}-unknown-linux-gnu.{GLIBC_FLOOR}")),
        (None, None) => None,
    };

    let Some(triple) = triple else {
        // Plain host build — no cross toolchain needed.
        let profile: &[&str] = if release { &["--release"] } else { &[] };
        Invocation::cargo(["build"])
            .args(profile)
            .args(["--bin", "agent-gossip"])
            .run()?;
        return Ok(());
    };

    #[cfg(feature = "cross")]
    return cross::run(&triple, release);
    #[cfg(not(feature = "cross"))]
    {
        drop(triple);
        reexec_with_feature("cross")
    }
}
