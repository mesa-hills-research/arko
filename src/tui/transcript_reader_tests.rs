//! What a reader sees as they scroll, click, select, and switch views while
//! the session goes on, and a reader at random over sessions at random,
//! whose every frame is checked against the blocks as they are.

use super::*;
use crate::remote::Act;

fn item(id: u64, kind: Kind, text: &str) -> Item {
    let mut item = Item::new(kind, text);
    item.id = id;
    item.at = chrono::Utc::now().timestamp_millis();
    item
}

fn screen(t: &mut Transcript, filter: &Filter, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    t.draw(&mut buffer, area, filter, &Theme::terminal());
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

fn call(id: u64, kind: ActKind, target: &str, text: &str) -> Item {
    let mut call = item(id, Kind::Call, text);
    call.turn = Some(1);
    call.status = Some(CallStatus::Ok);
    call.act = Some(Act {
        kind,
        target: target.into(),
        ..Act::default()
    });
    call
}

/// In Messages, a turn that starts with nothing Messages shows (one for
/// news) and calls at once has its count after a turn that ended in a
/// thought, which leads to no call of another turn.
#[test]
fn a_count_shows_after_a_thought_of_the_turn_before() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Messages);
    let mut user = item(1, Kind::User, "Go");
    user.turn = Some(1);
    t.apply(Update::Item(user));
    // The first turn ends in a thought (it was stopped).
    let mut thought = item(2, Kind::Thinking, "Where to start?");
    thought.turn = Some(1);
    t.apply(Update::Item(thought));
    // The next turn starts without a message (a worker's news) and calls.
    let mut read = call(3, ActKind::Read, "src/a.rs", "read src/a.rs");
    read.turn = Some(2);
    t.apply(Update::Item(read));
    let rows = screen(&mut t, &filter, 40, 6);
    assert!(
        rows.iter().any(|row| row.contains("1 tool call")),
        "{rows:?}"
    );
}

/// In Quiet, a row whose line cut its words opens to all of them.
#[test]
fn a_cut_row_opens_to_all_its_words() {
    let filter = Filter::Main(View::Quiet);
    let theme = Theme::terminal();
    let mut missing = Vec::new();
    for fixture in crate::remote::quiet::fixtures() {
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, fixture.full);
        call.turn = Some(1);
        call.status = Some(fixture.status);
        call.outcome = Some(fixture.outcome.to_string()).filter(|outcome| !outcome.is_empty());
        call.act = Some(fixture.act.clone());
        call.detail = fixture.full_detail.map(str::to_string);
        call.job = fixture.job.then(|| "4d2c1a9b".to_string());
        call.ended = fixture.ended;
        t.apply(Update::Item(call));
        if let Some((kind, preview)) = fixture.content {
            let mut result = item(2, Kind::Result, preview);
            result.content = Some(kind);
            result.more = fixture.more.map(str::to_string);
            result.call = Some(1);
            result.turn = Some(1);
            t.apply(Update::Item(result));
        }
        let width = 50;
        let closed = screen(&mut t, &filter, width, 40);
        let blocks = t.blocks(&filter, &theme, width as usize);
        let Some(words) = blocks.iter().find_map(|block| match &block.shown {
            Shown::Quiet(row) => Some(row.words.text.clone()),
            _ => None,
        }) else {
            continue;
        };
        if !quiet_cut(
            &quiet::Words {
                text: words.clone(),
                ..quiet::Words::default()
            },
            width as usize,
        ) && !closed[0].contains('…')
        {
            continue;
        }
        if !closed[0].contains('…') {
            continue;
        }
        t.toggle(1, 0, &filter, &theme);
        let open = screen(&mut t, &filter, width, 40);
        let shown: String = open[1..]
            .iter()
            .flat_map(|row| row.chars())
            .filter(|c| !c.is_whitespace() && *c != '│')
            .collect();
        // (The last word the server didn't cut itself.)
        let last = words
            .split_whitespace()
            .rev()
            .find(|word| !word.contains('…'))
            .unwrap_or_default();
        if !shown.contains(last) {
            missing.push(format!(
                "{}: the line {:?} opens to {:?}, without {last:?}",
                fixture.name,
                closed[0],
                &open[1..open
                    .iter()
                    .rposition(|row| !row.is_empty())
                    .map_or(1, |at| at + 1)]
            ));
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
}

/// The marker counts the agent's output that comes above a note that
/// waits at the end.
#[test]
fn the_marker_counts_output_above_a_waiting_note() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    let mut note = item(21, Kind::User, "Also check the docs");
    note.pending = true;
    note.delivery = Some(Delivery::Note);
    t.apply(Update::Item(note));
    screen(&mut t, &filter, 40, 8);
    t.scroll(-6);
    let up = screen(&mut t, &filter, 40, 8);
    assert!(!t.following());
    for id in 22..=26 {
        t.apply(Update::Item(item(id, Kind::Text, &format!("text {id}"))));
    }
    let after = screen(&mut t, &filter, 40, 8);
    assert_eq!(after[..7], up[..7]);
    assert!(after[7].contains("new line"), "{after:?}");
}

/// In Quiet, the marker still counts what came after a thought the
/// reader stopped at went into the row above.
#[test]
fn the_marker_counts_on_when_a_thought_goes_into_its_row() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Quiet);
    let mut user = item(1, Kind::User, "Go");
    user.turn = Some(1);
    t.apply(Update::Item(user));
    for id in 2..=30 {
        let mut text = item(id, Kind::Text, &format!("text {id}"));
        text.turn = Some(1);
        t.apply(Update::Item(text));
    }
    t.apply(Update::Item(call(
        31,
        ActKind::Read,
        "src/a.rs",
        "read src/a.rs",
    )));
    let mut thought = item(32, Kind::Thinking, "Now the other file.");
    thought.turn = Some(1);
    t.apply(Update::Item(thought));
    screen(&mut t, &filter, 40, 10);
    t.scroll(-6);
    let up = screen(&mut t, &filter, 40, 10);
    assert!(!t.following());
    // The next read joins the row, and the thought goes inside it.
    t.apply(Update::Item(call(
        33,
        ActKind::Read,
        "src/b.rs",
        "read src/b.rs",
    )));
    let tucked = screen(&mut t, &filter, 40, 10);
    assert_eq!(tucked[..9], up[..9]);
    // A command, a row of its own, one more line below the screen.
    t.apply(Update::Item(call(34, ActKind::Command, "ls", "$ ls")));
    let more = screen(&mut t, &filter, 40, 10);
    assert_eq!(more[..9], up[..9]);
    assert!(more[9].contains("new line"), "{:?}", more[9]);
}

/// What the last block grew by after following stopped still counts once
/// the width changes.
#[test]
fn the_marker_keeps_what_the_last_block_grew_by_at_another_width() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    t.apply(Update::Item(item(21, Kind::Reply, "The reply starts.")));
    screen(&mut t, &filter, 40, 8);
    t.scroll(-6);
    screen(&mut t, &filter, 40, 8);
    assert!(!t.following());
    for n in 0..5 {
        t.apply(Update::Append {
            id: 21,
            text: format!("\n\nParagraph {n} of the reply."),
        });
    }
    let new = |rows: &[String]| {
        let words: Vec<&str> = rows[7].split_whitespace().collect();
        let at = words.iter().position(|word| *word == "new")?;
        words.get(at.checked_sub(1)?)?.parse::<usize>().ok()
    };
    let up = screen(&mut t, &filter, 40, 8);
    let count = new(&up);
    assert!(count.is_some_and(|count| count >= 10), "{up:?}");
    let wider = screen(&mut t, &filter, 50, 8);
    assert_eq!(new(&wider), count, "{wider:?}");
}

