//! What the session waits for between and during turns, meaning the user's input,
//! the main agent's `ask_user` questions, finished jobs, monitors' alerts,
//! and the crew's wake-ups.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use arko_workflows::prelude::*;
use arko_workflows::user_input::{UserInputHandler, UserInputRequest};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::agents::MAIN;
use crate::engine::Request;
use crate::remote::{Action, Verdict};
use crate::sending::Reply;
use crate::ui::Input;

/// The user's input, read on its own thread, the main agent's questions,
/// and the crew's wake-ups.
pub(crate) struct Inputs {
    pub(crate) receiver: mpsc::UnboundedReceiver<Input>,
    /// An input read ahead while gathering a pasted block.
    pub(crate) pending: Option<Input>,
    pub(crate) questions: mpsc::UnboundedReceiver<Question>,
    /// The crew says the main agent has news, or a worker stopped running.
    pub(crate) woken: Option<mpsc::UnboundedReceiver<()>>,
    /// What the remote page sends.
    pub(crate) remote: mpsc::UnboundedReceiver<Action>,
    /// What the front end asks of the session.
    pub(crate) requests: mpsc::UnboundedReceiver<Request>,
    /// The terminal's jobs that finish in the background, and `None` with -p,
    /// where they wake no one.
    pub(crate) finished:
        Option<tokio::sync::broadcast::Receiver<arko_agents::terminal::JobFinished>>,
    /// A job that finished during the agent's last turn, too late for it
    /// to read its update (see `waits_with`).
    pub(crate) late: Option<arko_agents::terminal::JobFinished>,
    /// The monitors' news that should wake an idle agent. `None` with -p,
    /// where it wakes no one.
    pub(crate) alerts: Option<tokio::sync::broadcast::Receiver<arko_agents::terminal::JobAlert>>,
    /// A monitor's news that came during the agent's last request, too late
    /// for it to read (see `alert_waits`).
    pub(crate) late_alert: Option<Alert>,
}

/// A monitor's news for an idle agent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Alert {
    /// Whose monitor it is.
    pub(crate) owner: uuid::Uuid,
    /// The monitor, when known.
    pub(crate) job: Option<uuid::Uuid>,
    /// The monitor ends soon (else it alerted).
    pub(crate) ends_soon: bool,
    /// It came during the agent's last request, and its task holds it.
    pub(crate) late: bool,
}

impl Alert {
    fn of(alert: &arko_agents::terminal::JobAlert) -> Self {
        Self {
            owner: alert.owner,
            job: Some(alert.job_id),
            ends_soon: matches!(alert.kind, arko_agents::terminal::AlertKind::EndsSoon),
            late: false,
        }
    }
}

/// What [`Inputs::next_event`] returns.
pub(crate) enum Event {
    /// An input, and `None` once the input thread is gone.
    Input(Option<Input>),
    /// The main agent asks the user something.
    Question(Question),
    /// The crew woke Arko up.
    Woken,
    /// A job finished in the background.
    Finished(arko_agents::terminal::JobFinished),
    /// A monitor has news for an idle agent.
    Alert(Alert),
    /// The remote page sent something.
    Remote(Action),
    /// The front end asks something of the session.
    Request(Request),
}

impl Event {
    /// Whether it is something the user sent, which is accepted where it
    /// goes or refused, rather than a stop, a quit, a move to the
    /// background, or what isn't the user's.
    pub(crate) fn is_send(&self) -> bool {
        matches!(
            self,
            Event::Input(Some(
                Input::Line(_)
                    | Input::Message(_)
                    | Input::Answer { .. }
                    | Input::AnswerQuestions(_)
                    | Input::DismissQuestions(_)
                    | Input::AnswerApprovals(_)
            )) | Event::Remote(
                Action::Message { .. }
                    | Action::Continue(_)
                    | Action::Answer { .. }
                    | Action::Reply { .. }
                    | Action::AnswerQuestions(_)
                    | Action::DismissQuestions(_)
                    | Action::AnswerApprovals(_)
            )
        )
    }
}

