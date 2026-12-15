//! What the remote's server and its page say to each other, as JSON.
//!
//! The page built in Rust (`web/`) compiles this file as a module of its
//! own, so it depends on serde alone, with no `crate::` or `super::` paths. The
//! server writes these types, and the page reads them. Both ship in the
//! same binary, so they never differ in version.

use serde::{Deserialize, Serialize};

// The approval tray's rules, which `arko::approvals` exports for apps. The
// page leaves some of their methods unused.
#[allow(dead_code)]
#[path = "message_switch.rs"]
mod message_switch;
pub use message_switch::MessageSwitch;
#[allow(dead_code)]
#[path = "shown_approvals.rs"]
mod shown_approvals;
pub use shown_approvals::ShownApprovals;

/// What an item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Kind {
    /// The user's message, note, answer, or command.
    User,
    /// An agent's text, as it streams.
    Text,
    /// An agent's thinking (its reasoning, or its summary), as it streams.
    /// Clients show it folded. The user reads the agent's text, not this.
    Thinking,
    /// An agent's message to the user while it works, or a message a worker
    /// got (`from` says whose). A worker's message to the user has no
    /// `from`, and clients show it in the main transcript too, naming the
    /// worker.
    Message,
    /// A tool call, whose `status` and `outcome` follow as an
    /// `Update::Change`.
    Call,
    /// A result that needs a block under its call, such as a command's
    /// output or a long error.
    Result,
    /// What Arko says, such as a stop, an error, a retry, or a handover.
    Notice,
    /// A command's output.
    Output,
    /// The main agent's question.
    Question,
    /// The main agent's reply, which ends its turn, or a worker's report,
    /// which ends its run.
    Reply,
    /// The end of a turn, with its time and cost.
    Turn,
    /// Where a worker started, in the main transcript. Clients draw the
    /// worker's `WorkerSummary` there.
    WorkerLine,
    /// Where the conversation changes (`/new`, `/resume`), so what follows
    /// is another conversation's. A client that shows one conversation at a
    /// time shows what follows the last of these, and one that keeps the
    /// whole session draws it as a separator.
    Conversation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Level {
    Info,
    Warn,
    Error,
}

/// Where the user's text was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Source {
    Terminal,
    Web,
    /// An app in this process.
    App,
}

/// What became of the user's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Delivery {
    /// It started a turn.
    Turn,
    /// It went to the working agent as a note, `pending` until the agent
    /// reads it.
    Note,
    /// It answered the agent's question.
    Answer,
    /// It was a command.
    Command,
    /// It waits for a turn of its own.
    Queued,
    /// Arko sent it for the user, to keep the prompt cache warm
    /// (`REFRESH_MESSAGE`). An app shows it and its reply as one muted
    /// row.
    Refresh,
}

/// What became of something the user sent. Either it went, or it didn't
/// and nothing of it happened. The client that sent it gets it, and keeps
/// what the user typed when it was refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Verdict {
    /// It went, as `delivery` says. `item` is the feed item it became, when
    /// one shows it, and `partial` says what of it didn't go.
    Accepted {
        delivery: Delivery,
        #[serde(default)]
        item: Option<u64>,
        #[serde(default)]
        partial: Option<Partial>,
    },
    Refused(Refusal),
}

impl Verdict {
    /// Accepted as `delivery`, as the feed item `item`.
    pub fn accepted(delivery: Delivery, item: Option<u64>) -> Self {
        Verdict::Accepted {
            delivery,
            item,
            partial: None,
        }
    }

    /// Refused for `kind`, with `words` to show.
    pub fn refused(kind: RefusalKind, words: impl Into<String>) -> Self {
        Verdict::Refused(Refusal {
            kind,
            words: words.into(),
            confirm: None,
        })
    }

    /// Refused because the session closed before it read the send.
    pub fn closed() -> Self {
        Verdict::refused(RefusalKind::Closed, "Not sent. The session closed.")
    }
}

/// What of an accepted send didn't go.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Partial {
    /// The questions or approval requests it named that were no longer
    /// open.
    #[serde(default)]
    pub dropped: Vec<String>,
    /// The sentence to show, when there is more to say.
    #[serde(default)]
    pub words: Option<String>,
}

/// Why a send didn't go, and what sending it again needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Refusal {
    #[serde(flatten)]
    pub kind: RefusalKind,
    /// The sentence to show. The client still holds what the user typed,
    /// so it doesn't repeat it.
    pub words: String,
    /// What sending it again needs, when the user can agree to it.
    #[serde(default)]
    pub confirm: Option<Confirm>,
}

/// Why a send didn't go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RefusalKind {
    /// The old model writes its report for a switch of the main agent's
    /// model. Stopping skips it.
    Reporting,
    /// Continuing `worker` may read its whole conversation again without
    /// its prompt cache, because the cache expired, or an older Arko saved
    /// the worker and its cache isn't known.
    Uncached { worker: String },
    /// The answers are too long to send. The words say what to shorten
    /// them to.
    TooLong,
    /// It reads as a command that isn't one, or one given wrongly.
    UnknownCommand,
    /// The command works only at the terminal.
    TerminalOnly,
    /// The main agent's model takes no images, or not of this type.
    Images,
    /// A message to a worker takes text only.
    WorkerTextOnly,
    /// The questions or approval requests it answers are no longer open.
    NotOpen,
    /// It couldn't reach where it was going (a worker that doesn't exist,
    /// a note the workflow didn't take).
    Undelivered,
    /// There was nothing to send.
    Empty,
    /// The session closed before it read the send.
    Closed,
    /// The web page sent it from a view of another feed (Arko started
    /// again since the page loaded).
    Stale,
    /// Its files can't go with it, such as files with a command, a file a
    /// chat can't take, or one Arko no longer has.
    Files,
}

/// What sending something again needs, which the user agrees to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Confirm {
    /// Send it again with `Message::continue_uncached` set (the web page's
    /// `confirm_uncached`), which continues the worker without its cache.
    ContinueUncached,
}

/// How a tool call is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CallStatus {
    /// No result yet.
    Running,
    Ok,
    /// It failed, was refused, or ended with its turn or worker before its
    /// result came.
    Failed,
}

/// What a call did, for the Quiet view's rows (`quiet.rs` words them and
/// merges neighbours). The server makes it from the call's tool and
/// parameters, and completes it from the result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct Act {
    pub kind: ActKind,
    /// The target of the call. Examples include a relative file path,
    /// folder, command's first line, index, skill, job, or MCP tool.
    /// Messages and waits list the target run IDs separated by commas.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// A search's query.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub query: String,
    /// For an edit that changed several places in its file, how many, each
    /// an edit (an `apply_diff` call's blocks, or every place a
    /// `replace_all` changed). Zero for one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub edits: u32,
    /// The words of a call of another kind, which never merges, while it
    /// runs ("Starting a worker"), once it ended ("Queued r12") and after
    /// "Couldn’t" when it failed ("start a worker").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doing: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub done: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verb: String,
    /// What its row says of how it went once it ended, such as a test run's counts
    /// ("24 passed"), "no results", a command's exit code ("exit 101"), what a
    /// wait on a job found ("new output").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub news: String,
    /// It has a row of its own whatever its neighbours are (a test run).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alone: bool,
    /// A command that ran, which says "Ran" even when it failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ran: bool,
    /// What came while a wait waited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub came: Option<Came>,
    /// For a look at a job or a wait on it, where in the job's output what
    /// it got ends, from which the next one tells whether the job printed
    /// more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_output_end: Option<u64>,
    /// For a look at a job or a wait on it, how it found the job, which the
    /// mark on its line follows ([`quiet::mark`](super::quiet::mark)), since
    /// the call went well whatever became of the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<JobFound>,
    /// For a call that made a job (it moved to the background, or started a
    /// terminal or a monitor), the job still runs. What its line says of the
    /// job ("running", "monitoring") is then how it runs, which gives way
    /// before its words do ([`quiet::WORDS_KEEP_RUNNING`](super::quiet::WORDS_KEEP_RUNNING)).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub job_runs: bool,
    /// Whether the tool can move this call to the background. Reserve space
    /// for Move to background from the start for eligible commands, worker
    /// waits, index builds, and MCP calls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moves: bool,
    /// A muted line above the content with details omitted from the row. It
    /// can show the full command and folder, a long query, or monitor
    /// settings. Empty if the row already shows everything.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// For a code run, the calls its code made, as they ran. A reopened
    /// session has none, since it keeps only the run's call and result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<Calls>,
}

/// How a look at a job or a wait on it found the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobFound {
    /// It runs, with new output or none.
    Running,
    /// It ended well.
    Finished,
    /// It failed, ran out of time, or Arko stopped before it ended.
    Failed,
    /// The agent or the user stopped it.
    Stopped,
    /// It asks for input.
    Input,
}