/// A worker's heading wraps again when its time takes another column.
#[test]
fn a_heading_wraps_again_as_its_time_grows() {
    let now = chrono::Utc::now().timestamp_millis();
    let _clock = crate::tui::clock::Held::at(now);
    let worker = WorkerSummary {
        // "r1 " + title + " · running · 9s" fills the 38 columns after the
        // margin exactly, so "10s" wraps.
        title: "t".repeat(38 - 3 - " · running · 9s".chars().count()),
        state: WorkerState::Running,
        started_at: Some(now - 9_400),
        running_since: Some(now - 9_400),
        ..WorkerSummary::new("r1")
    };
    let filter = Filter::Worker("r1".into(), View::Full);
    let mut t = Transcript::new();
    t.apply(Update::Worker(worker.clone()));
    t.apply(Update::Item(item(1, Kind::Text, "Its text").agent("r1")));
    let before = screen(&mut t, &filter, 40, 5);
    assert!(before[0].ends_with("9s"), "{before:?}");
    crate::tui::clock::HELD.set(Some(now + 700));
    let after = screen(&mut t, &filter, 40, 5);
    // What a transcript that starts now draws.
    let mut fresh = Transcript::new();
    fresh.apply(Update::Worker(worker));
    fresh.apply(Update::Item(item(1, Kind::Text, "Its text").agent("r1")));
    let expected = screen(&mut fresh, &filter, 40, 5);
    assert_eq!(after, expected);
}

/// Every block has a row the reader can be on, also one with nothing to
/// show (a message with no text, first, with no blank line before it).
#[test]
fn a_block_with_nothing_to_show_has_a_row() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    let theme = Theme::terminal();
    t.apply(Update::Item(item(1, Kind::Message, "")));
    t.apply(Update::Item(item(2, Kind::Text, "After it.")));
    screen(&mut t, &filter, 40, 6);
    let blocks = t.blocks(&filter, &theme, 40);
    assert_eq!(blocks.len(), 2);
    for block in &blocks {
        assert!(
            t.height(block, &theme, 40, false) > 0,
            "block {} has no row",
            block.key
        );
    }
}

/// A selection in a wrapped line keeps its words at another width.
#[test]
fn a_selection_keeps_its_words_at_another_width() {
    let mut t = Transcript::new();
    t.apply(Update::Item(item(
        1,
        Kind::Reply,
        "A long line that the screen wraps into two rows of text",
    )));
    let filter = Filter::Main(View::Full);
    let rows = screen(&mut t, &filter, 30, 4);
    assert_eq!(rows[0], "  A long line that the screen");
    assert_eq!(rows[1], "  wraps into two rows of text");
    // "wraps", on the second row.
    let (from, to) = (t.point_at(2, 1).unwrap(), t.point_at(6, 1).unwrap());
    t.select(from, to, &filter);
    assert_eq!(
        t.selected_text(&filter, &Theme::terminal()).as_deref(),
        Some("wraps")
    );
    let narrow = screen(&mut t, &filter, 26, 4);
    let copied = t.selected_text(&filter, &Theme::terminal());
    assert_eq!(copied.as_deref(), Some("wraps"), "{narrow:?}");
}

/// A closed thought that leaves some out ends with "…", also where its
/// first line fills the row.
#[test]
fn a_closed_thought_that_fills_its_row_ends_with_an_ellipsis() {
    let first = "Thinking about the first line here";
    for width in 34..42 {
        let mut t = Transcript::new();
        t.apply(Update::Item(item(
            1,
            Kind::Thinking,
            &format!("{first}\nAnd more."),
        )));
        let rows = screen(&mut t, &Filter::Main(View::Full), width, 3);
        assert!(rows[0].ends_with('…'), "{width}: {rows:?}");
    }
}

/// A frame with nothing on screen changing reads no thought's text, so
/// it takes as long with thoughts of 2 KB as with thoughts of a line.
#[test]
fn a_frame_reads_a_thoughts_text_only_when_it_changes() {
    let filter = Filter::Main(View::Full);
    let theme = Theme::terminal();
    let time = |text: &str| {
        let mut t = Transcript::new();
        for id in 1..=KEPT as u64 {
            t.apply(Update::Item(item(id, Kind::Thinking, text)));
        }
        screen(&mut t, &filter, 100, 40);
        // (The quickest of several, as the machine does other work.)
        (0..10)
            .map(|_| {
                let start = Instant::now();
                let _ = t.blocks(&filter, &theme, 100);
                start.elapsed()
            })
            .min()
            .unwrap_or_default()
    };
    let short = time("A short thought.");
    let long = time(&"A thought that goes on for a while, as they do. ".repeat(42));
    assert!(long < short * 3, "{short:?} against {long:?}");
}

/// A click (no drag) at `x`, `y`, as the app makes it of a press and a
/// release.
fn click(t: &mut Transcript, x: u16, y: u16, filter: &Filter) {
    let theme = Theme::terminal();
    t.hold();
    t.release(Release::Click);
    if let Some(key) = t.drawn.key_at(x, y) {
        if t.is_counter(key) {
            t.toggle_count(key, y);
        } else if let Some(fold) = t.fold_at(x, y, filter, &theme) {
            t.toggle(fold.item, y, filter, &theme);
        }
    }
}

/// A reader who follows opens a fold near the end, taller than the screen,
/// and its line goes up to the top row. Closed again, the screen is as it
/// was and the reader still follows.
#[test]
fn a_fold_opened_and_closed_at_the_end_follows_on() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    let lines: Vec<String> = (1..=30).map(|n| format!("Thought line {n}.")).collect();
    t.apply(Update::Item(item(21, Kind::Thinking, &lines.join("\n"))));
    t.apply(Update::Item(item(22, Kind::Text, "Done.")));
    let before = screen(&mut t, &filter, 40, 12);
    assert!(t.following());
    let row = before
        .iter()
        .position(|row| row.contains("Thought line 1."))
        .unwrap() as u16;
    click(&mut t, 4, row, &filter);
    let open = screen(&mut t, &filter, 40, 12);
    assert!(open[0].contains("Thought line 1."), "{open:?}");
    assert!(!t.following(), "it opened past the end of the screen");
    click(&mut t, 4, 0, &filter);
    let closed = screen(&mut t, &filter, 40, 12);
    assert_eq!(closed, before);
    // What comes next shows.
    t.apply(Update::Item(item(23, Kind::Text, "And more.")));
    t.apply(Update::Item(item(24, Kind::Text, "And the last.")));
    let after = screen(&mut t, &filter, 40, 12);
    assert!(
        after.iter().any(|row| row.contains("And the last.")),
        "{after:?}"
    );
}

