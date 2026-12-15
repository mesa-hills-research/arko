//! The page's state, the link's code traded for a cookie, the wait until the
//! user lets the device in, the event stream and the actions.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::value::RawValue;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{EventSource, MessageEvent, RequestCredentials, RequestInit};

use crate::layout::View;
use crate::opened::Opened;
use crate::protocol::{
    Append, CodeData, CommandData, ImageData, ItemData, JobSummary, Kind, ModelsData, Removed,
    StatusData, WorkerData,
};
use crate::store::Store;
use crate::words::Connection;

/// Where an older page kept the link's code in this tab, which works once
/// now, so the page keeps it nowhere.
const OLD_KEY: &str = "arko.remote.key";
const VIEW: &str = "arko.view";
pub const DRAFT: &str = "arko.draft";

/// What the lock screen says.
pub const NO_KEY: &str = "Open a new link from Arko.";
pub const USED: &str = "This link was used or has expired. Open a new link from Arko.";
pub const ENDED: &str = "This device’s session ended. Open a new link from Arko.";
pub const WAITING: &str = "Allow this device in Arko.";
pub const DENIED: &str = "Arko turned this device away.";
pub const NO_ANSWER: &str = "No one allowed this device in time. Open a new link from Arko.";
pub const WAIT: &str = "Too many wrong keys. Wait a minute, then try again.";

/// How long Arko waits for the user to let a device in (`WAIT_LIFETIME`), in
/// milliseconds. A device turned away later than nearly this had no answer.
const WAIT_MS: f64 = 10.0 * 60.0 * 1000.0;
/// How often a device that waits asks whether it's in.
const ASK_EVERY_MS: i32 = 1000;

/// The sheets.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sheet {
    Workers,
    Settings,
}

/// One item's signals, its data (a call's outcome) and its text, which
/// grows as it streams. A row redraws when its own change. The page holds
/// them while it keeps the item, and a row that shows the item holds them
/// while it shows (`Cell::for_row`), so they go once both let go.
#[derive(Clone)]
pub struct Cell {
    pub data: ArcRwSignal<ItemData>,
    pub text: ArcRwSignal<String>,
    /// Moves when the spans of its code blocks come.
    pub code: ArcRwSignal<u32>,
}

/// A cell's signals as a row holds them, until the row goes.
#[derive(Clone, Copy)]
pub struct RowCell {
    pub data: RwSignal<ItemData>,
    pub text: RwSignal<String>,
    pub code: RwSignal<u32>,
}

impl Cell {
    /// The cell's signals for the row being drawn, which its owner lets go
    /// of when the row goes.
    pub fn for_row(&self) -> RowCell {
        RowCell {
            data: RwSignal::from(&self.data),
            text: RwSignal::from(&self.text),
            code: RwSignal::from(&self.code),
        }
    }
}

/// The page's state, shared by its views.
#[derive(Clone, Copy)]
pub struct Page {
    pub status: RwSignal<StatusData>,
    pub connection: RwSignal<Connection>,
    /// Why the page can't get in, when it can't.
    pub locked: RwSignal<Option<&'static str>>,
    /// What went wrong with the connection, in words, for the reader.
    pub problem: RwSignal<Option<String>>,
    /// Bumped when items come or go (the views lay out again).
    pub version: RwSignal<u64>,
    /// Bumped when a worker's summary changes. A view of one worker
    /// follows that worker alone (`track_worker`).
    pub workers: RwSignal<u64>,
    /// Bumped when a background job's summary changes.
    pub jobs: RwSignal<u64>,
    /// Bumped when a `reset` brings another feed (Arko started again), once
    /// the store holds it. What the page keeps of a session goes with it.
    pub feeds: RwSignal<u64>,
    /// The parts of the status that rows show, which change less often
    /// than the status does, namely the calls that can move to the background,
    /// the background jobs running, the usual models, and the app's name.
    pub movable: Memo<Vec<u64>>,
    pub running_jobs: Memo<Vec<String>>,
    pub models: Memo<ModelsData>,
    pub view: RwSignal<View>,
    /// The worker whose own transcript shows.
    pub worker: RwSignal<Option<String>>,
    /// This device's time (ms), every second.
    pub now: RwSignal<f64>,
    /// Server time minus this device's (ms), as the live items tell it.
    pub skew: RwSignal<Option<f64>>,
    pub error: RwSignal<Option<String>>,
    pub commands: RwSignal<Option<Vec<CommandData>>>,
    pub sheet: RwSignal<Option<Sheet>>,
    /// The image the viewer shows.
    pub image: RwSignal<Option<ImageData>>,
    /// The text item that streams now, whose open table row is held.
    pub streaming: RwSignal<Option<u64>>,
    /// Whether the transcript follows its end, and its marker.
    pub scroll: crate::scroll::Shown,
    /// The transcript's width in pixels, as last laid out, which decides
    /// what a line cuts.
    pub width: RwSignal<i32>,
    /// The agent's questions as the page shows them.
    pub ask: crate::questions::Asking,
    /// The Quiet view's rows the reader opened, by their first call.
    pub quiet_open: Opened,
    /// The files attached to the message box.
    pub attached: RwSignal<Vec<crate::attach::Chip>>,
    /// The Quiet view's rows of one call the reader opened, by that call,
    /// which keep their form ([`crate::quiet::Call::sealed`]).
    pub quiet_sealed: RwSignal<HashSet<u64>>,
    /// The turns whose count of calls the reader opened in Messages, by
    /// their first call.
    pub counts_open: RwSignal<HashSet<u64>>,
    /// The calls whose content the reader opened or closed in Full, where
    /// a command's shows from the start ([`full_open`](crate::transcript)).
    pub flipped: Opened,
    /// The calls the reader opened inside a Quiet row of several.
    pub calls_open: Opened,
    /// The contents the reader opened whole, by their result.
    pub doors_open: Opened,
    /// The thoughts the reader opened in Full, and in the other views and
    /// on an open Quiet row's rail, each kept apart as the terminal keeps
    /// them, so a thought stays open in its view whatever the reader views
    /// between.
    pub thoughts_open: Opened,
    pub thoughts_open_quiet: Opened,
}

thread_local! {
    pub static STORE: RefCell<Store> = RefCell::new(Store::default());
    static CELLS: RefCell<HashMap<u64, Cell>> = RefCell::new(HashMap::new());
    static STREAM: RefCell<Option<(EventSource, Vec<Closure<dyn FnMut(MessageEvent)>>)>> =
        const { RefCell::new(None) };
    static HEARD: RefCell<Vec<Box<dyn Fn(&ItemData)>>> = RefCell::new(Vec::new());
    /// A stream came through once, so a key that's refused now is one that
    /// ended.
    static EVER_LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The one page, also for callbacks and tasks outside any component.
    static PAGE: std::cell::Cell<Option<Page>> = const { std::cell::Cell::new(None) };
    /// Whether an item is the text that streams, told only to the items
    /// that start or stop streaming.
    static STREAMING: RefCell<Option<Selector<Option<u64>>>> = const { RefCell::new(None) };
    /// Each worker's own trigger, pulled when its summary changes, for the
    /// views of that one worker.
    static WORKER_CHANGED: RefCell<HashMap<String, ArcTrigger>> = RefCell::new(HashMap::new());
    /// Each call's own trigger, pulled when its content (its result) comes
    /// or goes, for the rows of that one call.
    static CONTENT_CHANGED: RefCell<HashMap<u64, ArcTrigger>> = RefCell::new(HashMap::new());
}

/// Whether the item `id` is the text that streams now, for a row of it,
/// which follows that alone. It holds while the page keeps the item, past
/// the row (`streaming_forget`).
pub fn streams(id: u64) -> Memo<bool> {
    Memo::new(move |_| streaming_is(id))
}

/// Whether the item `id` is the text that streams now.
fn streaming_is(id: u64) -> bool {
    STREAMING.with(|selector| {
        selector
            .borrow()
            .as_ref()
            .is_some_and(|selector| selector.selected(&Some(id)))
    })
}