/// The calls a code run's code made (`run_code`), for its rows. Its Quiet
/// row counts them and names the one that runs, open it says what they did
/// and which failed, and Full has each call's line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct Calls {
    /// How many it made.
    pub count: u32,
    /// What the call that runs does, as its row would say it ("Running
    /// cargo test -p arko_ai"), while one runs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub running: String,
    /// What the calls that went well did, in one sentence ("Listed 1 folder
    /// and read 31 files").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Each call as Full writes it, in order, at most as many as a run may
    /// make ([`Calls::count`] counts them all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<CallLine>,
}

/// A call a code run's code made, as its line under the run says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct CallLine {
    /// The call as Full writes it ("read src/engine.rs").
    pub text: String,
    /// Where a file tool's call names its file in `text` ([`FileLine`]),
    /// whose name its line keeps whole as a call's own line does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<(usize, usize)>,
    pub status: CallStatus,
    /// Its result in a few words ("310 lines", "refused").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    /// For a call that failed or was refused, what its Quiet row would say
    /// ("Couldn’t read a.rs · refused"), a line of its own with ✗ in the
    /// open run.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub failed: String,
}

/// What a call's content is ([`content`](super::content)), which says how
/// a client draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContentKind {
    /// Text as it came, such as a command's output, a message, a search's
    /// hits.
    Plain,
    /// Text that tells less than the row does, muted, such as a tool's
    /// result, a worker's task, why a call failed.
    Muted,
    /// A file's lines, each its number, a tab, and its text.
    Lines,
    /// An edit's diff, each line its mark (`-` removed, `+` added, a space
    /// kept), its number, a tab, and its text.
    Diff,
    /// Code as it was written, every line of it, in its `language` (a code
    /// run's).
    Code,
}

/// The kinds of call the Quiet view words and merges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActKind {
    /// Any other call, worded by the act's `doing`, `done`, and `verb`. It
    /// never merges.
    #[default]
    Other,
    Read,
    List,
    Write,
    Edit,
    Command,
    Search,
    Skill,
    Message,
    /// A wait for agent runs (`wait_for_agents`).
    Wait,
    /// A wait on a job (`terminal_control wait`), which merges only with
    /// waits on the same job.
    JobWait,
    /// A look at a job (`terminal_status`).
    Check,
    Note,
    /// A call of an MCP server's tool.
    Mcp,
    /// A run of code that calls the agent's tools (`run_code`), whose
    /// target is what the code is for. It has a row of its own.
    Code,
}

/// What reached a wait, which is the runs that finished or stopped, the messages,
/// and the updates (a note, a terminal update, a monitor's alert).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct Came {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub messages: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub updates: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// The question card the main agent waits on, with its item `id`, and its
/// text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: u64,
    pub text: String,
}

/// Whether the main agent works, and what it asks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub working: bool,
    /// The question card the main agent waits on (it asked with `wait`).
    /// All its open questions, those it doesn't wait on too, are the
    /// status's `questions`.
    pub question: Option<Question>,
    /// When the turn started (Unix milliseconds), while one runs.
    pub since: Option<i64>,
    /// The old model writes its report for a switch of the main agent's
    /// model (`working` too). Messages aren't sent meanwhile, so a client
    /// keeps them in its box and says "Writing the report.
    /// Stopping skips it." Its stop skips the report.
    #[serde(default)]
    pub reporting: bool,
}
/// Where a worker is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerState {
    /// Waiting for a place (the most workers run).
    Queued,
    Running,
    /// It reported.
    Finished,
    /// It ended with an error.
    Failed,
    /// Its lead, the user, or Arko's exit stopped it.
    Stopped,
}

impl WorkerState {
    /// Running or waiting to run.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// What a background job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum JobKind {
    /// A shell command that moved to the background, or one
    /// `terminal_start` started.
    Command,
    /// A tool call that moved to the background (an MCP tool's,
    /// `index_create`).
    Call,
    /// A monitor that watches a command for its agent (`monitor_start`).
    Monitor,
}

/// How a background job is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum JobState {
    Running,
    /// It ended well.
    Finished,
    /// It failed, or ran out of time.
    Failed,
    /// The agent or the user stopped it, or Arko's exit did.
    Stopped,
    /// Arko stopped before it ended (a crash, or `arko -c` after one).
    Interrupted,
    /// A monitor that lasted as long as it was armed for.
    Expired,
}

impl JobState {
    pub fn is_running(self) -> bool {
        self == Self::Running
    }
}

/// A background job, as a line such as `index_create · 3 min · running`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct JobSummary {
    /// Its ID, as the terminal tools name it.
    pub id: String,
    /// Whose it is, `main` or a worker's ID.
    pub agent: String,
    /// The call item that made it, while the transcript has it.
    pub call: Option<u64>,
    pub kind: JobKind,
    /// The command, or the tool of a moved call.
    pub label: String,
    pub state: JobState,
    /// When it started (Unix milliseconds). A moved call's job starts as it
    /// moves.
    pub started_at: i64,
    pub ended_at: Option<i64>,
    /// How it ended, in a few words, once it did ("exit 1", "timed out").
    pub outcome: Option<String>,
    /// What a monitor watches ("lines that match error|warn", "a check
    /// every 15 s").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watching: Option<String>,
    /// How many of its agent's notes a monitor's alerts went in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alerts: Option<u32>,
    /// When a monitor ends, as last armed (Unix milliseconds), or none for
    /// session and standing monitors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// True while a standing monitor is paused waiting for a worker to start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

// ----- what the page reads -----
//
// The server writes richer types than these (its items hold what only the
// terminal and apps get), so the page reads them with types of its own.
// Arko's tests read every item the feed writes with them, and refuse any
// field they don't know.

/// An item as the stream sends it (`item`, `change`, and in `reset`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
#[allow(dead_code)]
pub struct ItemData {
    pub id: u64,
    pub at: i64,
    pub kind: Kind,
    pub agent: String,
    pub turn: Option<u64>,
    pub text: String,
    /// Where a file tool's call names its file in `text` ([`FileLine`]).
    #[serde(default)]
    pub path: Option<(usize, usize)>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub level: Option<Level>,
    #[serde(default)]
    pub source: Option<Source>,
    #[serde(default)]
    pub delivery: Option<Delivery>,
    #[serde(default)]
    pub status: Option<CallStatus>,
    #[serde(default)]
    pub outcome: Option<String>,
    /// For a call that failed, the ID the next item had when it failed.
    #[serde(default)]
    pub ended: Option<u64>,
    /// A long call that stands on a Quiet row of its own.
    #[serde(default)]
    pub stood: bool,
    /// How long a thought took, in milliseconds, once it ended.
    #[serde(default)]
    pub took: Option<u64>,
    /// What a call did, for the Quiet view's rows.
    #[serde(default)]
    pub act: Option<Act>,
    /// A call's content (a `result`), which its `text` previews.
    #[serde(default)]
    pub content: Option<ContentKind>,
    /// What the preview leaves out ("… 97 more lines"), which
    /// `/api/result/{id}` gives whole.
    #[serde(default)]
    pub more: Option<String>,
    /// The widest number of a content's whole, which its preview's numbers
    /// line up to.
    #[serde(default)]
    pub number_width: Option<usize>,
    /// The language of a content's lines, by its file's extension.
    #[serde(default)]
    pub language: Option<String>,
    /// The worker a `start_agent` call started at once. The Quiet view
    /// leaves out such a call, because the worker's own line stands for it.
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub call: Option<u64>,
    #[serde(default)]
    pub job: Option<String>,
    #[serde(default)]
    pub pending: bool,
    /// For a note the agent read after it waited, the ID it had while it
    /// waited, by which it stands in time.
    #[serde(default)]
    pub waited_as: Option<u64>,
    /// Whether this notice opens a turn Arko started without a message from
    /// the user.
    #[serde(default)]
    pub opens_turn: bool,
    /// For such a notice, what it says beyond the workers' rows the page
    /// shows, and empty when they say it all.
    #[serde(default)]
    pub beside_rows: Option<String>,
    /// The highlighting of its Markdown's finished code blocks.
    #[serde(default)]
    pub code: Vec<CodeSpans>,
    /// A question card's questions, with what became of each. `None` for a
    /// question asked before questions had ids.
    #[serde(default)]
    pub questions: Option<Vec<QuestionData>>,
    /// The images it shows, which the user sent with a message or a call's
    /// tool returned.
    #[serde(default)]
    pub images: Vec<ImageData>,
    /// The files a user's message sent from the page carried, in order,
    /// images among them.
    #[serde(default)]
    pub files: Vec<FileData>,
}

/// The types of image the page shows, the only ones Arko serves it.
pub const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// An image an item shows, whose bytes are at `url`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct ImageData {
    pub id: u64,
    /// Its MIME type, such as `image/png`.
    pub mime: String,
    /// What it is, such as a file's name.
    pub label: String,
    /// Its size in bytes.
    pub bytes: u64,
    /// Where the page gets it. The address holds the server's version, so a
    /// browser may keep it as long as the server runs.
    pub url: String,
}