/// A transcript of 20 lines with a thought of 30 at its end, which a
/// follower opens on a screen of 12 rows, so it caps the view at its line,
/// and the notices that come below it.
fn capped_by_a_thought(filter: &Filter) -> Transcript {
    let mut t = Transcript::new();
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    let lines: Vec<String> = (1..=30).map(|n| format!("Thought line {n}.")).collect();
    t.apply(Update::Item(item(21, Kind::Thinking, &lines.join("\n"))));
    t.apply(Update::Item(item(22, Kind::Text, "Done.")));
    let before = screen(&mut t, filter, 40, 12);
    assert!(t.following());
    let row = before
        .iter()
        .position(|row| row.contains("Thought line 1."))
        .unwrap() as u16;
    click(&mut t, 4, row, filter);
    let open = screen(&mut t, filter, 40, 12);
    assert!(open[0].contains("Thought line 1."), "{open:?}");
    assert!(!t.following() && !t.reading(), "{open:?}");
    for id in 23..=45 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("notice {id}"))));
    }
    screen(&mut t, filter, 40, 12);
    t
}

/// A follower whose fold took the end off the screen follows once the
/// feed lets go of the fold.
#[test]
fn a_follower_capped_by_a_fold_the_feed_lets_go_of_follows() {
    let filter = Filter::Main(View::Full);
    let mut t = capped_by_a_thought(&filter);
    t.apply(Update::Remove { id: 21 });
    let after = screen(&mut t, &filter, 40, 12);
    assert!(t.following(), "{after:?}");
    assert!(after[10].contains("notice 45"), "{after:?}");
}

/// A follower whose fold took the end off the screen goes through the
/// other views and back, where the fold stands open at the top, and
/// closes it. The view follows at the end.
#[test]
fn a_follower_closes_its_fold_after_the_views_and_follows() {
    let full = Filter::Main(View::Full);
    let mut t = capped_by_a_thought(&full);
    for view in [View::Quiet, View::Messages, View::Full] {
        screen(&mut t, &Filter::Main(view), 40, 12);
    }
    let back = screen(&mut t, &full, 40, 12);
    assert!(back[0].contains("Thought line 1."), "{back:?}");
    click(&mut t, 4, 0, &full);
    let closed = screen(&mut t, &full, 40, 12);
    assert!(t.following(), "{closed:?}");
    assert!(closed[10].contains("notice 45"), "{closed:?}");
}

/// A follower opens a read at the end whose lines take the end off the
/// screen, notices come below it, and the feed lets go of the call. The
/// view follows at the end.
#[test]
fn a_follower_capped_by_a_call_the_feed_lets_go_of_follows() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    t.apply(Update::Item(call(
        21,
        ActKind::Read,
        "src/a.rs",
        "read src/a.rs",
    )));
    let lines: Vec<String> = (1..=14).map(|n| format!("{n}\tline {n}")).collect();
    let mut result = item(22, Kind::Result, &lines.join("\n"));
    result.content = Some(ContentKind::Lines);
    result.call = Some(21);
    result.turn = Some(1);
    t.apply(Update::Item(result));
    let closed = screen(&mut t, &filter, 40, 10);
    let header = closed
        .iter()
        .position(|row| row.contains("read src/a.rs"))
        .unwrap() as u16;
    click(&mut t, 4, header, &filter);
    let open = screen(&mut t, &filter, 40, 10);
    assert!(open[0].contains("read src/a.rs"), "{open:?}");
    assert!(!t.following() && !t.reading(), "{open:?}");
    for id in 23..=45 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("notice {id}"))));
    }
    screen(&mut t, &filter, 40, 10);
    t.apply(Update::Remove { id: 22 });
    t.apply(Update::Remove { id: 21 });
    let after = screen(&mut t, &filter, 40, 10);
    assert!(t.following(), "{after:?}");
    assert!(after[8].contains("notice 45"), "{after:?}");
}

/// A follower's drag that selects text while a line comes, then lets go,
/// and more lines come. The view reads, so the selected text stays where
/// it is, and the marker counts what came.
#[test]
fn a_followers_drag_that_let_a_line_come_reads() {
    for view in [View::Full, View::Quiet] {
        let filter = Filter::Main(view);
        let mut t = Transcript::new();
        for id in 1..=20 {
            t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
        }
        let before = screen(&mut t, &filter, 40, 8);
        assert!(t.following());
        // (As the app makes a drag of a press, a move, and a release.)
        t.hold();
        let (from, to) = (t.point_at(2, 2).unwrap(), t.point_at(8, 2).unwrap());
        t.select(from, to, &filter);
        t.apply(Update::Item(item(21, Kind::Reply, "line 21")));
        let held = screen(&mut t, &filter, 40, 8);
        t.release(Release::Drag);
        let released = screen(&mut t, &filter, 40, 8);
        t.apply(Update::Item(item(22, Kind::Reply, "line 22")));
        let later = screen(&mut t, &filter, 40, 8);
        assert!(
            t.reading(),
            "{view:?}: {before:?}, {held:?}, {released:?}, {later:?}"
        );
        assert_eq!(released[..6], held[..6], "{view:?}");
        assert_eq!(later[..6], held[..6], "{view:?}");
        assert!(later[7].contains("new lines"), "{view:?}: {later:?}");
    }
}

/// A follower opens a short thought, which fits, and closes it while
/// replies come before the next frame. That frame follows at the end.
#[test]
fn a_short_fold_closed_while_output_comes_follows() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    t.apply(Update::Item(item(
        21,
        Kind::Thinking,
        "A short thought.\nWith a second line.\nAnd a third.",
    )));
    t.apply(Update::Item(item(22, Kind::Reply, "Done.")));
    let before = screen(&mut t, &filter, 40, 12);
    let row = before
        .iter()
        .position(|row| row.contains("A short thought."))
        .unwrap() as u16;
    click(&mut t, 4, row, &filter);
    let open = screen(&mut t, &filter, 40, 12);
    assert!(
        open.iter().any(|row| row.contains("And a third.")) && t.following(),
        "{open:?}"
    );
    let row = open
        .iter()
        .position(|row| row.contains("A short thought."))
        .unwrap() as u16;
    click(&mut t, 4, row, &filter);
    for id in 23..=40 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("notice {id}"))));
    }
    let closed = screen(&mut t, &filter, 40, 12);
    assert!(t.following(), "{closed:?}");
    assert!(closed[10].contains("notice 40"), "{closed:?}");
}

/// A follower's screen has no rows for a while, as output comes, and then
/// has some again. Its first frame with rows follows at the end.
#[test]
fn a_followers_first_frame_after_no_rows_follows() {
    for view in [View::Full, View::Quiet, View::Messages] {
        let filter = Filter::Main(view);
        let mut t = Transcript::new();
        for id in 1..=20 {
            t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
        }
        screen(&mut t, &filter, 40, 8);
        assert!(t.following());
        screen(&mut t, &filter, 40, 0);
        for id in 21..=30 {
            t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
        }
        screen(&mut t, &filter, 40, 0);
        let back = screen(&mut t, &filter, 40, 8);
        assert!(t.following(), "{view:?}: {back:?}");
        assert!(back[6].contains("line 30"), "{view:?}: {back:?}");
    }
}

/// A follower's screen has no rows, a long reply comes, and a scroll up
/// moves nothing there. The first frame with rows follows at the end.
#[test]
fn a_scroll_with_no_rows_leaves_a_follower_following() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    screen(&mut t, &filter, 40, 8);
    screen(&mut t, &filter, 40, 0);
    t.apply(Update::Item(item(21, Kind::Reply, &"x".repeat(2000))));
    t.scroll(-3);
    screen(&mut t, &filter, 40, 0);
    assert!(!t.reading() && t.following());
    let again = screen(&mut t, &filter, 40, 8);
    assert!(t.following() && t.drawn.marker.is_none(), "{again:?}");
}

