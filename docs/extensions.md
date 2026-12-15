# Listing extensions and managing project approvals

`arko::extensions` reads MCP server configs and skill folders without starting servers or
opening a session. Run these functions off the UI thread because they read files.

```rust
pub fn list(root: &Path, workspace: Option<&Path>, mcp_config: &[PathBuf]) -> Extensions;
pub fn list_with(
    root: &Path,
    workspace: Option<&Path>,
    mcp_config: &[PathBuf],
    builtin_skills: Option<bool>,
    builtin_skills_off: Option<&[String]>,
) -> Extensions;
pub fn project_mcp_approval(root: &Path, workspace: &Path) -> Result<Option<bool>, String>;
pub fn forget_project_mcp_approval(root: &Path, workspace: &Path) -> Result<bool, String>;
pub fn local_mcp_approval(root: &Path, workspace: &Path) -> Result<Option<bool>, String>;
pub fn forget_local_mcp_approval(root: &Path, workspace: &Path) -> Result<bool, String>;
pub fn remove_added(root: &Path, added: Added) -> Result<String, String>;
```

`root` is the app's Arko data folder. Pass `Some(workspace)` to list the extensions available to
an agent session in that project. Pass `None` for extensions that apply to every project. This
includes the supplied MCP config files, `mcp.json` in Arko's folder, and skills from Arko's
`skills` folder, `~/.agents/skills`, and `~/.claude/skills`. Only a workspace includes the
project's config and skill folders.

`Extensions` contains `servers`, `skills`, and `notes`. Each server and skill lists its source
and a `skipped` reason if a session would omit it. The `added` field records when, in which
session, and why an agent added it (`arko::agent_added`). It's `None` for extensions that no
agent added.

Servers appear in the order a session reads the files:

1. The supplied files.
2. The project's `.arko/mcp.json` (where agents add servers).
3. The project's `.mcp.json`.
4. Arko's `mcp.json`.

For servers, `workers` and `shared` come from the Arko fields in each entry. For skills,
`models` and `workers` come from the front matter. Built-in skills follow skills from folders.
They have `builtin` set and an empty `path`. A skill in a folder takes precedence over a
built-in skill of the same name.

`list` excludes built-in skills according to `ARKO_BUILTIN_SKILLS` and
`ARKO_BUILTIN_SKILLS_OFF`. With `list_with`, pass the app's settings as in `Options` or use
`None` to follow the environment. As in a session, Arko skips unknown built-in names. If
`ARKO_BUILTIN_SKILLS` is neither 1 nor 0, Arko skips every built-in skill and reports the
invalid value as the reason.

Each `ExtensionNote` contains `file: PathBuf` and `message: String` so a settings page can
associate a read error with its file.

`project_mcp_approval` returns the remembered answer for the current `.mcp.json` servers.
`Some(true)` means approved, `Some(false)` means declined, and `None` means there is no
answer for this config, or no config. A changed `mcpServers` value needs approval again.
Unreadable config or approval files return an error.

`forget_project_mcp_approval` removes the project's answer, even if the config has changed or
been removed. It returns `true` when it removed an answer and `false` when there was none.
Other projects keep their answers. The next session asks again before starting that project's
servers. Servers in sessions already open keep running. Supplied MCP config files and the
`mcp.json` in Arko's folder follow their existing startup rules without project approval.

`local_mcp_approval` and `forget_local_mcp_approval` work the same way for the project's
`.arko/mcp.json`. Arko records servers added there by an agent as approved.

Saving and forgetting approvals use the same file lock. Both operations replace the entire saved
state. Arko reports unreadable approval files instead of overwriting them.

`remove_added` accepts `Added::Server { file, name }` to remove a server entry from a file or
`Added::Skill { path }` to delete a skill folder. It also removes the corresponding entry from
`agent-added.json` in Arko's folder. It refuses to remove anything missing from that record, so
the user's own servers and skills stay intact.

The return value is a message to display, for example "Removed the MCP server github." or a
reason nothing was removed. Open sessions keep a removed server running until they close.
