use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::product::PRODUCT;

static OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn set_override(path: PathBuf) {
    let _ = OVERRIDE.set(path);
}

pub(crate) fn override_path() -> Option<&'static PathBuf> {
    OVERRIDE.get()
}

/// The runtime base that a command run by another process must name: the one a `--runtime-base`
/// flag or `AGENT_GOSSIP_RUNTIME_DIR` set. A shell of the user, or a background command of the
/// harness, sees neither the flag nor the environment of an MCP config entry, and would look for
/// the daemons under the default base.
pub(crate) fn explicit() -> Option<PathBuf> {
    let variable = std::env::var_os(habilis_network::util::runtime_base_env_var(PRODUCT));
    explicit_of(OVERRIDE.get(), variable.as_deref())
}

/// Fail on a relative variable. The engine ignores it with no word, so the command would read and
/// write the daemons of the default base, and not those of the base that the caller named.
pub(crate) fn refuse_relative_variable() -> anyhow::Result<()> {
    let name = habilis_network::util::runtime_base_env_var(PRODUCT);
    match std::env::var_os(&name) {
        Some(value) if !value.is_empty() && Path::new(&value).is_relative() => {
            let shown = Path::new(&value).display();
            anyhow::bail!("`{name}` must be an absolute path, not `{shown}`")
        }
        _ => Ok(()),
    }
}

/// The engine ignores a relative or empty variable, so it is no override.
fn explicit_of(flag: Option<&PathBuf>, variable: Option<&OsStr>) -> Option<PathBuf> {
    flag.cloned().or_else(|| {
        variable
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_path_buf)
    })
}

/// This product's per-user runtime base: `/tmp/agent-gossip-<uid>` by default,
/// or the absolute path set in `AGENT_GOSSIP_RUNTIME_DIR`.
///
/// A live filesystem contract — agent-statusline hardcodes this path, and every
/// running daemon's socket and state file sit under it — so the
/// default bytes must not change. Only `PRODUCT` feeds it unless the variable is
/// set or a hidden `--runtime-base` test override was installed at startup.
#[must_use]
pub fn runtime_base() -> PathBuf {
    OVERRIDE
        .get()
        .cloned()
        .unwrap_or_else(|| habilis_network::util::runtime_base(PRODUCT))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_variable_is_an_override_a_command_must_name() {
        assert_eq!(
            super::explicit_of(None, Some(OsStr::new("/srv/gossip"))),
            Some(PathBuf::from("/srv/gossip")),
            "a shell of the user has no AGENT_GOSSIP_RUNTIME_DIR from the MCP config"
        );
        assert_eq!(
            super::explicit_of(
                Some(&PathBuf::from("/tmp/flag")),
                Some(OsStr::new("/srv/gossip"))
            ),
            Some(PathBuf::from("/tmp/flag")),
            "the flag wins over the variable, as in runtime_base"
        );
    }

    #[test]
    fn a_variable_the_engine_ignores_is_no_override() {
        assert_eq!(
            super::explicit_of(None, None),
            None,
            "no override, no flag to pass"
        );
        assert_eq!(
            super::explicit_of(None, Some(OsStr::new(""))),
            None,
            "the engine ignores an empty variable"
        );
        assert_eq!(
            super::explicit_of(None, Some(Path::new("relative").as_os_str())),
            None,
            "the engine ignores a relative variable"
        );
    }
}