impl Inputs {
    /// The next input, question, action from the remote page, or (when
    /// `woken`) wake-up, job finished, or monitor's alert, with where its
    /// verdict goes when a client sent it with one to come ([`Request::Send`],
    /// the web page's sends). The reader settles that verdict. It's
    /// cancel-safe.
    pub(crate) async fn next_event(&mut self, woken: bool) -> (Event, Reply) {
        let untracked = |event: Event| (event, Reply::default());
        if let Some(input) = self.pending.take() {
            return untracked(Event::Input(Some(input)));
        }
        if woken && let Some(job) = self.late.take() {
            return untracked(Event::Finished(job));
        }
        if woken && let Some(alert) = self.late_alert.take() {
            return untracked(Event::Alert(alert));
        }
        tokio::select! {
            input = self.receiver.recv() => untracked(Event::Input(input)),
            Some(question) = self.questions.recv() => untracked(Event::Question(question)),
            Some(action) = self.remote.recv() => match action {
                // As a client's send, from the web page.
                Action::Send { action, reply } => (Event::Remote(*action), Reply::to(reply.take())),
                action => untracked(Event::Remote(action)),
            },
            Some(request) = self.requests.recv() => match request {
                // What a client sent with a verdict to come.
                Request::Send { input, reply } => (Event::Input(Some(input)), Reply::to(Some(reply))),
                request => untracked(Event::Request(request)),
            },
            () = wake(&mut self.woken), if woken => untracked(Event::Woken),
            finished = job_finished(&mut self.finished), if woken => untracked(Event::Finished(finished)),
            alert = job_alert(&mut self.alerts), if woken => untracked(Event::Alert(alert)),
        }
    }

