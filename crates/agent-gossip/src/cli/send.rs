use anyhow::Result;
use habilis_network::protocol::Nickname;
use habilis_network::runtime::ipc;
use habilis_network::runtime::ipc::{Addressed, IpcError};
use serde::Serialize;

/// [`habilis_network::runtime::ipc::send`] with this CLI's remedy appended.
///
/// The engine reports only the fact ([`IpcError::NoDaemon`]) — it has no commands to name
/// — so the "start one with …" half is composed here, beside the commands it
/// names. Rebuilt into a single message rather than an `anyhow` context layer:
/// context prepends, which would invert the fact-then-remedy order the operator
/// reads (and that `--output json`'s stderr contract pins).
pub(crate) async fn send<Payload>(command: &Payload, nickname: &Nickname) -> Result<String>
where
    Payload: Serialize + Addressed,
{
    ipc::send(&crate::runtime_base(), command, nickname)
        .await
        .map_err(|error| with_remedy(error, nickname))
}

fn with_remedy(error: IpcError, nickname: &Nickname) -> anyhow::Error {
    let IpcError::NoDaemon(no_daemon) = error else {
        return denied_with_remedy(error);
    };
    anyhow::anyhow!(
        "{no_daemon} Start one with `agent-gossip create` or \
         `agent-gossip join {{hash}} --nickname {nickname}`."
    )
}

fn denied_with_remedy(error: IpcError) -> anyhow::Error {
    let IpcError::Denied(denied) = error else {
        return anyhow::Error::from(error);
    };
    let remedy = denied_remedy(denied.os_error);
    if remedy.is_empty() {
        anyhow::anyhow!("{denied}")
    } else {
        anyhow::anyhow!("{denied} {remedy}")
    }
}

/// The text for a denied socket that this crate cannot build a `Denied` for:
/// the operating system sentence, then the remedy.
pub(super) fn denied_message(os_error: Option<i32>, socket: &str) -> String {
    let remedy = denied_remedy(os_error);
    format!("The operating system denied access to the daemon socket '{socket}'. {remedy}")
        .trim_end()
        .to_owned()
}

/// What to do about a denied connect to the daemon socket, by OS error number.
/// An empty text means the operating system text is all there is to say.
pub(super) fn denied_remedy(os_error: Option<i32>) -> &'static str {
    match os_error {
        Some(1) => {
            "The sandbox blocks the daemon socket. In agy, run the command again with BypassSandbox true."
        }
        Some(13) => {
            "The socket or its folder has wrong permissions. Check the modes of the socket folder."
        }
        Some(_) | None => "",
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use habilis_network::protocol::Nickname;
    use habilis_network::runtime::ipc;

    use super::{denied_remedy, with_remedy};

    #[test]
    fn a_sandbox_denial_names_the_sandbox_and_agy_bypass() {
        let remedy = denied_remedy(Some(1));
        assert!(
            remedy.contains("sandbox") && remedy.contains("BypassSandbox true"),
            "EPERM is the sandbox: the operator must learn to set BypassSandbox true in agy: {remedy}"
        );
    }

    #[test]
    fn a_mode_denial_names_the_permissions() {
        let remedy = denied_remedy(Some(13));
        assert!(
            remedy.contains("permissions") && !remedy.contains("BypassSandbox"),
            "EACCES is file modes: a sandbox remedy would send the operator the wrong way: {remedy}"
        );
    }

    #[test]
    fn any_other_denial_adds_nothing() {
        assert_eq!(
            [denied_remedy(Some(2)), denied_remedy(None)],
            ["", ""],
            "an unknown error number has no remedy, so the operating system text stands alone"
        );
    }

    /// A real denial: the connect goes to a socket path in a folder of mode 000,
    /// outside the real runtime base. A root user reads such a folder, so the
    /// test passes there without a check.
    #[tokio::test]
    async fn a_real_mode_denial_shows_the_operating_system_text_and_the_remedy() {
        let folder = std::path::PathBuf::from(format!("/tmp/ag-denied-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the temp folder is writable");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000))
            .expect("the temp folder can be closed");
        let blocked = std::fs::read_dir(&folder).is_err();
        let result = ipc::send_to_path(&folder.join("nick.ipc.sock"), &serde_json::json!({})).await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .expect("the temp folder can be opened");
        std::fs::remove_dir(&folder).expect("the temp folder is empty");
        if !blocked {
            eprintln!("skipped: this user reads a folder of mode 000 (root), so nothing is denied");
            return;
        }
        let error = result.expect_err("a connect in a closed folder fails");
        let text = with_remedy(error, &Nickname::from("nick")).to_string();
        assert!(
            text.contains("denied access to the daemon socket")
                && text.contains("wrong permissions"),
            "a mode denial must keep the operating system text and add the permissions remedy: {text}"
        );
    }
}
