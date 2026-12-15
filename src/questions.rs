//! The main agent's questions to the user (`ask_user`), as front ends show
//! them, and what the user does with them.
//!
//! The agent waits for the answer unless it passes `wait: false` to do
//! work no answer could change. Each question has an id that is unique in
//! its session (`q1`, `q2`, ...), for the agent and the API. The user never
//! sees it. A front end numbers the questions of each ask from 1 ([`AgentQuestion::number`]), and a lone
//! question gets no number. The session keeps the questions with what
//! became of them ([`QuestionState`]) in its folder, so open questions
//! survive a resume. [`Reading::questions`](crate::remote::Reading::questions)
//! has the open ones of the current conversation, and the ask's feed item
//! ([`Kind::Question`](crate::remote::Kind::Question)) has all of its
//! questions in [`Item::questions`](crate::remote::Item::questions), updated
//! as they change.
//!
//! The user answers in the answer panel ([`Input::AnswerQuestions`](crate::Input::AnswerQuestions)),
//! dismisses with "Not now" ([`Input::DismissQuestions`](crate::Input::DismissQuestions)),
//! or answers in a message they send with the questions attached
//! ([`Message::answers`](crate::Message::answers)). Each reaches the agent as
//! a note, which starts a turn when it is idle, as a worker's report does.
//! The agent settles or withdraws a question itself with `close_questions`.
//!
//! What a tool asks the user to approve waits in the approval tray instead
//! ([`crate::approvals`]).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use arko_agents::questions::{Answer, Answers, AskedQuestion, QuestionAnswer};

/// What became of a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QuestionState {
    /// It waits for the user.
    Open,
    /// The user answered it in the answer panel, in these words
    /// (`"Spaces"`, `"You decide"`, `"Save"`).
    Answered { answer: String },
    /// The user answered it in a message they sent with it attached.
    AnsweredInMessage,
    /// The agent settled or withdrew it (`close_questions`), and why, in its
    /// words.
    Closed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    /// The user dismissed it ("Not now"), and the agent goes on with its
    /// default.
    Dismissed,
}

impl QuestionState {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open)
    }
}

/// One of the main agent's questions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AgentQuestion {
    /// Its id in the session, such as `q3`, for the agent and the API. Front
    /// ends show [`number`](Self::number) instead.
    pub id: String,
    /// The question, with why it matters.
    pub question: String,
    /// Suggested answers (at most six), shown as chips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// The user may pick several of the choices.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiple: bool,
    /// What the agent assumes without an answer, which "You decide" means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(flatten)]
    pub state: QuestionState,
    /// The agent waits for the answer (it didn't pass `wait: false`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits: bool,
    /// The feed item of the ask it came in, its question card (0 when the
    /// feed doesn't have it).
    #[serde(default)]
    pub item: u64,
    /// Its number among its ask's questions (1, 2, 3), which the user sees,
    /// or `None` when the ask has one question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

// The words every front end shows, in the protocol the web page compiles too.
pub use crate::remote::protocol::CHOOSE_ANY;

impl AgentQuestion {
    pub(crate) fn of(asked: &AskedQuestion, waits: bool, item: u64) -> Self {
        Self {
            id: asked.id.clone(),
            question: asked.question.question.clone(),
            choices: asked.question.choices.clone(),
            multiple: asked.question.multiple,
            default: asked.question.default.clone(),
            state: QuestionState::Open,
            waits,
            item,
            number: None,
        }
    }

    /// A question known only by its text, which a resumed session's card
    /// numbers.
    pub(crate) fn placeholder(question: &str) -> Self {
        Self::of(
            &AskedQuestion {
                id: String::new(),
                question: arko_agents::questions::Question {
                    question: question.trim().to_string(),
                    ..Default::default()
                },
            },
            false,
            0,
        )
    }

    /// The question as the agent asked it.
    pub fn asked(&self) -> AskedQuestion {
        AskedQuestion {
            id: self.id.clone(),
            question: arko_agents::questions::Question {
                question: self.question.clone(),
                choices: self.choices.clone(),
                multiple: self.multiple,
                default: self.default.clone(),
            },
        }
    }

    /// The question as the user reads it in a line, with its number in its
    /// ask ("2. Which branch?") when it has one.
    pub fn numbered(&self) -> String {
        let question = self.question.trim().to_string();
        match self.number {
            Some(number) => format!("{number}. {question}"),
            None => question,
        }
    }
}

/// The text a question card shows while its questions are open ("Arko
/// asked 2 questions"), which stays as the heading of their record.
pub fn card_line(questions: &[AgentQuestion]) -> String {
    let count = questions.len().max(1);
    if count == 1 {
        "Arko asked a question".to_string()
    } else {
        format!("Arko asked {count} questions")
    }
}

/// The id a question Arko asks for the agent (one its runtime asks without
/// ids) is asked under. Arko gives each its own id, `x` and eight hex
/// digits.
pub(crate) const PLAIN_ID: &str = "x";

