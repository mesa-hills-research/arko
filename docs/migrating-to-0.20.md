# Moving to 0.20

Arko 0.20 changes how the feed represents tool results, how Quiet rows are built, and how
messages carry files. Apps that display the feed, including Arko Studio, need the following
updates.

## The framework

Arko 0.20 uses arko_agents 0.8 and arko_workflows 0.9. If your app also depends on these crates,
use the same versions. `AgentEvent::ToolResult` adds a `receipt` field. Add `..` to patterns
that list its other fields.

## A result's content

A result item (`Kind::Result`) stores content in a format specific to the tool.

| Field | What it holds |
|---|---|
| `content` | The `ContentKind` (`Plain`, `Muted`, `Lines`, or `Diff`) |
| `text` | The first 16 lines (`content::PREVIEW_LINES`). If a line exceeds 400 characters (`content::PREVIEW_LINE_CHARS`), the preview ends at that limit with "…" |
| `more` | A line that expands the preview if there's more to show ("… 24 more lines" or "… 1,240 more characters" after truncation) |
| `language` | The language of the code in the result |
| `whole` | The full content while the feed retains it |

`Feed::content(id)` returns the full content for a result ID. Once the feed discards it, the
method returns `None`. Show "No longer kept" in that case.

`Lines` stores file lines as `12\ttext`. In `Diff`, each line starts with a marker (`-`, `+`, or
a space), a line number, and a tab. Edits without a tool receipt have no line numbers. This
includes Claude Code edits and edits in restored sessions. The new `remote::content` module
formats these lines and parses them with `content::line`.

The page's `ItemData` has the same `content`, `more`, and `language`.

## Files sent from the page

The web page can send files with a message. Arko saves them in the project's
`.arko/attachments`.

- `remote::Action::Message` now has the form `Message { text, files }`. Each file is an
  `attachments::Attached`. Use `Action::message(text)` for a message without files.
- `Server::start` takes a `remote::Project` with the project folder (`workspace`) and Arko
  folder (`root`). Settings in `root` govern the attachments folder.
- `Item.files` stores each attachment in a user message as an `attachments::SentFile`. Use
  `Feed::user_with_files` and `Feed::note_with_files` for messages with attachments, or
  `user_with` and `note` without them.
- On the page, `ItemData.files` stores each attachment as `FileData` with the name, type, size,
  lines, and download `url`.

## Skill approvals

`remote::SkillApproval` adds `auto_load`. It is true when the skill would load into every new
conversation. It defaults to false and is omitted from JSON when false. Build the struct with
`..Default::default()`. If your app draws its own approval rows, show this information as
`title()` and `summary()` already do.

## A call's end

`Act.ended` moved to `Item.ended` and `ItemData.ended`. It records the next item ID at the time
a call failed. A call at or after that ID starts its own Quiet row. `Act.detail` supplies one
muted line for information truncated in the row, for example the full command.

## Quiet rows

- `quiet::Call` adds `content`, `ended`, and `sealed`. Build it with `..Default::default()`.
  Opening a single-call row sets `sealed` on the call so the row stays separate.
- `quiet::Row` adds `merged` for rows that expand to show each call's Full line. It also adds
  `opens`, set to false for rows that can't expand.
- `quiet::Words.failed` is a boolean that controls the single ✗ at the right of the row. The
  call's content explains the failure.
- `quiet::WorkerRow::of` identifies worker items that appear as rows in the lead's view (reports
  and messages to the lead). `WorkerRow::words` formats each row from the call state
  (`quiet::Sending`).

Builds between 0.19.0 and 0.20 included `Act.body` with `Fact`, `Row.calls` with
`quiet::Opened`, and `Call.output`. Arko 0.20 removes them. Expand a row with `Row.merged` and
each call's result item instead.
