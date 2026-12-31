use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use agent_gossip_topology::pane::Pane;
use serde_json::Value;
use uuid::Uuid;

/// How long all that one focus asks of rex may take.
const FOCUS_WAIT: Duration = Duration::from_secs(5);
/// How often to look whether rex ended.
const LOOK_EVERY: Duration = Duration::from_millis(20);
/// The most of an answer that is read. `block inspect` also tells the whole API of the block.
const ANSWER_MAX: u64 = 4 << 20;

const NO_PANE: &str = "rex shows no such pane";
const NO_ANSWER: &str = "rex did not answer";
const NO_CLIENT: &str = "rex does not tell which device shows this screen";
const NOT_SWITCHED: &str = "rex could not switch to that session";
const NO_REMOTE: &str = "turn on Remote Control in Rex on this device";
/// What rex says when an app takes no action of another client.
const REFUSED: &str = "not accepting actions";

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
/// `rex focus` changes what the server holds, and an app of rex does not follow that. So the app
/// that shows the screen is told to go to the window of the pane, and the focus picks the block of
/// a window that has several.
fn focus(program: &Path, (own, target): (Pane, Pane), until: Instant) -> Result<(), &'static str> {
    // Its own pane first: a rex that hangs or does not run is told as such, and not as a pane
    // that is gone.
    let ours = block_of(program, own, until).map_err(|_| NO_ANSWER)?;
    let theirs = block_of(program, target, until).map_err(|said| missing(&said))?;
    let app = app_in_use(program, own, &ours, until).ok_or(NO_CLIENT)?;
    go_to(program, app, &theirs, until)?;
    let block = target.to_string();
    let session = theirs.session.text("session");
    let window = theirs.window.text("window");
    let words = [
        "focus",
        &block,
        "-s",
        &session,
        "-w",
        &window,
        "--autostart=false",
    ];
    let focused = answer_of(program, &words, until);
    focused.map(drop).map_err(|said| missing(&said))
}

/// Why rex told nothing of a pane: a failure that it gave no word of is no pane that is gone.
fn missing(said: &str) -> &'static str {
    if said.is_empty() { NO_ANSWER } else { NO_PANE }
}

/// The 1 app that the user of the screen looks at, as far as rex tells it: the app that owns the
/// pane of the screen, or else the only app that asked for a size of it. rex does not tell which
/// app was clicked, and of several apps none is taken.
fn app_in_use(program: &Path, own: Pane, ours: &Block, until: Instant) -> Option<Id> {
    if let Some(owner) = ours.owner.filter(|owner| is_app(program, *owner, until)) {
        return Some(owner);
    }
    let block = format!(r#"{{"block_id":"{own}"}}"#);
    let session = ours.session.text("session");
    let words = [
        "api",
        "call",
        "com.superlogical.terminal.size",
        &block,
        "-s",
        &session,
        "--autostart=false",
    ];
    let answer = answer_of(program, &words, until).ok()?;
    let answer: Value = serde_json::from_str(&answer).ok()?;
    let mut apps = answer["desired"]
        .as_array()?
        .iter()
        .filter_map(|asked| Id::parse("client", &asked["client_id"]))
        .filter(|client| is_app(program, *client, until));
    let app = apps.next()?;
    apps.next().is_none().then_some(app)
}

/// Tell the app `client`, and no other one, to show the window of `block`.
fn go_to(program: &Path, client: Id, block: &Block, until: Instant) -> Result<(), &'static str> {
    let client = client.text("client");
    let session = format!("session_id={}", block.session.text("session"));
    let window = format!("window_id={}", block.window.text("window"));
    let words = [
        "-C",
        &client,
        "do",
        "session.select",
        &session,
        &window,
        "--autostart=false",
    ];
    match answer_of(program, &words, until) {
        Ok(_) => Ok(()),
        Err(said) if said.contains(REFUSED) => Err(NO_REMOTE),
        Err(_) => Err(NOT_SWITCHED),
    }
}

/// An id of rex other than that of a block, parsed, so that no text of an answer goes back to rex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Id(Uuid);

impl Id {
    fn parse(kind: &str, value: &Value) -> Option<Self> {
        let id = value.as_str()?.strip_prefix(kind)?.strip_prefix(':')?;
        Uuid::try_parse(id).ok().map(Self)
    }