/// Whether `id` is one the agent's `ask_user` gave (`q3`), not one of
/// Arko's own questions.
pub fn is_agent_id(id: &str) -> bool {
    is_id(id)
}

/// A new id for one of Arko's own questions.
pub(crate) fn plain_id() -> String {
    format!("{PLAIN_ID}{}", &Uuid::new_v4().simple().to_string()[..8])
}

/// The file in a session's folder that keeps its questions.
pub(crate) const FILE: &str = "questions.json";

/// The longest note that can carry the user's answers to the agent, in
/// bytes, meaning what a workflow note takes.
pub const MAX_ANSWER_NOTE_BYTES: usize = arko_workflows::notes::MAX_NOTE_BYTES;

fn agent_ids_of(questions: &[AgentQuestion]) -> Vec<String> {
    questions
        .iter()
        .filter(|question| is_agent_id(&question.id))
        .map(|question| question.id.clone())
        .collect()
}

/// The note that gives the agent the user's answers `given` to those of its
/// questions among `settled` (the agent's of `open` stay open), meaning the ids it
/// is about and the note. `None` when it answers none of the agent's
/// questions (only Arko's own).
pub(crate) fn answers_note(
    settled: &[AgentQuestion],
    open: &[AgentQuestion],
    given: &[QuestionAnswer],
) -> Option<(Vec<String>, String)> {
    let agent: Vec<QuestionAnswer> = given
        .iter()
        .filter(|given| is_agent_id(&given.id) && settled.iter().any(|q| q.id == given.id))
        .cloned()
        .collect();
    if agent.is_empty() {
        return None;
    }
    let asked: Vec<AskedQuestion> = settled.iter().map(AgentQuestion::asked).collect();
    let ids = agent.iter().map(|given| given.id.clone()).collect();
    let answers = Answers { answers: agent };
    let note = arko_agents::questions::answer_note(&asked, &answers, &agent_ids_of(open));
    Some((ids, note))
}

/// The note that gives the agent the user's message `text` as the answer to
/// those of its questions among `settled` (the agent's of `open` stay
/// open), meaning the ids it is about and the note. `None` when it answers none of
/// the agent's questions.
pub(crate) fn message_note(
    settled: &[AgentQuestion],
    open: &[AgentQuestion],
    text: &str,
) -> Option<(Vec<String>, String)> {
    let agent = agent_ids_of(settled);
    if agent.is_empty() {
        return None;
    }
    let labelled = arko_agents::questions::message_answers(&agent, text);
    let note = arko_agents::questions::still_open(&labelled, &agent_ids_of(open));
    Some((agent, note))
}

/// How many KB of their own words the user may send when `note`, which
/// holds `words` bytes of them, is too long for a note. `None` when it fits.
fn room_for(note: &str, words: usize) -> Option<usize> {
    let bytes = note.trim().len();
    (bytes > MAX_ANSWER_NOTE_BYTES).then(|| {
        let rest = bytes.saturating_sub(words);
        (MAX_ANSWER_NOTE_BYTES.saturating_sub(rest) / 1024).max(1)
    })
}

/// Why the answers `answers` to the open questions `open` can't be sent, as
/// the user reads it, or `None` when they can, namely that the note that would carry
/// them is too long. Checked before anything is settled, so the questions
/// stay open and the answers can be shortened.
pub fn answers_refusal(open: &[AgentQuestion], answers: &Answers) -> Option<String> {
    // As they are taken, the first filled in for each question.
    let mut given: Vec<QuestionAnswer> = Vec::new();
    for answer in &answers.answers {
        if !answer.answer.is_empty() && !given.iter().any(|known| known.id == answer.id) {
            given.push(answer.clone());
        }
    }
    let (settled, rest): (Vec<AgentQuestion>, Vec<AgentQuestion>) = open
        .iter()
        .cloned()
        .partition(|question| given.iter().any(|given| given.id == question.id));
    let words = |given: &QuestionAnswer| given.answer.words(None).len();
    let room = {
        let (_, note) = answers_note(&settled, &rest, &given)?;
        let taken = given
            .iter()
            .filter(|given| settled.iter().any(|question| question.id == given.id));
        room_for(&note, taken.map(words).sum())
    }?;
    Some(if given.len() == 1 {
        format!("Your answer is too long to send. Shorten it to {room} KB.")
    } else {
        format!("Your answers are too long to send. Shorten them to {room} KB.")
    })
}

/// Why the user's message `text` can't be sent as the answer to the
/// questions `ids` (those of `open` it answers), as the user reads it, or
/// `None` when it can. Checked before anything is settled.
pub fn reply_refusal(open: &[AgentQuestion], ids: &[String], text: &str) -> Option<String> {
    let (settled, rest): (Vec<AgentQuestion>, Vec<AgentQuestion>) = open
        .iter()
        .cloned()
        .partition(|question| ids.contains(&question.id));
    let (_, note) = message_note(&settled, &rest, text)?;
    let room = room_for(&note, text.trim().len())?;
    Some(format!(
        "Your message is too long to send as an answer. Shorten it to {room} KB."
    ))
}

