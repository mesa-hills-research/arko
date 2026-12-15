//! The command line, with its flags (`Args`), and `run`, which opens the session
//! they ask for and runs it at the full screen, at the line prompt or with -p.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;

use crate::agents::Effort;
use crate::credentials::VOYAGE_KEY;
use crate::engine::{Engine, FrontEnd, RunEnd};
use crate::options::{Options, SessionChoice};
use crate::providers::OpenAiAuth;
use crate::shell::WindowsShell;
use crate::terminal::TerminalPrompter;
use crate::ui::Input;
use crate::{credentials, handover, index, project, remote, session, shell, term, tui, ui};

#[derive(Parser, Debug)]
#[command(
    name = "arko",
    version = crate::build_info::ID,
    about = "A general-purpose agent for the terminal, with a shell, background jobs, file tools and workers that run in parallel.",
    after_help = "Credentials\nClaude models use ANTHROPIC_API_KEY. OpenAI models use a ChatGPT login or OPENAI_API_KEY, one per session (--openai-auth). The ChatGPT login is a Codex auth.json (--codex-auth, else ARKO_CODEX_AUTH, else the ones chosen with /chatgpt or on the setup screen, which Arko keeps in chatgpt-logins.json in its folder, else Codex's own from `codex login`), or OPENAI_OAUTH_ACCESS_TOKEN with OPENAI_OAUTH_ACCOUNT_ID. ARKO_CODEX_AUTH can name several files, separated as PATH is (`:`, and `;` on Windows). Arko uses those logins in order, and the next takes over when one reaches its usage limit. /chatgpt lists, adds, removes and orders them while Arko runs, and a login you sign in to another account with `codex login` is used from the next request. Gemini models use GEMINI_API_KEY (or GOOGLE_API_KEY), and openrouter: models OPENROUTER_API_KEY. cc: models run in your installed Claude Code (`claude`, signed in with `claude auth login`) on your Claude plan. They don't use ANTHROPIC_API_KEY. agy: models run in Antigravity on your Google AI plan. Install the CLI and run `agy` to sign in. API keys come from the system's keyring (the Keychain, Credential Manager, or the Secret Service on Linux), else from the environment, and never from a .env file. When a key is missing, Arko asks for it and saves it in the keyring. Where no keyring is reachable, it says to set the key in the environment. --setup opens that screen. While Arko runs, /keys (also in /settings) adds, replaces and removes API keys, and a key added is used at once.\n\nSettings\nARKO_CODEX_AUTH, ARKO_OPENAI_AUTH (chatgpt or api-key), ARKO_CACHE_1H (1 turns on --long-cache), ARKO_BUILTIN_SKILLS (0 turns off the built-in skills), ARKO_BUILTIN_SKILLS_OFF (the built-in skills to leave out, separated by commas), ARKO_TOOLS (classic, both or code, see --tools), ARKO_SHELL (cmd or powershell, on Windows), ARKO_WORKER_BILLING (plans, ask or api), ARKO_API_BUDGET (dollars a day, or off), ARKO_SYMBOLS, ARKO_THEME, ARKO_REMOTE_HOST, ARKO_INDEX_LIMITS (the index searches' results by default per mode, such as lexical=50,semantic=5) and ARKO_COMMAND_MEMORY_LIMIT (a per-command memory cap on Linux and Windows, such as 8G or 4096M, or off) can be in the environment or in a .env file. Arko reads the nearest .env in the session's working directory or a parent, then one beside the arko program, then the one in Arko's folder (ARKO_HOME, else arko in your data directory, such as ~/.local/share/arko).\n\nThe screen\nIn a terminal, Arko shows the session full screen (--repl keeps the line prompt). Enter sends, and Ctrl+J (or Shift+Enter where the terminal reports it) starts a new line. While the agent works, what you send adds to its task. Ctrl+O switches the view between full, quiet (each worker as one line) and messages. Ctrl+T, or Tab or ↓ from the input, reaches the agent list (the main agent, the workers running and those that ended in the last five minutes). There Tab and Shift+Tab move through it and on to the input, Enter shows a worker's own work, and Esc goes back. Ctrl+C stops the turn, and the workers go on. While the agent shown runs a long call (a shell command, an MCP tool's call, index_create), Ctrl+B moves it to the background. While the agent waits for you, the status line counts down the prompt cache's time when the provider gives one (\"cache 3:12\"), warns in its last minute and then says \"cache expired\". While keep-warm will refresh it first, it says \"cache warm until 07:00\" instead. A resumed session counts from its last request. The agent waits for answers to its questions unless it has work no answer could change. When you aren't typing they open an answer panel above the message box, else a chip says the agent asks, and Alt+Q opens it. The panel shows one question at a time, then a summary. Number keys pick a choice or \"You decide\", ↑↓ and Space select choices, and typing gives your own answer. Enter goes on, then sends from the summary and leaves unanswered questions open. Esc answers in a message instead (Backspace in the empty box takes the questions off it), and Ctrl+N dismisses them. Any other message answers none of them. Requests for your approval, such as an MCP server an agent adds, a skill or worker profile it saves for every project, or a worker billed per token, wait in the approval tray above the message box. Alt+A gives it the keys. There ↑↓ move, Space selects, Enter approves those selected and rejects the rest, R rejects them all, V opens a row's details, M flips Include message and Esc goes back. With Include message on, what the message box holds goes to the agent with your answer. At the line prompt, /approve and /reject answer them. Drag over the transcript, or over the answer panel, to select text, and it is copied when you let go. A double click copies a word, and a triple click a line. A click on a command's \"more lines\" shows its whole output, and a click on the line at its end folds it again. The agents' thinking shows as its first line, muted and italic, which a click opens the same way (the web page shows it folded too). --show-thinking shows it whole from the start, and --hide-thinking neither asks the models for it nor shows it. /help lists the keys, and /settings holds the view, the theme and its previews, the mouse, whether quitting with background jobs running asks first, outside access, the handover size, the context window on the ChatGPT login, when commands move to the background, monitor wakes (how long a monitor's warning wakes the agent), keep warm (whether every session keeps its prompt cache warm while it waits for you), who chooses the workers' models, worker billing, the daily API budget, worker depth, worker retry cap, message copies, whether agents ask before adding MCP servers, whether they ask before saving project skills, whether agents' project files stay out of git, whether the repository root's profiles are read, text replies, tools, Claude Code compaction (in a session on cc: models), the project instructions, the built-in skills, the web page, the API keys and the ChatGPT logins.\n\nThemes\nARKO_THEME picks a theme by name, such as \"macOS Classic Light\" or \"Windows Dark\". The default is macOS Classic Dark, and `terminal` keeps the terminal's own colours. Your own themes go in the themes folder in Arko's folder, in GPUI Kit's theme format. The theme list in /settings shows a theme when you rest on it, and Previews off there shows none until you choose one.\n\nOutside access\nThe agents change files only inside the working directory. /outside on, or --allow-outside-workspace (also when resuming), lets commands and the file tools change paths outside it too, and /outside off stops that. The agents are told when it changes, and workers follow it. Protected paths, such as the home directory itself, stay refused.\n\nBackground jobs\nA shell command or another long call (an MCP tool's call, index_create) still running after 10 minutes moves to the background as a job, and the agent carries on. The agent hears when it finishes, with a moved call's result, and a job that finishes while the agent waits for you starts a turn, as a worker's report does. Ctrl+B moves such a call to the background at once, and so does Move to background on the web page. /jobs lists the background jobs, and /jobs stop N or /jobs stop all stops them (the agent reads that you did with your next message). /background-after DURATION|off (also in /settings), or --background-after for a new or resumed session, sets the time. With -p, calls stay in the foreground, and only --background-after moves commands. Background jobs stop when Arko exits, so quitting while one runs asks first (/settings turns that off), and asks again about a job that started since. A session continued after that tells each agent, workers too, which of its jobs stopped. At the line prompt, /exit (or Ctrl+D) warns and a second one quits.\n\nMonitors\nThe agents can watch a command with a monitor, which alerts them of the output lines that match a pattern (a dev server's errors), or of a check run again and again whose result changes (a health URL starting to answer). Alerts reach the agent as notes while it works, at most once a minute, and an alert while it waits for you starts a turn. A timed monitor lasts up to 30 minutes, and before it ends the agent is asked whether to keep it. That warning wakes the agent while the prompt cache from your last message lasts (auto, which is 90% of it, and an hour where the provider gives no cache time). /monitor-wakes DURATION|auto|always|off (also in /settings), or --monitor-wakes for a new or resumed session, changes how long. A session monitor (`lasts: session`) lasts the whole session, and a standing monitor (`lasts: standing`) pauses when no workers run and resumes when one starts. Neither expires. /jobs lists the monitors with the other background jobs, and stops them. A monitor stops when Arko exits, and a session continued after that tells each agent which of its monitors stopped.\n\nKeep-warm\n/keep-warm keeps the main agent's prompt cache warm while the session waits for you, so your next message reads the cached conversation. It refreshes the cache out of band a little before it would expire (at 4:00 of a five-minute cache and at 55:00 of an hour's), and each message moves the next refresh. /keep-warm 8h keeps it warm for eight hours, /keep-warm until 7:00 until then and /keep-warm 10 for ten refreshes, and $5 after one stops it before its refreshes cost more. /keep-warm off stops it. /keep-warm default 15h $5 (also in /settings and on the web page) keeps every session warm for up to 15 hours after its last message or $5 at API prices, estimated on a plan, and /keep-warm in a session goes in its place there. It is off by default. Models that can't refresh out of band (Gemini, OpenRouter and Antigravity) aren't kept warm. A refresh that fails stops it. If the computer sleeps or its clock changes, keep-warm waits for your next message, since no one can tell how long ago the cache was used. So does a session that opens again, which keeps its keep-warm choice and what its refreshes cost. Keep-warm refreshes between turns, so the cache can't be refreshed while a question or an approval waits inside one. When keep-warm stops, a notice says why, how many refreshes it sent and what they cost.\n\nModels\n--model (-m) and --effort set the main agent's model, and --worker-model and --worker-effort the workers'. Before the conversation starts, /model MODEL [EFFORT] changes the main agent's model. After that it starts a new conversation on the model, which opens with a brief of the old one and reads the rest of it as it needs (earlier_conversation). The old model writes a report for it first when it can, and Ctrl-C skips that. The workers running report to the new conversation, and new workers that follow the main agent's model follow the new one. /resume goes back to the old conversation, on its own model. /model worker MODEL [EFFORT] sets the model of workers started from now on. /model worker main makes them follow the main agent again. A worker keeps the model it started on, also when it is resumed or continued. The main agent can choose another model and effort for a worker (see Worker profiles), so --worker-model and /model worker set the model of the workers it gives no choice. /model and /model worker without a model open a picker of the models you can use. The picker's second step starts on the effort the model ran at last.\n\nOpenRouter\nopenrouter:<slug> names any model OpenRouter serves. The picker's OpenRouter group lists the models you picked, with their context size and prices, and ends with a row for all the models OpenRouter lists that take tool calls, which you filter by typing. /model openrouter: and a few letters completes slugs from that list. /openrouter (a menu in the full-screen view, words elsewhere) sets zero data retention, no data collection, a region (any, us, eu or us-or-eu), how providers are ordered (price, throughput or latency), how precise they must be, and the providers to use or to leave out. They are saved in openrouter.json in Arko's folder, which also takes OpenRouter's other provider fields written by hand. Open sessions use a change from their next request. A region needs OpenRouter's Business or Enterprise plan, fewer models are offered in one, and the privacy settings of your OpenRouter account apply too. The list of models is read from OpenRouter without a key and kept for ten minutes.\n\nReplies\nIn a session you take part in, the main agent ends each turn with a plain reply. With -p it ends each turn by calling complete_task instead, so a reply that wasn't meant to be its last doesn't end the run. --text-replies and --no-text-replies choose for a new session, and /text-replies (also in /settings) changes it before the conversation starts. A resumed session keeps its own.\n\nProject instructions\nThe agents get AGENTS.md from the working directory, or CLAUDE.md when there is none. The main agent gets it once per conversation, in the first message. Each worker gets the same text once, in its first message, also when it works in a worktree of its own. Both get it again after a handover. --project-instructions both gives both files, each under its own name, and --project-instructions off neither. --no-worker-project-instructions keeps them from the workers. The flags work for a new session or a resumed one, and /project-instructions (also in /settings) changes them as you go. A change reaches the conversations and the workers that start after it.\n\nKept notes\nThe main agent can keep notes for itself and its workers (keep_note), such as something you asked it to do later, and update one in place. They come back on their own after a handover or a compaction and when /resume or -c goes back to a conversation, and a worker gets its notes in its first message and after its own handover. /notes lists them and /notes remove N removes one. They hold 16 KB in all.\n\nConversations\n/new starts a new conversation in the session, and /new continue starts one that carries the current one over on the same model, as a change of model does. /resume goes back to an earlier one. The screen opens a list to choose from. At the line prompt and on the web page, /resume lists them and /resume N goes back to number N. A resumed session (-c, --resume) goes on with the conversation it was in.\n\nHandovers\nWhen the main agent's input reaches the handover size (950k tokens on Claude models, 500k on Claude models through OpenRouter, 428k on GPT-6.2 Sol, GPT-6.1 Sol and GPT-6.1 Terra on the ChatGPT login and 222,800 on its other models, below where Codex compacts, 200k on others), it writes a report and goes on from it in a fresh conversation. On cc: models, Claude Code compacts the conversation at that size instead, and the agent goes on in the same conversation from Claude Code's summary. Workers do the same. --no-cc-compact has the agents on cc: models hand over as on the other providers, and --cc-compact has them compact, for a new session. /cc-compact (also in /settings) changes it before the conversation starts, and a resumed session keeps its own. /handover-at SIZE sets the size for the main agent and the workers in this session. Use /handover-at main SIZE or /handover-at workers SIZE to set just one group. /handover-at MODEL SIZE sets a size for workers on that model, using the same names as /model. For example, neon and agy:neon have separate sizes. /handover-at r3 SIZE sets a size for worker r3, and it keeps that size after a handover. A worker uses its own size first, then its model's, then the workers' size, then its model's default. Sizes are capped at 95% of what the model accepts, and a change takes effect at the next step. Use default instead of SIZE to clear a model or worker size. Leave out SIZE to see the size for that target, or run /handover-at on its own to list the sizes. /handover has the main agent hand over (or compact) now.\n\nContext window\nOn the ChatGPT login, Arko goes by each OpenAI model's context window in its copy of Codex's model catalog, 272k on most models and 500k on GPT-6.2 Sol, GPT-6.1 Sol and GPT-6.1 Terra. /context-window MODEL SIZE raises a model's window as Codex's model_context_window does, up to 872k on GPT-5.6 and GPT-6 models, and /context-window SIZE raises the main agent's. A larger size is held to that most. The default handover size follows the window (762,800 at 872k), /handover-at takes up to 95% of it and a size set with it stays, and the overflow guard and the context shown go by it. SIZE can be max, or default to go back, and /context-window alone lists the windows. They are kept in context-windows.json in Arko's folder for every session, and other open sessions take a change when they open again. In the full-screen view, /settings has the main agent's under Handover.\n\nDaybreak\nDaybreak is OpenAI's broader access for authorized cybersecurity work on approved ChatGPT logins. /daybreak lists the default, each model's setting and the models that offer it on this login. /daybreak MODEL on|off sets one OpenAI model by ID or short name, as in /daybreak gpt-6-sol on or /daybreak astra off. /daybreak MODEL default puts it back on the default. /daybreak on|off sets the default (off at first). The main agent and each worker use their own model's setting. With Daybreak on, a turn on a model that doesn't offer it ends before its request is sent. A model the catalog says nothing of goes without it, and the transcript says so once. Off asks for the standard treatment where listed. Settings are kept in daybreak.json in Arko's folder. Other open sessions take a change when they open again.\n\nCost\n/cost shows what the session billed. For work on a plan, it also shows the cost at API prices and the plan's usage, with a ChatGPT account's credits.\n\nMCP servers\nArko starts the MCP servers set up in --mcp-config files, in the project's .arko/mcp.json and .mcp.json (it asks first, and remembers the answer until the file's servers change) and in mcp.json in Arko's folder. They use Claude Code's format ({\"mcpServers\": {\"name\": {\"command\": ..., \"args\": [...], \"env\": {...}}}}) and talk over standard input and output. The agents reach them through one tool, mcp (its actions are servers, tools, call, start, stop, add and remove), so starting, stopping or adding a server keeps the prompt cache. A conversation saved with a tool for each MCP tool keeps those until its next handover, while new conversations and new workers get mcp at once. When such a server doesn't start, its tools keep the definitions the session last ran them with, so the prompt cache holds, and a call says the server isn't running. A session an older Arko opened last has no definitions kept, and its tools get plain ones. The main agent can add a server for the project (in .arko/mcp.json) or for every project, and asks you first unless you turned that off (see Approvals). An entry with \"workers\": false keeps a server to the main agent. Each open agent session runs its own copy of each server. An entry with \"shared\": true runs once for the sessions open in one app, which suits only a server that keeps nothing for a session (no browser, open files or per-project paths), and the agent proposes it only after checking that. A chat runs none. /mcp lists the servers, /mcp NAME shows one, and /mcp remove NAME removes one an agent added.\n\nSkills\nSkills are folders with a SKILL.md, in the project's .agents/skills, .claude/skills, .skills or .arko/skills, in skills in Arko's folder, or in ~/.agents/skills or ~/.claude/skills. A skill's models field lists the models whose agents see it (an ID, a short name such as haiku, or a pattern such as gpt-6*), and workers: false keeps it to the main agent. The main agent saves skills with add_skill, in the project's .arko/skills or, for every project, in skills in Arko's folder, and updates one an agent saved with edit_skill. A save or update for every project, a downloaded skill and one with auto_load: true always ask, and so does every save with review-skills on (see Approvals). An update's approval shows what it changes. /skills lists the skills, /skills NAME shows one, and /skills remove NAME removes one an agent saved. Arko has three built-in skills of its own, prose (for everything the agents write, from UI text to commit messages), ui-taste (for anything a user sees in an interface) and worker-choice (for choosing a worker's model, effort and billing). By default, prose is in the agents' instructions, and they load the others when a task calls for it. A skill of the same name in those folders replaces one. --no-builtin-skills leaves them out of a new session, and --no-builtin-skill NAME leaves one out. When resuming, they change the conversations that start after. ARKO_BUILTIN_SKILLS=0 and ARKO_BUILTIN_SKILLS_OFF=NAME do the same for every new session. /builtin-skills on|off and /builtin-skills NAME on|off (also in /settings) change the choice as you go. Before the conversation starts they change the agents. After it the conversation going on keeps its skills, and new workers and new conversations get the change. A name that isn't a built-in skill is skipped with a warning.\n\nApprovals\nAgents ask you before they add an MCP server, for a project or for every project, and before they save a skill for every project, from a download or with auto_load: true. The request waits in the approval tray (see The screen). /extensions (also in /settings and on the web page) shows three switches and changes one. ask-mcp is on by default. Off lets agents add servers without asking, and a server runs a program with your permissions, outside the command guard, so /settings and the web page ask before they turn it off. review-skills is off by default, and on has agents ask before they save a skill in the project too. keep-out-of-git is on by default and keeps what agents save in the project's .arko folder out of git, with a .gitignore Arko writes there. The switches are kept in Arko's folder, and a running session follows a change at the agent's next add. In a general folder, such as your home folder or a drive's root, every session started there reads its .arko, so agents always ask before they save a profile, a skill or a server for the project or write into .arko with the file tools, and the session starts with a warning that says so.\n\nSearch indexes\n`arko index create [PATH]` indexes a codebase or its docs, in any directory (the agents can create indexes too). Arko keeps the working directory's indexes current while it runs, and other indexes once the agent searches them. The agents' searches return the top results' whole functions and sections, and a lexical search lists every place that holds a name or a string as written, with its lines. `arko index --help` lists the commands. Without VOYAGE_API_KEY, search is by keywords only.\n\nWorkers\nThe agent starts workers to work in parallel while it goes on, each in the working directory or in a git worktree of its own (made in the session's folder, on a branch arko/<session>/<worker>). Their reports reach it as they finish, and each ends with what the worker used, in tokens and at API prices. A worker it starts with `nested: true`, or with a profile that says `nested: true`, can start workers of its own, and their reports reach that worker. /worker-depth sets how deep this goes. /worker-retry-cap off|on|N (also --worker-retry-cap [N]) stops a worker, and the workers it started, after N failed model requests in a row. It is off by default, on and a flag without a number mean 10, and a change applies at once, also to the workers running. /workers lists the workers, a worker's own under it, /watch shows one's own work, and /stop-workers stops them (/stop-workers r1 stops one and the workers it started). /message r1 TEXT sends a worker a message. Its answer shows in its own view, and at the line prompt as \"r1 to you\". If a finished worker's prompt cache has expired and its conversation is past 30k tokens, Arko first says what continuing it costs, and sending the same message again continues it. /message-copies on (also --message-copies) has the agent that started it get a copy with its next news. Workers linked with each other (started in one group, say) hear when one of them finishes, fails or is stopped, without that waking one that ended. They may send each other 200 messages between two of their lead's messages to either, and /peer-messages N changes how many. Before the conversation starts that applies at once, and after it from when the session opens again.\n\nWorker billing\ncc: models run on your Claude plan and agy: models run on your Google AI plan. OpenAI models run on your ChatGPT plan when the session uses the ChatGPT login. Models on an API key, Gemini and OpenRouter are billed per token. /worker-billing plans|ask|api (also --worker-billing, and ARKO_WORKER_BILLING for new sessions) says whether workers may run on those. With plans they can't, with ask (the default) Arko asks you before each one starts, and with api they start without asking. It asks in the approval tray. Approve starts that worker, and with Allow … for this session turned on in its details, that model's next workers too. Reject refuses it. The main agent is told to prefer your plans' models. /api-budget DOLLARS|on|off (also --api-budget, and ARKO_API_BUDGET for new sessions) sets a daily API budget, off by default and $10 when on. Once what your sessions were billed per token since midnight reaches it, new workers on API models don't start (with ask, Arko still asks), and you're told once. Running workers go on, and the main agent's own calls count toward it.\n\nWorker profiles\nA profile is a named setup for workers, a model, an effort and instructions, and optionally the skills and MCP servers (skills: and mcp:) its workers get. start_agent takes the same two to give one worker fewer than the agent that starts it has. A profile is a Markdown file in profiles in Arko's folder, in .arko/profiles (or the older .agents/profiles) in the project or in the root of its git repository, or in the session's folder, and the nearest one wins. The agent lists the profiles and the models it can use (worker_options), starts a worker with a profile, or with a model and effort of its own choice, and saves profiles for the project unless it picks the session or every project. A profile for the session needs no approval, and neither does one for the project when git ignores its folder, unless the project is a general folder such as your home folder. Arko makes .arko with a .gitignore in it, and deleting the file shares what Arko writes there. Any other save asks you first. /profiles lists the profiles, /profiles NAME shows one, /profiles add NAME MODEL [EFFORT] [DESCRIPTION] makes one for every project, and /profiles remove NAME deletes one. /worker-models agent, profiles or session (also --worker-models) says whether the agent chooses, uses profiles only, or leaves every worker on the session's worker model. /worker-depth 1 to 4 (also --worker-depth) sets how many levels of workers the session allows, 2 by default, and 1 keeps workers from starting workers.\n\nRemote\n--remote (or /remote during a session) serves a web page for following the session and taking part in it from a browser, such as a phone's. It has the same views as the screen, and its settings change outside access, text replies, tools, Claude Code compaction, the project instructions, the built-in skills, the handover sizes, when commands move to the background, monitor wakes and keep warm, who chooses the workers' models, worker billing, the daily API budget, worker depth, worker retry cap, message copies, whether agents ask before adding MCP servers, whether they ask before saving project skills and whether agents' project files stay out of git, and show links for other devices. Its cache timer opens a menu that keeps the cache warm for an hour or eight, or stops it. Typing / in its input lists the commands it can run, as the screen's input does. Arko prints the links best first, the local network's, then Tailscale's, then other addresses, and VPN tunnels last. ARKO_REMOTE_HOST (an interface or an address) puts its link first. The QR code is for the first link, and /remote qr [INTERFACE] draws one again. A link works once, for 10 minutes, and the device that opens it waits until you let it in, with Enter in the screen's Web page window, /remote allow at the line prompt, or on a device already let in. A device let in keeps the page for 12 hours after it last opened it, for up to 7 days, until Arko stops. Nothing that lets a device in is written to disk, so after Arko starts again each device opens a new link. Arko listens on 127.0.0.1:8765 by default, and --remote 0.0.0.0 (or 0.0.0.0:PORT) lets in the devices on your network, or on your tailnet with Tailscale. The page is served without TLS. On a network you don't trust, reach it through an SSH tunnel (ssh -L 8765:127.0.0.1:8765 HOST, then open the link on your side) or Tailscale. /remote off stops it and ends its sessions, and /remote new-key ends the links and sessions and keeps it served.\n\nDictation\nIn a build with the dictation feature, /dictate or Ctrl+R types what you say into the message box, recognized on the computer Arko runs on. Tentative words show dimmed after the cursor and go in as they settle. Ctrl+R or Enter stops, the words stay to edit, Enter sends them, and Esc takes them out again. At the line prompt, /dictate prints the words until Enter, then leaves them at the prompt. The first recording asks before it downloads the speech model (Granite Speech, 948 MB, packed to 477 MB in models/speech in Arko's folder), or Parakeet for the European languages Granite lacks. Recordings favour Arko's own names, the session's words (its identifiers and file names) and words from your earlier messages, so they come out spelled as you write them. In English, spoken symbols are written as code where the words read as code, and a dictated path as the workspace's file it names (\"source slash engine dot rs\" as src/engine.rs). dictation.json in Arko's folder sets the model, the language, how long the model stays in memory, whether it downloads without asking, whether recordings favour these words, whether they leave out values marked as secret and whether they write paths. ARKO_DICTATION_WAV=FILE records from a WAV file instead of the microphone. Recordings aren't kept.\n\nSymbols\nThe classic Windows console (cmd.exe or PowerShell outside Windows Terminal) shows characters its fonts lack as question marks, so there Arko prints stand-ins those fonts have. ARKO_SYMBOLS sets the symbols to full, basic (those stand-ins) or ascii.\n\nCommands\n/new, /resume, /model, /keys, /openrouter, /chatgpt, /daybreak, /cost, /workers, /watch, /stop-workers, /view, /copy, /dictate, /settings, /mcp, /skills, /session, /remote, /outside, /jobs, /notes, /approve, /reject, /background-after, /monitor-wakes, /keep-warm, /profiles, /worker-models, /worker-billing, /api-budget, /worker-depth, /worker-retry-cap, /peer-messages, /message, /message-copies, /extensions, /text-replies, /tools, /cc-compact, /project-instructions, /builtin-skills, /handover, /handover-at, /context-window, /help, /exit."
)]
pub(crate) struct Args {
    /// Send this message, print the reply and exit. Progress goes to
    /// standard error, the reply to standard output. When the agent starts
    /// workers, Arko waits for their reports, which go to the agent, and
    /// prints its reply to them.
    #[arg(short = 'p', long)]
    pub(crate) prompt: Option<String>,

