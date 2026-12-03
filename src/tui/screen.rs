//! The screen's layout and its quiet parts, from the bottom, the input
//! box, the status line above it, and above that what docks there for a
//! while (the answer panel or its chip, the command menu, the worker
//! switcher);
//! the transcript takes the rest. The transcript is what the reader is
//! there for. Everything else stays small.

use termelon::Frame;
use termelon::layout::{Position, Rect};
use termelon::style::{Modifier, Style};
use termelon::text::{Line, Span};
use termelon::widgets::Clear;

use super::app::{AgentState, App, ListRow};
use super::cache;
use super::motion;
use super::overlay::{self, hints};
use super::theme::Theme;
use super::transcript::{self, View};
use super::wrap::{self, width as text_width};
use crate::glyphs;
use crate::remote::protocol;
use crate::remote::{AgentStatus, WorkerState, WorkerSummary};

/// The input box grows to this many lines, then scrolls.
const INPUT_LINES: usize = 8;
/// The command menu shows this many commands at most.
const MENU_LINES: usize = 8;

/// The agent list shows this many rows at most, namely the main agent, five
/// workers and the count of the others.
const LIST_LINES: usize = 7;

/// Draws the whole screen.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let theme = app.theme.clone();
    frame.buffer_mut().set_style(area, theme.base());
    if area.height < 6 || area.width < 16 {
        app.approvals_hidden();
        // (Nothing moves on it.)
        app.transcript.drawn.moving.clear();
        app.status_drawn = None;
        return;
    }

    // From the bottom, the agent list (while there are workers), the
    // input box between two rules, the status line, and a rule above it.
    let rows = app.list_rows(LIST_LINES.min(area.height as usize / 4));
    let list_rows = rows.len() as u16;
    let text_width = (area.width as usize).saturating_sub(4).max(4);
    app.input_width = text_width;
    let mut input = app
        .editor
        .lines(text_width, theme.text(), theme.key(), theme.dim());
    let (mut cursor_row, cursor_column) = app.editor.position(text_width);
    // The cursor after a full last row is on a row of its own.
    if cursor_row == input.len() {
        input.push(Vec::new());
    }
    let most = INPUT_LINES.min(area.height as usize / 4).max(1);
    if input.len() > most {
        // Scrolled to keep the cursor in sight.
        let first = cursor_row.saturating_sub(most - 1).min(input.len() - most);
        input = input.into_iter().skip(first).take(most).collect();
        cursor_row -= first;
    }
    let input_height = input.len().max(1) as u16;
    let list = Rect::new(area.x, area.bottom() - list_rows, area.width, list_rows);
    let input_area = Rect::new(
        area.x,
        list.y - input_height - 2,
        area.width,
        input_height + 2,
    );
    draw_input(frame, app, input_area, &input, (cursor_row, cursor_column));
    if list_rows > 0 {
        draw_list(frame, app, list, rows);
    } else {
        app.list_drawn = Default::default();
    }
    let status_y = input_area.y - 1;
    let status = Rect::new(area.x, status_y, area.width, 1);
    draw_status(frame, app, status);
    app.status_drawn = Some(status);
    let rule_y = status_y - 1;
    frame
        .buffer_mut()
        .set_line(area.x, rule_y, &rule(&theme, area.width), area.width);

    // What docks above the status line's rule for a while, the approval
    // tray, the devices that wait, and above them the rest.
    let above = Rect::new(area.x, area.y, area.width, rule_y - area.y);
    let tray = super::approvals::draw_tray(frame, app, above);
    let above = Rect::new(above.x, above.y, above.width, above.height - tray);
    let devices = super::devices::draw_dock(frame, app, above);
    let above = Rect::new(above.x, above.y, above.width, above.height - devices);
    let previous = app.docked.take();
    // The panel, while it has the keys, before the command menu.
    let docked = if app.panel.open && !app.open_questions().is_empty() {
        super::questions::draw_panel(frame, app, above, previous)
    } else if !app.menu_items().is_empty() {
        draw_menu(frame, app, above)
    } else {
        super::questions::draw_chip(frame, app, above)
    };

    let transcript = Rect::new(above.x, above.y, above.width, above.height - docked);
    let filter = app.filter();
    app.transcript
        .draw(frame.buffer_mut(), transcript, &filter, &theme);
    overlay::draw(frame, app, transcript, area);
    app.after_draw();
}

/// What moves while nothing else on the screen changes, as the last frame
/// drew it, namely the spinner and the highlight of each moving line in the
/// transcript, and the status line, whose timer counts. `None` where they
/// can't be drawn alone, because an overlay may cover them, or the "new
/// lines" marker sits on one.
pub fn moving(app: &App) -> Option<Vec<Rect>> {
    if app.overlay.is_some() {
        return None;
    }
    let drawn = &app.transcript.drawn;
    let mut regions: Vec<Rect> = drawn
        .moving
        .iter()
        .map(|line| line.area().intersection(drawn.area))
        .collect();
    if let Some(marker) = drawn.marker
        && regions.iter().any(|region| region.intersects(marker))
    {
        return None;
    }
    regions.push(app.status_drawn?);
    Some(regions)
}

/// Draws over the last frame what [`moving`] gives, as a whole frame draws
/// it.
pub fn draw_moving(frame: &mut Frame, app: &App) {
    let theme = &app.theme;
    let ms = motion::clock();
    for line in &app.transcript.drawn.moving {
        motion::paint(frame.buffer_mut(), line.at, line.width, theme, ms);
    }
    if let Some(area) = app.status_drawn {
        frame.render_widget(Clear, area);
        frame.buffer_mut().set_style(area, theme.base());
        draw_status(frame, app, area);
    }
}

/// A rule `width` columns wide, as the input box and the status line have.
fn rule(theme: &Theme, width: u16) -> Line<'static> {
    let style = if theme.is_terminal() {
        theme.dim()
    } else {
        Style::new().fg(theme.border)
    };
    Line::from(Span::styled(
        glyphs::render("─").repeat(width as usize),
        style,
    ))
}

/// The input box, the text between two rules the width of the screen (no
/// box, since the screen's edges are its sides).
fn draw_input(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    lines: &[Vec<Span<'static>>],
    cursor: (usize, usize),
) {
    let theme = &app.theme;
    let rule = rule(theme, area.width);
    frame
        .buffer_mut()
        .set_line(area.x, area.y, &rule, area.width);
    frame
        .buffer_mut()
        .set_line(area.x, area.bottom() - 1, &rule, area.width);
    let rect = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
    let height = rect.height;
    let prompt = glyphs::render("› ").into_owned();
    // (Bold while what it sends answers questions.)
    let prompt_style = if app.list_focus.is_some() || app.panel.open || app.tray.focused {
        theme.dim()
    } else if !app.panel.attached.is_empty() {
        theme.accent().add_modifier(Modifier::BOLD)
    } else {
        theme.accent()
    };
    frame.buffer_mut().set_line(
        rect.x + 1,
        rect.y,
        &Line::from(Span::styled(prompt, prompt_style)),
        2,
    );
    let x = rect.x + 3;
    let width = rect.width.saturating_sub(4);
    if app.editor.is_empty() && !app.editor.has_tentative() {
        let placeholder = if !app.panel.attached.is_empty() {
            "Your answer".to_string()
        } else if let Some(id) = &app.watching {
            format!("Message {id}")
        } else if app.activity.working && !app.agent_waits() {
            "Add to the task".to_string()
        } else {
            "Message".to_string()
        };
        let used = text_width(&placeholder);
        let mut spans = vec![Span::styled(placeholder, theme.dim())];
        // How to find the rest, while there is room, on an empty box only.
        let hint = "  / for commands";
        if !app.activity.working && used + text_width(hint) < width as usize {
            spans.push(Span::styled(hint.to_string(), theme.dim()));
        }
        frame
            .buffer_mut()
            .set_line(x, rect.y, &Line::from(spans), width);
    } else {
        for (row, spans) in lines.iter().enumerate() {
            frame
                .buffer_mut()
                .set_line(x, rect.y + row as u16, &Line::from(spans.clone()), width);
        }
        // A command's argument, what completes it, or what it takes.
        if let Some(ghost) = app.ghost() {
            let column = (cursor.1 as u16).min(width);
            frame.buffer_mut().set_line(
                x + column,
                rect.y + (cursor.0 as u16).min(height - 1),
                &Line::from(Span::styled(ghost, theme.dim())),
                width - column,
            );
        }
    }
    if app.overlay.is_none() && app.list_focus.is_none() && !app.panel.open && !app.tray.focused {
        let column = (cursor.1 as u16).min(width.saturating_sub(1));
        frame.set_cursor_position(Position {
            x: x + column,
            y: rect.y + (cursor.0 as u16).min(height - 1),
        });
    }
}

/// A worker's time in the agent list, such as `45s`, `12m` or `1h 05m`. The
/// minutes have two digits beside the hours, so they line up with those of
/// the rows that show minutes only.
fn list_time(ms: i64) -> String {
    let seconds = (ms / 1000).max(0);
    if seconds < 3600 {
        return transcript::duration(ms);
    }
    format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
}

/// How far a worker is indented in the agent list, two columns for each
/// level it is below the main agent's workers.
fn indent(worker: &WorkerSummary) -> usize {
    2 * worker.depth.saturating_sub(1) as usize
}

/// The agent list, below the input, `● main` with how many workers run,
/// and a row for each worker running or waiting and each that ended in the
/// last five minutes, the one shown marked, up to five workers, with a count
/// of the workers above them and one of those below when there are. ↓ from the box moves into it,
/// Enter shows a worker's own transcript, and the wheel scrolls it.
fn draw_list(frame: &mut Frame, app: &mut App, area: Rect, rows: Vec<ListRow>) {
    let count = app.list().len();
    let focus = app.list_focus.map(|row| row.min(count - 1));
    app.list_drawn = (area, rows.clone());
    let theme = &app.theme;
    let list = app.list();
    let now = chrono::Utc::now().timestamp_millis();
    // The ID column holds the indent of the workers a worker started.
    let id_width = list
        .iter()
        .map(|row| row.map_or(4, |w| indent(w) + w.id.len()))
        .max()
        .unwrap_or(4);
    // The state, time and tool call columns are as wide as their widest
    // figure among the rows drawn.
    let drawn = || {
        rows.iter().filter_map(|row| match *row {
            ListRow::Agent(index) => list[index],
            _ => None,
        })
    };
    let state_width = drawn()
        .map(|w| transcript::state(w, theme).0.len())
        .max()
        .unwrap_or(0);
    let time_width = drawn()
        .filter_map(|w| transcript::run_time(w, now))
        .map(|ms| list_time(ms).len())
        .max()
        .unwrap_or(0);
    let calls_width = drawn()
        .map(|w| w.tool_calls.to_string().len())
        .max()
        .unwrap_or(0);
    let running = list
        .iter()
        .flatten()
        .filter(|w| w.state == crate::remote::WorkerState::Running)
        .count();
    let dot = glyphs::render(" · ");
    for (line, row) in rows.iter().enumerate() {
        let y = area.y + line as u16;
        let counted = match *row {
            ListRow::Agent(_) => None,
            ListRow::Above(count) | ListRow::More(count) => Some(format!("{count} more")),
            ListRow::Both(above, below) => Some(format!("{above} more above, {below} more below")),
        };
        if let Some(counted) = counted {
            let text = format!("   {} {counted}", glyphs::render("…"));
            frame.buffer_mut().set_line(
                area.x,
                y,
                &Line::from(Span::styled(text, theme.dim())),
                area.width,
            );
            continue;
        }
        let ListRow::Agent(index) = *row else {
            continue;
        };
        let row = list[index];
        let shown = row.map(|w| w.id.as_str()) == app.watching.as_deref();
        // A worker that ended has a filled bullet in its state's colour (the
        // theme's success colour once it finished). The one shown has its
        // name in bold.
        let ended = row.filter(|w| !w.state.is_active());
        let bullet = if shown || ended.is_some() {
            glyphs::render("●").into_owned()
        } else {
            glyphs::render("○").into_owned()
        };
        let bullet_style = match ended {
            Some(worker) => transcript::state(worker, theme).1,
            None if shown => theme.accent(),
            None => theme.dim(),
        };
        let name_style = if shown {
            theme.text().add_modifier(Modifier::BOLD)
        } else {
            theme.text()
        };
        let mut left = vec![
            Span::raw(" "),
            Span::styled(format!("{bullet} "), bullet_style),
        ];
        let mut right: Vec<Span<'static>> = Vec::new();
        match row {
            None => {
                left.push(Span::styled(format!("{:<id_width$}", "main"), name_style));
                // How many of the workers run, at the end of the main
                // agent's row.
                if running > 0 {
                    right.push(Span::styled(format!("{running} running "), theme.dim()));
                }
            }
            Some(worker) => {
                left.push(Span::styled(
                    format!(
                        "{:<id_width$}",
                        format!("{}{}", " ".repeat(indent(worker)), worker.id)
                    ),
                    name_style,
                ));
                let doing = if worker.state == crate::remote::WorkerState::Running {
                    worker.last.clone().unwrap_or_else(|| worker.title.clone())
                } else {
                    worker.title.clone()
                };
                // The model, when it isn't the one workers run unless told
                // otherwise.
                let other = worker
                    .model
                    .as_deref()
                    .filter(|model| *model != app.reading.models.workers);
                let tag = match (other, &worker.effort) {
                    (Some(model), Some(effort)) => Some(format!(
                        "{} {effort}",
                        crate::providers::short_model_name(model)
                    )),
                    (Some(model), None) => Some(crate::providers::short_model_name(model)),
                    _ => None,
                };
                left.push(Span::styled(
                    match tag {
                        Some(tag) => format!("  {tag}  {doing}"),
                        None => format!("  {doing}"),
                    },
                    theme.dim(),
                ));
                // In columns, so the state, the time and the tool calls line
                // up from row to row.
                let (state, style) = transcript::state(worker, theme);
                right.push(Span::styled(format!("{state:<state_width$}"), style));
                let time = transcript::run_time(worker, now).map_or_else(
                    || " ".repeat(text_width(&dot) + time_width),
                    |ms| format!("{dot}{:>time_width$}", list_time(ms)),
                );
                right.push(Span::styled(time, theme.dim()));
                right.push(Span::styled(
                    format!(
                        "{dot}{:>calls_width$} tool call{} ",
                        worker.tool_calls,
                        if worker.tool_calls == 1 { " " } else { "s" }
                    ),
                    theme.dim(),
                ));
            }
        }
        let right = Line::from(right);
        let rw = right.width() as u16;
        let row_rect = Rect::new(area.x, y, area.width, 1);
        let room = area.width.saturating_sub(rw + 1) as usize;
        let cut: Vec<Span> = wrap::wrap(&left, room.max(1), 0)
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut left = Line::from(cut);
        let mut right = right;
        if focus == Some(index) {
            frame.buffer_mut().set_style(row_rect, theme.chosen());
            for span in left.spans.iter_mut().chain(right.spans.iter_mut()) {
                span.style = theme.chosen();
            }
        }
        frame.buffer_mut().set_line(area.x, y, &left, area.width);
        if rw < area.width {
            frame
                .buffer_mut()
                .set_line(area.right() - rw, y, &right, rw);
        }
    }
}

/// The worker whose own transcript is shown, with what the session knows of
/// it, which the status line shows in place of the main agent's figures.
struct Watched<'a> {
    /// What the feed keeps of it (its state, run time and cost), once its
    /// summary has come.
    worker: Option<&'a WorkerSummary>,
    /// Its context and the size it hands over at, once a request reported
    /// them.
    context: Option<&'a AgentStatus>,
}

impl<'a> Watched<'a> {
    fn of(app: &'a App) -> Option<Self> {
        let id = app.watching.as_deref()?;
        Some(Self {
            worker: app.transcript.worker(id),
            context: app.reading.agents.iter().find(|agent| agent.id == id),
        })
    }

    /// Its context in tokens and the size it hands over at (0 where not
    /// known).
    fn context(&self) -> (Option<usize>, usize) {
        (
            self.context.and_then(|agent| agent.context_tokens),
            self.context
                .and_then(|agent| agent.handover_at)
                .unwrap_or(0),
        )
    }

    /// What its model calls billed, and what they would cost at API list
    /// prices where a plan covered some.
    fn cost(&self) -> (f64, Option<f64>) {
        self.worker.map_or((0.0, None), |worker| {
            let covered = worker.cost_list > worker.cost_billed + 1e-9;
            (worker.cost_billed, covered.then_some(worker.cost_list))
        })
    }

    /// Whether it works, or how it ended, with how long it has run (in all
    /// its runs, as the agent list says) at `now` in Unix milliseconds. A
    /// worker that isn't in the list yet has nothing to say.
    fn state(&self, theme: &Theme, dot: &str, now: i64) -> Vec<Span<'static>> {
        let Some(worker) = self.worker else {
            return Vec::new();
        };
        let time = transcript::run_time(worker, now).map(|ms| clock(ms.max(0) as u64 / 1000));
        let (word, style) = transcript::state(worker, theme);
        let mut spans = if worker.state == WorkerState::Running {
            vec![Span::styled(format!("{dot} working"), theme.accent())]
        } else {
            vec![Span::styled(word.to_string(), style)]
        };
        spans.extend(time.map(|time| Span::styled(format!(" {time}"), theme.dim())));
        spans
    }
}