/// A question with the conversation (the main agent's run) it belongs to,
/// and the ask (its card) it came in, which outlasts the process's feed
/// items.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    run: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<Uuid>,
    #[serde(flatten)]
    question: AgentQuestion,
}

/// A note about run `run`'s questions `ids` for its agent (answers, a
/// dismissal, a message that answers them), kept until the run has been
/// given it. It travels as one workflow note for that run alone, which the
/// workflow numbers and counts as given, in its own saved state, once the
/// run takes it at a turn boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pending {
    /// Its own id, which no other delivery has.
    #[serde(default = "Uuid::new_v4")]
    pub(crate) id: Uuid,
    pub(crate) run: Uuid,
    #[serde(default)]
    pub(crate) ids: Vec<String>,
    pub(crate) note: String,
    /// The workflow note that carries it, once posted, meaning its id and number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) posted: Option<(Uuid, u64)>,
}

/// What the agent's wait for its questions reads once the user answered
/// or dismissed them. What they said comes as the note for its run, so it
/// reaches the agent once, however the wait ends.
pub(crate) const WAIT_ANSWERED: &str =
    "The user replied to your questions. What they said is in the note that follows.";

/// What the agent's wait for its questions reads when the user sent it a
/// message without answering them. The message comes as a note, as any
/// message to a working agent does, and the questions stay open.
pub(crate) const WAIT_MESSAGE: &str = "The user sent you a message instead of answering, and your questions stay open. What they said is in the note that follows.";

/// What the agent's wait for its questions reads when another waking update
/// (such as a worker's report or a background job) arrives while it waits,
/// and the questions stay open.
pub(crate) const WAIT_UPDATE: &str = "An update arrived while you waited, and your questions stay open. What arrived is in the update that follows.";

/// How a wait's reply ends when the user's answer reached the agent before
/// the wait came, in a note it read while the turn that asked went on.
pub(crate) const READ_ALREADY: &str = "in a note you've already read. There's nothing new.";

/// What the agent's wait for the questions `ids` reads when their note has
/// reached it already. Nothing follows.
pub(crate) fn wait_answered_earlier(ids: &[String]) -> String {
    format!(
        "The user's reply to {} reached you earlier, {READ_ALREADY}",
        arko_agents::questions::id_list(ids)
    )
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    questions: Vec<Entry>,
    /// The highest question number the session has given out. (A file
    /// written before it was kept has none.)
    #[serde(default)]
    last: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<Pending>,
}

/// The session's questions, the conversation whose are shown, the notes
/// about them the agent hasn't read, and where they are kept.
#[derive(Debug, Default)]
pub(crate) struct Book {
    entries: Vec<Entry>,
    /// The current conversation's run.
    run: Option<Uuid>,
    path: Option<PathBuf>,
    /// The highest question number seen, so a conversation's next questions
    /// are numbered after it.
    last: u32,
    pending: Vec<Pending>,
    /// The agent's closings of questions not asked yet here (its ask is on
    /// its way), by run and id.
    closed_early: Vec<(Uuid, String, QuestionState)>,
    /// The file said how many numbers it gave out.
    counted: bool,
    /// The kept notes a call's wait (code that asked) holds, which no one
    /// posts until it takes them or lets them go. Never saved, so a note a
    /// crash left held is posted as the session opens.
    held: std::collections::HashSet<Uuid>,
}

/// How many settled questions of other conversations a session keeps.
const KEPT: usize = 500;

impl Book {
    /// Keeps the questions in `path` from now on, and reads those it has.
    pub(crate) fn keep_in(&mut self, path: PathBuf) {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(saved) = serde_json::from_str::<Saved>(&text)
        {
            for entry in saved.questions {
                if !self
                    .entries
                    .iter()
                    .any(|known| known.run == entry.run && known.question.id == entry.question.id)
                {
                    let mut entry = entry;
                    // Feed items are numbered anew in each process.
                    entry.question.item = 0;
                    self.last = self.last.max(number_of(&entry.question.id));
                    self.entries.push(entry);
                }
            }
            self.counted = saved.last.is_some();
            self.last = self.last.max(saved.last.unwrap_or_default());
            for pending in saved.pending {
                if !self.pending.iter().any(|known| known.id == pending.id) {
                    self.pending.push(pending);
                }
            }
        }
        // A question Arko asked open in the file (an approval of an earlier
        // version's, a question without ids) waited in a process that is
        // gone, so its tool, run again, asks anew.
        for entry in &mut self.entries {
            if !is_agent_id(&entry.question.id) && entry.question.state.is_open() {
                entry.question.state = QuestionState::Closed { why: None };
                entry.question.waits = false;
            }
        }
        self.path = Some(path);
    }

