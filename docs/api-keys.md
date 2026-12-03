# API keys

Arko saves the API keys you give it on the setup screen, with `/keys`, in `/settings` or on an
app's accounts page in your system's keyring, and uses each at once. It never writes a key to a
file.

| System | Keyring | Where to see the keys |
|---|---|---|
| macOS | The login Keychain | Keychain Access |
| Windows | Credential Manager, on this computer only | Control Panel › Credential Manager › Windows Credentials |
| Linux and the BSDs | The Secret Service, such as GNOME Keyring or KWallet | Seahorse (Passwords and Keys), KWalletManager or `secret-tool` |

Each key is one entry of the service `arko`, named by its variable, such as `ANTHROPIC_API_KEY` (on
Linux the entry is labelled "Arko ANTHROPIC_API_KEY"). The keyring's own tool shows and removes
them. Arko reads them when a session starts, so a change made in that tool reaches the next
session. One made with `/keys` is used at once.

With `ARKO_HOME` set to a folder other than the usual one, each entry also names that folder
(`ANTHROPIC_API_KEY (/home/ada/arko-work)`), so each Arko folder keeps its own keys. A folder is
the same however its path is written, through a link or not.

## Where keys come from

1. The keyring, for the keys Arko saved there.
2. The environment, for a key Arko hasn't saved. This is the way on a server, in CI, or wherever
   no keyring is reachable. A Gemini key is read as `GOOGLE_API_KEY` first, then
   `GEMINI_API_KEY`.

A key saved in Arko is the choice for Arko, and a variable in your shell is often meant for other
programs, so the keyring comes first. `/keys` says where each key in use comes from, and when the
environment sets a key Arko doesn't use because one is saved. It removes only the keys Arko saved.

Arko reads no key from a `.env` file. Other settings, such as `ARKO_CACHE_1H`, still come from the
environment or a `.env`, as `arko --help` lists.

An earlier Arko saved keys in the `.env` in its folder. When a session starts with keys there,
Arko names the file and the keys. Add them with `/keys`, then take them out of the file. An
earlier Arko that stopped while it saved one may also have left a copy of that file beside it,
named like `.env.12345.0.tmp`. Delete those by hand.

## Without a keyring

On a server or in an SSH session with no Secret Service, Arko keeps working with the keys in the
environment. `/keys` and the setup screen say no keyring is reachable, and point to the
environment, and nothing is saved. A keyring that is there but refuses (it stays locked, or a
prompt was dismissed) saves nothing either, and the error says why.

## What the keyring protects

The keyring keeps keys encrypted on disk and out of Arko's folder, so they stay out of backups and
copies of the folder, out of git, and out of a file an agent or another program could read by
accident. The keys Arko saves are never put in the environment of the commands the agents run, and
never reach the transcript, the web page or the logs.

It doesn't hide a key from programs that run as you.

- On Linux, an unlocked Secret Service answers any program of yours, so a command an agent runs
  could read a key with `secret-tool lookup service arko username ANTHROPIC_API_KEY`.
- On macOS, the Keychain asks you before another program reads an item Arko saved.
- On Windows, any program of yours can read your credentials.

Keys you export in the shell before you start Arko are in Arko's environment, so the commands the
agents run, MCP servers and other programs Arko starts inherit them. Leave them out of the shell
and save them with `/keys` to keep them from those commands.

## The ChatGPT login

The ChatGPT login is a Codex `auth.json` that Codex writes and both programs refresh, so its tokens
stay in that file. The logins you choose in Arko are kept as a list of their paths in
`chatgpt-logins.json` in Arko's folder (see [ChatGPT logins](chatgpt-logins.md)).
