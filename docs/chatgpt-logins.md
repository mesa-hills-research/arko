# ChatGPT logins

Arko signs in to ChatGPT with a Codex `auth.json` file. If you provide several logins, Arko
tries them in order. Use `chatgpt:sol` to run Sol on your plan even in a session that uses an
[API key](api-keys.md) for plain OpenAI names. `openai:sol` bills per token instead.

## Setting them

Set `ARKO_CODEX_AUTH` to one or more file paths. Use the same separator as `PATH` (`:` on Unix
and `;` on Windows). For a single session, use `--codex-auth FILE`. By default Arko uses the
Codex login in `$CODEX_HOME/auth.json` or `~/.codex/auth.json`.

Use `/chatgpt` during a session to manage the list. Arko saves the paths in
`chatgpt-logins.json` in Arko's folder. `ARKO_CODEX_AUTH` takes precedence over this file.
Tokens stay in the Codex `auth.json` files. Both Codex and Arko refresh them.

| Command | What it does |
|---|---|
| `/chatgpt` | Lists the logins and shows which is active and which are set aside. |
| `/chatgpt add PATH` | Appends a file to the list. |
| `/chatgpt remove N` | Removes a login by number or path. |
| `/chatgpt first N` | Puts login N first. |

`/settings` shows the list. Changes take effect on the next request from each agent, including
workers. Adding a login makes `chatgpt:` models available immediately. It leaves any existing
default for plain OpenAI names in place. The list on the web page is read-only.

## Taking over

Arko sends requests to the first login. If the backend reports that the login reached its usage
limit or ran out of credits or quota, Arko sets it aside and immediately switches to the next
one. It returns to the first after the reset. A login with credits left keeps serving requests
on those credits. When every login is set aside, the agents wait for the earliest reset, just as
they do with one login. They don't switch to an API key.

Switching logins doesn't interrupt the conversation. Arko keeps all reasoning but sends each
login only the reasoning it produced during the run. When you resume a conversation, Arko treats
all reasoning from earlier runs as the first login's and sends it to that login, even if another
one produced it.

## Credits and usage

The status line, `/cost`, `worker_options`, and the web page show plan usage for the last login
used. They also show its credits if the backend reports them and the number of other logins set
aside.

The full-screen status line names each plan if you've used more than one. It shows credits to at
most two decimal places and splits billed costs into `main` and `workers`. Turn on **API
prices** in `/settings` to estimate the cost of plan-covered calls at API list prices.

```text
Claude 5h: 0% · 7d: 98% · ChatGPT 5h: 12% · 7d: 40% · credits: 12.50 · workers: $8.40
```

`/cost`, `worker_options`, and the web page keep the longer form.

```text
ChatGPT plan 5 h 12%, 7 d 82%, credits left 12.50, 1 set aside
ChatGPT plan 5 h 12%, 7 d 82%, unlimited credits
```

Arko shows "has credits" if the backend reports credits without an amount. It omits credits if
there are none. The Claude plan has no credits. Instead Arko shows extra usage if enabled and
includes amounts when Claude Code reports them.

```text
Claude plan 5 h 12%, 7 d 71%, extra usage $271.40 of $500.00
Claude plan 5 h 12%, 7 d 71%, extra usage on
```

## Context window

For ChatGPT logins, Arko uses the context window for each OpenAI model in its copy of the Codex
model catalog. The catalog lists 272k tokens for most models and 500k for GPT-6.2 Sol, GPT-6.1
Sol, and GPT-6.1 Terra. Arko applies the limit locally. Requests don't specify a window.

Use `/context-window` to raise the limit as you would with `model_context_window` in Codex. Arko
caps larger values at the catalog maximum (872k tokens for GPT-5.6 and GPT-6 models). The window
stays fixed for GPT-5.5 and models missing from the catalog.

| Command | What it does |
|---|---|
| `/context-window` | Lists the main agent's window and all windows you've increased. |
| `/context-window MODEL SIZE` | Sets the window for MODEL, for example `/context-window gpt-6-astra 600k`. |
| `/context-window SIZE` | Sets the main agent's window. |
| `/context-window MODEL max` | Uses the largest window available for MODEL. |
| `/context-window MODEL default` | Restores the catalog's window. |

The default handover size is 90% of the window minus 22k tokens for the report and the step's
results. With an 872k window, Astra hands over at 762,800 tokens. Agents using the default size
adjust on their next step. An explicit size set with `/handover-at` stays in effect. The command
accepts up to 95% of the window. The overflow guard and context display also use the window.

Arko saves windows by model ID in `context-windows.json` in its folder. They apply to all
sessions. The current session uses a change on its next request. Other open sessions use it when
you reopen them. In the terminal, look under Handover in `/settings` for the main agent's
window.

## When a file changes

`codex login` can switch the account associated with a file. Arko rereads the file before the
next request and again if a request fails because the login was revoked. Arko switches to the
account in the file and retries the rejected request.

If the file is unreadable, contains no login, or specifies an account already in use by another
login, Arko keeps the current login and shows the original error.

## Daybreak

Daybreak is OpenAI's broader access for authorized cybersecurity work on approved ChatGPT logins.
`/daybreak` lists the default, the models with their own settings, and the models that offer
Daybreak on the current login. Offers can change and differ between logins.

`/daybreak on` or `/daybreak off` sets the default (off at first). To set one OpenAI model, give
its ID or short name as in `/model`. For example, if the login offers Daybreak on GPT-6 Sol,
these commands ask for it there and use the standard treatment on Astra:

```text
/daybreak gpt-6-sol on
/daybreak astra off
```

`sol` names GPT-6.2 Sol, so use `gpt-6-sol` for GPT-6 Sol. Arko saves the full model ID, so the
setting stays with that model even if the short name changes. `/daybreak astra default` puts
Astra back on the default.

The main agent and each worker use their own model's setting. Arko selects a program for each
request from the model's entry in the login's catalog. When Daybreak is on, Arko prefers
Daybreak Blue over Daybreak Red. When it's off, Arko requests standard treatment if available.

| The catalog lists for the model | Daybreak on | Daybreak off |
|---|---|---|
| Daybreak and standard | Daybreak | standard |
| standard only | The turn ends before the request is sent. | standard |
| Daybreak only | Daybreak | No program |
| nothing | No program, said once per model | No program |

Arko stores the settings in `daybreak.json` in its folder. An older version's setting stays
the default. A change takes effect on the next request in this session and when other sessions
reopen.

Arko reads the catalog when a session opens. On a request or `/daybreak`, Arko refreshes the
catalog if it's over five minutes old or a response reports a change. If the fetch fails or
takes more than five seconds, Arko treats the programs as unknown until the next attempt. It can
still use an earlier catalog for standard treatment but not for Daybreak.

## In an app

Use `arko::accounts` to manage logins for an Arko folder:

- Use `chatgpt_logins_in`, `add_chatgpt_login`, and `remove_chatgpt_login` to list, add, and
  remove logins. `first_chatgpt_login` moves a login to the front of the list.
- `set_chatgpt_login` sets a single login. `clear_chatgpt_login` restores the Codex default.
- `login_changes` reports changes to the list. Open sessions using that folder in the same
  process pick up changes immediately.

`remote::PlanStatus` includes `windows`, `credits`, `set_aside`, and `extra_usage` for each plan
alongside the `text` line.
