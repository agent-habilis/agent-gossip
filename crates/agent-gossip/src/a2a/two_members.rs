use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Duration;

use arbitrary::{Result as Arbitrary, Unstructured};
use bytes::Bytes;
use habilis_network::embed::NodeDriver;
use habilis_network::ops::SendVerdict;
use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{MeshId, Message, Nickname};
use habilis_network::test_node::{TestIo, TestNode};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::a2a::a2a_app::{A2aApp, SurfacedIo};
use crate::a2a::session_request::SessionRequest;
use crate::a2a::task_phase::TaskPhase;
use crate::a2a::task_record::{ClosedTask, TaskRecord};
use crate::a2a::tuning::TASK_TIMEOUT_SECS;
use crate::a2a::{TaskId, TaskState, Waiting, WorkerLeg};
use crate::emission::{Output, simple_event};

const INITIATOR: usize = 0;
const WORKER: usize = 1;
const NAMES: [&str; 2] = ["alice-aa", "bob-bb"];
const SIDES: [&str; 2] = ["I", "W"];
const MAX_EVENTS: usize = 40;
const MAX_FLIGHT: usize = 8;
const SETTLE_CAP: usize = 10;
const TASK_TIMEOUT: Duration = Duration::from_secs(TASK_TIMEOUT_SECS);

mod lists;
mod rules;

