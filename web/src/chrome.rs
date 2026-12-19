//! The page's chrome, meaning the header, the worker view's banner, the connection
//! line, and the lock screen.

use leptos::prelude::*;
use leptos::task::spawn_local;
use lucide_leptos::{Bot, ChevronDown, ChevronLeft, Settings, ShieldOff};

use crate::app::{self, STORE, Sheet, page, retry_now};
use crate::layout::View;
use crate::shimmer::Shimmer;
use crate::transcript::show_worker;
use crate::words::{self, Connection, Local};

/// A moment (Unix ms) in this device's local time.
pub fn local(at: f64) -> Local {
    let date = js_sys::Date::new(&at.into());
    let midnight = js_sys::Date::new_with_year_month_day(
        date.get_full_year(),
        date.get_month() as i32,
        date.get_date() as i32,
    );
    Local {
        year: date.get_full_year() as i32,
        month: date.get_month(),
        day: date.get_date(),
        weekday: date.get_day(),
        hour: date.get_hours(),
        minute: date.get_minutes(),
        day_number: (midnight.get_time() / 86_400_000.0).round() as i64,
    }
}

#[component]
pub fn Header() -> impl IntoView {
    let page = page();
    let viewing = move || {
        page.workers.track();
        page.worker.get().map(|id| {
            let summary = STORE.with(|store| store.borrow().workers.get(&id).cloned());
            (id, summary)
        })
    };
    let state = move || {
        let viewing = viewing();
        let connection = page.connection.get();
        page.status.with(|status| {
            words::state_of(
                Some(status),
                &connection,
                viewing
                    .as_ref()
                    .map(|(id, summary)| (id.as_str(), summary.as_ref())),
            )
        })
    };
    // How long the turn has gone on, or the worker's run time in its view.
    let time = move || {
        if page.connection.get() != Connection::Live {
            return String::new();
        }
        let now = page.server_now();
        if let Some((_, summary)) = viewing() {
            if page.status.with(|status| status.question.is_some()) {
                return String::new();
            }
            return summary
                .and_then(|summary| words::run_time(&summary, now))
                .map(words::duration)
                .unwrap_or_default();
        }
        if !page.status.with(|status| status.working) {
            return String::new();
        }
        page.version.track();
        STORE
            .with(|store| store.borrow().turn_since())
            .map(|since| words::duration(now - since as f64))
            .unwrap_or_default()
    };
    let figures = move || {
        let summary = viewing().and_then(|(_, summary)| summary);
        page.status
            .with(|status| words::figures(status, summary.as_ref()).join(" · "))
    };
    let figures_title = move || {
        let summary = viewing().and_then(|(_, summary)| summary);
        page.status
            .with(|status| words::context_title(status, summary.as_ref()))
    };
    // The prompt cache's timer, while the agent waits for the user, or what
    // keep-warm does while it refreshes the cache before it lapses.
    let cache = move || {
        if page.connection.get() != Connection::Live || page.worker.get().is_some() {
            return None;
        }
        let now = page.server_now();
        page.status.with(|status| {
            let running = status.working && status.question.is_none();
            let left = words::cache_timer(&status.cache, running, now)?;
            // A server time in this device's clock, in words.
            let words_at = |at: f64| {
                words::when_words(
                    local((at / 1000.0).floor() * 1000.0 + (page.now.get() - now)),
                    local(page.now.get()),
                )
            };
            if let Some(kept) = words::kept_warm(&status.cache, running, now) {
                let until = kept
                    .ends_at
                    .map(|at| words_at(at as f64))
                    .unwrap_or_default();
                return Some((
                    words::kept_warm_label(&kept, &until),
                    false,
                    words::kept_warm_title(&kept, &status.cache, &until),
                ));
            }
            let until = words_at(status.cache.expires_at? as f64);
            Some((
                words::cache_label(left),
                words::cache_warns(left),
                words::cache_title(left, &status.cache, &until),
            ))
        })
    };
    // Its menu turns keep-warm on and off.
    let keep_menu = RwSignal::new(false);
    let keep_on = move || page.status.with(|status| status.cache.keep_warm.is_some());
    let refresh_each = move || {
        page.status
            .with(|status| words::refresh_each(&status.cache))
    };
    let keep_warm = move |command: &'static str| {
        keep_menu.set(false);
        spawn_local(async move {
            app::post("/api/message", serde_json::json!({ "text": command })).await;
        });
    };
    let outside = move || page.status.with(|status| status.settings.outside);
    let workers = move || {
        page.workers.track();
        STORE.with(|store| {
            let store = store.borrow();
            let running = store
                .workers
                .values()
                .filter(|worker| worker.state.is_active())
                .count();
            (store.workers.len(), running)
        })
    };
    let menu = RwSignal::new(false);
    // The tab's title says when the session needs the user.
    Effect::new(move |_| {
        let (key, approvals) = page.status.with(|status| {
            (
                words::state_of(Some(status), &page.connection.get(), None).0,
                !status.approvals.is_empty(),
            )
        });
        document().set_title(match key {
            "asking" if approvals => "Arko · needs approval",
            "asking" => "Arko · asks you",
            "working" => "Arko · working",
            _ => "Arko",
        });
    });
    view! {
        <header class="top">
            <div class="column bar">
                <span class=move || format!("state {}", state().0)>
                    <Shimmer
                        class="state-label"
                        active=move || state().0 == "working"
                        text=move || {
                            let (key, label) = state();
                            if key == "idle" { String::new() } else { label }
                        }
                    />
                    <span class="state-time">{time}</span>
                </span>
                // As much as fits, outside access, then the figures and the
                // cache timer, which give way first.
                <span class="info">
                    {move || outside().then(|| view! {
                        <span class="outside" data-tooltip="The agents may work outside the workspace">
                            <ShieldOff size=16 />
                            <span class="outside-words">"outside access"</span>
                        </span>
                    })}
                    <span class="figures" data-tooltip=figures_title>{figures}</span>
                    {move || cache().map(|(label, warns, title)| view! {
                        <button type="button" class="cache" class:warn=warns data-tooltip=title
                            aria-label=format!("Keep warm, {label}")
                            aria-haspopup="menu" aria-expanded=move || keep_menu.get().to_string()
                            on:click=move |_| keep_menu.update(|open| *open = !*open)>
                            {label.clone()}
                        </button>
                    })}
                </span>
                // (Outside the info, which hides what overflows it.)
                <Show when=move || keep_menu.get() && cache().is_some()>
                    <div class="scrim" on:click=move |_| keep_menu.set(false)></div>
                    // (The price of a refresh shows once, above the items and
                    // outside the menu's role, which holds only items.)
                    <div class="menu cache-menu">
                        {move || (!keep_on()).then(|| refresh_each().map(|each| view! {
                            <p class="about menu-note" id="keep-warm-price">{each}</p>
                        })).flatten()}
                        <div role="menu" aria-label="Keep warm"
                            aria-describedby=move || (!keep_on() && refresh_each().is_some()).then_some("keep-warm-price")>
                        {move || if keep_on() {
                            view! {
                                <button type="button" role="menuitem" on:click=move |_| keep_warm("/keep-warm off")>
                                    <span class="name">"Stop"</span>
                                </button>
                            }.into_any()
                        } else {
                            // (The menu's name says what its items do.)
                            [("1 hour", "/keep-warm 1h"), ("8 hours", "/keep-warm 8h")]
                                .into_iter()
                                .map(|(name, command)| view! {
                                    <button type="button" role="menuitem" on:click=move |_| keep_warm(command)>
                                        <span class="name">{name}</span>
                                    </button>
                                })
                                .collect_view()
                                .into_any()
                        }}
                        </div>
                    </div>
                </Show>
                {move || {
                    let (count, running) = workers();
                    let busy = running > 0;
                    let title = if busy { format!("{running} running") } else { "None running".to_string() };
                    (count > 0).then(|| view! {
                        <button type="button" class="btn ghost small workers-button" class:running=busy
                            data-tooltip=title
                            aria-label=format!("{count} {}", crate::protocol::noun(count, "worker", "workers"))
                            aria-haspopup="dialog"
                            on:click=move |_| page.sheet.set(Some(Sheet::Workers))>
                            <Bot size=16 />
                            {count}
                            <span class="workers-word">{crate::protocol::noun(count, "worker", "workers")}</span>
                        </button>
                    })
                }}
                <div class="views" role="radiogroup" aria-label="View">
                    {View::ALL.map(|view| view! {
                        <button type="button" role="radio" aria-checked=move || (page.view.get() == view).to_string()
                            on:click=move |_| change_view(view)>
                            {view.name()}
                        </button>
                    })}
                </div>
                <div class="view-pick">
                    <button type="button" class="btn ghost small" aria-haspopup="menu" aria-expanded=move || menu.get().to_string()
                        on:click=move |_| menu.update(|open| *open = !*open)>
                        <span class="pick-name">{move || page.view.get().name()}</span>
                        <ChevronDown size=14 />
                    </button>
                    <Show when=move || menu.get()>
                        <div class="scrim" on:click=move |_| menu.set(false)></div>
                        <div class="menu" role="menu" aria-label="View">
                            {View::ALL.map(|view| view! {
                                <button type="button" role="menuitemradio" aria-checked=move || (page.view.get() == view).to_string()
                                    on:click=move |_| { change_view(view); menu.set(false); }>
                                    <span class="name">{view.name()}</span>
                                    <span class="about">{view.about()}</span>
                                </button>
                            })}
                        </div>
                    </Show>
                </div>
                <button type="button" class="btn ghost icon" aria-label="Settings" data-tooltip="Settings" aria-haspopup="dialog"
                    on:click=move |_| page.sheet.set(Some(Sheet::Settings))>
                    <Settings size=18 />
                </button>
            </div>
        </header>
    }
}