/// The page let go of the item `id`, so nothing follows whether it streams.
/// (Not when a row of it goes, as its next row may be drawn first, which is another
/// kind, or another feed's item of the same ID.)
fn streaming_forget(id: u64) {
    STREAMING.with(|selector| {
        if let Some(selector) = selector.borrow().as_ref() {
            selector.remove(&Some(id));
        }
    });
}

/// Follows the summary of the worker `id` alone.
pub fn track_worker(id: &str) {
    WORKER_CHANGED.with(|triggers| {
        triggers
            .borrow_mut()
            .entry(id.to_string())
            .or_insert_with(ArcTrigger::new)
            .track();
    });
}

/// The summary of the worker `id` changed.
fn worker_changed(id: &str) {
    let trigger = WORKER_CHANGED.with(|triggers| triggers.borrow().get(id).cloned());
    if let Some(trigger) = trigger {
        trigger.notify();
    }
}

/// Every worker's summary came again (a `reset`). The views that follow one
/// read it again and follow it with a new trigger, so the triggers of
/// workers nothing shows any more go, another feed's among them.
fn workers_all_changed() {
    let triggers = WORKER_CHANGED.with(|triggers| std::mem::take(&mut *triggers.borrow_mut()));
    for trigger in triggers.into_values() {
        trigger.notify();
    }
}

pub fn page() -> Page {
    PAGE.with(|page| page.get())
        .expect("the page starts before its views")
}

impl Page {
    pub fn new() -> Page {
        let view = local_get(VIEW)
            .as_deref()
            .and_then(View::from_key)
            .unwrap_or(View::Full);
        Page::with(view, js_sys::Date::now())
    }

    /// The page, showing `view`, at this device's time `now`.
    pub fn with(view: View, now: f64) -> Page {
        let status = RwSignal::new(StatusData::default());
        let jobs = RwSignal::new(0);
        let streaming = RwSignal::new(None);
        STREAMING.with(|selector| {
            *selector.borrow_mut() = Some(Selector::new(move || streaming.get()));
        });
        let page = Page {
            status,
            jobs,
            movable: Memo::new(move |_| status.with(|status| status.movable.clone())),
            running_jobs: Memo::new(move |_| {
                jobs.track();
                STORE.with(|store| store.borrow().running_jobs())
            }),
            models: Memo::new(move |_| status.with(|status| status.models.clone())),
            connection: RwSignal::new(Connection::Connecting),
            locked: RwSignal::new(None),
            problem: RwSignal::new(None),
            version: RwSignal::new(0),
            workers: RwSignal::new(0),
            feeds: RwSignal::new(0),
            view: RwSignal::new(view),
            worker: RwSignal::new(None),
            now: RwSignal::new(now),
            skew: RwSignal::new(None),
            error: RwSignal::new(None),
            commands: RwSignal::new(None),
            sheet: RwSignal::new(None),
            image: RwSignal::new(None),
            streaming,
            scroll: crate::scroll::Shown::new(),
            width: RwSignal::new(0),
            ask: crate::questions::Asking::new(),
            quiet_open: Opened::new(),
            attached: RwSignal::new(Vec::new()),
            quiet_sealed: RwSignal::new(HashSet::new()),
            counts_open: RwSignal::new(HashSet::new()),
            flipped: Opened::new(),
            calls_open: Opened::new(),
            doors_open: Opened::new(),
            thoughts_open: Opened::new(),
            thoughts_open_quiet: Opened::new(),
        };
        // The files attached are the page's too, whatever a lock or another
        // view takes away.
        crate::attach::own_chips();
        PAGE.with(|cell| cell.set(Some(page)));
        page
    }

    /// Arko's time now (ms).
    pub fn server_now(&self) -> f64 {
        self.now.get() - self.skew.get().unwrap_or(0.0)
    }

    pub fn set_view(&self, view: View) {
        self.view.set(view);
        local_set(VIEW, Some(view.key()));
    }
}

/// The feed the store's items are of, which what the page keeps of a
/// session belongs to.
pub fn feed() -> Option<u64> {
    STORE.with(|store| store.borrow().feed)
}

/// The signals of the item `id`, while it's kept.
pub fn cell(id: u64) -> Option<Cell> {
    CELLS.with(|cells| cells.borrow().get(&id).cloned())
}

/// The content of the call `id` (its result), while both are kept,
/// followed by the caller for that call alone.
pub fn content_of(id: u64) -> Option<u64> {
    if !CELLS.with(|cells| cells.borrow().contains_key(&id)) {
        return None;
    }
    CONTENT_CHANGED.with(|triggers| {
        triggers
            .borrow_mut()
            .entry(id)
            .or_insert_with(ArcTrigger::new)
            .track();
    });
    STORE.with(|store| store.borrow().content_of(id))
}

/// The content of each of the calls `calls` came or went.
fn contents_changed(calls: impl IntoIterator<Item = u64>) {
    let triggers: Vec<ArcTrigger> = CONTENT_CHANGED.with(|triggers| {
        let triggers = triggers.borrow();
        calls
            .into_iter()
            .filter_map(|call| triggers.get(&call).cloned())
            .collect()
    });
    for trigger in triggers {
        trigger.notify();
    }
}

/// The page let go of the item `id`, a call or the result of `call`, and
/// so of the link between them.
fn content_gone(id: u64, call: Option<u64>) {
    contents_changed(std::iter::once(id).chain(call));
    CONTENT_CHANGED.with(|triggers| triggers.borrow_mut().remove(&id));
}

/// The page let go of the item `id` (the result of `call`, if it's one),
/// and of what it kept of its rows.
fn let_go(page: Page, id: u64, call: Option<u64>) {
    streaming_forget(id);
    crate::contents::let_go(id);
    content_gone(id, call);
    forget_opened(page, id);
}

/// What the reader opened of the item `id`, which the page let go of.
fn forget_opened(page: Page, id: u64) {
    for opened in [
        page.quiet_open,
        page.flipped,
        page.calls_open,
        page.doors_open,
        page.thoughts_open,
        page.thoughts_open_quiet,
    ] {
        opened.forget(id);
    }
}

/// Every item came again (a `reset`), so every content may have changed.
fn contents_all_changed() {
    let triggers = CONTENT_CHANGED.with(|triggers| std::mem::take(&mut *triggers.borrow_mut()));
    for trigger in triggers.into_values() {
        trigger.notify();
    }
}

/// Calls `listen` with each item that comes, until the page closes (the
/// settings hear Arko's answers to their commands).
pub fn on_item(listen: impl Fn(&ItemData) + 'static) {
    HEARD.with(|heard| heard.borrow_mut().push(Box::new(listen)));
}

// ----- storage -----

pub fn local_get(name: &str) -> Option<String> {
    window()
        .local_storage()
        .ok()
        .flatten()?
        .get_item(name)
        .ok()
        .flatten()
}

pub fn local_set(name: &str, value: Option<&str>) {
    if let Some(storage) = window().local_storage().ok().flatten() {
        // Private windows may refuse, and the choice lasts as long as the page.
        let _ = match value {
            Some(value) if !value.is_empty() => storage.set_item(name, value),
            _ => storage.remove_item(name),
        };
    }
}

pub fn session_get(name: &str) -> Option<String> {
    window()
        .session_storage()
        .ok()
        .flatten()?
        .get_item(name)
        .ok()
        .flatten()
}

pub fn session_set(name: &str, value: Option<&str>) {
    if let Some(storage) = window().session_storage().ok().flatten() {
        let _ = match value {
            Some(value) if !value.is_empty() => storage.set_item(name, value),
            _ => storage.remove_item(name),
        };
    }
}

// ----- requests -----

/// Sends a request, and gives its status and body, or none when Arko can't
/// be reached.
pub async fn request(method: &str, path: &str, body: Option<String>) -> Option<(u16, String)> {
    request_with(method, path, body, None).await
}

