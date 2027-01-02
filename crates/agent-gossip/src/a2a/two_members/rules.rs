use std::collections::BTreeSet;

use tokio::time::Instant;

use super::{
    Act, BriefAnswer, ContentKind, EndOfI, Event, Failure, INITIATOR, Leg, SIDES, TASK_TIMEOUT,
    Violation, WORKER, World, end_of, side_of,
};
use crate::a2a::TaskState;

#[derive(Clone, Copy)]
struct Ends {
    states: [Option<TaskState>; 2],
    by_cross: bool,
    by_loss: bool,
    /// I canceled and W took the cancel before it had the task.
    before_brief: bool,
}

#[derive(Default)]
struct Tally {
    known: BTreeSet<&'static str>,
    violations: Vec<Violation>,
    excused: u32,
    /// I holds no record of a task whose worker it heard.
    dropped: bool,
}

fn names_a_doubt(line: &str) -> bool {
    ["task_gap", "task_timeout", "confirm"]
        .iter()
        .any(|word| line.contains(word))
}

impl World {
    pub(super) fn after_each(
        &mut self,
        event: Event,
        before: [Option<TaskState>; 2],
        approved: [bool; 2],
    ) {
        let now = [self.state(INITIATOR), self.state(WORKER)];
        if now[INITIATOR] != now[WORKER] && before[INITIATOR] == before[WORKER] {
            self.diverged_at = self.step;
        }
        for side in [INITIATOR, WORKER] {
            if self.approved(side) {
                self.approved_since[side].get_or_insert_with(Instant::now);
            }
            if let (Some(end), Some(state)) = (self.ended[side], now[side])
                && end != state
            {
                self.violations.push(Violation {
                    rule: 4,
                    what: format!("{} left {end:?} for {state:?}", SIDES[side]),
                });
            }
            if let Some(state) = now[side]
                && state.is_terminal()
                && self.ended[side].is_none()
            {
                self.ended[side] = Some(state);
                self.count(format!("end: {} {state:?}", SIDES[side]));
            }
            let timed_out = matches!(event, Event::Time(_))
                && approved[side]
                && now[side] == Some(TaskState::Canceled);
            if timed_out && self.peer_alive(side) {
                self.judge_timeout_of_an_approval(side);
            }
        }
    }

    fn peer_alive(&self, side: usize) -> bool {
        let heard = self.members[side]
            .heard_at
            .is_some_and(|at| Instant::now() - at < TASK_TIMEOUT);
        heard
            || self.flight.iter().any(|frame| {
                frame.from != side
                    && frame.bytes.is_some()
                    && Instant::now() - frame.sent_at < TASK_TIMEOUT
            })
    }

    pub(super) fn judge_timeout_of_an_approval(&mut self, side: usize) {
        let due = self.approved_since[side].is_some_and(|since| since.elapsed() >= TASK_TIMEOUT);
        if side == INITIATOR && self.left_at(Act::Cancel).is_none() && due {
            self.count("known: an_approved_task_meets_the_timeout");
            return;
        }
        self.violations.push(Violation {
            rule: 5,
            what: format!("{} cancels an approved task", SIDES[side]),
        });
    }

    fn initiator_ended(&self) -> bool {
        let now = self.state(INITIATOR);
        self.ended[INITIATOR].is_some() || now.is_some_and(TaskState::is_terminal)
    }

    /// Whether a `task_gap` of `side`, after `since`, holds each of `parts`.
    fn told_of_a_gap(&self, side: usize, since: usize, parts: &[&str]) -> bool {
        self.members[side].log.iter().any(|(step, line)| {
            *step >= since
                && line.contains("task_gap")
                && parts.iter().all(|part| line.contains(part))
        })
    }

    /// Whether I holds a `task_gap` that names a content of this kind.
    fn gap_names(&self, kind: ContentKind) -> bool {
        let states: &[&str] = match kind {
            ContentKind::Result => &["\"review\":true"],
            ContentKind::Question => &["\"state\":\"input-required\""],
            ContentKind::End => &[
                "\"state\":\"completed\"",
                "\"state\":\"failed\"",
                "\"state\":\"rejected\"",
                "\"state\":\"canceled\"",
            ],
        };
        states
            .iter()
            .any(|state| self.told_of_a_gap(INITIATOR, 0, &[state]))
    }

    /// Whether the last leg of `from` that can move the task never arrived, and its agent knows.
    fn last_move_failed(&self, from: usize) -> bool {
        let moves = self.legs.iter().filter(|leg| {
            side_of(leg.act) == from
                && leg.left > 0
                && !matches!(leg.act, Act::CheckIn | Act::Waiting | Act::Read)
        });
        moves
            .max_by_key(|leg| leg.left)
            .is_some_and(|leg| leg.arrived.is_none() && leg.failed.is_some())
    }