/// The status line shows the turn's time, context and costs, any unusual
/// state, and the key that matters now. A watched worker has its own figures.
fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let theme = &app.theme;
    let dot = glyphs::render("●").into_owned();
    let mut left: Vec<Span<'static>> = vec![Span::raw(" ")];
    let sep = || Span::styled(glyphs::render(" · ").into_owned(), theme.dim());
    let watched = Watched::of(app);
    if let Some(worker) = &app.watching {
        // A worker's worker says whose it is.
        let under = watched
            .as_ref()
            .and_then(|watched| watched.worker)
            .and_then(|worker| worker.parent.as_deref())
            .map(|parent| format!(" (under {parent})"))
            .unwrap_or_default();
        let bold = theme.accent().add_modifier(Modifier::BOLD);
        left.push(Span::styled(format!("viewing {worker}"), bold));
        if !under.is_empty() {
            left.push(Span::styled(under, bold));
        }
        left.push(sep());
    }
    let worker_state = watched
        .as_ref()
        .map(|watched| watched.state(theme, &dot, chrono::Utc::now().timestamp_millis()));
    let agent = app.agent_state();
    if let AgentState::Approving | AgentState::Asking = agent {
        // (A worker's view leaves the main agent's question open, and the
        // box answers it.)
        let asks = match (watched.is_some(), agent == AgentState::Approving) {
            (true, true) => "main needs approval",
            (false, true) => "needs approval",
            (true, false) => "main asks you",
            (false, false) => "asks you",
        };
        left.push(Span::styled(format!("{dot} {asks}"), theme.accent()));
        if let Some(state) = worker_state.filter(|state| !state.is_empty()) {
            left.push(sep());
            left.extend(state);
        }
    } else if let Some(state) = worker_state {
        left.extend(state);
    } else if let AgentState::Working { stopping } = agent {
        let time = app
            .working_since
            .map(|since| clock(since.elapsed().as_secs()))
            .unwrap_or_default();
        let word = if stopping { "stopping" } else { "working" };
        left.push(Span::styled(format!("{dot} {word}"), theme.accent()));
        left.push(Span::styled(format!(" {time}"), theme.dim()));
    } else if let Some(turn) = app.last_turn {
        // Waiting for the user is the usual state, so it isn't named. The
        // last turn's time stands in place of a line after each turn in the
        // transcript.
        left.push(Span::styled(
            format!("last turn {}", clock(turn.as_secs())),
            theme.dim(),
        ));
    }
    // A recording, which is what the box is doing.
    let dictation = app.dictation_status();
    if let Some((words, _)) = dictation.as_ref().filter(|(words, _)| !words.is_empty()) {
        left.push(sep());
        left.push(Span::styled(words.clone(), theme.accent()));
    }
    let reading = &app.reading;
    // The risky setting, only while it is on, first.
    if app.outside() {
        left.push(sep());
        left.push(Span::styled("outside access".to_string(), theme.warning()));
    }
    let (tokens, handover) = match &watched {
        Some(watched) => watched.context(),
        None => (reading.context_tokens, app.handover_at()),
    };
    if let Some(tokens) = tokens {
        let near = handover > 0 && tokens * 10 >= handover * 9;
        left.push(sep());
        let text = if handover > 0 {
            format!(
                "{}/{}",
                protocol::tokens(tokens as u64),
                protocol::tokens(handover as u64)
            )
        } else {
            protocol::tokens(tokens as u64)
        };
        left.push(Span::styled(
            text,
            if near { theme.warning() } else { theme.dim() },
        ));
    }
    // How long the prompt cache has left while the agent waits, in the
    // warning colour for its last minute.
    if let Some(timer) = app.cache_timer(cache::now_ms()) {
        left.push(sep());
        left.push(Span::styled(
            timer.label(),
            if timer.warns() {
                theme.warning()
            } else {
                theme.dim()
            },
        ));
    }
    // On a plan, its usage, then what was billed, if anything, and what
    // the session would cost at API list prices, where a plan paid for
    // some of it. The plans' figures come in after the rest is known, as
    // many as fit.
    let mut after: Vec<Span<'static>> = Vec::new();
    let (cost, api_price) = match &watched {
        Some(watched) => watched.cost(),
        None => (reading.cost, reading.api_price),
    };
    let billed = if let Some(id) = &app.watching {
        vec![(id.as_str(), cost)]
    } else {
        vec![
            ("main", (cost - reading.costs.workers.billed).max(0.0)),
            ("workers", reading.costs.workers.billed),
        ]
    };
    for (who, cost) in billed.into_iter().filter(|(_, cost)| *cost >= 0.005) {
        after.push(sep());
        after.push(Span::styled(
            format!("{who}: {}", protocol::dollars(cost)),
            theme.dim(),
        ));
    }
    if app.prefs.api_prices
        && let Some(api) = api_price.filter(|api| *api >= 0.005)
    {
        after.push(sep());
        after.push(Span::styled(
            format!(
                "{} {} at API prices",
                glyphs::render("≈"),
                protocol::dollars(api)
            ),
            theme.dim(),
        ));
    }
    if app.view != View::Full {
        after.push(sep());
        after.push(Span::styled(app.view.name().to_string(), theme.dim()));
    }
    let width = |spans: &[Span]| spans.iter().map(Span::width).sum::<usize>();
    // Drop a worker's parent before the main plan's first window.
    if width(&left) + width(&after) + width(&plan_figures(app, PLAN_CUTS - 1)) > area.width as usize
        && let Some(at) = left
            .iter()
            .position(|span| span.content.starts_with(" (under "))
    {
        left.remove(at);
    }
    let room = (area.width as usize).saturating_sub(width(&left) + width(&after));
    let plans = (0..PLAN_CUTS)
        .map(|cut| plan_figures(app, cut))
        .find(|spans| width(spans) <= room)
        .unwrap_or_else(|| plan_figures(app, PLAN_CUTS));
    left.extend(plans);
    left.extend(after);

    // The key that matters now, or a word for a moment.
    let right: Vec<Span<'static>> = if let Some(hint) = app.hint() {
        vec![
            Span::styled(hint.to_string(), theme.accent()),
            Span::raw(" "),
        ]
    } else {
        let pairs: &[(&str, &str)] = if let Some((_, keys)) = dictation {
            keys
        } else if app.list_focus.is_some() {
            &[("Enter", "view"), ("Esc", "back to the box")]
        } else if app.watching.is_some() && app.command_running() {
            &[("Ctrl+B", "background"), ("Esc", "back")]
        } else if app.watching.is_some() {
            &[("Esc", "back")]
        } else if app.activity.working && !app.agent_waits() && app.command_running() {
            &[("Ctrl+B", "background"), ("Ctrl+C", "stop")]
        } else if app.activity.working && !app.agent_waits() {
            &[("Ctrl+C", "stop")]
        } else {
            &[]
        };
        let mut spans = hints(theme, pairs);
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans
    };
    // Then the worker's starter goes, before the figures at the row's end
    // are cut.
    if left.iter().map(|span| span.width()).sum::<usize>() > area.width as usize
        && let Some(at) = left
            .iter()
            .position(|span| span.content.starts_with(" (under "))
    {
        left.remove(at);
    }
    // Nothing before the first item, so no separator before it either.
    if left
        .get(1)
        .is_some_and(|span| span.content == sep().content)
    {
        left.remove(1);
    }
    let left = Line::from(left);
    let right = Line::from(right);
    let (lw, rw) = (left.width() as u16, right.width() as u16);
    // A hint too long to show beside the status shows in its place while
    // it lasts.
    if app.hint().is_some() && lw + rw + 2 > area.width {
        frame
            .buffer_mut()
            .set_line(area.x, area.y, &right, area.width);
        return;
    }
    frame
        .buffer_mut()
        .set_line(area.x, area.y, &left, area.width);
    if lw + rw + 2 <= area.width {
        frame
            .buffer_mut()
            .set_line(area.right() - rw, area.y, &right, rw);
    }
}

/// The steps the plans' figures take, one after the other, when the status
/// line is too wide. The plans the main agent isn't on go, then the credits,
/// then the main agent's plan's first window (5 hours).
const PLAN_CUTS: usize = 3;

/// A plan window from this share of its use on is in the warning colour.
const PLAN_WARNS_AT: f64 = 80.0;

/// The plans' usage in the status line, each with a separator before it,
/// every plan the session used, named when there are more than one, the
/// main agent's first (`Claude 5h: 3% · 7d: 23% · ChatGPT 5h: 12% · 7d:
/// 40% · credits: 12.50`), with `cut` of the [`PLAN_CUTS`] steps taken.
/// Where the main agent is on no plan, the first plan stands in for its
/// plan.
fn plan_figures(app: &App, cut: usize) -> Vec<Span<'static>> {
    let theme = &app.theme;
    let plans = &app.reading.plans;
    let sep = || Span::styled(glyphs::render(" · ").into_owned(), theme.dim());
    let main = plans
        .iter()
        .position(|plan| Some(plan.plan.as_str()) == app.reading.main_plan)
        .unwrap_or(0);
    let order = std::iter::once(main).chain((0..plans.len()).filter(|n| *n != main));
    let mut spans = Vec::new();
    for (n, plan) in order.filter_map(|n| Some((n, plans.get(n)?))) {
        let mut name = (plans.len() > 1).then(|| {
            let name = plan.plan.strip_suffix(" plan").unwrap_or(&plan.plan);
            Span::styled(format!("{name} "), theme.dim())
        });
        let first = usize::from(n == main && cut >= 3 && plan.windows.len() > 1);
        let windows = if n != main && cut >= 1 {
            &[][..]
        } else {
            &plan.windows[first..]
        };
        let mut previous_group = None;
        for window in windows {
            spans.push(sep());
            spans.extend(name.take());
            // ("5 h" as `5h`, as the plan names its windows.)
            let mut label = window.label.as_str();
            if plan.plan
                == crate::providers::plan_name(Some(arko_ai::SubscriptionPlan::Antigravity))
                && let Some((group, length)) = crate::antigravity::group_window(label)
            {
                if previous_group != Some(group) {
                    spans.push(Span::styled(format!("{group} "), theme.dim()));
                    previous_group = Some(group);
                }
                label = length;
            }
            let label = label.replace(' ', "");
            spans.push(Span::styled(
                format!("{label}: {:.0}%", window.used_percent),
                if window.used_percent >= PLAN_WARNS_AT {
                    theme.warning()
                } else {
                    theme.dim()
                },
            ));
        }
        if cut >= 2 {
            continue;
        }
        let credits = plan
            .credits
            .as_ref()
            .and_then(crate::providers::credits_figure);
        let extra = plan
            .extra_usage
            .as_ref()
            .and_then(crate::providers::extra_usage_figure);
        let set_aside = (plan.set_aside > 0).then(|| format!("{} set aside", plan.set_aside));
        for figure in credits.into_iter().chain(extra).chain(set_aside) {
            spans.push(sep());
            spans.push(Span::styled(figure, theme.dim()));
        }
    }
    spans
}