/// [`request`], which `stop` can abort, as none when it does.
pub async fn request_with(
    method: &str,
    path: &str,
    body: Option<String>,
    stop: Option<&web_sys::AbortSignal>,
) -> Option<(u16, String)> {
    let init = RequestInit::new();
    init.set_method(method);
    init.set_credentials(RequestCredentials::SameOrigin);
    init.set_signal(stop);
    if let Some(body) = body {
        let headers = web_sys::Headers::new().ok()?;
        headers.set("Content-Type", "application/json").ok()?;
        init.set_headers(&headers);
        init.set_body(&body.into());
    }
    let response = JsFuture::from(window().fetch_with_str_and_init(path, &init))
        .await
        .ok()?;
    let response: web_sys::Response = response.dyn_into().ok()?;
    let status = response.status();
    let text = match response.text() {
        Ok(promise) => JsFuture::from(promise)
            .await
            .ok()
            .and_then(|text| text.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    Some((status, text))
}

/// Gets JSON, or none. An answer that comes once the page shows another
/// feed (Arko started again) is the last one's, so it's none too.
pub async fn get_json<T: for<'a> Deserialize<'a>>(
    path: &str,
    body: Option<serde_json::Value>,
) -> Option<T> {
    let asked = feed();
    let method = if body.is_some() { "POST" } else { "GET" };
    let (status, text) = request(method, path, body.map(|body| body.to_string())).await?;
    if !(200..300).contains(&status) || feed() != asked {
        return None;
    }
    serde_json::from_str(&text).ok()
}

/// What trading the link's code came to.
#[derive(PartialEq)]
enum Login {
    Ok,
    /// The device waits for the user to let it in.
    Waiting,
    Wrong,
    Wait,
    Offline,
}

/// Trades the link's code for a session cookie. The code works once.
async fn login(key: String) -> Login {
    let body = serde_json::json!({ "key": key }).to_string();
    let stop = deadline(DEADLINE_MS);
    let signal = stop.as_ref().map(web_sys::AbortController::signal);
    match request_with("POST", "/api/session", Some(body), signal.as_ref()).await {
        Some((204, _)) => Login::Ok,
        Some((202, _)) => Login::Waiting,
        Some((429, _)) => Login::Wait,
        Some(_) => Login::Wrong,
        None => Login::Offline,
    }
}

/// How long a short request may take before it's given up.
pub const DEADLINE_MS: i32 = 20_000;

/// What aborts a request once `ms` have passed.
pub fn deadline(ms: i32) -> Option<web_sys::AbortController> {
    let stop = web_sys::AbortController::new().ok()?;
    let abort = stop.clone();
    let late = Closure::once_into_js(move || abort.abort());
    let _ =
        window().set_timeout_with_callback_and_timeout_and_arguments_0(late.unchecked_ref(), ms);
    Some(stop)
}

/// Asks whether the page's session goes on, after a request it made was
/// refused, and locks the page when it ended. Returns whether the page is
/// in.
pub(crate) async fn relogin() -> bool {
    match request("GET", "/api/session", None).await {
        Some((204, _)) => true,
        None => false,
        Some((429, _)) => {
            lock(page(), WAIT);
            false
        }
        Some(_) => {
            lock(page(), ENDED);
            false
        }
    }
}

/// Posts an action, such as a stop. A session cookie that ended is traded
/// again once. Returns whether Arko took it, and says why not in the error
/// line.
pub async fn post(path: &str, body: serde_json::Value) -> bool {
    // (Its words are the error line's while no send began since.)
    let sender = Sender::from_page();
    let body = of_feed(body, sender.feed);
    for attempt in 0..2 {
        let answer = request("POST", path, Some(body.to_string())).await;
        // What it acted on went with the feed it was pressed in.
        if feed() != sender.feed {
            return false;
        }
        let Some((status, text)) = answer else {
            sender.say(Some(
                "Not sent, because Arko is out of reach. Your text is kept.".into(),
            ));
            return false;
        };
        if status == 401 && attempt == 0 {
            if relogin().await {
                continue;
            }
            return false;
        }
        if !(200..300).contains(&status) {
            sender.say(Some(not_sent(status, &text)));
            return false;
        }
        sender.say(None);
        return true;
    }
    false
}

/// Why a request wasn't taken, from its status and the error Arko gave.
fn not_sent(status: u16, text: &str) -> String {
    #[derive(Deserialize)]
    struct Why {
        error: String,
    }
    match serde_json::from_str::<Why>(text).ok().map(|why| why.error) {
        // What Arko says in a sentence of its own.
        Some(why) if why.ends_with('.') => why,
        Some(why) => format!("Not sent ({why})."),
        // A proxy in front of Arko (Tailscale Serve, say) answers for it.
        None if matches!(status, 502..=504) => {
            "Not sent, because Arko is out of reach. Your text is kept.".into()
        }
        None => format!("Not sent ({status})."),
    }
}

/// What became of something the user sent.
#[derive(Debug, PartialEq)]
pub enum Posted {
    /// It went.
    Taken,
    /// It didn't, and the error line says why.
    Kept,
    /// Arko asks the user first, with these words (a message that continues
    /// a worker whose prompt cache expired).
    Confirm(String),
    /// It was sent from a feed the page no longer shows (Arko started
    /// again), so it's the last session's, and nothing of the page now is
    /// for it to change.
    Stale,
}

/// What became of a send, and what the error line says of it (none clears
/// it).
#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub posted: Posted,
    pub words: Option<String>,
}

impl Outcome {
    fn new(posted: Posted, words: Option<&str>) -> Self {
        Outcome {
            posted,
            words: words.map(str::to_string),
        }
    }
}

/// What the error line says when Arko didn't say what became of a send.
const UNKNOWN: &str =
    "No answer from Arko, so it may have gone. Check the transcript before you send it again.";
/// What it says of a send the last Arko refused before it started again,
/// as Arko says it when it refuses one from another feed.
const RESTARTED: &str = "Not sent, because Arko restarted. Your text is kept.";
/// What it says when the last Arko took it before it started again.
const SENT_BEFORE: &str = "Sent before Arko restarted. Your text is kept.";

thread_local! {
    /// How many sends the page began, which numbers them.
    static SENDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// One thing the user sends, and what it's sent from, the feed, and the
/// view for a send that belongs to it. What became of it is for the page
/// only while the page still shows those, and the error line is the latest
/// send's.
#[derive(Clone, Debug)]
pub struct Sender {
    id: u64,
    feed: Option<u64>,
    /// The view (a worker's, or none for the main transcript), unless what
    /// it sends is the same in every view.
    view: Option<Option<String>>,
}

impl Sender {
    /// A send of what the view the page shows holds (the message box).
    pub fn from_view() -> Self {
        Self::begin(Some(page().worker.get_untracked()))
    }

    /// A send of what's the same in every view (answers, settings).
    pub fn from_page() -> Self {
        Self::begin(None)
    }

    fn begin(view: Option<Option<String>>) -> Self {
        let id = SENDS.with(|sends| {
            sends.set(sends.get() + 1);
            sends.get()
        });
        Sender {
            id,
            feed: feed(),
            view,
        }
    }

    /// Numbers it among the page's sends, which a surface's own latest
    /// send is told by.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Whether it's still in the view it was sent from.
    fn in_its_view(&self) -> bool {
        self.view
            .as_ref()
            .is_none_or(|view| *view == page().worker.get_untracked())
    }

    /// Says `words` on the error line, while the line is still this send's, as
    /// no send began since, in the view it was sent from.
    pub fn say(&self, words: Option<String>) {
        if SENDS.with(|sends| sends.get()) == self.id && self.in_its_view() {
            page().error.set(words);
        }
    }

    /// Takes what became of it, namely its words on the error line (`say`), and
    /// what became of it for the caller's own effects, while the page shows
    /// the feed and the view it was sent from.
    pub fn take(&self, outcome: Outcome) -> Option<Posted> {
        self.say(outcome.words);
        (feed() == self.feed && self.in_its_view()).then_some(outcome.posted)
    }
}

/// `body`, sent from the feed `feed`, which Arko refuses when it isn't its
/// own.
pub(crate) fn of_feed(mut body: serde_json::Value, feed: Option<u64>) -> serde_json::Value {
    if let Some(feed) = feed {
        body["feed"] = format!("{feed:016x}").into();
    }
    body
}

/// Sends `body`, what the user sent, to `path`, naming the feed `sender`
/// sends from, and waits for what became of it however long Arko takes. A
/// session cookie that ended is traded again once.
pub async fn send(path: &str, body: serde_json::Value, sender: &Sender) -> Outcome {
    let body = of_feed(body, sender.feed);
    for attempt in 0..2 {
        let answer = request("POST", path, Some(body.to_string())).await;
        if feed() == sender.feed && attempt == 0 && matches!(answer, Some((401, _))) {
            if relogin().await {
                continue;
            }
            return Outcome::new(Posted::Kept, None);
        }
        return outcome(sender.feed, answer);
    }
    Outcome::new(Posted::Kept, None)
}

/// What became of a send from the feed `asked`, by Arko's `answer` (none
/// when Arko was out of reach). Only an answer that says Arko took it or
/// refused it says either. Once the page shows another feed it's the last
/// session's, whatever it says.
pub(crate) fn outcome(asked: Option<u64>, answer: Option<(u16, String)>) -> Outcome {
    use crate::protocol::Verdict;
    let verdict = answer
        .as_ref()
        .filter(|(status, _)| *status == 200)
        .and_then(|(_, text)| serde_json::from_str::<Verdict>(text).ok());
    if feed() != asked {
        let words = match verdict {
            Some(Verdict::Accepted { .. }) => SENT_BEFORE,
            Some(Verdict::Refused(_)) => RESTARTED,
            None => UNKNOWN,
        };
        return Outcome::new(Posted::Stale, Some(words));
    }
    match (verdict, answer) {
        (Some(Verdict::Accepted { partial, .. }), _) => Outcome {
            posted: Posted::Taken,
            words: partial.and_then(|partial| partial.words),
        },
        (Some(Verdict::Refused(refusal)), _) => match refusal.confirm {
            Some(_) => Outcome::new(Posted::Confirm(refusal.words), None),
            None => Outcome {
                posted: Posted::Kept,
                words: Some(refusal.words),
            },
        },
        // (A body Arko can't read, for one Arko couldn't take.)
        (None, Some((400, text))) => Outcome {
            posted: Posted::Kept,
            words: Some(not_sent(400, &text)),
        },
        (None, _) => Outcome::new(Posted::Kept, Some(UNKNOWN)),
    }
}

/// Locks the page, saying `why`.
fn lock(page: Page, why: &'static str) {
    WAITS.with(|waits| waits.set(waits.get() + 1));
    close_stream();
    // (A sheet or the image viewer would keep the page behind it, the lock
    // screen too.)
    page.sheet.set(None);
    page.image.set(None);
    page.locked.set(Some(why));
}

/// What the lock screen says of a session that isn't there, for a page that
/// was in or one that never was.
fn not_in() -> &'static str {
    if EVER_LIVE.with(|live| live.get()) {
        ENDED
    } else {
        NO_KEY
    }
}

// ----- the link's code and the stream -----

/// Takes the link's code from its fragment, and off the address bar.
/// Returns it when there was one.
pub fn take_key() -> Option<String> {
    // (An older page kept the code in the tab, where it's no use now.)
    session_set(OLD_KEY, None);
    let location = window().location();
    let hash = location.hash().unwrap_or_default();
    let key = hash
        .trim_start_matches('#')
        .split('&')
        .find_map(|pair| pair.strip_prefix("key="))
        .filter(|key| !key.is_empty())?
        .to_string();
    let path = location.pathname().unwrap_or_default() + &location.search().unwrap_or_default();
    if let Ok(history) = window().history() {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&path));
    }
    Some(key)
}

