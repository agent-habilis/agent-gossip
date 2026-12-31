//! The boxes below the topology, and the footer.

use std::ops::Range;

use visage_tui::tui::width;
use visage_tui::{Attrs, Color, Padding, View};

use crate::graph::{CHAT, PEER, TASKS, place_icon, span};
use crate::topology::{Event, EventKind, Task, TaskState, Topology};
use crate::widgets::{Pill, bar, column, flexible, panel, row, styled, text};

/// The rows of the tasks and of the log, next to the topology.
const ENTRIES: u16 = 5;
/// The height of their boxes, with the border and the padding.
pub(crate) const PANEL: u16 = ENTRIES + 2 + BOX_PADDING.top;
/// The padding of the 3 boxes of the window.
pub(crate) const BOX_PADDING: Padding = Padding {
    top: 1,
    right: 1,
    bottom: 0,
    left: 1,
};
/// The padding of a card.
pub(crate) const SIDES: Padding = Padding {
    top: 0,
    right: 1,
    bottom: 0,
    left: 1,
};
/// The columns of a task row that are no nickname, state, label or age: the border and the padding
/// of the box, the emoji and its space, and the two gaps around the state.
const ROW_EDGES: i32 = 4 + 3 + 4;
/// The age and the gap before it.
const AGE_COLUMNS: i32 = 5;
const LABEL_LEAST: i32 = 8;
/// The columns of the state of a task: its bar.
/// The columns of the longest action of an event, `asks user`.
const ACTION: u16 = 9;
/// With fewer columns than this, an event has no time.
const TIME_WIDTH: i32 = 56;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Topology,
    Tasks,
    Log,
}

/// The room of a list.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Room {
    /// Of the box, with its border.
    pub columns: i32,
    /// For the entries. With `None` the box is one of three, and has its fixed height.
    pub rows: Option<i32>,
    /// The entries that the user scrolled past.
    pub offset: i32,
}

impl Room {
    fn entries(&self) -> usize {
        let rows = self.rows.unwrap_or(i32::from(ENTRIES));
        usize::try_from(rows).unwrap_or(0)
    }

    fn height(&self) -> Option<u16> {
        self.rows.is_none().then_some(PANEL)
    }

    /// The entries that do not fit, of `count`.
    pub(crate) fn hidden(&self, count: usize) -> i32 {
        i32::try_from(count.saturating_sub(self.entries())).unwrap_or(0)
    }

    /// How many entries to skip, of `count`.
    fn skipped(&self, count: usize) -> usize {
        usize::try_from(self.offset.clamp(0, self.hidden(count))).unwrap_or(0)
    }
}

/// The emoji of a state, as `getTaskIcon` of the agent-gossip plugins.
fn icon(state: TaskState) -> &'static str {
    match state {
        TaskState::Working => "🔄",

        TaskState::Overdue => "⌛",
        TaskState::Done => "✅",
        TaskState::Failed | TaskState::Canceled => "❌",
        // The others wait on someone.
        TaskState::Waiting
        | TaskState::Question
        | TaskState::Result
        | TaskState::WaitingUser
        | TaskState::Parked => "⏳",
    }
}

/// A dot for each tenth.
pub(crate) fn dots(percent: i32) -> String {
    const DOTS: usize = 10;
    let full = usize::try_from((percent.clamp(0, 100) + 5) / 10).unwrap_or(0);
    format!("{}{}", "●".repeat(full), "○".repeat(DOTS - full))
}

/// The bar of a task in work, or the name of another state, as `openBadge` of the plugins has it
/// for the sender.
pub(crate) fn state_text(task: &Task) -> String {
    let name = match task.state {
        TaskState::Working => match task.percent {
            Some(percent) => return dots(percent),
            None => "working",
        },
        TaskState::Waiting => "waiting",
        TaskState::Question => "question",
        TaskState::Result => "result",
        TaskState::WaitingUser => "user",
        TaskState::Parked => "parked",
        TaskState::Overdue => "overdue",
        TaskState::Done => "done",
        TaskState::Failed => "failed",
        TaskState::Canceled => "canceled",
    };
    name.to_owned()
}

/// The part of a text of `length` characters that is lit at a tick. The band comes in at the left,
/// goes out at the right, and waits before the next time.
fn lit(length: usize, tick: i32) -> Range<usize> {
    const BAND: usize = 3;
    const PAUSE: usize = 12;
    let cycle = length + BAND + PAUSE;
    let place = usize::try_from(tick).unwrap_or(0) % cycle;
    place.saturating_sub(BAND).min(length)..place.min(length)
}

