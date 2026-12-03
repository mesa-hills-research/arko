//! The main agent's questions in a session, put to the user, answered in
//! an answer panel or in a message, dismissed, and the notes that tell the
//! agent. See [`crate::questions`].
//!
//! What the user says about the agent's questions reaches the agent one
//! way only, as one note for its conversation's run. Each answer, dismissal
//! or message that answers questions changes the questions' states and
//! keeps that note in the session's `questions.json`, with an id of its
//! own, in one step. The note is then posted as a workflow note for that
//! run alone (`Note::for_run`), whose number the session records, and it
//! leaves once the workflow counts the run as given it (`notes_given`),
//! which the workflow saves itself. A wait for the answer gets only
//! [`WAIT_ANSWERED`], and the note follows. A wait that comes after the
//! agent read the note (Claude Code waits only once the turn that asked
//! ends) is told the answer reached it already. An idle conversation starts a
//! turn for it, a working one takes it at its next step, and a stopped one
//! when it goes on. Arko posts any kept note not posted yet, or lost with a
//! crash, as the session opens.
//!
//! Only the answer panel answers, or a message the user sent with questions
//! attached. Any other message is an ordinary one, and a wait ends for it
//! with [`WAIT_MESSAGE`] (see [`Harness::wake_waits`]), so it reaches the
//! agent at once and the questions stay open. At the line prompt, which has
//! no answer panel, the next line answers the questions waited for
//! ([`Harness::line_answers`]).

use arko_agents::questions::{self as notes, Answers, QuestionAnswer};
use uuid::Uuid;

use crate::harness::{Conversation, Harness, News, Prompt, TurnEnd};
use crate::inputs::{Answering, Inputs, Question};
use crate::questions::{
    AgentQuestion, Pending, QuestionState, WAIT_ANSWERED, WAIT_MESSAGE, is_agent_id,
};
use crate::remote::{Delivery, Level, Partial, RefusalKind, Source};
use crate::sending::Reply as SendReply;

/// A wait for the user's answer, meaning the agent's `ask_user` with `wait`, or a
/// question of its runtime's without ids.
pub(crate) struct Waiting {
    /// The conversation that waits.
    pub(crate) run: Uuid,
    pub(crate) ids: Vec<String>,
    pub(crate) answer: Answering,
}

impl Waiting {
    /// Arko asked it, not the agent (a question without ids), so its answer is
    /// the user's words alone, not a note.
    fn plain(&self) -> bool {
        !self.ids.iter().any(|id| is_agent_id(id))
    }
}

/// What a message of the user's did to the questions it answers
/// ([`Harness::reply_text`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Replied {
    /// It answered a wait of the agent's, which reads it at once.
    /// `not_posted` says why the questions' note isn't on the agent's note
    /// board yet, when it isn't, and Arko posts it again after the next
    /// turn.
    Answered { not_posted: Option<String> },
    /// It settled the agent's questions and went as their note, which
    /// `text` is, kept for the agent. `not_posted` as for `Answered`.
    Noted {
        text: String,
        not_posted: Option<String>,
    },
    /// It settled none of the agent's questions, so it goes as a message,
    /// which `text` is as the agent reads it ("(Still open: q5.)" after
    /// it). `settled` says it settled one of Arko's own questions.
    Plain { text: String, settled: bool },
}

impl Replied {
    /// The message or note as the agent reads it, unless it answered a wait.
    #[cfg(test)]
    pub(crate) fn text(self) -> Option<String> {
        match self {
            Replied::Answered { .. } => None,
            Replied::Noted { text, .. } | Replied::Plain { text, .. } => Some(text),
        }
    }
}

/// Those of `ids` the agent's `ask_user` gave (not Arko's own questions).
fn agent_ids(ids: &[String]) -> Vec<String> {
    ids.iter().filter(|id| is_agent_id(id)).cloned().collect()
}

fn ids_of(questions: &[AgentQuestion]) -> Vec<String> {
    questions
        .iter()
        .map(|question| question.id.clone())
        .collect()
}