thread_local! {
    /// Counts the waits begun and the locks, so a wait ends once another
    /// begins or the page locks.
    static WAITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Gets in with the session cookie, or with `fresh`, a link's code that
/// just came, which trades first, then opens the stream. A device that
/// waits for the user waits until it's in.
pub async fn start(page: Page, fresh: Option<String>) {
    let traded = fresh.is_some();
    if let Some(key) = fresh {
        match login(key).await {
            Login::Ok => {
                page.locked.set(None);
                return connect(page);
            }
            Login::Waiting => return wait_until_in(page).await,
            Login::Offline => return offline(page, None),
            Login::Wait => return lock(page, WAIT),
            // A page still in goes on, and says nothing of the link.
            Login::Wrong => {}
        }
    }
    match request("GET", "/api/session", None).await {
        Some((204, _)) => {}
        Some((202, _)) => return wait_until_in(page).await,
        Some((401, _)) if traded => return lock(page, USED),
        Some((401, _)) => return lock(page, not_in()),
        Some((429, _)) => return lock(page, WAIT),
        Some((status, _)) => return offline(page, Some(format!("Arko answered {status}."))),
        None => return offline(page, None),
    }
    page.locked.set(None);
    connect(page);
}

/// Waits, on the lock screen, until the user lets this device in, then
/// opens the stream. It asks every second, and goes on asking while Arko
/// is out of reach. A device turned away, or one no one answered in time,
/// stays locked.
async fn wait_until_in(page: Page) {
    let wait = WAITS.with(|waits| {
        waits.set(waits.get() + 1);
        waits.get()
    });
    close_stream();
    page.locked.set(Some(WAITING));
    let began = js_sys::Date::now();
    loop {
        sleep(ASK_EVERY_MS).await;
        if WAITS.with(|waits| waits.get()) != wait {
            return;
        }
        let answer = request("GET", "/api/session", None).await;
        // (A new link, or a lock, while it asked.)
        if WAITS.with(|waits| waits.get()) != wait {
            return;
        }
        match answer {
            Some((204, _)) => {
                page.locked.set(None);
                return connect(page);
            }
            Some((401, _)) => {
                let late = js_sys::Date::now() - began >= WAIT_MS - 2.0 * ASK_EVERY_MS as f64;
                return lock(page, if late { NO_ANSWER } else { DENIED });
            }
            _ => {}
        }
    }
}

/// Resolves after `ms` milliseconds.
async fn sleep(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = JsFuture::from(promise).await;
}

thread_local! {
    static RETRY: RefCell<(f64, u32, i32)> = const { RefCell::new((1000.0, 0, 0)) };
}

fn offline(page: Page, why: Option<String>) {
    let (delay, failures) = RETRY.with(|retry| {
        let mut retry = retry.borrow_mut();
        retry.1 += 1;
        let delay = retry.0;
        retry.0 = (retry.0 * 2.0).min(15_000.0);
        (delay, retry.1)
    });
    // A dropped stream reconnects quietly at first, so a phone that slept
    // comes back within a second or two.
    page.connection.set(if failures > 1 {
        Connection::Offline
    } else {
        Connection::Connecting
    });
    page.problem.set(Some(why.unwrap_or_else(|| {
        if failures > 3 {
            "Arko isn’t reachable, and it may have quit. The page reconnects when it’s back.".into()
        } else {
            "Not connected. Reconnecting…".into()
        }
    })));
    let again = Closure::once_into_js(move || spawn_local(start(page, None)));
    let timer = window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(again.unchecked_ref(), delay as i32)
        .unwrap_or(0);
    RETRY.with(|retry| retry.borrow_mut().2 = timer);
}

/// Reconnects at once (Retry, or a phone back from sleep).
pub fn retry_now(page: Page) {
    RETRY.with(|retry| {
        let mut retry = retry.borrow_mut();
        window().clear_timeout_with_handle(retry.2);
        retry.0 = 1000.0;
    });
    spawn_local(start(page, None));
}

/// How long the stream has to answer a ping (ms).
const PING_WAIT: i32 = 3000;

thread_local! {
    /// When the stream last gave an event, in this device's time (ms).
    static HEARD_AT: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

/// Checks that the stream still comes through, as a phone back from sleep
/// or another app may hold one that died without a word. Arko answers a
/// ping on every stream, and without an answer in time the page connects
/// again, which starts it over from Arko's history as it is now.
pub fn check_stream(page: Page) {
    let Some(checked) = stream_source() else {
        return retry_now(page);
    };
    let asked = js_sys::Date::now();
    spawn_local(async {
        let _ = request("POST", "/api/ping", None).await;
    });
    let check = Closure::once_into_js(move || {
        let quiet = HEARD_AT.with(|heard| heard.get()) < asked;
        if quiet && stream_source() == Some(checked) {
            close_stream();
            page.connection.set(Connection::Connecting);
            retry_now(page);
        }
    });
    let _ = window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(check.unchecked_ref(), PING_WAIT);
}

fn stream_source() -> Option<EventSource> {
    STREAM.with(|stream| stream.borrow().as_ref().map(|(source, _)| source.clone()))
}

fn connect(page: Page) {
    close_stream();
    let Ok(source) = EventSource::new("/api/events") else {
        return offline(page, None);
    };
    let mut handlers = Vec::new();
    let mut on = |name: &'static str, handle: Handle| {
        let handler = Closure::<dyn FnMut(MessageEvent)>::new(move |message: MessageEvent| {
            HEARD_AT.with(|heard| heard.set(js_sys::Date::now()));
            let Some(data) = message.data().as_string() else {
                return;
            };
            take_soon(page, name, handle, data);
        });
        let _ = source.add_event_listener_with_callback(name, handler.as_ref().unchecked_ref());
        handlers.push(handler);
    };
    on("reset", on_reset);
    on("item", on_item_event);
    on("append", on_append);
    on("change", on_change);
    on("remove", on_remove);
    on("worker", on_worker);
    on("job", on_job);
    on("status", on_status);
    on("code", on_code);
    on("ping", |_, _| Ok(()));
    let error = Closure::<dyn FnMut(MessageEvent)>::new(move |_| {
        close_stream();
        // The stream may have ended with the session, so ask before retrying.
        offline(page, None);
    });
    source.set_onerror(Some(error.as_ref().unchecked_ref()));
    handlers.push(error);
    STREAM.with(|stream| *stream.borrow_mut() = Some((source, handlers)));
    load_commands(page);
}

/// What takes one of the stream's events.
type Handle = fn(Page, &str) -> Result<(), String>;

thread_local! {
    /// The stream's events that came since the last frame, in order.
    static PENDING: RefCell<Vec<(&'static str, Handle, String)>> = const { RefCell::new(Vec::new()) };
}

/// Takes the stream's event `name` with its `data` before the next frame,
/// with the others that come before it, so a burst of them lays out the
/// transcript once. A hidden page gets no frames, so it takes them as they
/// come, and a `reset`, which is the whole transcript already, is taken at
/// once.
fn take_soon(page: Page, name: &'static str, handle: Handle, data: String) {
    if name == "reset" || document().visibility_state() != web_sys::VisibilityState::Visible {
        take_pending(page);
        take_event(page, name, handle, &data);
        return;
    }
    let first = PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        pending.push((name, handle, data));
        pending.len() == 1
    });
    if first {
        let frame = Closure::once_into_js(move || take_pending(page));
        let _ = window().request_animation_frame(frame.unchecked_ref());
    }
}

