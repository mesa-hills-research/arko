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
}

/// Forgets the whole contents, for another feed.
pub fn forget() {
    WHOLES.with(|wholes| *wholes.borrow_mut() = Wholes::default());
}

/// Lets go of the whole content of the item `id`, which the page no longer
/// keeps.
pub fn let_go(id: u64) {
    WHOLES.with(|wholes| wholes.borrow_mut().let_go(id));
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

/// How a content shows while closed, by its rows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Closed {
    /// Whole, with no door.
    Whole,
    /// Its rows aren't counted yet, so it holds the room it may show whole.
    Counting,
    /// Its first rows, and the door that counts the rest once they're
    /// counted.
    Cut(Option<usize>),
}

/// How a content shows closed, whose preview leaves some out (`partial`)
/// or not, and whose whole lays out in `rows` rows where they're counted.
fn closed(partial: bool, rows: Option<usize>) -> Closed {
    match (partial, rows) {
        (false, None) => Closed::Counting,
        (false, Some(rows)) if content::shows_whole(rows) => Closed::Whole,
        (_, rows) => Closed::Cut(rows.map(|rows| rows.saturating_sub(SHOWN_ROWS))),
    }
}

/// The rows the lines of the content in `holder` take, as laid out, or
/// `None` while it isn't (inside a closed row).
fn rows_in(holder: &web_sys::Element) -> Option<usize> {
    let held = holder.first_element_child()?;
    let first = held.first_element_child()?.get_bounding_client_rect();
    let last = held.last_element_child()?.get_bounding_client_rect();
    let height = last.bottom() - first.top();
    (height > 0.0).then(|| (height / ROW_PX).round() as usize)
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
    // The rows its whole takes, at the width they were counted at.
    let rows = RwSignal::new(None::<usize>);
    let counted = StoredValue::new(None::<f64>);
    // Its whole, laid out out of sight to count its rows.
    let measuring = RwSignal::new(false);
    // Each whole that came, since the page's store of them isn't reactive.
    let came = RwSignal::new(0u32);
    // Whether the door is near the view.
    let near = StoredValue::new(false);
    let shown = NodeRef::<leptos::html::Div>::new();
    let measure = NodeRef::<leptos::html::Div>::new();
    let door = NodeRef::<leptos::html::Button>::new();
    // Whether its preview leaves some out, so its whole comes from Arko.
    let partial = move || data.with(|item| item.more.is_some());
    let kept = move || {
        came.track();
        whole(id)
    };
    let open = move || page.doors_open.contains(id) && (!partial() || kept().is_some());
    let gone = move || state.with(|state| matches!(state, Some(Fetched::Gone)));
    let shape = Memo::new(move |_| closed(partial(), rows.get()));
    let has_door =
        Memo::new(move |_| shape.get() != Closed::Whole && shape.get() != Closed::Counting);
    let lines = move || {
        let whole = open().then(kept).flatten();
        data.with(|item| {
            let kind = item.content.unwrap_or(ContentKind::Muted);
            match &whole {
                Some(whole) => lines_view(kind, whole, item.number_width, &[]),
                None => lines_view(kind, &item.text, item.number_width, &item.code),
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
                    came.update(|came| *came += 1);
                    state.set(None);
                    if wants {
                        // (Where the lines are now, which the reader may
                        // have scrolled meanwhile.)
                        keep(false);
                        page.doors_open.set(id, true);
                    } else {
                        measuring.set(true);
                    }
                }
                // (A door the reader didn't click goes on saying there's
                // more, and a click asks again.)
                Fetched::Failed if !wants => {}
                other => state.set(Some(other)),
            }
        });
    };
    // Counts its rows once they're laid out, and again at another width.
    let settle = move || {
        let Some(holder) = shown.get_untracked() else {
            return;
        };
        let width = holder.get_bounding_client_rect().width();
        if !holder.is_connected() || width <= 0.0 {
            return;
        }
        let set = move |count: usize| {
            counted.set_value(Some(width));
            if rows.get_untracked() != Some(count) {
                rows.set(Some(count));
                crate::scroll::changed();
            }
        };
        if measuring.get_untracked() {
            match measure.get_untracked() {
                Some(holder) => {
                    if let Some(count) = rows_in(&holder) {
                        set(count);
                        measuring.set(false);
                    }
                }
                // (Its whole went before it was laid out.)
                None => measuring.set(false),
            }
            return;
        }
        let partial = data.with_untracked(|item| item.more.is_some());
        let open = page.doors_open.contains_untracked(id) && whole(id).is_some();
        if !partial || open {
            if let Some(count) = rows_in(&holder) {
                set(count);
            }
            return;
        }
        // A preview's count is its whole's, which another width counts again.
        if counted.get_value().is_some_and(|at| at != width) {
            counted.set_value(None);
            rows.set(None);
            match whole(id) {
                Some(_) => measuring.set(true),
                None if near.get_value() && !gone() => fetch(false),
                None => {}
            }
        }
    };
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
    // (Its lines, which a box of no height holds.)
    Effect::new(move |_| {
        let Some(held) = measure
            .get()
            .and_then(|holder| holder.first_element_child())
        else {
            return;
        };
        resize.with_value(|resize| {
            if let Some((observer, _)) = resize {
                observer.observe(&held);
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
                && rows.get_untracked().is_none()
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
            match shape.get() {
                Closed::Cut(count) => content::more_lines(count),
                _ => String::new(),
            }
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
    let cut = move || has_door.get() && !open();
    let counting = move || shape.get() == Closed::Counting;
    // Its whole, out of sight, while its rows are counted.
    let measured = move || {
        measuring.get().then(|| whole(id)).flatten().map(|whole| {
            data.with_untracked(|item| {
                let kind = item.content.unwrap_or(ContentKind::Muted);
                view! {
                    <div class="measure" aria-hidden="true" node_ref=measure>
                        {lines_view(kind, &whole, item.number_width, &[])}
                    </div>
                }
            })
        })
    };
    view! {
        <div class="content" class:cut=cut class:counting=counting node_ref=shown>{lines}</div>
        {door_view}
        {measured}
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
    /// counts the rest, and one whose preview leaves some out shows 16 and
    /// a door that counts once its whole is laid out.
    #[test]
    fn a_door_never_stands_for_one_row() {
        assert_eq!(closed(false, None), Closed::Counting);
        assert_eq!(closed(false, Some(1)), Closed::Whole);
        assert_eq!(closed(false, Some(17)), Closed::Whole);
        assert_eq!(closed(false, Some(18)), Closed::Cut(Some(2)));
        assert_eq!(closed(true, None), Closed::Cut(None));
        assert_eq!(closed(true, Some(40)), Closed::Cut(Some(24)));
        assert_eq!(content::more_lines(Some(24)), "… 24 more lines");
        assert_eq!(content::more_lines(None), "… more lines");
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