    /// Whether the numbers given out are to be counted from the tasks, meaning the
    /// file is missing, or older than the count it keeps.
    pub(crate) fn needs_count(&self) -> bool {
        !self.counted
    }

    /// The tasks gave out numbers up to `last`.
    pub(crate) fn raise(&mut self, last: u32) {
        self.last = self.last.max(last);
        self.counted = true;
    }

    /// Writes what it keeps to its file.
    pub(crate) fn save(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        // The current conversation's questions stay, and the open ones,
        // and the latest of the others.
        let run = self.run;
        let old = |entry: &Entry| Some(entry.run) != run && !entry.question.state.is_open();
        let settled = self.entries.iter().filter(|entry| old(entry)).count();
        if settled > KEPT {
            let mut drop = settled - KEPT;
            self.entries.retain(|entry| {
                if drop > 0 && old(entry) {
                    drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
        let saved = Saved {
            questions: self.entries.clone(),
            last: Some(self.last),
            pending: self.pending.clone(),
        };
        match serde_json::to_string_pretty(&saved) {
            Ok(text) => {
                if let Err(error) = crate::session::write_whole(path, text.as_bytes()) {
                    log::warn!(
                        "could not save the questions in {}: {error}",
                        path.display()
                    );
                }
            }
            Err(error) => log::warn!("could not save the questions: {error}"),
        }
    }

    pub(crate) fn set_run(&mut self, run: Option<Uuid>) {
        self.run = run;
    }

    pub(crate) fn run(&self) -> Option<Uuid> {
        self.run
    }

    /// The number of the first of `count` questions asked now, and the next
    /// ones are numbered after them. (Saved by the caller before it is
    /// used.)
    pub(crate) fn reserve(&mut self, count: u32) -> u32 {
        let first = self.last + 1;
        self.last += count;
        first
    }

    /// Run `run` asked `asked`, which have no card yet. Those known already
    /// stay as they are. The agent waits for them once its wait comes
    /// ([`ask`](Self::ask) with `waits`), which in Claude Code is only when
    /// the turn that asked ends.
    pub(crate) fn register(&mut self, run: Uuid, asked: &[AskedQuestion]) {
        let new: Vec<AgentQuestion> = asked
            .iter()
            .filter(|asked| !self.knows(run, &asked.id))
            .map(|asked| AgentQuestion::of(asked, false, 0))
            .collect();
        self.ask(run, new, None);
    }

    /// Run `run`'s questions among `ids` that have no card yet.
    pub(crate) fn without_card(&self, run: Uuid, ids: &[String]) -> Vec<AgentQuestion> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.run == run && entry.question.item == 0 && ids.contains(&entry.question.id)
            })
            .map(|entry| entry.question.clone())
            .collect()
    }

    /// The card all of `asked`, run `run`'s questions, have already.
    pub(crate) fn card_of(&self, run: Uuid, asked: &[AskedQuestion]) -> Option<u64> {
        let mut items = asked.iter().map(|asked| {
            self.entries
                .iter()
                .find(|entry| entry.run == run && entry.question.id == asked.id)
                .map_or(0, |entry| entry.question.item)
        });
        let first = items.next().filter(|item| *item != 0)?;
        items.all(|item| item == first).then_some(first)
    }

    /// Run `run` asked `questions` (with their card in `item`, which may
    /// hold some already, and is `card` beyond this process). A question
    /// asked again (a waiting ask, after a resume, or one registered before
    /// its card) keeps its state and gets the card. One the agent closed
    /// before it got here is closed.
    pub(crate) fn ask(&mut self, run: Uuid, questions: Vec<AgentQuestion>, card: Option<Uuid>) {
        for question in questions {
            let id = question.id.clone();
            self.last = self.last.max(number_of(&id));
            match self
                .entries
                .iter_mut()
                .find(|entry| entry.run == run && entry.question.id == id)
            {
                Some(entry) => {
                    entry.question.item = question.item;
                    entry.question.waits = question.waits && entry.question.state.is_open();
                    entry.card = card.or(entry.card);
                }
                None => {
                    let mut question = question;
                    if let Some(at) = self
                        .closed_early
                        .iter()
                        .position(|(early, known, _)| *early == run && *known == id)
                    {
                        question.state = self.closed_early.remove(at).2;
                        question.waits = false;
                    }
                    self.entries.push(Entry {
                        run,
                        card,
                        question,
                    });
                }
            }
        }
    }

    /// Numbers the questions of card `item` (1, 2, 3), or none when it has
    /// one question.
    pub(crate) fn number_card(&mut self, item: u64) {
        let count = self
            .entries
            .iter()
            .filter(|entry| entry.question.item == item)
            .count();
        let mut next = 0;
        for entry in &mut self.entries {
            if entry.question.item == item {
                next += 1;
                entry.question.number = (count > 1).then_some(next);
            }
        }
    }

    /// The questions of the current conversation, in the order asked.
    pub(crate) fn current(&self) -> Vec<AgentQuestion> {
        self.of_run(self.run)
    }

    fn of_run(&self, run: Option<Uuid>) -> Vec<AgentQuestion> {
        self.entries
            .iter()
            .filter(|entry| Some(entry.run) == run)
            .map(|entry| entry.question.clone())
            .collect()
    }

    /// The current conversation's open questions.
    pub(crate) fn open(&self) -> Vec<AgentQuestion> {
        self.open_of(self.run)
    }

    /// Run `run`'s open questions.
    pub(crate) fn open_of(&self, run: Option<Uuid>) -> Vec<AgentQuestion> {
        self.of_run(run)
            .into_iter()
            .filter(|question| question.state.is_open())
            .collect()
    }

    /// Whether run `run` asked a question with this id.
    pub(crate) fn knows(&self, run: Uuid, id: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.run == run && entry.question.id == id)
    }