/// Takes the events that wait, in the order they came.
fn take_pending(page: Page) {
    let pending = PENDING.with(|pending| std::mem::take(&mut *pending.borrow_mut()));
    for (name, handle, data) in pending {
        take_event(page, name, handle, &data);
    }
}

fn take_event(page: Page, name: &str, handle: Handle, data: &str) {
    if let Err(why) = handle(page, data) {
        // Never quietly stuck, so say what couldn't be read.
        web_sys::console::error_1(&format!("{name}: {why}").into());
        page.problem.set(Some(format!(
            "Couldn’t read Arko’s update ({name}: {why})."
        )));
    }
}

pub fn close_stream() {
    STREAM.with(|stream| {
        if let Some((source, _)) = stream.borrow_mut().take() {
            source.close();
        }
    });
}

fn load_commands(page: Page) {
    if page.commands.get_untracked().is_some() {
        return;
    }
    spawn_local(async move {
        if let Some(list) = get_json::<Vec<CommandData>>("/api/commands", None).await {
            page.commands.set(Some(list));
        }
    });
}

// ----- the stream's events -----

fn parse<T: for<'a> Deserialize<'a>>(data: &str) -> Result<T, String> {
    serde_json::from_str(data).map_err(|error| error.to_string())
}

fn new_cell(item: &ItemData) -> Cell {
    Cell {
        text: ArcRwSignal::new(item.text.clone()),
        data: ArcRwSignal::new(item.clone()),
        code: ArcRwSignal::new(0),
    }
}

fn on_reset(page: Page, data: &str) -> Result<(), String> {
    mark("arko-reset");
    #[derive(Deserialize)]
    struct Raw<'a> {
        #[serde(borrow)]
        items: Vec<&'a RawValue>,
        #[serde(default, borrow)]
        workers: Vec<&'a RawValue>,
        #[serde(default, borrow)]
        jobs: Vec<&'a RawValue>,
        #[serde(default)]
        status: Option<&'a RawValue>,
        #[serde(default, borrow)]
        feed: Option<&'a str>,
    }
    let raw: Raw = serde_json::from_str(data).map_err(|error| error.to_string())?;
    // An item that can't be read is left out, and said, rather than losing
    // the transcript.
    let mut bad = 0;
    let mut items: Vec<ItemData> = Vec::with_capacity(raw.items.len());
    let mut new_code = HashSet::new();
    for value in raw.items {
        match serde_json::from_str::<ItemData>(value.get()) {
            Ok(mut item) => {
                if crate::markdown::remember(&take_code(&mut item)) {
                    new_code.insert(item.id);
                }
                items.push(item);
            }
            Err(_) => bad += 1,
        }
    }
    let workers: Vec<WorkerData> = raw
        .workers
        .iter()
        .filter_map(|value| serde_json::from_str(value.get()).ok())
        .collect();
    let jobs: Vec<JobSummary> = raw
        .jobs
        .iter()
        .filter_map(|value| serde_json::from_str(value.get()).ok())
        .collect();
    let status: StatusData = match raw.status {
        Some(value) => parse(value.get())?,
        None => StatusData::default(),
    };
    mark("arko-parsed");
    let reset = Reset {
        feed: raw.feed.and_then(crate::store::parse_feed),
        items,
        workers,
        jobs,
        status,
        new_code,
        bad,
    };
    if take_reset(page, reset, js_sys::Date::now()) {
        load_commands(page);
    }
    // The view the history asked for meanwhile, checked against this start.
    if let Ok(state) = window().history().and_then(|history| history.state()) {
        crate::transcript::show_history_entry(page, &state);
    }
    let drawn = Closure::once_into_js(move || {
        crate::scroll::changed();
        mark("arko-transcript");
    });
    let _ = window().request_animation_frame(drawn.unchecked_ref());
    Ok(())
}

/// What a `reset` brings, read.
pub(crate) struct Reset {
    pub feed: Option<u64>,
    pub items: Vec<ItemData>,
    pub workers: Vec<WorkerData>,
    pub jobs: Vec<JobSummary>,
    pub status: StatusData,
    /// The items whose code blocks' spans came new.
    pub new_code: HashSet<u64>,
    /// How many of Arko's items couldn't be read.
    pub bad: usize,
}

/// The page takes a `reset`, come at `now`, and updates the store, the cells, the
/// status, and what the views follow. Returns whether it's of another feed
/// than the page had (Arko started again), whose items, questions, and
/// places the page let go of. Asking for the new feed's commands is the
/// caller's.
pub(crate) fn take_reset(page: Page, reset: Reset, now: f64) -> bool {
    let Reset {
        feed,
        items,
        workers,
        jobs,
        status,
        new_code,
        bad,
    } = reset;
    let switched = STORE.with(|store| store.borrow_mut().reset(feed, items, workers, jobs, now));
    let gone = STORE.with(|store| reset_cells(&store.borrow().items, &new_code, switched));
    for id in gone {
        forget_opened(page, id);
    }
    if switched {
        start_feed(page);
    }
    RETRY.with(|retry| *retry.borrow_mut() = (1000.0, 0, 0));
    page.skew.set(None);
    page.status.set(status);
    page.connection.set(Connection::Live);
    EVER_LIVE.with(|live| live.set(true));
    page.problem.set(
        (bad > 0).then(|| format!("{bad} of Arko’s items couldn’t be read, so they’re left out.")),
    );
    page.streaming.set(None);
    page.version.update(|version| *version += 1);
    page.workers.update(|version| *version += 1);
    page.jobs.update(|version| *version += 1);
    workers_all_changed();
    contents_all_changed();
    switched
}

