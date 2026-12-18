# Arko command line

Run `arko` in the directory where the agents should work. Use `-C DIR` (`--workspace`) to
choose another directory. `arko --help` lists the options. During a session, `/help` lists
commands and keys.

```sh
arko -m sonnet
arko -C ./project -p 'How do I run the tests?'
arko -c
arko --sessions
```

## Sessions

Arko opens a full-screen view in a terminal. Use `--repl` for a line prompt. With `-p TEXT`
(`--prompt`), Arko sends one message, prints the reply, and exits. Progress goes to standard
error and the reply to standard output. If the main agent starts workers, Arko waits for their
reports and prints the main agent's response. `-p` can't be combined with `--repl` or `--remote`.

- `-c` (`--continue`) opens the session you last worked in here. Sessions closed before the
  first message don't count.
- `-r ID` (`--resume`) opens a session by ID. `--sessions` lists saved sessions and exits.
  `/session` shows the current session's ID, folder, and models.
- Within a session, `/new` starts a new conversation. `/new continue` carries the work over to
  a fresh conversation on the same model. `/resume` lets you return to an earlier conversation.
  At the line prompt or on the web page, use `/resume` to list them and `/resume N` to pick one.

A resumed session opens on the conversation you left. It keeps its working directory, models,
effort, fast mode, OpenAI login method, prompt cache length, shell, worker limit, and settings
for replies, thinking, and Claude Code compaction. You can still change the worker policy,
project instructions, built-in skills, tools, handover size, outside access, background jobs,
and monitor settings when you resume.

In an interactive session, the main agent ends a turn with a plain reply (`--text-replies`).
With `-p` or piped input, it calls `complete_task` instead (`--no-text-replies`) so an interim
reply won't end the run. Use `/text-replies` or `/settings` before the conversation starts to
change this.

## Models and credentials

`-m` (`--model`) and `--worker-model` take a model ID or alias. Use `/model` to see available
models and choose an effort. The picker remembers the last effort for each model.

| Alias | Model ID |
|---|---|
| `opus` | `claude-opus-5-5` |
| `fable` | `claude-fable-5-2` |
| `sonnet` | `claude-sonnet-5-5` |
| `haiku` | `claude-haiku-5-5` |
| `mythos` | `claude-mythos-5-2` |
| `sol` | `gpt-6.2-sol` |
| `astra` | `gpt-6.3-astra` |
| `terra` | `gpt-6.1-terra` |
| `luna` | `gpt-6-luna` |
| `carbon`, `gemini` | `gemini-4-carbon` |
| `argon` | `gemini-4-argon` |
| `neon` | `gemini-4-neon` |
| `hydrogen`, `flash` | `gemini-4-hydrogen` |
| `helium` | `gemini-helium` |

Claude Mythos 5.2 requires access through Anthropic's Cyber Verification Program.

A prefix selects the account to use:

- `chatgpt:sol` uses your ChatGPT plan. `openai:sol` uses `OPENAI_API_KEY` and bills per token.
  Both prefixes work with any OpenAI model in the registry, including `chatgpt:gpt-6.2-sol`.
  For example, `arko -m chatgpt:sol --worker-model openai:sol` runs the main agent on your plan
  and, by default, asks before starting a [worker billed per token](worker-profiles.md#worker-billing).
- `cc:` or `claude-code:` runs a Claude model in your installed Claude Code on your Claude plan.
  Sign in with `claude auth login`. For example, `cc:opus`, `cc:fable`, and `cc:haiku` use
  your plan instead of `ANTHROPIC_API_KEY`.
- `agy:` runs [Antigravity](antigravity.md) on your Google AI plan. Run `agy` to sign in.
  The aliases are `agy:neon`, `agy:argon`, `agy:hydrogen`, `agy:helium`, `agy:flash`, `agy:opus`,
  `agy:sonnet`, and `agy:gpt-oss`. Unlike `flash`, `agy:flash` selects Gemini 3.8 Flash.
- `openrouter:` takes any [OpenRouter](openrouter.md) slug, for example
  `openrouter:anthropic/claude-opus-5.5`. Use `/openrouter` for routing and privacy settings.

### Default model

Without `--model`, Arko tries the main model from the last session you started. If that works,
it also reuses a separate worker model while its credentials are available. Otherwise workers
follow the main model. Runs with `-p` don't change the next default.

If there's no previous model or Arko lacks its credentials, Arko uses the first available
option below and tells you which model it chose. If that would replace one OpenAI login method
with the other, Arko asks for the missing credential instead.

| Credential | Model |
|---|---|
| Signed in to Claude Code | `cc:opus` |
| `ANTHROPIC_API_KEY` | `opus` |
| ChatGPT login | `sol` |
| `OPENROUTER_API_KEY` | `openrouter:anthropic/claude-opus-5.5` |
| `OPENAI_API_KEY` | `sol` |
| `GOOGLE_API_KEY` or `GEMINI_API_KEY` | `gemini` |
| Signed in to Antigravity | First available `agy:` model in the order above |

If none applies but Claude Code is installed, Arko offers to set up `cc:opus`. Otherwise setup
asks for the missing credential or helps you choose a provider.

### API keys and plans

`--setup` opens the setup screen in a terminal. You can enter [API keys](api-keys.md) for
Anthropic, OpenAI, Google Gemini, OpenRouter, and Voyage, choose a Codex `auth.json`, or check
Claude Code and Antigravity. Use `/keys` or `/settings` to add, replace, or remove keys during
a session. Changes take effect immediately.

Arko looks in the system keyring first, then the environment. It never reads API keys from
`.env` files. If a key is missing, Arko asks for it and saves it in the keyring. If the
keyring is unavailable, set the key in the environment instead. For Gemini, `GOOGLE_API_KEY`
takes precedence over `GEMINI_API_KEY` in the environment.

For plain OpenAI names such as `sol`, `--openai-auth chatgpt` uses your plan and
`--openai-auth api-key` bills per token. Without the flag, Arko uses `ARKO_OPENAI_AUTH`, then
prefers a ChatGPT login over an API key. A session on other providers with neither credential
takes the first one you add. The session keeps this default when you resume. If the credential
is missing, Arko asks for it instead of switching between your plan and your key.

`/model` lists the two ways separately. Switching from `sol` on your plan to `openai:sol`
starts a new conversation with a brief. `/model worker openai:sol` affects new workers only.

For a [ChatGPT login](chatgpt-logins.md), Arko checks `--codex-auth FILE`, `ARKO_CODEX_AUTH`,
logins saved with `/chatgpt` or setup, and finally the file `codex login` writes
(`$CODEX_HOME/auth.json` or `~/.codex/auth.json`). You can also set `OPENAI_OAUTH_ACCESS_TOKEN`
and `OPENAI_OAUTH_ACCOUNT_ID` together. `/chatgpt` manages the list. When one login reaches its
limit, Arko tries the next. See [context windows](chatgpt-logins.md#context-window) and
[Daybreak](chatgpt-logins.md#daybreak) for per-model settings.

### Effort, speed, and cost

`-e` (`--effort`) sets reasoning effort to `low`, `medium`, `high`, `xhigh` (the default), or
`max`. Gemini Helium also accepts `minimal` with an API key. Gemini uses up to `high`, or
`xhigh` on Helium, Gemini 4 Neon, and Gemini 4 Hydrogen. Gemini 3 Pro treats `medium` as `high`.
On Antigravity the choices depend on the model.

`--fast` costs twice the standard API price on Claude Opus 5.5 and supported OpenAI models.
On a ChatGPT login it uses more of your plan. `cc:` models use Claude Code's fast mode.
Gemini, OpenRouter, and Antigravity don't support `--fast`.

`/cost` shows charges, plan usage, ChatGPT credits, and what the work on a plan would cost at
API prices.

### Changing models

`/model MODEL [EFFORT]` switches the main model. If the conversation has started, Arko opens
a new one with a brief of the old one. When possible, the old model writes a report first.
Press Ctrl+C to skip it. The new model can read earlier messages with `earlier_conversation`.
Use `/resume` to return to the original model and conversation.

Running workers report to the new conversation. Workers keep their original model even when
resumed or continued. New workers that follow the main model use the new one.

## Workers

By default workers use the main agent's model, effort, and fast mode. Set `--worker-model` to
choose a separate model, `--worker-effort` to override `--effort`, and `--worker-fast` to use
fast mode on a separate worker model. `/model worker` opens the picker. `/model worker MODEL
[EFFORT]` sets the default for future workers and `/model worker main` restores the main model.

`--worker-models` controls whether the main agent can override that default. These settings
also apply when you resume. Use the corresponding slash commands or `/settings` during a
session. See [worker profiles](worker-profiles.md) for profile files, permissions, and examples.

| Option | Effect |
|---|---|
| `--worker-models agent` | The main agent chooses a profile, model, and effort per worker and can save profiles. This is the default. |
| `--worker-models profiles` | Workers must use a profile. |
| `--worker-models session` | All workers use the session's worker model. Only the main agent can start them. |
| `--worker-depth N` | Allow 1 to 4 levels of workers. The default is 2. At 1, workers can't start workers. |
| `--worker-retry-cap [N]` | Stop a worker and its workers after N consecutive failed model requests. The flag alone means 10. By default there's no cap. |
| `--message-copies` | Copy each message you send a worker to the agent that started it. `--no-message-copies` is the default. |

For a new session, `--workers N` caps the number running at once. There's no limit by default.
Use `--workers 0` to disable workers.

Each worker uses the working directory or a separate git worktree in the session folder on
branch `arko/<session>/<worker>`. Reports include token usage and cost at API prices.

- `/workers` lists workers and their own workers. `/watch r1` shows one worker's work.
- `/message r1 TEXT` sends a message. The reply appears in the worker's view or at the line
  prompt. If a finished worker's cache expired and its conversation has at least 30k tokens,
  Arko shows the cost first. Send the message again to continue.
- `/stop-workers r1` stops that worker and its workers. `/stop-workers` stops them all.
- `/profiles` lists profiles. Use `/profiles NAME` to inspect one.
- `/peer-messages N` sets how many messages linked workers may exchange before their lead writes
  to either one. The default is 200. Once the conversation starts, a change applies when the
  session reopens.

### Worker billing

The main agent prefers models covered by your plans. API keys and OpenRouter incur per-token
charges. `--worker-billing plans` restricts workers to plans. `ask` (the default) requires
[approval](approvals.md) for each API worker unless you've allowed that model for the session.
`api` lets them start without asking.

`--api-budget` sets a daily threshold in dollars. Use a positive amount, `on` for $10, or `off`
(the default). Arko counts all per-token charges across sessions since local midnight, including
the main agent's calls. At the threshold, Arko notifies you once. With `api`, it blocks new API
workers. With `ask`, it asks even for models you've already approved. The main agent and running
workers continue, so this isn't a hard spending limit.

Both flags apply on resume. Use `/worker-billing` and `/api-budget` during a session. See
[worker billing](worker-profiles.md#worker-billing) for approval options and nested workers.

## Prompt cache

`--long-cache` extends prompt reuse on supported models. Writes cost more, but the price of
reads stays the same. Write prices below are multiples of the input price.

| Model | Short cache | Long cache |
|---|---|---|
| Claude via API key, OpenRouter, or Claude Code | 5 minutes at 1.25× | 1 hour at 2× |
| GPT-5.6 and later via API key | 30 minutes at 1.25× | 12 hours at 2.5× |

Without an explicit choice, Claude Code sets its own duration (an hour on a Claude plan).
`--no-long-cache` requests the short cache even if `ARKO_CACHE_1H=1`. Arko also accepts
`--cache-1h` and `--no-cache-1h`.

While the agent waits, the status line counts down to expiry if the provider gives a duration.
Arko warns in the last minute and shows “cache expired” when time runs out. A resumed session
counts from its last request. If a refresh will come first, you'll see a time like “cache warm
until 07:00” instead.

### Keep warm

`/keep-warm` refreshes the main agent's cache between turns. It's off by default. Each message
resets the timer. A five-minute cache refreshes after four minutes and an hour's cache after
55 minutes.

| Command | When refreshes stop |
|---|---|
| `/keep-warm 8h` | After eight hours |
| `/keep-warm until 7:00` | At 7:00 |
| `/keep-warm 10` | After ten refreshes |
| `/keep-warm 8h $5` | After eight hours or before refreshes would cost more than $5 at API prices (estimated on a plan) |
| `/keep-warm off` | Immediately |

Append a dollar limit to any duration, end time, or count. `/keep-warm default 15h $5` applies
to every session for up to 15 hours after its last message or $5. Change the default in
`/settings` or on the web page. A session's own choice overrides it.

Gemini, OpenRouter, and Antigravity can't refresh between turns. A pending question or approval
inside a turn also prevents a refresh. After sleep, a clock change, or reopening a session,
Arko waits for your next message. It remembers the session's choice and costs. A failed refresh
stops keep-warm. When it stops, Arko reports why, how many refreshes it made, and their cost.

## Handovers

At the handover size, an agent writes a report and continues in a new conversation. On `cc:`
models Claude Code compacts the conversation in place instead (`--cc-compact`). Use
`--no-cc-compact` for a handover. Change the choice with `/cc-compact` or `/settings` before
the conversation starts. `/handover` hands over or compacts the main conversation now.

`--handover-at SIZE` sets the input token count for the main agent and workers, even on resume.
Examples include `950k`, `950K`, `950000`, `950,000`, `950_000`, `1M`, and `1.2M`. The minimum
is 20k. Arko caps the size at 95% of the model's known input limit.

| Model | Default size in tokens |
|---|---|
| Claude via API key or Claude Code | 950k, subject to the 95% cap |
| GPT-6.2 Sol, GPT-6.1 Sol, and GPT-6.1 Terra on ChatGPT | 428k with the standard 500k window |
| Other models on ChatGPT | 222,800 with the standard 272k window |
| Claude on OpenRouter | 80% of the input limit, up to 500k |
| Other models | 80% of the input limit, up to 200k |
| Unknown input limit | 100k |

On ChatGPT the default follows the [context window](chatgpt-logins.md#context-window) and leaves
room for the report before Codex compacts.

`/handover-at` lists sizes. Add a size to change both groups or give a target first:

```text
/handover-at main 500k
/handover-at workers 200k
/handover-at neon 120k
/handover-at r3 90k
```

Omit the size to check one target. A worker uses its own size first, then its model's, then
the workers' size, then the model default. `neon` and `agy:neon` are separate models. A change
applies on the next step and survives handovers. Use `default` to clear a worker or model size.

## Project instructions and tools

`--project-instructions one` (the default) reads `AGENTS.md` from the working directory or
`CLAUDE.md` if `AGENTS.md` is missing. `both` includes both files by name but sends identical
text only once. `off` skips both. The main agent and each worker get the instructions in the
first message and again after a handover. Workers in separate worktrees get the same text.
Use `--no-worker-project-instructions` to give it only to the main agent. Restore the default
with `--worker-project-instructions`. Changes on resume or through `/project-instructions`
apply to new conversations and workers.

- `--tools classic` offers the standard tools. `both` adds `run_code` for JavaScript. `code`
  requires JavaScript for file tools, shell commands, and index searches. See [code
  mode](code-mode.md) for limits and how `/tools` works on resume.
- `--no-builtin-skills` disables all [built-in skills](skills.md#built-in-skills).
  `--no-builtin-skill NAME` disables one. Repeat it or separate names with commas. Changes on
  resume affect new conversations. Use `/skills` to list skills and `/builtin-skills` to change
  the selection.
- `--mcp-config FILE` adds [MCP servers](mcp.md) in Claude Code or `arko_agents` format. Repeat
  it for several files. The first definition wins over later files, project settings, and
  Arko's `mcp.json`. Use `/mcp` to list servers.
- `/extensions` controls [approvals](approvals.md#what-asks-first) and whether Arko keeps
  agents' project files out of git. MCP servers run with your permissions outside the command
  guard. In [general folders](arko-folder.md#general-folders) like your home folder, every
  session started there reads `.arko`. Arko warns you and always asks before agents save
  profiles, skills, or servers there or write there with file tools.

### Outside access

By default, Arko restricts changes to the working directory and temporary directories.
`--allow-outside-workspace` lets shell commands and file tools delete, move, and overwrite paths
elsewhere too, including on resume. Protected paths like the home directory itself remain
blocked. Use `/outside on` and `/outside off` during a session. Arko notifies the agents and
applies the change to workers too.

On Windows, `--shell powershell` uses PowerShell 7 if installed, otherwise Windows PowerShell.
`--shell cmd` selects `cmd.exe`. Other systems use Bash or fall back to `sh`.

## Background jobs

After 10 minutes, Arko moves long shell commands, MCP calls, and `index_create` calls to the
background so the agent can continue. Press Ctrl+B to move a call immediately or use Move to
background on the web page. The agent gets the result on completion. If it's waiting for you,
the result starts a turn, as a worker report does.

Use `--background-after TIME` or `/background-after TIME` to change the delay. Give a whole
number of seconds, minutes, or hours from `1s` to `1h` (for example, `90s` or `10m`), or `off`.
With `-p`, calls stay in the foreground unless you set `--background-after`, and then only shell
commands move.

`/jobs` lists jobs and monitors. `/jobs stop N` stops one and `/jobs stop all` stops all of
them. The agent learns about the stop with your next message.

Jobs and monitors stop when Arko exits. If jobs are running, Arko asks before quitting and
asks again if another job starts. Turn this off in `/settings`. At the line prompt use `/exit`
or Ctrl+D twice to confirm. On resume each agent learns which of its jobs stopped.

### Monitor wakes

A monitor can alert an agent when a line matches a pattern or a repeated check changes result.
Alerts arrive at most once a minute. An alert starts a turn if the agent is waiting for you.

A timed monitor lasts up to 30 minutes. Before it expires, Arko asks the agent whether to
extend it. `--monitor-wakes` and `/monitor-wakes` control how long after your last message this
warning can wake the agent. Later it arrives with your next message.

| Value | When the warning wakes the agent |
|---|---|
| `auto` (default) | For 90% of the main model's prompt cache lifetime, or one hour if unknown |
| Duration | For a whole number of seconds, minutes, or hours up to `24h`, for example `30m` or `2h` |
| `always` | Whenever a timed monitor is about to expire |
| `off` or `never` | Only with your next message |

Session monitors (`lasts: session`) run for the session. Standing monitors (`lasts: standing`)
pause when no workers run and resume when a worker starts. Neither expires. Arko saves the
warning policy and background delay with the session. Change either in `/settings` or on resume.

## Terminal and web page

| Key | Full-screen view |
|---|---|
| Enter | Send a message. While the agent works, this adds to its task. |
| Ctrl+J or Shift+Enter where supported | Start a new line. |
| Ctrl+O | Cycle through Full, Quiet (one line per worker), and Messages. |
| Ctrl+T, Tab, or ↓ from the input | Open the agent list, including workers that finished in the last five minutes. |
| Tab and Shift+Tab in the list | Move between agents and the input. Enter shows a worker's work. Esc goes back. |
| Ctrl+C | Stop the turn. Workers keep running. |
| Alt+Q | Open the [answer panel](questions.md) for questions. |
| Alt+A | Open the [approval tray](approvals.md). Use `/approve` and `/reject` at the line prompt. |
| Ctrl+R | Start [dictation](dictation.md) in builds with that feature. `/dictate` also works at the line prompt. |

Use `/view full`, `/view quiet`, or `/view messages` to pick a view directly. `/copy` copies
the agent's last reply. In the transcript or answer panel, drag to select and release to copy.
Double-click to copy a word or triple-click to copy a line. Click “more lines” under a command
to expand its output and the last line to fold it again.

By default the full-screen view and web page fold thinking to one line. Click to expand it.
The line prompt omits it. `--show-thinking` expands it and prints the main agent's thinking as
it arrives at the line prompt. `--hide-thinking` skips requests for thinking text and hides it
without disabling reasoning. Use it if your provider refuses summaries, for example if OpenAI
hasn't verified your API organization.

Use `/settings` to change the view, mouse, theme, and session preferences. Themes preview as
you browse unless you turn Previews off. Put custom GPUI Kit themes in `themes` in Arko's
folder. `/notes` lists [kept notes](kept-notes.md) for the main agent and workers.

### Remote access

`--remote` or `/remote` serves the [web page](web-page.md) at `127.0.0.1:8765` by default.
Pass a port, address, or both. `--remote 0.0.0.0` or `--remote 0.0.0.0:PORT` makes the page
available on your network. The page has no TLS. On an untrusted network, use Tailscale or an
SSH tunnel.

Arko prints one-time links in order of preference, starting with the local network, then
Tailscale, other addresses, and VPN tunnels. The QR code uses the first link. `/remote qr
[INTERFACE]` generates another. Open a link within 10 minutes and approve the device. Anyone
you approve can act in the session. `/remote off` stops sharing. `/remote new-key` invalidates
all links and ends device sessions without stopping the page.

## Environment variables

`ARKO_HOME` sets Arko's data folder. By default it's `arko` in your data directory, for example
`~/.local/share/arko` on Linux. `ARKO_DICTATION_WAV=FILE` uses a WAV file instead of the
microphone. Set these in the environment, not in `.env`.

For the settings below, the environment takes precedence. Arko then checks the nearest `.env`
in the working directory or a parent, the `.env` beside the executable, and the `.env` in
Arko's data folder. The first value wins. Command-line options override these defaults.

| Variable | Value |
|---|---|
| `ARKO_CODEX_AUTH` | One or more Codex `auth.json` paths. Use the `PATH` separator (`:` on Unix, `;` on Windows). In `.env`, relative paths start at the file's directory. |
| `ARKO_OPENAI_AUTH` | `chatgpt` or `api-key` |
| `ARKO_CACHE_1H` | `1` for `--long-cache`, `0` to turn it off |
| `ARKO_BUILTIN_SKILLS` | `0` to disable all built-in skills, `1` to enable them |
| `ARKO_BUILTIN_SKILLS_OFF` | Comma-separated names of built-in skills to skip |
| `ARKO_TOOLS` | `classic` (default), `both`, or `code` |
| `ARKO_SHELL` | `powershell` (default) or `cmd` on Windows |
| `ARKO_WORKER_BILLING` | `plans`, `ask` (default), or `api` |
| `ARKO_API_BUDGET` | Dollars per day, `on` for $10, or `off` (default) |
| `ARKO_SYMBOLS` | `full`, `basic` (substitutes for missing characters in the classic Windows console), or `ascii` |
| `ARKO_THEME` | A theme name like `Windows Dark`, `macOS Classic Dark` (default), or `terminal` for the terminal's own colours |
| `ARKO_REMOTE_HOST` | Interface or address to list first in the web page links |
| `ARKO_INDEX_LIMITS` | Default results per search mode, for example `lexical=50,semantic=5` |
| `ARKO_COMMAND_MEMORY_LIMIT` | [Memory limit per command](command-limits.md) on Linux and Windows, for example `8G`, `4096M`, or `off` |

## Indexes

`arko index create [PATH]` indexes a directory, by default the current one. Run it again to
update the index. Agents can also create and search indexes. `arko index --help` lists the
commands and `arko index COMMAND --help` lists each command's arguments.

```sh
arko index create . --kind code --no-embed
arko index search --mode lexical 'parse_config'
arko index embed --estimate
```

### Creating an index

With `--kind auto`, Arko chooses the index type from the files. `code` uses `voyage-code-4`
and `docs` uses `voyage-4`.
Arko also accepts `doc` and `documentation` for `docs`. `--name` overrides the directory name.
`--include` and `--exclude` take gitignore-style patterns. Repeat the option or separate patterns
with commas.

Without `VOYAGE_API_KEY`, Arko searches by keyword. With a key, `create` estimates the cost and
sends chunks to Voyage for embedding. Use `--no-embed` to keep the index local or `--no-wait`
to build and estimate now but defer embedding until monitoring runs or you run `arko index
embed`. `--max-embed-tokens` caps each run at `5M` tokens by default. You can specify the
limit as `200k`, `5M`, or `5000000`.

### Searching

`arko index search QUERY` searches indexes for the current directory. Use `--index` (`-i`) to
name one or give a path to a directory or file inside it. `--path-prefix` restricts results to
an absolute path or one relative to the current directory. Without `--index` it also selects
the indexes. `--language` filters by language, for example `rust`, `python`, or `markdown`.

| `--mode` (`-m`) | Search | Default results |
|---|---|---|
| `hybrid` (`auto`) | Keywords and meaning. The default uses keywords alone if embeddings aren't available. | 10 |
| `semantic` (`dense`, `vector`) | Meaning | 10 |
| `lexical` (`bm25`, `keyword`, `keywords`) | Literal matches in path order | 100 |

`--limit` (`-n`) overrides `ARKO_INDEX_LIMITS`. Hybrid and semantic searches return at most 50
results. `--lines N` sets the snippet length (default 3). `--full` shows whole functions,
types, or sections with line numbers for top results, as agents see them.

Lexical searches show the matching lines. `--ignore-case` ignores case for ASCII letters.
`--exhaustive` returns all matches regardless of `--limit`. To see the next page use `--after`
with the cursor Arko prints, for example `src/a.rs:804:5`. Arko quotes it for POSIX shells and
PowerShell.

### Updating and removing indexes

Use `arko index list` to find names and `arko index status` to check health, coverage, and cost.
Status shows all indexes unless you give a name or root path. `update` and `embed` default to
the current directory's index. Name one if several match.

- `update` rebuilds changed files and updates embeddings when enabled. `--force` rebuilds even
  when nothing changed.
- `embed` embeds chunks without vectors. `--estimate` only estimates the cost and is free.
  `--max-tokens` overrides the index's cap for this run.
- Arko monitors indexes for the working directory while it runs and other indexes once an
  agent searches them. Disable this with `--no-monitor` at creation or `monitor INDEX off`.
  `monitor INDEX on` restores it.
- `watch` keeps monitored indexes for the current directory up to date until Ctrl+C. Give
  names or root paths to choose indexes or `--all` for all monitored indexes.
- `--lifetime keep` (the default) keeps an index indefinitely. Set a positive number of days
  instead, for example `7` or `30`, to expire it after that many days of Arko use without a
  search. Change it with `lifetime INDEX keep` or `lifetime INDEX DAYS`.
- `remove INDEX` deletes the index but leaves the indexed files alone.
