# Approvals

Some of what the main agent does waits for your OK first. Each request waits in the approval tray
above the message box, apart from the agent's [questions](questions.md), until you approve or
reject it. Requests that come while others wait join them, so the saves of one response, for
example, are answered at once.

## What asks first

| Request | When it asks |
|---|---|
| Adding an [MCP server](mcp.md#servers-the-agent-adds) | Always, unless you turn off `ask-mcp` |
| Saving a [skill](skills.md#skills-the-agent-saves) | For every project, from a download, and with `auto_load: true`, always. Otherwise, for the project, only with `review-skills` on |
| Saving a [worker profile](worker-profiles.md#what-the-main-agent-can-do) | For every project, or in a project folder that git doesn't ignore |
| Starting a worker on a model billed per token | Under [worker billing](worker-profiles.md#worker-billing) `ask`, the default |
| Writing a file into a general folder's `.arko` with `write_file`, `edit_file` or `apply_diff` | Always |

In a [general folder](arko-folder.md#general-folders), such as your home folder, a profile, skill
or server for the project always asks too, whatever the switches say, since every session started
there would get it.

`/extensions` shows three switches, and `/extensions ask-mcp off` changes one. They are also in
`/settings` and on the web page.

| Switch | Default | Effect |
|---|---|---|
| `ask-mcp` | On | Off lets agents add MCP servers without asking. A server runs a program with your permissions, outside the command guard, so `/settings` and the web page ask before they turn it off |
| `review-skills` | Off | On has agents ask before they save a skill in the project too. A skill folder an agent writes with its file tools or the shell loads as before, without asking |
| `keep-out-of-git` | On | Keeps what agents save in the project's `.arko` folder out of git. See [the .arko folder](arko-folder.md) |

The switches are kept in Arko's folder, and a running session follows a change at the agent's next
add.

## What a request shows

Each request is a row with its kind (profile, skill, update, server, worker or file), its name,
where it applies and a short summary. A request for every project shows "every project" in the
warning colour, and one for a general folder "general folder", with its first line saying which
folder. A skill that would load into every new conversation says so in its summary and its
question. A row opens to its details.

| Kind | Details |
|---|---|
| Profile | Its model with its effort, fast mode and prompt cache, what it is for, whether its workers can start workers, the skills and MCP servers it limits its workers to, the folder it is saved in, and its instructions |
| Skill | Description, source, who gets it, scripts and files with `SKILL.md` in a box, and the agent's reason |
| Update | As for a skill, with what the update changes, the files it adds, removes and changes and `SKILL.md`'s changed lines in a box |
| Server | Its command, the variables it needs and which aren't set, whether workers get it, where it is kept, whether sessions share one copy, and the agent's reason |
| Worker | The model's price, what your sessions were billed per token today and the worker's task, with the option "Allow MODEL for this session", which Approve covers when you turn it on |
| File | The file, and the text a write puts in it or the lines an edit changes, in a box |

A profile for a general folder has the option "Only for this session", which saves it for the
session instead when you turn it on.

With several requests each row has a box, and all start checked. Approve approves the rows checked and
rejects the others in the same answer ("Approve 2, reject 1"), and Reject all rejects them all.

Include message appears beside Approve and Reject when the box has text. It starts off for a draft
already there when the newest request appeared, even if you keep typing. It starts on if the box was
empty, or you emptied it since, then wrote a message. Once you flip it, your choice stays until a new
request arrives or the box empties.

With it on, the text goes to the agent with each answer and the box empties. With it off, the text
stays. A message you send while requests wait is an ordinary message, which answers none of them.
Approve and Reject answer only requests shown for at least half a second. Their labels count those
requests, and the page enables the buttons once one is ready. Newer or unseen requests keep waiting.

## Keys in the full-screen view

Alt+A gives the tray the keys, and Alt+A or Esc gives them back to the message box. Until then,
what you type goes to the message box. On a Mac, Alt+A is Option+A, which needs Option to work as
Alt. In the Terminal app, turn on Use Option as Meta key.

| Key | In the tray |
|---|---|
| ↑ ↓ | Move between the rows |
| Space | Check or uncheck a row |
| A | Check all, or none |
| V | Open a row's details, or close them |
| O | Turn a row's option on or off, in its details |
| PgUp, PgDn | Scroll a profile's instructions or a skill's SKILL.md |
| Enter | Approve the rows checked, and reject the others |
| R | Reject all |
| M | Turn Include message on or off |

The status line says "needs approval" while requests wait, and the terminal's bell rings for new
ones while its window isn't focused. On the web page the tray has the same rows, boxes and buttons,
and the header says "Needs approval".

At the line prompt (`--repl`), each request prints with its details, and commands answer them.

| Command | Does |
|---|---|
| `/approve` | Approves them all |
| `/approve 1 3` | Approves the first and the third and rejects the rest. `2+` also turns the second one's option on |
| `/reject` | Rejects them all |

Words after the numbers, or after `/reject`, go to the agent with the answer.

## What the agent reads

Each request's tool call reads its own answer. An approved request goes ahead and a rejected one
doesn't, and your words come with either. A rejection with words asks the agent to change the
profile, skill or server as they say and ask again. A worker rejected doesn't start, and the agent
reads why with your words. A request whose turn stops leaves the tray. When no one can answer (`-p`,
or Arko without a terminal, while the web page isn't served), the agent is told so and nothing is
saved, added or started.

The tray isn't kept with the session. A tool that runs again after a resume asks again.

## The web page and apps

The status's `approvals` (`Reading::approvals`) lists the requests in the order they came, each with
its id (`a1`, `a2`, ...), its `batch` and its `approval`, tagged by `kind` (`profile`, `skill`,
`mcp_server`, `worker_billing`, `remove_index` or `file`). A profile, skill, server or file for a
general folder has the folder in `general`, and `Approval::general` gives it. The types are in `arko::approvals`. `Approval::title`,
`kind_word`, `name`, `scope`, `summary`, `details` and `option` give the words every front end
shows, and `every_project` says when a row's scope stands out, and `approvals_heading`, `approve_label` and `reject_label` those of the tray's heading and
buttons. `ShownApprovals` keeps the half-second rule and `MessageSwitch` the Include message switch,
as the terminal and the page do.

`POST /api/approvals` answers the requests named in `choices`. Omit `words` to answer without a message.

```json
{"choices": [{"id": "a1", "approve": true, "option": true}, {"id": "a2", "approve": false}], "words": "Keep it to this project."}
```

A request it doesn't name keeps waiting. The response is the session's verdict (`arko::Verdict`) as
JSON. It's refused as `not_open` when none of the requests waits any more, and as `too_long` when the
words are over 16 KB (`arko::approvals::MAX_APPROVAL_WORDS`), with how short to make them. An app
sends the same as `Input::AnswerApprovals`, and `Seam::send` gives it the verdict.