/// The cells of a `reset`'s items. The transcript keys its rows by item, so
/// a row drawn before the reset keeps the cell it was drawn with. An item
/// the page had takes the server's version in that cell, and only a new one
/// gets a cell. Items of another feed (`switched`) are others whatever their
/// IDs, so each gets a cell of its own. `new_code` holds the items whose
/// code blocks' spans came new.
fn reset_cells(items: &[ItemData], new_code: &HashSet<u64>, switched: bool) -> Vec<u64> {
    let mut kept = CELLS.with(|cells| std::mem::take(&mut *cells.borrow_mut()));
    if switched {
        for (id, _) in kept.drain() {
            streaming_forget(id);
            crate::contents::let_go(id);
        }
    }
    let cells = items
        .iter()
        .map(|item| {
            let cell = match kept.remove(&item.id) {
                Some(cell) => {
                    refresh(&cell, item.clone(), new_code.contains(&item.id));
                    cell
                }
                None => new_cell(item),
            };
            (item.id, cell)
        })
        .collect();
    // The items the history let go of.
    let gone: Vec<u64> = kept.into_keys().collect();
    for &id in &gone {
        streaming_forget(id);
        crate::contents::let_go(id);
    }
    CELLS.with(|all| *all.borrow_mut() = cells);
    gone
}

/// The stream started another feed (Arko started again). The page lets go
/// of what it kept of the last one's items and questions, and opens at the
/// new one's latest.
fn start_feed(page: Page) {
    crate::scroll::new_feed();
    page.ask.clear();
    page.image.set(None);
    // The new Arko may be another version, with other commands.
    page.commands.set(None);
    page.feeds.update(|feeds| *feeds += 1);
    // Another feed's items have other ids.
    page.quiet_open.clear();
    page.quiet_sealed.update(HashSet::clear);
    page.counts_open.update(HashSet::clear);
    page.flipped.clear();
    page.calls_open.clear();
    page.doors_open.clear();
    page.thoughts_open.clear();
    page.thoughts_open_quiet.clear();
    crate::contents::forget();
    crate::files::forget();
}

/// Gives a cell the item as Arko has it now, setting only what changed, and
/// paints its code blocks again when their spans came (`code`).
fn refresh(cell: &Cell, item: ItemData, code: bool) {
    if cell.text.with_untracked(|text| *text != item.text) {
        cell.text.set(item.text.clone());
    }
    if cell.data.with_untracked(|data| *data != item) {
        cell.data.set(item);
    }
    if code {
        cell.code.update(|code| *code += 1);
    }
}

fn on_item_event(page: Page, data: &str) -> Result<(), String> {
    let mut item: ItemData = parse(data)?;
    let code = take_code(&mut item);
    crate::markdown::remember(&code);
    // This device's clock against Arko's, the smallest gap a new item
    // shows (the rest is the network's delay). Only a smaller gap is news
    // to the views that read the time.
    let sample = js_sys::Date::now() - item.at as f64;
    if page
        .skew
        .with_untracked(|skew| skew.is_none_or(|skew| sample < skew))
    {
        page.skew.set(Some(sample));
    }
    take_item(page, item.clone(), !code.is_empty(), js_sys::Date::now());
    HEARD.with(|heard| {
        for listen in heard.borrow().iter() {
            listen(&item);
        }
    });
    crate::scroll::changed();
    Ok(())
}

/// The page takes the item `item`, come at `now`, new or again (its code
/// blocks' spans came new with `code`), and lays out the rows again.
pub(crate) fn take_item(page: Page, item: ItemData, code: bool, now: f64) {
    let known = cell(item.id);
    match known {
        Some(cell) => {
            refresh(&cell, item.clone(), code);
            STORE.with(|store| store.borrow_mut().change(item.clone(), now));
        }
        None => {
            let trimmed = STORE.with(|store| store.borrow_mut().add(item.clone(), now));
            let gone: Vec<(u64, Option<u64>)> = CELLS.with(|cells| {
                let mut cells = cells.borrow_mut();
                cells.insert(item.id, new_cell(&item));
                trimmed
                    .into_iter()
                    .map(|id| {
                        let call = cells
                            .remove(&id)
                            .and_then(|cell| cell.data.with_untracked(|data| data.call));
                        (id, call)
                    })
                    .collect()
            });
            for (id, call) in gone {
                let_go(page, id, call);
            }
            // (As the store links a result to its call.)
            if item.kind == Kind::Result
                && let Some(call) = item.call
            {
                contents_changed([call]);
            }
        }
    }
    if matches!(item.kind, Kind::Text | Kind::Thinking) {
        page.streaming.set(Some(item.id));
    } else if page.streaming.get_untracked().is_some() && item.agent == crate::store::MAIN {
        page.streaming.set(None);
    }
    page.version.update(|version| *version += 1);
}

fn on_append(_page: Page, data: &str) -> Result<(), String> {
    let append: Append = parse(data)?;
    let now = js_sys::Date::now();
    if !STORE.with(|store| store.borrow_mut().append(append.id, &append.text, now)) {
        return Ok(());
    }
    if let Some(cell) = cell(append.id) {
        cell.text.update(|text| text.push_str(&append.text));
    }
    crate::scroll::changed();
    Ok(())
}

fn on_change(page: Page, data: &str) -> Result<(), String> {
    let mut item: ItemData = parse(data)?;
    let code = take_code(&mut item);
    crate::markdown::remember(&code);
    take_change(page, item, !code.is_empty(), js_sys::Date::now());
    crate::scroll::changed();
    Ok(())
}

/// The spans of `item`'s code blocks, for the Markdown that shows them by
/// their code. A result keeps its own with it, since they're of its
/// preview as its whole has it, and two previews of the same text may
/// differ.
fn take_code(item: &mut ItemData) -> Vec<crate::protocol::CodeSpans> {
    match item.kind {
        Kind::Result => Vec::new(),
        _ => std::mem::take(&mut item.code),
    }
}

/// The page takes a `change` of `item`, come at `now`, whose code blocks'
/// spans came new (`code`), and updates the store, its cell, and the rows of the view
/// when it moves them.
pub(crate) fn take_change(page: Page, item: ItemData, code: bool, now: f64) {
    let Some(old) = STORE.with(|store| store.borrow_mut().change(item.clone(), now)) else {
        return;
    };
    // (A call's status also says what stands at the end for the live line.)
    let moves = crate::layout::moves_rows(&old, &item, page.view.get_untracked())
        || old.status != item.status;
    if let Some(cell) = cell(item.id) {
        refresh(&cell, item, code);
    }
    if moves {
        page.version.update(|version| *version += 1);
    }
}

/// The code blocks a text finished as it streams, highlighted.
fn on_code(_page: Page, data: &str) -> Result<(), String> {
    let code: CodeData = parse(data)?;
    crate::markdown::remember(&code.code);
    if let Some(cell) = cell(code.id) {
        cell.code.update(|code| *code += 1);
    }
    Ok(())
}

fn on_remove(page: Page, data: &str) -> Result<(), String> {
    let removed: Removed = parse(data)?;
    if STORE.with(|store| store.borrow_mut().remove(removed.id)) {
        let call = CELLS
            .with(|cells| cells.borrow_mut().remove(&removed.id))
            .and_then(|cell| cell.data.with_untracked(|data| data.call));
        let_go(page, removed.id, call);
        page.version.update(|version| *version += 1);
    }
    Ok(())
}

fn on_worker(page: Page, data: &str) -> Result<(), String> {
    let summary: WorkerData = parse(data)?;
    let id = summary.id.clone();
    STORE.with(|store| store.borrow_mut().worker(summary));
    worker_changed(&id);
    page.workers.update(|version| *version += 1);
    Ok(())
}

fn on_job(page: Page, data: &str) -> Result<(), String> {
    let summary: JobSummary = parse(data)?;
    STORE.with(|store| store.borrow_mut().job(summary));
    page.jobs.update(|version| *version += 1);
    Ok(())
}

fn on_status(page: Page, data: &str) -> Result<(), String> {
    let status: StatusData = parse(data)?;
    if !status.working {
        page.streaming.set(None);
    }
    page.status.set(status);
    Ok(())
}

