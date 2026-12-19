# Session names

By default Arko names a session after the first words of its first message. It truncates the
name at a word boundary within 30 display columns ("Fix the flaky scroll test in…"). You can ask
a model to name sessions instead. A name you give a session always takes precedence. Branches
keep "Branch of …".

## Naming by a model

In `/session-names`, choose First words or Named by a model. The second choice lists four ways
to request a name. Press Space to enable or disable a way, Shift+↑ or Shift+↓ to move it, and
Enter to save.

| Way | In the list | What it uses |
|---|---|---|
| `claude-plan` | Haiku 5.5 · Claude Plan | Haiku 5.5 in Claude Code, on your Claude plan |
| `chatgpt-plan` | GPT-6 Luna · ChatGPT Plan | GPT-6 Luna through your ChatGPT login |
| `claude-key` | Haiku 5.5 · Anthropic API | Haiku 5.5 with your Anthropic API key, billed per token |
| `openai-key` | GPT-6 Luna · OpenAI API | GPT-6 Luna with your OpenAI API key, billed per token |

Choosing Named by a model enables naming through both plans. Naming with an API key starts
disabled because it costs money per token. Each request uses low effort and asks for 2 to 5
words in the language of the message.
Arko accepts names of 1 to 5 words that fit in 40 display columns.

Arko sends only the first 2,000 characters of your first message. It tries each enabled way in
order until one returns a usable name. It skips any that are unavailable, for example if Claude
Code isn't installed or signed in with a Claude plan, or a login or key is missing. A way you've
disabled never gets the message, even while Arko checks Claude Code.

Arko tries the next way if a request fails, returns an unusable name, or sends nothing for two
minutes. It never cuts off a request that's still working because that would waste the work
already done. If all ways fail, the first words remain the name.

Naming runs in the background without delaying the first turn and continues even if you close
the session. Arko shows a name only for the first message that prompted it.

- If you delete the session, Arko stops naming it without trying another way.
- If you edit the first message, Arko stops the original request and names the session from the
  new message. This also applies if you closed and reopened the session in the meantime.
- Quitting Arko stops all naming requests and any Claude Code processes they started.

To use the Claude plan, Claude Code must be signed in with that plan. Arko clears variables that
could change the account or billing (`ANTHROPIC_*`, Bedrock, Vertex, and Foundry settings) for
that request.

The menu opens immediately. As checks finish, it lists any missing requirements under each way.
These commands work in every front end:

| Command | What it does |
|---|---|
| `/session-names` | Opens the menu in the full-screen view and shows the setting elsewhere. |
| `/session-names words` | Names sessions after their first words. |
| `/session-names WAY...` | Asks a model for a name by trying each way in the order given. |

Arko stores the ordered list in `session-names.json` in its folder. An empty or missing list
selects First words. Arko rereads the list before each request. It skips disabled ways and
discards names from ways you disable while a request is in progress.

## In an app

Use `arko::session_names` to manage names:

- `load` and `save` read and write the list. `Way` provides the command names and labels.
  `arranged` returns the menu order.
- `missing` reports the requirements each way lacks. Call it off the UI thread because it
  runs `claude` to check Claude Code.
- `short_name` truncates at grapheme boundaries so it won't split an emoji or a flag.

Read session names from `sessions::list` or the session status. A session started with `spawn`
keeps its thread after closing if a naming request is still in progress. When your app quits,
call `session_names::stop_in` with the Arko folder or `stop_all` for every folder. These
functions stop running naming requests and their Claude Code processes. They return when all
have stopped or after two seconds.