    /// The model, as an ID or alias (opus, fable, sonnet, haiku, mythos, sol,
    /// astra, terra, luna, carbon or gemini, argon, neon, hydrogen or flash),
    /// openrouter:<slug> for a model on
    /// OpenRouter (openrouter:anthropic/claude-opus-5.5), or cc:<model> for
    /// a Claude model in your installed Claude Code, on your Claude plan
    /// (cc:opus, cc:fable, cc:haiku), or agy:<model> for a model on your Google AI
    /// plan (agy:neon, agy:opus). Claude Mythos 5.2 (mythos) needs access
    /// through Anthropic's Cyber Verification Program. By default, the model of the last session you started
    /// (with its workers' model, when that differed) while its credential
    /// is there, else one by the credentials there are, cc:opus with Claude
    /// Code signed in, else opus with ANTHROPIC_API_KEY, else sol with a
    /// ChatGPT login, else openrouter:anthropic/claude-opus-5.5 with
    /// OPENROUTER_API_KEY, else sol with OPENAI_API_KEY, else gemini with
    /// GEMINI_API_KEY, else an Antigravity model when `agy` is signed in.
    /// Arko says which it took. Runs with -p don't change
    /// the next default.
    #[arg(short, long)]
    pub(crate) model: Option<String>,

    /// Reasoning effort. Gemini thinks at low, medium or high (higher
    /// efforts are high). For agy: models, the available efforts depend on
    /// the model.
    #[arg(short, long, value_enum, default_value_t = Effort::Xhigh)]
    pub(crate) effort: Effort,