/// The questions as the user reads them, each numbered in its ask, with its
/// choices and what the agent assumes without an answer. `dim` mutes a
/// hint.
fn shown(questions: &[AgentQuestion], dim: impl Fn(&str) -> String) -> String {
    let mut lines = Vec::new();
    for question in questions {
        if question.multiple && !question.choices.is_empty() {
            lines.push(format!(
                "{}  {}",
                question.numbered(),
                dim(crate::questions::CHOOSE_ANY)
            ));
        } else {
            lines.push(question.numbered());
        }
        if !question.choices.is_empty() {
            lines.push(format!("   Choices: {}", question.choices.join(" | ")));
        }
        if let Some(default) = &question.default {
            lines.push(format!("   Default: {default}"));
        }
    }
    lines.join("\n")
}

/// Posts run `run`'s kept notes not posted yet, and not held for a call's
/// wait, each through `post` as a workflow note for that run alone under
/// the kept note's own id, and keeps which note carries each. Returns, when
/// one couldn't be posted, the sentence that says so. It stays kept, and
/// Arko posts it again after the next turn.
pub(crate) fn post_kept_notes_to(
    feed: &crate::remote::Feed,
    run: Uuid,
    post: impl Fn(
        arko_workflows::notes::Note,
        Uuid,
    ) -> Result<arko_workflows::notes::PostedNote, arko_workflows::WorkflowError>,
) -> Result<(), String> {
    let mut posted_all = Ok(());
    for pending in feed.queued_notes(run) {
        if pending.posted.is_some() {
            continue;
        }
        let note = arko_workflows::notes::Note::new(pending.note.clone())
            .to([crate::agents::MAIN])
            .for_run(run);
        match post(note, pending.id) {
            Ok(posted) => feed.note_posted(pending.id, Some((posted.id, posted.seq))),
            Err(error) => {
                posted_all = Err(format!(
                    "Couldn't pass your answers on ({error}). Arko tries again after the next turn."
                ))
            }
        }
    }
    posted_all
}

impl Harness {
    /// The agent asks. The questions go in the transcript and the answer
    /// panel, and a wait for the answer is kept. A wait for questions the
    /// user answered already (as the ask was on its way, or before a
    /// resumed task took its wait up again) gets [`WAIT_ANSWERED`] at once,
    /// and their note follows. When the agent has read that note already
    /// (a runtime that waits only once the turn that asked ends), the wait
    /// is told so instead, or, with questions still open, waits for those.
    pub(crate) fn question_asked(&mut self, mut question: Question) {
        let plain = question.plain();
        if question.answer.as_ref().is_some_and(Answering::is_woken) {
            question.answer = None;
        }
        let mut asked = question.asked;
        if plain {
            for question in &mut asked {
                question.id = crate::questions::plain_id();
            }
        }
        let waits = question.answer.is_some();
        let run = question.run;
        let item = self.feed.ask(run, &asked, waits);
        let out = &self.output;
        out.echo(&out.bold("  ? Arko asks"));
        let questions: Vec<AgentQuestion> = self
            .feed
            .card_questions(item)
            .into_iter()
            .filter(|known| asked.iter().any(|asked| asked.id == known.id))
            .collect();
        for line in shown(&questions, |text| out.dim(text)).trim().lines() {
            out.echo(&format!("    {line}"));
        }
        out.echo(&out.dim(if waits {
            "  (Type your answer and press Enter.)"
        } else {
            "  (Arko goes on meanwhile. Answer when you're ready.)"
        }));
        let Some(answer) = question.answer else {
            return;
        };
        // (A wait whose answer can no longer come ends.)
        self.waiting.retain(|waiting| !waiting.answer.is_closed());
        let ids: Vec<String> = asked.iter().map(|asked| asked.id.clone()).collect();
        if answer.is_woken() {
            if !plain {
                self.feed.questions_unwaited(&ids);
            }
            return;
        }
        if !plain {
            let open = ids_of(&self.feed.open_questions_of(run));
            let (open, settled): (Vec<String>, Vec<String>) =
                ids.iter().cloned().partition(|id| open.contains(id));
            if !settled.is_empty() {
                if self.note_unread(run, &settled) {
                    if answer.claim_answer() {
                        self.answer_early(answer, run, &settled);
                    }
                    if !open.is_empty() {
                        self.feed.questions_unwaited(&open);
                    }
                } else if open.is_empty() {
                    if answer.claim_answer() {
                        answer.send(crate::questions::wait_answered_earlier(&settled));
                    }
                } else {
                    answer.mark_registered();
                    self.waiting.push(Waiting {
                        run,
                        ids: open,
                        answer,
                    });
                }
                return;
            }
        }
        answer.mark_registered();
        self.waiting.push(Waiting { run, ids, answer });
    }

