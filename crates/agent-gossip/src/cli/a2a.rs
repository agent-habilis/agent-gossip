use anyhow::Result;
use habilis_network::ops::blob;
use habilis_network::ops::blob::BlobTicket;
use habilis_network::protocol::{MessageBody, Nickname};

use super::a2a_call_request::A2aCallRequest;
use super::a2a_call_sugar::A2aCallSugar;
use super::a2a_discover::a2a_discover;
use super::advertised_file_name::advertised_file_name;
use super::args::{A2aAction, ArtifactArgs, CallArgs, ExposeArgs, SessionAddress, StatusArgs};
use super::finish_send::finish_send;
use super::password_flag::PasswordFlag;
use crate::a2a::WorkerLeg;
use crate::a2a::ipc_command::IpcCommand;
use crate::tunnel::bridge;

pub(super) async fn a2a(action: A2aAction) -> Result<()> {
    match action {
        A2aAction::Expose(args) => expose(args).await,
        A2aAction::Connect {
            ticket,
            port,
            password,
            allow_anonymous,
        } => connect(&ticket, port, password, allow_anonymous).await,
        A2aAction::Discover { directory, lookups } => {
            Box::pin(a2a_discover(directory, lookups.to_set()?)).await
        }
        A2aAction::Broadcast { session, text } => {
            let command = IpcCommand::Broadcast {
                mesh: session.gossip,
                body: message_body(&text)?,
            };
            send_and_print_id(&command, &session.nickname, "message").await
        }
        A2aAction::Msg { session, to, text } => {
            let command = IpcCommand::Msg {
                mesh: session.gossip,
                to,
                body: message_body(&text)?,
            };
            send_and_print_id(&command, &session.nickname, "message").await
        }
        A2aAction::Call(args) => call(args).await,
        A2aAction::Status(args) => status(args).await,
        A2aAction::Artifact(args) => artifact(args).await,
        A2aAction::Fetch {
            ticket,
            nickname,
            output,
            password,
        } => fetch(&ticket, nickname.as_ref(), output, password).await,
    }
}

async fn expose(args: ExposeArgs) -> Result<()> {
    let ExposeArgs {
        to,
        lookups,
        advertise,
        password,
        loopback,
    } = args;
    let password = super::password_flag::resolve_password(password)?;
    let advertise = habilis_network::protocol::DirectorySelection::from(advertise);
    Box::pin(crate::tunnel::expose(crate::tunnel::ExposeParams {
        to: &to,
        flags: lookups.to_set()?,
        advertise,
        loopback,
        password,
    }))
    .await
}

async fn connect(
    ticket: &str,
    port: Option<u16>,
    password: Option<PasswordFlag>,
    allow_anonymous: bool,
) -> Result<()> {
    let password = super::password_flag::resolve_password(password)?;
    bridge::connect(ticket, port, password, allow_anonymous).await
}

fn message_body(text: &str) -> Result<MessageBody> {
    MessageBody::try_new(text).map_err(|error| anyhow::anyhow!("{error}"))
}

async fn send_and_print_id(command: &IpcCommand, nickname: &Nickname, what: &str) -> Result<()> {
    let response = super::send::send(command, nickname).await?;
    let id = finish_send(&response, what)?;
    println!("{id}");
    Ok(())
}

async fn call(args: CallArgs) -> Result<()> {
    let CallArgs {
        session: SessionAddress {
            gossip: mesh,
            nickname,
        },
        to,
        method,
        text,
        task_id,
        label,
        params,
        timeout_secs,
        file,
        file_name,
        file_mime,
    } = args;
    // Compose params from --text/--task-id/--label sugar, unless raw
    // --params given.
    let params: serde_json::Value = match params {
        Some(raw) => serde_json::from_str(&raw)
            .map_err(|error| anyhow::anyhow!("--params must be valid JSON: {error}"))?,
        None => A2aCallRequest::parse(
            &method,
            &A2aCallSugar {
                mesh: &mesh,
                text: text.as_deref(),
                task_id: task_id.as_ref(),
                label: label.as_deref(),
            },
        )?
        .params(),
    };
    // The daemon runs in its own directory, so a relative path must
    // resolve here, against the caller's.
    let file = file.map(std::path::absolute).transpose()?;
    let file_name = advertised_file_name(file.as_deref(), file_name);
    let command = IpcCommand::A2aCall {
        mesh,
        to,
        method,
        params,
        timeout_secs,
        file,
        file_name,
        file_mime,
    };
    let response = super::send::send(&command, &nickname).await?;
    println!("{response}");
    let parsed: serde_json::Value = serde_json::from_str(&response)?;
    if !parsed["error"].is_null() {
        std::process::exit(1);
    }
    Ok(())
}

async fn status(args: StatusArgs) -> Result<()> {
    let StatusArgs {
        session: SessionAddress {
            gossip: mesh,
            nickname,
        },
        task_id,
        state,
        text,
        progress,
        waiting_on_user,
    } = args;
    let leg = WorkerLeg::parse(state, text, progress, waiting_on_user)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let command = IpcCommand::A2aStatus { mesh, task_id, leg };
    send_and_print_id(&command, &nickname, "task status").await
}