    /// Use fast mode. Anthropic's, on Claude Opus 5.5, is priced at 2x
    /// (Claude Code's own fast mode for cc: models). OpenAI's is priced at
    /// 2x with an API key and uses more of the plan with a ChatGPT login.
    /// Arko doesn't offer it on Gemini, OpenRouter or Antigravity.
    #[arg(long)]
    pub(crate) fast: bool,

    /// The workers' model. By default they take the main model, with its
    /// effort and fast mode.
    #[arg(long)]
    pub(crate) worker_model: Option<String>,

    /// The workers' reasoning effort, by default --effort's.
    #[arg(long, value_enum)]
    pub(crate) worker_effort: Option<Effort>,

    /// Who chooses the workers' models. It applies to a new session and to
    /// one you resume, and /worker-models changes it at any time.
    #[arg(long, value_enum, value_name = "agent|profiles|session")]
    pub(crate) worker_models: Option<crate::agents::ModelChoice>,

    /// How many levels of workers the session allows, from 1 to 4. The
    /// default is 2, so a worker the main agent starts can start workers of
    /// its own when the main agent says so. It applies to a new session and
    /// to one you resume.
    #[arg(long, value_name = "1-4", value_parser = clap::value_parser!(u32).range(1..=4))]
    pub(crate) worker_depth: Option<u32>,