/// A mark on the page's timeline, for timing it.
pub fn mark(name: &str) {
    if let Some(performance) = window().performance() {
        let _ = performance.mark(name);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::CallStatus;
    use crate::store::MAIN;
    use crate::store::tests::item;

    /// A page away while a call ended and the next began gets both in the
    /// `reset` it connects again with, and the row it drew for the call
    /// before then shows the call ended.
    #[test]
    fn a_reset_brings_the_rows_drawn_before_it_to_the_servers_items() {
        let none = HashSet::new();
        let mut wait = item(5, Kind::Call, MAIN, "wait_for_agents");
        wait.status = Some(CallStatus::Running);
        let mut text = item(4, Kind::Text, MAIN, "Waiting");
        reset_cells(&[text.clone(), wait.clone()], &none, false);
        // The rows keep the cells they were drawn with.
        let drawn_wait = cell(5).unwrap();
        let drawn_text = cell(4).unwrap();

        wait.status = Some(CallStatus::Ok);
        wait.outcome = Some("r1 finished".into());
        text.text.push_str(" for the worker.");
        let mut shell = item(6, Kind::Call, MAIN, "cargo build");
        shell.status = Some(CallStatus::Running);
        let text_code = HashSet::from([4]);
        reset_cells(
            &[text.clone(), wait.clone(), shell.clone()],
            &text_code,
            false,
        );
        assert_eq!(drawn_wait.data.get_untracked(), wait);
        assert_eq!(drawn_text.text.get_untracked(), text.text);
        assert_eq!(drawn_text.data.get_untracked(), text);
        assert_eq!(cell(6).unwrap().data.get_untracked(), shell);
        // Only the text whose code blocks' spans came new paints them again.
        assert_eq!(drawn_text.code.get_untracked(), 1);
        assert_eq!(drawn_wait.code.get_untracked(), 0);

        // An item the history no longer has loses its cell.
        reset_cells(std::slice::from_ref(&shell), &none, false);
        assert!(cell(5).is_none() && cell(4).is_none());
        assert_eq!(cell(6).unwrap().data.get_untracked(), shell);
    }

    /// The workers' triggers are those of the workers something shows, however
    /// many came and went over resets, and a view that shows one still hears
    /// its changes.
    #[test]
    fn worker_triggers_stay_bounded_over_resets() {
        let owner = Owner::new();
        owner.with(|| {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicUsize, Ordering};
            let runs = Arc::new(AtomicUsize::new(0));
            let shown = Memo::new({
                let runs = runs.clone();
                move |_| {
                    track_worker("r0");
                    runs.fetch_add(1, Ordering::Relaxed);
                }
            });
            shown.get();
            for at in 1..=50 {
                // A row of another worker, drawn then gone.
                let gone = Memo::new(move |_| track_worker(&format!("r{at}")));
                gone.get();
                gone.dispose();
                workers_all_changed();
                shown.get();
            }
            let tracked: Vec<String> =
                WORKER_CHANGED.with(|triggers| triggers.borrow().keys().cloned().collect());
            assert_eq!(tracked, ["r0"]);
            let before = runs.load(Ordering::Relaxed);
            worker_changed("r0");
            shown.get();
            assert_eq!(runs.load(Ordering::Relaxed), before + 1);
        });
    }

    /// A call's row follows its own content alone. It hears its result come
    /// and go, and not the items that come for other rows, which a long
    /// transcript's thousand calls would each hear again.
    #[test]
    fn a_call_hears_its_own_content_alone() {
        let owner = Owner::new();
        owner.with(|| {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicUsize, Ordering};
            let page = crate::testing::page();
            let calls = vec![
                item(1, Kind::Call, MAIN, "cat a.rs"),
                item(2, Kind::Call, MAIN, "cat b.rs"),
            ];
            take_reset(page, reset_of(0xa, calls, Vec::new()), 0.0);
            let runs = Arc::new(AtomicUsize::new(0));
            let content = Memo::new({
                let runs = runs.clone();
                move |_| {
                    runs.fetch_add(1, Ordering::Relaxed);
                    content_of(1)
                }
            });
            assert_eq!(content.get(), None);
            let result = |id, call| {
                let mut result = item(id, Kind::Result, MAIN, "fn main() {}");
                result.call = Some(call);
                result
            };
            take_item(page, item(3, Kind::Text, MAIN, "Reading."), false, 0.0);
            take_item(page, result(4, 2), false, 0.0);
            assert_eq!(content.get(), None);
            assert_eq!(runs.load(Ordering::Relaxed), 1);

            take_item(page, result(5, 1), false, 0.0);
            assert_eq!(content.get(), Some(5));
            on_remove(page, r#"{"id": 5}"#).unwrap();
            assert_eq!(content.get(), None);
            assert_eq!(runs.load(Ordering::Relaxed), 3);

            // A call the page let go of follows nothing.
            take_reset(page, reset_of(0xa, Vec::new(), Vec::new()), 0.0);
            assert_eq!(content.get(), None);
            assert!(CONTENT_CHANGED.with(|triggers| triggers.borrow().is_empty()));
        });
    }

    /// A call the page lets go of at its cap takes with it what the page
    /// kept for its rows, what was opened of it, and its content's trigger.
    #[test]
    fn a_trimmed_call_leaves_nothing_behind() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            let call = item(1, Kind::Call, MAIN, "cat a.rs");
            take_reset(page, reset_of(0xa, vec![call], Vec::new()), 0.0);
            let sets = [
                page.quiet_open,
                page.flipped,
                page.calls_open,
                page.doors_open,
            ];
            // Its rows follow its content and whether it's open, and it is.
            let followed = Memo::new(move |_| {
                content_of(1);
                sets.iter().filter(|opened| opened.contains(1)).count()
            });
            followed.get();
            for opened in sets {
                opened.set(1, true);
            }
            assert_eq!(followed.get(), 4);
            for id in 2..=crate::store::BUDGET as u64 + 1 {
                take_item(page, item(id, Kind::Text, MAIN, "More."), false, 0.0);
            }
            assert!(cell(1).is_none());
            assert!(sets.iter().all(|opened| !opened.keeps(1)));
            assert!(!CONTENT_CHANGED.with(|triggers| triggers.borrow().contains_key(&1)));
        });
    }

    /// A `reset` of `feed` with `items` and `workers`.
    pub fn reset_of(feed: u64, items: Vec<ItemData>, workers: Vec<WorkerData>) -> Reset {
        Reset {
            feed: Some(feed),
            items,
            workers,
            jobs: Vec::new(),
            status: StatusData::default(),
            new_code: HashSet::new(),
            bad: 0,
        }
    }

    /// A tab that opens the link of an Arko started again gets that feed's
    /// items, whose IDs the last one gave too. Each gets a cell of its own,
    /// and a row drawn before keeps what it showed until it goes. The same
    /// feed again (a phone back from sleep) keeps the cells.
    #[test]
    fn a_tab_switched_to_a_restarted_arko_draws_its_items_new() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            let text = item(1, Kind::Text, MAIN, "Hello");
            let call = item(2, Kind::Call, MAIN, "ls");
            let a = vec![text.clone(), call.clone()];
            assert!(!take_reset(page, reset_of(0xa, a, Vec::new()), 0.0));
            let drawn = (cell(1).unwrap(), cell(2).unwrap());
            let mut longer = text.clone();
            longer.text.push_str(" again");
            let again = vec![longer.clone(), call.clone()];
            assert!(!take_reset(page, reset_of(0xa, again, Vec::new()), 0.0));
            assert_eq!(drawn.0.data.get_untracked(), longer);

            let b_call = item(1, Kind::Call, MAIN, "cargo test");
            let b_user = item(2, Kind::User, MAIN, "Hi");
            let b = vec![b_call.clone(), b_user.clone()];
            assert!(take_reset(page, reset_of(0xb, b, Vec::new()), 0.0));
            assert_eq!(cell(1).unwrap().data.get_untracked(), b_call);
            assert_eq!(cell(2).unwrap().data.get_untracked(), b_user);
            assert_eq!(drawn.0.data.get_untracked(), longer);
            assert_eq!(drawn.1.data.get_untracked(), call);
            assert_eq!(feed(), Some(0xb));
        });
    }

    /// The same feed again keeps what the page has of its questions and its
    /// reader's place. Another feed's start lets go of them, opens at the
    /// latest, asks for its commands again, and moves `feeds`, which the
    /// approval tray, the Continue question, and the settings follow.
    #[test]
    fn a_new_feed_lets_go_of_the_last_ones_questions_and_places() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            let items = || {
                vec![
                    item(1, Kind::User, MAIN, "go"),
                    item(2, Kind::Text, MAIN, "ok"),
                ]
            };
            take_reset(page, reset_of(0xa, items(), Vec::new()), 0.0);
            let ask = page.ask;
            let kept = || {
                ask.attached.set(vec!["q1".into()]);
                ask.seen.set(vec!["q1".into()]);
                ask.drafts.update(|drafts| {
                    drafts.insert("q1".into(), Default::default());
                });
                ask.answering.set(vec!["q1".into()]);
                ask.focused.set(Some("q1".into()));
                ask.panel.set(true);
                ask.note.set(Some("Sent.".into()));
                page.commands.set(Some(Vec::new()));
            };
            kept();
            take_reset(page, reset_of(0xa, items(), Vec::new()), 0.0);
            assert_eq!(page.feeds.get_untracked(), 0);
            assert_eq!(ask.attached.get_untracked(), ["q1"]);
            assert_eq!(ask.seen.get_untracked(), ["q1"]);
            assert!(
                ask.drafts
                    .with_untracked(|drafts| drafts.contains_key("q1"))
            );
            assert!(ask.panel.get_untracked());
            assert!(page.commands.get_untracked().is_some());

            assert!(take_reset(page, reset_of(0xb, items(), Vec::new()), 0.0));
            assert_eq!(page.feeds.get_untracked(), 1);
            assert!(ask.attached.get_untracked().is_empty());
            assert!(ask.seen.get_untracked().is_empty());
            assert!(ask.drafts.with_untracked(HashMap::is_empty));
            assert!(ask.answering.get_untracked().is_empty());
            assert_eq!(ask.focused.get_untracked(), None);
            assert!(!ask.panel.get_untracked());
            assert_eq!(ask.note.get_untracked(), None);
            assert_eq!(crate::scroll::choice(), crate::scroll::Choice::Follow);
            assert_eq!(page.commands.get_untracked(), None);
        });
    }

    /// Answers for tests, namely Arko took it, Arko asks first, and Arko refused it.
    fn accepted() -> Option<(u16, String)> {
        let verdict = crate::protocol::Verdict::accepted(crate::protocol::Delivery::Turn, Some(3));
        Some((200, serde_json::to_string(&verdict).unwrap()))
    }

    fn refused(confirm: bool) -> Option<(u16, String)> {
        use crate::protocol::{Confirm, Refusal, RefusalKind, Verdict};
        let mut verdict = Verdict::refused(
            RefusalKind::Uncached {
                worker: "r1".into(),
            },
            "Continue r1?",
        );
        if confirm && let Verdict::Refused(Refusal { confirm, .. }) = &mut verdict {
            *confirm = Some(Confirm::ContinueUncached);
        }
        Some((200, serde_json::to_string(&verdict).unwrap()))
    }

    /// What an answer says, for the feed the page shows and for the last
    /// one (Arko started again). Only an answer that says Arko took it or
    /// refused it says either, so no answer, or one Arko didn't give, is
    /// unknown for both.
    #[test]
    fn an_answer_says_what_became_of_a_send_only_when_arko_said() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            let said = |posted, words: Option<&str>| Outcome::new(posted, words);
            take_reset(page, reset_of(0xa, Vec::new(), Vec::new()), 0.0);
            assert_eq!(outcome(Some(0xa), accepted()), said(Posted::Taken, None));
            assert_eq!(
                outcome(Some(0xa), refused(true)),
                said(Posted::Confirm("Continue r1?".into()), None)
            );
            assert_eq!(
                outcome(Some(0xa), refused(false)),
                said(Posted::Kept, Some("Continue r1?"))
            );
            assert_eq!(outcome(Some(0xa), None), said(Posted::Kept, Some(UNKNOWN)));
            let proxy = Some((502, String::new()));
            assert_eq!(
                outcome(Some(0xa), proxy.clone()),
                said(Posted::Kept, Some(UNKNOWN))
            );

            take_reset(page, reset_of(0xb, Vec::new(), Vec::new()), 0.0);
            assert_eq!(
                outcome(Some(0xa), accepted()),
                said(Posted::Stale, Some(SENT_BEFORE))
            );
            assert_eq!(
                outcome(Some(0xa), refused(true)),
                said(Posted::Stale, Some(RESTARTED))
            );
            assert_eq!(outcome(Some(0xa), None), said(Posted::Stale, Some(UNKNOWN)));
            let failed = Some((500, String::new()));
            assert_eq!(
                outcome(Some(0xa), failed),
                said(Posted::Stale, Some(UNKNOWN))
            );
        });
    }

    /// What became of a send is the page's only while it owns it. The error
    /// line is the latest send's, in the view it was sent from, so an
    /// earlier send's answer that comes later, or a wait's "Still sending",
    /// leaves a newer one's words. A send from a view stops being the
    /// page's in another view, and any send in another feed.
    #[test]
    fn a_sends_outcome_is_the_pages_only_while_it_owns_it() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            take_reset(page, reset_of(0xa, Vec::new(), Vec::new()), 0.0);
            let kept = |words: &str| Outcome::new(Posted::Kept, Some(words));
            let error = || page.error.get_untracked();

            // Two sends, answered out of order.
            let first = Sender::from_view();
            let second = Sender::from_view();
            assert_eq!(second.take(kept("Second.")), Some(Posted::Kept));
            assert_eq!(first.take(kept("First.")), Some(Posted::Kept));
            assert_eq!(error().as_deref(), Some("Second."));
            // The first one's wait, and the second's while an answer began.
            first.say(Some("Still sending.".into()));
            let answer = Sender::from_page();
            second.say(Some("Still sending.".into()));
            assert_eq!(error().as_deref(), Some("Second."));
            answer.say(None);
            assert_eq!(error(), None);

            // Another view, so the message box's send is no longer the page's,
            // and an answer's still is.
            let message = Sender::from_view();
            page.worker.set(Some("r1".into()));
            assert_eq!(message.take(kept("Not sent.")), None);
            assert_eq!(error(), None);
            let answer = Sender::from_page();
            assert_eq!(answer.take(kept("Not open.")), Some(Posted::Kept));
            assert_eq!(error().as_deref(), Some("Not open."));
            page.worker.set(None);

            // Arko started again, so nothing of the page is its own, and the
            // error line says what's known.
            let message = Sender::from_view();
            take_reset(page, reset_of(0xb, Vec::new(), Vec::new()), 0.0);
            assert_eq!(message.take(outcome(Some(0xa), None)), None);
            assert_eq!(error().as_deref(), Some(UNKNOWN));
        });
    }

    /// A text's row drawn again (its item became another kind) hears when
    /// its text stops streaming, though the row it took the place of went
    /// after it was drawn. Once the page lets go of the item, nothing hears
    /// of it.
    #[test]
    fn a_row_drawn_again_hears_whether_it_streams() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            let text = item(5, Kind::Text, MAIN, "Done");
            take_reset(page, reset_of(0xa, vec![text], Vec::new()), 0.0);
            page.streaming.set(Some(5));
            crate::testing::run_effects();
            let row = || {
                let row = Owner::new();
                let streams = row.with(|| streams(5));
                assert!(streams.get());
                (row, streams)
            };
            let (old, _) = row();
            let (_new, again) = row();
            old.cleanup();
            page.streaming.set(None);
            crate::testing::run_effects();
            assert!(!again.get());
            page.streaming.set(Some(5));
            crate::testing::run_effects();
            assert!(again.get());

            // The history let go of item 5, so what hears of it is no more.
            page.streaming.set(None);
            crate::testing::run_effects();
            assert!(!again.get());
            take_reset(page, reset_of(0xa, Vec::new(), Vec::new()), 0.0);
            page.streaming.set(Some(5));
            crate::testing::run_effects();
            assert!(!again.get());
        });
    }
}
