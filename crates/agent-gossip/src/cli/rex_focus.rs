use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use agent_gossip_topology::pane::Pane;
use serde_json::Value;

/// How long all that one focus asks of rex may take.
const FOCUS_WAIT: Duration = Duration::from_secs(5);
/// How often to look whether rex ended.
const LOOK_EVERY: Duration = Duration::from_millis(20);
/// The most of an answer that is read. `block inspect` also tells the whole API of the block.
const ANSWER_MAX: u64 = 4 << 20;

const NO_PANE: &str = "rex shows no such pane";
const NO_ANSWER: &str = "rex did not answer";
const OTHER_SESSION: &str = "the pane is in another rex session";

/// The rex that the screen runs in, to show the pane of an agent.
pub(super) struct RexFocus {
    program: PathBuf,
    /// The pane of the screen.
    own: Pane,
    /// The focus that runs: 1 at most.
    running: Option<JoinHandle<Result<(), &'static str>>>,
}

impl RexFocus {
    /// `None` when the screen runs in no pane of rex, or the program of rex is not found.
    pub(super) fn here() -> Option<Self> {
        let own = Pane::parse(&std::env::var("REX_BLOCK").ok()?)?;
        let folders = std::env::var_os("REX_BIN_DIR").map(PathBuf::from);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let folders = folders.into_iter().chain(std::env::split_paths(&path));
        Some(Self::new(program_in(folders)?, own))
    }

    fn new(program: PathBuf, own: Pane) -> Self {
        Self {
            program,
            own,
            running: None,
        }
    }

    /// Show `pane`, on a thread of its own. While one runs, another is not started.
    pub(super) fn open(&mut self, pane: Pane) {
        if self.running.as_ref().is_some_and(|run| !run.is_finished()) {
            return;
        }
        let (program, own) = (self.program.clone(), self.own);
        self.running = Some(thread::spawn(move || {
            focus(&program, (own, pane), Instant::now() + FOCUS_WAIT)
        }));
    }

    /// Why the last [`Self::open`] showed nothing, one time, when it has ended.
    pub(super) fn failure(&mut self) -> Option<&'static str> {
        if !self.running.as_ref()?.is_finished() {
            return None;
        }
        self.running.take()?.join().ok()?.err()
    }
}

fn program_in(folders: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    folders
        .map(|folder| folder.join("rex"))
        .find(|program| program.is_file())
}

/// Show the pane `target` to the user of the screen in the pane `own`.
///
/// `rex focus` changes the window of the session of its pane, and the app keeps showing the session
/// that it shows. So a pane of another session is not reported as shown.
fn focus(program: &Path, (own, target): (Pane, Pane), until: Instant) -> Result<(), &'static str> {
    let theirs = session_of(program, target, until).ok_or(NO_PANE)?;
    let ours = session_of(program, own, until).ok_or(NO_ANSWER)?;
    if theirs != ours {
        return Err(OTHER_SESSION);
    }
    let block = target.to_string();
    let focused = answer_of(program, &["focus", &block, "--autostart=false"], until);
    focused.map(drop).ok_or(NO_PANE)
}

fn session_of(program: &Path, pane: Pane, until: Instant) -> Option<String> {
    let block = pane.to_string();
    let words = ["block", "inspect", &block, "--json", "--autostart=false"];
    let answer = answer_of(program, &words, until)?;
    let answer: Value = serde_json::from_slice(&answer).ok()?;
    answer["session_id"].as_str().map(str::to_owned)
}

