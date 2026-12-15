# Code mode

Code mode gives agents a `run_code` tool that runs short JavaScript programs. A program can call
tools in a loop over files, filter results, or pass the output of one call to the next. The model
receives only what the program returns.

```sh
arko --tools both
```

`ARKO_TOOLS=both`, in the environment or a `.env` file, does the same for every new session.
`classic`, without `run_code`, is the default.

With `--tools code`, agents use `run_code` instead of calling file tools, the shell, and index
searches directly. The `run_code` description lists those tools and their arguments. Agents can
still call their other tools directly or from code.

Switch between turns with `/tools classic`, `/tools both`, or `/tools code`. The next message
requires rereading the conversation without the prompt cache. If you continue a turn stopped
with Ctrl+C, that turn keeps its tools and the change takes effect on the next turn. New workers
get the new tools. Existing workers keep theirs.

`/tools` shows the session setting, the current conversation's tools if different, and any
switch pending for the next turn. Antigravity conversations keep their tools. Use `/new` to
start one with the session's tools.

On resume, `--tools` changes what new conversations and workers start with. Saved conversations
on the session's model take the session's tools at their next handover unless they already switched
tools or have their own setup (for example, from `/new continue`). After `/tools` changes the
session setting, handovers take the new tools once the workers finish. Use `/tools` again to
change a saved conversation without waiting for a handover.

## What the code does

Write the body of an async function. `await tools.read_file({ path })` takes the same arguments
as a direct tool call and returns text. Use `return` for the result and `console.log` for lines
above it.

```js
const hits = [];
for (const path of ["src/engine.rs", "src/harness.rs"]) {
  const text = await tools.read_file({ path });
  const count = (text.match(/TODO/g) ?? []).length;
  if (count) hits.push(`${count} ${path}`);
}
return hits.join("\n");
```

Code can call any tool available to its agent except `complete_task` and `handover_report`.
Those two tools end the agent's turn or task. A worker can start workers from code only if it
can start them directly.

Every call goes through the same checks as a direct call from the model. These include outside
access, the command guard, path and approval policies, and all hooks.

- Arko immediately refuses a call that the approval policy would hold for your approval.
- Tools that request approval themselves still ask. The code waits for your answer, for example
  when starting a worker billed per token or adding an MCP server.
- A failed or refused call throws an `Error` the code can catch. The third refusal ends the run.

Each call appears under the run's row as it would for a direct call. Messages sent with
`message_user` appear as messages.

## Calls that wait

Time spent waiting counts toward `timeout_seconds` but not computing time. This applies to
`wait_for_agents`, `terminal_control` with `wait`, and `ask_user`, for example. An incoming
message or note ends the wait just as it does for a direct call. The tool returns its own
result. The agent reads the message or note once the run ends.

`ask_user` returns the answer to the code alone. With `wait: false` or if the run stops before
you answer, the answer goes to the agent as a note instead.

Stopping a run or reaching `timeout_seconds` ends the current call. An index build already in
progress finishes. One still waiting for another build doesn't start.

## Loops that make no progress

A quick call counts as a repeat if it matches an earlier call in the same run and nothing new
happened between them. The tool, arguments, and result must all match. A call counts as new if it
has no earlier match or takes at least one second, for example a wait or a command that sleeps.

After 11 occurrences of the same call without progress, Arko stops the run. The error identifies
the repeated call and its result and explains how to end the loop. A loop that keeps making
progress or waiting can continue until it finishes or reaches `timeout_seconds`. A loop without
calls stops at the computing limit.

## Limits

| | |
|---|---|
| Computing time, waits for tools not counted | 30 seconds |
| The whole run | `timeout_seconds`, 5 minutes by default and at most an hour |
| Memory | 64 MB of JavaScript heap |
| Tool calls | 500 |
| Refused calls | 3 |
| Repeats of one call with nothing new | 10 |
| The code | 100 KB |
| The result | 30,000 characters, cut with a line saying how much was left out |
| One result into the code, one call's arguments | 8 MB each |

When a run fails, Arko reports the line in the code, files written or edited, and commands run.

## The code runner

Arko starts a separate copy of itself as a code runner for each run. The runner inherits none of
Arko's environment or keys and has no file, network, or process access of its own. It can reach
tools only through Arko. It sets these operating system limits before reading the code:

| | Linux | macOS | Windows |
|---|---|---|---|
| Memory | `RLIMIT_AS` (1 GB above its start) and `RLIMIT_DATA` (512 MB) | `RLIMIT_AS` | A Job Object's process memory (512 MB) |
| Processor time | `RLIMIT_CPU` (60 seconds) | `RLIMIT_CPU` | The Job Object's user time |
| Other | No core dumps or file writes, and `oom_score_adj` 1000 | No core dumps or file writes | One process, no error dialog |

On Linux and macOS, Arko also stops a runner if its resident memory exceeds 512 MB. A runaway
script or an engine fault ends the runner rather than Arko. The agent receives the reason.

## In an app

The program running the session also serves as the runner. To support code mode in an app, call
`arko::code_mode::run_if_asked()` first in `main`. Otherwise `run_code` reports that the app
can't run code.
