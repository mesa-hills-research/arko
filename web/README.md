# The remote web page

Arko serves the page at the root of the address shown by `/remote`. The page uses
[Leptos](https://leptos.dev) and compiles to WebAssembly for the browser.

## Build

Install Trunk once:

```sh
cargo install --locked trunk
```

Build the page:

```sh
web/build.sh
```

`rust-toolchain.toml` in this directory pins the compiler and adds the WebAssembly target. On
the first build rustup installs the target. Trunk downloads the matching versions of
`wasm-bindgen` and `wasm-opt`.

Before each build, `theme-css` generates `style/themes.css` and `style/all-themes.css` from the
same theme files the apps use in `../themes/`. The build copies the icons and font from
`assets/` into the output.

Commit the output in `src/remote/page/` with the changes that produced it. The arko-tui crate
embeds these files, so building the crate doesn't require the web tools. The build omits local
paths so a CI job can rebuild the page and compare it with the committed files using
`git diff --exit-code src/remote/page web/style`.

## Test

```sh
cargo test --manifest-path web/Cargo.toml
```

The shift meter (`shift/meter.mjs`) plays scripted sessions one frame at a time in Chromium's
headless shell. Arko's server and feed simulate the agent. The test fails if any of these
happen:

- A transcript line moves down or sideways when the transcript rules forbid it.
- Closing a panel leaves any line out of its original position.
- A pixel test fails.

The meter needs Node and the headless shell. Set `ARKO_CHROMIUM` to the shell path or let the
meter search Playwright's cache. If either dependency is missing, the meter reports that it
skipped the test. Run it from the repository root:

```sh
cargo test --lib remote_page_shift -- --ignored
```

The test serves files directly from `src/remote/page/`, so you can rebuild the page without
rebuilding Arko. Set `SHIFT_METER_OUT=<file>` to save the tables and `SHIFT_METER_FULL=1` to
test more sizes and turns.

## Try it

Arko's scripted demo runs without a model. From the repository's root:

```sh
ARKO_DEMO_ITEMS=2000 cargo test --lib remote_page_demo -- --ignored --nocapture
```

Open the link it prints, then send "Run the demo" or "demo:stream". `src/remote_demo.rs` lists the
other scripts and settings.

Use `remote_page_load` to see how the page handles a growing session. It serves a simulated
session and takes commands from a control file. See `src/remote_load.rs` for the commands.

```sh
ARKO_LOAD_CONTROL=/tmp/load cargo test --lib remote_page_load -- --ignored --nocapture
echo "grow 40" >> /tmp/load
```