async fn artifact(args: ArtifactArgs) -> Result<()> {
    let ArtifactArgs {
        session: SessionAddress {
            gossip: mesh,
            nickname,
        },
        task_id,
        text,
        file,
        file_name,
        file_mime,
    } = args;
    let blank_text = text.as_deref().is_none_or(|text| text.trim().is_empty());
    if blank_text && file.is_none() {
        anyhow::bail!("an artifact needs a text or a file");
    }
    let file = file.map(std::path::absolute).transpose()?;
    let file_name = advertised_file_name(file.as_deref(), file_name);
    let command = IpcCommand::A2aArtifact {
        mesh,
        task_id,
        text: text.unwrap_or_default(),
        file,
        file_name,
        file_mime,
    };
    send_and_print_id(&command, &nickname, "task artifact").await
}

async fn fetch(
    ticket: &str,
    nickname: Option<&Nickname>,
    output: Option<std::path::PathBuf>,
    password: Option<String>,
) -> Result<()> {
    let ticket = BlobTicket::decode(ticket)?;
    let password = password.map(habilis_network::protocol::Password::new);

    // Where the bytes land, `None` meaning stdout. Precedence:
    //   `--output -`       → stdout
    //   `--output <path>`  → that path
    //   `--nickname <n>`   → `<session-dir>/<n>.recv/<sha256hex>`
    //   (none)             → stdout (session-less pipe, unchanged)
    let dest: Option<std::path::PathBuf> = match output {
        Some(path) if path.as_os_str() == "-" => None,
        Some(path) => Some(path),
        None => match nickname {
            Some(nick) => {
                let mesh = super::session::mesh_for_nickname(nick.as_str()).ok_or_else(|| {
                    anyhow::anyhow!(
                        "no live session for nickname '{}' — start one, or pass --output",
                        nick.as_str()
                    )
                })?;
                // Validate the private base (fail closed) before the
                // receive dir is created under it.
                let dir = crate::ensure_mesh_runtime_dir(&mesh)
                    .map_err(|error| anyhow::anyhow!("cannot prepare receive dir: {error}"))?
                    .join(format!("{}.recv", nick.as_str()));
                tokio::fs::create_dir_all(&dir).await?;
                Some(dir.join(ticket.sha256_hex()))
            }
            None => None,
        },
    };

    match dest {
        None => {
            let mut stdout = tokio::io::stdout();
            blob::fetch(&ticket, &mut stdout, password).await?;
        }
        Some(path) => {
            fetch_to_file(&ticket, &path, password).await?;
            println!("{}", path.display());
        }
    }
    Ok(())
}

/// Receive into a new file next to `path`, then rename it onto `path`, so that a failed
/// transfer leaves what was there. The new file gets the mode of the old one.
async fn fetch_to_file(
    ticket: &BlobTicket,
    path: &std::path::Path,
    password: Option<habilis_network::protocol::Password>,
) -> Result<()> {
    remove_dead_parts(path);
    let mut part = path.as_os_str().to_owned();
    part.push(format!(".{:016x}.part", rand::random::<u64>()));
    let part = std::path::PathBuf::from(part);
    let file = std::fs::File::create_new(&part)?;
    // Held until the rename: a part with no lock has no writer.
    file.lock()?;
    let mut file = tokio::fs::File::from_std(file);
    let moved = match receive(ticket, &mut file, path, password).await {
        Ok(()) => tokio::fs::rename(&part, path).await.map_err(Into::into),
        Err(error) => Err(error),
    };
    if moved.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    moved
}

/// Remove each `<path>.<16 hex digits>.part` that a killed fetch left. This is only a cleanup,
/// so an error leaves the file.
fn remove_dead_parts(path: &std::path::Path) {
    let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) else {
        return;
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let Ok(entries) = std::fs::read_dir(parent.unwrap_or(std::path::Path::new("."))) else {
        return;
    };
    let is_part = |entry: &std::fs::DirEntry| is_part_of(&entry.file_name(), name);
    let regular = |entry: &std::fs::DirEntry| entry.file_type().is_ok_and(|kind| kind.is_file());
    for entry in entries.flatten().filter(is_part).filter(regular) {
        let part = entry.path();
        if std::fs::File::open(&part).is_ok_and(|file| file.try_lock().is_ok()) {
            let _ = std::fs::remove_file(part);
        }
    }
}

