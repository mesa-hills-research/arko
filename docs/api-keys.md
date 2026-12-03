# API keys

Arko saves the API keys you give it on the setup screen, with `/keys`, in `/settings` or on an
app's accounts page in your system's keyring. Each key is used at once.

| System | Keyring | Where to see the keys |
|---|---|---|
| macOS | The login Keychain | Keychain Access, or the Passwords app |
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

Arko takes the first key it finds, in this order. `/keys` says where each key in use comes from,
and changes only those Arko saved.

1. The environment.
2. The nearest `.env` in the session's folder or a parent, then the `.env` beside the `arko`
   program. Arko never writes these.
3. The `.env` in Arko's folder, where Arko saves a key only while no keyring is reachable.
4. The keyring.

A key in Arko's `.env` moves into the keyring when a session starts, so it comes before the
keyring's, which is older. Arko reads each back from the keyring before it takes the key's lines out
of the file, and says once which keys moved. The file's other settings, such as `ARKO_CODEX_AUTH`,
stay as they were. When the keyring refuses (it stays locked, say), the keys stay in the file and
Arko says why each time it starts.

Saving a key in the keyring takes its copy out of Arko's `.env` first, and removing a key takes it
out of both. When Arko's `.env` is a link, Arko changes the file it leads to and keeps the link.

An Arko that stopped while it saved a key, before this version, may have left a copy of its `.env`
beside it, named like `.env.12345.0.tmp`. Arko doesn't remove those, so delete them by hand.

## Without a keyring

On a server or in an SSH session with no Secret Service, Arko keeps working. Keys come from the
environment, and the keys you add are saved in the `.env` in Arko's folder, readable only by you.
`/keys` and the setup screen say so. A keyring that is there but refuses (locked, or a prompt was
dismissed) doesn't fall back to the file. The save fails and says why, and setting the key in the
environment works instead.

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
stay in that file (see [ChatGPT logins](chatgpt-logins.md)). Arko's `.env` keeps only the file's
path, `ARKO_CODEX_AUTH`.