/// The state of an open task, with a band of light that shows that the task is live.
fn wave(value: &str, color: Color, tick: i32) -> View {
    let chars: Vec<char> = value.chars().collect();
    let lit = lit(chars.len(), tick);
    let part = |shade, run: &[char]| {
        let run: String = run.iter().collect();
        text(shade, &run)
    };
    let parts = vec![
        part(Color::White, &chars[..lit.start]),
        part(color, &chars[lit.clone()]),
        part(Color::White, &chars[lit.end..]),
    ];
    row(0, parts)
}

/// The columns of the longest nickname of the gossip. It is of all peers, not only the ones in view,
/// so that no column moves when a row comes or goes.
fn name_width(topology: &Topology) -> u16 {
    let names = (0..topology.peers.len()).map(|peer| width::string_width(&topology.name(peer)));
    u16::try_from(names.max().unwrap_or(0)).unwrap_or(0)
}

/// With a selected peer, only the tasks that it sent or received.
pub(crate) fn tasks_of(topology: &Topology, focus: Option<usize>) -> Vec<&Task> {
    let all = topology.tasks.iter();
    let of_focus = all.filter(|task| focus.is_none_or(|peer| task.is_of(peer)));
    let mut found: Vec<&Task> = of_focus.collect();
    // The open ones first. The source gives the newest first, and the sort keeps that.
    found.sort_by_key(|task| !task.state.is_open());
    found
}

/// The closed tasks of all, or the selected peer.
pub(crate) fn tasks_title(topology: &Topology, focus: Option<usize>, is_full: bool) -> Pill {
    let all = tasks_of(topology, focus);
    let closed = all.iter().filter(|task| !task.state.is_open()).count();
    let count = format!("{closed}/{}", all.len());
    let right = (
        focus.map_or(count, |peer| peer_name(topology, peer)),
        Color::Green,
    );
    Pill {
        right: Some(lost_over(topology, is_full).unwrap_or(right)),
        ..Pill::one(format!("{TASKS} tasks"), Color::BrightGreen)
    }
}

/// What says that the daemon does not answer. A full list has it in its title, where the topology
/// box has it, as that box is not on the screen then.
fn lost_over(topology: &Topology, is_full: bool) -> Option<(String, Color)> {
    let lost = topology.lost.filter(|_| is_full)?;
    Some((no_answer(lost), Color::Yellow))
}

fn no_answer(seconds: i32) -> String {
    format!("no answer for {}", span(seconds))
}

/// The task list of the agent-gossip plugins (`layoutTaskRows`): the emoji, the worker, the
/// state, and the label, in columns as wide as their widest row in view.
pub(crate) fn tasks(topology: &Topology, focus: Option<usize>, room: Room, tick: i32) -> View {
    let all = tasks_of(topology, focus);
    let shown = all.iter().skip(room.skipped(all.len()));
    let shown = shown.take(room.entries()).map(|task| {
        let name = topology.name(task.worker);
        (*task, name)
    });
    let shown: Vec<(&Task, String)> = shown.collect();
    let names = shown.iter().map(|(_, name)| columns_of(name));
    let states = shown.iter().map(|(task, _)| columns_of(&state_text(task)));
    let widest_name = names.max().unwrap_or(0);
    let widest_state = states.max().unwrap_or(0);
    // The age goes before the label is cut below its least width.
    let fixed = ROW_EDGES + i32::from(widest_name) + i32::from(widest_state) + AGE_COLUMNS;
    let label = room.columns - fixed;
    let columns = Columns {
        name: widest_name,
        state: widest_state,
        has_age: label >= LABEL_LEAST,
    };
    let mut rows = Vec::new();
    for ((task, name), place) in shown.iter().zip(0..) {
        // The rows do not wave in step, and with no daemon nothing is live.
        let tick = topology.lost.map_or(tick + place * 7, |_| 0);
        rows.push(task_row(task, name, &columns, tick));
    }
    if rows.is_empty() {
        // A peer that told nothing is not a peer with no task.
        let is_untold = focus.is_some_and(|peer| !topology.peers[peer].reports_tasks);
        let none = if is_untold {
            "no task report"
        } else {
            "no tasks"
        };
        rows.push(text(Color::BrightBlack, none));
    }
    let title = tasks_title(topology, focus, room.rows.is_some());
    panel(&title, room.height(), BOX_PADDING, rows)
}