/// A file a user's message sent from the page carried, which the page
/// downloads from `url`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct FileData {
    /// Its name in the project's `.arko/attachments` folder.
    pub name: String,
    /// Its MIME type, from its first bytes.
    pub mime: String,
    /// Its size in bytes.
    pub bytes: u64,
    /// A text file's lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u64>,
    /// It went to the model as an image, which the item's `images` show
    /// too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
    /// Where the page downloads it (`/api/attachments/{name}`), or `None`
    /// when it isn't in this server's project folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// What a file sent from the page is, from its first bytes. An image may
/// go to the model, a text may go in the message, and every file is saved
/// where the agent reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Image,
    Text,
    /// Includes recordings. Arko chooses which ones to send when it knows the model.
    File,
}

/// The answer to `POST /api/uploads`, the upload to send the file's bytes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadCreated {
    pub id: String,
}

/// How far an upload is (`PUT` and `GET /api/uploads/{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadState {
    /// The bytes Arko holds, from the start.
    pub received: u64,
    pub size: u64,
    /// Arko holds the whole file.
    #[serde(default)]
    pub done: bool,
    /// What the file is, once whole.
    #[serde(default)]
    pub kind: Option<FileKind>,
}

/// One of the main agent's questions, as a card and the status give it.
/// The user never sees its `id`. A question shows its `number` in its ask
/// (1, 2, 3), or none when it came alone.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
#[allow(dead_code)]
pub struct QuestionData {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub choices: Vec<String>,
    /// Several choices may be picked.
    #[serde(default)]
    pub multiple: bool,
    /// What "You decide" means.
    #[serde(default)]
    pub default: Option<String>,
    /// `open`, `answered` (with `answer`), `answered_in_message`, `closed`
    /// (with `why`) or `dismissed`.
    pub state: String,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub why: Option<String>,
    /// The agent waits for the answer.
    #[serde(default)]
    pub waits: bool,
    /// The item of its question card.
    #[serde(default)]
    pub item: u64,
    #[serde(default)]
    pub number: Option<u32>,
}

/// What every front end shows, muted, right after the text of a question
/// that takes any number of its choices.
pub const CHOOSE_ANY: &str = "Choose any";

// ----- approvals -----
//
// What an agent's tool asks the user to allow before it acts (save a worker
// profile or a skill, add an MCP server, start a worker billed per token).
// The requests wait in the approval tray above the message box, the status's
// `approvals`, until the user answers them all at once. The server and the
// page share these types, and the words every front end shows of them.

/// A request in the approval tray, with its id in the session (`a3`), the tray
/// it opened in, and what it asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct ApprovalRequest {
    pub id: String,
    /// Requests that came while others waited share their batch. One that
    /// comes to an empty tray starts the next.
    pub batch: u64,
    pub approval: Approval,
}

/// What a request asks the user to approve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Approval {
    /// A worker profile the main agent saves for the project or for every
    /// project.
    Profile(ProfileApproval),
    /// A skill the main agent saves.
    Skill(SkillApproval),
    /// An MCP server the main agent adds.
    McpServer(ServerApproval),
    /// A worker the main agent starts on a model billed per token.
    WorkerBilling(BillingApproval),
    /// A kept search index an agent wants to remove.
    RemoveIndex(RemoveIndexApproval),
    /// A file an agent writes in a general folder's `.arko` folder.
    File(FileApproval),
}

/// Where a skill or a server is kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// This project's `.arko` folder.
    #[default]
    Project,
    /// Arko's folder, for every project.
    User,
}

impl Scope {
    /// "this project" or "every project".
    pub fn words(self) -> &'static str {
        match self {
            Scope::Project => "this project",
            Scope::User => "every project",
        }
    }
}

/// What a request's row says for its scope when the project is a general
/// folder.
pub const GENERAL_FOLDER: &str = "general folder";

/// The option that saves a profile for the session rather than for a
/// general folder.
const ONLY_THIS_SESSION: &str = "Only for this session";

/// Who a save for the project reaches, as a phrase that follows "for",
/// meaning `this project`, or every session started in `general`, a general
/// folder.
fn project_reach(general: Option<&str>) -> String {
    match general {
        Some(folder) => format!("every session started in {folder}"),
        None => Scope::Project.words().to_string(),
    }
}

/// The line that says the project is the general folder `folder`.
fn general_line(folder: &str) -> Detail {
    Detail::new(
        Look::Warning,
        format!("{folder} is a general folder, not a project."),
    )
}

/// A worker profile to save.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct ProfileApproval {
    /// The profile's name, such as `3d-judge`.
    pub name: String,
    /// The model it runs on, as the profile names it, or "the session's
    /// worker model".
    pub model: String,
    /// Its reasoning effort, such as `high`, unless the model's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Its workers run in fast mode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    /// The prompt cache its workers ask for, as the file writes it ("5m" or
    /// "1h"), unless the model's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<String>,
    /// A worker started with it can start workers of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nested: bool,
    /// Where it is kept, as "this project" or "every project".
    pub scope: String,
    /// What it is for, in one line.
    pub description: String,
    /// What it narrows for the workers started with it, a line each, such
    /// as "Workers with it get only the skills prose and release-notes."
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    /// The folder its file is saved in, as a phrase that follows "in", such
    /// as "this project's .arko/profiles folder" (empty to leave it out).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// Its standing instructions (empty without any).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// The project as the user reads it (`~`), when the profile is saved for
    /// it and it is a general folder, such as the home folder, so every
    /// session started there would get it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general: Option<String>,
}

/// A skill to save.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct SkillApproval {
    /// Its name, such as `release-notes`.
    pub name: String,
    pub scope: Scope,
    /// Its front matter's description.
    pub description: String,
    pub source: SkillSource,
    /// Workers get it (its front matter has no `workers: false`).
    #[serde(default = "yes")]
    pub workers: bool,
    /// It loads into every new conversation (its front matter has
    /// `auto_load: true`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_load: bool,
    /// Its front matter's `models`, the models whose agents list it (empty
    /// for all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// The scripts an agent may run, by their paths in the skill
    /// (`scripts/release.sh`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    /// What it changes when it updates a skill an agent saved before
    /// (`edit_skill`). `None` for a new skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<SkillUpdate>,
    /// The agent's reason, for the user.
    pub why: String,
    /// Its files, `SKILL.md` first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SkillFile>,
    /// The project as the user reads it (`~`), when the skill is saved for it
    /// and it is a general folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general: Option<String>,
}

/// What an update changes in a skill an agent saved before.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct SkillUpdate {
    /// When the skill was saved, such as "26 Oct".
    pub saved: String,
    /// `SKILL.md`'s changed lines with a few lines around them, each line
    /// marked `-` (before), `+` (after) or a space, and `…` between the
    /// parts. Empty when `SKILL.md` is the same.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff: String,
    /// The other files it adds, removes, and changes, by their paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

impl SkillUpdate {
    /// What changes, as a sentence, such as "It changes SKILL.md, adds
    /// scripts/run.sh and removes notes.md."
    pub fn sentence(&self) -> String {
        let mut changed = Vec::new();
        if !self.diff.is_empty() {
            changed.push("SKILL.md".to_string());
        }
        changed.extend(self.changed.iter().cloned());
        let parts: Vec<String> = [
            ("changes", &changed),
            ("adds", &self.added),
            ("removes", &self.removed),
        ]
        .into_iter()
        .filter(|(_, paths)| !paths.is_empty())
        .map(|(verb, paths)| format!("{verb} {}", and_list(paths)))
        .collect();
        if parts.is_empty() {
            return "Nothing changes.".to_string();
        }
        format!("It {}.", and_list(&parts))
    }

    /// What changes, in a few words for a row, as "SKILL.md and 2 more files".
    pub fn short(&self) -> String {
        let others = self.added.len() + self.removed.len() + self.changed.len();
        match (self.diff.is_empty(), others) {
            (false, 0) => "SKILL.md".to_string(),
            (false, n) => format!("SKILL.md and {}", plural(n, "more file", "more files")),
            (true, n) => plural(n, "file", "files"),
        }
    }
}

/// Where a skill to save came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum SkillSource {
    /// The agent wrote it in place.
    #[default]
    Agent,
    /// Copied from a folder or a file, as the user reads its path.
    Copied { path: String },
    /// Downloaded from `url`, `bytes` long.
    Downloaded { url: String, bytes: u64 },
}

/// One of a skill's files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct SkillFile {
    /// Its path in the skill, such as `SKILL.md` or `scripts/release.sh`.
    pub path: String,
    pub bytes: u64,
    /// Its text, for a text file the user may read on the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// An MCP server to add.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct ServerApproval {
    /// Its name, such as `github`.
    pub name: String,
    pub scope: Scope,
    /// The command line it runs, as written.
    pub command: String,
    /// The environment variables it gets from the user's environment, by
    /// name. Their values are never shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvName>,
    /// Workers can use it.
    #[serde(default = "yes")]
    pub workers: bool,
    /// Git ignores the project's file it is kept in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
    /// Sessions open at the same time would share one copy of it, and why
    /// the agent says that is safe (empty when its reason, under Why, says
    /// it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<String>,
    /// When an agent added the server of the same name it replaces, such as
    /// "26 Oct".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// The agent's reason, for the user.
    pub why: String,
    /// The project as the user reads it (`~`), when the server is added for
    /// it and it is a general folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general: Option<String>,
}

