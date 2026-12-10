//! The transcript, the feed's items as the reader sees them. It keeps the
//! items (and the workers' summaries) as the feed sends them, and draws
//! them through a view, a filter and grouping over the items, so changing
//! the view changes no item.
//!
//! - **Full** shows everything, the workers' calls inline.
//! - **Quiet** shows the main agent's work. Each worker is one line that
//!   changes in place.
//! - **Messages** shows what was said (the user's messages, the agent's replies,
//!   messages and questions, warnings and errors) and the workers' lines.
//!   Each turn's tool activity is one line that counts it.
//! - **A worker's own** (the worker view) shows its text, calls, results and
//!   report.
//!
//! The reading position is the reader's. The blocks of the view are the
//! items of a [`FeedView`], which keeps the reader's place as a block and a
//! row of it, and measures only the blocks it shows. While the reader
//! follows the end the transcript follows what comes, and the end stays on
//! the last row: when it gets shorter every line comes down with it
//! ([`GAP_LIMIT`]). Once they scroll up the screen stays
//! where it is, however much comes, goes or grows elsewhere, and a marker
//! counts what is new below. Only their own scroll moves the view, but for a
//! fold they close that would leave blank rows below the end with rows
//! hidden above. That brings the end down to the last row.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use termelon::buffer::Buffer;
use termelon::feed::{Anchor, Change, Feed, ItemId, Measure, Placement};
use termelon::layout::Rect;
use termelon::style::{Modifier, Style};
use termelon::text::{Line, Span};
use termelon::widgets::{FeedRows, FeedView};

use super::markdown;
use super::motion;
use super::theme::{Theme, Tint};
use super::wrap::{self, Join, Wrapped, width as text_width};
use crate::glyphs;
use crate::remote::spacing::{self, Above, Below, Class};
use crate::remote::{
    ActKind, CallStatus, Calls, ContentKind, Delivery, Item, Kind, Level, MAIN_AGENT, Snapshot,
    Update, WorkerState, WorkerSummary, content, quiet,
};

use super::worker_rows::{self, Going, Tone, going, worker_facts};

/// The items kept, as the feed keeps them, the main agent's and the
/// workers' apart.
const KEPT: usize = 3000;

/// How much of the work the transcript shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Full,
    Quiet,
    Messages,
}

impl View {
    pub const ALL: [View; 3] = [View::Full, View::Quiet, View::Messages];

    pub fn name(self) -> &'static str {
        match self {
            View::Full => "full",
            View::Quiet => "quiet",
            View::Messages => "messages",
        }
    }

    pub fn parse(name: &str) -> Option<View> {
        View::ALL
            .into_iter()
            .find(|view| view.name().eq_ignore_ascii_case(name.trim()))
    }

    /// The next view, as the key that cycles them goes.
    pub fn next(self) -> View {
        match self {
            View::Full => View::Quiet,
            View::Quiet => View::Messages,
            View::Messages => View::Full,
        }
    }
}

/// About this many bytes of commands' whole outputs are kept, the latest
/// (as the feed keeps them). An older command's block keeps its first lines.
const WHOLES_KEPT: usize = 8 * 1024 * 1024;

/// An item, with its lines as last drawn.
struct Entry {
    item: Item,
    cache: Option<Cached>,
    /// A call shows its content in the Full view, a content shows its
    /// whole, or an agent's thinking shows whole (a click opened it).
    open: bool,
    /// An agent's thinking, or a call in a Quiet row of several, is opened
    /// in the quiet view, which a click does and nothing else (`open` is
    /// for the full view).
    open_quiet: bool,
    /// When it came, or last changed (text streamed into it).
    changed: Instant,
    /// A number no other state of an entry had, new each time its lines
    /// change, by which a Quiet row that shows it knows to draw again.
    revision: u64,
    /// Whether its line leaves out some of what it says, at a width and
    /// inside a Quiet row's rail or not, once asked ([`Transcript::cuts`]),
    /// so its text is read for it only when it changes.
    cuts: std::cell::Cell<Option<(usize, bool, bool, bool)>>,
    /// The questions of a question card whose cut line a click showed
    /// whole, by id.
    whole: Vec<String>,
}

impl Entry {
    fn new(item: Item) -> Self {
        Self {
            item,
            cache: None,
            open: false,
            open_quiet: false,
            changed: Instant::now(),
            revision: next_revision(),
            cuts: std::cell::Cell::new(None),
            whole: Vec::new(),
        }
    }

    /// Its lines change, so they're drawn again, here and in a Quiet row.
    fn touch(&mut self) {
        self.cache = None;
        self.revision = next_revision();
        self.cuts.set(None);
    }
}

/// A revision no entry had yet.
fn next_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

struct Cached {
    /// What the lines were drawn for.
    width: usize,
    style: u64,
    /// A running call's time.
    clock: Option<String>,
    open: bool,
    folds: bool,
    /// It was drawn as a worker's row in its lead's view.
    status: Option<quiet::WorkerRow>,
    /// It was drawn as the row of a worker it set going.
    worker: Option<WorkerFace>,
    /// The questions it shows whole.
    whole: Vec<String>,
    lines: Vec<Wrapped>,
    /// The lines' marks ([`body_marks`]), once something asked for them.
    marks: Option<Vec<u64>>,
}

pub use crate::remote::protocol::duration;
pub use crate::ui::Banner;

/// What a block of the drawn transcript is.
#[derive(Debug, Clone, PartialEq)]
enum Shown {
    /// The session's banner, first.
    Banner,
    /// An entry's lines.
    Entry(usize),
    /// A worker's summary, where it started (`worker_line`).
    Worker(String),
    /// A worker view's heading, the worker's task.
    Heading(String),
    /// A turn's tool activity, counted (the Messages view). Open, the
    /// turn's Quiet rows show under it, each where it came.
    Counter {
        calls: usize,
        failed: usize,
        running: usize,
        open: bool,
    },
    /// "Working…", at the end, while the agent waits on its model and
    /// nothing else shows it.
    Working,
    /// A row of the Quiet view, with calls in a few words, merged with their
    /// neighbours of a kind.
    Quiet(Arc<QuietRow>),
}

/// A row of the Quiet view.
#[derive(Debug, Clone, PartialEq)]
struct QuietRow {
    /// Its entries in order, which are its calls, the thinking after them and the
    /// calls' results, which show when it's open.
    members: Vec<usize>,
    words: quiet::Words,
    /// It holds several calls, each of which shows as its Full line.
    merged: bool,
    /// It has more to show than its words. One that hasn't has no fold.
    opens: bool,
}

/// A Quiet row's lines, with what they were drawn for.
struct QuietCached {
    /// Its words, and each item it shows with that item's revision.
    words: quiet::Words,
    members: Vec<(u64, u64)>,
    open: bool,
    width: usize,
    style: u64,
    clock: Option<String>,
    lines: Vec<Wrapped>,
    /// Where each item's lines are among them, while the row is open.
    spans: Vec<(u64, std::ops::Range<usize>)>,
    /// The lines' marks ([`body_marks`]), once something asked for them.
    marks: Option<Vec<u64>>,
}

/// A line held on a row of the screen at the next draw, so a fold opened or
/// closed moves none of the lines above it, but a content's door, which
/// keeps its own row as the rest comes in or goes above it. A fold closed
/// that would leave blank rows below the end with rows hidden above brings
/// the end down to the last row instead, every line with it, as it was
/// before the fold opened. A fold a follower opened grows as output does, so
/// the end stays on the last row ([`Transcript::opened_at_end`]).
#[derive(Debug, Clone, Copy)]
struct Pin {
    /// The fold, or the content's door (`door`).
    fold: Option<FoldId>,
    door: bool,
    /// The block it's in, and its line there.
    key: u64,
    line: usize,
    /// The row of the area it stays on, above the area when less than 0.
    row: i64,
    /// The fold closed.
    closes: bool,
    /// The view followed the end when the reader toggled the fold.
    follows: bool,
}

/// The control itself, apart from the line it uses to hold its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoldId {
    Row(Target),
    Question { item: u64, index: usize },
}

impl Pin {
    /// What a fold toggled holds, from where its line was (`was`, on the
    /// area's row `row`) and where it is now (`now`). A call, a thinking or a
    /// row folds at its first line, which stays on its row. A content folds
    /// at its last, the door to the rest or the line that closes it, which
    /// stays on its row too, so the rest comes in or goes above it and the
    /// next click there closes or opens it again. A close that would leave
    /// blank rows below the end with rows hidden above brings the end down
    /// instead ([`Pin`]). `closes` says the fold closed.
    fn held(fold: FoldId, was: Option<Fold>, now: Fold, row: i64, closes: bool) -> Self {
        // (A content's door is on another of its lines once it toggled.)
        let door = was.is_some_and(|was| was.block == now.block && was.line != now.line);
        Self {
            fold: Some(fold),
            door,
            key: now.block,
            line: now.line,
            row,
            closes,
            follows: false,
        }
    }
}

/// What the reader did since the view was last drawn. The next draw applies
/// it to their place, after the view's blocks (which may be another
/// view's), and decides what it does there on the layout that applies it,
/// so a click is never judged on the frame before it took effect.
#[derive(Debug, Clone, Copy, Default)]
struct Acted {
    scroll: Scroll,
    /// A fold opened or closed, its line held on the row it was on.
    pin: Option<Pin>,
    /// The button went up after a press that held the view still.
    released: Option<Release>,
    /// The keyboard moved, so its line comes into sight.
    reveal: bool,
}

/// What holds a follower's view above the end, so its frames stay there
/// rather than follow, as on the web page (`Capped` in
/// `web/src/scroll.rs`). Each holds only while what it names still shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Capped {
    /// A fold the follower opened, taller than the screen from its line.
    Fold(FoldId),
    /// A content's door the follower opened.
    Door(FoldId),
    /// The block the follower was put on in another view, where the fold or
    /// the door that took its end off the screen (`by`) doesn't show, while
    /// it's still open with its control in its own view (`home`).
    Block {
        key: u64,
        by: Box<Capped>,
        home: Filter,
    },
}

impl Capped {
    /// The cap of what a follower opened, the fold or the door of `pin`.
    fn of(pin: &Pin) -> Option<Self> {
        let fold = pin.fold?;
        Some(match pin.door {
            true => Self::Door(fold),
            false => Self::Fold(fold),
        })
    }
}

/// What the reader chose, to follow the end or to read. Only their own way
/// toward the end (a scroll down that reaches it, End, Esc, the marker,
/// sending) or away from it (a scroll up or Home that moves a line, the
/// keyboard's line above the screen, a drag that selects text) changes it.
/// Every frame of a follower that nothing holds or caps follows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Choice {
    #[default]
    Follow,
    Read,
}

/// How a press that held the view ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// A click, with no drag. A follower whose end output took off the
    /// screen meanwhile catches up to it.
    Click,
    /// A drag, or a double or triple click, which selects and copies. It
    /// reads, so the selection stays where it is.
    Drag,
}

/// The main view as the reader left it for a worker's, to come back to.
#[derive(Debug, Clone)]
struct Away {
    choice: Choice,
    /// The block they were on and its row, when reading or capped.
    place: Option<(u64, u32)>,
    baseline: Option<Baseline>,
    /// What capped them there, and the view it was opened in.
    capped: Option<(Capped, Filter)>,
}

/// Which way a reveal brought the keyboard's line into sight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Revealed {
    /// From above the screen, to its top row.
    Above,
    /// From below the screen, to its bottom row.
    Below,
}

/// How the reader scrolled since the view was last drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Scroll {
    #[default]
    None,
    /// By this many rows, down when positive.
    By(i64),
    /// To the top, then by this many rows.
    Top(i64),
}

/// What the keyboard is on (Ctrl+G): a block that opens (a Quiet row, a
/// call, a content, a thinking), by its key, or something inside an open
/// Quiet row (a call, a content, a thinking), by the row's key and its item.
/// A row's key is its first call's, so the row and that call are apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Block(u64),
    Inner { row: u64, item: u64 },
}

/// Where a fold opens and closes, with the item whose fold it is, the block it
/// shows in (an open Quiet row's, for an item inside it), and its line
/// there. A click, the keyboard and a selection all find a fold by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fold {
    pub item: u64,
    pub block: u64,
    pub line: usize,
}

/// A question card's question that a click found ([`Transcript::question_at`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionHit {
    /// The card.
    pub item: u64,
    /// The question's id.
    pub id: String,
    /// It waits for its answer.
    pub open: bool,
    /// Its line is cut, or would be but shows whole.
    pub cut: bool,
    index: usize,
    /// Its first line in its card's block, and the area's row it's on.
    line: usize,
    row: i64,
}

/// What a view shows in order, before it's laid out in blocks.
#[derive(Clone)]
enum Placed {
    Entry(usize),
    Quiet(Arc<QuietRow>),
}

/// The key of the "Working…" line, after every item's.
const WORKING_KEY: u64 = u64::MAX;

/// The bit that sets a turn's count of calls (Messages) apart from the
/// Quiet row of its first call, which its key is otherwise.
const COUNT_KEY: u64 = 1 << 63;

/// Whether the block `key` is a turn's count of calls.
fn is_count(key: u64) -> bool {
    key != WORKING_KEY && key & COUNT_KEY != 0
}

/// A turn's calls as the Messages view counts them, on one line where the
/// first one came, or the thinking that led to it ([`quiet::counts`]), and
/// whether the reader opened it.
#[derive(Debug)]
struct Counted {
    count: quiet::Count,
    open: bool,
}

/// Text that hasn't grown for this long, while its agent works, no longer
/// shows that the agent is under way (it may be writing a long call).
const QUIET: Duration = Duration::from_secs(2);

/// What an agent that works is under way with, as its latest items say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Busy {
    /// It waits on its model, and nothing the model sent shows it yet (a
    /// turn began, a call's result went back, an answer came).
    Model,
    /// Its thinking streams (the item's ID).
    Thinking(u64),
    /// Its text streams, last grown at this moment.
    Text(Instant),
    /// A call of its runs, which shows it.
    Tool,
    /// It replied.
    Done,
}

/// What shows that a view's agent is under way, besides its calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Motion {
    /// Its thinking that streams, by ID, the live line, whose spinner turns.
    thinking: Option<u64>,
    /// The "Working…" line, at the end.
    working: bool,
    /// What that line says instead of "Working…" while a call of the agent
    /// runs, in the Messages view or where rows came after the call's
    /// ("Waiting for r91…").
    label: Option<String>,
}

/// A block of lines in the drawn transcript, an item of the feed.
struct Block {
    /// The ID of its (first) item, its key in the feed.
    key: u64,
    shown: Shown,
    /// A blank line before it.
    gap: bool,
    /// A blank line after it, at the end, where a row of its kind would
    /// stand apart from it ([`spacing`]).
    tail: bool,
    /// What its lines are drawn from, besides its items.
    face: Face,
    /// A number for everything its lines are made from, which changes when
    /// they may have.
    sig: u64,
}

impl Block {
    /// A block that isn't an entry or a Quiet row, which stands apart from
    /// nothing.
    fn other(key: u64, shown: Shown, gap: bool) -> Self {
        Self {
            key,
            shown,
            gap,
            tail: false,
            face: Face::default(),
            sig: 0,
        }
    }

    /// Whether it's a Quiet row of several calls.
    fn merged(&self) -> bool {
        matches!(&self.shown, Shown::Quiet(row) if row.merged)
    }
}

/// What an entry's or a Quiet row's lines are drawn from in a view, besides
/// the items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
struct Face {
    open: bool,
    folds: bool,
    status: Option<quiet::WorkerRow>,
    /// A running call's time, or a worker's in its view's heading.
    clock: Option<String>,
    /// For a call that is a worker's row, how the worker stands.
    worker: Option<WorkerFace>,
    /// The questions of a question card shown whole.
    whole: Vec<String>,
}

/// What a worker's row says ([`Going`]), the call's lines being drawn
/// again when it changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
struct WorkerFace {
    /// The worker's ID, which leads the row in bold, once it has one.
    id: Option<String>,
    /// Before the worker has its ID, the columns the ID will take, kept
    /// blank so the words don't move when it comes.
    reserve: usize,
    words: String,
    /// What stands for the words where they don't fit ([`Going::short`]).
    short: Option<String>,
    /// What follows the words ([`worker_facts`]), none for a row that a
    /// later one of its worker stands for.
    facts: Vec<(String, Tone)>,
}

/// Blank rows the end may leave below it while the reader follows. None, so
/// the end stays on the last row: when it gets shorter ("Working…" going, a
/// closing mark re-wrapping a line, a taller window), every line comes down
/// by the rows it lost. A transcript shorter than the screen shows from its
/// start.
const GAP_LIMIT: u32 = 0;

/// The blocks the feed holds, as they were when it last took them.
#[derive(Default)]
struct Laid {
    /// The view they are of.
    filter: Option<Filter>,
    /// The look they were measured in.
    style: u64,
    /// Their keys, in order.
    keys: Vec<u64>,
    /// Each one's item in the feed, and its [`Block::sig`].
    slots: HashMap<u64, (ItemId, u64)>,
}

/// The last frame drawn following, in the view it was. The marker counts
/// the rows of the blocks that came since, newer than the newest item then,
/// wherever they stand, and what the last block then grew by while it
/// stands, of those below the screen's last row. In another view the
/// newest item holds, and the last block is taken again there.
#[derive(Debug, Clone, PartialEq)]
struct Baseline {
    filter: Filter,
    /// The newest item then.
    newest: u64,
    /// The last block then of the agent's output (not "Working…" or a note
    /// waiting at the end), and its height at `width`. A fold the reader
    /// toggles in it takes its height again, keeping what it had grown by.
    key: Option<u64>,
    height: usize,
    width: usize,
    /// What it had grown by at the last frame, which another width keeps.
    grown: usize,
}

/// A row of the screen, with the block it shows, and which of its lines (the
/// blank line before a block, when it has one, is line 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowRef {
    key: u64,
    line: usize,
    /// The line's mark ([`row_mark`]).
    mark: u64,
    /// The blank line before the block.
    gap: bool,
}

/// A place in the transcript's text, a block (by its key), a line of it as
/// last drawn, with that line's mark ([`row_mark`]), and a column. It
/// stays on its text as the screen scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub key: u64,
    pub line: usize,
    mark: u64,
    pub col: usize,
    /// Where it is in the block's text ([`Spot::at`]).
    at: u64,
}

/// A place in the text that keeps its text at any width, a block (by its
/// key) and where in the block's text it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spot {
    key: u64,
    /// Twice the characters of text before it ([`text_cells`]), and one
    /// more when it's on a character rather than in the space before one.
    at: u64,
}

/// Text the reader highlighted with the mouse, from where the drag began
/// (`anchor`) to where it is (`head`), in the view it was made in.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    anchor: Spot,
    head: Spot,
    filter: Filter,
}

/// What was drawn where, for the mouse.
#[derive(Debug, Clone, Default)]
pub struct Drawn {
    /// The transcript's area.
    pub area: Rect,
    /// What each row of the area shows.
    rows: Vec<Option<RowRef>>,
    /// Each row's characters of text ([`text_cells`]).
    texts: Vec<Vec<(usize, usize)>>,
    /// The "new" marker's area, while it shows.
    pub marker: Option<Rect>,
    /// The keys of the counted turns' lines.
    counters: Vec<u64>,
    /// The lines on the screen that move, drawn again at the next frame.
    pub moving: Vec<Moving>,
}

/// A line that moves, its spinner at `at` and the highlight over the word
/// of `width` columns after it ([`motion::paint`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moving {
    pub at: (u16, u16),
    pub width: usize,
}

impl Moving {
    /// The cells it paints.
    pub fn area(&self) -> Rect {
        let width = u16::try_from(self.width.saturating_add(2)).unwrap_or(u16::MAX);
        Rect::new(self.at.0, self.at.1, width, 1)
    }
}

impl Drawn {
    /// The block on the screen's row `y` (not the blank line before it).
    pub fn key_at(&self, x: u16, y: u16) -> Option<u64> {
        self.row_at(x, y).map(|row| row.key)
    }

    /// The block's line on the screen's row `y` (not the blank line
    /// before it).
    fn row_at(&self, x: u16, y: u16) -> Option<RowRef> {
        if !self.area.contains(termelon::layout::Position { x, y }) {
            return None;
        }
        self.rows
            .get((y - self.area.y) as usize)
            .copied()
            .flatten()
            .filter(|row| !row.gap)
    }
}

/// The transcript.
pub struct Transcript {
    entries: VecDeque<Entry>,
    workers: Vec<WorkerSummary>,
    /// The view's blocks as the feed's items, with the reader's place.
    view: FeedView<u64>,
    /// The blocks the feed holds.
    laid: Laid,
    /// The last frame drawn following. The marker counts what came since.
    baseline: Option<Baseline>,
    /// Whether the reader chose to follow the end or to read.
    choice: Choice,
    /// What holds a follower above the end, if anything does.
    capped: Option<Capped>,
    /// The frame followed when the press that holds the view began.
    held_following: bool,
    /// The block the reader was on when they last went to another view,
    /// and its row, kept until they move, so the way back through the
    /// views comes to it again.
    left: Option<(u64, u32)>,
    /// The cap that held a follower on the block it left and the view it
    /// was opened in, which holds it there again in another view
    /// ([`Transcript::cap_on_block`]).
    left_cap: Option<(Capped, Filter)>,
    /// Another view placed the reader on their block in this frame.
    switched: bool,
    /// The main view as the reader left it for a worker's.
    main: Option<Away>,
    /// The session's banner, which opens the main transcript.
    pub banner: Option<Banner>,
    /// The text highlighted with the mouse.
    pub selection: Option<Selection>,
    /// The view holds still (a drag selects text). It doesn't follow new
    /// output, even at the bottom.
    hold: bool,
    /// The lines drawn last, by row.
    pub drawn: Drawn,
    /// What the reader did since the last draw.
    acted: Acted,
    /// The agents' thinking shows whole from the start (`--show-thinking`),
    /// instead of folded to its first line.
    open_thinking: bool,
    /// Since when the main agent works (Unix milliseconds), while it isn't
    /// waiting for the user's answer.
    pub working: Option<i64>,
    /// The view's height before it got shorter (a panel below opened), and
    /// the blank rows below the end then, which a reader keeps as it gets
    /// taller again. Blank beyond them that a taller view would show while
    /// rows are hidden above shows earlier rows instead.
    shrunk: Option<(u16, u32)>,
    /// What showed that the agent was under way, as the blocks were last
    /// made.
    motion: Motion,
    /// The Quiet view's rows the reader opened, by their first call.
    quiet_open: HashSet<u64>,
    /// The Quiet view's rows of one call the reader opened, by that call,
    /// which keep their form ([`quiet::Call::sealed`]), and the thoughts the
    /// reader opened on lines of their own, which stay there.
    quiet_sealed: HashSet<u64>,
    /// The turns whose count of calls the reader opened in the Messages
    /// view, by their first call.
    counts_open: HashSet<u64>,
    /// The calls that have content, a block of their result.
    contents: HashSet<u64>,
    /// The Quiet view's rows' lines as last drawn, by their first call.
    quiet_cache: HashMap<u64, QuietCached>,
    /// One more each time an item comes, changes or goes.
    generation: u64,
    /// The Quiet view's order as last worked out, for a view and a
    /// generation. It's worked out again only when the items change.
    quiet_order: Option<(Filter, u64, Arc<Vec<Placed>>)>,
    /// The workers' rows as last worked out, for a generation.
    workers_laid: std::cell::RefCell<Option<(u64, worker_rows::Rows)>>,
    /// The row the keyboard is on (Ctrl+G). It shows in the selection's
    /// colour, and the view keeps it in sight.
    pub focus: Option<Target>,
    /// The width the blocks were last made for, which decides what a line
    /// cuts and so what opens.
    width: usize,
    /// The rows of the screen the transcript was last drawn on (0 before
    /// the first), which decide whether the end has room for its blank row.
    height: usize,
    /// The last block as last drawn has a blank row below it.
    tail: bool,
}

impl Default for Transcript {
    fn default() -> Self {
        Self::new()
    }
}

impl Transcript {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            workers: Vec::new(),
            view: new_view(),
            laid: Laid::default(),
            baseline: None,
            choice: Choice::Follow,
            capped: None,
            left_cap: None,
            held_following: false,
            left: None,
            switched: false,
            main: None,
            banner: None,
            selection: None,
            hold: false,
            drawn: Drawn::default(),
            acted: Acted::default(),
            open_thinking: false,
            working: None,
            shrunk: None,
            motion: Motion::default(),
            quiet_open: HashSet::new(),
            quiet_sealed: HashSet::new(),
            counts_open: HashSet::new(),
            contents: HashSet::new(),
            quiet_cache: HashMap::new(),
            generation: 0,
            quiet_order: None,
            workers_laid: std::cell::RefCell::new(None),
            focus: None,
            width: 0,
            height: 0,
            tail: false,
        }
    }

    /// Shows the agents' thinking whole (`open`) or folded, from now on and
    /// in the items already there.
    pub fn set_open_thinking(&mut self, open: bool) {
        self.open_thinking = open;
        for entry in &mut self.entries {
            if entry.item.kind == Kind::Thinking {
                entry.open = open;
                entry.touch();
            }
        }
    }

    /// An entry for `item`, where an agent's thinking opens as `open_thinking`
    /// says, and a command shows its output in the Full view, as a code run
    /// shows its code, its calls and its result.
    fn entry(&self, item: Item) -> Entry {
        let item = for_terminal(item);
        let open = match item.kind {
            Kind::Thinking => self.open_thinking,
            Kind::Call => item
                .act
                .as_ref()
                .is_some_and(|act| matches!(act.kind, ActKind::Command | ActKind::Code)),
            _ => false,
        };
        Entry {
            open,
            ..Entry::new(item)
        }
    }

    /// Notes the calls that have content, from the entries.
    fn note_contents(&mut self) {
        self.contents = self
            .entries
            .iter()
            .filter(|entry| entry.item.kind == Kind::Result)
            .filter_map(|entry| entry.item.call)
            .collect();
    }

    /// What `filter`'s view does with `item`. A view shows its agent's own
    /// items by its rule, and the agent's own workers as their reports and
    /// their messages to it, each a row that opens to its words, a
    /// message's content under it while it's open. The rest of a worker's,
    /// its text, its calls, its conversation with the user and its workers,
    /// is its own view's.
    fn shows(&self, filter: &Filter, item: &Item) -> Show {
        // A call that set the worker going stands for its placeholder.
        if item.kind == Kind::WorkerLine && self.covered(item) {
            return Show::Hidden;
        }
        if filter.owns(item) {
            // A worker's row opens to what the worker was asked in every
            // view.
            if item.kind == Kind::Result
                && item
                    .call
                    .and_then(|call| self.item(call))
                    .is_some_and(|call| going(call).is_some())
            {
                return Show::Item;
            }
            return filter.view().shows(item);
        }
        let status = |item: &Item| self.status_row(item, filter).is_some();
        let content = item.kind == Kind::Result
            && item
                .call
                .and_then(|call| self.item(call))
                .is_some_and(status);
        if status(item) || content {
            Show::Item
        } else {
            Show::Hidden
        }
    }

    /// The row of `item` in `filter`'s view when it is a report or a
    /// message to its lead of one of the view's agent's own workers
    /// ([`quiet::WorkerRow`]).
    fn status_row(&self, item: &Item, filter: &Filter) -> Option<quiet::WorkerRow> {
        let lead = filter.agent();
        if filter.owns(item) || self.lead_of(&item.agent) != lead {
            return None;
        }
        quiet::WorkerRow::of(
            item.kind,
            item.act.as_ref(),
            item.status,
            item.outcome.as_deref(),
            lead,
        )
    }

    /// The workers' rows among the items ([`worker_rows::Rows`]), worked
    /// out once for each generation of them.
    fn worker_rows(&self) -> std::cell::Ref<'_, worker_rows::Rows> {
        let fresh = self
            .workers_laid
            .borrow()
            .as_ref()
            .is_some_and(|(generation, _)| *generation == self.generation);
        if !fresh {
            let rows = worker_rows::rows(self.entries.iter().map(|entry| &entry.item));
            *self.workers_laid.borrow_mut() = Some((self.generation, rows));
        }
        std::cell::Ref::map(self.workers_laid.borrow(), |rows| {
            &rows.as_ref().expect("made above").1
        })
    }

    /// The latest row of each worker, by the worker's ID, which alone says
    /// how the worker stands.
    fn latest_rows(&self) -> HashMap<String, u64> {
        self.worker_rows().latest.clone()
    }

    /// Whether a call of the worker's lead stands for the worker's
    /// placeholder `line`, so it doesn't show.
    fn covered(&self, line: &Item) -> bool {
        self.worker_rows().covered.contains(&line.id)
    }

    /// What the worker's row that `item` is says, from the worker's summary
    /// once the worker has one. That is its ID and title, and how it stands
    /// where this is its latest row. A start that runs says so with its
    /// time (`clock`), and one that failed with nothing to open (`folds`)
    /// says its outcome.
    fn worker_face(
        &self,
        item: &Item,
        going: Going<'_>,
        latest: &HashMap<String, u64>,
        clock: Option<&str>,
        folds: bool,
    ) -> WorkerFace {
        let summary = going.worker().and_then(|id| self.worker(id));
        let task = item.task_title.as_deref().unwrap_or_default();
        let (id, words) = going.words(task, summary.map(|summary| summary.title.as_str()));
        let facts = match (going.worker(), summary) {
            (None, _) if item.status == Some(CallStatus::Running) => {
                let mut facts = vec![(worker_rows::STARTING.to_string(), Tone::Muted)];
                facts.extend(clock.map(|clock| (clock.to_string(), Tone::Muted)));
                facts
            }
            (None, _) if item.status == Some(CallStatus::Failed) && !folds => item
                .outcome
                .iter()
                .map(|outcome| (outcome.clone(), Tone::Failed))
                .collect(),
            (Some(worker), Some(summary)) if latest.get(worker) == Some(&item.id) => {
                worker_facts(summary.state, summary.tool_calls, worker_time(summary))
            }
            _ => Vec::new(),
        };
        // A start keeps the columns of the ID it will get, the next of the
        // session's numbers after those of the starts that run before it.
        let reserve = match going {
            Going::Start(None) => {
                let numbered = self
                    .workers
                    .iter()
                    .filter_map(|worker| worker.id.strip_prefix('r')?.parse::<u64>().ok())
                    .max()
                    .unwrap_or(0);
                let before = self
                    .entries
                    .iter()
                    .take_while(|entry| entry.item.id < item.id)
                    .filter(|entry| {
                        worker_rows::going(&entry.item) == Some(Going::Start(None))
                            && entry.item.status == Some(CallStatus::Running)
                    })
                    .count() as u64;
                text_width(&format!("r{}", numbered + before + 1))
            }
            _ => 0,
        };
        WorkerFace {
            id: id.map(str::to_string),
            reserve,
            words: rendered(&words),
            short: going.short().map(str::to_string),
            facts,
        }
    }

    /// The agent that started the worker `agent`, its lead, which is the
    /// main agent unless a worker started it.
    fn lead_of(&self, agent: &str) -> &str {
        self.worker(agent)
            .and_then(|worker| worker.parent.as_deref())
            .unwrap_or(MAIN_AGENT)
    }

    /// Whether `item`'s block opens and closes in `filter`'s view, as it
    /// does in every view ([`Transcript::folds`]), or as a worker's row
    /// there, a report that has words and a message whose content came.
    fn folds_in(&self, item: &Item, filter: &Filter) -> bool {
        match self.status_row(item, filter) {
            Some(quiet::WorkerRow::Reported) => !item.text.trim().is_empty(),
            Some(row @ quiet::WorkerRow::Message(_)) => {
                self.contents.contains(&item.id) || status_cut(item, row, self.width)
            }
            // (A worker's call names its worker in any view but its own.)
            None => self.folds(
                item,
                !(item.is_main() || matches!(filter, Filter::Worker(..))),
            ),
        }
    }

    /// Whether `item`'s block opens and closes. A call does when it has a
    /// detail or content or its line cuts its words, a content when its
    /// preview leaves some out, and an agent's thinking when its first line
    /// leaves some out, at the width the blocks are made for, where its
    /// line names its worker (`who`) or not.
    fn folds(&self, item: &Item, who: bool) -> bool {
        match item.kind {
            Kind::Thinking => self.cuts(item, self.width, false, false),
            // (A worker's row opens only to the content of its result. Its
            // line's words never show whole there, and a start or a message
            // has no detail.)
            Kind::Call if going(item).is_some() => self.contents.contains(&item.id),
            Kind::Call => {
                item.detail.is_some()
                    || self.contents.contains(&item.id)
                    || self.cuts(item, self.width, false, who)
            }
            // (A content stands a margin in, as a call's rail.)
            Kind::Result => self.cuts(item, self.width.saturating_sub(MARGIN).max(1), false, false),
            _ => false,
        }
    }

    /// [`Transcript::folds`] for `item` inside an open Quiet row, whose
    /// lines are a rail's width narrower, and inside a `merged` row a
    /// call's content another margin in, as [`Self::quiet_lines`] draws
    /// them.
    fn folds_inside(&self, item: &Item, merged: bool) -> bool {
        let width = self.width.saturating_sub(MARGIN);
        match item.kind {
            Kind::Thinking => self.cuts(item, width, true, false),
            Kind::Call => {
                item.detail.is_some()
                    || self.contents.contains(&item.id)
                    || self.cuts(item, width, true, false)
            }
            Kind::Result => {
                let width = match merged {
                    true => width.saturating_sub(MARGIN),
                    false => width,
                };
                self.cuts(item, width.max(1), true, false)
            }
            _ => false,
        }
    }

    /// Whether the item `id` is inside an open Quiet row of several calls
    /// in `filter`'s view.
    fn inside_merged(&mut self, id: u64, filter: &Filter, theme: &Theme) -> bool {
        let width = self.drawn.area.width as usize;
        let blocks = self.blocks(filter, theme, width);
        blocks
            .iter()
            .find(|block| self.inner_line(block, id).is_some())
            .is_some_and(Block::merged)
    }

    /// Whether the line of `item`, a thinking or a call, at `width` (inside
    /// a Quiet row's rail, or not, naming its worker or not) leaves out some
    /// of what it says, kept with its entry until the item changes.
    fn cuts(&self, item: &Item, width: usize, inside: bool, who: bool) -> bool {
        let cuts = || match item.kind {
            Kind::Thinking => thought_has_more(&item.text, width),
            Kind::Result => content_cut(item, width),
            _ => call_cut(item, width, who, inside),
        };
        let Some(entry) = self.index(item.id).map(|at| &self.entries[at]) else {
            return cuts();
        };
        if let Some((at, within, named, cut)) = entry.cuts.get()
            && (at, within, named) == (width, inside, who)
        {
            return cut;
        }
        let cut = cuts();
        entry.cuts.set(Some((width, inside, who, cut)));
        cut
    }

    /// Starts over from the feed's `snapshot` (when a client starts, or
    /// fell behind). The reading position and selection stay on their
    /// items.
    pub fn reset(&mut self, snapshot: Snapshot) {
        self.generation += 1;
        self.quiet_cache.clear();
        self.entries = snapshot
            .items
            .into_iter()
            .map(|item| self.entry(item))
            .collect();
        self.workers = snapshot.workers;
        self.trim();
        self.note_contents();
    }

    /// Takes the feed's `update`.
    pub fn apply(&mut self, update: Update) {
        // (Streamed text and summaries leave the items' order as it is.)
        if matches!(
            update,
            Update::Item(_) | Update::Change(_) | Update::Truncate { .. } | Update::Remove { .. }
        ) {
            self.generation += 1;
        }
        match update {
            Update::Item(item) => {
                // A call's content came, so its line opens.
                if item.kind == Kind::Result
                    && let Some(call) = item.call
                {
                    self.contents.insert(call);
                    if let Some(entry) = self.find_mut(call) {
                        entry.touch();
                    }
                }
                let entry = self.entry(item);
                self.entries.push_back(entry);
                self.trim();
            }
            // (Text added at an item's end leaves what is highlighted
            // where it is, so a drag over streaming text still copies it.)
            Update::Append { id, text } => {
                if let Some(entry) = self.find_mut(id) {
                    entry.item.text.push_str(&text);
                    entry.touch();
                    entry.changed = Instant::now();
                }
            }
            Update::Change(item) => {
                self.changed(item.id);
                let id = item.id;
                let run = item
                    .act
                    .as_ref()
                    .is_some_and(|act| act.kind == ActKind::Code);
                if let Some(entry) = self.find_mut(id) {
                    entry.item = for_terminal(item);
                    entry.touch();
                    entry.changed = Instant::now();
                }
                // A code run's calls show after its code.
                if run
                    && let Some(at) = self.index(id)
                    && let Some(code) = self.entries.iter_mut().skip(at + 1).find(|entry| {
                        entry.item.call == Some(id) && entry.item.content == Some(ContentKind::Code)
                    })
                {
                    code.touch();
                }
            }
            Update::Worker(summary) => match self.workers.iter_mut().find(|w| w.id == summary.id) {
                Some(worker) => *worker = summary,
                None => self.workers.push(summary),
            },
            Update::WorkerEnded { .. } => {}
            Update::Activity => {}
            // The main agent's items from `from` on are gone.
            Update::Truncate { from } => {
                self.entries
                    .retain(|entry| entry.item.id < from || !entry.item.is_main());
                self.selection = None;
                self.note_contents();
            }
            Update::Remove { id } => {
                self.changed(id);
                self.entries.retain(|entry| entry.item.id != id);
                self.note_contents();
            }
            // A moved call's line follows its job through its changes.
            Update::Job(_) => {}
        }
    }

    /// The item `id` changes (a call's outcome came). A selection over it
    /// may no longer be on the text it highlighted, so it goes.
    fn changed(&mut self, id: u64) {
        if let Some(selection) = &self.selection {
            let (a, b) = (selection.anchor.key, selection.head.key);
            if a.min(b) <= id && id <= a.max(b) {
                self.selection = None;
            }
        }
    }

    /// Keeps as many items as the feed does, the main agent's and the
    /// workers' each, and the latest whole outputs.
    fn trim(&mut self) {
        let mut wholes = 0;
        for entry in self.entries.iter_mut().rev() {
            wholes += entry.item.whole_size();
            if wholes > WHOLES_KEPT && entry.item.whole.take().is_some() {
                entry.open = false;
                entry.touch();
            }
        }
        let main = self.entries.iter().filter(|e| e.item.is_main()).count();
        let mut drop_main = main.saturating_sub(KEPT);
        let mut drop_workers = (self.entries.len() - main).saturating_sub(KEPT);
        if drop_main + drop_workers == 0 {
            return;
        }
        self.entries.retain(|entry| {
            let drop = if entry.item.is_main() {
                &mut drop_main
            } else {
                &mut drop_workers
            };
            if *drop > 0 {
                *drop -= 1;
                false
            } else {
                true
            }
        });
    }

    fn index(&self, id: u64) -> Option<usize> {
        self.entries.binary_search_by_key(&id, |e| e.item.id).ok()
    }

    fn find_mut(&mut self, id: u64) -> Option<&mut Entry> {
        let index = self.index(id)?;
        self.entries.get_mut(index)
    }

    /// The item `id`, while it is kept.
    pub fn item(&self, id: u64) -> Option<&Item> {
        self.index(id).map(|index| &self.entries[index].item)
    }

    pub fn workers(&self) -> &[WorkerSummary] {
        &self.workers
    }

    pub fn worker(&self, id: &str) -> Option<&WorkerSummary> {
        self.workers.iter().find(|worker| worker.id == id)
    }

    /// The main agent's last reply.
    pub fn last_reply(&self) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.item.is_main() && e.item.kind == Kind::Reply)
            .map(|e| e.item.text.as_str())
    }

    /// Whether the last frame followed the bottom.
    pub fn following(&self) -> bool {
        self.view.feed().is_following()
    }

    /// Whether the reader chose to read rather than follow the end, by a
    /// scroll up or Home that moved a line or the keyboard's line going
    /// above the screen (tests).
    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        self.choice == Choice::Read
    }

    /// The key of the block at the top of the screen and how many of its
    /// lines are above it, unless the transcript follows the bottom.
    #[cfg(feature = "dbg-snapshot")]
    pub fn reading_position(&self) -> Option<(u64, usize)> {
        match self.view.feed().anchor() {
            Anchor::At { item, offset, .. } => self
                .view
                .feed()
                .key(item)
                .map(|key| (*key, offset as usize)),
            _ => None,
        }
    }

    /// Goes to the end and follows it, closing the blank rows below it (End,
    /// the marker, sending), also during a drag, whose release the terminal
    /// may never report. What the reader asked for before it in this frame
    /// is dropped.
    pub fn follow(&mut self) {
        self.view.feed_mut().follow();
        self.chose_to_follow();
    }

    /// Esc. A reader follows again, from where they are where the end shows
    /// and at the end where it doesn't, and blank rows below the end with
    /// rows hidden above close. A hold ends, and a scroll asked for before
    /// it in this frame goes. False when the view already followed, so Esc
    /// had nothing to do here.
    pub fn escape(&mut self) -> bool {
        if !self.hold
            && self.choice == Choice::Follow
            && self.following()
            && self.acted.scroll == Scroll::None
        {
            return false;
        }
        self.view.feed_mut().follow_in_place();
        self.chose_to_follow();
        true
    }

    /// The reader chose to follow, with what they asked for before in this
    /// frame dropped and any hold ended.
    fn chose_to_follow(&mut self) {
        self.choice = Choice::Follow;
        self.capped = None;
        self.left = None;
        self.acted = Acted {
            reveal: self.acted.reveal,
            ..Acted::default()
        };
        self.hold = false;
    }

    /// The main view as the reader leaves it for a worker's, which opens at
    /// its end, following.
    pub fn leave_main(&mut self) {
        let place = self.away_place();
        self.main = Some(Away {
            choice: self.choice,
            place,
            baseline: self.baseline.clone(),
            capped: self.homed(self.capped.clone()),
        });
        self.follow();
    }

    /// Back to the main view from a worker's, as the reader left it. A
    /// follower whose view followed is at its end. A reader is on their
    /// block, with the marker counting what came since, and so is a follower
    /// that a fold or a door capped there, while it holds. Any other
    /// follower catches up with the end.
    pub fn back_to_main(&mut self) {
        let away = self.main.take();
        self.follow();
        if let Some(away) = away
            && away.place.is_some()
        {
            self.choice = away.choice;
            self.left = away.place;
            self.left_cap = away.capped;
            self.baseline = away.baseline;
        }
    }

    /// The block the reader is on and its row, unless the view follows,
    /// for another view to put them on. (A follower whose fold took the end
    /// off the screen is on a block too.)
    fn away_place(&self) -> Option<(u64, u32)> {
        if self.left.is_some() || !self.following() {
            self.reader_place()
        } else {
            None
        }
    }

    /// The block the reader is on and its row, the one they left at the last
    /// view switch while they haven't moved since.
    fn reader_place(&self) -> Option<(u64, u32)> {
        self.left.or_else(|| {
            let feed = self.view.feed();
            match feed.anchor() {
                Anchor::At { item, offset, .. } => feed.key(item).map(|key| (*key, offset)),
                _ => None,
            }
        })
    }

    /// Scrolls by `lines` (up when negative) at the next draw.
    pub fn scroll(&mut self, lines: i64) {
        self.acted.scroll = match self.acted.scroll {
            Scroll::None => Scroll::By(lines),
            Scroll::By(by) => Scroll::By(by.saturating_add(lines)),
            Scroll::Top(by) => Scroll::Top(by.saturating_add(lines)),
        };
    }

    /// Whether the block `key` (as drawn last) is a turn's counted calls.
    pub fn is_counter(&self, key: u64) -> bool {
        self.drawn.counters.contains(&key)
    }

    /// Opens or closes the turn's count of calls `key` (Messages), its line
    /// held on the screen's row `y` at the next draw, so what it opens to
    /// comes below it.
    pub fn toggle_count(&mut self, key: u64, y: u16) {
        self.open_count(key, None);
        let row = y.saturating_sub(self.drawn.area.y) as usize;
        if let Some(at) = self.drawn.rows.get(row).copied().flatten()
            && at.key == key
        {
            self.acted.pin = Some(Pin {
                fold: Some(FoldId::Row(Target::Block(key))),
                door: false,
                key,
                line: at.line,
                row: row as i64,
                closes: !self.counts_open.contains(&(key & !COUNT_KEY)),
                follows: self.at_end(),
            });
        }
    }

    /// Whether the reader followed the end when they toggled a fold. That is
    /// the last frame drawn following, for a key. For a click, whose press
    /// held the view, it's the reader choosing to follow, with the end down
    /// to its blank row on the last frame or on the frame of the press (as
    /// output may have taken it off the screen since).
    fn at_end(&self) -> bool {
        self.choice == Choice::Follow
            && (self.following()
                || (self.acted.released.is_some() && (self.held_following || self.end_within(0))))
    }

    /// Opens (`Some(true)`), closes (`Some(false)`) or toggles (`None`) the
    /// turn's count of calls `key` (Messages), and returns whether it changed.
    fn open_count(&mut self, key: u64, open: Option<bool>) -> bool {
        let first = key & !COUNT_KEY;
        let now = self.counts_open.contains(&first);
        if open.unwrap_or(!now) == now {
            return false;
        }
        if now {
            self.counts_open.remove(&first);
        } else {
            self.counts_open.insert(first);
        }
        self.generation += 1;
        true
    }

    /// Makes the latest item's text look as if it stopped growing a while
    /// ago (tests).
    #[cfg(test)]
    pub(super) fn quiet_text(&mut self) {
        if let Some(entry) = self.entries.back_mut() {
            entry.changed -= QUIET;
        }
    }

    /// Makes the item `id`'s text look as if it stopped growing a while ago
    /// (tests).
    #[cfg(test)]
    pub(super) fn quiet_item(&mut self, id: u64) {
        if let Some(entry) = self.find_mut(id) {
            entry.changed -= QUIET;
        }
    }

    /// Scrolls to the top at the next draw.
    pub fn top(&mut self) {
        self.acted.scroll = Scroll::Top(0);
    }

    /// What the agent `agent` is under way with while it works (its turn
    /// began at `since`, in Unix milliseconds), as its latest items say.
    fn busy(&self, agent: &str, since: i64) -> Busy {
        // The calls of one response may run side by side, so one that ended
        // doesn't mean the others did.
        let mut after_call = false;
        for entry in self.entries.iter().rev() {
            let item = &entry.item;
            if item.agent != agent || item.pending {
                continue;
            }
            match item.kind {
                Kind::Call if item.status == Some(CallStatus::Running) => return Busy::Tool,
                Kind::Call | Kind::Result => after_call = true,
                // Arko's lines, a command's output, the workers' places and
                // what the user typed beside the agent's work.
                Kind::Notice | Kind::Output | Kind::WorkerLine => {}
                Kind::User
                    if matches!(item.delivery, Some(Delivery::Command | Delivery::Queued)) => {}
                _ if after_call => return Busy::Model,
                Kind::Thinking => return Busy::Thinking(item.id),
                Kind::Text => return Busy::Text(entry.changed),
                Kind::Reply => return Busy::Done,
                // The end of a turn before this one began (a turn without a
                // message, when the workers' news came), or of this one.
                Kind::Turn if item.at < since => return Busy::Model,
                Kind::Turn => return Busy::Done,
                _ => return Busy::Model,
            }
        }
        Busy::Model
    }

    /// What shows that the agent of `filter`'s view is under way, besides
    /// its calls, which is its thinking as it streams, or else "Working…" while it
    /// waits on its model with nothing else to show. `opened` holds the
    /// entries Messages shows as Quiet does, where a turn's count is open.
    fn motion(&self, filter: &Filter, opened: &HashSet<usize>) -> Motion {
        let Some((agent, since)) = self.under_way(filter) else {
            return Motion::default();
        };
        // (The Messages view leaves the agent's thinking out, but where its
        // turn's count is open.)
        let thinking_shown = |id: u64| {
            filter.view() != View::Messages || self.index(id).is_some_and(|at| opened.contains(&at))
        };
        // (A call of the agent's that runs, which rows came after, such as
        // its lead's message, is what the line says.)
        let working = |working| Motion {
            working,
            label: self.doing(agent),
            ..Motion::default()
        };
        match self.busy(agent, since) {
            Busy::Model => working(true),
            Busy::Text(grown) => working(grown.elapsed() >= QUIET),
            // The thinking that streams is the live line itself. (It stands
            // on a line of its own until the next call comes.)
            Busy::Thinking(id) if thinking_shown(id) => Motion {
                thinking: Some(id),
                ..Motion::default()
            },
            Busy::Thinking(_) => working(true),
            // The Messages view counts calls, so the line says what the
            // agent's call does while it runs, unless its turn's count is
            // open, where its row shows that, or it is a worker's row,
            // which Messages shows too.
            Busy::Tool
                if filter.view() == View::Messages
                    && !self.running(agent).is_some_and(|at| {
                        opened.contains(&at) || going(&self.entries[at].item).is_some()
                    }) =>
            {
                Motion {
                    working: true,
                    label: self.doing(agent),
                    ..Motion::default()
                }
            }
            Busy::Tool | Busy::Done => Motion::default(),
        }
    }

    /// What the latest call of `agent` that runs does ("Running cargo
    /// test…").
    fn doing(&self, agent: &str) -> Option<String> {
        self.running(agent)
            .and_then(|at| self.entries[at].item.act.as_ref())
            .map(|act| format!("{}…", quiet::doing(act)))
    }

    /// Whether rows came after the block among `blocks` that holds the
    /// entry `at` (a call that runs), besides the agent's own work (its
    /// other calls side by side with it and their results). A note waiting
    /// at the end is such a row, as it is for the call's Quiet row
    /// ([`quiet::Step::Aside`]), so the live line stands below it from the
    /// start and the note keeps its row as the call ends. True where no
    /// block holds it, as for a long call that waits to join the Quiet row
    /// before it ([`quiet::STAND`]), so the line stands at the end.
    fn came_after(&self, blocks: &[Block], at: usize) -> bool {
        let Some(holder) = blocks.iter().rposition(|block| match &block.shown {
            Shown::Entry(index) => *index == at,
            Shown::Quiet(row) => row.members.contains(&at),
            _ => false,
        }) else {
            return true;
        };
        blocks[holder + 1..].iter().any(|block| match &block.shown {
            Shown::Entry(index) => {
                !matches!(self.entries[*index].item.kind, Kind::Call | Kind::Result)
            }
            Shown::Quiet(_) | Shown::Counter { .. } => false,
            _ => true,
        })
    }

    /// The entry of the latest call of `agent` that runs.
    fn running(&self, agent: &str) -> Option<usize> {
        self.entries.iter().rposition(|entry| {
            let item = &entry.item;
            item.agent == agent
                && item.kind == Kind::Call
                && item.status == Some(CallStatus::Running)
        })
    }

    /// The entry of the latest call of `agent` that runs and that a block
    /// among `blocks` shows, else of the latest that runs, which shows
    /// nowhere yet ([`quiet::STAND`]). A row of the agent's that runs at the
    /// end is the live line, also while a call beside it waits.
    fn running_shown(&self, agent: &str, blocks: &[Block]) -> Option<usize> {
        let shown: HashSet<usize> = blocks
            .iter()
            .flat_map(|block| match &block.shown {
                Shown::Entry(index) => vec![*index],
                Shown::Quiet(row) => row.members.clone(),
                _ => Vec::new(),
            })
            .collect();
        let running = |entry: &Entry| {
            let item = &entry.item;
            item.agent == agent
                && item.kind == Kind::Call
                && item.status == Some(CallStatus::Running)
        };
        self.entries
            .iter()
            .enumerate()
            .rev()
            .find(|(at, entry)| running(entry) && shown.contains(at))
            .map(|(at, _)| at)
            .or_else(|| self.running(agent))
    }

    /// The agent of `filter`'s view and when its turn began (Unix
    /// milliseconds), while it works.
    fn under_way<'a>(&self, filter: &'a Filter) -> Option<(&'a str, i64)> {
        match filter {
            Filter::Main(_) => self.working.map(|since| (MAIN_AGENT, since)),
            Filter::Worker(id, _) => self
                .worker(id)
                .filter(|worker| worker.state == WorkerState::Running)
                .map(|_| (id.as_str(), i64::MIN)),
        }
    }

    /// The blocks of `filter`'s view of the items, at `width`, in order. It
    /// wraps none of their lines but an open block's among the work, whose
    /// neighbours stand apart from it when it shows more than one line.
    fn blocks(&mut self, filter: &Filter, theme: &Theme, width: usize) -> Vec<Block> {
        self.width = width;
        // A worker's own view doesn't name it on every line.
        let own = matches!(filter, Filter::Worker(..));
        let mut blocks: Vec<Block> = Vec::new();
        // (Key 0 is before every item. It scrolls away with them.)
        if let (Filter::Main(_), Some(_)) = (filter, &self.banner) {
            blocks.push(Block::other(0, Shown::Banner, false));
        }
        if let Filter::Worker(id, _) = filter
            && let Some(worker) = self.worker(id)
        {
            // (Its time is one of the things its lines are made from.)
            let mut heading = Block::other(0, Shown::Heading(worker.id.clone()), false);
            heading.face.clock = worker_time(worker);
            blocks.push(heading);
        }
        // The Messages view counts each turn's tool activity on one line,
        // where the activity began. A count that's open shows the turn's
        // Quiet rows, each where it came.
        let (counts, opened) = self.counted(filter);
        let as_quiet = filter.in_view(View::Quiet);
        // What the block before is, for the space above the next, which the
        // shared table gives (`spacing`). The banner and a worker's heading
        // read as what is said. The first block of all has nothing drawn
        // above it, so it starts at the screen's top.
        let mut last: Option<Class> = blocks.first().map(|_| Class::Said);
        // Whether the block before is a command's output.
        let mut last_output = false;
        let apart = |above: Option<Class>, below: Class| {
            above.is_some_and(|above| spacing::gap(Above::Row(above), Below::Row(below)).rows() > 0)
        };
        let now = super::clock::now_ms();
        let quiet = filter.view() == View::Quiet;
        let placed: Arc<Vec<Placed>> = if quiet || !opened.is_empty() {
            match &self.quiet_order {
                Some((seen, generation, placed))
                    if seen == filter && *generation == self.generation =>
                {
                    placed.clone()
                }
                _ => {
                    let placed = Arc::new(self.quiet_placed(filter, &counts, &opened));
                    self.quiet_order = Some((filter.clone(), self.generation, placed.clone()));
                    placed
                }
            }
        } else {
            Arc::new(self.order().into_iter().map(Placed::Entry).collect())
        };
        // (Before the lines, because the thinking that streams has the
        // spinner.)
        self.motion = self.motion(filter, &opened);
        let latest = self.latest_rows();
        for placed in placed.iter() {
            let (index, shown) = match placed {
                Placed::Quiet(row) => (row.members[0], Some(Shown::Quiet(row.clone()))),
                Placed::Entry(index) => (*index, None),
            };
            let item = &self.entries[index].item;
            let opens = opened.contains(&index);
            if let Some(Counted { count, open }) = counts.get(&item.id) {
                let gap = apart(last, Class::Work);
                let counter = Shown::Counter {
                    calls: count.calls,
                    failed: count.failed,
                    running: count.running,
                    open: *open,
                };
                blocks.push(Block::other(COUNT_KEY | count.first, counter, gap));
                last = Some(Class::Work);
                last_output = false;
            }
            let shown = match shown {
                Some(shown) => shown,
                None => match self.shows(if opens { &as_quiet } else { filter }, item) {
                    Show::Hidden | Show::Count => continue,
                    Show::Worker(id) => Shown::Worker(id),
                    // A call's content shows while the call is open.
                    Show::Item if self.closed_content(item) => continue,
                    Show::Item => Shown::Entry(index),
                },
            };
            let group = match &shown {
                Shown::Entry(_) if item.kind == Kind::Output => Group::Output,
                // (A worker's report or message runs with the calls.)
                Shown::Entry(_) if self.status_row(item, filter).is_some() => Group::Activity,
                Shown::Entry(_) => group(item),
                _ => Group::Activity,
            };
            // A command's output that comes in lines reads as one block, and
            // a call's content belongs to its call above it.
            let output = matches!(&shown, Shown::Entry(_)) && item.kind == Kind::Output;
            let content = matches!(&shown, Shown::Entry(_))
                && item.kind == Kind::Result
                && item.call.is_some_and(|call| {
                    blocks.last().is_some_and(|block| {
                        block.key == call
                            || matches!(block.shown, Shown::Entry(at)
                                if self.entries[at].item.call == Some(call))
                    })
                });
            let (face, open) = match &shown {
                Shown::Entry(index) => {
                    let entry = &self.entries[*index];
                    let folds = self.folds_in(&entry.item, filter);
                    let status = self.status_row(&entry.item, filter);
                    // Only a click opens thinking in the quiet view.
                    let quiet = (quiet || opens) && entry.item.kind == Kind::Thinking;
                    let clock = running_time(&entry.item, now);
                    let worker = going(&entry.item).map(|going| {
                        self.worker_face(&entry.item, going, &latest, clock.as_deref(), folds)
                    });
                    let face = Face {
                        open: if quiet { entry.open_quiet } else { entry.open },
                        folds,
                        status,
                        clock,
                        worker,
                        whole: entry.whole.clone(),
                    };
                    // A call opens to what it holds, a content is what it
                    // opened to, and a thinking or a worker's row is open
                    // when it shows more than its line. (Only the work's
                    // lines stand apart by it, so the rest aren't wrapped
                    // for it.) The blank line comes below it, so what opens
                    // by itself (a command's output once it ends, a thinking
                    // shown whole as it streams) moves nothing above it.
                    let open = match entry.item.kind {
                        Kind::Call if status.is_none() => face.open && folds,
                        Kind::Result => true,
                        _ if group != Group::Activity => false,
                        // (Closed, a thinking and a worker's row are a line.)
                        Kind::Thinking if !face.open => false,
                        _ if status.is_some() && !(folds && face.open) => false,
                        _ => {
                            let rows = self.entry_rows(*index, &face, theme, width, own);
                            rows.lines.len() > 1
                        }
                    };
                    (face, open)
                }
                Shown::Quiet(row) => {
                    let key = self.entries[row.members[0]].item.id;
                    let face = Face {
                        open: self.quiet_open.contains(&key),
                        clock: self.quiet_clock(row, now),
                        ..Face::default()
                    };
                    // (Closed, it is a line.)
                    let open = face.open
                        && Self::quiet_opens(row, width)
                        && self.quiet_rows(key, row, &face, theme, width).lines.len() > 1;
                    (face, open)
                }
                _ => (Face::default(), false),
            };
            let class = if content {
                Class::Held
            } else {
                block_class(&shown, &self.entries, group, open)
            };
            // A command's output that came in lines, and a call's content
            // that came in parts, are one block, so no space parts them.
            // (The gap above a block never depends on whether it's open, so
            // opening or closing one leaves every line above it where it
            // was.)
            let continues = content || (output && last_output);
            let gap = !continues && apart(last, class);
            last = Some(class);
            last_output = output;
            blocks.push(Block {
                key: self.entries[index].item.id,
                shown,
                gap,
                tail: false,
                face,
                sig: 0,
            });
        }
        if quiet || !opened.is_empty() {
            let keys: HashSet<u64> = blocks.iter().map(|block| block.key).collect();
            self.quiet_cache.retain(|key, _| keys.contains(key));
        }
        // Rows that came after the agent's call that runs (a lead's message,
        // a notice, a note waiting) leave its row above the end, so the live
        // line at the end says what it does. A call that waits to join the
        // row before it shows nowhere yet, so the line says only that the
        // agent works, as it did before the call came.
        if !self.motion.working
            && let Some((agent, since)) = self.under_way(filter)
            && self.busy(agent, since) == Busy::Tool
            && let Some(at) = self.running_shown(agent, &blocks)
            && self.came_after(&blocks, at)
        {
            let waits = self.entries[at].item.act.as_ref().is_some_and(quiet::long)
                && !self.entries[at].item.stood;
            self.motion = Motion {
                working: true,
                label: self.doing(agent).filter(|_| !waits),
                ..Motion::default()
            };
        }
        if self.motion.working {
            // At the end, below the notes the agent hasn't read, so a note
            // keeps its row as Working… comes and goes and as the agent
            // reads it. It's a line of work, so it runs on from the agent's
            // other lines of work and stands apart from what is said and from
            // anything open.
            let gap = apart(last, Class::Work);
            blocks.push(Block::other(WORKING_KEY, Shown::Working, gap));
            last = Some(Class::Work);
        }
        // The status line's rule stands where a row of the last block's kind
        // would, so a blank row comes under what is said, a note waiting and
        // anything open, and none under a line of work.
        // (The banner or a heading alone is no row, and on a screen of one
        // row, the row shows text rather than the blank.)
        if let (Some(block), Some(class)) = (blocks.last_mut(), last)
            && !matches!(block.shown, Shown::Banner | Shown::Heading(_))
            && self.height != 1
        {
            block.tail = spacing::gap(Above::Row(class), Below::Composer).rows() > 0;
        }
        for block in &mut blocks {
            block.sig = self.sig(block);
        }
        blocks
    }

    /// A number for everything `block`'s lines are made from at a width and
    /// in a look, which changes when they may have.
    fn sig(&self, block: &Block) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (block.gap, block.tail, &block.face).hash(&mut hasher);
        match &block.shown {
            Shown::Banner => format!("{:?}", self.banner).hash(&mut hasher),
            Shown::Heading(id) => format!("{:?}", self.worker(id)).hash(&mut hasher),
            Shown::Entry(index) => self.entries[*index].revision.hash(&mut hasher),
            Shown::Quiet(row) => {
                (&row.words, row.merged, row.opens).hash(&mut hasher);
                for member in &row.members {
                    let entry = &self.entries[*member];
                    (entry.item.id, entry.revision).hash(&mut hasher);
                }
            }
            Shown::Counter {
                calls,
                failed,
                running,
                open,
            } => (calls, failed, running, open).hash(&mut hasher),
            // (A line, whatever it says.)
            Shown::Worker(_) | Shown::Working => {}
        }
        hasher.finish()
    }

    /// The lines of the entry `index` in `face` at `width`, wrapped again
    /// only when what they show changed.
    fn entry_rows(
        &mut self,
        index: usize,
        face: &Face,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> &mut Cached {
        let style = theme_key(theme) ^ u64::from(own);
        let fresh = self.entries[index].cache.as_ref().is_some_and(|c| {
            c.width == width
                && c.style == style
                && c.clock == face.clock
                && c.open == face.open
                && c.folds == face.folds
                && c.status == face.status
                && c.worker == face.worker
                && c.whole == face.whole
        });
        // A code run's code shows the calls the code made after it, which
        // change with the run's call (and touch this entry).
        let item = &self.entries[index].item;
        let calls = (!fresh && item.content == Some(ContentKind::Code))
            .then_some(item.call)
            .flatten()
            .and_then(|call| self.item(call))
            .and_then(|call| call.act.as_ref()?.calls.clone());
        // (A call's content touches the call as it comes.)
        let held = !fresh && item.kind == Kind::Call && {
            let content = self
                .contents
                .contains(&item.id)
                .then(|| {
                    self.entries.range(index + 1..).find(|entry| {
                        entry.item.kind == Kind::Result && entry.item.call == Some(item.id)
                    })
                })
                .flatten();
            holds_call(
                item,
                item.detail.as_deref(),
                content.map(|entry| &entry.item),
            )
        };
        let entry = &mut self.entries[index];
        if !fresh {
            entry.cache = None;
        }
        entry.cache.get_or_insert_with(|| {
            let look = Look {
                open: face.open,
                clock: face.clock.as_deref(),
                folds: face.folds,
                status: face.status,
                worker: face.worker.as_ref(),
                calls: calls.as_ref(),
                whole: &face.whole,
                held,
            };
            Cached {
                width,
                style,
                lines: some_line(entry_lines(&entry.item, theme, width, own, look)),
                clock: face.clock.clone(),
                open: face.open,
                folds: face.folds,
                status: face.status,
                worker: face.worker.clone(),
                whole: face.whole.clone(),
                marks: None,
            }
        })
    }

    /// The lines of the Quiet row `key` in `face` at `width`, drawn again
    /// only when what they show changed.
    fn quiet_rows(
        &mut self,
        key: u64,
        row: &QuietRow,
        face: &Face,
        theme: &Theme,
        width: usize,
    ) -> &mut QuietCached {
        let style = theme_key(theme);
        let members: Vec<(u64, u64)> = row
            .members
            .iter()
            .map(|member| {
                let entry = &self.entries[*member];
                (entry.item.id, entry.revision)
            })
            .collect();
        let fresh = self.quiet_cache.get(&key).is_some_and(|c| {
            c.words == row.words
                && c.members == members
                && c.open == face.open
                && c.width == width
                && c.style == style
                && c.clock == face.clock
        });
        if !fresh {
            let (lines, spans) = self.quiet_lines(row, face, theme, width);
            self.quiet_cache.insert(
                key,
                QuietCached {
                    words: row.words.clone(),
                    members,
                    open: face.open,
                    width,
                    style,
                    clock: face.clock.clone(),
                    lines,
                    spans,
                    marks: None,
                },
            );
        }
        self.quiet_cache.get_mut(&key).expect("made above")
    }

    /// The lines of `block` but its blank ones, from the caches for an entry
    /// and a Quiet row.
    fn body(
        &mut self,
        block: &Block,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> Cow<'_, [Wrapped]> {
        match &block.shown {
            Shown::Entry(index) => Cow::Borrowed(
                &self
                    .entry_rows(*index, &block.face, theme, width, own)
                    .lines,
            ),
            Shown::Quiet(row) => Cow::Borrowed(
                &self
                    .quiet_rows(block.key, row, &block.face, theme, width)
                    .lines,
            ),
            _ => Cow::Owned(some_line(self.block_lines(block, theme, width))),
        }
    }

    /// How many rows `block` takes, its blank lines too.
    fn height(&mut self, block: &Block, theme: &Theme, width: usize, own: bool) -> usize {
        usize::from(block.gap) + self.body(block, theme, width, own).len() + usize::from(block.tail)
    }

    /// The rows of `block` without the blank row at the end, which is no
    /// line, as the marker of new lines counts them.
    fn new_rows(&mut self, block: &Block, theme: &Theme, width: usize, own: bool) -> usize {
        self.height(block, theme, width, own) - usize::from(block.tail)
    }

    /// The marks of `block`'s lines but its blank ones ([`body_marks`]), from
    /// the caches for an entry and a Quiet row.
    fn marks(&mut self, block: &Block, theme: &Theme, width: usize, own: bool) -> Cow<'_, [u64]> {
        match &block.shown {
            Shown::Entry(index) => {
                let cached = self.entry_rows(*index, &block.face, theme, width, own);
                Cow::Borrowed(
                    cached
                        .marks
                        .get_or_insert_with(|| body_marks(&cached.lines)),
                )
            }
            Shown::Quiet(row) => {
                let cached = self.quiet_rows(block.key, row, &block.face, theme, width);
                Cow::Borrowed(
                    cached
                        .marks
                        .get_or_insert_with(|| body_marks(&cached.lines)),
                )
            }
            _ => Cow::Owned(body_marks(&some_line(
                self.block_lines(block, theme, width),
            ))),
        }
    }

    /// Whether `item` is a call's content whose call is closed in the Full
    /// view.
    fn closed_content(&self, item: &Item) -> bool {
        item.kind == Kind::Result
            && item
                .call
                .and_then(|call| self.index(call))
                .is_some_and(|call| !self.entries[call].open)
    }

    /// What the Quiet view shows, in order, with each run of the agent's calls
    /// as rows ([`quiet::rows`]), and the rest as it is. A call's content
    /// goes in its row. In the Messages view, the entries of `opened` (of
    /// the turns whose count is open) show so, and the rest as Messages
    /// shows them, with each turn's first call of `counts`, where its
    /// count goes.
    fn quiet_placed(
        &self,
        filter: &Filter,
        counts: &HashMap<u64, Counted>,
        opened: &HashSet<usize>,
    ) -> Vec<Placed> {
        let messages = filter.view() == View::Messages;
        let as_quiet = filter.in_view(View::Quiet);
        // The entries shown, each with the results of its own, and whether
        // it stands as it is.
        let mut shown: Vec<(usize, Vec<usize>, bool)> = Vec::new();
        for index in self.order() {
            let item = &self.entries[index].item;
            let opens = opened.contains(&index);
            let first = counts.contains_key(&item.id);
            let hidden = matches!(
                self.shows(if opens { &as_quiet } else { filter }, item),
                Show::Hidden
            );
            if hidden && !(messages && first) {
                continue;
            }
            // (A result comes right under its call.)
            if item.kind == Kind::Result
                && let Some((call, results, _)) = shown.last_mut()
                && item.call == Some(self.entries[*call].item.id)
            {
                results.push(index);
                continue;
            }
            shown.push((index, Vec::new(), messages && (!opens || hidden)));
        }
        let steps: Vec<quiet::Step> = shown
            .iter()
            .map(|(index, results, as_is)| {
                let item = &self.entries[*index].item;
                // (A note the agent read stands in time where it waited.)
                let came = item.waited_as.unwrap_or(item.id);
                match item.kind {
                    // (A note the agent hasn't read waits at the end.)
                    _ if item.pending => quiet::Step::Aside(item.id),
                    _ if *as_is => quiet::Step::Other(came),
                    // A worker's row stands as it is, in every view.
                    Kind::Call if going(item).is_some() => quiet::Step::Other(item.id),
                    Kind::Call if filter.owns(item) => quiet::Step::Call(quiet::Call {
                        id: item.id,
                        act: item.act.as_ref(),
                        status: item.status,
                        outcome: item.outcome.as_deref(),
                        job: item.job.is_some(),
                        turn: item.turn,
                        content: !results.is_empty(),
                        ended: item.ended,
                        sealed: self.quiet_sealed.contains(&item.id),
                        stood: item.stood,
                    }),
                    // (One the reader opened on its own line stays there.)
                    Kind::Thinking if self.quiet_sealed.contains(&item.id) => {
                        quiet::Step::Other(item.id)
                    }
                    Kind::Thinking => quiet::Step::Thinking(item.id),
                    _ => quiet::Step::Other(came),
                }
            })
            .collect();
        let mut placed = Vec::with_capacity(shown.len());
        let pieces = quiet::rows(&steps);
        for piece in pieces {
            match piece {
                quiet::Piece::Step(at) => {
                    let (index, results, _) = &shown[at];
                    placed.push(Placed::Entry(*index));
                    placed.extend(results.iter().copied().map(Placed::Entry));
                }
                quiet::Piece::Row(row) => {
                    let mut members = Vec::new();
                    for at in &row.members {
                        let (index, results, _) = &shown[*at];
                        members.push(*index);
                        members.extend(results.iter().copied());
                    }
                    placed.push(Placed::Quiet(Arc::new(QuietRow {
                        members,
                        words: row.words,
                        merged: row.merged,
                        opens: row.opens,
                    })));
                }
            }
        }
        placed
    }

    /// The turns' counts of calls in `filter`'s view when it's Messages, by
    /// the item each one's line stands at ([`quiet::counts`]), and the
    /// entries that show as the Quiet view shows them because their turn's
    /// count is open. Open, a count shows its turn from its line on, as
    /// Quiet does.
    fn counted(&self, filter: &Filter) -> (HashMap<u64, Counted>, HashSet<usize>) {
        let mut opened = HashSet::new();
        if filter.view() != View::Messages {
            return (HashMap::new(), opened);
        }
        let order = self.order();
        let seen = order.iter().map(|index| {
            let item = &self.entries[*index].item;
            match self.shows(filter, item) {
                Show::Count => quiet::Seen::Call {
                    id: item.id,
                    turn: item.turn,
                    status: item.status,
                },
                Show::Hidden if filter.owns(item) && item.kind == Kind::Thinking => {
                    quiet::Seen::Thinking {
                        id: item.id,
                        turn: item.turn,
                    }
                }
                Show::Hidden => quiet::Seen::Hidden,
                Show::Item | Show::Worker(_) => quiet::Seen::Shown,
            }
        });
        let counts: HashMap<u64, Counted> = quiet::counts(seen)
            .into_iter()
            .map(|count| {
                let open = self.counts_open.contains(&count.first);
                (count.at, Counted { count, open })
            })
            .collect();
        // Where each open count's line stands, by its turn.
        let open: HashMap<Option<u64>, u64> = counts
            .values()
            .filter(|counted| counted.open)
            .map(|counted| (counted.count.turn, counted.count.at))
            .collect();
        for index in order {
            let item = &self.entries[index].item;
            if filter.owns(item) && open.get(&item.turn).is_some_and(|at| item.id >= *at) {
                opened.insert(index);
            }
        }
        (counts, opened)
    }

    /// Whether `filter`'s view shows the item `id` as the Quiet view does,
    /// as Messages does where its turn's count is open.
    fn shown_quiet(&self, id: u64, filter: &Filter) -> bool {
        match filter.view() {
            View::Quiet => true,
            View::Messages => self
                .index(id)
                .is_some_and(|at| self.counted(filter).1.contains(&at)),
            View::Full => false,
        }
    }

    /// Opens what the renderings show open (`remote::scenario`). In Quiet
    /// that's every row, in a row of several its first call with something
    /// to show and every call that failed, and a worker's reports and
    /// messages. In Full it's the first read and the first edit, besides
    /// the commands. In both, every thinking is open. In Messages it's each
    /// turn's count.
    #[cfg(test)]
    pub(crate) fn open_for_renderings(&mut self, view: View) {
        if view != View::Messages {
            for entry in &mut self.entries {
                if entry.item.kind == Kind::Thinking {
                    entry.open = true;
                    entry.open_quiet = true;
                    entry.touch();
                }
            }
        }
        if view == View::Messages {
            let (counts, _) = self.counted(&Filter::Main(view));
            self.counts_open
                .extend(counts.values().map(|counted| counted.count.first));
            self.generation += 1;
            return;
        }
        if view == View::Quiet {
            let placed = self.quiet_placed(&Filter::Main(view), &HashMap::new(), &HashSet::new());
            for row in placed.iter().filter_map(|placed| match placed {
                Placed::Quiet(row) => Some(row),
                Placed::Entry(_) => None,
            }) {
                let key = self.entries[row.members[0]].item.id;
                self.quiet_open.insert(key);
                if !row.merged {
                    self.quiet_sealed.insert(key);
                    continue;
                }
                let mut first = true;
                for member in &row.members {
                    let item = &self.entries[*member].item;
                    if item.kind != Kind::Call || !self.folds_inside(item, true) {
                        continue;
                    }
                    let failed = item.status == Some(CallStatus::Failed);
                    if first || failed {
                        self.entries[*member].open_quiet = true;
                        self.entries[*member].touch();
                    }
                    first = false;
                }
            }
            let filter = Filter::Main(view);
            let rows: Vec<usize> = (0..self.entries.len())
                .filter(|at| self.status_row(&self.entries[*at].item, &filter).is_some())
                .collect();
            for at in rows {
                self.entries[at].open = true;
                self.entries[at].touch();
            }
            return;
        }
        for kind in [ActKind::Read, ActKind::Edit] {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.item.act.as_ref().is_some_and(|act| act.kind == kind))
            {
                entry.open = true;
                entry.touch();
            }
        }
    }

    /// Opens every fold, including a worker's rows, for step renderings.
    #[cfg(test)]
    pub(crate) fn open_all_for_renderings(&mut self, view: View, worker: Option<&str>) {
        self.open_for_renderings(view);
        for entry in &mut self.entries {
            entry.open = true;
            entry.open_quiet = true;
            entry.touch();
        }
        let filter = match worker {
            Some(worker) => Filter::Worker(worker.to_string(), view),
            None => Filter::Main(view),
        };
        let placed = self.quiet_placed(&filter, &HashMap::new(), &HashSet::new());
        for row in placed {
            if let Placed::Quiet(row) = row {
                self.quiet_open.insert(self.entries[row.members[0]].item.id);
            }
        }
        self.generation += 1;
    }

    /// How long the call of a Quiet row that runs has run.
    fn quiet_clock(&self, row: &QuietRow, now: i64) -> Option<String> {
        if !row.words.running {
            return None;
        }
        row.members
            .iter()
            .map(|member| &self.entries[*member].item)
            .filter(|item| item.status == Some(CallStatus::Running))
            .find_map(|item| running_time(item, now))
    }

    /// Whether a Quiet row opens at `width`, because it has more to show
    /// than its words or its line cuts them.
    fn quiet_opens(row: &QuietRow, width: usize) -> bool {
        row.opens || quiet_cut(&row.words, width)
    }

    /// The lines of a Quiet row, which are its words, and when it's open what
    /// its calls hold behind a rail under them. A row of one call shows the
    /// call's detail and content, after the call as Full writes it where the
    /// row's line cut its words. A row of several shows each call's Full
    /// line, which opens to the call's detail and content under it, and the
    /// thinking between them. On the rail, a blank line follows anything
    /// open.
    fn quiet_lines(
        &self,
        row: &QuietRow,
        face: &Face,
        theme: &Theme,
        width: usize,
    ) -> (Vec<Wrapped>, Vec<(u64, std::ops::Range<usize>)>) {
        let fold = Self::quiet_opens(row, width).then_some(face.open);
        let mut lines = quiet_line(&row.words, fold, theme, width, face.clock.as_deref());
        let mut spans = Vec::new();
        if fold != Some(true) {
            return (lines, spans);
        }
        let bar = || Span::styled(glyphs::render("│ ").into_owned(), theme.dim());
        let inner = width.saturating_sub(MARGIN).max(1);
        let rail = |lines: &mut Vec<Wrapped>, rows: Vec<Wrapped>, indent: usize| {
            lines.extend(
                indented(rows, indent)
                    .into_iter()
                    .map(|line| line.decorated(bar())),
            );
        };
        if !row.merged {
            // A code run's calls, which follow its code.
            let mut calls = None;
            for member in &row.members {
                let entry = &self.entries[*member];
                let item = &entry.item;
                match item.kind {
                    Kind::Call => {
                        calls = item.act.as_ref().and_then(|act| act.calls.as_ref());
                        let detail = item.act.as_ref().map_or("", |act| act.detail.as_str());
                        // What its line left out, each once. Where it cut its
                        // words, the call as written, unless its detail or
                        // content holds it, and where it left out its news or
                        // note, them, after its words whole where it cut
                        // those too.
                        let fit = quiet_fit(&row.words, width, 0, None);
                        let contents = row.members.iter().map(|at| &self.entries[*at].item);
                        let held = holds_call(item, Some(detail), contents);
                        let words = fit.words_cut && !held;
                        let whole = if fit.left_out {
                            let steady = steady_words(&row.words);
                            steady
                                .left_out(words.then_some(steady.text.as_str()), fit.parts)
                                .map(rendered)
                        } else if words {
                            // (A code run's words whole, which its call as
                            // written only repeats with the tool's name.)
                            Some(match item.act.as_ref().map(|act| act.kind) {
                                Some(ActKind::Code) => rendered(&row.words.text),
                                _ => call_words(item),
                            })
                        } else {
                            None
                        };
                        if let Some(words) = whole {
                            rail(&mut lines, detail_lines(&words, theme, inner), 0);
                        }
                        if !detail.is_empty() {
                            rail(&mut lines, detail_lines(detail, theme, inner), 0);
                        }
                    }
                    Kind::Result => {
                        let start = lines.len();
                        rail(&mut lines, content_lines(item, theme, inner, entry.open), 0);
                        spans.push((item.id, start..lines.len()));
                        if item.content == Some(ContentKind::Code)
                            && let Some(calls) = calls
                        {
                            rail(&mut lines, run_quiet_lines(calls, theme, inner), 0);
                        }
                    }
                    _ => {}
                }
            }
            return (lines, spans);
        }
        // Whether the item before on the rail is open, none before the first.
        let mut before: Option<bool> = None;
        let mut gap = |lines: &mut Vec<Wrapped>, open: bool| {
            if before == Some(true) {
                lines.push(Wrapped::line(Vec::new()).decorated(bar()));
            }
            before = Some(open);
        };
        // (Inner text stands two columns in from the rail.)
        let room = inner.saturating_sub(MARGIN).max(1);
        let mut members = row.members.iter().peekable();
        while let Some(member) = members.next() {
            let entry = &self.entries[*member];
            let item = &entry.item;
            // A call's contents follow it.
            let mut results = Vec::new();
            while let Some(next) =
                members.next_if(|next| self.entries[**next].item.kind == Kind::Result)
            {
                results.push(*next);
            }
            match item.kind {
                Kind::Call => {
                    let folds = self.folds_inside(item, true);
                    let open = folds && entry.open_quiet;
                    gap(&mut lines, open);
                    let start = lines.len();
                    let line =
                        call_line(item, theme, inner, true, None, folds.then_some(open), true);
                    rail(&mut lines, line, 0);
                    if open {
                        let contents = results.iter().map(|at| &self.entries[*at].item);
                        let held = holds_call(item, item.detail.as_deref(), contents);
                        if let Some(whole) = shown_whole(item, inner, false, true, held) {
                            rail(&mut lines, detail_lines(&whole, theme, room), MARGIN);
                        }
                        if let Some(detail) = &item.detail {
                            rail(&mut lines, detail_lines(detail, theme, room), MARGIN);
                        }
                    }
                    spans.push((item.id, start..lines.len()));
                    for result in results.iter().filter(|_| open) {
                        let entry = &self.entries[*result];
                        let start = lines.len();
                        let content = content_lines(&entry.item, theme, room, entry.open);
                        rail(&mut lines, content, MARGIN);
                        spans.push((entry.item.id, start..lines.len()));
                    }
                }
                Kind::Thinking => {
                    let open = entry.open_quiet && thought_has_more(&item.text, inner);
                    gap(&mut lines, open);
                    let start = lines.len();
                    rail(
                        &mut lines,
                        thought_lines(&item.text, theme, room, open, None),
                        MARGIN,
                    );
                    spans.push((item.id, start..lines.len()));
                }
                _ => {}
            }
        }
        (lines, spans)
    }

    /// The line of `block` the keyboard is on, if it's there
    /// ([`Self::target_line`]).
    fn focus_line(
        &mut self,
        block: &Block,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> Option<usize> {
        let focus = self.focus?;
        self.target_line(focus, block, theme, width, own)
    }

    /// The line of `block` that the keyboard is on when it's on `target`,
    /// if `target` is there. That is a block's first line below a surface's
    /// edge, a content's door, or inside an open Quiet row the line that
    /// opens and closes a call, a thinking or a content
    /// ([`Self::inner_line`]). Its highlight,
    /// what comes into sight and where the keyboard comes in all go by it.
    fn target_line(
        &mut self,
        target: Target,
        block: &Block,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> Option<usize> {
        match target {
            // A content with a door at this width folds at its door, its
            // last line, where the keyboard goes as the mouse does. (A code
            // run's code keeps the line below its surface's edge.)
            Target::Block(key)
                if key == block.key
                    && let Shown::Entry(index) = block.shown
                    && self.entries[index].item.kind == Kind::Result
                    && self.entries[index].item.content != Some(ContentKind::Code)
                    && self.folds(&self.entries[index].item, false) =>
            {
                let after = self.run_lines(index, theme, width);
                Some(
                    self.new_rows(block, theme, width, own)
                        .saturating_sub(1 + after),
                )
            }
            Target::Block(key) if key == block.key => {
                let body = self.body(block, theme, width, own);
                let edges = body.iter().take_while(|line| line.edge).count();
                Some(usize::from(block.gap) + edges.min(body.len().saturating_sub(1)))
            }
            Target::Inner { row, item } if row == block.key => self.inner_line(block, item),
            _ => None,
        }
    }

    /// The line of `block`, an open Quiet row, that opens and closes the
    /// call, the content or the thinking `id` inside it (the first line of
    /// a call or a thinking, the last of a content).
    fn inner_line(&self, block: &Block, id: u64) -> Option<usize> {
        let Shown::Quiet(_) = block.shown else {
            return None;
        };
        let cached = self.quiet_cache.get(&block.key)?;
        let call = self
            .item(id)
            .is_some_and(|item| matches!(item.kind, Kind::Call | Kind::Thinking));
        cached
            .spans
            .iter()
            .find(|(inner, _)| *inner == id)
            .map(|(_, lines)| {
                usize::from(block.gap) + if call { lines.start } else { lines.end - 1 }
            })
    }

    /// The entries in the order they are drawn, by ID, except that a
    /// result's block comes right under its call (other items, such as a
    /// worker's, may have come between them), and a note the agent hasn't
    /// read waits at the end of its conversation, below the agent's output.
    fn order(&self) -> Vec<usize> {
        let mut under: HashMap<u64, Vec<usize>> = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.item.kind == Kind::Result
                && let Some(call) = entry.item.call
                && self.index(call).is_some()
            {
                under.entry(call).or_default().push(index);
            }
        }
        let mut order = Vec::with_capacity(self.entries.len());
        let mut waiting = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let placed = entry.item.kind == Kind::Result
                && entry
                    .item
                    .call
                    .is_some_and(|call| under.contains_key(&call));
            if placed {
                continue;
            }
            if entry.item.pending {
                waiting.push(index);
                continue;
            }
            if entry.item.kind == Kind::Conversation {
                order.append(&mut waiting);
            }
            order.push(index);
            if let Some(results) = under.get(&entry.item.id) {
                order.extend(results);
            }
        }
        order.append(&mut waiting);
        order
    }

    /// Draws `filter`'s view into `area` of `buffer`.
    pub fn draw(&mut self, buffer: &mut Buffer, area: Rect, filter: &Filter, theme: &Theme) {
        let width = area.width as usize;
        let own = matches!(filter, Filter::Worker(..));
        // A selection made in another view is gone.
        if self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.filter != *filter)
        {
            self.selection = None;
        }
        self.height = area.height as usize;
        let blocks = self.blocks(filter, theme, width);
        self.tail = blocks.last().is_some_and(|block| block.tail);
        let at: HashMap<u64, usize> = blocks
            .iter()
            .enumerate()
            .map(|(index, block)| (block.key, index))
            .collect();
        // (Another width wraps the block the reader left, so its row names
        // other text, and the feed's own place keeps the text.)
        if area.width != self.drawn.area.width {
            self.left = None;
            self.shrunk = None;
        }
        // A follower put on its block in another view stays capped by what
        // took the end off the screen, while the feed holds it.
        if let Some(key) = self.lay(filter, &blocks, theme_key(theme) ^ u64::from(own))
            && self.choice == Choice::Follow
            && !self.hold
        {
            self.capped = match self.left_cap.clone() {
                Some((cap, home)) => {
                    self.cap_on_block(cap, home, key, (filter, &blocks, &at), theme)
                }
                None => None,
            };
        }
        // What the reader did, applied to their place. (A scroll down is
        // toward the end, a scroll up or Home away from it.)
        let mut acted = std::mem::take(&mut self.acted);
        let before = match acted.scroll {
            Scroll::None => Vec::new(),
            _ => self.view.placement().items.clone(),
        };
        acted.pin = acted
            .pin
            .map(|pin| self.opened_at_end(pin, &blocks, &at, theme, width, own, area.height));
        // (A fold or a door that closes its cap closed before this frame, so
        // it's known before the cap goes.)
        let follow_close = acted.pin.as_ref().is_some_and(|pin| {
            pin.closes && Capped::of(pin).is_some_and(|cap| self.capped.as_ref() == Some(&cap))
        }) && self.choice == Choice::Follow
            && !self.hold;
        if let Some(cap) = self.capped.clone()
            && !self.holds(&cap, (filter, &blocks, &at), theme)
        {
            self.capped = None;
        }
        let feed = self.view.feed_mut();
        let mut toward_end = match acted.scroll {
            Scroll::None => None,
            Scroll::By(by) => {
                feed.scroll_by(by);
                (by != 0).then_some(by > 0)
            }
            Scroll::Top(by) => {
                feed.scroll_to_start();
                feed.scroll_by(by);
                Some(false)
            }
        };
        // A fold opened or closed. The line clicked stays under the mouse,
        // and the frame's scroll goes. A fold closed that would leave blank
        // rows below the end with rows hidden above brings the end down to
        // the last row, every line with it.
        let mut pinned = None;
        if let Some(pin) = acted.pin
            && let Some((item, _)) = self.laid.slots.get(&pin.key).copied()
        {
            let line = u32::try_from(pin.line).unwrap_or(u32::MAX);
            if follow_close {
                feed.follow();
            } else if pin.closes {
                feed.place_settled(item, line, pin.row);
            } else {
                feed.place(item, line, pin.row);
            }
            pinned = Some(pin.key);
            toward_end = None;
        }
        if toward_end.is_some() || pinned.is_some() {
            self.left = None;
        }
        // The selection's ends, in the order of the text.
        let range = self.selection.clone().and_then(|selection| {
            let index = |key: u64| at.get(&key).copied();
            self.range(&selection, &blocks, index, theme, width, own)
        });
        if self.selection.is_some() && range.is_none() {
            // Its text left the view (or the history).
            self.selection = None;
        }

        // The lines on the screen.
        buffer.set_style(area, theme.base());
        let mut view = std::mem::take(&mut self.view);
        let mut rows = Rows {
            t: self,
            blocks: &blocks,
            at: &at,
            theme,
            width,
            own,
            area,
            range,
            highlight: highlight(theme),
            ms: motion::clock(),
            rows: vec![None; area.height as usize],
            texts: vec![Vec::new(); area.height as usize],
            moving: Vec::new(),
        };
        // What the action does to the reader's choice and place is decided
        // on the frame that applies it.
        let switched = std::mem::take(&mut rows.t.switched);
        let wants = rows.t.choice == Choice::Follow;
        // (Shorter or taller than the last frame, as when a panel below
        // opened or closed, and the blank the reader had before it got
        // shorter.)
        let was = rows.t.drawn.area.height;
        let grew = u32::from(area.height.saturating_sub(was)) * u32::from(was > 0);
        if was > area.height && rows.t.shrunk.is_none() {
            rows.t.shrunk = Some((was, view.placement().gap));
        }
        let had = rows.t.shrunk.map_or(0, |(_, gap)| gap);
        if rows
            .t
            .shrunk
            .is_some_and(|(height, _)| area.height >= height)
        {
            rows.t.shrunk = None;
        }
        if toward_end.is_some()
            || pinned.is_some()
            || acted.released.is_some()
            || acted.reveal
            || rows.t.hold
            || switched
            || grew > 0
            // (The first frame with rows after a frame of none lays the view
            // out afresh, which a follower may need to catch up from.)
            || (was == 0 && area.height > 0)
            || wants != view.feed().is_following()
        {
            // (The area the render draws in.)
            let drawn = area.intersection(buffer.area());
            let height = drawn.height;
            let shown = view.layout(drawn, &mut rows).clone();
            let feed = view.feed_mut();
            // (The end down to its blank row, where a following view
            // stands.)
            let ends = shows_end(feed, &shown, height);
            // A scroll up or Home that moved a line chose to read, and a
            // scroll down that reached the end chose to follow.
            match toward_end {
                Some(false) if moved_down(&before, &shown) => rows.t.choice = Choice::Read,
                Some(true) if ends => rows.t.choice = Choice::Follow,
                _ => {}
            }
            if feed.is_empty() {
                rows.t.choice = Choice::Follow;
            }
            // The line the keyboard moved to (or opened) comes into sight.
            // From above the screen it's a move away from the end.
            let revealed = if acted.reveal
                && let Some((item, line)) = rows.t.focused(&blocks, theme, width, own)
            {
                reveal(feed, &shown, item, line, height)
            } else {
                None
            };
            match revealed {
                Some(side) => {
                    rows.t.left = None;
                    if side == Revealed::Above {
                        rows.t.choice = Choice::Read;
                    }
                }
                // A press holds the view still, also where the wheel took
                // it to the end.
                None if rows.t.hold => {
                    if shown.following {
                        feed.stay();
                    }
                }
                // A follower follows from where the end shows, and one that
                // nothing caps catches up to it where it doesn't, as after a
                // click or a fold it closed while output came, once the fold
                // or the door that capped it went, or back from another view.
                // Where blank rows stand below the end with lines hidden
                // above, the end comes down to the last row.
                None if rows.t.choice == Choice::Follow => {
                    let settles = ends && shown.gap > 0 && hidden_above(feed, &shown);
                    if !shown.following {
                        if settles {
                            feed.follow();
                        } else if ends || (rows.t.capped.is_none() && height > 0) {
                            feed.follow_in_place();
                        }
                    }
                }
                None if shown.following => feed.stay(),
                // A taller view (a panel below that closed) shows earlier
                // rows at its top rather than more blank below the end than
                // the reader had before it got shorter, while rows are hidden
                // above, the rows the reader reads coming down by as much,
                // and the reader reads on.
                None if grew > 0 && !switched && shown.gap > had && hidden_above(feed, &shown) => {
                    if let Some(last) = shown.items.last() {
                        let down = i64::from(grew.min(shown.gap - had));
                        let row = last.y + i64::from(last.height) - 1 + down;
                        feed.place(last.item, last.height.saturating_sub(1), row);
                    }
                }
                // In another view, the end comes down to the last row rather
                // than stand above it with lines hidden above.
                None if switched && ends && shown.gap > 0 && hidden_above(feed, &shown) => {
                    if let Some(last) = shown.items.last() {
                        let row = i64::from(height).saturating_sub(1);
                        feed.place(last.item, last.height.saturating_sub(1), row);
                    }
                }
                None => {}
            }
        }
        view.render(area, buffer, &mut rows);
        let (rows, texts, moving) = (rows.rows, rows.texts, rows.moving);
        self.view = view;

        // The marker of what is new below. A frame drawn following is the
        // baseline, and from the first one that isn't, the marker counts the
        // rows that came since, of those below the last row. In another view
        // the newest item then holds, and the last block is taken there.
        let following = self.following();
        let renew = match &self.baseline {
            Some(baseline) => following || baseline.filter != *filter,
            None => true,
        };
        if renew {
            let newest = match &self.baseline {
                Some(baseline) if !following => baseline.newest,
                _ => self.entries.back().map_or(0, |entry| entry.item.id),
            };
            let last = self.last_output(&blocks, newest);
            let key = last.map(|block| block.key);
            // (Where the last block is the one it was, what it grew by stays,
            // as at another width.)
            let grown = match &self.baseline {
                Some(baseline) if !following && baseline.key == key => baseline.grown,
                _ => 0,
            };
            let height = last.map_or(0, |block| self.new_rows(block, theme, width, own));
            self.baseline = Some(Baseline {
                filter: filter.clone(),
                newest,
                key,
                height: height.saturating_sub(grown),
                width,
                grown,
            });
        }
        let new = match self.baseline.clone() {
            Some(mut baseline) if !following => {
                // What the last block then grew by, while it stands. Another
                // width wraps it otherwise, and a fold the reader toggles in
                // it changes it, neither of which is new, so what it had
                // grown by stays.
                let grown = match baseline.key.and_then(|key| at.get(&key)) {
                    Some(&index) => {
                        let now = self.new_rows(&blocks[index], theme, width, own);
                        if baseline.width != width || (pinned.is_some() && pinned == baseline.key) {
                            baseline.height = now.saturating_sub(baseline.grown);
                            baseline.width = width;
                        }
                        now.saturating_sub(baseline.height)
                    }
                    None => 0,
                };
                baseline.grown = grown;
                // (A turn's count by its first call.)
                let item = |key: u64| if is_count(key) { key & !COUNT_KEY } else { key };
                let came: usize = blocks
                    .iter()
                    .filter(|block| {
                        block.shown != Shown::Working && item(block.key) > baseline.newest
                    })
                    .map(|block| self.new_rows(block, theme, width, own))
                    .sum();
                self.baseline = Some(baseline);
                // (Those the reader saw as they filled blank rows aren't. The
                // end's blank row is no line, in what came nor below.)
                let came = grown + came;
                came.min(self.rows_below(&blocks, &at, theme, width, own, came))
            }
            _ => 0,
        };
        self.drawn = Drawn {
            area,
            rows,
            texts,
            marker: None,
            counters: blocks
                .iter()
                .filter(|block| matches!(block.shown, Shown::Counter { .. }))
                .map(|block| block.key)
                .collect(),
            moving,
        };
        if self.following() || self.choice == Choice::Read || follow_close {
            self.capped = None;
        }
        if !self.following() && area.height > 0 && !self.end_in_sight() {
            let text = if new > 0 {
                format!(
                    " {} {} ",
                    glyphs::render("↓"),
                    crate::remote::plural(new, "new line", "new lines")
                )
            } else {
                format!(" {} end ", glyphs::render("↓"))
            };
            let w = text_width(&text) as u16;
            if w + 1 < area.width {
                let rect = Rect::new(area.right() - w - 1, area.bottom() - 1, w, 1);
                let style = if new > 0 { theme.chosen() } else { theme.key() };
                buffer.set_line(rect.x, rect.y, &Line::styled(text, style), w);
                self.drawn.marker = Some(rect);
            }
        }
    }

    /// Where a fold that a follower opened holds its line, on a screen
    /// `height` rows tall. What it opened grows as output does. It fills the
    /// blank rows below the end, and then every line above it goes up, so the
    /// end stays on the last row, but the line clicked goes no higher than the
    /// top row, so what is taller than the screen shows from its start.
    #[expect(clippy::too_many_arguments, reason = "a frame's blocks and look")]
    fn opened_at_end(
        &mut self,
        pin: Pin,
        blocks: &[Block],
        at: &HashMap<u64, usize>,
        theme: &Theme,
        width: usize,
        own: bool,
        height: u16,
    ) -> Pin {
        let Some(&index) = at.get(&pin.key).filter(|_| pin.follows && !pin.closes) else {
            return pin;
        };
        let height = i64::from(height);
        // (The rows from the held line to the end, as far as the screen
        // goes.)
        let rows = |t: &mut Self, block: &Block| {
            i64::try_from(t.height(block, theme, width, own)).unwrap_or(i64::MAX)
        };
        let line = i64::try_from(pin.line).unwrap_or(i64::MAX);
        let mut below = rows(self, &blocks[index]).saturating_sub(line);
        for block in &blocks[index + 1..] {
            if below > height {
                break;
            }
            below = below.saturating_add(rows(self, block));
        }
        if height > 0 && below > height {
            self.capped = Capped::of(&pin);
        }
        Pin {
            row: height.saturating_sub(below).clamp(0, pin.row.max(0)),
            ..pin
        }
    }

    /// The last of `blocks` that holds the agent's output (not "Working…" or
    /// a note waiting at the end, under which the output grows) and is no
    /// newer than the item `newest`.
    fn last_output<'b>(&self, blocks: &'b [Block], newest: u64) -> Option<&'b Block> {
        let order = |key: u64| if is_count(key) { key & !COUNT_KEY } else { key };
        blocks.iter().rev().find(|block| {
            block.shown != Shown::Working
                && !matches!(block.shown, Shown::Entry(index) if self.entries[index].item.pending)
                && order(block.key) <= newest
        })
    }

    /// The rows of `blocks` below the last frame's last row, "Working…"
    /// aside, counted no further than `cap`.
    fn rows_below(
        &mut self,
        blocks: &[Block],
        at: &HashMap<u64, usize>,
        theme: &Theme,
        width: usize,
        own: bool,
        cap: usize,
    ) -> usize {
        let (Some(last), Some(area)) = (
            self.view.placement().items.last().copied(),
            self.view.area(),
        ) else {
            return 0;
        };
        let feed = self.view.feed();
        let Some(&index) = feed.key(last.item).and_then(|key| at.get(key)) else {
            return 0;
        };
        let tail = i64::from(blocks[index].tail);
        let past = last.y + i64::from(last.height) - tail - i64::from(area.height);
        let mut below = match blocks[index].shown {
            Shown::Working => 0,
            _ => usize::try_from(past).unwrap_or(0),
        };
        for block in &blocks[index + 1..] {
            if below >= cap {
                break;
            }
            if block.shown != Shown::Working {
                below += self.new_rows(block, theme, width, own);
            }
        }
        below.min(cap)
    }

    /// Makes the feed's items `blocks`, the view `filter` shows, in the look
    /// `style`. A block that came or went comes or goes, and one whose lines
    /// may have changed ([`Block::sig`]) is measured again where it shows.
    /// Another view starts over, at its end where the view followed, and
    /// otherwise on the block the reader was on (the one they left at the
    /// last switch, while they haven't moved since) if it shows there, else
    /// the next that does, whose key it returns.
    fn lay(&mut self, filter: &Filter, blocks: &[Block], style: u64) -> Option<u64> {
        if self.laid.filter.as_ref() != Some(filter) {
            let cap = self.capped.take();
            let cap = self.homed(cap);
            let place = self.away_place();
            // (The block's cap goes with it, the first one's through the
            // views.)
            if self.left.is_none() {
                self.left_cap = cap;
            }
            self.left = place;
            self.view = new_view();
            self.shrunk = None;
            self.laid = Laid {
                filter: Some(filter.clone()),
                style,
                ..Laid::default()
            };
            for block in blocks {
                let hint = 1 + u32::from(block.gap) + u32::from(block.tail);
                let item = self.view.feed_mut().push(block.key, hint);
                self.laid.keys.push(block.key);
                self.laid.slots.insert(block.key, (item, block.sig));
            }
            if let Some((key, offset)) = place {
                // (In the order of the items, with a turn's count at its first
                // call and "Working…" after them all.)
                let order = |key: u64| if is_count(key) { key & !COUNT_KEY } else { key };
                let found = match self.laid.slots.get(&key) {
                    Some((item, _)) => Some((*item, offset, key)),
                    None => blocks
                        .iter()
                        .find(|block| order(block.key) >= order(key))
                        .and_then(|block| {
                            let (item, _) = self.laid.slots.get(&block.key)?;
                            Some((*item, 0, block.key))
                        }),
                };
                if let Some((item, offset, key)) = found {
                    self.view.feed_mut().place(item, offset, 0);
                    self.switched = true;
                    return Some(key);
                }
            }
            return None;
        }
        if self.laid.style != style {
            self.laid.style = style;
            self.left = None;
            self.view.feed_mut().set_geometry();
        }
        let same = self.laid.keys.len() == blocks.len()
            && self
                .laid
                .keys
                .iter()
                .zip(blocks)
                .all(|(key, block)| *key == block.key);
        if !same {
            self.relay(blocks);
        }
        let feed = self.view.feed_mut();
        for block in blocks {
            if let Some((item, sig)) = self.laid.slots.get_mut(&block.key)
                && *sig != block.sig
            {
                *sig = block.sig;
                feed.changed(*item, Change::Reflowed);
            }
        }
        #[cfg(debug_assertions)]
        {
            let feed = self.view.feed();
            let keys: Vec<u64> = std::iter::successors(feed.first(), |item| feed.next(*item))
                .filter_map(|item| feed.key(item).copied())
                .collect();
            let shown: Vec<u64> = blocks.iter().map(|block| block.key).collect();
            debug_assert_eq!(
                keys, shown,
                "the feed's items are the view's blocks, in order"
            );
        }
        None
    }

    /// A cap with the view it was opened in, the view laid out now, where
    /// it isn't a block's already.
    fn homed(&self, cap: Option<Capped>) -> Option<(Capped, Filter)> {
        match cap? {
            Capped::Block { by, home, .. } => Some((*by, home)),
            cap => Some((cap, self.laid.filter.clone()?)),
        }
    }

    /// The cap of a follower's block put on the block `key` of `filter`'s
    /// view (`blocks`, `at` their places), from the fold or the door `cap`
    /// opened in the view `home`. It's that fold or door where it shows
    /// here, else the block while it's still open with its control in
    /// `home`, else none, and the follower follows.
    fn cap_on_block(
        &mut self,
        cap: Capped,
        home: Filter,
        key: u64,
        view: (&Filter, &[Block], &HashMap<u64, usize>),
        theme: &Theme,
    ) -> Option<Capped> {
        if self.holds(&cap, view, theme) {
            return Some(cap);
        }
        let block = Capped::Block {
            key,
            by: Box::new(cap),
            home,
        };
        self.holds(&block, view, theme).then_some(block)
    }

    /// Whether the cap `cap` still holds in `filter`'s view (`blocks`, `at`
    /// their places): its fold or door open there with its control, or its
    /// block there while that fold or door is open with its control in its
    /// own view. One the feed let go of, that closed without the reader or
    /// whose control went (its lines fit at another width) holds nothing.
    fn holds(
        &mut self,
        cap: &Capped,
        (filter, blocks, at): (&Filter, &[Block], &HashMap<u64, usize>),
        theme: &Theme,
    ) -> bool {
        match cap {
            Capped::Fold(fold) | Capped::Door(fold) => {
                self.open_in(*fold, (filter, blocks, at), theme)
            }
            Capped::Block { key, by, home } => {
                if !at.contains_key(key) {
                    return false;
                }
                // (Its own view's blocks, at this width, made apart from the
                // view laid out now, whose Quiet rows and live line stay as
                // they are.)
                let width = self.width;
                let kept = (
                    std::mem::take(&mut self.quiet_cache),
                    self.quiet_order.take(),
                    std::mem::take(&mut self.motion),
                );
                let theirs = self.blocks(home, theme, width);
                let places: HashMap<u64, usize> = theirs
                    .iter()
                    .enumerate()
                    .map(|(index, block)| (block.key, index))
                    .collect();
                let open = self.holds(by, (home, &theirs, &places), theme);
                (self.quiet_cache, self.quiet_order, self.motion) = kept;
                self.width = width;
                open
            }
        }
    }

    /// Whether the entry `id` is open, in Quiet's own state for a thinking
    /// or a call inside a Quiet row (`inside`) or alone in Quiet but for a
    /// worker's row, as [`Transcript::toggle`] keeps it.
    fn entry_open(&self, id: u64, filter: &Filter, inside: bool) -> bool {
        self.index(id).is_some_and(|index| {
            let entry = &self.entries[index];
            let quiet = matches!(entry.item.kind, Kind::Thinking | Kind::Call)
                && (inside
                    || (self.shown_quiet(id, filter)
                        && filter.owns(&entry.item)
                        && going(&entry.item).is_none()));
            if quiet { entry.open_quiet } else { entry.open }
        })
    }

    /// Whether the question `index` of the card `item` shows whole and its
    /// line still has the control that cuts it again, at this width.
    fn question_whole(&self, item: u64, index: usize, theme: &Theme) -> bool {
        self.index(item).is_some_and(|at| {
            let entry = &self.entries[at];
            let Some(questions) = entry.item.questions.as_ref() else {
                return false;
            };
            questions.get(index).is_some_and(|question| {
                entry.whole.contains(&question.id)
                    && record(&entry.item.text, questions, &entry.whole, theme, self.width)
                        .cuts
                        .get(index)
                        .copied()
                        .unwrap_or(false)
            })
        })
    }

    /// Whether the fold `fold` shows open in `filter`'s view (`blocks`, `at`
    /// their places), with the control that closes it.
    fn open_in(
        &self,
        fold: FoldId,
        (filter, blocks, at): (&Filter, &[Block], &HashMap<u64, usize>),
        theme: &Theme,
    ) -> bool {
        match fold {
            FoldId::Row(Target::Block(key)) => {
                let Some(&index) = at.get(&key) else {
                    return false;
                };
                match &blocks[index].shown {
                    _ if is_count(key) => self.counts_open.contains(&(key & !COUNT_KEY)),
                    Shown::Quiet(row) => {
                        self.quiet_open.contains(&key) && Self::quiet_opens(row, self.width)
                    }
                    _ => {
                        self.entry_open(key, filter, false)
                            && self
                                .item(key)
                                .is_some_and(|item| self.folds_in(item, filter))
                    }
                }
            }
            FoldId::Row(Target::Inner { row, item }) => {
                let Some(&index) = at.get(&row) else {
                    return false;
                };
                let merged = blocks[index].merged();
                self.quiet_open.contains(&row)
                    && self.entry_open(item, filter, true)
                    && self
                        .item(item)
                        .is_some_and(|item| self.folds_inside(item, merged))
            }
            FoldId::Question { item, index } => {
                at.contains_key(&item) && self.question_whole(item, index, theme)
            }
        }
    }

    /// Brings the feed's items to `blocks`' order, those that went out, those
    /// that came in where they are, and those that moved taken out and put
    /// in again.
    fn relay(&mut self, blocks: &[Block]) {
        let keys: HashSet<u64> = blocks.iter().map(|block| block.key).collect();
        let feed = self.view.feed_mut();
        let slots = &mut self.laid.slots;
        let mut old: Vec<u64> = Vec::with_capacity(self.laid.keys.len());
        for key in std::mem::take(&mut self.laid.keys) {
            if keys.contains(&key) {
                old.push(key);
            } else if let Some((item, _)) = slots.remove(&key) {
                feed.remove(item);
            }
        }
        let mut moved: HashSet<u64> = HashSet::new();
        let mut next = 0;
        for block in blocks {
            while next < old.len() && moved.contains(&old[next]) {
                next += 1;
            }
            if old.get(next) == Some(&block.key) {
                next += 1;
                continue;
            }
            let hint = 1 + u32::from(block.gap) + u32::from(block.tail);
            let before = old
                .get(next)
                .and_then(|key| slots.get(key))
                .map(|(item, _)| *item);
            let sig = match slots.remove(&block.key) {
                // (Out of order, so it moves.)
                Some((item, sig)) => {
                    feed.remove(item);
                    moved.insert(block.key);
                    sig
                }
                None => block.sig,
            };
            let item = match before {
                Some(before) => feed.insert_before(before, block.key, hint),
                None => feed.push(block.key, hint),
            };
            slots.insert(block.key, (item, sig));
        }
        self.laid.keys = blocks.iter().map(|block| block.key).collect();
    }

    /// The feed's item that the line the keyboard is on is in, among
    /// `blocks`, and that line.
    fn focused(
        &mut self,
        blocks: &[Block],
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> Option<(ItemId, u32)> {
        let (key, line) = blocks.iter().find_map(|block| {
            self.focus_line(block, theme, width, own)
                .map(|line| (block.key, line))
        })?;
        let (item, _) = self.laid.slots.get(&key).copied()?;
        Some((item, u32::try_from(line).unwrap_or(u32::MAX)))
    }

    /// Whether `block` is one of the user's messages.
    fn is_user(&self, block: &Block) -> bool {
        matches!(block.shown, Shown::Entry(index) if self.entries[index].item.kind == Kind::User)
    }

    /// A block's rows, with the blank line before it when it has one, and
    /// after it.
    fn block_rows(
        &mut self,
        block: &Block,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> Vec<Wrapped> {
        let body = self.body(block, theme, width, own);
        let mut rows = Vec::with_capacity(body.len() + 2);
        if block.gap {
            rows.push(Wrapped::line(Vec::new()));
        }
        rows.extend(body.iter().cloned());
        if block.tail {
            rows.push(tail_row());
        }
        rows
    }

    /// The lines of a block that isn't an entry or a Quiet row, whose lines
    /// are [`Self::body`]'s, from their caches.
    fn block_lines(&self, block: &Block, theme: &Theme, width: usize) -> Vec<Wrapped> {
        let margin = |line: Line<'static>| {
            let mut line = Wrapped::line(line.spans);
            line.skip = MARGIN;
            line
        };
        match &block.shown {
            Shown::Banner => self
                .banner
                .as_ref()
                .map(|banner| banner_lines(banner, theme, width))
                .unwrap_or_default(),
            // (From their caches, `body`.)
            Shown::Entry(_) | Shown::Quiet(_) => Vec::new(),
            Shown::Worker(id) => vec![worker_line(
                self.worker(id),
                id,
                self.latest_rows().get(id.as_str()) == Some(&block.key),
                theme,
                width,
            )],
            Shown::Heading(id) => self
                .worker(id)
                .map(|worker| heading_lines(worker, block.face.clock.as_deref(), theme, width))
                .unwrap_or_default(),
            Shown::Counter {
                calls,
                failed,
                running,
                open,
            } => {
                let mut spans = vec![
                    marker(if *open { "▾" } else { "▸" }, theme.dim()),
                    Span::styled(
                        crate::remote::plural(*calls, "tool call", "tool calls"),
                        theme.text(),
                    ),
                ];
                if *failed > 0 {
                    spans.push(Span::styled(
                        rendered(format!(" · {failed} failed")),
                        theme.error(),
                    ));
                }
                if *running > 0 {
                    spans.push(Span::styled(rendered(" · running"), theme.dim()));
                }
                vec![margin(Line::from(spans))]
            }
            // (The spinner goes in the markers' column as it is drawn.)
            Shown::Working => {
                let label = glyphs::render(self.working_label()).into_owned();
                // The spinner stands in the markers' column and its words
                // where the text of every row starts, as a thinking that
                // takes its place does.
                let label = cut_end(&label, width.saturating_sub(MARGIN).max(1));
                let mut line = Wrapped::line(vec![
                    Span::raw(" ".repeat(MARGIN)),
                    Span::styled(label, theme.dim()),
                ]);
                line.bare = true;
                vec![line]
            }
        }
    }

    /// What the "Working…" line says.
    fn working_label(&self) -> &str {
        self.motion.label.as_deref().unwrap_or(WORKING)
    }

    // ----- selecting text with the mouse -----

    /// The place in the text at the screen's `x`, `y`, as last drawn. Above
    /// the transcript is its first line's start, below it (or past its
    /// text) its last line's end. `None` when nothing was drawn.
    pub fn point_at(&self, x: u16, y: u16) -> Option<Point> {
        let area = self.drawn.area;
        let drawn: Vec<(usize, RowRef)> = self
            .drawn
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, at)| at.map(|at| (row, at)))
            .collect();
        let (first, last) = (drawn.first()?, drawn.last()?);
        let point = |(row, at): (usize, RowRef), col: usize| {
            let texts = self.drawn.texts.get(row).map_or(&[][..], Vec::as_slice);
            Point {
                key: at.key,
                line: at.line,
                mark: at.mark,
                col,
                at: text_at(at.mark >> 10, texts, col),
            }
        };
        if y < area.y {
            return Some(point(*first, 0));
        }
        let row = (y - area.y) as usize;
        let at = drawn.iter().rev().find(|(r, _)| *r <= row).unwrap_or(first);
        let past = y >= area.bottom() || row > last.0;
        let col = if past {
            usize::MAX / 2
        } else {
            x.saturating_sub(area.x) as usize
        };
        Some(point(*at, col))
    }

    /// Highlights from `anchor` to `head`, in `filter`'s view.
    pub fn select(&mut self, anchor: Point, head: Point, filter: &Filter) {
        let spot = |point: Point| Spot {
            key: point.key,
            at: point.at,
        };
        self.selection = Some(Selection {
            anchor: spot(anchor),
            head: spot(head),
            filter: filter.clone(),
        });
    }

    /// Holds the view still while a drag selects text. New output doesn't
    /// move the text under the mouse (it comes below, counted by the
    /// marker), as when the reader scrolls up.
    pub fn hold(&mut self) {
        if !self.hold {
            self.held_following = self.following();
        }
        self.view.feed_mut().stay();
        self.hold = true;
    }

    /// The press that held the view ended, as `how`. A drag, a double or a
    /// triple click selected text, so the reader reads and it stays where it
    /// is. After a click, a follower that nothing caps catches up with the
    /// end that output took off the screen meanwhile. (Without a press that
    /// held the view, as when the terminal loses the focus, nothing ended.)
    pub fn release(&mut self, how: Release) {
        if std::mem::take(&mut self.hold) {
            self.acted.released = Some(how);
            if how == Release::Drag && self.selection.is_some() {
                self.choice = Choice::Read;
                self.left = None;
            }
        }
    }

    /// The blank rows the last frame left below the end (tests).
    #[cfg(test)]
    pub(super) fn gap(&self) -> u32 {
        self.view.placement().gap
    }

    /// The first row of the last frame below the items' lines, where
    /// "Working…" and the notes waiting to be read stand, and the blank rows
    /// below the end (tests).
    #[cfg(test)]
    pub(super) fn end_starts(&self) -> usize {
        let waits = |key: u64| self.item(key).is_some_and(|item| item.pending);
        self.drawn
            .rows
            .iter()
            .rposition(|row| row.is_some_and(|row| !waits(row.key)))
            .map_or(0, |at| at + 1)
    }

    /// The keys of the blocks that show the call `call` or its contents, its
    /// own block, its contents' blocks or the Quiet row that holds it
    /// (tests).
    #[cfg(test)]
    pub(super) fn keys_of_call(
        &mut self,
        call: u64,
        filter: &Filter,
        theme: &Theme,
    ) -> HashSet<u64> {
        let width = self.drawn.area.width as usize;
        let blocks = self.blocks(filter, theme, width);
        let of = |index: usize| {
            let item = &self.entries[index].item;
            item.id == call || item.call == Some(call)
        };
        blocks
            .iter()
            .filter(|block| match &block.shown {
                Shown::Entry(index) => of(*index),
                Shown::Quiet(row) => row.members.iter().any(|member| of(*member)),
                _ => false,
            })
            .map(|block| block.key)
            .collect()
    }

    /// Whether each row of the last frame, drawn in `filter`'s view with
    /// `theme`, is a surface's edge (tests).
    #[cfg(test)]
    pub(super) fn edge_rows(&mut self, filter: &Filter, theme: &Theme) -> Vec<bool> {
        let width = self.drawn.area.width as usize;
        let own = matches!(filter, Filter::Worker(..));
        let blocks = self.blocks(filter, theme, width);
        let rows = self.drawn.rows.clone();
        rows.into_iter()
            .map(|row| {
                row.and_then(|row| {
                    let block = blocks.iter().find(|block| block.key == row.key)?;
                    let at = row.line.checked_sub(usize::from(block.gap))?;
                    let body = self.body(block, theme, width, own);
                    body.get(at).map(|line| line.edge)
                })
                .unwrap_or(false)
            })
            .collect()
    }

    /// The key of the block each row of the last frame shows, and whether
    /// the row is the gap before that block (tests).
    #[cfg(test)]
    pub(super) fn row_keys(&self) -> Vec<Option<(u64, bool)>> {
        self.drawn
            .rows
            .iter()
            .map(|row| row.map(|row| (row.key, row.gap)))
            .collect()
    }

    /// Whether the last frame showed the transcript's first row on its top
    /// row (tests).
    #[cfg(test)]
    pub(super) fn shows_start(&self) -> bool {
        let feed = self.view.feed();
        self.view
            .placement()
            .items
            .first()
            .is_some_and(|first| first.y == 0 && feed.first() == Some(first.item))
    }

    /// The rows of the whole transcript at the last frame's width, each
    /// block measured here (tests).
    #[cfg(test)]
    pub(super) fn rows_measured(&mut self, filter: &Filter, theme: &Theme) -> usize {
        let width = self.drawn.area.width as usize;
        let own = matches!(filter, Filter::Worker(..));
        let blocks = self.blocks(filter, theme, width);
        blocks
            .iter()
            .map(|block| self.height(block, theme, width, own))
            .sum()
    }

    /// Whether a press holds the view (tests).
    #[cfg(test)]
    pub(super) fn held(&self) -> bool {
        self.hold
    }

    /// Whether a fold or a door a follower opened, or the block it left for
    /// another view, holds it above the end (tests).
    #[cfg(test)]
    pub(super) fn capped(&self) -> bool {
        self.capped.is_some()
    }

    /// Whether the last frame showed the end's last line, which the marker
    /// goes by (tests).
    #[cfg(test)]
    pub(super) fn end_shows(&self) -> bool {
        self.end_in_sight()
    }

    /// Whether the last frame showed the end down to its blank row, which
    /// following goes by (tests).
    #[cfg(test)]
    pub(super) fn bottom_shows(&self) -> bool {
        self.end_within(0)
    }

    /// Whether the last frame showed the end's last line. The end's blank
    /// row may be below the screen, as no line of it, so a fold the reader
    /// opens at the end doesn't put "↓ end" under its last line.
    fn end_in_sight(&self) -> bool {
        self.end_within(u16::from(self.tail))
    }

    /// Whether the last frame showed the end with no more than `below` of
    /// its rows under the screen.
    fn end_within(&self, below: u16) -> bool {
        match self.view.area() {
            Some(area) => shows_end(
                self.view.feed(),
                self.view.placement(),
                area.height.saturating_add(below),
            ),
            None => self.view.feed().is_empty(),
        }
    }

    /// The fold at the screen's `x`, `y`, namely a Quiet row's line, a call's
    /// line, a content's door, any line of an agent's thinking, and the same
    /// lines of those inside an open Quiet row.
    pub fn fold_at(&mut self, x: u16, y: u16, filter: &Filter, theme: &Theme) -> Option<Fold> {
        let row = self.drawn.row_at(x, y)?;
        let width = self.drawn.area.width as usize;
        let blocks = self.blocks(filter, theme, width);
        let block = blocks.iter().find(|block| block.key == row.key)?;
        let found = match &block.shown {
            Shown::Quiet(quiet) if row.line == usize::from(block.gap) => {
                Self::quiet_opens(quiet, self.width).then_some(row.key)
            }
            Shown::Quiet(_) => self.quiet_cache.get(&row.key).and_then(|cached| {
                let gap = usize::from(block.gap);
                cached
                    .spans
                    .iter()
                    .find(|(id, lines)| {
                        let thinking = self
                            .item(*id)
                            .is_some_and(|item| item.kind == Kind::Thinking);
                        if thinking {
                            row.line
                                .checked_sub(gap)
                                .is_some_and(|at| lines.contains(&at))
                        } else {
                            self.inner_line(block, *id) == Some(row.line)
                        }
                    })
                    .map(|(id, _)| *id)
                    .filter(|id| {
                        self.item(*id)
                            .is_some_and(|item| self.folds_inside(item, block.merged()))
                    })
            }),
            Shown::Entry(index) if self.folds_in(&self.entries[*index].item, filter) => {
                let thinking = self.entries[*index].item.kind == Kind::Thinking;
                let line = self.fold_line(block, *index, filter, theme, width);
                (thinking || row.line == line).then_some(row.key)
            }
            _ => None,
        };
        found.map(|item| Fold {
            item,
            block: row.key,
            line: row.line,
        })
    }

    /// Where the fold of `item` is in `filter`'s view, or with `inner` its
    /// fold inside an open Quiet row (the first call of a row of several has
    /// the row's key).
    fn fold(&mut self, item: u64, inner: bool, filter: &Filter, theme: &Theme) -> Option<Fold> {
        let width = self.drawn.area.width as usize;
        let blocks = self.blocks(filter, theme, width);
        for block in &blocks {
            let line = if block.key == item && !inner {
                match &block.shown {
                    Shown::Quiet(quiet) if Self::quiet_opens(quiet, self.width) => {
                        Some(usize::from(block.gap))
                    }
                    Shown::Entry(index) if self.folds_in(&self.entries[*index].item, filter) => {
                        Some(self.fold_line(block, *index, filter, theme, width))
                    }
                    _ => return None,
                }
            } else {
                self.inner_line(block, item).filter(|_| {
                    self.item(item)
                        .is_some_and(|item| self.folds_inside(item, block.merged()))
                })
            };
            if let Some(line) = line {
                return Some(Fold {
                    item,
                    block: block.key,
                    line,
                });
            }
        }
        None
    }

    /// The line of the entry `index`'s block in `filter`'s view that opens
    /// and closes it, the first of a call, a thinking or a worker's row,
    /// else its last.
    fn fold_line(
        &mut self,
        block: &Block,
        index: usize,
        filter: &Filter,
        theme: &Theme,
        width: usize,
    ) -> usize {
        let item = &self.entries[index].item;
        if matches!(item.kind, Kind::Call | Kind::Thinking)
            || self.status_row(item, filter).is_some()
        {
            usize::from(block.gap)
        } else {
            // (Its content's last line, its door, above a code run's calls
            // and the blank row at the end.)
            let after = self.run_lines(index, theme, width);
            let own = matches!(filter, Filter::Worker(..));
            self.new_rows(block, theme, width, own)
                .saturating_sub(1 + after)
        }
    }

    /// How many lines of the entry `index`'s block follow its content in
    /// Full, a code run's calls after its code.
    fn run_lines(&self, index: usize, theme: &Theme, width: usize) -> usize {
        let item = &self.entries[index].item;
        if item.content != Some(ContentKind::Code) {
            return 0;
        }
        let calls = item
            .call
            .and_then(|call| self.item(call))
            .and_then(|call| call.act.as_ref()?.calls.as_ref());
        let inner = width.saturating_sub(MARGIN).max(1);
        calls.map_or(0, |calls| run_full_lines(calls, theme, inner).len())
    }

    /// Opens or closes the fold of the item `item`, its line held where it
    /// is drawn, or else on the screen's row `y`, at the next draw. Returns
    /// where that line is.
    pub fn toggle(&mut self, item: u64, y: u16, filter: &Filter, theme: &Theme) -> Option<Fold> {
        // A Quiet row, unless the line is inside it, on its first call.
        let gap = self.quiet_row(item, filter, theme);
        let row = gap.is_some_and(|gap| {
            let drawn = (y as usize)
                .checked_sub(self.drawn.area.y as usize)
                .and_then(|at| self.drawn.rows.get(at).copied().flatten());
            drawn.is_none_or(|at| at.key != item || at.line == usize::from(gap))
        });
        let inner = gap.is_some() && !row;
        // (A click on a thinking's text folds it, and its label stays put.)
        let was = self.fold(item, inner, filter, theme);
        let shown_at = was.and_then(|fold| {
            self.drawn
                .rows
                .iter()
                .position(|at| at.is_some_and(|at| (at.key, at.line) == (fold.block, fold.line)))
        });
        let closes = if row {
            let closes = self.quiet_open.remove(&item);
            if !closes {
                self.quiet_open.insert(item);
                self.seal(item, filter, theme);
            }
            closes
        } else {
            let quiet = self.shown_quiet(item, filter);
            let alone = self.shown_alone(item, filter, theme);
            let merged = !alone && self.inside_merged(item, filter, theme);
            let folds = self.item(item).is_some_and(|item| match alone {
                true => self.folds_in(item, filter),
                false => self.folds_inside(item, merged),
            });
            if !folds {
                return None;
            }
            let owned = filter.owns(self.item(item)?);
            let entry = self.find_mut(item)?;
            // A thinking and a call of a Quiet row open in the Quiet view
            // apart from the Full view. (A worker's row is one row in every
            // view.)
            let mut sealed = false;
            let worker_row = going(&entry.item).is_some();
            let open = if quiet
                && owned
                && !worker_row
                && matches!(entry.item.kind, Kind::Thinking | Kind::Call)
            {
                entry.open_quiet = !entry.open_quiet;
                sealed = alone && entry.open_quiet && entry.item.kind == Kind::Thinking;
                entry.open_quiet
            } else {
                entry.open = !entry.open;
                entry.open
            };
            entry.touch();
            // A thinking the reader opened on a line of its own stays there.
            if sealed && self.quiet_sealed.insert(item) {
                self.generation += 1;
            }
            !open
        };
        let fold = self.fold(item, inner, filter, theme)?;
        let row = shown_at.unwrap_or(y.saturating_sub(self.drawn.area.y) as usize);
        // If its line wasn't drawn, as on the second click of a double click,
        // put its line on the clicked row.
        let was = was.filter(|_| shown_at.is_some());
        let target = if inner || fold.block != item {
            Target::Inner {
                row: fold.block,
                item,
            }
        } else {
            Target::Block(item)
        };
        self.acted.pin = Some(Pin {
            follows: self.at_end(),
            ..Pin::held(FoldId::Row(target), was, fold, row as i64, closes)
        });
        Some(fold)
    }

    /// The question of a question card drawn on the screen's row `y` (at
    /// `x`), or `None` off its questions, on its edges.
    pub fn question_at(
        &mut self,
        x: u16,
        y: u16,
        filter: &Filter,
        theme: &Theme,
    ) -> Option<QuestionHit> {
        let row = self.drawn.row_at(x, y)?;
        let width = self.drawn.area.width as usize;
        let blocks = self.blocks(filter, theme, width);
        let block = blocks.iter().find(|block| block.key == row.key)?;
        let Shown::Entry(index) = block.shown else {
            return None;
        };
        let entry = &self.entries[index];
        let questions = entry
            .item
            .questions
            .as_ref()
            .filter(|_| entry.item.kind == Kind::Question)?;
        let card = record(&entry.item.text, questions, &entry.whole, theme, width);
        let gap = usize::from(block.gap);
        let at = (*card.owners.get(row.line.checked_sub(gap)?)?)?;
        let first = card.owners.iter().position(|owner| *owner == Some(at))? + gap;
        let question = &questions[at];
        Some(QuestionHit {
            item: entry.item.id,
            id: question.id.clone(),
            open: question.state.is_open(),
            cut: card.cuts[at],
            index: at,
            row: i64::from(y) - i64::from(self.drawn.area.y) - (row.line - first) as i64,
            line: first,
        })
    }

    /// Shows the line of the question `hit` whole, or cut again, its card's
    /// rows above it held where they are, so it grows or shrinks below.
    pub fn toggle_whole(&mut self, hit: &QuestionHit) {
        let Some(entry) = self.find_mut(hit.item) else {
            return;
        };
        let closes = match entry.whole.iter().position(|id| *id == hit.id) {
            Some(at) => {
                entry.whole.remove(at);
                true
            }
            None => {
                entry.whole.push(hit.id.clone());
                false
            }
        };
        entry.touch();
        self.acted.pin = Some(Pin {
            fold: Some(FoldId::Question {
                item: hit.item,
                index: hit.index,
            }),
            door: false,
            key: hit.item,
            line: hit.line,
            row: hit.row,
            closes,
            follows: self.at_end(),
        });
    }

    /// Whether the item `id` shows as a block of its own in `filter`'s view,
    /// not inside a Quiet row.
    fn shown_alone(&mut self, id: u64, filter: &Filter, theme: &Theme) -> bool {
        let width = self.drawn.area.width as usize;
        self.blocks(filter, theme, width)
            .iter()
            .any(|block| block.key == id && matches!(block.shown, Shown::Entry(_)))
    }

    /// The Quiet row `key` the reader opened keeps its form, when it holds
    /// one call, so later calls start rows of their own.
    fn seal(&mut self, key: u64, filter: &Filter, theme: &Theme) {
        let width = self.drawn.area.width as usize;
        let alone = self.blocks(filter, theme, width).iter().any(|block| {
            block.key == key && matches!(&block.shown, Shown::Quiet(row) if !row.merged)
        });
        if alone && self.quiet_sealed.insert(key) {
            self.generation += 1;
        }
    }

    /// Whether the block `key` is a Quiet row of `filter`'s view that opens,
    /// and if so whether a blank line comes before its line.
    fn quiet_row(&mut self, key: u64, filter: &Filter, theme: &Theme) -> Option<bool> {
        let width = self.drawn.area.width as usize;
        self.blocks(filter, theme, width)
            .into_iter()
            .find(|block| {
                block.key == key && matches!(&block.shown, Shown::Quiet(row) if Self::quiet_opens(row, self.width))
            })
            .map(|block| block.gap)
    }

    /// The blocks of `filter`'s view that open and close, by key. Those are Quiet
    /// rows, calls, contents and the agents' thinking.
    fn openable(&mut self, filter: &Filter, theme: &Theme) -> Vec<Target> {
        let width = self.drawn.area.width as usize;
        let mut keys = Vec::new();
        for block in self.blocks(filter, theme, width) {
            match &block.shown {
                Shown::Quiet(row) if !Self::quiet_opens(row, self.width) => {}
                Shown::Quiet(_) => {
                    keys.push(Target::Block(block.key));
                    // The calls, contents and thinking inside it, while it's
                    // open.
                    if let Some(cached) = self.quiet_cache.get(&block.key) {
                        keys.extend(
                            cached
                                .spans
                                .iter()
                                .map(|(id, _)| *id)
                                .filter(|id| {
                                    self.item(*id)
                                        .is_some_and(|item| self.folds_inside(item, block.merged()))
                                })
                                .map(|item| Target::Inner {
                                    row: block.key,
                                    item,
                                }),
                        );
                    }
                }
                Shown::Entry(index) if self.folds_in(&self.entries[*index].item, filter) => {
                    keys.push(Target::Block(block.key))
                }
                Shown::Counter { .. } => keys.push(Target::Block(block.key)),
                _ => {}
            }
        }
        keys
    }

    /// Puts the keyboard on the last block that opens on the screen (the
    /// last of all where none shows), or `by` blocks that open from the one
    /// it's on. False when there is none.
    pub fn move_focus(&mut self, by: isize, filter: &Filter, theme: &Theme) -> bool {
        let keys = self.openable(filter, theme);
        let Some(last) = keys.len().checked_sub(1) else {
            self.focus = None;
            return false;
        };
        let at = match self
            .focus
            .and_then(|focus| keys.iter().position(|key| *key == focus))
        {
            Some(at) => at.saturating_add_signed(by).min(last),
            None => {
                let width = self.drawn.area.width as usize;
                let own = matches!(filter, Filter::Worker(..));
                let blocks = self.blocks(filter, theme, width);
                // The blocks the last frame drew, so only theirs are wrapped
                // to find the line the keyboard would be on.
                let drawn: HashSet<u64> = self
                    .drawn
                    .rows
                    .iter()
                    .flatten()
                    .map(|row| row.key)
                    .collect();
                let shown = |target: &Target| {
                    let key = match *target {
                        Target::Block(key) | Target::Inner { row: key, .. } => key,
                    };
                    if !drawn.contains(&key) {
                        return false;
                    }
                    let Some(block) = blocks.iter().find(|block| block.key == key) else {
                        return false;
                    };
                    let Some(line) = self.target_line(*target, block, theme, width, own) else {
                        return false;
                    };
                    self.drawn
                        .rows
                        .iter()
                        .flatten()
                        .any(|row| row.key == key && row.line == line)
                };
                keys.iter().rposition(shown).unwrap_or(last)
            }
        };
        self.focus = Some(keys[at]);
        self.acted.reveal = true;
        true
    }

    /// Opens (`Some(true)`), closes (`Some(false)`) or toggles (`None`) the
    /// block the keyboard is on. The lines above its fold stay where they
    /// are, as under the pointer, and that holds the view. (A content's
    /// line for the keyboard is its last, which may go below the screen as
    /// it opens.) Otherwise its line comes into sight.
    pub fn open_focus(&mut self, open: Option<bool>, filter: &Filter, theme: &Theme) {
        let Some(focus) = self.focus else {
            return;
        };
        let (item, inner) = match focus {
            Target::Block(key) => (key, false),
            Target::Inner { item, .. } => (item, true),
        };
        let held = self.fold_row(item, inner, filter, theme);
        let was = (!is_count(item))
            .then(|| self.fold(item, inner, filter, theme))
            .flatten();
        self.acted.reveal = true;
        if let Some(opened) = self.open_target(focus, open, filter, theme)
            && let Some(row) = held
        {
            self.acted.reveal = false;
            let follows = self.at_end();
            self.acted.pin = if is_count(item) {
                self.drawn.rows.get(row).copied().flatten().map(|at| Pin {
                    fold: Some(FoldId::Row(focus)),
                    door: false,
                    key: at.key,
                    line: at.line,
                    row: row as i64,
                    closes: !opened,
                    follows,
                })
            } else {
                self.fold(item, inner, filter, theme).map(|fold| Pin {
                    follows,
                    ..Pin::held(FoldId::Row(focus), was, fold, row as i64, !opened)
                })
            };
        }
    }

    /// The row of the area the fold of `item` (with `inner`, inside its
    /// Quiet row) was drawn on, or a turn's count's.
    fn fold_row(
        &mut self,
        item: u64,
        inner: bool,
        filter: &Filter,
        theme: &Theme,
    ) -> Option<usize> {
        let at = if is_count(item) {
            None
        } else {
            Some(self.fold(item, inner, filter, theme)?)
        };
        self.drawn.rows.iter().position(|row| {
            row.is_some_and(|row| match &at {
                Some(fold) => (row.key, row.line) == (fold.block, fold.line),
                None => row.key == item,
            })
        })
    }

    /// Opens, closes or toggles `focus`, and returns whether it's open now,
    /// where it changed.
    fn open_target(
        &mut self,
        focus: Target,
        open: Option<bool>,
        filter: &Filter,
        theme: &Theme,
    ) -> Option<bool> {
        let key = match focus {
            Target::Block(key) => key,
            // A call or a thinking inside a Quiet row opens there, a
            // content to its whole.
            Target::Inner { item, .. } => {
                let merged = self.inside_merged(item, filter, theme);
                if !self
                    .item(item)
                    .is_some_and(|item| self.folds_inside(item, merged))
                {
                    return None;
                }
                let entry = self.find_mut(item)?;
                let field = if matches!(entry.item.kind, Kind::Thinking | Kind::Call) {
                    &mut entry.open_quiet
                } else {
                    &mut entry.open
                };
                let was = *field;
                *field = open.unwrap_or(!was);
                let now = *field;
                entry.touch();
                return (now != was).then_some(now);
            }
        };
        if is_count(key) {
            return self
                .open_count(key, open)
                .then(|| self.counts_open.contains(&(key & !COUNT_KEY)));
        }
        if self.quiet_row(key, filter, theme).is_some() {
            let now = self.quiet_open.contains(&key);
            let want = open.unwrap_or(!now);
            if want {
                self.quiet_open.insert(key);
                self.seal(key, filter, theme);
            } else {
                self.quiet_open.remove(&key);
            }
            return (want != now).then_some(want);
        }
        let quiet = self.shown_quiet(key, filter);
        if !self
            .item(key)
            .is_some_and(|item| self.folds_in(item, filter))
        {
            return None;
        }
        let owned = self.item(key).is_some_and(|item| filter.owns(item));
        let mut sealed = false;
        let mut changed = None;
        if let Some(entry) = self.find_mut(key) {
            if quiet && owned && matches!(entry.item.kind, Kind::Thinking | Kind::Call) {
                let was = entry.open_quiet;
                entry.open_quiet = open.unwrap_or(!was);
                changed = (entry.open_quiet != was).then_some(entry.open_quiet);
                sealed = entry.open_quiet && entry.item.kind == Kind::Thinking;
            } else {
                let was = entry.open;
                entry.open = open.unwrap_or(!was);
                changed = (entry.open != was).then_some(entry.open);
            }
            entry.touch();
        }
        // A thinking the reader opened on a line of its own stays there.
        if sealed && self.quiet_sealed.insert(key) {
            self.generation += 1;
        }
        changed
    }

    /// The lines of the block `key` in `filter`'s view, with their marks.
    fn rows_of(
        &mut self,
        key: u64,
        filter: &Filter,
        theme: &Theme,
    ) -> Option<(Vec<Wrapped>, Vec<u64>)> {
        let width = self.drawn.area.width as usize;
        let own = matches!(filter, Filter::Worker(..));
        let blocks = self.blocks(filter, theme, width);
        let block = blocks.iter().find(|block| block.key == key)?;
        let rows = self.block_rows(block, theme, width, own);
        let marks = self.marks(block, theme, width, own);
        let marks = (0..rows.len())
            .map(|row| row_mark(&marks, block, row))
            .collect();
        Some((rows, marks))
    }

    /// The word at `point`, which a double click selects.
    pub fn word_at(
        &mut self,
        point: Point,
        filter: &Filter,
        theme: &Theme,
    ) -> Option<(Point, Point)> {
        let (rows, _) = self.rows_of(point.key, filter, theme)?;
        let line = rows.get(point.line)?;
        let (start, end) = word_columns(line, point.col)?;
        let texts = text_cells(line);
        let at = |col| Point {
            col,
            at: text_at(point.mark >> 10, &texts, col),
            ..point
        };
        Some((at(start), at(end)))
    }

    /// The line at `point`, as the text has it (the display lines it was
    /// wrapped into), which a triple click selects.
    pub fn line_at(
        &mut self,
        point: Point,
        filter: &Filter,
        theme: &Theme,
    ) -> Option<(Point, Point)> {
        let (rows, marks) = self.rows_of(point.key, filter, theme)?;
        let (first, last) = text_line(&rows, point.line)?;
        let at = |line: usize, col: usize| Point {
            line,
            mark: marks[line],
            col,
            at: text_at(marks[line] >> 10, &text_cells(&rows[line]), col),
            ..point
        };
        Some((at(first, 0), at(last, usize::MAX / 2)))
    }

    /// Where `selection` is among `blocks` at `width`, from its start to its
    /// end in the order of the text, each as (block, line, column), with
    /// `index` finding a block by its key. `None` when its text left them.
    fn range(
        &mut self,
        selection: &Selection,
        blocks: &[Block],
        index: impl Fn(u64) -> Option<usize>,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> Option<Range> {
        let (a, b) = (selection.anchor, selection.head);
        let (from, to) = ((index(a.key)?, a), (index(b.key)?, b));
        let (from, to) = if (from.0, from.1.at) <= (to.0, to.1.at) {
            (from, to)
        } else {
            (to, from)
        };
        let mut place = |(index, spot): (usize, Spot), end: bool| {
            let block = &blocks[index];
            let (line, col) = self.spot_place(block, spot.at, end, theme, width, own);
            (index, line, col)
        };
        Some((place(from, false), place(to, true)))
    }

    /// The line of `block` (counting the blank one before it) and the column
    /// that `at` ([`Spot::at`]) names at `width`. A place between characters
    /// is the next one's at a selection's start, and the one's before it at
    /// its `end`, which includes its column.
    fn spot_place(
        &mut self,
        block: &Block,
        at: u64,
        end: bool,
        theme: &Theme,
        width: usize,
        own: bool,
    ) -> (usize, usize) {
        let (count, on) = (at / 2, at % 2 == 1);
        let char = match (on, end) {
            (false, true) if count == 0 => return (0, 0),
            (false, true) => count - 1,
            _ => count,
        };
        let gap = usize::from(block.gap);
        // The line that holds it, the last that starts at or before it.
        let (line, before) = {
            let marks = self.marks(block, theme, width, own);
            let line = marks
                .partition_point(|mark| mark >> 10 <= char)
                .saturating_sub(1);
            (line, marks.get(line).map_or(0, |mark| mark >> 10))
        };
        // A start before a line's first character takes the line from its
        // start, its indentation too.
        if !end && !on && char == before {
            return (gap + line, 0);
        }
        let body = self.body(block, theme, width, own);
        let col = body
            .get(line)
            .and_then(|wrapped| {
                let nth = usize::try_from(char - before).ok()?;
                text_cells(wrapped).get(nth).map(|(col, _)| *col)
            })
            .unwrap_or(usize::MAX / 2);
        (gap + line, col)
    }

    /// The highlighted text, as written, without the view's margins,
    /// gutters and indents, and with the lines wrapped only for the screen
    /// joined again.
    pub fn selected_text(&mut self, filter: &Filter, theme: &Theme) -> Option<String> {
        let selection = self.selection.clone()?;
        let width = self.drawn.area.width as usize;
        let own = matches!(filter, Filter::Worker(..));
        let blocks = self.blocks(filter, theme, width);
        let index = |key: u64| blocks.iter().position(|block| block.key == key);
        let range = self.range(&selection, &blocks, index, theme, width, own)?;
        let mut rows: Vec<((usize, usize), Wrapped)> = Vec::new();
        for (index, block) in blocks
            .iter()
            .enumerate()
            .take(range.1.0 + 1)
            .skip(range.0.0)
        {
            let lines = self.block_rows(block, theme, width, own);
            rows.extend(
                lines
                    .into_iter()
                    .enumerate()
                    .map(|(line, wrapped)| ((index, line), wrapped)),
            );
        }
        copied(rows.iter().map(|(at, wrapped)| (*at, wrapped)), range)
    }
}

/// A view with the feed's settings, the end on the last row ([`GAP_LIMIT`]).
fn new_view() -> FeedView<u64> {
    let mut view = FeedView::new();
    view.feed_mut().set_gap_limit(GAP_LIMIT);
    view
}

/// `lines`, or a blank line in place of none, so every block has a row the
/// reader can be on.
fn some_line(mut lines: Vec<Wrapped>) -> Vec<Wrapped> {
    if lines.is_empty() {
        lines.push(Wrapped::line(Vec::new()));
    }
    lines
}

/// The blank row after a block. (Not text, so a copy leaves it out.)
fn tail_row() -> Wrapped {
    let mut blank = Wrapped::line(Vec::new());
    blank.bare = true;
    blank
}

/// A name for each of `lines`' content that holds when they are wrapped at
/// another width or more comes at their end, for the feed and a selection.
/// A line's mark is the number of characters of text before it (white space
/// and the lines' decoration aside), shifted up 10 bits, and above them its
/// place among the lines that start at the same character, from 1. Marks
/// grow down the lines. The blank line before a block is 0 and the one after
/// it `u64::MAX` ([`row_mark`]).
fn body_marks(lines: &[Wrapped]) -> Vec<u64> {
    let mut marks = Vec::with_capacity(lines.len());
    let mut before = 0u64;
    let mut last = None;
    let mut nth = 0u64;
    for line in lines {
        nth = if last == Some(before) { nth + 1 } else { 0 };
        last = Some(before);
        marks.push(before << 10 | (nth.min(1022) + 1));
        before += text_count(line);
    }
    marks
}

/// How many characters of text `line` has ([`text_cells`]).
fn text_count(line: &Wrapped) -> u64 {
    text_cells(line).len() as u64
}

/// The column and width of each of `line`'s characters of text, white
/// space and decoration aside, which marks and a selection's ends count.
fn text_cells(line: &Wrapped) -> Vec<(usize, usize)> {
    if line.bare {
        return Vec::new();
    }
    let end = text_end(line);
    cells(line)
        .into_iter()
        .filter(|(c, col, _)| *col >= line.skip && *col < end && !blank(c))
        .map(|(_, col, w)| (col, w))
        .collect()
}

/// Where column `col` of a line is in its block's text ([`Spot::at`]), the
/// line's characters of text being `texts` and the block's characters
/// before the line `before`. Past the line's end is after its last
/// character.
fn text_at(before: u64, texts: &[(usize, usize)], col: usize) -> u64 {
    let count = texts
        .iter()
        .take_while(|(start, w)| start + w <= col)
        .count();
    let on = texts.get(count).is_some_and(|(start, _)| *start <= col);
    before
        .saturating_add(count as u64)
        .saturating_mul(2)
        .saturating_add(u64::from(on))
}

/// The mark of `block`'s row `row`, whose lines but the blank ones have the
/// marks `body` ([`body_marks`]).
fn row_mark(body: &[u64], block: &Block, row: usize) -> u64 {
    let gap = usize::from(block.gap);
    match row.checked_sub(gap) {
        None => 0,
        Some(line) => body.get(line).copied().unwrap_or(u64::MAX),
    }
}

/// The row of `block` whose content `mark` names, of its lines with the
/// marks `body` ([`body_marks`]), or the row it's in now.
fn mark_row(body: &[u64], block: &Block, mark: u64) -> usize {
    let gap = usize::from(block.gap);
    match mark {
        0 => 0,
        u64::MAX => (gap + body.len() + usize::from(block.tail)).saturating_sub(1),
        _ => gap + body.partition_point(|at| *at <= mark).saturating_sub(1),
    }
}

/// Brings `line` of `item` into sight of a screen `height` rows tall, where
/// the frame `shown` has it out of sight, to its top or its bottom, and says
/// which.
fn reveal(
    feed: &mut Feed<u64>,
    shown: &Placement,
    item: ItemId,
    line: u32,
    height: u16,
) -> Option<Revealed> {
    let height = i64::from(height);
    let row = match shown.items.iter().find(|placed| placed.item == item) {
        Some(placed) => placed.y + i64::from(line),
        // (Above what shows, or below it. With no rows, a move away from
        // the end, and the line goes on the first row of those that come
        // back.)
        None => match (shown.items.first(), feed.rank(item)) {
            (Some(first), Some(rank)) if feed.rank(first.item).is_some_and(|top| rank < top) => -1,
            (None, _) => -1,
            _ => height,
        },
    };
    if row < 0 {
        feed.place(item, line, 0);
        Some(Revealed::Above)
    } else if row >= height {
        feed.place(item, line, (height - 1).max(0));
        Some(Revealed::Below)
    } else {
        None
    }
}

/// Whether the frame `shown`'s lines are lower than in the frame `before`,
/// by its first item that shows in both, so the reader's scroll up moved a
/// line. A frame with none in both moved them.
fn moved_down(before: &[termelon::feed::Placed], shown: &Placement) -> bool {
    before
        .iter()
        .find_map(|was| {
            let now = shown.items.iter().find(|now| now.item == was.item)?;
            Some(now.y > was.y)
        })
        .unwrap_or(!before.is_empty())
}

/// Whether the frame `shown` of `feed` has rows above the screen.
fn hidden_above(feed: &Feed<u64>, shown: &Placement) -> bool {
    shown
        .items
        .first()
        .is_some_and(|first| first.y < 0 || feed.prev(first.item).is_some())
}

/// Whether the frame `shown` of `feed`, `height` rows tall, shows the end,
/// with no rows of it below the screen.
fn shows_end(feed: &Feed<u64>, shown: &Placement, height: u16) -> bool {
    match shown.items.last() {
        Some(last) => {
            feed.last() == Some(last.item) && last.y + i64::from(last.height) <= i64::from(height)
        }
        None => feed.is_empty(),
    }
}

/// The transcript's blocks for the feed, which measures and draws those it
/// shows, for a frame.
struct Rows<'a> {
    t: &'a mut Transcript,
    blocks: &'a [Block],
    /// Each block's place in `blocks`, by key.
    at: &'a HashMap<u64, usize>,
    theme: &'a Theme,
    width: usize,
    /// It's a worker's own view.
    own: bool,
    /// The transcript's area.
    area: Rect,
    /// What's highlighted, as (block, line, column) from and to.
    range: Option<Range>,
    highlight: Style,
    /// The animation's clock.
    ms: u64,
    /// What each row of the area shows, as drawn.
    rows: Vec<Option<RowRef>>,
    /// Each row's characters of text, as drawn ([`text_cells`]).
    texts: Vec<Vec<(usize, usize)>>,
    /// The lines drawn that move.
    moving: Vec<Moving>,
}

impl Measure<u64> for Rows<'_> {
    fn height(&mut self, key: &u64) -> u32 {
        let Some(index) = self.at.get(key).copied() else {
            return 0;
        };
        let (blocks, theme) = (self.blocks, self.theme);
        let height = self.t.height(&blocks[index], theme, self.width, self.own);
        u32::try_from(height).unwrap_or(u32::MAX)
    }

    fn mark_at(&mut self, key: &u64, row: u32) -> Option<u64> {
        let (blocks, theme) = (self.blocks, self.theme);
        let block = &blocks[*self.at.get(key)?];
        let marks = self.t.marks(block, theme, self.width, self.own);
        Some(row_mark(&marks, block, row as usize))
    }

    fn resolve(&mut self, key: &u64, mark: u64) -> Option<u32> {
        let (blocks, theme) = (self.blocks, self.theme);
        let block = &blocks[*self.at.get(key)?];
        let marks = self.t.marks(block, theme, self.width, self.own);
        u32::try_from(mark_row(&marks, block, mark)).ok()
    }
}

impl FeedRows<u64> for Rows<'_> {
    // (The blocks are made at the area's width, which the feed draws in.)
    fn set_width(&mut self, _width: u16) {}

    fn render(&mut self, key: &u64, rows: std::ops::Range<u32>, area: Rect, buffer: &mut Buffer) {
        let Some(index) = self.at.get(key).copied() else {
            return;
        };
        let (blocks, theme, width) = (self.blocks, self.theme, self.width);
        let block = &blocks[index];
        let t = &mut *self.t;
        // The user's messages sit on a band the width of the screen.
        let band = t.is_user(block).then(|| Style::new().bg(theme.user));
        let focused = t.focus_line(block, theme, width, self.own);
        // The thinking that streams, the live line, its spinner in the
        // markers' column on its first line.
        let thinking = matches!(block.shown, Shown::Entry(entry)
            if t.motion.thinking == Some(t.entries[entry].item.id));
        let working =
            (block.shown == Shown::Working).then(|| text_width(&glyphs::render(t.working_label())));
        let marks = t.marks(block, theme, width, self.own).into_owned();
        let body = t.body(block, theme, width, self.own);
        let first = usize::from(block.gap);
        let (blank, tail) = (Wrapped::line(Vec::new()), tail_row());
        debug_assert!(
            rows.end as usize <= first + body.len() + usize::from(block.tail),
            "the feed measured block {key} otherwise"
        );
        for (row, line) in (area.y..area.bottom()).zip(rows.start as usize..rows.end as usize) {
            let wrapped = match line.checked_sub(first) {
                None => &blank,
                Some(at) => body.get(at).unwrap_or(&tail),
            };
            let gap = block.gap && line == 0;
            if let Some(band) = band.filter(|_| !gap) {
                buffer.set_style(Rect::new(area.x, row, area.width, 1), band);
            }
            buffer.set_line(area.x, row, &Line::from(wrapped.spans.clone()), area.width);
            // The line the keyboard is on.
            if focused == Some(line) {
                buffer.set_style(Rect::new(area.x, row, area.width, 1), self.highlight);
            }
            if let Some((from, to)) = self
                .range
                .and_then(|range| selected_columns(range, (index, line), wrapped))
            {
                for x in from..to.min(width) {
                    if let Some(mut cell) = buffer.cell_mut((area.x + x as u16, row)) {
                        cell.set_style(self.highlight);
                    }
                }
            }
            if thinking && line == first {
                let line = Moving {
                    at: (area.x + SPINNER as u16, row),
                    width: 0,
                };
                motion::paint(buffer, line.at, line.width, theme, self.ms);
                self.moving.push(line);
            }
            match working {
                // (Not text, so the mouse finds the line above it.)
                Some(label) => {
                    if line == first {
                        let line = Moving {
                            at: (area.x + SPINNER as u16, row),
                            width: label,
                        };
                        motion::paint(buffer, line.at, line.width, theme, self.ms);
                        self.moving.push(line);
                    }
                }
                None => {
                    let at = usize::from(row - self.area.y);
                    if let Some(drawn) = self.rows.get_mut(at) {
                        *drawn = Some(RowRef {
                            key: block.key,
                            line,
                            mark: row_mark(&marks, block, line),
                            gap,
                        });
                    }
                    if let Some(texts) = self.texts.get_mut(at) {
                        *texts = text_cells(wrapped);
                    }
                }
            }
        }
    }
}

/// The columns of the word at column `col` of `line` (its first and last
/// characters'), which a double click selects.
pub(super) fn word_columns(line: &Wrapped, col: usize) -> Option<(usize, usize)> {
    let cells = cells(line);
    let at = cells.iter().position(|(_, start, w)| col < start + w)?;
    if at < line_skip(line, &cells) || blank(cells[at].0) {
        return None;
    }
    let word = |c: &str| !blank(c);
    let mut start = at;
    while start > 0 && word(cells[start - 1].0) && cells[start - 1].1 >= line.skip {
        start -= 1;
    }
    let mut end = at;
    while end + 1 < cells.len() && word(cells[end + 1].0) {
        end += 1;
    }
    Some((cells[start].1, cells[end].1))
}

/// The first and last of `rows` that the line of text on row `row` was
/// wrapped into, which a triple click selects.
pub(super) fn text_line(rows: &[Wrapped], row: usize) -> Option<(usize, usize)> {
    rows.get(row)?;
    let mut first = row;
    while first > 0 && rows[first].join != Join::Break {
        first -= 1;
    }
    let mut last = row;
    while last + 1 < rows.len() && rows[last + 1].join != Join::Break {
        last += 1;
    }
    Some((first, last))
}

/// What a copy of `range` takes of `lines` (each with its place, as
/// (block, line)), as written, without the margins, gutters and indents,
/// and with the lines wrapped only for the screen joined again.
pub(super) fn copied<'a>(
    lines: impl IntoIterator<Item = ((usize, usize), &'a Wrapped)>,
    range: Range,
) -> Option<String> {
    let mut text = String::new();
    let mut started = false;
    for (at, wrapped) in lines {
        let Some((from, to)) = selected_columns(range, at, wrapped) else {
            // A blank line inside the selection is still a line of it (a
            // border isn't).
            let inside = at > (range.0.0, range.0.1) && at < (range.1.0, range.1.1);
            if inside && started && !wrapped.bare {
                text.push('\n');
            }
            continue;
        };
        if started {
            text.push_str(match wrapped.join {
                Join::Break => "\n",
                Join::Space => " ",
                Join::Direct => "",
            });
        }
        started = true;
        // A line shown shortened, selected whole, is copied whole.
        match &wrapped.whole {
            Some(whole) if from <= wrapped.skip && to >= text_end(wrapped) => text.push_str(whole),
            _ => text.push_str(&columns(wrapped, from, to)),
        }
    }
    let text = text.trim_end().to_string();
    (!text.is_empty()).then_some(text)
}

/// The look of text highlighted with the mouse.
pub(super) fn highlight(theme: &Theme) -> Style {
    if theme.is_terminal() {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().bg(theme.selection)
    }
}

/// A line's grapheme clusters, with the column each starts at and its width.
fn cells(line: &Wrapped) -> Vec<(&str, usize, usize)> {
    let mut cells = Vec::new();
    let mut col = 0;
    for span in &line.spans {
        for (c, w) in termelon::text::graphemes(&span.content) {
            let w = usize::from(w);
            cells.push((c, col, w));
            col += w;
        }
    }
    cells
}

/// Whether the cluster `c` is white space.
fn blank(c: &str) -> bool {
    c.chars().all(char::is_whitespace)
}

/// The index of a line's first cell of text (after its decoration).
fn line_skip(line: &Wrapped, cells: &[(&str, usize, usize)]) -> usize {
    cells
        .iter()
        .position(|(_, col, _)| *col >= line.skip)
        .unwrap_or(cells.len())
}

/// What is highlighted, from its start to its end in the order of the
/// text, each as (block, line, column).
pub(super) type Range = ((usize, usize, usize), (usize, usize, usize));

/// The columns of `line` (the `at`'th line of a block, as (block, line))
/// that `range` covers, within its text, or `None` when it covers none.
pub(super) fn selected_columns(
    range: Range,
    at: (usize, usize),
    line: &Wrapped,
) -> Option<(usize, usize)> {
    let ((start_block, start_line, start_col), (end_block, end_line, end_col)) = range;
    if line.bare || at < (start_block, start_line) || at > (end_block, end_line) {
        return None;
    }
    let end = text_end(line);
    let from = if at == (start_block, start_line) {
        start_col.max(line.skip)
    } else {
        line.skip
    };
    let to = if at == (end_block, end_line) {
        end_col.saturating_add(1).min(end)
    } else {
        end
    };
    (from < to).then_some((from, to))
}

/// The column after a line's text, its last character before its tail. (A
/// tail may end in blank columns, as a code row's fill to the surface's
/// edge does, or in ink, as a tag does.)
fn text_end(line: &Wrapped) -> usize {
    let cells = cells(line);
    let tail = cells
        .last()
        .map_or(0, |(_, col, w)| col + w)
        .saturating_sub(line.tail);
    cells
        .iter()
        .rev()
        .filter(|(_, col, w)| col + w <= tail)
        .find(|(c, _, _)| !blank(c))
        .map_or(0, |(_, col, w)| col + w)
}

/// The text of `line` in columns `from` to `to`.
fn columns(line: &Wrapped, from: usize, to: usize) -> String {
    cells(line)
        .into_iter()
        .filter(|(_, col, _)| *col >= from && *col < to)
        .map(|(c, _, _)| c)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// `item` without what the terminal doesn't show (a call's parameters and
/// whole result, for apps), which would stay in memory with it. The line
/// that opens a turn for the workers' news says only what their rows here
/// don't, and nothing when they say it all ([`View::shows`]).
fn for_terminal(mut item: Item) -> Item {
    item.parameters = None;
    item.output = None;
    if item.opens_turn
        && let Some(rest) = item.beside_rows.take()
    {
        item.text = rest;
    }
    item
}

/// What a view shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Filter {
    /// The main transcript, in a view.
    Main(View),
    /// A worker's own transcript, in a view.
    Worker(String, View),
}

/// What a view does with an item.
enum Show {
    Hidden,
    Item,
    /// Counted in its turn's tool activity.
    Count,
    /// A worker's line.
    Worker(String),
}

impl View {
    /// What this view shows of an item of the agent whose transcript it
    /// is, the main agent's in the main transcript and a worker's in its
    /// own. One rule serves both, so a worker's view can't differ from the
    /// selected one.
    fn shows(self, item: &Item) -> Show {
        match item.kind {
            // The lines of the workers the agent started.
            Kind::WorkerLine => item.worker.clone().map_or(Show::Hidden, Show::Worker),
            // The status line shows how long the last turn ran, and the
            // context and cost as they change. A line after each turn would
            // repeat it.
            Kind::Turn => Show::Hidden,
            // (The workers' rows say all the news of this turn's line.)
            Kind::Notice if item.opens_turn && item.text.is_empty() => Show::Hidden,
            _ => match self {
                View::Full | View::Quiet => Show::Item,
                View::Messages => match item.kind {
                    Kind::User
                    | Kind::Text
                    | Kind::Message
                    | Kind::Question
                    | Kind::Reply
                    | Kind::Output
                    | Kind::Conversation => Show::Item,
                    Kind::Notice if item.level != Some(Level::Info) => Show::Item,
                    // A worker's row says how the worker stands, as in
                    // every view.
                    Kind::Call if going(item).is_some() => Show::Item,
                    // Tool activity is one line a turn that counts the
                    // calls (as the web page shows it).
                    Kind::Call => Show::Count,
                    // (The agent's thinking is part of its work, not of
                    // what it says.)
                    _ => Show::Hidden,
                },
            },
        }
    }
}

impl Filter {
    /// The same agent's transcript in `view`.
    fn in_view(&self, view: View) -> Filter {
        match self {
            Filter::Main(_) => Filter::Main(view),
            Filter::Worker(id, _) => Filter::Worker(id.clone(), view),
        }
    }

    /// The view whose rule applies to the agent's own items.
    fn view(&self) -> View {
        match self {
            Filter::Main(view) | Filter::Worker(_, view) => *view,
        }
    }

    /// The agent whose transcript it is, the main agent or a worker.
    fn agent(&self) -> &str {
        match self {
            Filter::Main(_) => MAIN_AGENT,
            Filter::Worker(id, _) => id,
        }
    }

    /// Whether `item` is of the agent whose transcript this is, the main
    /// agent's or the worker's.
    fn owns(&self, item: &Item) -> bool {
        match self {
            Filter::Main(_) => item.is_main(),
            Filter::Worker(id, _) => &item.agent == id,
        }
    }
}

/// What kind of block an item makes, for the spacing. Tool activity runs
/// together, and a blank line sets apart what is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Activity,
    Prose,
    /// A command's output.
    Output,
}

fn group(item: &Item) -> Group {
    match item.kind {
        Kind::Call | Kind::Result | Kind::WorkerLine => Group::Activity,
        Kind::Notice | Kind::Thinking => Group::Activity,
        _ => Group::Prose,
    }
}

/// What a block is, for the space around it ([`spacing`]). The work's
/// lines are lines of work, open or not, a worker's report or message to
/// its lead among them, and the terminal draws a worker as one. The banner
/// and a worker's heading read as what is said.
fn block_class(shown: &Shown, entries: &VecDeque<Entry>, group: Group, open: bool) -> Class {
    let line = if open { Class::Open } else { Class::Work };
    match shown {
        Shown::Banner | Shown::Heading(_) => Class::Said,
        Shown::Worker(_) | Shown::Counter { .. } | Shown::Working | Shown::Quiet(_) => line,
        Shown::Entry(index) => match (entries[*index].item.kind, group) {
            (_, Group::Activity) => line,
            (Kind::User, Group::Prose | Group::Output) => Class::User,
            (Kind::Turn | Kind::Conversation, Group::Prose | Group::Output) => Class::TurnEnd,
            (Kind::Result, Group::Prose | Group::Output) => Class::Held,
            (
                Kind::Text
                | Kind::Reply
                | Kind::Message
                | Kind::Question
                | Kind::Output
                | Kind::Call
                | Kind::Thinking
                | Kind::Notice
                | Kind::WorkerLine,
                Group::Prose | Group::Output,
            ) => Class::Said,
        },
    }
}

/// A number that changes when the theme does, so the lines are drawn again.
fn theme_key(theme: &Theme) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    theme.name.hash(&mut hasher);
    format!("{:?}{:?}", theme.text, theme.dim).hash(&mut hasher);
    hasher.finish()
}

/// The left margin every line has, two columns, where the agent's text and
/// the text of every row with a marker start. The marker stands in it
/// ([`marker`]).
const MARGIN: usize = 2;

/// What a content's door says once its whole is no longer kept.
const NO_LONGER_KEPT: &str = "No longer kept";

/// The last line of a command's block that shows its whole output. A click
/// on it shows the first lines again.
const FOLD_CLOSE: &str = "↑ show the first lines only";

/// The line that says the agent works, while it waits on its model.
const WORKING: &str = "Working…";
/// The column of the spinner on the live line, the "Working…" line or a
/// thinking that streams, which is the markers' column.
const SPINNER: usize = 0;

/// The fewest columns a line keeps for its words when what follows them
/// (its outcome) is wide.
const WORDS_MIN: usize = 8;

/// How an item's lines look beyond the item itself.
#[derive(Clone, Copy, Default)]
struct Look<'a> {
    /// A command's block shows its whole output, or an agent's thinking
    /// shows whole.
    open: bool,
    /// How long a running call has run.
    clock: Option<&'a str>,
    /// A call has a detail or content, which its fold opens.
    folds: bool,
    /// It is a worker's row in its lead's view, a report or a message.
    status: Option<quiet::WorkerRow>,
    /// It is the row of a worker it set going.
    worker: Option<&'a WorkerFace>,
    /// It is a code run's code, and these are the calls the code made,
    /// which follow it.
    calls: Option<&'a Calls>,
    /// The questions of a question card shown whole, by id.
    whole: &'a [String],
    /// What a call opens to holds its call as written ([`holds_call`]).
    held: bool,
}

/// What a code run's calls did, after its code in its open Quiet row, one
/// muted line of what those that went well did and a line with ✗ at its
/// right for each that failed or was refused, in the order they came.
fn run_quiet_lines(calls: &Calls, theme: &Theme, width: usize) -> Vec<Wrapped> {
    // Each one line, cut to fit where a word ends (Full has every call
    // whole).
    let line = |text: &str, style: Style, room: usize| {
        let text = rendered(text);
        let shown = cut_words(&text, room.max(1));
        let mut line = Wrapped::line(vec![Span::styled(shown.clone(), style)]);
        if shown != text {
            line.whole = Some(text);
        }
        line
    };
    // (In the order they came, so each keeps its row as the rest come. The
    // summary stands where the first call that went well ended.)
    let mut lines = Vec::new();
    let mut summed = calls.summary.is_empty();
    for call in &calls.lines {
        if !call.failed.is_empty() {
            // (Whole, wrapped, since what failed is what the reader opened
            // the run to see.)
            let failed = [Span::styled(rendered(&call.failed), theme.text())];
            let mut rows = wrap::wrap_lines(&failed, width.saturating_sub(CROSS).max(1), 0);
            cross_at_right(&mut rows, theme, width);
            lines.extend(rows);
        } else if call.status != CallStatus::Running && !summed {
            lines.push(line(&calls.summary, theme.dim(), width));
            summed = true;
        }
    }
    if !summed {
        lines.push(line(&calls.summary, theme.dim(), width));
    }
    lines
}

/// Each of a code run's calls as Full writes it, muted, after its code in
/// Full, the one that runs ending in "…" (the run's own line has its
/// spinner and timer).
fn run_full_lines(calls: &Calls, theme: &Theme, width: usize) -> Vec<Wrapped> {
    calls
        .lines
        .iter()
        .flat_map(|line| {
            // A call that failed is its line whole, wrapped under its words,
            // since what failed is what the reader opened the run to see.
            if line.status == CallStatus::Failed {
                let outcome = match line.outcome.trim() {
                    "" => quiet::FAILED,
                    outcome => outcome,
                };
                let spans = [
                    Span::styled(rendered(&line.text), theme.dim()),
                    Span::styled(rendered(" · "), theme.dim()),
                    Span::styled(glyphs::render("✗").into_owned(), theme.error()),
                    Span::styled(rendered(format!(" {outcome}")), theme.dim()),
                ];
                let rows = wrap::wrap_lines(&spans, width.saturating_sub(MARGIN).max(1), 0);
                return wrap::prefixed(
                    rows,
                    marker(fold_symbol(None), theme.dim()),
                    Span::raw(" ".repeat(MARGIN)),
                );
            }
            let mut item = Item::new(Kind::Call, line.text.clone());
            item.path = line.path;
            item.status = Some(line.status);
            item.outcome = (!line.outcome.is_empty()).then(|| line.outcome.clone());
            // (The one that runs ends in "…", which never gives way, as a
            // running call's line does. Its words are muted all the same.)
            let running = line.status == CallStatus::Running;
            let mut lines = call_line(&item, theme, width, true, None, None, !running);
            if running
                && let Some(words) = lines.first_mut().and_then(|line| line.spans.first_mut())
            {
                words.style = theme.dim();
            }
            lines
        })
        .collect()
}

/// A Quiet row's marker, ▸ (▾ while `fold` is open), or a dot for a row
/// without a fold.
fn fold_symbol(fold: Option<bool>) -> &'static str {
    match fold {
        Some(true) => "▾",
        Some(false) => "▸",
        None => "·",
    }
}

/// The parts after a Quiet row's words that give way where its line is
/// narrow, the last first ([`quiet::fit`]), each with the columns the words
/// keep before it goes. That is its news and its note, which say what
/// happened (or how its job runs, [`quiet::Words::note_runs`]), and how it
/// runs ([`quiet::Words::live`]).
fn quiet_parts(words: &quiet::Words) -> Vec<(String, usize)> {
    let mut parts = Vec::new();
    if let Some(news) = &words.news {
        parts.push((rendered(format!(" ({news})")), quiet::WORDS_KEEP));
    }
    if let Some(note) = &words.note {
        parts.push((rendered(format!(" · {note}")), quiet::note_keep(words)));
    }
    for live in &words.live {
        parts.push((rendered(format!(" · {live}")), quiet::WORDS_KEEP_LIVE));
    }
    parts
}

/// What ends a Quiet row's line and never gives way, while it runs how long
/// it has run and "…".
fn quiet_end(words: &quiet::Words, clock: Option<&str>) -> String {
    let mut end = String::new();
    if words.running {
        if let Some(clock) = clock {
            end.push_str(&format!(" · {clock}"));
        }
        end.push_str(" …");
    }
    rendered(end)
}

/// The widest a running call's clock gets ([`running_clock`]).
const CLOCK_ROOM: &str = "99h+";

/// The columns the end of a running call's line keeps from the start, its
/// clock at its widest ([`CLOCK_ROOM`]) and "…", so its words are cut the
/// same way as the clock comes and grows and the line opens to the same.
fn running_end() -> usize {
    text_width(&rendered(format!(" · {CLOCK_ROOM} …")))
}

/// The columns a failed row's ✗ takes at its right, two from its words,
/// itself, and a blank one after it. (A terminal draws a glyph wider than
/// its cell into the next one, and the last column has none.)
const CROSS: usize = 4;

/// A Quiet row's line as [`quiet_fit`] fits it.
struct QuietFit {
    /// Its words, cut where they don't fit.
    words: String,
    /// What follows them, the parts that fit and its end.
    tail: String,
    /// It cut its words or left out its news or note.
    cut: bool,
    /// It cut its words.
    words_cut: bool,
    /// How many of the parts after its words show ([`quiet::Fit::parts`]).
    parts: usize,
    /// It left out its news or note.
    left_out: bool,
}

/// A Quiet row's words and what follows them as its line at `width` shows
/// them, past its marker, `lead` columns before its words (a worker's
/// name) and its ✗ ([`CROSS`]), by the rule every row's line follows
/// ([`quiet::fit`]).
fn quiet_fit(words: &quiet::Words, width: usize, lead: usize, clock: Option<&str>) -> QuietFit {
    let cross = if words.failed { CROSS } else { 0 };
    let room = width.saturating_sub(MARGIN + lead + cross).max(1);
    let text = rendered(&words.text);
    let parts = quiet_parts(words);
    let end = quiet_end(words, clock);
    let widths: Vec<quiet::Part> = parts
        .iter()
        .map(|(part, keep)| quiet::Part {
            width: text_width(part),
            keep: *keep,
        })
        .collect();
    // (While it runs, its end keeps the room of its clock at its widest.)
    let end_width = match words.running {
        true => text_width(&end).max(running_end()),
        false => text_width(&end),
    };
    let fit = quiet::fit(text_width(&text), end_width, &widths, room);
    let shown = cut_words(&text, fit.words);
    // (Its news or note, which it opens to. How it runs isn't counted, which
    // only takes the room its words leave.)
    let left_out = fit.parts < parts.len() - words.live.len();
    let tail: String = parts[..fit.parts]
        .iter()
        .map(|(part, _)| part.as_str())
        .collect();
    QuietFit {
        cut: shown != text || left_out,
        words_cut: shown != text,
        parts: fit.parts,
        left_out,
        words: shown,
        tail: tail + &end,
    }
}

/// Whether a Quiet row's line at `width` cuts its words or leaves out its
/// news or note, so the row opens to them whole. That is its line as drawn,
/// whose clock keeps its room from the start ([`running_end`]) and whose
/// way of running only takes the room its words leave, so it comes to the
/// same while it runs.
fn quiet_cut(words: &quiet::Words, width: usize) -> bool {
    quiet_fit(words, width, 0, None).cut
}

/// A row's `words` without how it runs ([`quiet::Words::live`]), as what
/// it opens to says them, since how it runs changes with every call.
fn steady_words(words: &quiet::Words) -> quiet::Words {
    quiet::Words {
        live: Vec::new(),
        ..words.clone()
    }
}

/// `text` in `room` columns, cut where a word ends ([`quiet::cut_at_word`])
/// with an ellipsis after it.
pub(super) fn cut_words(text: &str, room: usize) -> String {
    if text_width(text) <= room {
        return text.to_string();
    }
    let ellipsis = glyphs::render("…");
    let Some(left) = room
        .checked_sub(text_width(&ellipsis))
        .filter(|left| *left > 0)
    else {
        return cut_end(text, room);
    };
    let clusters: Vec<(&str, usize)> = termelon::text::graphemes(text)
        .map(|(c, w)| (c, usize::from(w)))
        .collect();
    let kept = quiet::cut_at_word(&clusters, left, quiet::WORDS_KEEP);
    let words: String = clusters[..kept].iter().map(|(c, _)| *c).collect();
    words + &ellipsis
}

/// A Quiet row's line, one line at any width. Its marker (▸, ▾ while `fold`
/// is open, a dot for a row without a fold), its words and what follows
/// them as [`quiet_fit`] fits them, and ✗ at the right of a row that
/// failed. (Its calls are the agent's whose transcript it is, so it names
/// no worker.)
fn quiet_line(
    words: &quiet::Words,
    fold: Option<bool>,
    theme: &Theme,
    width: usize,
    clock: Option<&str>,
) -> Vec<Wrapped> {
    let style = if words.muted {
        theme.dim()
    } else {
        theme.text()
    };
    let fit = quiet_fit(words, width, 0, clock);
    let mut spans = vec![Span::styled(fit.words, style)];
    if !fit.tail.is_empty() {
        spans.push(Span::styled(fit.tail, theme.dim()));
    }
    let cross = if words.failed { CROSS } else { 0 };
    let room = width.saturating_sub(MARGIN + cross).max(1);
    let mut line =
        Wrapped::line(fit_spans(spans, room)).decorated(marker(fold_symbol(fold), theme.dim()));
    if fit.cut {
        line.whole = Some(rendered(words.said()));
    }
    let mut lines = vec![line];
    if words.failed {
        cross_at_right(&mut lines, theme, width);
    }
    lines
}

/// `spans` cut to `room` columns, with an ellipsis where they end early.
fn fit_spans(spans: Vec<Span<'static>>, room: usize) -> Vec<Span<'static>> {
    let mut line = Vec::new();
    let mut used = 0;
    for span in spans {
        let w = text_width(&span.content);
        if used + w <= room {
            used += w;
            line.push(span);
            continue;
        }
        let rest = room.saturating_sub(used);
        if rest > 0 {
            line.push(Span::styled(cut_end(&span.content, rest), span.style));
        }
        break;
    }
    line
}

/// The ✗ of a row that failed, at the right of its first line, a column
/// in from the last ([`CROSS`]).
fn cross_at_right(lines: &mut [Wrapped], theme: &Theme, width: usize) {
    if let Some(first) = lines.first_mut() {
        let used = spans_width(&first.spans);
        let cross = glyphs::render("✗").into_owned();
        let cross_width = text_width(&cross);
        let gap = width.saturating_sub(used + cross_width + 1).max(1);
        // (Not the row's words, so a copy leaves it out.)
        first.spans.push(Span::raw(" ".repeat(gap)));
        first.spans.push(Span::styled(cross, theme.error()));
        first.tail += gap + cross_width;
    }
}

/// `lines` moved right by `indent` columns.
fn indented(lines: Vec<Wrapped>, indent: usize) -> Vec<Wrapped> {
    if indent == 0 {
        return lines;
    }
    lines
        .into_iter()
        .map(|line| line.decorated(Span::raw(" ".repeat(indent))))
        .collect()
}

/// A call's content (its result's block) at `width`, a file's numbers
/// muted, its code in the theme's syntax colours (a code run's on the
/// editor surface, between its [`surface_edges`]), a diff's removed and added
/// lines on the theme's error and success tints (or in those colours, where
/// the theme has no tints). Closed, a content of more rows than a preview
/// shows has its first rows and the door to the rest, muted, which counts
/// the rows it leaves out, and while it's `open` it has them all and the
/// line that closes it ([`content::shows_whole`]). Its numbers and marks
/// are not copied with its text.
fn content_lines(item: &Item, theme: &Theme, width: usize, open: bool) -> Vec<Wrapped> {
    // (A result from an Arko before contents reads as muted text.)
    let kind = item.content.unwrap_or(ContentKind::Muted);
    let gone = content_gone(item);
    let text = content_text(item);
    // (Its numbers fit the whole's widest, so the lines it shows either way
    // keep their columns as it opens, also once the whole goes.)
    let numbers = item
        .number_width
        .unwrap_or_else(|| content::number_width(kind, text));
    // The highlighting of its numbered lines, in their order, the whole's,
    // so what the preview cuts keeps its colour. (Past the size highlighted,
    // its preview has its own.)
    let language = item.language.as_deref();
    let mut painted = code_spans(kind, text, language, theme);
    if painted.is_empty() && item.whole.is_some() {
        painted = code_spans(kind, &item.text, language, theme);
    }
    let mut painted = painted.into_iter();
    let shows_all = open && !gone;
    let mut rows = Vec::new();
    // Its rows, of which those past one more than a preview shows are only
    // counted while it's closed.
    let mut total = 0;
    for line in text.split('\n') {
        let line = content::line(kind, line);
        let takes_spans =
            matches!(line, content::Line::Numbered { .. }) || kind == ContentKind::Code;
        if shows_all || rows.len() <= content::PREVIEW_LINES {
            let spans = match takes_spans {
                true => painted.next().unwrap_or_default(),
                false => Vec::new(),
            };
            let built = content_line_rows(kind, line, numbers, &spans, theme, width);
            total += built.len();
            rows.extend(built);
        } else {
            total += content_line_count(kind, line, numbers, width);
        }
    }
    let cut = !content::shows_whole(total);
    if gone {
        // (Its whole had more rows than a preview shows, so it keeps the
        // rows its door showed, and says it's gone in the door's.)
        rows.truncate(content::PREVIEW_LINES);
    } else if !shows_all {
        rows.truncate(content::shown_rows(total));
    }
    let mut out = Vec::new();
    let edges = match kind {
        ContentKind::Code => surface_edges(theme, width),
        _ => None,
    };
    if let Some([above, _]) = &edges {
        out.push(above.clone());
    }
    out.extend(rows);
    if let Some([_, below]) = edges {
        out.push(below);
    }
    if gone {
        // (Its whole went, to keep the transcript's budget.)
        out.extend(plain(NO_LONGER_KEPT, theme.dim(), width));
    } else if cut && shows_all {
        // (The line that closes it isn't text, so a copy leaves it out.)
        out.extend(
            plain(FOLD_CLOSE, theme.dim(), width)
                .into_iter()
                .map(|line| Wrapped { bare: true, ..line }),
        );
    } else if cut {
        let door = content::more_lines(Some(total - content::PREVIEW_LINES));
        out.extend(plain(&door, theme.dim(), width));
    }
    out
}

/// What a content holds, its whole where its preview leaves some out and
/// the whole is kept.
fn content_text(item: &Item) -> &str {
    item.whole.as_deref().unwrap_or(&item.text)
}

/// Whether a content's preview leaves some out whose whole went, to keep
/// the transcript's budget, so its door can't open.
fn content_gone(item: &Item) -> bool {
    item.more.is_some() && item.whole.is_none()
}

/// Whether a content at `width` has more rows than a preview shows, so it
/// opens to the rest.
fn content_cut(item: &Item, width: usize) -> bool {
    if content_gone(item) {
        return false;
    }
    let kind = item.content.unwrap_or(ContentKind::Muted);
    let text = content_text(item);
    let numbers = item
        .number_width
        .unwrap_or_else(|| content::number_width(kind, text));
    let mut total = 0;
    for line in text.split('\n') {
        total += content_line_count(kind, content::line(kind, line), numbers, width);
        if !content::shows_whole(total) {
            return true;
        }
    }
    false
}

/// The columns before a content's line `line` (its number, its mark, the
/// column before code), with its text.
fn content_lead<'a>(
    kind: ContentKind,
    line: content::Line<'a>,
    numbers: usize,
) -> (usize, &'a str) {
    match line {
        content::Line::Numbered { number, mark, text } => {
            let gap = match mark {
                content::Mark::None => 2,
                _ => 3,
            };
            (numbers.max(text_width(number)) + gap, text)
        }
        content::Line::Plain(text) if kind == ContentKind::Code => (1, text),
        content::Line::Plain(text) => (0, text),
    }
}

/// How many rows a content's line `line` takes at `width`, as
/// [`content_line_rows`] draws it.
fn content_line_count(
    kind: ContentKind,
    line: content::Line,
    numbers: usize,
    width: usize,
) -> usize {
    let (hang, text) = content_lead(kind, line, numbers);
    let room = width.saturating_sub(hang).max(1);
    let text = wrap::clean(&glyphs::render(text));
    if text_width(&text) <= room {
        return 1;
    }
    let code_hang = content::indent(&text).min(room / 2);
    wrap::wrap_lines(&[Span::raw(text)], room, code_hang)
        .len()
        .max(1)
}

/// The rows of a content's line `line` at `width`, its number muted, its
/// code in the theme's syntax colours as `spans` (of its text) say, a code
/// run's on the editor surface, a diff's removed and added lines on their
/// tints.
fn content_line_rows(
    kind: ContentKind,
    line: content::Line,
    numbers: usize,
    spans: &[[u32; 3]],
    theme: &Theme,
    width: usize,
) -> Vec<Wrapped> {
    let (lead, spans, tinted) = match line {
        content::Line::Numbered { number, mark, text } => {
            let tint = match mark {
                content::Mark::Removed => Some(Tint::Removed),
                content::Mark::Added => Some(Tint::Added),
                _ => None,
            };
            let tinted = tint.and_then(|tint| theme.tint(tint));
            // (Shaded to read on the tint.)
            let on = |style: Style| tint.map_or(style, |tint| theme.on_tint(style, tint));
            let (lead, lead_style, base) = match mark {
                content::Mark::None => (format!("{number:>numbers$}  "), theme.dim(), theme.text()),
                content::Mark::Kept => {
                    (format!("{number:>numbers$}   "), theme.dim(), theme.text())
                }
                content::Mark::Removed => (
                    format!("{number:>numbers$} - "),
                    on(theme.error()),
                    if tinted.is_some() {
                        on(theme.text())
                    } else {
                        theme.error()
                    },
                ),
                content::Mark::Added => (
                    format!("{number:>numbers$} + "),
                    on(theme.success()),
                    if tinted.is_some() {
                        on(theme.text())
                    } else {
                        theme.success()
                    },
                ),
            };
            let spans = painted_spans(text, spans, base, |name| theme.syntax(name, tint).map(on));
            (Some(Span::styled(lead, lead_style)), spans, tinted)
        }
        // Code on the editor surface, a column in, in the theme's syntax
        // colours.
        content::Line::Plain(text) if kind == ContentKind::Code => {
            let surface = Style::new().bg(theme.surface);
            let spans = painted_spans(text, spans, theme.text().patch(surface), |name| {
                theme.syntax(name, None).map(|style| style.patch(surface))
            });
            (Some(Span::styled(" ", surface)), spans, Some(surface))
        }
        content::Line::Plain(text) => {
            let style = match kind {
                ContentKind::Plain => theme.text(),
                _ => theme.dim(),
            };
            (None, painted_spans(text, &[], style, |_| None), None)
        }
    };
    let hang = lead.as_ref().map_or(0, |lead| text_width(&lead.content));
    let room = width.saturating_sub(hang).max(1);
    // A line that wraps goes on at its own indent, so it reads as one
    // line, a file's under its code and a job's output under its words.
    // (At most half the room, so a deep indent leaves the line some.)
    let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
    let code_hang = content::indent(&text).min(room / 2);
    let mut wrapped = wrap::wrap_lines(&spans, room, code_hang);
    // (The tint runs under the indent too.)
    if code_hang > 0
        && let Some(tinted) = tinted
    {
        for row in wrapped.iter_mut().skip(1) {
            if let Some(first) = row.spans.first_mut() {
                first.style = tinted;
            }
        }
    }
    // (A blank line keeps its row.)
    if wrapped.is_empty() {
        wrapped.push(Wrapped::line(Vec::new()));
    }
    let mut rows = match lead {
        Some(lead) => {
            let rest = Span::styled(" ".repeat(hang), tinted.unwrap_or_default());
            wrap::prefixed(wrapped, lead, rest)
        }
        None => wrapped,
    };
    // A tinted line's tint runs to its end.
    if let Some(tinted) = tinted {
        for row in &mut rows {
            let pad = width.saturating_sub(spans_width(&row.spans));
            row.spans.push(Span::styled(" ".repeat(pad), tinted));
            row.tail += pad;
        }
    }
    rows
}

/// The half rows above and below code on the editor surface, `width`
/// columns of ▄ and of ▀ in the surface's colour on the background. A row
/// is the least space a terminal has, so with them the surface holds its
/// code half a row from its edges and stands half a row from the lines
/// around it. `None` where the surface shows in the background's colour,
/// so the edges would be blank rows (the terminal's own colours, and some
/// themes' two colours in xterm's 256), or the terminal shows only ASCII.
fn surface_edges(theme: &Theme, width: usize) -> Option<[Wrapped; 2]> {
    if theme.surface == theme.background || glyphs::symbols() == glyphs::Symbols::Ascii {
        return None;
    }
    let style = Style::new().fg(theme.surface).bg(theme.background);
    Some(
        ["▄", "▀"]
            .map(|half| Wrapped::edge(Span::styled(glyphs::render(half).repeat(width), style))),
    )
}

/// The highlighting of each numbered line of a content `text` of `kind`,
/// whose lines are of a file in `language`, where the theme colours code
/// ([`crate::remote::content_line_spans`]).
fn code_spans(
    kind: ContentKind,
    text: &str,
    language: Option<&str>,
    theme: &Theme,
) -> Vec<Vec<[u32; 3]>> {
    if !theme.colours_code() {
        return Vec::new();
    }
    #[cfg(feature = "remote")]
    return crate::remote::content_line_spans(kind, text, language).unwrap_or_default();
    #[cfg(not(feature = "remote"))]
    {
        let _ = (kind, text, language);
        Vec::new()
    }
}

/// `text` in `base`, but for its highlighted `spans` (`[start, end, name]`
/// in bytes), each in the style `style_of` gives its name, if any.
fn painted_spans(
    text: &str,
    spans: &[[u32; 3]],
    base: Style,
    style_of: impl Fn(usize) -> Option<Style>,
) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut push = |part: &str, style: Style| {
        if !part.is_empty() {
            out.push(Span::styled(wrap::clean(&glyphs::render(part)), style));
        }
    };
    let mut at = 0;
    for &[start, end, name] in spans {
        let (start, end) = (start as usize, end as usize);
        if start < at
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            continue;
        }
        push(&text[at..start], base);
        push(&text[start..end], style_of(name as usize).unwrap_or(base));
        at = end;
    }
    push(&text[at..], base);
    out
}

/// A call's detail, one muted line (wrapped) at `width`, which says what
/// its line cut.
fn detail_lines(detail: &str, theme: &Theme, width: usize) -> Vec<Wrapped> {
    plain(detail, theme.dim(), width)
}

/// `lines` behind the bar that hangs from the marker's column, the rail of
/// a call's content in the Full view.
fn railed(lines: Vec<Wrapped>, theme: &Theme) -> Vec<Wrapped> {
    let side = Span::styled(glyphs::render("│ ").into_owned(), theme.dim());
    lines
        .into_iter()
        .map(|line| line.decorated(side.clone()))
        .collect()
}

/// A row's marker (a call's fold triangle, the user's bar, ✉, ·) at the
/// screen's left edge, and the space up to the margin, where the row's text
/// starts. So the calls and the user's messages make a column of their own
/// beside what the agent says and thinks.
fn marker(symbol: &str, style: Style) -> Span<'static> {
    let symbol = glyphs::render(symbol).into_owned();
    let pad = MARGIN.saturating_sub(text_width(&symbol));
    Span::styled(format!("{symbol}{}", " ".repeat(pad)), style)
}

/// The first line of an agent's thinking, the first with text, without
/// Markdown's bold marks, and whether lines with text follow it.
fn thought_first(text: &str) -> (String, bool) {
    let text = wrap::clean(text);
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default().replace("**", "");
    (first, lines.next().is_some())
}

/// Whether a thinking shown closed at `width` leaves some of it out, so it
/// opens. One that fits on its line has nothing to open.
fn thought_has_more(text: &str, width: usize) -> bool {
    let (first, more) = thought_first(text);
    more || text_width(&rendered(&first)) > width.saturating_sub(MARGIN)
}

/// An agent's thinking at `width`, in the text column (a caller adds the
/// margin or the rail before it), dim and italic. Closed it is its first
/// line, which ends with … when it leaves some out. Open it is whole, its
/// paragraphs a blank line apart. `who` names a worker whose thinking shows
/// in another's view, on its first line.
fn thought_lines(
    text: &str,
    theme: &Theme,
    width: usize,
    open: bool,
    who: Option<Span<'static>>,
) -> Vec<Wrapped> {
    let style = theme.dim().add_modifier(Modifier::ITALIC);
    let width = width.max(1);
    let who_width = who.as_ref().map_or(0, |who| text_width(&who.content));
    let room = width.saturating_sub(who_width).max(1);
    let (first, more) = thought_first(text);
    let first = rendered(&first);
    let mut lines = if open && (more || text_width(&first) > room) {
        markdown::render(text, style, theme, room)
    } else {
        let mut shown = cut_end(&first, room);
        // (Where " …" has no room after the line, the line is cut for it.)
        if more && shown == first {
            shown = cut_end(&(first.clone() + &rendered(" …")), room);
        }
        let mut line = Wrapped::line(vec![Span::styled(shown.clone(), style)]);
        // (A copy of it, selected whole, takes it whole.)
        if shown != first {
            line.whole = Some(wrap::clean(text).trim().to_string());
        }
        vec![line]
    };
    if lines.is_empty() {
        lines.push(Wrapped::line(Vec::new()));
    }
    if let Some(who) = who {
        let rest = Span::raw(" ".repeat(who_width));
        lines = wrap::prefixed(lines, who, rest);
    }
    lines
}

/// A worker's report or message to its lead as its row in its lead's view
/// says it ("r1 reported", "r1 messaged the lead"), with how a message's
/// call stands, after ▸ (▾ while it's `open`) when it `folds`. Open, a
/// report shows its Markdown behind the bar. A message's content is its
/// result's block under it.
fn status_lines(
    item: &Item,
    row: quiet::WorkerRow,
    theme: &Theme,
    width: usize,
    look: Look,
) -> Vec<Wrapped> {
    let words = row.words(item.outcome.as_deref());
    let who = format!("{} ", item.agent);
    let cross = if words.failed { CROSS } else { 0 };
    let room = width.saturating_sub(MARGIN + cross).max(1);
    let mut spans = vec![Span::styled(
        who.clone(),
        theme.text().add_modifier(Modifier::BOLD),
    )];
    let style = if words.muted {
        theme.dim()
    } else {
        theme.text()
    };
    let fit = quiet_fit(&words, width, text_width(&who), look.clock);
    let cut = fit.cut;
    spans.push(Span::styled(fit.words, style));
    if !fit.tail.is_empty() {
        spans.push(Span::styled(fit.tail, theme.dim()));
    }
    let fold = look.folds.then_some(look.open);
    let mut line =
        Wrapped::line(fit_spans(spans, room)).decorated(marker(fold_symbol(fold), theme.dim()));
    if cut {
        line.whole = Some(rendered(format!("{who}{}", words.said())));
    }
    let mut lines = vec![line];
    if words.failed {
        cross_at_right(&mut lines, theme, width);
    }
    // (Open, what its line left out, each once, its words whole where it cut
    // them and its note where it left it out.)
    if look.folds && look.open {
        let steady = steady_words(&words);
        let left_out = steady.left_out(fit.words_cut.then_some(steady.text.as_str()), fit.parts);
        if let Some(left_out) = left_out.filter(|_| cut) {
            let inner = width.saturating_sub(MARGIN).max(1);
            lines.extend(railed(
                detail_lines(&rendered(left_out), theme, inner),
                theme,
            ));
        }
    }
    if row == quiet::WorkerRow::Reported && look.folds && look.open {
        let body = markdown::render(
            &item.text,
            theme.text(),
            theme,
            width.saturating_sub(MARGIN).max(1),
        );
        lines.extend(railed(body, theme));
    }
    lines
}

/// Whether a worker's status row of `item` at `width` cuts its words or
/// leaves out its note, so it opens to them whole.
fn status_cut(item: &Item, row: quiet::WorkerRow, width: usize) -> bool {
    let words = row.words(item.outcome.as_deref());
    quiet_fit(&words, width, text_width(&format!("{} ", item.agent)), None).cut
}

/// A call that set a worker going, as the worker's row ([`WorkerFace`]) in
/// every view, after ▸ (▾ while it's open), or a dot when it has nothing to
/// open. Open, its content (the task, or the message) is its result's block
/// under it. A start that failed has ✗ at its right.
fn going_lines(
    item: &Item,
    face: &WorkerFace,
    theme: &Theme,
    width: usize,
    look: Look,
) -> Vec<Wrapped> {
    let failed = item.status == Some(CallStatus::Failed);
    let cross = if failed { CROSS } else { 0 };
    let room = width.saturating_sub(MARGIN + cross).max(1);
    let spans = worker_spans(face, theme, room);
    let fold = look.folds.then_some(look.open);
    let style = if failed { theme.error() } else { theme.dim() };
    let mut lines = vec![Wrapped::line(spans).decorated(marker(fold_symbol(fold), style))];
    if failed {
        cross_at_right(&mut lines, theme, width);
    }
    lines
}

/// A worker's row ([`WorkerFace`]) in `room` columns, every part in its
/// tone. Its ID (or the blank columns where the ID will come) and its facts
/// show whole, and its words give way to them. Words with a short form
/// show whole or as that form. Others are cut down to [`WORDS_MIN`] columns
/// and then left out. Only facts too wide for the row on their own are cut,
/// and then the words keep their few columns.
fn worker_spans(face: &WorkerFace, theme: &Theme, room: usize) -> Vec<Span<'static>> {
    let bold = theme.text().add_modifier(Modifier::BOLD);
    let mut tail = Vec::new();
    for (fact, tone) in &face.facts {
        tail.push(Span::styled(rendered(" · "), theme.dim()));
        let style = match tone {
            Tone::Muted => theme.dim(),
            Tone::Running => theme.accent(),
            Tone::Failed => theme.error(),
            Tone::Stopped => theme.warning(),
        };
        tail.push(Span::styled(fact.clone(), style));
    }
    // (The feed may cut a title just after a space, which goes, so the
    // ellipsis follows the last word.)
    let ellipsis = glyphs::render("…");
    let words = match face.words.strip_suffix(ellipsis.as_ref()) {
        Some(head) if head.ends_with(char::is_whitespace) => {
            format!("{}{ellipsis}", head.trim_end())
        }
        _ => face.words.clone(),
    };
    let lead = match &face.id {
        Some(id) => text_width(id) + 1,
        None if face.reserve > 0 => face.reserve + 1,
        None => 0,
    };
    let left = room.saturating_sub(lead + spans_width(&tail));
    let facts_fit = lead + spans_width(&tail) <= room;
    let shown = if text_width(&words) <= left {
        Some(words)
    } else if let Some(short) = &face.short {
        Some(short.clone())
    } else if left >= WORDS_MIN || !facts_fit {
        Some(cut_end(&words, left.max(WORDS_MIN)))
    } else {
        None
    }
    .filter(|shown| !shown.is_empty());
    let mut spans = Vec::new();
    match (&face.id, &shown) {
        (Some(id), Some(_)) => spans.push(Span::styled(format!("{id} "), bold)),
        (Some(id), None) => spans.push(Span::styled(id.clone(), bold)),
        (None, Some(_)) if face.reserve > 0 => {
            spans.push(Span::raw(" ".repeat(face.reserve + 1)));
        }
        _ => {}
    }
    match shown {
        Some(shown) => spans.push(Span::styled(shown, theme.text())),
        // (With nothing before them, the facts start the row.)
        None if spans.is_empty() && !tail.is_empty() => {
            tail.remove(0);
        }
        None => {}
    }
    spans.extend(tail);
    fit_spans(spans, room)
}

/// Whether what the call `call` opens to, `detail` and its content among
/// `items`, holds its call as written ([`quiet::holds_call`]).
fn holds_call<'a>(
    call: &Item,
    detail: Option<&str>,
    items: impl IntoIterator<Item = &'a Item>,
) -> bool {
    let contents = items
        .into_iter()
        .filter(|item| item.kind == Kind::Result && item.call == Some(call.id))
        .map(|item| item.whole.as_deref().unwrap_or(&item.text));
    let held: Vec<&str> = detail.into_iter().chain(contents).collect();
    quiet::holds_call(&call.text, &held)
}

/// A call's words as its Full line says them, the call as written, on one
/// line.
fn call_words(item: &Item) -> String {
    rendered(wrap::clean(&item.text).replace('\n', " "))
}

/// What follows a call's words on its Full line, unless its line is in a
/// Quiet row (`in_row`), whose own line says how it goes. Once it ended
/// that is its mark ([`quiet::mark`]) and its outcome's words, and while it
/// runs how long it has run (`clock`) and "…". The parts that never give
/// way, each with the mark it is, if any, and the outcome's words, which
/// give way whole ([`quiet::fit`]). A line with no mark (a wait that found
/// its job asking for input) has its dot with its words.
fn call_tail(
    item: &Item,
    clock: Option<&str>,
    in_row: bool,
) -> (Vec<(String, Option<CallStatus>)>, Option<String>) {
    match item.status {
        Some(CallStatus::Ok | CallStatus::Failed) => {
            let outcome = ended_outcome(item);
            // (Its words muted, as a call's that went well, and only the
            // mark in the success's or the error's colour.)
            match quiet::mark(item.status, item.act.as_ref()) {
                Some(mark) => {
                    let glyph = if mark == CallStatus::Failed {
                        "✗"
                    } else {
                        "✓"
                    };
                    let fixed = vec![
                        (rendered(" · "), None),
                        (glyphs::render(glyph).into_owned(), Some(mark)),
                    ];
                    (
                        fixed,
                        outcome.map(|outcome| rendered(format!(" {outcome}"))),
                    )
                }
                None => (
                    Vec::new(),
                    outcome.map(|outcome| rendered(format!(" · {outcome}"))),
                ),
            }
        }
        _ if in_row => (Vec::new(), None),
        _ => {
            let mut parts = Vec::new();
            if let Some(clock) = clock {
                parts.push((rendered(format!(" · {clock}")), None));
            }
            parts.push((format!(" {}", glyphs::render("…")), None));
            (parts, None)
        }
    }
}

/// Whether a call's Full line at `width` cuts its words or leaves out its
/// outcome's words, so the call opens to them whole ([`shown_whole`]). (Its
/// clock keeps its room from the start, so that comes to the same while it
/// runs, [`running_end`].)
fn call_cut(item: &Item, width: usize, who: bool, in_row: bool) -> bool {
    call_fit(item, width, who, None, in_row).cut()
}

/// What an open call shows over its detail of what its line at `width`
/// left out, each once. Where the line cut its words, its words whole,
/// unless what it opens to holds them (`held`, [`holds_call`]). Where it
/// left out its outcome's words, them, after its words whole where they
/// show, and alone where the line shows its words. Never its mark, which
/// its line shows.
fn shown_whole(item: &Item, width: usize, who: bool, in_row: bool, held: bool) -> Option<String> {
    let fit = call_fit(item, width, who, None, in_row);
    let words = (fit.words_cut && !held).then(|| call_words(item));
    let outcome = ended_outcome(item).filter(|_| fit.left_out);
    quiet::call_left_out(words.as_deref(), outcome).map(rendered)
}

/// A call's outcome's words once it ended ([`quiet::ended`]).
fn ended_outcome(item: &Item) -> Option<&str> {
    quiet::ended(item.status, item.outcome.as_deref())
}

/// The columns a call line's words keep before its outcome's words give
/// way ([`quiet::outcome_keep`]).
fn outcome_keep(item: &Item) -> usize {
    quiet::outcome_keep(item.act.as_ref())
}

/// A call's Full line as [`call_fit`] fits it.
struct CallFit {
    /// Its words, cut where they don't fit.
    words: String,
    /// What follows them, each part with the mark it is, if any.
    tail: Vec<(String, Option<CallStatus>)>,
    /// It cut its words (or a file's folders or name).
    words_cut: bool,
    /// It left out its outcome's words.
    left_out: bool,
}

impl CallFit {
    /// It cut its words or left out its outcome's words.
    fn cut(&self) -> bool {
        self.words_cut || self.left_out
    }
}

/// A call's words and what follows them as its Full line at `width` shows
/// them, and what it cut, by the rule every row's line follows
/// ([`quiet::fit`]). The words keep their start ([`quiet::WORDS_KEEP`]),
/// then the outcome's words give way whole, then the words take what's
/// left, cut where a word ends.
/// A file tool's line keeps the file's name whole instead
/// ([`FileLine`](crate::remote::FileLine), [`quiet::file_fit`]). Its
/// outcome's words show only beside that, then its folders give way from
/// their left, a folder at a time, down to "…/", and only then the name, at
/// its end. While it runs, what ends it keeps the room of its clock at its
/// widest ([`running_end`]), so it cuts the same with `clock` or without.
fn call_fit(item: &Item, width: usize, who: bool, clock: Option<&str>, in_row: bool) -> CallFit {
    let words = call_words(item);
    let (mut tail, outcome) = call_tail(item, clock, in_row);
    let who = if who { text_width(&item.agent) + 1 } else { 0 };
    let room = width.saturating_sub(MARGIN + who).max(1);
    let mut fixed: usize = tail.iter().map(|(part, _)| text_width(part)).sum();
    // (A code run's own calls, which carry no act, show no clock.)
    if item.status == Some(CallStatus::Running) && !in_row && item.act.is_some() {
        fixed = fixed.max(running_end());
    }
    let outcome_width = outcome.as_deref().map_or(0, text_width);
    let Some(file) = crate::remote::FileLine::of(&item.text, item.path) else {
        let parts: Vec<quiet::Part> = outcome
            .iter()
            .map(|_| quiet::Part {
                width: outcome_width,
                keep: outcome_keep(item),
            })
            .collect();
        let fit = quiet::fit(text_width(&words), fixed, &parts, room);
        let left_out = outcome.is_some() && fit.parts == 0;
        if !left_out {
            tail.extend(outcome.map(|outcome| (outcome, None)));
        }
        let shown = cut_words(&words, fit.words);
        return CallFit {
            words_cut: shown != words,
            words: shown,
            tail,
            left_out,
        };
    };
    let part = |text: &str| rendered(wrap::clean(text).replace('\n', " "));
    let (lead, folders, name) = (part(file.lead), part(file.folders), part(file.name));
    let elided = rendered("…/");
    let fit = quiet::file_fit(
        text_width(&lead) + fixed,
        outcome_width,
        text_width(&folders),
        text_width(&name),
        text_width(&elided),
        room,
    );
    let left_out = outcome.is_some() && !fit.outcome;
    if !left_out {
        tail.extend(outcome.map(|outcome| (outcome, None)));
    }
    let shown_folders = if fit.folders >= text_width(&folders) {
        folders.clone()
    } else {
        let clusters: Vec<(&str, usize)> = termelon::text::graphemes(&folders)
            .map(|(c, w)| (c, usize::from(w)))
            .collect();
        let from = quiet::folders_from(&clusters, fit.folders.saturating_sub(text_width(&elided)));
        let kept: String = clusters[from..].iter().map(|(c, _)| *c).collect();
        format!("{elided}{kept}")
    };
    // (The name with the rest of the line after it, "app.rs (all)", cut
    // as words are, so a group in parentheses goes whole.)
    let shown_name = cut_words(&name, fit.name);
    CallFit {
        words_cut: shown_folders != folders || shown_name != name,
        words: format!("{lead}{shown_folders}{shown_name}"),
        tail,
        left_out,
    }
}

/// A call's line whole, its words and how it went, as a copy of a line
/// that cuts them copies it.
fn call_whole(item: &Item) -> String {
    let (tail, outcome) = call_tail(item, None, false);
    let mut whole = call_words(item);
    for (part, _) in tail {
        whole.push_str(&part);
    }
    whole + &outcome.unwrap_or_default()
}

/// A call's line as the Full view says it, the call as written and how it
/// went, one line at `width`, its words cut to fit and what follows them
/// whole, after its fold's triangle (`fold`, open or not) or, for a call
/// with nothing to show, a dot. `own` is set in its worker's own view, where
/// a worker's lines don't name it. Inside a Quiet row (`in_row`) the line
/// is muted, as the row's own line says what it does.
fn call_line(
    item: &Item,
    theme: &Theme,
    width: usize,
    own: bool,
    clock: Option<&str>,
    fold: Option<bool>,
    in_row: bool,
) -> Vec<Wrapped> {
    let who = !(item.is_main() || own);
    let mut spans = Vec::new();
    if who {
        spans.push(Span::styled(
            format!("{} ", item.agent),
            theme.text().add_modifier(Modifier::BOLD),
        ));
    }
    let fit = call_fit(item, width, who, clock, in_row);
    let cut = fit.cut();
    let style = if in_row { theme.dim() } else { theme.text() };
    spans.push(Span::styled(fit.words, style));
    for (part, mark) in fit.tail {
        let style = match mark {
            Some(CallStatus::Ok) => theme.success(),
            Some(CallStatus::Failed) => theme.error(),
            _ => theme.dim(),
        };
        spans.push(Span::styled(part, style));
    }
    let room = width.saturating_sub(MARGIN).max(1);
    let mut line =
        Wrapped::line(fit_spans(spans, room)).decorated(marker(fold_symbol(fold), theme.dim()));
    if cut {
        line.whole = Some(call_whole(item));
    }
    vec![line]
}

/// An item's lines at `width` (margins included), with what a copy of each
/// needs. `own` is set in its worker's own view, where a worker's lines don't name it.
/// `look` is how they look.
fn entry_lines(item: &Item, theme: &Theme, width: usize, own: bool, look: Look) -> Vec<Wrapped> {
    let Look {
        open,
        clock,
        folds,
        status,
        worker,
        ..
    } = look;
    // A worker's report or message to its lead, in its lead's view.
    if let Some(row) = status {
        return status_lines(item, row, theme, width, look);
    }
    // The row of a worker the call set going.
    if let Some(face) = worker {
        return going_lines(item, face, theme, width, look);
    }
    // The agent's text starts at the margin, and so does the text of a row
    // with a marker, which stands at the left edge.
    let inner = width.saturating_sub(MARGIN).max(1);
    let blank = || Span::raw(" ".repeat(MARGIN));
    let mark = |symbol: &str, style: Style| marker(symbol, style);
    let worker_prefix = |item: &Item| -> Vec<Span<'static>> {
        if item.is_main() || own {
            Vec::new()
        } else {
            vec![Span::styled(
                format!("{} ", item.agent),
                theme.dim().add_modifier(Modifier::BOLD),
            )]
        }
    };
    match item.kind {
        Kind::User => {
            // A note the agent hasn't read yet is muted.
            let (style, bar) = if item.pending {
                (theme.dim(), theme.dim())
            } else {
                (theme.text(), theme.accent())
            };
            let mut lines = match item.text.is_empty() && !item.files.is_empty() {
                true => Vec::new(),
                false => plain(&item.text, style, inner),
            };
            // The files it carried, a dim line each.
            for sent in &item.files {
                lines.extend(plain(&sent.file.line(), theme.dim(), inner));
            }
            // (Not the user's text, so a copy leaves it out.)
            let tag = user_tag(item).map(|tag| cut_end(tag, inner));
            // A note that waited keeps the room of its "pending" tag once
            // read, so its row keeps its height.
            let waited = item
                .waited_as
                .and_then(|_| tag_of(item.delivery, true))
                .map(|tag| cut_end(tag, inner));
            let room = tag.iter().chain(&waited).map(|tag| text_width(tag)).max();
            if let Some(room) = room {
                let tag = tag.unwrap_or_default();
                let tag_width = text_width(&tag);
                let style = theme.dim().add_modifier(Modifier::ITALIC);
                // At the right of the first row, two columns from its text,
                // where the message doesn't wrap. A message that wraps
                // keeps its rows whole, and the tag has a row of its own
                // under the last.
                let wraps = lines.iter().any(|line| line.join != Join::Break);
                match lines.first_mut() {
                    Some(first) if !wraps && spans_width(&first.spans) + 2 + room <= inner => {
                        if !tag.is_empty() {
                            let tail = inner - spans_width(&first.spans);
                            let gap = " ".repeat(tail - tag_width);
                            first.spans.push(Span::styled(format!("{gap}{tag}"), style));
                            first.tail += tail;
                        }
                    }
                    _ => {
                        let gap = " ".repeat(inner.saturating_sub(tag_width));
                        let mut line =
                            Wrapped::line(vec![Span::styled(format!("{gap}{tag}"), style)]);
                        line.bare = true;
                        lines.push(line);
                    }
                }
            }
            wrap::prefixed(lines, mark("▎", bar), mark("▎", bar))
        }
        Kind::Text | Kind::Reply | Kind::Output => {
            // A command's warning or error keeps its colour.
            let style = match (item.kind, item.level) {
                (Kind::Output, Some(Level::Warn)) => theme.warning(),
                (Kind::Output, Some(Level::Error)) => theme.error(),
                _ => theme.text(),
            };
            let lines = if item.kind == Kind::Output {
                plain(&item.text, style, inner)
            } else {
                markdown::render(&item.text, style, theme, inner)
            };
            let lines = if lines.is_empty() {
                vec![Wrapped::line(Vec::new())]
            } else {
                lines
            };
            wrap::prefixed(lines, blank(), blank())
        }
        Kind::Message => {
            let mut lines = Vec::new();
            // A message a worker got says whose it is, and outside its own
            // view a worker's message to the user says whose it is too.
            let header = match &item.from {
                Some(from) => Some(quiet::mail_label(from, &item.agent)),
                None if !item.is_main() && !own => Some(quiet::mail_label(&item.agent, "you")),
                None => None,
            };
            if let Some(header) = header {
                lines.push(Wrapped::line(vec![Span::styled(
                    header,
                    theme.dim().add_modifier(Modifier::BOLD),
                )]));
            }
            lines.extend(markdown::render(&item.text, theme.text(), theme, inner));
            wrap::prefixed(lines, mark("✉", theme.dim()), blank())
        }
        Kind::Question => {
            // Its questions, boxed as the panel is, each with the line that
            // holds its answer.
            let Some(questions) = &item.questions else {
                // Asked before questions had ids, or no longer kept.
                let mut lines = vec![Wrapped::line(vec![Span::styled(
                    "Arko asked".to_string(),
                    theme.dim(),
                )])];
                lines.extend(markdown::render(&item.text, theme.text(), theme, inner));
                return wrap::prefixed(lines, mark("?", theme.accent()), blank());
            };
            record(&item.text, questions, look.whole, theme, width).lines
        }
        Kind::Call => {
            // A call that has something to show opens to it, the whole of
            // its words where its line cut them, its detail here, and its
            // content as its result's block.
            let fold = folds.then_some(open);
            let mut lines = call_line(item, theme, width, own, clock, fold, false);
            if folds && open {
                // (Where its detail or content holds its call as written,
                // that doesn't show twice.)
                let who = !(item.is_main() || own);
                if let Some(whole) = shown_whole(item, width, who, false, look.held) {
                    lines.extend(railed(detail_lines(&whole, theme, inner), theme));
                }
                if let Some(detail) = &item.detail {
                    lines.extend(railed(detail_lines(detail, theme, inner), theme));
                }
            }
            lines
        }
        Kind::Result => {
            let mut lines = content_lines(item, theme, inner, open);
            if let Some(calls) = look.calls {
                lines.extend(run_full_lines(calls, theme, inner));
            }
            railed(lines, theme)
        }
        Kind::Notice => {
            let (symbol, style) = match item.level {
                Some(Level::Error) => ("✗", theme.error()),
                Some(Level::Warn) => ("!", theme.warning()),
                _ => ("·", theme.dim()),
            };
            // Each line of its text on lines of its own, as a provider's
            // reason may come in lines. The worker's name starts the first.
            let mut lines = Vec::new();
            for (index, line) in item.text.split('\n').enumerate() {
                let mut spans = match index {
                    0 => worker_prefix(item),
                    _ => Vec::new(),
                };
                spans.push(Span::styled(rendered(line), style));
                lines.extend(wrap::wrap_lines(&spans, inner, 0));
            }
            wrap::prefixed(lines, mark(symbol, style), blank())
        }
        Kind::Turn | Kind::Conversation => {
            let rule = glyphs::render("─").into_owned();
            let text = rendered(match &item.detail {
                Some(plan) => format!("{rule}{rule} {} · {plan} ", item.text),
                None => format!("{rule}{rule} {} ", item.text),
            });
            let fill = inner.saturating_sub(text_width(&text));
            let mut spans = vec![Span::styled(text, theme.dim())];
            spans.push(Span::styled(rule.repeat(fill), theme.dim()));
            wrap::prefixed(wrap::wrap_lines(&spans, inner, 0), blank(), blank())
        }
        // In the text column, with no label or marker. The spinner stands in
        // the marker's column while it streams, and a click on any of its
        // lines opens or closes it.
        Kind::Thinking => {
            let who = worker_prefix(item).pop();
            wrap::prefixed(
                thought_lines(&item.text, theme, inner, open, who),
                blank(),
                blank(),
            )
        }
        // Drawn from the worker's summary.
        Kind::WorkerLine => Vec::new(),
    }
}

/// The banner's labels' column.
const BANNER_LABELS: usize = 11;

/// The banner, boxed, with the title, a row for each fact (its label and its
/// value), and the notes under a rule. A copy takes the values and notes,
/// not the box or the labels.
fn banner_lines(banner: &Banner, theme: &Theme, width: usize) -> Vec<Wrapped> {
    let set = theme.borders();
    let (tee_left, tee_right) = match glyphs::symbols() {
        glyphs::Symbols::Ascii => ("+".to_string(), "+".to_string()),
        _ => (
            glyphs::render("├").into_owned(),
            glyphs::render("┤").into_owned(),
        ),
    };
    let border = if theme.is_terminal() {
        theme.dim()
    } else {
        Style::new().fg(theme.border)
    };
    // As wide as the transcript, with the same margin on the right as on
    // the left.
    let outer = width.saturating_sub(2 * MARGIN).max(24);
    let inner = outer - 4;
    let edge = |left: &str, right: &str, title: Option<&str>| {
        let mut spans = vec![
            Span::raw(" ".repeat(MARGIN)),
            Span::styled(left.to_string(), border),
        ];
        let mut used = 2;
        if let Some(title) = title {
            spans.push(Span::styled(
                format!(" {title} "),
                theme.text().add_modifier(Modifier::BOLD),
            ));
            used += text_width(title) + 2;
        }
        spans.push(Span::styled(
            set.horizontal_top.repeat(outer.saturating_sub(used)),
            border,
        ));
        spans.push(Span::styled(right.to_string(), border));
        let mut line = Wrapped::line(spans);
        line.bare = true;
        line
    };
    // A line in the box, `lead` (a label, or nothing) and the text, with
    // the box's sides. The copy starts after the lead.
    let boxed = |lead: Span<'static>, text: Vec<Span<'static>>, join: Join| {
        let lead_width = text_width(&lead.content);
        let used = lead_width
            + text
                .iter()
                .map(|span| text_width(&span.content))
                .sum::<usize>();
        let pad = inner.saturating_sub(used);
        let mut spans = vec![
            Span::raw(" ".repeat(MARGIN)),
            Span::styled(format!("{} ", set.vertical_left), border),
            lead,
        ];
        spans.extend(text);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(format!(" {}", set.vertical_right), border));
        Wrapped {
            spans,
            join,
            skip: MARGIN + 2 + lead_width,
            tail: pad + 2,
            bare: false,
            edge: false,
            whole: None,
        }
    };
    let value_width = inner.saturating_sub(BANNER_LABELS).max(1);
    // A row's value, shortened to fit, and a copy of the row takes it whole.
    let row = |label: &str, value: &str, shown: String| {
        let mut line = boxed(
            Span::styled(format!("{label:<BANNER_LABELS$}"), theme.dim()),
            vec![Span::styled(shown.clone(), theme.text())],
            Join::Break,
        );
        if shown != value {
            line.whole = Some(value.to_string());
        }
        line
    };
    // A blank line above the box, since one row reads as wide as the two
    // columns of margin at its sides.
    let mut above = Wrapped::line(Vec::new());
    above.bare = true;
    let mut lines = vec![above, edge(set.top_left, set.top_right, Some("Arko"))];
    lines.push(row(
        "Model",
        &banner.model,
        cut_end(&banner.model, value_width),
    ));
    lines.push(row(
        "Workers",
        &banner.workers,
        cut_end(&banner.workers, value_width),
    ));
    lines.push(row(
        "Workspace",
        &banner.workspace,
        cut_middle(&banner.workspace, value_width),
    ));
    lines.push(row(
        "Session",
        &banner.session,
        cut_end(&banner.session, value_width),
    ));
    if let Some(project) = &banner.project {
        lines.push(row("Project", project, cut_end(project, value_width)));
    }
    if !banner.tools.is_empty() {
        let tools = rendered(banner.tools.join(" · "));
        let spans = [Span::styled(tools, theme.text())];
        // Tools may take more than a line, under their value.
        for (n, line) in wrap::wrap_lines(&spans, value_width, 0)
            .into_iter()
            .enumerate()
        {
            let label = if n == 0 { "Tools" } else { "" };
            lines.push(boxed(
                Span::styled(format!("{label:<BANNER_LABELS$}"), theme.dim()),
                line.spans,
                line.join,
            ));
        }
    }
    if banner.model_note.is_some() || !banner.notes.is_empty() {
        lines.push(edge(&tee_left, &tee_right, None));
        let model_note = banner.model_note.iter().map(|note| (note.clone(), None));
        for (note, level) in model_note.chain(banner.notes.iter().cloned()) {
            let style = match level {
                Some(Level::Warn) => theme.warning(),
                Some(Level::Error) => theme.error(),
                _ => theme.dim(),
            };
            let spans = [Span::styled(note, style)];
            for line in wrap::wrap_lines(&spans, inner, 0) {
                lines.push(boxed(Span::raw(""), line.spans, line.join));
            }
        }
    }
    lines.push(edge(set.bottom_left, set.bottom_right, None));
    lines
}

/// What a question card holds open for an answer, on the line its answer
/// takes once given.
pub(super) const HELD: &str = "Needs your answer";

/// A question card's lines ([`record`]), and for each line the question
/// it belongs to, by its place in the card (none for the box's edges).
struct Record {
    lines: Vec<Wrapped>,
    owners: Vec<Option<usize>>,
    /// Whether each question's last line is cut, or would be but shows
    /// whole, so a click on it shows it whole or cut again.
    cuts: Vec<bool>,
}

/// A question card, boxed as the answer panel is, with `heading` in its top
/// edge and the row's "?" beside it, in the accent while a question is
/// open. Each question follows, numbered as the panel numbers it, with a
/// line under it that holds its answer. The line says [`HELD`] while the
/// question is open, then the answer, or what else became of it. It's cut
/// to fit, unless its question is among `whole` (by id), so a question
/// settling never changes the card's height. A copy takes the questions and
/// their lines whole, not the box.
fn record(
    heading: &str,
    questions: &[crate::questions::AgentQuestion],
    whole: &[String],
    theme: &Theme,
    width: usize,
) -> Record {
    use crate::questions::QuestionState;
    let set = theme.borders();
    // The box needs nothing from the user, so it's drawn as quietly as an
    // overlay's, not in the open panel's accent. The "?" says when a
    // question waits.
    let border = Style::new().fg(if theme.is_terminal() {
        termelon::style::Color::Reset
    } else {
        theme.border
    });
    let asking = questions.iter().any(|question| question.state.is_open());
    // As wide as the transcript, with the same margin on the right as on
    // the left.
    let outer = width.saturating_sub(2 * MARGIN).max(24);
    let inner = outer - 4;
    let edge = |left: &str, right: &str, title: Option<&str>| {
        let mut spans = vec![
            Span::raw(" ".repeat(MARGIN)),
            Span::styled(left.to_string(), border),
        ];
        let mut used = 2;
        if let Some(title) = title {
            let title = cut_end(&rendered(title), outer.saturating_sub(4));
            used += text_width(&title) + 2;
            spans.push(Span::styled(format!(" {title} "), theme.dim()));
        }
        spans.push(Span::styled(
            set.horizontal_top.repeat(outer.saturating_sub(used)),
            border,
        ));
        spans.push(Span::styled(right.to_string(), border));
        Wrapped {
            bare: true,
            ..Wrapped::line(spans)
        }
    };
    // `line` in the box, `lead` columns in, between its sides.
    let side = |line: Wrapped, lead: usize| {
        let pad = inner.saturating_sub(lead + spans_width(&line.spans));
        let mut spans = vec![
            Span::raw(" ".repeat(MARGIN)),
            Span::styled(format!("{} ", set.vertical_left), border),
            Span::raw(" ".repeat(lead)),
        ];
        spans.extend(line.spans);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(format!(" {}", set.vertical_right), border));
        Wrapped {
            spans,
            skip: MARGIN + 2 + lead + line.skip,
            tail: line.tail + pad + 2,
            ..line
        }
    };
    let mut top = edge(set.top_left, set.top_right, Some(heading));
    let mark = if asking { theme.accent() } else { theme.dim() };
    top.spans[0] = marker("?", mark);
    let mut lines = vec![top];
    let mut owners = vec![None];
    let mut cuts = Vec::new();
    // The numbers keep two digits' room, or the widest number's, aligned on
    // their last digit, so the questions' words share a column past them.
    let digits = questions
        .iter()
        .filter_map(|question| question.number)
        .max()
        .map_or(0, |last| last.to_string().len().max(2));
    for (at, question) in questions.iter().enumerate() {
        let number = question
            .number
            .map(|number| format!("{number:>digits$}. "))
            .unwrap_or_default();
        let indent = 2 + text_width(&number);
        let room = inner.saturating_sub(indent).max(4);
        let text = question.question.trim().to_string();
        let mut text = markdown::render(&text, theme.text(), theme, room);
        if text.is_empty() {
            text.push(Wrapped::line(Vec::new()));
        }
        for (row, line) in text.into_iter().enumerate() {
            if row == 0 {
                let number = Span::styled(number.clone(), theme.text());
                lines.push(side(line.decorated(number), 2));
            } else {
                lines.push(side(line, indent));
            }
            owners.push(Some(at));
        }
        // The user's answer in their text's colour, Arko's words dim.
        let (said, style) = match outcome(&question.state) {
            None => (HELD.to_string(), theme.dim()),
            Some(said) if matches!(question.state, QuestionState::Answered { .. }) => {
                (said, theme.text())
            }
            Some(said) => (said, theme.dim()),
        };
        // On one line, its own line breaks spaces. Shown whole, it keeps
        // them, and a copy of its one line takes it whole.
        let said = said.trim().to_string();
        let line = rendered(said.split_whitespace().collect::<Vec<_>>().join(" "));
        let cut = text_width(&line) > room || said.contains('\n');
        let held = if cut && whole.contains(&question.id) {
            plain(&said, style, room)
        } else {
            let mut held = Wrapped::line(vec![Span::styled(cut_words(&line, room), style)]);
            if cut {
                held.whole = Some(said);
            }
            vec![held]
        };
        for line in held {
            lines.push(side(line, indent));
            owners.push(Some(at));
        }
        cuts.push(cut);
    }
    lines.push(edge(set.bottom_left, set.bottom_right, None));
    owners.push(None);
    Record {
        lines,
        owners,
        cuts,
    }
}

/// `text` in `width` columns, cut at its end with an ellipsis.
pub(super) fn cut_end(text: &str, width: usize) -> String {
    if text_width(text) <= width {
        return text.to_string();
    }
    let mut cut = String::new();
    let mut used = 0;
    for (c, w) in termelon::text::graphemes(text) {
        let w = usize::from(w);
        if used + w + 1 > width {
            break;
        }
        cut.push_str(c);
        used += w;
    }
    // (The ellipsis follows the last word, not a space after it.)
    cut.trim_end().to_string() + &glyphs::render("…")
}

/// `text` in `width` columns, cut in its middle with an ellipsis, so a path
/// keeps its start and its end (the folder that matters).
fn cut_middle(text: &str, width: usize) -> String {
    if text_width(text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let room = width.saturating_sub(1);
    let head = room / 2;
    let tail = room - head;
    let start: String = chars.iter().take(head).collect();
    let end: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{start}{}{end}", glyphs::render("…"))
}

/// What the user's text became, when it isn't the usual (a new turn). A
/// note the agent hasn't read is "pending", and once it has, it is a message
/// like any other. A command reads as one by itself.
fn user_tag(item: &Item) -> Option<&'static str> {
    tag_of(item.delivery, item.pending)
}

/// [`user_tag`] of a message that went as `delivery`, and waits to be read
/// when `pending`.
fn tag_of(delivery: Option<Delivery>, pending: bool) -> Option<&'static str> {
    match delivery {
        Some(Delivery::Note) if pending => Some("pending"),
        Some(Delivery::Answer) => Some("answer"),
        Some(Delivery::Queued) => Some("queued"),
        _ => None,
    }
}

/// `text` (Arko's words around the agent's) with its symbols as the
/// terminal shows them.
fn rendered(text: impl AsRef<str>) -> String {
    glyphs::render(text.as_ref()).into_owned()
}

/// `text` as it is, wrapped.
fn plain(text: &str, style: Style, width: usize) -> Vec<Wrapped> {
    let text = wrap::clean(&glyphs::render(text));
    let mut lines = Vec::new();
    for line in text.split('\n') {
        lines.extend(wrap::wrap_lines(
            &[Span::styled(line.to_string(), style)],
            width,
            0,
        ));
    }
    lines
}

fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| text_width(&span.content)).sum()
}

/// How long a running call has run, once that is a second or more, so a
/// quick call doesn't flash a time ([`running_clock`]).
fn running_time(item: &Item, now: i64) -> Option<String> {
    let ms = now - item.at;
    (item.status == Some(CallStatus::Running) && ms >= 1000).then(|| running_clock(ms))
}

/// How long `ms` milliseconds of a running call read on its line, "45s" or
/// "12m", from an hour on in whole hours ("2h"), and "99h+" past that. So
/// it never takes more room than its line keeps for it ([`CLOCK_ROOM`]).
fn running_clock(ms: i64) -> String {
    match ms / 3_600_000 {
        0 => duration(ms),
        hours @ 1..=99 => format!("{hours}h"),
        _ => "99h+".to_string(),
    }
}

/// A worker's state in a word, and its style.
pub fn state(worker: &WorkerSummary, theme: &Theme) -> (&'static str, Style) {
    match worker.state {
        WorkerState::Queued => ("queued", theme.dim()),
        WorkerState::Running => ("running", theme.accent()),
        WorkerState::Finished => ("finished", theme.success()),
        WorkerState::Failed => ("failed", theme.error()),
        WorkerState::Stopped => ("stopped", theme.warning()),
    }
}

/// How long the worker has run in all its runs, also those before the
/// session was opened again. `None` until it has run.
pub fn worker_time(worker: &WorkerSummary) -> Option<String> {
    run_time(worker, super::clock::now_ms()).map(duration)
}

/// The worker's run time at `now` in milliseconds (its runs that ended and
/// the current one so far), once it has run.
pub fn run_time(worker: &WorkerSummary, now: i64) -> Option<i64> {
    (worker.ran_ms > 0 || worker.running_since.is_some())
        .then(|| i64::try_from(worker.run_time_ms(now)).unwrap_or(i64::MAX))
}

/// A worker's placeholder, where it went on with no call of its lead's to
/// stand for it (a message from the user set it going), as the row of a
/// call that set it going says it ([`worker_spans`]), after the dot of a
/// row with nothing to open, since a click opens the worker's own view. How
/// the worker stands shows only on its `latest` row.
fn worker_line(
    worker: Option<&WorkerSummary>,
    id: &str,
    latest: bool,
    theme: &Theme,
    width: usize,
) -> Wrapped {
    let title = worker.map_or("", |worker| worker.title.as_str());
    let facts = match worker {
        Some(worker) if latest => {
            worker_facts(worker.state, worker.tool_calls, worker_time(worker))
        }
        _ => Vec::new(),
    };
    let face = WorkerFace {
        id: Some(id.to_string()),
        words: rendered(title),
        facts,
        ..WorkerFace::default()
    };
    let room = width.saturating_sub(MARGIN).max(1);
    Wrapped::line(worker_spans(&face, theme, room))
        .decorated(marker(fold_symbol(None), theme.dim()))
}

/// A worker view's heading, the worker's ID, task and state, and its run
/// time ([`worker_time`]).
fn heading_lines(
    worker: &WorkerSummary,
    time: Option<&str>,
    theme: &Theme,
    width: usize,
) -> Vec<Wrapped> {
    let inner = width.saturating_sub(MARGIN).max(1);
    let (word, style) = state(worker, theme);
    let mut spans = vec![
        Span::styled(
            format!("{} ", worker.id),
            theme.text().add_modifier(Modifier::BOLD),
        ),
        Span::styled(worker.title.clone(), theme.text()),
        Span::styled(rendered(" · "), theme.dim()),
        Span::styled(word.to_string(), style),
    ];
    if let Some(time) = time {
        spans.push(Span::styled(rendered(format!(" · {time}")), theme.dim()));
    }
    wrap::prefixed(
        wrap::wrap_lines(&spans, inner, 0),
        Span::raw("  "),
        Span::raw("  "),
    )
}

/// What became of a question, as its card's record says it under the
/// question (`None` while it is open).
fn outcome(state: &crate::questions::QuestionState) -> Option<String> {
    use crate::questions::QuestionState;
    Some(match state {
        QuestionState::Open => return None,
        QuestionState::Answered { answer } => answer.clone(),
        QuestionState::AnsweredInMessage => "Answered in your message".to_string(),
        QuestionState::Closed { why: Some(why) } => format!("Arko closed it. {}", why.trim()),
        QuestionState::Closed { why: None } => "Arko closed it".to_string(),
        QuestionState::Dismissed => "Dismissed".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{Act, Source};

    fn item(id: u64, kind: Kind, text: &str) -> Item {
        let mut item = Item::new(kind, text);
        item.id = id;
        item.at = chrono::Utc::now().timestamp_millis();
        item
    }

    fn rows(transcript: &mut Transcript, filter: &Filter, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        transcript.draw(&mut buffer, area, filter, &Theme::terminal());
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer.symbol((x, y)).to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn full() -> Filter {
        Filter::Main(View::Full)
    }

    /// A notice's text in lines, such as a provider's reason for a refusal,
    /// keeps them. Each starts a line of its own, and the words on either
    /// side of a break stay apart. A worker's name starts its first line.
    #[test]
    fn a_notice_keeps_its_lines() {
        let text = "The turn failed. It doesn't offer it.\n\nNext steps:\n  1. Set the tier.\n  2. Ask again.";
        let mut failed = item(1, Kind::Notice, text);
        failed.level = Some(Level::Error);
        let lines = entry_lines(&failed, &Theme::terminal(), 40, false, Look::default());
        assert_eq!(
            shown(&lines),
            [
                "✗ The turn failed. It doesn't offer it.",
                "  ",
                "  Next steps:",
                "    1. Set the tier.",
                "    2. Ask again.",
            ]
        );
        let mut failed = item(2, Kind::Notice, "failed (It refused.\nSet the tier.)").agent("r1");
        failed.level = Some(Level::Error);
        let lines = entry_lines(&failed, &Theme::terminal(), 40, false, Look::default());
        assert_eq!(
            shown(&lines),
            ["✗ r1 failed (It refused.", "  Set the tier.)"]
        );
    }

    #[test]
    fn a_web_message_that_fits_uses_one_row() {
        let mut user = item(1, Kind::User, "Please keep the old file name.");
        user.delivery = Some(Delivery::Turn);
        user.source = Some(Source::Web);
        let lines = entry_lines(&user, &Theme::terminal(), 32, false, Look::default());
        assert_eq!(shown(&lines), ["▎ Please keep the old file name."]);
    }

    /// A code run's row opens to its code from the start, then what its
    /// code's calls did, then its result, in Quiet and in Full, where it is
    /// open from the start as a command is. Its code's door opens the rest
    /// below the preview and closes it again, and no line above the door
    /// moves either way.
    #[test]
    fn a_code_runs_code_door_opens_the_rest_and_closes_it() {
        let theme = Theme::terminal();
        let (feed, runs) = crate::remote::code_runs::feed();
        let code: Vec<&str> = runs[0].code.lines().collect();
        for view in [View::Quiet, View::Full] {
            let filter = Filter::Main(view);
            let mut t = Transcript::new();
            t.reset(feed.subscribe().0);
            // The first run, its call and its code's block.
            let call = t
                .entries
                .iter()
                .find(|entry| {
                    entry
                        .item
                        .act
                        .as_ref()
                        .is_some_and(|act| act.kind == ActKind::Code)
                })
                .map(|entry| entry.item.id)
                .unwrap();
            if view == View::Quiet {
                let shown = rows(&mut t, &filter, 100, 90);
                assert_eq!(
                    shown[2], "▸ Ran code to count TODO comments per crate",
                    "{shown:?}"
                );
                t.toggle(call, 2, &filter, &theme);
            }
            let shown = rows(&mut t, &filter, 100, 90);
            let at = shown
                .iter()
                .position(|row| row == "│ … 4 more lines")
                .unwrap_or_else(|| panic!("{view:?} {shown:?}"));
            assert_eq!(
                shown[at - 16],
                format!("│  {}", code[0]),
                "{view:?} {shown:?}"
            );
            // What the calls did follows the code, then the result.
            let after = match view {
                View::Quiet => "│ Listed 1 folder and read 3 files",
                _ => "│ · list crates · ✓ 4 entries",
            };
            assert_eq!(shown[at + 1], after, "{view:?} {shown:?}");
            assert!(
                shown[at..].iter().any(|row| row == "│ 31 arko_agents"),
                "{shown:?}"
            );
            // A click on the door opens it, and one on what the calls did
            // opens nothing, in Full the last of the calls' lines too, the
            // last line of the code's block.
            let fold = |t: &mut Transcript, y: usize| {
                t.fold_at(4, y as u16, &filter, &theme)
                    .map(|fold| fold.item)
            };
            assert_eq!(fold(&mut t, at), Some(call + 1), "{view:?}");
            assert_eq!(fold(&mut t, at + 1), None, "{view:?}");
            if view == View::Full {
                let last = (at + 1..shown.len())
                    .take_while(|y| shown[*y].starts_with("│ · "))
                    .last()
                    .unwrap_or_else(|| panic!("{shown:?}"));
                assert_eq!(fold(&mut t, last), None, "{}", shown[last]);
            }
            t.toggle(call + 1, at as u16, &filter, &theme);
            let opened = rows(&mut t, &filter, 100, 90);
            assert_eq!(
                opened[..at],
                shown[..at],
                "{view:?}: nothing above the door moves"
            );
            assert_eq!(
                opened[at],
                format!("│  {}", code[16]),
                "{view:?} {opened:?}"
            );
            assert_eq!(
                opened[at + 3],
                format!("│  {}", code[19]),
                "{view:?} {opened:?}"
            );
            assert_eq!(opened[at + 4], "│ ↑ show the first lines only", "{view:?}");
            t.toggle(call + 1, (at + 4) as u16, &filter, &theme);
            assert_eq!(
                rows(&mut t, &filter, 100, 90),
                shown,
                "{view:?}: it closes again"
            );
        }
    }

    /// A code run's count of calls and the call that runs show only in the
    /// room its words leave, each whole, so they never cut its words. Whether
    /// a Quiet row shows its words whole inside it goes by its words and the
    /// width alone.
    #[test]
    fn how_a_row_runs_leaves_its_words_whole_out_of_it() {
        let words = quiet::Words {
            text: "Running code to rename the setting in every crate".into(),
            running: true,
            ..quiet::Words::default()
        };
        let calls = " · 2 tool calls";
        let width = MARGIN + text_width(&words.text) + running_end() + text_width(calls);
        let live = quiet::Words {
            live: vec!["2 tool calls".into(), "reading src/main.rs".into()],
            ..words.clone()
        };
        let line = |words: &quiet::Words, width: usize| {
            quiet_line(words, Some(true), &Theme::terminal(), width, None)
                .iter()
                .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
                .collect::<String>()
        };
        let drawn = line(&live, width);
        assert!(drawn.contains("every crate · 2 tool calls"), "{drawn}");
        assert!(!drawn.contains("reading"), "{drawn}");
        assert!(!quiet_cut(&words, width));
        assert!(!quiet_cut(&live, width));
        // A column less, the count goes whole and the words stay whole.
        let drawn = line(&live, width - 1);
        assert!(
            drawn.contains("every crate") && !drawn.contains("tool calls"),
            "{drawn}"
        );
        assert!(!quiet_cut(&live, width - 1));
        // Where the words alone don't fit, the row opens to them whole.
        let narrow = width - text_width(calls) - 1;
        assert!(quiet_cut(&words, narrow));
        assert!(quiet_cut(&live, narrow));
    }

    /// The rows of a drawn transcript down to its last that isn't blank.
    fn drawn_rows(transcript: &mut Transcript, width: u16) -> Vec<String> {
        let mut drawn = rows(transcript, &full(), width, 30);
        while drawn.last().is_some_and(String::is_empty) {
            drawn.pop();
        }
        drawn
    }

    /// A question card boxes its questions from the start, each with a line
    /// that holds its answer. As each settles, its answer, or what else
    /// became of it, takes that line, so the card keeps its height and every
    /// other row. The "?" beside its top edge stays.
    #[test]
    fn a_question_card_holds_a_line_for_each_answer() {
        use crate::questions::QuestionState;
        let mut t = Transcript::new();
        let mut card = item(1, Kind::Question, "Arko asked 2 questions");
        let mut questions = crate::tui::app::tests::asking().questions;
        card.questions = Some(questions.clone());
        t.apply(Update::Item(card.clone()));
        let open = drawn_rows(&mut t, 40);
        assert!(open[0].starts_with('?'), "{open:#?}");
        let held: Vec<usize> = (0..open.len())
            .filter(|at| open[*at].contains(HELD))
            .collect();
        assert_eq!(held.len(), 2, "{open:#?}");
        let mut settle = |at: usize, state: QuestionState, says: &str| {
            questions[at].state = state;
            card.questions = Some(questions.clone());
            t.apply(Update::Change(card.clone()));
            let now = drawn_rows(&mut t, 40);
            assert_eq!(now.len(), open.len(), "{now:#?}");
            assert!(now[held[at]].contains(says), "{now:#?}");
            for row in (0..open.len()).filter(|row| !held.contains(row)) {
                assert_eq!(now[row], open[row]);
            }
            now
        };
        let answered = QuestionState::Answered {
            answer: "Spaces".into(),
        };
        let both = settle(0, answered, "Spaces");
        let closed = QuestionState::Closed {
            why: Some("Found it".into()),
        };
        settle(1, closed, "Found it");
        assert_eq!(both[held[1]], open[held[1]]);
    }

    /// The numbers of a card's questions keep two digits' room, aligned on
    /// their last digit, so the words of its questions and the lines under
    /// them share a column, 10 among them.
    #[test]
    fn a_cards_questions_share_a_column_past_their_numbers() {
        let mut card = item(1, Kind::Question, "Arko asked 10 questions");
        let template = crate::tui::app::tests::asking().questions.remove(1);
        let questions: Vec<_> = (1..=10)
            .map(|number| {
                let mut question = template.clone();
                question.id = format!("q{number}");
                question.question = format!("Question w{number}?");
                question.number = Some(number);
                question
            })
            .collect();
        card.questions = Some(questions);
        let mut t = Transcript::new();
        t.apply(Update::Item(card));
        let drawn = drawn_rows(&mut t, 60);
        let columns: HashSet<usize> = drawn
            .iter()
            .filter_map(|row| {
                let at = row.find("Question w").or_else(|| row.find(HELD))?;
                Some(row[..at].chars().count())
            })
            .collect();
        assert_eq!(columns.len(), 1, "{drawn:#?}");
        let dots: HashSet<usize> = drawn
            .iter()
            .filter_map(|row| Some(row[..row.find(". Question w")?].chars().count()))
            .collect();
        assert_eq!(dots.len(), 1, "{drawn:#?}");
    }

    /// A long answer is cut on its line where a word ends, so it doesn't
    /// change the card's height, and a copy takes it whole. A click on it
    /// shows it whole below its line, which keeps every row above it, and
    /// another cuts it again, while another question of the card is open.
    /// A click on the open question is for the panel, and on the card's
    /// edges for nothing of its own.
    #[test]
    fn a_long_answer_is_cut_to_its_line_and_a_click_shows_it_whole() {
        use crate::questions::QuestionState;
        let answered = |answer: &str| {
            let mut card = item(1, Kind::Question, "Arko asked 2 questions");
            let mut questions = crate::tui::app::tests::asking().questions;
            questions[0].state = QuestionState::Answered {
                answer: answer.into(),
            };
            card.questions = Some(questions);
            let mut t = Transcript::new();
            t.apply(Update::Item(card.clone()));
            (t, card)
        };
        let answer = "Spaces, four wide, and keep the tabs in the Makefile and in vendor";
        let (mut short, _) = answered("Spaces");
        let (mut t, card) = answered(answer);
        let theme = Theme::terminal();
        let cut = drawn_rows(&mut t, 40);
        assert_eq!(cut.len(), drawn_rows(&mut short, 40).len(), "{cut:#?}");
        let line = cut
            .iter()
            .position(|row| row.contains("Spaces, four"))
            .unwrap();
        assert!(cut[line].contains(&*glyphs::render("…")), "{cut:#?}");
        let drawn = record(
            &card.text,
            card.questions.as_ref().unwrap(),
            &[],
            &theme,
            40,
        );
        assert_eq!(drawn.lines[line].whole.as_deref(), Some(answer));
        assert_eq!(drawn.cuts, [true, false]);
        let hit = t.question_at(10, line as u16, &full(), &theme).unwrap();
        assert_eq!((hit.id.as_str(), hit.open, hit.cut), ("q1", false, true));
        let open = cut.iter().position(|row| row.contains(HELD)).unwrap();
        let other = t.question_at(10, open as u16, &full(), &theme).unwrap();
        assert_eq!((other.id.as_str(), other.open), ("q2", true));
        assert_eq!(t.question_at(10, 0, &full(), &theme), None);
        t.toggle_whole(&hit);
        let whole = drawn_rows(&mut t, 40);
        assert!(whole.len() > cut.len(), "{whole:#?}");
        assert_eq!(whole[..line], cut[..line]);
        // (Its words, without the box's sides.)
        let words: Vec<&str> = whole[line..]
            .iter()
            .flat_map(|row| row.split_whitespace())
            .filter(|word| !word.chars().all(|c| ('\u{2500}'..='\u{257f}').contains(&c)))
            .collect();
        assert!(words.join(" ").contains(answer), "{whole:#?}");
        let hit = t.question_at(10, line as u16 + 1, &full(), &theme).unwrap();
        assert_eq!(hit.id, "q1");
        t.toggle_whole(&hit);
        assert_eq!(drawn_rows(&mut t, 40), cut);
    }

    /// A message a worker got shows in its own view with whose it is, and
    /// not in the main transcript, where the lead's call says it.
    #[test]
    fn a_workers_message_shows_in_its_own_view() {
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, "message r1: Also the docs.");
        call.status = Some(CallStatus::Ok);
        call.outcome = Some("sent".into());
        t.apply(Update::Item(call));
        let mut message = item(2, Kind::Message, "Also the docs.");
        message.agent = "r1".into();
        message.from = Some(MAIN_AGENT.into());
        t.apply(Update::Item(message));
        assert_eq!(
            rows(&mut t, &full(), 40, 2),
            ["· message r1: Also the docs. · ✓ sent", ""]
        );
        assert_eq!(
            rows(&mut t, &Filter::Worker("r1".into(), View::Full), 40, 3),
            ["✉ main to r1", "  Also the docs.", ""]
        );
    }

    /// A worker's message to the user shows in its own view only, as its
    /// text does. The main transcript has none of it.
    #[test]
    fn a_workers_message_to_the_user_shows_in_its_own_view_only() {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::User, "Fix it")));
        t.apply(Update::Item(item(2, Kind::Text, "Looking.").agent("r3")));
        t.apply(Update::Item(
            item(3, Kind::Message, "Found it.").agent("r3"),
        ));
        for view in View::ALL {
            assert_eq!(
                rows(&mut t, &Filter::Main(view), 40, 2),
                ["▎ Fix it", ""],
                "{view:?}"
            );
        }
        assert_eq!(
            rows(&mut t, &Filter::Worker("r3".into(), View::Full), 40, 4),
            ["  Looking.", "", "✉ Found it.", ""]
        );
    }

    /// The main transcript shows a worker of the main agent only as its
    /// reports and its messages to its lead, in every view, each a row that
    /// opens to its words. Its text, its calls and what went wrong are its
    /// own view's, and so is a report of a worker's worker.
    #[test]
    fn a_worker_shows_in_the_main_transcript_as_its_reports_and_messages() {
        use crate::remote::{Act, ActKind};
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::User, "Fix it")));
        t.apply(Update::Item(item(2, Kind::Text, "Looking.").agent("r3")));
        let mut read = item(3, Kind::Call, "read a.rs").agent("r3");
        read.status = Some(CallStatus::Ok);
        read.act = Some(Act {
            kind: ActKind::Read,
            target: "a.rs".into(),
            ..Act::default()
        });
        t.apply(Update::Item(read));
        let mut message = item(4, Kind::Call, "message main “Halfway.”").agent("r3");
        message.status = Some(CallStatus::Ok);
        message.outcome = Some("sent".into());
        message.act = Some(Act {
            kind: ActKind::Message,
            target: "main".into(),
            ..Act::default()
        });
        t.apply(Update::Item(message));
        let mut said = item(5, Kind::Result, "Halfway.").agent("r3");
        said.content = Some(ContentKind::Plain);
        said.call = Some(4);
        t.apply(Update::Item(said));
        let mut failed = item(6, Kind::Notice, "failed (boom)").agent("r3");
        failed.level = Some(Level::Error);
        t.apply(Update::Item(failed));
        t.apply(Update::Item(
            item(7, Kind::Reply, "Fixed **it**.").agent("r3"),
        ));
        // (r5 is r3's worker, whose report goes to r3.)
        t.workers.push(WorkerSummary {
            parent: Some("r3".into()),
            ..WorkerSummary::new("r5")
        });
        t.apply(Update::Item(item(8, Kind::Reply, "Counted.").agent("r5")));
        for view in View::ALL {
            let filter = Filter::Main(view);
            assert_eq!(
                rows(&mut t, &filter, 40, 5),
                [
                    "▎ Fix it",
                    "",
                    "▸ r3 messaged the lead",
                    "▸ r3 reported",
                    ""
                ],
                "{view:?}"
            );
            t.toggle(4, 2, &filter, &theme);
            t.toggle(7, 3, &filter, &theme);
            // (Open, a blank line follows each, the last's at the end.)
            t.follow();
            assert_eq!(
                rows(&mut t, &filter, 40, 8),
                [
                    "▎ Fix it",
                    "",
                    "▾ r3 messaged the lead",
                    "│ Halfway.",
                    "",
                    "▾ r3 reported",
                    "│ Fixed it.",
                    ""
                ],
                "{view:?}"
            );
            t.toggle(4, 2, &filter, &theme);
            t.toggle(7, 3, &filter, &theme);
        }
        // Its own view has all of it. (It opens at its end, following.)
        t.follow();
        let own = rows(&mut t, &Filter::Worker("r3".into(), View::Full), 40, 12);
        assert!(own.iter().any(|row| row.contains("Looking.")), "{own:?}");
        assert!(own.iter().any(|row| row.contains("read a.rs")), "{own:?}");
    }

    /// The line that opens a turn for the workers' news (a report, a message
    /// to the lead) says only what the workers' rows here don't, and is gone
    /// when they say it all. Without
    /// that (a reopened session, whose rows aren't there), it says all.
    #[test]
    fn a_turns_line_says_what_the_workers_rows_dont() {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::User, "Fix it")));
        t.apply(Update::Item(item(2, Kind::Reply, "Fixed.").agent("r3")));
        let opening = |id: u64, text: &str, beside: Option<&str>| {
            let mut notice = item(id, Kind::Notice, text);
            notice.level = Some(Level::Info);
            notice.opens_turn = true;
            notice.beside_rows = beside.map(str::to_string);
            notice
        };
        t.apply(Update::Item(opening(3, "r3 reported", Some(""))));
        t.apply(Update::Item(item(4, Kind::Text, "Merging it.")));
        for view in [View::Full, View::Quiet] {
            let shown = rows(&mut t, &Filter::Main(view), 40, 6);
            assert_eq!(
                shown,
                ["▎ Fix it", "", "▸ r3 reported", "", "  Merging it.", ""],
                "{view:?}"
            );
        }
        // A worker's message to the lead, the same way.
        let mut message = item(5, Kind::Call, "message main “Which branch?”").agent("r3");
        message.status = Some(CallStatus::Ok);
        message.act = Some(Act {
            kind: ActKind::Message,
            target: "main".into(),
            ..Act::default()
        });
        t.apply(Update::Item(message));
        t.apply(Update::Item(opening(6, "r3 messaged the lead", Some(""))));
        t.apply(Update::Item(item(7, Kind::Text, "Use blue.")));
        for view in [View::Full, View::Quiet] {
            let shown = rows(&mut t, &Filter::Main(view), 40, 12);
            let said = shown
                .iter()
                .filter(|row| row.contains("r3 messaged the lead"))
                .count();
            assert_eq!(said, 1, "{view:?} {shown:?}");
        }
        t.apply(Update::Item(opening(
            8,
            "r3 and r4 failed",
            Some("r4 failed"),
        )));
        t.apply(Update::Item(opening(9, "r7 reported", None)));
        let shown = rows(&mut t, &full(), 40, 16);
        assert!(
            shown
                .iter()
                .any(|row| row.ends_with("r4 failed") && !row.contains("r3")),
            "{shown:?}"
        );
        assert!(
            shown.iter().any(|row| row.ends_with("r7 reported")),
            "{shown:?}"
        );
    }

    /// A worker's message to its lead keeps how its call stands. While it
    /// runs its row says so, with no fold until its content comes. Sent, it
    /// opens to its content as a call's does, its first lines and the door
    /// to the rest. Failed, it says so with ✗, and cut short, with the stop.
    /// A worker's worker shows so in its lead's view, not in main.
    #[test]
    fn a_workers_message_row_keeps_its_call_and_its_content() {
        use crate::remote::{Act, ActKind};
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        t.workers.push(WorkerSummary {
            parent: Some("r1".into()),
            ..WorkerSummary::new("r2")
        });
        let message = |id: u64, agent: &str, lead: &str| {
            let mut call = item(id, Kind::Call, "message the lead").agent(agent);
            call.status = Some(CallStatus::Running);
            call.act = Some(Act {
                kind: ActKind::Message,
                target: lead.into(),
                ..Act::default()
            });
            call
        };
        let main = full();
        t.apply(Update::Item(item(1, Kind::User, "Fix it")));
        let mut call = message(2, "r1", "main");
        t.apply(Update::Item(call.clone()));
        assert_eq!(
            rows(&mut t, &main, 40, 3)[2],
            "· r1 messaging the lead …",
            "no fold while it runs"
        );
        call.status = Some(CallStatus::Ok);
        t.apply(Update::Change(call));
        let lines: Vec<String> = (1..=40).map(|at| format!("Line {at}")).collect();
        let mut said = item(3, Kind::Result, &lines[..16].join("\n")).agent("r1");
        said.content = Some(ContentKind::Plain);
        said.call = Some(2);
        said.more = Some("… 24 more lines".into());
        said.whole = Some(lines.join("\n").into());
        t.apply(Update::Item(said));
        assert_eq!(rows(&mut t, &main, 40, 3)[2], "▸ r1 messaged the lead");
        t.toggle(2, 2, &main, &theme);
        t.follow();
        // (Open at the end, it has a blank row under it.)
        let shown = rows(&mut t, &main, 40, 21);
        assert_eq!(shown[2], "▾ r1 messaged the lead", "{shown:?}");
        assert_eq!(shown[3], "│ Line 1");
        assert_eq!(shown[18], "│ Line 16");
        assert_eq!(shown[19], "│ … 24 more lines", "its door, not all 40");
        assert_eq!(shown[20], "");
        // Its door opens the rest.
        t.toggle(3, 19, &main, &theme);
        t.follow();
        let shown = rows(&mut t, &main, 40, 50);
        assert!(shown.iter().any(|row| row == "│ Line 40"), "{shown:?}");
        // Once its whole is no longer kept, its door says so.
        t.toggle(3, 0, &main, &theme);
        if let Some(entry) = t.find_mut(3) {
            entry.item.whole = None;
            entry.touch();
        }
        // (Closed by a follower, the end comes down to its blank row.)
        let shown = rows(&mut t, &main, 40, 20);
        assert_eq!(shown[18], "│ No longer kept", "{shown:?}");
        assert_eq!(shown[19], "", "{shown:?}");
        t.toggle(2, 2, &main, &theme);

        // One that failed, and one a stop cut short.
        let mut failed = message(4, "r1", "main");
        failed.status = Some(CallStatus::Failed);
        t.apply(Update::Item(failed));
        let mut why = item(5, Kind::Result, "Couldn't deliver the message.").agent("r1");
        why.content = Some(ContentKind::Muted);
        why.call = Some(4);
        t.apply(Update::Item(why));
        let mut stopped = message(6, "r1", "main");
        stopped.status = Some(CallStatus::Failed);
        stopped.outcome = Some(quiet::STOPPED.into());
        t.apply(Update::Item(stopped));
        rows(&mut t, &main, 60, 5);
        t.follow();
        let shown = rows(&mut t, &main, 60, 5);
        let at = shown
            .iter()
            .position(|row| row.starts_with("▸ r1 couldn’t message the lead"))
            .unwrap_or_else(|| panic!("{shown:?}"));
        assert!(shown[at].ends_with("✗"), "{shown:?}");
        assert_eq!(shown[at + 1], "· r1 couldn’t message the lead · stopped");
        t.toggle(4, at as u16, &main, &theme);
        rows(&mut t, &main, 60, 6);
        t.follow();
        let shown = rows(&mut t, &main, 60, 6);
        assert!(
            shown
                .iter()
                .any(|row| row == "│ Couldn't deliver the message."),
            "{shown:?}"
        );

        // r2, r1's worker, messages r1 and reports to it. r1's view shows
        // those rows. Main doesn't, and r1's own message is its own call.
        let mut child = message(7, "r2", "r1");
        child.status = Some(CallStatus::Ok);
        t.apply(Update::Item(child));
        t.apply(Update::Item(item(8, Kind::Reply, "Counted.").agent("r2")));
        let lead = Filter::Worker("r1".into(), View::Full);
        let shown = rows(&mut t, &lead, 40, 12);
        assert!(
            shown.iter().any(|row| row == "· r2 messaged the lead"),
            "{shown:?}"
        );
        assert!(shown.iter().any(|row| row == "▸ r2 reported"), "{shown:?}");
        assert!(
            !shown.iter().any(|row| row.contains("r1 messaged")),
            "{shown:?}"
        );
        let shown = rows(&mut t, &main, 40, 12);
        assert!(!shown.iter().any(|row| row.contains("r2")), "{shown:?}");
    }

    /// What the user wrote to a worker shows in that worker's own view, as
    /// the user's message. No view of the main transcript has it, and no
    /// other worker's view.
    #[test]
    fn the_users_message_to_a_worker_shows_in_its_own_view_only() {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::User, "Fix it")));
        let mut message = item(2, Kind::User, "Use tabs.").agent("r1");
        message.source = Some(Source::Web);
        t.apply(Update::Item(message));
        t.apply(Update::Item(item(3, Kind::Text, "Testing.").agent("r2")));
        for view in View::ALL {
            assert_eq!(
                rows(&mut t, &Filter::Main(view), 50, 2),
                ["▎ Fix it", ""],
                "{view:?}"
            );
        }
        assert_eq!(
            rows(&mut t, &Filter::Worker("r1".into(), View::Full), 50, 2),
            ["▎ Use tabs.", ""]
        );
        assert_eq!(
            rows(&mut t, &Filter::Worker("r2".into(), View::Full), 50, 2),
            ["  Testing.", ""]
        );
    }

    /// A running call shows how long it has run once that is a second,
    /// and the time goes on with nothing new from the feed. Its outcome
    /// takes its place.
    #[test]
    fn a_running_call_shows_its_time() {
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, "$ sleep 30");
        call.status = Some(CallStatus::Running);
        call.agent = "r1".into();
        call.at -= 900;
        t.apply(Update::Item(call.clone()));
        let own = Filter::Worker("r1".into(), View::Full);
        assert_eq!(rows(&mut t, &own, 40, 1)[0], "· $ sleep 30 …");
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(rows(&mut t, &own, 40, 1)[0], "· $ sleep 30 · 1s …");
        call.at -= 2 * 60_000;
        t.apply(Update::Change(call.clone()));
        assert_eq!(rows(&mut t, &own, 40, 1)[0], "· $ sleep 30 · 2m …");
        call.status = Some(CallStatus::Ok);
        call.outcome = Some("30.0 s".into());
        t.apply(Update::Change(call));
        assert_eq!(rows(&mut t, &own, 40, 1)[0], "· $ sleep 30 · ✓ 30.0 s");
    }

    /// A call's outcome is on its line. A command's output is its content,
    /// open under it from the start. The user's message has the bar. The
    /// end of a turn draws nothing (the status line says how long it ran).
    #[test]
    fn items_draw_as_the_design_says() {
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Run the tests");
        user.delivery = Some(Delivery::Turn);
        t.apply(Update::Item(user));
        let mut call = item(2, Kind::Call, "$ cargo test");
        call.status = Some(CallStatus::Running);
        call.act = Some(crate::remote::Act {
            kind: ActKind::Command,
            ..Default::default()
        });
        t.apply(Update::Item(call.clone()));
        assert_eq!(rows(&mut t, &full(), 40, 3)[2], "· $ cargo test …");
        call.status = Some(CallStatus::Ok);
        call.outcome = Some("12 passed".into());
        t.apply(Update::Change(call));
        let mut result = item(3, Kind::Result, "running 12 tests");
        result.content = Some(ContentKind::Plain);
        result.call = Some(2);
        t.apply(Update::Item(result));
        t.apply(Update::Item(item(4, Kind::Reply, "All **12** pass.")));
        t.apply(Update::Item(item(5, Kind::Turn, "3 s · $0.010")));
        assert_eq!(
            rows(&mut t, &full(), 40, 8),
            [
                "▎ Run the tests",
                "",
                "▾ $ cargo test · ✓ 12 passed",
                "│ running 12 tests",
                "",
                "  All 12 pass.",
                "",
                "",
            ]
        );
    }

    /// Where the conversation changes, a rule names it, in every view. The
    /// main agent's items cut from the conversation go, a worker's stay.
    #[test]
    fn a_conversation_is_a_rule_and_a_cut_drops_its_items() {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::User, "Count the pears")));
        t.apply(Update::Item(item(
            2,
            Kind::Conversation,
            "New conversation",
        )));
        t.apply(Update::Item(item(3, Kind::User, "Now the apples")));
        t.apply(Update::Item(item(4, Kind::Text, "Five.").agent("r1")));
        let shown = rows(&mut t, &Filter::Main(View::Messages), 30, 8);
        let at = |text: &str| shown.iter().position(|row| row.starts_with(text));
        let (first, rule, next) = (
            at("▎ Count the pears"),
            at("  ── New conversation ──"),
            at("▎ Now the apples"),
        );
        assert!(first < rule && rule < next && first.is_some(), "{shown:?}");
        t.apply(Update::Truncate { from: 2 });
        let ids: Vec<u64> = t.entries.iter().map(|entry| entry.item.id).collect();
        assert_eq!(ids, [1, 4], "the worker's item stays");
    }

    /// An agent's thinking is its first line, in the text column, with no
    /// label or marker, in Full and Quiet and in its worker's own view, and
    /// none in Messages. A click on any of its lines opens it whole and
    /// closes it again, and one that fits on its line has nothing to open.
    /// Open, a blank line follows it. With `--show-thinking` it starts
    /// whole.
    #[test]
    fn thinking_is_its_first_line_and_opens_whole() {
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        t.apply(Update::Item(item(
            1,
            Kind::Thinking,
            "**Planning**\nRead the tests first.",
        )));
        t.apply(Update::Item(item(2, Kind::Text, "Running them.")));
        t.apply(Update::Item(
            item(3, Kind::Thinking, "Where is the parser?").agent("r1"),
        ));
        // (The text has a blank row under it at the end.)
        let folded = ["  Planning …", "", "  Running them."];
        assert_eq!(rows(&mut t, &full(), 40, 4)[..3], folded);
        assert_eq!(rows(&mut t, &Filter::Main(View::Quiet), 40, 4)[..3], folded);
        assert_eq!(
            rows(&mut t, &Filter::Main(View::Messages), 40, 1),
            ["  Running them."]
        );
        let worker = Filter::Worker("r1".into(), View::Full);
        assert_eq!(rows(&mut t, &worker, 40, 1), ["  Where is the parser?"]);
        assert_eq!(t.fold_at(4, 0, &worker, &theme), None, "it fits");
        // Any of its lines opens it and folds it again.
        let open = [
            "  Planning",
            "  Read the tests first.",
            "",
            "  Running them.",
        ];
        for line in [0, 1] {
            rows(&mut t, &full(), 40, 8);
            assert_eq!(
                t.fold_at(4, 0, &full(), &theme).map(|fold| fold.item),
                Some(1)
            );
            t.toggle(1, 0, &full(), &theme);
            assert_eq!(rows(&mut t, &full(), 40, 8)[..4], open);
            assert_eq!(
                t.fold_at(10, line, &full(), &theme).map(|fold| fold.item),
                Some(1),
                "{line}"
            );
            t.toggle(1, line, &full(), &theme);
            assert_eq!(rows(&mut t, &full(), 40, 8)[..3], folded, "{line}");
        }
        assert_eq!(t.fold_at(4, 2, &full(), &theme), None, "not the text after");
        // Its words are dim and italic.
        let area = Rect::new(0, 0, 40, 4);
        let mut buffer = Buffer::empty(area);
        t.draw(&mut buffer, area, &full(), &theme);
        let cell = buffer.cell((2, 0)).unwrap();
        assert!(
            cell.modifier().contains(Modifier::ITALIC),
            "{:?}",
            cell.modifier()
        );
        assert_eq!(cell.fg(), theme.dim().fg.unwrap());

        let mut shown = Transcript::new();
        shown.set_open_thinking(true);
        shown.apply(Update::Item(item(
            1,
            Kind::Thinking,
            "All of it.\n\nAnd more.",
        )));
        let mut call = item(2, Kind::Call, "$ ls");
        call.status = Some(CallStatus::Ok);
        shown.apply(Update::Item(call));
        assert_eq!(
            rows(&mut shown, &full(), 40, 5),
            ["  All of it.", "", "  And more.", "", "· $ ls · ✓"],
            "a blank line apart from the call after it"
        );
    }

    /// What follows the spinner in its column of `row`, if it has one.
    fn after_spinner(row: &str) -> Option<&str> {
        let (frames, _) = glyphs::spinner_frames(glyphs::symbols());
        let row = row.strip_prefix(" ".repeat(SPINNER).as_str())?;
        let first = row.chars().next()?;
        let spins = frames.contains(&first.to_string().as_str());
        spins.then(|| &row[first.len_utf8()..])
    }

    /// Whether `row` is the "Working…" line, with its spinner in the
    /// markers' column, then the word.
    fn is_working(row: &str) -> bool {
        after_spinner(row) == Some(" Working…")
    }

    /// Every row's marker (the user's bar, a call's triangle, ✉, a notice's
    /// dot) stands at the left edge, and its text at the margin, where the
    /// agent's text starts, so the calls and the user's messages make a
    /// column of their own. The live line's spinner stands in that column
    /// too, and a thinking has no marker, its text at the margin. In every
    /// view.
    #[test]
    fn markers_stand_in_the_gutter() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Fix it");
        user.turn = Some(1);
        let text = item(2, Kind::Text, "Looking.");
        let mut thinking = item(3, Kind::Thinking, "Where to start?");
        thinking.turn = Some(1);
        let mut call = item(4, Kind::Call, "$ cargo test");
        call.turn = Some(1);
        call.status = Some(CallStatus::Ok);
        call.act = Some(Act {
            kind: ActKind::Command,
            target: "cargo test".into(),
            ..Act::default()
        });
        let mut notice = item(5, Kind::Notice, "news");
        notice.level = Some(Level::Info);
        let message = item(6, Kind::Message, "Found it.\nIn a.rs.").agent("r3");
        for item in [user, text, thinking, call, notice, message] {
            t.apply(Update::Item(item));
        }
        t.working = Some(0);
        for view in View::ALL {
            let shown = rows(&mut t, &Filter::Main(view), 40, 16);
            assert!(shown.iter().any(|row| is_working(row)), "{shown:?}");
            let mut marked = 0;
            for row in shown.iter().filter(|row| !row.trim().is_empty()) {
                let chars: Vec<char> = row.chars().collect();
                let at = |column: usize| chars.get(column).copied().unwrap_or(' ');
                // A marker, or none for the agent's text, its thinking and
                // a row's other lines, then the text at the margin.
                marked += usize::from(at(0) != ' ' && !is_working(row));
                assert_eq!(at(1), ' ', "{view:?} {row:?}");
                assert_ne!(at(MARGIN), ' ', "{view:?} {row:?}");
            }
            // (The user's bar and the call's, and in Full and Quiet the notice's.)
            assert!(marked >= 2, "{view:?} {shown:?}");
        }
    }

    /// A thinking between two calls of a Quiet row is inside it, between
    /// them. Open, the row shows it on its rail in the text column of its
    /// calls, with no label or marker. Opened, a blank rail line sets it
    /// apart from the call after it, and a click on its text folds it.
    #[test]
    fn a_thinking_in_an_open_quiet_row_stays_on_the_rail() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        let read = |id: u64, path: &str| {
            let mut call = item(id, Kind::Call, path);
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            call.outcome = Some("3 lines".into());
            call.act = Some(Act {
                kind: ActKind::Read,
                target: path.into(),
                ..Act::default()
            });
            call
        };
        let mut thinking = item(2, Kind::Thinking, "Which one?\nThe second.");
        thinking.turn = Some(1);
        for item in [read(1, "a.rs"), thinking, read(3, "b.rs")] {
            t.apply(Update::Item(item));
        }
        assert_eq!(rows(&mut t, &quiet, 40, 2), ["▸ Read a.rs and b.rs", ""]);
        t.toggle(1, 0, &quiet, &theme);
        let closed = [
            "▾ Read a.rs and b.rs",
            "│ · a.rs · ✓ 3 lines",
            "│   Which one? …",
            "│ · b.rs · ✓ 3 lines",
        ];
        assert_eq!(rows(&mut t, &quiet, 40, 8)[..4], closed);
        t.toggle(2, 2, &quiet, &theme);
        let open = [
            "▾ Read a.rs and b.rs",
            "│ · a.rs · ✓ 3 lines",
            "│   Which one?",
            "│   The second.",
            "│",
            "│ · b.rs · ✓ 3 lines",
        ];
        // (Its first line stays on the row clicked, and the lines above it
        // with it.)
        let shown = rows(&mut t, &quiet, 40, 8);
        assert_eq!(shown[..6], open, "{shown:?}");
        // A click on its text folds it.
        assert_eq!(
            t.fold_at(10, 3, &quiet, &theme).map(|fold| fold.item),
            Some(2)
        );
        t.toggle(2, 3, &quiet, &theme);
        assert_eq!(rows(&mut t, &quiet, 40, 8)[..4], closed);
    }

    /// The live line has its spinner in the markers' column and its words
    /// in the text column. It is "Working…" while the agent waits on its
    /// model, then the thinking that streams, in its place. Once the thinking
    /// stops the spinner goes and its words stay where they are.
    #[test]
    fn the_live_lines_spinner_stands_in_the_markers_column() {
        let theme = Theme::terminal();
        let (frames, _) = glyphs::spinner_frames(glyphs::symbols());
        let columns = |row: &str, word: char| {
            let cell = row
                .chars()
                .position(|c| frames.contains(&c.to_string().as_str()));
            (cell, row.chars().position(|c| c == word))
        };
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Fix the tests");
        user.delivery = Some(Delivery::Turn);
        t.apply(Update::Item(user));
        t.working = Some(0);
        let shown = rows(&mut t, &full(), 40, 4);
        assert_eq!(
            columns(&shown[2], 'W'),
            (Some(0), Some(MARGIN)),
            "{shown:?}"
        );
        t.apply(Update::Item(item(2, Kind::Thinking, "Where to start?")));
        let shown = rows(&mut t, &full(), 40, 4);
        assert_eq!(
            after_spinner(&shown[2]),
            Some(" Where to start?"),
            "{shown:?}"
        );
        assert!(
            !shown.iter().any(|row| row.contains("Thinking")),
            "{shown:?}"
        );
        // The reply ends it, and its words stay put. (The reply has a blank
        // row under it at the end.)
        t.apply(Update::Item(item(3, Kind::Reply, "Done.")));
        let shown = rows(&mut t, &full(), 40, 6);
        assert_eq!(shown[2], "  Where to start?", "{shown:?}");
        // It fits on its line, so it has nothing to open.
        assert_eq!(t.fold_at(MARGIN as u16, 2, &full(), &theme), None);
    }

    /// In the quiet view only a click opens a thinking, also with thinking
    /// open by default, and the full view keeps its own state.
    #[test]
    fn the_quiet_view_opens_thinking_only_when_clicked() {
        let theme = Theme::terminal();
        let quiet = Filter::Main(View::Quiet);
        let mut t = Transcript::new();
        t.set_open_thinking(true);
        t.apply(Update::Item(item(
            1,
            Kind::Thinking,
            "Where to start?\nThe parser.",
        )));
        assert_eq!(
            rows(&mut t, &full(), 40, 3)[..2],
            ["  Where to start?", "  The parser."]
        );
        // It streams, its first line the live line.
        t.working = Some(0);
        assert_eq!(
            after_spinner(&rows(&mut t, &quiet, 40, 3)[0]),
            Some(" Where to start? …")
        );
        t.apply(Update::Item(item(2, Kind::Reply, "Done.")));
        t.working = None;
        // (The reply has a blank row under it at the end.)
        assert_eq!(rows(&mut t, &quiet, 40, 4)[..1], ["  Where to start? …"]);
        // A click opens it there, and leaves the full view as it was.
        assert_eq!(
            t.fold_at(MARGIN as u16, 0, &quiet, &theme)
                .map(|fold| fold.item),
            Some(1)
        );
        t.toggle(1, 0, &quiet, &theme);
        t.follow();
        assert_eq!(
            rows(&mut t, &quiet, 40, 6)[..3],
            ["  Where to start?", "  The parser.", ""]
        );
        assert_eq!(rows(&mut t, &full(), 40, 6)[0], "  Where to start?");
        t.toggle(1, 0, &quiet, &theme);
        t.follow();
        assert_eq!(rows(&mut t, &quiet, 40, 4)[..1], ["  Where to start? …"]);
        assert_eq!(
            rows(&mut t, &full(), 40, 6)[..2],
            ["  Where to start?", "  The parser."]
        );
    }

    /// In Messages a turn's count of calls opens to the turn's Quiet rows in
    /// place, each where it came among what the agent said, its line staying
    /// on its row. It closes again, and each turn keeps one count, which the
    /// keyboard opens too.
    #[test]
    fn a_turns_count_opens_to_its_quiet_rows_in_place() {
        use crate::remote::{Act, ActKind};
        let theme = Theme::terminal();
        let messages = Filter::Main(View::Messages);
        let mut t = Transcript::new();
        let of_turn = |mut item: Item, turn: u64| {
            item.turn = Some(turn);
            item
        };
        let read = |id: u64, path: &str, turn: u64| {
            let mut call = item(id, Kind::Call, &format!("read {path}"));
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Read,
                target: path.into(),
                ..Act::default()
            });
            of_turn(call, turn)
        };
        let mut user = item(1, Kind::User, "Fix the parser");
        user.delivery = Some(Delivery::Turn);
        let mut thanks = item(7, Kind::User, "Thanks");
        thanks.delivery = Some(Delivery::Turn);
        for update in [
            of_turn(user, 1),
            read(2, "a.rs", 1),
            read(3, "b.rs", 1),
            of_turn(item(4, Kind::Text, "Found it."), 1),
            read(5, "c.rs", 1),
            of_turn(item(6, Kind::Reply, "Fixed."), 1),
            of_turn(thanks, 2),
            read(8, "d.rs", 2),
        ] {
            t.apply(Update::Item(update));
        }
        let closed = [
            "▎ Fix the parser",
            "",
            "▸ 3 tool calls",
            "",
            "  Found it.",
            "",
            "  Fixed.",
            "",
            "▎ Thanks",
            "",
            "▸ 1 tool call",
        ];
        assert_eq!(rows(&mut t, &messages, 40, 11), closed);
        // A screen too short for the turn, its count on the top row.
        rows(&mut t, &messages, 40, 8);
        t.scroll(-1);
        let shown = rows(&mut t, &messages, 40, 8);
        assert_eq!(shown[0], "▸ 3 tool calls", "{shown:?}");
        t.toggle_count(COUNT_KEY | 2, 0);
        let shown = rows(&mut t, &messages, 40, 8);
        assert_eq!(
            shown[..7],
            [
                "▾ 3 tool calls",
                "▸ Read a.rs and b.rs",
                "",
                "  Found it.",
                "",
                "· Read c.rs",
                "",
            ],
            "the turn's rows under its count, the count on its row"
        );
        // Closed again, as it was.
        t.toggle_count(COUNT_KEY | 2, 0);
        t.follow();
        assert_eq!(rows(&mut t, &messages, 40, 11), closed);
        // The keyboard reaches each turn's count, and opens it.
        assert!(t.move_focus(0, &messages, &theme));
        assert_eq!(t.focus, Some(Target::Block(COUNT_KEY | 8)));
        t.open_focus(Some(true), &messages, &theme);
        let shown = rows(&mut t, &messages, 40, 12);
        assert_eq!(
            shown[shown.len() - 2..],
            ["▾ 1 tool call", "· Read d.rs"],
            "{shown:?}"
        );
        assert_eq!(
            shown.iter().filter(|row| row.contains("tool call")).count(),
            2,
            "one count a turn"
        );
        // A call that runs shows it in its row there, so no line says it
        // again, as one does while the count is closed.
        let mut running = read(9, "e.rs", 2);
        running.status = Some(CallStatus::Running);
        t.apply(Update::Item(running));
        t.working = Some(0);
        let shown = rows(&mut t, &messages, 40, 12);
        assert!(!shown.iter().any(|row| is_working(row)), "{shown:?}");
        t.open_focus(Some(false), &messages, &theme);
        let shown = rows(&mut t, &messages, 40, 12);
        assert!(
            shown.iter().any(|row| row.ends_with("Reading e.rs…")),
            "{shown:?}"
        );
    }

    /// A thinking after a row's call is the live line at the end, its
    /// words where they are, and when the next call joins the row, it goes
    /// in the row, between the calls, and "Working…" takes the live line.
    #[test]
    fn a_thinking_after_a_row_goes_in_it_when_the_next_call_joins() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let mut t = Transcript::new();
        let read = |id: u64, path: &str| {
            let mut call = item(id, Kind::Call, &format!("read {path}"));
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Read,
                target: path.into(),
                ..Act::default()
            });
            call
        };
        t.apply(Update::Item(read(1, "a.rs")));
        let mut thinking = item(2, Kind::Thinking, "Which next?");
        thinking.turn = Some(1);
        t.apply(Update::Item(thinking));
        t.working = Some(0);
        let shown = rows(&mut t, &quiet, 40, 4);
        assert_eq!(shown[0], "· Read a.rs", "{shown:?}");
        assert_eq!(after_spinner(&shown[1]), Some(" Which next?"), "{shown:?}");
        assert!(!t.drawn.moving.is_empty());
        // The row's line stays where it was when the next read joins.
        t.apply(Update::Item(read(3, "b.rs")));
        let shown = rows(&mut t, &quiet, 40, 4);
        assert_eq!(shown[0], "▸ Read a.rs and b.rs", "{shown:?}");
        assert!(is_working(&shown[1]), "{shown:?}");
    }

    /// A Quiet row's words are bright and its marker and outcome dim, so a
    /// row reads apart from a thought on a terminal without italics. A call
    /// that runs with nothing to show has a dot, and ▸ in the same column
    /// once its result brings content, its words where they were.
    #[test]
    fn a_rows_words_are_bright_and_a_running_row_has_a_dot() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, "$ cargo test");
        call.status = Some(CallStatus::Running);
        call.act = Some(Act {
            kind: ActKind::Command,
            target: "cargo test".into(),
            alone: true,
            ..Act::default()
        });
        t.apply(Update::Item(call.clone()));
        assert_eq!(rows(&mut t, &quiet, 40, 1), ["· Running cargo test …"]);
        call.status = Some(CallStatus::Ok);
        call.act.as_mut().unwrap().news = "2 passed".into();
        t.apply(Update::Change(call));
        let mut output = item(2, Kind::Result, "test result: ok");
        output.call = Some(1);
        output.content = Some(ContentKind::Plain);
        t.apply(Update::Item(output));
        assert_eq!(rows(&mut t, &quiet, 40, 1), ["▸ Ran cargo test (2 passed)"]);
        let area = Rect::new(0, 0, 40, 1);
        let mut buffer = Buffer::empty(area);
        t.draw(&mut buffer, area, &quiet, &theme);
        let fg = |x: u16| buffer.cell((x, 0)).unwrap().fg();
        assert_eq!(fg(0), theme.dim().fg.unwrap(), "the marker");
        assert_eq!(fg(MARGIN as u16), theme.text().fg.unwrap(), "the words");
        assert_eq!(fg(18), theme.dim().fg.unwrap(), "the news");
    }

    /// A thinking the reader opened on a line of its own stays there when
    /// the next call comes, and that call starts a row of its own.
    #[test]
    fn an_opened_thinking_stays_on_its_line() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        let read = |id: u64, path: &str| {
            let mut call = item(id, Kind::Call, &format!("read {path}"));
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Read,
                target: path.into(),
                ..Act::default()
            });
            call
        };
        t.apply(Update::Item(read(1, "a.rs")));
        let mut thinking = item(2, Kind::Thinking, "Which next?\nThe other one.");
        thinking.turn = Some(1);
        t.apply(Update::Item(thinking));
        rows(&mut t, &quiet, 40, 4);
        t.toggle(2, 1, &quiet, &theme);
        t.apply(Update::Item(read(3, "b.rs")));
        t.follow();
        assert_eq!(
            rows(&mut t, &quiet, 40, 5),
            [
                "· Read a.rs",
                "  Which next?",
                "  The other one.",
                "",
                "· Read b.rs"
            ]
        );
    }

    /// Times read in whole units, as the terminal and the page both say
    /// them.
    #[test]
    fn durations_read_in_whole_units() {
        assert_eq!(duration(999), "0s");
        assert_eq!(duration(45_000), "45s");
        assert_eq!(duration(125_000), "2m");
        assert_eq!(duration(3_900_000), "1h 5m");
    }

    /// A worker's own view shows its thinking as the selected view shows
    /// the main agent's, and a click in Quiet opens it there alone.
    #[test]
    fn a_workers_thinking_follows_the_selected_view() {
        let theme = Theme::terminal();
        let quiet = Filter::Worker("r1".into(), View::Quiet);
        let full = Filter::Worker("r1".into(), View::Full);
        let mut t = Transcript::new();
        t.apply(Update::Item(
            item(1, Kind::Thinking, "Where to start?\nThe parser.").agent("r1"),
        ));
        assert_eq!(rows(&mut t, &quiet, 40, 1), ["  Where to start? …"]);
        assert_eq!(rows(&mut t, &full, 40, 1), ["  Where to start? …"]);
        rows(&mut t, &quiet, 40, 1);
        assert_eq!(
            t.fold_at(MARGIN as u16, 0, &quiet, &theme)
                .map(|fold| fold.item),
            Some(1)
        );
        t.toggle(1, 0, &quiet, &theme);
        t.follow();
        assert_eq!(
            rows(&mut t, &quiet, 40, 6)[..3],
            ["  Where to start?", "  The parser.", ""]
        );
        assert_eq!(rows(&mut t, &full, 40, 3)[..1], ["  Where to start? …"]);
    }

    /// While the main agent waits on its model with nothing on the screen
    /// to show it (a turn began, a call's result went back, its text went
    /// quiet), "Working…" stands at the end. Its thinking, its text as it
    /// streams and its calls running show it instead, and it goes once
    /// the agent replied or stopped working.
    #[test]
    fn working_shows_while_the_agent_waits_on_its_model() {
        let mut t = Transcript::new();
        let last = |t: &mut Transcript, view: View| {
            let shown = rows(t, &Filter::Main(view), 40, 12);
            shown
                .into_iter()
                .rfind(|row| !row.is_empty())
                .unwrap_or_default()
        };
        let mut user = item(1, Kind::User, "Fix the tests");
        user.delivery = Some(Delivery::Turn);
        t.apply(Update::Item(user));
        assert_eq!(last(&mut t, View::Full), "▎ Fix the tests", "idle");
        t.working = Some(0);
        // A blank line on each side of it, after what was said.
        let shown = rows(&mut t, &full(), 40, 4);
        assert_eq!(shown[..2], ["▎ Fix the tests", ""]);
        assert!(is_working(&shown[2]), "{shown:?}");
        assert_eq!(shown[3], "");

        // Its thinking streams, and the thinking shows it, its spinner
        // turning, but not in Messages.
        t.apply(Update::Item(item(2, Kind::Thinking, "Where to start?")));
        let thinking = last(&mut t, View::Full);
        assert_eq!(
            after_spinner(&thinking),
            Some(" Where to start?"),
            "{thinking:?}"
        );
        assert!(!t.drawn.moving.is_empty());
        assert!(is_working(&last(&mut t, View::Messages)));
        // A call runs, then ends, so the model has its result.
        let mut call = item(3, Kind::Call, "$ cargo test");
        call.status = Some(CallStatus::Running);
        t.apply(Update::Item(call.clone()));
        assert_eq!(last(&mut t, View::Full), "· $ cargo test …");
        call.status = Some(CallStatus::Ok);
        t.apply(Update::Change(call));
        let shown = rows(&mut t, &full(), 40, 5);
        assert_eq!(shown[2], "  Where to start?", "it no longer moves");
        assert_eq!(shown[3], "· $ cargo test · ✓", "no blank line before it");
        assert!(is_working(&shown[4]), "{shown:?}");
        assert!(is_working(&last(&mut t, View::Quiet)));
        assert!(is_working(&last(&mut t, View::Messages)));
        // Under the output's rail, which hangs from the call's marker at the
        // left edge, its spinner in the markers' column.
        t.apply(Update::Item(item(4, Kind::Result, "12 passed")));
        let shown = rows(&mut t, &full(), 40, 8);
        let rail = shown
            .iter()
            .find_map(|row| row.chars().position(|c| c == '│'));
        assert_eq!(rail, Some(0), "{shown:?}");
        // (Apart from the open content above it, a blank line on each side.)
        assert_eq!(shown.last().map(String::as_str), Some(""), "{shown:?}");
        assert!(is_working(&shown[shown.len() - 2]), "{shown:?}");

        // Two calls side by side, and while one runs, it shows the agent works.
        let mut calls = [
            item(5, Kind::Call, "read a.rs"),
            item(6, Kind::Call, "read b.rs"),
        ];
        calls[0].status = Some(CallStatus::Running);
        calls[1].status = Some(CallStatus::Ok);
        for call in &calls {
            t.apply(Update::Item(call.clone()));
        }
        assert_eq!(last(&mut t, View::Full), "· read b.rs · ✓");
        calls[0].status = Some(CallStatus::Ok);
        t.apply(Update::Change(calls[0].clone()));
        assert!(is_working(&last(&mut t, View::Full)));

        // Its text streams, then goes quiet (it writes a long call).
        t.apply(Update::Item(item(7, Kind::Text, "Fixing the parser.")));
        assert_eq!(last(&mut t, View::Full), "  Fixing the parser.");
        let entry = t.entries.back_mut().unwrap();
        entry.changed -= QUIET;
        assert!(is_working(&last(&mut t, View::Full)));
        t.apply(Update::Append {
            id: 7,
            text: " Then the tests.".into(),
        });
        assert_eq!(
            last(&mut t, View::Full),
            "  Fixing the parser. Then the tests."
        );

        // Its reply ends the turn.
        t.apply(Update::Item(item(8, Kind::Reply, "All pass.")));
        assert_eq!(last(&mut t, View::Full), "  All pass.");
        let turn = item(9, Kind::Turn, "3 s");
        let ended = turn.at;
        t.apply(Update::Item(turn));
        assert_eq!(last(&mut t, View::Full), "  All pass.");
        t.working = None;
        assert_eq!(last(&mut t, View::Full), "  All pass.");
        // A turn that begins without a message (the workers' news came).
        t.apply(Update::Item(item(10, Kind::Notice, "r1 reported")));
        t.working = Some(ended + 1);
        assert!(is_working(&last(&mut t, View::Full)));
    }

    /// A worker's thinking that streams has the turning spinner in its own
    /// view, also open whole (`--show-thinking`). Thinking a later item
    /// followed is still, as is the thinking of a worker that ended.
    #[test]
    fn the_thinking_that_streams_moves() {
        use crate::tui::app::tests::worker;
        let mut t = Transcript::new();
        t.set_open_thinking(true);
        t.apply(Update::Worker(worker("r1", WorkerState::Running)));
        t.apply(Update::Item(item(1, Kind::Thinking, "Plan.").agent("r1")));
        let own = Filter::Worker("r1".into(), View::Full);
        let shown = rows(&mut t, &own, 40, 5);
        assert_eq!(after_spinner(&shown[2]), Some(" Plan."), "{shown:?}");
        assert_eq!(shown[3..], ["", ""], "nothing below it");
        assert!(!t.drawn.moving.is_empty());
        t.apply(Update::Item(
            item(2, Kind::Text, "Done planning.").agent("r1"),
        ));
        let shown = rows(&mut t, &own, 40, 9);
        assert_eq!(shown[2], "  Plan.", "{shown:?}");
        assert!(t.drawn.moving.is_empty());
        t.apply(Update::Item(item(3, Kind::Thinking, "More.").agent("r1")));
        rows(&mut t, &own, 40, 12);
        assert!(!t.drawn.moving.is_empty());
        t.apply(Update::Worker(worker("r1", WorkerState::Finished)));
        let shown = rows(&mut t, &own, 40, 12);
        assert!(t.drawn.moving.is_empty(), "{shown:?}");
    }

    /// Text the agent writes beside a `wait_for_agents` call, and a message
    /// it shows with `message_user`, are drawn in the order they came in
    /// every view, not folded into the waiting row, and not dropped in the
    /// quiet view. The messages view counts the call.
    #[test]
    fn text_beside_a_wait_and_a_message_show_in_every_view() {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::User, "Check the files.")));
        t.apply(Update::Item(item(2, Kind::Text, "Looking at it.")));
        t.apply(Update::Item(item(
            3,
            Kind::Message,
            "Halfway: two files to go.",
        )));
        t.apply(Update::Item(item(4, Kind::Text, "Waiting for the check.")));
        let mut waiting = item(5, Kind::Call, "waiting for r1");
        waiting.status = Some(CallStatus::Running);
        t.apply(Update::Item(waiting));
        for (filter, last) in [
            (full(), "waiting for r1"),
            (Filter::Main(View::Quiet), "waiting for r1"),
            (Filter::Main(View::Messages), "1 tool call"),
        ] {
            let shown = rows(&mut t, &filter, 50, 12);
            let at = |text: &str| {
                shown
                    .iter()
                    .position(|row| row.contains(text))
                    .unwrap_or_else(|| panic!("{text:?} not drawn: {shown:?}"))
            };
            let order = [
                "Check the files.",
                "Looking at it.",
                "Halfway: two files to go.",
                "Waiting for the check.",
                last,
            ];
            for pair in order.windows(2) {
                assert!(at(pair[0]) < at(pair[1]), "{pair:?} in {shown:?}");
            }
            // The text is its own row, not part of the waiting row.
            assert!(
                !shown[at(last)].contains("Waiting for the check."),
                "{shown:?}"
            );
        }
    }

    /// A user's words carry a tag only for what isn't the usual. A note the
    /// agent hasn't read is "pending", and once it has, it is a message like
    /// any other. An answer and a line waiting for its turn say so, and a
    /// command, a refresh and where it was typed have none.
    #[test]
    fn a_user_message_is_tagged_only_for_what_is_unusual() {
        let tag = |delivery: Option<Delivery>, pending: bool, source: Option<Source>| {
            let mut user = item(1, Kind::User, "Hi.");
            user.delivery = delivery;
            user.pending = pending;
            user.source = source;
            user_tag(&user)
        };
        for source in [
            None,
            Some(Source::Terminal),
            Some(Source::Web),
            Some(Source::App),
        ] {
            assert_eq!(tag(None, false, source), None);
            assert_eq!(tag(Some(Delivery::Turn), false, source), None);
            assert_eq!(tag(Some(Delivery::Note), true, source), Some("pending"));
            assert_eq!(tag(Some(Delivery::Note), false, source), None);
            assert_eq!(tag(Some(Delivery::Answer), false, source), Some("answer"));
            assert_eq!(tag(Some(Delivery::Queued), false, source), Some("queued"));
            assert_eq!(tag(Some(Delivery::Command), false, source), None);
            assert_eq!(tag(Some(Delivery::Refresh), false, source), None);
        }
    }

    #[test]
    fn user_tags_fit_at_the_right_of_the_first_line() {
        let theme = Theme::terminal();
        for (delivery, pending, source, tag) in [
            (Delivery::Note, true, None, "pending"),
            (Delivery::Queued, false, None, "queued"),
            (Delivery::Answer, false, None, "answer"),
            (Delivery::Note, true, Some(Source::Web), "pending"),
        ] {
            let mut user = item(1, Kind::User, "Hi.\nSecond line.");
            user.delivery = Some(delivery);
            user.pending = pending;
            user.source = source;
            let lines = entry_lines(&user, &theme, 40, false, Look::default());
            assert_eq!(lines.len(), 2);
            assert_eq!(spans_width(&lines[0].spans), 40);
            let last = lines[0].spans.last().unwrap();
            assert_eq!(last.content.trim_start(), tag);
            assert!(last.content.starts_with("  "));
            assert_eq!(last.style, theme.dim().add_modifier(Modifier::ITALIC));
            assert_eq!(
                copied(
                    lines.iter().enumerate().map(|(n, line)| ((0, n), line)),
                    ((0, 0, 0), (0, lines.len() - 1, 39)),
                )
                .as_deref(),
                Some(user.text.as_str())
            );
        }
    }

    /// A message's files are dim rows under its words, one each, its path
    /// and size, and a message of files alone has only them.
    #[test]
    fn a_messages_files_are_dim_rows_under_it() {
        use crate::attachments::{FileRef, SentFile};
        let theme = Theme::terminal();
        let sent = |name: &str, bytes| SentFile {
            file: FileRef {
                name: name.into(),
                mime: "video/mp4".into(),
                bytes,
                path: std::path::PathBuf::from("/w/.arko/attachments").join(name),
                lines: None,
            },
            shown: false,
        };
        let mut user = item(1, Kind::User, "Look.");
        user.files = vec![sent("bug.png", 70), sent("RPReplay.MP4", 48_200_000)];
        let lines = entry_lines(&user, &theme, 60, false, Look::default());
        assert_eq!(
            shown(&lines),
            [
                "▎ Look.",
                "▎ /w/.arko/attachments/bug.png · 70 bytes",
                "▎ /w/.arko/attachments/RPReplay.MP4 · 46.0 MB",
            ]
        );
        assert_eq!(lines[1].spans.last().unwrap().style, theme.dim());
        user.text.clear();
        let lines = entry_lines(&user, &theme, 60, false, Look::default());
        assert_eq!(lines.len(), 2);
    }

    /// A wait's Full line marks what it found of its job ([`quiet::mark`]),
    /// whatever the call's own status, and its outcome's words follow it.
    #[test]
    fn a_waits_full_line_marks_what_it_found() {
        use crate::remote::JobFound;
        let wait = |found| {
            let mut wait = item(1, Kind::Call, "waiting for job 4d2c1a9b");
            wait.status = Some(CallStatus::Ok);
            wait.outcome = Some("what it found".into());
            wait.act = Some(Act {
                kind: ActKind::JobWait,
                target: "4d2c1a9b".into(),
                found: Some(found),
                ..Act::default()
            });
            wait
        };
        for (found, mark) in [
            (JobFound::Failed, Some(CallStatus::Failed)),
            (JobFound::Input, None),
            (JobFound::Stopped, None),
            (JobFound::Finished, Some(CallStatus::Ok)),
            (JobFound::Running, Some(CallStatus::Ok)),
        ] {
            let (fixed, outcome) = call_tail(&wait(found), None, false);
            let marks: Vec<CallStatus> = fixed.iter().filter_map(|(_, mark)| *mark).collect();
            assert_eq!(marks, mark.into_iter().collect::<Vec<_>>(), "{found:?}");
            assert!(
                outcome.is_some_and(|words| words.contains("what it found")),
                "{found:?}"
            );
        }
    }

    /// A running line's clock never takes more room than the line keeps for
    /// it, so the line cuts its words the same from its first second to its
    /// last, and opens to the same. How a row runs only takes the room its
    /// words leave, so the row cuts and opens the same with it or without.
    #[test]
    fn a_running_line_cuts_and_opens_the_same_as_it_runs() {
        let hour = 3_600_000;
        for ms in [
            1_000,
            9_999,
            10_000,
            59_999,
            60_000,
            hour - 1,
            hour,
            99 * hour + hour - 1,
            100 * hour,
            i64::MAX / 2,
        ] {
            assert!(
                text_width(&running_clock(ms)) <= text_width(CLOCK_ROOM),
                "{ms}: {}",
                running_clock(ms)
            );
        }
        let clocks = [1_000, 59_000, 600_000, 5 * hour, 100 * hour].map(running_clock);
        let mut call = item(1, Kind::Call, "$ cargo build --release --workspace");
        call.status = Some(CallStatus::Running);
        call.act = Some(Act {
            moves: true,
            ..Act::default()
        });
        for width in 16..64 {
            let bare = call_fit(&call, width, false, None, false);
            for clock in &clocks {
                let fit = call_fit(&call, width, false, Some(clock), false);
                assert_eq!(
                    (fit.words.as_str(), fit.words_cut),
                    (bare.words.as_str(), bare.words_cut),
                    "{width} {clock}"
                );
                let tail: String = fit.tail.iter().map(|(part, _)| part.as_str()).collect();
                assert!(MARGIN + text_width(&fit.words) + text_width(&tail) <= width);
            }
            assert_eq!(call_cut(&call, width, false, false), bare.cut(), "{width}");
        }
        let words = quiet::Words {
            text: "Running code to count TODO comments per crate".into(),
            news: Some("1 failed".into()),
            running: true,
            ..quiet::Words::default()
        };
        let lives: [Vec<String>; 3] = [
            Vec::new(),
            vec!["1 call".into()],
            vec![
                "12 calls".into(),
                "read crates/arko_agents/src/runtime/loop.rs".into(),
            ],
        ];
        for width in 16..90 {
            let bare = quiet_fit(&steady_words(&words), width, 0, None);
            for live in &lives {
                let words = quiet::Words {
                    live: live.clone(),
                    ..words.clone()
                };
                for clock in &clocks {
                    let fit = quiet_fit(&words, width, 0, Some(clock));
                    assert_eq!(
                        (fit.words.as_str(), fit.words_cut, fit.left_out, fit.cut),
                        (bare.words.as_str(), bare.words_cut, bare.left_out, bare.cut),
                        "{width} {live:?} {clock}"
                    );
                }
                assert_eq!(quiet_cut(&words, width), bare.cut, "{width}");
            }
        }
    }

    /// What a wait found stays on its line as the line narrows, and its
    /// job's ID gives way first, until its words would keep less than 12
    /// columns, in Full and in Quiet, whatever it found. Open, the line
    /// shows what it left out once, and never its mark.
    #[test]
    fn a_waits_outcome_stays_before_its_jobs_id() {
        use crate::remote::JobFound;
        for (found, said) in [
            (JobFound::Failed, "failed (exit 1)"),
            (JobFound::Input, "asks for input"),
            (JobFound::Stopped, "stopped"),
            (JobFound::Finished, "finished"),
            (JobFound::Running, "new output"),
        ] {
            let mut wait = item(1, Kind::Call, "waiting for job 4d2c1a9b");
            wait.status = Some(CallStatus::Ok);
            wait.outcome = Some(said.into());
            wait.act = Some(Act {
                kind: ActKind::JobWait,
                target: "4d2c1a9b".into(),
                found: Some(found),
                ..Act::default()
            });
            let (fixed, outcome) = call_tail(&wait, None, false);
            let fixed: usize = fixed.iter().map(|(part, _)| text_width(part)).sum();
            let least = MARGIN + fixed + quiet::WORDS_KEEP + text_width(&outcome.unwrap());
            for width in 16..70 {
                let fit = call_fit(&wait, width, false, None, false);
                let tail: String = fit.tail.iter().map(|(part, _)| part.as_str()).collect();
                assert!(MARGIN + text_width(&fit.words) + text_width(&tail) <= width);
                assert_eq!(tail.contains(said), width >= least, "{found:?} {width}");
                let whole = shown_whole(&wait, width, false, false, false).unwrap_or_default();
                assert!(!whole.contains('✓') && !whole.contains('✗'), "{whole}");
                match (fit.words_cut, fit.left_out) {
                    (true, false) => assert_eq!(whole, "waiting for job 4d2c1a9b"),
                    (false, true) => assert_eq!(whole, said),
                    (true, true) => assert_eq!(whole, format!("waiting for job 4d2c1a9b · {said}")),
                    (false, false) => assert_eq!(whole, ""),
                }
            }
            // At the narrowest that keeps it, the ID went whole.
            let fit = call_fit(&wait, least, false, None, false);
            assert_eq!(fit.words, "waiting for…", "{found:?}");
            // Quiet's row says it in its note, by the same rule.
            let quiet = quiet::Words {
                text: "Waited for job 4d2c1a9b".into(),
                note: Some(said.into()),
                failed: found == JobFound::Failed,
                ..quiet::Words::default()
            };
            let cross = if quiet.failed { CROSS } else { 0 };
            let least =
                MARGIN + cross + quiet::WORDS_KEEP + text_width(&rendered(format!(" · {said}")));
            for width in 16..70 {
                let fit = quiet_fit(&quiet, width, 0, None);
                assert!(MARGIN + cross + text_width(&fit.words) + text_width(&fit.tail) <= width);
                assert_eq!(fit.tail.contains(said), width >= least, "{found:?} {width}");
            }
            assert_eq!(quiet_fit(&quiet, least, 0, None).words, "Waited for…");
        }
    }

    /// Narrowing a line, its words give way where a word ends while they
    /// keep their start (12 columns), then its outcome's words go whole, and
    /// the line fits. The line then opens to what it left out, each once,
    /// and never to its mark.
    #[test]
    fn a_narrow_line_drops_its_outcome_whole_and_cuts_its_words_at_a_word() {
        let words = "$ cargo build --release -p arko";
        let mut call = item(1, Kind::Call, words);
        call.status = Some(CallStatus::Ok);
        call.outcome = Some("41.0 s".into());
        let mut dropped_at = None;
        for width in (12..60).rev() {
            let fit = call_fit(&call, width, false, None, false);
            let (shown, cut) = (fit.words.clone(), fit.cut());
            let tail: String = fit.tail.iter().map(|(part, _)| part.as_str()).collect();
            let said = format!("{shown}{tail}");
            // It fits, and its mark never gives way.
            assert!(MARGIN + text_width(&said) <= width, "{width}: {said}");
            assert!(tail.contains('✓'), "{width}: {said}");
            // The outcome shows whole or not at all.
            let outcome = tail.contains("41.0 s");
            assert!(outcome || !tail.contains("41"), "{width}: {said}");
            assert_eq!(fit.left_out, !outcome, "{width}");
            assert_eq!(fit.words_cut, shown != words, "{width}");
            // While it shows, the words keep the room of their start (and
            // show it to where a word ends), and it goes only where they
            // would keep less.
            let room = width - MARGIN - text_width(" · ✓");
            if outcome {
                assert!(room >= quiet::WORDS_KEEP + text_width(" 41.0 s"), "{width}");
            } else {
                assert!(room < quiet::WORDS_KEEP + text_width(" 41.0 s"), "{width}");
                dropped_at.get_or_insert(width);
            }
            // The words are cut where a word ends, unless the last word that
            // ends keeps under half their room.
            if let Some(kept) = shown.strip_suffix('…') {
                assert!(words.starts_with(kept), "{width}: {shown}");
                if !words[kept.len()..].starts_with(' ') {
                    let last = kept.rfind(' ').unwrap_or(0);
                    assert!(last * 2 < text_width(kept) + 1, "{width}: {shown}");
                }
            }
            // The line opens to what it left out, each once, never its mark.
            assert_eq!(cut, shown != words || !outcome, "{width}");
            let whole = shown_whole(&call, width, false, false, false);
            let expected = match (shown != words, outcome) {
                (true, false) => Some(format!("{words} · 41.0 s")),
                (false, false) => Some("41.0 s".to_string()),
                (true, true) => Some(words.to_string()),
                (false, true) => None,
            };
            assert_eq!(whole, expected, "{width}");
        }
        assert!(dropped_at.is_some());
        // Its words whole and a long outcome left out, the outcome alone.
        let mut short = item(2, Kind::Call, "$ ls");
        short.status = Some(CallStatus::Failed);
        short.outcome = Some("No such file or directory (os error 2)".into());
        let fit = call_fit(&short, 30, false, None, false);
        assert!(fit.left_out && !fit.words_cut);
        assert_eq!(
            shown_whole(&short, 30, false, false, false).as_deref(),
            Some("No such file or directory (os error 2)")
        );
        // A Quiet row's note goes whole the same way, and the row opens.
        let quiet = quiet::Words {
            text: "Started cargo build --release in a terminal".into(),
            note: Some("running".into()),
            ..quiet::Words::default()
        };
        for width in 12..80 {
            let fit = quiet_fit(&quiet, width, 0, None);
            assert!(MARGIN + text_width(&fit.words) + text_width(&fit.tail) <= width);
            assert!(
                fit.tail.is_empty() || fit.tail.contains("running"),
                "{width}"
            );
            // (The note stays while the words keep 12 columns.)
            if fit.tail.is_empty() {
                assert!(
                    width < MARGIN + quiet::WORDS_KEEP + text_width(" · running"),
                    "{width}"
                );
            }
            assert_eq!(quiet_cut(&quiet, width), fit.cut, "{width}");
        }
        assert!(!quiet_cut(&quiet, 80));
    }

    /// A file's line keeps its file's name and its outcome while they fit,
    /// and its folders give way a whole folder at a time.
    #[test]
    fn a_file_line_keeps_its_name_and_cuts_folders_whole() {
        let text = "edit path/results/shortening/limits_for_each_model_family.rs";
        let name = "limits_for_each_model_family.rs";
        let mut call = item(1, Kind::Call, text);
        call.path = Some((5, text.len()));
        call.status = Some(CallStatus::Ok);
        call.outcome = Some("1 edit".into());
        for width in 20..80 {
            let fit = call_fit(&call, width, false, None, false);
            let shown = fit.words;
            let tail: String = fit.tail.iter().map(|(part, _)| part.as_str()).collect();
            assert!(
                MARGIN + text_width(&shown) + text_width(&tail) <= width,
                "{width}"
            );
            let whole_name = shown.ends_with(name);
            // Folders left out stand as "…/", so a folder shows whole.
            if let Some(rest) = shown.strip_prefix("edit …") {
                assert!(rest.starts_with('/'), "{width}: {shown}");
            }
            // The outcome shows only beside the name whole.
            if tail.contains("1 edit") {
                assert!(whole_name, "{width}: {shown}");
            }
            // The name gives way last.
            if !whole_name {
                assert!(
                    !tail.contains("1 edit") && shown.starts_with("edit …/"),
                    "{width}"
                );
            }
        }
    }

    /// A code run's own calls fit as a call's line does. A file's name stays
    /// whole while folders give way, and the one that runs keeps its "…".
    #[test]
    fn a_code_runs_calls_keep_their_files_name_and_running_mark() {
        use crate::remote::CallLine;
        let theme = Theme::terminal();
        let text = "read crates/arko_agents/src/runtime/a_long_module_name.rs";
        let name = "a_long_module_name.rs";
        let line = |status, outcome: &str| CallLine {
            text: text.into(),
            path: Some((5, text.len())),
            status,
            outcome: outcome.into(),
            failed: String::new(),
        };
        let calls = Calls {
            count: 2,
            lines: vec![
                line(CallStatus::Ok, "2 lines"),
                line(CallStatus::Running, ""),
            ],
            ..Calls::default()
        };
        for width in 34..90 {
            let lines = shown(&run_full_lines(&calls, &theme, width));
            for line in &lines {
                assert!(text_width(line.trim_end()) <= width, "{width}: {line}");
                assert!(line.contains(name), "{width}: {line}");
            }
            assert!(lines[1].trim_end().ends_with('…'), "{width}: {}", lines[1]);
        }
    }

    /// A failed call inside a code run is its line whole, wrapped, in the
    /// open Quiet row and in Full, however narrow, since what failed is
    /// what the reader opened the run to see.
    #[test]
    fn a_code_runs_failed_call_wraps_whole() {
        use crate::remote::CallLine;
        let theme = Theme::terminal();
        let error = "No such file or directory (os error 2) while it read the configuration";
        let calls = Calls {
            count: 1,
            lines: vec![CallLine {
                text: "read crates/arko_ui/src/config.rs".into(),
                path: Some((5, 33)),
                status: CallStatus::Failed,
                outcome: error.into(),
                failed: format!("Couldn’t read config.rs · {error}"),
            }],
            ..Calls::default()
        };
        let words = |rows: Vec<String>| -> Vec<String> {
            rows.join(" ")
                .split_whitespace()
                .filter(|word| !matches!(*word, "·" | "✗" | "│"))
                .map(str::to_string)
                .collect()
        };
        for width in [24, 40, 60] {
            for rows in [
                shown(&run_quiet_lines(&calls, &theme, width)),
                shown(&run_full_lines(&calls, &theme, width)),
            ] {
                assert!(
                    rows.iter().all(|row| text_width(row.trim_end()) <= width),
                    "{width}: {rows:?}"
                );
                assert!(
                    rows.iter().all(|row| !row.contains('…')),
                    "{width}: {rows:?}"
                );
                let said = words(rows.clone());
                for word in error.split_whitespace() {
                    assert!(
                        said.iter().any(|w| w == word),
                        "{width}: {word} in {rows:?}"
                    );
                }
            }
        }
    }

    /// A file's name with the rest of its line after it ("(123 lines)")
    /// gives that group way whole when the line narrows, as words do.
    #[test]
    fn a_files_name_gives_its_group_way_whole() {
        let text = "write src/runtime_config.rs (123 lines)";
        let mut call = item(1, Kind::Call, text);
        call.path = Some((6, 27));
        call.status = Some(CallStatus::Ok);
        for width in 16..50 {
            let shown = call_fit(&call, width, false, None, false).words;
            let kept = shown.trim_end_matches('…');
            assert!(
                !kept.contains('(') || kept.ends_with(')'),
                "{width}: {shown}"
            );
        }
    }

    /// A command whose words open with a long subshell keeps as much of it
    /// as fits, cut where one of its words ends, on its Quiet row and its
    /// Full line, at every width.
    #[test]
    fn a_long_subshell_gives_way_at_its_words() {
        let command = "cd ~/work/repos/demo_kit && (git worktree list | grep -q row-m0-render || git worktree add -q --detach ../wt/row-m0-render 4f7a2c1e) && git worktree list | grep row-m0-render";
        let output =
            "exit code 0, 0.1 s\n/home/ada/work/repos/wt/row-m0-render  4f7a2c1e (detached HEAD)";
        let parameters = serde_json::json!({ "command": command });
        let feed = played(&[("shell", parameters, Some(output))]);
        let mut t = Transcript::new();
        t.reset(feed.subscribe().0);
        let quiet = Filter::Main(View::Quiet);
        let line =
            |t: &mut Transcript, filter: &Filter, width: u16| rows(t, filter, width, 40).remove(0);
        for (width, shown) in [
            (30, "▸ Ran (git worktree list |…"),
            (40, "▸ Ran (git worktree list | grep -q…"),
            (
                60,
                "▸ Ran (git worktree list | grep -q row-m0-render || git…",
            ),
            (
                100,
                "▸ Ran (git worktree list | grep -q row-m0-render || git worktree add -q --detach…",
            ),
        ] {
            assert_eq!(line(&mut t, &quiet, width), shown);
        }
        assert_eq!(
            line(&mut t, &full(), 60),
            "▾ $ cd ~/work/repos/demo_kit && (git worktree… · ✓ 0.1 s"
        );
        assert_eq!(
            line(&mut t, &full(), 100),
            "▾ $ cd ~/work/repos/demo_kit && (git worktree list | grep -q row-m0-render || git… · ✓ 0.1 s"
        );
        // A wider line never keeps less.
        for filter in [quiet, full()] {
            let mut last = 0;
            for width in 24..=180 {
                let shown = line(&mut t, &filter, width);
                let kept = shown.split_once(' ').unwrap().1.trim_end_matches('…');
                assert!(kept.len() >= last, "{width}: {shown}");
                last = kept.len();
            }
        }
    }

    /// A feed of `calls`, each a tool, its parameters and its result (none
    /// while it runs), as the feed makes them.
    fn played(calls: &[(&str, serde_json::Value, Option<&str>)]) -> crate::remote::Feed {
        let feed = crate::remote::Feed::new(MAIN_AGENT);
        for (tool, parameters, output) in calls {
            let call = uuid::Uuid::new_v4();
            let parameters = parameters
                .as_object()
                .unwrap()
                .clone()
                .into_iter()
                .collect();
            feed.event(&agent_event(call_formatted(call, tool, parameters)), None);
            if let Some(output) = output {
                feed.event(&agent_event(call_result(call, tool, output)), None);
            }
        }
        feed
    }

    fn agent_event(event: arko_agents::AgentEvent) -> arko_workflows::WorkflowEvent {
        arko_workflows::WorkflowEvent {
            timestamp: chrono::Utc::now(),
            workflow_run_id: uuid::Uuid::nil(),
            agent_name: MAIN_AGENT.into(),
            agent_run_id: uuid::Uuid::nil(),
            event,
        }
    }

    fn call_formatted(
        call: uuid::Uuid,
        tool: &str,
        parameters: HashMap<String, serde_json::Value>,
    ) -> arko_agents::AgentEvent {
        arko_agents::AgentEvent::ToolCallFormatted {
            tool_call_id: call,
            tool_name: tool.into(),
            parameters,
        }
    }

    fn call_result(call: uuid::Uuid, tool: &str, output: &str) -> arko_agents::AgentEvent {
        arko_agents::AgentEvent::ToolResult {
            tool_call_id: call,
            tool_name: tool.into(),
            output: output.into(),
            receipt: None,
        }
    }

    /// A transcript that follows a feed, a frame for each change of it.
    struct Frames {
        feed: crate::remote::Feed,
        batches: crate::remote::Batches,
        t: Transcript,
        /// The block each call showed in first, by the call's item ID.
        placed: HashMap<u64, u64>,
        /// Each frame's rows, with the event that made it.
        drawn: Vec<(String, Vec<String>)>,
    }

    impl Frames {
        fn new(feed: crate::remote::Feed) -> Self {
            let (snapshot, batches) = feed.subscribe_batched();
            let mut t = Transcript::new();
            t.reset(snapshot);
            t.working = Some(0);
            Self {
                feed,
                batches,
                t,
                placed: HashMap::new(),
                drawn: Vec::new(),
            }
        }

        /// Takes what the feed sent since the last frame, draws the Quiet
        /// view, and checks that each call shows only in the block it
        /// first showed in, and that one line at the end says the agent
        /// works.
        fn frame(&mut self, what: &str) {
            if let Some(updates) = self.batches.try_next() {
                for update in updates {
                    self.t.apply(update);
                }
            }
            let filter = Filter::Main(View::Quiet);
            let shown = rows(&mut self.t, &filter, 80, 24);
            let blocks = self.t.blocks(&filter, &Theme::terminal(), 80);
            for block in &blocks {
                let members = match &block.shown {
                    Shown::Quiet(row) => row.members.clone(),
                    Shown::Entry(index) => vec![*index],
                    _ => Vec::new(),
                };
                for index in members {
                    let item = &self.t.entries[index].item;
                    if item.kind != Kind::Call {
                        continue;
                    }
                    let first = *self.placed.entry(item.id).or_insert(block.key);
                    assert_eq!(
                        first, block.key,
                        "{what}: call {} moved from block {first} to {}\n{:#?}\n{shown:#?}",
                        item.id, block.key, self.drawn
                    );
                }
            }
            // (A call that showed stays shown.)
            for (call, key) in &self.placed {
                assert!(
                    blocks.iter().any(|block| block.key == *key),
                    "{what}: the block {key} of call {call} went\n{:#?}\n{shown:#?}",
                    self.drawn
                );
            }
            // (The live line is the spinner's, or the row of the call that
            // runs, last.)
            let spinners = shown
                .iter()
                .filter(|row| after_spinner(row).is_some())
                .count();
            let last = shown.iter().rev().find(|row| !row.is_empty());
            assert!(
                spinners <= 1
                    && last.is_some_and(|row| after_spinner(row).is_some() || row.ends_with(" …")),
                "{what}: one live line, at the end\n{shown:#?}"
            );
            self.drawn.push((what.to_string(), shown));
        }

        fn event(&mut self, what: &str, event: arko_agents::AgentEvent) {
            self.feed.event(&agent_event(event), None);
            self.frame(what);
        }

        fn call(&mut self, tool: &str, parameters: serde_json::Value) -> uuid::Uuid {
            let call = uuid::Uuid::new_v4();
            let parameters = parameters
                .as_object()
                .unwrap()
                .clone()
                .into_iter()
                .collect();
            self.event(tool, call_formatted(call, tool, parameters));
            call
        }

        fn result(&mut self, call: uuid::Uuid, tool: &str, output: &str) {
            self.event(output, call_result(call, tool, output));
        }
    }

    /// Played event by event from the feed, a call shows only once it's known
    /// which row it goes in, and stays in that block. One that joins the row
    /// before it never shows as a row of its own first, alone or beside
    /// another call of its kind, and one line at the end says the agent works
    /// meanwhile.
    #[test]
    fn a_call_shows_only_in_the_row_it_stays_in() {
        use crate::shell::SHELL_TOOL_NAME;
        let clock = crate::remote::ManualClock::new();
        let feed = crate::remote::Feed::with_clock(MAIN_AGENT, clock.clone());
        feed.user("Find it", crate::remote::Source::Terminal, Delivery::Turn);
        feed.turn_started();
        let mut frames = Frames::new(feed);
        frames.frame("turn");
        let ls = frames.call(SHELL_TOOL_NAME, serde_json::json!({"command": "ls src"}));
        frames.result(ls, SHELL_TOOL_NAME, "exit code 0, 0.1 s\nmain.rs");
        let rg = frames.call(
            SHELL_TOOL_NAME,
            serde_json::json!({"command": "rg -n parse src"}),
        );
        frames.result(
            rg,
            SHELL_TOOL_NAME,
            "exit code 0, 0.1 s\nsrc/main.rs:1:parse",
        );
        // Two side by side, the later one ending first.
        let sed = frames.call(
            SHELL_TOOL_NAME,
            serde_json::json!({"command": "sed -n 1,9p src/main.rs"}),
        );
        let wc = frames.call(
            SHELL_TOOL_NAME,
            serde_json::json!({"command": "wc -l src/main.rs"}),
        );
        frames.result(wc, SHELL_TOOL_NAME, "exit code 0, 0.1 s\n9 src/main.rs");
        frames.result(sed, SHELL_TOOL_NAME, "exit code 0, 0.1 s\nfn main() {}");
        let (_, last) = frames.drawn.last().unwrap();
        assert!(
            last.iter()
                .any(|row| row.contains("Ran 4 commands (ls, rg, sed and 1 more)")),
            "{last:#?}"
        );
        // One that runs past a second shows on its own row then, the live
        // line, and stays there as it ends.
        let build = frames.call(
            SHELL_TOOL_NAME,
            serde_json::json!({"command": "cargo build"}),
        );
        clock.advance(crate::remote::quiet::STAND);
        frames.frame("a second");
        let (_, shown) = frames.drawn.last().unwrap();
        assert!(
            shown.iter().any(|row| row.contains("Running cargo build")),
            "{shown:#?}"
        );
        frames.result(build, SHELL_TOOL_NAME, "exit code 0, 9.0 s\nbuilt");
        let (_, last) = frames.drawn.last().unwrap();
        assert!(
            last.iter().any(|row| row.contains("Ran cargo build")),
            "{last:#?}"
        );
    }

    /// `rows` as one text, without the rail and the indent before each, so
    /// a phrase a row wrapped reads whole.
    fn joined(rows: &[String]) -> String {
        rows.iter()
            .map(|row| row.trim_start_matches(['│', ' ']))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The ID of the first call in `t`.
    fn first_call(t: &Transcript) -> u64 {
        let call = t.entries.iter().find(|entry| entry.item.kind == Kind::Call);
        call.unwrap().item.id
    }

    /// A message's body shows once when its call opens, in a Quiet row of
    /// several and in Full, at any width, since the body holds its call as
    /// written. Its outcome shows where its line left it out. The same goes
    /// for a body of several lines with quotes and backslashes.
    #[test]
    fn a_messages_body_shows_once_when_it_opens() {
        let theme = Theme::terminal();
        let plain = "On activation reflow, apply the rule to every row kind: a row keeps its line where it is while it opens, and nothing above it moves. Check it through every surface, Full and Quiet, at 320 and 390, and send crops.";
        let quoted = "Two things.\n\n1. The \"Ran\" row of C:\\Users\\ada\\notes.md cuts at “a word”, and nothing above it moves.\n2. Send crops before the commit, at 320 and 390 and at 60 and 100 columns.";
        for body in [plain, quoted] {
            let first = serde_json::json!({ "to": "r5", "message": body });
            let second =
                serde_json::json!({ "to": "r10", "message": "Review the reflow as it lands." });
            let feed = played(&[
                ("message_agent", first, Some("Sent to r5.")),
                ("message_agent", second, Some("Sent to r10.")),
            ]);
            let quiet = Filter::Main(View::Quiet);
            for width in [30, 60, 100] {
                // In Quiet, the row open, then its first call.
                let mut t = Transcript::new();
                t.reset(feed.subscribe().0);
                let call = first_call(&t);
                rows(&mut t, &quiet, width, 60);
                t.toggle(call, 0, &quiet, &theme);
                rows(&mut t, &quiet, width, 60);
                t.toggle(call, 1, &quiet, &theme);
                let open = rows(&mut t, &quiet, width, 60);
                assert!(open[1].starts_with("│ ▾ message r5"), "{width}: {open:#?}");
                let next = open.iter().position(|row| row.contains("message r10"));
                let said = joined(&open[2..next.unwrap()]);
                let once = said.matches("nothing above it moves").count() == 1;
                assert!(once, "{width}: {open:#?}");
                let outcome = open[1].contains("sent");
                assert_eq!(said.contains("sent"), !outcome, "{width}: {open:#?}");
                // In Full.
                let mut t = Transcript::new();
                t.reset(feed.subscribe().0);
                let call = first_call(&t);
                rows(&mut t, &full(), width, 60);
                t.toggle(call, 0, &full(), &theme);
                let open = rows(&mut t, &full(), width, 60);
                assert!(open[0].starts_with("▾ message r5"), "{width}: {open:#?}");
                let next = open.iter().position(|row| row.contains("message r10"));
                let said = joined(&open[1..next.unwrap()]);
                let once = said.matches("nothing above it moves").count() == 1;
                assert!(once, "{width}: {open:#?}");
                let outcome = open[0].contains("sent");
                assert_eq!(said.contains("sent"), !outcome, "{width}: {open:#?}");
            }
        }
    }

    /// A call opened while it runs shows its call as written, which its
    /// line cut, until the content that holds it comes.
    #[test]
    fn a_call_open_while_it_runs_says_its_words_until_its_content_holds_them() {
        let theme = Theme::terminal();
        let body =
            "Check the callers of the parser, then the docs' links, and report what changed.";
        let feed = crate::remote::Feed::new(MAIN_AGENT);
        let (snapshot, mut updates) = feed.subscribe();
        let mut t = Transcript::new();
        t.reset(snapshot);
        let call = uuid::Uuid::new_v4();
        let parameters = [
            ("to".to_string(), serde_json::json!("r5")),
            ("message".to_string(), serde_json::json!(body)),
        ];
        let formatted = call_formatted(call, "message_agent", parameters.into());
        feed.event(&agent_event(formatted), None);
        let mut draw = |t: &mut Transcript| {
            while let Ok(update) = updates.try_recv() {
                t.apply(update);
            }
            joined(&rows(t, &full(), 40, 30)[1..])
        };
        draw(&mut t);
        t.toggle(first_call(&t), 0, &full(), &theme);
        let said = draw(&mut t);
        assert_eq!(said.matches("docs' links").count(), 1, "{said}");
        let result = call_result(call, "message_agent", "Sent to r5.");
        feed.event(&agent_event(result), None);
        let said = draw(&mut t);
        assert_eq!(said.matches("docs' links").count(), 1, "{said}");
        assert!(!said.contains("message r5"), "{said}");
    }

    /// The rows of `lines` as drawn.
    fn shown(lines: &[Wrapped]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_message_without_room_beside_its_tag_has_it_on_a_row_under_it() {
        let theme = Theme::terminal();
        let under = format!("▎ {}pending", " ".repeat(11));
        for (text, rows) in [
            // Exactly two spaces before the tag.
            ("123456789", vec!["▎ 123456789  pending".to_string()]),
            // One space isn't enough.
            (
                "1234567890",
                vec!["▎ 1234567890".to_string(), under.clone()],
            ),
            (
                "One two three four five six",
                vec![
                    "▎ One two three four".to_string(),
                    "▎ five six".to_string(),
                    under.clone(),
                ],
            ),
        ] {
            let mut user = item(1, Kind::User, text);
            user.delivery = Some(Delivery::Note);
            user.pending = true;
            let lines = entry_lines(&user, &theme, 20, false, Look::default());
            assert_eq!(shown(&lines), rows, "{text}");
            assert_eq!(lines.last().unwrap().bare, rows.len() > 1, "{text}");
            assert_eq!(
                copied(
                    lines.iter().enumerate().map(|(n, line)| ((0, n), line)),
                    ((0, 0, 0), (0, lines.len() - 1, 19)),
                )
                .as_deref(),
                Some(text)
            );
        }
    }

    /// Whatever the tag, the width and the rows the message wraps to. A
    /// message that doesn't wrap has its tag at the right of its first row
    /// when it fits there. Else the message's rows are as they are without
    /// it (the full width), and the tag has a row of its own under the
    /// last, never between them. A copy takes the message without it.
    #[test]
    fn a_user_messages_tag_never_comes_between_its_rows() {
        let theme = Theme::terminal();
        let long = "Look at the parser and the tests that cover it. ".repeat(12);
        let texts = [
            "Fix it.",
            "Fix the tests.",
            "Fix the tests that fail on the CI since the last merge, then tell me why.",
            "Fix the tests that fail on the CI since the last merge, then tell me why \
             they failed and whether the fix should go in the release that ships on Friday.",
            long.trim(),
            "Hi.\nSecond line.",
            "Two lines.\nThe second one is long enough to wrap at the narrower widths here.",
            "A_word_too_long_for_any_row_at_all_so_it_breaks_in_the_middle_of_itself_twice.",
        ];
        let tags = [
            (Delivery::Note, true, Some(Source::Web)),
            (Delivery::Note, true, None),
            (Delivery::Answer, false, None),
            (Delivery::Queued, false, Some(Source::App)),
        ];
        for width in [5, 12, 24, 30, 40, 60, 80, 120] {
            let inner = width - MARGIN;
            for text in texts {
                // The message's rows without a tag.
                let alone: Vec<String> = plain(text, Style::default(), inner)
                    .iter()
                    .map(|line| format!("▎ {}", shown(std::slice::from_ref(line))[0]))
                    .collect();
                let wraps = alone.len() > text.split('\n').count();
                for (delivery, pending, source) in tags {
                    let mut user = item(1, Kind::User, text);
                    user.delivery = Some(delivery);
                    user.pending = pending;
                    user.source = source;
                    let tag = cut_end(user_tag(&user).unwrap(), inner);
                    let lines = entry_lines(&user, &theme, width, false, Look::default());
                    let rows = shown(&lines);
                    let case = format!("{width} {tag:?} {text:?}\n{}", rows.join("\n"));
                    assert!(
                        lines.iter().all(|line| spans_width(&line.spans) <= width),
                        "{case}"
                    );
                    let first = text_width(text.split('\n').next().unwrap());
                    if !wraps && first + 2 + text_width(&tag) <= inner {
                        assert_eq!(rows.len(), alone.len(), "{case}");
                        assert!(rows[0].starts_with(&alone[0]), "{case}");
                        assert!(rows[0].ends_with(&format!("  {tag}")), "{case}");
                        assert_eq!(rows[1..], alone[1..], "{case}");
                        assert!(lines.iter().all(|line| !line.bare), "{case}");
                    } else {
                        assert_eq!(rows[..rows.len() - 1], alone, "{case}");
                        let last = rows.last().unwrap();
                        assert_eq!(last.trim_start_matches(['▎', ' ']), tag, "{case}");
                        assert_eq!(spans_width(&lines.last().unwrap().spans), width, "{case}");
                        assert!(lines.last().unwrap().bare, "{case}");
                    }
                    assert_eq!(
                        copied(
                            lines.iter().enumerate().map(|(n, line)| ((0, n), line)),
                            ((0, 0, 0), (0, lines.len() - 1, width - 1)),
                        )
                        .as_deref(),
                        Some(text),
                        "{case}"
                    );
                }
            }
        }
    }

    /// "Working…" stands at the end, below a note the agent hasn't read,
    /// which waits under the agent's output with a blank line above it and
    /// one below it. A call that runs above the note has the live line
    /// there too, so the note keeps its row as the call ends, and as the
    /// agent reads it.
    #[test]
    fn working_stands_below_a_note_waiting_to_be_read() {
        let mut t = Transcript::new();
        t.working = Some(0);
        let mut call = item(1, Kind::Call, "$ make");
        call.status = Some(CallStatus::Ok);
        t.apply(Update::Item(call));
        let mut note = item(2, Kind::User, "Use tabs.");
        note.delivery = Some(Delivery::Note);
        note.pending = true;
        t.apply(Update::Item(note));
        let pending = format!("▎ Use tabs.{}pending", " ".repeat(22));
        let shown = rows(&mut t, &full(), 40, 6);
        assert_eq!(shown[..4], ["· $ make · ✓", "", pending.as_str(), ""]);
        assert!(is_working(&shown[4]), "{shown:?}");
        assert_eq!(shown[5], "");
        // A call runs, and the live line stays below the note.
        let note_at = |shown: &[String]| shown.iter().position(|row| row.contains("Use tabs."));
        let live_at = |shown: &[String]| shown.iter().position(|row| is_working(row));
        let mut call = item(3, Kind::Call, "$ make test");
        call.status = Some(CallStatus::Running);
        t.apply(Update::Item(call.clone()));
        let running = rows(&mut t, &full(), 40, 7);
        let at = note_at(&running);
        assert!(live_at(&running) > at, "{running:?}");
        // The call ends, and the agent reads the note, which comes again as
        // the feed sends it. The note and the live line keep their rows.
        let still = |t: &mut Transcript| {
            let shown = rows(t, &full(), 40, 7);
            assert_eq!(note_at(&shown), at, "{shown:?}");
            assert_eq!(live_at(&shown), live_at(&running), "{shown:?}");
        };
        call.status = Some(CallStatus::Ok);
        t.apply(Update::Change(call));
        still(&mut t);
        t.apply(Update::Remove { id: 2 });
        let mut read = item(4, Kind::User, "Use tabs.");
        read.delivery = Some(Delivery::Note);
        read.waited_as = Some(2);
        t.apply(Update::Item(read));
        still(&mut t);
    }

    /// In a worker's own view, "Working…" says the worker waits on its
    /// model, from its start. A copy leaves it out, and the marker of
    /// what is new doesn't count it.
    #[test]
    fn working_shows_in_a_workers_view_and_is_not_text() {
        let mut t = Transcript::new();
        let mut worker = WorkerSummary {
            title: "Test it".into(),
            state: WorkerState::Running,
            ..WorkerSummary::new("r1")
        };
        t.apply(Update::Worker(worker.clone()));
        let own = Filter::Worker("r1".into(), View::Full);
        let shown = rows(&mut t, &own, 40, 4);
        assert!(shown[0].starts_with("  r1 Test it"), "{shown:?}");
        assert_eq!(shown[1], "");
        assert!(is_working(&shown[2]), "{shown:?}");
        assert_eq!(shown[3], "");
        // The main agent doesn't work, so its view has no such line.
        assert!(
            !rows(&mut t, &full(), 40, 3)
                .iter()
                .any(|row| is_working(row))
        );
        t.apply(Update::Item(item(1, Kind::Text, "Reading.").agent("r1")));
        t.apply(Update::Item(item(2, Kind::Result, "done").agent("r1")));
        // (A content whose call isn't there stands apart, as open. The line
        // has no blank row under it.)
        let shown = rows(&mut t, &own, 40, 6);
        assert!(is_working(&shown[5]), "{shown:?}");
        // Selected to the end, it isn't copied.
        assert_eq!(shown[1], "  Reading.");
        let (from, to) = (t.point_at(0, 1).unwrap(), t.point_at(39, 5).unwrap());
        t.select(from, to, &own);
        assert_eq!(
            t.selected_text(&own, &Theme::terminal()).unwrap(),
            "Reading.\n\ndone"
        );
        assert_eq!(t.drawn.key_at(4, 5), None);
        // Scrolled up, it isn't counted as new.
        t.selection = None;
        rows(&mut t, &own, 40, 2);
        t.scroll(-1);
        let scrolled = rows(&mut t, &own, 40, 2);
        assert!(scrolled[1].ends_with("↓ end"), "{scrolled:?}");
        worker.state = WorkerState::Finished;
        t.apply(Update::Worker(worker));
        t.follow();
        let shown = rows(&mut t, &own, 40, 5);
        assert!(!shown.iter().any(|row| is_working(row)), "{shown:?}");
    }

    /// The user's messages sit on a band the width of the screen. The
    /// agent's lines and the blank lines between don't.
    #[test]
    fn the_users_messages_sit_on_a_band() {
        use crate::tui::theme::{Catalog, DEFAULT, Depth};
        let theme = Catalog::load(None).theme(DEFAULT, Depth::Rgb);
        assert_ne!(theme.user, theme.background);
        let mut t = Transcript::new();
        t.apply(Update::Item(item(1, Kind::Reply, "Hello.")));
        t.apply(Update::Item(item(
            2,
            Kind::User,
            "Run the tests, then fix what fails",
        )));
        t.apply(Update::Item(item(3, Kind::Reply, "All pass.")));
        let (width, height) = (24, 7);
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        t.draw(&mut buffer, area, &full(), &theme);
        let text = |y| {
            (0..width)
                .map(|x| buffer.symbol((x, y)).to_string())
                .collect::<String>()
        };
        let on = |y, color| (0..width).all(|x| buffer.cell((x, y)).unwrap().bg() == color);
        let mut user_rows = 0;
        for y in 0..height {
            if text(y).contains('▎') {
                assert!(on(y, theme.user), "row {y}: {:?}", text(y));
                user_rows += 1;
            } else {
                assert!(on(y, theme.background), "row {y}: {:?}", text(y));
            }
        }
        // The message wraps, and every line of it is on the band.
        assert_eq!(user_rows, 2);
    }

    /// A note typed while the agent's reply streams stays below the reply,
    /// muted, and the reply's later chunks join its text, mid-word too.
    /// Once the agent reads the note, it is in the user's colours where it
    /// was, and what the agent says next comes below it. A note left
    /// waiting in a conversation the session went from stays at the end of
    /// that one.
    #[test]
    fn a_note_waits_muted_below_the_streaming_reply() {
        use crate::tui::theme::{Catalog, DEFAULT, Depth};
        use arko_agents::AgentEvent;
        let theme = Catalog::load(None).theme(DEFAULT, Depth::Rgb);
        let feed = crate::remote::Feed::new(MAIN_AGENT);
        let (snapshot, mut updates) = feed.subscribe();
        let mut t = Transcript::new();
        t.reset(snapshot);
        let event = |event: AgentEvent| arko_workflows::WorkflowEvent {
            timestamp: chrono::Utc::now(),
            workflow_run_id: uuid::Uuid::nil(),
            agent_name: MAIN_AGENT.into(),
            agent_run_id: uuid::Uuid::nil(),
            event,
        };
        let chunk = |text: &str| event(AgentEvent::AssistantResponseChunk(text.into()));
        let (width, height) = (60, 6);
        let mut draw = |t: &mut Transcript| {
            while let Ok(update) = updates.try_recv() {
                t.apply(update);
            }
            let area = Rect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            t.draw(&mut buffer, area, &full(), &theme);
            let rows: Vec<String> = (0..height)
                .map(|y| {
                    let row: String = (0..width).map(|x| buffer.symbol((x, y))).collect();
                    row.trim_end().to_string()
                })
                .collect();
            // The colours of the note's bar and text.
            let note = rows
                .iter()
                .position(|row| row.contains("Keep the old name."));
            let colours = note.map(|y| {
                let at = |x: usize| buffer.cell((x as u16, y as u16)).unwrap().fg();
                (at(0), at(MARGIN))
            });
            (rows, colours)
        };

        feed.event(&chunk("It turned out to be a kit f"), None);
        feed.note("Keep the old name.", Source::Terminal, 1, Vec::new());
        feed.event(&chunk("ix, so that went to the kit."), None);
        let (drawn, colours) = draw(&mut t);
        assert_eq!(
            drawn[..3],
            [
                "  It turned out to be a kit fix, so that went to the kit.",
                "",
                &format!("▎ Keep the old name.{}pending", " ".repeat(33)),
            ]
        );
        assert_eq!(colours, Some((theme.dim, theme.dim)));

        feed.event(
            &event(AgentEvent::ContextInjected {
                ids: vec!["note:1".into()],
                bytes: 100,
            }),
            None,
        );
        feed.event(&chunk("Renamed it back."), None);
        let (drawn, colours) = draw(&mut t);
        assert_eq!(
            drawn,
            [
                "  It turned out to be a kit fix, so that went to the kit.",
                "",
                "▎ Keep the old name.",
                "",
                "  Renamed it back.",
                "",
            ]
        );
        assert_eq!(colours, Some((theme.accent, theme.text)));

        // A note left waiting in the conversation the session went from
        // stays at the end of that one.
        let mut waiting = item(10, Kind::User, "Use tabs.");
        waiting.delivery = Some(Delivery::Note);
        waiting.pending = true;
        let mut t = Transcript::new();
        t.apply(Update::Item(item(9, Kind::Text, "Indenting.")));
        t.apply(Update::Item(waiting));
        t.apply(Update::Item(item(11, Kind::Text, "Still indenting.")));
        t.apply(Update::Item(item(
            12,
            Kind::Conversation,
            "New conversation",
        )));
        t.apply(Update::Item(item(13, Kind::Text, "Hello.")));
        let shown = rows(&mut t, &full(), 40, 9);
        let at = |text: &str| shown.iter().position(|row| row.contains(text));
        assert!(
            at("Still indenting.") < at("Use tabs.") && at("Use tabs.") < at("New conversation"),
            "{shown:?}"
        );
    }

    /// A long call with a note waiting below it keeps its own Quiet row once
    /// it ends, and the agent reading the note regroups nothing. The note
    /// keeps its row through both, and so does the live line under it.
    #[test]
    fn a_long_call_that_ended_above_a_note_keeps_its_row_once_the_note_is_read() {
        use crate::shell::SHELL_TOOL_NAME;
        use arko_agents::AgentEvent;
        let feed = crate::remote::Feed::new(MAIN_AGENT);
        let (snapshot, mut updates) = feed.subscribe();
        let mut t = Transcript::new();
        t.reset(snapshot);
        t.working = Some(0);
        let event = |event: AgentEvent| arko_workflows::WorkflowEvent {
            timestamp: chrono::Utc::now(),
            workflow_run_id: uuid::Uuid::nil(),
            agent_name: MAIN_AGENT.into(),
            agent_run_id: uuid::Uuid::nil(),
            event,
        };
        let call = |id: uuid::Uuid, command: &str| {
            event(AgentEvent::ToolCallFormatted {
                tool_call_id: id,
                tool_name: SHELL_TOOL_NAME.into(),
                parameters: [("command".to_string(), command.into())].into(),
            })
        };
        let result = |id: uuid::Uuid| {
            event(AgentEvent::ToolResult {
                tool_call_id: id,
                tool_name: SHELL_TOOL_NAME.into(),
                output: "exit code 0, 0.1 s\n(no output)".into(),
                receipt: None,
            })
        };
        let quiet = Filter::Main(View::Quiet);
        let mut draw = |t: &mut Transcript| {
            while let Ok(update) = updates.try_recv() {
                t.apply(update);
            }
            rows(t, &quiet, 60, 8)
        };
        let note_row = |shown: &[String]| {
            shown
                .iter()
                .position(|row| row.contains("Also run clippy."))
                .unwrap()
        };
        let live_row = |shown: &[String]| shown.iter().position(|row| after_spinner(row).is_some());
        let (rg, build) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        feed.event(&call(rg, "rg x"), None);
        feed.event(&result(rg), None);
        feed.event(&call(build, "cargo build"), None);
        feed.note("Also run clippy.", Source::Terminal, 1, Vec::new());
        let waits = draw(&mut t);
        let (at, live) = (note_row(&waits), live_row(&waits));
        assert!(live > Some(at), "{waits:?}");
        // The call ends below the row of rg, on a row of its own.
        feed.event(&result(build), None);
        let ended = draw(&mut t);
        assert_eq!(note_row(&ended), at, "{ended:?}");
        assert_eq!(live_row(&ended), live, "{ended:?}");
        assert_eq!(
            ended[..at].iter().filter(|row| !row.is_empty()).count(),
            2,
            "{ended:?}"
        );
        // Read, the note comes again by a new ID, and nothing above it
        // regroups or moves.
        feed.event(
            &event(AgentEvent::ContextInjected {
                ids: vec!["note:1".into()],
                bytes: 100,
            }),
            None,
        );
        let read = draw(&mut t);
        assert_eq!(note_row(&read), at, "{read:?}");
        assert_eq!(read[..at], ended[..at]);
        assert_eq!(live_row(&read), live, "{read:?}");
    }

    /// Claude Code's message about a request that failed mid-response shows
    /// once, as a line in the theme's warning colour (the terminal's yellow
    /// in the terminal theme), apart from the reply. The error that carries
    /// the same text adds no line.
    #[test]
    fn a_failed_requests_message_shows_once_in_the_warning_colour() {
        use crate::tui::theme::{Catalog, DEFAULT, Depth};
        use arko_agents::AgentEvent;
        let note = "API Error: Connection lost mid-response. The response above may be incomplete.";
        let event = |event: AgentEvent| arko_workflows::WorkflowEvent {
            timestamp: chrono::Utc::now(),
            workflow_run_id: uuid::Uuid::nil(),
            agent_name: MAIN_AGENT.into(),
            agent_run_id: uuid::Uuid::nil(),
            event,
        };
        for theme in [
            Catalog::load(None).theme(DEFAULT, Depth::Rgb),
            Theme::terminal(),
        ] {
            let feed = crate::remote::Feed::new(MAIN_AGENT);
            let (snapshot, mut updates) = feed.subscribe();
            let mut t = Transcript::new();
            t.reset(snapshot);
            feed.event(
                &event(AgentEvent::AssistantResponseChunk("The answer is".into())),
                None,
            );
            feed.event(
                &event(AgentEvent::ServiceWarning { text: note.into() }),
                None,
            );
            feed.event(
                &event(AgentEvent::ErrorEncountered {
                    error_message: note.into(),
                    requires_approval_to_retry: true,
                    tool_call_id: None,
                    error_kind: None,
                }),
                None,
            );
            while let Ok(update) = updates.try_recv() {
                t.apply(update);
            }
            let (width, height) = (100, 6);
            let area = Rect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            t.draw(&mut buffer, area, &full(), &theme);
            let rows: Vec<String> = (0..height)
                .map(|y| {
                    let row: String = (0..width).map(|x| buffer.symbol((x, y))).collect();
                    row.trim_end().to_string()
                })
                .collect();
            let warned: Vec<usize> = (0..rows.len())
                .filter(|y| rows[*y].contains(note))
                .collect();
            assert_eq!(warned.len(), 1, "{rows:?}");
            let y = warned[0];
            let x = rows[y].split(note).next().unwrap().chars().count() as u16;
            assert_eq!(
                buffer.cell((x, y as u16)).unwrap().fg(),
                theme.warning,
                "{rows:?}"
            );
            let reply = rows.iter().position(|row| row.trim() == "The answer is");
            let reply = reply.unwrap_or_else(|| panic!("the reply is alone in its row: {rows:?}"));
            assert_eq!(
                buffer.cell((2, reply as u16)).unwrap().fg(),
                theme.text,
                "{rows:?}"
            );
        }
    }

    /// Lines of work stack. A blank line follows anything open, and none
    /// comes above it, so the line the reader opened stays on its row of
    /// the screen with every line above it.
    #[test]
    fn an_open_item_has_a_blank_line_below_and_nothing_above_moves() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Go");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        let command = |id: u64, line: &str| {
            let mut call = item(id, Kind::Call, &format!("$ {line}"));
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Command,
                target: line.into(),
                alone: true,
                ..Act::default()
            });
            call
        };
        let mut thinking = item(3, Kind::Thinking, "First this.\nThen that.");
        thinking.turn = Some(1);
        let mut output = item(5, Kind::Result, "ok");
        output.content = Some(ContentKind::Plain);
        output.call = Some(4);
        output.turn = Some(1);
        for item in [
            command(2, "make"),
            thinking,
            command(4, "make test"),
            output,
        ] {
            t.apply(Update::Item(item));
        }
        let closed = [
            "▎ Go",
            "",
            "· Ran make",
            "  First this. …",
            "▸ Ran make test",
            "",
        ];
        assert_eq!(rows(&mut t, &quiet, 40, 6), closed);
        // The thinking opens on its row, with a blank line below it.
        t.toggle(3, 3, &quiet, &theme);
        assert_eq!(
            rows(&mut t, &quiet, 40, 7),
            [
                "▎ Go",
                "",
                "· Ran make",
                "  First this.",
                "  Then that.",
                "",
                "▸ Ran make test"
            ]
        );
        t.toggle(3, 3, &quiet, &theme);
        assert_eq!(rows(&mut t, &quiet, 40, 6), closed);
        // So does the row, on a screen it fits.
        t.toggle(4, 4, &quiet, &theme);
        assert_eq!(
            rows(&mut t, &quiet, 40, 7),
            [
                "▎ Go",
                "",
                "· Ran make",
                "  First this. …",
                "▾ Ran make test",
                "│ ok",
                ""
            ]
        );
    }

    /// What opens by itself grows downward, so its line and every line
    /// above it stay where they are. In the Full view a command stacks while
    /// it runs, and its output comes under it once it ends, with a blank
    /// line below. A thought shown whole grows under its first line as it
    /// streams.
    #[test]
    fn what_opens_by_itself_moves_nothing_above_it() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        t.set_open_thinking(true);
        t.working = Some(0);
        let filter = full();
        let call = |id: u64, kind: ActKind, text: &str| {
            let mut call = item(id, Kind::Call, text);
            call.status = Some(CallStatus::Running);
            call.act = Some(Act {
                kind,
                target: text.into(),
                ..Act::default()
            });
            call
        };
        let ended = |mut call: Item, outcome: &str| {
            call.status = Some(CallStatus::Ok);
            call.outcome = Some(outcome.into());
            call
        };
        t.apply(Update::Item(item(1, Kind::User, "Go")));
        let read = call(2, ActKind::Read, "read a.rs");
        t.apply(Update::Item(read.clone()));
        t.apply(Update::Change(ended(read, "3 lines")));
        // A command with nothing to show.
        let quiet = call(3, ActKind::Command, "$ true");
        t.apply(Update::Item(quiet.clone()));
        assert_eq!(
            rows(&mut t, &filter, 40, 20)[..4],
            ["▎ Go", "", "· read a.rs · ✓ 3 lines", "· $ true …"]
        );
        t.apply(Update::Change(ended(quiet, "exit 0")));
        assert_eq!(rows(&mut t, &filter, 40, 20)[3], "· $ true · ✓ exit 0");
        // A command with output.
        let make = call(4, ActKind::Command, "$ make");
        t.apply(Update::Item(make.clone()));
        let running = rows(&mut t, &filter, 40, 20);
        assert_eq!(running[3..5], ["· $ true · ✓ exit 0", "· $ make …"]);
        t.apply(Update::Change(ended(make, "exit 0")));
        let mut output = item(5, Kind::Result, "ok");
        output.content = Some(ContentKind::Plain);
        output.call = Some(4);
        t.apply(Update::Item(output));
        let done = rows(&mut t, &filter, 40, 20);
        assert_eq!(done[..4], running[..4]);
        assert_eq!(done[4..7], ["▾ $ make · ✓ exit 0", "│ ok", ""]);
        // A thought shown whole, after a call.
        let list = call(6, ActKind::List, "list src");
        t.apply(Update::Item(list.clone()));
        t.apply(Update::Change(ended(list, "2 entries")));
        t.apply(Update::Item(item(7, Kind::Thinking, "Plan.")));
        let streams = rows(&mut t, &filter, 40, 20);
        assert_eq!(streams[..7], done[..7], "{streams:?}");
        assert_eq!(streams[7], "· list src · ✓ 2 entries", "{streams:?}");
        assert_eq!(after_spinner(&streams[8]), Some(" Plan."), "{streams:?}");
        t.apply(Update::Append {
            id: 7,
            text: "\n\nThen more.".into(),
        });
        let grown = rows(&mut t, &filter, 40, 20);
        assert_eq!(grown[..8], streams[..8], "{grown:?}");
        assert_eq!(after_spinner(&grown[8]), Some(" Plan."), "{grown:?}");
        assert_eq!(grown[9..11], ["", "  Then more."], "{grown:?}");
        // One that ends on its line stacks, as it did while it streamed.
        let read = call(8, ActKind::Read, "read b.rs");
        t.apply(Update::Item(read.clone()));
        t.apply(Update::Change(ended(read, "1 line")));
        t.apply(Update::Item(item(9, Kind::Thinking, "Short.")));
        let live = rows(&mut t, &filter, 40, 20);
        assert_eq!(live[11..13], ["", "· read b.rs · ✓ 1 line"], "{live:?}");
        assert_eq!(after_spinner(&live[13]), Some(" Short."), "{live:?}");
        t.apply(Update::Item(call(10, ActKind::Read, "read c.rs")));
        let stacked = rows(&mut t, &filter, 40, 20);
        assert_eq!(stacked[..13], live[..13], "{stacked:?}");
        assert_eq!(
            stacked[13..15],
            ["  Short.", "· read c.rs …"],
            "{stacked:?}"
        );
    }

    /// Scrolled up, the screen stays put as items come, and the marker
    /// counts them. At the bottom again, it follows.
    #[test]
    fn nothing_moves_under_the_reader() {
        let mut t = Transcript::new();
        for id in 1..=20 {
            t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
        }
        let filter = full();
        // (The output has a blank row under it at the end.)
        let before = rows(&mut t, &filter, 30, 6);
        assert_eq!(before[4..], ["  line 20", ""]);
        t.scroll(-10);
        let scrolled = rows(&mut t, &filter, 30, 6);
        assert!(!t.following());
        for id in 21..=25 {
            t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
        }
        let after = rows(&mut t, &filter, 30, 6);
        assert_eq!(after[..5], scrolled[..5]);
        assert!(after[5].contains("5 new lines"), "{after:?}");
        // Streaming text into an item below doesn't move it either.
        t.apply(Update::Item(item(26, Kind::Text, "more")));
        t.apply(Update::Append {
            id: 26,
            text: " and more".into(),
        });
        assert_eq!(rows(&mut t, &filter, 30, 6)[..5], scrolled[..5]);
        // A narrower screen keeps about the same place.
        let narrow = rows(&mut t, &filter, 20, 6);
        assert_eq!(narrow[0].trim(), scrolled[0].trim());
        t.scroll(1000);
        let bottom = rows(&mut t, &filter, 30, 6);
        assert!(t.following());
        assert!(bottom[4].contains("more and more"), "{bottom:?}");
    }

    /// A selection copies what the screen shows as it is written, without
    /// the margins, the code's gutter and the output's prefix, and with a
    /// line the screen wrapped joined again.
    #[test]
    fn a_selection_copies_clean_text() {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(
            1,
            Kind::Reply,
            "A long line that the screen wraps into two\n\n```\nfn main() {}\n```",
        )));
        let mut call = item(2, Kind::Call, "$ ls");
        call.status = Some(CallStatus::Ok);
        call.outcome = Some("2 files".into());
        call.act = Some(crate::remote::Act {
            kind: ActKind::Command,
            ..Default::default()
        });
        t.apply(Update::Item(call));
        let mut result = item(3, Kind::Result, "a.rs\nb.rs");
        result.content = Some(ContentKind::Plain);
        result.call = Some(2);
        t.apply(Update::Item(result));
        let filter = full();
        let screen = rows(&mut t, &filter, 30, 12);
        assert_eq!(screen[0], "  A long line that the screen");
        assert_eq!(screen[1], "  wraps into two");
        let (from, to) = (t.point_at(0, 0).unwrap(), t.point_at(29, 11).unwrap());
        t.select(from, to, &filter);
        assert_eq!(
            t.selected_text(&filter, &Theme::terminal()).unwrap(),
            "A long line that the screen wraps into two\n\nfn main() {}\n\n$ ls · ✓ 2 files\na.rs\nb.rs"
        );
        // Part of a line, from its column to the other's.
        let (from, to) = (t.point_at(4, 0).unwrap(), t.point_at(12, 0).unwrap());
        t.select(from, to, &filter);
        assert_eq!(
            t.selected_text(&filter, &Theme::terminal()).unwrap(),
            "long line"
        );
        // It is highlighted, from its first cell to its last.
        let area = Rect::new(0, 0, 30, 12);
        let mut buffer = Buffer::empty(area);
        t.draw(&mut buffer, area, &filter, &Theme::terminal());
        let reversed = |x: u16| {
            buffer
                .cell((x, 0))
                .unwrap()
                .modifier()
                .contains(Modifier::REVERSED)
        };
        assert!(!reversed(3) && reversed(4) && reversed(12) && !reversed(13));
        // Text added to an item keeps it, and so does another width, which
        // wraps its lines otherwise.
        t.apply(Update::Append {
            id: 1,
            text: " more".into(),
        });
        assert!(t.selection.is_some());
        let narrow = rows(&mut t, &filter, 26, 12);
        assert_eq!(narrow[0], "  A long line that the", "{narrow:?}");
        assert_eq!(
            t.selected_text(&filter, &Theme::terminal()).as_deref(),
            Some("long line")
        );
    }

    /// A line's text ends at its last character before its tail, whether
    /// the tail is blank, a mark or a tag, after wide characters too.
    #[test]
    fn a_lines_text_ends_before_its_tail() {
        for tail in ["     ", " ✗", "  \u{254f}", "  [tag]"] {
            for text in ["a界", "a界  "] {
                let mut line = Wrapped::line(vec![Span::raw(text), Span::raw(tail)]);
                line.tail = text_width(tail);
                let all = ((0, 0, 0), (0, 0, 100));
                assert_eq!(text_end(&line), 3, "{text:?} {tail:?}");
                assert_eq!(selected_columns(all, (0, 0), &line), Some((0, 3)));
                assert_eq!(copied([((0, 0), &line)], all).as_deref(), Some("a界"));
            }
        }
    }

    /// A drag over all of a code run's code, its preview and opened whole,
    /// lights every cell of its text and none of the surface after it, and
    /// copies the code as it runs, though each row is drawn to the
    /// surface's edge. One over a diff's lines on their tints does the
    /// same.
    #[cfg(feature = "remote")]
    #[test]
    fn a_drag_over_code_or_a_diff_lights_and_copies_all_of_it() {
        use crate::tui::theme::{Catalog, Depth};
        let dark = Catalog::load(None).theme("macOS Classic Dark", Depth::Rgb);
        let filter = full();
        let (width, height) = (120u16, 200u16);
        let area = Rect::new(0, 0, width, height);
        let (feed, runs) = crate::remote::code_runs::feed();
        let shown = crate::code_mode::shown(&runs[0].code);
        let code: Vec<&str> = shown.text.lines().collect();
        let diff = [
            " 1\tfn a() {}",
            "-2\tlet y = 1;",
            "+2\tlet y = 2;",
            " 3\tx(y);",
        ];
        for theme in [&dark, &Theme::terminal()] {
            let lit = |buffer: &Buffer, x: u16, y: usize| {
                let cell = buffer.cell((x, y as u16)).unwrap();
                if theme.is_terminal() {
                    cell.modifier().contains(Modifier::REVERSED)
                } else {
                    cell.bg() == theme.selection
                }
            };
            let row = |buffer: &Buffer, y: usize| -> String {
                (0..width)
                    .map(|x| buffer.symbol((x, y as u16)).to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            };
            // Drags `t` from the start of the row that shows `lines[0]` to
            // the end of the one that shows the last, whose text starts
            // `start` columns in, and checks what it lights and copies.
            let check = |t: &mut Transcript, lines: &[&str], start: usize, case: &str| {
                let mut buffer = Buffer::empty(area);
                t.draw(&mut buffer, area, &filter, theme);
                let first = (0..height as usize)
                    .find(|y| row(&buffer, *y).ends_with(lines[0]))
                    .unwrap_or_else(|| panic!("{case}"));
                let last = first + lines.len() - 1;
                assert!(
                    row(&buffer, last).ends_with(lines[lines.len() - 1]),
                    "{case}"
                );
                let (from, to) = (
                    t.point_at(0, first as u16).unwrap(),
                    t.point_at(width - 1, last as u16).unwrap(),
                );
                t.select(from, to, &filter);
                assert_eq!(
                    t.selected_text(&filter, theme).as_deref(),
                    Some(lines.join("\n").as_str()),
                    "{case}"
                );
                let mut buffer = Buffer::empty(area);
                t.draw(&mut buffer, area, &filter, theme);
                for (y, line) in (first..=last).zip(lines) {
                    let end = start + text_width(line.trim_end());
                    for x in 0..width {
                        let text = (start..end).contains(&usize::from(x));
                        assert_eq!(lit(&buffer, x, y), text, "{case} {line:?} at {x}");
                    }
                }
                t.selection = None;
            };
            let mut t = Transcript::new();
            t.reset(feed.subscribe().0);
            let preview = &code[..content::PREVIEW_LINES];
            // (After the rail and the column before the code.)
            check(
                &mut t,
                preview,
                MARGIN + 1,
                &format!("{} preview", theme.name),
            );
            let call = t
                .entries
                .iter()
                .find(|entry| {
                    entry
                        .item
                        .act
                        .as_ref()
                        .is_some_and(|act| act.kind == ActKind::Code)
                })
                .map(|entry| entry.item.id)
                .unwrap();
            let mut buffer = Buffer::empty(area);
            t.draw(&mut buffer, area, &filter, theme);
            let door = glyphs::render("… 4 more lines").into_owned();
            let door = (0..height as usize)
                .find(|y| row(&buffer, *y).ends_with(&door))
                .unwrap();
            t.toggle(call + 1, door as u16, &filter, theme);
            check(&mut t, &code, MARGIN + 1, &format!("{} whole", theme.name));
            let mut t = Transcript::new();
            let mut edit = item(1, Kind::Call, "edit src/a.rs");
            edit.status = Some(CallStatus::Ok);
            edit.act = Some(crate::remote::Act {
                kind: ActKind::Edit,
                ..Default::default()
            });
            t.apply(Update::Item(edit));
            let mut result = item(2, Kind::Result, &diff.join("\n"));
            result.content = Some(ContentKind::Diff);
            result.language = Some("rs".into());
            result.call = Some(1);
            t.apply(Update::Item(result));
            t.open_for_renderings(View::Full);
            let lines = diff.map(|line| line.split_once('\t').unwrap().1);
            // (After the rail and the numbers' column.)
            check(&mut t, &lines, MARGIN + 4, &format!("{} diff", theme.name));
        }
    }

    /// The banner is a box that fits the screen, with a blank line above it
    /// and the same margin on both sides, its long path cut in the middle,
    /// its notes under a rule. A copy takes the values and notes, not the
    /// box or the labels.
    #[test]
    fn the_banner_is_a_box_whose_copy_is_its_values() {
        let mut t = Transcript::new();
        t.banner = Some(Banner {
            model: "Claude Opus 5.5 (xhigh)".into(),
            workers: "parallel workers".into(),
            workspace: format!("/home/someone/{}/project", "deep/".repeat(20)),
            session: "20261014-101010-abcd".into(),
            project: Some("AGENTS.md".into()),
            tools: vec!["1 skill".into()],
            model_note: None,
            notes: vec![("Outside access is on.".into(), Some(Level::Warn))],
        });
        let filter = full();
        let screen = rows(&mut t, &filter, 80, 14);
        assert_eq!(screen[0].trim(), "");
        assert_eq!(screen[1], format!("  ┌ Arko {}┐", "─".repeat(68)));
        assert_eq!(
            screen[2],
            format!("  │ Model      Claude Opus 5.5 (xhigh){} │", " ".repeat(38))
        );
        assert!(
            screen[4].starts_with("  │ Workspace  /home/someone/deep/"),
            "{screen:?}"
        );
        assert!(screen[4].contains("…") && screen[4].ends_with("/project │"));
        // Two columns of margin on the right, as on the left.
        assert!(screen.iter().all(|row| text_width(row) <= 78));
        assert_eq!(screen[8], format!("  ├{}┤", "─".repeat(74)));
        assert!(screen[9].starts_with("  │ Outside access is on."));
        assert_eq!(screen[10], format!("  └{}┘", "─".repeat(74)));
        let (from, to) = (t.point_at(0, 0).unwrap(), t.point_at(79, 10).unwrap());
        t.select(from, to, &filter);
        let copied = t.selected_text(&filter, &Theme::terminal()).unwrap();
        // (The path whole, as it is, not as the screen shortens it.)
        let path = format!("/home/someone/{}/project", "deep/".repeat(20));
        assert!(
            copied.starts_with(&format!(
                "Claude Opus 5.5 (xhigh)\nparallel workers\n{path}\n"
            )),
            "{copied}"
        );
        assert!(
            copied.ends_with("20261014-101010-abcd\nAGENTS.md\n1 skill\nOutside access is on."),
            "{copied}"
        );
        assert!(!copied.contains('│') && !copied.contains("Model"));
    }

    /// While a drag holds the view, output that comes doesn't move the
    /// text under the mouse, even at the bottom.
    #[test]
    fn a_drag_holds_the_text_still() {
        let mut t = Transcript::new();
        for id in 1..=5 {
            t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
        }
        let filter = full();
        let before = rows(&mut t, &filter, 20, 4);
        t.hold();
        t.apply(Update::Item(item(6, Kind::Output, "line 6")));
        let held = rows(&mut t, &filter, 20, 4);
        assert_eq!(held[..3], before[..3]);
        t.release(Release::Drag);
        t.follow();
        // (The output has a blank row under it at the end.)
        assert_eq!(rows(&mut t, &filter, 20, 4)[2..], ["  line 6", ""]);
    }

    /// A drag whose release never came (the terminal lost it) doesn't stop
    /// End from following the bottom.
    #[test]
    fn end_follows_again_after_a_drag_whose_release_never_came() {
        let mut t = Transcript::new();
        for id in 1..=5 {
            t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
        }
        let filter = full();
        rows(&mut t, &filter, 20, 4);
        t.hold();
        t.follow();
        rows(&mut t, &filter, 20, 4);
        t.apply(Update::Item(item(6, Kind::Output, "line 6")));
        assert_eq!(rows(&mut t, &filter, 20, 4)[2], "  line 6");
        assert!(t.following());
    }

    /// Another width wraps only the blocks the screen shows, not every one
    /// kept, and what it wraps otherwise isn't counted as new.
    #[test]
    fn another_width_wraps_only_what_shows() {
        let mut t = Transcript::new();
        for id in 1..=KEPT as u64 {
            let text = format!("Reply {id}, which says enough to wrap at a narrower width.");
            t.apply(Update::Item(item(id, Kind::Reply, &text)));
        }
        let filter = full();
        rows(&mut t, &filter, 100, 40);
        t.scroll(-300);
        let wide = rows(&mut t, &filter, 100, 40);
        assert!(wide[39].contains("end"), "{:?}", wide[39]);
        let narrow = rows(&mut t, &filter, 50, 40);
        let wrapped = t
            .entries
            .iter()
            .filter(|entry| entry.cache.as_ref().is_some_and(|cache| cache.width == 50))
            .count();
        assert!(wrapped <= 40, "{wrapped} wrapped");
        assert!(narrow[39].contains("end"), "{:?}", narrow[39]);
        assert_eq!(narrow[0].split(',').next(), wide[0].split(',').next());
    }

    /// Old items leaving the history don't shift the screen.
    #[test]
    fn trimming_keeps_the_place() {
        let mut t = Transcript::new();
        for id in 1..=KEPT as u64 {
            t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
        }
        rows(&mut t, &full(), 30, 5);
        t.scroll(-50);
        let before = rows(&mut t, &full(), 30, 5);
        for id in KEPT as u64 + 1..=KEPT as u64 + 10 {
            t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
        }
        assert_eq!(rows(&mut t, &full(), 30, 5)[..4], before[..4]);
    }

    /// The views filter and group the same items.
    #[test]
    fn views_are_filters_over_the_items() {
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Fix it");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        for (id, text) in [(2, "read a.rs"), (3, "edit a.rs")] {
            let mut call = item(id, Kind::Call, text);
            call.turn = Some(1);
            call.status = Some(if id == 3 {
                CallStatus::Failed
            } else {
                CallStatus::Ok
            });
            t.apply(Update::Item(call));
        }
        let mut line = item(4, Kind::WorkerLine, "Test it");
        line.worker = Some("r1".into());
        line.turn = Some(1);
        t.apply(Update::Item(line));
        let mut worker_call = item(5, Kind::Call, "cargo test").agent("r1");
        worker_call.status = Some(CallStatus::Running);
        t.apply(Update::Item(worker_call));
        t.apply(Update::Item(
            item(6, Kind::Text, "Thinking about it").agent("r1"),
        ));
        t.apply(Update::Worker(WorkerSummary {
            title: "Test it".into(),
            state: WorkerState::Running,
            tool_calls: 1,
            last: Some("cargo test".into()),
            ..WorkerSummary::new("r1")
        }));
        let mut reply = item(7, Kind::Reply, "Done.");
        reply.turn = Some(1);
        t.apply(Update::Item(reply));

        // (A worker's calls are in its own view.)
        let full = rows(&mut t, &Filter::Main(View::Full), 60, 8);
        assert!(
            !full.iter().any(|r| r.contains("r1 cargo test")),
            "{full:?}"
        );
        assert!(!full.iter().any(|r| r.contains("Thinking about it")));
        let quiet = rows(&mut t, &Filter::Main(View::Quiet), 60, 8);
        assert!(quiet.iter().any(|r| r.contains("read a.rs")));
        assert!(!quiet.iter().any(|r| r.contains("r1 cargo test")));
        assert!(
            quiet
                .iter()
                .any(|r| r.contains("r1 Test it · running · 1 tool call")),
            "{quiet:?}"
        );
        let messages = rows(&mut t, &Filter::Main(View::Messages), 60, 8);
        assert!(
            messages
                .iter()
                .any(|r| r.contains("▸ 2 tool calls · 1 failed")),
            "{messages:?}"
        );
        assert!(!messages.iter().any(|r| r.contains("read a.rs")));
        let worker = rows(&mut t, &Filter::Worker("r1".into(), View::Full), 60, 8);
        assert!(worker[0].contains("r1 Test it · running"), "{worker:?}");
        assert!(worker.iter().any(|r| r.contains("Thinking about it")));
        assert!(!worker.iter().any(|r| r.contains("Fix it")));
        // Its own view doesn't name it on its calls.
        assert!(
            worker.iter().any(|r| r.starts_with("· cargo test")),
            "{worker:?}"
        );
        // A turn of text and notices only has no counter.
        let mut text = item(8, Kind::Text, "Thinking.");
        text.turn = Some(2);
        t.apply(Update::Item(text));
        let mut notice = item(9, Kind::Notice, "news");
        notice.level = Some(Level::Info);
        notice.turn = Some(2);
        t.apply(Update::Item(notice));
        let messages = rows(&mut t, &Filter::Main(View::Messages), 60, 12);
        assert!(
            !messages.iter().any(|r| r.contains("0 tool calls")),
            "{messages:?}"
        );
        // The agent's text stays, as on the web page.
        assert!(messages.iter().any(|r| r.contains("Thinking.")));
        assert_eq!(t.item(1).unwrap().agent, MAIN_AGENT);
    }

    /// The Quiet view's rows follow from the items alone, so switching to
    /// Full and back while a command runs, and after it ended, shows the
    /// rows a reader who stayed in Quiet saw. A command that runs has a row
    /// of its own, which goes into the row before it once it ends.
    #[test]
    fn quiet_rows_survive_a_view_switch() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        let call = |id: u64, kind: ActKind, target: &str, status| {
            let mut call = item(id, Kind::Call, target);
            call.turn = Some(1);
            call.status = Some(status);
            call.act = Some(Act {
                kind,
                target: target.into(),
                ..Act::default()
            });
            call
        };
        t.apply(Update::Item(call(
            1,
            ActKind::Command,
            "rg x",
            CallStatus::Ok,
        )));
        t.apply(Update::Item(call(
            2,
            ActKind::Command,
            "cargo build",
            CallStatus::Running,
        )));
        t.apply(Update::Item(call(3, ActKind::Read, "a.rs", CallStatus::Ok)));
        let quiet = Filter::Main(View::Quiet);
        let before = rows(&mut t, &quiet, 50, 4);
        assert_eq!(
            before[..3],
            ["· Ran rg x", "· Running cargo build …", "· Read a.rs"]
        );
        rows(&mut t, &Filter::Main(View::Full), 50, 4);
        assert_eq!(rows(&mut t, &quiet, 50, 4), before);
        // It ends, and joins the row before it.
        t.apply(Update::Change(call(
            2,
            ActKind::Command,
            "cargo build",
            CallStatus::Ok,
        )));
        let after = rows(&mut t, &quiet, 50, 4);
        assert_eq!(after[..2], ["▸ Ran 2 commands (rg, cargo)", "· Read a.rs"]);
        let count = |rows: &[String]| rows.iter().filter(|row| !row.is_empty()).count();
        assert_eq!(count(&before), count(&after) + 1);
        rows(&mut t, &Filter::Main(View::Full), 50, 4);
        assert_eq!(rows(&mut t, &quiet, 50, 4), after);
    }

    /// The Messages view counts calls, so while one of the agent's runs,
    /// its line at the end says what the call does, where "Working…" goes.
    #[test]
    fn messages_say_what_a_running_call_does() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        t.working = Some(0);
        let mut user = item(1, Kind::User, "Wait for it");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        let mut wait = item(2, Kind::Call, "waiting for r91");
        wait.turn = Some(1);
        wait.status = Some(CallStatus::Running);
        wait.act = Some(Act {
            kind: ActKind::Wait,
            target: "r91".into(),
            ..Act::default()
        });
        t.apply(Update::Item(wait.clone()));
        let messages = Filter::Main(View::Messages);
        let shown = rows(&mut t, &messages, 50, 8);
        assert_eq!(
            shown
                .iter()
                .filter(|row| row.contains("Waiting for r91…"))
                .count(),
            1,
            "{shown:?}"
        );
        assert!(
            !shown.iter().any(|row| row.contains("Working…")),
            "{shown:?}"
        );
        // Full shows the call itself, and no line at the end.
        let full = rows(&mut t, &Filter::Main(View::Full), 50, 8);
        assert!(
            !full.iter().any(|row| row.contains("Waiting for r91…")),
            "{full:?}"
        );
        // Once it ended, the agent waits on its model again.
        wait.status = Some(CallStatus::Ok);
        t.apply(Update::Change(wait));
        let shown = rows(&mut t, &messages, 50, 8);
        assert!(
            shown.iter().any(|row| row.contains("Working…")),
            "{shown:?}"
        );
        assert!(
            !shown.iter().any(|row| row.contains("Waiting for")),
            "{shown:?}"
        );
    }

    /// A call that runs is the live line on its row. Once rows come after it
    /// (a notice, its lead's message), the line at the end says what it
    /// does, as the page's does, and "Working…" once it ended.
    #[test]
    fn the_line_at_the_end_says_what_a_running_call_does_once_rows_come_after_it() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        t.working = Some(0);
        let mut user = item(1, Kind::User, "Run the tests");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        let mut call = item(2, Kind::Call, "$ cargo test");
        call.turn = Some(1);
        call.status = Some(CallStatus::Running);
        call.act = Some(Act {
            kind: ActKind::Command,
            target: "cargo test".into(),
            ..Act::default()
        });
        t.apply(Update::Item(call.clone()));
        let says =
            |shown: &[String], words: &str| shown.iter().filter(|row| row.contains(words)).count();
        for view in [View::Quiet, View::Full] {
            let shown = rows(&mut t, &Filter::Main(view), 50, 8);
            assert_eq!(
                says(&shown, "Working…") + says(&shown, "Running cargo test…"),
                0,
                "{view:?} {shown:?}"
            );
        }
        // (A row after it makes it stand, as the feed marks it.)
        call.stood = true;
        t.apply(Update::Change(call.clone()));
        let mut notice = item(3, Kind::Notice, "r1 reported");
        notice.turn = Some(1);
        t.apply(Update::Item(notice));
        for view in [View::Quiet, View::Full] {
            let shown = rows(&mut t, &Filter::Main(view), 50, 8);
            let last = shown
                .iter()
                .rposition(|row| !row.trim().is_empty())
                .unwrap();
            assert!(
                shown[last].contains("Running cargo test…"),
                "{view:?} {shown:?}"
            );
        }
        // Its lead's message after it, which the agent's latest item is.
        t.apply(Update::Remove { id: 3 });
        let mut message = item(4, Kind::Message, "Also the docs.");
        message.turn = Some(1);
        message.from = Some("r1".into());
        t.apply(Update::Item(message));
        let shown = rows(&mut t, &Filter::Main(View::Quiet), 50, 8);
        let last = shown
            .iter()
            .rposition(|row| !row.trim().is_empty())
            .unwrap();
        assert!(shown[last].contains("Running cargo test…"), "{shown:?}");
        call.status = Some(CallStatus::Ok);
        t.apply(Update::Change(call));
        let shown = rows(&mut t, &Filter::Main(View::Quiet), 50, 8);
        assert_eq!(says(&shown, "Working…"), 1, "{shown:?}");
        assert_eq!(says(&shown, "Running cargo test…"), 0, "{shown:?}");
    }

    /// A long command that runs, open in Full at 40 columns, shows its
    /// detail, the whole command, once, and not its line's words again above
    /// it, as the page does.
    #[test]
    fn a_long_command_shows_its_whole_line_once() {
        use crate::remote::{Act, ActKind};
        let command =
            "cd /home/ada/proj && git push -u origin release-1.4 2>&1 | tail -3; echo pushed-ok";
        let mut t = Transcript::new();
        t.working = Some(0);
        let mut call = item(1, Kind::Call, &format!("$ {command}"));
        call.turn = Some(1);
        call.status = Some(CallStatus::Running);
        call.detail = Some(command.into());
        call.act = Some(Act {
            kind: ActKind::Command,
            target: command.into(),
            detail: command.into(),
            ..Act::default()
        });
        t.apply(Update::Item(call));
        let shown = rows(&mut t, &full(), 40, 20);
        assert!(shown[0].contains("$ cd /home/ada"), "{shown:?}");
        let ends = shown.iter().filter(|row| row.contains("pushed-ok")).count();
        assert_eq!(ends, 1, "{shown:?}");
    }

    /// An open Quiet row draws again when an item it shows changes, such
    /// as a read of the file it edits, which runs with it.
    #[test]
    fn an_open_quiet_row_follows_its_items() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        let call = |id: u64, text: &str, kind: ActKind, status: CallStatus| {
            let mut call = item(id, Kind::Call, text);
            call.turn = Some(1);
            call.status = Some(status);
            call.act = Some(Act {
                kind,
                target: "a.rs".into(),
                ..Act::default()
            });
            call
        };
        t.apply(Update::Item(call(
            2,
            "edit a.rs",
            ActKind::Edit,
            CallStatus::Ok,
        )));
        t.apply(Update::Item(call(
            3,
            "read a.rs",
            ActKind::Read,
            CallStatus::Running,
        )));
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        rows(&mut t, &quiet, 50, 4);
        t.toggle(2, 0, &quiet, &theme);
        let shown = rows(&mut t, &quiet, 50, 4);
        assert_eq!(
            shown[..3],
            [
                // (The row's line says it runs.)
                "▾ Read a.rs and made 1 edit …",
                "│ · edit a.rs · ✓",
                "│ · read a.rs"
            ],
            "{shown:?}"
        );
        let mut read = call(3, "read a.rs", ActKind::Read, CallStatus::Ok);
        read.outcome = Some("12 lines".into());
        t.apply(Update::Change(read));
        let shown = rows(&mut t, &quiet, 50, 4);
        assert_eq!(
            shown[..4],
            [
                "▾ Read a.rs and made 1 edit",
                "│ · edit a.rs · ✓",
                "│ · read a.rs · ✓ 12 lines",
                ""
            ],
            "{shown:?}"
        );
    }

    /// A read's code shows in the theme's syntax colours, and a diff's added
    /// line on the success tint to its end, its code in those colours too.
    /// The terminal's own colours show code in the text's colour.
    #[cfg(feature = "remote")]
    #[test]
    fn a_contents_code_shows_in_the_themes_colours() {
        use crate::remote::protocol::HIGHLIGHT_NAMES;
        use crate::tui::theme::{Catalog, Depth};
        let theme = Catalog::load(None).theme("macOS Classic Dark", Depth::Rgb);
        let keyword = HIGHLIGHT_NAMES
            .iter()
            .position(|name| *name == "keyword")
            .unwrap();
        let keyword = theme.syntax(keyword, None).unwrap().fg;
        let mut read = item(2, Kind::Result, "1\tfn main() {}\n2\tlet x = 1;");
        read.content = Some(ContentKind::Lines);
        read.language = Some("rs".into());
        let lines = content_lines(&read, &theme, 40, false);
        let word = |line: &Wrapped, word: &str| {
            line.spans
                .iter()
                .find(|span| span.content == word)
                .unwrap_or_else(|| panic!("{word}: {:?}", line.spans))
                .style
        };
        assert_eq!(word(&lines[0], "fn").fg, keyword);
        assert_eq!(word(&lines[1], "let").fg, keyword);
        let mut diff = item(3, Kind::Result, " 1\tfn a() {}\n+2\tlet y = 2;");
        diff.content = Some(ContentKind::Diff);
        diff.language = Some("rs".into());
        let lines = content_lines(&diff, &theme, 40, false);
        let tint = theme.tint(Tint::Added).unwrap().bg;
        assert!(tint.is_some());
        assert!(
            lines[1].spans.iter().all(|span| span.style.bg == tint),
            "{:?}",
            lines[1].spans
        );
        assert_eq!(spans_width(&lines[1].spans), 40);
        assert!(
            word(&lines[1], "let")
                .fg
                .is_some_and(|fg| Some(fg) != theme.text().fg)
        );
        assert_eq!(
            lines[0]
                .spans
                .iter()
                .find(|span| span.content == "fn")
                .unwrap()
                .style
                .bg,
            None
        );
        let plain = content_lines(&read, &Theme::terminal(), 40, false);
        assert_eq!(
            word(&plain[0], "fn main() {}").fg,
            Theme::terminal().text().fg
        );
    }

    /// A code run's code sits on the editor surface between half rows of its
    /// colour, ▄ above and ▀ below, across the columns the surface takes,
    /// behind the same rail, and the door to the rest comes below them. They
    /// aren't text, so a drag from one to the other copies the code and
    /// highlights none of their cells, a click on one opens nothing, and the
    /// keyboard on the block is on its first line of code. The terminal's
    /// own colours and ASCII symbols have none.
    #[test]
    fn a_code_runs_surface_has_half_row_edges() {
        use crate::glyphs::Symbols;
        use crate::glyphs::tests::choose_symbols;
        use crate::tui::theme::{Catalog, Depth};
        let dark = Catalog::load(None).theme("macOS Classic Dark", Depth::Rgb);
        let (feed, runs) = crate::remote::code_runs::feed();
        let code: Vec<&str> = runs[0].code.lines().collect();
        let preview = code[..content::PREVIEW_LINES].join("\n");
        let filter = full();
        let (width, height) = (100u16, 90u16);
        let area = Rect::new(0, 0, width, height);
        for (theme, symbols, edged) in [
            (&dark, Symbols::Full, true),
            (&dark, Symbols::Basic, true),
            (&dark, Symbols::Ascii, false),
            (&Theme::terminal(), Symbols::Full, false),
        ] {
            let case = format!("{} {symbols:?}", theme.name);
            let _symbols = choose_symbols(symbols);
            let mut t = Transcript::new();
            t.reset(feed.subscribe().0);
            let mut buffer = Buffer::empty(area);
            t.draw(&mut buffer, area, &filter, theme);
            let row = |buffer: &Buffer, y: usize| -> String {
                (0..width)
                    .map(|x| buffer.symbol((x, y as u16)).to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            };
            let rail = glyphs::render("│ ").into_owned();
            let first = (0..height as usize)
                .find(|y| row(&buffer, *y) == format!("{rail} {}", code[0]))
                .unwrap_or_else(|| panic!("{case}"));
            let last = first + content::PREVIEW_LINES - 1;
            let door = format!("{rail}{}", glyphs::render("… 4 more lines"));
            if !edged {
                assert!(!row(&buffer, first - 1).contains('▄'), "{case}");
                assert_eq!(row(&buffer, last + 1), door, "{case}");
                continue;
            }
            let (above, below) = (first - 1, last + 1);
            let inner = usize::from(width) - MARGIN;
            assert_eq!(
                row(&buffer, above),
                format!("{rail}{}", "▄".repeat(inner)),
                "{case}"
            );
            assert_eq!(
                row(&buffer, below),
                format!("{rail}{}", "▀".repeat(inner)),
                "{case}"
            );
            assert_eq!(row(&buffer, below + 1), door, "{case}");
            // In the surface's colour on the background, where the code's
            // surface starts and to the same end, the rail as it is.
            for y in [above, below] {
                for x in MARGIN as u16..width {
                    let cell = buffer.cell((x, y as u16)).unwrap();
                    assert_eq!((cell.fg(), cell.bg()), (theme.surface, theme.background));
                }
                let rail = buffer.cell((0, y as u16)).unwrap().style();
                assert_eq!(rail, buffer.cell((0, first as u16)).unwrap().style());
            }
            // A click on an edge opens nothing, and a drag from one to the
            // other copies the code and leaves the edges as they were.
            assert_eq!(t.fold_at(10, above as u16, &filter, theme), None, "{case}");
            assert_eq!(t.fold_at(10, below as u16, &filter, theme), None, "{case}");
            let (from, to) = (
                t.point_at(10, above as u16).unwrap(),
                t.point_at(10, below as u16).unwrap(),
            );
            t.select(from, to, &filter);
            assert_eq!(t.selected_text(&filter, theme).unwrap(), preview, "{case}");
            let mut buffer = Buffer::empty(area);
            t.draw(&mut buffer, area, &filter, theme);
            let highlighted =
                |x: u16, y: usize| buffer.cell((x, y as u16)).unwrap().bg() == theme.selection;
            assert!(
                (0..width).all(|x| !highlighted(x, above) && !highlighted(x, below)),
                "{case}"
            );
            assert!(highlighted(3, first) && highlighted(3, last), "{case}");
            // The keyboard on the block is on its first line of code.
            let code = t
                .entries
                .iter()
                .find(|entry| entry.item.content == Some(ContentKind::Code))
                .map(|entry| entry.item.id)
                .unwrap();
            t.selection = None;
            t.focus = Some(Target::Block(code));
            let mut buffer = Buffer::empty(area);
            t.draw(&mut buffer, area, &filter, theme);
            let highlighted =
                |x: u16, y: usize| buffer.cell((x, y as u16)).unwrap().bg() == theme.selection;
            assert!((0..width).all(|x| !highlighted(x, above)), "{case}");
            assert!((0..width).all(|x| highlighted(x, first)), "{case}");
        }
    }

    /// The edges show wherever the surface does, and nowhere it shows in
    /// the background's colour, as in the terminal's own colours and in
    /// some themes in xterm's 256, so no edge is a blank row.
    #[test]
    fn the_edges_show_only_where_the_surface_does() {
        use crate::tui::theme::{Catalog, Depth};
        let catalog = Catalog::load(None);
        let mut blank = 0;
        for (_, name) in catalog.names() {
            for depth in [Depth::Rgb, Depth::Ansi256] {
                let theme = catalog.theme(&name, depth);
                let shows = theme.surface != theme.background;
                blank += usize::from(!shows);
                assert_eq!(
                    surface_edges(&theme, 38).is_some(),
                    shows,
                    "{name} {depth:?}"
                );
            }
        }
        assert!(blank > 2, "{blank}");
    }

    /// The keyboard comes in on a code block whose top edge has just gone
    /// above the screen while its code shows, as the line it highlights is
    /// the one it looks for.
    #[test]
    fn the_keyboard_comes_in_on_code_whose_top_edge_is_above_the_screen() {
        use crate::tui::theme::{Catalog, Depth};
        let theme = Catalog::load(None).theme("macOS Classic Dark", Depth::Rgb);
        let (feed, _) = crate::remote::code_runs::feed();
        let filter = full();
        let mut t = Transcript::new();
        t.reset(feed.subscribe().0);
        let code = t
            .entries
            .iter()
            .find(|entry| entry.item.content == Some(ContentKind::Code))
            .unwrap()
            .item
            .id;
        let area = Rect::new(0, 0, 100, 10);
        let mut buffer = Buffer::empty(area);
        t.draw(&mut buffer, area, &filter, &theme);
        let blocks = t.blocks(&filter, &theme, 100);
        let block = blocks.iter().find(|block| block.key == code).unwrap();
        let line = t
            .target_line(Target::Block(code), block, &theme, 100, false)
            .unwrap();
        // The block's first line of code on the top row, its edge above it.
        let (item, _) = t.laid.slots[&code];
        t.view.feed_mut().place(item, line as u32, 0);
        t.choice = Choice::Read;
        let mut buffer = Buffer::empty(area);
        t.draw(&mut buffer, area, &filter, &theme);
        let top = t.drawn.rows[0].unwrap();
        assert_eq!((top.key, top.line), (code, line));
        let keys = t.openable(&filter, &theme);
        assert_ne!(keys.last(), Some(&Target::Block(code)), "{keys:?}");
        assert!(t.move_focus(0, &filter, &theme));
        assert_eq!(t.focus, Some(Target::Block(code)));
    }

    /// Messages, once a turn and its run open, and a worker's own view draw
    /// the edges too, and a click on one opens nothing.
    #[test]
    fn messages_and_a_workers_view_draw_the_edges() {
        use crate::tui::theme::{Catalog, Depth};
        let theme = Catalog::load(None).theme("macOS Classic Light", Depth::Rgb);
        let (feed, _) = crate::remote::code_runs::feed();
        let area = Rect::new(0, 0, 40, 120);
        for filter in [
            Filter::Main(View::Messages),
            Filter::Worker("r1".into(), View::Full),
        ] {
            let mut snapshot = feed.subscribe().0;
            if matches!(filter, Filter::Worker(..)) {
                for item in &mut snapshot.items {
                    item.agent = "r1".into();
                }
            }
            let call = snapshot
                .items
                .iter()
                .find(|item| {
                    item.act
                        .as_ref()
                        .is_some_and(|act| act.kind == ActKind::Code)
                })
                .unwrap()
                .id;
            let mut t = Transcript::new();
            t.reset(snapshot);
            let draw = |t: &mut Transcript| {
                let mut buffer = Buffer::empty(area);
                t.draw(&mut buffer, area, &filter, &theme);
                (0..area.height)
                    .map(|y| {
                        (0..area.width)
                            .map(|x| buffer.symbol((x, y)).to_string())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
            };
            if filter.view() == View::Messages {
                assert!(draw(&mut t).iter().all(|row| !row.contains('▄')));
                t.open_for_renderings(View::Messages);
                let rows = draw(&mut t);
                let at = rows
                    .iter()
                    .position(|row| row.contains("Ran code to count"))
                    .unwrap();
                t.toggle(call, at as u16, &filter, &theme).unwrap();
            }
            let rows = draw(&mut t);
            let first = rows
                .iter()
                .position(|row| row.contains("const crates"))
                .unwrap();
            // (Its lines wrap at this width, and the door counts its rows.)
            let door = first
                + rows[first..]
                    .iter()
                    .position(|row| row.contains(" more lines"))
                    .unwrap();
            assert!(rows[first - 1].contains('▄'), "{filter:?}: {rows:#?}");
            assert!(rows[door - 1].contains('▀'), "{filter:?}: {rows:#?}");
            for y in [first - 1, door - 1] {
                assert_eq!(t.fold_at(10, y as u16, &filter, &theme), None, "{filter:?}");
            }
            assert!(t.fold_at(10, door as u16, &filter, &theme).is_some());
        }
    }

    /// A copy of code with a line separator in a string takes it as it is,
    /// so the copy runs as the code did.
    #[test]
    fn a_copy_of_code_keeps_its_line_separators() {
        use crate::tui::theme::{Catalog, Depth};
        let dark = Catalog::load(None).theme("macOS Classic Dark", Depth::Rgb);
        let code = "const s = `a\u{2028}b\u{2029}c`;\nreturn s.length;";
        let shown = crate::code_mode::shown(code);
        assert_eq!(shown.text, code);
        let mut block = item(1, Kind::Result, &shown.text);
        block.content = Some(ContentKind::Code);
        for theme in [&dark, &Theme::terminal()] {
            let lines = content_lines(&block, theme, 100, false);
            let all = ((0, 0, 0), (0, lines.len() - 1, 100));
            let at = |n: usize| ((0, n), &lines[n]);
            assert_eq!(copied((0..lines.len()).map(at), all).as_deref(), Some(code));
        }
    }

    /// The keyboard coming in from the input box looks for its line only in
    /// what the screen shows, so it wraps none of the history above at a new
    /// width.
    #[test]
    fn the_keyboard_coming_in_wraps_only_what_shows() {
        let mut t = Transcript::new();
        let filter = full();
        for id in 1..=600 {
            let text =
                format!("Thought {id}, which says enough to wrap at a narrower width.\nMore.");
            t.apply(Update::Item(item(id, Kind::Thinking, &text)));
        }
        rows(&mut t, &filter, 100, 10);
        t.top();
        let narrow = rows(&mut t, &filter, 45, 10);
        assert!(
            narrow.iter().any(|row| row.contains("Thought 1,")),
            "{narrow:?}"
        );
        let wrapped = |t: &Transcript| {
            t.entries
                .iter()
                .filter(|entry| entry.cache.as_ref().is_some_and(|cache| cache.width == 45))
                .count()
        };
        let before = wrapped(&t);
        assert!(before <= 20, "{before}");
        assert!(t.move_focus(0, &filter, &Theme::terminal()));
        assert_eq!(wrapped(&t), before);
    }

    /// A content inside an open Quiet row of one call opens where it shows
    /// more rows than a preview, at the width it's drawn at there, a margin
    /// wider than inside a row of several calls.
    #[test]
    fn a_content_alone_in_a_quiet_row_folds_as_it_shows() {
        let theme = Theme::terminal();
        let quiet = Filter::Main(View::Quiet);
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, "$ printf output");
        call.status = Some(CallStatus::Ok);
        call.act = Some(crate::remote::Act {
            kind: ActKind::Command,
            ..Default::default()
        });
        t.apply(Update::Item(call));
        // (17 rows at 38 columns, 18 at 36.)
        let mut output = item(2, Kind::Result, &"x".repeat(17 * 38));
        output.content = Some(ContentKind::Plain);
        output.call = Some(1);
        t.apply(Update::Item(output));
        let shown = rows(&mut t, &quiet, 40, 30);
        let y = shown.iter().position(|row| row.starts_with("▸")).unwrap();
        t.toggle(1, y as u16, &quiet, &theme).unwrap();
        let shown = rows(&mut t, &quiet, 40, 30);
        let lines: Vec<usize> = (0..shown.len())
            .filter(|at| shown[*at].contains("xxxxxxxxxx"))
            .collect();
        assert_eq!(lines.len(), 17, "{shown:#?}");
        assert!(
            !shown.iter().any(|row| row.contains("more lines")),
            "{shown:#?}"
        );
        for y in lines {
            assert_eq!(t.fold_at(5, y as u16, &quiet, &theme), None, "row {y}");
        }
    }

    /// A content whose whole is no longer kept says so where its door was,
    /// and isn't a fold.
    #[test]
    fn a_content_no_longer_kept_says_so() {
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, "$ seq 40");
        call.status = Some(CallStatus::Ok);
        call.act = Some(crate::remote::Act {
            kind: ActKind::Command,
            ..Default::default()
        });
        t.apply(Update::Item(call));
        let mut output = item(2, Kind::Result, "1\n2");
        output.content = Some(ContentKind::Plain);
        output.more = Some("… 38 more lines".into());
        output.call = Some(1);
        t.apply(Update::Item(output));
        // (Open at the end, it has a blank row under it.)
        let shown = rows(&mut t, &full(), 40, 5);
        assert_eq!(shown[3..], ["│ No longer kept", ""], "{shown:?}");
        assert!(!t.item(2).is_some_and(|item| t.folds(item, false)));
    }

    /// The keyboard reaches each call inside an open Quiet row of several,
    /// its first one too, whose key is the row's, and opens it there.
    #[test]
    fn the_keyboard_opens_the_first_call_of_a_quiet_row() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let mut t = Transcript::new();
        for (call, path) in [(1, "a.rs"), (3, "b.rs")] {
            let mut read = item(call, Kind::Call, path);
            read.turn = Some(1);
            read.status = Some(CallStatus::Ok);
            read.act = Some(Act {
                kind: ActKind::Read,
                target: path.into(),
                ..Act::default()
            });
            t.apply(Update::Item(read));
            let mut lines = item(call + 1, Kind::Result, "1\tone");
            lines.content = Some(ContentKind::Lines);
            lines.call = Some(call);
            lines.turn = Some(1);
            t.apply(Update::Item(lines));
        }
        rows(&mut t, &quiet, 40, 6);
        assert!(t.move_focus(0, &quiet, &theme));
        assert_eq!(t.focus, Some(Target::Block(1)));
        t.open_focus(Some(true), &quiet, &theme);
        rows(&mut t, &quiet, 40, 6);
        t.move_focus(1, &quiet, &theme);
        assert_eq!(t.focus, Some(Target::Inner { row: 1, item: 1 }));
        t.open_focus(None, &quiet, &theme);
        // (Open, it stands apart from the call after it on the rail.)
        assert_eq!(
            rows(&mut t, &quiet, 40, 6),
            [
                "▾ Read a.rs and b.rs",
                "│ ▾ a.rs · ✓",
                "│   1  one",
                "│",
                "│ ▸ b.rs · ✓",
                ""
            ]
        );
    }

    /// A Quiet row of one call that the reader opened keeps its form. The
    /// next read starts a row of its own, under it and apart from the open
    /// row by a blank line, and the opened row's content stays as it was,
    /// also once it closes and opens again.
    #[test]
    fn an_opened_quiet_row_of_one_call_keeps_its_form() {
        use crate::remote::{Act, ActKind};
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let read = |id: u64, path: &str| {
            let mut call = item(id, Kind::Call, path);
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Read,
                target: path.into(),
                ..Act::default()
            });
            call
        };
        let lines = |id: u64, call: u64| {
            let mut result = item(id, Kind::Result, "1\tone\n2\ttwo");
            result.content = Some(ContentKind::Lines);
            result.call = Some(call);
            result.turn = Some(1);
            result
        };
        let mut t = Transcript::new();
        t.apply(Update::Item(read(1, "a.rs")));
        t.apply(Update::Item(lines(2, 1)));
        rows(&mut t, &quiet, 40, 6);
        t.toggle(1, 0, &quiet, &theme);
        let open = rows(&mut t, &quiet, 40, 6);
        assert_eq!(open[..3], ["▾ Read a.rs", "│ 1  one", "│ 2  two"]);
        t.apply(Update::Item(read(3, "b.rs")));
        let shown = rows(&mut t, &quiet, 40, 6);
        assert_eq!(
            shown[..5],
            ["▾ Read a.rs", "│ 1  one", "│ 2  two", "", "· Read b.rs"]
        );
        // Closed again, it still keeps its calls.
        t.toggle(1, 0, &quiet, &theme);
        let closed = rows(&mut t, &quiet, 40, 6);
        assert_eq!(closed[..2], ["▸ Read a.rs", "· Read b.rs"]);
    }

    /// A failure ends its Quiet row, which keeps its ✗, and the command
    /// after it starts a row of its own.
    #[test]
    fn a_failure_ends_its_quiet_row() {
        use crate::remote::{Act, ActKind};
        let call = |id: u64, target: &str, status: CallStatus, ended: Option<u64>| {
            let mut call = item(id, Kind::Call, target);
            call.turn = Some(1);
            call.status = Some(status);
            call.ended = ended;
            call.act = Some(Act {
                kind: ActKind::Command,
                target: target.into(),
                ..Act::default()
            });
            call
        };
        let mut t = Transcript::new();
        for call in [
            call(1, "rg x", CallStatus::Ok, None),
            call(2, "cargo clippy", CallStatus::Failed, Some(3)),
            call(3, "sed -i x", CallStatus::Ok, None),
        ] {
            t.apply(Update::Item(call));
        }
        let shown = rows(&mut t, &Filter::Main(View::Quiet), 50, 3);
        assert!(
            shown[0].starts_with("▸ Ran 2 commands (rg, cargo)"),
            "{shown:?}"
        );
        assert!(shown[0].ends_with('✗'), "{shown:?}");
        assert_eq!(shown[1], "· Ran sed -i x", "{shown:?}");
    }

    /// An open Quiet row shows what its calls hold on a rail under its
    /// line, and no line twice. A row of one call has its content right
    /// under the line, and a row of several shows each call's Full line,
    /// which opens to its content under it, apart from its neighbours by a
    /// blank rail line, and the thinking between its calls.
    #[test]
    fn an_open_quiet_row_shows_what_its_calls_hold() {
        use crate::remote::{Act, ActKind};
        let call = |id: u64, kind: ActKind, target: &str, outcome: &str| {
            let mut call = item(id, Kind::Call, target);
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            call.outcome = Some(outcome.into());
            call.act = Some(Act {
                kind,
                target: target.into(),
                ..Act::default()
            });
            call
        };
        let output = |id: u64, call: u64, text: &str| {
            let mut result = item(id, Kind::Result, text);
            result.content = Some(ContentKind::Plain);
            result.call = Some(call);
            result.turn = Some(1);
            result
        };
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        let opened = |calls: Vec<Item>, height: u16| {
            let mut t = Transcript::new();
            for call in calls {
                t.apply(Update::Item(call));
            }
            rows(&mut t, &quiet, 40, height);
            t.toggle(1, 0, &quiet, &theme);
            rows(&mut t, &quiet, 40, height)
        };
        let build = || call(1, ActKind::Command, "cargo build", "2.0 s");
        assert_eq!(
            opened(vec![build(), output(2, 1, "Compiling arko\nFinished")], 5),
            [
                "▾ Ran cargo build",
                "│ Compiling arko",
                "│ Finished",
                "",
                ""
            ]
        );
        let two = vec![
            build(),
            output(2, 1, "Compiling arko\nFinished"),
            call(3, ActKind::Command, "rg x", "0.1 s"),
            output(4, 3, "a.rs:1: x"),
        ];
        assert_eq!(
            opened(two.clone(), 5),
            [
                "▾ Ran 2 commands (cargo, rg)",
                "│ ▸ cargo build · ✓ 2.0 s",
                "│ ▸ rg x · ✓ 0.1 s",
                "",
                ""
            ]
        );
        // Its first call opens to its content, under its line.
        let mut t = Transcript::new();
        for item in two {
            t.apply(Update::Item(item));
        }
        rows(&mut t, &quiet, 40, 6);
        t.toggle(1, 0, &quiet, &theme);
        rows(&mut t, &quiet, 40, 6);
        t.toggle(1, 1, &quiet, &theme);
        assert_eq!(
            rows(&mut t, &quiet, 40, 7),
            [
                "▾ Ran 2 commands (cargo, rg)",
                "│ ▾ cargo build · ✓ 2.0 s",
                "│   Compiling arko",
                "│   Finished",
                "│",
                "│ ▸ rg x · ✓ 0.1 s",
                ""
            ]
        );
        // The thinking between its calls shows in their text column, with
        // no label or marker.
        let mut thinking = item(2, Kind::Thinking, "Which one?");
        thinking.turn = Some(1);
        assert_eq!(
            opened(
                vec![
                    call(1, ActKind::Read, "a.rs", "3 lines"),
                    thinking,
                    call(3, ActKind::Read, "b.rs", "4 lines"),
                ],
                5
            ),
            [
                "▾ Read a.rs and b.rs",
                "│ · a.rs · ✓ 3 lines",
                "│   Which one?",
                "│ · b.rs · ✓ 4 lines",
                ""
            ]
        );
    }

    /// The call of `fixture` and its content's block, as the feed makes
    /// them.
    fn fixture_items(fixture: &crate::remote::quiet::Fixture) -> Vec<Item> {
        let mut call = item(1, Kind::Call, fixture.full);
        call.turn = Some(1);
        call.status = Some(fixture.status);
        call.outcome = Some(fixture.outcome.to_string()).filter(|outcome| !outcome.is_empty());
        call.act = Some(fixture.act.clone());
        call.detail = fixture.full_detail.map(str::to_string);
        call.job = fixture.job.then(|| "4d2c1a9b".to_string());
        call.ended = fixture.ended;
        let mut items = vec![call];
        if let Some((kind, preview)) = fixture.content {
            let mut result = item(2, Kind::Result, preview);
            result.content = Some(kind);
            result.more = fixture.more.map(str::to_string);
            // (The whole, which the feed keeps when the preview leaves some out.)
            result.whole = fixture.whole.map(Arc::from);
            result.call = Some(1);
            result.turn = Some(1);
            items.push(result);
        }
        items
    }

    /// A content's first line as it's drawn behind the bar, its number
    /// muted and aligned, a diff's mark after it.
    fn first_content_row(kind: crate::remote::ContentKind, preview: &str) -> String {
        let numbers = content::number_width(kind, preview);
        let first = preview.split('\n').next().unwrap_or_default();
        let shown = match content::line(kind, first) {
            content::Line::Numbered { number, mark, text } => match mark {
                content::Mark::None => format!("{number:>numbers$}  {text}"),
                _ => format!("{number:>numbers$} {} {text}", mark.symbol()),
            },
            content::Line::Plain(text) => text.to_string(),
        };
        format!("│ {shown}").trim_end().to_string()
    }

    /// Each of the shared fixtures, alone in its Quiet row, says what it did
    /// with one ✗ at the row's right when it failed, and opens to its detail
    /// and its content right under its line, with the door to the rest. A
    /// row with nothing to show has a dot for a fold. In Full its line opens to the
    /// same content, a command's open from the start.
    #[test]
    fn quiet_rows_open_to_the_fixtures_contents() {
        let quiet = Filter::Main(View::Quiet);
        let theme = Theme::terminal();
        for fixture in crate::remote::quiet::fixtures() {
            let name = fixture.name;
            let mut t = Transcript::new();
            for item in fixture_items(&fixture) {
                t.apply(Update::Item(item));
            }
            let closed = rows(&mut t, &quiet, 220, 40);
            if fixture.failed {
                assert!(closed[0].ends_with('✗'), "{name}: {closed:?}");
                assert_eq!(closed[0].chars().count(), 219, "{name}");
            }
            t.toggle(1, 0, &quiet, &theme);
            let open = rows(&mut t, &quiet, 220, 40);
            if !fixture.opens {
                assert_eq!(open, closed, "{name}");
                assert!(closed[0].starts_with("· "), "{name}: {closed:?}");
                continue;
            }
            assert!(closed[0].starts_with("▸ "), "{name}: {closed:?}");
            assert!(open[0].starts_with("▾ "), "{name}: {open:?}");
            let end = open.iter().position(String::is_empty).unwrap_or(open.len());
            let mut expected: Vec<String> = fixture
                .act
                .detail
                .split('\n')
                .filter(|_| !fixture.act.detail.is_empty())
                .map(|line| format!("│ {line}"))
                .collect();
            if let Some((kind, preview)) = fixture.content {
                expected.push(first_content_row(kind, preview));
            }
            assert_eq!(open[1..=expected.len()], expected, "{name}: {open:?}");
            if let Some(more) = fixture.more {
                assert_eq!(open[end - 1], format!("│ {more}"), "{name}");
            }
            // Full, where the call's line opens to the same content.
            let full = Filter::Main(View::Full);
            let lines = rows(&mut t, &full, 220, 40);
            let command = fixture.act.kind == crate::remote::ActKind::Command;
            match fixture.content {
                Some((kind, preview)) if command => {
                    assert!(lines[0].starts_with("▾ "), "{name}: {lines:?}");
                    assert!(lines.contains(&first_content_row(kind, preview)), "{name}");
                }
                Some(_) => assert!(lines[0].starts_with("▸ "), "{name}: {lines:?}"),
                None if fixture.full_detail.is_none() => {
                    assert!(lines[0].starts_with("· "), "{name}: {lines:?}");
                }
                None => {}
            }
        }
    }

    /// How long a draw of the Quiet view takes at the transcript's cap of
    /// calls, against Full (`cargo test --release --lib quiet_draw_cost --
    /// --ignored --nocapture`).
    #[test]
    #[ignore]
    fn quiet_draw_cost() {
        use crate::remote::{Act, ActKind};
        let mut t = Transcript::new();
        let kinds = [
            (ActKind::Read, "src/tui/app.rs"),
            (ActKind::Edit, "src/tui/app.rs"),
            (ActKind::Command, "cargo test -p arko-tui"),
            (ActKind::Search, "arko"),
            (ActKind::Read, "src/remote/feed.rs"),
        ];
        for id in 1..=KEPT as u64 {
            let (kind, target) = kinds[id as usize % kinds.len()];
            let mut call = item(id, Kind::Call, target);
            call.turn = Some(id / 40);
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind,
                target: target.into(),
                ..Act::default()
            });
            if id % 25 == 0 {
                call = item(id, Kind::Text, "A paragraph of the agent's.");
            }
            t.apply(Update::Item(call));
        }
        for view in [View::Full, View::Quiet] {
            let filter = Filter::Main(view);
            rows(&mut t, &filter, 100, 50);
            let start = Instant::now();
            for _ in 0..20 {
                rows(&mut t, &filter, 100, 50);
            }
            println!("{view:?}: {:?} a draw", start.elapsed() / 20);
        }
    }

    /// A worker's own view is the selected view over its own items, as the
    /// main view is over the main agent's. Messages shows its text, messages,
    /// replies and the rows of the workers it started and counts its other
    /// calls, and Quiet and Full show the start of a worker as its row.
    #[test]
    fn a_workers_own_view_follows_the_selected_view() {
        let build = |agent: &str| {
            let mut t = Transcript::new();
            let mut user = item(1, Kind::User, "Use tabs.").agent(agent);
            user.turn = Some(1);
            t.apply(Update::Item(user));
            t.apply(Update::Item(item(2, Kind::Thinking, "Hmm.").agent(agent)));
            t.apply(Update::Item(item(3, Kind::Text, "On it.").agent(agent)));
            let mut call = item(4, Kind::Call, "cargo test").agent(agent);
            call.turn = Some(1);
            call.status = Some(CallStatus::Ok);
            t.apply(Update::Item(call));
            let start = start_call(5, "Count", CallStatus::Ok, Some("r2")).agent(agent);
            t.apply(Update::Item(start));
            t.apply(Update::Item(
                item(7, Kind::Message, "Found it.").agent(agent),
            ));
            t.apply(Update::Item(item(8, Kind::Reply, "Fixed.").agent(agent)));
            t.apply(Update::Worker(WorkerSummary {
                title: "Count".into(),
                state: WorkerState::Running,
                ..WorkerSummary::new("r2")
            }));
            t.apply(Update::Worker(WorkerSummary {
                title: "Fix".into(),
                state: WorkerState::Running,
                ..WorkerSummary::new("r1")
            }));
            t
        };
        // The same items of the main agent. What the view shows of them is
        // what it shows of the worker's, less the worker's heading.
        let mut own = build("r1");
        let mut main = build(MAIN_AGENT);
        for view in View::ALL {
            let worker = rows(&mut own, &Filter::Worker("r1".into(), view), 60, 14);
            let main = rows(&mut main, &Filter::Main(view), 60, 14);
            let body = |rows: &[String]| {
                rows.iter()
                    .map(|r| {
                        r.trim()
                            .trim_start_matches(['▎', '✉', '▸'])
                            .trim()
                            .to_string()
                    })
                    .filter(|r| !r.is_empty() && !r.starts_with("r1 Fix"))
                    .collect::<Vec<_>>()
            };
            assert_eq!(body(&worker), body(&main), "{view:?}");
        }
        let has = |rows: &[String], text: &str| rows.iter().any(|r| r.contains(text));
        let full = rows(&mut own, &Filter::Worker("r1".into(), View::Full), 60, 14);
        assert!(has(&full, "Hmm.") && has(&full, "cargo test"), "{full:?}");
        assert!(has(&full, "r2 Count · running"), "{full:?}");
        let quiet = rows(&mut own, &Filter::Worker("r1".into(), View::Quiet), 60, 14);
        assert!(
            has(&quiet, "cargo test") && has(&quiet, "r2 Count · running"),
            "{quiet:?}"
        );
        assert!(!has(&quiet, "start worker"), "{quiet:?}");
        let messages = rows(
            &mut own,
            &Filter::Worker("r1".into(), View::Messages),
            60,
            14,
        );
        for text in [
            "Use tabs.",
            "On it.",
            "Found it.",
            "Fixed.",
            "▸ 1 tool call",
            "r2 Count · running",
        ] {
            assert!(has(&messages, text), "{text}: {messages:?}");
        }
        for text in ["Hmm.", "cargo test"] {
            assert!(!has(&messages, text), "{text}: {messages:?}");
        }
        // The view in the filter is the selected one, so a switch shows at once.
        assert_eq!(
            rows(&mut own, &Filter::Worker("r1".into(), View::Full), 60, 14),
            full
        );
    }

    /// The call of a worker's start, `title` its task's, with the worker it
    /// started or queued (`sets`).
    fn start_call(id: u64, title: &str, status: CallStatus, sets: Option<&str>) -> Item {
        let mut call = item(id, Kind::Call, &format!("start worker “{title}”"));
        call.turn = Some(1);
        call.status = Some(status);
        call.sets = sets.map(str::to_string);
        call.tool = Some(crate::crew::START_AGENT.into());
        call.task_title = Some(title.to_string());
        call.act = Some(Act {
            doing: "Starting a worker".into(),
            done: "Started a worker".into(),
            verb: "start a worker".into(),
            ..Act::default()
        });
        call
    }

    /// A worker's start is one row in every view, the call's, which says
    /// "starting" until the worker has an ID, then the worker's ID and title
    /// and how it stands, and opens to its task. A refused start fails as a
    /// call does. Messages counts none of them.
    #[test]
    fn a_start_is_one_row_in_every_view() {
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Fix it");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        t.apply(Update::Item(start_call(
            2,
            "Fix flaky test",
            CallStatus::Ok,
            Some("r1"),
        )));
        let mut task = item(3, Kind::Result, "Fix flaky test\n\nRun it 50 times.");
        task.call = Some(2);
        task.content = Some(ContentKind::Muted);
        t.apply(Update::Item(task));
        t.apply(Update::Item(start_call(
            4,
            "Update docs",
            CallStatus::Ok,
            Some("r2"),
        )));
        t.apply(Update::Item(start_call(
            5,
            "Run migration",
            CallStatus::Failed,
            None,
        )));
        t.apply(Update::Item(start_call(
            6,
            "Waiting for billing",
            CallStatus::Running,
            None,
        )));
        // The feed's placeholder for r1, which its start stands for.
        let mut line = item(7, Kind::WorkerLine, "Fix flaky test");
        line.worker = Some("r1".into());
        line.turn = Some(1);
        t.apply(Update::Item(line));
        t.apply(Update::Worker(WorkerSummary {
            title: "Fix flaky test".into(),
            state: WorkerState::Running,
            tool_calls: 3,
            ..WorkerSummary::new("r1")
        }));
        t.apply(Update::Worker(WorkerSummary {
            title: "Update docs".into(),
            state: WorkerState::Queued,
            ..WorkerSummary::new("r2")
        }));
        let count = |rows: &[String], text: &str| rows.iter().filter(|r| r.contains(text)).count();
        for view in View::ALL {
            let shown = rows(&mut t, &Filter::Main(view), 70, 12);
            for line in [
                "▸ r1 Fix flaky test · running · 3 tool calls",
                "· r2 Update docs · queued",
                // (The columns of the ID it will get, r3, stay blank.)
                "·    Waiting for billing · starting",
            ] {
                assert_eq!(count(&shown, line), 1, "{view:?} {line}: {shown:?}");
            }
            assert_eq!(count(&shown, "Fix flaky test"), 1, "{view:?}: {shown:?}");
            assert!(
                shown
                    .iter()
                    .any(|r| r.starts_with("·    Run migration") && r.ends_with('✗')),
                "{view:?}: {shown:?}"
            );
            assert_eq!(count(&shown, "start worker"), 0, "{view:?}: {shown:?}");
            // (No count of calls in Messages, which would start with one.)
            let counted = |r: &&String| {
                r.strip_prefix("▸ ")
                    .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            };
            assert!(!shown.iter().any(|r| counted(&r)), "{view:?}: {shown:?}");
        }
        // Open, it shows its task, in Messages too.
        t.open_all_for_renderings(View::Quiet, None);
        for view in View::ALL {
            let shown = rows(&mut t, &Filter::Main(view), 70, 16);
            let at = shown
                .iter()
                .position(|r| r.contains("r1 Fix flaky test"))
                .unwrap();
            assert!(shown[at].starts_with("▾ "), "{view:?}: {shown:?}");
            assert_eq!(shown[at + 1], "│ Fix flaky test", "{view:?}: {shown:?}");
            assert_eq!(count(&shown, "Run it 50 times."), 1, "{view:?}: {shown:?}");
        }
    }

    /// A failed start with nothing to open says how it ended, and one that
    /// opens to why leaves that to its content. A title the feed cut after a
    /// space has its ellipsis after the last word.
    #[test]
    fn a_failed_start_says_how_it_ended() {
        let mut t = Transcript::new();
        let mut stopped = start_call(1, "Review the parser", CallStatus::Failed, None);
        stopped.outcome = Some("stopped".into());
        t.apply(Update::Item(stopped));
        let mut refused = start_call(2, "Deploy it", CallStatus::Failed, None);
        refused.outcome = Some("refused".into());
        t.apply(Update::Item(refused));
        let mut why = item(3, Kind::Result, "Refused. Outside access is off.");
        why.call = Some(2);
        why.content = Some(ContentKind::Muted);
        t.apply(Update::Item(why));
        t.apply(Update::Item(start_call(
            4,
            "Check that any relies on a value …",
            CallStatus::Ok,
            Some("r3"),
        )));
        t.apply(Update::Worker(WorkerSummary {
            title: "Check that any relies on a value …".into(),
            state: WorkerState::Queued,
            ..WorkerSummary::new("r3")
        }));
        for view in View::ALL {
            let shown = rows(&mut t, &Filter::Main(view), 70, 8);
            let row = |start: &str| shown.iter().find(|r| r.starts_with(start)).cloned();
            let stopped = row("·    Review the parser").unwrap_or_default();
            assert!(
                stopped.contains("Review the parser · stopped") && stopped.ends_with('✗'),
                "{view:?}: {shown:?}"
            );
            let refused = row("▸    Deploy it").unwrap_or_default();
            assert!(
                !refused.contains("refused") && refused.ends_with('✗'),
                "{view:?}: {shown:?}"
            );
            assert!(
                shown
                    .iter()
                    .any(|r| r == "· r3 Check that any relies on a value… · queued"),
                "{view:?}: {shown:?}"
            );
        }
    }

    /// One row of a worker says how it stands, its latest. A message that
    /// set it going again in a later turn is that row, and its start keeps
    /// only its ID and title.
    #[test]
    fn the_latest_row_of_a_worker_says_how_it_stands() {
        let mut t = Transcript::new();
        t.apply(Update::Item(start_call(
            1,
            "Review the docs",
            CallStatus::Ok,
            Some("r2"),
        )));
        let mut again = item(2, Kind::Call, "message r2 “Fix the comment too.”");
        again.turn = Some(2);
        again.status = Some(CallStatus::Ok);
        again.sets = Some("r2".into());
        again.tool = Some(crate::crew::MESSAGE_AGENT.into());
        again.act = Some(Act {
            kind: ActKind::Message,
            target: "r2".into(),
            ..Act::default()
        });
        t.apply(Update::Item(again));
        t.apply(Update::Worker(WorkerSummary {
            title: "Review the docs".into(),
            state: WorkerState::Running,
            tool_calls: 2,
            ..WorkerSummary::new("r2")
        }));
        for view in View::ALL {
            let shown = rows(&mut t, &Filter::Main(view), 70, 6);
            assert!(
                shown.iter().any(|r| r == "· r2 Review the docs"),
                "{view:?}: {shown:?}"
            );
            assert!(
                shown
                    .iter()
                    .any(|r| r == "· Messaged r2 · running · 2 tool calls"),
                "{view:?}: {shown:?}"
            );
        }
    }

    /// A worker's row keeps its ID, its state, its count and its time at
    /// every width, and its title gives way to them, cut and then dropped.
    /// A message's row keeps its worker's ID in place of its words, and a
    /// worker's line has the dot of a row with nothing to open. The rows
    /// are drawn at 40, 60 and 100 columns, in Quiet, and match
    /// `tests/transcript/worker-rows.txt` (`UPDATE_GOLDENS=1` writes it
    /// again).
    #[test]
    fn a_workers_row_keeps_its_facts_at_every_width() {
        let _full = crate::glyphs::tests::choose_symbols(crate::glyphs::Symbols::Full);
        let long = "Check the quoting tests in the shell module and their fixtures";
        let mut t = Transcript::new();
        t.apply(Update::Item(start_call(
            1,
            long,
            CallStatus::Ok,
            Some("r1"),
        )));
        t.apply(Update::Item(start_call(
            2,
            long,
            CallStatus::Ok,
            Some("r2"),
        )));
        t.apply(Update::Item(start_call(
            3,
            long,
            CallStatus::Ok,
            Some("r3"),
        )));
        t.apply(Update::Item(start_call(
            4,
            "Read the docs",
            CallStatus::Ok,
            Some("r4"),
        )));
        let mut again = item(5, Kind::Call, "message r4 “Fix the comment too.”");
        again.turn = Some(2);
        again.status = Some(CallStatus::Ok);
        again.sets = Some("r4".into());
        again.tool = Some(crate::crew::MESSAGE_AGENT.into());
        again.act = Some(Act {
            kind: ActKind::Message,
            target: "r4".into(),
            ..Act::default()
        });
        t.apply(Update::Item(again));
        let mut line = item(6, Kind::WorkerLine, long);
        line.worker = Some("r5".into());
        line.turn = Some(3);
        t.apply(Update::Item(line));
        for (id, state, tool_calls, ran_ms) in [
            ("r1", WorkerState::Running, 6, 60_000),
            ("r2", WorkerState::Failed, 6, 12_000),
            ("r3", WorkerState::Queued, 0, 0),
            ("r4", WorkerState::Running, 6, 60_000),
            ("r5", WorkerState::Stopped, 12, 125_000),
        ] {
            t.apply(Update::Worker(WorkerSummary {
                title: if id == "r4" { "Read the docs" } else { long }.into(),
                state,
                tool_calls,
                ran_ms,
                ..WorkerSummary::new(id)
            }));
        }
        let mut file = String::new();
        for width in [40, 60, 100] {
            let shown = rows(&mut t, &Filter::Main(View::Quiet), width, 12);
            let shown: Vec<&String> = shown.iter().filter(|row| !row.is_empty()).collect();
            let r1 = shown[0];
            assert!(
                r1.ends_with("· running · 6 tool calls · 1m"),
                "{width}: {shown:?}"
            );
            assert!(
                shown
                    .iter()
                    .all(|row| text_width(row) <= usize::from(width))
            );
            file.push_str(&format!("## {width}\n"));
            for row in shown {
                file.push_str(row);
                file.push('\n');
            }
            file.push('\n');
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/transcript/worker-rows.txt"
        );
        if std::env::var_os("UPDATE_GOLDENS").is_some() {
            std::fs::write(path, &file).unwrap();
        }
        let golden = std::fs::read_to_string(path).unwrap_or_default();
        assert!(golden == file, "worker-rows.txt differs:\n{file}");
    }

    /// The line of a worker that a worker started is in its parent's own
    /// transcript, where the parent started it, and not in the main one.
    #[test]
    fn a_workers_worker_has_its_line_in_the_parents_transcript() {
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Review it");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        let mut first = item(2, Kind::WorkerLine, "Review the files");
        first.worker = Some("r1".into());
        first.turn = Some(1);
        t.apply(Update::Item(first));
        let mut second = item(3, Kind::WorkerLine, "Count the files").agent("r1");
        second.worker = Some("r2".into());
        t.apply(Update::Item(second));
        t.apply(Update::Worker(WorkerSummary {
            title: "Review the files".into(),
            state: WorkerState::Running,
            ..WorkerSummary::new("r1")
        }));
        t.apply(Update::Worker(WorkerSummary {
            title: "Count the files".into(),
            state: WorkerState::Running,
            parent: Some("r1".into()),
            depth: 2,
            ..WorkerSummary::new("r2")
        }));
        for view in [View::Full, View::Quiet, View::Messages] {
            let main = rows(&mut t, &Filter::Main(view), 70, 10);
            assert!(
                main.iter().any(|r| r.contains("r1 Review the files")),
                "{main:?}"
            );
            assert!(!main.iter().any(|r| r.contains("r2")), "{main:?}");
        }
        let own = rows(&mut t, &Filter::Worker("r1".into(), View::Full), 70, 10);
        assert!(
            own.iter().any(|r| r.contains("r2 Count the files")),
            "{own:?}"
        );
    }

    /// A worker's stop or failure shows in its own view, and the main view
    /// leaves it to the worker's line, which says how the worker ended.
    #[test]
    fn a_workers_notice_shows_in_its_own_view() {
        let mut t = Transcript::new();
        let mut user = item(1, Kind::User, "Review it");
        user.turn = Some(1);
        t.apply(Update::Item(user));
        let mut stopped =
            item(2, Kind::Notice, "stopped (the user stopped the worker)").agent("r1");
        stopped.level = Some(Level::Info);
        stopped.stop = true;
        stopped.turn = Some(1);
        t.apply(Update::Item(stopped));
        let mut failed = item(3, Kind::Notice, "failed (boom)").agent("r1");
        failed.level = Some(Level::Error);
        failed.turn = Some(1);
        t.apply(Update::Item(failed));
        for view in View::ALL {
            let main = rows(&mut t, &Filter::Main(view), 70, 4);
            assert_eq!(main[..2], ["▎ Review it", ""], "{view:?}");
            assert!(
                !main
                    .iter()
                    .any(|r| r.contains("stopped") || r.contains("boom"))
            );
        }
        let own = rows(&mut t, &Filter::Worker("r1".into(), View::Full), 70, 4);
        assert!(
            own.iter()
                .any(|r| r.contains("stopped (the user stopped the worker)")),
            "{own:?}"
        );
        assert!(own.iter().any(|r| r.contains("failed (boom)")), "{own:?}");
    }

    /// A worker's time is the total of its runs, also those before Arko
    /// quit and the session was resumed, and not only its latest run.
    #[test]
    fn a_worker_s_time_counts_all_its_runs() {
        let now = chrono::Utc::now().timestamp_millis();
        let summary = |state, ran_ms, running_since: Option<i64>| WorkerSummary {
            title: "Test it".into(),
            state,
            tool_calls: 2,
            // Its latest run began five minutes ago.
            started_at: Some(now - 300_000),
            ended_at: (state != WorkerState::Running).then_some(now),
            ran_ms,
            running_since,
            ..WorkerSummary::new("r1")
        };
        // Two hours in earlier runs, five minutes in the one going on.
        let running = summary(WorkerState::Running, 7_200_000, Some(now - 300_000));
        assert_eq!(run_time(&running, now), Some(7_500_000));
        assert_eq!(worker_time(&running).as_deref(), Some("2h 5m"));
        let finished = summary(WorkerState::Finished, 7_500_000, None);
        assert_eq!(run_time(&finished, now + 60_000), Some(7_500_000));
        // A worker waiting for its first run has no time yet.
        let queued = summary(WorkerState::Queued, 0, None);
        assert_eq!(worker_time(&queued), None);

        let mut t = Transcript::new();
        let mut line = item(1, Kind::WorkerLine, "Test it");
        line.worker = Some("r1".into());
        line.turn = Some(1);
        t.apply(Update::Item(line));
        t.apply(Update::Worker(finished));
        let quiet = rows(&mut t, &Filter::Main(View::Quiet), 60, 4);
        assert!(
            quiet
                .iter()
                .any(|r| r.contains("r1 Test it · 2 tool calls · 2h 5m")),
            "{quiet:?}"
        );
        let own = rows(&mut t, &Filter::Worker("r1".into(), View::Full), 60, 4);
        assert!(own[0].contains("r1 Test it · finished · 2h 5m"), "{own:?}");
    }

    /// A view that followed every update of a random session shows what a
    /// view that starts over from the session's snapshot shows, in the same
    /// order, within what the feed keeps.
    #[test]
    fn a_view_that_starts_over_shows_what_one_that_followed_does() {
        use crate::remote::Received;
        use crate::testing::{FeedMirror, RandomSession};
        for seed in 0..8 {
            let mut session = RandomSession::new(seed);
            let feed = session.feed().clone();
            let (start, mut updates) = feed.follow();
            let mut followed = Transcript::new();
            followed.reset(start);
            for step in 0..=800 {
                // (At the end, the time passes for which the feed holds the
                // workers' summaries back.)
                if step == 800 {
                    session.settle();
                } else {
                    session.step();
                }
                // (It takes them after each call, so it never falls behind.)
                while let Some(received) = updates.try_next() {
                    match received {
                        Received::Update(update) => followed.apply(update),
                        Received::Reset(_) => panic!("seed {seed}, step {step}: behind"),
                    }
                }
            }
            let (snapshot, _) = feed.subscribe();
            let mut restarted = Transcript::new();
            restarted.reset(snapshot.clone());
            let shown = |t: &Transcript| {
                FeedMirror {
                    items: t
                        .entries
                        .iter()
                        .map(|entry| (entry.item.id, entry.item.clone()))
                        .collect(),
                    workers: t.workers.clone(),
                    ..FeedMirror::default()
                }
                .within(&snapshot)
            };
            let (a, b) = (shown(&followed), shown(&restarted));
            assert_eq!(a.difference(&b), None, "seed {seed}");
            let order = |t: &Transcript| -> Vec<u64> {
                t.entries
                    .iter()
                    .map(|entry| entry.item.id)
                    .filter(|id| b.items.contains_key(id))
                    .collect()
            };
            assert_eq!(order(&followed), order(&restarted), "seed {seed}");
        }
    }
}

#[cfg(test)]
#[path = "transcript_reader_tests.rs"]
mod reader_tests;
