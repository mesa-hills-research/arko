# Moving to 0.21

Arko 0.21 changes row text and thought placement in Quiet, the position of each turn's call
count in Messages, and the outcome shown while a call's job runs. Apps that display the feed,
including Arko Studio, need the following updates.

## The terminal

The full-screen view now uses [termelon](https://github.com/mesa-hills-research/termelon)
instead of ratatui and crossterm. Apps built with `default-features = false` compile none of
these crates.

## A result's content

`content::preview(kind, text)` now takes the content kind. If a line exceeds 400 characters
(`content::PREVIEW_LINE_CHARS`), the preview stops at the cutoff. The count in "… 1,240 more
characters" includes the rest of that line and every line after it.

## Quiet rows

- `quiet::Words` adds `news` for a short summary of call outcomes, for example "1 failed, 23
  passed" after a test run. Build it with `..Default::default()`.
- `Words.text` describes only what the calls did. `news` and `note` hold outcomes, updates
  received during a wait, and "running x more". `Words::said()` returns the full line. Truncate
  `text` to fit the available width, then show `news` in parentheses and `note` without
  truncating either.
- Arko removes `quiet::COMMAND_CHARS`. A command uses its full first line.
- In addition to calls of the same kind, one row can group reads and edits of a single file
  ("Read app.rs and made 3 edits").
- A thought belongs to a row only if it falls between two calls in that row. Otherwise it's a
  separate step. If the reader opens a thought on its own line, pass it to `quiet::rows` as
  `Step::Other` to keep it there.
- Expanding a single-call row with truncated text shows the call as written, then its detail. A
  command's detail already contains the full command, so show only the detail when present. For
  a monitor, `Act.detail` contains its settings. Show the command before the settings only if
  the row omits part of it.

## A call's job

- Calls moved to the background show "in the background" without the job ID.
- `Item.job` identifies the job for `terminal_start`. The outcome is "running" while the job
  runs, then "finished", "failed", "interrupted", or "stopped".

## A turn's count in Messages

Use `quiet::counts` to place each turn's call count consistently across the terminal, page, and
app. Pass one `quiet::Seen` per item in Messages display order.

| `Seen` | For |
|---|---|
| `Call { id, turn, status }` | An agent call included in the count for its turn |
| `Thinking { id, turn }` | The agent's thinking (hidden in Messages) |
| `Shown` | Anything visible in Messages, including a worker's report or message to its lead |
| `Hidden` | Any other hidden item |

`quiet::Count` identifies the `turn`, the call used to open the count (`first`) and the item
where the count appears (`at`). It also includes `calls`, `failed`, and `running`.

Look up each count by `at` when drawing an item. The count appears at the thought leading to the
first call if it belongs to the same turn and nothing visible intervenes. Otherwise it appears
at the first call. Expanding the count shows the turn's work from that point as in Quiet. A
thought can lead only to a call in its own turn, so a turn Arko starts for news right after a
turn ending in a thought still gets its own line.