/// What rex printed, when it ended well before `until`. It gets no shell, no terminal and no input,
/// and it is reaped.
fn answer_of(program: &Path, words: &[&str], until: Instant) -> Option<Vec<u8>> {
    use std::io::Read as _;

    let mut command = Command::new(program);
    // With the pane of the caller, rex finds only the blocks of its session.
    command.args(words).env_remove("REX_BLOCK");
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let mut child = command.stdout(Stdio::piped()).spawn().ok()?;
    let printed = child.stdout.take()?.take(ANSWER_MAX);
    // Read while it runs: more than a pipe holds would stop it.
    let (told, answer) = mpsc::channel();
    thread::spawn(move || {
        let mut printed = printed;
        let mut bytes = Vec::new();
        if printed.read_to_end(&mut bytes).is_ok() {
            let _ = told.send(bytes);
        }
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let left = until.saturating_duration_since(Instant::now());
                return answer.recv_timeout(left).ok();
            }
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < until => thread::sleep(LOOK_EVERY),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use std::{fs, thread};

    use agent_gossip_topology::pane::Pane;

    use crate::cli::rex_focus::{self, RexFocus};

    const OWN: &str = "block:00000000-0000-7000-8000-000000000001";
    const HERE: &str = "block:00000000-0000-7000-8000-000000000002";
    const AWAY: &str = "block:00000000-0000-7000-8000-000000000003";
    const GONE: &str = "block:00000000-0000-7000-8000-000000000004";

    fn pane(block: &str) -> Pane {
        Pane::parse(block).expect("the constant has the form of rex")
    }

    /// A rex of 2 sessions that keeps each call in the file `calls` beside it, and answers more
    /// than a pipe holds.
    fn fake_rex(folder: &Path, focus: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let program = folder.join("rex");
        let script = format!(
            "#!/bin/sh\n\
             echo \"$* REX_BLOCK=$REX_BLOCK\" >> \"$(dirname \"$0\")/calls\"\n\
             pad() {{ head -c 200000 /dev/zero | tr '\\0' x; }}\n\
             case \"$1 $3\" in\n\
             'block {OWN}'|'block {HERE}') echo \"{{\\\"session_id\\\":\\\"a\\\",\\\"api\\\":\\\"$(pad)\\\"}}\" ;;\n\
             'block {AWAY}') echo '{{\"session_id\":\"b\"}}' ;;\n\
             'block '*) exit 3 ;;\n\
             focus*) {focus} ;;\n\
             esac\n"
        );
        fs::write(&program, script).expect("the folder of the test is writable");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
            .expect("the test owns the file");
        program
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("rex-focus-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("the temporary folder is writable");
        folder
    }

    fn calls(folder: &Path) -> Vec<String> {
        let calls = fs::read_to_string(folder.join("calls")).unwrap_or_default();
        calls.lines().map(str::to_owned).collect()
    }

    fn open(focus: &mut RexFocus, block: &str) -> Option<&'static str> {
        focus.open(pane(block));
        let until = Instant::now() + Duration::from_secs(20);
        while focus.running.as_ref().is_some_and(|run| !run.is_finished()) {
            assert!(Instant::now() < until, "the focus of {block} has a limit");
            thread::sleep(Duration::from_millis(10));
        }
        focus.failure()
    }

    #[test]
    fn only_a_pane_of_the_session_of_the_screen_gets_the_focus() {
        let folder = folder("sessions");
        let mut focus = RexFocus::new(fake_rex(&folder, "exit 0"), pane(OWN));
        assert_eq!(open(&mut focus, HERE), None, "it is shown");
        let last = calls(&folder).pop().expect("rex was asked");
        assert_eq!(
            last,
            format!("focus {HERE} --autostart=false REX_BLOCK="),
            "the id as its own word, and no pane of a caller"
        );
        let asked = calls(&folder).len();
        let away = open(&mut focus, AWAY);
        assert_eq!(away, Some(rex_focus::OTHER_SESSION), "not told as shown");
        let gone = open(&mut focus, GONE);
        assert_eq!(gone, Some(rex_focus::NO_PANE), "a closed pane");
        let later = calls(&folder).split_off(asked);
        assert!(
            later.iter().all(|call| !call.starts_with("focus")),
            "nothing that the user cannot see is focused: {later:?}"
        );
        assert_eq!(focus.failure(), None, "it is told one time");
        fs::remove_dir_all(folder).expect("the test made it");
    }

    #[test]
    fn a_rex_that_does_not_end_is_stopped_at_the_limit() {
        let folder = folder("hangs");
        let program = fake_rex(&folder, "exec sleep 30");
        let started = Instant::now();
        let until = started + Duration::from_secs(1);
        let shown = rex_focus::focus(&program, (pane(OWN), pane(HERE)), until);
        assert_eq!(shown, Err(rex_focus::NO_PANE), "it showed nothing");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        fs::remove_dir_all(folder).expect("the test made it");
    }

    #[test]
    fn one_focus_runs_at_a_time() {
        let folder = folder("one");
        let mut focus = RexFocus::new(fake_rex(&folder, "sleep 1"), pane(OWN));
        focus.open(pane(HERE));
        focus.open(pane(HERE));
        assert_eq!(open(&mut focus, HERE), None, "the first one ends well");
        let focused = calls(&folder);
        let focused = focused.iter().filter(|call| call.starts_with("focus"));
        assert_eq!(focused.count(), 1, "the clicks in its time start nothing");
        fs::remove_dir_all(folder).expect("the test made it");
    }

    #[test]
    fn the_program_is_taken_from_the_folder_that_holds_it() {
        let folder = folder("found");
        let program = fake_rex(&folder, "exit 0");
        let folders = [folder.join("none"), folder.clone()];
        let found = rex_focus::program_in(folders.into_iter());
        assert_eq!(found, Some(program), "the folder with no rex is passed");
        assert_eq!(rex_focus::program_in(std::iter::empty()), None, "nowhere");
        fs::remove_dir_all(folder).expect("the test made it");
    }
}
