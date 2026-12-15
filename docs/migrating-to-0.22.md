# Moving to 0.22

Arko 0.22 identifies the worker a call starts or resumes, changes the wording for extra command
lines and adds a dictation setting. Arko 0.22.1 renames a built-in skill. Apps that display the
feed, including Arko Studio, need the following updates.

## A worker's start

`remote::Item` adds two public fields. Set `sets` and `task_title` if you construct an `Item`
field by field. `Item::new` sets both to `None`.

| Field | What it holds |
|---|---|
| `sets` | The worker the call set in motion. See the conditions below. |
| `task_title` | For `start_agent`, the first task line with words after removing heading and list markers (`#`, `-`, `*`). The title fits on one line and ends in "…" if truncated after 72 characters. A start without a task gets "Start a worker". |

`sets` stays `None` except when a call returns one of these results:

- `start_agent` started or queued a worker.
- `message_agent` continued or restarted a worker that had ended, or reported that the worker
  would continue with the message when an agent run ends.

The terminal draws a worker row for a start or a message with `sets`. A start shows `task_title`
until the worker has its own title (`WorkerSummary.title`, formatted the same way). The row then
shows the worker's status. A message shows "Messaged r2". Use `sets` to find the worker when
drawing these rows.

Neither new field goes to the web page. `started` still holds the ID of a worker that started
immediately, so a queued worker has `sets` but no `started`. Restoring a session from history
sets `sets` the same way. If the session has no record of the worker, the start retains `sets`
but loses `started`.

## Counts

The terminal and web page use `remote::plural(count, one, many)` for a number and its noun ("0
lines", "1 line", "3 lines"). Use `remote::noun(count, one, many)` for just the noun when
formatting the number yourself ("1,240 lines"). `count` accepts any integer type that converts
from `u8`, including `usize`, `u32`, `u64`, `i32`, and `i64`.

If your app matches text, update these two cases:

| Where | Was | Is |
|---|---|---|
| The text of a command call with more lines, for any count | `$ cd a  (+1 lines)`, `(+2 lines)` | `$ cd a  (1 more line)`, `(2 more lines)` |
| The notice of events the feed missed (`Feed::missed`), for a count of one | `(1 events not shown)` | `(1 event not shown)` |

## Dictation

`dictation::settings::Settings` adds `workspace_paths`. It defaults to `true` even when omitted
from `dictation.json`. If you construct `Settings` field by field, supply it or use
`..Settings::default()`.

In English, this setting converts spoken symbols to code and matches dictated paths to files or
folders in the workspace (see [Dictation](dictation.md#paths-and-symbols)). Set it to `false` to
keep the model's output. Cleanup has `settings::set_cleanup`, but `workspace_paths` has no
setter. Apps that expose it must edit `dictation.json`.

## The interface skill

Arko 0.22.1 renamed `arko-taste` to `ui-taste`. In that release, `arko::builtin_skills::names()`
returns `prose`, `ponytail`, and `ui-taste`. If your app stored a preference to disable
`arko-taste`, pass `ui-taste` instead.

A session skips the old name in `Options::builtin_skills_off` and warns that it isn't a built-in
skill. `extensions::list_with` skips it silently. Both leave `ui-taste` enabled, as does
resuming a session saved with `arko-taste` disabled.