fn columns_of(value: &str) -> u16 {
    u16::try_from(width::string_width(value)).unwrap_or(0)
}

/// The widths of the columns of the task list.
struct Columns {
    name: u16,
    state: u16,
    has_age: bool,
}

fn task_row(task: &Task, name: &str, columns: &Columns, tick: i32) -> View {
    let value = state_text(task);
    let state = match task.state {
        TaskState::Done => text(Color::BrightGreen, &value),
        TaskState::Failed | TaskState::Canceled => text(Color::BrightRed, &value),
        TaskState::Working => wave(&value, Color::BrightGreen, tick),
        TaskState::Question
        | TaskState::Result
        | TaskState::WaitingUser
        | TaskState::Parked
        | TaskState::Overdue => text(Color::BrightYellow, &value),
        TaskState::Waiting => wave(&value, Color::BrightBlack, tick),
    };
    let (peer, label) = if task.state.is_open() {
        (Color::BrightBlue, Color::White)
    } else {
        (Color::BrightBlack, Color::BrightBlack)
    };
    let head = vec![
        View::text(icon(task.state)),
        column(columns.name, text(peer, name)),
    ];
    let mut cells = vec![
        row(1, head),
        column(columns.state, state),
        flexible(vec![text(label, &task.label)]),
    ];
    if columns.has_age {
        let age = task.age.map_or_else(|| "–".to_owned(), span);
        cells.push(text(Color::BrightBlack, &format!("{age:>3}")));
    }
    row(2, cells)
}

fn event_color(event: &Event) -> Color {
    match event.kind {
        EventKind::Presence => Color::BrightBlack,
        EventKind::Message => Color::BrightWhite,
        EventKind::Task => Color::BrightBlue,
        EventKind::Link => Color::Cyan,
        EventKind::Problem => Color::BrightYellow,
    }
}

/// With a selected peer, only what it did, and what happened to its tasks.
pub(crate) fn events_of(topology: &Topology, focus: Option<usize>) -> Vec<&Event> {
    let all = topology.log.iter();
    all.filter(|event| focus.is_none_or(|peer| event.is_about(peer)))
        .collect()
}

pub(crate) fn log_title(topology: &Topology, focus: Option<usize>, is_full: bool) -> Pill {
    let peer = focus.map(|peer| (peer_name(topology, peer), Color::Magenta));
    Pill {
        right: lost_over(topology, is_full).or(peer),
        ..Pill::one("\u{f02da} logs", Color::BrightMagenta)
    }
}

/// The time, the peer, the action and the detail, in columns. The newest event is at the bottom,
/// and a scroll goes up from there.
pub(crate) fn log(topology: &Topology, focus: Option<usize>, room: Room) -> View {
    let all = events_of(topology, focus);
    let end = all.len() - room.skipped(all.len());
    let first = end.saturating_sub(room.entries());
    let peers = name_width(topology);
    let rows = all[first..end].iter().map(|event| {
        let peer = styled(
            Color::White,
            Attrs::BOLD,
            &topology.actor_name(&event.actor),
        );
        let mut cells = vec![
            column(peers, peer),
            column(ACTION, text(event_color(event), event.action)),
            flexible(vec![text(Color::White, &event.detail)]),
        ];
        if room.columns >= TIME_WIDTH {
            cells.insert(0, text(Color::BrightBlack, &event.time));
        }
        row(2, cells)
    });
    let mut rows: Vec<View> = rows.collect();
    if rows.is_empty() {
        rows.push(text(Color::BrightBlack, "no events"));
    }
    let title = log_title(topology, focus, room.rows.is_some());
    panel(&title, room.height(), BOX_PADDING, rows)
}

/// A peer as the titles name it.
fn peer_name(topology: &Topology, peer: usize) -> String {
    format!("{PEER} {}", topology.name(peer))
}

/// The gossip segment of agent-statusline: the nickname of the selected peer or else of the
/// observer, and the gossip with the number of its agents. When the daemon does not answer, that
/// is in place of the gossip.
pub(crate) fn gossip_pill(topology: &Topology, focus: Option<usize>, width: i32) -> Pill {
    let name = peer_name(topology, focus.unwrap_or(0));
    let count = topology
        .peers
        .iter()
        .filter(|peer| !peer.is_observer)
        .count();
    // As the statusline: the icon tells how far the gossip can be found.
    let icon = topology
        .visibility
        .map_or(CHAT, |reach| place_icon(reach, topology.peers[0].computer));
    let mut right = format!("{icon} #{} {count}", topology.gossip);
    if let Some(lost) = topology.lost {
        right = no_answer(lost);
    }
    let mut pill = Pill {
        right: Some((right, Color::Yellow)),
        ..Pill::one(name, Color::BrightYellow)
    };
    // Two columns of the border are at each side.
    if pill.width() + 4 > usize::try_from(width).unwrap_or(0) {
        pill.right = None;
    }
    pill
}

