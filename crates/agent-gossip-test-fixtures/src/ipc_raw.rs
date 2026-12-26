use std::os::unix::net::UnixStream;
use std::path::Path;

use crate::socket_path;

/// Send one raw JSON command line straight to a daemon's Unix socket and return the (trimmed) response line.
///
/// This is the wire-contract path, bypassing the
/// `agent-gossip` client entirely (so a test can exercise a single daemon-side
/// long-poll park, which `poll --long` deliberately hides behind its
/// re-issue loop).
///
/// # Panics
///
/// Panics if the socket connect, write, or read fails.
#[must_use]
pub fn ipc_raw(mesh: &str, nickname: &str, line: &str) -> String {
    ipc_raw_at(Path::new(&socket_path(mesh, nickname)), line)
}

/// [`ipc_raw`] for the socket at `socket`, for a daemon in a runtime folder of its own. Each request takes the IPC
/// number of that daemon.
///
/// # Panics
///
/// Panics if the socket connect, write, or read fails.
#[must_use]
pub fn ipc_raw_at(socket: &Path, line: &str) -> String {
    let info = ipc_bytes_at(socket, r#"{"command":"info"}"#);
    let number = serde_json::from_str::<serde_json::Value>(&info)
        .ok()
        .and_then(|info| info.get("ipc").cloned());
    let mut request: serde_json::Value =
        serde_json::from_str(line).expect("a request is a JSON object");
    if let Some(number) = number {
        request["ipc"] = number;
    }
    ipc_bytes_at(socket, &request.to_string())
}

/// Send `line` as it is, with no IPC number added.
///
/// # Panics
///
/// Panics if the socket connect, write, or read fails.
#[must_use]
pub fn ipc_bytes_at(socket: &Path, line: &str) -> String {
    use std::io::{BufRead, BufReader, Write};
    let mut stream = UnixStream::connect(socket).expect("connect to daemon socket");
    stream
        .write_all(format!("{line}\n").as_bytes())
        .expect("write IPC command");
    stream.flush().expect("flush IPC command");
    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .expect("the daemon writes one reply line before it closes the socket");
    response.trim().to_string()
}