    /// Answers `wait`, claimed for `pending`'s questions, with their note.
    /// A call's wait (code that asked) gets the note itself, held for it
    /// until it takes it, after which it goes to the agent no other way. A
    /// call stopped first lets it go, and it goes as a note after all. Any
    /// other wait gets [`WAIT_ANSWERED`] once the note is posted. Returns
    /// why a note couldn't be posted, if one couldn't, and whether a wait
    /// took the answer.
    fn deliver(&self, wait: Option<Answering>, pending: &Pending) -> (Option<String>, bool) {
        match wait {
            Some(wait) if wait.in_call() => {
                let took = self.hand(wait, &[pending.id], pending.note.clone());
                (self.post_kept_notes(pending.run).err(), took)
            }
            Some(wait) => {
                let not_posted = self.post_kept_notes(pending.run).err();
                (not_posted, wait.send(WAIT_ANSWERED.to_string()))
            }
            None => (self.post_kept_notes(pending.run).err(), false),
        }
    }

    /// Answers `answer`, a wait claimed for questions `settled` of run `run`
    /// that were answered before it came, with their note the agent hasn't
    /// read. A call's wait gets the note itself, also one posted already,
    /// which the agent then reads too. Any other gets [`WAIT_ANSWERED`].
    fn answer_early(&self, answer: Answering, run: Uuid, settled: &[String]) {
        if !answer.in_call() {
            self.post_kept_notes_or_say(run);
            answer.send(WAIT_ANSWERED.to_string());
            return;
        }
        // Every note of these questions the agent hasn't read, in order.
        let notes = self.unread_notes(run, settled);
        let unposted: Vec<Uuid> = notes
            .iter()
            .filter(|pending| pending.posted.is_none())
            .map(|pending| pending.id)
            .collect();
        let text = notes
            .iter()
            .map(|pending| pending.note.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.hand(answer, &unposted, text);
        self.post_kept_notes_or_say(run);
    }

    /// Hands `text`, the kept notes `ids`, to a call's wait `wait`, which
    /// holds them until it has the text (and the agent then gets them no
    /// other way) or lets them go (and they're posted). Returns whether the
    /// wait took the text.
    fn hand(&self, wait: Answering, ids: &[Uuid], text: String) -> bool {
        for id in ids {
            self.feed.hold_note(*id);
        }
        let let_go = |ids: &[Uuid]| {
            for id in ids {
                self.feed.release_note(*id);
            }
        };
        if !wait.hold_notes(ids) {
            let_go(ids);
            return false;
        }
        let claim = wait.claim();
        let took = wait.send(text);
        // (A wait that went first let them go itself.)
        if !took && let Some(claim) = claim {
            let_go(&claim.take_held());
        }
        took
    }

    /// Claims the live wait for any of `pending`'s questions before posting
    /// its answer note, so posting the note can't race with `context_arrived`.
    fn claim_agent_wait(&mut self, pending: &Pending) -> Option<Answering> {
        while let Some(at) = self.waiting.iter().position(|waiting| {
            !waiting.plain()
                && waiting.run == pending.run
                && waiting.ids.iter().any(|id| pending.ids.contains(id))
        }) {
            let waiting = self.waiting.remove(at);
            if waiting.answer.claim_answer() {
                return Some(waiting.answer);
            }
        }
        None
    }

    /// Posts run `run`'s kept notes not posted yet, each as a workflow note
    /// for that run alone under the kept note's own id, and keeps which note
    /// carries each. A note the workflow has already, posted before Arko
    /// could record it, is found by that id instead of posted again.
    ///
    /// Returns, when one couldn't be posted, the sentence that says so. It
    /// stays kept, and Arko posts it again after the next turn.
    pub(crate) fn post_kept_notes(&self, run: Uuid) -> Result<(), String> {
        let Some(workflow) = self.workflow.as_ref() else {
            return Ok(());
        };
        post_kept_notes_to(&self.feed, run, |note, id| {
            self.post_users_note(workflow, Some(id), note)
        })
    }

    /// [`post_kept_notes`](Self::post_kept_notes), telling the user when
    /// one couldn't be posted.
    pub(crate) fn post_kept_notes_or_say(&self, run: Uuid) {
        if let Err(why) = self.post_kept_notes(run) {
            self.say(Level::Error, &why);
        }
    }

    /// What of a send didn't go, as its verdict says it when a client waits
    /// for one, meaning the questions `dropped` and why its note `not_posted`. A send
    /// without one tells the user why in the transcript instead.
    pub(crate) fn partly(
        &self,
        reply: &SendReply,
        dropped: Vec<String>,
        not_posted: Option<String>,
    ) -> Option<Partial> {
        let words = match (not_posted, reply.tracked()) {
            (Some(why), false) => {
                self.say(Level::Error, &why);
                None
            }
            (words, _) => words,
        };
        (!dropped.is_empty() || words.is_some()).then_some(Partial { dropped, words })
    }

    /// Gives the waits Arko asked among `answered` (questions without ids)
    /// the words `words` gives.
    fn answer_plain_waits(&mut self, answered: &[String], words: impl Fn(&str) -> String) -> bool {
        let mut any = false;
        let mut kept = Vec::new();
        for waiting in std::mem::take(&mut self.waiting) {
            match waiting.ids.iter().find(|id| answered.contains(id)) {
                Some(id) if waiting.plain() => {
                    waiting.answer.send(words(id));
                    any = true;
                }
                _ => kept.push(waiting),
            }
        }
        self.waiting = kept;
        any
    }

    /// The user's answers from an answer panel, to the current
    /// conversation's questions. Those that are open now are answered, and
    /// the others dropped. Answers too long to send settle nothing, and the
    /// user is told. Returns the note kept for the agent (`None` when
    /// nothing was open). They went once their questions were settled,
    /// which `reply` says.
    pub(crate) fn answer_questions(
        &mut self,
        answers: Answers,
        reply: &mut SendReply,
    ) -> Option<String> {
        let run = self.feed.questions_conversation();
        if let Some(run) = run
            && let Some(refusal) =
                crate::questions::answers_refusal(&self.feed.open_questions_of(run), &answers)
        {
            if !reply.refuse(RefusalKind::TooLong, &refusal) {
                self.say(Level::Warn, &refusal);
            }
            return None;
        }
        // One answer for each question, the first filled in.
        let mut given: Vec<QuestionAnswer> = Vec::new();
        for answer in answers.answers {
            if !answer.answer.is_empty() && !given.iter().any(|known| known.id == answer.id) {
                given.push(answer);
            }
        }
        let ids: Vec<String> = given.iter().map(|given| given.id.clone()).collect();
        let answer_of = |id: &str| {
            given
                .iter()
                .find(|given| given.id == id)
                .map(|given| &given.answer)
        };
        let (settled, pending) = self.feed.settle_noting(
            run,
            &ids,
            |question| QuestionState::Answered {
                answer: answer_of(&question.id)
                    .map(|answer| answer.words(None))
                    .unwrap_or_default(),
            },
            |settled, open| crate::questions::answers_note(settled, open, &given),
        );
        if settled.is_empty() && pending.is_none() {
            const WORDS: &str = "Those questions are no longer open.";
            if !reply.refuse(RefusalKind::NotOpen, WORDS) {
                self.feed.notice(Level::Warn, WORDS);
            }
            return None;
        }
        self.user_present();
        self.output.echo(&self.output.dim("  ✎ answered"));
        self.answer_plain_waits(&ids_of(&settled), |id| {
            answer_of(id)
                .map(|answer| answer.words(None))
                .unwrap_or_default()
        });
        let wait = pending
            .as_ref()
            .and_then(|pending| self.claim_agent_wait(pending));
        // They went once settled and kept for the agent, whether or not
        // their note could be posted now.
        let not_posted = pending
            .as_ref()
            .and_then(|pending| self.deliver(wait, pending).0);
        let partial = self.partly(reply, dropped(&ids, &settled), not_posted);
        reply.accept_partly(Delivery::Answer, None, partial);
        Some(pending?.note)
    }

    /// The user dismisses the current conversation's questions `ids` ("Not
    /// now"). Returns the note kept for the agent. They went once the
    /// questions were settled, which `reply` says.
    pub(crate) fn dismiss_questions(
        &mut self,
        ids: Vec<String>,
        reply: &mut SendReply,
    ) -> Option<String> {
        let run = self.feed.questions_conversation();
        let (settled, pending) = self.feed.settle_noting(
            run,
            &ids,
            |_| QuestionState::Dismissed,
            |settled, _| {
                let told = agent_ids(&ids_of(settled));
                (!told.is_empty()).then(|| (told.clone(), notes::dismissed_note(&told)))
            },
        );
        if settled.is_empty() {
            reply.refuse(RefusalKind::NotOpen, "Those questions are no longer open.");
            return None;
        }
        self.user_present();
        self.answer_plain_waits(&ids_of(&settled), |_| String::new());
        let wait = pending
            .as_ref()
            .and_then(|pending| self.claim_agent_wait(pending));
        let not_posted = pending
            .as_ref()
            .and_then(|pending| self.deliver(wait, pending).0);
        let partial = self.partly(reply, dropped(&ids, &settled), not_posted);
        reply.accept_partly(Delivery::Answer, None, partial);
        Some(pending?.note)
    }

    /// A message the user sends (to start a turn, or as a note) with the
    /// questions `attached`, those it answers (the "Replying to" chip, or the
    /// questions waited for at the line prompt). They are no longer open,
    /// and the message as the agent reads it ("(This message answers q3.)"
    /// before it) is kept and posted as their note, which is how it reaches
    /// the agent. A message without any answers nothing. Returns what it
    /// did, and whether that note could be posted now.
    pub(crate) fn reply_text(&mut self, text: &str, attached: &[String]) -> Replied {
        let run = self.feed.questions_conversation();
        let (settled, pending) = if attached.is_empty() {
            (Vec::new(), None)
        } else {
            self.feed.settle_noting(
                run,
                attached,
                |_| QuestionState::AnsweredInMessage,
                |settled, open| crate::questions::message_note(settled, open, text),
            )
        };
        let answered = ids_of(&settled);
        let answered_wait = self.answer_plain_waits(&answered, |_| text.trim().to_string());
        let Some(pending) = pending else {
            if answered_wait {
                return Replied::Answered { not_posted: None };
            }
            let still = agent_ids(&ids_of(&self.feed.open_questions()));
            return Replied::Plain {
                text: notes::still_open(text, &still),
                settled: !settled.is_empty(),
            };
        };
        let wait = self.claim_agent_wait(&pending);
        let (not_posted, took) = self.deliver(wait, &pending);
        if took {
            return Replied::Answered { not_posted };
        }
        Replied::Noted {
            text: pending.note,
            not_posted,
        }
    }

    /// The questions a line typed now answers. At the line prompt, which has
    /// no answer panel and asks for the answer as the next line, those the
    /// agent waits for in the current conversation. Elsewhere none, since a
    /// message answers only the questions the user sent it with.
    pub(crate) fn line_answers(&self) -> Vec<String> {
        if !self.output.at_line_prompt() {
            return Vec::new();
        }
        let run = self.feed.questions_conversation();
        self.waiting
            .iter()
            .filter(|waiting| !waiting.answer.is_closed() && Some(waiting.run) == run)
            .flat_map(|waiting| waiting.ids.clone())
            .collect()
    }

    /// Why the user's message `text` can't be sent as the answer to the
    /// questions `attached` ([`reply_text`](Self::reply_text)), or `None`.
    /// Checked before anything is settled, so they stay open.
    pub(crate) fn reply_refused(&self, text: &str, attached: &[String]) -> Option<String> {
        let run = self.feed.questions_conversation()?;
        crate::questions::reply_refusal(&self.feed.open_questions_of(run), attached, text)
    }

    /// The user sent the agent a message that answers none of its
    /// questions, and it went as a note, which the run reads at its next
    /// step. A run that waits for an answer takes no step until the wait
    /// ends, so the current conversation's waits for the agent's questions
    /// end now with [`WAIT_MESSAGE`], and the note follows. The questions
    /// stay open, no longer waited for, and their answers reach the agent
    /// as a note. (A wait for a question Arko asks, without ids, takes its
    /// answer from the answer panel.)
    pub(crate) fn wake_waits(&mut self) {
        let run = self.feed.questions_conversation();
        let (woken, kept): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|waiting| !waiting.plain() && Some(waiting.run) == run);
        self.waiting = kept;
        for waiting in woken {
            if waiting.answer.claim_answer() {
                waiting.answer.send(WAIT_MESSAGE.to_string());
            }
            self.feed.questions_unwaited(&waiting.ids);
        }
    }

