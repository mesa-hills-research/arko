# Contributing to Arko

## Tests

```bash
cargo test
cargo test --manifest-path web/Cargo.toml
```

The tests use a mock model server, so they need no API keys. Tests for Claude Code and
Antigravity run scripts in `tests/fixtures/` in place of those programs. They require Python 3.
Set `ARKO_TEST_PYTHON` to choose the interpreter. The scripts are copies of the arko_agents test
fixtures. Update them when the arko_agents protocol changes.

The terminal tests compare each screen with a golden file in `tests/screens/`. Each screen size
has its own text file with the characters, colours, and attributes of every cell. If you change
the display, run `UPDATE_GOLDENS=1 cargo test --lib tui::inventory` and commit the updated
files.

## Building against a local arko_framework

By default Cargo downloads the framework crates from crates.io. To work on Arko and the
framework together, clone
[arko_framework](https://github.com/mesa-hills-research/arko_framework) beside this repository.
Add this override to `.cargo/config.toml` (ignored by git):

```toml
[patch.crates-io]
arko_ai = { path = "../arko_framework/arko_ai" }
arko_agents = { path = "../arko_framework/arko_agents" }
arko_workflows = { path = "../arko_framework/arko_workflows" }
arko_index = { path = "../arko_framework/arko_index" }
```

The local crate versions must match the requirements in `Cargo.toml`. Cargo records the override
in `Cargo.lock`, so regenerate the lock file without the override before committing.

## Building against a local termelon

The full-screen view uses [termelon](https://github.com/mesa-hills-research/termelon) from
crates.io. To work on both projects, clone termelon beside this repository and add this override
to `.cargo/config.toml`:

```toml
[patch.crates-io]
termelon = { path = "../termelon/crates/termelon" }
```

As with the framework, use a version that matches `Cargo.toml` and regenerate the lock file
without the override before committing.

## Building against a local Sandbolt

Code mode runs JavaScript with [Sandbolt](https://github.com/mesa-hills-research/sandbolt) from
crates.io. To work on both projects, clone Sandbolt beside this repository and add this override
to `.cargo/config.toml`:

```toml
[patch.crates-io]
sandbolt = { path = "../sandbolt/crates/sandbolt" }
```

The same rules apply to the version and the lock file.

## Dictation

Tests that use the real speech model are skipped unless you set both `ARKO_TEST_SPEECH_PACK` to
Granite Speech's int8 pack and `ARKO_TEST_SPEECH_WAV` to the LibriSpeech clip `260-123286-0018`.

For the full install test, set `ARKO_TEST_GRANITE_DIR` to the folder containing the Granite
Speech files. The full cleanup test also needs `ARKO_TEST_CLEANUP_PACK` set to the disfluency
tagger's pack.

```bash
cargo test --features dictation
```

## The web page

The remote web page in `web/` uses Rust and Leptos. Arko embeds the built files in
`src/remote/page/`, so you don't need web tools to build Arko. After changing the page, rebuild
it with `web/build.sh` and commit the output with the change. See
[web/README.md](web/README.md).

## Debug snapshots

A build with the `dbg-snapshot` feature saves the full-screen view as text, so a report about the
screen can point at exact characters.

```bash
cargo install --path . --features dbg-snapshot
```

Ctrl+S saves the current frame and changes nothing else, whatever is open.
`/snapshot NOTE` saves the next frame drawn after the command runs and includes your note.

Arko saves each snapshot in a separate folder under `snapshots/` in `ARKO_HOME` (by default,
`arko` in your data directory). The folder name uses local time, for example `20261110-143022`.
On Unix, `snapshots/latest` links to the newest snapshot. Arko shows the path in the transcript
and copies it to the clipboard.

- `screen.txt` shows each row at the full terminal width without colours. Each cell appears as
  drawn, with wide characters shown once.
- `meta.json` records the Arko version and build, executable and modification time, terminal
  size, `TERM`, and `TERM_PROGRAM`. It also includes the theme, view, open overlay, keyboard
  focus, input cursor position, transcript scroll position, session, note, and time.

Run `cargo test --features dbg-snapshot` to test this feature.