    /// A worker fails after this many failed model requests in a row, and
    /// the workers it started stop with it. Without a number the cap is 10.
    /// There is no cap by default. It applies to a new session and to one
    /// you resume, and /worker-retry-cap changes it.
    #[arg(
        long,
        value_name = "N",
        num_args = 0..=1,
        default_missing_value = "10",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub(crate) worker_retry_cap: Option<u32>,

    /// Whether workers may run on models billed per token (API keys,
    /// Gemini, OpenRouter). `plans` keeps workers on your plans, `ask` (the
    /// default) asks you before each API worker, and `api` allows them.
    /// It applies to a new session and to one you resume, and
    /// /worker-billing changes it at any time. ARKO_WORKER_BILLING sets the
    /// default for new sessions.
    #[arg(long, value_enum, value_name = "plans|ask|api")]
    pub(crate) worker_billing: Option<crate::billing::WorkerBilling>,

    /// A daily API budget in dollars, or off. Once the day's spend billed
    /// per token reaches it, across your sessions, new workers on API models
    /// don't start. It applies to a new session and to one you resume, and
    /// /api-budget changes it. ARKO_API_BUDGET sets the default for new
    /// sessions.
    #[arg(long, value_name = "DOLLARS|off", value_parser = parse_api_budget)]
    pub(crate) api_budget: Option<ApiBudget>,

    /// The agent that started a worker gets a copy of each message you send
    /// the worker. It applies to a new session and to one you resume, and
    /// /message-copies changes it at any time.
    #[arg(long = "message-copies", conflicts_with = "no_message_copies")]
    pub(crate) message_copies: bool,

    /// The agent that started a worker doesn't see the messages you send
    /// the worker, which is the default for a new session.
    #[arg(long = "no-message-copies")]
    pub(crate) no_message_copies: bool,

    /// Fast mode for workers on another model than the main one.
    #[arg(long)]
    pub(crate) worker_fast: bool,

