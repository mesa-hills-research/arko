//! A call's content, which opening its row shows: the lines it read, its
//! diff, its output, its message, its result. The server makes it from the
//! call and its result (`render`), as a `result` item whose text is the
//! content's first lines, and every client draws those lines as this module
//! reads them, so the terminal, the page and the apps agree.
//!
//! A content of files' lines keeps each line's number before a tab, and a
//! diff's line its mark before the number. A line without them (a note
//! between a diff's parts) is plain.
//!
//! The web page compiles this file beside `protocol.rs` as a module of its
//! own, so it depends on the standard library and that module alone.

use super::protocol::{ContentKind, noun};

/// The rows a content shows before its door ("… 97 more lines"), which
/// opens the rest. A client counts rows as it shows them, a line that
/// wraps as many.
pub const PREVIEW_LINES: usize = 16;

/// The widest client a preview fills, in columns.
pub const PREVIEW_COLUMNS: usize = 512;

/// The most characters a preview holds, enough for one row more than
/// [`PREVIEW_LINES`] at [`PREVIEW_COLUMNS`].
pub const PREVIEW_CHARS: usize = (PREVIEW_LINES + 1) * PREVIEW_COLUMNS;

/// Whether a content of `rows` rows shows whole. It does unless its door
/// would leave out more than one, since a door never stands for one row.
pub fn shows_whole(rows: usize) -> bool {
    rows <= PREVIEW_LINES + 1
}

/// The rows a content of `rows` rows shows closed.
pub fn shown_rows(rows: usize) -> usize {
    if shows_whole(rows) {
        rows
    } else {
        PREVIEW_LINES
    }
}

/// What a door says, the lines it opens ("… 97 more lines"), or before
/// they're counted that there are more ("… more lines"). Every door says
/// it this way.
pub fn more_lines(count: Option<usize>) -> String {
    match count {
        Some(count) => format!(
            "… {} {}",
            grouped(count),
            noun(count, "more line", "more lines")
        ),
        None => "… more lines".to_string(),
    }
}

/// A line of a content, as a client draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line<'a> {
    /// A file's line, by its number (empty when the tool didn't say it),
    /// with its mark in a diff.
    Numbered {
        number: &'a str,
        mark: Mark,
        text: &'a str,
    },
    /// Any other line, such as a command's output.
    Plain(&'a str),
}

/// How a diff marks a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// A file's line outside a diff.
    None,
    Kept,
    Removed,
    Added,
}

impl Mark {
    /// The mark as a diff's line shows it.
    pub fn symbol(self) -> char {
        match self {
            Mark::Removed => '-',
            Mark::Added => '+',
            Mark::None | Mark::Kept => ' ',
        }
    }
}

/// The columns between a file's line's tab stops, as the page draws them
/// (the terminal draws a tab as 4 spaces).
pub const TAB_COLUMNS: usize = 4;

/// The columns of a file's line's own indent, its spaces and tabs before
/// its code. A line that wraps goes on there, so it reads as one line.
pub fn indent(text: &str) -> usize {
    let mut columns = 0;
    for c in text.chars() {
        match c {
            ' ' => columns += 1,
            '\t' => columns += TAB_COLUMNS - columns % TAB_COLUMNS,
            _ => return columns,
        }
    }
    // (A line of spaces alone has no code to line up under.)
    0
}

/// The line `line` of a content of `kind`, as a client draws it.
pub fn line(kind: ContentKind, line: &str) -> Line<'_> {
    fn numbered(rest: &str, mark: Mark) -> Option<Line<'_>> {
        let (number, text) = rest.split_once('\t')?;
        number
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then_some(Line::Numbered { number, mark, text })
    }
    let parsed = match kind {
        ContentKind::Lines => numbered(line, Mark::None),
        ContentKind::Diff => {
            let mark = match line.as_bytes().first() {
                Some(b' ') => Some(Mark::Kept),
                Some(b'-') => Some(Mark::Removed),
                Some(b'+') => Some(Mark::Added),
                _ => None,
            };
            mark.and_then(|mark| numbered(&line[1..], mark))
        }
        _ => None,
    };
    parsed.unwrap_or(Line::Plain(line))
}