thread_local! {
    /// How long, on the clock of the test, the frame that is now received was on the wire.
    static AGE: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn frame_age() -> Duration {
    Duration::from_secs(AGE.with(Cell::get))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    CheckIn,
    Waiting,
    Question,
    Result,
    Completed,
    Failed,
    Rejected,
    WorkerCancel,
    FollowUp,
    Approve,
    Cancel,
    Read,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Delivered,
    NotDelivered,
    Unconfirmed,
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Agent(Act),
    Arrive(usize),
    Lose(usize),
    Verdict(usize, Verdict),
    Time(u64),
    Goodbye(usize),
    Sync(usize),
    Partition,
    Heal,
}

struct Frame {
    name: String,
    from: usize,
    bytes: Option<Bytes>,
    verdict: Option<oneshot::Sender<SendVerdict>>,
    lost: bool,
    must_arrive: bool,
    sent_at: Instant,
    leg: Option<usize>,
    /// The answer of W to the brief: I has no other proof of the brief until a leg of W arrives.
    brief_answer: bool,
}

enum Reply {
    Command(oneshot::Receiver<anyhow::Result<Authored>>),
    Call(oneshot::Receiver<serde_json::Value>),
}

struct Pending {
    side: usize,
    reply: Reply,
    content: Option<usize>,
    act: Act,
    leg: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentKind {
    Result,
    End,
    Question,
}

/// An end that I learned from no leg of W and from no cancel of its own agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndOfI {
    Timeout,
    AnswerOfW,
}

struct Content {
    marker: String,
    from: usize,
    kind: ContentKind,
    refused: bool,
    arrived_after_goodbye: bool,
    /// I had reaped the record of the task when this content arrived.
    arrived_after_reap: bool,
    /// What had ended the task at I when this content arrived.
    arrived_after_end: Option<EndOfI>,
}

/// 1 frame whose order against a cancel matters. The times are places in 1 order of all sends and
/// arrivals; 0 means not sent.
#[derive(Clone, Copy, PartialEq)]
enum Failure {
    NotDelivered,
    NotConfirmed,
}

struct Leg {
    content: Option<usize>,
    act: Act,
    left: u32,
    arrived: Option<u32>,
    marker: String,
    /// The sender said goodbye before this frame reached its peer.
    after_goodbye: bool,
    /// W had a reason to refuse this text when it arrived, so its agent does not hear it.
    refusable: bool,
    /// What the agent that sent this frame was told, when its send failed.
    failed: Option<Failure>,
}

struct Member {
    node: TestNode,
    app: A2aApp,
    cursor: Option<u64>,
    log: Vec<(usize, String)>,
    heard_at: Option<Instant>,
    gone: bool,
}

#[derive(Debug, Clone)]
struct Violation {
    rule: u8,
    what: String,
}

impl Violation {
    fn signature(&self) -> String {
        format!("rule {}: {}", self.rule, self.what)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BriefAnswer {
    NotSent,
    Sent,
    Arrived,
}

/// What a drawn list may hold. A draw of all events alone ends almost each task with a cancel or
/// a fault, so the good ends would seldom be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mix {
    Any,
    /// No cancel of either side and no wait past the task timeout.
    Calm,
    /// Calm, with each frame in order and no fault of the network or a member.
    Clean,
}

impl Mix {
    fn of_list(number: usize) -> Self {
        match number % 5 {
            // a list with a member that leaves has no cancel before its last frame
            0 => Self::Calm,
            1 => Self::Clean,
            _ => Self::Any,
        }
    }
}

struct World {
    members: Vec<Member>,
    flight: Vec<Frame>,
    pending: Vec<Pending>,
    contents: Vec<Content>,
    legs: Vec<Leg>,
    sending: Option<usize>,
    order: u32,
    task: Option<TaskId>,
    partitioned: bool,
    step: usize,
    frames: u32,
    diverged_at: usize,
    ended: [Option<TaskState>; 2],
    /// The place of the arrival at W of the cancel that the timeout of I sent.
    timeout_cancel_at: Option<u32>,
    rough: bool,
    brief_answer: BriefAnswer,
    /// The place of the arrival of the brief at W, in the order of the legs.
    brief_at: Option<u32>,
    brief_failed: bool,
    /// A rejection of W arrived at I while I held a question or a result of W.
    rejection_met_open_word: Option<u32>,
    /// Since when each side holds the task as approved.
    approved_since: [Option<Instant>; 2],
    mix: Mix,
    trace: Vec<String>,
    violations: Vec<Violation>,
    seen: BTreeMap<String, u32>,
}

impl World {
    async fn new(io: &TestIo) -> Self {
        let member = |side: usize| {
            let surfaced = SurfacedIo::new(Output::silent());
            let node = TestNode::new(
                io,
                MeshId::from("two"),
                Nickname::from(NAMES[side]),
                surfaced.sink(),
            );
            Member {
                node,
                app: A2aApp::new_with_io(surfaced),
                cursor: None,
                log: Vec::new(),
                heard_at: None,
                gone: false,
            }
        };
        let mut world = Self {
            members: vec![member(INITIATOR), member(WORKER)],
            flight: Vec::new(),
            pending: Vec::new(),
            contents: Vec::new(),
            legs: Vec::new(),
            sending: None,
            order: 0,
            task: None,
            partitioned: false,
            step: 0,
            frames: 0,
            diverged_at: 0,
            ended: [None, None],
            timeout_cancel_at: None,
            rough: false,
            brief_answer: BriefAnswer::NotSent,
            brief_at: None,
            brief_failed: false,
            rejection_met_open_word: None,
            approved_since: [None, None],
            mix: Mix::Any,
            trace: Vec::new(),
            violations: Vec::new(),
            seen: BTreeMap::new(),
        };
        for (to, from) in [(WORKER, INITIATOR), (INITIATOR, WORKER)] {
            world.greet(to, from).await;
        }
        world.settle("hello").await;
        for joined in &mut world.members {
            while joined.node.take_sent().is_some() {}
        }
        world.flight.clear();
        world.frames = 0;
        world
    }

    fn count(&mut self, what: impl Into<String>) {
        *self.seen.entry(what.into()).or_insert(0) += 1;
    }

    async fn greet(&mut self, to: usize, from: usize) {
        let frames = self.members[from].node.hello();
        let endpoint = self.members[from].node.endpoint_id();
        for frame in frames {
            let Member { node, app, .. } = &mut self.members[to];
            node.receive(app, endpoint, frame).await;
        }
    }

    async fn settle(&mut self, cause: &str) {
        loop {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            let mut receipts = Vec::new();
            for side in [INITIATOR, WORKER] {
                self.hear(side);
                self.take_frames(side, cause, &mut receipts);
                self.collect_replies(side);
            }
            if receipts.is_empty() {
                return;
            }
            for receipt in receipts {
                self.deliver_receipt(receipt).await;
            }
        }
    }

    /// Put what the agent of `side` is told into its log.
    fn hear(&mut self, side: usize) {
        let member = &mut self.members[side];
        member.app.drain_surfaced();
        let batch = member.app.surfaced.poll_since(member.cursor);
        for surfaced in batch.events {
            member.cursor = Some(surfaced.seq);
            let Some(line) = simple_event::event_json(&surfaced.event) else {
                continue;
            };
            if let Some(short) = brief_of(&line) {
                self.trace
                    .push(format!("      {} hears {short}", SIDES[side]));
            }
            member.log.push((self.step, line));
        }
    }

    fn take_frames(&mut self, side: usize, cause: &str, receipts: &mut Vec<Frame>) {
        while let Some(sent) = self.members[side].node.take_sent() {
            let tag = tag_of(&sent.bytes);
            let mut frame = Frame {
                name: String::new(),
                from: side,
                bytes: Some(sent.bytes),
                verdict: Some(sent.verdict),
                lost: false,
                must_arrive: false,
                sent_at: Instant::now(),
                leg: None,
                brief_answer: false,
            };
            if tag.contains("receipt") {
                receipts.push(frame);
                continue;
            }
            self.frames += 1;
            frame.name = format!("f{}", self.frames);
            if side == WORKER && cause == "on f1" && self.brief_answer == BriefAnswer::NotSent {
                self.brief_answer = BriefAnswer::Sent;
                frame.brief_answer = true;
            }
            if let Some(leg) = self
                .sending
                .take_if(|leg| side_of(self.legs[*leg].act) == side)
            {
                self.order += 1;
                self.legs[leg].left = self.order;
                frame.leg = Some(leg);
            }
            self.trace.push(format!(
                "      {} sends {} {tag} ({cause})",
                SIDES[side], frame.name
            ));
            if self.partitioned {
                frame.bytes = None;
                frame.lost = true;
            }
            self.flight.push(frame);
        }
    }

    /// A receipt is no part of the schedule: it arrives at once.
    async fn deliver_receipt(&mut self, mut frame: Frame) {
        let bytes = frame
            .bytes
            .take()
            .expect("take_frames gives each frame bytes");
        if !self.partitioned {
            self.receive(1 - frame.from, bytes, frame.sent_at).await;
        }
        if let Some(verdict) = frame.verdict.take() {
            drop(verdict.send(SendVerdict::Delivered));
        }
    }

    fn collect_replies(&mut self, side: usize) {
        let mut index = 0;
        while index < self.pending.len() {
            let pending = &mut self.pending[index];
            if pending.side != side {
                index += 1;
                continue;
            }
            let answer: Option<Result<String, String>> = match &mut pending.reply {
                Reply::Command(reply) => match reply.try_recv() {
                    Ok(Ok(_)) => Some(Ok(String::new())),
                    Ok(Err(error)) => Some(Err(error.to_string())),
                    Err(oneshot::error::TryRecvError::Empty) => None,
                    Err(oneshot::error::TryRecvError::Closed) => Some(Err("closed".to_owned())),
                },
                Reply::Call(reply) => match reply.try_recv() {
                    Ok(value) => Some(body_of(&value)),
                    Err(oneshot::error::TryRecvError::Empty) => None,
                    Err(oneshot::error::TryRecvError::Closed) => Some(Err("closed".to_owned())),
                },
            };
            let Some(answer) = answer else {
                index += 1;
                continue;
            };
            let answered = self.pending.remove(index);
            let line = match answer {
                Ok(body) => {
                    // A brief that left and got no answer comes back as a task, with no error.
                    let brief = answered.leg.is_none() && answered.act == Act::FollowUp;
                    self.brief_failed |= brief && body.contains("mesh:unconfirmed");
                    self.count(format!("accepted {:?}", answered.act));
                    format!("ok {:?} {body}", answered.act)
                }
                Err(error) => self.refusal(&answered, &error),
            };
            self.members[side].log.push((self.step, line));
        }
    }

    fn refusal(&mut self, answered: &Pending, error: &str) -> String {
        if let Some(leg) = answered.leg {
            self.legs[leg].failed = Some(if error.contains("not delivered") {
                Failure::NotDelivered
            } else {
                Failure::NotConfirmed
            });
        } else if answered.content.is_none() && answered.act == Act::FollowUp {
            self.brief_failed = true;
        }
        if let Some(content) = answered.content
            && !self.members[answered.side].gone
        {
            self.contents[content].refused = true;
        }
        let short: String = error.chars().take(160).collect();
        self.trace.push(format!(
            "      {} is told: {:?} failed: {short}",
            SIDES[answered.side], answered.act
        ));
        format!("error {:?} {error}", answered.act)
    }

    async fn receive(&mut self, to: usize, bytes: Bytes, sent_at: Instant) {
        if self.members[to].gone {
            return;
        }
        let from = self.members[1 - to].node.endpoint_id();
        AGE.with(|age| age.set((Instant::now() - sent_at).as_secs()));
        let Member {
            node,
            app,
            heard_at,
            ..
        } = &mut self.members[to];
        *heard_at = Some(Instant::now());
        node.receive(app, from, bytes).await;
        AGE.with(|age| age.set(0));
    }

    /// Whether each member that stays has nothing left to send.
    fn members_rest(&self, sync: bool) -> bool {
        let one_left = self.members.iter().any(|peer| peer.gone);
        self.members.iter().all(|member| {
            member.gone
                || (member.app.queued_legs() == 0
                    && member.app.a2a_waiters.is_empty()
                    && (one_left || !sync || !member.app.owes_ends()))
        })
    }

    fn state(&self, side: usize) -> Option<TaskState> {
        let id = self.task.as_ref()?;
        let app = &self.members[side].app;
        let open = app.tasks.get(id).map(TaskRecord::state);
        open.or_else(|| app.closed_tasks.get(id).map(ClosedTask::state))
    }

    fn holds_an_open_word(&self) -> bool {
        let record = self
            .task
            .as_ref()
            .and_then(|id| self.members[INITIATOR].app.tasks.get(id));
        record.is_some_and(|record| matches!(record.phase, TaskPhase::Asked | TaskPhase::InReview))
    }

    fn approved(&self, side: usize) -> bool {
        self.task.as_ref().is_some_and(|id| {
            let record = self.members[side].app.tasks.get(id);
            record.is_some_and(|record| record.phase == TaskPhase::Approved)
        })
    }

    async fn command(&mut self, act: Act, name: &str) -> bool {
        let side = match act {
            Act::FollowUp | Act::Approve | Act::Cancel | Act::Read => INITIATOR,
            Act::CheckIn
            | Act::Waiting
            | Act::Question
            | Act::Result
            | Act::Completed
            | Act::Failed
            | Act::Rejected
            | Act::WorkerCancel => WORKER,
        };
        if self.members[side].gone {
            return false;
        }
        let Some(task_id) = self.task.clone() else {
            return false;
        };
        let knows = {
            let app = &self.members[side].app;
            app.tasks.contains_key(&task_id) || app.closed_tasks.get(&task_id).is_some()
        };
        if !knows {
            return false;
        }
        let marker = format!("content-{}-{name}", self.step);
        let kind = match act {
            Act::Result => Some(ContentKind::Result),
            Act::Question => Some(ContentKind::Question),
            Act::Completed | Act::Failed | Act::Rejected | Act::WorkerCancel => {
                Some(ContentKind::End)
            }
            Act::CheckIn
            | Act::Waiting
            | Act::FollowUp
            | Act::Approve
            | Act::Cancel
            | Act::Read => None,
        };
        let content = kind.map(|kind| {
            self.contents.push(Content {
                marker: marker.clone(),
                from: side,
                kind,
                refused: false,
                arrived_after_goodbye: false,
                arrived_after_reap: false,
                arrived_after_end: None,
            });
            self.contents.len() - 1
        });
        let (reply, request) = request_of(act, task_id, &marker);
        let tracked = matches!(
            act,
            Act::Cancel | Act::Approve | Act::FollowUp | Act::CheckIn | Act::Waiting
        );
        self.sending = (tracked || content.is_some()).then(|| {
            self.legs.push(Leg {
                content,
                act,
                left: 0,
                arrived: None,
                marker: marker.clone(),
                after_goodbye: false,
                refusable: false,
                failed: None,
            });
            self.legs.len() - 1
        });
        self.pending.push(Pending {
            side,
            reply,
            content,
            act,
            leg: self.sending,
        });
        self.ask(side, request).await;
        true
    }

    async fn ask(&mut self, side: usize, request: SessionRequest) {
        let Member { node, app, .. } = &mut self.members[side];
        node.run(async |state, context| {
            app.handle_session(request, state, context).await;
        })
        .await;
    }

    async fn brief(&mut self) {
        let params = serde_json::json!({"message": {
            "messageId": uuid::Uuid::new_v4().to_string(),
            "role": "ROLE_USER",
            "parts": [{"text": "brief"}],
        }});
        let (response, reply) = oneshot::channel();
        let request = call("SendMessage", params, response);
        self.pending.push(Pending {
            side: INITIATOR,
            reply: Reply::Call(reply),
            content: None,
            act: Act::FollowUp,
            leg: None,
        });
        self.trace.push(" 1  I  brief".to_owned());
        self.ask(INITIATOR, request).await;
        self.task = self.members[INITIATOR].app.tasks.keys().next().cloned();
        self.settle("brief").await;
    }

    fn carried(&self) -> Vec<usize> {
        let frames = self.flight.iter().enumerate();
        frames
            .filter(|(_, frame)| frame.bytes.is_some())
            .map(|(index, _)| index)
            .collect()
    }

    fn unanswered(&self) -> Vec<usize> {
        let frames = self.flight.iter().enumerate();
        frames
            .filter(|(_, frame)| frame.verdict.is_some())
            .map(|(index, _)| index)
            .collect()
    }

    fn line(&mut self, text: &str) {
        self.trace.push(format!("{:>2}  {text}", self.step));
    }

    /// Run `event` when it is possible now.
    async fn apply(&mut self, event: Event) {
        self.step += 1;
        let before = [self.state(INITIATOR), self.state(WORKER)];
        let approved = [self.approved(INITIATOR), self.approved(WORKER)];
        match event {
            Event::Agent(act) => {
                let side = usize::from(!matches!(
                    act,
                    Act::FollowUp | Act::Approve | Act::Cancel | Act::Read
                ));
                let marker = format!("content-{}", self.step);
                self.line(&format!("{}  {act:?} {marker}", SIDES[side]));
                if !self.command(act, "x").await {
                    self.trace.pop();
                    return;
                }
                self.settle(&format!("{act:?}")).await;
                self.sending = None;
            }
            Event::Arrive(pick) => {
                let carried = self.carried();
                if carried.is_empty() || self.partitioned {
                    return;
                }
                let place = pick % carried.len();
                if place > 0 {
                    self.rough = true;
                    self.count("fate: passes another");
                }
                self.arrive(carried[place]).await;
            }
            Event::Lose(pick) => {
                let droppable: Vec<usize> = self
                    .carried()
                    .into_iter()
                    .filter(|index| !self.flight[*index].must_arrive)
                    .collect();
                if droppable.is_empty() {
                    return;
                }
                let frame = &mut self.flight[droppable[pick % droppable.len()]];
                frame.bytes = None;
                frame.lost = true;
                let name = frame.name.clone();
                self.rough = true;
                self.count("fate: lost");
                self.line(&format!("net {name} is lost"));
            }
            Event::Verdict(pick, verdict) => {
                let open = self.unanswered();
                if open.is_empty() {
                    return;
                }
                self.answer(open[pick % open.len()], verdict);
                self.settle("verdict").await;
            }
            Event::Time(secs) => {
                if secs > 30 || !self.flight.is_empty() {
                    self.rough = true;
                }
                self.line(&format!("    {secs} s pass"));
                self.pass(secs).await;
            }
            Event::Goodbye(side) => {
                if self.members[side].gone || self.partitioned {
                    return;
                }
                self.rough = true;
                self.count("peer: goodbye");
                self.line(&format!("{}  says goodbye", SIDES[side]));
                let frame = self.members[side].node.goodbye();
                self.members[side].gone = true;
                self.receive(1 - side, frame, Instant::now()).await;
                self.settle("goodbye").await;
            }
            Event::Sync(side) => {
                if self.members[side].gone || self.members[1 - side].gone || self.partitioned {
                    return;
                }
                self.count("peer: sync");
                self.line(&format!("{}  is heard again (sync)", SIDES[side]));
                self.greet(1 - side, side).await;
                self.settle("sync").await;
            }
            Event::Partition => {
                if self.partitioned {
                    return;
                }
                self.partition();
            }
            Event::Heal => {
                if !self.partitioned {
                    return;
                }
                self.partitioned = false;
                self.line("    heal");
            }
        }
        self.flight
            .retain(|frame| frame.bytes.is_some() || frame.verdict.is_some());
        self.after_each(event, before, approved);
    }

    fn partition(&mut self) {
        self.partitioned = true;
        self.rough = true;
        self.count("peer: partition");
        self.line("    partition");
        // A frame whose send said "delivered" is in the inbox of the peer: no partition takes it.
        for frame in self.flight.iter_mut().filter(|frame| !frame.must_arrive) {
            frame.lost |= frame.bytes.take().is_some();
        }
    }

    async fn arrive(&mut self, index: usize) {
        let frame = &mut self.flight[index];
        let bytes = frame.bytes.take().expect("the caller picks from carried()");
        let (to, name, sent_at) = (1 - frame.from, frame.name.clone(), frame.sent_at);
        self.count("fate: arrives");
        if to == WORKER
            && self.flight[index].leg.is_none()
            && tag_of(&bytes).contains("req")
            && self.timed_out_and_canceled(INITIATOR)
        {
            self.order += 1;
            self.timeout_cancel_at.get_or_insert(self.order);
        }
        // the first frame of a run is the brief
        if name == "f1" {
            self.order += 1;
            self.brief_at = Some(self.order);
        }
        // an answer that comes behind the goodbye of W finds a call that failed already
        if self.flight[index].brief_answer && !self.members[WORKER].gone {
            self.brief_answer = BriefAnswer::Arrived;
        }
        if let Some(leg) = self.flight[index].leg {
            self.order += 1;
            self.legs[leg].arrived = Some(self.order);
            if to == INITIATOR && self.legs[leg].act == Act::Rejected {
                let met = self.holds_an_open_word().then_some(self.order);
                self.rejection_met_open_word = self.rejection_met_open_word.or(met);
            }
            self.legs[leg].refusable =
                to == WORKER && !self.members[1 - to].gone && self.refuses(leg);
            self.legs[leg].after_goodbye = self.members[1 - to].gone && !self.members[to].gone;
            if self.legs[leg].after_goodbye && to == WORKER {
                let act = self.legs[leg].act;
                self.count(format!("after the goodbye: a {act:?} of I arrives"));
            }
            if let Some(content) = self.legs[leg].content
                && self.members[1 - to].gone
                && !self.members[to].gone
            {
                self.contents[content].arrived_after_goodbye = true;
                let kind = self.contents[content].kind;
                self.count(format!("after the goodbye: a {kind:?} arrives"));
            }
        }
        if to == INITIATOR
            && let Some(content) = self.flight[index]
                .leg
                .and_then(|leg| self.legs[leg].content)
            && let Some(task_id) = &self.task
        {
            let app = &self.members[INITIATOR].app;
            self.contents[content].arrived_after_reap =
                !app.tasks.contains_key(task_id) && app.closed_tasks.get(task_id).is_some();
        }
        if to == INITIATOR
            && let Some(leg) = self.flight[index].leg
            && let Some(content) = self.legs[leg].content
        {
            self.contents[content].arrived_after_end = self.end_of_i_before(leg);
        }
        self.line(&format!("net {name} arrives at {}", SIDES[to]));
        self.receive(to, bytes, sent_at).await;
        self.settle(&format!("on {name}")).await;
    }

    /// Answer the send of the frame at `index`, with the verdict that fits its fate.
    fn answer(&mut self, index: usize, wanted: Verdict) {
        let frame = &mut self.flight[index];
        let arrived = frame.bytes.is_none() && !frame.lost;
        let verdict = match wanted {
            Verdict::Delivered if frame.lost => Verdict::NotDelivered,
            Verdict::NotDelivered if arrived || frame.must_arrive => Verdict::Delivered,
            Verdict::Delivered | Verdict::NotDelivered | Verdict::Unconfirmed => wanted,
        };
        match verdict {
            Verdict::Delivered => frame.must_arrive = !arrived,
            Verdict::NotDelivered => {
                frame.bytes = None;
                frame.lost = true;
            }
            Verdict::Unconfirmed => {}
        }
        let sender = frame
            .verdict
            .take()
            .expect("the caller picks from unanswered()");
        let name = frame.name.clone();
        drop(sender.send(match verdict {
            Verdict::Delivered => SendVerdict::Delivered,
            Verdict::NotDelivered => SendVerdict::NotDelivered("lost".to_owned()),
            Verdict::Unconfirmed => SendVerdict::Unconfirmed("no answer".to_owned()),
        }));
        if verdict != Verdict::Delivered {
            self.rough = true;
        }
        self.count(format!("verdict: {verdict:?}"));
        if arrived {
            self.count("verdict after the frame arrived");
        }
        self.line(&format!("net send of {name} ends as {verdict:?}"));
    }

    async fn pass(&mut self, secs: u64) {
        tokio::time::advance(Duration::from_secs(secs)).await;
        for side in [INITIATOR, WORKER] {
            if self.members[side].gone {
                continue;
            }
            let Member { node, app, .. } = &mut self.members[side];
            node.run(async |state, context| app.on_tick(state, context).await)
                .await;
            app.expire_deadlines(Instant::now());
        }
        self.settle("tick").await;
    }

    /// Deliver all that is open and tick until the run is quiet, first with no sync and then with
    /// it: a sync that each case ends with must not hide a difference that 2 connected members keep.
    async fn finish(&mut self) -> bool {
        self.partitioned = false;
        self.step += 1;
        self.line("    the network heals; each open frame arrives");
        if self.members[INITIATOR].gone || self.members[WORKER].gone {
            self.step += 1;
            self.line("    121 s pass");
            self.pass(121).await;
        }
        self.rounds(false).await;
        let before = [self.state(INITIATOR), self.state(WORKER)];
        let quiet = self.rounds(true).await;
        let after = [self.state(INITIATOR), self.state(WORKER)];
        let both = !self.members[INITIATOR].gone && !self.members[WORKER].gone;
        if both && before[INITIATOR] != before[WORKER] && after[INITIATOR] == after[WORKER] {
            self.count(format!(
                "only the sync repairs: I {:?}, W {:?}",
                before[INITIATOR], before[WORKER]
            ));
        }
        quiet
    }

    /// Whether the run becomes quiet within `SETTLE_CAP` rounds.
    async fn rounds(&mut self, sync: bool) -> bool {
        let mut previous = None;
        let mut quiet = false;
        for _ in 0..SETTLE_CAP {
            if sync && !self.members[INITIATOR].gone && !self.members[WORKER].gone {
                self.beats().await;
            }
            self.drain().await;
            let now = [self.state(INITIATOR), self.state(WORKER)];
            if previous == Some(now)
                && self
                    .pending
                    .iter()
                    .all(|pending| self.members[pending.side].gone)
                && self.members_rest(sync)
            {
                quiet = true;
                break;
            }
            previous = Some(now);
            self.step += 1;
            self.line("    30 s pass");
            self.pass(30).await;
        }
        quiet
    }

    async fn beats(&mut self) {
        self.step += 1;
        self.line("    an alive beat of each side arrives (sync)");
        for from in [INITIATOR, WORKER] {
            let beat = self.members[from].node.alive();
            self.receive(1 - from, beat, Instant::now()).await;
        }
        self.settle("sync").await;
    }

    /// Give an open send its verdict at the end of a run.
    async fn close_send(&mut self, index: usize) {
        let lost = self.flight[index].lost;
        let verdict = if lost {
            Verdict::Unconfirmed
        } else {
            Verdict::Delivered
        };
        let rough = self.rough;
        self.answer(index, verdict);
        self.rough = rough || lost;
        self.settle("verdict").await;
    }

    /// Answer each open send and deliver each frame.
    async fn drain(&mut self) {
        for _ in 0..200 {
            if let Some(index) = self.unanswered().first().copied() {
                self.close_send(index).await;
            } else if let Some(index) = self.carried().first().copied() {
                self.arrive(index).await;
            } else {
                return;
            }
            self.flight
                .retain(|frame| frame.bytes.is_some() || frame.verdict.is_some());
        }
    }

    fn act_of_w(&self, input: &mut Unstructured<'_>) -> Arbitrary<Act> {
        let any = [
            Act::CheckIn,
            Act::CheckIn,
            Act::CheckIn,
            Act::Waiting,
            Act::Question,
            Act::Result,
            Act::Result,
            Act::Result,
            Act::Completed,
            Act::Failed,
            Act::Rejected,
            Act::WorkerCancel,
        ];
        let calm = [
            Act::CheckIn,
            Act::CheckIn,
            Act::Waiting,
            Act::Question,
            Act::Result,
            Act::Result,
            Act::Result,
            Act::Completed,
            Act::Completed,
            Act::Completed,
            Act::Failed,
            Act::Rejected,
        ];
        let acts = if self.mix == Mix::Any { any } else { calm };
        Ok(*input.choose(&acts)?)
    }

    fn act_of_i(&self, input: &mut Unstructured<'_>) -> Arbitrary<Act> {
        let mut acts = [
            Act::FollowUp,
            Act::Approve,
            Act::Approve,
            Act::Approve,
            Act::Cancel,
            Act::Read,
        ];
        if self.mix != Mix::Any {
            acts[4] = Act::Approve;
        }
        Ok(*input.choose(&acts)?)
    }

    fn possible(&self, input: &mut Unstructured<'_>) -> Arbitrary<Event> {
        let state = self.state(WORKER);
        let open = state.is_some_and(|state| !state.is_terminal());
        let carried = self.carried().len();
        let unanswered = self.unanswered().len();
        let mut pick = usize::from(input.arbitrary::<u8>()?);
        if self.mix == Mix::Clean {
            pick = 0;
        }
        if carried > MAX_FLIGHT {
            return Ok(Event::Arrive(0));
        }
        Ok(match input.int_in_range(0_u8..=99)? {
            0..=17 if open => Event::Agent(self.act_of_w(input)?),
            18..=29 => Event::Agent(self.act_of_i(input)?),
            30..=63 if carried > 0 => Event::Arrive(if input.ratio(1, 2)? { 0 } else { pick }),
            64..=69 | 92 | 95 if self.mix == Mix::Clean => Event::Arrive(0),
            64..=69 if carried > 0 => Event::Lose(pick),
            70..=83 if unanswered > 0 => {
                let verdicts = [
                    Verdict::Delivered,
                    Verdict::Delivered,
                    Verdict::NotDelivered,
                    Verdict::Unconfirmed,
                ];
                let verdict = *input.choose(&verdicts)?;
                if self.mix == Mix::Clean {
                    Event::Verdict(0, Verdict::Delivered)
                } else {
                    Event::Verdict(pick, verdict)
                }
            }
            84..=91 => {
                let spans = [1, 30, 30, 45, 121, 300];
                let secs = if input.ratio(1, 40)? {
                    86_400
                } else {
                    *input.choose(&spans)?
                };
                match self.mix {
                    Mix::Any => Event::Time(secs),
                    Mix::Calm => Event::Time(secs.min(45)),
                    // a wait with a frame on the wire is a slow network
                    Mix::Clean if self.flight.is_empty() => Event::Time(secs.min(30)),
                    Mix::Clean => Event::Arrive(0),
                }
            }
            92 => Event::Goodbye(pick % 2),
            93..=94 => Event::Sync(pick % 2),
            95 => Event::Partition,
            96..=97 => Event::Heal,
            _ => Event::Arrive(0),
        })
    }
}

fn tag_of(bytes: &[u8]) -> String {
    let message = Message::parse(bytes).ok();
    let tag = message.as_ref().and_then(|message| message.kind.app_tag());
    tag.map_or_else(String::new, ToString::to_string)
}

/// A JSON-RPC answer with an `error` is a refusal.
fn body_of(answer: &serde_json::Value) -> Result<String, String> {
    if answer.get("error").is_some() {
        Err(answer.to_string())
    } else {
        Ok(answer.to_string())
    }
}

/// The part of an event line that a reader of a list needs.
fn brief_of(line: &str) -> Option<String> {
    let mut event: serde_json::Value = serde_json::from_str(line).ok()?;
    let fields = event.as_object_mut()?;
    let quiet = fields.get("event").is_some_and(|name| name == "receipt")
        || fields.get("type").is_some_and(|name| name == "presence");
    if quiet {
        return None;
    }
    for noise in [
        "id", "gossip", "pubkey", "ts", "author", "to", "task_id", "self", "display", "to_name",
        "v",
    ] {
        fields.remove(noise);
    }
    Some(event.to_string().chars().take(200).collect())
}

/// The side whose agent does `act`.
fn side_of(act: Act) -> usize {
    match act {
        Act::FollowUp | Act::Approve | Act::Cancel | Act::Read => INITIATOR,
        Act::CheckIn
        | Act::Waiting
        | Act::Question
        | Act::Result
        | Act::Completed
        | Act::Failed
        | Act::Rejected
        | Act::WorkerCancel => WORKER,
    }
}

/// 1 act of each side with no arrival between them, so that the 2 frames cross: a uniform draw of
/// single events almost never makes these pairs.
fn crossing(input: &mut Unstructured<'_>, mix: Mix) -> Arbitrary<Vec<Event>> {
    // the pair of an approval holds a cancel of W
    let approval = input.ratio(3, 4)? && mix == Mix::Any;
    let (mut lead, pair) = if approval {
        // an approval needs a result that I has read
        (a_result_that_i_reads(), [Act::Approve, Act::WorkerCancel])
    } else {
        (Vec::new(), [Act::FollowUp, Act::Result])
    };
    let [first, second] = if input.arbitrary()? {
        pair
    } else {
        [pair[1], pair[0]]
    };
    lead.extend([Event::Agent(first), Event::Agent(second)]);
    Ok(lead)
}

/// A member sends a last frame and says goodbye with no arrival between, so the goodbye comes first.
/// A draw of single events makes a frame behind a goodbye too seldom to see its faults.
fn leaving(turn: usize) -> Vec<Event> {
    let kinds = [
        (Act::Result, WORKER),
        (Act::Question, WORKER),
        (Act::Completed, WORKER),
        (Act::Failed, WORKER),
        (Act::FollowUp, INITIATOR),
        (Act::Approve, INITIATOR),
        (Act::Cancel, INITIATOR),
    ];
    let (last, side) = kinds[turn % kinds.len()];
    let mut events = vec![Event::Heal];
    if last == Act::Approve {
        events.extend(a_result_that_i_reads());
    }
    events.extend([Event::Agent(last), Event::Goodbye(side)]);
    events
}

fn a_result_that_i_reads() -> Vec<Event> {
    vec![
        Event::Agent(Act::Result),
        Event::Arrive(0),
        Event::Arrive(0),
    ]
}

/// The end that a task has when the other side takes this act.
fn end_of(act: Act) -> Option<TaskState> {
    match act {
        Act::Completed | Act::Approve => Some(TaskState::Completed),
        Act::Failed => Some(TaskState::Failed),
        Act::Rejected => Some(TaskState::Rejected),
        Act::WorkerCancel | Act::Cancel => Some(TaskState::Canceled),
        Act::CheckIn | Act::Waiting | Act::Question | Act::Result | Act::FollowUp | Act::Read => {
            None
        }
    }
}

/// Run a list, or draw 1 from `input` and run it.
async fn run(
    io: &TestIo,
    list: Option<&[Event]>,
    input: &mut Unstructured<'_>,
    number: Option<usize>,
) -> Arbitrary<(World, Vec<Event>)> {
    let mut world = World::new(io).await;
    world.brief().await;
    world.mix = number.map_or(Mix::Any, Mix::of_list);
    let mut drawn = Vec::new();
    if let Some(list) = list {
        for event in list {
            Box::pin(world.apply(*event)).await;
        }
    } else {
        // 1 list in 5 ends with a member that leaves behind its last frame
        let turn = number
            .filter(|number| number.is_multiple_of(5))
            .map(|number| number / 5);
        // that frame needs an open task, so such a list is short before it
        let length = match turn {
            Some(_) => input.int_in_range(0..=3)?,
            None => input.int_in_range(8..=MAX_EVENTS)?,
        };
        for _ in 0..length {
            if input.is_empty() {
                break;
            }
            let events = if input.ratio(1, 8)? {
                crossing(input, world.mix)?
            } else {
                vec![world.possible(input)?]
            };
            for event in events {
                drawn.push(event);
                Box::pin(world.apply(event)).await;
            }
        }
        for event in turn.map_or_else(Vec::new, leaving) {
            drawn.push(event);
            Box::pin(world.apply(event)).await;
        }
    }
    let quiet = world.finish().await;
    world.judge(quiet);
    Ok((world, drawn))
}

async fn shorter(io: &TestIo, mut list: Vec<Event>, signature: &str) -> World {
    let mut empty = Unstructured::new(&[]);
    loop {
        let before = list.len();
        let mut index = list.len();
        while index > 0 {
            index -= 1;
            let mut fewer = list.clone();
            fewer.remove(index);
            let (world, _) = Box::pin(run(io, Some(&fewer), &mut empty, None))
                .await
                .expect("a given list draws no input");
            if world
                .violations
                .iter()
                .any(|found| found.signature() == signature)
            {
                list = fewer;
            }
        }
        if list.len() == before {
            break;
        }
    }
    Box::pin(run(io, Some(&list), &mut empty, None))
        .await
        .expect("a given list draws no input")
        .0
}

/// The request of an act of an agent, and the place where its answer comes.
fn request_of(act: Act, task_id: TaskId, marker: &str) -> (Reply, SessionRequest) {
    match act {
        Act::Result => {
            let (response, reply) = oneshot::channel();
            let request = SessionRequest::TaskArtifact {
                task_id,
                text: marker.to_owned(),
                file: None,
                response,
            };
            (Reply::Command(reply), request)
        }
        Act::CheckIn
        | Act::Waiting
        | Act::Question
        | Act::Completed
        | Act::Failed
        | Act::Rejected
        | Act::WorkerCancel => {
            let state = match act {
                Act::CheckIn | Act::Waiting => TaskState::Working,
                Act::Question => TaskState::InputRequired,
                Act::Completed => TaskState::Completed,
                Act::Failed => TaskState::Failed,
                Act::Rejected => TaskState::Rejected,
                Act::WorkerCancel
                | Act::Result
                | Act::FollowUp
                | Act::Approve
                | Act::Cancel
                | Act::Read => TaskState::Canceled,
            };
            let progress =
                (state == TaskState::Working).then(|| "40".parse().expect("40 is below 100"));
            let waiting = if act == Act::Waiting {
                Waiting::User
            } else {
                Waiting::Nobody
            };
            let leg = WorkerLeg::parse(state, Some(marker.to_owned()), progress, waiting)
                .expect("each act of W names a state that a worker can send");
            let (response, reply) = oneshot::channel();
            let request = SessionRequest::TaskStatus {
                task_id,
                leg,
                response,
            };
            (Reply::Command(reply), request)
        }
        Act::FollowUp | Act::Approve | Act::Cancel | Act::Read => {
            let (method, params) = match act {
                Act::Cancel => ("CancelTask", serde_json::json!({"id": task_id.as_str()})),
                Act::Read => ("GetTask", serde_json::json!({"id": task_id.as_str()})),
                Act::CheckIn
                | Act::Waiting
                | Act::Question
                | Act::Result
                | Act::Completed
                | Act::Failed
                | Act::Rejected
                | Act::WorkerCancel
                | Act::FollowUp
                | Act::Approve => (
                    "SendMessage",
                    serde_json::json!({"message": {
                        "messageId": uuid::Uuid::new_v4().to_string(),
                        "taskId": task_id.as_str(),
                        "role": "ROLE_USER",
                        "parts": [{"text": marker}],
                        "metadata": {"mesh:approve": act == Act::Approve},
                    }}),
                ),
            };
            let (response, reply) = oneshot::channel();
            (Reply::Call(reply), call(method, params, response))
        }
    }
}

fn call(
    method: &str,
    params: serde_json::Value,
    response: oneshot::Sender<serde_json::Value>,
) -> SessionRequest {
    SessionRequest::A2aCall {
        peer: NAMES[WORKER].into(),
        method: method.to_owned(),
        params,
        timeout: Duration::from_secs(45),
        response,
    }
}