    /// The long prompt cache, on the models that have one. Claude models (by
    /// API key, on OpenRouter or in Claude Code) keep it an hour instead of 5
    /// minutes, and a cache write costs 2x the input price instead of 1.25x.
    /// OpenAI GPT-5.6 and later on an API key keep it 12 hours instead of 30
    /// minutes, and a write costs 2.5x instead of 1.25x. Reads cost the same.
    /// Without it Claude Code chooses its own (an hour on a Claude plan).
    /// ARKO_CACHE_1H (1 or 0, in the environment or a .env file) sets the
    /// default, and --cache-1h is its earlier name.
    #[arg(
        long = "long-cache",
        alias = "cache-1h",
        conflicts_with = "no_cache_1h"
    )]
    pub(crate) cache_1h: bool,

    /// The short prompt cache, whatever ARKO_CACHE_1H says (also
    /// --no-cache-1h).
    #[arg(long = "no-long-cache", alias = "no-cache-1h")]
    pub(crate) no_cache_1h: bool,

    /// The main agent ends each turn with a plain reply. This is the
    /// default when you take part in the session (the full screen, the line
    /// prompt or --remote).
    #[arg(long = "text-replies", conflicts_with = "no_text_replies")]
    pub(crate) text_replies: bool,

    /// The main agent ends each turn by calling complete_task, with its
    /// reply in the call. This is the default with -p, where no one is
    /// there to say "go on" after a reply that wasn't meant to be its last.
    #[arg(long = "no-text-replies")]
    pub(crate) no_text_replies: bool,

    /// Agents on cc: models have Claude Code compact their conversation at
    /// the handover size (its /compact), and go on in the same
    /// conversation. This is the default.
    #[arg(long = "cc-compact", conflicts_with = "no_cc_compact")]
    pub(crate) cc_compact: bool,

    /// Agents on cc: models hand over at the handover size, as on the other
    /// providers, writing a report and going on from it in a fresh
    /// conversation.
    #[arg(long = "no-cc-compact")]
    pub(crate) no_cc_compact: bool,

    /// The tools the agents are offered. classic is their own tools, and
    /// both adds run_code, which runs JavaScript that calls them, in a
    /// process of its own with limits on its memory and time. code offers
    /// run_code in place of the file tools, the shell and the index
    /// searches, which the agents then reach only from code. By default
    /// ARKO_TOOLS, else classic. When resuming, it changes what new
    /// conversations and workers get, and what saved conversations take
    /// at a handover on the same model. /tools switches the current
    /// conversation between turns. If the next message continues a stopped
    /// turn, the turn after it gets the change. On Antigravity, use /new to
    /// take the session's tools.
    #[arg(long, value_enum, value_name = "classic|both|code")]
    pub(crate) tools: Option<crate::code_mode::Tools>,

    /// The agents get none of Arko's built-in skills. ARKO_BUILTIN_SKILLS=0
    /// (in the environment or a .env file) does it for every new session.
    /// When resuming, it changes the conversations that start after.
    #[arg(long = "no-builtin-skills")]
    pub(crate) no_builtin_skills: bool,

    /// The agents don't get this built-in skill. Repeat the flag or separate
    /// names with commas. ARKO_BUILTIN_SKILLS_OFF (names separated by
    /// commas, in the environment or a .env file) does it for every new
    /// session. When resuming, it changes the conversations that start
    /// after.
    #[arg(
        long = "no-builtin-skill",
        value_name = "NAME",
        value_delimiter = ',',
        value_parser = clap::builder::PossibleValuesParser::new(crate::builtin_skills::names()),
    )]
    pub(crate) no_builtin_skill: Vec<String>,

    /// Which of the project's instruction files the agents get. The main
    /// agent gets them once per conversation, in its first message, and
    /// each worker once, in its first message. The default is one. When
    /// resuming, it changes the session's choice, as /project-instructions
    /// does.
    #[arg(long, value_enum, value_name = "FILES")]
    pub(crate) project_instructions: Option<project::Files>,

    /// Workers get the project's instructions too, once each, in their
    /// first message. This is the default. When resuming, it gives them to
    /// the workers started from then on.
    #[arg(
        long = "worker-project-instructions",
        conflicts_with = "no_worker_project_instructions"
    )]
    pub(crate) worker_project_instructions: bool,

    /// Workers don't get the project's instructions. Only the main agent
    /// does.
    #[arg(long = "no-worker-project-instructions")]
    pub(crate) no_worker_project_instructions: bool,

    /// How many workers may run at once, with no limit by default. 0 turns
    /// them off.
    #[arg(long)]
    pub(crate) workers: Option<u32>,

    /// Input size, in tokens, at which the agents (the main agent and the
    /// workers) write a handover report and continue in a fresh
    /// conversation. On cc: models, Claude Code compacts the conversation at
    /// that size instead, and the agent goes on in the same conversation
    /// (--no-cc-compact has them hand over too). It takes what /handover-at
    /// takes (950k, 950K, 950000, 950,000, 950_000, 1M or 1.2M), at least
    /// 20k, and each agent goes by at most 95% of what its model accepts.
    /// The default is 950k on Claude models by API key and on cc: models
    /// (95% of what a smaller one accepts), 428k for GPT-6.2 Sol, GPT-6.1
    /// Sol and GPT-6.1 Terra on the ChatGPT login and 222,800 for its other
    /// models (whose backend accepts 500k and 272k, and where Codex compacts
    /// at 90% of that), 500k on Claude models on OpenRouter, and 200k on
    /// others. Those last two are at most 80% of what the model accepts
    /// (100k when OpenRouter's catalog can't say).
    /// When resuming, it sets both sizes as /handover-at does, larger or
    /// smaller.
    #[arg(long, value_name = "SIZE", value_parser = handover::parse_tokens)]
    pub(crate) handover_at: Option<usize>,

    /// Let commands and the file tools delete, move and overwrite paths
    /// outside the working directory too (protected paths, such as the
    /// home directory itself, stay refused). It also turns outside access
    /// on in a resumed session, and /outside turns it on and off as you go.
    #[arg(long)]
    pub(crate) allow_outside_workspace: bool,

    /// Move a shell command or another long call (an MCP tool's,
    /// index_create) still running after this long (90s, 10m or 1h, at
    /// most 60m, or off) to the background, where it goes on as a job while
    /// the agent goes on with its work. The default is 10m in a session you
    /// take part in, and off with -p, where it moves shell commands only.
    /// For a new or resumed session, which keeps it.
    #[arg(long, value_name = "DURATION|off", value_parser = shell::parse_background_after)]
    pub(crate) background_after: Option<u64>,

    /// How long after your last message a monitor's warning still wakes the
    /// agent, so it can keep the monitor (30m or 2h, at most 24h, auto,
    /// always, or off). The default is auto, which lasts 90% of the main
    /// agent's prompt cache (an hour where the provider gives none). Later
    /// the warning goes with your next message. For a new or resumed
    /// session, which keeps it.
    #[arg(long, value_name = "DURATION|auto|always|off", value_parser = crate::monitors::parse_wakes)]
    pub(crate) monitor_wakes: Option<crate::monitors::Wakes>,

    /// Show the agents' thinking whole. The line prompt (--repl) prints the
    /// main agent's as it comes, and the full-screen view opens it. By
    /// default the full-screen view and the web page show it folded, and
    /// the line prompt leaves it out. For a new session.
    #[arg(long, conflicts_with = "hide_thinking")]
    pub(crate) show_thinking: bool,

    /// Neither ask the models for the text of their thinking (they still
    /// think) nor show it. For a provider that refuses that request, such
    /// as OpenAI's reasoning summaries for an API organization it hasn't
    /// verified. For a new session.
    #[arg(long)]
    pub(crate) hide_thinking: bool,

    /// The working directory, by default the current directory.
    #[arg(short = 'C', long)]
    pub(crate) workspace: Option<PathBuf>,

    /// Continue the session worked in last in the working directory
    /// (sessions closed before their first message don't count).
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    pub(crate) continue_latest: bool,

    /// Resume a session by ID (see --sessions).
    #[arg(short, long)]
    pub(crate) resume: Option<String>,

    /// List the saved sessions and exit.
    #[arg(long)]
    pub(crate) sessions: bool,

    /// A Codex auth.json with the ChatGPT login. By default ARKO_CODEX_AUTH,
    /// else the logins chosen with /chatgpt, else $CODEX_HOME/auth.json,
    /// else ~/.codex/auth.json.
    #[arg(long)]
    pub(crate) codex_auth: Option<PathBuf>,

    /// How a new session reaches OpenAI models, chatgpt (the ChatGPT login,
    /// on your plan) or api-key (OPENAI_API_KEY, billed per token). The
    /// session keeps it. By default ARKO_OPENAI_AUTH, else the ChatGPT login
    /// when there is one, else the API key.
    #[arg(long, value_enum)]
    pub(crate) openai_auth: Option<OpenAiAuth>,

    /// The shell commands run in on Windows, cmd (cmd.exe) or powershell
    /// (PowerShell 7 where installed, else Windows PowerShell). By default
    /// ARKO_SHELL, else powershell. Elsewhere commands run in bash (else sh).
    #[arg(long, value_enum)]
    pub(crate) shell: Option<WindowsShell>,

    /// Open the setup screen first, to paste an API key (Anthropic, OpenAI,
    /// Gemini, OpenRouter or Voyage), give the path to a Codex auth.json, or
    /// check Claude Code or Antigravity. What you enter is saved in Arko's folder.
    #[arg(long)]
    pub(crate) setup: bool,

    /// Start the MCP servers in this file too (repeatable), in Claude
    /// Code's format or arko_agents'. A server named here is taken over one of
    /// the same name in the project's .mcp.json or Arko's mcp.json.
    #[arg(long = "mcp-config", value_name = "FILE")]
    pub(crate) mcp_config: Vec<PathBuf>,

    /// Serve a web page for following this session and taking part in it
    /// from a browser, such as a phone's. ADDR is a port, an address, or
    /// both, by default 127.0.0.1:8765 (this machine only), and 0.0.0.0 lets
    /// in the other devices on the network. Arko prints the link, which holds
    /// the session's key. The page isn't encrypted, so on a network you don't
    /// trust, reach it through an SSH tunnel or Tailscale.
    #[arg(
        long,
        value_name = "ADDR",
        num_args = 0..=1,
        default_missing_value = "127.0.0.1",
        conflicts_with = "prompt"
    )]
    pub(crate) remote: Option<String>,

    /// Use the line prompt instead of the full-screen view.
    #[arg(long, conflicts_with = "prompt")]
    pub(crate) repl: bool,

    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
pub(crate) enum Command {
    /// Create, list, search, update and watch search indexes of codebases
    /// and docs.
    Index {
        #[command(subcommand)]
        command: index::IndexCommand,
    },
    #[command(hide = true)]
    AgyHelper {
        #[arg(value_enum)]
        helper: crate::antigravity::Helper,
        path: PathBuf,
    },
}

/// `--api-budget`'s value is dollars, or none for `off`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ApiBudget(Option<f64>);

fn parse_api_budget(text: &str) -> Result<ApiBudget, String> {
    crate::billing::parse_budget(text).map(ApiBudget)
}

