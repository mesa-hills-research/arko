# ChatGPT logins

Arko signs in to ChatGPT with a Codex `auth.json`. Several logins can take turns, and Arko uses
them in order.

## Setting them

`ARKO_CODEX_AUTH` names the files, separated as `PATH` is (`:`, and `;` on Windows). One path
works as it always did. Without it, Arko uses Codex's own login, `$CODEX_HOME/auth.json` or
`~/.codex/auth.json`. `--codex-auth FILE` names one for a single session.

While Arko runs, `/chatgpt` manages the list and saves it in `chatgpt-logins.json` in Arko's
folder, which `ARKO_CODEX_AUTH` comes before. The file holds only the paths, and the tokens stay in
Codex's `auth.json`, which Codex and Arko both refresh.

| Command | What it does |
|---|---|
| `/chatgpt` | Lists the logins, which one serves and which are set aside. |
| `/chatgpt add PATH` | Adds a file after the others. |
| `/chatgpt remove N` | Removes login N, by its number or its path. |
| `/chatgpt first N` | Puts login N first. |

`/settings` shows the list. A change is used from the next request of the main agent and the
workers. The web page lists the logins but changes nothing.

## Taking over

Requests go to the first login. When the backend says it reached its usage limit, or its credits
or quota ran out, Arko sets it aside and goes on with the next one at once. It comes back to the
first after the reset. A login with credits left keeps serving on them. When every login is set
aside, the agents wait for the earliest reset, as they do with one.

A conversation goes on when another login takes over. Each login is sent only the reasoning it
produced during the run, and the conversation keeps everything. Reasoning saved from an earlier run
counts as the first login's, so a resumed conversation sends it to the first login, even when a
second one produced it.

## Credits and usage

The status line, `/cost`, `worker_options` and the web page show the plan usage of the login that
served last, with its credits when the backend reports them, and how many other logins are set aside.

The full-screen status line names the plans when more than one was used. Credits have at most two
decimals, and billed costs are split into `main` and `workers`. In `/settings`, turn on **API prices**
to estimate plan-covered calls at API list prices.

```text
Claude 5h: 0% · 7d: 98% · ChatGPT 5h: 12% · 7d: 40% · credits: 12.50 · workers: $8.40
```

`/cost`, `worker_options` and the web page keep the longer form.

```text
ChatGPT plan 5 h 12%, 7 d 82%, credits left 12.50, 1 set aside
ChatGPT plan 5 h 12%, 7 d 82%, unlimited credits
```

It says "has credits" when the backend gives no amount, and nothing about credits when there are
none. The Claude plan has no credits. It shows its extra usage instead when that is on, with the
amounts when Claude Code gives them.

```text
Claude plan 5 h 12%, 7 d 71%, extra usage $271.40 of $500.00
Claude plan 5 h 12%, 7 d 71%, extra usage on
```

## Context window

On the ChatGPT login, Arko goes by each OpenAI model's context window in its copy of Codex's model
catalog, 272k tokens on most models and 500k on GPT-6.2 Sol, GPT-6.1 Sol and GPT-6.1 Terra. The
window is Arko's own, since requests don't carry one, and GPT-6 Astra took a request of 431,529
input tokens on the ChatGPT login. `/context-window` raises a model's window as Codex's
`model_context_window` does, up to the most the catalog allows, which is 872k on GPT-5.6 and GPT-6
models. A larger size is held to that most. GPT-5.5 and models the catalog lacks keep their window.

| Command | What it does |
|---|---|
| `/context-window` | Lists the main agent's window and every window raised. |
| `/context-window MODEL SIZE` | Sets MODEL's window, such as `/context-window gpt-6-astra 600k`. |
| `/context-window SIZE` | Sets the main agent's. |
| `/context-window MODEL max` | Sets the most MODEL takes. |
| `/context-window MODEL default` | Goes back to the catalog's window. |

The default handover size follows the window, 90% of it less 22k for the report and the step's
results, so Astra hands over at 762,800 tokens with an 872k window. Agents on their model's default
size go by it from their next step. `/handover-at` takes up to 95% of the window, and a size set
with it stays. The overflow guard and the context shown go by the window too.

The windows are kept by model ID in `context-windows.json` in Arko's folder, for every session. The
session you change one in uses it from its next request, and other open sessions when they open
again. In the terminal, `/settings` has the main agent's window under Handover.

## When a file changes

`codex login` can sign a file in to another account. Arko reads the file again before the next
request, and once more when a request is rejected as revoked. The login then signs in as the
account the file holds, and the rejected request is sent again. A file that can't be read, holds no
login, or holds an account another login already has changes nothing, and the error shows as
before.

## Daybreak

Daybreak is OpenAI's broader access for authorized cybersecurity work on approved ChatGPT logins.
`/daybreak` lists the default, the models with their own settings and the models that offer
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

The main agent and each worker use their own model's setting. Each request names a program from
the ones the login's catalog lists for that model, Daybreak Blue where offered (else Daybreak
Red), or the standard treatment when off.

| The catalog lists for the model | Daybreak on | Daybreak off |
|---|---|---|
| Daybreak and standard | Daybreak | standard |
| standard only | The turn ends before the request is sent. | standard |
| Daybreak only | Daybreak | No program |
| nothing | No program, said once per model | No program |

Arko keeps the settings in `daybreak.json` in its folder. A setting from an older version stays
as the default. A change applies from the next request in this session and when other sessions
open again.

Arko reads the catalog when a session opens. A request or `/daybreak` reads it again if it's over
five minutes old or a response says it changed. If the fetch fails or takes over five seconds,
Arko treats the programs as unknown until the next try. It can still use an earlier catalog to
ask for the standard treatment, but not for Daybreak.

## In an app

`arko::accounts` has `chatgpt_logins_in`, `add_chatgpt_login`, `remove_chatgpt_login` and
`first_chatgpt_login` for the list of an Arko folder, `set_chatgpt_login` for a list of one, and
`clear_chatgpt_login` for Codex's own. `login_changes` tells when a folder's list changes, and the
sessions open on the folder in the same process use the change at once.

`remote::PlanStatus` holds each plan's usage as `windows`, `credits`, `set_aside` and `extra_usage`
beside the `text` line.
