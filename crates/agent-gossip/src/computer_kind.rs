#[cfg(any(target_os = "macos", all(test, unix)))]
use std::process::Stdio;
#[cfg(any(target_os = "macos", all(test, unix)))]
use std::time::Duration;

use agent_gossip_topology::topology::Computer;
#[cfg(any(target_os = "macos", all(test, unix)))]
use tokio::io::AsyncReadExt;
#[cfg(any(target_os = "macos", all(test, unix)))]
use tokio::process::Command;
use tokio::sync::watch;

/// How long a program of the system can take. Each one here answers in a few milliseconds.
#[cfg(target_os = "macos")]
const READ_LIMIT: Duration = Duration::from_secs(2);

/// The most that is read of what a program prints.
#[cfg(any(target_os = "macos", all(test, unix)))]
const PRINTED_MAX_BYTES: u64 = 64 * 1024;

/// The kind of this computer, which arrives when the system told it. It is none until then, and
/// none for good when the system does not tell it. The caller does not wait for it.
#[cfg(target_os = "macos")]
pub(crate) fn computer_kind() -> watch::Receiver<Option<Computer>> {
    let (kind, seen) = watch::channel(None);
    tokio::spawn(async move {
        kind.send_replace(read_mac().await);
    });
    seen
}

/// The kind of this computer. Here the system alone tells it, at once.
#[cfg(not(target_os = "macos"))]
pub(crate) fn computer_kind() -> watch::Receiver<Option<Computer>> {
    watch::channel(of_system(std::env::consts::OS)).1
}

#[cfg(target_os = "macos")]
async fn read_mac() -> Option<Computer> {
    let product = ["-r", "-d1", "-k", "product-name"];
    let (registry, model) = tokio::join!(
        printed("/usr/sbin/ioreg", &product, READ_LIMIT),
        printed("/usr/sbin/sysctl", &["-n", "hw.model"], READ_LIMIT),
    );
    of_mac(&registry.unwrap_or_default(), &model.unwrap_or_default())
}

/// What `program` prints. A program that is not done after `limit`, or whose output cannot be read,
/// is killed and reaped, and gives none. Only the first [`PRINTED_MAX_BYTES`] bytes are kept: a
/// program that prints so much more that the pipe fills is not done in time.
#[cfg(any(target_os = "macos", all(test, unix)))]
async fn printed(program: &str, args: &[&str], limit: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).kill_on_drop(true);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?.take(PRINTED_MAX_BYTES);
    let mut output = Vec::new();
    let done = tokio::time::timeout(limit, async {
        stdout.read_to_end(&mut output).await?;
        child.wait().await
    })
    .await;
    if !matches!(done, Ok(Ok(_))) {
        // It waits for the end too, so that no zombie stays.
        drop(child.kill().await);
        return None;
    }
    Some(String::from_utf8_lossy(&output).into_owned())
}

/// Off macOS the system alone tells the kind, for a laptop too.
#[cfg(any(not(target_os = "macos"), test))]
fn of_system(system: &str) -> Option<Computer> {
    match system {
        "linux" => Some(Computer::Server),
        "windows" => Some(Computer::Tower),
        _ => None,
    }
}