impl Args {
    /// The session these flags ask for.
    pub(crate) fn options(&self) -> Result<Options, String> {
        use std::io::IsTerminal;
        self.options_at(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
    }

    /// The session these flags ask for, with standard input and output a
    /// terminal or not (`terminal`).
    pub(crate) fn options_at(&self, terminal: bool) -> Result<Options, String> {
        let one_shot = self.prompt.is_some();
        Ok(Options {
            root: None,
            session: match (&self.resume, self.continue_latest) {
                (Some(id), _) => SessionChoice::Resume(id.clone()),
                (None, true) => SessionChoice::ContinueLatest,
                (None, false) => SessionChoice::New,
            },
            workspace: self.workspace.clone(),
            model: self.model.clone(),
            effort: self.effort,
            fast: self.fast,
            worker_model: self.worker_model.clone(),
            worker_effort: self.worker_effort,
            worker_fast: self.worker_fast,
            worker_models: self.worker_models,
            worker_depth: self.worker_depth,
            worker_retry_cap: self.worker_retry_cap,
            message_copies: flag(self.message_copies, self.no_message_copies),
            worker_billing: self.worker_billing,
            api_budget: self.api_budget.map(|ApiBudget(budget)| budget),
            cache_1h: flag(self.cache_1h, self.no_cache_1h),
            text_replies: flag(self.text_replies, self.no_text_replies),
            cc_compact: flag(self.cc_compact, self.no_cc_compact),
            tools: self.tools,
            builtin_skills: self.no_builtin_skills.then_some(false),
            builtin_skills_off: Some(self.no_builtin_skill.clone())
                .filter(|names| !names.is_empty()),
            project_instructions: self.project_instructions,
            worker_project_instructions: flag(
                self.worker_project_instructions,
                self.no_worker_project_instructions,
            ),
            workers: self.workers,
            handover_at: self.handover_at,
            workers_handover_at: None,
            allow_outside_workspace: self.allow_outside_workspace,
            background_after: self.background_after,
            monitor_wakes: self.monitor_wakes,
            show_thinking: self.show_thinking,
            hide_thinking: self.hide_thinking,
            codex_auth: self.codex_auth.clone(),
            openai_auth: self.openai_auth,
            shell: self.shell,
            mcp_config: self.mcp_config.clone(),
            mcp_config_required: true,
            remote: self.remote.as_deref().map(remote::parse_bind).transpose()?,
            remote_port_fallback: false,
            one_shot,
            // At the full screen or the line prompt.
            interactive: !one_shot && terminal,
            title: self.prompt.as_deref().map(|prompt| ui::cut(prompt, 80)),
            app: "arko",
            app_name: "Arko in a terminal",
            keys_place: None,
            shows_page_links: false,
            source: remote::Source::Terminal,
            mode: crate::session::Mode::Agent,
            chat_instructions: None,
            antigravity_helper: std::env::current_exe().ok().map(|program| {
                arko_ai::antigravity::HelperCommand {
                    program,
                    args: vec!["agy-helper".to_string()],
                }
            }),
            #[cfg(any(test, feature = "testing"))]
            client: None,
        })
    }
}

/// What a flag and its `--no-` form say, `None` when neither is given.
fn flag(on: bool, off: bool) -> Option<bool> {
    if on {
        Some(true)
    } else if off {
        Some(false)
    } else {
        None
    }
}

/// The `arko` command. It reads the command line, runs what it asks for,
/// and says how it ended.
pub fn cli_main() -> ExitCode {
    // Started as the code runner, for one run of `run_code`, it runs that
    // and exits.
    #[cfg(feature = "code-mode")]
    crate::code_mode::run_if_asked();
    let args = Args::parse();
    if let Some(Command::AgyHelper { helper, path }) = &args.command {
        return match helper.run(path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("arko agy-helper: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("arko: {error}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(unix)]
    {
        spawn_end_on_signals(&runtime);
        end_when_stuck(END_GRACE);
    }
    let code = runtime.block_on(run(args));
    // A name a model is still being asked for ends with the process, and so
    // does the Claude Code it runs.
    crate::session_names::stop_all();
    // The line editor's thread may still be reading, in raw mode.
    term::restore();
    let code = match code {
        Ok(code) => code,
        Err(message) => {
            eprintln!("arko: {message}");
            ExitCode::FAILURE
        }
    };
    // Background jobs and stray tasks don't hold the process open.
    runtime.shutdown_timeout(Duration::from_secs(2));
    // What a task left behind at the shutdown didn't stop runs in a process
    // group of its own, which would outlive Arko.
    arko_agents::kill_stop_aware_commands();
    arko_agents::kill_terminal_jobs();
    arko_agents::kill_mcp_servers();
    // Again, last, since the line editor's thread may have gone back into raw
    // mode while the runtime shut down.
    term::restore();
    code
}

/// Installs the SIGTERM and SIGHUP handlers on `runtime` before returning and
/// spawns [`end_on_signals`] to wait on them.
#[cfg(unix)]
fn spawn_end_on_signals(runtime: &tokio::runtime::Runtime) {
    use tokio::signal::unix::{SignalKind, signal};
    let _entered = runtime.enter();
    let (Ok(terminate), Ok(hangup)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return;
    };
    runtime.spawn(end_on_signals(terminate, hangup));
}

/// A SIGTERM, or a SIGHUP when the terminal closes, ends Arko at once, as
/// their default does. The MCP servers and the commands it started run in
/// process groups of their own, so it ends them first.
#[cfg(unix)]
async fn end_on_signals(
    mut terminate: tokio::signal::unix::Signal,
    mut hangup: tokio::signal::unix::Signal,
) {
    let number = tokio::select! {
        _ = terminate.recv() => libc::SIGTERM,
        _ = hangup.recv() => libc::SIGHUP,
    };
    // As the usual end does. The line editor stops first, so that it can't
    // take the terminal back, and the terminal's modes come back last.
    ui::stop_reading();
    // The full-screen view's modes too (the alternate screen, the mouse,
    // focus, and paste reports, the keyboard protocol, the title, the
    // cursor), not only the line editor's. (It waits a moment for the
    // terminal to take them, with the runtime's other tasks moved off this
    // thread.)
    crate::blocking(tui::give_back_terminal);
    arko_agents::kill_stop_aware_commands();
    arko_agents::kill_terminal_jobs();
    arko_agents::kill_mcp_servers();
    term::restore();
    std::process::exit(128 + number);
}

pub(crate) async fn run(args: Args) -> Result<ExitCode, String> {
    // fin's data folder, made before the rename to Arko, becomes Arko's
    // before anything reads it (keys, sessions, indexes).
    if let Some(note) = session::move_fin_folder() {
        eprintln!("arko: {note}");
    }
    let root = session::data_root()?;
    if args.sessions {
        list_sessions(&root);
        return Ok(ExitCode::SUCCESS);
    }
    let can_ask = credentials::can_ask();
    if args.setup {
        if !can_ask {
            return Err("--setup needs a terminal".into());
        }
        tokio::task::spawn_blocking(|| credentials::setup(None))
            .await
            .map_err(|error| error.to_string())??;
    }
    if let Some(Command::Index { command }) = &args.command {
        return index::run_command(command.clone(), &root, credentials::var(VOYAGE_KEY)).await;
    }
    let options = args.options()?;
    let one_shot = options.one_shot;
    let prompter = Arc::new(TerminalPrompter::new(can_ask));
    let (mut engine, seam) = Engine::open(options, prompter.clone())
        .await
        .map_err(|error| error.to_string())?;
    let output = engine.output();
    // A Ctrl-C since the workflow started loading (when the line editor
    // isn't reading, because in raw mode it reads Ctrl-C as a key) is the session's.
    if let Some(mut interrupts) = prompter.take_interrupts() {
        let sender = seam.input.clone();
        tokio::spawn(async move {
            while interrupts.recv().await.is_some() {
                if sender.send(Input::Interrupt).is_err() {
                    break;
                }
            }
        });
    }
    // The full-screen view is the front end with a terminal (not with
    // --repl), and it reads the input itself. Else the line prompt reads it.
    let full_screen = !one_shot && !args.repl && tui::available();
    let mut prompt_shown = false;
    if !one_shot {
        term::save();
        if !full_screen
            && let Some(printer) = ui::spawn_input(
                seam.session.root.clone(),
                seam.input.clone(),
                Some(seam.keys.clone()),
                Some(seam.feed.clone()),
                Some(seam.details.clone()),
            )
        {
            output.attach(printer);
            prompt_shown = true;
        }
    }
    let session_id = seam.session.id.clone();
    let code = if let Some(prompt) = args.prompt.clone() {
        engine.front_end(FrontEnd::default());
        match engine.run_prompt(prompt).await {
            RunEnd::Answered | RunEnd::Quit | RunEnd::Reopen => ExitCode::SUCCESS,
            RunEnd::Stopped => ExitCode::from(130),
            RunEnd::Failed => ExitCode::FAILURE,
        }
    } else {
        let screen = full_screen
            .then(|| {
                tui::start(
                    tui::Setup {
                        feed: seam.feed.clone(),
                        details: seam.details.clone(),
                        meter: seam.meter.clone(),
                        input: seam.input.clone(),
                        requests: seam.requests.clone(),
                        root: seam.session.root.clone(),
                        session_dir: seam.session.dir.clone(),
                        workspace: seam.session.workspace.clone(),
                        handover_at: seam.handover_at,
                        show_thinking: seam.show_thinking,
                        banner: seam.banner,
                        keys: seam.keys.clone(),
                        pairing: seam.pairing.clone(),
                        quit_asks: seam.quit_asks,
                    },
                    &output,
                )
            })
            .flatten();
        prompt_shown |= full_screen;
        engine.front_end(FrontEnd {
            boxed_banner: screen.is_some(),
            asks_to_quit: screen.is_some(),
            asks_about_workers: false,
        });
        engine.run().await;
        if let Some(screen) = screen {
            screen.close().await;
        }
        ExitCode::SUCCESS
    };
    ui::stop_reading();
    engine.shutdown().await;
    // The prompt is still drawn, and its thread still reading. What is
    // printed from here goes straight to the terminal, below the prompt
    // line cleared and with the terminal's modes restored.
    output.detach();
    if prompt_shown {
        tokio::time::sleep(Duration::from_millis(30)).await;
        output.clear_line();
    }
    term::restore();
    output.line(&output.dim(&format!(
        "Session {session_id} saved. arko --resume {session_id} continues it."
    )));
    Ok(code)
}

/// How long the usual end has after a SIGTERM or a SIGHUP before the process
/// ends at once.
#[cfg(unix)]
const END_GRACE: Duration = Duration::from_secs(5);

/// The session's log, once it has one.
static LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// How long a forced end waits for the terminal to take what gives it back.
#[cfg(unix)]
const RESET_WAIT: Duration = Duration::from_millis(500);

/// Ends the process `grace` ([`END_GRACE`]) after a SIGTERM or a SIGHUP when
/// the usual end ([`end_on_signals`]) hasn't. That end runs on the runtime,
/// which may be stuck, so this waits on a thread of its own, and it says so
/// in the session's log with a handle of its own.
#[cfg(unix)]
fn end_when_stuck(grace: Duration) {
    ends_after(&[libc::SIGTERM, libc::SIGHUP], grace, move |signal| {
        let name = if signal == libc::SIGHUP {
            "SIGHUP"
        } else {
            "SIGTERM"
        };
        if let Some(log) = LOG.get() {
            crate::watchdog::write(
                log,
                &format!(
                    "Arko didn't end within {} s of {name}, so it ended at once",
                    grace.as_secs()
                ),
            );
        }
        // The terminal first, with nothing that could wait on what is stuck.
        tui::give_back_terminal_at_once(RESET_WAIT);
        term::restore();
        arko_agents::kill_stop_aware_commands();
        arko_agents::kill_terminal_jobs();
        arko_agents::kill_mcp_servers();
        // SAFETY: ends the process without the destructors and the flush of
        // standard output, which may wait on what holds the runtime.
        unsafe { libc::_exit(128 + signal) }
    });
}

/// Calls `end` with the signal, on a thread of its own, `grace` after the
/// first of `signals` comes.
#[cfg(unix)]
fn ends_after(signals: &[i32], grace: Duration, end: impl FnOnce(i32) + Send + 'static) {
    let Ok(mut caught) = signal_hook::iterator::Signals::new(signals) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("arko-end".into())
        .spawn(move || {
            if let Some(signal) = caught.forever().next() {
                std::thread::sleep(grace);
                end(signal);
            }
        });
}

/// Logs go to the `arko.log` of the session in `dir`, not the terminal.
/// `RUST_LOG` sets the level (info by default).
pub(crate) fn start_log(dir: &Path) {
    let _ = LOG.set(dir.join(session::LOG_FILE));
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(session::LOG_FILE))
    else {
        return;
    };
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .target(env_logger::Target::Pipe(Box::new(file)))
        .try_init();
}

pub(crate) fn list_sessions(root: &Path) {
    let lines = session_lines(root);
    if lines.is_empty() {
        println!("No sessions yet ({}).", root.join("sessions").display());
        return;
    }
    for line in lines {
        println!("{line}");
    }
}

/// The sessions in Arko's folder `root`, a line each, with its ID, model, and
/// folder, and its name (the one the user gave it, a model's, or its first
/// words, as everything else shows it).
fn session_lines(root: &Path) -> Vec<String> {
    session::list(root)
        .into_iter()
        .map(|(session, settings)| {
            let conversations =
                crate::conversations::Conversations::load(&session.dir).unwrap_or_default();
            format!(
                "{}  {}  {}  \"{}\"",
                session.id,
                settings.main.model,
                settings.workspace.display(),
                crate::sessions::title(&session, &conversations, &settings)
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Effort, ModelSettings, resolve_model};

    /// A signal ends the process after the grace, from a thread of its own,
    /// which a stuck runtime can't hold up.
    #[cfg(unix)]
    #[test]
    fn a_signal_ends_the_process_after_its_grace() {
        let (ended, end) = std::sync::mpsc::channel();
        let grace = Duration::from_millis(200);
        ends_after(&[libc::SIGUSR2], grace, move |signal| {
            let _ = ended.send(signal);
        });
        let sent = std::time::Instant::now();
        // SAFETY: raises a signal the handler above takes.
        assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);
        assert_eq!(end.recv_timeout(Duration::from_secs(5)), Ok(libc::SIGUSR2));
        assert!(sent.elapsed() >= grace);
    }

    /// The variable that makes [`a_stuck_end_gives_the_terminal_back`] the
    /// process whose end gets stuck.
    #[cfg(target_os = "linux")]
    const STUCK: &str = "ARKO_TEST_STUCK_END";
    /// What that process writes once it is stuck.
    #[cfg(target_os = "linux")]
    const STUCK_NOW: &str = "stuck now";

    /// A process whose usual end gets stuck, because its runtime is frozen,
    /// still gives the terminal back after the grace, with all the
    /// full-screen view did to it undone and its modes as they were, its
    /// background too, whether it was the terminal's default or set over it.
    /// A frame stopped inside an escape sequence, and keeps standard output's
    /// lock.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stuck_end_gives_the_terminal_back() {
        if std::env::var_os(STUCK).is_some() {
            be_stuck();
        }
        for over_default in [false, true] {
            let (output, code, before, after) = run_stuck(over_default);
            let shown = String::from_utf8_lossy(&output).to_string();
            assert_eq!(code, Some(128 + libc::SIGTERM), "{shown:?}");
            let stuck = shown.find(STUCK_NOW).expect("stuck") + STUCK_NOW.len();
            let rest = &shown[stuck..];
            assert!(rest.starts_with("\x1b[3"), "{rest:?}");
            let reset = &rest[rest.find('\x18').expect("a CAN")..];
            let background = tui::background_back(over_default);
            let undone = tui::UNDONE.into_iter().chain([("background", background)]);
            for (what, sequence) in undone {
                assert!(reset.contains(sequence), "{what}: {reset:?}");
            }
            // (A colour set over the default stays set.)
            assert_eq!(reset.contains("\x1b]111"), !over_default, "{reset:?}");
            let modes = libc::ICANON | libc::ECHO | libc::ISIG;
            assert_eq!(after & modes, before & modes, "the modes");
        }
    }

    /// Takes the terminal as the full-screen view does, and gets stuck
    /// ([`a_stuck_end_gives_the_terminal_back`]). It ends only by a signal.
    #[cfg(target_os = "linux")]
    fn be_stuck() -> ! {
        use std::io::Write;
        term::save();
        let _terminal = tui::take_terminal().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        end_when_stuck(Duration::from_millis(300));
        // The runtime's one thread takes the usual end's signals first, then
        // gets stuck before anything else can run on it.
        spawn_end_on_signals(&runtime);
        let (frozen, freezing) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = frozen.send(());
            loop {
                std::thread::park();
            }
        });
        freezing.recv().unwrap();
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{STUCK_NOW}\x1b[3");
        let _ = out.flush();
        loop {
            std::thread::park();
        }
    }

    /// A child process, killed when dropped, so a test that fails leaves it
    /// running no longer.
    #[cfg(unix)]
    struct Killed(std::process::Child);

    #[cfg(unix)]
    impl Drop for Killed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The variable that makes [`sigterm_ends_running_terminal_jobs`] the
    /// child process holding a live terminal job when SIGTERM arrives.
    #[cfg(unix)]
    const SIGTERM_JOB_MODE: &str = "ARKO_TEST_SIGTERM_JOB_MODE";
    /// Directory shared between parent and child for
    /// [`sigterm_ends_running_terminal_jobs`].
    #[cfg(unix)]
    const SIGTERM_JOB_DIR: &str = "ARKO_TEST_SIGTERM_JOB_DIR";

    /// Ensures a test-spawned descendant PID is killed if an assertion fails.
    #[cfg(unix)]
    struct KilledPid(i32);

    #[cfg(unix)]
    impl Drop for KilledPid {
        fn drop(&mut self) {
            if self.0 > 0 {
                // SAFETY: terminates the test's own spawned descendant process.
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                }
            }
        }
    }

