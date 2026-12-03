//! The devices that opened a link to the web page and wait for the user to
//! let them in ([`crate::remote::Pairing`]).
//!
//! The Web page overlay, which shows the links, shows the first request in
//! their place when one comes, so the user who opened it to pair a phone
//! scans the code and presses Enter. Enter allows only there, and only once
//! the request has shown for [`ShownApprovals::READ_MS`], so a key pressed
//! for something else can't let a device in. D turns the device away, and
//! Esc closes the overlay and leaves the request waiting. Anywhere else a
//! request docks as a row above the status line, which takes no keys and
//! names `/remote`, which opens the overlay.

use std::time::{Duration, Instant};

use termelon::Frame;
use termelon::event::{KeyCode, KeyEvent};
use termelon::layout::Rect;
use termelon::style::{Modifier, Style};
use termelon::text::{Line, Span};
use termelon::widgets::Clear;

use super::app::{App, Effect};
use super::overlay::{Overlay, centred, footer, frame_box, hints, put};
use super::wrap;
use crate::remote::protocol::ShownApprovals;
use crate::remote::{DEVICE_ALLOWS, DeviceRequest};

/// The request the overlay shows and since when, or `None` when it shows
/// none.
pub type Asked = Option<(u64, Instant)>;

impl App {
    /// The devices that wait for the user, oldest first.
    pub fn devices(&self) -> &[DeviceRequest] {
        &self.reading.devices
    }

    /// The status changed the devices that wait. A new one rings the bell
    /// (once), and the overlay counts the time it shows its first request
    /// from when it came.
    pub(super) fn devices_changed(&mut self) {
        let newest = self.devices().iter().map(|request| request.id).max();
        if newest.is_some_and(|newest| newest > self.devices_rung) {
            self.devices_rung = newest.unwrap_or_default();
            self.panel.ring |= !self.focused;
        }
        let first = self.devices().first().map(|request| request.id);
        if let Some(Overlay::Remote { asked, .. }) = &mut self.overlay
            && asked.map(|(id, _)| id) != first
        {
            *asked = first.map(|id| (id, Instant::now()));
        }
    }

    /// What the overlay starts with when it opens, the first request shown
    /// from now.
    pub(super) fn asked_now(&self) -> Asked {
        self.devices()
            .first()
            .map(|request| (request.id, Instant::now()))
    }

    /// A key for the overlay while it shows a request. Returns what the
    /// overlay becomes.
    pub(super) fn request_key(
        &mut self,
        key: KeyEvent,
        close: bool,
        (link, since, asked): (usize, Instant, Asked),
    ) -> Option<Overlay> {
        let stay = Some(Overlay::Remote { link, since, asked });
        if close {
            return None;
        }
        let allow = match key.code {
            KeyCode::Enter => true,
            KeyCode::Char('d' | 'D') => false,
            _ => return stay,
        };
        // A key pressed before the request could be read was meant for
        // something else.
        let Some((id, shown)) = asked else {
            return stay;
        };
        if shown.elapsed() < Duration::from_millis(ShownApprovals::READ_MS) {
            return stay;
        }
        self.effects_push(Effect::AnswerDevice { id, allow });
        // Gone at once, as the next status will have it.
        self.reading.devices.retain(|request| request.id != id);
        if self.devices().is_empty() {
            return None;
        }
        Some(Overlay::Remote {
            link,
            since,
            asked: self.asked_now(),
        })
    }
}