/// A follower opens a content's door, whose lines then take the end off
/// the screen, and replies come. The screen gets wide enough for the
/// content to show whole with no door, and the view follows at the end.
#[test]
fn a_follower_capped_by_a_door_that_goes_at_another_width_follows() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    let text = (1..=10)
        .map(|n| format!("Word {n} {}", "result ".repeat(15)))
        .collect::<Vec<_>>()
        .join("\n");
    let mut result = item(21, Kind::Result, &text);
    result.content = Some(ContentKind::Plain);
    t.apply(Update::Item(result));
    let before = screen(&mut t, &filter, 28, 10);
    let row = before
        .iter()
        .position(|line| line.contains("more lines"))
        .unwrap_or_else(|| panic!("no door: {before:?}")) as u16;
    click(&mut t, 4, row, &filter);
    for id in 22..=45 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    let open = screen(&mut t, &filter, 28, 10);
    assert!(
        matches!(t.capped, Some(Capped::Door(_))) && !t.following(),
        "{open:?}"
    );
    let wide = screen(&mut t, &filter, 145, 10);
    assert!(!t.folds_in(t.item(21).unwrap(), &filter));
    assert!(t.following() && t.drawn.marker.is_none(), "{wide:?}");
}

/// A follower opens a long thought, which caps the view, and replies
/// come. The screen gets wide enough for the thought to fit its line, so
/// nothing folds it, here or after Messages, also where it just fits, and
/// the view follows at the end.
#[test]
fn a_follower_capped_by_a_thought_that_fits_at_another_width_follows() {
    let thought = "Long thought. ".repeat(15);
    let fits = u16::try_from(thought.trim_end().len() + 2).unwrap();
    for (away, width) in [(false, 245), (true, 245), (true, fits)] {
        let mut t = Transcript::new();
        let filter = Filter::Main(View::Full);
        for id in 1..=20 {
            t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
        }
        t.apply(Update::Item(item(21, Kind::Thinking, &thought)));
        t.apply(Update::Item(item(22, Kind::Reply, "Done.")));
        let before = screen(&mut t, &filter, 28, 7);
        let row = before
            .iter()
            .position(|line| line.contains("Long thought"))
            .unwrap() as u16;
        click(&mut t, 4, row, &filter);
        let open = screen(&mut t, &filter, 28, 7);
        assert!(t.capped.is_some() && !t.following(), "{open:?}");
        for id in 23..=45 {
            t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
        }
        screen(&mut t, &filter, 28, 7);
        if away {
            let messages = Filter::Main(View::Messages);
            screen(&mut t, &messages, 28, 7);
            screen(&mut t, &messages, width, 7);
        }
        let wide = screen(&mut t, &filter, width, 7);
        assert!(!t.folds_in(t.item(21).unwrap(), &filter), "{width}");
        assert!(
            t.following() && t.drawn.marker.is_none(),
            "away {away}, {width}: {wide:?}"
        );
    }
}

/// A follower capped by a long thought in Full goes to Messages, where the
/// thought's own view keeps the cap, while a read runs. The screen's lines
/// and its live line are the same from one frame to the next.
#[test]
fn a_cap_kept_from_another_view_leaves_this_views_lines_as_they_are() {
    let _frozen = crate::tui::inventory_tests::Frozen::new();
    let mut t = Transcript::new();
    let full = Filter::Main(View::Full);
    let messages = Filter::Main(View::Messages);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    let mut thought = item(21, Kind::Thinking, &"Long thought.\n".repeat(20));
    thought.turn = Some(1);
    t.apply(Update::Item(thought));
    t.apply(Update::Item(item(22, Kind::Reply, "Done.")));
    let before = screen(&mut t, &full, 40, 8);
    let row = before
        .iter()
        .position(|line| line.contains("Long thought"))
        .unwrap() as u16;
    click(&mut t, 4, row, &full);
    screen(&mut t, &full, 40, 8);
    assert!(t.capped.is_some());
    for id in 23..=42 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("work {id}"))));
    }
    screen(&mut t, &full, 40, 8);
    screen(&mut t, &messages, 40, 8);
    assert!(matches!(t.capped, Some(Capped::Block { .. })));
    t.working = Some(0);
    let mut read = call(43, ActKind::Read, "src/example.rs", "read src/example.rs");
    read.status = Some(CallStatus::Running);
    t.apply(Update::Item(read));
    screen(&mut t, &messages, 40, 8);
    let first = screen(&mut t, &messages, 40, 80);
    let second = screen(&mut t, &messages, 40, 80);
    assert_eq!(first, second);
}

/// A follower shows a question's cut answer whole, which caps the view,
/// and replies come. The screen gets wide enough for the answer to fit,
/// so nothing cuts it again, and the view follows at the end.
#[test]
fn a_follower_capped_by_an_answer_that_fits_at_another_width_follows() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    let mut card = item(21, Kind::Question, "Questions");
    let mut questions = crate::tui::app::tests::asking().questions;
    questions[0].state = crate::questions::QuestionState::Answered {
        answer: "Some words. ".repeat(17),
    };
    card.questions = Some(questions);
    t.apply(Update::Item(card));
    let before = screen(&mut t, &filter, 32, 10);
    let row = before
        .iter()
        .position(|line| line.contains("Some words"))
        .unwrap() as u16;
    let hit = t.question_at(9, row, &filter, &Theme::terminal()).unwrap();
    assert!(hit.cut);
    t.toggle_whole(&hit);
    let open = screen(&mut t, &filter, 32, 10);
    assert!(t.capped.is_some() && !t.following(), "{open:?}");
    for id in 22..=45 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    screen(&mut t, &filter, 32, 10);
    let wide = screen(&mut t, &filter, 245, 10);
    assert!(t.following() && t.drawn.marker.is_none(), "{wide:?}");
}

/// A follower goes to a worker's view, the main agent's output comes, and
/// they come back. The main view follows at its end.
#[test]
fn a_follower_back_from_a_workers_view_follows() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Quiet);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    screen(&mut t, &filter, 40, 8);
    assert!(t.following());
    t.leave_main();
    for id in 21..=30 {
        t.apply(Update::Item(item(id, Kind::Reply, &format!("line {id}"))));
    }
    t.back_to_main();
    let back = screen(&mut t, &filter, 40, 8);
    assert!(t.following(), "{back:?}");
    assert!(back.iter().any(|row| row.contains("line 30")), "{back:?}");
}

/// A fold the keyboard opens while the reader follows keeps its line
/// in sight.
#[test]
fn a_fold_opened_by_the_keyboard_stays_in_sight() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    let theme = Theme::terminal();
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    t.apply(Update::Item(call(
        21,
        ActKind::Read,
        "src/a.rs",
        "read src/a.rs",
    )));
    let lines: Vec<String> = (1..=14).map(|n| format!("{n}\tline {n}")).collect();
    let mut result = item(22, Kind::Result, &lines.join("\n"));
    result.content = Some(ContentKind::Lines);
    result.call = Some(21);
    result.turn = Some(1);
    t.apply(Update::Item(result));
    let closed = screen(&mut t, &filter, 40, 10);
    assert!(closed[9].contains("read src/a.rs"), "{closed:?}");
    assert!(t.following());
    // The keyboard goes to the call's line and opens it.
    assert!(t.move_focus(0, &filter, &theme));
    assert_eq!(t.focus, Some(Target::Block(21)));
    screen(&mut t, &filter, 40, 10);
    t.open_focus(Some(true), &filter, &theme);
    let open = screen(&mut t, &filter, 40, 10);
    assert!(
        open.iter().any(|row| row.contains("read src/a.rs")),
        "the focused line left the screen: {open:?}"
    );
}