    /// Whether the frame of this content and a cancel crossed: the cancel left I before the frame
    /// arrived, and the frame left W before the cancel arrived.
    fn crossed(&self, content: usize) -> bool {
        let Some(frame) = self.legs.iter().find(|leg| leg.content == Some(content)) else {
            return false;
        };
        self.legs
            .iter()
            .filter(|leg| leg.act == Act::Cancel)
            .any(|cancel| {
                cancel.left > 0
                    && frame.left > 0
                    && frame.arrived.is_some_and(|at| cancel.left < at)
                    && cancel.arrived.is_some_and(|at| frame.left < at)
            })
    }

    fn sent(&self, act: Act) -> bool {
        self.legs.iter().any(|leg| leg.act == act && leg.left > 0)
    }

    /// Count the pairs of 1 frame of I and 1 frame of W that crossed, by which of them left first.
    fn count_crossings(&mut self) {
        let watched = [
            [Act::Approve, Act::WorkerCancel],
            [Act::WorkerCancel, Act::Approve],
            [Act::FollowUp, Act::Result],
            [Act::Result, Act::FollowUp],
        ];
        let pairs = self
            .legs
            .iter()
            .flat_map(|first| self.legs.iter().map(move |second| (first, second)));
        let found: Vec<String> = pairs
            .filter(|(first, second)| {
                watched.contains(&[first.act, second.act])
                    && first.left > 0
                    && first.left < second.left
                    && second.arrived.is_some_and(|at| first.left < at)
                    && first.arrived.is_some_and(|at| second.left < at)
            })
            .map(|(first, second)| format!("cross: {:?} left before {:?}", first.act, second.act))
            .collect();
        for what in found {
            self.count(what);
        }
    }

    /// Whether I canceled before the frame of this end arrived, and that cancel was lost. The worker
    /// never learns of it, so it cannot mark its end as the answer to it.
    fn lost_cancel_met(&self, content: usize) -> bool {
        let Some(frame) = self.legs.iter().find(|leg| leg.content == Some(content)) else {
            return false;
        };
        self.legs
            .iter()
            .filter(|leg| leg.act == Act::Cancel)
            .any(|cancel| {
                cancel.left > 0
                    && cancel.arrived.is_none()
                    && frame.left > 0
                    && frame.arrived.is_some_and(|at| cancel.left < at)
            })
    }

