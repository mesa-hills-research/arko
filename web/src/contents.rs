//! A call's content, as an open row shows it: a read's lines with their
//! numbers muted, an edit's diff in the diff's colours, a command's output,
//! a message's text, another tool's result muted, each in its first lines
//! and the door to the rest, which Arko gives whole on demand
//! (`/api/result/{id}`). The lines read as the terminal reads them
//! ([`crate::content`]).
//!
//! A content counts its rows as they're laid out, a line that wraps as
//! many. One of 17 rows or fewer shows whole. A longer one shows 16 and a
//! door that counts the rest ("… 24 more lines"). Where Arko's preview
//! leaves some out, the page asks for the whole as the door nears the view
//! and lays it out out of sight to count it. Till then the door says "…
//! more lines" in the same row, and a click opens the whole either way.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use crate::app::{page, request};
use crate::content::{self, Line, Mark};
use crate::markdown;
use crate::protocol::{CodeSpans, ContentKind, ItemData, ResultData};

/// The rows a content shows closed before its door.
const SHOWN_ROWS: usize = content::PREVIEW_LINES;

/// The height of a content's row, in CSS pixels (`.holds .held` in
/// app.css).
const ROW_PX: f64 = 18.0;

/// How near the view a door comes before the page asks for its whole, as
/// a margin around the transcript (CSS).
const NEAR: &str = "100% 0px";

/// The last line of a content shown whole, which shows its first lines
/// again, as the terminal says it.
const SHOW_LESS: &str = "↑ show the first lines only";

/// The door of a content whose whole Arko no longer keeps.
const GONE: &str = "No longer kept";

/// The door of a content whose whole didn't come, which tries again.
const FAILED: &str = "Couldn’t load the rest. Try again";

/// The bytes of whole contents the page keeps, the latest asked for.
const WHOLES_KEPT: usize = 8 * 1024 * 1024;

/// The whole contents Arko gave, by their result's ID, in the order they
/// came, within [`WHOLES_KEPT`].
#[derive(Default)]
struct Wholes {
    texts: HashMap<u64, Rc<String>>,
    order: VecDeque<u64>,
    bytes: usize,
}

impl Wholes {
    fn get(&self, id: u64) -> Option<Rc<String>> {
        self.texts.get(&id).cloned()
    }

    /// Keeps the whole `text` of the result `id`, and lets go of the oldest
    /// past the budget.
    fn keep(&mut self, id: u64, text: String) {
        self.let_go(id);
        self.bytes += text.len();
        self.texts.insert(id, Rc::new(text));
        self.order.push_back(id);
        while self.bytes > WHOLES_KEPT && self.order.len() > 1 {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(text) = self.texts.remove(&oldest) {
                self.bytes -= text.len();
            }
        }
    }

    fn let_go(&mut self, id: u64) {
        if let Some(text) = self.texts.remove(&id) {
            self.bytes -= text.len();
            self.order.retain(|kept| *kept != id);
        }
    }
}

thread_local! {
    static WHOLES: RefCell<Wholes> = RefCell::new(Wholes::default());
    /// How each content shows closed, by its result's ID, as last measured.
    static MEASURED: RefCell<HashMap<u64, Rc<Measured>>> = RefCell::new(HashMap::new());
}

/// Forgets the whole contents, for another feed.
pub fn forget() {
    WHOLES.with(|wholes| *wholes.borrow_mut() = Wholes::default());
    MEASURED.with(|measured| measured.borrow_mut().clear());
}

/// Lets go of the whole content of the item `id`, which the page no longer
/// keeps.
pub fn let_go(id: u64) {
    WHOLES.with(|wholes| wholes.borrow_mut().let_go(id));
    MEASURED.with(|measured| measured.borrow_mut().remove(&id));
}

/// The whole content of the result `id`, once Arko gave it.
fn whole(id: u64) -> Option<Rc<String>> {
    WHOLES.with(|wholes| wholes.borrow().get(id))
}

