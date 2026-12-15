# Notes for coding agents

Arko is a general-purpose agent for the terminal. Arko Studio uses its library. The remote web page in `web/` uses Rust and Leptos. See CONTRIBUTING.md for how to run the tests, build against a local framework checkout, and rebuild the web page.

- Include a test with each change in behaviour. The tests use a mock model server and need no keys.
- Use made-up paths and names in tests, fixtures, examples, and docs (`/home/ada/proj`, "Example Studio"). Don't use the names or paths of real machines or people.
- Write commit subjects as plain sentences that describe the behaviour ("A forced end skips the reset when the usual close finished first"). Messages are public. Explain what changed and why in terms any user of the project can understand.
- Use the fewest plain words that keep the meaning, as you would when explaining something to a colleague. This applies to terminal messages, the web page, tool descriptions, instructions for agents, and docs. Use a period or comma between clauses instead of a colon or semicolon. See the built-in `prose` skill for the full rule.
- Don't repeat tool descriptions in the instructions. A test checks for duplication.
- Keep the tool list and system prompt stable throughout a conversation so the prompt cache stays warm. Put changing context in a message, as Arko does for project instructions. `/tools` and switches between Chat and Agent are exceptions. They change the configuration between turns and rebuild the cache.
- After changing `web/`, rebuild the page with `web/build.sh` and commit `src/remote/page/` with the change.
- Keep saved sessions loadable. Give new fields serde defaults and keep reading old fields.
- Follow `docs/interface-design.md` and the built-in `ui-taste` skill for the terminal, web page, and Studio.