    fn text(self, kind: &str) -> String {
        format!("{kind}:{}", self.0)
    }
}

/// Where a block is.
struct Block {
    session: Id,
    window: Id,
    /// The client whose size it follows.
    owner: Option<Id>,
}

/// The error is what rex said, empty when it said nothing that reads.
fn block_of(program: &Path, pane: Pane, until: Instant) -> Result<Block, String> {
    let block = pane.to_string();
    let words = ["block", "inspect", &block, "--json", "--autostart=false"];
    let answer = answer_of(program, &words, until)?;
    read_block(&answer).ok_or_else(String::new)
}

fn read_block(answer: &str) -> Option<Block> {
    let answer: Value = serde_json::from_str(answer).ok()?;
    Some(Block {
        session: Id::parse("session", &answer["session_id"])?,
        window: Id::parse("window", &answer["block"]["window_id"])?,
        owner: Id::parse("client", &answer["block"]["owner"]),
    })
}

/// Whether `client` is an app of rex that is connected: the other clients show nothing.
fn is_app(program: &Path, client: Id, until: Instant) -> bool {
    let client = client.text("client");
    let words = ["client", "inspect", &client, "--json", "--autostart=false"];
    let answer = answer_of(program, &words, until).ok();
    let answer: Option<Value> = answer.and_then(|answer| serde_json::from_str(&answer).ok());
    answer.is_some_and(|answer| {
        let told = &answer["client"];
        told["info"]["kind"] == "app" && told["connection_state"] == "connected"
    })
}

/// What rex printed, when it ended well before `until`, and else what it said of its failure. It
/// gets no shell, no terminal and no input, and it is reaped.
fn answer_of(program: &Path, words: &[&str], until: Instant) -> Result<String, String> {
    let mut command = Command::new(program);
    // With the pane of the caller, rex finds only the blocks of its session.
    command.args(words).env_remove("REX_BLOCK");
    command.stdin(Stdio::null()).stderr(Stdio::piped());
    let Ok(mut child) = command.stdout(Stdio::piped()).spawn() else {
        return Err(String::new());
    };
    let printed = child.stdout.take().map(read_aside);
    let complaint = child.stderr.take().map(read_aside);
    let told = |answer: Option<mpsc::Receiver<String>>| {
        let left = until.saturating_duration_since(Instant::now());
        answer.and_then(|answer| answer.recv_timeout(left).ok())
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return told(printed).ok_or_else(String::new),
            Ok(Some(_)) => return Err(told(complaint).unwrap_or_default()),
            Ok(None) if Instant::now() < until => thread::sleep(LOOK_EVERY),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(String::new());
            }
        }
    }
}