    /// Whether input waits to be read, meaning what the user typed or the web page
    /// sent, or a finished job's update or a monitor's news the agent
    /// hasn't had.
    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some()
            || self.late.is_some()
            || self.late_alert.is_some()
            || self
                .alerts
                .as_ref()
                .is_some_and(|alerts| !alerts.is_empty())
            || !self.receiver.is_empty()
            || !self.remote.is_empty()
            || self
                .finished
                .as_ref()
                .is_some_and(|finished| !finished.is_empty())
    }

    /// The session closes. What clients sent that it hasn't read is
    /// refused as closed, and what they send from now on too.
    pub(crate) fn close_sends(&mut self) {
        self.requests.close();
        while let Ok(request) = self.requests.try_recv() {
            if let Request::Send { reply, .. } = request {
                let _ = reply.send(Verdict::closed());
            }
        }
        self.remote.close();
        while let Ok(action) = self.remote.try_recv() {
            if let Action::Send { reply, .. } = action {
                reply.answer(Verdict::closed());
            }
        }
    }

    /// Forgets the wake-ups so far, because what they were for is being seen to.
    pub(crate) fn drain_woken(&mut self) {
        if let Some(woken) = &mut self.woken {
            while woken.try_recv().is_ok() {}
        }
    }

    /// Forgets the jobs that finished so far, and returns them, because their
    /// updates reached the agent, or go with the turn starting.
    pub(crate) fn drain_finished(&mut self) -> Vec<arko_agents::terminal::JobFinished> {
        let mut jobs: Vec<_> = self.late.take().into_iter().collect();
        if let Some(finished) = &mut self.finished {
            loop {
                match finished.try_recv() {
                    Ok(job) => jobs.push(job),
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
        jobs
    }

    /// Forgets the monitors' alerts so far, and returns them, because their news
    /// reaches the agent with the turn starting.
    pub(crate) fn drain_alerts(&mut self) -> Vec<arko_agents::terminal::JobAlert> {
        self.late_alert = None;
        let mut drained = Vec::new();
        if let Some(alerts) = &mut self.alerts {
            loop {
                match alerts.try_recv() {
                    Ok(alert) => drained.push(alert),
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
        drained
    }

    /// A pasted block arrives as several lines in quick succession (where
    /// the terminal doesn't mark pastes). They are one message.
    pub(crate) async fn coalesce(&mut self, first: String) -> String {
        let mut text = first;
        while self.pending.is_none() {
            match tokio::time::timeout(Duration::from_millis(40), self.receiver.recv()).await {
                Ok(Some(Input::Line(line))) => {
                    text.push('\n');
                    text.push_str(&line);
                }
                Ok(Some(other)) => self.pending = Some(other),
                Ok(None) => self.pending = Some(Input::Eof),
                Err(_) => break,
            }
        }
        text
    }
}

/// The next job that finishes in the background, or never, without a
/// terminal to hear from. (Missed ones are told by the next, because a turn they
/// start gets all their updates.)
pub(crate) async fn job_finished(
    finished: &mut Option<tokio::sync::broadcast::Receiver<arko_agents::terminal::JobFinished>>,
) -> arko_agents::terminal::JobFinished {
    if let Some(receiver) = finished {
        loop {
            match receiver.recv().await {
                Ok(job) => return job,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        *finished = None;
    }
    std::future::pending().await
}

/// The next monitor's alert for an idle agent, or never, without a
/// terminal to hear from.
pub(crate) async fn job_alert(
    alerts: &mut Option<tokio::sync::broadcast::Receiver<arko_agents::terminal::JobAlert>>,
) -> Alert {
    if let Some(receiver) = alerts {
        loop {
            match receiver.recv().await {
                Ok(alert) => return Alert::of(&alert),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        *alerts = None;
    }
    std::future::pending().await
}

/// The notes of the turn (`notes`, with their sequence numbers) that the
/// main agent's runs never read.
pub(crate) fn unread_notes<T: Clone>(notes: &[(u64, T)], workflow: &Workflow) -> Vec<T> {
    let runs: Vec<_> = workflow
        .context()
        .agent_results
        .read()
        .iter()
        .filter(|run| run.agent_name == MAIN)
        .map(|run| run.agent_run_id)
        .collect();
    let given = runs
        .into_iter()
        .map(|run| workflow.notes_given(run))
        .max()
        .unwrap_or(0);
    notes
        .iter()
        .filter(|(seq, _)| *seq > given)
        .map(|(_, note)| note.clone())
        .collect()
}

/// Whether the update of `job` (a command's terminal update, a moved
/// call's note) came too late for the agent to read in its last turn. It
/// came while the agent made its last request, and its task keeps it for
/// the next turn. Or the turn's runtime ended before it was sent, and the
/// manager (`jobs`) keeps it for the next runtime, with the owner's other
/// news that should wake it (`has_alerts`).
pub(crate) fn waits_with(
    task: &arko_agents::Task,
    job: &arko_agents::terminal::JobFinished,
    jobs: Option<&arko_agents::terminal::TerminalManager>,
) -> bool {
    let id = job.job_id.to_string();
    task.pending_context_injections
        .iter()
        .any(|content| content.text.contains(&id))
        || jobs.is_some_and(|jobs| jobs.has_alerts(job.owner))
}

/// A monitor's news that came too late for the agent to read in its last
/// turn. The runtime got it while the agent made its last request, and the
/// agent's task (`task`, of `owner`'s run) keeps it for the next turn. The
/// framework says which notes should wake the agent (`note_wakes`). An
/// alert does, also of a monitor that ended since, and a warning before a
/// monitor ends does while `warnings_wake` (the user wrote lately). The
/// monitors' other news (one ended) goes with the next turn. A warning
/// names its monitor among those `jobs` runs, to say how long it has left.
pub(crate) fn alert_waits(
    task: &arko_agents::Task,
    owner: uuid::Uuid,
    jobs: Option<&arko_agents::terminal::TerminalManager>,
    warnings_wake: bool,
) -> Option<Alert> {
    use arko_agents::terminal::{AlertKind, JobKind, note_wakes};
    let mut warning = None;
    for note in &task.pending_context_injections {
        match note_wakes(&note.text) {
            Some(AlertKind::EndsSoon) => warning = warning.or(Some(note.text.as_str())),
            Some(_) => {
                return Some(Alert {
                    owner,
                    job: None,
                    ends_soon: false,
                    late: true,
                });
            }
            None => {}
        }
    }
    let warning = warning.filter(|_| warnings_wake)?;
    let job = jobs.and_then(|jobs| {
        jobs.jobs()
            .into_iter()
            .find(|job| {
                job.owner == owner
                    && matches!(job.kind, JobKind::Monitor(_))
                    && warning.contains(&job.job_id.to_string())
            })
            .map(|job| job.job_id)
    });
    Some(Alert {
        owner,
        job,
        ends_soon: true,
        late: true,
    })
}

/// The crew's next wake-up, or never without a crew.
pub(crate) async fn wake(woken: &mut Option<mpsc::UnboundedReceiver<()>>) {
    if let Some(receiver) = woken {
        if receiver.recv().await.is_some() {
            return;
        }
        // The crew is gone.
        *woken = None;
    }
    std::future::pending::<()>().await;
}

/// Questions the main agent asks with `ask_user`, and, when it waits for
/// the answer, where the answer goes.
pub(crate) struct Question {
    /// The run that asks, the main agent's conversation.
    pub(crate) run: uuid::Uuid,
    /// The questions with their ids. A question Arko asks has an id that
    /// isn't the agent's (`q1`).
    pub(crate) asked: Vec<arko_agents::questions::AskedQuestion>,
    /// Where the answer goes, when the agent waits for it.
    pub(crate) answer: Option<Answering>,
}

/// Coordinates who ends a wait for agent questions so `Harness` posting an
/// answer note before sending [`WAIT_ANSWERED`](crate::questions::WAIT_ANSWERED)
/// can't race with [`Asker::respond`] waking on `context_arrived`.
#[derive(Clone, Default)]
pub(crate) struct WaitClaim(Arc<WaitClaimInner>);

#[derive(Default)]
struct WaitClaimInner {
    state: AtomicU8,
    registered: AtomicBool,
    notify: Notify,
    /// The wait is a call's (code that asked), which takes the answer
    /// itself, so it reaches the agent no other way.
    in_call: bool,
    /// The kept notes held for it, until it takes them or lets them go.
    held: std::sync::Mutex<Holding>,
}

/// Where a call's wait stands with the notes held for it.
#[derive(Debug, Default)]
enum Holding {
    /// None held yet, and it can take some.
    #[default]
    Open,
    /// These are held for it.
    Held(Vec<uuid::Uuid>),
    /// It took them, or is gone, so nothing more is held for it.
    Gone,
}

const WAIT_OPEN: u8 = 0;
const WAIT_ANSWERING: u8 = 1;
const WAIT_WOKEN: u8 = 2;

impl WaitClaim {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The claim of a call's wait, which takes the answer itself.
    pub(crate) fn in_call() -> Self {
        Self(Arc::new(WaitClaimInner {
            in_call: true,
            ..WaitClaimInner::default()
        }))
    }

    /// `Harness` claims the wait before posting the answer note so
    /// `context_arrived` won't wake it as an unrelated note.
    pub(crate) fn claim_answer(&self) -> bool {
        self.0
            .state
            .compare_exchange(
                WAIT_OPEN,
                WAIT_ANSWERING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// `Asker` claims the wait when `context_arrived` fires. Returns false if
    /// `Harness` already claimed it to send an answer.
    pub(crate) fn claim_wake(&self) -> bool {
        self.0
            .state
            .compare_exchange(WAIT_OPEN, WAIT_WOKEN, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// The kept notes `ids` are held for this wait. False when the wait is
    /// gone, so nothing can be held for it.
    pub(crate) fn hold(&self, ids: &[uuid::Uuid]) -> bool {
        let mut holding = crate::lock(&self.0.held);
        match &mut *holding {
            Holding::Gone => false,
            Holding::Held(held) => {
                held.extend_from_slice(ids);
                true
            }
            Holding::Open => {
                *holding = Holding::Held(ids.to_vec());
                true
            }
        }
    }

    /// The kept notes held for this wait, which it now takes or lets go.
    /// Nothing is held for it after this.
    pub(crate) fn take_held(&self) -> Vec<uuid::Uuid> {
        match std::mem::replace(&mut *crate::lock(&self.0.held), Holding::Gone) {
            Holding::Held(ids) => ids,
            Holding::Open | Holding::Gone => Vec::new(),
        }
    }

    /// Whether `Asker` woke this wait on `context_arrived`.
    pub(crate) fn is_woken(&self) -> bool {
        self.0.state.load(Ordering::Acquire) == WAIT_WOKEN
    }

    /// Marks that `Harness::question_asked` has handled this wait and added
    /// any remaining open questions to `Harness::waiting`.
    pub(crate) fn mark_registered(&self) {
        self.0.registered.store(true, Ordering::Release);
        self.0.notify.notify_waiters();
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.0.registered.load(Ordering::Acquire)
    }

    pub(crate) async fn registered(&self) {
        let notified = self.0.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_registered() {
            return;
        }
        notified.await;
    }
}

/// Where the answer to questions the agent waits for goes.
pub(crate) enum Answering {
    /// The agent's wait (`ask_user` with `wait`, or a question without
    /// ids), with the answer as text.
    Text(oneshot::Sender<String>),
    /// An agent question wait that also wakes on `context_arrived`.
    Claimed(oneshot::Sender<String>, WaitClaim),
}

impl Answering {
    /// The wait is gone (its turn stopped, or it already woke for a note).
    pub(crate) fn is_closed(&self) -> bool {
        match self {
            Self::Text(answer) => answer.is_closed(),
            Self::Claimed(answer, claim) => answer.is_closed() || claim.is_woken(),
        }
    }

    /// Whether the wait already woke on `context_arrived`.
    pub(crate) fn is_woken(&self) -> bool {
        match self {
            Self::Text(_) => false,
            Self::Claimed(_, claim) => claim.is_woken(),
        }
    }

    /// Claims the wait for `Harness` before posting an answer note. Returns
    /// false when the wait is already closed or woken.
    pub(crate) fn claim_answer(&self) -> bool {
        match self {
            Self::Text(answer) => !answer.is_closed(),
            Self::Claimed(answer, claim) => !answer.is_closed() && claim.claim_answer(),
        }
    }

    /// Marks that `Harness::question_asked` registered this wait.
    pub(crate) fn mark_registered(&self) {
        if let Self::Claimed(_, claim) = self {
            claim.mark_registered();
        }
    }

    /// The kept notes `ids` are held for this wait, a call's. False when it
    /// is gone, or isn't a call's.
    pub(crate) fn hold_notes(&self, ids: &[uuid::Uuid]) -> bool {
        match self {
            Self::Claimed(_, claim) => claim.hold(ids),
            Self::Text(_) => false,
        }
    }

    /// The claim of an agent question's wait, which outlives a send.
    pub(crate) fn claim(&self) -> Option<WaitClaim> {
        match self {
            Self::Claimed(_, claim) => Some(claim.clone()),
            Self::Text(_) => None,
        }
    }

    /// Whether the wait is a call's (code that asked), which takes the
    /// answer itself.
    pub(crate) fn in_call(&self) -> bool {
        match self {
            Self::Text(_) => false,
            Self::Claimed(_, claim) => claim.0.in_call,
        }
    }

    /// Sends `text` to the waiting caller. Returns whether it was delivered.
    pub(crate) fn send(self, text: String) -> bool {
        match self {
            Self::Text(answer) | Self::Claimed(answer, _) => answer.send(text).is_ok(),
        }
    }
}

impl Question {
    /// The questions' text, one per line.
    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        self.asked
            .iter()
            .map(|question| question.question.question.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether Arko asks it, not the agent, which holds for a question of a host's own
    /// `ask_user` without ids.
    pub(crate) fn plain(&self) -> bool {
        !self
            .asked
            .iter()
            .all(|question| crate::questions::is_agent_id(&question.id))
    }
}

/// Puts the main agent's `ask_user` questions to the user. The answers to
/// those it waits for go back as the answer, and the others reach it later
/// as notes. Without a terminal, the agent is told that no one can answer.
/// It always answers, because an error would fail the turn. It holds the session's
/// approval tray too, which the tools that need the user's approval ask
/// through.
pub(crate) struct Asker {
    pub(crate) questions: Option<mpsc::UnboundedSender<Question>>,
    /// The feed, which says which questions are still open.
    pub(crate) feed: Option<crate::remote::Feed>,
    /// The session's workflow, once open, where an answer a call's wait let
    /// go is posted as a note at once.
    pub(crate) workflow: std::sync::Mutex<std::sync::Weak<arko_workflows::Workflow>>,
    /// The approval tray.
    pub(crate) approvals: crate::approvals::Approvals,
}

impl Asker {
    /// Puts `asked` to the user and waits for the answer. For agent questions
    /// with IDs, a waking note or update on `context_arrived` ends the wait
    /// so the agent reads it first, leaving the questions open and unwaited.
    async fn put(
        &self,
        run: uuid::Uuid,
        asked: Vec<arko_agents::questions::AskedQuestion>,
        context_arrived: arko_agents::ContextSignal,
        claim: WaitClaim,
    ) -> Result<String, String> {
        let Some(questions) = &self.questions else {
            return Ok(CANT_ASK.to_string());
        };
        let plain = !asked
            .iter()
            .all(|question| crate::questions::is_agent_id(&question.id));
        if plain {
            let (answer, answered) = oneshot::channel();
            let question = Question {
                run,
                asked,
                answer: Some(Answering::Text(answer)),
            };
            if questions.send(question).is_err() {
                return Ok(CANT_ASK.to_string());
            }
            return Ok(answered.await.unwrap_or_else(|_| NO_ANSWER.to_string()));
        }
        let ids: Vec<String> = asked.iter().map(|asked| asked.id.clone()).collect();
        // A call's wait takes the notes the harness holds for it only once
        // the answer is here, and a wait dropped first lets them go as
        // notes. (Declared before the answer, so the answer goes first.)
        let held = Held {
            run,
            claim: claim.clone(),
            feed: self.feed.clone(),
            workflow: crate::lock(&self.workflow).clone(),
        };
        let (answer, mut answered) = oneshot::channel();
        let question = Question {
            run,
            asked,
            answer: Some(Answering::Claimed(answer, claim.clone())),
        };
        if questions.send(question).is_err() {
            return Ok(CANT_ASK.to_string());
        }
        let took = |answer: Result<String, oneshot::error::RecvError>| match answer {
            Ok(answer) => {
                held.taken();
                answer
            }
            Err(_) => NO_ANSWER.to_string(),
        };
        loop {
            tokio::select! {
                biased;
                answer = &mut answered => {
                    return Ok(took(answer));
                }
                () = context_arrived.arrived() => {
                    // If one of these questions was already settled before
                    // Harness processed this Question (for example, answered
                    // before a Claude Code turn ended), let question_asked
                    // send WAIT_ANSWERED or register the remaining open ones.
                    if !claim.is_registered()
                        && self
                            .feed
                            .as_ref()
                            .is_some_and(|feed| feed.any_question_settled(run, &ids))
                    {
                        tokio::select! {
                            biased;
                            answer = &mut answered => {
                                return Ok(took(answer));
                            }
                            () = claim.registered() => continue,
                        }
                    }
                    if !claim.claim_wake() {
                        // Harness already claimed this wait to send an answer
                        // (posting the answer note fired context_arrived first).
                        return Ok(took(answered.await));
                    }
                    if let Some(feed) = &self.feed {
                        feed.questions_unwaited(&ids);
                    }
                    return Ok(if context_arrived.note_waits() {
                        crate::questions::WAIT_MESSAGE.to_string()
                    } else {
                        crate::questions::WAIT_UPDATE.to_string()
                    });
                }
            }
        }
    }
}

/// The kept note the harness holds for a call's wait, which the wait takes
/// once its answer arrives. Dropped before that (the call was stopped), it
/// lets the note go, which then reaches the agent as a note.
struct Held {
    run: uuid::Uuid,
    claim: WaitClaim,
    feed: Option<crate::remote::Feed>,
    workflow: std::sync::Weak<arko_workflows::Workflow>,
}

impl Held {
    /// The answer arrived, so its notes go no other way.
    fn taken(&self) {
        let ids = self.claim.take_held();
        if let Some(feed) = &self.feed
            && !ids.is_empty()
        {
            feed.ack_notes(&ids);
        }
    }
}

impl Drop for Held {
    /// The wait went without its answer, so its notes are posted now, for
    /// the agent to read at its next step.
    fn drop(&mut self) {
        let ids = self.claim.take_held();
        let Some(feed) = &self.feed else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        for id in &ids {
            feed.release_note(*id);
        }
        if let Some(workflow) = self.workflow.upgrade() {
            let posted = crate::asking::post_kept_notes_to(feed, self.run, |note, id| {
                workflow.post_note_once(id, note)
            });
            if let Err(why) = posted {
                log::warn!("{why}");
            }
        }
    }
}

/// The answer when the question went unanswered (the turn stopped).
pub(crate) const NO_ANSWER: &str = "(The user didn't answer.)";

/// The answer when no one can answer.
pub(crate) const CANT_ASK: &str = "No one can answer questions in this session (Arko runs without a terminal, from a script or with -p). Decide yourself, go on, and say in your reply what you assumed.";

#[async_trait::async_trait]
impl UserInputHandler for Asker {
    async fn respond(&self, request: UserInputRequest) -> Result<String, String> {
        let asked = asked_of(&request);
        self.put(
            request.agent_run_id,
            asked,
            request.context_arrived,
            WaitClaim::new(),
        )
        .await
    }

    /// Code waits for the answer, which it gets itself, as its call's
    /// result, and which then reaches the agent no other way.
    async fn respond_in_call(&self, request: UserInputRequest) -> Result<String, String> {
        let asked = asked_of(&request);
        self.put(
            request.agent_run_id,
            asked,
            request.context_arrived,
            WaitClaim::in_call(),
        )
        .await
    }

    /// The questions go to the user, and their answers reach the agent
    /// later, as notes.
    async fn asked(&self, request: UserInputRequest) -> Result<Option<String>, String> {
        let Some(questions) = &self.questions else {
            return Ok(Some(CANT_ASK.to_string()));
        };
        let question = Question {
            run: request.agent_run_id,
            asked: asked_of(&request),
            answer: None,
        };
        if questions.send(question).is_err() {
            return Ok(Some(CANT_ASK.to_string()));
        }
        Ok(None)
    }

    /// The run's open questions as the session keeps them (answers it gave
    /// later, as notes, settled the others).
    fn open_questions(
        &self,
        agent_run_id: uuid::Uuid,
    ) -> Option<Vec<arko_agents::questions::AskedQuestion>> {
        let feed = self.feed.as_ref()?;
        Some(
            feed.open_questions_of(agent_run_id)
                .iter()
                .filter(|question| crate::questions::is_agent_id(&question.id))
                .map(crate::questions::AgentQuestion::asked)
                .collect(),
        )
    }

    /// The main agent's questions are numbered across the session's
    /// conversations, one ask at a time.
    fn question_numbers(&self, _run: uuid::Uuid, agent_name: &str, count: u32) -> Option<u32> {
        let feed = self.feed.as_ref()?;
        (agent_name == crate::agents::MAIN).then(|| feed.reserve_question_numbers(count))
    }

    /// The main agent's questions are open in the session as soon as its
    /// task records them, before their card shows (see
    /// [`open_questions`](Self::open_questions)). They count as waited for
    /// once the wait comes.
    fn questions_recorded(
        &self,
        run: uuid::Uuid,
        agent_name: &str,
        asked: &[arko_agents::questions::AskedQuestion],
        _wait: bool,
    ) {
        if let Some(feed) = &self.feed
            && agent_name == crate::agents::MAIN
        {
            feed.record_asked(run, asked);
        }
    }
}

/// The questions of `request`, or its text as one question.
fn asked_of(request: &UserInputRequest) -> Vec<arko_agents::questions::AskedQuestion> {
    if !request.asked.is_empty() {
        return request.asked.clone();
    }
    vec![arko_agents::questions::AskedQuestion {
        id: crate::questions::PLAIN_ID.to_string(),
        question: arko_agents::questions::Question {
            question: request.questions.trim().to_string(),
            ..Default::default()
        },
    }]
}