/// An environment variable a server gets, and whether it is set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct EnvName {
    pub name: String,
    pub set: bool,
}

/// A worker to start on a model billed per token.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct BillingApproval {
    /// The model, as the user reads its name ("Opus 5.5").
    pub model: String,
    /// Its prices in dollars per million input and output tokens, when
    /// known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_price: Option<f64>,
    /// What the user's sessions were billed per token today, in dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
    /// The daily budget, when today's spend reached it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<f64>,
    /// The worker's task.
    pub task: String,
}

/// A kept search index an agent wants to remove.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct RemoveIndexApproval {
    /// The index's name, such as `arko`.
    pub name: String,
    /// `code` or `docs` (named `index_kind` because `Approval` uses `kind` as its tag).
    pub index_kind: String,
    /// The indexed directory.
    pub root: String,
    /// Disk size of the index folder, in bytes.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub bytes: u64,
    /// Embedding spend on this index in dollars, when non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed_cost: Option<f64>,
}

/// A file an agent writes with `write_file`, `edit_file`, or `apply_diff` in
/// the `.arko` folder of a general folder, which every session started there
/// reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct FileApproval {
    /// The file as the user reads it, such as `~/.arko/skills/notes/SKILL.md`.
    pub path: String,
    /// Its path in the general folder, such as `.arko/skills/notes/SKILL.md`.
    pub name: String,
    /// The general folder as the user reads it, such as `~`.
    pub general: String,
    /// The call changes part of the file rather than writing it whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edit: bool,
    /// What it writes, meaning the whole text, or the changed lines marked `-` (before)
    /// and `+` (after) with `…` between the changes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub change: String,
    /// How many lines the file has after a write whole.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub lines: u64,
}

fn is_zero_u64(count: &u64) -> bool {
    *count == 0
}

fn yes() -> bool {
    true
}

/// The user's answer to the requests in the tray, which a front end sends
/// for the requests it has shown long enough to read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAnswers {
    pub choices: Vec<ApprovalChoice>,
    /// The message included by the user, which goes to the agent with each answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

/// The user's choice for one request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalChoice {
    pub id: String,
    pub approve: bool,
    /// The request's option is on ([`Approval::option`]), such as allowing
    /// a model for the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub option: bool,
}

impl ApprovalAnswers {
    /// Approves those of `requests` in `approved` (by id), with the option
    /// on for those in `options`, and rejects the others, with `words`.
    pub fn of(
        requests: &[ApprovalRequest],
        approved: impl Fn(&str) -> bool,
        options: impl Fn(&str) -> bool,
        words: &str,
    ) -> Self {
        let words = words.trim();
        Self {
            choices: requests
                .iter()
                .map(|request| {
                    let approve = approved(&request.id);
                    ApprovalChoice {
                        id: request.id.clone(),
                        approve,
                        option: approve
                            && request.approval.option().is_some()
                            && options(&request.id),
                    }
                })
                .collect(),
            words: (!words.is_empty()).then(|| words.to_string()),
        }
    }
}

/// How a line of a request's details shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// A sentence, whose `code` spans show as code.
    Text,
    /// A muted heading ("Why", "Files").
    Heading,
    /// In the warning style.
    Warning,
    /// Text kept as written, in a box that scrolls (a profile's
    /// instructions, a skill's SKILL.md).
    Box,
    /// One of a skill's files, beside the box.
    File,
}

/// A line of a request's details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub look: Look,
    pub text: String,
}

impl Detail {
    fn new(look: Look, text: impl Into<String>) -> Self {
        Self {
            look,
            text: text.into(),
        }
    }
}

/// A device that opened a link to the web page and waits for the user to
/// let it in. Until then its cookie gets nothing, and every front end asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRequest {
    /// Its number in the session, which `/remote allow` and `/remote deny`
    /// take.
    pub id: u64,
    /// The browser and what it runs on, as its User-Agent says, in words
    /// of Arko's own ("Safari on iPhone").
    pub device: String,
    /// Where it asked from, an address, or "this computer".
    pub from: String,
}

impl DeviceRequest {
    /// The device and where it asked from, "Safari on iPhone (192.168.1.23)".
    pub fn named(&self) -> String {
        format!("{} ({})", self.device, self.from)
    }

    /// The request, as every front end words it.
    pub fn asks(&self) -> String {
        format!("{} asks to open the web page", self.named())
    }
}

/// What every front end says of a link to the web page, with the links.
pub const LINK_WORKS_ONCE: &str =
    "The link works once, for 10 minutes, and you allow the device it opens on.";

/// What letting a device in allows, as every front end says it under the
/// request.
pub const DEVICE_ALLOWS: &str = "Allowed, it can follow this session and act in it.";
/// The button that lets the device in.
pub const ALLOW_DEVICE: &str = "Allow";
/// The button that turns it away.
pub const DENY_DEVICE: &str = "Deny";

/// The longest words the message box may send with an answer, in bytes.
pub const MAX_APPROVAL_WORDS: usize = 16 * 1024;

/// Why `words` can't go with an answer, or `None` when they can.
pub fn approval_words_refusal(words: &str) -> Option<String> {
    (words.trim().len() > MAX_APPROVAL_WORDS).then(|| {
        format!(
            "Your words are too long to send. Shorten them to {} KB.",
            MAX_APPROVAL_WORDS / 1024
        )
    })
}

/// The tray's heading, as "1 approval", "3 approvals".
pub fn approvals_heading(count: usize) -> String {
    plural(count, "approval", "approvals")
}

/// What the button that sends the selection does, with `selected` of
/// `count` requests selected, as "Approve", "Approve all", "Approve 2, reject
/// 1", or "Reject all" with none selected.
pub fn approve_label(selected: usize, count: usize) -> String {
    match (selected, count) {
        (_, 1) if selected == 1 => "Approve".to_string(),
        (0, 1) => "Reject".to_string(),
        (0, _) => "Reject all".to_string(),
        (selected, count) if selected >= count => "Approve all".to_string(),
        (selected, count) => format!("Approve {selected}, reject {}", count - selected),
    }
}

/// Labels count only the requests this answer can cover.
pub fn answer_labels(selected: usize, ready: usize, total: usize) -> (String, String) {
    if ready == 0 {
        return ("Approve".into(), "Reject".into());
    }
    if ready == total {
        return (approve_label(selected, ready), reject_label(ready).into());
    }
    let reject = format!("Reject {ready}");
    let approve = if selected == 0 {
        reject.clone()
    } else if selected == ready {
        format!("Approve {ready}")
    } else {
        approve_label(selected, ready)
    };
    (approve, reject)
}

/// The button that rejects every request.
pub fn reject_label(count: usize) -> &'static str {
    if count == 1 { "Reject" } else { "Reject all" }
}