    /// The open questions of the card `item`, which an answer to it from
    /// the old web page (`/api/answer`) answers, or `None` when it has none
    /// open any more.
    pub(crate) fn card_answered(&self, item: u64) -> Option<Vec<String>> {
        let open: Vec<String> = self
            .feed
            .card_questions(item)
            .into_iter()
            .filter(|question| question.state.is_open())
            .map(|question| question.id)
            .collect();
        (!open.is_empty()).then_some(open)
    }

    /// After a turn, the waits that can no longer be answered end. A
    /// question Arko asked (without ids) is closed. The agent's questions
    /// stay open, and a resumed task asks again.
    pub(crate) fn end_lost_wait(&mut self) {
        let (lost, kept): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|waiting| waiting.answer.is_closed());
        self.waiting = kept;
        for waiting in lost {
            if waiting.plain() {
                self.feed
                    .settle_questions(Some(waiting.run), &waiting.ids, |_| QuestionState::Closed {
                        why: None,
                    });
            } else {
                self.feed.questions_unwaited(&waiting.ids);
            }
        }
    }

    /// A note kept for the agent while no turn runs. An idle conversation
    /// starts a turn for it, as a worker's report does. A stopped one gets it
    /// when it goes on.
    pub(crate) async fn deliver_answers(&mut self, input: &mut Inputs) -> News {
        if !matches!(self.conversation, Conversation::Answered(_)) {
            self.say(
                Level::Info,
                "  (your answers reach the agent with your next message)",
            );
            return News::Waiting;
        }
        match self.turn(Prompt::Answers, input).await {
            TurnEnd::Answered => News::Done,
            TurnEnd::Exit => News::Exit,
            TurnEnd::Stopped => News::Stopped,
            TurnEnd::Failed => News::Failed,
        }
    }

    /// Whether a kept note about any of the questions `ids` hasn't reached
    /// run `run` yet, posted or not. A note kept before notes named their
    /// questions counts for every question.
    fn note_unread(&self, run: Uuid, ids: &[String]) -> bool {
        !self.unread_notes(run, ids).is_empty()
    }

    /// The kept notes of run `run` about any of `ids` (or about none) that
    /// the run hasn't been given, oldest first.
    fn unread_notes(&self, run: Uuid, ids: &[String]) -> Vec<Pending> {
        let given = self
            .workflow
            .as_ref()
            .map_or(0, |workflow| workflow.notes_given(run));
        self.feed
            .queued_notes(run)
            .into_iter()
            .filter(|pending| {
                (pending.ids.is_empty() || pending.ids.iter().any(|id| ids.contains(id)))
                    && pending.posted.is_none_or(|(_, seq)| seq > given)
            })
            .collect()
    }

    /// Whether run `run` has a kept note posted that it hasn't been given
    /// yet (its last turn ended first), and a turn for it delivers it.
    pub(crate) fn notes_waiting(&self, run: Uuid) -> bool {
        let Some(workflow) = self.workflow.as_ref() else {
            return false;
        };
        let given = workflow.notes_given(run);
        self.feed
            .queued_notes(run)
            .iter()
            .any(|pending| pending.posted.is_some_and(|(_, seq)| seq > given))
    }

    /// The kept notes that reached their runs leave, meaning those the workflow
    /// counts as given (by number, in its own saved state). Those not
    /// posted yet are posted, and so are those whose note the workflow no
    /// longer has (Arko stopped before the workflow saved it).
    pub(crate) fn settle_answer_notes(&self) {
        let Some(workflow) = self.workflow.as_ref() else {
            return;
        };
        let kept = self.feed.kept_notes();
        if kept.is_empty() {
            return;
        }
        let notes: Vec<Uuid> = workflow.notes().iter().map(|posted| posted.id).collect();
        let mut reached = Vec::new();
        let mut runs = Vec::new();
        for pending in kept {
            match pending.posted {
                Some((_, seq)) if workflow.notes_given(pending.run) >= seq => {
                    reached.push(pending.id);
                }
                Some((note, _)) if !notes.contains(&note) => {
                    self.feed.note_posted(pending.id, None);
                    runs.push(pending.run);
                }
                Some(_) => {}
                None => runs.push(pending.run),
            }
        }
        if !reached.is_empty() {
            self.feed.ack_notes(&reached);
        }
        runs.dedup();
        for run in runs {
            self.post_kept_notes_or_say(run);
        }
    }

    /// The user's answer to the approval tray's requests (see
    /// [`crate::approvals`]). Words too long to send settle nothing, and the
    /// user is told. Words typed in the message box show as the user's
    /// (`source` says where), unless a command gave them.
    pub(crate) fn answer_approvals(
        &mut self,
        answers: crate::approvals::ApprovalAnswers,
        source: Option<Source>,
        reply: &mut SendReply,
    ) {
        if let Some(refusal) = answers
            .words
            .as_deref()
            .and_then(crate::approvals::approval_words_refusal)
        {
            if !reply.refuse(RefusalKind::TooLong, &refusal) {
                self.say(Level::Warn, &refusal);
            }
            return;
        }
        let answered = self.feed.answer_approvals(&answers);
        if answered.is_empty() {
            const WORDS: &str = "Those approvals are no longer open.";
            if !reply.refuse(RefusalKind::NotOpen, WORDS) {
                self.feed.notice(Level::Warn, WORDS);
            }
            return;
        }
        self.user_present();
        let item = match source {
            Some(source) => answers
                .words
                .as_deref()
                .map(str::trim)
                .filter(|words| !words.is_empty())
                .map(|words| self.feed.user(words, source, Delivery::Answer)),
            None => None,
        };
        let named: Vec<String> = answers
            .choices
            .iter()
            .map(|choice| choice.id.clone())
            .filter(|id| !answered.iter().any(|request| &request.id == id))
            .collect();
        reply.accept_partly(
            Delivery::Answer,
            item,
            (!named.is_empty()).then_some(Partial {
                dropped: named,
                words: None,
            }),
        );
        let approved = answered
            .iter()
            .filter(|request| {
                answers
                    .choices
                    .iter()
                    .any(|choice| choice.id == request.id && choice.approve)
            })
            .count();
        let rejected = answered.len() - approved;
        let decided = match (approved, rejected) {
            (_, 0) => "approved".to_string(),
            (0, _) => "rejected".to_string(),
            (approved, rejected) => format!("approved {approved}, rejected {rejected}"),
        };
        self.output
            .echo(&self.output.dim(&format!("  ✎ {decided}")));
    }

    /// `/approve` or `/reject` (`approve`) with `argument`, which answers the
    /// approval tray's requests at the line prompt (see
    /// [`approvals::command_answers`](crate::approvals::command_answers)).
    pub(crate) fn approve_command(&mut self, approve: bool, argument: &str) {
        match crate::approvals::command_answers(&self.feed.approvals(), approve, argument) {
            Ok(answers) => self.answer_approvals(answers, None, &mut SendReply::default()),
            Err(why) => self.say(Level::Warn, &why),
        }
    }

    /// The questions of the conversation `run` are the ones shown. Its
    /// task's own record of the questions it asked brings back those the
    /// session lost.
    pub(crate) fn show_questions_of(&self, run: Option<Uuid>) {
        self.feed.questions_run(run);
        let (Some(run), Some(task)) = (run, self.conversation_task()) else {
            return;
        };
        if task.id != run {
            return;
        }
        self.feed.questions_found(run, &task.questions.open);
    }
}

/// What of `ids` the user answered isn't among the questions `settled`, for
/// a verdict's part that didn't go.
fn dropped(ids: &[String], settled: &[crate::questions::AgentQuestion]) -> Vec<String> {
    ids.iter()
        .filter(|id| !settled.iter().any(|question| &question.id == *id))
        .cloned()
        .collect()
}