/// Read `pipe` while the program runs: more than a pipe holds would stop it.
fn read_aside(pipe: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
    use std::io::Read as _;

    let (told, answer) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if pipe.take(ANSWER_MAX).read_to_end(&mut bytes).is_ok() {
            let _ = told.send(String::from_utf8_lossy(&bytes).into_owned());
        }
    });
    answer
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
    const ONE: &str = "session:00000000-0000-7000-8000-00000000000a";
    const TWO: &str = "session:00000000-0000-7000-8000-00000000000b";
    const WINDOW: &str = "window:00000000-0000-7000-8000-00000000000c";

    const APP: &str = "client:00000000-0000-7000-8000-00000000000d";

    fn pane(block: &str) -> Pane {
        Pane::parse(block).expect("the constant has the form of rex")
    }

    /// A rex of 2 sessions that keeps each call in the file `calls` beside it, and answers more
    /// than a pipe holds.
    fn fake_rex(folder: &Path, focus: &str) -> PathBuf {
        fake_rex_with(folder, "", focus)
    }

    /// [`fake_rex`] with lines of `case` of its own, which win over the others.
    fn fake_rex_with(folder: &Path, first: &str, focus: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let program = folder.join("rex");
        let script = format!(
            "#!/bin/sh\n\
             echo \"$* REX_BLOCK=$REX_BLOCK\" >> \"$(dirname \"$0\")/calls\"\n\
             pad() {{ head -c 200000 /dev/zero | tr '\\0' x; }}\n\
             case \"$1 $3\" in\n\
             {first}\n\
             'block {OWN}') echo '{{\"session_id\":\"{ONE}\",\"block\":{{\"window_id\":\"{WINDOW}\",\"owner\":\"{APP}\"}}}}' ;;\n\
             'client {APP}') echo '{{\"client\":{{\"info\":{{\"kind\":\"app\"}},\"connection_state\":\"connected\"}}}}' ;;\n\
             'block {HERE}') printf '{{\"session_id\":\"{ONE}\",\"block\":{{\"window_id\":\"{WINDOW}\"}},\"api\":\"%s\"}}' \"$(pad)\" ;;\n\
             'block {AWAY}') echo '{{\"session_id\":\"{TWO}\",\"block\":{{\"window_id\":\"{WINDOW}\"}}}}' ;;\n\
             'block '*) echo 'Error: not found' >&2; exit 3 ;;\n\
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
    fn the_app_of_the_screen_goes_to_the_pane_of_each_session() {
        let folder = folder("sessions");
        let mut focus = RexFocus::new(fake_rex(&folder, "exit 0"), pane(OWN));
        for (block, session) in [(HERE, ONE), (AWAY, TWO)] {
            assert_eq!(open(&mut focus, block), None, "it is shown");
            let asked = calls(&folder);
            let [.., select, last] = asked.as_slice() else {
                panic!("rex was not asked twice: {asked:?}");
            };
            assert_eq!(
                select,
                &format!(
                    "-C {APP} do session.select session_id={session} window_id={WINDOW} \
                     --autostart=false REX_BLOCK="
                ),
                "that app and no other one"
            );
            assert_eq!(
                last,
                &format!("focus {block} -s {session} -w {WINDOW} --autostart=false REX_BLOCK="),
                "the id as its own word, and no pane of a caller"
            );
        }
        let asked = calls(&folder).len();
        let gone = open(&mut focus, GONE);
        assert_eq!(gone, Some(rex_focus::NO_PANE), "a closed pane");
        let later = calls(&folder).split_off(asked);
        assert!(
            later.iter().all(|call| !call.starts_with("focus")),
            "nothing that is gone is focused: {later:?}"
        );
        assert_eq!(focus.failure(), None, "it is told one time");
        fs::remove_dir_all(folder).expect("the test made it");
    }

    #[test]
    fn a_rex_that_does_not_end_is_stopped_at_the_limit() {
        assert_eq!(
            rex_focus::FOCUS_WAIT,
            Duration::from_secs(5),
            "for all of 1 focus"
        );
        let folder = folder("hangs");
        let program = fake_rex(&folder, "exec sleep 30");
        let started = Instant::now();
        let until = started + Duration::from_secs(1);
        let shown = rex_focus::focus(&program, (pane(OWN), pane(HERE)), until);
        assert_eq!(shown, Err(rex_focus::NO_ANSWER), "no word of a gone pane");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        fs::remove_dir_all(folder).expect("the test made it");
    }

    const OTHER_APP: &str = "client:00000000-0000-7000-8000-00000000000e";

    /// A line of `case`: rex prints `json` for `words`.
    fn prints(words: &str, json: &str) -> String {
        format!("'{words}') echo '{json}' ;;\n")
    }

    /// The pane of the screen, owned by `owner` or by no client.
    fn own_block(owner: Option<&str>) -> String {
        let owner = owner.map_or_else(|| "null".to_owned(), |owner| format!("\"{owner}\""));
        let block = format!(
            "{{\"session_id\":\"{ONE}\",\"block\":{{\"window_id\":\"{WINDOW}\",\"owner\":{owner}}}}}"
        );
        prints(&format!("block {OWN}"), &block)
    }

    fn asked_for_a_size(clients: &[&str]) -> String {
        let asked: Vec<String> = clients
            .iter()
            .map(|client| format!("{{\"client_id\":\"{client}\"}}"))
            .collect();
        let size = format!("{{\"desired\":[{}]}}", asked.join(","));
        prints("api com.superlogical.terminal.size", &size)
    }

    fn client(id: &str, kind: &str, state: &str) -> String {
        let told = format!(
            "{{\"client\":{{\"info\":{{\"kind\":\"{kind}\"}},\"connection_state\":\"{state}\"}}}}"
        );
        prints(&format!("client {id}"), &told)
    }

    /// What a focus of `HERE` shows when rex answers with `cases`, and what rex was asked to do.
    fn jump(name: &str, cases: &[String]) -> (Option<&'static str>, Vec<String>) {
        let folder = folder(name);
        let program = fake_rex_with(&folder, &cases.concat(), "exit 0");
        let shown = open(&mut RexFocus::new(program, pane(OWN)), HERE);
        let mut done = calls(&folder);
        done.retain(|call| call.starts_with("-C ") || call.starts_with("focus"));
        fs::remove_dir_all(folder).expect("the test made it");
        (shown, done)
    }

    #[test]
    fn with_no_app_that_owns_the_screen_the_only_app_that_asked_for_its_size_is_taken() {
        let other_app = client(OTHER_APP, "app", "connected");
        let owners = [
            ("none", own_block(None), String::new()),
            ("tty", own_block(Some(APP)), client(APP, "cli", "connected")),
            (
                "away",
                own_block(Some(APP)),
                client(APP, "app", "reconnecting"),
            ),
        ];
        for (name, block, owner) in owners {
            let asked = asked_for_a_size(&[OTHER_APP]);
            let (shown, done) = jump(name, &[block, owner, asked, other_app.clone()]);
            assert_eq!(shown, None, "{name}");
            assert!(
                done[0].starts_with(&format!("-C {OTHER_APP} do session.select ")),
                "{name}: {done:?}"
            );
            assert_eq!(done.len(), 2, "1 select and 1 focus: {done:?}");
        }
    }

    #[test]
    fn with_no_app_or_several_nothing_moves() {
        let two = [
            client(APP, "app", "connected"),
            client(OTHER_APP, "app", "connected"),
        ]
        .concat();
        let cases = [
            ("two", asked_for_a_size(&[APP, OTHER_APP]), two),
            ("nobody", asked_for_a_size(&[]), String::new()),
            (
                "gone",
                asked_for_a_size(&[APP]),
                client(APP, "app", "reconnecting"),
            ),
            (
                "silent",
                "'api com.superlogical.terminal.size') exit 1 ;;\n".to_owned(),
                String::new(),
            ),
        ];
        for (name, asked, clients) in cases {
            let (shown, done) = jump(name, &[own_block(None), asked, clients]);
            assert_eq!(shown, Some(rex_focus::NO_CLIENT), "{name}");
            assert!(done.is_empty(), "{name}: {done:?}");
        }
    }

    #[test]
    fn a_select_that_rex_refuses_is_told_and_nothing_is_focused() {
        for (name, said, told) in [
            (
                "off",
                "Error: Rex for iOS is not accepting actions.",
                rex_focus::NO_REMOTE,
            ),
            ("busy", "Error: still running.", rex_focus::NOT_SWITCHED),
        ] {
            let refused = format!("'-C do') echo '{said}' >&2; exit 1 ;;\n");
            let (shown, done) = jump(name, &[refused]);
            assert_eq!(shown, Some(told), "{name}");
            assert_eq!(done.len(), 1, "the select alone: {done:?}");
        }
    }

    #[test]
    fn a_screen_whose_pane_rex_does_not_tell_moves_nothing() {
        let unknown = format!("'block {OWN}') exit 3 ;;\n");
        let (shown, done) = jump("unknown", &[unknown]);
        assert_eq!(shown, Some(rex_focus::NO_ANSWER), "not a gone pane");
        assert!(done.is_empty(), "{done:?}");
    }

    #[test]
    fn a_select_that_does_not_end_is_stopped_at_the_limit() {
        let folder = folder("select-hangs");
        let program = fake_rex_with(&folder, "'-C do') exec sleep 30 ;;", "exit 0");
        let started = Instant::now();
        let until = started + Duration::from_secs(1);
        let shown = rex_focus::focus(&program, (pane(OWN), pane(HERE)), until);
        assert_eq!(shown, Err(rex_focus::NOT_SWITCHED), "the app did not go");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "one limit for all"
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