    /// The known case by which I holds canceled while W holds another end, if the cancel is not one
    /// that the frames of a crossing explain.
    pub(super) fn known_end_of_i(&self, states: [Option<TaskState>; 2]) -> Option<&'static str> {
        if states[INITIATOR] != Some(TaskState::Canceled)
            || !states[WORKER].is_some_and(TaskState::is_terminal)
        {
            return None;
        }
        // The cancel PR removes this mark: I then takes a rejection in each open phase. It is for
        // these 2 ends only, after a rejection that met a question or a result at I.
        if states[WORKER] == Some(TaskState::Rejected)
            && self.timed_out(INITIATOR)
            && self.rejection_met_open_word.is_some()
        {
            return Some("a_rejection_meets_a_word_with_no_verdict");
        }
        let approval = self.left_at(Act::Approve);
        if let Some(cancel) = self.left_at(Act::Cancel) {
            let follows = self.approval_reached_w_before(cancel);
            return (follows && states[WORKER] == Some(TaskState::Completed))
                .then_some("a_cancel_follows_an_approval");
        }
        if !self.timed_out(INITIATOR) || states[WORKER] == Some(TaskState::Canceled) {
            return None;
        }
        // A cancel that W took while its task was open, and ignored, crossed nothing.
        if self
            .timeout_cancel_at
            .is_some_and(|cancel| !self.w_took_before(cancel, |end| Some(end) == states[WORKER]))
        {
            return None;
        }
        // A refused approval approves nothing: the task of W has another end.
        Some(
            if approval.is_some() && states[WORKER] == Some(TaskState::Completed) {
                "an_approved_task_meets_the_timeout"
            } else {
                "a_timeout_cancel_crosses_an_end"
            },
        )
    }

    /// Whether an approval that left before the cancel at `cancel` reached W before that cancel.
    fn approval_reached_w_before(&self, cancel: u32) -> bool {
        let mut cancels = self.legs.iter().filter(|leg| leg.act == Act::Cancel);
        let canceled_at = cancels
            .find(|leg| leg.left == cancel)
            .and_then(|leg| leg.arrived);
        let in_time = |at| canceled_at.is_none_or(|canceled| at < canceled);
        self.legs.iter().any(|leg| {
            let sent_first = leg.act == Act::Approve && leg.left > 0 && leg.left < cancel;
            sent_first && !leg.refusable && leg.arrived.is_some_and(in_time)
        })
    }

    /// Whether W took an end that `wanted` names before the place `at`: it sent the end, or the end
    /// of I arrived.
    fn w_took_before(&self, at: u32, wanted: impl Fn(TaskState) -> bool) -> bool {
        self.legs.iter().any(|leg| {
            let taken = if side_of(leg.act) == WORKER {
                Some(leg.left).filter(|left| *left > 0)
            } else {
                leg.arrived
            };
            end_of(leg.act).is_some_and(&wanted) && taken.is_some_and(|taken| taken < at)
        })
    }

    pub(super) fn end_of_i_before(&self, frame: usize) -> Option<EndOfI> {
        if !self.state(INITIATOR).is_some_and(TaskState::is_terminal) {
            return None;
        }
        if self.timed_out(INITIATOR) {
            return Some(EndOfI::Timeout);
        }
        let end_of_w_arrived: bool = self.legs.iter().enumerate().any(|(index, leg)| {
            index != frame
                && side_of(leg.act) == WORKER
                && end_of(leg.act).is_some()
                && leg.arrived.is_some()
        });
        (self.state(INITIATOR) == Some(TaskState::Canceled)
            && !self.members[WORKER].gone
            && !self.sent(Act::Cancel)
            && !end_of_w_arrived)
            .then_some(EndOfI::AnswerOfW)
    }

    /// I canceled, the cancel arrived, and the other end that W holds never reached I.
    fn cancel_met_a_lost_end(&self, states: [Option<TaskState>; 2]) -> bool {
        let lost: bool = self.legs.iter().any(|leg| {
            side_of(leg.act) == WORKER
                && end_of(leg.act) == states[WORKER]
                && leg.left > 0
                && leg.arrived.is_none()
        });
        let canceled: bool = self
            .legs
            .iter()
            .any(|leg| leg.act == Act::Cancel && leg.arrived.is_some());
        states[INITIATOR] == Some(TaskState::Canceled)
            && states[WORKER] != Some(TaskState::Canceled)
            && lost
            && canceled
    }

    fn left_at(&self, act: Act) -> Option<u32> {
        let mut legs = self.legs.iter().filter(|leg| leg.act == act);
        legs.find(|leg| leg.left > 0).map(|leg| leg.left)
    }

    pub(super) fn timed_out_and_canceled(&self, side: usize) -> bool {
        self.state(side) == Some(TaskState::Canceled) && self.timed_out(side)
    }

    fn timed_out(&self, side: usize) -> bool {
        self.members[side].log.iter().any(|(_, line)| {
            line.contains("task_timeout") && line.contains("\"reason\":\"timeout\"")
        })
    }

    /// Whether a refusal told I that its approval named a result which is no longer the newest.
    fn refused_as_stale(&self, line: &str) -> bool {
        let approval = self.left_at(Act::Approve);
        line.starts_with("error Approve")
            && line.contains("the approval names the result")
            && approval.is_some_and(|approval| {
                self.legs.iter().any(|leg| {
                    leg.act == Act::Result && leg.arrived.is_some_and(|at| approval < at)
                })
            })
    }

    /// Rule 1 for a side that is gone: the side that stays holds the last end that the gone side
    /// sent and that arrived. A frame that never arrived is not in the rule.
    fn judge_gone_side(&mut self, ends: Ends, known: &mut BTreeSet<&'static str>) {
        let states = ends.states;
        for (gone, stays) in [(INITIATOR, WORKER), (WORKER, INITIATOR)] {
            if !self.members[gone].gone || self.members[stays].gone {
                continue;
            }
            // A worker that never took the task holds no end: the brief after a goodbye is rule 9's case.
            // An initiator with no record is judged by itself.
            if states[stays].is_none() {
                continue;
            }
            let heard = self
                .legs
                .iter()
                .filter(|leg| side_of(leg.act) == gone && leg.arrived.is_some() && !leg.refusable);
            let closing = heard.filter_map(|leg| end_of(leg.act).map(|end| (leg, end)));
            let last: Option<(&Leg, TaskState)> = closing.max_by_key(|(leg, _)| leg.arrived);
            let Some((leg, end)) = last else {
                continue;
            };
            if states[stays] == Some(end) {
                continue;
            }
            if let Some(case) = self.known_end_of_i(states) {
                known.insert(case);
                continue;
            }
            if leg.act == Act::Approve && leg.after_goodbye {
                known.insert("a_goodbye_overtakes_an_approval");
                continue;
            }
            let end_frame = leg.content;
            // A cancel of a gone initiator has no content of its own: the frame of W that it
            // crossed is in the flag.
            if ends.by_cross
                && (leg.act == Act::Cancel || end_frame.is_some_and(|index| self.crossed(index)))
            {
                known.insert("a_cancel_crosses_an_end");
            } else if ends.by_loss && end_frame.is_some_and(|index| self.lost_cancel_met(index)) {
                known.insert("a_lost_cancel_meets_an_end");
            } else if end_frame.is_some_and(|index| self.contents[index].arrived_after_goodbye) {
                known.insert("a_goodbye_overtakes_the_last_frame");
            } else if ends.before_brief {
                known.insert("a_cancel_overtakes_the_brief");
            } else {
                self.violations.push(Violation {
                    rule: 1,
                    what: format!(
                        "{} is gone after {:?} arrived, and {} holds {:?}",
                        SIDES[gone], leg.act, SIDES[stays], states[stays]
                    ),
                });
            }
        }
    }

    pub(super) fn cancel_overtook_the_brief(&self, states: [Option<TaskState>; 2]) -> bool {
        let mut cancels = self.legs.iter().filter(|leg| leg.act == Act::Cancel);
        let ended = states[WORKER].is_some_and(TaskState::is_terminal);
        cancels.any(|cancel| {
            cancel.arrived.is_some_and(|at| {
                self.brief_at.is_none_or(|brief| at < brief)
                    && (ended || !self.heard_of_w_after(at))
            })
        })
    }

    fn heard_of_w_after(&self, at: u32) -> bool {
        self.legs.iter().any(|leg| {
            side_of(leg.act) == WORKER && leg.arrived.is_some_and(|arrived| at < arrived)
        })
    }

    /// A follow-up to an ended task is refused, and so is an approval of anything but the newest
    /// result in review.
    pub(super) fn refuses(&self, leg: usize) -> bool {
        match self.legs[leg].act {
            Act::FollowUp => {
                self.state(WORKER).is_none_or(TaskState::is_terminal) || self.ends_now()
            }
            Act::Approve => {
                let approval = self.legs[leg].left;
                let newer: bool = self.legs.iter().any(|other| {
                    other.act == Act::Result
                        && other.left > 0
                        && !(other.failed.is_some() && other.arrived.is_none())
                        && other.arrived.is_none_or(|at| approval < at)
                });
                newer
                    || self.asks_a_question()
                    || (self.state(WORKER) != Some(TaskState::InputRequired)
                        && !self.result_without_a_verdict(leg))
                    || self.ends_now()
            }
            Act::CheckIn
            | Act::Waiting
            | Act::Question
            | Act::Result
            | Act::Completed
            | Act::Failed
            | Act::Rejected
            | Act::WorkerCancel
            | Act::Cancel
            | Act::Read => false,
        }
    }

    /// The record of W takes a result that has no verdict when the next message of I comes. Here
    /// that message is `approval`, so the approval is for this result.
    fn result_without_a_verdict(&self, approval: usize) -> bool {
        let taken_before = |left: u32| {
            self.legs.iter().enumerate().any(|(index, leg)| {
                index != approval
                    && matches!(leg.act, Act::FollowUp | Act::Approve)
                    && leg.arrived.is_some_and(|at| left < at)
            })
        };
        // An end that W sent stands, also when its send got no verdict. It does not stand when W
        // was told that it was not delivered.
        let sent_an_end: bool = self.legs.iter().any(|leg| {
            let stands = leg.left > 0 && leg.failed != Some(Failure::NotDelivered);
            side_of(leg.act) == WORKER && end_of(leg.act).is_some() && stands
        });
        if sent_an_end || self.state(WORKER).is_none_or(TaskState::is_terminal) {
            return false;
        }
        self.pending
            .iter()
            .filter(|pending| pending.side == WORKER && pending.act == Act::Result)
            .filter_map(|pending| pending.leg)
            .any(|result| !taken_before(self.legs[result].left))
    }

    /// W asked a question after its last result, so it has no result in review.
    fn asks_a_question(&self) -> bool {
        let sent = |act| {
            let legs = self.legs.iter().filter(|leg| leg.act == act);
            legs.map(|leg| leg.left).max()
        };
        sent(Act::Question) > sent(Act::Result)
    }

    /// W sent an end that has no verdict yet: it takes no more text for the task.
    fn ends_now(&self) -> bool {
        self.pending
            .iter()
            .any(|pending| pending.side == WORKER && end_of(pending.act).is_some())
    }

    /// The frame of this content never arrived and its sender left: no member can repair it, as
    /// rule 1 has it for an end.
    fn lost_with_its_sender(&self, content: usize) -> bool {
        self.members[self.contents[content].from].gone
            && !self
                .legs
                .iter()
                .any(|leg| leg.content == Some(content) && leg.arrived.is_some())
    }

    /// W has heard a change request and has sent no result after it: I still shows the older
    /// result in review until the next one arrives.
    fn owes_a_result(&self) -> bool {
        let mut requests = self.legs.iter().filter(|leg| {
            leg.act == Act::FollowUp && !leg.refusable && self.heard_by(WORKER, &leg.marker)
        });
        requests.any(|request| {
            !self.legs.iter().any(|result| {
                result.act == Act::Result && request.arrived.is_some_and(|at| at < result.left)
            })
        })
    }

    /// The frames of 1 member have their own streams, so a later frame of W can come before content
    /// that W sent ahead of it.
    fn overtaken_by_w(&self, content: usize, is_end: bool) -> bool {
        let Some(first) = self.legs.iter().find(|leg| leg.content == Some(content)) else {
            return false;
        };
        let ends = |leg: &Leg| {
            let kind = leg.content.map(|index| self.contents[index].kind);
            kind == Some(ContentKind::End)
        };
        self.legs.iter().any(|last| {
            side_of(last.act) == WORKER
                && ends(last) == is_end
                && first.left < last.left
                && last
                    .arrived
                    .zip(first.arrived)
                    .is_some_and(|(of_last, of_first)| of_last < of_first)
        })
    }

    /// Rule 2 for an initiator that is gone: the agent of the worker hears each text of the
    /// initiator that arrived. A cancel carries no text, so it is judged only after a goodbye.
    fn judge_texts_of_a_gone_initiator(&mut self, known: &mut BTreeSet<&'static str>) {
        if !self.members[INITIATOR].gone || self.members[WORKER].gone {
            return;
        }
        let heard = |wanted: &str| {
            let log = &self.members[WORKER].log;
            log.iter().any(|(_, line)| line.contains(wanted))
        };
        let mut lost = Vec::new();
        for leg in self.legs.iter().filter(|leg| leg.arrived.is_some()) {
            let unheard = match leg.act {
                Act::FollowUp | Act::Approve => !leg.refusable && !heard(&leg.marker),
                Act::Cancel => leg.after_goodbye && !heard("\"body\":\"canceled\""),
                Act::CheckIn
                | Act::Waiting
                | Act::Question
                | Act::Result
                | Act::Completed
                | Act::Failed
                | Act::Rejected
                | Act::WorkerCancel
                | Act::Read => false,
            };
            if unheard {
                lost.push((leg.act, leg.after_goodbye));
            }
        }
        for (act, after_goodbye) in lost {
            if !after_goodbye {
                self.violations.push(Violation {
                    rule: 2,
                    what: format!("a {act:?} of I is lost with no word"),
                });
            } else if act == Act::Approve {
                known.insert("a_goodbye_overtakes_an_approval");
            } else {
                known.insert("a_goodbye_overtakes_the_text_of_the_initiator");
            }
        }
    }

    /// W takes a follow-up that is behind a later one for a replay. The caller passes only a text
    /// that W had no reason to refuse, so the task of W was open.
    fn overtaken_by_a_follow_up(&self, first: &Leg) -> bool {
        self.legs.iter().any(|last| {
            last.act == Act::FollowUp
                && first.left < last.left
                && last
                    .arrived
                    .zip(first.arrived)
                    .is_some_and(|(of_last, of_first)| of_last < of_first)
        })
    }

    /// I learns of a refusal from its send, from the end that the text crossed, or from a gap.
    fn judge_refused_text(&self, text: &Leg, tally: &mut Tally) {
        let ended = self.initiator_ended();
        if text.failed.is_none() && !ended && !self.told_of_a_gap(INITIATOR, 0, &[]) {
            tally.violations.push(Violation {
                rule: 2,
                what: format!("a {:?} of I is refused with no word", text.act),
            });
        }
    }

    /// Rule 2 for a text of I while both stay: the agent of W hears it, or a side is told.
    fn judge_texts_between_members_that_stay(&self, tally: &mut Tally) {
        if !self.present(INITIATOR) || !self.present(WORKER) {
            return;
        }
        let texts = self
            .legs
            .iter()
            .filter(|leg| matches!(leg.act, Act::FollowUp | Act::Approve) && leg.left > 0);
        for text in texts {
            if self.heard_by(WORKER, &text.marker) {
                continue;
            }
            if text.refusable {
                self.judge_refused_text(text, tally);
                continue;
            }
            if text.act == Act::FollowUp && self.overtaken_by_a_follow_up(text) {
                tally
                    .known
                    .insert("a_later_follow_up_overtakes_a_follow_up");
                continue;
            }
            let late = |at| self.w_took_before(at, |_| true);
            if text.act == Act::FollowUp && text.arrived.is_some_and(late) {
                tally.known.insert("a_late_follow_up_meets_an_ended_task");
                continue;
            }
            if text.arrived.is_none() && text.failed.is_some() {
                tally.excused += 1;
            } else {
                tally.violations.push(Violation {
                    rule: 2,
                    what: format!("a {:?} of I is lost while both stay", text.act),
                });
            }
        }
    }

    pub(super) fn judge(&mut self, quiet: bool) {
        self.count_crossings();
        let states = [self.state(INITIATOR), self.state(WORKER)];
        self.line(&format!(
            "end: I holds {:?}, W holds {:?}",
            states[INITIATOR], states[WORKER]
        ));
        if !quiet {
            self.violations.push(Violation {
                rule: 7,
                what: "the run does not become quiet".to_owned(),
            });
        }
        if self.present(INITIATOR) && self.present(WORKER) {
            self.count("list that ends with both sides present");
        }
        let ends = self.ends(states);
        let mut tally = Tally::default();
        tally.dropped = self.judge_dropped(states, &mut tally.known);
        self.judge_texts_of_a_gone_initiator(&mut tally.known);
        self.judge_texts_between_members_that_stay(&mut tally);
        self.judge_gone_side(ends, &mut tally.known);
        self.judge_states(ends, &mut tally);
        for index in 0..self.contents.len() {
            self.judge_content(index, ends, &mut tally);
        }
        self.judge_alone(states, &mut tally);
        self.judge_approval(states, &mut tally);
        if !self.rough {
            self.judge_good_network(ends, &mut tally);
        }
        for case in tally.known {
            self.count(format!("known: {case}"));
        }
        if tally.excused > 0 && tally.violations.is_empty() {
            self.count("list that passes only because a side was told");
        }
        self.violations.append(&mut tally.violations);
    }

    fn present(&self, side: usize) -> bool {
        !self.members[side].gone
    }

    pub(super) fn crossing_explains(&self, states: [Option<TaskState>; 2]) -> bool {
        self.ends(states).by_cross
    }

    fn ends(&self, states: [Option<TaskState>; 2]) -> Ends {
        // A send with no verdict can still arrive: only what never left is refused.
        let left = |index: usize| {
            let mut legs = self.legs.iter();
            !self.contents[index].refused
                || legs.any(|leg| leg.content == Some(index) && leg.arrived.is_some())
        };
        let end_that = |met: &dyn Fn(usize) -> bool| {
            (0..self.contents.len()).any(|index| {
                let held = self
                    .legs
                    .iter()
                    .any(|leg| leg.content == Some(index) && end_of(leg.act) == states[WORKER]);
                self.contents[index].kind == ContentKind::End && held && left(index) && met(index)
            })
        };
        let canceled_against_an_end = states[INITIATOR] == Some(TaskState::Canceled)
            && states[WORKER].is_some_and(TaskState::is_terminal);
        Ends {
            states,
            by_cross: canceled_against_an_end && end_that(&|index| self.crossed(index)),
            by_loss: canceled_against_an_end && end_that(&|index| self.lost_cancel_met(index)),
            before_brief: states[INITIATOR] == Some(TaskState::Canceled)
                && self.cancel_overtook_the_brief(states),
        }
    }

    /// I heard a leg of W, so the brief arrived: I must still hold the record.
    pub(super) fn judge_dropped(
        &mut self,
        states: [Option<TaskState>; 2],
        known: &mut BTreeSet<&'static str>,
    ) -> bool {
        let heard_of_w: bool = self
            .legs
            .iter()
            .any(|leg| side_of(leg.act) == WORKER && leg.arrived.is_some());
        let dropped = states[INITIATOR].is_none() && self.present(INITIATOR) && heard_of_w;
        if !dropped {
            return false;
        }
        if self.brief_answer != BriefAnswer::Arrived && !self.present(WORKER) {
            known.insert("a_lost_answer_drops_a_heard_task");
        } else {
            self.violations.push(Violation {
                rule: 1,
                what: "I holds no record of a task whose worker it heard".to_owned(),
            });
        }
        true
    }

    /// Rule 1 for 2 sides that stay.
    fn judge_states(&mut self, ends: Ends, tally: &mut Tally) {
        let states = ends.states;
        let both = self.present(INITIATOR) && self.present(WORKER);
        let known_end = self.known_end_of_i(states);
        if let Some(case) = known_end
            && both
        {
            tally.known.insert(case);
        }
        let never_taken =
            states[WORKER].is_none() && states[INITIATOR].is_some_and(TaskState::is_terminal);
        let judged = states[INITIATOR] != states[WORKER]
            && known_end.is_none()
            && !never_taken
            && !tally.dropped
            && both;
        if !judged {
            return;
        }
        if ends.by_cross {
            tally.known.insert("a_cancel_crosses_an_end");
        } else if ends.by_loss {
            tally.known.insert("a_lost_cancel_meets_an_end");
        } else if self.cancel_met_a_lost_end(states) {
            tally.known.insert("a_cancel_meets_a_lost_end");
        } else if ends.before_brief {
            tally.known.insert("a_cancel_overtakes_the_brief");
        } else if self.allowed_difference(states) {
            self.count("allowed: W owes a result");
        } else if self.someone_behind_was_told(states) {
            tally.excused += 1;
        } else {
            tally.violations.push(Violation {
                rule: 1,
                what: format!("I {:?}, W {:?}", states[INITIATOR], states[WORKER]),
            });
        }
    }

    fn allowed_difference(&self, states: [Option<TaskState>; 2]) -> bool {
        states == [Some(TaskState::InputRequired), Some(TaskState::Working)] && self.owes_a_result()
    }

    pub(super) fn someone_behind_was_told(&self, states: [Option<TaskState>; 2]) -> bool {
        // A word of doubt does not excuse an end that arrived.
        let arrived: bool = self.legs.iter().any(|leg| {
            !leg.refusable && leg.arrived.is_some() && end_of(leg.act) == states[side_of(leg.act)]
        });
        if arrived {
            return false;
        }
        // The brief has no leg: the failure of its send is the word about a W with no task.
        if states[WORKER].is_none() && self.brief_failed {
            return true;
        }
        let ended = |side: usize| states[side].is_some_and(TaskState::is_terminal);
        let mut behind: Vec<usize> = [INITIATOR, WORKER]
            .into_iter()
            .filter(|side| !ended(*side) && states[*side].is_some())
            .collect();
        if behind.is_empty() {
            behind = vec![INITIATOR, WORKER];
        }
        behind.iter().any(|side| {
            self.told_of_a_gap(*side, self.diverged_at, &[]) || self.last_move_failed(1 - side)
        })
    }

    /// Rules 2 and 3 for 1 content.
    fn judge_content(&self, index: usize, ends: Ends, tally: &mut Tally) {
        let content = &self.contents[index];
        let other = 1 - content.from;
        // A content that reached a side which is here is never excused by a word of doubt.
        let arrived: bool = self
            .legs
            .iter()
            .any(|leg| leg.content == Some(index) && leg.arrived.is_some());
        // A send with no verdict can fail and still arrive.
        let never_left = content.refused && !arrived;
        if never_left || !self.present(other) || self.lost_with_its_sender(index) {
            return;
        }
        let log = &self.members[other].log;
        let holds = |line: &str| line.contains(&content.marker);
        let no_record = other == INITIATOR
            && ends.states[INITIATOR].is_none()
            && (self.brief_failed || self.initiator_ended());
        if !log.iter().any(|(_, line)| holds(line)) {
            if tally.dropped && content.from == WORKER {
                tally.known.insert("a_lost_answer_drops_a_heard_task");
            } else if let Some(case) = self.known_loss(index, ends) {
                tally.known.insert(case);
            } else if no_record || (!arrived && self.gap_names(content.kind)) {
                tally.excused += 1;
            } else {
                tally.violations.push(Violation {
                    rule: 2,
                    what: format!("a {:?} is lost with no word", content.kind),
                });
            }
        }
        let events = log
            .iter()
            .filter(|(_, line)| !line.starts_with("ok ") && !line.starts_with("error "));
        let pushed = events.filter(|(_, line)| holds(line)).count();
        if content.kind == ContentKind::Result && pushed > 1 {
            tally.violations.push(Violation {
                rule: 3,
                what: format!("a result is told {pushed} times"),
            });
        }
    }

    /// The mark that explains why no agent heard this content.
    fn known_loss(&self, index: usize, ends: Ends) -> Option<&'static str> {
        let content = &self.contents[index];
        let is_end = content.kind == ContentKind::End;
        let canceled = ends.states[INITIATOR] == Some(TaskState::Canceled);
        let against_an_end = canceled && ends.states[WORKER].is_some_and(TaskState::is_terminal);
        let known_end = self.known_end_of_i(ends.states);
        if is_end && known_end == Some("a_rejection_meets_a_word_with_no_verdict") {
            known_end
        } else if is_end && against_an_end && self.crossed(index) {
            Some("a_cancel_crosses_an_end")
        } else if is_end && against_an_end && self.lost_cancel_met(index) {
            Some("a_lost_cancel_meets_an_end")
        } else if !is_end && canceled && self.lost_cancel_met(index) {
            Some("a_lost_cancel_meets_content")
        } else if !is_end && canceled && self.crossed(index) {
            Some("a_cancel_crosses_content")
        } else if content.kind == ContentKind::Question
            && content.arrived_after_reap
            && !content.arrived_after_goodbye
        {
            // Stays: the record that would take the question is gone.
            Some("a_question_arrives_after_the_record_is_reaped")
        } else if content.arrived_after_end == Some(EndOfI::Timeout) {
            Some("a_content_of_w_arrives_after_the_timeout_of_i")
        } else if content.arrived_after_end == Some(EndOfI::AnswerOfW)
            && content.kind == ContentKind::Result
        {
            Some("an_answer_of_w_overtakes_its_result")
        } else if content.kind == ContentKind::Result
            && content.from == WORKER
            && self.overtaken_by_w(index, true)
        {
            Some("an_end_of_the_worker_overtakes_its_result")
        } else if content.kind == ContentKind::Question
            && content.from == WORKER
            && self.overtaken_by_w(index, true)
        {
            Some("an_end_of_the_worker_overtakes_its_question")
        } else if content.kind == ContentKind::Question
            && content.from == WORKER
            && self.overtaken_by_w(index, false)
        {
            Some("a_later_leg_overtakes_a_question")
        } else if content.arrived_after_goodbye {
            Some("a_goodbye_overtakes_the_last_frame")
        } else if content.from == WORKER && ends.before_brief {
            Some("a_cancel_overtakes_the_brief")
        } else {
            None
        }
    }

    /// Rule 9: a side whose peer is gone. The rounds of the settle are shorter than the silence time.
    fn judge_alone(&self, states: [Option<TaskState>; 2], tally: &mut Tally) {
        for side in [INITIATOR, WORKER] {
            if !self.present(side) || self.present(1 - side) {
                continue;
            }
            let open = states[side].is_some_and(|state| !state.is_terminal());
            let silent_cancel = states[side] == Some(TaskState::Canceled)
                && !self.sent(Act::Cancel)
                && !self.sent(Act::WorkerCancel)
                && !self.told_of_an_end(side);
            if open {
                tally.violations.push(Violation {
                    rule: 9,
                    what: format!(
                        "{} stays {:?} with its peer gone",
                        SIDES[side], states[side]
                    ),
                });
            } else if silent_cancel {
                tally.violations.push(Violation {
                    rule: 9,
                    what: format!("{} ends the task of a gone peer with no word", SIDES[side]),
                });
            }
        }
    }

    fn told_of_an_end(&self, side: usize) -> bool {
        let mut log = self.members[side].log.iter();
        log.any(|(_, line)| line.contains("task_timeout"))
    }

    /// Rules 6 and 7.
    fn judge_approval(&self, states: [Option<TaskState>; 2], tally: &mut Tally) {
        let approved_end = states[INITIATOR] == Some(TaskState::Completed)
            && self.seen.contains_key("accepted Approve")
            && !self.sent(Act::Completed);
        let read_a_result = self.contents.iter().any(|content| {
            content.kind == ContentKind::Result && self.heard_by(INITIATOR, &content.marker)
        });
        if approved_end && !read_a_result {
            tally.violations.push(Violation {
                rule: 6,
                what: "completed by approval with no result read".to_owned(),
            });
        }
        for side in [INITIATOR, WORKER] {
            let app = &self.members[side].app;
            if self.present(side) && (app.queued_legs() > 0 || !app.a2a_waiters.is_empty()) {
                tally.violations.push(Violation {
                    rule: 7,
                    what: format!("{} holds a queued leg or a waiter", SIDES[side]),
                });
            }
        }
    }

    /// A refusal that a good network gives too: an end waits for the verdict of the leg before it,
    /// and a text of I that crossed an end of W comes back as that end.
    fn refused_in_turn(&self, line: &str) -> bool {
        line.contains("an earlier leg of this task is not confirmed yet")
            || line.contains("task_gap") && self.legs.iter().any(|leg| leg.refusable)
    }

    fn told_on_a_good_network(&self, side: usize) -> bool {
        self.members[side].log.iter().any(|(_, line)| {
            !self.refused_as_stale(line) && !self.refused_in_turn(line) && names_a_doubt(line)
        })
    }

    fn heard_by(&self, side: usize, marker: &str) -> bool {
        let mut log = self.members[side].log.iter();
        log.any(|(_, line)| line.contains(marker))
    }

    /// Rule 8.
    fn judge_good_network(&mut self, ends: Ends, tally: &mut Tally) {
        self.count("list with a good network");
        let states = ends.states;
        let told: bool =
            self.told_on_a_good_network(INITIATOR) || self.told_on_a_good_network(WORKER);
        let differ = states[INITIATOR] != states[WORKER]
            && !ends.by_cross
            && self.known_end_of_i(states).is_none()
            && !self.allowed_difference(states);
        if told || differ {
            tally.violations.push(Violation {
                rule: 8,
                what: format!(
                    "good network, yet I {:?}, W {:?}, told: {told}",
                    states[INITIATOR], states[WORKER]
                ),
            });
        }
    }
}