/// Changes the view, keeping the reader's place.
fn change_view(view: View) {
    let page = page();
    if page.view.get_untracked() == view {
        return;
    }
    crate::scroll::view_changing();
    page.set_view(view);
}

/// The worker view's banner, back to the main transcript, and the worker.
#[component]
pub fn Banner() -> impl IntoView {
    let page = page();
    let words = move || {
        page.workers.track();
        let id = page.worker.get()?;
        let summary = STORE.with(|store| store.borrow().workers.get(&id).cloned());
        let (title, meta) = match &summary {
            Some(summary) => {
                let usual = page.status.with(|status| status.models.clone());
                words::worker_words(summary, page.server_now(), None, &usual)
            }
            None => (id.clone(), String::new()),
        };
        Some((format!("{id} · {title}"), meta))
    };
    view! {
        <Show when=move || page.worker.get().is_some()>
            <div class="banner">
                <div class="column banner-row">
                    <button type="button" class="btn ghost small back" on:click=move |_| show_worker(page, None)>
                        <ChevronLeft size=16 />"Main"
                    </button>
                    <div class="banner-text">
                        <span class="banner-title">{move || words().map(|w| w.0)}</span>
                        <span class="banner-meta">{move || words().map(|w| w.1)}</span>
                    </div>
                    <kbd class="hint-key">"Esc"</kbd>
                </div>
            </div>
        </Show>
    }
}