/// A reader who follows, opens a fold near the end with the keyboard and
/// closes it again sees the screen as it was and still follows, as with
/// the mouse. Open, the fold's line is on the top row.
#[test]
fn a_fold_opened_and_closed_by_the_keyboard_follows_on() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    let theme = Theme::terminal();
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    let lines: Vec<String> = (1..=30).map(|n| format!("Thought line {n}.")).collect();
    t.apply(Update::Item(item(21, Kind::Thinking, &lines.join("\n"))));
    t.apply(Update::Item(item(22, Kind::Text, "Done.")));
    let before = screen(&mut t, &filter, 40, 12);
    assert!(t.following());
    t.focus = Some(Target::Block(21));
    t.open_focus(Some(true), &filter, &theme);
    let open = screen(&mut t, &filter, 40, 12);
    assert!(open[0].contains("Thought line 1."), "{open:?}");
    assert!(!t.following(), "it opened past the end of the screen");
    t.open_focus(Some(false), &filter, &theme);
    let closed = screen(&mut t, &filter, 40, 12);
    assert_eq!(closed, before);
    assert!(t.following());
    // What comes next shows.
    for id in 23..=40 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("more {id}"))));
    }
    let after = screen(&mut t, &filter, 40, 12);
    assert!(after.iter().any(|row| row.contains("more 40")), "{after:?}");
}

/// Scrolled up a row into the blank rows below the end, the reader sees
/// output fill them, with no marker while the end shows. Once output passes
/// the bottom row, "↓ N new lines" shows and counts the new rows below the
/// last row, the ones the reader hasn't seen.
#[test]
fn the_marker_shows_once_output_passes_the_bottom_row() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    t.apply(Update::Item(item(21, Kind::Output, "a\nb\nc\nd")));
    screen(&mut t, &filter, 40, 10);
    // A row up, and the last output gets three lines shorter, and two blank
    // rows stand below it.
    t.scroll(-1);
    screen(&mut t, &filter, 40, 10);
    t.apply(Update::Change(item(21, Kind::Output, "a")));
    let rows = screen(&mut t, &filter, 40, 10);
    assert!(!t.following());
    assert_eq!(t.gap(), 2, "{rows:?}");
    assert!(t.drawn.marker.is_none(), "{rows:?}");
    // Two lines fill the end's blank row and a blank row, and the end's
    // blank row stands below them.
    for id in 22..=23 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("more {id}"))));
    }
    let rows = screen(&mut t, &filter, 40, 10);
    assert!(rows[8].contains("more 23"), "{rows:?}");
    assert_eq!(rows[9], "", "{rows:?}");
    assert!(t.drawn.marker.is_none(), "{rows:?}");
    // Two more pass the bottom row, and the rows stay. (The end's blank
    // row is no new line.)
    for id in 24..=25 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("more {id}"))));
    }
    let rows = screen(&mut t, &filter, 40, 10);
    assert!(rows[8].contains("more 23"), "{rows:?}");
    assert!(rows[9].contains("more 24"), "{rows:?}");
    assert_eq!(new_lines(&rows), Some(1), "{rows:?}");
    // A row down shows the other, and only the blank row is below.
    t.scroll(1);
    let rows = screen(&mut t, &filter, 40, 10);
    assert!(rows[9].contains("more 25"), "{rows:?}");
    assert!(t.drawn.marker.is_none(), "{rows:?}");
}

/// The count of new lines the marker says on the last of `rows`, if it
/// shows.
fn new_lines(rows: &[String]) -> Option<usize> {
    let last = rows.last()?;
    let at = last.find('↓')?;
    last[at..].split_whitespace().nth(1)?.parse().ok()
}

/// While the reader reads, lines that grow the last block below the screen
/// and the rows of a block that comes after it count as new, and the blank
/// row under the end doesn't.
#[test]
fn the_marker_counts_new_lines_but_not_the_ends_blank_row() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    t.apply(Update::Item(item(21, Kind::Text, "First.")));
    screen(&mut t, &filter, 40, 10);
    t.scroll(-3);
    screen(&mut t, &filter, 40, 10);
    assert!(!t.following());
    // The text grows by a blank line and a paragraph.
    t.apply(Update::Append {
        id: 21,
        text: "\n\nSecond.".into(),
    });
    let rows = screen(&mut t, &filter, 40, 10);
    assert_eq!(new_lines(&rows), Some(2), "{rows:?}");
    // Text after it, a blank row and its line.
    t.apply(Update::Item(item(22, Kind::Text, "Third.")));
    let rows = screen(&mut t, &filter, 40, 10);
    assert_eq!(new_lines(&rows), Some(4), "{rows:?}");
}

/// A Quiet row of one command whose line cut its words opens to the command
/// once. Where the command has a detail, that's the whole command, so the
/// call as written doesn't show besides.
#[test]
fn a_cut_command_opens_to_its_command_once() {
    let filter = Filter::Main(View::Quiet);
    let theme = Theme::terminal();
    let mut twice = Vec::new();
    let mut seen = 0;
    for fixture in crate::remote::quiet::fixtures() {
        if fixture.act.kind != ActKind::Command || fixture.act.detail.is_empty() {
            continue;
        }
        let mut t = Transcript::new();
        let mut call = item(1, Kind::Call, fixture.full);
        call.turn = Some(1);
        call.status = Some(fixture.status);
        call.outcome = Some(fixture.outcome.to_string()).filter(|outcome| !outcome.is_empty());
        call.act = Some(fixture.act.clone());
        call.detail = fixture.full_detail.map(str::to_string);
        t.apply(Update::Item(call));
        let width = 30;
        let closed = screen(&mut t, &filter, width, 30);
        if !closed[0].contains('…') {
            continue;
        }
        seen += 1;
        t.toggle(1, 0, &filter, &theme);
        let open = screen(&mut t, &filter, width, 30);
        let shown: String = open[1..]
            .iter()
            .flat_map(|row| row.chars())
            .filter(|c| !c.is_whitespace() && *c != '│')
            .collect();
        let command: String = fixture
            .act
            .detail
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(shown.contains(&command), "{}: {open:#?}", fixture.name);
        if shown.matches(&command).count() > 1 || shown.contains(&fixture.full.replace(' ', "")) {
            twice.push(format!("{}: {open:#?}", fixture.name));
        }
    }
    assert!(seen > 0, "no command's line was cut");
    assert!(twice.is_empty(), "{twice:#?}");
}