impl Approval {
    /// What it is, in a word, which is Profile, Skill, Update (of a skill an agent
    /// saved), Server, Worker, or Index.
    pub fn kind_word(&self) -> &'static str {
        match self {
            Approval::Profile(_) => "Profile",
            Approval::Skill(skill) if skill.update.is_some() => "Update",
            Approval::Skill(_) => "Skill",
            Approval::McpServer(_) => "Server",
            Approval::WorkerBilling(_) => "Worker",
            Approval::RemoveIndex(_) => "Index",
            Approval::File(_) => "File",
        }
    }

    /// Its name, meaning the profile's, the skill's, the server's, the worker's
    /// model, or the index's name.
    pub fn name(&self) -> &str {
        match self {
            Approval::Profile(profile) => &profile.name,
            Approval::Skill(skill) => &skill.name,
            Approval::McpServer(server) => &server.name,
            Approval::WorkerBilling(billing) => &billing.model,
            Approval::RemoveIndex(index) => &index.name,
            Approval::File(file) => &file.name,
        }
    }

    /// The project as the user reads it (`~`), when it is a general folder
    /// and the request saves for it.
    pub fn general(&self) -> Option<&str> {
        match self {
            Approval::Profile(profile) => profile.general.as_deref(),
            Approval::Skill(skill) if skill.scope == Scope::Project => skill.general.as_deref(),
            Approval::McpServer(server) if server.scope == Scope::Project => {
                server.general.as_deref()
            }
            Approval::File(file) => Some(&file.general),
            _ => None,
        }
    }

    /// Where it applies, as "every project", "this project", "general
    /// folder" for a project that is one, "billed per token" for a worker, or
    /// "kept index" for removing a kept index.
    pub fn scope(&self) -> &str {
        if self.general().is_some() {
            return GENERAL_FOLDER;
        }
        match self {
            Approval::Profile(profile) => &profile.scope,
            Approval::Skill(skill) => skill.scope.words(),
            Approval::McpServer(server) => server.scope.words(),
            Approval::WorkerBilling(_) => "billed per token",
            Approval::RemoveIndex(_) => "kept index",
            Approval::File(_) => GENERAL_FOLDER,
        }
    }

    /// Whether it applies to every project, or to every session started in a
    /// general folder (or removes a kept index shared across sessions), which
    /// the tray's row shows in the warning style.
    pub fn every_project(&self) -> bool {
        if self.general().is_some() {
            return true;
        }
        match self {
            Approval::Profile(profile) => profile.scope == Scope::User.words(),
            Approval::Skill(skill) => skill.scope == Scope::User,
            Approval::McpServer(server) => server.scope == Scope::User,
            Approval::WorkerBilling(_) => false,
            Approval::RemoveIndex(_) | Approval::File(_) => true,
        }
    }

    /// Returns the text after the scope in an approval row. For a profile
    /// this is the model and effort. For a server it's the command, and for
    /// a worker it's the prices and daily spend.
    ///
    /// A skill shows its description or a summary like “changes SKILL.md
    /// and 2 more files” for an update. With `auto_load`, the text starts
    /// with “loads into every new conversation”.
    pub fn summary(&self) -> String {
        match self {
            Approval::Profile(profile) => match &profile.effort {
                Some(effort) => format!("{} {effort}", profile.model),
                None => profile.model.clone(),
            },
            Approval::Skill(skill) => match (&skill.update, skill.auto_load) {
                (Some(update), false) => format!("changes {}", update.short()),
                // (The lasting effect first, since a narrow row cuts the end.)
                (Some(update), true) => format!(
                    "loads into every new conversation, changes {}",
                    update.short()
                ),
                (None, true) => "loads into every new conversation".to_string(),
                (None, false) => first_line(&skill.description),
            },
            Approval::McpServer(server) => first_line(&server.command),
            Approval::WorkerBilling(billing) => {
                let mut parts = Vec::new();
                if let (Some(input), Some(output)) = (billing.input_price, billing.output_price) {
                    parts.push(format!(
                        "${}/${} per million tokens",
                        per_million(input),
                        per_million(output)
                    ));
                }
                if let Some(spent) = billing.spent {
                    parts.push(format!("{} spent today", money(spent)));
                }
                parts.join(", ")
            }
            Approval::RemoveIndex(index) => match index.embed_cost.filter(|c| *c > 0.0) {
                Some(cost) => format!("{} ({} spent)", index.root, money(cost)),
                None => index.root.clone(),
            },
            Approval::File(file) if file.edit => "edits it".to_string(),
            Approval::File(file) => format!("writes {}", plural(file.lines, "line", "lines")),
        }
    }

    /// What it asks, as a question, such as "Save the skill release-notes for every
    /// project?"
    pub fn title(&self) -> String {
        let general = self.general();
        match self {
            // (The option picks between the two, so the question offers both.)
            Approval::Profile(profile) if general.is_some() => format!(
                "Save the worker profile {} for {}, or {}?",
                profile.name,
                project_reach(general),
                ONLY_THIS_SESSION.to_lowercase()
            ),
            Approval::Profile(profile) => format!(
                "Save the worker profile {} for {}?",
                profile.name, profile.scope
            ),
            Approval::Skill(skill) => format!(
                "{} the skill {} for {}{}?",
                if skill.update.is_some() {
                    "Update"
                } else {
                    "Save"
                },
                skill.name,
                match skill.scope {
                    Scope::Project => project_reach(general),
                    Scope::User => skill.scope.words().to_string(),
                },
                if skill.auto_load {
                    " and load it into every new conversation"
                } else {
                    ""
                }
            ),
            Approval::McpServer(server) => format!(
                "Add the MCP server {} for {}?",
                server.name,
                match server.scope {
                    Scope::Project => project_reach(general),
                    Scope::User => server.scope.words().to_string(),
                }
            ),
            Approval::WorkerBilling(billing) => {
                format!("Start a worker on {}, billed per token?", billing.model)
            }
            Approval::RemoveIndex(index) => {
                format!("Remove the kept index {}?", index.name)
            }
            Approval::File(file) => {
                format!(
                    "{} {}?",
                    if file.edit { "Edit" } else { "Write" },
                    file.path
                )
            }
        }
    }

    /// What the user may turn on in its details for an approval to cover,
    /// such as "Allow Opus 5.5 for this session".
    pub fn option(&self) -> Option<String> {
        match self {
            Approval::WorkerBilling(billing) => {
                Some(format!("Allow {} for this session", billing.model))
            }
            // (A profile is the one save that has a session of its own.)
            Approval::Profile(_) if self.general().is_some() => Some(ONLY_THIS_SESSION.to_string()),
            _ => None,
        }
    }

    /// Its details, line by line, as its row opens to them.
    pub fn details(&self) -> Vec<Detail> {
        fn text(lines: &mut Vec<Detail>, text: String) {
            if !text.trim().is_empty() {
                lines.push(Detail::new(Look::Text, text));
            }
        }
        let mut lines = Vec::new();
        match (self, self.general()) {
            (Approval::File(_), Some(folder)) => lines.push(Detail::new(
                Look::Warning,
                format!(
                    "{folder} is a general folder, not a project, and every session started there reads its .arko folder."
                ),
            )),
            (_, Some(folder)) => lines.push(general_line(folder)),
            (_, None) => {}
        }
        match self {
            Approval::Profile(profile) => {
                let mut runs = match &profile.effort {
                    Some(effort) => format!("Runs on {} at {effort} effort", profile.model),
                    None => format!("Runs on {}", profile.model),
                };
                if profile.fast {
                    runs.push_str(" in fast mode");
                }
                if let Some(cache) = &profile.cache {
                    runs.push_str(&format!(" with a {cache} prompt cache"));
                }
                runs.push('.');
                text(&mut lines, runs);
                text(&mut lines, profile.description.trim().to_string());
                if profile.nested {
                    text(
                        &mut lines,
                        "A worker started with it can start workers of its own.".to_string(),
                    );
                }
                for limit in &profile.limits {
                    text(&mut lines, limit.trim().to_string());
                }
                if !profile.folder.trim().is_empty() {
                    text(&mut lines, format!("Saved in {}.", profile.folder.trim()));
                }
                let instructions = profile.instructions.trim_end();
                if instructions.trim().is_empty() {
                    text(&mut lines, "It has no instructions.".to_string());
                } else {
                    lines.push(Detail::new(Look::Heading, "Instructions"));
                    lines.push(Detail::new(Look::Box, instructions));
                }
            }
            Approval::Skill(skill) => {
                text(&mut lines, skill.description.trim().to_string());
                text(
                    &mut lines,
                    match &skill.source {
                        SkillSource::Agent => "Written by the agent.".to_string(),
                        SkillSource::Copied { path } => format!("Copied from {path}."),
                        SkillSource::Downloaded { url, bytes } => {
                            format!("Downloaded from {url} ({}).", size(*bytes))
                        }
                    },
                );
                let mut who = if skill.workers {
                    "Workers get it too.".to_string()
                } else {
                    "Only the main agent gets it.".to_string()
                };
                if !skill.models.is_empty() {
                    who.push_str(&format!(
                        " Listed for agents on {}.",
                        and_list(&skill.models)
                    ));
                }
                text(&mut lines, who);
                let mut size_line = String::new();
                if let Some(main) = skill.files.first() {
                    let main_text = main.text.as_deref().unwrap_or_default();
                    let characters = main_text.chars().count();
                    let lines = main_text.lines().count();
                    size_line = format!(
                        "{} is {} {} ({} {})",
                        main.path,
                        thousands(characters as u64),
                        noun(characters, "character", "characters"),
                        thousands(lines as u64),
                        noun(lines, "line", "lines")
                    );
                    size_line.push_str(&match skill.files.len() - 1 {
                        0 => ".".to_string(),
                        more => format!(", with {}.", plural(more, "more file", "more files")),
                    });
                }
                if !skill.scripts.is_empty() {
                    size_line.push_str(&format!(
                        " It has scripts an agent may run ({}).",
                        skill.scripts.join(", ")
                    ));
                }
                text(&mut lines, size_line.trim().to_string());
                if let Some(update) = &skill.update {
                    lines.push(Detail::new(Look::Heading, "Changes"));
                    text(
                        &mut lines,
                        format!(
                            "{} An agent saved the skill on {}.",
                            update.sentence(),
                            update.saved
                        ),
                    );
                    if !update.diff.is_empty() {
                        lines.push(Detail::new(Look::Box, update.diff.trim_end()));
                    }
                }
                if !skill.why.trim().is_empty() {
                    lines.push(Detail::new(Look::Heading, "Why"));
                    text(&mut lines, skill.why.trim().to_string());
                }
                if let Some((main, rest)) = skill.files.split_first() {
                    lines.push(Detail::new(Look::Heading, "Files"));
                    if let Some(main_text) = &main.text {
                        lines.push(Detail::new(Look::Box, main_text.trim_end()));
                    }
                    for file in std::iter::once(main)
                        .filter(|_| main.text.is_none())
                        .chain(rest)
                    {
                        lines.push(Detail::new(
                            Look::File,
                            format!("{} ({})", file.path, size(file.bytes)),
                        ));
                    }
                }
            }
            Approval::McpServer(server) => {
                text(&mut lines, format!("Runs `{}`.", server.command.trim()));
                if !server.env.is_empty() {
                    let names: Vec<String> =
                        server.env.iter().map(|env| env.name.clone()).collect();
                    let unset: Vec<String> = server
                        .env
                        .iter()
                        .filter(|env| !env.set)
                        .map(|env| env.name.clone())
                        .collect();
                    let mut line = format!("Gets {} from your environment.", and_list(&names));
                    match unset.len() {
                        0 => {}
                        1 => line.push_str(&format!(" {} isn't set.", unset[0])),
                        _ => line.push_str(&format!(" {} aren't set.", and_list(&unset))),
                    }
                    text(&mut lines, line);
                }
                text(
                    &mut lines,
                    if server.workers {
                        "Workers can use it too."
                    } else {
                        "Only the main agent can use it."
                    }
                    .to_string(),
                );
                let file = match server.general.as_deref() {
                    Some(folder) => format!(".arko/mcp.json in {folder}"),
                    None => "this project's .arko/mcp.json".to_string(),
                };
                text(
                    &mut lines,
                    match (server.scope, server.ignored) {
                        (Scope::Project, true) => format!("Kept in {file}, which git ignores."),
                        (Scope::Project, false) => format!("Kept in {file}."),
                        (Scope::User, _) => "Kept in Arko's mcp.json.".to_string(),
                    },
                );
                if server.shared.is_some() {
                    text(
                        &mut lines,
                        "Sessions open at the same time share one copy.".to_string(),
                    );
                }
                lines.push(Detail::new(
                    Look::Warning,
                    "It runs with your permissions, outside the command guard.",
                ));
                if let Some(when) = &server.replaces {
                    text(
                        &mut lines,
                        format!(
                            "It replaces the server {} an agent added on {when}.",
                            server.name
                        ),
                    );
                }
                if !server.why.trim().is_empty() {
                    lines.push(Detail::new(Look::Heading, "Why"));
                    text(&mut lines, server.why.trim().to_string());
                }
                if let Some(why) = server
                    .shared
                    .as_deref()
                    .filter(|why| !why.trim().is_empty())
                {
                    lines.push(Detail::new(Look::Heading, "Why shared"));
                    text(&mut lines, why.trim().to_string());
                }
            }
            Approval::WorkerBilling(billing) => {
                if let (Some(input), Some(output)) = (billing.input_price, billing.output_price) {
                    text(
                        &mut lines,
                        format!(
                            "It costs ${} per million input tokens and ${} per million output tokens.",
                            per_million(input),
                            per_million(output)
                        ),
                    );
                }
                match (billing.spent, billing.budget) {
                    (Some(spent), Some(budget)) => lines.push(Detail::new(
                        Look::Warning,
                        format!(
                            "Today’s API spend of {} has reached your daily budget of {}.",
                            money(spent),
                            money(budget)
                        ),
                    )),
                    (Some(spent), None) => {
                        text(
                            &mut lines,
                            format!("Today’s API spend is {}.", money(spent)),
                        );
                    }
                    _ => {}
                }
                let task = billing.task.trim();
                if !task.is_empty() {
                    let end = if task.ends_with(['.', '!', '?', '…']) {
                        ""
                    } else {
                        "."
                    };
                    text(&mut lines, format!("The task is “{task}”{end}"));
                }
            }
            Approval::RemoveIndex(index) => {
                text(
                    &mut lines,
                    format!(
                        "Indexes {} ({}). The indexed files stay untouched.",
                        index.root, index.index_kind
                    ),
                );
                let spent = index.embed_cost.filter(|cost| *cost > 0.0);
                match (index.bytes > 0, spent) {
                    (true, Some(cost)) => text(
                        &mut lines,
                        format!(
                            "Uses {} on disk and {} in embeddings.",
                            size(index.bytes),
                            money(cost)
                        ),
                    ),
                    (true, None) => {
                        text(&mut lines, format!("Uses {} on disk.", size(index.bytes)));
                    }
                    (false, Some(cost)) => {
                        text(&mut lines, format!("Cost {} in embeddings.", money(cost)));
                    }
                    (false, None) => {}
                }
            }
            Approval::File(file) => {
                let change = file.change.trim_end();
                if !change.is_empty() {
                    lines.push(Detail::new(
                        Look::Heading,
                        if file.edit { "Changes" } else { "Text" },
                    ));
                    lines.push(Detail::new(Look::Box, change));
                }
            }
        }
        lines
    }
}