/// A file's line `number`, as a content of [`ContentKind::Lines`] holds it.
pub fn numbered(number: usize, text: &str) -> String {
    format!("{number}\t{text}")
}

/// A diff's line, as a content of [`ContentKind::Diff`] holds it.
pub fn diff_line(mark: Mark, number: Option<usize>, text: &str) -> String {
    let number = number.map(|number| number.to_string()).unwrap_or_default();
    format!("{}{number}\t{text}", mark.symbol())
}

/// The widest number of `text`'s lines, which their numbers are aligned to.
pub fn number_width(kind: ContentKind, text: &str) -> usize {
    text.lines()
        .map(|each| match line(kind, each) {
            Line::Numbered { number, .. } => number.len(),
            Line::Plain(_) => 0,
        })
        .max()
        .unwrap_or(0)
}

/// The code of a content's numbered lines, one a line, which its
/// highlighting is for, and of a content of code its every line. The page
/// finds the spans by this code's hash, and they count bytes in it. `None`
/// for a content without code.
pub fn code(kind: ContentKind, text: &str) -> Option<String> {
    if kind == ContentKind::Code {
        return (!text.is_empty()).then(|| text.to_string());
    }
    if !matches!(kind, ContentKind::Lines | ContentKind::Diff) {
        return None;
    }
    let lines: Vec<&str> = text
        .lines()
        .filter_map(|each| match line(kind, each) {
            Line::Numbered { text, .. } => Some(text),
            Line::Plain(_) => None,
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// `count` with its thousands apart ("1,240").
pub fn grouped(count: usize) -> String {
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

/// The preview of the content `text`, its first lines, from which every
/// client shows the rows its width makes of them, and when it leaves some
/// out, the door as a client that doesn't wrap would say it. It holds
/// [`PREVIEW_LINES`] lines and one more, so a content of one line more
/// shows whole, and at most [`PREVIEW_CHARS`] characters, where it cuts a
/// long line. Its text is the start of `text`, each line as written, so
/// the highlighting of the whole holds for it.
///
/// A client that wraps cuts it by its rows ([`shown_rows`]) and counts the
/// rows it leaves out, of the whole, which it has or asks for.
pub fn preview(text: &str) -> (String, Option<String>) {
    let total = text.lines().count();
    let mut shown = String::new();
    let mut room = PREVIEW_CHARS;
    // The lines it holds whole.
    let mut whole = 0;
    for each in text.lines().take(PREVIEW_LINES + 1) {
        let end = each.char_indices().nth(room).map(|(end, _)| end);
        if end == Some(0) {
            break;
        }
        if whole > 0 {
            shown.push('\n');
        }
        match end {
            Some(end) => {
                shown.push_str(&each[..end]);
                break;
            }
            None => {
                shown.push_str(each);
                room -= each.chars().count();
                whole += 1;
            }
        }
    }
    if whole == total {
        return (shown, None);
    }
    let hidden = total - whole.min(PREVIEW_LINES);
    (shown, Some(more_lines(Some(hidden))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contents_lines_read_back_as_written() {
        assert_eq!(
            line(ContentKind::Lines, &numbered(96, "fn branched() {")),
            Line::Numbered {
                number: "96",
                mark: Mark::None,
                text: "fn branched() {"
            }
        );
        assert_eq!(
            line(
                ContentKind::Diff,
                &diff_line(Mark::Removed, Some(102), "\tx: None,")
            ),
            Line::Numbered {
                number: "102",
                mark: Mark::Removed,
                text: "\tx: None,"
            }
        );
        assert_eq!(
            line(ContentKind::Diff, &diff_line(Mark::Added, None, "y")),
            Line::Numbered {
                number: "",
                mark: Mark::Added,
                text: "y"
            }
        );
        // (A note between a diff's parts, and output that has a tab.)
        assert_eq!(
            line(ContentKind::Diff, "[Lines 40-60 not shown.]"),
            Line::Plain("[Lines 40-60 not shown.]")
        );
        assert_eq!(line(ContentKind::Plain, "1\tx"), Line::Plain("1\tx"));
        assert_eq!(line(ContentKind::Lines, "a\tb"), Line::Plain("a\tb"));
    }

    /// A preview holds a line more than a client shows closed, so a content
    /// of one line more shows whole and a door never stands for one line.
    #[test]
    fn a_preview_holds_seventeen_lines_and_a_door_never_stands_for_one() {
        let text = |count: usize| -> String {
            let lines: Vec<String> = (1..=count).map(|n| format!("line {n}")).collect();
            lines.join("\n")
        };
        let (shown, more) = preview(&text(113));
        assert_eq!(shown, text(PREVIEW_LINES + 1));
        assert_eq!(more.as_deref(), Some("… 97 more lines"));
        assert_eq!(preview(&text(17)), (text(17), None));
        assert_eq!(preview(&text(18)).1.as_deref(), Some("… 2 more lines"));
        assert_eq!(preview("a\nb"), ("a\nb".to_string(), None));
        for rows in 0..=PREVIEW_LINES + 1 {
            assert!(shows_whole(rows));
            assert_eq!(shown_rows(rows), rows);
        }
        assert!(!shows_whole(PREVIEW_LINES + 2));
        assert_eq!(shown_rows(PREVIEW_LINES + 2), PREVIEW_LINES);
        assert_eq!(more_lines(Some(1)), "… 1 more line");
        assert_eq!(more_lines(Some(1240)), "… 1,240 more lines");
        assert_eq!(more_lines(None), "… more lines");
    }

    /// A long line is cut where the preview's characters end, without a
    /// mark, as the start of the line it is, and what follows stays behind
    /// the door.
    #[test]
    fn a_long_line_fills_the_preview_and_is_cut_where_it_ends() {
        let long = "x".repeat(PREVIEW_CHARS + 1240);
        let (shown, more) = preview(&format!("{long}\nnext"));
        assert_eq!(shown, "x".repeat(PREVIEW_CHARS));
        assert_eq!(more.as_deref(), Some("… 2 more lines"));
        // The lines before it count toward the characters, and a cut at the
        // start of a line leaves none of it.
        let first = "y".repeat(PREVIEW_CHARS);
        let (shown, more) = preview(&format!("{first}\nz"));
        assert_eq!(
            (shown.as_str(), more.as_deref()),
            (first.as_str(), Some("… 1 more line"))
        );
        let whole = format!("ab\n{long}");
        let (shown, _) = preview(&whole);
        assert_eq!(shown, format!("ab\n{}", "x".repeat(PREVIEW_CHARS - 2)));
        assert!(whole.starts_with(&shown));
        // Each line as written, a file's numbers too.
        let lines = [numbered(1, "fn a() {"), numbered(2, "}")].join("\n");
        assert_eq!(preview(&lines), (lines.clone(), None));
    }

    #[test]
    fn the_code_of_a_diff_is_its_lines_without_marks_or_numbers() {
        let text = [
            diff_line(Mark::Kept, Some(1), "a"),
            "[Lines 2-3 not shown.]".to_string(),
            diff_line(Mark::Removed, Some(4), "b"),
            diff_line(Mark::Added, Some(4), "c"),
        ]
        .join("\n");
        assert_eq!(code(ContentKind::Diff, &text).as_deref(), Some("a\nb\nc"));
        assert_eq!(number_width(ContentKind::Diff, &text), 1);
        assert_eq!(code(ContentKind::Plain, &text), None);
    }
}
