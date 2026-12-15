# MCP servers

MCP servers are programs that give agents more tools. Arko starts them when a session opens and
communicates over standard input and output. Agents reach all servers through one tool called
`mcp`. Its definition stays the same when a server starts, stops, joins, or leaves a
conversation. That preserves the prompt cache and keeps large tool lists out of every request.

## Setting servers up

Arko reads servers from these files, in this order. The first file that names a server wins.

| File | Notes |
|---|---|
| Files named with `--mcp-config FILE` | Can be given more than once |
| `.arko/mcp.json` in the project | Where the agent [adds servers](#servers-the-agent-adds) |
| `.mcp.json` in the project | Claude Code's file for a project |
| `mcp.json` in Arko's folder | Servers for every project |

Servers in a project's `.arko/mcp.json` or `.mcp.json` run programs as soon as you open Arko
there. Arko asks for approval before starting them and remembers your answer until the servers
in that file change.

Use Claude Code's file format:

```json
{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": { "GITHUB_TOKEN": "${GITHUB_TOKEN}" },
      "workers": false
    }
  }
}
```

You can also supply a list of servers with a `name` for each. Arko expands `${VAR}` and
`${VAR:-default}` from its own environment in the command, arguments, and server environment.
Arko skips URL-based servers and entries with `"disabled": true`. Each server has 60 seconds to
start and list its tools. Chat sessions start no servers.

Arko supports two additional fields:

| Field | Effect |
|---|---|
| `"workers": false` | Only the main agent reaches the server. Workers get the others |
| `"shared": true` | Sessions open in one app share one copy. See [Shared servers](#shared-servers) |

## The mcp tool

The main agent can use all seven `mcp` actions. Workers can use only `servers`, `tools`, `call`,
and `start`.

| Action | Does |
|---|---|
| `servers` | Lists the servers with their state, how many tools each has, and what it is for |
| `tools` | Lists a server's tools and returns the full input schema for each tool requested by name |
| `call` | Runs a tool, starting its server first if it stopped |
| `start` | Starts a stopped or failed server |
| `stop` | Stops a server and the programs it started |
| `add`, `remove` | Sets up a new server or removes one an agent added |

A worker inherits the servers available to the agent that started it. To restrict the list, see
[Skills and MCP servers for a worker](worker-profiles.md#skills-and-mcp-servers-for-a-worker).
Arko omits `mcp` for workers with no servers.

Conversations saved with a separate tool for each server tool keep them until the next handover.
New conversations and workers get `mcp` immediately. If a server fails to start in an older
conversation, Arko keeps the last tool definitions used in that session to preserve the prompt
cache. Calls report that the server isn't running. Sessions last opened with an older Arko have
no saved definitions, so Arko supplies generic ones and rebuilds the conversation's prompt
cache.

## Servers the agent adds

The main agent uses `mcp add` to add a server. Project servers go in `.arko/mcp.json` (see [the
.arko folder](arko-folder.md)). Servers for every project go in `mcp.json` in Arko's folder. The
agent supplies the names of required environment variables without their values. Arko writes
each as `"NAME": "${NAME}"` and gets the value from your environment when the server starts.

By default, adding a server requires your approval in the [approval tray](approvals.md). The
request shows the command, required variables, missing values, worker access, storage location,
and the agent's reason. A server runs with your permissions outside the command guard, so read
the command before approving it.

Once you approve, Arko starts the server immediately unless a required variable is missing. Arko
remembers the project file as approved and starts the server without asking in the next session.

Use `/extensions ask-mcp off` to allow agents to add servers without asking (see
[Approvals](approvals.md#what-asks-first)). Project servers in a [general
folder](arko-folder.md#general-folders) like your home folder still require approval.

Arko refuses a name already configured in another file. Reusing a name the agent added earlier
replaces that server. The agent can remove only servers added by agents. Removal doesn't require
approval.

## Shared servers

By default each session runs a separate copy of every server and stops it when the session
closes. With `"shared": true`, sessions in one app share a copy if the command, arguments, and
environment match. Stopping the server from one session only disconnects that session. The
server stops when the last session closes.

Share only servers that keep no client-specific state. Sharing a browser server, a project
indexer, or a server that remembers each client can mix up sessions. Before proposing a shared
server, the agent checks all four conditions:

- The server stores no state for a client or session.
- It holds no browser or open files.
- It uses no project-specific paths, environment, or credentials.
- It behaves the same in every session.

If in doubt, the agent leaves the server unshared. Read the agent's explanation of what it
checked under "Why shared" before approving. You can set `shared` by hand in the file for a
server you know is safe to share.

## Commands

| Command | Does |
|---|---|
| `/mcp` | Lists the servers with their command, file, and tools |
| `/mcp NAME` | Shows the full server configuration, variable status ("set" or "not set"), worker access, tools, and who added it and why |
| `/mcp remove NAME` | Removes a server added by an agent from its file and stops it. For any other server, it names the file to edit |

When agents may add servers without asking, `/mcp` ends with a line saying so.

## For apps

`arko::extensions` lists servers and their files without a session, and removes what an agent
added. See [listing extensions](extensions.md).
