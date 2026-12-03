# The web page

`--remote` (or `/remote` during a session) serves a web page for following the session and taking
part in it from a browser, such as a phone's. A device opens the page with a link Arko shows, and
you let it in.

## Opening the page on a device

1. Show the link. `/remote` prints it at the line prompt, with a QR code for a link other devices
   can open, and opens the Web page window in the full-screen view. An app shows it in its own
   panel.
2. Open the link on the device, or scan the QR code.
3. Let the device in. The page says "Allow this device in Arko." and Arko asks.

| Where | How you answer |
|---|---|
| Full-screen view, Web page window open | The window shows the request in place of the link. Enter allows, D denies, Esc leaves it for later |
| Full-screen view, elsewhere | A row above the status line names the device. `/remote` opens the window to answer |
| Line prompt | `/remote allow` or `/remote deny`, with the request's number when several wait |
| A page already let in | A card above the message box, with Allow and Deny |
| An app | Its own card, with Allow and Deny |

So at the computer, pairing a phone is `/remote`, a scan, and Enter. A request names the browser,
what it runs on and where it came from, such as "Safari on iPhone (192.168.1.23) asks to open the
web page". The address is "this computer" for a browser here, and for one that reaches the page
through an SSH tunnel or a proxy such as Tailscale Serve. Turn away a request you didn't expect.

A device you allow can follow the session and act in it, as you can at the terminal. The transcript
says when a device is let in.

## How long things last

| What | How long |
|---|---|
| A link | Works once, for 10 minutes. Showing the links again, a link being used and a link expiring each make a new one |
| A request | 10 minutes. With no answer by then, the device is turned away |
| A device let in | 12 hours after it last opened the page, and 7 days at most, until Arko stops |

Nothing that lets a device in is written to disk. The link's code lives only in Arko's memory, so
it can't be read from a file, and the devices let in are kept in memory too. After Arko starts
again, each device opens a new link and is let in again.

`/remote off` stops the page and ends every device's session. `/remote new-key` ends the links and
the sessions and keeps the page served.

## The network

Arko listens on 127.0.0.1:8765 by default, so only this computer can open the page.
`--remote 0.0.0.0` (or `0.0.0.0:PORT`) lets in the devices on your network, or on your tailnet with
Tailscale. The page is served without TLS. On a network you don't trust, reach it through an SSH
tunnel (`ssh -L 8765:127.0.0.1:8765 HOST`, then open the link on your side) or Tailscale.

## What the agents can't reach

The agents' commands run as you, so they can read your files. That's why nothing on disk lets a
device in, why the links stay out of the transcript, the logs and the agents' environment, and why
a device that has a link still waits for you. A link that leaks shows up as a request you didn't
expect.

These stay open, since only a sandbox for the agents' commands would close them:

- A browser on this computer that keeps its cookies in a file the agents can read, as Firefox's
  `cookies.sqlite` is, holds the cookie of a device let in.
- Where `kernel.yama.ptrace_scope` is 0, a program running as you can read Arko's memory, the
  link's code included.
- A program running as you can type into the terminal Arko runs in, through tmux, xdotool, uinput or
  another way the system offers, as if you typed.
