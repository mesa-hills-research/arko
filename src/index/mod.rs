//! Arko searches code and documentation with `arko_index`. It splits files
//! locally with tree-sitter, respects `.gitignore`, and uses Voyage
//! embeddings (`voyage-code-4` for code and `voyage-4` for docs). Arko
//! supplies the data folder and Voyage key directly. This module doesn't
//! read keys from the environment.
//!
//! The engine opens [`Indexes`] for the session with `Indexes::open`. Agent
//! tools share it through [`Indexes::tools`] (see [`TOOL_NAMES`]).
//! Interactive sessions watch monitored indexes related to the workspace.
//! The banner shows `indexes.summary()` and `/cost` includes embedding
//! costs from [`Indexes::spent`]. [`Indexes::shutdown`] stops the
//! background threads. The `arko index` commands use [`IndexCommand`] and
//! [`run_command`].
//!
//! Each index lives under `<data root>/indexes/<slug>-<kind>-<hash>/`. It
//! contains the `index.json` manifest, `state/` for `arko_index`, and
//! watcher state (`watch2/` for Linux inotify or `watch/` for polling). All
//! Arko processes share the indexes. The one holding an index's watch lock
//! keeps it current.

mod census;
#[cfg(feature = "tui")]
mod cli;
mod embed;
mod engine;
mod lexical;
mod monitor;
mod store;
mod tools;

#[cfg(test)]
mod tests;

#[cfg(feature = "tui")]
pub use cli::{IndexCommand, run_command};
pub(crate) use engine::WatchState;
pub use engine::{Indexes, Known, LIMITS_SETTING};
pub(crate) use store::Kind;
pub use tools::{
    SEARCH_TOOL_NAME, STATUS_TOOL_NAME, TOOL_NAMES, definitions as tool_definitions,
    read_search_header, read_search_hits,
};