/// The kind of a Mac, from the product name in what `ioreg` prints, such as
/// `"product-name" = <"Mac mini (2023)">`. An Intel Mac has no product name, and there `model`, such
/// as `MacBookPro16,1`, names the kind. A newer `model`, such as `Mac14,3`, does not.
#[cfg(any(target_os = "macos", test))]
fn of_mac(registry: &str, model: &str) -> Option<Computer> {
    let product = registry
        .lines()
        .find(|line| line.contains("\"product-name\""));
    let product = product.and_then(|line| line.split_once("<\""));
    let product = product.and_then(|(_, value)| value.split_once('"'));
    let name = product.map_or_else(|| model.trim(), |(name, _)| name);
    let starts = |start| name.starts_with(start);
    if starts("MacBook") {
        Some(Computer::Laptop)
    } else if starts("Mac mini") || starts("Macmini") || starts("Mac Studio") {
        Some(Computer::Mini)
    } else if starts("iMac") {
        Some(Computer::Desktop)
    } else if starts("Mac Pro") && name.contains("Rack") {
        Some(Computer::Server)
    } else if starts("Mac Pro") || starts("MacPro") {
        Some(Computer::Tower)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::time::{Duration, Instant};

    use agent_gossip_topology::topology::Computer;
    #[cfg(unix)]
    use rustix::process::{Pid, test_kill_process};

    use super::{computer_kind, of_mac, of_system, printed};

    #[test]
    fn the_product_name_of_a_mac_tells_its_kind() {
        let cases = [
            ("MacBook Pro (16-inch, 2023)", Some(Computer::Laptop)),
            ("MacBook Air (M2, 2022)", Some(Computer::Laptop)),
            ("Mac mini (2023)", Some(Computer::Mini)),
            ("Mac Studio (2023)", Some(Computer::Mini)),
            ("iMac (24-inch, 2023)", Some(Computer::Desktop)),
            ("Mac Pro (2023)", Some(Computer::Tower)),
            ("Mac Pro (Rack, 2023)", Some(Computer::Server)),
            ("Apple Virtual Machine 1", None),
        ];
        for (name, wanted) in cases {
            let printed = format!("+-o product\n  {{\n  \"product-name\" = <\"{name}\">\n  }}\n");
            assert_eq!(of_mac(&printed, "Mac14,3"), wanted, "{name}");
        }
    }

    #[test]
    fn an_intel_mac_with_no_product_name_tells_its_kind_by_its_model() {
        let cases = [
            ("MacBookPro16,1\n", Some(Computer::Laptop)),
            ("MacBookAir9,1", Some(Computer::Laptop)),
            ("MacBook10,1", Some(Computer::Laptop)),
            ("iMac20,1", Some(Computer::Desktop)),
            ("iMacPro1,1", Some(Computer::Desktop)),
            ("Macmini8,1", Some(Computer::Mini)),
            ("MacPro7,1", Some(Computer::Tower)),
            ("Mac14,3", None),
            ("VirtualMac2,1", None),
            ("", None),
        ];
        for (model, wanted) in cases {
            assert_eq!(of_mac("", model), wanted, "{model:?}");
        }
    }

    #[test]
    fn off_macos_the_system_alone_tells_the_kind() {
        let cases = [
            ("linux", Some(Computer::Server)),
            ("windows", Some(Computer::Tower)),
            ("freebsd", None),
        ];
        for (system, wanted) in cases {
            assert_eq!(of_system(system), wanted, "{system}");
        }
    }

    #[tokio::test]
    async fn a_read_of_this_computer_ends() {
        let mut kind = computer_kind();
        // The sender goes when the read is done, and a system that answers at once has none.
        while kind.changed().await.is_ok() {}
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_gives_what_it_prints() {
        let text = printed("/bin/echo", &["kind"], Duration::from_secs(10)).await;
        assert_eq!(text.as_deref(), Some("kind\n"), "as it was printed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_prints_without_end_gives_none() {
        let text = printed("/usr/bin/yes", &[], Duration::from_secs(1)).await;
        assert_eq!(
            text, None,
            "the daemon keeps no more than the cap, and waits no longer"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_hangs_is_killed_and_reaped() {
        let name = format!("agent-gossip-computer-{}", std::process::id());
        let file = std::env::temp_dir().join(name);
        let script = format!("echo $$ > '{}'; exec sleep 600", file.display());
        let start = Instant::now();
        let text = printed("/bin/sh", &["-c", &script], Duration::from_secs(1)).await;
        assert_eq!(
            text, None,
            "what a killed program printed is not a whole answer"
        );
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the limit ended it"
        );
        let written = std::fs::read_to_string(&file).expect("the shell started in the limit");
        std::fs::remove_file(&file).expect("the file is its own");
        let pid: i32 = written.trim().parse().expect("a shell writes its own pid");
        let pid = Pid::from_raw(pid).expect("a pid of a process is above 0");
        // A zombie still takes a signal, so this tells that it was reaped too.
        assert!(
            test_kill_process(pid).is_err(),
            "a daemon lives for long, and leaves no process behind"
        );
    }
}