fn first_line(text: &str) -> String {
    text.trim().lines().next().unwrap_or_default().to_string()
}

/// A file tool's call line in three parts, so that a narrow line can keep
/// the file's name whole. It cuts the outcome first, then the folders from
/// their left ("edit …/app.rs"), and the name only after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileLine<'a> {
    /// What comes before the path ("edit ").
    pub lead: &'a str,
    /// The path's folders, each with the separator after it ("src/remote/"),
    /// or nothing for a file named alone.
    pub folders: &'a str,
    /// The file's own name and the rest of the line ("app.rs (all)").
    pub name: &'a str,
}

impl<'a> FileLine<'a> {
    /// The parts of `text`, whose file's path is at `path` (bytes), or
    /// `None` without one.
    pub fn of(text: &'a str, path: Option<(usize, usize)>) -> Option<Self> {
        let (start, end) = path?;
        let named = text.get(start..end)?;
        // (A folder's own name is its last, whatever separator ends it.)
        let folders = named
            .trim_end_matches(['/', '\\'])
            .rfind(['/', '\\'])
            .map_or(0, |at| at + 1);
        Some(Self {
            lead: &text[..start],
            folders: &text[start..start + folders],
            name: &text[start + folders..],
        })
    }
}

/// "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A count with its thousands marked, as `3,210`.
pub fn thousands(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `count` and its noun, such as "0 lines", "1 line", and "3 lines". The
/// terminal, the page, and the apps count things with it.
pub fn plural<N>(count: N, one: &str, many: &str) -> String
where
    N: Copy + std::fmt::Display + PartialEq + From<u8>,
{
    format!("{count} {}", noun(count, one, many))
}

/// The noun that goes with `count`, which is `one` for 1 and `many` for any
/// other count. It suits a count written in its own way, such as "1,240
/// lines".
pub fn noun<'a, N>(count: N, one: &'a str, many: &'a str) -> &'a str
where
    N: PartialEq + From<u8>,
{
    if count == N::from(1) { one } else { many }
}

/// A file's size as people say it, such as `512 bytes`, `14 KB`, `1.2 MB`,
/// `1.4 GB`.
pub(crate) fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => plural(bytes, "byte", "bytes"),
        1024..1_048_576 => format!("{} KB", (bytes as f64 / 1024.0).round() as u64),
        1_048_576..1_073_741_824 => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.1} GB", bytes as f64 / 1_073_741_824.0),
    }
}

/// How long `ms` milliseconds read, such as `45s`, `2m`, or `1h 5m`, as the
/// terminal and the page say how long a thinking took or a call has run.
pub fn duration(ms: i64) -> String {
    let seconds = (ms / 1000).max(0);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// Formats token counts in the largest applicable unit (`k`, `M`, or `B`).
/// Shows up to one decimal place below 100 units and none at 100 or more.
/// All clients use this format. Examples include `820`, `8.2k`, `940k`,
/// `1M`, `32.8M`, and `11.2B`.
pub fn tokens(count: u64) -> String {
    const UNITS: [(u128, &str); 3] = [(1_000, "k"), (1_000_000, "M"), (1_000_000_000, "B")];
    if count < 1_000 {
        return count.to_string();
    }
    let count = u128::from(count);
    let mut at = UNITS
        .iter()
        .rposition(|(size, _)| count >= *size)
        .unwrap_or(0);
    loop {
        let (size, unit) = UNITS[at];
        // The count in tenths of the unit, rounded. Below 100 units it shows
        // them, and the tenth unless it's 0.
        let tenths = (count * 10 + size / 2) / size;
        if tenths < 1_000 {
            return match tenths % 10 {
                0 => format!("{}{unit}", tenths / 10),
                tenth => format!("{}.{tenth}{unit}", tenths / 10),
            };
        }
        // From 100 on, whole units, and the next unit when they reach 1,000
        // (999,600 is `1M`, not `1000k`).
        let whole = (count + size / 2) / size;
        if whole < 1_000 || at == UNITS.len() - 1 {
            return format!("{whole}{unit}");
        }
        at += 1;
    }
}

/// What an amount of dollars shows as when it isn't a real one.
pub const NO_DOLLARS: &str = "—";

/// The amount from which a number of dollars is taken for a fault, not a
/// price. It is far above any bill, and its cents still fit a whole number.
const MOST_DOLLARS: f64 = 1e12;

/// Formats costs to the cent with thousands separators (`$0.00`, `$12.50`,
/// and `$4,007.05`). Displays `—` instead of a misleading cost for
/// nonfinite values and amounts of at least a trillion dollars in
/// magnitude.
pub fn dollars(amount: f64) -> String {
    if !amount.is_finite() || amount.abs() >= MOST_DOLLARS {
        return NO_DOLLARS.to_string();
    }
    let cents = (amount.abs() * 100.0).round() as u64;
    let sign = if amount < 0.0 && cents > 0 { "-" } else { "" };
    format!("{sign}${}.{:02}", thousands(cents / 100), cents % 100)
}

/// Formats amounts as [`dollars`] does but omits zero cents. Examples
/// include `$12`, `$3.20`, and `$1,200`.
pub fn money(amount: f64) -> String {
    let text = dollars(amount);
    match text.strip_suffix(".00") {
        Some(whole) => whole.to_string(),
        None => text,
    }
}

/// A price per million tokens in dollars, as people write it, such as `5`,
/// `1.25`, `0.10`, `0.075`.
pub fn per_million(amount: f64) -> String {
    if amount.fract() == 0.0 {
        return format!("{amount:.0}");
    }
    let mut text = format!("{amount:.4}");
    while text.ends_with('0')
        && text
            .split_once('.')
            .is_some_and(|(_, cents)| cents.len() > 2)
    {
        text.pop();
    }
    text
}

/// More text for an item (`append`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct Append {
    pub id: u64,
    pub text: String,
}