/// What a request for a whole content came to.
#[derive(Debug, PartialEq)]
enum Fetched {
    Whole(ResultData),
    /// Arko no longer keeps it.
    Gone,
    /// It didn't come (the connection, or Arko failed), which another try
    /// may change.
    Failed,
}

/// What Arko's `answer` to a request for a whole content (its status and
/// body, or none when the request failed) says.
fn fetched(answer: Option<(u16, String)>) -> Fetched {
    match answer {
        Some((200..=299, body)) => {
            serde_json::from_str(&body).map_or(Fetched::Failed, Fetched::Whole)
        }
        Some((404, _)) => Fetched::Gone,
        _ => Fetched::Failed,
    }
}

/// How a content shows closed, measured at one width.
#[derive(Debug, Clone, PartialEq)]
struct Measured {
    /// The width of its lines, in CSS pixels.
    width: f64,
    /// The text it measured, by its length, and whether that was its whole.
    len: usize,
    whole: bool,
    /// The rows of its whole, where it measured that.
    rows: Option<usize>,
    /// The start of the text it measured that shows closed, the whole where
    /// it has a door's worth of rows or fewer, else its first 16 rows.
    shown: Rc<String>,
}

/// How the content of the result `id` shows closed, as last measured.
fn measured(id: u64) -> Option<Rc<Measured>> {
    MEASURED.with(|measured| measured.borrow().get(&id).cloned())
}

/// The door of a closed content whose preview leaves some out (`partial`)
/// or not, and whose whole takes `rows` rows where it's measured. `None`
/// where it shows whole, else the lines it opens where they're counted.
fn door_of(partial: bool, rows: Option<usize>) -> Option<Option<usize>> {
    match rows {
        Some(rows) if content::shows_whole(rows) => None,
        Some(rows) => Some(Some(rows - SHOWN_ROWS)),
        None => partial.then_some(None),
    }
}

/// The rows the lines of a content (`held`) take, as laid out, or `None`
/// while they aren't.
fn rows_of(held: &web_sys::Element) -> Option<usize> {
    let first = held.first_element_child()?.get_bounding_client_rect();
    let last = held.last_element_child()?.get_bounding_client_rect();
    let height = last.bottom() - first.top();
    (height > 0.0).then(|| (height / ROW_PX).round() as usize)
}

/// The text nodes under `node`, in order, with their lengths in UTF-16
/// units, as a range counts them.
fn texts(node: &web_sys::Node, out: &mut Vec<(web_sys::Node, u32)>) {
    let children = node.child_nodes();
    for at in 0..children.length() {
        let Some(child) = children.item(at) else {
            continue;
        };
        if child.node_type() == web_sys::Node::TEXT_NODE {
            let units = child
                .text_content()
                .unwrap_or_default()
                .encode_utf16()
                .count() as u32;
            if units > 0 {
                out.push((child, units));
            }
        } else {
            texts(&child, out);
        }
    }
}