/// `seconds` as a clock, like `14s`, `2m14s`, `1h02m`.
fn clock(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// The commands matching what is typed, above the status line. Returns the
/// rows it takes.
fn draw_menu(frame: &mut Frame, app: &App, above: Rect) -> u16 {
    let theme = &app.theme;
    let items = app.menu_items();
    let rows = items.len().min(MENU_LINES).min(above.height as usize);
    if rows == 0 {
        return 0;
    }
    let selected = app.menu.selected.min(items.len() - 1);
    let first = selected.saturating_sub(rows - 1);
    let rect = Rect::new(
        above.x,
        above.bottom() - rows as u16,
        above.width,
        rows as u16,
    );
    let surface = if theme.is_terminal() {
        theme.base()
    } else {
        Style::new().bg(theme.raised).fg(theme.text)
    };
    frame.buffer_mut().set_style(rect, surface);
    let name_width = items.iter().map(|c| c.name.len()).max().unwrap_or(8);
    for (row, command) in items.iter().enumerate().skip(first).take(rows) {
        let y = rect.y + (row - first) as u16;
        let chosen = row == selected;
        let mut spans = vec![
            Span::raw("   "),
            Span::styled(
                format!("{:<name_width$}", command.name),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::raw(command.about.to_string()),
        ];
        // What it takes, on the row chosen.
        if chosen && !command.args.is_empty() {
            spans.push(Span::raw(format!("  {}", command.args)));
        }
        if chosen {
            let line_rect = Rect::new(rect.x, y, rect.width, 1);
            frame.buffer_mut().set_style(line_rect, theme.chosen());
            for span in &mut spans {
                span.style = theme.chosen();
            }
        }
        let line = Line::from(spans);
        let cut: Vec<Span> = wrap::wrap(&line.spans, rect.width as usize, 0)
            .into_iter()
            .next()
            .unwrap_or_default();
        frame
            .buffer_mut()
            .set_line(rect.x, y, &Line::from(cut), rect.width);
    }
    rows as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{Activity, AgentStatus, Item, Kind, Question, Update, WorkerState};
    use crate::tui::app::App;
    use crate::tui::golden;
    use termelon::event::{KeyCode, KeyEvent, KeyModifiers};

    /// The transcript's views of the session `ARKO_SCENARIO` names, at 100
    /// columns, in the folder `ARKO_RENDERINGS` names (`remote::scenario`):
    /// Full, Quiet closed, Quiet with every row open, Messages, Messages with
    /// each turn's count open, and the own view (Full) of the worker r3 when
    /// the session has it. Each view's `-bottom` file is the foot of a
    /// screen 20 rows tall before anything opens, where the space around
    /// the Working line and the messages waiting to be read shows.
    /// With `ARKO_RENDER_STEPS` set, each step gets its own folder, at 100
    /// and 50 columns, including the worker's Quiet views, with all folds open.
    #[test]
    #[ignore]
    fn renderings() {
        let (Ok(script), Ok(out)) = (
            std::env::var("ARKO_SCENARIO"),
            std::env::var("ARKO_RENDERINGS"),
        ) else {
            return;
        };
        crate::remote::scenario::render(&script, &out, |feed, out| {
            draw_renderings(feed, out, 100);
            if std::env::var_os("ARKO_RENDER_STEPS").is_some() {
                draw_renderings(feed, out, 50);
            }
        });
    }

    fn draw_renderings(feed: &crate::remote::Feed, out: &str, width: u16) {
        use crate::tui::transcript::View;
        let steps = std::env::var_os("ARKO_RENDER_STEPS").is_some();
        for (view, name, open, worker) in [
            (View::Full, "full", true, None),
            (View::Full, "full-closed", false, None),
            (View::Quiet, "quiet-closed", false, None),
            (View::Quiet, "quiet-open", true, None),
            (View::Messages, "messages", false, None),
            (View::Messages, "messages-open", true, None),
            (View::Full, "worker-r3", false, Some("r3")),
            (View::Quiet, "worker-r3-quiet-closed", false, Some("r3")),
            (View::Quiet, "worker-r3-quiet-open", true, Some("r3")),
        ] {
            let name = if steps {
                format!("{name}-{width}")
            } else {
                name.to_string()
            };
            let shown = || {
                let mut app = app();
                app.reset(feed.subscribe().0);
                app.set_view(view);
                app.watching = worker.map(str::to_string);
                app
            };
            let mut app = shown();
            if let Some(worker) = worker
                && app.transcript.worker(worker).is_none()
            {
                continue;
            }
            // The bottom of a screen 20 rows tall, as it shows before
            // anything opens, its blank rows too.
            let (rows, _) = screen_html(&mut app, width, 20);
            std::fs::write(format!("{out}/terminal-{name}-bottom.txt"), rows.join("\n")).unwrap();
            // (A screen that grows keeps its lines where they were, so the
            // whole transcript is drawn on a screen that starts tall.)
            let mut app = shown();
            screen_html(&mut app, width, 800);
            if open || (steps && view == View::Full && worker.is_some()) {
                if steps {
                    app.transcript.open_all_for_renderings(view, worker);
                } else {
                    app.transcript.open_for_renderings(view);
                }
            }
            // As tall as it takes, from its first line, without the empty
            // rows between its last and the status line, as text and in its
            // colours as HTML.
            let (rows, html) = screen_html(&mut app, width, 800);
            let first = rows.iter().position(|row| !row.is_empty()).unwrap_or(0);
            let bar = rows
                .iter()
                .position(|row| row.starts_with('─'))
                .unwrap_or(rows.len());
            let last = rows[..bar]
                .iter()
                .rposition(|row| !row.is_empty())
                .unwrap_or(first);
            let shown: Vec<usize> = (first..=last).chain(bar..rows.len()).collect();
            let pick = |lines: &[String]| -> Vec<String> {
                shown.iter().map(|at| lines[*at].clone()).collect()
            };
            let text = pick(&rows).join("\n") + "\n";
            std::fs::write(format!("{out}/terminal-{name}.txt"), text).unwrap();
            let (background, foreground) = (css(app.theme.background), css(app.theme.text));
            let html = format!(
                "<!doctype html><meta charset=utf-8><body style=\"margin:0;background:{}\"><pre style=\"margin:0;padding:12px;font:13px/1.3 'JetBrains Mono',monospace;color:{}\">{}</pre>",
                background.unwrap_or_default(),
                foreground.unwrap_or_default(),
                pick(&html).join("\n")
            );
            std::fs::write(format!("{out}/terminal-{name}.html"), html).unwrap();
        }
    }

    /// The scripted session of `src/remote/scenarios/thinking.json`, drawn
    /// at the steps where the transcript's rules show, matches the files
    /// in `tests/transcript/`, a file for each view and width with a section
    /// for each step, in the full set of symbols. `UPDATE_GOLDENS=1` writes
    /// them again. What the clock decides is made steady, each worker having
    /// run 2 s and the spinner showing its first frame.
    #[test]
    fn the_scripted_session_draws_as_its_goldens() {
        use crate::tui::transcript::View;
        scripted_goldens("thinking.json", "", |step| {
            let closed = ["02", "06", "12", "13", "14", "26", "31", "33"];
            let open = ["13", "17", "33"];
            let mut views = Vec::new();
            if closed.contains(&step) {
                views.push((View::Quiet, "quiet-closed", false, None));
            }
            if open.contains(&step) {
                views.push((View::Quiet, "quiet-open", true, None));
            }
            if step == "33" {
                views.push((View::Full, "full", false, None));
                views.push((View::Messages, "messages-open", true, None));
                views.push((View::Quiet, "worker-r3-quiet-open", true, Some("r3")));
            }
            views
        });
    }

    /// The scripted session of `src/remote/scenarios/workers.json` matches
    /// its files in `tests/transcript/` (`workers-*`), as
    /// [`the_scripted_session_draws_as_its_goldens`] does. Each start is one
    /// row in every view, which says "starting" until its worker has an ID,
    /// then how the worker stands, and opens to its task. A message that set
    /// a worker going again is that worker's latest row.
    #[test]
    fn the_workers_session_draws_as_its_goldens() {
        use crate::tui::transcript::View;
        scripted_goldens("workers.json", "workers-", |step| {
            let mut views = Vec::new();
            if ["05", "08", "11", "18", "26", "31"].contains(&step) {
                views.push((View::Quiet, "quiet-closed", false, None));
            }
            if ["05", "18", "26"].contains(&step) {
                views.push((View::Quiet, "quiet-open", true, None));
            }
            if ["05", "11", "26", "31"].contains(&step) {
                views.push((View::Full, "full", false, None));
                views.push((View::Messages, "messages", false, None));
            }
            if step == "26" {
                views.push((View::Messages, "messages-open", true, None));
            }
            views
        });
    }

    /// Draws the session of the script `script` (in `src/remote/scenarios/`)
    /// in the views `views` gives for each step, at 100 and 50 columns, and
    /// checks the drawings against `tests/transcript/{prefix}{view}-{width}.txt`
    /// (`UPDATE_GOLDENS=1` writes them again). Each view is a name, whether
    /// it opens every fold, and the worker whose own view it is. What the
    /// clock decides is made steady. Each worker that ran has run 2 s, each
    /// call that runs started just now, and the spinner shows its first
    /// frame.
    fn scripted_goldens(
        script: &str,
        prefix: &str,
        views: impl Fn(
            &str,
        ) -> Vec<(
            crate::tui::transcript::View,
            &'static str,
            bool,
            Option<&'static str>,
        )>,
    ) {
        use std::collections::BTreeMap;
        let _full = crate::glyphs::tests::choose_symbols(crate::glyphs::Symbols::Full);
        let root = env!("CARGO_MANIFEST_DIR");
        let script = format!("{root}/src/remote/scenarios/{script}");
        let dir = std::path::PathBuf::from(root).join("tests/transcript");
        let mut files: BTreeMap<String, String> = BTreeMap::new();
        crate::remote::scenario::play_each(&script, |step, label, feed| {
            let step = format!("{step:02}");
            for (view, name, opened, worker) in views(&step) {
                for width in [100u16, 50] {
                    let mut app = app();
                    let mut snapshot = feed.subscribe().0;
                    for worker in &mut snapshot.workers {
                        let ran = worker.started_at.is_some() || worker.ran_ms > 0;
                        (worker.ran_ms, worker.running_since) = (if ran { 2000 } else { 0 }, None);
                    }
                    // (A call that runs says how long it ran from a second on.)
                    let now = chrono::Utc::now().timestamp_millis();
                    for item in &mut snapshot.items {
                        if item.status == Some(crate::remote::CallStatus::Running) {
                            item.at = now;
                        }
                    }
                    app.reset(snapshot);
                    app.set_view(view);
                    app.watching = worker.map(str::to_string);
                    screen(&mut app, width, 400);
                    if opened {
                        app.transcript.open_all_for_renderings(view, worker);
                    }
                    let rows = screen(&mut app, width, 400);
                    let bar = rows
                        .iter()
                        .position(|row| row.starts_with('─'))
                        .unwrap_or(rows.len());
                    let first = rows.iter().position(|row| !row.is_empty()).unwrap_or(0);
                    let last = rows[..bar]
                        .iter()
                        .rposition(|row| !row.is_empty())
                        .unwrap_or(first);
                    let file = files
                        .entry(format!("{prefix}{name}-{width}.txt"))
                        .or_default();
                    file.push_str(&format!("## {step} {label}\n"));
                    for row in &rows[first..=last] {
                        file.push_str(&steady(row));
                        file.push('\n');
                    }
                    file.push('\n');
                }
            }
        });
        for (name, text) in files {
            let path = dir.join(&name);
            if std::env::var_os("UPDATE_GOLDENS").is_some() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &text).unwrap();
            }
            let golden = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(golden == text, "{name} differs:\n{text}");
        }
    }

    /// `row` with a spinner's frame, which the clock decides, as its first.
    fn steady(row: &str) -> String {
        let (frames, _) = crate::glyphs::spinner_frames(crate::glyphs::symbols());
        row.chars()
            .map(|c| match frames.contains(&c.to_string().as_str()) {
                true => frames[0].to_string(),
                false => c.to_string(),
            })
            .collect()
    }

    #[test]
    fn step_renderings_open_a_workers_thinking_and_call_content() {
        use crate::tui::transcript::View;
        let path = format!(
            "{}/src/remote/scenarios/thinking.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let feed = crate::remote::scenario::play(&path);
        let mut app = app();
        app.reset(feed.subscribe().0);
        app.watching = Some("r3".into());
        app.set_view(View::Quiet);
        app.transcript
            .open_all_for_renderings(View::Quiet, Some("r3"));
        let text = screen(&mut app, 100, 80).join("\n");
        assert!(
            text.contains("Both values are 10, exactly the boundary"),
            "{text}"
        );
        assert!(text.contains("\"expires\": 10"), "{text}");
    }

    /// A colour as CSS writes it, where it's one of red, green and blue.
    fn css(color: termelon::style::Color) -> Option<String> {
        match color {
            termelon::style::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
            _ => None,
        }
    }

    /// The screen at `width` by `height`, its rows as text and as HTML in
    /// their cells' colours.
    fn screen_html(app: &mut App, width: u16, height: u16) -> (Vec<String>, Vec<String>) {
        use termelon::style::Modifier;
        let (_, buffer) = golden::drawn(width, height, |frame| draw(frame, app));
        let mut text = Vec::new();
        let mut html = Vec::new();
        for y in 0..height {
            let mut row = String::new();
            let mut painted = String::new();
            let mut x = 0;
            while x < width {
                let look = |x: u16| {
                    let cell = buffer.cell((x, y)).unwrap();
                    (cell.fg(), cell.bg(), cell.modifier())
                };
                let (fg, bg, modifier) = look(x);
                let mut run = String::new();
                while x < width && look(x) == (fg, bg, modifier) {
                    run.push_str(buffer.symbol((x, y)));
                    x += 1;
                }
                row.push_str(&run);
                let mut rule = String::new();
                if let Some(fg) = css(fg) {
                    rule.push_str(&format!("color:{fg};"));
                }
                if let Some(bg) = css(bg) {
                    rule.push_str(&format!("background:{bg};"));
                }
                if modifier.contains(Modifier::BOLD) {
                    rule.push_str("font-weight:bold;");
                }
                if modifier.contains(Modifier::ITALIC) {
                    rule.push_str("font-style:italic;");
                }
                if modifier.contains(Modifier::DIM) {
                    rule.push_str("opacity:0.6;");
                }
                let run = run
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                painted.push_str(&format!("<span style=\"{rule}\">{run}</span>"));
            }
            text.push(row.trim_end().to_string());
            html.push(painted);
        }
        (text, html)
    }

    fn app() -> App {
        use crate::tui::app::Info;
        use crate::tui::input::{Editor, History};
        use crate::tui::theme::{Catalog, Depth};
        App::new(
            crate::remote::Snapshot::default(),
            Editor::new(History::load(None)),
            Info {
                workspace: "work".into(),
                handover_at: 250_000,
                ..Info::default()
            },
            Catalog::load(None),
            Depth::Rgb,
        )
    }

    fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        golden::rows(width, height, |frame| draw(frame, app))
    }

    /// The API keys menu over an 80-column screen, and the settings' row
    /// that opens it.
    #[test]
    fn the_keys_menu_fits_an_80_column_screen() {
        use crate::tui::overlay::{Overlay, SettingsRow};
        let mut app = app();
        app.key_states = crate::tui::keys_menu::tests::states;
        app.open_keys("", None);
        let rows = screen(&mut app, 80, 24);
        println!("{}", rows.join("\n"));
        assert!(
            rows.iter()
                .any(|row| row.contains("│ ▸ Anthropic      sk-ant-…a1b2    saved by Arko")),
            "{rows:#?}"
        );
        app.open_keys("add voyage", None);
        let rows = screen(&mut app, 80, 24);
        println!("{}", rows.join("\n"));
        assert!(
            rows.iter()
                .any(|row| row.contains("Paste a Voyage API key")),
            "{rows:#?}"
        );
        let row = app
            .settings_rows()
            .iter()
            .position(|row| *row == SettingsRow::Keys)
            .unwrap();
        app.overlay = Some(Overlay::Settings { row, picker: None });
        let rows = screen(&mut app, 80, 30);
        println!("{}", rows.join("\n"));
        assert!(
            rows.iter()
                .any(|row| row.contains("▸ API keys           3 of 5 set ›")),
            "{rows:#?}"
        );
        // A 24-row terminal scrolls the settings to show the row whole.
        let rows = screen(&mut app, 80, 24);
        println!("{}", rows.join("\n"));
        assert!(
            rows.iter()
                .any(|row| row.contains("search indexes. Enter opens them.")),
            "{rows:#?}"
        );
    }

    /// The session names menu over an 80-column screen, and over the stand-in
    /// symbols of terminals that lack the full ones.
    #[test]
    fn the_session_names_menu_fits_an_80_column_screen() {
        use crate::session_names::Way;
        let mut app = app();
        let temp = tempfile::tempdir().unwrap();
        crate::session_names::save(temp.path(), &[Way::ChatGptPlan, Way::ClaudePlan]).unwrap();
        app.info.root = Some(temp.path().to_path_buf());
        app.open_names();
        // Before the check is done, the ways show without what they lack.
        let rows = screen(&mut app, 80, 24);
        assert!(
            rows.iter()
                .any(|row| row.contains("[x] GPT-6 Luna on the ChatGPT plan"))
        );
        assert!(
            rows.iter().all(|row| !row.contains("No ChatGPT login")),
            "{rows:#?}"
        );
        let check = app.names_check().unwrap();
        app.names_checked(&check, crate::tui::names_menu::tests::missing());
        let rows = screen(&mut app, 80, 24);
        println!("{}", rows.join("\n"));
        for want in [
            "│ ▸ ( ) First words",
            "│   (•) Named by a model",
            "│   [x] GPT-6 Luna on the ChatGPT plan",
            "│       No ChatGPT login",
            "│   [x] Haiku 5.5 on the Claude plan",
            "│   [ ] GPT-6 Luna with the OpenAI API key",
            "│   Then the first words.",
        ] {
            assert!(
                rows.iter().any(|row| row.contains(want)),
                "{want}: {rows:#?}"
            );
        }
        assert!(rows.iter().all(|row| row.chars().count() <= 80));
        // Down to a way, where the footer offers moving it.
        for _ in 0..2 {
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        let rows = screen(&mut app, 80, 24);
        assert!(
            rows.iter().any(|row| row.contains("Shift+↑ ↓  move")),
            "{rows:#?}"
        );
    }

    /// The settings list the ChatGPT logins, in order, on the row of
    /// `/chatgpt`.
    #[test]
    fn the_settings_list_the_chatgpt_logins() {
        use crate::tui::overlay::{Overlay, SettingsRow};
        let mut app = app();
        app.login_paths =
            std::sync::Arc::new(|| vec!["/a/auth.json".into(), "/b/auth.json".into()]);
        let row = app
            .settings_rows()
            .iter()
            .position(|row| *row == SettingsRow::Logins)
            .unwrap();
        app.overlay = Some(Overlay::Settings { row, picker: None });
        let rows = screen(&mut app, 80, 30);
        assert!(
            rows.iter()
                .any(|row| row.contains("▸ ChatGPT logins     2")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("1 /a/auth.json · 2 /b/auth.json")),
            "{rows:#?}"
        );
        // With none, the row says so and how to add one.
        app.login_paths = std::sync::Arc::new(Vec::new);
        let rows = screen(&mut app, 80, 30);
        assert!(
            rows.iter()
                .any(|row| row.contains("None. /chatgpt add PATH adds one.")),
            "{rows:#?}"
        );
    }

    /// The input box moves a word that crosses its edge whole to the next
    /// line, and the cursor is drawn after it.
    #[test]
    fn the_input_box_wraps_whole_words_with_the_cursor_after_them() {
        let mut app = app();
        for c in "Please explain the Methodology".chars() {
            app.editor.insert(c);
        }
        let mut terminal = golden::terminal(30, 12);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let rows = terminal.screen().rows();
        assert_eq!(rows[9], " › Please explain the");
        assert_eq!(rows[10], "   Methodology");
        let cursor = terminal.cursor().unwrap().position;
        assert_eq!((cursor.x, cursor.y), (14, 10));
    }

    /// Text that fills the input box's row exactly leaves the cursor no cell
    /// there, so the cursor starts the next row instead of covering the last
    /// character, and the next character goes where it is.
    #[test]
    fn the_cursor_after_a_full_row_starts_the_next_one() {
        let mut app = app();
        // 26 columns, the width of a 30-column screen's box.
        for c in "abcdefghijklmnopqrstuvwxyz".chars() {
            app.editor.insert(c);
        }
        let mut terminal = golden::terminal(30, 12);
        let mut drawn = |app: &mut App| {
            terminal.draw(|frame| draw(frame, app)).unwrap();
            let mut rows = terminal.screen().rows();
            let cursor = terminal.cursor().unwrap().position;
            (rows.remove(9), rows.remove(9), (cursor.x, cursor.y))
        };
        assert_eq!(
            drawn(&mut app),
            (
                " › abcdefghijklmnopqrstuvwxyz".to_string(),
                String::new(),
                (3, 10)
            )
        );
        app.editor.insert('!');
        assert_eq!(
            drawn(&mut app),
            (
                " › abcdefghijklmnopqrstuvwxyz".to_string(),
                "   !".to_string(),
                (4, 10)
            )
        );
    }

    /// A list taller than its area counts what it hides above and below
    /// the workers it shows, as the focus moves and as workers come and go.
    #[test]
    fn the_agent_list_counts_the_workers_above_and_below_it() {
        use crate::remote::WorkerState::{Finished, Running};
        use crate::tui::app::tests::{ended_earlier, worker};
        let mut app = app();
        for n in 1..=6 {
            let summary = worker(&format!("r{n}"), Running);
            app.update(Update::Worker(summary), Activity::default);
        }
        let list = |app: &mut App| {
            let rows = screen(app, 80, 40);
            rows[rows.len() - 7..].to_vec()
        };
        let name = |row: &String| {
            row.split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string()
        };
        // One more worker than fits, so the last is below.
        let shown = list(&mut app);
        assert_eq!(shown[6], "   … 1 more", "{shown:#?}");
        assert_eq!(
            shown.iter().map(name).collect::<Vec<_>>(),
            ["main", "r1", "r2", "r3", "r4", "r5", "1"]
        );
        // At the bottom, it is shown, and the first is counted on top the
        // same way.
        app.list_focus = Some(6);
        let shown = list(&mut app);
        assert_eq!(shown[1], "   … 1 more", "{shown:#?}");
        assert_eq!(
            shown.iter().map(name).collect::<Vec<_>>(),
            ["main", "1", "r2", "r3", "r4", "r5", "r6"]
        );
        // A list with room for one count says which way each one is.
        app.list_focus = Some(5);
        let rows = screen(&mut app, 80, 12);
        assert_eq!(
            rows[rows.len() - 1],
            "   … 4 more above, 1 more below",
            "{rows:#?}"
        );
        // A worker leaves the list, so the others fit, and nothing is counted.
        app.update(
            Update::Worker(ended_earlier("r1", Finished)),
            Activity::default,
        );
        let rows = screen(&mut app, 80, 40);
        assert!(!rows.iter().any(|row| row.ends_with(" more")), "{rows:#?}");
    }

    /// The agent list under the input, with the main agent, five of the workers
    /// running and how many more. A worker that ended more than five minutes
    /// ago isn't in it.
    #[test]
    fn the_agent_list_shows_five_workers_running_and_counts_the_rest() {
        use crate::remote::WorkerState::{Finished, Running};
        use crate::tui::app::tests::ended_earlier;
        let mut app = app();
        let states = [
            Running, Finished, Running, Running, Running, Running, Running, Running,
        ];
        for (n, state) in states.into_iter().enumerate() {
            let summary = ended_earlier(&format!("r{}", n + 1), state);
            app.update(Update::Worker(summary), Activity::default);
        }
        let rows = screen(&mut app, 80, 40);
        println!("{}", rows.join("\n"));
        let list = &rows[rows.len() - 7..];
        let names: Vec<&str> = list
            .iter()
            .map(|row| row.split_whitespace().nth(1).unwrap_or_default())
            .collect();
        assert_eq!(
            names,
            ["main", "r1", "r3", "r4", "r5", "r6", "2"],
            "{list:#?}"
        );
        assert_eq!(list[6], "   … 2 more");
        assert!(!rows.iter().any(|row| row.contains("r2")), "{rows:#?}");
    }

    /// The main agent's row in the agent list counts the workers running,
    /// which the status line leaves out, and says nothing once none runs.
    #[test]
    fn the_main_agents_row_counts_the_workers_running() {
        use crate::remote::WorkerState::{Finished, Queued, Running};
        use crate::tui::app::tests::worker;
        let mut app = app();
        for (id, state) in [
            ("r1", Running),
            ("r2", Queued),
            ("r3", Running),
            ("r4", Finished),
        ] {
            app.update(Update::Worker(worker(id, state)), Activity::default);
        }
        let rows = screen(&mut app, 80, 40);
        let main = &rows[rows.len() - 5];
        assert!(
            main.starts_with(" ● main ") && main.ends_with(" 2 running"),
            "{rows:#?}"
        );
        assert!(!status_row(&rows).contains("worker"), "{rows:#?}");
        for id in ["r1", "r3"] {
            app.update(Update::Worker(worker(id, Finished)), Activity::default);
        }
        let rows = screen(&mut app, 80, 40);
        assert_eq!(rows[rows.len() - 5], " ● main", "{rows:#?}");
    }

    /// A worker that ended stays in the agent list with a filled bullet in
    /// its state's colour, the theme's success colour once it finished. The
    /// one shown keeps its name in bold.
    #[test]
    fn ended_workers_have_a_filled_bullet_in_their_state_s_colour() {
        use crate::remote::WorkerState::{Failed, Finished, Running, Stopped};
        use crate::tui::app::tests::worker;
        let mut app = app();
        for (id, state) in [
            ("r1", Running),
            ("r2", Finished),
            ("r3", Failed),
            ("r4", Stopped),
        ] {
            app.update(Update::Worker(worker(id, state)), Activity::default);
        }
        let theme = app.theme.clone();
        assert_ne!(theme.success().fg, theme.accent().fg);
        let mut terminal = golden::terminal(80, 40);
        let mut look = |app: &mut App| {
            let buffer = terminal
                .draw(|frame| draw(frame, app))
                .unwrap()
                .buffer()
                .clone();
            // Each agent's bullet, its colour, and whether its name is bold.
            (35..40)
                .map(|y| {
                    let name: String = (3..7).map(|x| buffer.symbol((x, y))).collect();
                    let bullet = buffer.cell((1, y)).unwrap();
                    let bold = buffer
                        .cell((3, y))
                        .unwrap()
                        .modifier()
                        .contains(Modifier::BOLD);
                    (
                        name.trim().to_string(),
                        bullet.symbol().to_string(),
                        bullet.fg(),
                        bold,
                    )
                })
                .collect::<Vec<_>>()
        };
        let row = |name: &str, bullet: &str, style: Style, bold| {
            (
                name.to_string(),
                bullet.to_string(),
                style.fg.unwrap(),
                bold,
            )
        };
        assert_eq!(
            look(&mut app),
            [
                row("main", "●", theme.accent(), true),
                row("r1", "○", theme.dim(), false),
                row("r2", "●", theme.success(), false),
                row("r3", "●", theme.error(), false),
                row("r4", "●", theme.warning(), false),
            ]
        );
        app.watch(Some("r2".into()));
        assert_eq!(
            look(&mut app)[..3],
            [
                row("main", "○", theme.dim(), false),
                row("r1", "○", theme.dim(), false),
                row("r2", "●", theme.success(), true),
            ]
        );
    }

    /// The agent list's state, time and tool calls are columns as wide as
    /// their widest figure in the rows drawn, with one space on each side of
    /// the dots. A longer time or more tool calls in one row widen the
    /// columns of them all.
    #[test]
    fn the_agent_list_s_figures_line_up() {
        use crate::remote::WorkerState::{Queued, Running};
        use crate::tui::app::tests::worker;
        let mut app = app();
        let add = |app: &mut App, id: &str, state, ran_ms, tool_calls| {
            let mut summary = worker(id, state);
            summary.ran_ms = ran_ms;
            summary.tool_calls = tool_calls;
            app.update(Update::Worker(summary), Activity::default);
        };
        // The figures from the state's column on, `width` wide, which is as
        // far left of the tool calls in every row.
        let figures = |app: &mut App, rows: usize, width: usize| {
            let screen = screen(app, 80, 40);
            let list = &screen[screen.len() - rows..];
            let columns: Vec<String> = list
                .iter()
                .map(|row| {
                    let calls = row[..row.find(" tool call").unwrap()].chars().count();
                    row.chars().skip(calls - width).collect()
                })
                .collect();
            // Each dot has a space on each side, and the second is in the
            // same column in every row.
            let mut second = Vec::new();
            for row in &columns {
                let chars: Vec<char> = row.chars().collect();
                let dots: Vec<usize> = (0..chars.len()).filter(|at| chars[*at] == '·').collect();
                for at in &dots {
                    assert_eq!((chars[at - 1], chars[at + 1]), (' ', ' '), "{columns:#?}");
                }
                second.push(*dots.last().unwrap());
            }
            assert!(second.iter().all(|at| *at == second[0]), "{columns:#?}");
            columns
        };
        // Times under an hour add no padding.
        add(&mut app, "r1", Running, 720_000, 18);
        add(&mut app, "r2", Running, 2_700_000, 104);
        add(&mut app, "r3", Running, 45_000, 1);
        add(&mut app, "r4", Queued, 0, 0);
        assert_eq!(
            figures(&mut app, 4, 7 + 3 + 3 + 3 + 3),
            [
                "running · 12m ·  18 tool calls".to_string(),
                "running · 45m · 104 tool calls".to_string(),
                "running · 45s ·   1 tool call".to_string(),
                format!("queued{}·   0 tool calls", " ".repeat(8)),
            ]
        );
        // A row with hours and thousands of tool calls widens them for all.
        add(&mut app, "r5", Running, 36_300_000, 1234);
        assert_eq!(
            figures(&mut app, 5, 7 + 3 + 7 + 3 + 4),
            [
                "running ·     12m ·   18 tool calls".to_string(),
                "running ·     45m ·  104 tool calls".to_string(),
                "running ·     45s ·    1 tool call".to_string(),
                format!("queued{}·    0 tool calls", " ".repeat(12)),
                "running · 10h 05m · 1234 tool calls".to_string(),
            ]
        );
    }

    /// A worker's workers follow it in the agent list, indented two columns
    /// for each level, with their IDs lined up in one column. The family is
    /// listed together whatever order the workers started in.
    #[test]
    fn the_agent_list_shows_a_workers_workers_under_it() {
        use crate::remote::WorkerState::Running;
        use crate::tui::app::tests::worker;
        let mut app = app();
        for (id, parent, depth) in [
            ("r1", None, 1),
            ("r2", None, 1),
            ("r3", Some("r1"), 2),
            ("r4", Some("r3"), 3),
            ("r5", Some("r2"), 2),
        ] {
            let mut summary = worker(id, Running);
            summary.parent = parent.map(str::to_string);
            summary.depth = depth;
            app.update(Update::Worker(summary), Activity::default);
        }
        for width in [100, 80] {
            let rows = screen(&mut app, width, 40);
            let list = &rows[rows.len() - 6..];
            let ids: Vec<&str> = list
                .iter()
                .map(|row| row.split_whitespace().nth(1).unwrap_or_default())
                .collect();
            assert_eq!(ids, ["main", "r1", "r3", "r4", "r2", "r5"], "{list:#?}");
            // The IDs start at the main agent's column plus the indent.
            let at = |row: &String| row.chars().position(|c| c == 'm' || c == 'r').unwrap();
            let columns: Vec<usize> = list.iter().map(at).collect();
            assert_eq!(columns, [3, 3, 5, 7, 3, 5], "{width}: {list:#?}");
        }
        // Tab goes through the family in the list's order.
        let order: Vec<String> = app
            .list()
            .into_iter()
            .map(|row| row.map_or("main".to_string(), |worker| worker.id.clone()))
            .collect();
        assert_eq!(order, ["main", "r1", "r3", "r4", "r2", "r5"]);
        // The counts above and below count rows of the family order.
        let mut crowded = self::app();
        for (id, parent, depth) in [
            ("r1", None, 1),
            ("r2", None, 1),
            ("r3", Some("r1"), 2),
            ("r4", Some("r3"), 3),
            ("r5", Some("r2"), 2),
            ("r6", Some("r4"), 4),
            ("r7", Some("r4"), 4),
            ("r8", Some("r2"), 2),
        ] {
            let mut summary = worker(id, Running);
            summary.parent = parent.map(str::to_string);
            summary.depth = depth;
            crowded.update(Update::Worker(summary), Activity::default);
        }
        let rows = screen(&mut crowded, 80, 40);
        let list = &rows[rows.len() - 7..];
        let ids: Vec<&str> = list
            .iter()
            .map(|row| row.split_whitespace().nth(1).unwrap_or_default())
            .collect();
        assert_eq!(
            ids,
            ["main", "r1", "r3", "r4", "r6", "r7", "3"],
            "{list:#?}"
        );
        assert_eq!(list[6], "   … 3 more");
    }

    /// A worker on another model than the session's workers say so on its
    /// row, with its effort, and one on that model says nothing.
    #[test]
    fn the_agent_list_names_a_workers_model_when_it_is_not_the_default() {
        use crate::remote::WorkerState::Running;
        use crate::tui::app::tests::worker;
        let mut app = app();
        app.reading.models.workers = "gpt-6-luna".into();
        let mut default = worker("r1", Running);
        default.model = Some("gpt-6-luna".into());
        default.effort = Some("high".into());
        let mut other = worker("r2", Running);
        other.model = Some("gpt-6.2-sol".into());
        other.effort = Some("xhigh".into());
        let mut plan = worker("r3", Running);
        plan.model = Some("cc:claude-haiku-5-5".into());
        let unknown = worker("r4", Running);
        for summary in [default, other, plan, unknown] {
            app.update(Update::Worker(summary), Activity::default);
        }
        let rows = screen(&mut app, 100, 30);
        let list = &rows[rows.len() - 4..];
        assert!(list[0].contains("r1    Task of r1"), "{list:#?}");
        assert!(list[1].contains("r2    sol xhigh  Task of r2"), "{list:#?}");
        assert!(list[2].contains("r3    cc:haiku  Task of r3"), "{list:#?}");
        assert!(list[3].contains("r4    Task of r4"), "{list:#?}");
    }

    /// The quit popup over an 80-column screen, with the background jobs, each
    /// cut to fit with how long it has run, the workers that stop too, and
    /// the choices. The settings' row that turns it off.
    #[test]
    fn the_quit_popup_lists_the_jobs_and_the_workers() {
        use crate::tui::app::tests::job;
        use crate::tui::overlay::{Overlay, SettingsRow};
        use std::time::Duration;
        let mut app = app();
        let long = format!("cargo build --release {}", "x".repeat(80));
        app.reading.workers_running = vec![("r1".into(), None)];
        app.ask_quit(vec![
            job("sleep 300", Duration::from_secs(150)),
            job(&format!("{long}\necho done"), Duration::from_secs(5)),
        ]);
        let rows = screen(&mut app, 80, 24);
        println!("{}", rows.join("\n"));
        let row = |text: &str| {
            rows.iter()
                .find(|row| row.contains(text))
                .unwrap_or_else(|| panic!("no {text:?} in {rows:#?}"))
        };
        row("Quit Arko");
        row("2 background jobs are running. They stop when Arko");
        assert!(row("sleep 300").ends_with("2m │"), "{rows:#?}");
        let cut = row("cargo build --release xx");
        assert!(cut.ends_with("5s │") && !cut.contains(&long), "{rows:#?}");
        row("1 worker is running too. It stops as well, and resuming");
        row("Quit now?");
        assert!(row(" Yes ").contains("[ ] Don't ask again"), "{rows:#?}");
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let rows = screen(&mut app, 80, 24);
        assert!(
            rows.iter().any(|row| row.contains("[x] Don't ask again")),
            "{rows:#?}"
        );

        let row = app
            .settings_rows()
            .iter()
            .position(|row| *row == SettingsRow::ConfirmQuit)
            .unwrap();
        app.overlay = Some(Overlay::Settings { row, picker: None });
        let rows = screen(&mut app, 80, 30);
        println!("{}", rows.join("\n"));
        assert!(
            rows.iter()
                .any(|row| row.contains("▸ Ask first          on   off")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("With background jobs running, quitting asks")),
            "{rows:#?}"
        );
    }

    #[test]
    fn the_empty_screen_has_the_status_line_and_a_message_box() {
        let mut app = app();
        let rows = screen(&mut app, 60, 8);
        assert_eq!(rows[3], "─".repeat(60));
        assert_eq!(rows[4], "", "nothing to say yet");
        assert_eq!(rows[5], "─".repeat(60));
        assert_eq!(rows[6], " › Message  / for commands");
        assert_eq!(rows[7], "─".repeat(60));
    }

    /// In a worker's own view, the box says where a message goes.
    #[test]
    fn a_workers_view_says_whom_the_box_messages() {
        let mut app = app();
        app.watch(Some("r1".into()));
        assert_eq!(screen(&mut app, 60, 8)[6], " › Message r1  / for commands");
    }

    fn plan(name: &str, short: f64, long: f64) -> crate::remote::PlanStatus {
        crate::remote::PlanStatus {
            plan: name.into(),
            windows: [("5 h", short), ("7 d", long)]
                .into_iter()
                .map(|(label, used_percent)| crate::remote::PlanWindow {
                    label: label.into(),
                    used_percent,
                    resets_at: None,
                })
                .collect(),
            credits: None,
            set_aside: 0,
            extra_usage: None,
            text: "not the status line".into(),
        }
    }

    fn credits() -> arko_ai::PlanCredits {
        arko_ai::PlanCredits {
            has_credits: true,
            unlimited: false,
            balance: Some("12.503417".into()),
        }
    }

    fn status_buffer(app: &App, width: u16) -> termelon::buffer::Buffer {
        golden::drawn(width, 1, |frame| draw_status(frame, app, frame.area())).1
    }

    fn bar(app: &App, width: u16) -> String {
        golden::rows(width, 1, |frame| draw_status(frame, app, frame.area())).remove(0)
    }

    #[test]
    fn a_single_plan_has_unnamed_windows_and_rounded_credits() {
        let mut app = app();
        let mut chatgpt = plan("ChatGPT plan", 3.0, 23.0);
        chatgpt.credits = Some(credits());
        app.reading.plans = vec![chatgpt];
        app.reading.plan_usage = Some("an unrelated joined line".into());
        for width in [80, 200] {
            assert_eq!(bar(&app, width), " 5h: 3% · 7d: 23% · credits: 12.50");
        }
        app.reading.plans[0].credits.as_mut().unwrap().unlimited = true;
        assert!(bar(&app, 80).ends_with("unlimited credits"));
        app.reading.plans[0].windows[0].label = "45 min".into();
        assert!(bar(&app, 80).starts_with(" 45min: 3%"));
    }

    #[test]
    fn multiple_plans_are_named_main_first_and_warn_at_eighty_percent() {
        let mut app = app();
        app.reading.plans = vec![
            plan("ChatGPT plan", 12.0, 40.0),
            plan("Claude plan", 0.0, 98.0),
        ];
        app.reading.main_plan = Some("Claude plan");
        for width in [80, 200] {
            let text = bar(&app, width);
            assert_eq!(text, " Claude 5h: 0% · 7d: 98% · ChatGPT 5h: 12% · 7d: 40%");
            let buffer = status_buffer(&app, width);
            let at = text.chars().position(|c| c == '7').unwrap() as u16;
            assert_eq!(
                buffer.cell((at, 0)).unwrap().fg(),
                app.theme.warning().fg.unwrap()
            );
            assert_eq!(
                buffer.cell((8, 0)).unwrap().fg(),
                app.theme.dim().fg.unwrap()
            );
        }
        app.reading.plans[1].windows[0].used_percent = 80.0;
        let buffer = status_buffer(&app, 80);
        assert_eq!(
            buffer.cell((8, 0)).unwrap().fg(),
            app.theme.warning().fg.unwrap()
        );
        app.reading.plans[1].windows[0].used_percent = 79.0;
        let buffer = status_buffer(&app, 80);
        assert_eq!(
            buffer.cell((8, 0)).unwrap().fg(),
            app.theme.dim().fg.unwrap()
        );
    }

    #[test]
    fn billed_costs_name_who_spent_them_and_hide_below_half_a_cent() {
        let mut app = app();
        app.reading.cost = 9.60;
        app.reading.costs.workers.billed = 8.40;
        app.reading.api_price = Some(41.20);
        for width in [80, 200] {
            assert_eq!(bar(&app, width), " main: $1.20 · workers: $8.40");
        }
        app.reading.cost = 8.404;
        assert_eq!(bar(&app, 80), " workers: $8.40");
        app.reading.costs.workers.billed = 0.004;
        app.reading.cost = 1.204;
        assert_eq!(bar(&app, 80), " main: $1.20");
        app.reading.costs.workers.billed = 0.005;
        app.reading.cost = 0.010;
        assert_eq!(bar(&app, 80), " main: $0.01 · workers: $0.01");
        let mut worker = crate::tui::app::tests::worker("r1", WorkerState::Finished);
        worker.cost_billed = 0.12;
        worker.cost_list = 2.40;
        app.update(Update::Worker(worker), Activity::default);
        app.watch(Some("r1".into()));
        for width in [80, 200] {
            let text = bar(&app, width);
            assert!(text.contains("r1: $0.12"), "{text}");
            assert!(!text.contains("main:") && !text.contains("≈"), "{text}");
        }
    }

    #[test]
    fn api_prices_in_settings_explains_the_estimate() {
        use crate::tui::overlay::{Overlay, SettingsRow};
        let mut app = app();
        let row = app
            .settings_rows()
            .iter()
            .position(|row| *row == SettingsRow::ApiPrices)
            .unwrap();
        app.overlay = Some(Overlay::Settings { row, picker: None });
        for width in [80, 200] {
            let text = screen(&mut app, width, 30).join("\n");
            assert!(text.contains("API prices"), "{text}");
            assert!(
                text.contains("Estimate plan-covered calls at API"),
                "{text}"
            );
            assert!(text.contains("Billed costs always show."), "{text}");
        }
    }

    #[test]
    fn api_price_estimates_are_opt_in_for_plans_and_workers() {
        let mut app = app();
        app.reading.plans = vec![plan("Claude plan", 0.0, 98.0)];
        app.reading.cost = 8.40;
        app.reading.costs.workers.billed = 8.40;
        app.reading.api_price = Some(41.20);
        for width in [80, 200] {
            let text = bar(&app, width);
            assert!(
                text.contains("workers: $8.40") && !text.contains("≈"),
                "{text}"
            );
        }
        app.prefs.api_prices = true;
        for width in [80, 200] {
            assert!(bar(&app, width).contains("≈ $41.20 at API prices"));
        }
        let mut worker = crate::tui::app::tests::worker("r1", WorkerState::Finished);
        worker.cost_list = 2.40;
        app.update(Update::Worker(worker), Activity::default);
        app.watch(Some("r1".into()));
        app.reading.plans.clear();
        for width in [80, 200] {
            assert!(bar(&app, width).contains("≈ $2.40 at API prices"));
        }
        app.prefs.api_prices = false;
        assert!(!bar(&app, 80).contains("API prices"));
    }

    /// A long session's figures read as people say them, the context in the
    /// largest unit and the dollars with their thousands marked.
    #[test]
    fn big_figures_read_in_units_and_with_thousands_marked() {
        let mut app = app();
        app.reading.context_tokens = Some(1_200_000);
        app.reading.cost = 1_234.5;
        app.reading.costs.workers.billed = 1_000.0;
        app.reading.api_price = Some(4_007.05);
        app.prefs.api_prices = true;
        let text = bar(&app, 200);
        assert!(text.contains(" 1.2M"), "{text}");
        assert!(text.contains("main: $234.50"), "{text}");
        assert!(text.contains("workers: $1,000.00"), "{text}");
        assert!(text.contains("≈ $4,007.05 at API prices"), "{text}");
    }

    #[test]
    fn narrow_bars_drop_other_windows_then_credits_then_the_main_short_window() {
        let mut app = app();
        let mut chatgpt = plan("ChatGPT plan", 12.0, 40.0);
        chatgpt.credits = Some(credits());
        app.reading.plans = vec![chatgpt, plan("Claude plan", 0.0, 98.0)];
        app.reading.main_plan = Some("Claude plan");
        app.reading.cost = 8.40;
        app.reading.costs.workers.billed = 8.40;
        let wide = bar(&app, 200);
        assert!(wide.contains("ChatGPT 5h: 12%") && wide.contains("credits: 12.50"));
        let other = bar(&app, 80);
        assert_eq!(
            other,
            " Claude 5h: 0% · 7d: 98% · credits: 12.50 · workers: $8.40"
        );
        app.reading.context_tokens = Some(142_000);
        app.last_turn = Some(std::time::Duration::from_secs(130));
        let credits = bar(&app, 80);
        assert!(credits.contains("Claude 5h: 0% · 7d: 98%"), "{credits}");
        assert!(!credits.contains("credits:"), "{credits}");
        let short = bar(&app, 64);
        assert!(!short.contains("5h:"), "{short}");
        assert!(short.contains("Claude 7d: 98% · workers: $8.40"), "{short}");
        assert_eq!(
            bar(&app, 200),
            format!(" last turn 2m10s · 142k/250k ·{wide}")
        );
    }

    #[test]
    fn status_bar_goldens() {
        use std::path::PathBuf;
        let golden_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/status-bar");
        for case in [
            "plan-only",
            "plan-api-workers",
            "two-plans-api",
            "api-only",
            "narrow",
        ] {
            let mut app = app();
            app.set_activity(Activity {
                reporting: false,
                working: true,
                since: None,
                question: None,
            });
            app.working_since =
                Some(std::time::Instant::now() - std::time::Duration::from_secs(130));
            app.reading.context_tokens = Some(142_000);
            app.info.handover_at = 180_000;
            if case != "api-only" {
                app.reading.plans = vec![plan("Claude plan", 0.0, 98.0)];
                app.reading.main_plan = Some("Claude plan");
                app.reading.api_price = Some(41.20);
            }
            if matches!(case, "two-plans-api" | "narrow") {
                let mut chatgpt = plan("ChatGPT plan", 12.0, 40.0);
                chatgpt.credits = Some(credits());
                app.reading.plans.push(chatgpt);
            }
            if case != "plan-only" {
                app.reading.cost = 8.40;
                app.reading.costs.workers.billed = 8.40;
            }
            if case == "api-only" {
                app.reading.cost += 1.20;
            }
            for width in [80, 200] {
                let width = if case == "narrow" && width == 80 {
                    64
                } else {
                    width
                };
                let name = format!("{case}-{width}");
                let text = bar(&app, width) + "\n";
                let path = golden_dir.join(format!("{name}.txt"));
                if std::env::var_os("UPDATE_GOLDENS").is_some() {
                    std::fs::create_dir_all(&golden_dir).unwrap();
                    std::fs::write(&path, &text).unwrap();
                }
                assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{name}");
                if let Some(dir) = std::env::var_os("ARKO_STATUS_CAPTURES") {
                    let dir = PathBuf::from(dir);
                    std::fs::create_dir_all(&dir).unwrap();
                    // The bytes of the line's cells, after a blank frame.
                    let mut terminal = golden::terminal(width, 1);
                    terminal.draw(|_| {}).unwrap();
                    terminal.take_output();
                    terminal
                        .draw(|frame| draw_status(frame, &app, frame.area()))
                        .unwrap();
                    let path = dir.join(format!("{name}.ansi"));
                    std::fs::write(path, terminal.take_output()).unwrap();
                }
            }
        }
    }

    #[test]
    fn the_status_line_says_what_runs_and_what_it_costs() {
        let mut app = app();
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: None,
        });
        app.reading.context_tokens = Some(142_000);
        app.reading.cost = 3.2;
        app.view = View::Quiet;
        let rows = screen(&mut app, 80, 6);
        assert!(
            rows[2].starts_with(" ● working 0s · 142k/250k · main: $3.20 · quiet"),
            "{}",
            rows[2]
        );
        assert!(rows[2].ends_with("Ctrl+C  stop"), "{}", rows[2]);
        assert_eq!(rows[4], " › Add to the task");
        // Once the turn ends, the line says how long it ran.
        app.set_activity(Activity {
            reporting: false,
            working: false,
            since: None,
            question: None,
        });
        let rows = screen(&mut app, 80, 6);
        assert!(
            rows[2].starts_with(" last turn 0s · 142k/250k · main: $3.20 · quiet"),
            "{}",
            rows[2]
        );
    }

    /// While the agent shown runs a shell command, the status line offers
    /// Ctrl+B, the main agent's or a watched worker's.
    #[test]
    fn the_status_line_offers_ctrl_b_while_a_command_runs() {
        let mut app = app();
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: None,
        });
        app.reading.commands = vec!["main".into()];
        let rows = screen(&mut app, 80, 6);
        assert!(
            rows[2].ends_with("Ctrl+B  background   Ctrl+C  stop"),
            "{}",
            rows[2]
        );
        app.watching = Some("r1".into());
        let rows = screen(&mut app, 80, 6);
        assert!(rows[2].ends_with("Esc  back"), "{}", rows[2]);
        assert!(!rows[2].contains("Ctrl+B"), "{}", rows[2]);
        app.reading.commands = vec!["r1".into()];
        let rows = screen(&mut app, 80, 6);
        assert!(
            rows[2].ends_with("Ctrl+B  background   Esc  back"),
            "{}",
            rows[2]
        );
    }

    /// A hint too long to show beside the status takes the line while it
    /// lasts, and the status comes back after it.
    #[test]
    fn a_long_hint_takes_the_status_lines_place() {
        let mut app = app();
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: None,
        });
        app.reading.context_tokens = Some(142_000);
        app.reading.cost = 3.2;
        let hint = "/quiet isn't a command. Did you mean /view quiet? Start with a space to send it as a message.";
        app.say(hint);
        let rows = screen(&mut app, 120, 6);
        assert_eq!(status_row(&rows).trim(), hint);
        let long_ago = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(10))
            .unwrap();
        app.hint = Some((hint.into(), long_ago));
        let rows = screen(&mut app, 120, 6);
        assert!(
            status_row(&rows).starts_with(" ● working 0s · 142k/250k"),
            "{rows:?}"
        );
    }

    /// The status line row of `rows`, which is two rows above the box's
    /// first line.
    fn status_row(rows: &[String]) -> &str {
        let at = rows
            .iter()
            .position(|row| row.starts_with(" › ") || row.starts_with(" > "))
            .expect("the box");
        &rows[at - 2]
    }

    /// A worker's context, as the status reports it.
    fn context_of(id: &str, tokens: usize, handover: usize) -> AgentStatus {
        AgentStatus {
            id: id.into(),
            context_tokens: Some(tokens),
            context_window: Some(1_000_000),
            handover_at: Some(handover),
            compacts: false,
        }
    }

    /// While a worker is watched, the status line shows the worker's run
    /// time, its context against the size it hands over at, and its cost,
    /// under its name. The main agent's figures are back when the view is.
    #[test]
    fn the_status_line_shows_the_figures_of_the_worker_watched() {
        use crate::tui::app::tests::worker;
        let mut app = app();
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: None,
        });
        app.reading.context_tokens = Some(142_000);
        app.reading.cost = 3.2;
        let mut r1 = worker("r1", WorkerState::Running);
        r1.running_since = Some(chrono::Utc::now().timestamp_millis() - 134_100);
        r1.cost_billed = 0.12;
        r1.cost_list = 0.12;
        app.update(Update::Worker(r1), Activity::default);
        app.reading.agents = vec![context_of("r1", 88_000, 190_000)];

        let main = " ● working 0s · 142k/250k · main: $3.20";
        let rows = screen(&mut app, 100, 12);
        assert!(status_row(&rows).starts_with(main), "{rows:#?}");
        app.watch(Some("r1".into()));
        let rows = screen(&mut app, 100, 12);
        let status = status_row(&rows);
        assert!(
            status.starts_with(" viewing r1 · ● working 2m14s · 88k/190k · r1: $0.12"),
            "{status}"
        );
        assert!(status.ends_with("Esc  back"), "{status}");
        assert!(
            !status.contains("142k") && !status.contains("$3.20"),
            "{status}"
        );
        app.watch(None);
        let rows = screen(&mut app, 100, 12);
        assert!(status_row(&rows).starts_with(main), "{rows:#?}");
    }

    /// While a worker that a worker started is watched, the status line
    /// says whose it is.
    #[test]
    fn the_status_line_names_the_parent_of_a_watched_nested_worker() {
        use crate::tui::app::tests::worker;
        let mut app = app();
        app.update(
            Update::Worker(worker("r1", WorkerState::Running)),
            Activity::default,
        );
        let mut nested = worker("r2", WorkerState::Running);
        nested.parent = Some("r1".into());
        nested.depth = 2;
        app.update(Update::Worker(nested), Activity::default);
        app.watch(Some("r2".into()));
        let rows = screen(&mut app, 100, 12);
        assert!(
            status_row(&rows).starts_with(" viewing r2 (under r1) · "),
            "{rows:#?}"
        );
        let rows = screen(&mut app, 80, 12);
        assert!(
            status_row(&rows).starts_with(" viewing r2 (under r1) · "),
            "{rows:#?}"
        );
        app.watch(Some("r1".into()));
        let rows = screen(&mut app, 100, 12);
        assert!(status_row(&rows).starts_with(" viewing r1 · "), "{rows:#?}");
    }

    /// A watched worker's starter is named in the status line while the row
    /// has room, and goes before the plan's usage is cut.
    #[test]
    fn the_status_line_drops_the_starter_before_it_cuts_a_figure() {
        use crate::tui::app::tests::worker;
        let mut app = app();
        app.reading.plans = vec![plan("Claude plan", 54.0, 58.0)];
        app.update(
            Update::Worker(worker("r2", WorkerState::Running)),
            Activity::default,
        );
        let mut nested = worker("r4", WorkerState::Running);
        nested.parent = Some("r2".into());
        nested.depth = 2;
        nested.running_since = Some(chrono::Utc::now().timestamp_millis() - 43_000);
        app.update(Update::Worker(nested), Activity::default);
        app.reading.agents = vec![context_of("r4", 12_000, 950_000)];
        app.watch(Some("r4".into()));
        let status = |app: &mut App, width: u16| status_row(&screen(app, width, 12)).to_string();
        let wide = status(&mut app, 80);
        assert!(
            wide.starts_with(" viewing r4 (under r2) · ● working ")
                && wide.contains("5h: 54% · 7d: 58%"),
            "{wide}"
        );
        // At 64 columns the usage would be cut, so the starter goes instead.
        let narrow = status(&mut app, 64);
        assert!(
            narrow.starts_with(" viewing r4 · ● working ") && narrow.contains("5h: 54% · 7d: 58%"),
            "{narrow}"
        );
    }

    /// A worker that ended shows its final figures, with its state and how
    /// long it ran, also while the main agent is idle or its turn ended
    /// long ago.
    #[test]
    fn the_status_line_shows_the_final_figures_of_a_worker_that_ended() {
        use crate::tui::app::tests::worker;
        let mut app = app();
        app.last_turn = Some(std::time::Duration::from_secs(5));
        app.reading.context_tokens = Some(142_000);
        app.reading.cost = 3.2;
        for (id, state, word) in [
            ("r1", WorkerState::Finished, "finished"),
            ("r2", WorkerState::Failed, "failed"),
            ("r3", WorkerState::Stopped, "stopped"),
        ] {
            let mut summary = worker(id, state);
            summary.ran_ms = 134_000;
            summary.cost_billed = 0.4;
            summary.cost_list = 0.4;
            app.update(Update::Worker(summary), Activity::default);
            app.reading.agents.push(context_of(id, 181_000, 190_000));
            app.watch(Some(id.into()));
            let rows = screen(&mut app, 100, 14);
            let status = status_row(&rows);
            let line = format!(" viewing {id} · {word} 2m14s · 181k/190k · {id}: $0.40");
            assert!(status.starts_with(&line), "{status}");
            assert!(!status.contains("last turn"), "{status}");
        }
        // A worker on a plan shows the estimate only when it is on.
        app.prefs.api_prices = true;
        let mut plan = worker("r4", WorkerState::Finished);
        plan.ran_ms = 3_725_000;
        plan.cost_list = 0.31;
        app.update(Update::Worker(plan), Activity::default);
        app.watch(Some("r4".into()));
        let rows = screen(&mut app, 100, 14);
        assert!(
            status_row(&rows).starts_with(" viewing r4 · finished 1h02m · ≈ $0.31 at API prices"),
            "{rows:#?}"
        );
    }

    /// A worker that has no figures yet says only what it does, and the
    /// main agent's don't stand in for them.
    #[test]
    fn the_status_line_of_a_worker_without_figures_shows_none_of_the_main_agents() {
        use crate::tui::app::tests::worker;
        let mut app = app();
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: None,
        });
        app.reading.context_tokens = Some(142_000);
        app.reading.cost = 3.2;
        let mut queued = worker("r1", WorkerState::Queued);
        queued.started_at = None;
        app.update(Update::Worker(queued), Activity::default);
        let mut started = worker("r2", WorkerState::Running);
        started.started_at = None;
        app.update(Update::Worker(started), Activity::default);
        app.watch(Some("r1".into()));
        let rows = screen(&mut app, 100, 14);
        assert_eq!(
            status_row(&rows).trim_end().split("   ").next().unwrap(),
            " viewing r1 · queued",
            "{rows:#?}"
        );
        app.watch(Some("r2".into()));
        let rows = screen(&mut app, 100, 14);
        assert_eq!(
            status_row(&rows).trim_end().split("   ").next().unwrap(),
            " viewing r2 · ● working",
            "{rows:#?}"
        );
        // A context without a handover size shows alone.
        app.reading.agents = vec![AgentStatus {
            handover_at: None,
            ..context_of("r2", 12_000, 0)
        }];
        let rows = screen(&mut app, 100, 14);
        assert!(
            status_row(&rows).starts_with(" viewing r2 · ● working · 12k"),
            "{rows:#?}"
        );
    }

    /// The main agent's question stays in sight in a worker's view, named,
    /// and a context near the handover size is a warning there as it is
    /// for the main agent.
    #[test]
    fn a_worker_s_view_keeps_the_main_agents_question_and_warns_near_its_handover() {
        use crate::tui::app::tests::worker;
        let mut app = app();
        let mut r1 = worker("r1", WorkerState::Running);
        r1.running_since = Some(chrono::Utc::now().timestamp_millis() - 65_100);
        app.update(Update::Worker(r1), Activity::default);
        app.reading.agents = vec![context_of("r1", 171_000, 190_000)];
        app.watch(Some("r1".into()));
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: Some(Question {
                id: 1,
                text: "Tabs or spaces?".into(),
            }),
        });
        app.reading.questions = waiting("Tabs or spaces?");
        let rows = screen(&mut app, 100, 14);
        assert!(
            status_row(&rows)
                .starts_with(" viewing r1 · ● main asks you · ● working 1m05s · 171k/190k"),
            "{rows:#?}"
        );
        let mut terminal = golden::terminal(100, 14);
        let buffer = terminal
            .draw(|frame| draw(frame, &mut app))
            .unwrap()
            .buffer()
            .clone();
        let row = (0..14u16)
            .find(|y| {
                (0..100u16)
                    .map(|x| buffer.symbol((x, *y)))
                    .collect::<String>()
                    .contains("viewing r1")
            })
            .unwrap();
        let at = (0..100u16)
            .find(|x| buffer.symbol((*x, row)) == "1" && buffer.symbol((*x + 1, row)) == "7")
            .unwrap();
        assert_eq!(
            buffer.cell((at, row)).unwrap().fg(),
            app.theme.warning().fg.unwrap()
        );
        // Below nine tenths it isn't one.
        app.reading.agents = vec![context_of("r1", 170_000, 190_000)];
        let buffer = terminal
            .draw(|frame| draw(frame, &mut app))
            .unwrap()
            .buffer()
            .clone();
        assert_ne!(
            buffer.cell((at, row)).unwrap().fg(),
            app.theme.warning().fg.unwrap()
        );
    }

    /// A session on the mock model whose main agent started a worker that
    /// finished. The screen watching the worker shows the context its latest
    /// request reported against the handover size of its model, and the
    /// main agent's own figures once the view goes back.
    #[tokio::test]
    async fn the_screen_of_a_session_shows_the_context_of_a_worker_that_ran() {
        use crate::tui::app::Info;
        use crate::tui::input::{Editor, History};
        use crate::tui::theme::{Catalog, Depth};
        let (reading, snapshot) =
            crate::harness::tests::session_with_a_worker_that_ran(7_777).await;
        let mut app = App::new(
            snapshot,
            Editor::new(History::load(None)),
            Info {
                workspace: "work".into(),
                ..Info::default()
            },
            Catalog::load(None),
            Depth::Rgb,
        );
        app.set_reading(reading);
        let main_tokens = app
            .reading
            .context_tokens
            .expect("the main agent's context");
        assert!(main_tokens < 7_000, "{main_tokens}");

        app.watch(Some("r1".into()));
        let rows = screen(&mut app, 100, 20);
        let status = status_row(&rows);
        assert!(status.starts_with(" viewing r1 · finished"), "{status}");
        assert!(status.contains(" · 7.8k/200k"), "{status}");

        app.watch(None);
        let rows = screen(&mut app, 100, 20);
        let status = status_row(&rows);
        assert!(!status.contains("viewing"), "{status}");
        assert!(
            status.contains(&format!(" {}/200k", protocol::tokens(main_tokens as u64))),
            "{status}"
        );
    }

    /// At 80 columns the watched worker's figures fit, and in plain ASCII
    /// the line has nothing else.
    #[test]
    fn the_status_line_of_a_watched_worker_fits_80_columns_in_ascii() {
        use crate::glyphs::Symbols;
        use crate::glyphs::tests::choose_symbols;
        use crate::tui::app::tests::worker;
        let _chosen = choose_symbols(Symbols::Ascii);
        let mut app = app();
        let mut r1 = worker("r1", WorkerState::Running);
        r1.running_since = Some(chrono::Utc::now().timestamp_millis() - 134_100);
        r1.cost_billed = 0.12;
        r1.cost_list = 0.31;
        app.update(Update::Worker(r1), Activity::default);
        app.reading.agents = vec![context_of("r1", 88_000, 190_000)];
        app.reading.commands = vec!["r1".into()];
        app.watch(Some("r1".into()));
        let rows = screen(&mut app, 80, 14);
        let status = status_row(&rows);
        assert!(
            status.starts_with(" viewing r1 | * working 2m14s | 88k/190k | r1: $0.12"),
            "{status}"
        );
        assert!(status.is_ascii(), "{status}");
        assert!(status.chars().count() <= 80, "{status}");
        // Without the cost, the hints have room beside the figures.
        app.update(
            Update::Worker(crate::remote::WorkerSummary::new("r1")),
            Activity::default,
        );
        let rows = screen(&mut app, 80, 14);
        let status = status_row(&rows);
        assert!(
            status.ends_with("Ctrl+B  background   Esc  back") && status.is_ascii(),
            "{status}"
        );
    }

    #[test]
    fn the_answer_panel_docks_above_the_status_line() {
        let mut app = app();
        let mut reading = crate::tui::app::tests::asking();
        reading.questions[0].multiple = true;
        app.set_reading(reading);
        assert!(app.panel.open);
        let rows = screen(&mut app, 60, 24);
        let at = rows
            .iter()
            .position(|row| row.contains("Question 1 of 2"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        let panel = rows[at..].join("\n");
        // Only the current question shows, without the agent's ids.
        assert!(panel.contains("Tabs or spaces?  Choose any"), "{panel}");
        assert!(!panel.contains("q1"), "{panel}");
        for choice in ["1 Tabs", "2 Spaces", "3 You decide (Spaces)"] {
            assert!(panel.contains(choice), "{panel}");
        }
        assert!(panel.contains("Type your own answer"), "{panel}");
        assert!(!panel.contains("Other"), "{panel}");
        assert!(!panel.contains("Which branch?"), "{panel}");
        assert!(!panel.contains("Anything else"), "{panel}");
        assert!(panel.contains("Enter  next"), "{panel}");
        // After Esc, the questions go with the next message, as the chip says.
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let rows = screen(&mut app, 60, 24);
        assert!(!rows.iter().any(|row| row.contains("Which branch?")));
        let chip = rows
            .iter()
            .find(|row| row.contains("Replying to 2 questions ×"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        assert!(chip.contains("Backspace  take off"), "{chip}");
        assert!(
            rows.iter().any(|row| row.starts_with(" › Your answer")),
            "{rows:#?}"
        );
        // Taken off, the quiet chip offers the panel and "Not now".
        app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        let rows = screen(&mut app, 60, 24);
        let chip = rows
            .iter()
            .find(|row| row.contains("2 open questions"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        assert!(chip.contains("Alt+Q  answer"), "{chip}");
        assert!(chip.contains("Ctrl+N  not now"), "{chip}");
    }

    /// Open questions the agent waits on, as the status has them.
    fn waiting(question: &str) -> Vec<crate::questions::AgentQuestion> {
        let mut questions = crate::tui::app::tests::asking().questions;
        questions.truncate(1);
        questions[0].number = None;
        questions[0].question = question.into();
        questions[0].waits = true;
        questions
    }

    /// The settings rows for the workers carry the library's names and
    /// sentences, as the web page and an app's settings page do.
    #[test]
    fn the_worker_settings_rows_read_as_the_library_words_them() {
        use crate::tui::overlay::{Overlay, SettingsRow};
        use crate::workers;
        let mut app = app();
        app.reading.models.has_workers = true;
        app.reading.settings.message_copies = true;
        for (row, name, about) in [
            (
                SettingsRow::WorkerModels,
                workers::MODELS_NAME,
                format!(
                    "{} {} {}",
                    workers::MODELS_ABOUT,
                    app.worker_models().about(),
                    workers::MODELS_APPLIES
                ),
            ),
            (
                SettingsRow::WorkerBilling,
                workers::BILLING_NAME,
                format!(
                    "{} {} {}",
                    workers::BILLING_ABOUT,
                    workers::WorkerBilling::Ask.about(),
                    workers::MODELS_APPLIES
                ),
            ),
            (
                SettingsRow::ApiBudget,
                workers::BUDGET_NAME,
                workers::budget_about(None),
            ),
            (
                SettingsRow::WorkerDepth,
                workers::DEPTH_NAME,
                workers::depth_about().to_string(),
            ),
            (
                SettingsRow::WorkerRetryCap,
                workers::RETRY_CAP_NAME,
                workers::retry_cap_about(None),
            ),
            (
                SettingsRow::MessageCopies,
                workers::COPIES_NAME,
                workers::copies_about(true).to_string(),
            ),
        ] {
            let at = app
                .settings_rows()
                .iter()
                .position(|other| *other == row)
                .unwrap();
            app.overlay = Some(Overlay::Settings {
                row: at,
                picker: None,
            });
            let rows = screen(&mut app, 80, 40);
            assert!(
                rows.iter().any(|line| line.contains(&format!("▸ {name}"))),
                "{name}\n{}",
                rows.join("\n")
            );
            // The description wraps in the box, so compare it by its words.
            let text = rows
                .iter()
                .map(|line| line.trim_matches(|c: char| c == '│' || c.is_whitespace()))
                .collect::<Vec<_>>()
                .join(" ");
            let first_words = about
                .split_whitespace()
                .take(8)
                .collect::<Vec<_>>()
                .join(" ");
            assert!(text.contains(&first_words), "{first_words}\n{text}");
        }
    }

    /// The built-in skills rows say what a change reaches once the
    /// conversation has started, and say nothing of it before.
    #[test]
    fn the_built_in_skills_rows_say_when_a_change_takes_effect() {
        use crate::builtin_skills::{AFTER_START, SETTING_ABOUT, SETTING_NAME};
        use crate::remote::BuiltinSkillSetting;
        use crate::tui::overlay::{Overlay, SettingsRow};
        let mut app = app();
        app.reading.settings.builtin_skill_list = vec![BuiltinSkillSetting {
            name: "ui-taste".into(),
            on: true,
            ..Default::default()
        }];
        for (row, name, about) in [
            (SettingsRow::BuiltinSkills, SETTING_NAME, SETTING_ABOUT),
            (
                SettingsRow::BuiltinSkill(0),
                "ui-taste",
                "Checks for anything a person sees in an interface",
            ),
        ] {
            let at = app
                .settings_rows()
                .iter()
                .position(|other| *other == row)
                .unwrap();
            for started in [false, true] {
                app.reading.models.started = started;
                app.overlay = Some(Overlay::Settings {
                    row: at,
                    picker: None,
                });
                let rows = screen(&mut app, 100, 40);
                assert!(rows.iter().any(|line| line.contains(&format!("▸ {name}"))));
                // The description wraps in the box, so compare it by its words.
                let text = rows
                    .iter()
                    .map(|line| line.trim_matches(|c: char| c == '│' || c.is_whitespace()))
                    .collect::<Vec<_>>()
                    .join(" ");
                assert!(text.contains(about), "{text}");
                assert_eq!(text.contains("keeps its skills"), started, "{text}");
                if started {
                    assert!(text.contains(AFTER_START), "{text}");
                }
            }
        }
    }

    /// The three rows for what agents add show their names whole, with their
    /// choices lined up, and each says its line when chosen. The question
    /// before asking goes off shows the warning and both buttons.
    #[test]
    fn the_approval_rows_and_the_question_show_their_words() {
        use crate::extension_prefs::{
            ASK_MCP_ABOUT, ASK_MCP_NAME, ASK_MCP_OFF, CANCEL, KEEP_OUT_OF_GIT_ABOUT,
            KEEP_OUT_OF_GIT_NAME, REVIEW_SKILLS_ABOUT, REVIEW_SKILLS_NAME, TURN_OFF,
        };
        use crate::tui::overlay::{Overlay, SettingsRow};
        // The words in order, as the boxes wrap them.
        let flat = |rows: &[String]| {
            rows.iter()
                .map(|line| line.trim_matches(|c: char| c == '│' || c.is_whitespace()))
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut app = app();
        app.reading.settings.ask_before_adding_mcp = true;
        for (row, name, about) in [
            (SettingsRow::AskBeforeMcp, ASK_MCP_NAME, ASK_MCP_ABOUT),
            (
                SettingsRow::ReviewProjectSkills,
                REVIEW_SKILLS_NAME,
                REVIEW_SKILLS_ABOUT,
            ),
            (
                SettingsRow::KeepProfilesOutOfGit,
                KEEP_OUT_OF_GIT_NAME,
                KEEP_OUT_OF_GIT_ABOUT,
            ),
        ] {
            let at = app
                .settings_rows()
                .iter()
                .position(|other| *other == row)
                .unwrap();
            for width in [80, 100] {
                app.overlay = Some(Overlay::Settings {
                    row: at,
                    picker: None,
                });
                let rows = screen(&mut app, width, 60);
                assert!(
                    rows.iter().any(|line| line.contains(&format!("▸ {name}"))),
                    "{rows:#?}"
                );
                assert!(flat(&rows).contains(about), "{}", flat(&rows));
                // The choices of the three rows start in one column.
                let columns: Vec<usize> = rows
                    .iter()
                    .filter(|line| {
                        [ASK_MCP_NAME, REVIEW_SKILLS_NAME, KEEP_OUT_OF_GIT_NAME]
                            .iter()
                            .any(|name| line.contains(name))
                    })
                    .map(|line| {
                        let at = line.find(" on ").unwrap_or_else(|| panic!("{line}"));
                        line[..at].chars().count()
                    })
                    .collect();
                assert_eq!(columns.len(), 3, "{rows:#?}");
                assert!(
                    columns.iter().all(|c| *c == columns[0]),
                    "{columns:?} {rows:#?}"
                );
            }
        }
        for width in [60, 80, 100] {
            app.overlay = Some(Overlay::AskOff { row: 0, choice: 1 });
            let rows = screen(&mut app, width, 24);
            let text = flat(&rows);
            assert!(text.contains(ASK_MCP_OFF), "{text}");
            assert!(text.contains(&format!("{TURN_OFF} {CANCEL}")), "{text}");
            assert!(text.contains(ASK_MCP_NAME), "{text}");
        }
    }

    /// The Quiet view's calls as the feed sends them, which are two edits of a file,
    /// a test run that failed with its output, and a message to a worker.
    fn quiet_calls(app: &mut App) {
        use crate::remote::{Act, ActKind, CallStatus, Item, Kind, Update};
        let call = |id: u64, text: &str, act: Act, status: CallStatus| {
            let mut call = Item::new(Kind::Call, text);
            call.id = id;
            call.turn = Some(1);
            call.status = Some(status);
            call.act = Some(act);
            call
        };
        let on = |kind: ActKind, target: &str| Act {
            kind,
            target: target.into(),
            ..Act::default()
        };
        let mut user = Item::new(Kind::User, "Fix it");
        user.id = 1;
        user.turn = Some(1);
        app.transcript.apply(Update::Item(user));
        for (id, text, act) in [
            (2, "read src/app.rs", on(ActKind::Read, "src/app.rs")),
            (3, "edit src/app.rs", on(ActKind::Edit, "src/app.rs")),
            (4, "edit src/app.rs", on(ActKind::Edit, "src/app.rs")),
        ] {
            app.transcript
                .apply(Update::Item(call(id, text, act, CallStatus::Ok)));
        }
        let test = Act {
            news: "1 failed, 3 passed".into(),
            ran: true,
            alone: true,
            ..on(ActKind::Command, "cargo test")
        };
        let mut failed = call(5, "$ cargo test", test, CallStatus::Failed);
        failed.outcome = Some("exit 101 · 1 failed, 3 passed".into());
        app.transcript.apply(Update::Item(failed));
        let mut result = Item::new(Kind::Result, "test a ... FAILED");
        result.content = Some(crate::remote::ContentKind::Plain);
        result.id = 6;
        result.call = Some(5);
        app.transcript.apply(Update::Item(result));
        // (Its content is its message, as the feed makes it.)
        let text = "Use the UTC time from the stats, not the local clock.";
        let to_r3 = on(ActKind::Message, "r3");
        let mut message = call(7, "message r3 “Use the UTC time…”", to_r3, CallStatus::Ok);
        message.outcome = Some("sent".into());
        app.transcript.apply(Update::Item(message));
        let mut sent = Item::new(Kind::Result, text);
        sent.content = Some(crate::remote::ContentKind::Plain);
        sent.id = 8;
        sent.call = Some(7);
        app.transcript.apply(Update::Item(sent));
    }

    /// In the Quiet view each call says what it did in a few words,
    /// neighbours of a kind merge, a failure keeps its output under it, and
    /// a click on a row's line opens it to what its calls hold, each call
    /// on a line of its own words.
    #[test]
    fn quiet_rows_merge_calls_and_a_click_opens_one() {
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        app.set_view(crate::tui::transcript::View::Quiet);
        quiet_calls(&mut app);
        let rows = screen(&mut app, 70, 24);
        let at = |rows: &[String], text: &str| {
            rows.iter()
                .position(|row| row.contains(text))
                .unwrap_or_else(|| panic!("{text}: {rows:#?}"))
        };
        let edits = at(&rows, "▸ Read app.rs and made 2 edits");
        // (A failed row shows one ✗ at its right, a column in from the
        // last.)
        let test = &rows[edits + 1];
        assert!(
            test.starts_with("▸ Ran cargo test (1 failed, 3 passed) ")
                && test.ends_with('✗')
                && test.chars().count() == 69,
            "{rows:#?}"
        );
        assert_eq!(rows[edits + 2], "▸ Messaged r3", "{rows:#?}");
        assert!(!rows.iter().any(|row| row.contains("read src/app.rs")));
        // Its line opens it, and the same line closes it.
        let left = MouseButton::Left;
        mouse(&mut app, MouseEventKind::Down(left), 4, edits as u16);
        mouse(&mut app, MouseEventKind::Up(left), 4, edits as u16);
        let open = screen(&mut app, 70, 24);
        let edits = at(&open, "▾ Read app.rs and made 2 edits");
        assert_eq!(
            open[edits + 1..edits + 4],
            [
                "│ · read src/app.rs · ✓",
                "│ · edit src/app.rs · ✓",
                "│ · edit src/app.rs · ✓",
            ],
            "{open:#?}"
        );
        mouse(&mut app, MouseEventKind::Down(left), 4, edits as u16);
        mouse(&mut app, MouseEventKind::Up(left), 4, edits as u16);
        assert_eq!(screen(&mut app, 70, 24), rows);
    }

    /// A follower opens a tall Quiet row at the bottom, and its line goes up
    /// to the top row, where a click closes it again.
    #[test]
    fn opening_a_tall_quiet_row_at_the_end_shows_it_from_its_line() {
        use crate::remote::{Act, ActKind, CallStatus, Item, Kind, Update};
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        app.set_view(crate::tui::transcript::View::Quiet);
        let mut user = Item::new(Kind::User, "Edit it");
        user.id = 1;
        app.transcript.apply(Update::Item(user));
        for id in 2..20 {
            let mut call = Item::new(Kind::Call, "edit src/a.rs");
            call.id = id;
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Edit,
                target: "src/a.rs".into(),
                ..Act::default()
            });
            app.transcript.apply(Update::Item(call));
        }
        let rows = screen(&mut app, 60, 14);
        let y = rows
            .iter()
            .position(|row| row.contains("▸ Made 18 edits to a.rs"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        let left = MouseButton::Left;
        mouse(&mut app, MouseEventKind::Down(left), 4, y as u16);
        mouse(&mut app, MouseEventKind::Up(left), 4, y as u16);
        let open = screen(&mut app, 60, 14);
        assert!(
            y > 0 && open[0].contains("▾ Made 18 edits to a.rs"),
            "{open:#?}"
        );
        mouse(&mut app, MouseEventKind::Down(left), 4, 0);
        mouse(&mut app, MouseEventKind::Up(left), 4, 0);
        let closed = screen(&mut app, 60, 14);
        assert!(
            closed
                .iter()
                .any(|row| row.contains("▸ Made 18 edits to a.rs")),
            "{closed:#?}"
        );
    }

    /// Inside an open Quiet row, a command's whole output opens at its
    /// "more lines" line, by a click or from the keyboard, as it does on its
    /// own.
    #[test]
    fn a_commands_output_opens_inside_a_quiet_row() {
        use crate::remote::{Act, ActKind, CallStatus, Item, Kind, Update};
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        app.set_view(crate::tui::transcript::View::Quiet);
        let mut user = Item::new(Kind::User, "List it");
        user.id = 1;
        app.transcript.apply(Update::Item(user));
        let mut call = Item::new(Kind::Call, "$ ls");
        call.id = 2;
        call.status = Some(CallStatus::Ok);
        call.act = Some(Act {
            kind: ActKind::Command,
            target: "ls".into(),
            ..Act::default()
        });
        app.transcript.apply(Update::Item(call));
        let whole: Vec<String> = (1..=20).map(|n| n.to_string()).collect();
        let (preview, more) = crate::remote::content::preview(&whole.join("\n"));
        let mut result = Item::new(Kind::Result, preview);
        result.id = 3;
        result.call = Some(2);
        result.content = Some(crate::remote::ContentKind::Plain);
        result.more = more;
        result.whole = Some(whole.join("\n").into());
        app.transcript.apply(Update::Item(result));
        let at = |rows: &[String], text: &str| {
            rows.iter()
                .position(|row| row.contains(text))
                .unwrap_or_else(|| panic!("{text}: {rows:#?}"))
        };
        let left = MouseButton::Left;
        let click = |app: &mut App, y: usize| {
            mouse(app, MouseEventKind::Down(left), 6, y as u16);
            mouse(app, MouseEventKind::Up(left), 6, y as u16);
        };
        let rows = screen(&mut app, 60, 40);
        click(&mut app, at(&rows, "▸ Ran ls"));
        let rows = screen(&mut app, 60, 40);
        let more = at(&rows, "… 4 more lines");
        assert!(!rows.iter().any(|row| row.contains("│ 20")), "{rows:#?}");
        click(&mut app, more);
        let rows = screen(&mut app, 60, 40);
        assert!(rows.iter().any(|row| row.contains("│ 20")), "{rows:#?}");
        // The keyboard reaches it too, and closes it again.
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(
            app.transcript.focus,
            Some(transcript::Target::Inner { row: 2, item: 3 })
        );
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let rows = screen(&mut app, 60, 40);
        assert!(!rows.iter().any(|row| row.contains("│ 20")), "{rows:#?}");
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.transcript.focus, Some(transcript::Target::Block(2)));
        // A double click on that line selects a word of it, as it does on
        // the output's own line.
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.take_effects();
        let rows = screen(&mut app, 60, 40);
        let line = at(&rows, "… 4 more lines");
        let byte = rows[line].find("more").unwrap();
        let x = rows[line][..byte].chars().count() as u16 + 1;
        for kind in [
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
        ] {
            mouse(&mut app, kind, x, line as u16);
            screen(&mut app, 60, 40);
        }
        let copied: Vec<String> = app
            .take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                crate::tui::app::Effect::Copy { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(copied, ["more"]);
        let rows = screen(&mut app, 60, 40);
        assert!(!rows.iter().any(|row| row.contains("│ 20")), "{rows:#?}");
    }

    /// Ctrl+G puts the keyboard on the last row that opens, ↑ and ↓ move it,
    /// Enter opens and closes a row, and Esc gives the keys back to the box.
    #[test]
    fn ctrl_g_opens_quiet_rows_from_the_keyboard() {
        let mut app = app();
        app.set_view(crate::tui::transcript::View::Quiet);
        quiet_calls(&mut app);
        screen(&mut app, 70, 24);
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(app.transcript.focus, Some(transcript::Target::Block(7)));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let rows = screen(&mut app, 70, 24);
        let message = rows
            .iter()
            .position(|row| row.contains("▾ Messaged r3"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        assert!(
            rows[message + 1..]
                .iter()
                .any(|row| row.contains("Use the UTC time from the stats, not the local clock.")),
            "{rows:#?}"
        );
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(
            app.transcript.focus,
            Some(transcript::Target::Block(2)),
            "the edits' row, by its read"
        );
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        let rows = screen(&mut app, 70, 24);
        assert!(
            rows.iter()
                .any(|row| row.contains("▾ Read app.rs and made 2 edits"))
        );
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.transcript.focus, None);
        // A key of the box's goes to it.
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.transcript.focus, None);
        assert_eq!(app.editor.text(), "x");
    }

    /// A question card shows its questions from the start, and a click on
    /// it opens the answer panel, on the question clicked, else on the
    /// card's first open one.
    #[test]
    fn a_click_on_an_open_card_opens_the_panel_on_the_question_clicked() {
        use crate::remote::{Item, Kind, Update};
        use termelon::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
        let mut app = app();
        let questions = crate::tui::app::tests::asking().questions;
        let mut card = Item::new(Kind::Question, "Arko asked 2 questions");
        card.id = 7;
        card.questions = Some(questions.clone());
        app.transcript.apply(Update::Item(card));
        app.set_reading(crate::remote::Reading {
            questions,
            ..Default::default()
        });
        let left = MouseButton::Left;
        for (words, focus) in [("Which branch?", 1), ("Arko asked 2 questions", 0)] {
            app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(!app.panel.open);
            let rows = screen(&mut app, 60, 24);
            let y = rows
                .iter()
                .position(|row| row.contains(words))
                .unwrap_or_else(|| panic!("{rows:#?}"));
            let x = rows[y][..rows[y].find(words).unwrap()].chars().count() as u16;
            mouse(&mut app, MouseEventKind::Down(left), x, y as u16);
            mouse(&mut app, MouseEventKind::Up(left), x, y as u16);
            assert!(app.panel.open, "{words}");
            assert_eq!(app.focus_index(), focus, "{words}");
        }
    }

    /// With the symbols of the classic Windows console's fonts (`basic`) and
    /// with plain ASCII (`ascii`), the whole screen is drawn in characters
    /// those fonts have, namely the banner, every kind of item, the separators
    /// between their parts, the status line, the agent list, the docked
    /// question, a worker's own view and the overlays.
    #[test]
    fn every_symbol_on_the_screen_has_its_stand_in() {
        use crate::glyphs::Symbols;
        use crate::glyphs::tests::{choose_symbols, wgl4};
        use crate::remote::{CallStatus, Delivery, Level, Source, WorkerState};
        use crate::tui::app::tests::{job, worker};
        use crate::tui::overlay::Overlay;
        use std::time::Duration;
        for symbols in [Symbols::Basic, Symbols::Ascii] {
            let _chosen = choose_symbols(symbols);
            let mut app = app();
            app.key_states = crate::tui::keys_menu::tests::states;
            app.transcript.banner = Some(transcript::Banner {
                model: "gpt-6-luna (xhigh effort)".into(),
                workers: "parallel workers".into(),
                workspace: "/home/someone/project".into(),
                session: "20261021-101010-abcd".into(),
                project: Some("AGENTS.md".into()),
                tools: vec!["1 skill".into(), "2 MCP servers".into()],
                model_note: None,
                notes: vec![("Outside access is on.".into(), Some(Level::Warn))],
            });
            let mut items = Vec::new();
            let mut add = |item: Item| items.push(item);
            let mut user = Item::new(Kind::User, "Fix the parser");
            user.delivery = Some(Delivery::Turn);
            user.source = Some(Source::Web);
            add(user);
            add(Item::new(Kind::Thinking, "**Plan**\nRead it first."));
            add(Item::new(Kind::Text, "Reading the parser."));
            let mut call = Item::new(Kind::Call, "$ cargo test");
            call.status = Some(CallStatus::Ok);
            call.outcome = Some("12 passed".into());
            add(call);
            let mut result = Item::new(Kind::Result, "exit code 0").detail("running 12 tests");
            result.call = Some(4);
            add(result);
            let mut failed = Item::new(Kind::Call, "read a.rs");
            failed.status = Some(CallStatus::Failed);
            failed.outcome = Some("not found".into());
            add(failed);
            let mut running = Item::new(Kind::Call, "$ sleep 30");
            running.status = Some(CallStatus::Running);
            add(running);
            add(Item::new(Kind::Notice, "retrying in 2 s").level(Level::Warn));
            add(Item::new(Kind::Notice, "handed over").level(Level::Info));
            add(Item::new(Kind::Output, "make: done"));
            add(Item::new(Kind::Message, "Halfway there."));
            let mut line = Item::new(Kind::WorkerLine, "Test it");
            line.worker = Some("r1".into());
            add(line);
            let mut call = Item::new(Kind::Call, "cargo test").agent("r1");
            call.status = Some(CallStatus::Ok);
            add(call);
            add(Item::new(Kind::Thinking, "Which test?").agent("r1"));
            add(Item::new(Kind::Result, "done").agent("r1"));
            let mut conversation = Item::new(Kind::Conversation, "Conversation 2");
            conversation.detail = Some("plan 5 h 21%".into());
            add(conversation);
            add(Item::new(Kind::Question, "Tabs or spaces?"));
            add(Item::new(Kind::Reply, "Done."));
            let mut note = Item::new(Kind::User, "Keep the old name");
            note.delivery = Some(Delivery::Note);
            note.source = Some(Source::Web);
            note.pending = true;
            add(note);
            let now = chrono::Utc::now().timestamp_millis();
            for (id, mut item) in (1..).zip(items) {
                item.id = id;
                item.at = now;
                item.turn = Some(1);
                app.update(Update::Item(item), Activity::default);
            }
            let mut summary = worker("r1", WorkerState::Running);
            summary.last = Some("cargo test".into());
            summary.running_since = Some(now - 134_100);
            summary.cost_billed = 0.12;
            summary.cost_list = 0.31;
            app.update(Update::Worker(summary), Activity::default);
            app.reading.agents = vec![context_of("r1", 171_000, 190_000)];
            app.reading.context_tokens = Some(142_000);
            app.reading.cost = 3.2;
            app.set_activity(Activity {
                reporting: false,
                working: true,
                since: None,
                question: Some(crate::remote::Question {
                    id: 1,
                    text: "Tabs or spaces for the new files?".into(),
                }),
            });

            let mut wrong = Vec::new();
            let mut look = |app: &mut App, state: &str| {
                for row in screen(app, 100, 48) {
                    let shown = |c: char| match symbols {
                        Symbols::Ascii => c.is_ascii(),
                        _ => wgl4(c),
                    };
                    if !row.chars().all(shown) {
                        wrong.push(format!("{symbols:?}, {state}: {row}"));
                    }
                }
            };
            for view in View::ALL {
                app.view = view;
                look(&mut app, view.name());
            }
            app.view = View::Full;
            app.watch(Some("r1".into()));
            look(&mut app, "the worker's view");
            app.watch(None);
            app.overlay = Some(Overlay::Help { scroll: 0 });
            look(&mut app, "help");
            app.overlay = Some(Overlay::Settings {
                row: 0,
                picker: None,
            });
            look(&mut app, "settings");
            app.overlay = None;
            app.open_keys("", None);
            look(&mut app, "keys");
            app.overlay = None;
            let names = tempfile::tempdir().unwrap();
            crate::session_names::save(names.path(), &[crate::session_names::Way::ClaudePlan])
                .unwrap();
            app.info.root = Some(names.path().to_path_buf());
            app.open_names();
            let check = app.names_check().unwrap();
            app.names_checked(&check, crate::tui::names_menu::tests::missing());
            look(&mut app, "session names");
            app.overlay = None;
            app.ask_quit(vec![job("sleep 300", Duration::from_secs(150))]);
            look(&mut app, "quit");
            app.overlay = None;
            app.model_needs = |models, name| {
                (!name.starts_with("cc:"))
                    .then(|| crate::tui::model_picker::needs(models, name))
                    .flatten()
            };
            app.set_reading(crate::remote::Reading {
                models: crate::remote::Models {
                    main: "gpt-6-luna".into(),
                    main_effort: "high".into(),
                    workers: "gpt-6-luna".into(),
                    workers_effort: "high".into(),
                    workers_follow: true,
                    reachable: vec!["openai".into()],
                    has_workers: true,
                    ..Default::default()
                },
                ..Default::default()
            });
            app.open_model(crate::model_command::Target::Main);
            look(&mut app, "the model picker");
            app.overlay = None;
            app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
            look(&mut app, "the command menu");
            assert!(wrong.is_empty(), "{wrong:#?}");
        }
    }

    /// Not a test. It measures how long a frame of a long transcript takes while
    /// Working… or the thinking that streams moves on it, drawn whole and as
    /// the animation draws it (what moves alone), by turns, and how much of a
    /// core the frames take at ten a second. Run it with
    /// `cargo test --lib animation_cost -- --ignored --nocapture`, and
    /// with `--release` for a release build's numbers.
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn animation_cost() {
        use crate::remote::{CallStatus, Delivery, WorkerState};
        use crate::tui::app::tests::worker;
        use std::time::{Duration, Instant};
        // The CPU time this thread has used.
        let cpu = || {
            let mut time = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: `time` is a valid timespec for the call to fill.
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
            Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
        };
        let long = |n: usize, line: &str| vec![line; n].join("\n");
        let mut items = Vec::new();
        for turn in 0..300 {
            let mut user = Item::new(Kind::User, format!("Turn {turn}: fix the parser's tests"));
            user.delivery = Some(Delivery::Turn);
            items.push(user);
            items.push(Item::new(
                Kind::Thinking,
                "**Planning**\nRead the tests first.\nThen the parser.",
            ));
            items.push(Item::new(
                Kind::Text,
                "Reading the **parser** first, then `cargo test`:\n\n```rust\nfn main() {}\n```",
            ));
            let mut call = Item::new(Kind::Call, "$ cargo test --lib parser");
            call.status = Some(CallStatus::Ok);
            call.outcome = Some("12 passed".into());
            items.push(call);
            let mut result = Item::new(Kind::Result, "exit code 0, 1.2 s")
                .detail(long(5, "test parser::tests::reads ... ok"));
            result.whole = Some(long(40, "test parser::tests::reads ... ok").into());
            items.push(result);
            let mut read = Item::new(Kind::Call, "read src/parser.rs");
            read.status = Some(CallStatus::Ok);
            items.push(read);
            items
                .push(Item::new(Kind::Notice, "retrying in 2 s").level(crate::remote::Level::Warn));
            items.push(Item::new(
                Kind::Text,
                "The parser skipped blank lines at the end, so the last test failed.",
            ));
            items.push(Item::new(
                Kind::Reply,
                "Fixed.\n\n- The parser keeps blank lines.\n- All **12** tests pass.",
            ));
            items.push(Item::new(Kind::Turn, "3 s · $0.010"));
        }
        for n in 0..1000 {
            let mut call = Item::new(Kind::Call, format!("$ cargo build -p crate{n}")).agent("r1");
            call.status = Some(CallStatus::Ok);
            items.push(call);
        }
        let mut user = Item::new(Kind::User, "And the docs?");
        user.delivery = Some(Delivery::Turn);
        items.push(user);
        let mut call = Item::new(Kind::Call, "read README.md");
        call.status = Some(CallStatus::Ok);
        items.push(call);
        let now = chrono::Utc::now().timestamp_millis();
        let mut app = app();
        for (id, mut item) in (1..).zip(items) {
            item.id = id;
            item.at = now;
            item.turn = Some(id / 10);
            app.update(Update::Item(item), Activity::default);
        }
        app.update(
            Update::Worker(worker("r1", WorkerState::Running)),
            Activity::default,
        );
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: Some(now),
            question: None,
        });
        // A terminal of 120 by 40 in memory, which reads each frame's escape
        // codes as a terminal would (its time is in the frame's).
        let mut terminal = golden::terminal(120, 40);
        // Draws a frame, whole or (`alone`) what moves alone, and returns how
        // many bytes it wrote.
        let mut frame = |app: &mut App, alone: bool| {
            if alone && let Some(regions) = moving(app) {
                let drawn = terminal.draw_regions(&regions, |frame| draw_moving(frame, app));
                if let termelon::Drawn::Written(drawn) = drawn.unwrap() {
                    return drawn.stats().bytes;
                }
            }
            let drawn = terminal.draw(|frame| draw(frame, app)).unwrap();
            drawn.stats().bytes
        };
        let mut measure = |app: &mut App, what: &str| {
            // The first frame fills the lines' caches.
            frame(app, false);
            assert!(!app.transcript.drawn.moving.is_empty(), "{what} moves");
            assert!(moving(app).is_some(), "{what} moves alone");
            // Whole frames and frames of what moves, 30 of each by turns.
            let mut times: [Vec<Duration>; 2] = Default::default();
            for _ in 0..10 {
                for (alone, times) in [false, true].into_iter().zip(times.iter_mut()) {
                    for _ in 0..30 {
                        let start = Instant::now();
                        frame(app, alone);
                        times.push(start.elapsed());
                    }
                }
            }
            // Ten frames a second for three seconds, as the screen draws
            // them, to find the share of a core they take. The animation
            // draws what moves alone, and the clock draws the whole frame
            // twice a second while the agent works.
            let mut at_ten = |whole: fn(u32) -> bool| {
                let (wall, used) = (Instant::now(), cpu());
                let mut written = 0;
                for tick in 1..=30 {
                    written += frame(app, !whole(tick));
                    std::thread::sleep(
                        (wall + Duration::from_millis(100 * u64::from(tick)))
                            .saturating_duration_since(Instant::now()),
                    );
                }
                let share = (cpu() - used).as_secs_f64() / wall.elapsed().as_secs_f64();
                (share, written / 30)
            };
            let before = at_ten(|_| true);
            let after = at_ten(|tick| tick % 5 == 0);
            // Of a whole frame, the transcript's part.
            let area = Rect::new(0, 0, 120, 30);
            let mut buffer = termelon::buffer::Buffer::empty(area);
            let (filter, theme) = (app.filter(), app.theme.clone());
            let start = Instant::now();
            for _ in 0..300 {
                app.transcript.draw(&mut buffer, area, &filter, &theme);
            }
            let transcript = start.elapsed() / 300;
            for (alone, times) in [false, true].into_iter().zip(times.iter_mut()) {
                times.sort();
                let mean = times.iter().sum::<Duration>() / times.len() as u32;
                let (share, written) = if alone { after } else { before };
                println!(
                    "{what}, {}: a frame {mean:.2?} on average, {:.2?} at the median, {:.2?} at most; {written} bytes a frame and {:.1}% of a core at 10 frames a second{}",
                    if alone { "what moves alone" } else { "whole" },
                    times[times.len() / 2],
                    times[times.len() - 1],
                    share * 100.0,
                    if alone {
                        String::from(", with a whole frame every 500 ms")
                    } else {
                        format!(" ({transcript:.2?} of a frame the transcript)")
                    },
                );
            }
        };
        measure(&mut app, "Working… on 4000 items");
        let mut thinking = Item::new(Kind::Thinking, "**Checking the docs**\nThe README first.");
        thinking.id = 10_000;
        thinking.at = now;
        app.update(Update::Item(thinking), Activity::default);
        measure(&mut app, "thinking that streams, on 4000 items");
    }

    /// "Working…" shows while the agent works and waits on its model, not
    /// while it asks the user, and the screen is drawn again for its frames
    /// only while it shows.
    #[test]
    fn working_shows_while_the_agent_waits_on_its_model() {
        let mut app = app();
        let working = |rows: &[String]| rows.iter().any(|row| row.ends_with(" Working…"));
        assert!(!working(&screen(&mut app, 50, 10)));
        assert!(app.transcript.drawn.moving.is_empty());
        let mut activity = Activity {
            reporting: false,
            working: true,
            since: Some(0),
            question: None,
        };
        app.set_activity(activity.clone());
        let rows = screen(&mut app, 50, 10);
        assert!(working(&rows), "{rows:?}");
        assert!(!app.transcript.drawn.moving.is_empty());
        activity.question = Some(Question {
            id: 1,
            text: "Tabs or spaces?".into(),
        });
        app.set_reading(crate::remote::Reading {
            questions: waiting("Tabs or spaces?"),
            ..Default::default()
        });
        app.set_activity(activity);
        let rows = screen(&mut app, 50, 10);
        assert!(!working(&rows), "{rows:?}");
        assert!(app.transcript.drawn.moving.is_empty());
    }

    /// A frame of what moves alone (the spinner, the highlight over
    /// "Working…" and the status line's timer) leaves the screen as a whole
    /// frame at that moment draws it, in the default theme and in the
    /// terminal's own colours. Under an overlay it isn't drawn alone.
    #[test]
    fn what_moves_alone_draws_as_a_whole_frame_would() {
        use crate::tui::theme::Theme;
        use std::time::{Duration, Instant};
        for terminal_theme in [false, true] {
            let mut app = app();
            if terminal_theme {
                app.theme = Theme::terminal();
            }
            app.set_activity(Activity {
                reporting: false,
                working: true,
                since: Some(0),
                question: None,
            });
            // (Halfway through a second, so a draw doesn't cross into the next.)
            let since = |secs: u64| Some(Instant::now() - Duration::from_millis(secs * 1000 + 500));
            app.working_since = since(64);
            crate::tui::motion::CHOSEN.set(Some(1_000));
            let mut terminal = golden::terminal(60, 12);
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            for (ms, secs) in [(1_100, 64), (1_350, 65), (2_000, 65), (2_650, 66)] {
                crate::tui::motion::CHOSEN.set(Some(ms));
                app.working_since = since(secs);
                let regions = moving(&app).expect("it moves alone");
                let drawn = terminal
                    .draw_regions(&regions, |frame| draw_moving(frame, &app))
                    .unwrap();
                let termelon::Drawn::Written(drawn) = drawn else {
                    panic!("{drawn:?}");
                };
                let alone = drawn.buffer().clone();
                let (rows, whole) = golden::drawn(60, 12, |frame| draw(frame, &mut app));
                assert_eq!(alone, whole, "at {ms} ms");
                assert_eq!(terminal.screen().rows(), rows, "at {ms} ms");
                let status = rows.iter().find(|row| row.contains("working")).unwrap();
                assert!(
                    status.contains(&format!("working 1m0{}s", secs - 60)),
                    "{status}"
                );
            }
            crate::tui::motion::CHOSEN.set(None);
            app.overlay = Some(crate::tui::overlay::Overlay::Help { scroll: 0 });
            screen(&mut app, 60, 12);
            assert_eq!(moving(&app), None);
        }
    }

    #[test]
    fn the_menu_lists_commands_above_the_input() {
        let mut app = app();
        for c in "/wa".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let rows = screen(&mut app, 100, 8);
        assert!(
            rows[2].starts_with("   /watch  follow one worker"),
            "{rows:?}"
        );
        assert!(rows[2].ends_with("WORKER|main"), "{rows:?}");
        assert_eq!(rows[6], " › /wa");
        // An argument's completion follows the cursor.
        for c in "tch m".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let rows = screen(&mut app, 100, 8);
        assert_eq!(rows[6], " › /watch main");
    }

    /// The menu line of `/worker-depth` says in its first 62 columns what the
    /// number is and what 1 means, so an 80-column screen, which cuts the
    /// rest, still says it.
    #[test]
    fn the_worker_depth_menu_line_says_what_it_sets_at_80_columns() {
        let mut app = app();
        for c in "/worker-d".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let rows = screen(&mut app, 80, 8);
        let line = rows
            .iter()
            .find(|row| row.contains("/worker-depth"))
            .unwrap_or_else(|| panic!("{rows:?}"));
        assert!(
            line.starts_with(
                "   /worker-depth  how deep workers go, from 1 to 4. 1 means only the main agent"
            ),
            "{line}"
        );
    }

    /// The help lists what each command takes after what it does, as the menu
    /// does for the row chosen, so a description needn't give an example.
    #[test]
    fn the_help_lists_what_a_command_takes() {
        use crate::tui::overlay::Overlay;
        let mut app = app();
        app.overlay = Some(Overlay::Help { scroll: 0 });
        // The box wraps the lines, so read the words in order. (Tall
        // enough for the whole list.)
        let text = screen(&mut app, 140, 170)
            .iter()
            .map(|row| row.trim_matches(|c: char| c == '│' || c.is_whitespace()))
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for (command, takes) in [("/worker-depth", " 1-4 "), ("/message-copies", " on|off ")] {
            let at = text.find(command).unwrap_or_else(|| panic!("{text}"));
            let next = text[at + command.len()..]
                .find(" /")
                .map_or(text.len(), |end| at + command.len() + end);
            assert!(
                format!("{} ", &text[at..next]).contains(takes),
                "{command}\n{text}"
            );
        }
    }

    /// The menu line of `/message-copies` says in its first columns what it
    /// sets, which an 80-column screen cuts the rest of.
    #[test]
    fn the_message_copies_menu_line_says_what_it_sets_at_80_columns() {
        let mut app = app();
        for c in "/message-c".chars() {
            app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let rows = screen(&mut app, 80, 8);
        let line = rows
            .iter()
            .find(|row| row.contains("/message-copies"))
            .unwrap_or_else(|| panic!("{rows:?}"));
        assert!(
            line.starts_with(
                "   /message-copies  copies of your messages to a worker for the agent"
            ),
            "{line}"
        );
    }

    fn mouse(app: &mut App, kind: termelon::event::MouseEventKind, x: u16, y: u16) {
        app.mouse(termelon::event::MouseEvent::new(
            kind,
            x,
            y,
            KeyModifiers::NONE,
        ));
    }

    /// Letting go of a drag copies what it highlighted, and says how much;
    /// a click copies nothing. A double click copies a word.
    #[test]
    fn a_drag_copies_and_a_click_does_not() {
        use crate::tui::app::Effect;
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        let mut item = Item::new(Kind::Reply, "Hello there, reader.");
        item.id = 1;
        app.update(Update::Item(item), Activity::default);
        screen(&mut app, 40, 8);
        let left = MouseButton::Left;
        mouse(&mut app, MouseEventKind::Down(left), 3, 0);
        mouse(&mut app, MouseEventKind::Up(left), 3, 0);
        assert!(app.take_effects().is_empty());
        mouse(&mut app, MouseEventKind::Down(left), 8, 0);
        mouse(&mut app, MouseEventKind::Drag(left), 15, 0);
        screen(&mut app, 40, 8);
        mouse(&mut app, MouseEventKind::Drag(left), 21, 0);
        mouse(&mut app, MouseEventKind::Up(left), 21, 0);
        let copy = |text: &str, what: &str| Effect::Copy {
            text: text.into(),
            what: what.into(),
        };
        assert_eq!(
            app.take_effects(),
            [copy("there, reader.", "14 characters")]
        );
        // The highlight stays until a key is pressed.
        assert!(app.transcript.selection.is_some());
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert!(app.transcript.selection.is_none());
        // (Frames are drawn between the clicks, as in the terminal.)
        for kind in [
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
        ] {
            mouse(&mut app, kind, 9, 0);
            screen(&mut app, 40, 8);
        }
        assert_eq!(app.take_effects(), [copy("there,", "6 characters")]);
        // A triple click (on another cell, so the count starts over), the
        // second click copies the word, the third the line.
        for _ in 0..3 {
            mouse(&mut app, MouseEventKind::Down(left), 10, 0);
            screen(&mut app, 40, 8);
            mouse(&mut app, MouseEventKind::Up(left), 10, 0);
        }
        assert_eq!(
            app.take_effects(),
            [
                copy("there,", "6 characters"),
                copy("Hello there, reader.", "20 characters")
            ]
        );
    }

    /// The question docked above the status line is text to select, as the
    /// transcript's is. A drag highlights it and copies it when the button
    /// is let go, a double click copies a word, and a triple click the
    /// line, joined again where the box wrapped it. A key clears the
    /// highlight.
    #[test]
    fn the_answer_panels_text_selects_and_copies() {
        use crate::tui::app::Effect;
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        let text = "Tabs or spaces for the **new** files? The old ones use tabs, so I'd keep them.";
        app.set_reading(crate::remote::Reading {
            questions: waiting(text),
            ..Default::default()
        });
        let rows = screen(&mut app, 50, 20);
        let y = rows.iter().position(|row| row.contains("Tabs or")).unwrap();
        let x = rows[y].chars().position(|c| c == 'T').unwrap() as u16;
        let y = y as u16;
        let left = MouseButton::Left;
        let copy = |text: &str, what: &str| Effect::Copy {
            text: text.into(),
            what: what.into(),
        };
        mouse(&mut app, MouseEventKind::Down(left), x, y);
        mouse(&mut app, MouseEventKind::Drag(left), x + 6, y);
        screen(&mut app, 50, 20);
        mouse(&mut app, MouseEventKind::Drag(left), x + 13, y);
        mouse(&mut app, MouseEventKind::Up(left), x + 13, y);
        assert_eq!(
            app.take_effects(),
            [copy("Tabs or spaces", "14 characters")]
        );
        // It is highlighted, from its first cell to its last.
        let (_, buffer) = golden::drawn(50, 20, |frame| draw(frame, &mut app));
        let lit = |dx: u16| buffer.cell((x + dx, y)).unwrap().bg() == app.theme.selection;
        assert!(lit(0) && lit(13) && !lit(14));
        app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.docked.as_ref().unwrap().selection, None);
        app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        // A double click copies a word.
        for kind in [
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
        ] {
            mouse(&mut app, kind, x + 9, y);
            screen(&mut app, 50, 20);
        }
        assert_eq!(app.take_effects(), [copy("spaces", "6 characters")]);
        // A triple click (on another cell, so the count starts over), the
        // second click copies the word, the third the line, whole.
        for _ in 0..3 {
            mouse(&mut app, MouseEventKind::Down(left), x + 1, y);
            screen(&mut app, 50, 20);
            mouse(&mut app, MouseEventKind::Up(left), x + 1, y);
        }
        let copies = app.take_effects();
        assert_eq!(copies[0], copy("Tabs", "4 characters"));
        // The line is the question's row, as the panel shows it.
        let Effect::Copy { text: line, .. } = &copies[1] else {
            panic!("{copies:?}");
        };
        assert!(
            line.trim_start().starts_with("Tabs or spaces for the new"),
            "{line}"
        );
        // A click elsewhere clears it.
        mouse(&mut app, MouseEventKind::Down(left), 5, 0);
        mouse(&mut app, MouseEventKind::Up(left), 5, 0);
        assert_eq!(app.docked.as_ref().unwrap().selection, None);
        assert!(app.take_effects().is_empty());
    }

    /// Once its questions are settled, an ask is their record in the
    /// transcript, boxed as the panel was, and nothing of it stays docked
    /// at the bottom. The record's text selects and copies as the
    /// transcript's does, without the box and the numbers.
    #[test]
    fn a_settled_ask_is_a_boxed_record_in_the_transcript() {
        use crate::questions::QuestionState;
        use crate::tui::app::Effect;
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        let reading = crate::tui::app::tests::asking();
        let mut card = Item::new(Kind::Question, "Arko asked 2 questions");
        card.id = 1;
        card.questions = Some(reading.questions.clone());
        app.update(Update::Item(card.clone()), Activity::default);
        app.set_reading(reading);
        let rows = screen(&mut app, 60, 24);
        assert!(
            rows.iter().any(|row| row.contains("Question 1 of 2")),
            "{rows:#?}"
        );
        let mut questions = card.questions.clone().unwrap();
        questions[0].state = QuestionState::Answered {
            answer: "Spaces".into(),
        };
        questions[1].state = QuestionState::Dismissed;
        card.questions = Some(questions);
        app.update(Update::Change(card), Activity::default);
        app.set_reading(crate::remote::Reading::default());
        let rows = screen(&mut app, 60, 24);
        let top = rows
            .iter()
            .position(|row| row.contains("┌ Arko asked 2 questions ─"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        for (row, text) in [
            (1, "│    1. Tabs or spaces?"),
            (2, "│       Spaces"),
            (3, "│    2. Which branch?"),
            (4, "│       Dismissed"),
            (5, "└──"),
        ] {
            assert!(rows[top + row].contains(text), "{rows:#?}");
            assert!(rows[top + row].ends_with(['│', '┘']), "{rows:#?}");
        }
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("Arko asks") || row.contains("open question")),
            "{rows:#?}"
        );
        assert!(app.docked.is_none());
        // A drag from the first question to the end of its outcome.
        let column = |row: usize, text: &str| {
            let line = &rows[top + row];
            let at = line.find(text).unwrap();
            line[..at].chars().count() as u16
        };
        let (x, y) = (column(1, "Tabs"), (top + 1) as u16);
        let (end_x, end_y) = (column(2, "Spaces") + 5, (top + 2) as u16);
        let left = MouseButton::Left;
        mouse(&mut app, MouseEventKind::Down(left), x, y);
        mouse(&mut app, MouseEventKind::Drag(left), x + 3, y);
        screen(&mut app, 60, 24);
        mouse(&mut app, MouseEventKind::Drag(left), end_x, end_y);
        mouse(&mut app, MouseEventKind::Up(left), end_x, end_y);
        assert_eq!(
            app.take_effects(),
            [Effect::Copy {
                text: "Tabs or spaces?\nSpaces".into(),
                what: "2 lines".into(),
            }]
        );
    }

    /// A click on any line of a thinking opens it and closes it again, its
    /// first line staying on its row. A double click on a word of its text
    /// copies the word and leaves it open.
    #[test]
    fn a_click_on_a_thinkings_text_folds_it() {
        use crate::tui::app::Effect;
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        for (id, kind, text) in [
            (1, Kind::Thinking, "Read the parser first.\nThen the tests."),
            (2, Kind::Reply, "Done."),
        ] {
            let mut item = Item::new(kind, text);
            item.id = id;
            app.update(Update::Item(item), Activity::default);
        }
        let left = MouseButton::Left;
        let click = |app: &mut App, x: u16, y: u16| {
            mouse(app, MouseEventKind::Down(left), x, y);
            mouse(app, MouseEventKind::Up(left), x, y);
            screen(app, 40, 12)
        };
        let rows = screen(&mut app, 40, 12);
        let label = rows
            .iter()
            .position(|row| row.contains("Read the parser first."))
            .unwrap();
        let (label_y, text_y) = (label as u16, label as u16 + 1);
        let open = |rows: &[String]| {
            rows[label] == "  Read the parser first." && rows[label + 1] == "  Then the tests."
        };
        // Its line opens it, and any of its lines closes it, its first line
        // staying on its row.
        for y in [label_y, text_y] {
            assert!(open(&click(&mut app, 4, label_y)), "{y}");
            let rows = click(&mut app, 10, y);
            assert_eq!(rows[label], "  Read the parser first. …", "{y} {rows:#?}");
        }
        // A double click on a word of its text copies the word and leaves it
        // open.
        click(&mut app, 4, label_y);
        click(&mut app, 15, label_y);
        let rows = click(&mut app, 15, label_y);
        assert!(open(&rows), "{rows:#?}");
        assert_eq!(
            app.take_effects(),
            [Effect::Copy {
                text: "parser".into(),
                what: "6 characters".into(),
            }]
        );
    }

    /// A click on a command's "more lines" opens its whole output below the
    /// lines it showed, and a click on the line that ends it closes it. No
    /// line above the click moves. Closing keeps the first lines on their
    /// rows where any of them shows, else the line that opens it again
    /// takes the row clicked. A drag, a double click and a triple click
    /// select text as anywhere else, and leave the block as it was.
    #[test]
    fn a_click_opens_and_closes_a_commands_output() {
        use crate::remote::CallStatus;
        use crate::tui::app::Effect;
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        let mut call = Item::new(Kind::Call, "$ seq 10");
        call.status = Some(CallStatus::Ok);
        call.act = Some(crate::remote::Act {
            kind: crate::remote::ActKind::Command,
            ..Default::default()
        });
        // (As the feed makes a command's content.)
        let output: Vec<String> = (1..=22).map(|n| format!("line {n}")).collect();
        let (preview, more) = crate::remote::content::preview(&output.join("\n"));
        let mut block = Item::new(Kind::Result, preview);
        block.content = Some(crate::remote::ContentKind::Plain);
        block.more = more;
        block.whole = Some(output.join("\n").into());
        block.call = Some(2);
        let after = Item::new(Kind::Output, "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk");
        for (id, mut item) in [Item::new(Kind::Reply, "Intro."), call, block, after]
            .into_iter()
            .enumerate()
        {
            item.id = id as u64 + 1;
            app.update(Update::Item(item), Activity::default);
        }
        // Twenty rows of transcript, scrolled up to the block's lines (past
        // the output's blank row at the end).
        screen(&mut app, 40, 25);
        app.transcript.scroll(-10);
        let rows = screen(&mut app, 40, 25);
        assert_eq!(rows[0], "│ line 1");
        assert_eq!(rows[15], "│ line 16");
        assert_eq!(rows[16], "│ … 6 more lines");
        let left = MouseButton::Left;
        let click = |app: &mut App, x: u16, y: u16| {
            mouse(app, MouseEventKind::Down(left), x, y);
            mouse(app, MouseEventKind::Up(left), x, y);
            screen(app, 40, 25)
        };
        let rows = click(&mut app, 12, 16);
        let first: Vec<String> = (1..=19).map(|n| format!("│ line {n}")).collect();
        assert_eq!(rows[..19], first);
        assert!(rows[19].starts_with("│ line 20 "), "{rows:#?}");
        // Its last line closes it, the first lines staying on their rows.
        app.transcript.scroll(3);
        let rows = screen(&mut app, 40, 25);
        assert_eq!(rows[0], "│ line 4");
        assert!(
            rows[19].starts_with("│ ↑ show the first lines only"),
            "{rows:#?}"
        );
        // (Elsewhere on the line, since the same cell again would be a double
        // click.)
        let rows = click(&mut app, 14, 19);
        assert_eq!(rows[0], "│ line 4");
        assert_eq!(rows[12..15], ["│ line 16", "│ … 6 more lines", ""]);
        // Closed from where none of the first lines shows, the line that
        // opens it again takes the row clicked.
        click(&mut app, 16, 13);
        app.transcript.scroll(13);
        let rows = screen(&mut app, 40, 25);
        let rest: Vec<String> = (17..=22)
            .map(|n| format!("│ line {n}"))
            .chain(["│ ↑ show the first lines only".to_string()])
            .collect();
        assert_eq!(rows[..7], rest);
        let rows = click(&mut app, 18, 6);
        let before: Vec<String> = (11..=16)
            .map(|n| format!("│ line {n}"))
            .chain(["│ … 6 more lines".to_string(), String::new()])
            .collect();
        assert_eq!(rows[..8], before);
        // Back where the test began.
        app.transcript.scroll(-10);
        let rows = screen(&mut app, 40, 25);
        assert_eq!(rows[0], "│ line 1");
        assert_eq!(rows[16], "│ … 6 more lines");
        assert!(app.take_effects().is_empty());
        let copy = |text: &str, what: &str| Effect::Copy {
            text: text.into(),
            what: what.into(),
        };
        // A drag over it copies.
        mouse(&mut app, MouseEventKind::Down(left), 2, 16);
        mouse(&mut app, MouseEventKind::Drag(left), 5, 16);
        mouse(&mut app, MouseEventKind::Up(left), 5, 16);
        assert_eq!(screen(&mut app, 40, 25)[16], "│ … 6 more lines");
        assert_eq!(app.take_effects(), [copy("… 6", "3 characters")]);
        // A double click copies a word, then a triple click (on another
        // cell) the line. (Frames are drawn between the clicks.)
        click(&mut app, 7, 16);
        let rows = click(&mut app, 7, 16);
        assert_eq!(rows[16], "│ … 6 more lines", "{rows:#?}");
        for _ in 0..3 {
            click(&mut app, 8, 16);
        }
        assert_eq!(screen(&mut app, 40, 25)[16], "│ … 6 more lines");
        assert_eq!(
            app.take_effects(),
            [
                copy("more", "4 characters"),
                copy("more", "4 characters"),
                copy("… 6 more lines", "14 characters"),
            ]
        );
    }

    /// "More lines" opens below the lines it showed and moves nothing above
    /// it, up, down or along its row, also from the keyboard inside an open
    /// Quiet row of several calls, where the rest has numbers a digit wider,
    /// and where its preview ends at a line cut short.
    #[test]
    fn more_lines_opens_below_what_it_showed() {
        use crate::remote::content::preview;
        use crate::remote::{Act, ActKind, CallStatus, ContentKind};
        use termelon::event::{MouseButton, MouseEventKind};
        let mut app = app();
        app.set_view(crate::tui::transcript::View::Quiet);
        let read = |id: u64, file: &str| {
            let mut call = Item::new(Kind::Call, format!("read {file}"));
            call.id = id;
            call.status = Some(CallStatus::Ok);
            call.act = Some(Act {
                kind: ActKind::Read,
                target: file.into(),
                ..Act::default()
            });
            call
        };
        // A file's lines 80 to 105, whose first 16 show.
        let lines: Vec<String> = (80..=105)
            .map(|n| format!("{n}\tlet x{n} = {n};"))
            .collect();
        let (shown, more) = preview(&lines.join("\n"));
        let mut file = Item::new(Kind::Result, &shown);
        file.id = 4;
        file.call = Some(3);
        file.content = Some(ContentKind::Lines);
        file.whole = Some(lines.join("\n").into());
        file.more = more;
        file.number_width = Some(3);
        let kept = file.clone();
        let mut first = Item::new(Kind::Result, "1\tfn a() {}");
        first.id = 2;
        first.call = Some(1);
        first.content = Some(ContentKind::Lines);
        for item in [read(1, "a.rs"), first, read(3, "b.rs"), file] {
            app.transcript.apply(Update::Item(item));
        }
        let at = |rows: &[String], text: &str| {
            rows.iter()
                .position(|row| row.contains(text))
                .unwrap_or_else(|| panic!("{text}: {rows:#?}"))
        };
        let left = MouseButton::Left;
        let click = |app: &mut App, y: usize| {
            mouse(app, MouseEventKind::Down(left), 6, y as u16);
            mouse(app, MouseEventKind::Up(left), 6, y as u16);
            screen(app, 60, 30)
        };
        let rows = screen(&mut app, 60, 30);
        let rows = click(&mut app, at(&rows, "Read a.rs and b.rs"));
        click(&mut app, at(&rows, "read b.rs"));
        let before = screen(&mut app, 60, 30);
        let door = at(&before, "more lines");
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(
            app.transcript.focus,
            Some(transcript::Target::Inner { row: 1, item: 4 })
        );
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let after = screen(&mut app, 60, 30);
        // (Following, every line above goes up alike by what it opened, so
        // the end, its last line and the keyboard's, stays on the last row.)
        let up = door - at(&after, " 96  let x96");
        assert!(up > 0, "{after:#?}");
        assert_eq!(after[..door - up], before[up..door], "{after:#?}");
        assert!(after[door - up - 1].contains(" 95  let x95"), "{after:#?}");
        let last = at(&after, "first lines only");
        assert!(
            after[last + 1].is_empty() && after[last + 2].starts_with('─'),
            "{after:#?}"
        );
        // Closed, and once its whole goes, its lines keep their columns.
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(screen(&mut app, 60, 30), before);
        app.transcript.apply(Update::Change(Item {
            whole: None,
            ..kept
        }));
        let gone = screen(&mut app, 60, 30);
        assert_eq!(gone[..door], before[..door], "{gone:#?}");
        assert!(gone[door].contains("No longer kept"), "{gone:#?}");

        // A command's output whose fifth line wraps past what a preview shows.
        let mut app = self::app();
        let mut call = Item::new(Kind::Call, "$ cat log");
        call.id = 1;
        call.status = Some(CallStatus::Ok);
        call.act = Some(Act {
            kind: ActKind::Command,
            ..Act::default()
        });
        let long: Vec<String> = (0..200).map(|n| format!("w{n}")).collect();
        let output = format!("one\ntwo\nthree\nfour\n{}\nsix", long.join(" "));
        let (shown, more) = preview(&output);
        let mut block = Item::new(Kind::Result, &shown);
        block.id = 2;
        block.call = Some(1);
        block.content = Some(ContentKind::Plain);
        block.whole = Some(output.clone().into());
        block.more = more;
        for item in [call, block] {
            app.transcript.apply(Update::Item(item));
        }
        let before = screen(&mut app, 60, 30);
        let door = at(&before, "more lines");
        assert!(before[door - 1].contains(" w"), "{before:#?}");
        let after = click(&mut app, door);
        // (The cut line goes on in the door's row.)
        assert_eq!(after[..door], before[..door], "{after:#?}");
        assert!(after[door].contains(" w"), "{after:#?}");
        assert!(after.iter().any(|row| row.contains("six")), "{after:#?}");
    }

    #[test]
    fn the_theme_picker_opens_with_the_flash_notice() {
        let mut app = app();
        for code in [KeyCode::Down, KeyCode::Enter] {
            if code == KeyCode::Down {
                app.editor.set("/settings");
                app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            app.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        let rows = screen(&mut app, 100, 30);
        let all = rows.join("\n");
        assert!(all.contains("Theme previews"), "{all}");
        assert!(all.contains("flash"), "{all}");
        assert!(all.contains(" Preview themes    No previews "), "{all}");
        assert!(all.contains("Enter  go on"), "{all}");
        // Answered, it is gone and the list shows.
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let all = screen(&mut app, 100, 30).join("\n");
        assert!(!all.contains("Theme previews"), "{all}");
        assert!(all.contains("Enter  keep"), "{all}");
    }

    #[test]
    fn the_transcript_fills_the_rest() {
        let mut app = app();
        let mut item = Item::new(Kind::Reply, "Hello **there**.");
        item.id = 1;
        app.update(Update::Item(item), Activity::default);
        let rows = screen(&mut app, 40, 7);
        assert_eq!(rows[0], "  Hello there.");
    }

    /// The picker's two steps, drawn, namely a box with the whose-model title,
    /// the models in aligned columns with the one now marked, the ways that
    /// can't be used with what they need, the efforts with Back, and the
    /// keys as keycaps.
    #[test]
    fn the_model_picker_draws_both_steps() {
        let mut app = app();
        app.model_needs = |models, name| {
            if name.starts_with("cc:") {
                Some("Claude Code signed in".into())
            } else {
                crate::tui::model_picker::needs(models, name)
            }
        };
        app.set_reading(crate::remote::Reading {
            models: crate::remote::Models {
                main: "gpt-6-luna".into(),
                main_effort: "high".into(),
                workers: "gpt-6-luna".into(),
                workers_effort: "high".into(),
                workers_follow: true,
                reachable: vec!["openai".into()],
                antigravity: true,
                openai_auth: Some("OpenAI API key".into()),
                has_workers: true,
                main_fast: false,
                ..Default::default()
            },
            ..Default::default()
        });
        app.open_model(crate::model_command::Target::Main);
        let rows = screen(&mut app, 100, 30).join("\n");
        assert!(rows.contains("┌ Main agent's model "), "{rows}");
        assert!(rows.contains("OpenAI, with your API key"), "{rows}");
        // A model billed per token says so with its price.
        assert!(
            rows.contains("▸ gpt-6-luna     luna   API, $0.10/$0.50  now, high effort"),
            "{rows}"
        );
        assert!(rows.contains("  gpt-6.2-sol    sol"), "{rows}");
        assert!(rows.contains("  gpt-6.2-astra  astra"), "{rows}");
        assert!(rows.contains("  gpt-6.1-terra  terra"), "{rows}");
        assert!(
            rows.contains("Google Gemini, billed per token  needs GEMINI_API_KEY"),
            "{rows}"
        );
        assert!(rows.contains("│ Another model  "), "{rows}");
        assert!(rows.contains("│ Type a model ID or alias…"), "{rows}");
        assert!(
            rows.contains("Antigravity, on your Google AI plan  needs Antigravity installed"),
            "{rows}"
        );
        assert!(rows.contains(" Enter  next   Esc  close"), "{rows}");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let rows = screen(&mut app, 100, 30).join("\n");
        assert!(
            rows.contains("┌ Main agent's effort on gpt-6-luna "),
            "{rows}"
        );
        assert!(rows.contains("▸ high    thinks more  now"), "{rows}");
        assert!(rows.contains("  max     thinks most, slowest"), "{rows}");
        assert!(rows.contains("← Back to the models"), "{rows}");
        assert!(rows.contains(" Enter  apply   Esc  back"), "{rows}");
    }

    /// `/resume` opens the picker of the conversations over an 80-column
    /// screen, on the one used last before the current one. Enter sends
    /// the session `/resume` with its number. While a turn runs, the
    /// session answers instead.
    #[test]
    fn the_resume_picker_fits_an_80_column_screen() {
        use crate::remote::ConversationEntry;
        use crate::tui::app::Effect;
        use crate::ui::Input;
        let mut app = app();
        use crate::tui::resume_picker::tests::noon;
        let ago = |minutes: i64| Some(noon().to_utc() - chrono::Duration::minutes(minutes));
        app.reading.conversations = vec![
            ConversationEntry {
                number: 3,
                title: "Make the login page remember the user between visits, with a cookie that lasts a month".into(),
                last_used: ago(0),
                current: true,
                ..Default::default()
            },
            ConversationEntry {
                number: 2,
                title: "Add a README with a usage section".into(),
                last_used: ago(125),
                current: false,
                ..Default::default()
            },
            ConversationEntry {
                number: 1,
                title: "Fix the build on Windows".into(),
                last_used: ago(190),
                current: false,
                ..Default::default()
            },
        ];
        let type_line = |app: &mut App, text: &str| {
            for c in text.chars() {
                app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        };
        type_line(&mut app, "/resume");
        if let Some(crate::tui::overlay::Overlay::Resume(picker)) = &mut app.overlay {
            picker.now = noon();
        }
        let rows = screen(&mut app, 80, 24);
        println!("{}", rows.join("\n"));
        let text = rows.join("\n");
        assert!(text.contains("┌ Conversations "), "{text}");
        assert!(
            text.contains(
                "│   Make the login page remember the user between…  just now         current │"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "│ ▸ Add a README with a usage section               2 hours ago              │"
            ),
            "{text}"
        );
        assert!(text.contains(" Enter  switch   Esc  close"), "{text}");
        assert!(app.take_effects().is_empty());
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.overlay.is_none());
        assert_eq!(
            app.take_effects(),
            [Effect::Send(crate::tui::app::Sending::of_box(
                Input::Line("/resume 2".into()),
                "/resume 2",
                Vec::new()
            ))]
        );
        app.set_activity(Activity {
            reporting: false,
            working: true,
            since: None,
            question: None,
        });
        type_line(&mut app, "/resume");
        assert!(app.overlay.is_none());
        assert_eq!(
            app.take_effects(),
            [Effect::Send(crate::tui::app::Sending::of_box(
                Input::Line("/resume".into()),
                "/resume",
                Vec::new()
            ))]
        );
    }
}