/// An item that went (`remove`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct Removed {
    pub id: u64,
}

/// A worker's summary (`worker`, and in `reset`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
#[allow(dead_code)]
pub struct WorkerData {
    pub id: String,
    pub title: String,
    pub state: WorkerState,
    pub tool_calls: u32,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub last: Option<String>,
    pub report: Option<String>,
    #[serde(default)]
    pub ran_ms: u64,
    pub running_since: Option<i64>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub profile: Option<String>,
    /// The skills and MCP servers it is narrowed to, when it is.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    pub parent: Option<String>,
    #[serde(default)]
    pub depth: u32,
    #[serde(default, deserialize_with = "lenient")]
    pub cost_billed: f64,
    #[serde(default, deserialize_with = "lenient")]
    pub cost_list: f64,
    #[serde(default, deserialize_with = "lenient")]
    pub family_cost_billed: f64,
    #[serde(default, deserialize_with = "lenient")]
    pub family_cost_list: f64,
    /// Once it ended, when its prompt cache expires or expired (Unix
    /// milliseconds), and what continuing it re-reads and costs.
    #[serde(default)]
    pub cache_expires_at: Option<i64>,
    #[serde(default)]
    pub reread_tokens: Option<u64>,
    #[serde(default)]
    pub reread_dollars: Option<f64>,
    #[serde(default)]
    pub reread_plan: Option<String>,
}

/// The part of the status (`status`, and in `reset`) the page reads. The
/// rest is left unread, and a value that is `null` (a cost that isn't a
/// number) reads as none.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct StatusData {
    #[serde(deserialize_with = "lenient")]
    pub working: bool,
    /// The old model writes its report for a switch (see `Activity`).
    #[serde(deserialize_with = "lenient")]
    pub reporting: bool,
    pub question: Option<Question>,
    pub since: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    pub cost: f64,
    pub api_price: Option<f64>,
    pub context_tokens: Option<u64>,
    pub plan_usage: Option<String>,
    /// Each worker, a line or two.
    pub workers: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub settings: SettingsData,
    #[serde(deserialize_with = "lenient")]
    pub movable: Vec<u64>,
    #[serde(deserialize_with = "lenient")]
    pub models: ModelsData,
    #[serde(deserialize_with = "lenient")]
    pub agents: Vec<AgentData>,
    #[serde(deserialize_with = "lenient")]
    pub cache: CacheData,
    #[serde(deserialize_with = "lenient")]
    pub info: InfoData,
    /// The current conversation's questions that wait for the user, in the
    /// order asked.
    #[serde(deserialize_with = "lenient")]
    pub questions: Vec<QuestionData>,
    /// The requests in the approval tray, in the order they came.
    #[serde(deserialize_with = "lenient")]
    pub approvals: Vec<ApprovalRequest>,
    /// The devices that wait for the user to let them in, oldest first.
    #[serde(deserialize_with = "lenient")]
    pub devices: Vec<DeviceRequest>,
}

/// The session's settings a client may change, with commands.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct SettingsData {
    #[serde(deserialize_with = "lenient")]
    pub outside: bool,
    #[serde(deserialize_with = "lenient")]
    pub handover_at: u64,
    #[serde(deserialize_with = "lenient")]
    pub workers_handover_at: u64,
    #[serde(deserialize_with = "lenient")]
    pub text_replies: bool,
    pub cc_compact: Option<bool>,
    pub tools: Option<ToolsData>,
    /// `one`, `both`, or `off`.
    pub project_instructions: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub worker_project_instructions: bool,
    /// Seconds, 0 for never.
    #[serde(deserialize_with = "lenient")]
    pub background_after: u64,
    /// As `/monitor-wakes` takes it (`auto`, `2h`).
    pub monitor_wakes: Option<String>,
    /// Seconds now, 0 for never, none for always.
    pub monitor_wakes_within: Option<u64>,
    /// `agent`, `profiles`, or `session`.
    pub worker_models: Option<String>,
    /// `plans`, `ask`, or `api`.
    pub worker_billing: Option<String>,
    /// Dollars a day, none for no budget.
    pub api_budget: Option<f64>,
    pub worker_depth: Option<u32>,
    pub worker_retry_cap: Option<u32>,
    #[serde(deserialize_with = "lenient")]
    pub message_copies: bool,
    #[serde(deserialize_with = "lenient")]
    pub builtin_skills: bool,
    #[serde(deserialize_with = "lenient")]
    pub builtin_skill_list: Vec<SkillData>,
    /// None until the status says. Both safety switches are on by default,
    /// so the page treats anything but `Some(false)` as on.
    pub ask_before_adding_mcp: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    pub review_project_skills: bool,
    pub keep_agents_files_out_of_git: Option<bool>,
    /// The keep-warm setting, none for off.
    pub keep_warm: Option<KeepWarmSettingData>,
}

/// The Tools control, absent in Chat and builds without code mode.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ToolsData {
    pub session: String,
    pub current: Option<String>,
    pub pending: Option<String>,
    pub new_only: bool,
    pub about: String,
}

impl ToolsData {
    #[allow(dead_code)] // The web page reads the choice.
    pub fn chosen(&self) -> &str {
        if self.new_only {
            &self.session
        } else {
            self.pending
                .as_deref()
                .or(self.current.as_deref())
                .unwrap_or(&self.session)
        }
    }
}

/// A built-in skill, whether it is on, and how it loads.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct SkillData {
    pub name: String,
    pub on: bool,
    /// `auto` or `on_demand`, on models without a row of their own.
    pub load: String,
    pub models: Vec<ModelLoadData>,
}

/// How a built-in skill loads on the models one pattern names.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct ModelLoadData {
    pub pattern: String,
    pub model: String,
    pub route: String,
    pub load: String,
}

/// The agents' models.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct ModelsData {
    pub main: String,
    /// The model workers start on unless told otherwise, and their effort.
    /// A worker's words name its model and effort only when they differ.
    pub workers: String,
    pub workers_effort: String,
    #[serde(deserialize_with = "lenient")]
    pub started: bool,
    #[serde(deserialize_with = "lenient")]
    pub has_workers: bool,
}

/// A worker's context, for its own view.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct AgentData {
    pub id: String,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub handover_at: Option<u64>,
    #[serde(deserialize_with = "lenient")]
    pub compacts: bool,
}

/// The main agent's prompt cache, as its latest request left it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct CacheData {
    /// Milliseconds.
    pub lifetime: Option<i64>,
    pub refreshed_at: Option<i64>,
    /// When the cache counts as lapsed (Unix milliseconds), which Arko works
    /// out from the two above with its safety margin. The page shows it.
    pub expires_at: Option<i64>,
    pub tokens: Option<u64>,
    pub read: Option<u64>,
    pub written: Option<u64>,
    pub miss_cost: Option<f64>,
    pub refresh_cost: Option<f64>,
    pub on_plan: Option<String>,
    /// Keep-warm, while it is on.
    pub keep_warm: Option<KeepWarmData>,
}

/// Keep-warm, while it is on (see `keep_warm::Status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct KeepWarmData {
    /// When it stops (Unix milliseconds).
    pub ends_at: Option<i64>,
    /// The refreshes it has left.
    pub left: Option<u32>,
    /// When its next refresh goes, none while none comes before it stops.
    pub next_at: Option<i64>,
    /// It waits for the next message, since Arko can't tell the cache's age.
    pub waits: bool,
}