/// A keyboard move while the transcript has no rows to show leaves its line
/// on screen when the rows come back.
#[test]
fn a_keyboard_move_with_no_rows_shows_its_line_when_they_come_back() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    let theme = Theme::terminal();
    for id in 1..=20 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    let lines: Vec<String> = (1..=3).map(|n| format!("Thought line {n}.")).collect();
    t.apply(Update::Item(item(21, Kind::Thinking, &lines.join("\n"))));
    for id in 22..=60 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("after {id}"))));
    }
    screen(&mut t, &filter, 40, 10);
    screen(&mut t, &filter, 40, 0);
    assert!(t.move_focus(0, &filter, &theme));
    assert_eq!(t.focus, Some(Target::Block(21)));
    screen(&mut t, &filter, 40, 0);
    let rows = screen(&mut t, &filter, 40, 10);
    assert!(
        rows.iter().any(|row| row.contains("Thought line 1.")),
        "{rows:?}"
    );
}

/// A reply's code, three lines of which two are indented.
fn with_code() -> (Transcript, Vec<String>) {
    let mut t = Transcript::new();
    t.apply(Update::Item(item(
        1,
        Kind::Reply,
        "Here:\n\n```\ndef f():\n    if x:\n        return 1\n```",
    )));
    let rows = screen(&mut t, &Filter::Main(View::Full), 40, 8);
    (t, rows)
}

/// A selection that starts at the left edge of an indented line of code
/// copies the line with its indentation.
#[test]
fn a_selection_from_the_margin_keeps_a_lines_indentation() {
    let (mut t, rows) = with_code();
    let filter = Filter::Main(View::Full);
    let row = rows
        .iter()
        .position(|row| row.ends_with("if x:"))
        .unwrap_or_else(|| panic!("{rows:?}")) as u16;
    let (from, to) = (
        t.point_at(0, row).unwrap(),
        t.point_at(39, row + 1).unwrap(),
    );
    t.select(from, to, &filter);
    assert_eq!(
        t.selected_text(&filter, &Theme::terminal()).as_deref(),
        Some("    if x:\n        return 1"),
        "{rows:?}"
    );
}

/// A triple click on an indented line of code copies it with its
/// indentation.
#[test]
fn a_triple_click_keeps_a_lines_indentation() {
    let (mut t, rows) = with_code();
    let filter = Filter::Main(View::Full);
    let theme = Theme::terminal();
    let row = rows
        .iter()
        .position(|row| row.ends_with("return 1"))
        .unwrap_or_else(|| panic!("{rows:?}")) as u16;
    let column = rows[row as usize].find("return").unwrap() as u16;
    let point = t.point_at(column, row).unwrap();
    let (from, to) = t.line_at(point, &filter, &theme).unwrap();
    t.select(from, to, &filter);
    assert_eq!(
        t.selected_text(&filter, &theme).as_deref(),
        Some("        return 1"),
        "{rows:?}"
    );
}

/// The first wheel step up while a reply streams moves the rows the
/// reader saw by the whole step.
#[test]
fn the_first_step_up_is_whole_while_text_streams() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=30 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    // (The output has a blank row under it at the end.)
    let before = screen(&mut t, &filter, 40, 10);
    assert_eq!(before[0], "  line 22");
    // Two lines come in the frame the wheel turns in.
    t.apply(Update::Item(item(31, Kind::Output, "line 31")));
    t.apply(Update::Item(item(32, Kind::Output, "line 32")));
    t.scroll(-3);
    let after = screen(&mut t, &filter, 40, 10);
    assert_eq!(after[0], "  line 19", "{after:?}");
}

/// When the transcript's area gets a few rows back (the command menu
/// closes, the input box loses a line), the end is on the last row again.
#[test]
fn a_taller_area_brings_the_end_to_the_last_row() {
    let mut t = Transcript::new();
    let filter = Filter::Main(View::Full);
    for id in 1..=30 {
        t.apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    // (The output has a blank row under it at the end.)
    let before = screen(&mut t, &filter, 40, 10);
    assert_eq!(before[8..], ["  line 30", ""]);
    // The menu takes two rows, then gives them back.
    let menu = screen(&mut t, &filter, 40, 8);
    assert_eq!(menu[6..], ["  line 30", ""]);
    let after = screen(&mut t, &filter, 40, 10);
    assert_eq!(after, before, "the rows the menu took are blank");
}

/// On the whole screen, the command menu of a few rows opens over the
/// transcript's end and closes again, and the end is back on its row.
#[test]
fn the_menu_closing_leaves_no_blank_rows() {
    use crate::tui::app::{App, Info};
    use crate::tui::input::{Editor, History};
    use crate::tui::theme::{Catalog, Depth};
    use termelon::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = App::new(
        crate::remote::Snapshot::default(),
        Editor::new(History::load(None)),
        Info::default(),
        Catalog::load(None),
        Depth::Rgb,
    );
    for id in 1..=40 {
        app.transcript
            .apply(Update::Item(item(id, Kind::Output, &format!("line {id}"))));
    }
    let draw = |app: &mut App| {
        crate::tui::golden::rows(60, 24, |frame| crate::tui::screen::draw(frame, app))
    };
    let row_of = |rows: &[String]| rows.iter().position(|row| row.trim() == "line 40");
    let before = draw(&mut app);
    for c in "/mo".chars() {
        app.typed(c);
    }
    let menu = draw(&mut app);
    for _ in 0..3 {
        app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    let after = draw(&mut app);
    assert_ne!(
        row_of(&menu),
        row_of(&before),
        "the menu took rows: {menu:#?}"
    );
    assert_eq!(row_of(&after), row_of(&before), "{after:#?}");
}

// ----- a reader at random over sessions at random -----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, below: u64) -> u64 {
        self.next() % below
    }
}

/// What a frame showed, for the checks.
struct Frame {
    rows: Vec<String>,
    refs: Vec<Option<RowRef>>,
    following: bool,
    gap: u32,
    /// Each block's sig and whether it has a blank line before it, by key.
    sigs: HashMap<u64, (u64, bool)>,
    /// The blocks' keys, in order.
    keys: Vec<u64>,
    area: (u16, u16),
    /// The feed's place, for a dump.
    place: String,
    /// Each block's height, by key.
    heights: HashMap<u64, usize>,
}

fn frame(t: &mut Transcript, filter: &Filter, width: u16, height: u16) -> Frame {
    let rows = screen(t, filter, width, height);
    let refs = t.drawn.rows.clone();
    let following = t.following();
    let gap = t.view.placement().gap;
    let theme = Theme::terminal();
    let blocks = t.blocks(filter, &theme, width as usize);
    let sigs = blocks
        .iter()
        .map(|block| (block.key, (block.sig, block.gap)))
        .collect();
    let own = matches!(filter, Filter::Worker(..));
    let heights = blocks
        .iter()
        .map(|block| (block.key, t.height(block, &theme, width as usize, own)))
        .collect();
    let placed: Vec<String> = t
        .view
        .placement()
        .items
        .iter()
        .map(|placed| {
            format!(
                "{}@{}+{}",
                t.view.feed().key(placed.item).copied().unwrap_or(0),
                placed.y,
                placed.height
            )
        })
        .collect();
    let place = format!(
        "anchor {:?} outcome {:?} gap {} placed {}",
        t.view.feed().anchor(),
        t.view.placement().outcome,
        gap,
        placed.join(" ")
    );
    Frame {
        rows,
        refs,
        following,
        gap,
        sigs,
        keys: blocks.iter().map(|block| block.key).collect(),
        area: (width, height),
        place,
        heights,
    }
}