/// What the footer tells about the window.
pub(crate) struct Footer {
    /// Whether the source has another gossip to show.
    pub switches: bool,
    pub columns: i32,
    /// Something is out of the window, so `j` and `k` move it.
    pub can_scroll: bool,
    /// One box fills the window.
    pub is_full: bool,
    /// Why a pane did not show. It takes the place of the keys until the next one.
    pub notice: Option<&'static str>,
}

/// What the keys act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selected {
    Nothing,
    Peer,
    /// A peer whose pane the screen can show.
    PeerWithPane,
}

/// The keys that do something now, the way out first.
pub(crate) fn footer(selected: Selected, shown: &Footer) -> View {
    let is_selected = selected != Selected::Nothing;
    let Footer {
        switches,
        columns,
        can_scroll,
        is_full,
        notice,
    } = *shown;
    if let Some(why) = notice {
        return bar(View::text(&format!(" {why}")), View::text(""));
    }
    let mut keys = match (is_full, is_selected) {
        (true, _) => vec!["esc, q: back", "tab: select"],
        (false, true) => vec!["esc: back", "tab: next"],
        (false, false) => vec!["q: quit", "tab: select"],
    };
    if selected == Selected::PeerWithPane {
        keys.push("o: open pane");
    }
    if can_scroll {
        keys.push("j/k: scroll");
    }
    if is_selected && !is_full {
        keys.push("q: quit");
    }
    if switches {
        keys.push("m: mock size");
    }
    let columns = usize::try_from(columns).unwrap_or(0);
    let free = columns.saturating_sub(1);
    // The keys at the end go first when the window is narrow.
    let mut lines = (1..=keys.len()).rev();
    let left = lines.find_map(|count| {
        let line = format!(" {}", keys[..count].join("   "));
        (width::string_width(&line) <= free).then_some(line)
    });
    bar(View::text(&left.unwrap_or_default()), View::text(""))
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use visage_tui::tui::width;

    use super::{icon, lit, state_text};
    use crate::topology::{Task, TaskState};

    const STATES: [TaskState; 10] = [
        TaskState::Waiting,
        TaskState::Working,
        TaskState::Question,
        TaskState::Result,
        TaskState::WaitingUser,
        TaskState::Parked,
        TaskState::Overdue,
        TaskState::Done,
        TaskState::Failed,
        TaskState::Canceled,
    ];

    fn task(state: TaskState, percent: Option<i32>) -> Task {
        Task {
            label: String::new(),
            sender: 1,
            worker: 2,
            state,
            percent,
            age: Some(0),
        }
    }

    #[test]
    fn each_state_has_an_emoji_of_two_cells_and_a_text_that_fits() {
        for state in STATES {
            assert_eq!(width::string_width(icon(state)), 2, "{state:?}");
            let text = state_text(&task(state, Some(50)));
            assert!(width::string_width(&text) <= 10, "{text}");
        }
    }

    #[test]
    fn a_bar_has_a_dot_for_each_tenth() {
        for (percent, full) in [
            (0, 0),
            (4, 0),
            (5, 1),
            (50, 5),
            (94, 9),
            (95, 10),
            (100, 10),
        ] {
            let bar = format!("{}{}", "●".repeat(full), "○".repeat(10 - full));
            assert_eq!(
                state_text(&task(TaskState::Working, Some(percent))),
                bar,
                "{percent}%"
            );
        }
    }

    #[test]
    fn the_light_goes_over_each_character_and_then_waits() {
        let ticks: Vec<_> = (0..25).map(|tick| lit(10, tick)).collect();
        assert_eq!(ticks[1], 0..1, "it comes in");
        assert_eq!(ticks[5], 2..5, "three characters");
        assert_eq!(ticks[12], 9..10, "it goes out");
        assert!(
            ticks[13..].iter().all(Range::is_empty),
            "the light rests between two passes: {ticks:?}"
        );
        assert_eq!(lit(10, 25), lit(10, 0), "it starts again");
    }
}