/// The keep-warm setting for every session (`/keep-warm default`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct KeepWarmSettingData {
    pub idle_hours: Option<u32>,
    pub dollars: Option<f64>,
}

/// What the header says of the session.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
#[allow(dead_code)]
pub struct InfoData {
    pub model: String,
    pub workspace: String,
    pub session: String,
    pub app: String,
}

/// The start of a stream, and of each start over (`reset`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[allow(dead_code)]
pub struct ResetData {
    pub items: Vec<ItemData>,
    #[serde(default)]
    pub workers: Vec<WorkerData>,
    #[serde(default)]
    pub jobs: Vec<JobSummary>,
    #[serde(default)]
    pub status: StatusData,
    /// The feed it is of, 16 hex digits, which another feed (Arko started
    /// again) doesn't share.
    #[serde(default)]
    pub feed: String,
    /// How many updates the feed had sent when it was taken.
    #[serde(default)]
    pub seq: u64,
}

/// A command the page runs (`GET /api/commands`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[allow(dead_code)]
pub struct CommandData {
    pub name: String,
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub about: String,
}

/// A link to the page (`GET /api/links`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[allow(dead_code)]
pub struct LinkData {
    pub url: String,
    pub interface: Option<String>,
    /// `lan`, `tailscale`, `vpn`, `other`, or `loopback`.
    pub kind: String,
    pub qr_svg: Option<String>,
}

/// A value, or its type's default where the JSON has `null`.
#[allow(dead_code)]
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

// ----- code highlighting -----

/// The highlight names of a code block's spans, by their index, meaning GPUI Kit's,
/// whose styles the themes give (`highlight.syntax`). A capture that isn't
/// one of them takes the name its first word is (`function.method` is a
/// `function`), as the kit's themes do.
pub const HIGHLIGHT_NAMES: [&str; 41] = [
    "attribute",
    "boolean",
    "comment",
    "comment.doc",
    "constant",
    "constructor",
    "embedded",
    "emphasis",
    "emphasis.strong",
    "enum",
    "function",
    "hint",
    "keyword",
    "label",
    "link_text",
    "link_uri",
    "number",
    "operator",
    "predictive",
    "preproc",
    "primary",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.list_marker",
    "punctuation.special",
    "string",
    "string.escape",
    "string.regex",
    "string.special",
    "string.special.symbol",
    "tag",
    "tag.doctype",
    "text.code.span",
    "text.literal",
    "title",
    "type",
    "variable",
    "variable.special",
    "variant",
];

/// The highlighting of a code block in an item's Markdown, meaning the code it's
/// for (its [`code_hash`]) and its spans, each `[start, end, name]` in bytes
/// of the code, with the name's index in [`HIGHLIGHT_NAMES`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeSpans {
    pub hash: String,
    pub spans: Vec<[u32; 3]>,
}

/// More of an item's code blocks, highlighted once they're finished as it
/// streams (`code`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct CodeData {
    pub id: u64,
    pub code: Vec<CodeSpans>,
}

/// A call's whole content, as `/api/result/{id}` gives it, with its code
/// highlighted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub struct ResultData {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code: Vec<CodeSpans>,
}

/// A code block's hash, as [`CodeSpans`] names its code, which is FNV-1a over its
/// bytes, in hex.
pub fn code_hash(code: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in code.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_takes_the_singular_and_every_other_count_the_plural() {
        assert_eq!(plural(0_usize, "line", "lines"), "0 lines");
        assert_eq!(plural(1_usize, "line", "lines"), "1 line");
        assert_eq!(plural(2_usize, "line", "lines"), "2 lines");
        assert_eq!(plural(1_u32, "more line", "more lines"), "1 more line");
        assert_eq!(plural(1_u64, "entry", "entries"), "1 entry");
        assert_eq!(plural(2_i64, "entry", "entries"), "2 entries");
        assert_eq!(noun(0_usize, "file", "files"), "files");
        assert_eq!(noun(1_usize, "file", "files"), "file");
        assert_eq!(noun(2_usize, "file", "files"), "files");
    }

    /// A token count takes the largest unit that is at least 1, with one
    /// decimal below 100 and whole units from there, and a count that rounds
    /// up to 1,000 units takes the next unit.
    #[test]
    fn token_counts_read_in_the_largest_unit() {
        for (count, text) in [
            (0, "0"),
            (820, "820"),
            (999, "999"),
            (1_000, "1k"),
            (1_040, "1k"),
            (1_050, "1.1k"),
            (8_200, "8.2k"),
            (9_949, "9.9k"),
            (9_960, "10k"),
            (99_949, "99.9k"),
            (99_950, "100k"),
            (142_318, "142k"),
            (801_000, "801k"),
            (940_300, "940k"),
            (999_499, "999k"),
            (999_500, "1M"),
            (1_020_000, "1M"),
            (1_200_000, "1.2M"),
            (32_800_000, "32.8M"),
            (999_950_000, "1B"),
            (11_151_855_000, "11.2B"),
            (118_000_000_000, "118B"),
            (u64::MAX, "18446744074B"),
        ] {
            assert_eq!(tokens(count), text, "{count}");
        }
    }

    /// Dollars have their thousands marked and their cents, and `money` drops
    /// the cents of whole dollars.
    #[test]
    fn dollars_have_thousands_and_cents() {
        for (amount, text) in [
            (0.0, "$0.00"),
            (0.004, "$0.00"),
            (0.005, "$0.01"),
            (3.2, "$3.20"),
            (999.994, "$999.99"),
            (999.995, "$1,000.00"),
            (4_007.05, "$4,007.05"),
            (1_234_567.8, "$1,234,567.80"),
            (-12.5, "-$12.50"),
        ] {
            assert_eq!(dollars(amount), text, "{amount}");
        }
        for (amount, text) in [
            (12.0, "$12"),
            (7.5, "$7.50"),
            (0.254, "$0.25"),
            (1_200.0, "$1,200"),
            (1_200.5, "$1,200.50"),
        ] {
            assert_eq!(money(amount), text, "{amount}");
        }
    }

    /// An amount that isn't a real one shows as a dash, not as a bill of
    /// nothing or of a made-up sum, and the amounts either side of the edge,
    /// negative half cents and negative zero keep their usual form.
    #[test]
    fn dollars_that_are_not_real_numbers_show_as_a_dash() {
        for amount in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1e12,
            -1e12,
            f64::MAX,
            f64::MIN,
            1.8e19,
        ] {
            assert_eq!(dollars(amount), "—", "{amount}");
            assert_eq!(money(amount), "—", "{amount}");
        }
        for (amount, text) in [
            (999_999_999_999.99, "$999,999,999,999.99"),
            (-999_999_999_999.0, "-$999,999,999,999.00"),
            (-0.005, "-$0.01"),
            (-0.004, "$0.00"),
            (-0.0, "$0.00"),
            (f64::MIN_POSITIVE, "$0.00"),
        ] {
            assert_eq!(dollars(amount), text, "{amount}");
        }
        assert_eq!(money(999_999_999_999.0), "$999,999,999,999");
    }

    /// Sizes, the tray's heading, and a skill's card count one or many.
    #[test]
    fn sizes_and_skill_cards_count_one_or_many() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(2), "2 bytes");
        assert_eq!(approvals_heading(0), "0 approvals");
        assert_eq!(approvals_heading(1), "1 approval");
        assert_eq!(approvals_heading(2), "2 approvals");

        let update = |diff: &str, added: usize| SkillUpdate {
            diff: diff.into(),
            added: (0..added).map(|n| format!("file{n}.md")).collect(),
            ..SkillUpdate::default()
        };
        assert_eq!(update("", 0).short(), "0 files");
        assert_eq!(update("", 1).short(), "1 file");
        assert_eq!(update("", 2).short(), "2 files");
        assert_eq!(update("- a", 1).short(), "SKILL.md and 1 more file");
        assert_eq!(update("- a", 2).short(), "SKILL.md and 2 more files");

        let size_line = |text: &str, more: usize| {
            let mut files = vec![SkillFile {
                path: "SKILL.md".into(),
                bytes: text.len() as u64,
                text: Some(text.into()),
            }];
            files.extend((0..more).map(|n| SkillFile {
                path: format!("file{n}.md"),
                ..SkillFile::default()
            }));
            let skill = SkillApproval {
                files,
                ..SkillApproval::default()
            };
            Approval::Skill(skill)
                .details()
                .into_iter()
                .map(|detail| detail.text)
                .find(|text| text.starts_with("SKILL.md is"))
                .unwrap()
        };
        assert_eq!(size_line("", 0), "SKILL.md is 0 characters (0 lines).");
        assert_eq!(
            size_line("a", 1),
            "SKILL.md is 1 character (1 line), with 1 more file."
        );
        assert_eq!(
            size_line("a\nb", 2),
            "SKILL.md is 3 characters (2 lines), with 2 more files."
        );
    }
}