    /// Whether any of run `run`'s questions in `ids` has already been settled
    /// (answered, dismissed, or closed).
    pub(crate) fn any_settled(&self, run: Uuid, ids: &[String]) -> bool {
        self.entries.iter().any(|entry| {
            entry.run == run && ids.contains(&entry.question.id) && !entry.question.state.is_open()
        })
    }

    /// The questions of card `item`.
    pub(crate) fn of_item(&self, item: u64) -> Vec<AgentQuestion> {
        self.entries
            .iter()
            .filter(|entry| entry.question.item == item && item != 0)
            .map(|entry| entry.question.clone())
            .collect()
    }

    /// The questions of the current conversation (of run `run`, when
    /// given) among `ids` that are open now become `state` (or what `to`
    /// gives each). Returns them as they were, with the cards that changed.
    pub(crate) fn settle(
        &mut self,
        run: Option<Uuid>,
        ids: &[String],
        mut to: impl FnMut(&AgentQuestion) -> QuestionState,
    ) -> (Vec<AgentQuestion>, Vec<u64>) {
        let run = run.or(self.run);
        let mut settled = Vec::new();
        let mut items = Vec::new();
        for entry in &mut self.entries {
            if Some(entry.run) == run
                && entry.question.state.is_open()
                && ids.contains(&entry.question.id)
            {
                settled.push(entry.question.clone());
                entry.question.state = to(&entry.question);
                entry.question.waits = false;
                if entry.question.item != 0 && !items.contains(&entry.question.item) {
                    items.push(entry.question.item);
                }
            }
        }
        (settled, items)
    }

    /// Run `run`'s agent closed the questions `ids`, why it says. Those open
    /// are closed, and those not here yet are once they come. Returns the
    /// cards that changed.
    pub(crate) fn close(&mut self, run: Uuid, ids: &[String], why: Option<String>) -> Vec<u64> {
        let state = QuestionState::Closed { why };
        let (_, items) = self.settle(Some(run), ids, |_| state.clone());
        for id in ids {
            if !self.knows(run, id) {
                self.closed_early.push((run, id.clone(), state.clone()));
            }
        }
        items
    }

    /// The current conversation's questions `ids` are no longer waited on.
    /// Returns their cards.
    pub(crate) fn unwait(&mut self, ids: &[String]) -> Vec<u64> {
        let run = self.run;
        let mut items = Vec::new();
        for entry in &mut self.entries {
            if Some(entry.run) == run && entry.question.waits && ids.contains(&entry.question.id) {
                entry.question.waits = false;
                if !items.contains(&entry.question.item) {
                    items.push(entry.question.item);
                }
            }
        }
        items
    }