fn dump(name: &str, shown: &Frame) {
    eprintln!("--- {name}: following {} {}", shown.following, shown.place);
    let tail: Vec<String> = shown
        .keys
        .iter()
        .rev()
        .take(14)
        .rev()
        .map(|key| {
            if *key == WORKING_KEY {
                "W".to_string()
            } else if is_count(*key) {
                format!("c{}", key & !COUNT_KEY)
            } else {
                key.to_string()
            }
        })
        .collect();
    eprintln!("    last blocks {}", tail.join(" "));
    for (row, text) in shown.rows.iter().enumerate() {
        let at = shown.refs[row]
            .map(|at| format!("{}:{}", at.key, at.line))
            .unwrap_or_default();
        eprintln!("{row:>3} {at:>10} |{text}");
    }
}

/// The checks on one frame. Returns what's wrong.
fn check(t: &mut Transcript, filter: &Filter, shown: &Frame) -> Vec<String> {
    let mut wrong = Vec::new();
    let theme = Theme::terminal();
    let (width, height) = shown.area;
    let own = matches!(filter, Filter::Worker(..));
    let blocks = t.blocks(filter, &theme, width as usize);
    // The feed's heights are the blocks' heights now.
    let placed: Vec<(u64, i64, u32)> = t
        .view
        .placement()
        .items
        .iter()
        .filter_map(|placed| {
            t.view
                .feed()
                .key(placed.item)
                .map(|key| (*key, placed.y, placed.height))
        })
        .collect();
    for (key, y, placed_height) in placed {
        let Some(block) = blocks.iter().find(|block| block.key == key) else {
            wrong.push(format!("the feed placed {key}, which is no block"));
            continue;
        };
        let now = t.height(block, &theme, width as usize, own);
        if now != placed_height as usize {
            wrong.push(format!(
                "block {key} at row {y} was placed {placed_height} rows high and is {now}"
            ));
        }
    }
    // Each row shows the line it says it shows.
    for (row, at) in shown.refs.iter().enumerate() {
        let Some(at) = at else { continue };
        let Some(block) = blocks.iter().find(|block| block.key == at.key) else {
            wrong.push(format!("row {row} shows {}, which is no block", at.key));
            continue;
        };
        // (Their time goes on between the frame and the check.)
        if matches!(block.shown, Shown::Worker(_) | Shown::Heading(_)) || block.face.clock.is_some()
        {
            continue;
        }
        let lines = t.block_rows(block, &theme, width as usize, own);
        let Some(line) = lines.get(at.line) else {
            wrong.push(format!(
                "row {row} shows line {} of block {}, which has {}",
                at.line,
                at.key,
                lines.len()
            ));
            continue;
        };
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        // (The marker covers the end of the last row, and a spinner stands
        // in the markers' column of a line that moves.)
        let marker = row + 1 == height as usize && t.drawn.marker.is_some();
        let moves = t.drawn.moving.iter().any(|line| line.at.1 as usize == row);
        let from = if moves { 2 } else { 0 };
        let cut: String = termelon::text::graphemes(&text)
            .scan(0usize, |used, (c, w)| {
                *used += usize::from(w);
                (*used <= width as usize).then_some(c)
            })
            .skip(from)
            .collect();
        let drawn: String = shown.rows[row].chars().skip(from).collect();
        if !marker && drawn.trim_end() != cut.trim_end() {
            wrong.push(format!(
                "row {row} shows {drawn:?}, and line {} of block {} is {cut:?}",
                at.line, at.key
            ));
        }
    }
    // Following, the end is in sight.
    if shown.following && height > 0 && !t.view.feed().is_empty() && !t.end_in_sight() {
        wrong.push("following with the end out of sight".into());
    }
    // A follower that nothing holds or caps follows, with no marker.
    if t.choice == Choice::Follow
        && !t.hold
        && t.capped.is_none()
        && height > 0
        && !t.view.feed().is_empty()
        && (!shown.following || t.drawn.marker.is_some())
    {
        wrong.push("a follower nothing held or capped didn't follow".into());
    }
    wrong
}

/// What must hold between two frames with nothing done by the reader.
fn check_still(before: &Frame, after: &Frame) -> Vec<String> {
    let mut wrong = Vec::new();
    if before.area != after.area {
        return wrong;
    }
    let same = |key: u64| {
        before
            .sigs
            .get(&key)
            .is_some_and(|sig| after.sigs.get(&key) == Some(sig))
    };
    let find = |at: &RowRef| {
        after.refs.iter().position(|other| {
            other.is_some_and(|other| (other.key, other.line) == (at.key, at.line))
        })
    };
    let Some(top) = before.refs.iter().flatten().next().copied() else {
        return wrong;
    };
    let was = before
        .refs
        .iter()
        .position(|at| *at == Some(top))
        .unwrap_or(0);
    if !same(top.key) {
        return wrong;
    }
    if !before.following && !after.following && was == 0 {
        // The row at the top is where it was.
        if find(&top) != Some(0) {
            wrong.push(format!(
                "scrolled up, the top row (block {} line {}) went to {:?}",
                top.key,
                top.line,
                find(&top)
            ));
        }
    }
    if before.following && after.following {
        // The end stays on the last row, as every line comes down with an
        // end that gets shorter, unless the whole transcript shows from its
        // start.
        let at_start = after
            .refs
            .first()
            .copied()
            .flatten()
            .is_some_and(|at| after.keys.first() == Some(&at.key) && at.line == 0);
        if after.gap > 0 && !at_start {
            wrong.push(format!(
                "following, {} blank rows below the end, {} before",
                after.gap, before.gap
            ));
        }
    }
    wrong
}

