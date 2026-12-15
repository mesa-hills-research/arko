# Approvals

The main agent needs your approval for some actions. Requests appear in the approval tray above
the message box, separate from the agent's [questions](questions.md). The tray groups new
requests with pending ones so you can answer several at once. Requests stay there until you
answer or the turn stops.

## What asks first

| Request | When it asks |
|---|---|
| Adding an [MCP server](mcp.md#servers-the-agent-adds) | Always, unless you turn off `ask-mcp` |
| Saving a [skill](skills.md#skills-the-agent-saves) | Always for a skill that applies to every project, comes from a download, or has `auto_load: true`. Otherwise a project skill needs approval only with `review-skills` on |
| Saving a [worker profile](worker-profiles.md#what-the-main-agent-can-do) | For every project, or in a project folder that git doesn't ignore |
| Starting a worker on a model billed per token | When [worker billing](worker-profiles.md#worker-billing) is `ask` (the default) |
| Removing a kept index | Always |
| Writing a file into a general folder's `.arko` with `write_file`, `edit_file`, or `apply_diff` | Always |

In a [general folder](arko-folder.md#general-folders) like your home folder, a project profile,
skill, or server always needs approval. The switches below make no difference because the change
would apply to every session started there.

`/extensions` shows three switches. To change one, use a command like `/extensions ask-mcp off`.
The same switches appear in `/settings` and on the web page.

| Switch | Default | Effect |
|---|---|---|
| `ask-mcp` | On | Off lets agents add MCP servers without asking. A server runs a program with your permissions, outside the command guard, so `/settings` and the web page ask before they turn it off |
| `review-skills` | Off | Turn on to require approval for skills saved in the project too. A skill folder written with file tools or the shell still loads without approval |
| `keep-out-of-git` | On | Keeps what agents save in the project's `.arko` folder out of git. See [the .arko folder](arko-folder.md) |

Arko stores the switches in its folder. In a running session, changes apply the next time the
agent adds something.

## What a request shows

Each row shows the request type (profile, skill, update, server, worker, index, or file), name,
scope, and a short summary. Open the row for details. The scope appears in the warning colour for
"every project" and "general folder". In the latter case the first line names the folder. If a
skill would load into every new conversation, both the summary and the question say so.

| Kind | Details |
|---|---|
| Profile | Model, effort, fast mode, prompt cache, and purpose. The details also show whether workers may start workers, restrictions on skills and MCP servers, the destination folder, and instructions |
| Skill | Description, source, recipients, scripts, files, and the agent's reason. A box shows `SKILL.md` |
| Update | Skill details plus a summary of changes and a list of added, removed, and changed files. A box shows changes to `SKILL.md` |
| Server | Command, required variables and which are missing, availability to workers, storage location, whether sessions share a copy, and the agent's reason |
| Worker | Model price, today's per-token charges across your sessions, and the worker's task. Turn on "Allow MODEL for this session" and Approve covers that model for the session |
| Index | Indexed folder and index type. Disk usage and embedding cost appear when positive. Removing the index leaves the files intact |
| File | File name and a box showing the text to write or the lines to change |

For a profile in a general folder, select "Only for this session" to save the profile for the
session instead.

When several requests are pending, each row starts checked. Approve accepts the checked rows and
rejects the others in one response ("Approve 2, reject 1"). Reject all rejects every request.

Include message appears beside Approve and Reject when the message box contains text. If you
already had a draft when the latest request arrived, the switch starts off and stays off as you
type. If you start typing in an empty box or clear it and write a new message, the switch starts
on. Once you change it, your choice lasts until another request arrives or you empty the box.

With Include message on, Arko sends the text with each answer and clears the box. Otherwise the
text stays in the box. Sending an ordinary message leaves the requests unanswered.

Approve and Reject apply only to requests visible for at least half a second. The button labels
count just those requests. The web page enables the buttons as soon as one qualifies. Newer or
unseen requests stay pending.

## Keys in the full-screen view

Press Alt+A to focus the tray. Until then, typing goes to the message box. Press Alt+A again or
Esc to return to the box. On a Mac, use Option+A with Option configured as Alt. In Terminal,
turn on Use Option as Meta key.

| Key | In the tray |
|---|---|
| ↑ ↓ | Move between the rows |
| Space | Check or uncheck a row |
| A | Check all or none |
| V | Open or close the row's details |
| O | In the row's details, turn its option on or off |
| PgUp, PgDn | Scroll a profile's instructions or a skill's SKILL.md |
| Enter | Approve checked rows and reject the rest |
| R | Reject all |
| M | Turn Include message on or off |

The status line shows "needs approval" while requests are pending. If the terminal window lacks
focus, its bell rings for new requests. The web page has the same rows, checkboxes, and buttons.
Its header shows "Needs approval".

At the line prompt (`--repl`), Arko prints each request with its details. Use these commands to
respond:

| Command | Does |
|---|---|
| `/approve` | Approves them all |
| `/approve 1 3` | Approves the first and the third and rejects the rest. `2+` also turns the second one's option on |
| `/reject` | Rejects them all |

Words after the numbers, or after `/reject`, go to the agent with the answer.

## What the agent reads

Each tool call gets its own answer and any message you include. Only approved actions proceed.
If you reject a profile, skill, or server with a message, Arko asks the agent to make the changes
you describe and try again. A rejected worker doesn't start. The agent sees your reason.

If nobody can answer (`-p` or no terminal, with the web page unavailable), Arko tells the agent
and nothing is saved, added, or started.

The tray isn't kept with the session. A tool that runs again after a resume asks again.

## The web page and apps

The `approvals` field in the status (`Reading::approvals`) lists requests in arrival order. Each
entry has an ID (`a1`, `a2`, ...), a `batch`, and an `approval` tagged by `kind` (`profile`,
`skill`, `mcp_server`, `worker_billing`, `remove_index`, or `file`). For profiles, skills,
servers, and files in general folders, `general` holds the folder. Use `Approval::general` to
read it.

Use the types in `arko::approvals` to match the terminal and web page:

- `Approval::title`, `kind_word`, `name`, `scope`, `summary`, `details`, and `option` supply the
  text for each request. `every_project` tells you when to highlight the scope.
- `approvals_heading`, `approve_label`, and `reject_label` supply the tray heading and button
  labels.
- `ShownApprovals` enforces the half-second rule. `MessageSwitch` handles Include message.

`POST /api/approvals` answers the requests named in `choices`. Omit `words` to answer without a message.

```json
{"choices": [{"id": "a1", "approve": true, "option": true}, {"id": "a2", "approve": false}], "words": "Keep it to this project."}
```

Requests omitted from `choices` stay pending. The response is the session verdict
(`arko::Verdict`) in JSON. If none of the listed requests are pending, Arko refuses the response
with `not_open`. If `words` exceeds 16 KB (`arko::approvals::MAX_APPROVAL_WORDS`), Arko refuses
it with `too_long` and tells you how much to shorten the message. An app sends
`Input::AnswerApprovals` with the same fields and gets the verdict from `Seam::send`.