    /// Sets the current conversation's question `id` to `state`, whatever
    /// it was. Returns its card.
    pub(crate) fn set_state(&mut self, id: &str, state: QuestionState) -> Option<u64> {
        let run = self.run;
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| Some(entry.run) == run && entry.question.id == id)?;
        entry.question.state = state;
        Some(entry.question.item)
    }

    /// Gives the current conversation's questions of a restored card their
    /// new item, by their ids.
    pub(crate) fn restored(&mut self, ids: &[String], item: u64) -> Vec<AgentQuestion> {
        let run = self.run;
        let mut found = Vec::new();
        for entry in &mut self.entries {
            if Some(entry.run) == run && ids.contains(&entry.question.id) {
                entry.question.item = item;
                found.push(entry.question.clone());
            }
        }
        found
    }

    // ----- the notes the agent hasn't read -----

    /// Keeps `note`, about run `run`'s questions `ids`, until the run has
    /// been given it.
    pub(crate) fn queue(&mut self, run: Uuid, ids: Vec<String>, note: String) -> Pending {
        let pending = Pending {
            id: Uuid::new_v4(),
            run,
            ids,
            note,
            posted: None,
        };
        self.pending.push(pending.clone());
        pending
    }

    /// Run `run`'s kept notes, oldest first.
    pub(crate) fn queued(&self, run: Uuid) -> Vec<Pending> {
        self.pending
            .iter()
            .filter(|pending| pending.run == run && !self.held.contains(&pending.id))
            .cloned()
            .collect()
    }

    /// Every kept note, oldest first.
    pub(crate) fn all_queued(&self) -> Vec<Pending> {
        self.pending
            .iter()
            .filter(|pending| !self.held.contains(&pending.id))
            .cloned()
            .collect()
    }

    /// A call's wait holds the kept note `id`, which no one posts until it
    /// takes it ([`ack`](Self::ack)) or lets it go ([`release`](Self::release)).
    pub(crate) fn hold(&mut self, id: Uuid) {
        self.held.insert(id);
    }

    /// The call's wait let the kept note `id` go, so it goes as a note.
    pub(crate) fn release(&mut self, id: Uuid) {
        self.held.remove(&id);
    }

    /// The kept note `id` travels as the workflow note `note`, numbered
    /// `seq` (or, with `None`, no longer, because it is posted again).
    pub(crate) fn posted(&mut self, id: Uuid, posted: Option<(Uuid, u64)>) {
        if let Some(pending) = self.pending.iter_mut().find(|pending| pending.id == id) {
            pending.posted = posted;
        }
    }

    /// The runs have been given the notes `ids`. Returns whether any was
    /// kept.
    pub(crate) fn ack(&mut self, ids: &[Uuid]) -> bool {
        self.held.retain(|id| !ids.contains(id));
        let before = self.pending.len();
        self.pending.retain(|pending| !ids.contains(&pending.id));
        self.pending.len() != before
    }
}

/// The number of an id such as `q3`, or 0.
fn number_of(id: &str) -> u32 {
    id.strip_prefix('q')
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

/// The ids an `ask_user` call's result names, as "Asked q3 and q4. ..." when
/// it returned at once (or, in Claude Code, when the agent waits), or the
/// questions' lines ("q3 Tabs or spaces?") when the agent waited.
pub(crate) fn ids_in_result(result: &str) -> Vec<String> {
    let result = result.trim();
    if let Some(rest) = result.strip_prefix("Asked ") {
        let first = rest.split('.').next().unwrap_or_default();
        return first
            .split([',', ' '])
            .filter(|word| is_id(word))
            .map(str::to_string)
            .collect();
    }
    result
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|word| is_id(word))
        .map(str::to_string)
        .collect()
}

/// Whether an `ask_user` call's result says it returned at once, without
/// waiting for the answer.
pub(crate) fn returned_at_once(result: &str) -> bool {
    let result = result.trim();
    result.starts_with("Asked ") && result.contains("reach") && result.contains("as a note")
}