/// Whether `file_name` is `<name>.<16 hex digits>.part`.
fn is_part_of(file_name: &std::ffi::OsStr, name: &str) -> bool {
    let tail = file_name.to_str().and_then(|text| text.strip_prefix(name));
    let dotted = tail.and_then(|tail| tail.strip_prefix('.')?.strip_suffix(".part"));
    dotted.is_some_and(|random| {
        random.len() == 16 && random.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

async fn receive(
    ticket: &BlobTicket,
    file: &mut tokio::fs::File,
    replaced: &std::path::Path,
    password: Option<habilis_network::protocol::Password>,
) -> Result<()> {
    use tokio::io::AsyncWriteExt as _;

    // Before the first byte, so that the content is never open to more readers than the old one.
    if let Ok(old) = tokio::fs::metadata(replaced).await
        && old.is_file()
    {
        file.set_permissions(without_execute(&old.permissions()))
            .await?;
    }
    blob::fetch(ticket, file, password).await?;
    file.flush().await?;
    Ok(())
}

/// The read and write bits of `old`. The content is what a peer sent, so it gets no execute bit,
/// also when the file that it replaces was a program.
#[cfg(unix)]
fn without_execute(old: &std::fs::Permissions) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::Permissions::from_mode(old.mode() & 0o666)
}

#[cfg(not(unix))]
fn without_execute(old: &std::fs::Permissions) -> std::fs::Permissions {
    old.clone()
}

#[cfg(test)]
mod tests {
    use habilis_network::iroh::{EndpointAddr, SecretKey};
    #[cfg(unix)]
    use habilis_network::net::direct::PayloadPath;
    use habilis_network::ops::blob;
    use habilis_network::ops::blob::{BlobDigest, BlobTicket};
    use habilis_network::protocol::{LookupOpts, TicketSecret};

    /// Serve `content` on loopback and fetch it onto `output`.
    #[cfg(unix)]
    async fn fetch_onto(output: &std::path::Path, content: &str) {
        let spool = output.with_extension("spool");
        let source = output.with_extension("source");
        std::fs::write(&source, content).expect("the temp dir is writable");
        let server = blob::BlobServer::start(
            LookupOpts::loopback(),
            spool.clone(),
            None,
            PayloadPath::DirectOnly,
        )
        .await
        .expect("a loopback endpoint needs no network");
        let ticket = server
            .register(&source, blob::ContentId::new("x6"))
            .await
            .expect("the source file is readable")
            .encode();
        super::fetch(&ticket, None, Some(output.to_path_buf()), None)
            .await
            .expect("the server is up");
        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_dir_all(spool);
    }

    #[cfg(unix)]
    fn empty_folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("the temp dir is writable");
        folder
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fetch_keeps_the_mode_of_the_file_it_replaces() {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = empty_folder("x6-mode");
        let output = folder.join("secret.txt");
        std::fs::write(&output, "old").expect("the temp dir is writable");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o600))
            .expect("the test owns the file");

        fetch_onto(&output, "new").await;

        let mode = std::fs::metadata(&output)
            .expect("the file is there")
            .permissions()
            .mode();
        let content = std::fs::read_to_string(&output).expect("the file is there");
        let _ = std::fs::remove_dir_all(folder);
        assert_eq!(
            (content.as_str(), mode & 0o777),
            ("new", 0o600),
            "a private file became readable for others"
        );
    }

    /// The content is what a peer sent, so a fetch must not make it a program.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fetch_keeps_no_execute_bit_of_the_file_it_replaces() {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = empty_folder("x6-execute");
        let output = folder.join("tool.sh");
        std::fs::write(&output, "old").expect("the temp dir is writable");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o755))
            .expect("the test owns the file");

        fetch_onto(&output, "new").await;

        let mode = std::fs::metadata(&output)
            .expect("the file is there")
            .permissions()
            .mode();
        let _ = std::fs::remove_dir_all(folder);
        assert_eq!(
            mode & 0o7777,
            0o644,
            "the content of a peer can run: {mode:o}"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fetch_removes_a_part_file_with_no_writer() {
        let folder = empty_folder("x6-part");
        let output = folder.join("file.txt");
        let dead = folder.join("file.txt.0123456789abcdef.part");
        let live = folder.join("file.txt.fedcba9876543210.part");
        let other = folder.join("file.txt.notes.part");
        for part in [&dead, &live, &other] {
            std::fs::write(part, "half").expect("the temp dir is writable");
        }
        let writer = std::fs::File::open(&live).expect("the file is there");
        writer.lock().expect("no one else locks it");

        fetch_onto(&output, "new").await;

        let left = (dead.exists(), live.exists(), other.exists());
        let _ = std::fs::remove_dir_all(folder);
        assert_eq!(
            left,
            (false, true, true),
            "(part of a dead fetch, part of a live fetch, file of the user)"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn x6_a_failed_fetch_leaves_the_output_file_unchanged() {
        let address = EndpointAddr::new(SecretKey::from_bytes(&[3; 32]).public())
            .with_ip_addr("127.0.0.1:9".parse().expect("the test literal parses"));
        let dead = BlobTicket::new(
            address,
            TicketSecret::from([9u8; blob::SECRET_LEN]),
            BlobDigest::from([7u8; blob::HASH_LEN]),
            4,
            LookupOpts::loopback(),
            false.into(),
        )
        .password(false)
        .encode();
        let path = std::env::temp_dir().join(format!("x6-{}.txt", std::process::id()));
        std::fs::write(&path, "keep me").expect("the temp dir is writable");

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            super::fetch(&dead, None, Some(path.clone()), None),
        )
        .await;

        let after = std::fs::read_to_string(&path);
        println!("X6 fetch outcome={outcome:?}");
        println!("X6 file after={after:?}");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            after.ok().as_deref(),
            Some("keep me"),
            "a fetch of a dead ticket destroyed the file that was there"
        );
    }
}
