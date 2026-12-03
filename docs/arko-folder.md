# The .arko folder

What agents save in a project goes in the project's `.arko` folder, so other tools that read
`.agents` or `.claude` never see Arko's files.

| In `.arko` | Holds |
|---|---|
| `skills` | Skills the agent [saves](skills.md#skills-the-agent-saves) for the project |
| `mcp.json` | MCP servers the agent [adds](mcp.md#servers-the-agent-adds) for the project |
| `profiles` | [Worker profiles](worker-profiles.md#where-profiles-live) the agent saves for the project |

Arko reads what you put there yourself in the same way. A `.arko`, or a folder or `mcp.json` in
it, that is a link is refused, so a save can't land outside the project. The agent replaces or
removes a skill or a server only in the very folder it saved it in, so a `.arko` moved in from
elsewhere keeps what it holds.

## Keeping it out of git

When Arko makes `.arko`, it writes a `.gitignore` in it that holds a comment and `*`. Git then
ignores the folder and that file, and your repository's own `.gitignore` stays as it is.

To share the files with your team, delete `.arko/.gitignore`. Arko writes it only when it makes
the folder, so it doesn't come back. To stop writing it for every project, turn off "Keep agents'
project files out of git" with `/extensions keep-out-of-git off`, or in `/settings` under
"Project files" and on the web page. Turning it off removes Arko's `.gitignore` from the
session's project and from other projects at the next save there. A `.gitignore` you edited stays.
Turning it on writes one into an `.arko` that has none.

The choice is kept for every project in `profiles.json` in Arko's folder. With it off, a worker
profile saved in a git repository asks for your [approval](approvals.md), since git no longer
ignores the folder.

## General folders

A general folder holds many unrelated things rather than one project, such as your home folder.
When Arko starts in one, its `.arko` is read by every session started there, so what an agent saves
"for this project" applies to all of them, and the safety checks protect less. The session starts
with a warning that says so and suggests starting Arko in the folder you're working on. It is only
a warning, and the session goes on as usual.

| | Linux | macOS | Windows |
|---|---|---|---|
| Drives' roots | `/`, `/mnt` and `/mnt/NAME`, `/media/USER/NAME`, `/run/media/USER/NAME` | `/`, `/Volumes/NAME` | `C:\` and every other drive's, `\\server\share` |
| The folders that hold them | `/media`, `/media/USER`, `/run/media`, `/run/media/USER` | `/Volumes` | |
| Home folders | `/home`, your home folder | `/Users`, your home folder | `Users` on any drive, your profile folder |
| Standard folders | The XDG user folders, by the names your desktop gives them (Desktop, Documents, Downloads, Music, Pictures, Videos, Public, Templates) | Desktop, Documents, Downloads, Movies, Music, Pictures, Public, iCloud Drive | The Known Folders (Desktop, Documents, Downloads, Music, Pictures, Videos, Public, Templates), OneDrive's root |
| Temporary folders | `$TMPDIR` or `/tmp`, and `/var/tmp` | `$TMPDIR`, `/tmp`, `/var/tmp` | `%TEMP%` |

`Desktop`, `Documents` and `Downloads` in your home folder count on every system. A folder below
any of these, such as `~/Desktop/app` or `/mnt/data/app`, is an ordinary project. A folder that
exists counts only as the very folder on disk, so `~/desktop` beside `~/Desktop` on a disk where
case matters is a project. One reached through a link counts by where it leads.

In a general folder, these wait for your OK in the [approval tray](approvals.md), whatever the
switches say.

- `save_worker_profile` for the project. Its request offers "Only for this session", which keeps
  the profile with the session instead.
- `add_skill` and `edit_skill` for the project.
- The `mcp` tool's `add` for the project.
- `write_file`, `edit_file` and `apply_diff` into the folder's `.arko`, from the main agent, a
  worker or code. An approved call writes the file the request showed, and one whose path leads
  elsewhere by the time you answer is refused.

Each request says "general folder" where a project's says "this project", and opens with
"~ is a general folder, not a project." With no one to answer (`-p`, or no terminal while the web
page isn't served), these are refused. Saves for the session or for every project ask as they do
anywhere, and removing what an agent added doesn't ask. What you do yourself, with `/profiles`,
`/skills`, `/mcp` or an app's settings, is saved at once. What the agents write with shell
commands isn't checked.