fn is_id(word: &str) -> bool {
    word.strip_prefix('q')
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arko_agents::questions::Question;

    fn asked(id: &str, question: &str) -> AskedQuestion {
        AskedQuestion {
            id: id.into(),
            question: Question {
                question: question.into(),
                ..Question::default()
            },
        }
    }

    fn on_card(id: &str, question: &str, item: u64) -> AgentQuestion {
        AgentQuestion::of(&asked(id, question), false, item)
    }

    #[test]
    fn the_book_keeps_states_by_conversation_and_survives_a_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let run = Uuid::new_v4();
        let mut book = Book::default();
        book.keep_in(path.clone());
        book.set_run(Some(run));
        book.ask(
            run,
            vec![on_card("q1", "A?", 7), on_card("q2", "B?", 7)],
            None,
        );
        book.number_card(7);
        let (settled, items) = book.settle(None, &["q1".into(), "q9".into()], |_| {
            QuestionState::Answered {
                answer: "Yes".into(),
            }
        });
        assert_eq!(settled.len(), 1);
        assert_eq!(items, [7]);
        // Settled once only.
        assert!(
            book.settle(None, &["q1".into()], |_| QuestionState::Dismissed)
                .0
                .is_empty()
        );
        let kept = book.queue(run, vec!["q1".into()], "The user answered q1.".into());
        // A note with the same words is a delivery of its own.
        let twin = book.queue(run, vec!["q1".into()], "The user answered q1.".into());
        assert_ne!(kept.id, twin.id);
        book.save();
        assert_eq!(
            book.open_of(Some(run))
                .iter()
                .map(|q| q.numbered())
                .collect::<Vec<_>>(),
            ["2. B?"]
        );
        // Another conversation's questions aren't shown.
        book.set_run(Some(Uuid::new_v4()));
        assert!(book.open().is_empty());

        let mut again = Book::default();
        again.keep_in(path);
        again.set_run(Some(run));
        let current = again.current();
        assert_eq!(current.len(), 2);
        assert_eq!(
            current[0].state,
            QuestionState::Answered {
                answer: "Yes".into()
            }
        );
        assert!(current[1].state.is_open());
        assert_eq!(current[1].item, 0);
        assert_eq!(again.reserve(1), 3, "numbered after the questions it keeps");
        assert_eq!(again.queued(run)[0].note, "The user answered q1.");
        assert!(again.queued(Uuid::new_v4()).is_empty());
        assert!(again.ack(&[kept.id]));
        assert_eq!(again.queued(run), std::slice::from_ref(&twin));
        assert!(again.ack(&[twin.id]));
        assert!(again.queued(run).is_empty());
        assert_eq!(again.restored(&["q2".into()], 40)[0].item, 40);
        assert_eq!(again.of_item(40).len(), 1);
    }

    /// Numbers given out are saved before they are used, so a restart
    /// before their questions reach the book (and another conversation
    /// asking first) can't give them again. A file older than the count it
    /// keeps, or none, asks for the count to come from the tasks.
    #[test]
    fn numbers_given_out_are_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let mut book = Book::default();
        book.keep_in(path.clone());
        assert!(book.needs_count(), "no file yet");
        book.raise(0);
        assert_eq!(book.reserve(2), 1);
        book.save();
        let mut again = Book::default();
        again.keep_in(path);
        assert!(!again.needs_count());
        assert_eq!(again.reserve(1), 3);
        let older = dir.path().join("older.json");
        std::fs::write(&older, r#"{"questions": []}"#).unwrap();
        let mut old = Book::default();
        old.keep_in(older);
        assert!(old.needs_count());
        old.raise(7);
        assert_eq!(old.reserve(1), 8);
    }

    /// A question Arko asked open in the file waited in a process that is
    /// gone, and it is closed as the session opens. An approval an earlier
    /// version kept in the book is read as such a question.
    #[test]
    fn a_question_arko_asked_is_closed_on_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let run = Uuid::new_v4();
        let mut book = Book::default();
        book.keep_in(path.clone());
        book.ask(
            run,
            vec![
                on_card(&plain_id(), "Which file?", 4),
                on_card("q1", "A?", 5),
            ],
            None,
        );
        book.save();
        let mut text: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        text["questions"][0]["approval"] = serde_json::json!({
            "name": "reviewer", "model": "sol", "scope": "every project", "description": "Reviews"
        });
        text["questions"][0]["call"] = "toolu_1".into();
        std::fs::write(&path, text.to_string()).unwrap();
        let mut again = Book::default();
        again.keep_in(path);
        again.set_run(Some(run));
        let states: Vec<_> = again.current().into_iter().map(|q| q.state).collect();
        assert_eq!(
            states,
            [QuestionState::Closed { why: None }, QuestionState::Open]
        );
    }

    /// The agent's closing of a question whose ask hasn't reached the book
    /// yet closes it once it comes.
    #[test]
    fn a_question_closed_before_it_is_asked_comes_closed() {
        let run = Uuid::new_v4();
        let mut book = Book::default();
        book.set_run(Some(run));
        assert!(
            book.close(run, &["q1".into()], Some("Found it".into()))
                .is_empty()
        );
        book.ask(
            run,
            vec![on_card("q1", "A?", 3), on_card("q2", "B?", 3)],
            None,
        );
        assert_eq!(
            book.current()[0].state,
            QuestionState::Closed {
                why: Some("Found it".into())
            }
        );
        assert_eq!(book.open().len(), 1);
    }

    /// The current conversation keeps every state, however many, and the
    /// others keep their latest.
    #[test]
    fn the_current_conversation_keeps_all_its_states() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let (run, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut book = Book::default();
        book.keep_in(path.clone());
        for (run, first) in [(other, 0), (run, KEPT + 10)] {
            book.set_run(Some(run));
            let ids: Vec<String> = (first..first + KEPT + 10)
                .map(|n| format!("q{}", n + 1))
                .collect();
            book.ask(
                run,
                ids.iter().map(|id| on_card(id, "?", 1)).collect::<Vec<_>>(),
                None,
            );
            book.settle(None, &ids, |_| QuestionState::Dismissed);
            book.save();
        }
        let mut again = Book::default();
        again.keep_in(path);
        again.set_run(Some(run));
        assert_eq!(again.current().len(), KEPT + 10);
        again.set_run(Some(other));
        assert_eq!(again.current().len(), KEPT);
    }

    /// How long a save of a large book takes, which runs under the feed's
    /// lock. Run with --ignored --nocapture for the times, with 500
    /// questions in the current conversation, 500 in others, and 20 kept
    /// notes, written to the disk the build uses.
    #[test]
    #[ignore]
    fn a_large_books_save_takes() {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = dir.path().join(FILE);
        let (run, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut book = Book::default();
        book.keep_in(path);
        book.set_run(Some(run));
        let words = "Should the parser keep comments that sit between attributes, or drop them as it does now? It matters for the formatter, which round-trips the file.";
        for (run, first) in [(other, 0), (run, 500)] {
            let questions: Vec<AgentQuestion> = (first..first + 500)
                .map(|n| {
                    let mut question = on_card(&format!("q{}", n + 1), words, n as u64 / 3 + 1);
                    question.choices = vec!["Keep them".into(), "Drop them".into()];
                    question.default = Some("Keep them".into());
                    question
                })
                .collect();
            let ids: Vec<String> = questions.iter().map(|q| q.id.clone()).collect();
            book.ask(run, questions, Some(Uuid::new_v4()));
            book.settle(Some(run), &ids[..400], |_| QuestionState::Answered {
                answer: "Keep them".into(),
            });
        }
        for _ in 0..20 {
            book.queue(run, vec!["q900".into()], words.repeat(3));
        }
        let saves = 200;
        let mut times = Vec::new();
        for _ in 0..saves {
            let start = std::time::Instant::now();
            book.save();
            times.push(start.elapsed());
        }
        times.sort();
        let bytes = std::fs::metadata(dir.path().join(FILE)).unwrap().len();
        println!(
            "{saves} saves of a {} KB file: median {:?}, 95th percentile {:?}, max {:?}",
            bytes / 1024,
            times[saves / 2],
            times[saves * 95 / 100],
            times[saves - 1]
        );
    }

    #[test]
    fn the_ids_of_a_result_are_read() {
        assert_eq!(
            ids_in_result("Asked q3 and q4. Their answers reach you as a note."),
            ["q3", "q4"]
        );
        for result in [
            "Asked q3. Its answer reaches you as a note. Until then, do only work that no answer could change.",
            "Asked q3. Its answer reaches you as a note, so go on with your work.",
        ] {
            assert_eq!(ids_in_result(result), ["q3"]);
            assert!(returned_at_once(result));
        }
        for result in [
            "Asked q1, q2 and q3. Their answers reach you as a note. Until then, do only work that no answer could change.",
            "Asked q1, q2 and q3. Their answers reach you as a note, so go on with your work.",
        ] {
            assert_eq!(ids_in_result(result), ["q1", "q2", "q3"]);
            assert!(returned_at_once(result));
        }
        assert_eq!(
            ids_in_result("q5 Push now?\n   Default: not yet\nq6 Why?"),
            ["q5", "q6"]
        );
        assert!(ids_in_result("Which file?").is_empty());
        assert!(returned_at_once(
            "Asked q3. Its answer reaches you as a note, so go on with your work."
        ));
        assert!(!returned_at_once(
            "Asked q3. End your turn now without calling tools."
        ));
    }

    #[test]
    fn a_question_reads_as_the_page_gets_it() {
        let mut question = AgentQuestion::of(&asked("q3", "Tabs?"), true, 4);
        question.state = QuestionState::Answered {
            answer: "Spaces".into(),
        };
        question.number = Some(2);
        assert_eq!(
            serde_json::to_value(&question).unwrap(),
            serde_json::json!({
                "id": "q3", "question": "Tabs?", "state": "answered",
                "answer": "Spaces", "waits": true, "item": 4, "number": 2
            })
        );
    }

    /// Answers are refused exactly when the note that would carry them is
    /// over the note's limit, counted in UTF-8 bytes with the question's
    /// excerpt and the labels, and a message that answers questions too.
    #[test]
    fn answers_are_refused_only_over_the_notes_limit() {
        let open = [on_card("q1", "Which file?", 1), on_card("q2", "Why?", 1)];
        let one = |text: &str| Answers {
            answers: vec![QuestionAnswer::new(
                "q1",
                Answer {
                    text: Some(text.into()),
                    ..Answer::default()
                },
            )],
        };
        let note_of = |text: &str| {
            let given = one(text).answers;
            answers_note(&open[..1], &open[1..], &given).unwrap().1
        };
        let overhead = note_of("x").len() - 1;
        // "é" is two bytes, and the limit counts bytes, not characters.
        let mut text = "é".repeat((MAX_ANSWER_NOTE_BYTES - overhead) / 2);
        if note_of(&text).len() < MAX_ANSWER_NOTE_BYTES {
            text.push('x');
        }
        assert_eq!(note_of(&text).len(), MAX_ANSWER_NOTE_BYTES);
        assert_eq!(answers_refusal(&open, &one(&text)), None);
        text.push('x');
        assert_eq!(
            answers_refusal(&open, &one(&text)).as_deref(),
            Some("Your answer is too long to send. Shorten it to 15 KB.")
        );
        // Only what is open counts.
        assert_eq!(answers_refusal(&open[1..], &one(&text)), None);
        let long = "z".repeat(MAX_ANSWER_NOTE_BYTES + 1);
        let ids: Vec<String> = open.iter().map(|question| question.id.clone()).collect();
        assert_eq!(
            reply_refusal(&open, &ids, &long).as_deref(),
            Some("Your message is too long to send as an answer. Shorten it to 15 KB.")
        );
        assert_eq!(reply_refusal(&open, &ids, "Short."), None);
    }
}
