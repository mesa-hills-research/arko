# The .arko folder

What agents save in a project goes in the project's `.arko` folder. Other tools that read
`.agents` or `.claude` won't see Arko's files there.

| In `.arko` | Holds |
|---|---|
| `skills` | Skills the agent [saves](skills.md#skills-the-agent-saves) for the project |
| `mcp.json` | MCP servers the agent [adds](mcp.md#servers-the-agent-adds) for the project |
| `profiles` | [Worker profiles](worker-profiles.md#where-profiles-live) the agent saves for the project |

Arko also reads files you add by hand. It rejects links for `.arko`, folders inside it, and
`mcp.json` so saves stay inside the project. If you move a `.arko` folder here from another
project, its contents stay intact because agents can replace or remove skills and servers only
where they saved them.

## Keeping it out of git

When Arko creates `.arko`, it adds a `.gitignore` containing a comment and `*`. Git ignores the
folder and that file. Arko leaves the repository's own `.gitignore` alone.

To share the files with your team, delete `.arko/.gitignore`. Arko writes it only when it
creates the folder, so it won't recreate a deleted file on the next save.

To change the default for all projects, turn off "Keep agents' project files out of git". Use
`/extensions keep-out-of-git off`, `/settings` under "Project files", or the web page. Arko
removes its `.gitignore` from the current project and from other projects the next time it saves
there. It leaves any `.gitignore` you edited in place. Turning the setting back on adds a
`.gitignore` if `.arko` has none.

Arko stores this choice for all projects in `profiles.json` in its folder. With it off, saving a
worker profile in a git repository requires your [approval](approvals.md) because git no longer
ignores the folder.

## General folders

A general folder like your home folder holds many unrelated things rather than a single project.
Every session started there reads the same `.arko` folder. Anything an agent saves "for this
project" applies to all those sessions, and safety checks offer less protection. Arko warns you
at startup and suggests opening the folder you're working on. The session continues as usual.

| | Linux | macOS | Windows |
|---|---|---|---|
| Drives' roots | `/`, `/mnt` and `/mnt/NAME`, `/media/USER/NAME`, `/run/media/USER/NAME` | `/`, `/Volumes/NAME` | `C:\` and every other drive's, `\\server\share` |
| The folders that hold them | `/media`, `/media/USER`, `/run/media`, `/run/media/USER` | `/Volumes` | |
| Home folders | `/home`, your home folder | `/Users`, your home folder | `Users` on any drive, your profile folder |
| Standard folders | The XDG user folders, by the names your desktop gives them (Desktop, Documents, Downloads, Music, Pictures, Videos, Public, Templates) | Desktop, Documents, Downloads, Movies, Music, Pictures, Public, iCloud Drive | The Known Folders (Desktop, Documents, Downloads, Music, Pictures, Videos, Public, Templates), OneDrive's root |
| Temporary folders | `$TMPDIR` or `/tmp`, and `/var/tmp` | `$TMPDIR`, `/tmp`, `/var/tmp` | `%TEMP%` |

`Desktop`, `Documents`, and `Downloads` in your home folder count as general folders on every
system. Their subfolders and those of the folders above are ordinary projects, for example
`~/Desktop/app` and `/mnt/data/app`. For existing folders, Arko checks the actual directory on
disk. On a case-sensitive file system, `~/desktop` beside `~/Desktop` counts as a project. Arko
follows links to classify the target.

In a general folder, the following actions always require your approval in the [approval
tray](approvals.md), regardless of the switches:

- `save_worker_profile` for the project. Select "Only for this session" to keep the profile with
  the session instead.
- `add_skill` and `edit_skill` for the project.
- The `mcp` tool's `add` for the project.
- `write_file`, `edit_file`, and `apply_diff` inside the folder's `.arko`, whether called by the
  main agent, a worker, or code. Approval covers only the file shown. Arko refuses the write if
  the path points elsewhere by the time you respond.

Requests show "general folder" instead of "this project" and start with "~ is a general folder,
not a project." Arko refuses them when nobody can answer (`-p`, or no terminal while the web
page isn't served).

The usual approval rules apply to saves for the session or for every project. Removing something
an agent added needs no approval. Arko saves your changes through `/profiles`, `/skills`, `/mcp`,
or an app's settings immediately. It doesn't check writes the agents make with shell commands.
