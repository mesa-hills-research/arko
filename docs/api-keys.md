# API keys

Arko stores API keys in your system's keyring and uses them immediately. You can enter a key on
the setup screen, with `/keys`, in `/settings`, or on an app's accounts page. Arko never writes a
key to a file.

| System | Keyring | Where to see the keys |
|---|---|---|
| macOS | The login Keychain | Keychain Access |
| Windows | Credential Manager, on this computer only | Control Panel › Credential Manager › Windows Credentials |
| Linux and the BSDs | The Secret Service, such as GNOME Keyring or KWallet | Seahorse (Passwords and Keys), KWalletManager, or `secret-tool` |

Arko stores one entry per key under the service `arko`. The entry name is the environment
variable, for example `ANTHROPIC_API_KEY`. On Linux the label is "Arko ANTHROPIC_API_KEY".

Use your keyring's own tool to view or remove entries. Arko reads them at the start of each
session, so changes made in that tool take effect in the next session. Changes made with `/keys`
take effect immediately.

If `ARKO_HOME` points to a different folder than the default, each entry name includes the path,
for example `ANTHROPIC_API_KEY (/home/ada/arko-work)`. Each folder has its own keys. Different
paths to the same folder use the same keys, even through a symlink.

## Where keys come from

1. Arko first checks the keyring for keys you've saved.
2. If you haven't saved a key, Arko checks the environment. Use environment variables on
   servers, in CI, or anywhere the keyring is unavailable. For Gemini, Arko checks
   `GOOGLE_API_KEY` before `GEMINI_API_KEY`.

A saved key takes precedence because you chose it for Arko. A shell variable may be intended for
other programs. `/keys` shows the source of each key and tells you when a saved key overrides an
environment variable. It removes only keys that Arko saved.

Arko doesn't read API keys from `.env` files. Other settings like `ARKO_CACHE_1H` can still come
from the environment or a `.env` file. See [environment variables](cli.md#environment-variables).

Older versions of Arko saved keys in `.env` in Arko's folder. When a session starts, Arko lists
the file and key names if it finds keys there. Add the keys with `/keys` and remove them from
the file. An interrupted save in an older version may have left temporary copies beside the file
with names like `.env.12345.0.tmp`. Delete those copies by hand.

## Without a keyring

On a server or in an SSH session without a Secret Service, Arko can still use keys from the
environment. `/keys` and the setup screen report that the keyring is unavailable and suggest
using the environment instead. Arko saves nothing. If the keyring is reachable but stays locked
or you dismiss a prompt, Arko reports why the save failed.

## What the keyring protects

The keyring encrypts keys on disk and keeps them out of Arko's folder. They stay out of git,
backups, and copies of that folder. An agent or another program can't accidentally read them from
a file. Arko keeps saved keys out of the transcript, web page, logs, and environment of commands
the agents run.

The keyring doesn't hide a key from programs that run as you.

- On Linux, an unlocked Secret Service answers any program of yours, so a command an agent runs
  could read a key with `secret-tool lookup service arko username ANTHROPIC_API_KEY`.
- On macOS, the Keychain asks you before another program reads an item Arko saved.
- On Windows, any program of yours can read your credentials.

If you export keys in the shell before starting Arko, they become part of Arko's environment.
Commands the agents run, MCP servers, and other programs Arko starts inherit them. To keep keys
out of that environment, save them with `/keys` instead of exporting them.

## OpenAI

Adding `OPENAI_API_KEY` with `/keys` lets you use `openai:sol` right away, even if `sol` uses
your ChatGPT plan. `openai:` models bill per token. If you remove the key and no other key is
available, agents already using it keep running. New agents need a key. `chatgpt:` models keep
using the login.

A ChatGPT login is a Codex `auth.json` file. Codex writes it and both Codex and Arko refresh it.
Tokens stay in that file. Arko saves only the paths to your chosen logins in
`chatgpt-logins.json` in Arko's folder (see [ChatGPT logins](chatgpt-logins.md)).
