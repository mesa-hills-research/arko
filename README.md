<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/mesa-hills-research/arko/master/assets/readme-header-dark.svg">
    <img src="https://raw.githubusercontent.com/mesa-hills-research/arko/master/assets/readme-header-light.svg" alt="Arko" width="247">
  </picture>
</h1>

Arko is a general-purpose agent for the terminal. It uses a shell, background jobs, and file
tools to work in your project. The main agent can start workers to run tasks in parallel while
it continues its own work. Each worker runs in the working directory or in its own git worktree.

Arko supports Claude, OpenAI, Gemini, and OpenRouter models. You can also use your Claude plan
through Claude Code or your Google AI plan through Antigravity.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://raw.githubusercontent.com/mesa-hills-research/arko/master/docs/images/arko-demo-still.png">
  <img src="https://raw.githubusercontent.com/mesa-hills-research/arko/master/docs/images/arko-demo.gif" alt="Arko's lead agent runs a project's tests, starts three workers that fix the three failing modules in parallel, and reports all seven tests passing once their results come back." width="830">
</picture>

## Sessions

- Run Arko in the full-screen view to follow the session and its workers. You can also use a
  line prompt (`--repl`) or send one prompt and print the reply (`-p`).
- Continue or resume a saved session. As the context fills, Arko hands the work over to a fresh
  conversation.
- Switch the main agent's model mid-session with `/model`. The new conversation starts with the
  old model's report and a brief of the old conversation. The new model can read the rest as
  needed. Workers keep running.
- Answer the agent's [questions](docs/questions.md) in a panel or send a message when you're
  ready. Use the [approval tray](docs/approvals.md) to respond to several requests at once,
  including requests for MCP servers, skills, and worker profiles.
- Join a session from a browser on your phone or another device with `--remote`. Open the [web
  page](docs/web-page.md) with a one-time link, then approve the device.
- [Dictate](docs/dictation.md) into the message box with `/dictate` or Ctrl+R. Speech
  recognition runs on your computer.
- Choose a theme for the full-screen view or supply your own in GPUI Kit's format.

## Models and workers

- Filter the list of all OpenRouter models and choose one. Use [routing
  settings](docs/openrouter.md) to choose the region and providers that serve the model or to
  require zero data retention.
- The agent chooses a model and effort for each worker or uses your [worker
  profiles](docs/worker-profiles.md). You can choose [which skills and MCP servers each worker
  gets](docs/worker-profiles.md#skills-and-mcp-servers-for-a-worker).
- [Workers can start other workers](docs/worker-profiles.md#workers-that-start-workers) up to a
  depth you set.
- Arko uses your Claude and ChatGPT plans first and asks before [billing a worker per
  token](docs/worker-profiles.md#worker-billing). You can set a daily API budget.
- The main agent can keep [notes](docs/kept-notes.md) for itself and its workers. Arko restores
  them after a handover or compaction and when you resume a conversation.

## Tools and skills

- Index code and docs with `arko index`. Arko keeps the indexes up to date while it runs.
- In [code mode](docs/code-mode.md) (`--tools both`), the agent can call its tools from
  JavaScript. The code runs in a separate process with time and memory limits. With `--tools
  code`, the agent can use file tools, the shell, and index searches only through JavaScript.
- Configure [MCP servers](docs/mcp.md) in Claude Code's `.mcp.json` format or approve servers
  the agent adds.
- Load [skills](docs/skills.md) from `.agents/skills` or `.claude/skills`. You can restrict a
  skill to certain models or to the main agent. The agent can save skills with your approval.
- Arko includes three skills. `prose` covers writing, `ui-taste` covers anything a user sees,
  and `worker-choice` covers each worker's model, effort, and billing.
- The agent saves skills, MCP servers, and worker profiles for a project in a
  [`.arko` folder](docs/arko-folder.md) that git ignores by default.

## Install

Arko needs Rust 1.89 or later and a C compiler. The `arko-tui` package on crates.io installs the
`arko` command.

```bash
cargo install arko-tui
```

To install from source:

```bash
git clone https://github.com/mesa-hills-research/arko.git
cd arko
cargo install --path .
```

## Usage

```bash
arko                                 # start a session in the current directory
arko -m sonnet                       # pick the model
arko -p "List the TODOs in src/"     # send one message, print the reply, and exit
arko -c                              # continue the last session here
arko --remote 0.0.0.0                # also serve the web page to your network
```

Arko serves the web page without TLS. Use `--remote 0.0.0.0` only on networks you trust.

Arko chooses a model based on the credentials it finds. You can use an API key or sign in:

- For [API keys](docs/api-keys.md), set `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`,
  or `OPENROUTER_API_KEY`. If a key is missing, Arko asks for it on the setup screen and saves
  it in your system's keyring.
- Sign in to Codex to use ChatGPT. Manage [ChatGPT logins](docs/chatgpt-logins.md) with
  `/chatgpt`. A second login takes over when the first reaches its usage limit.
- Sign in to Claude Code for `cc:` models or [Antigravity](docs/antigravity.md) for `agy:`
  models.

Set `VOYAGE_API_KEY` for semantic search. Without it, Arko searches the indexes by keyword.

In a session, `/help` lists the keys and commands. Use `/settings` to manage the view, theme,
web page, API keys, and ChatGPT logins. `arko --help` lists the options. See the [command-line
reference](docs/cli.md) for model aliases, defaults, and environment variables.

By default Arko uses the first words of your first message as the [session
name](docs/session-names.md). You can have a model name sessions instead.

## Library

Use `arko::Engine` to open and drive a session or `arko::spawn` to run several sessions side by
side in one process. Your app displays the session feed and sends user input to the session.

The library is called `arko`. Set `default-features = false` to omit the terminal front ends.
Enable `remote` to include the web page.

```toml
[dependencies]
arko-tui = { version = "=0.27.1", default-features = false, features = ["remote"] }
```

Run `cargo doc --open` to build the API docs. The migration guides cover upgrades [from 0.21 to
0.22](docs/migrating-to-0.22.md), [from 0.20](docs/migrating-to-0.21.md), and [from
0.19](docs/migrating-to-0.20.md). For settings pages, see [listing extensions and managing
project approvals](docs/extensions.md), [approvals](docs/approvals.md), [worker
profiles](docs/worker-profiles.md), and [skills](docs/skills.md).

## Tests

```bash
cargo test
```

The tests use a mock model server and need no API keys. See [CONTRIBUTING.md](CONTRIBUTING.md)
to build against a local checkout of the `arko_framework` crates.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option. See [NOTICE](NOTICE) for the bundled font and themes.
