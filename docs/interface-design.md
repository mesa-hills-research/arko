# Interface design

Arko has three interfaces, Arko Studio (GPUI and GPUI Kit), the web page (Rust and Leptos, in
`web/`) and the terminal view (termelon). This guide keeps them one product. It follows GPUI Kit's
[design guide](https://github.com/mesa-hills-research/gpui_kit/blob/main/website/docs/design-guides.md),
and where the two differ for Arko, this guide wins. When something isn't covered, do what Studio
does. Every choice here has a reason, and a change to a rule comes with a rendering of what it
changes.

## Principles

1. The transcript is the product. Chrome stays small and carries only what the user acts on.
2. Show what is unusual, not what is normal. A failed call, a waiting question, outside access or a
   cache about to lapse shows. "Connected" and "Live" don't.
3. Nothing moves under the reader. Streaming never shifts what is being read, the view follows the
   bottom only while the reader is there, and a finished row never changes height.
4. Disclose progressively. Details are one click or tap away, never a toolbar of settings, and
   never more than two levels deep.
5. Everything works from the keyboard, focus always shows, and Esc closes the innermost layer.
6. Theme tokens only. No raw colors, radii or spacing in feature code.
7. Motion carries state and nothing else (see [Motion](#motion)).
8. Few words (see [Text](#text)).
9. The same thing has the same words and the same shape on every surface. When two surfaces
   differ, one of them is wrong.

## Transcript rows

The transcript has three views. Full shows every call as its own row. Quiet merges neighbouring
calls into a row that says what they did ("Read 4 files in src/tui", "Ran 2 commands (rg, sed)").
Messages shows the text and one line per turn ("▸ 8 tool calls") that opens to the turn's work as
Quiet shows it. The three views share one model of a row.

What is said (the user's message, the agent's text) is bright, in the body size, and stands apart.
The agent's work (its calls, its thoughts, its workers' lines and Arko's notices) is a quiet list
of single lines under it.

- Everything shows where it happened, at every level, so "above" always means "before".
- Closed, every item of work is one line at any width. Its words are cut to fit with "…", and its
  outcome stays whole ("(24 passed)", "· running", ✗). A cut line opens to the rest. In Quiet a row
  of one call opens to the call as written, unless its detail already says it whole.
- A row's line is its words and its outcome, nothing else. In Quiet the words are a sentence in
  the past tense ("Read engine.rs", "Messaged r3"), or the present while the call runs ("Running
  cargo build · 41s"). In Full they are the call as written ("read src/engine.rs:100-112"). The line
  carries no quote or preview of what the call held.
- The outcome is news only. A test run's count ("(24 passed)"), "no results", a job's or a
  monitor's state ("· running", "· finished"), a spinner and a timer while a call runs. In Quiet a
  success shows nothing, since the past tense says the call ended, and a failure shows one ✗ at the
  right of the row. In Full the line ends with ✓ or ✗ and the outcome's words ("✓ 13 lines",
  "✗ exit 101"). A job's row says its state, never its ID.
- A row holds calls of one kind that follow one another, or the reads and changes of one file, and
  its title names every kind it holds ("Read transcript.rs and made 3 edits"). A failure, a test run,
  a call of another kind and anything said end a row, and so does a row of one call the reader
  opened.
- Opening a row shows the call's content, which is its result in the form that fits the tool. It
  sits directly under the row, with no call line between them.

| Call | Content when opened |
|---|---|
| Read | The lines read, numbered as the tool numbered them, the numbers muted |
| Edit | The diff, with its context lines, removed lines on the error tint and added ones on the success tint |
| Write | The file's first lines |
| Command, test run | Its output. In Full the output shows under the line without opening |
| Search | The hits |
| List | The entries |
| Message to a worker | The message |
| Wait | The mail that came |
| Worker start | The task, muted (in the terminal it is the worker's row, and on the page a worker started at once has the worker's line instead) |
| Note | The note's text |
| MCP call | The arguments, then the result |
| Monitor, terminal | One muted line with what the words left out (the whole command and its settings) |
| Skill | The skill's text |
| Any other tool | Its result, muted |

- Detail is the exception, and it is one muted line. Where the words leave out something the
  reader may need (a command's variables, its folder or its other lines, a long search), that whole
  thing shows as one muted line above the content. Never a list of labelled parameters, and never
  the path or target the words already said.
- A merged row opens to one Full line per call, muted, with its outcome, and each of those opens to
  its content. Two levels at most, the row, then what it holds on its rail, then a call's content.
- Status and controls live on the row's line only. Stop, Move to background, the timer and the
  spinner appear once per call, whatever is open.
- A row has a triangle exactly while opening shows something. One with no content and no detail
  has none (in the terminal, a dot in its place), also while its call runs, and gains ▸ in the same
  column when its result comes. Long content shows its first 16 lines as they show on screen, a
  line that wraps counting as each of its rows, and one line that says how many more there are
  ("… 97 more lines"), which opens the rest. That line is muted text on every surface. It never
  stands for one line, so content of 17 lines shows whole. A preview's code keeps the colours it
  has in the whole. Opened, that line keeps its place on screen as "↑ show the first lines
  only", and the rest comes in above it, so the content's end shows with the control that closes
  it. Closing keeps the line in place again.
- A row never moves. It keeps its place, its calls and its height once shown, and opening it adds
  below it. A row's words change in place while calls join it, and only the last row of a run takes
  new calls.
- A call shows only once its row is known, so it never shows on one row and then moves to another.
  A long call (a command, a wait, an MCP call) that the last row would take shows nowhere while it
  runs, for up to a second, and Working… stays at the end meanwhile. Ending within that second with
  nothing after it, it joins the row, and calls of its kind that came beside it wait with it,
  whichever ends first. Once it runs past the second, or anything else comes after it, it stands
  on a row of its own for good, also in a restored session. A call's own failure never moves it,
  and only the calls after a failure start a row of their own.

### Thoughts

- A thought is the agent's words to itself, muted and italic in the text column, with no label,
  marker or timer. Closed it is its first line, ending with "…" where it leaves something out, and a
  click, a tap or Enter shows the whole. One that fits on its line has nothing to open. It looks the
  same in Quiet, in Full, inside a row and in a worker's view.
- A thought between two calls of one Quiet row sits inside that row, between them, so a closed row
  hides only what happened between its first call and its last. Every other thought is a line of its
  own. The last one stands at the end until the next call comes, and goes in the row above if that
  call joins it or waits to join it, where it stays should that call stand. A row that holds a
  thought opens as a merged row does. One the reader opened stays where it is, and the next call
  starts a row of its own.

### Workers in the terminal

- A worker's start is one row, where the call was, in every view. Until the worker has an ID the
  row says the task's first line and "starting" with its timer, with the columns the ID will take
  left blank. Then the ID comes into them, so the words don't move, and the row says how the
  worker stands ("running", "queued", "failed" or "stopped"), its calls from the first, and how
  long it has run ("r1 Fix the flaky test · running · 3 tool calls · 41s"). A worker that finished
  says no state, and its report is a row of its own where it came ("r1 reported").
- The ID, the state, the count and the time always show. On a narrow screen the title gives way to
  them, cut down to eight columns and then left out ("r1 · running · 6 tool calls · 1m" at 40
  columns). A message's row keeps the worker's ID in its place.
- A click opens the row to the task.
- A start that failed has ✗ at its right. One with nothing to open says how it ended ("stopped",
  "interrupted"), and one with a reason opens to it.
- A message that sets a worker that ended going again is that worker's row from then on ("Messaged
  r2 · running · 3 tool calls · 52s"). Only a worker's latest row says how it stands, so its
  earlier rows keep its ID and title alone.
- A worker that goes on with no earlier call of its lead's in that turn to stand for it (one the
  user messaged, one that left the queue in a later turn) has a line of its own, with · in the
  marker column. A click on it opens the worker's own view.
- Messages shows these rows, and counts the agent's other calls.
- The worker's own view also opens from the agent list (Ctrl+T, then Enter or a click) and with
  /watch. The list keeps a worker for five minutes after it ends.
- The web page and the app keep the worker's own line under its start.

### Markers, the live line and gaps

- There is one marker column and one text column. ▸ opens, ▾ is open, · is a call with nothing more
  to show (the terminal only), the spinner marks the one line that is live, ▎ is the user's message
  and ✗ a failure at the right of the line. The agent's text and its thoughts have no marker.
- In the terminal markers stand at the left edge and words two columns in. An open row's rail hangs
  from its marker, a merged row's inner markers stand two columns in, and their words, content and
  thoughts four in. On the page the marker column is 10 px wide, words start 16 px in, the rail is
  2 px wide under the marker's centre, and inner words and content start 32 px in.
- Exactly one line is live. While the agent waits on its model it is "Working…". While it thinks it
  is the thought itself, whose words grow in place. While a call runs, its row says so with its
  timer, and there is no Working line beside it, unless rows came after it. While a call waits to
  join the row before it, showing nowhere yet, the line stays "Working…". The spinner turns in the
  marker column.
- The space between rows comes from one table, `src/remote/spacing.rs`, which the terminal and
  the page read. A row's class is what it draws (the user's message, what is said, a
  worker's card, a line of work, an open line, what an open line holds, the line after a turn), and
  the step above it comes from the row above. Lines of work stack. What is said and cards stand
  apart from their neighbours, and so does what follows anything open, also on a rail. An exchange
  starts with the user's message and ends with the line after a turn, so a turn stands before the
  one and after the other. Opening a row never changes the space above it, so opening or closing a
  fold leaves the gaps above it as they were, in all three interfaces. The item and what follows it
  grow downward, as a file tree does, and so does what opens by itself (a command's output in the
  Full view, a thought shown whole as it streams).
  A rail never starts or ends with a gap. The scroll rules below keep the opened line in view.
  A command that ends with nothing to show, or a thought that ends on its one line, stacks again,
  and the gap below it goes.
- Each surface sizes the steps. On the page stack is 4 px, apart 12 px and turn 24 px, between
  line boxes and the edges of what is drawn, one margin above each row and none that collapse. In
  the terminal stack is no blank row, and apart and turn are one each, since the user's bar sets an
  exchange apart. A row is the terminal's smallest step, so a code run's code has a half row of the
  editor surface above it (▄) and below it (▀), which hold it half a row inside the surface and the
  surface half a row from the lines around it, at the top as at the bottom. Where the surface shows
  in the background's colour (the `terminal` theme, and some themes in 256 colours) and with ASCII
  symbols there are none.
- The header and the message box stand where a row of their neighbour's kind would. Under the last
  row there's the gap one more row of its kind would have, and above the first the gap a row of
  its kind would have above it, em box to em box on the page (a line's half-leading added, none
  where the edge is drawn). The terminal draws nothing above its first row, so it starts at the
  screen's top, and on a screen of one row that row shows text rather than the blank under it.
- Working… is a line of work, so it runs on from a call, a notice or a worker's line, stands apart
  from what was said, from anything open and from a message waiting to be read, and has a stack
  below it before the message box (in the terminal no blank row before the status line). A message waiting to be read waits under the
  agent's output, and Working… stands below it, so the message keeps its row as Working… comes and
  goes and as the agent reads it.
- A framed block (a bubble, a worker's card, a report, a question's record) holds what it says
  12 px from its frame to the ink, top and bottom. Its first and last lines start at its padding,
  em box to the frame, unless what is there is drawn (a code block, a table, a quote).
- In the terminal and on the page the reader chooses to follow the end or to read, and only their
  own way toward or away from the end changes that. A scroll up or Home that moves a line, or
  Ctrl+G's line going above the screen, chooses to read, even with the end in sight, so what comes
  next doesn't move the lines they went back to. A scroll down that reaches the end, End, Esc, the
  "↓ N new lines" marker and sending a message choose to follow. A press holds the view while the
  button or the finger is down. When it lets go, a selection it made in the transcript (a drag, a
  double or triple click, a long press) chooses to read, so the selection stays where it is, and
  otherwise a follower catches up with the end that output took off the screen meanwhile. A click,
  a fold, another view or losing the focus leaves the choice as it was. Every frame of a follower
  that nothing holds or caps follows. In the terminal that is the end down to its blank row, and
  the marker goes by the end's last line. On both surfaces, opening any row while following pushes
  the lines up to keep the end in view. If the opened content would push its control above the
  top, the view stops with the control at the top and "↓ end" below. That caps the view until the
  row closes, leaves the transcript or the end shows again, also through other views and a
  worker's, where the follower comes back to it. In the terminal it also ends when another width
  fits the row's lines, so nothing closes it. The marker counts new output, not the content the
  reader opened. Closing the row returns to the end, including output that arrived while it was
  open. Any other follower coming back from a worker's view comes back to the end. While following, the end
  stays at the bottom unless the whole transcript fits. When Working… goes, a line wraps shorter
  or a turn ends, the lines come down by the space the transcript lost. When the view gets taller,
  the lines come down with its bottom edge. Otherwise nothing above moves down as the agent works,
  but for an open call's
  content as it comes. A command's output in Full, and a code run's calls and its result
  wherever the run is open, go in under the call, and rows that came after it go down by as many
  rows. A fold closed, by a follower or a reader, leaves no blank below the end while rows are
  hidden above. Every line comes down by the blank it would leave, so the end is on the last row,
  as before the fold opened. A content's door keeps its place as it opens and closes, unless
  the transcript's start would come below the top row. Reading with the end in sight, an end that gets
  shorter leaves blank rows below it, so the lines the reader went back to stay. A scroll down,
  End, Esc, the marker or sending follows and brings the end down to the last row, and another
  view brings it down while the reader reads on. A scroll down otherwise stops where the end
  reaches the last row. A panel below the transcript that opens and closes again puts every line back on its
  row. Reading, a view that gets taller (a panel below that closed) keeps the blank below the end
  the reader had before it got shorter, and the main view has the blank it had when the reader
  left it for a worker's. Where there would be more while rows are hidden above, earlier rows show
  at the top instead, the lines being read come down by as much, and the reader reads on. Reading, the row at the top keeps its text through streaming, folds elsewhere,
  another width and another view, and output fills the blank rows. Once it passes the bottom row,
  the marker counts the new rows below the last row. A reader's fold opened or closed, with a
  click or a key, otherwise keeps its line on its row.
  The page reads these rules in device pixels. It applies the wheel, a touchpad and the keys that
  scroll the transcript itself, in the frame they come, with no glide and no bounce at either end,
  and its marker counts lines of body text.
- A message's tag says how it was delivered, such as "pending", "queued" or "answer". In the
  full-screen terminal, a tag that fits beside a one-row message goes at the right. Otherwise it
  goes under the last row. The line prompt echoes messages from the page with `web >` in place of
  its usual prompt.
- On the page and in Studio, the line after a turn (its time and cost) is left-aligned with the text.
  The terminal shows a turn's time and cost in its status bar instead.
- Content ends where it ends. A final table or code block has no gap below it, and a reply's actions
  sit at the same distance from any last block.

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

Colors come from GPUI Kit's theme files in `themes/`, the same files and names in every interface.
Studio reads them through `cx.theme()`, the terminal through `tui::theme::Roles`, and the web page
as CSS variables that `web/theme-css` writes. Each variable takes the first token a theme sets.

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
| `--switch-off`, `--switch-thumb` | `switch.background`, `switch.thumb.background` | A switch that is off, and its knob |
| `--thumb`, `--thumb-hover` | `scrollbar.thumb.background`, `…hover.background` | Scrollbars |
| `--popover`, `--popover-text` | `popover.background`, `popover.foreground` | Menus, popovers, sheets |
| `--outline` | `input.border` where it isn't `border`, else `muted.foreground` mixed half into `border` | A chosen segment's outline, a medium grey |
| `--muted-bg` | `muted.background`, `secondary.background` | A chosen segment's fill |
| `--radius`, `--radius-lg` | `radius` (6), `radius.lg` (8) | See [Shape](#shape) |
| `--syn-…` | `highlight.syntax.…`, else its first word's (`string.escape` takes `string`) | Code's highlighting |

A theme that sets none of a variable's tokens takes the default theme's of the same mode, except a
syntax style, which shows in the code's own color. A gradient gives its first color. The defaults
are macOS Classic Light and Dark, which follow the system's setting. A theme being chosen previews
after a 350 ms rest, with a one-time notice that previews can flash. The web page keeps a chosen
theme in the browser's localStorage and loads the other themes' variables only once one is chosen.

The terminal colors code with the same `highlight.syntax` styles, chosen the same way, in 24-bit
color or the nearest of xterm's 256, as it paints its other colors. A diff's removed and added lines
take the error and success colors faintly over the background, and the code's colors are shaded
until they read there. The `terminal` theme, which keeps the terminal's own colors, shows code in
the text's color, and so does a terminal with 16 colors or `NO_COLOR` set.

A theme paints every cell of the terminal, and the terminal's own background is set to the theme's
(OSC 11) while the view runs, so the margin most terminals keep around the cells (a few pixels in
VTE, 8 in Windows Terminal) shows no frame of the profile's color. That's only where the terminal
reports its background (OSC 11), so not in the classic Windows console, tmux or GNU screen. Arko
puts the terminal's own back as it was at start when it quits, stops, breaks or gets a signal, on
Windows also at Ctrl+Break or when the console closes, and for the `terminal` theme. A color a
shell's theme set over the profile's stays set. After `kill -9`, `printf '\e]111\a'` puts it back. Ptyxis takes the color but draws its own
background behind the cells, so its margin keeps the profile's color.
`gsettings set org.gnome.Ptyxis disable-padding true` takes the margin away.

Every color on the page is one of these tokens. Something brought over from another interface or
an earlier page keeps its shape but not its colors. It takes the token that means the same thing
there, so it follows the chosen theme. The one fixed color is the white behind a QR code, which
reads only dark on light.

Status colors only carry their meaning, and never alone. A failed call has its red mark and the
word ("exit 1"). What needs attention takes the warning color, such as an "API Error" line or
"every project" in an approval. Contrast follows GPUI Kit's levels (text 4.5, a control's state
3.0, input borders 1.4, selection 1.2, dividers 1.12, hover 1.05) in all of the kit's themes, which
`script/themes check` in the kit measures. Find matches reach 4.5 on plain text, and code blocks
sit on the editor surface with a hairline.

## Scale

Spacing goes 2, 4, 8, 12, 16, 24 and 32 px (GPUI Kit's `xxs` to `xxl`). Parts of one control are
4 apart, related controls 8, groups in a section 16, sections 24. A component owns its padding,
and its parent owns the gaps between components. Gaps meant to be equal are equal to the rendered
pixel. One pixel off is a defect.

Type sizes are 12, 13, 14, 16, 18 and 20 px, with 16 px body text. The web page's fields are
16 px so iOS doesn't zoom on focus. Users choose the family, the size and the zoom.

| Use | Face |
|---|---|
| Interface and prose | Work Sans in Studio, bundled as a variable font. The system's UI font on the web page |
| Code, tool lines, worker IDs, paths, shortcuts | JetBrains Mono, bundled in Studio and on the web page |
| Figures that line up (cost, time, tokens, counts) | Tabular figures, aligned right |

Headings in a reply stay small. Markdown's levels 1 and 2 show at body size in bold. Times are
12-hour in the local zone with its name ("Resets at 8:00 PM MDT"), with summer time named.

### Ink

Things align by their ink (the pixels actually drawn) rather than by their boxes. A line box holds
leading above and below the letters, and a Lucide icon's 24-unit viewBox leaves space around its
strokes, so boxes that line up can leave the shapes a pixel or two apart.

- Align on the centre of the ink or on its bottom, which for text is the baseline. An icon beside a
  label centres its strokes on the label's capitals, from cap height to baseline, or stands its
  strokes on the baseline.
- Padding runs from the ink. A label counts as its cap height down to its baseline, so a button
  has as much space above its capitals as below its baseline, and an icon button measures from the
  icon's strokes.
- Something between two neighbours is centred in the space between their ink. The title in a
  worker's header sits midway between the last letter of the worker ID and the strokes of the close
  button's X.

On the web page a label's box is trimmed to its ink with `text-box: trim-both cap alphabetic` (the
`text-box-trim` and `text-box-edge` properties). Studio takes the same edges from GPUI's font
metrics (`cap_height`, `ascent`, and `descent`). An icon's offsets come from where its strokes
fall. Check alignment on screenshots at 1× and 2×, reading each edge from the drawn pixels. Edges
and centres meant to match agree within 0.5 px.

In the terminal the cell is the unit, and the terminal's font draws inside it, so things align by
column and row. Padding is whole cells, and something between two neighbours has as many blank
cells before it as after it, with any odd cell after it.

## Shape

| Tier | Value | Used for |
|---|---|---|
| `sm` | radius ÷ 2 (3 px) | Inline code, small tags |
| `md` | radius (6 px) | Buttons, menu rows, user messages, code blocks |
| `lg` | radius.lg (8 px) | Cards, popovers, menus |
| `xl` | radius × 2 (12 px) | Sheets, docked blocks |
| `full` | a pill or circle | The message field (40 px tall, 20 px radius), round icon buttons |

A theme with radius 0 (Windows) squares every tier, `full` included, but for the web page's message
field and its send button, which stay round so they match. The terminal draws rounded corners for a
theme with a radius and square ones for radius 0, in the symbols the terminal shows.

Nested shapes are concentric. The inner radius is the outer one minus the inset, with a floor for
rows and tiles, `max(outer − inset, min(3 px, outer ÷ 2))`, so menu rows, select rows and image
tiles come out at 3 px like the command menu's rows. GPUI Kit has `concentric_radius`,
`enclosing_radius` and `rounded_inside`, and on the page a rounded parent sets `--outer` (its
radius) and `--inset` (its padding plus border), and its children take `--r-inner`. GPUI doesn't
clip children to a rounded parent, so every fill inside a rounded border needs its own radius.

No cards inside cards, and shadows only on what sits above other content. The composer's subtle
shadow sets it apart from the transcript, and on the web page a line along its top does. Selection
is a fill on the item itself, never a bar at its side. A segmented selector is a window-colored
track with a border and the chosen option in grey with a soft outline. The web page's view switch
has no track, plain options and the chosen one outlined in `--outline` on `--muted-bg`.

Borders are 1 px hairlines in `--line`. A region's boundary belongs to one side only.

Focus rings are 2 px of `--ring` with a 2 px offset on buttons and controls. A text field shows
focus by its 1 px border turning `--ring`, with no ring outside it. Clicking elsewhere in a card or
popover takes focus away from its field.

## Keycaps

A shortcut shows as one key cap for the whole chord ("Ctrl+C" together, not a box per key), in
the mono font, as compact as stays readable, and often in a tooltip rather than in the main view.
Studio uses GPUI Kit's `Kbd` in tooltips and menus, and a button that carries its shortcut shows it
as a cap inside the button, as Reject and Approve do on the approval tray. The web page's `kbd` is
one cap per chord with a 2 px bottom border, shown only on devices with a fine pointer that
hovers. The terminal draws " Ctrl+O " as one cap, reversed in a terminal-colors theme or on the
surface color otherwise, and shows a few key hints in the status line ("Ctrl+C  stop").

## Components

Each web component matches a GPUI Kit component and its variants.

| Web | GPUI Kit | Notes |
|---|---|---|
| `.btn` and variants | `Button` | See the table below |
| `.chip` | `Button` small ghost with a label, or `Tag` | Short state or choice in a bar |
| `.field` | `Input`, `InputGroup` | Pill on the web page, `md` in Studio |
| `Select` | `Select` | A button whose list floats over the page, anchored to it, below or above it where there's more room, drawn as the command menu with its shadow, and a filter for a long list. Arrows, Home, End, Enter, Esc and typing a name work |
| `.views` | `ButtonGroup` of ghost buttons | The chosen view outlined in `--outline` on `--muted-bg`, the others plain. A menu on phones |
| `.menu` | `PopupMenu` | Rows 32 px, a check slot on the leading side |
| `.popover` | `Popover` | `lg` radius, the popover surface, a shadow |
| `.answers` | Studio's answer panel | Above the message box, non-modal, at most 60 % of the screen with its questions scrolling, numbered in their ask, never by id |
| `.record-box` | The terminal's settled ask | Under a question card's line once any of its questions is settled, so the line keeps its place. Boxed as the panel is but in the hairline, each settled question with its outcome |
| `.sheet` | `Sheet` | From the bottom on phones, centered on wide screens, with a hairline in `--line` as the popovers have |
| `.card` | `GroupBox` | Surface and hairline, no shadow |
| `.copy` | `Clipboard` | A ghost icon button. Under a message or reply it shows on hover or focus, and always on touch screens. A code block has one in its corner, after its language |
| `.jump` | Studio's new-lines marker | Shows while the view doesn't follow and the end is off the screen. Says "↓ 7 new lines", the lines of body text that came below the bottom edge since the view last followed, rounded up, or "↓ end" with none. A click goes to the end |
| `.thumb` | Studio's image tile | 160 by 120 px, the image contained in it, loaded as it nears the view |
| `.md .table` | Markdown table | Keeps the width its cells ask for and scrolls sideways inside its row, as in Studio. A cell wraps past 40 characters. A table that fits has no scrollbar |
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

A view has at most one primary button. A destructive action names what it ends and asks first
when it can't be undone ("Delete…" names the session). Links are only for web addresses and
email. Buttons that open a sheet or dialog end with "…". Buttons keep the arrow cursor, and the
pointing hand is only for links.

Sizes are 24, 32 and 40 px. On touch screens a button's target is at least 40 px even when it
draws smaller.

## Icons

Lucide only (`IconName` in GPUI Kit, `lucide-leptos` on the web page). One icon per concept, used
the same way everywhere. An icon without a label always has an accessible name, and a tooltip
when its meaning, scope or shortcut needs one.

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

The web page's and the terminal's calls, thinking and call counts use text marks rather than icons.
▸ starts each one and turns down as it opens. In Full a call's line ends with ✓ in `--success`
once it succeeded or ✗ in `--error` once it failed, and in Quiet only ✗ shows. A running call has
the spinner, Lucide's loader circle as two arcs half a turn apart, so it turns without wobbling. A
command's output that warns has a rule in `--warn-mark` beside it.

## States

| State | Treatment |
|---|---|
| Hover | The ghost background (`--secondary-hover`). Never the only cue, and only on devices that hover |
| Pressed | The same background, darker, at once |
| Open | A trigger stays pressed while its menu or popover is open |
| Focus | The focus ring above |
| Selected | `--tint` fill on the item itself, never a side bar |
| Disabled | `--secondary` fill and `--muted` text, no hover |
| Loading | The control keeps its place and label, and refuses a second press |
| Pending | A user's note the agent hasn't read is muted |
| Error | A line near the action that says what happened and what to do |

A row's secondary actions appear on hover or focus in space the row already has, so nothing
shifts, and stay visible on touch screens. Tooltips first show after 500 ms. While one is open a
neighbour's shows after 100 ms of rest, the open state ends 400 ms after the pointer leaves, and
the box moves and resizes over 80 ms with the text never moving or clipped. No tooltip shows over
an open menu or popover, its own trigger's included.

## Motion

Motion is for a change of state. It is quiet, short and never decorative, and it stops entirely
with reduced motion (the system setting, or Studio's Settings › Appearance › Motion, with System as
the default). The terminal has no switch for it. Nothing needs motion to be understood.

| State | Motion |
|---|---|
| Working, thinking | A shimmer across the label, one sweep every 2 s. On the web page and in the terminal a band about 60 % of the label wide, in the text color, sweeps over the muted label. In Studio the band's half-width is 30 % of the label and its color the text's mixed 20 % toward the background (light themes) or the text color (dark ones), at most 12 frames a second |
| A call running | A spinner on its row. Studio's is GPUI Kit's eased spokes at 1.2 s a turn, the web page's two arcs at 1.2 s a turn, the terminal's the balanced braille frames ⣷⣯⣟⡿⢿⣻⣽⣾ at 100 ms each |
| Streaming text | Appears as it comes, with no fade. Smooth typing in text fields is on by default |
| A new row arriving | Appears in place. The view follows only where the reader chose to and nothing holds or caps it |
| The marker, End | Go to the end at once |
| Mouse wheel, touchpad, the keys that scroll | Move the lines in the frame they come, by whole device pixels, with no glide |
| Moving to the background, done, failed | The row changes in place, with no motion |
| Menus, popovers, the marker | A fade of 150 ms |
| Send and Stop trading places on the web page | A cross-fade of 150 ms |
| Copied | The copy icon cross-fades to a check in `--success` (120 ms), which holds for a second, then fades back |
| The context ring | Its value changes smoothly |
| Sheets and panels | Appear without sliding, since a glide would lay out the transcript again every frame |

Not allowed are staggered entrances, pulses, bouncing, sliding panels and animated layout.
Something that moves never redraws the content around it. On the web page only `transform` and
`opacity` animate, and in GPUI an animation is a paint effect that replays the last frame.

## Layout

| Width | Studio | Web page |
|---|---|---|
| Under 700 px (phones) | Sidebar and panels as sheets | Full width, 16 px margins (wider than a notch in landscape) |
| 700 to 1200 px | Sidebar docked, panels as sheets | Full width up to 820 px |
| From 960 px (web) or 1200 px (Studio) | Everything docked, column up to 46 rem | Column `min(max(820px, 76vw), 1100px)` |

Phones in landscape (height up to 500 px) get a 40 px header and a message field of three lines.
The web page uses the dynamic viewport height, and its field grows to six lines before it scrolls.

- What's primary is reachable without hunting. The message field, Send, Stop and the waiting
  question are always in view. On the web page Stop takes Send's place while a turn runs and the
  message box is empty, so the field never moves.
- Dense lists stay calm. Rows keep stable columns, numbers align right in tabular figures, and
  only unusual states take color.
- Only the region that overflows scrolls. A scrollbar sits at that region's edge. On Windows,
  Linux and Android it is thin and rounded and appears only when needed. Apple systems keep theirs.
- The web page doesn't refresh when pulled down and doesn't zoom on a double tap. Pinch zoom stays.

## Notices and status

- No "Live" or "Connected" badges and no decorative dots. A dot that means something stays, such as
  the sidebar's dot in the info color for a session with news.
- A state shows only when it's unusual. The status bar has Working and its time only while a turn
  runs, a worker count only above 0, plan usage only from 80 %, and outside access or a shared web
  page only while on.
- One loading indicator per turn, the status bar's Working plus the row of whatever runs. A screen
  reader hears "Working" once per turn.
- A state takes one word where one fits ("Pending" for a note the agent hasn't read).
- A setting that took shows nothing, and one that failed says why.
- No row explains the obvious, such as a hint that answers go to the agent.
- "Stopping the turn…" becomes "Stopped the turn." in place, and turn notices say who and what
  ("r1 reported").
- A mistyped command stays in the message box and says it's unknown.
- Notifications show the current session by default, with a Session | All selector.
- Cache reminders come 5 minutes before expiry and at 1 minute with a countdown and Refresh, and
  they give both costs.

## Questions, approvals and confirmations

- A question shows in one place at a time. While it's open it's in the answer panel or a chip above
  the message box, and its card in the transcript is one quiet line. Once one settles, the card
  becomes a boxed record with each question's outcome.
- The answer panel opens by itself only while the message box is empty and no key was pressed for
  about 2 s. Otherwise a chip waits and leaves the keyboard alone.
- Questions are numbered from 1 within each ask, never by id. "Choose any" sits muted right after
  the question's words. Each has its choices, "You decide" with the agent's default, and an Other
  field.
- Esc or Answer in chat attaches the open questions to the message box ("Replying to 2 questions
  ×"). The user's answers show as a chat bubble under the question card, so they read as the user's
  own words.
- Approvals have their own tray above the message field, one row per request that opens in place. A
  batch has a checkbox per row, all ticked, and one button that counts ("Approve all", "Approve 2,
  reject 1"), plus Reject all. Text in the message field goes with the answer when Include message
  is on. Studio binds ⇧⌘A and ⇧⌘R.
- A confirmation names what it ends and what it costs. Switching between Chat and Agent says what
  changes and what the lost cache costs ("about 180k tokens, ≈ $0.90"), and continuing a worker
  whose cache expired asks first and gives the cost.
- "Don't ask again" is remembered only when the user picks the action that goes ahead.

## Keyboard

- Every action has a keyboard path. Esc backs out of the innermost layer and returns focus to what
  opened it.
- Enter sends by default, with Mod+Enter and Shift+Enter as options, and the chosen chord never also
  adds a new line. On the web page Enter sends only on devices with a fine pointer that hovers, and
  on touch screens it makes a new line.
- ↑ on the first line and ↓ on the last walk the sent messages. Alt+↑ on an empty box edits the last
  one.
- Alt+Q (Option+Q on a Mac) opens the answer panel from anywhere, Alt+A the approval tray, and
  Ctrl+B moves a running call to the background. In the terminal Ctrl+O switches the view and Ctrl+T
  reaches the agent list.
- Dictation is Ctrl+R in the terminal. In Studio and on the web page a click toggles it and a press
  held past about 300 ms is hold-to-talk.

## Text

Everything a user reads takes the fewest words that keep the meaning, as the built-in `prose` skill
asks.

- Labels are a word or two and don't repeat their surroundings.
- A state is named only when it's unusual, in one word where one fits ("Pending", "Failed").
- Sentences are plain, with no colons or semicolons joining clauses, no "Note:" prefixes and no
  bold lead-ins.
- Errors say what happened and what to do ("Couldn’t send. Arko isn’t reachable.").
- Sentence case, the "…" character, and no final period on labels.
- The same thing has the same name in every interface, in the words Arko's commands use.

## Where the surfaces differ

They share the theme files, the spacing and type scales, the icon set, the principles, the words
and the names of things. These differences come from the medium.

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