/// The overlay's request, the first of those that wait.
pub(super) fn draw_request(frame: &mut Frame, app: &App, area: Rect) {
    let theme = &app.theme;
    let requests = app.devices();
    let Some(request) = requests.first() else {
        return;
    };
    let asks = Span::styled(request.asks(), theme.text().add_modifier(Modifier::BOLD));
    let allows = Span::styled(DEVICE_ALLOWS, theme.dim());
    // The keys, fewer where the box is narrow.
    let all = [("Enter", "allow"), ("D", "deny"), ("Esc", "later")];
    let keys_width = |pairs: &[(&str, &str)]| {
        hints(theme, pairs)
            .iter()
            .map(|span| wrap::width(&span.content))
            .sum::<usize>()
            + 1
    };
    // As wide as the request, so it reads on one line where it fits.
    let content = [
        wrap::width(&asks.content),
        wrap::width(&allows.content),
        keys_width(&all),
    ]
    .into_iter()
    .max()
    .unwrap_or_default() as u16;
    let width = (content + 4).clamp(44.min(area.width), area.width.max(1));
    let keys: &[(&str, &str)] = if keys_width(&all) + 4 <= width as usize {
        &all
    } else {
        &all[..2]
    };
    let inner = width.saturating_sub(4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.extend(wrap::wrap(&[asks], inner, 0).into_iter().map(Line::from));
    lines.push(Line::default());
    lines.extend(wrap::wrap(&[allows], inner, 0).into_iter().map(Line::from));
    if requests.len() > 1 {
        lines.push(Line::from(Span::styled(
            format!("1 of {}", requests.len()),
            theme.dim(),
        )));
    }
    let height = (lines.len() as u16 + 2).min(area.height);
    let rect = centred(area, width, height);
    let body = frame_box(frame, rect, theme, "Web page");
    let body = Rect::new(
        body.x + 1,
        body.y,
        body.width.saturating_sub(2),
        body.height,
    );
    put(frame, body, &lines, 0);
    footer(frame, rect, theme, keys);
}

/// What the dock says of the devices that wait, "Safari on iPhone
/// (192.168.1.23) asks to open the web page", or "2 devices ask to open the
/// web page".
fn dock_words(requests: &[DeviceRequest]) -> String {
    match requests {
        [request] => request.asks(),
        _ => format!("{} devices ask to open the web page", requests.len()),
    }
}

/// The row above the status line, and above the approval tray, while
/// devices wait and the overlay that answers them is closed. Returns its
/// height.
pub fn draw_dock(frame: &mut Frame, app: &App, above: Rect) -> u16 {
    let requests = app.devices();
    let answering = matches!(app.overlay, Some(Overlay::Remote { .. }));
    if requests.is_empty() || answering || above.height < 2 {
        return 0;
    }
    let theme = &app.theme;
    let width = above.width as usize;
    let keys = hints(theme, &[("/remote", "answer")]);
    let keys_width: usize = keys.iter().map(|span| wrap::width(&span.content)).sum();
    let words = dock_words(requests);
    let room = width.saturating_sub(keys_width + 3);
    let words = super::transcript::cut_end(&words, room);
    let mut spans = vec![Span::styled(
        format!(" {words}"),
        theme.accent().add_modifier(Modifier::BOLD),
    )];
    let used = wrap::width(&spans[0].content) + keys_width;
    if used + 2 <= width {
        spans.push(Span::raw(" ".repeat(width - used - 1)));
        spans.extend(keys);
    }
    let rect = Rect::new(above.x, above.bottom() - 1, above.width, 1);
    frame.render_widget(Clear, rect);
    let surface = if theme.is_terminal() {
        Style::new()
    } else {
        Style::new().bg(theme.raised)
    };
    frame.buffer_mut().set_style(rect, surface);
    frame
        .buffer_mut()
        .set_line(rect.x, rect.y, &Line::from(spans), rect.width);
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use termelon::event::KeyModifiers;

    fn waiting(app: &mut App, ids: &[u64]) {
        let mut reading = app.reading.clone();
        reading.devices = ids
            .iter()
            .map(|id| DeviceRequest {
                id: *id,
                device: "Safari on iPhone".into(),
                from: "192.168.1.23".into(),
            })
            .collect();
        app.set_reading(reading);
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn answers(app: &mut App) -> Vec<(u64, bool)> {
        app.take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::AnswerDevice { id, allow } => Some((id, allow)),
                _ => None,
            })
            .collect()
    }

    /// Ages the overlay's request, as if it showed `ms` longer.
    fn age(app: &mut App, ms: u64) {
        if let Some(Overlay::Remote {
            asked: Some((_, shown)),
            ..
        }) = &mut app.overlay
        {
            *shown = shown
                .checked_sub(Duration::from_millis(ms))
                .unwrap_or(*shown);
        }
    }

    fn open(app: &mut App) {
        app.overlay = Some(Overlay::Remote {
            link: 0,
            since: Instant::now(),
            asked: app.asked_now(),
        });
    }

    /// A request that comes while the overlay is closed docks and rings, and
    /// no key answers it, Enter included.
    #[test]
    fn a_request_elsewhere_takes_no_keys() {
        let mut app = super::super::app::tests::app();
        app.focused = false;
        waiting(&mut app, &[1]);
        assert!(app.take_ring());
        for code in [KeyCode::Enter, KeyCode::Char('d'), KeyCode::Char('y')] {
            press(&mut app, code);
        }
        assert_eq!(answers(&mut app), []);
        assert!(app.overlay.is_none());
        // The same request again rings no more.
        waiting(&mut app, &[1]);
        assert!(!app.take_ring());
    }

    /// In the overlay, Enter allows the request once it has shown long enough
    /// to read, D turns it away, and Esc leaves it waiting. The next request
    /// shows in its place, with time to read it too.
    #[test]
    fn the_overlay_answers_a_request_once_it_could_be_read() {
        let mut app = super::super::app::tests::app();
        waiting(&mut app, &[1, 2]);
        open(&mut app);
        // At once, the key was meant for something else.
        press(&mut app, KeyCode::Enter);
        assert_eq!(answers(&mut app), []);
        age(&mut app, ShownApprovals::READ_MS);
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(answers(&mut app), [(1, false)]);
        assert_eq!(app.devices().iter().map(|r| r.id).collect::<Vec<_>>(), [2]);
        assert!(matches!(
            app.overlay,
            Some(Overlay::Remote {
                asked: Some((2, _)),
                ..
            })
        ));
        press(&mut app, KeyCode::Enter);
        assert_eq!(answers(&mut app), [], "the next one is read first");
        age(&mut app, ShownApprovals::READ_MS);
        press(&mut app, KeyCode::Enter);
        assert_eq!(answers(&mut app), [(2, true)]);
        assert!(app.overlay.is_none(), "it closes with none left");

        // A request that comes while the overlay shows the links takes its
        // place, read from when it came.
        app.reading.devices.clear();
        open(&mut app);
        waiting(&mut app, &[3]);
        assert!(matches!(
            app.overlay,
            Some(Overlay::Remote {
                asked: Some((3, _)),
                ..
            })
        ));
        press(&mut app, KeyCode::Enter);
        assert_eq!(answers(&mut app), []);
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());
        assert_eq!(answers(&mut app), []);
        assert_eq!(app.devices().len(), 1, "it still waits");
    }

    #[test]
    fn the_dock_names_one_device_or_counts_them() {
        let request = |id: u64, device: &str| DeviceRequest {
            id,
            device: device.into(),
            from: "192.168.1.23".into(),
        };
        assert_eq!(
            dock_words(&[request(1, "Safari on iPhone")]),
            "Safari on iPhone (192.168.1.23) asks to open the web page"
        );
        assert_eq!(
            dock_words(&[request(1, "Safari on iPhone"), request(2, "curl")]),
            "2 devices ask to open the web page"
        );
    }
}