/// A reader at random (the wheel, Home, End, clicks, the keyboard's focus,
/// drags, other views and a worker's, widths 16 to 119 and heights 0 to 33)
/// over sessions at random, a frame after every step. Each frame places
/// every block at the height it has now and shows on each row the line its
/// row table names, a reader who follows has the end in sight, the top row
/// of a reader who scrolled up and did nothing stays, one who follows has
/// the end on the last row, and a fold toggled
/// under the pointer keeps its line on its row. A block whose lines are
/// made from something its sig leaves out fails here.
///
/// `READER_SEEDS=n` runs n seeds (2), `READER_ONLY=seed,view` one run
/// (view 0 Full, 1 Quiet, 2 Messages), and `READER_DUMP=step` prints the
/// frames before and after that step.
#[test]
fn a_reader_at_random_sees_every_block_as_it_is() {
    use crate::remote::Received;
    use crate::testing::RandomSession;
    let theme = Theme::terminal();
    let mut all: Vec<String> = Vec::new();
    let number = |name: &str| -> Option<Vec<u64>> {
        let value = std::env::var(name).ok()?;
        Some(
            value
                .split(',')
                .filter_map(|part| part.parse().ok())
                .collect(),
        )
    };
    let seeds = number("READER_SEEDS")
        .and_then(|n| n.first().copied())
        .unwrap_or(2);
    let only = number("READER_ONLY");
    let dump_at = number("READER_DUMP").unwrap_or_default();
    for seed in 0..seeds {
        for (index, view) in View::ALL.into_iter().enumerate() {
            if only
                .as_ref()
                .is_some_and(|only| only[..] != [seed, index as u64])
            {
                continue;
            }
            let mut session = RandomSession::new(seed);
            let feed = session.feed().clone();
            let (start, mut updates) = feed.follow();
            let mut t = Transcript::new();
            t.reset(start);
            let mut rng = Rng(seed * 7919 + index as u64 + 1);
            let (mut width, mut height) = (72u16, 20u16);
            let mut filter = Filter::Main(view);
            let mut last = frame(&mut t, &filter, width, height);
            for step in 0..500u64 {
                let did = session.step();
                let mut took = Vec::new();
                while let Some(received) = updates.try_next() {
                    match received {
                        Received::Update(update) => {
                            took.push(match &update {
                                Update::Item(item) => format!("item {} {:?}", item.id, item.kind),
                                Update::Append { id, .. } => format!("append {id}"),
                                Update::Change(item) => {
                                    format!("change {} {:?}", item.id, item.kind)
                                }
                                Update::Remove { id } => format!("remove {id}"),
                                Update::Truncate { from } => format!("truncate {from}"),
                                _ => String::new(),
                            });
                            t.apply(update);
                        }
                        Received::Reset(snapshot) => t.reset(snapshot),
                    }
                }
                t.working = feed.subscribe().0.activity.working.then_some(0);
                let mut acted = true;
                let mut pinned = None;
                let what = match rng.below(40) {
                    0 | 1 => {
                        t.scroll(-(rng.below(30) as i64 + 1));
                        "scroll up"
                    }
                    2 => {
                        t.scroll(rng.below(30) as i64 + 1);
                        "scroll down"
                    }
                    3 => {
                        t.top();
                        "top"
                    }
                    4 => {
                        t.follow();
                        "follow"
                    }
                    5 => {
                        width = 16 + rng.below(104) as u16;
                        "width"
                    }
                    6 => {
                        height = rng.below(34) as u16;
                        "height"
                    }
                    7..=10 => {
                        // A click, as the app makes it.
                        let (x, y) = (
                            rng.below(width as u64) as u16,
                            rng.below(height.max(1) as u64) as u16,
                        );
                        t.hold();
                        if rng.below(3) == 0 {
                            last = frame(&mut t, &filter, width, height);
                            all.extend(check(&mut t, &filter, &last).into_iter().map(|wrong| {
                                format!("seed {seed} {view:?} step {step} held: {wrong}")
                            }));
                        }
                        t.release(Release::Click);
                        if let Some(key) = t.drawn.key_at(x, y) {
                            if t.is_counter(key) {
                                t.toggle_count(key, y);
                            } else if let Some(fold) = t.fold_at(x, y, &filter, &theme) {
                                t.toggle(fold.item, y, &filter, &theme);
                            }
                        }
                        pinned = t.acted.pin;
                        "click"
                    }
                    11 => {
                        t.move_focus(-((rng.below(3)) as isize), &filter, &theme);
                        "focus"
                    }
                    12 => {
                        t.open_focus(None, &filter, &theme);
                        "open focus"
                    }
                    13 => {
                        filter = match &filter {
                            Filter::Main(view) => Filter::Main(view.next()),
                            Filter::Worker(id, view) => Filter::Worker(id.clone(), view.next()),
                        };
                        "view"
                    }
                    14 => {
                        filter = match (&filter, t.workers().first()) {
                            (Filter::Main(view), Some(worker)) => {
                                Filter::Worker(worker.id.clone(), *view)
                            }
                            (Filter::Worker(_, view), _) => Filter::Main(*view),
                            (filter, None) => filter.clone(),
                        };
                        t.follow();
                        "watch"
                    }
                    15 => {
                        t.hold();
                        "hold"
                    }
                    16 => {
                        t.release(if rng.below(2) == 0 {
                            Release::Click
                        } else {
                            Release::Drag
                        });
                        "release"
                    }
                    17 => {
                        let a = t.point_at(
                            rng.below(width as u64) as u16,
                            rng.below(height.max(1) as u64) as u16,
                        );
                        let b = t.point_at(
                            rng.below(width as u64) as u16,
                            rng.below(height.max(1) as u64) as u16,
                        );
                        if let (Some(a), Some(b)) = (a, b) {
                            t.select(a, b, &filter);
                        }
                        let _ = t.selected_text(&filter, &theme);
                        "select"
                    }
                    _ => {
                        acted = false;
                        "nothing"
                    }
                };
                let shown = frame(&mut t, &filter, width, height);
                let mut wrong = check(&mut t, &filter, &shown);
                if !acted && !t.hold {
                    wrong.extend(check_still(&last, &shown));
                }
                // A fold toggled under the pointer keeps its line on its row,
                // unless the reader follows and it closed, or the
                // transcript's start is on the top row, which stops it short
                // or, following a transcript that fits, shows it from there.
                // (A block whose blank row above it went, as the block above
                // it closed, has its line a row higher.)
                let closed = |key: u64| {
                    let height = |frame: &Frame| frame.heights.get(&key).copied().unwrap_or(0);
                    height(&shown) < height(&last)
                };
                let at_start = shown
                    .refs
                    .first()
                    .copied()
                    .flatten()
                    .is_some_and(|at| shown.keys.first() == Some(&at.key) && at.line == 0);
                // (A line held above the screen isn't checked.)
                if let Some(pin) = pinned
                    && let Ok(pin_row) = usize::try_from(pin.row)
                    && !(shown.following && (pin.closes || closed(pin.key)))
                    && t.view.placement().outcome == termelon::feed::Outcome::Kept
                    && pin_row < height as usize
                {
                    let line_at = |line: usize| {
                        shown.refs.iter().position(|at| {
                            at.is_some_and(|at| (at.key, at.line) == (pin.key, line))
                        })
                    };
                    let row = line_at(pin.line).or_else(|| {
                        pin.line.checked_sub(1).and_then(line_at).filter(|_| {
                            let gap =
                                |frame: &Frame| frame.sigs.get(&pin.key).is_some_and(|sig| sig.1);
                            gap(&last) && !gap(&shown)
                        })
                    });
                    let short =
                        at_start && (shown.following || row.is_some_and(|row| row < pin_row));
                    let at = shown.refs.get(pin_row).copied().flatten();
                    if pin.follows && !pin.closes {
                        // A follower's fold grows as output does. Its line
                        // goes up, so the end stays on the last row, but no
                        // higher than the top row.
                        let up =
                            row.is_some_and(|row| row <= pin_row && (shown.following || row == 0));
                        if !up {
                            wrong.push(format!(
                                "a follower's fold (block {} line {}) from row {pin_row} is on row {row:?}, following {}",
                                pin.key, pin.line, shown.following
                            ));
                        }
                    } else if !short && at.map(|at| (at.key, at.line)) != Some((pin.key, pin.line))
                    {
                        wrong.push(format!(
                            "the fold's line (block {} line {}) isn't on row {pin_row}, which shows {at:?}",
                            pin.key, pin.line
                        ));
                    }
                }
                if dump_at.contains(&step) {
                    eprintln!(
                        "=== seed {seed} {view:?} step {step}: {did}, {what}, took {took:?}, filter {filter:?}"
                    );
                    dump("before", &last);
                    dump("after", &shown);
                }
                all.extend(wrong.into_iter().map(|wrong| {
                    format!("seed {seed} {view:?} step {step} ({did}, {what}): {wrong}")
                }));
                last = shown;
            }
        }
    }
    let total = all.len();
    for line in all.iter().take(80) {
        eprintln!("{line}");
    }
    assert_eq!(total, 0, "{total} wrong");
}