    /// SIGTERM ends running `TerminalManager` jobs and their descendants
    /// (which start in their own `setsid` session), both on the usual signal
    /// path (`end_on_signals`) and when the runtime is stuck
    /// (`end_when_stuck`).
    #[cfg(unix)]
    #[test]
    fn sigterm_ends_running_terminal_jobs() {
        if let Ok(mode) = std::env::var(SIGTERM_JOB_MODE) {
            run_sigterm_job_child(&mode);
        }
        for mode in ["normal", "stuck"] {
            let temp = tempfile::tempdir().unwrap();
            let pid_file = temp.path().join("sleep.pid");
            let ready_file = temp.path().join("ready");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "cli::tests::sigterm_ends_running_terminal_jobs",
                    "--nocapture",
                    "--test-threads",
                    "1",
                ])
                .env(SIGTERM_JOB_MODE, mode)
                .env(SIGTERM_JOB_DIR, temp.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = Killed(command.spawn().unwrap());
            let ready_deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !ready_file.exists() {
                if let Some(status) = child.0.try_wait().unwrap() {
                    let mut out = String::new();
                    let mut err = String::new();
                    if let Some(mut stdout) = child.0.stdout.take() {
                        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                    }
                    if let Some(mut stderr) = child.0.stderr.take() {
                        let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
                    }
                    panic!(
                        "mode={mode}: child exited before ready ({status:?})\nstdout:\n{out}\nstderr:\n{err}"
                    );
                }
                assert!(
                    std::time::Instant::now() < ready_deadline,
                    "mode={mode}: timed out waiting for child ready file"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            let sleep_pid: i32 = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let _kill_sleep = KilledPid(sleep_pid);
            // SAFETY: signal 0 probes whether the `sleep` descendant is alive.
            assert_eq!(
                unsafe { libc::kill(sleep_pid, 0) },
                0,
                "mode={mode}: sleep {sleep_pid} wasn't running before SIGTERM"
            );
            // SAFETY: sends SIGTERM to the child process this test spawned.
            assert_eq!(unsafe { libc::kill(child.0.id() as i32, libc::SIGTERM) }, 0);
            let exit_deadline = std::time::Instant::now() + Duration::from_secs(10);
            let status = loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    break status;
                }
                assert!(
                    std::time::Instant::now() < exit_deadline,
                    "mode={mode}: child didn't exit after SIGTERM"
                );
                std::thread::sleep(Duration::from_millis(20));
            };
            assert_eq!(
                status.code(),
                Some(128 + libc::SIGTERM),
                "mode={mode}: unexpected exit status {status:?}"
            );
            let reap_deadline = std::time::Instant::now() + Duration::from_secs(5);
            let gone = loop {
                // SAFETY: signal 0 checks whether the descendant still exists.
                let rc = unsafe { libc::kill(sleep_pid, 0) };
                if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    break true;
                }
                if std::time::Instant::now() >= reap_deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(
                gone,
                "mode={mode}: sleep descendant {sleep_pid} survived SIGTERM"
            );
        }
    }

    /// Child process for [`sigterm_ends_running_terminal_jobs`]. Starts a
    /// `TerminalManager` job running `sleep 60`, optionally freezes the Tokio
    /// worker thread, then waits for SIGTERM.
    #[cfg(unix)]
    fn run_sigterm_job_child(mode: &str) -> ! {
        let dir = PathBuf::from(std::env::var_os(SIGTERM_JOB_DIR).unwrap());
        let pid_file = dir.join("sleep.pid");
        let ready_file = dir.join("ready");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        if mode == "stuck" {
            end_when_stuck(Duration::from_millis(200));
        }
        spawn_end_on_signals(&runtime);
        let config = arko_agents::terminal::TerminalConfig::new(dir.join("jobs"))
            .with_memory_max_bytes(crate::command_memory::limit().unwrap());
        let manager = arko_agents::terminal::TerminalManager::new(config).unwrap();
        let owner = uuid::Uuid::new_v4();
        let context = arko_agents::TaskContext::new(owner, "main", "test", &dir);
        let command = "sleep 60 & child=$!; printf '%s\\n' \"$child\" > sleep.pid.tmp && mv sleep.pid.tmp sleep.pid; wait \"$child\"";
        let _entered = runtime.enter();
        let _started = manager
            .start(
                &context,
                command,
                arko_agents::terminal::StartOptions {
                    terminal: false,
                    detect_prompts: false,
                    timeout: Some(Duration::from_secs(60)),
                    held: false,
                    shell_args: None,
                    label: None,
                },
            )
            .unwrap();
        drop(_entered);
        let wait_pid = std::time::Instant::now() + Duration::from_secs(10);
        while !pid_file.exists() {
            assert!(
                std::time::Instant::now() < wait_pid,
                "sleep.pid was not written"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if mode == "stuck" {
            let (frozen, freezing) = std::sync::mpsc::channel();
            runtime.spawn(async move {
                let _ = frozen.send(());
                loop {
                    std::thread::park();
                }
            });
            freezing.recv().unwrap();
        }
        let ready_tmp = dir.join("ready.tmp");
        std::fs::write(&ready_tmp, b"ready\n").unwrap();
        std::fs::rename(&ready_tmp, &ready_file).unwrap();
        let _keep = (runtime, manager);
        loop {
            std::thread::park();
        }
    }

    /// Runs [`be_stuck`] in a terminal of its own, answers its questions
    /// ([`tui::terminal_answer`], its background set over the default with
    /// `over_default`), and sends it SIGTERM once it is stuck. Returns what
    /// it wrote, its exit code, and the terminal's local modes before and
    /// after.
    #[cfg(target_os = "linux")]
    fn run_stuck(over_default: bool) -> (Vec<u8>, Option<i32>, libc::tcflag_t, libc::tcflag_t) {
        use std::io::{Read, Write};
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::process::CommandExt;
        let (mut master, slave) = {
            let (mut master, mut slave) = (0, 0);
            let size = libc::winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: two descriptors and a size for a new terminal.
            let made = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            };
            assert_eq!(made, 0);
            // SAFETY: the descriptors `openpty` just opened, owned here.
            unsafe {
                (
                    std::fs::File::from(OwnedFd::from_raw_fd(master)),
                    OwnedFd::from_raw_fd(slave),
                )
            }
        };
        let modes = || {
            // SAFETY: `termios` is plain data that `tcgetattr` fills in.
            let mut mode: libc::termios = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut mode) }, 0);
            mode.c_lflag
        };
        let before = modes();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "cli::tests::a_stuck_end_gives_the_terminal_back",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            // (What the terminal is taken to support comes from its answers
            // alone, as an unknown xterm's.)
            .env_clear()
            .env("TERM", "xterm-256color")
            .env(STUCK, "1")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        // SAFETY: only calls that are safe between fork and exec.
        let mut child = Killed(
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    libc::ioctl(0, libc::TIOCSCTTY, 0);
                    Ok(())
                })
            }
            .spawn()
            .unwrap(),
        );
        let started = std::time::Instant::now();
        let mut output = Vec::new();
        let (mut answered, mut signalled, mut ended) = (0, false, false);
        let mut quiet_since = std::time::Instant::now();
        loop {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "{:?}",
                String::from_utf8_lossy(&output)
            );
            let mut poll = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one descriptor to wait on.
            if unsafe { libc::poll(&mut poll, 1, 50) } > 0 {
                let mut chunk = [0; 4096];
                match master.read(&mut chunk) {
                    Ok(count) if count > 0 => {
                        output.extend_from_slice(&chunk[..count]);
                        quiet_since = std::time::Instant::now();
                    }
                    _ => {}
                }
            }
            let shown = String::from_utf8_lossy(&output);
            // (Each question ends with the device's attributes.)
            while answered < shown.matches("\x1b[c").count() {
                let answer = tui::terminal_answer(answered, over_default);
                master.write_all(answer.as_bytes()).unwrap();
                answered += 1;
            }
            if !signalled && shown.contains(STUCK_NOW) {
                // SAFETY: a signal to the child this test started.
                unsafe { libc::kill(child.0.id() as i32, libc::SIGTERM) };
                signalled = true;
            }
            ended = ended || child.0.try_wait().is_ok_and(|status| status.is_some());
            if ended && quiet_since.elapsed() > Duration::from_millis(300) {
                break;
            }
        }
        let code = child.0.wait().unwrap().code();
        (output, code, before, modes())
    }

    /// The listing names each session as the sidebar of an app does, the
    /// short name from its first words, a model's, or the user's.
    #[test]
    fn the_listing_shows_each_sessions_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let luna = ModelSettings {
            model: resolve_model("luna").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        assert!(session_lines(&root).is_empty());
        let session = session::Session::create(&root).unwrap();
        let first = "Fix the flaky scroll test in the sidebar before the release";
        session
            .save_settings(&session::Settings {
                title: Some(crate::ui::cut(first, 80)),
                ..session::Settings::for_test(temp.path(), &luna)
            })
            .unwrap();
        let line = || session_lines(&root).remove(0);
        let expect = |name: &str| {
            assert!(
                line().ends_with(&format!("  \"{name}\"")),
                "{name}: {}",
                line()
            );
        };
        assert!(line().starts_with(&format!("{}  gpt-6-luna  ", session.id)));
        expect("Fix the flaky scroll test in…");
        session.set_generated_name("Flaky scroll test").unwrap();
        expect("Flaky scroll test");
        session.rename("Pears").unwrap();
        expect("Pears");
    }

    #[test]
    fn version_flag_prints_the_build_id() {
        let error = Args::try_parse_from(["arko", "--version"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
        assert_eq!(
            error.to_string().trim(),
            format!("arko {}", crate::build_info::ID)
        );
    }
}
