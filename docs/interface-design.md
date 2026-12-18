# Interface design

Arko Studio uses GPUI and GPUI Kit. The web page uses Rust and Leptos (`web/`) and the terminal
view uses termelon. These rules keep all three interfaces consistent. They follow GPUI Kit's
[design guide](https://github.com/mesa-hills-research/gpui_kit/blob/main/website/docs/design-guides.md).
Where the guides differ, use this one for Arko. Where neither covers a case, follow Studio. Each
rule has a reason. Include a rendering of the effect of any rule change.

## Principles

1. The transcript is the product. Keep chrome small and reserve it for things the user can act
   on.
2. Show unusual states. A failed call, a waiting question, outside access, or a cache about to
   expire deserves attention. "Connected" and "Live" don't.
3. Nothing moves under the reader. Streaming must never shift the lines being read. Follow the
   bottom only while the reader is there. Finished rows keep their height.
4. Keep details one click or tap away. Avoid toolbars of settings. Nest at most two levels deep.
5. Make everything accessible from the keyboard. Always show focus. Esc closes the innermost
   layer.
6. Use theme tokens only. Keep raw colors, radii, and spacing out of feature code.
7. Use motion only to show state (see [Motion](#motion)).
8. Use few words (see [Text](#text)).
9. Give the same thing the same words and shape in every interface. When two interfaces differ,
   one is wrong.

## Transcript rows

All three transcript views use the same row model.

| View | What it shows |
|---|---|
| Full | A separate row for each call |
| Quiet | Neighbouring calls grouped by what they did ("Read 4 files in src/tui", "Ran 2 commands (rg, sed)") |
| Messages | Text and one expandable line per turn ("▸ 8 tool calls"). Open it to see the turn's work as it appears in Quiet |

Show the user's messages and the agent's text in bright body type with space around them. Below
the text, use a subdued list of single lines for calls, thoughts, worker updates, and Arko
notices.

- Keep everything in chronological order at every level. Above always means earlier.
- Each closed item of work takes one line at any width. Truncate the text with "…" and keep the
  outcome intact ("(24 passed)", "· running", ✗). A truncated line expands to show the rest. In
  Quiet, a single-call row expands to show the call as written unless its detail already shows
  the whole call.
- Show only the call text and outcome on the line. Don't quote or preview the content. Quiet
  uses the past tense ("Read engine.rs", "Messaged r3") or the present for a running call
  ("Running cargo build · 41s"). Full shows the call as written ("read src/engine.rs:100-112").
- Use the outcome for new information only. Examples include test counts ("(24 passed)"), "no
  results", job or monitor states ("· running", "· finished"), and a spinner and timer during a
  call. Show a job's state, never its ID.
- In Quiet, the past tense already signals completion. Show nothing extra for success and a
  single ✗ at the right for failure. In Full, end the line with ✓ or ✗ and the outcome ("✓ 13
  lines", "✗ exit 101").
- Group consecutive calls of the same kind or reads and changes to a single file. Name each kind
  in the title ("Read transcript.rs and made 3 edits"). A failure, test run, different kind of
  call, or any text from the user or agent ends the row. Opening a single-call row also ends the
  group.
- Expand a row to show the result in the format suited to the tool. Put the content directly
  under the row without an intervening call line.

| Call | Content when opened |
|---|---|
| Read | The lines read. Use the tool's line numbers and mute them |
| Edit | The diff with context lines. Tint removed lines with the error color and additions with the success color |
| Write | The file's first lines |
| Command, test run | Its output. In Full the output shows under the line without opening |
| Search | The hits |
| List | The entries |
| Message to a worker | The message |
| Wait | The mail that came |
| Worker start | The task in muted text. The terminal uses the worker's row. On the page a worker that starts immediately gets its own line instead |
| Note | The note's text |
| MCP call | The arguments, then the result |
| Monitor, terminal | One muted line with what the words left out (the whole command and its settings) |
| Skill | The skill's text |
| Any other tool | Its result, muted |

Use a single muted detail line above the content only when the row omits something the reader
may need. Show the entire omitted item, for example a command with its variables, folder, or
extra lines, or a long search. Don't list labelled parameters or repeat a path or target already
visible on the row.

A merged row expands to show one muted Full line per call with its outcome. Keep expansion to
two levels. The first shows the calls on the row's rail. The second shows a call's content. Show
status and controls only on the row's line. Stop, Move to background, the timer, and the spinner
appear once per call regardless of what's open.

### Expanding rows

Show a triangle only when a row has something to reveal. A row without content or detail has no
triangle even while the call runs. The terminal uses a dot in its place. When the result
arrives, put ▸ in the same column.

Preview the first 16 screen lines of long content. Count each row of wrapped text as one line.
Keep the same code colors as in the full content. On every interface, use a muted line like "…
97 more lines" to open the rest. Don't replace a single line with a count. Show all 17 lines in
that case.

When expanded, the control stays in place as "↑ show the first lines only". The extra lines
appear above it so the end of the content and the control to collapse it stay in view together.
Keep the control in place when collapsing too.

### Adding calls to a row

Once visible, a row keeps its position, calls, and height. Opening it adds content below it. Only
the last row of a run accepts new calls. Update its wording in place.

Wait until a call's row is known before displaying it so the call never moves between rows. For
a long call that could join the last row (a command, wait, or MCP call), apply these rules:

- Hide the running call for up to a second. Keep Working… at the end. Calls of the same kind
  that arrive alongside it wait with it regardless of which finishes first.
- If the call finishes within that second and nothing else followed it, add it to the last row.
- If it runs longer or anything else follows it, give it a permanent row of its own. Keep that
  row when restoring a session.
- A failure never moves the call that failed. Only subsequent calls start a new row.

### Thoughts

Show the agent's thoughts in muted italics in the text column without a label, marker, or timer.
Use the same style in Quiet, Full, expanded rows, and worker views. A closed thought shows its
first line. End it with "…" if there's more. A click, tap, or Enter reveals the full thought. A
thought that fits on one line has nothing to expand.

A thought between two calls in one Quiet row belongs inside that row between the calls. This way
a closed row hides only events between its first and last call. Give other thoughts separate
lines.

Keep the last thought at the end until the next call arrives. If the call joins the preceding
row or waits to join it, move the thought into that row. Leave it there even if the call
eventually gets a separate row. A row containing a thought expands like a merged row. If the
reader already opened a thought, keep it in place and start a new row for the next call.

### Workers in the terminal

Each worker start occupies one row at the position of the call in every view. Until the worker
has an ID, show the task's first line, "starting", and a timer. Reserve columns for the ID so the
text stays put when it arrives.

Show the ID, state ("running", "queued", "failed", or "stopped"), call count from the first call,
and elapsed time ("r1 Fix the flaky test · running · 3 tool calls · 41s"). A finished worker
shows no state. Give its report a separate row where it arrives ("r1 reported").

- Always keep the ID, state, count, and time visible. On narrow screens, truncate the title down
  to eight columns, then omit it ("r1 · running · 6 tool calls · 1m" at 40 columns). Keep the
  worker ID in place on message rows too.
- Clicking the row opens the task.
- Mark a failed start with ✗ at the right. If there's a reason, expand the row to show it. If
  there's nothing to open, show how the call ended ("stopped", "interrupted").
- A message that restarts a finished worker becomes its new row ("Messaged r2 · running · 3 tool
  calls · 52s"). Only the latest row shows the worker's status. Earlier rows retain just the ID
  and title.
- A worker may continue without a corresponding earlier call from its lead in that turn. For
  example, the user may have messaged it or it may have left the queue in a later turn. Give it
  a separate line with · in the marker column. Clicking this line opens the worker's view.
- Messages shows these rows and counts the agent's other calls.
- Open a worker's view with `/watch` or from the agent list (Ctrl+T, then Enter or a click). A
  worker stays in the list for five minutes after it ends.
- The web page and app keep the worker's own line under its start.

### Markers, the live line, and gaps

Use one marker column and one text column. The agent's text and thoughts have no marker.

| Marker | Meaning |
|---|---|
| ▸ | Can expand |
| ▾ | Expanded |
| · | Call with nothing to expand (terminal only) |
| Spinner | The one live line |
| ▎ | User's message |
| ✗ | Failure (at the right of the line) |

In the terminal, put markers at the left edge and start text two columns in. An open row's rail
hangs from its marker. In a merged row, inset inner markers two columns and their text, content,
and thoughts four columns.

On the page, use a 10 px marker column. Start text 16 px in and inner text and content 32 px in.
Centre the 2 px rail under the marker.

Exactly one line is live. Spin the indicator in the marker column.

- Show "Working…" while waiting for the model. Keep it in place when a call joins the preceding
  row or waits to join it.
- During thinking, use the thought itself as the live line. Its text grows in place.
- When a running call starts a row, show its timer there. Omit the Working line unless
  other rows follow the call.

### Spacing between rows

The terminal and web page read the same spacing table in `src/remote/spacing.rs`. Each row's
class depends on what it displays. The classes cover user messages, other text, worker cards,
lines of work, open lines, the contents of open lines, and the line after a turn. The class of
the preceding row helps determine the spacing above each row.

| Step | Where it applies | Web page | Terminal |
|---|---|---|---|
| Stack | Between lines of work | 4 px | No blank row |
| Apart | Around text and cards, and after anything open, even on a rail | 12 px | 1 blank row |
| Turn | Before the user's message and after the line ending a turn | 24 px | 1 blank row |

The user's message and the line after a turn mark the boundaries of an exchange. In the
terminal, the user's bar also distinguishes exchanges. On the page, measure gaps between line
boxes and drawn edges. Give each row a single top margin and prevent margins from collapsing.

In all three interfaces, opening or closing a row leaves every gap above it unchanged. Expansion
moves the following content down like opening a folder in a file tree. This also applies to
automatic expansion, including command output in Full and a thought shown in full as it streams.
Never add a gap at the start or end of a rail. Keep the open line visible under the scrolling
rules below.

If a command ends without output to show or a thought finishes on one line, restore Stack
spacing and remove the extra gap below it.

A row is the terminal's smallest unit of spacing. Above and below the code in a code run, draw
half a row of the editor surface (▄ above and ▀ below). This leaves half a row of padding inside
the surface and half a row of space outside it on both edges. Omit the half rows with ASCII
symbols or when the surface matches the background (`terminal` and some themes in 256 colors).

Space the header and message box as if each were another row of the same kind as the adjacent
transcript row. On the page, measure from em box to em box. Add half the leading at a text edge
and none at a drawn edge. In the terminal, start the first row at the top of the screen without
a gap. On a one-row screen show the text rather than the blank below it.

Working… counts as a line of work. Use Stack after a call, notice, or worker line and Apart after
text, an open item, or a message waiting to be read. Leave a Stack gap before the message box (no
blank row before the terminal status line). Keep an unread message below the agent's output and
above Working… so the message stays put as Working… appears and disappears and the agent reads
it.

Framed blocks include bubbles, worker cards, reports, and question records. Leave 12 px between
the frame and ink at the top and bottom. At the first and last lines, measure padding to the em
box for text and to the drawn edge for code blocks, tables, and quotes.

### Following and reading

The terminal and page support two scrolling modes. Only the reader switches between following
the end and reading earlier output.

- Scrolling up or pressing Home to move at least one line switches to reading, even if the end
  remains visible. The same applies if the line selected with Ctrl+G goes above the screen. New
  output must leave those lines in place.
- Scrolling down to the end, pressing End or Esc, using the "↓ N new lines" marker, or sending a
  message switches to following.
- Hold the view still while a mouse button or finger is down. If the press selects transcript
  text (a drag, double or triple click, or long press), switch to reading on release to preserve
  the selection. Otherwise a view that was following catches up with output that scrolled off
  screen during the press.
- A click, a fold, a change of view, or a loss of focus leaves the mode unchanged.

### Following the end

Follow the end on every frame unless the view is held or capped. In the terminal, follow through
the final blank row. Use the last line of text for the marker. Keep the end at the bottom unless
the whole transcript fits.

While following the end, shift lines up when opening a row to keep the end visible. If the
control would go above the top, stop with it at the top and "↓ end" below. Count only new output
in the marker,
excluding content the reader opened.

This cap lasts until the row closes, leaves the transcript, or the end becomes visible again.
Restore the cap when returning from another view, including a worker's view. In the terminal a
change of width that fits the row's lines also lifts the cap without closing the row. Closing
the row returns to the end, including output received while it was open. Without a cap,
returning from a worker's view also returns to the end.

When Working… disappears, a line wraps to fewer rows, or a turn ends, move the lines down by the
height lost. When the view grows taller, move the lines down with its bottom edge. Otherwise
keep earlier lines from moving down as the agent works, with one exception for content arriving
in an open call. Insert command output in Full directly under the call. Do the same for a code
run's calls and result wherever the run is open. Move subsequent rows down by the number of rows
inserted.

### Reading earlier output

Keep the text at the top of the view in place through streaming, folds elsewhere, width changes,
and view switches. When the visible end gets shorter, leave blank rows below it to preserve the
lines the reader returned to. Fill blank rows with new output. Once output extends past the
bottom, count the new rows below the last visible row in the marker.

While the end is visible, scrolling down, End, Esc, the marker, or sending a message resumes
following and returns the end to the last row. Switching views also brings the end down but
keeps reading mode. Otherwise a downward scroll stops when the end reaches the last row.

Opening and closing a panel below the transcript must restore every line to its original row.
When closing a panel makes the view taller, preserve the blank space below the end from before
the view shrank. Returning to the main view from a worker's view also restores the previous
blank space. If more blank space would appear while rows are hidden above, show earlier rows at
the top instead. Move the lines being read down by that amount and keep reading mode.

Opening or closing a fold with a key or click in reading mode normally keeps its line on the
same row. In either mode, closing a fold must not leave blank space below the end while rows
remain hidden above. Shift every line down by the size of that space so the end returns to the
last row. Keep the control for expanding and collapsing content in place unless that would move
the transcript's start below the top row.

On the web page, apply these rules in device pixels. Apply wheel, touchpad, and transcript
scrolling keys in the frame that receives them. Don't glide or bounce at either end. Count lines
of body text in the marker.

### Message tags and turn details

A message tag shows how the message was delivered ("pending", "queued", or "answer"). In the
full-screen terminal, put the tag to the right of a single-row message if it fits. Otherwise put
it under the last row. The line prompt echoes messages from the page with `web >` instead of its
usual prompt.

On the web page and in Studio, left-align the time and cost after each turn with the text. The
terminal shows these in the status bar instead.

Leave no extra space below a final table or code block. Keep the same distance between a reply's
last block and its actions regardless of the block type.

### Type

| Item | Page | Terminal |
|---|---|---|
| The user's message, the agent's text | UI font, 16 px on 24 | Plain |
| A thought | UI font, 14 px on 20, italic, muted | Dim italic |
| Working… | UI font, 14 px on 20, muted, with the shimmer | Dim |
| A row's words | Mono, 13 px on 20, the text colour | Plain |
| A row's outcome and timer, an inner call's line | Mono, 13 px on 20, muted (✓ and ✗ in the success and error colours) | Dim |
| Detail, a door | Mono, 12 px on 18, muted | Dim |
| A file's lines, a diff, output, a message | Mono, 12 px on 18, the text colour, line numbers muted | Plain, line numbers dim |
| Other content | Mono, 12 px on 18, muted | Dim |
| A worker's ID | UI font, 12 px on 16, weight 600 | Bold |
| Markers | Muted | Dim |

## Theme tokens

All three interfaces use the same GPUI Kit theme files and token names in `themes/`. Studio
reads colors through `cx.theme()` and the terminal through `tui::theme::Roles`. The web page
uses CSS variables generated by `web/theme-css`. Each variable takes the first token the theme
defines.

| CSS variable | Theme tokens, in order | Used for |
|---|---|---|
| `--bg` | `background` | The window or page |
| `--bar` | `title_bar.background`, `background` | Header and status bars |
| `--bar-line` | `title_bar.border`, `border` | The bars' hairline |
| `--surface` | `highlight.editor.background`, else the input background as GPUI Kit's `editor_background` gives it (`background` in light themes, `input.border` at 30 % over it in dark ones) | Fields, cards, docked blocks, code blocks |
| `--code` | `list.even.background`, `muted.background` | Inline code, command output, table heads |
| `--secondary`, `--secondary-hover` | `secondary.background`, `secondary.hover.background` | Standard buttons |
| `--text` | `foreground` | Body text |
| `--muted` | `muted.foreground` | Metadata, tool lines, placeholders |
| `--line` | `border` | Hairlines between and around things |
| `--input-line` | `input.border`, `border` | A field's border |
| `--accent`, `--on-accent` | `primary.background`, `primary.foreground` | Primary buttons |
| `--link` | `link`, `base.blue` | Links, and accent text |
| `--tint` | `list.active.background` | Selection, the user's messages |
| `--ring` | `ring`, `base.blue` | Focus |
| `--warn` | `warning.background`, `base.yellow` | Text that needs attention |
| `--warn-mark` | `base.yellow` | A question's bar and marks (not text) |
| `--error` | `base.red`, `danger.background` | Failures, destructive actions |
| `--success` | `success.background`, `base.green` | A call that succeeded in Full, an added line in a diff, used sparingly |
| `--switch-off` | `switch.background`, `secondary.background` | Switch tracks when off. When on, they use `--accent`, except for `--warn-mark` on Outside the workspace |
| `--thumb`, `--thumb-hover` | `scrollbar.thumb.background`, `…hover.background` | Scrollbars |
| `--popover`, `--popover-text` | `popover.background`, `popover.foreground` | Menus, popovers, sheets |
| `--outline` | `input.border` where it isn't `border`, else `muted.foreground` mixed half into `border` | A chosen segment's outline, a medium grey |
| `--muted-bg` | `muted.background`, `secondary.background` | A chosen segment's fill |
| `--radius`, `--radius-lg` | `radius` (6), `radius.lg` (8) | See [Shape](#shape) |
| `--syn-…` | `highlight.syntax.…`, else its first word's (`string.escape` takes `string`) | Code's highlighting |

If a theme defines none of the tokens for a variable, use the default theme for the same mode.
The exception is syntax highlighting. A missing style uses the code's own color. For gradients,
use the first color. The default themes are macOS Classic Light and Dark. They follow the system
setting.

Preview a theme after the user pauses on it for 350 ms. Warn once that previews can flash. The
web page saves the chosen theme in the browser's `localStorage` and waits until the user chooses
one to load variables for other themes.

The terminal selects the same `highlight.syntax` styles by the same rules. It uses 24-bit color
or the nearest of xterm's 256 colors, just as for other text. Tint removed and added diff lines
with the error and success colors over the background. Adjust the code colors for readability
against the tint. Use the text color for code with 16 colors, `NO_COLOR`, or the `terminal`
theme. That theme keeps the terminal's own colors.

A theme colors every terminal cell. Most terminals also leave a margin around the cells (a few
pixels in VTE, 8 in Windows Terminal). While the view runs, Arko sets the terminal background to
the theme background with OSC 11 so the profile color doesn't frame the view. This requires a
terminal that reports its background through OSC 11. It excludes the classic Windows console,
tmux, and GNU screen.

Arko restores the startup background when it quits, stops, crashes, receives a signal, or
switches to the `terminal` theme. On Windows it also restores the background on Ctrl+Break or
console close. If a shell theme had overridden the profile color, that override stays in effect.
After `kill -9`, use `printf '\e]111\a'` to reset the background.

Ptyxis accepts the color but draws its own background behind the cells, so its margin retains
the profile color. Use `gsettings set org.gnome.Ptyxis disable-padding true` to remove the
margin.

Use tokens for every color on the page. When porting an element from another interface or an
earlier page, keep its shape and use the equivalent tokens so it follows the chosen theme. The
only fixed color is white for the round switch thumb and the background of a QR code.

Reserve status colors for their assigned meanings and pair them with another cue. A failed call
has a red mark and text ("exit 1"). Use the warning color for items needing attention, including
an "API Error" line or "every project" in an approval.

All GPUI Kit themes must meet the kit's contrast levels. Run `script/themes check` in the kit to
measure them.

| Element | Contrast |
|---|---|
| Text | 4.5 |
| Control state | 3.0 |
| Input borders | 1.4 |
| Selection | 1.2 |
| Dividers | 1.12 |
| Hover | 1.05 |

Find matches on plain text reach 4.5. Code blocks sit on the editor surface with a hairline
border.

## Scale

The spacing scale is 2, 4, 8, 12, 16, 24, and 32 px (GPUI Kit's `xxs` to `xxl`). Leave 4 px
between parts of a control, 8 px between related controls, 16 px between groups in a section, and
24 px between sections. A component owns its padding. Its parent owns the gaps between
components. Equal gaps must match to the rendered pixel. A one-pixel difference is a defect.

Type sizes are 12, 13, 14, 16, 18, and 20 px. Body text is 16 px. Web fields use 16 px so iOS
doesn't zoom on focus. Users choose the family, size, and zoom.

| Use | Face |
|---|---|
| Interface and prose | Work Sans in Studio, bundled as a variable font. The system's UI font on the web page |
| Code, tool lines, worker IDs, paths, shortcuts | JetBrains Mono, bundled in Studio and on the web page |
| Figures that line up (cost, time, tokens, counts) | Tabular figures, aligned right |

Keep reply headings small. Display Markdown levels 1 and 2 in bold at body size. Use 12-hour
local time and include the time zone name ("Resets at 8:00 PM MDT"). Use the summer time name
when applicable.

### Ink

Align by ink (the pixels actually drawn) rather than boxes. Line boxes include leading above and
below the letters. A Lucide icon's 24-unit viewBox includes space around its strokes. Aligning
boxes can leave the shapes a pixel or two apart.

- Align the centres or bottoms of the ink. For text, use the baseline as the bottom. Centre an
  icon's strokes on the adjacent label's capitals (cap height to baseline) or align the bottom
  of the strokes to the baseline.
- Measure padding from the ink. A button should have as much space above its capitals as below
  its baseline. For an icon button, measure from the strokes.
- Centre an element in the space between its neighbours' ink. In a worker header, the title sits
  midway between the last letter of the worker ID and the strokes of the close button's X.

On the web page, trim each label to its ink with `text-box: trim-both cap alphabetic` (the
`text-box-trim` and `text-box-edge` properties). Studio uses GPUI's font metrics (`cap_height`,
`ascent`, and `descent`) to find the same edges. Derive icon offsets from the stroke positions.
Check alignment on screenshots at 1× and 2×. Measure the drawn pixels. Matching edges and
centres must agree within 0.5 px.

In the terminal, the font draws inside cells, so align by row and column. Use whole cells for
padding. Leave equal numbers of blank cells on either side of a centred element. Put any odd
cell after it.

## Shape

| Tier | Value | Used for |
|---|---|---|
| `sm` | radius ÷ 2 (3 px) | Inline code, small tags |
| `md` | radius (6 px) | Buttons, menu rows, user messages, code blocks |
| `lg` | radius.lg (8 px) | Cards, popovers, menus |
| `xl` | radius × 2 (12 px) | Sheets, docked blocks |
| `full` | a pill or circle | The message field (40 px tall, 20 px radius), round icon buttons |

A theme with radius 0 (Windows) squares every tier, including `full`. The web page's message
field and send button stay round to match each other. Use terminal-supported symbols for rounded
corners in themes with a radius and square corners at radius 0.

Nested shapes are concentric. Subtract the inset from the outer radius to get the inner radius.
For rows and tiles, apply a lower bound with `max(outer − inset, min(3 px, outer ÷ 2))`. This
gives menu rows, select rows, and image tiles a 3 px radius like the command menu's rows.

GPUI Kit provides `concentric_radius`, `enclosing_radius`, and `rounded_inside`. On the page, a
rounded parent sets `--outer` to its radius and `--inset` to its padding plus border. Children
use `--r-inner`. GPUI doesn't clip children to a rounded parent, so each fill inside a rounded
border needs its own radius.

Don't nest cards. Use shadows only for elements above other content. A subtle shadow separates
the composer from the transcript. The web page uses a line along the top instead.

Show selection with a fill on the item itself, never a bar at the side. A segmented selector
uses a bordered track in the window color. The chosen option is grey with a soft outline. The
web page's view switch has plain options and no track. The chosen option uses `--outline` over
`--muted-bg`.

Use 1 px hairline borders in `--line`. Draw each shared boundary on one side only.

Buttons and controls use a 2 px focus ring in `--ring` with a 2 px offset. Text fields instead
change their 1 px border to `--ring`. Clicking elsewhere in a card or popover removes focus from
its field.

## Keycaps

Show the entire chord in a single monospace keycap ("Ctrl+C", not a box per key). Keep it as
compact as readability allows. Often it belongs in a tooltip instead of the main view.

- Studio uses GPUI Kit's `Kbd` in tooltips and menus. Buttons with visible shortcuts include the
  keycap inside the button, as Reject and Approve do in the approval tray.
- On the web page, `kbd` gives each chord one keycap with a 2 px bottom border. Show it only on
  devices with a fine pointer that hovers.
- The terminal draws " Ctrl+O " as one keycap. Use reverse video in a terminal-colors theme and
  the surface color otherwise. The status line shows a few key hints ("Ctrl+C stop").

## Components

Each web component matches a GPUI Kit component and its variants.

| Web | GPUI Kit | Notes |
|---|---|---|
| `.btn` and variants | `Button` | See the table below |
| `.chip` | `Button` small ghost with a label, or `Tag` | Short state or choice in a bar |
| `.field` | `Input`, `InputGroup` | Pill on the web page, `md` in Studio |
| `Select` | `Select` | Anchor a floating list to the button above or below it, wherever there's more room. Match the command menu and its shadow. Filter long lists. Support arrows, Home, End, Enter, Esc, and typing a name |
| `.views` | `ButtonGroup` of ghost buttons | The chosen view outlined in `--outline` on `--muted-bg`, the others plain. A menu on phones |
| `.menu` | `PopupMenu` | Rows 32 px, a check slot on the leading side |
| `.popover` | `Popover` | `lg` radius, the popover surface, a shadow |
| `.answers` | Studio's answer panel | A non-modal panel above the message box. Limit height to 60 % of the screen and scroll the questions. Number questions within each ask, never by ID |
| `.record-box` | The terminal's settled ask | When any question settles, add the box below the question card's line without moving it. Use the panel shape with a hairline border. Show each settled question and its outcome |
| `.sheet` | `Sheet` | Open from the bottom on phones and centre on wide screens. Use a hairline in `--line` as for popovers |
| `.card` | `GroupBox` | Surface and hairline, no shadow |
| `.copy` | `Clipboard` | A ghost icon button. Under a message or reply it shows on hover or focus, and always on touch screens. A code block has one in its corner, after its language |
| `.jump` | Studio's new-lines marker | Show when the view isn't following and the end is off screen. Count lines of body text added below the bottom edge since the view last followed. Round up ("↓ 7 new lines"). With none, show "↓ end". Click to go to the end |
| `.thumb` | Studio's image tile | Fit the image within 160 by 120 px. Load it as it nears the view |
| `.md .table` | Markdown table | Size the table to its cells and scroll it horizontally inside its row as in Studio. Wrap cells past 40 characters. Hide the scrollbar if the table fits |
| `dialog.viewer` | `ImageViewer` | One image as large as the screen allows, with its name and size |
| `title` and `aria-label` | `Tooltip` | Required on icon-only buttons |
| `kbd` | `Kbd` | One key cap per chord, mono |

### Buttons

| Variant | When | Examples |
|---|---|---|
| Standard | An ordinary visible action | Retry, Copy link, Show all lines |
| Outline | An action that needs a boundary but less weight, beside a standard one | Move to background on a call |
| Primary | The one default action of a view, the one Enter takes | Send, Answer, Send answers |
| Ghost | Secondary actions in dense rows and bars | Hide, a status bar figure, a view switch |
| Icon | A well-known symbol with a frame | Send's arrow in its primary circle |
| Ghost icon | Toolbar and row actions | Settings, Expand, Copy, Close |
| Danger | A destructive commitment | Stop all workers, New key |

Use at most one primary button per view. Name the target of a destructive action and ask before
an irreversible action ("Delete…" names the session). Reserve links and the pointing hand for
web and email addresses. Buttons keep the arrow cursor. End the label with "…" if the button
opens a sheet or dialog.

Sizes are 24, 32, and 40 px. On touch screens a button's target is at least 40 px even when it
draws smaller.

## Icons

Lucide only (`IconName` in GPUI Kit, `lucide-leptos` on the web page). One icon per concept, used
the same way everywhere. An icon without a label always has an accessible name, and a tooltip
when its meaning, scope, or shortcut needs one.

| Concept | Icon |
|---|---|
| Settings | `Settings` |
| Workers, a worker | `Bot` |
| Stop (a turn, a job, a worker) | `Square` |
| Move to background | `ArrowDownToLine` |
| Copy, then copied | `Copy`, then `Check` |
| Send, Answer | `ArrowUp` |
| Expand and collapse the message field | `Maximize2`, `Minimize2` |
| A question | `MessageCircleQuestion` |
| The new-lines marker | `ArrowDown` |
| Close | `X` |
| Selected | `Check` |
| Disclosure | `ChevronRight`, `ChevronDown` |
| Warning, outside access | `TriangleAlert` |
| Failed | `CircleX` |
| Information | `Info` |
| Running (only where no shimmer shows) | `LoaderCircle` |
| Cache timer | `Timer` |
| The web page and its links | `Globe` |
| Theme | `Palette` |
| Attach | `Paperclip` |
| Shell, read, edit or write, list, search | `SquareTerminal`, `FileText`, `FilePen`, `FolderTree`, `Search` |
| Monitor, web, MCP, skill, another tool | `Activity`, `Globe`, `Plug`, `BookOpen`, `Wrench` |

Icons are 16 px in rows and bars and 18 px in the header, drawn with Lucide's 2 px stroke.

Calls, thinking, and call counts on the web page and in the terminal use text marks instead of
icons. Each starts with ▸. The marker turns down when opened. In Full, a successful call ends
with ✓ in
`--success` and a failed one with ✗ in `--error`. Quiet shows only ✗. The running call's spinner
uses two arcs of Lucide's loader circle half a turn apart so it turns without wobbling. Put a
rule in `--warn-mark` beside command output that contains a warning.

## States

| State | Treatment |
|---|---|
| Hover | The ghost background (`--secondary-hover`). Never the only cue, and only on devices that hover |
| Pressed | The same background, darker, at once |
| Open | A trigger stays pressed while its menu or popover is open |
| Focus | The focus ring above |
| Selected | On the web page, use `--muted-bg` and a thin inset outline. Elsewhere use `--tint` on the item itself |
| Disabled | `--secondary` fill and `--muted` text, no hover |
| Loading | The control keeps its place and label, and refuses a second press |
| Pending | A user's note the agent hasn't read is muted |
| Error | A line near the action that says what happened and what to do |

Reserve space for secondary actions so showing them on hover or focus doesn't shift the row.
Keep them visible on touch screens.

The first tooltip appears after 500 ms. While it's open, resting on a neighbouring control for
100 ms shows that control's tooltip. The open state ends 400 ms after the pointer leaves. Move
and resize the box over 80 ms without moving or clipping the text. Suppress tooltips over an
open menu or popover, including its trigger's tooltip.

## Motion

Use brief, subtle motion only for changes of state. Every state must be understandable without
motion. Reduced motion disables all animation. Follow the system setting or Studio's Settings ›
Appearance › Motion (System by default). The terminal has no motion switch.

| State | Motion |
|---|---|
| Working, thinking | Sweep a shimmer across the label every 2 s. On the web page and in the terminal, use a text-colored band about 60 % as wide as the muted label. In Studio, use a half-width of 30 % of the label and at most 12 frames per second. Use the text color in dark themes. In light themes, mix it 20 % toward the background |
| A call running | Spin on the row. Studio uses GPUI Kit's eased spokes and the web page uses two arcs, both at 1.2 s per turn. The terminal uses balanced braille frames ⣷⣯⣟⡿⢿⣻⣽⣾ at 100 ms each |
| Streaming text | Appears as it comes, with no fade. Smooth typing in text fields is on by default |
| A new row arriving | Appears in place. The view follows only where the reader chose to and nothing holds or caps it |
| The marker, End | Go to the end at once |
| Mouse wheel, touchpad, the keys that scroll | Move the lines in the frame they come, by whole device pixels, with no glide |
| Moving to the background, done, failed | The row changes in place, with no motion |
| Menus, popovers, the marker | A fade of 150 ms |
| Send and Stop trading places on the web page | A cross-fade of 150 ms |
| Copied | Cross-fade from the copy icon to a check in `--success` over 120 ms. Hold for a second, then fade back |
| The context ring | Its value changes smoothly |
| Sheets and panels | Appear without sliding, since a glide would lay out the transcript again every frame |

Don't use staggered entrances, pulses, bouncing, sliding panels, or animated layout. Motion
must never redraw surrounding content. Animate only `transform` and `opacity` on the web page.
In GPUI, use a paint effect that replays the last frame.

## Layout

| Width | Studio | Web page |
|---|---|---|
| Under 700 px (phones) | Sidebar and panels as sheets | Full width, 16 px margins (wider than a notch in landscape) |
| 700 to 1200 px | Sidebar docked, panels as sheets | Full width up to 820 px |
| From 960 px (web) or 1200 px (Studio) | Everything docked, column up to 46 rem | Column `min(max(820px, 76vw), 1100px)` |

Phones in landscape (height up to 500 px) get a 40 px header and a message field of three lines.
The web page uses the dynamic viewport height, and its field grows to six lines before it scrolls.

- Keep primary actions in view. The message field, Send, Stop, and the waiting question stay
  visible. On the web page, Stop replaces Send while a turn runs and the box is empty so the
  field never moves.
- Keep columns stable in dense lists. Right-align numbers in tabular figures and use color only
  for unusual states.
- Only the region that overflows scrolls. A scrollbar sits at that region's edge. On Windows,
  Linux, and Android it is thin and rounded and appears only when needed. Apple systems keep theirs.
- The web page doesn't refresh when pulled down and doesn't zoom on a double tap. Pinch zoom stays.

## Notices and status

- Omit "Live" and "Connected" badges and decorative dots. Keep meaningful dots like the
  info-colored dot for a session with news in the sidebar.
- Show only unusual states. The status bar shows Working and elapsed time only during a turn,
  the worker count only above 0, and plan usage only from 80 %. Show outside access and web page
  sharing only while enabled.
- Use one loading indicator per turn. Show Working in the status bar alongside the row for the
  current work. Announce "Working" once per turn to screen readers.
- A state takes one word where one fits ("Pending" for a note the agent hasn't read).
- If a setting fails to apply, explain why. Omit success messages.
- Omit hints that explain the obvious, like telling people their answers go to the agent.
- "Stopping the turn…" becomes "Stopped the turn." in place, and turn notices say who and what
  ("r1 reported").
- A mistyped command stays in the message box and says it's unknown.
- Notifications show the current session by default, with a Session | All selector.
- For caches that last at least 15 minutes, show an early reminder 5 minutes before expiry.
  Include the cost of letting the cache expire if known.
- With 1 minute left, show a countdown and Refresh. Show the costs of refreshing and letting
  the cache expire when available. If a question is open, replace Refresh with a message that
  answering keeps the cache warm.

## Questions, approvals, and confirmations

- Show each question in one place at a time. Open questions appear in the answer panel or a chip
  above the message box. The transcript card takes one muted line until a question settles. It
  then becomes a box showing each question's outcome.
- Open the answer panel automatically only when the message box is empty and no key has been
  pressed for about 2 s. Otherwise show a chip without taking keyboard focus.
- Number questions from 1 within each ask, never by ID. Put "Choose any" in muted text
  immediately after the question. Each question has choices, "You decide" with the agent's
  default, and an Other field.
- Esc or Answer in chat attaches the open questions to the message box ("Replying to 2 questions
  ×"). Show the answers in a chat bubble under the question card to identify them as the user's
  own words.
- Put approvals in a separate tray above the message field. Each row opens in place. For a
  batch, start with every row checked. Show one button with the counts ("Approve all", "Approve
  2, reject 1") and a Reject all button. Send the text in the message field with the answer when
  Include message is on. Studio binds ⇧⌘A and ⇧⌘R.
- Confirmations name what ends and what it costs. When switching between Chat and Agent, explain
  what changes and the cost of losing the cache ("about 180k tokens, ≈ $0.90"). Before
  continuing a worker with an expired cache, ask for confirmation and show the cost.
- "Don't ask again" is remembered only when the user picks the action that goes ahead.

## Keyboard

- Every action has a keyboard path. Esc backs out of the innermost layer and returns focus to what
  opened it.
- Enter sends by default. Mod+Enter and Shift+Enter are alternatives. The chosen chord must
  never also insert a newline. On the web page, Enter sends only on devices with a fine pointer
  that hovers. On touch screens it inserts a newline.
- ↑ on the first line and ↓ on the last walk the sent messages. Alt+↑ on an empty box edits the last
  one.
- Alt+Q (Option+Q on a Mac) opens the answer panel from anywhere. Alt+A opens the approval tray.
  Ctrl+B moves a running call to the background. In the terminal, Ctrl+O changes views and
  Ctrl+T opens the agent list.
- Use Ctrl+R for dictation in the terminal. In Studio and on the web page, click to toggle
  dictation or press for more than about 300 ms to use hold-to-talk.

## Text

Everything a user reads takes the fewest words that keep the meaning, as the built-in `prose` skill
asks.

- Labels are a word or two and don't repeat their surroundings.
- A state is named only when it's unusual, in one word where one fits ("Pending", "Failed").
- Sentences are plain, with no colons or semicolons joining clauses, no "Note:" prefixes, and no
  bold lead-ins.
- Errors say what happened and what to do ("Couldn’t send. Arko isn’t reachable.").
- Sentence case, the "…" character, and no final period on labels.
- The same thing has the same name in every interface, in the words Arko's commands use.

## Where the surfaces differ

The three interfaces share theme files, spacing and type scales, icons, principles, wording, and
names. The medium accounts for the differences below.

| | Studio | Web page | Terminal |
|---|---|---|---|
| Spinner | Eased spokes, 1.2 s a turn | Two arcs, 1.2 s a turn | Braille, 100 ms a frame |
| Shimmer | Band half-width 30 %, 12 fps | Band 60 % wide, to the text color | Band 60 % wide |
| Message field | `md` corners | A pill, round even at radius 0 | A line with a prompt |
| Shortcuts | In tooltips and menus | Hints on devices that hover | In the status line |
| A row's secondary actions | On hover or focus | On hover or focus, always on touch | None |
| Panels | Docked from 1200 px, sheets below | Sheets at every width | In place |
| Reduced motion | System or Settings | System | None |
| Row markers | Under the Working spinner | In the spinner's column, 10 px wide | At the left edge, two columns before the agent's text, as the spinner is |