/// What's wrong with the connection, while something is.
#[component]
pub fn ConnectionLine() -> impl IntoView {
    let page = page();
    let shown = move || {
        page.problem.get().filter(|_| {
            page.connection.get() != Connection::Connecting || page.problem.get().is_some()
        })
    };
    view! {
        {move || shown().map(|problem| view! {
            <div class="conn" role="status">
                <div class="column conn-row">
                    <span>{problem}</span>
                    {(page.connection.get() != Connection::Live).then(|| view! {
                        <button type="button" class="btn ghost small" on:click=move |_| retry_now(page)>"Retry now"</button>
                    })}
                </div>
            </div>
        })}
    }
}

/// The lock screen, saying why the page can't get in, and a field for the key.
#[component]
pub fn Lock() -> impl IntoView {
    let page = page();
    let key: NodeRef<leptos::html::Input> = NodeRef::new();
    let open = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let Some(input) = key.get_untracked() else {
            return;
        };
        let value = input.value().trim().to_string();
        input.set_value("");
        if value.is_empty() {
            return;
        }
        spawn_local(app::start(page, Some(value)));
    };
    view! {
        <section class="lock">
            <img src="/icon.svg" alt="" class="lock-icon" width="72" height="72" />
            <h1>"Arko"</h1>
            <p role="status">{move || page.locked.get()}</p>
            // (A device that waits has nothing to paste.)
            <Show when=move || page.locked.get() != Some(app::WAITING)>
                <form autocomplete="off" on:submit=open>
                    <label for="key">"Or paste the key"</label>
                    <input id="key" node_ref=key type="password" autocapitalize="off" spellcheck="false" />
                    <button class="btn primary" type="submit">"Open"</button>
                </form>
            </Show>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of `html`, without its tags.
    fn text(html: &str) -> String {
        let mut text = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        text
    }

    /// The connection's line says what's wrong and offers Retry, and the
    /// lock screen says why it's locked, neither with a request the page
    /// made ("GET /api/session 401").
    #[test]
    fn the_connection_line_and_the_lock_name_no_request() {
        let owner = Owner::new();
        owner.with(|| {
            let page = crate::testing::page();
            page.connection.set(Connection::Offline);
            page.problem
                .set(Some("Not connected. Reconnecting…".into()));
            let html = view! { <ConnectionLine /> }.to_html();
            assert_eq!(text(&html), "Not connected. Reconnecting…Retry now");
            assert!(html.ends_with(">Retry now</button></div></div>"), "{html}");
            page.locked.set(Some("That key didn’t work."));
            let html = view! { <Lock /> }.to_html();
            assert!(html.contains("</form>"), "{html}");
            for request in ["GET", "POST", "/api"] {
                assert!(!html.contains(request), "{html}");
            }
            // A device that waits to be let in has no key to paste.
            page.locked.set(Some(crate::app::WAITING));
            let html = view! { <Lock /> }.to_html();
            assert!(html.contains(crate::app::WAITING), "{html}");
            assert!(!html.contains("<form"), "{html}");
        });
    }
}
