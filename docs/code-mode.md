# Code mode

With code mode on, the agents have one more tool, `run_code`. It runs a short JavaScript program
that calls their tools, so a loop over many files, a filter or a chain of calls happens in the
program, and only what the program returns goes back to the model.

```sh
arko --tools both
```

`ARKO_TOOLS=both`, in the environment or a `.env` file, does the same for every new session.
`classic`, without `run_code`, is the default.

`--tools code` offers `run_code` in place of the file tools, the shell and the index searches, so
the agents reach those only from code. `run_code`'s description then declares each of them with
its arguments. The agents' other tools stay direct calls, which code can make too.

Use `/tools classic`, `/tools both` or `/tools code` between turns. The next message reads the
whole conversation again without the prompt cache. If your message continues a turn stopped
with Ctrl+C, that turn keeps its tools and the next one gets the change. New workers get the
new tools. Existing workers keep theirs.

`/tools` shows the session setting, the current conversation's tools when they differ, and
any switch waiting for its next turn. An Antigravity conversation keeps its tools. Use `/new`
to take the session's tools.

On resume, `--tools` changes what new conversations and workers start with. Saved conversations
on the session's model take the session's tools at their next handover unless they already switched
tools or have their own setup (for example, from `/new continue`). After `/tools` changes the
session setting, handovers take the new tools once the workers finish. Use `/tools` again to
change a saved conversation without waiting for a handover.

## What the code does

The code is the body of an async function. `await tools.read_file({ path })` calls a tool with
the arguments it takes as a tool and gives its result as text. `return` gives the result, and
`console.log` adds lines above it.

```js
const hits = [];
for (const path of ["src/engine.rs", "src/harness.rs"]) {
  const text = await tools.read_file({ path });
  const count = (text.match(/TODO/g) ?? []).length;
  if (count) hits.push(`${count} ${path}`);
}
return hits.join("\n");
```

Code calls every tool its agent has but `complete_task` and `handover_report`, which end the
agent's turn or task. Each agent's code reaches only that agent's tools, so a worker's code starts
workers only where the worker may.

Each call passes the checks a call of the model's does, meaning outside access, the command
guard, the path and approval policies, and every hook. A call that the approval policy would
hold for your approval is refused at once. A tool that asks you itself, such as for a worker
billed per token or a new MCP server, asks as it does for the model, and the code waits. A failed
or refused call throws an `Error` the code can catch, and the third refused call ends the run.

Each call shows under the run's row, as it would as a direct call. A message the code sends with
`message_user` shows as a message.

## Calls that wait

A call that waits, such as `wait_for_agents`, `terminal_control`'s wait or `ask_user`, waits
within the run's `timeout_seconds`, and its wait isn't computing time. A message or note that
reaches the agent ends the wait as it ends a direct one, with the tool's own result, and the agent
reads it once the run ends.

`ask_user` from code gives the code the user's answer, which then reaches the agent no other way.
With `wait: false`, or when the run stops before the answer, the answer reaches the agent as a
note.

A stop, or the end of `timeout_seconds`, ends the call that runs. An index build that has
started runs to its end, and one still waiting for another build doesn't start.

## Loops that make no progress

A call that comes back as an earlier call of the run did, with the same tool, arguments and
result, at once and with nothing new between, is a repeat. When one call comes 11 times that way,
the run stops, and the error names the call and its result and says how to end the loop. Something
new is a call no earlier call matched, or a call that took a second or more, such as a wait or a
command that sleeps. So a loop whose rounds bring something new, or wait, runs on until it ends or
`timeout_seconds` does. A loop without calls ends at the computing limit.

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

A run that fails says its line in the code and what it had changed (files written or edited,
commands run).

## The code runner

The code runs in a process of its own, Arko started again as a code runner, one for each run. It
gets none of Arko's environment, so none of its keys, and it has no files, network or processes
of its own. It reaches the tools only through Arko. Before it reads the code it sets its limits
with the operating system.

| | Linux | macOS | Windows |
|---|---|---|---|
| Memory | `RLIMIT_AS` (1 GB above its start) and `RLIMIT_DATA` (512 MB) | `RLIMIT_AS` | A Job Object's process memory (512 MB) |
| Processor time | `RLIMIT_CPU` (60 seconds) | `RLIMIT_CPU` | The Job Object's user time |
| Other | No core dumps or file writes, and `oom_score_adj` 1000 | No core dumps or file writes | One process, no error dialog |

Arko also ends a runner whose resident memory passes 512 MB on Linux and macOS. A runaway
script, or a fault in the engine, ends the runner and never Arko, and the agent reads why.

## In an app

The runner is the same program as the one that runs the session. An app built on the library
whose sessions run code calls `arko::code_mode::run_if_asked()` first in `main`. Until it does,
`run_code` says the app can't run code.
