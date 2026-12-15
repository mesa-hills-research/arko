# The agent's questions

The main agent uses `ask_user` when only you can make a decision. It waits for your answer. A
question can include suggested answers and a default you can choose with "You decide".

The agent can pass `wait: false` only for work your answer couldn't change, like reading or
investigating. While a question is open, the agent must not use the default to write or delete
files, spend money, start workers, or follow a preference, design, or scope.

Requests for approval go to the [approval tray](approvals.md) instead. Examples include adding
an MCP server, saving a skill or worker profile, and starting a worker billed per token.

## Answering in the full-screen view

New questions open the answer panel above the message box unless you're typing or replying to
other questions. In that case a chip shows a message like "Arko asks 2 questions". Press Alt+Q
to open the panel. Questions asked together are numbered 1, 2, 3. A single question has no
number. If you can select several suggestions, "Choose any" follows the question.

The panel shows one question at a time, then a summary. Review or change your answers before
sending them. Unanswered questions stay open.

| Key | In the answer panel |
|---|---|
| 1 to 9 | Pick a suggested answer or "You decide" (use the agent's default). A single choice advances automatically. In the summary, open that question to change your answer |
| ↑, ↓ | Move between choices and Other, or between rows in the summary |
| Space | Toggle the highlighted choice |
| Tab | Advance without selecting another choice. After the last question or an edit, return to the summary |
| Shift+Tab | Go back one question, or to the last question from the summary |
| Typing | Enter your own answer in Other. You can type immediately if there are no suggested answers |
| PgUp, PgDn | Scroll a long question |
| Enter | Accept the answer and advance. In the summary, edit the highlighted answer or send your answers with Send selected |
| Esc | Answer in a message instead. The questions open now go with your next message ("Replying to 2 questions"), and Backspace in the empty message box takes them off |
| Ctrl+N | Not now. The agent goes on with its defaults |

A chip shows the number of unanswered questions ("2 open questions"). Alt+Q and Ctrl+N work here
too. If you're replying to some questions, Ctrl+N dismisses only the others. Alt+Q opens the
panel over settings and other windows. They return when you close the panel.

The terminal bell rings for new questions if the window lacks focus. On a Mac, use Option+Q with
Option configured as Alt. In Terminal, turn on Use Option as Meta key.

Use the panel or attach questions to a message to answer them. Any other message reaches the
agent immediately, even while it's waiting for an answer. If the agent is idle, the message
starts a turn. The questions stay open in the panel. The agent replies to your message and
reminds you about them. At the line prompt (`--repl`) there's no panel, so the line you type
after a question answers it.

Each question appears in one place at a time. Open questions appear in the panel. A single muted
line in the transcript marks where the agent asked them ("Arko asked 2 questions"). Click the
line to open the panel.

When you answer or dismiss a question or the agent closes one, the line becomes a box like the
panel. It lists each settled question by number and shows whether you answered it in the panel
or a message, dismissed it, or the agent closed it. The agent closes a question if it finds the
answer or the question no longer matters. You can select and copy text in the panel and the box
with the mouse as in the rest of the transcript.

## What the agent reads

The agent identifies each question by an ID unique to the session (`q1`, `q2`, ...). You don't
see these IDs. Each time you submit answers, the agent receives one note. For an idle agent the
note starts a turn just like a worker's report. A waiting agent gets a notification that you
replied, then the note. In Claude Code, the agent starts waiting only at the end of its turn and
skips questions whose answers it has already read.

The note includes a short excerpt of each question and your full answers. If they won't fit in
one note (about 16 KB), Arko doesn't send them. It tells you how much to shorten them and keeps
the questions open with your answers in the panel.

```
The user answered q3 and q4.
q3 Tabs or spaces? Spaces
q4 Push now? You decide (you said you'd assume: not yet)
Still open: q5.
```

A message with questions attached starts with "(This message answers q3 and q4.)". Other
messages end with a list of open questions, for example "(Still open: q5.)". If the agent is
waiting for an answer, Arko first tells it you sent an ordinary message and the questions remain
open. The message follows. "Not now" tells the agent "The user dismissed q5."

If you attach a question but send a new request instead of an answer, the question stays
unanswered. The agent replies, repeats the question in the same words, and reminds you it's
waiting for an answer. When you resume, the transcript shows your messages as you wrote them.

Arko saves questions and unread answers in `questions.json` in the session folder. Open
questions remain open when you resume. Answers you sent before quitting reach the agent on its
next turn. After a handover or compaction, Arko reminds the agent about open questions.

Workers ask the agent that started them rather than asking you. They use the same IDs, suggested
answers, and defaults.

## The web page and apps

The web page's status (`Reading::questions`) lists open questions with their IDs, numbers,
suggested answers, `multiple`, defaults, and states. The feed item for each `ask_user` call
(`Item::questions`) includes all its questions and updates as they change. `Activity::question`
holds the card the agent is waiting on, if any. For `multiple` questions, the muted label
"Choose any" (`arko::questions::CHOOSE_ANY`) appears immediately after the text.

| Request | Body |
|---|---|
| `POST /api/questions/answer` | `{"answers": [{"id": "q3", "choices": ["Spaces"]}, {"id": "q4", "you_decide": true}, {"id": "q5", "text": "main"}, {"id": "q6"}]}` |
| `POST /api/questions/dismiss` | `{"ids": ["q5"]}` |
| `POST /api/message` | `{"text": "...", "answers": ["q3", "q4"]}` answers them in a message, and without `answers` it answers none |

Each request returns the session verdict (`arko::Verdict`) in JSON. Arko refuses answers and
dismissals with `not_open` when none of the questions are open. If only some are open,
`partial.dropped` lists the rest.

An answer must list every question shown in the panel. Include just the ID for unanswered
questions (`{"id": "q6"}`). If you leave all answers blank, the server returns HTTP 400.

Answers and messages that answer questions must fit in a single note to the agent (16 KB,
`arko::questions::MAX_ANSWER_NOTE_BYTES`). This includes a short excerpt of each question. If
the note is too long, Arko refuses it with `too_long` and a message like "Your answer is too
long to send. Shorten it to 15 KB." All questions stay open and the page keeps what you typed.

Apps use `Input::AnswerQuestions`, `Input::DismissQuestions`, and `Message::answers`.
`Seam::send` returns the verdict. The types are in `arko::questions`.
