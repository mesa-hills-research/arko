# Command memory limits

Arko limits memory for commands agents run through `shell`, `terminal_start`, and monitors so one
runaway process won't take down Arko or your terminal.

The default limit per command is half of system RAM, with a minimum of 512 MiB and a maximum of
total RAM.

| Platform | How it is enforced |
|---|---|
| Linux | Arko sets `oom_score_adj` to `500` and runs each command in a transient `systemd-run --user --scope`. The scope sets `MemoryMax` to the cap and `MemorySwapMax=0`. If user scopes are unavailable, commands run without a hard cap but keep `oom_score_adj` at `500`. |
| Windows | Each command's Job Object sets `JOB_OBJECT_LIMIT_JOB_MEMORY` across the command and its descendants. |
| macOS | No hard physical-memory cap is applied. |

## Changing or disabling the cap

Set `ARKO_COMMAND_MEMORY_LIMIT` in the environment or a `.env` file.

| Value | Effect |
|---|---|
| `8G`, `8GB`, `8GiB` | Cap each command at 8 GiB (`K`, `M`, `G`, and `T` are powers of 1024, case-insensitive, with optional `B` or `iB`) |
| `4096M`, `1.5G` | Cap in mebibytes or fractional gibibytes |
| `1073741824` | Exact cap in bytes |
| `off`, `none`, `0` | Turn off the hard memory cap (on Linux, `oom_score_adj` stays `500`) |