/// Where in `element`'s text, in UTF-16 units, the first character laid out
/// at or below `limit` (a client y) is.
fn first_below(element: &web_sys::Element, limit: f64) -> Option<usize> {
    let mut nodes = Vec::new();
    texts(element, &mut nodes);
    let total: u32 = nodes.iter().map(|(_, units)| units).sum();
    let range = document().create_range().ok()?;
    let top = |at: u32| -> Option<f64> {
        let mut before = 0;
        for (node, units) in &nodes {
            if at < before + units {
                range.set_start(node, at - before).ok()?;
                range.set_end(node, at - before + 1).ok()?;
                return Some(range.get_bounding_client_rect().top());
            }
            before += units;
        }
        None
    };
    let (mut low, mut high) = (0, total);
    while low < high {
        let middle = (low + high) / 2;
        if top(middle)? >= limit {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Some(low as usize)
}

/// The bytes of `text` in its first `units` UTF-16 units, at the start of
/// a character.
fn bytes_in(text: &str, units: usize) -> usize {
    let mut counted = 0;
    for (at, character) in text.char_indices() {
        counted += character.len_utf16();
        if counted > units {
            return at;
        }
    }
    text.len()
}

/// The start of a content's `text` of `kind`, laid out as `held`'s lines,
/// that its first `rows` rows show, cut where a line goes on below them.
fn cut_at(held: &web_sys::Element, kind: ContentKind, text: &str, rows: usize) -> Option<usize> {
    let lines = held.children();
    let limit =
        lines.item(0)?.get_bounding_client_rect().top() + rows as f64 * ROW_PX - ROW_PX / 2.0;
    let mut start = 0;
    let mut kept = 0;
    for (at, source) in text.split('\n').enumerate() {
        let line = lines.item(at as u32)?;
        let rect = line.get_bounding_client_rect();
        if rect.top() >= limit {
            break;
        }
        if rect.bottom() <= limit + ROW_PX / 2.0 {
            kept = start + source.len();
            start += source.len() + 1;
            continue;
        }
        // (Its words, without the number or mark before them.)
        let words = match kind {
            ContentKind::Lines | ContentKind::Diff => match content::line(kind, source) {
                Line::Numbered { text, .. } | Line::Plain(text) => text,
            },
            _ => source,
        };
        let element = line.query_selector(".text").ok().flatten().unwrap_or(line);
        let lead = words.as_ptr() as usize - source.as_ptr() as usize;
        let units = first_below(&element, limit)?;
        kept = start + lead + bytes_in(words, units);
        break;
    }
    Some(kept)
}

/// Lays out a content's `text` of `kind` out of sight in `holds` (its
/// box), as wide as its lines show, and measures how it shows closed,
/// `whole` where the text is its whole.
fn measure(
    holds: &web_sys::Element,
    kind: ContentKind,
    text: &str,
    numbers: Option<usize>,
    code: &[CodeSpans],
    whole: bool,
    width: f64,
) -> Option<Measured> {
    let shelf: web_sys::HtmlElement = document().create_element("div").ok()?.dyn_into().ok()?;
    shelf.set_class_name("measure");
    holds.append_child(&shelf).ok()?;
    let (laid, code) = (text.to_string(), code.to_vec());
    let mounted = leptos::mount::mount_to(shelf.clone(), move || {
        lines_view(kind, &laid, numbers, &code)
    });
    let made = shelf.first_element_child().and_then(|held| {
        let rows = rows_of(&held)?;
        let shown = match whole && content::shows_whole(rows) {
            true => text.len(),
            false => cut_at(&held, kind, text, SHOWN_ROWS)?,
        };
        Some(Measured {
            width,
            len: text.len(),
            whole,
            rows: whole.then_some(rows),
            shown: Rc::new(text[..shown].to_string()),
        })
    });
    drop(mounted);
    shelf.remove();
    made
}

/// The highlighting of `shown`, the start of a content's `text` of
/// `kind`, from the spans of `text`'s code (in `code` or kept by its
/// hash), cut to it.
fn shown_code(kind: ContentKind, shown: &str, text: &str, code: &[CodeSpans]) -> Vec<CodeSpans> {
    let (Some(cut), Some(of_text)) = (content::code(kind, shown), content::code(kind, text)) else {
        return Vec::new();
    };
    let Some(spans) = markdown::spans_of(&of_text, code).filter(|_| of_text.starts_with(&cut))
    else {
        return Vec::new();
    };
    let end = cut.len() as u32;
    let spans = spans
        .iter()
        .filter(|[start, ..]| *start < end)
        .map(|&[start, stop, name]| [start, stop.min(end), name])
        .collect();
    vec![CodeSpans {
        hash: crate::protocol::code_hash(&cut),
        spans,
    }]
}

/// The content of the result `data` (a `result` item), with its door.
pub fn content_view(data: RwSignal<ItemData>) -> impl IntoView {
    let page = page();
    let id = data.with_untracked(|item| item.id);
    // A fetch under way, and how the last one went.
    let asking = RwSignal::new(false);
    let state = RwSignal::new(None::<Fetched>);
    // The reader clicked the door while its whole was on its way.
    let wanted = StoredValue::new(false);
    // Each whole that came and each measure, since the page's stores of
    // them aren't reactive.
    let came = RwSignal::new(0u32);
    let remeasured = RwSignal::new(0u32);
    // Whether the door is near the view.
    let near = StoredValue::new(false);
    let shown = NodeRef::<leptos::html::Div>::new();
    let door = NodeRef::<leptos::html::Button>::new();
    // Whether its preview leaves some out, so its whole comes from Arko.
    let partial = move || data.with(|item| item.more.is_some());
    let kept = move || {
        came.track();
        whole(id)
    };
    let closed = move || {
        remeasured.track();
        measured(id)
    };
    let open = move || page.doors_open.contains(id) && (!partial() || kept().is_some());
    let gone = move || state.with(|state| matches!(state, Some(Fetched::Gone)));
    let door_says = Memo::new(move |_| door_of(partial(), closed().and_then(|closed| closed.rows)));
    let has_door = Memo::new(move |_| door_says.get().is_some());
    let lines = move || {
        let open = open();
        let closed = closed();
        let whole = open.then(kept).flatten();
        data.with(|item| {
            let kind = item.content.unwrap_or(ContentKind::Muted);
            match (&whole, &closed) {
                (Some(whole), _) => lines_view(kind, whole, item.number_width, &[]),
                // (Measured, the rows it shows and no more.)
                (None, Some(closed)) if !open => {
                    let text = match closed.whole && partial() {
                        true => kept().unwrap_or_default(),
                        false => Rc::new(item.text.clone()),
                    };
                    let code = shown_code(kind, &closed.shown, &text, &item.code);
                    lines_view(kind, &closed.shown, item.number_width, &code)
                }
                _ => lines_view(kind, &item.text, item.number_width, &item.code),
            }
        })
    };
    // (The door goes below what shows, so the content's lines, the element
    // before it, keep their place as it opens or closes.)
    let keep = move |closes: bool| {
        let (Some(lines), Some(door)) = (shown.get_untracked(), door.get_untracked()) else {
            return;
        };
        if door.is_connected() {
            crate::scroll::door_toggles(&lines, &door, closes);
        }
    };
    // Asks Arko for the whole, to open it where the reader `clicked`, else
    // to count its rows.
    let fetch = move |clicked: bool| {
        if clicked {
            wanted.set_value(true);
            state.set(None);
        }
        if asking.get_untracked() {
            return;
        }
        asking.set(true);
        spawn_local(async move {
            let asked = crate::app::feed();
            let answer = request("GET", &format!("/api/result/{id}"), None).await;
            asking.set(false);
            // (Another feed's item of that ID is another.)
            if crate::app::feed() != asked {
                return;
            }
            let wants = wanted.try_get_value().unwrap_or(false);
            wanted.try_set_value(false);
            match fetched(answer) {
                Fetched::Whole(result) => {
                    markdown::remember(&result.code);
                    WHOLES.with(|wholes| wholes.borrow_mut().keep(id, result.text));
                    state.set(None);
                    if wants {
                        // (Where the lines are now, which the reader may
                        // have scrolled meanwhile.)
                        keep(false);
                        page.doors_open.set(id, true);
                    }
                    came.update(|came| *came += 1);
                }
                // (A door the reader didn't click goes on saying there's
                // more, and a click asks again.)
                Fetched::Failed if !wants => {}
                other => state.set(Some(other)),
            }
        });
    };
    // Measures how it shows closed where it isn't measured at its width, or
    // was from its preview and its whole came since.
    let settle = move || {
        let Some(holder) = shown.get_untracked() else {
            return;
        };
        let width = holder.get_bounding_client_rect().width();
        let Some(holds) = holder.parent_element() else {
            return;
        };
        if !holder.is_connected() || width <= 0.0 || page.doors_open.contains_untracked(id) {
            return;
        }
        let (partial, kind, numbers) = data.with_untracked(|item| {
            let kind = item.content.unwrap_or(ContentKind::Muted);
            (item.more.is_some(), kind, item.number_width)
        });
        let whole = whole(id);
        let text = match (&whole, partial) {
            (Some(whole), true) => whole.clone(),
            _ => Rc::new(data.with_untracked(|item| item.text.clone())),
        };
        let is_whole = !partial || whole.is_some();
        let done = measured(id).is_some_and(|closed| {
            closed.width == width && closed.len == text.len() && closed.whole == is_whole
        });
        if !done {
            let code = match is_whole && partial {
                true => Vec::new(),
                false => data.with_untracked(|item| item.code.clone()),
            };
            if let Some(closed) = measure(&holds, kind, &text, numbers, &code, is_whole, width) {
                MEASURED.with(|measured| measured.borrow_mut().insert(id, Rc::new(closed)));
                remeasured.update(|count| *count += 1);
                crate::scroll::changed();
            }
        }
        // (Its count is of the whole, which it asks for where it lost it.)
        if !is_whole && near.get_value() && state.with_untracked(Option::is_none) {
            fetch(false);
        }
    };
    // A whole that came is measured at once.
    Effect::new(move |before: Option<()>| {
        came.track();
        if before.is_some() {
            settle();
        }
    });
    let resize = StoredValue::new_local(None::<(web_sys::ResizeObserver, Closure<dyn FnMut()>)>);
    let nearing = StoredValue::new_local(
        None::<(
            web_sys::IntersectionObserver,
            Closure<dyn FnMut(js_sys::Array)>,
        )>,
    );
    Effect::new(move |_| {
        let Some(holder) = shown.get() else {
            return;
        };
        if resize.with_value(Option::is_none) {
            let callback = Closure::<dyn FnMut()>::new(settle);
            let Ok(observer) = web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref())
            else {
                return;
            };
            resize.set_value(Some((observer, callback)));
        }
        resize.with_value(|resize| {
            if let Some((observer, _)) = resize {
                observer.observe(&holder);
            }
        });
    });
    // A door that nears the view asks for the whole, to count it.
    Effect::new(move |_| {
        let Some(door) = door.get() else {
            return;
        };
        nearing.update_value(|previous| {
            if let Some((observer, _)) = previous.take() {
                observer.disconnect();
            }
        });
        if !data.with_untracked(|item| item.more.is_some()) {
            return;
        }
        let callback = Closure::<dyn FnMut(js_sys::Array)>::new(move |entries: js_sys::Array| {
            let Some(entry) = entries
                .iter()
                .last()
                .and_then(|entry| entry.dyn_into::<web_sys::IntersectionObserverEntry>().ok())
            else {
                return;
            };
            near.set_value(entry.is_intersecting());
            if entry.is_intersecting()
                && whole(id).is_none()
                && state.with_untracked(Option::is_none)
            {
                fetch(false);
            }
        });
        let options = web_sys::IntersectionObserverInit::new();
        options.set_root(document().get_element_by_id("log").as_ref());
        options.set_root_margin(NEAR);
        if let Ok(observer) = web_sys::IntersectionObserver::new_with_options(
            callback.as_ref().unchecked_ref(),
            &options,
        ) {
            observer.observe(&door);
            nearing.set_value(Some((observer, callback)));
        }
    });
    on_cleanup(move || {
        resize.with_value(|resize| {
            if let Some((observer, _)) = resize {
                observer.disconnect();
            }
        });
        nearing.with_value(|nearing| {
            if let Some((observer, _)) = nearing {
                observer.disconnect();
            }
        });
    });
    let toggle = move |_: web_sys::MouseEvent| {
        if open() {
            keep(true);
            page.doors_open.set(id, false);
            return;
        }
        if !partial() || whole(id).is_some() {
            keep(false);
            page.doors_open.set(id, true);
            return;
        }
        if !gone() {
            fetch(true);
        }
    };
    let label = move || {
        if gone() {
            GONE.to_string()
        } else if open() {
            SHOW_LESS.to_string()
        } else if state.with(|state| matches!(state, Some(Fetched::Failed))) {
            FAILED.to_string()
        } else {
            door_says.get().map(content::more_lines).unwrap_or_default()
        }
    };
    let door_view = move || {
        has_door.get().then(|| {
            view! {
                <button type="button" class="door" disabled=gone on:click=toggle node_ref=door>
                    {label}
                </button>
            }
        })
    };
    // (Until it's measured, the rows it may show, which it is before it's
    // drawn.)
    let unmeasured = move || !open() && closed().is_none();
    let cut = move || unmeasured() && partial();
    let counting = move || unmeasured() && !partial();
    view! {
        <div class="content" class:cut=cut class:counting=counting node_ref=shown>{lines}</div>
        {door_view}
    }
}

/// The deepest a wrapped line goes on at its own indent, in columns, so a
/// deep indent leaves the line room on a phone.
const HANG_MAX: usize = 16;

/// The line break a blank line of a content holds, since each line is a
/// block of its own and a selection copies an empty block as nothing. With
/// it, a copy of the lines has their blank lines too.
fn blank_break(line: &str) -> Option<AnyView> {
    line.trim().is_empty().then(|| view! { <br /> }.into_any())
}

/// A line of code `text`, painted as `html`, which goes on under its code
/// at the code's own indent where it wraps, so it reads as one line. An
/// indent that fits doesn't wrap, so the first line holds code.
fn code_text(text: &str, html: String) -> impl IntoView {
    let columns = content::indent(text);
    let hang = columns.min(HANG_MAX);
    let indent = &text[..text.len() - text.trim_start_matches([' ', '\t']).len()];
    let (indent, html) = match html.strip_prefix(indent) {
        Some(code) if (1..=HANG_MAX).contains(&columns) => {
            (Some(indent.to_string()), code.to_string())
        }
        _ => (None, html),
    };
    view! {
        <span class="text" style:padding-left=format!("{hang}ch") style:text-indent=format!("-{hang}ch")>
            {indent.map(|indent| view! { <span class="indent">{indent}</span> })}
            <span inner_html=html></span>
            {blank_break(text)}
        </span>
    }
}

/// The lines of a content `text` of `kind`, their numbers as wide as
/// `numbers` where its whole's widest number is known, its code in the
/// spans Arko sent with it (`code`, a preview's) or for its text.
fn lines_view(
    kind: ContentKind,
    text: &str,
    numbers: Option<usize>,
    code: &[CodeSpans],
) -> AnyView {
    match kind {
        ContentKind::Lines | ContentKind::Diff => {
            let width = numbers.unwrap_or_else(|| content::number_width(kind, text));
            // The code's lines highlighted, in the order its numbered lines
            // come (a diff's notes between them have none).
            let mut painted = content::code(kind, text)
                .and_then(|lines| markdown::code_lines_html(&lines, code))
                .unwrap_or_default()
                .into_iter();
            let diff = kind == ContentKind::Diff;
            let lines = text
                .split('\n')
                .map(|line| match content::line(kind, line) {
                    Line::Numbered { number, mark, text } => {
                        let class = match mark {
                            Mark::Added => "line add",
                            Mark::Removed => "line del",
                            Mark::Kept | Mark::None => "line",
                        };
                        let html = painted.next().unwrap_or_else(|| {
                            let mut html = String::new();
                            markdown::escape(&mut html, text);
                            html
                        });
                        let sign = diff.then(|| view! { <span class="sign">{mark.symbol().to_string()}</span> });
                        view! {
                            <div class=class>
                                <span class="ln" style:min-width=format!("{width}ch")>{number.to_string()}</span>
                                {sign}
                                {code_text(text, html)}
                            </div>
                        }
                        .into_any()
                    }
                    Line::Plain(text) => view! { <div class="line note">{text.to_string()}</div> }.into_any(),
                })
                .collect_view();
            view! { <div class="held code" class:diff=diff>{lines}</div> }.into_any()
        }
        // Code as written, on the editor surface, highlighted.
        ContentKind::Code => {
            let mut painted = markdown::code_lines_html(text, code)
                .unwrap_or_default()
                .into_iter();
            let lines = text
                .split('\n')
                .map(|line| {
                    let html = painted.next().unwrap_or_else(|| {
                        let mut html = String::new();
                        markdown::escape(&mut html, line);
                        html
                    });
                    view! { <div class="line">{code_text(line, html)}</div> }
                })
                .collect_view();
            view! { <div class="held code source">{lines}</div> }.into_any()
        }
        // Text, each line of which goes on at its own indent where it wraps,
        // as a file's line does, so a job's output reads as it printed.
        _ => {
            let plain = kind == ContentKind::Plain;
            let lines = text
                .split('\n')
                .map(|line| {
                    let hang = content::indent(line).min(HANG_MAX);
                    view! {
                        <span
                            class="line"
                            style:padding-left=format!("{hang}ch")
                            style:text-indent=format!("-{hang}ch")
                        >
                            {line.to_string()}
                            {blank_break(line)}
                        </span>
                    }
                })
                .collect_view();
            view! { <pre class="held" class:plain=plain>{lines}</pre> }.into_any()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Arko's answer says whether the whole came, is no longer kept (404),
    /// or didn't come and may on another try.
    #[test]
    fn a_fetchs_answer_tells_gone_from_failed() {
        let body = serde_json::json!({"text": "a\nb"}).to_string();
        assert_eq!(
            fetched(Some((200, body))),
            Fetched::Whole(ResultData {
                text: "a\nb".into(),
                code: Vec::new()
            })
        );
        assert_eq!(fetched(Some((404, String::new()))), Fetched::Gone);
        for failed in [None, Some((500, String::new())), Some((200, "{".into()))] {
            assert_eq!(fetched(failed), Fetched::Failed);
        }
    }

    /// A content of 17 rows shows whole, a longer one 16 and a door that
    /// counts the rest, and one whose preview leaves some out a door that
    /// counts once its whole is measured, or none where that's short.
    #[test]
    fn a_door_never_stands_for_one_row() {
        assert_eq!(door_of(false, None), None);
        assert_eq!(door_of(false, Some(1)), None);
        assert_eq!(door_of(false, Some(17)), None);
        assert_eq!(door_of(false, Some(18)), Some(Some(2)));
        assert_eq!(door_of(true, None), Some(None));
        assert_eq!(door_of(true, Some(40)), Some(Some(24)));
        // (A preview cut for characters that take no room.)
        assert_eq!(door_of(true, Some(1)), None);
        assert_eq!(content::more_lines(Some(24)), "… 24 more lines");
        assert_eq!(content::more_lines(None), "… more lines");
    }

    /// A cut in a line's UTF-16 units falls at the start of a character.
    #[test]
    fn a_cut_falls_between_characters() {
        assert_eq!(bytes_in("abc", 0), 0);
        assert_eq!(bytes_in("abc", 2), 2);
        assert_eq!(bytes_in("abc", 9), 3);
        // "é" is 2 bytes and 1 unit, "😀" 4 bytes and 2 units.
        assert_eq!(bytes_in("é😀x", 1), 2);
        assert_eq!(bytes_in("é😀x", 2), 2, "inside the pair");
        assert_eq!(bytes_in("é😀x", 3), 6);
    }

    /// The page keeps the latest wholes within its budget, and lets go of
    /// one whose item it no longer keeps.
    #[test]
    fn wholes_are_kept_within_a_budget_and_go_with_their_items() {
        let mut wholes = Wholes::default();
        let big = "x".repeat(WHOLES_KEPT / 3);
        for id in 1..=4 {
            wholes.keep(id, big.clone());
        }
        assert!(wholes.get(1).is_none());
        assert!(wholes.get(4).is_some());
        assert!(wholes.bytes <= WHOLES_KEPT);
        wholes.let_go(4);
        assert!(wholes.get(4).is_none());
        assert_eq!(wholes.bytes, big.len() * 2);
        assert_eq!(wholes.order.len(), 2);
    }
}
