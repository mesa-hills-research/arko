# The web page

Use `--remote` or `/remote` during a session to follow it and take part from a browser on your
phone or another device. Open the link Arko shows and approve the device.

## Opening the page on a device

1. Run `/remote`. In the Web page window, use the arrow keys to choose a link. Press `c` to
   send it to the terminal's clipboard or select the link to copy it yourself. At the line prompt,
   Arko prints the links and a QR code for other devices. An app shows the link in its own panel.
2. Open the link on the device or scan the QR code.
3. The page says "Allow this device in Arko." Approve the request in Arko.

| Where | How you answer |
|---|---|
| Full-screen view, Web page window open | The window shows the request in place of the link. Enter allows, D denies, Esc leaves it for later |
| Full-screen view, elsewhere | A row above the status line names the device. `/remote` opens the window to answer |
| Line prompt | `/remote allow` or `/remote deny`, with the request's number when several wait |
| A page already let in | A card above the message box, with Allow and Deny |
| An app | Its own card, with Allow and Deny |

To pair a phone from the full-screen view, run `/remote`, scan the code, and press Enter. Each
request identifies the browser, platform, and source, for example "Safari on iPhone
(192.168.1.23) asks to open the web page". Arko shows "this computer" for a local browser or a
connection through an SSH tunnel or a proxy like Tailscale Serve. Deny unexpected requests.

An approved device can follow the session and act in it just as you can at the terminal. The
transcript records when you let a device in.

## Using the page

Type `/` in the message box to see the available commands. Open the cache timer to
[keep the prompt cache warm](cli.md#keep-warm) for one or eight hours. If Arko is already
refreshing the cache, the menu offers Stop instead.

Drop a recording in the message box, paste it, or choose Attach. Gemini API models take audio
and video. OpenRouter models take the inputs in their catalog entries. GPT-6.3 Astra takes audio
with a ChatGPT login or API key. For Astra video, use chat mode with an API key and an MP4,
MOV, MKV or WebM file. If a model can’t take a file, an agent session sends just the path.
Chat mode refuses the file.

Arko sends up to 100 MiB per audio file, 128 MiB per video, and 256 MiB of recordings per message.
OpenAI limits audio to 20 minutes per clip, 50 MiB per data URL (about 37.5 MiB before encoding),
and 64 MiB of decoded audio per request. OpenRouter requests with recordings must fit in 100 MB
after encoding. Arko leaves out older clips first to fit the request.

In Settings, “Open on another device” lists the links you can share.

| In Settings | What you can change |
|---|---|
| Appearance | Theme and view (Full, Quiet, or Messages) |
| Access | Whether agents can work outside the workspace |
| Conversation | Text replies and agent tools |
| Project instructions | Which files to read and whether workers get the instructions |
| Skills | Which built-in skills to use |
| Approvals | Whether agents ask before adding MCP servers or saving project skills |
| Project files | Whether to keep agents' project files out of Git |
| Workers | Billing, daily API budget, worker depth, retry cap, message copies, and who picks the models |
| Handover | Claude Code compaction and handover sizes for the main agent and workers |
| Background jobs | When commands move to the background and when monitor warnings can wake agents |
| Prompt cache | Default time and spending limits for keeping the cache warm |

Choose text replies and Claude Code compaction before the conversation starts.

## How long things last

| What | How long |
|---|---|
| A link | Works once within 10 minutes. Arko generates a new link when you show the links again or a link is used or expires |
| A request | Arko denies unanswered requests after 10 minutes |
| An approved device | 12 hours after it last opened the page, up to 7 days, or until Arko stops |

Arko keeps link codes and device approvals only in memory. Nothing on disk grants access. After
a restart, each device needs a new link and fresh approval.

`/remote off` stops serving the page and ends all device sessions. `/remote new-key` invalidates
the links and ends all device sessions but keeps serving the page.

## The network

Arko listens on 127.0.0.1:8765 by default, so only this computer can open the page.
`--remote 0.0.0.0` (or `0.0.0.0:PORT`) lets in the devices on your network, or on your tailnet with
Tailscale. The page is served without TLS. On a network you don't trust, reach it through an SSH
tunnel (`ssh -L 8765:127.0.0.1:8765 HOST`, then open the link on your side) or Tailscale.

## What the agents can't reach

The agents' commands run as you and can read your files. For that reason Arko keeps access
codes off disk, excludes links from the transcript, logs, and agents' environment, and requires
your approval even when a device has a link. A leaked link shows up as an unexpected request.

These stay open, since only a sandbox for the agents' commands would close them:

- A browser on this computer that keeps its cookies in a file the agents can read, as Firefox's
  `cookies.sqlite` is, holds the cookie of a device let in.
- Where `kernel.yama.ptrace_scope` is 0, a program running as you can read Arko's memory, the
  link's code included.
- A program running as you can type into the terminal Arko runs in, through tmux, xdotool, uinput, or
  another way the system offers, as if you typed.
