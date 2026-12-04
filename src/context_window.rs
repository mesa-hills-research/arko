//! The context windows of OpenAI models on the ChatGPT login, which
//! `/context-window` raises as Codex's `model_context_window` raises one, up
//! to the most Codex's model catalog allows for the model
//! ([`arko_ai::chatgpt_oauth_window`]). They are kept by model ID in
//! `context-windows.json` in Arko's folder, for every session. A session
//! reads the file as it opens, and the command changes a window there and in
//! the session at once.
//!
//! The backend takes no window, so the window decides only what Arko does.
//! The model client goes by it from its next request (the overflow guard
//! and the context shown, [`arko_ai::LLMClient::chatgpt_windows`]), the
//! default handover size is 90% of it less the handover's room, and
//! `/handover-at` takes up to 95% of it ([`crate::agents::default_handover`]).

use std::collections::BTreeMap;
use std::path::Path;

use arko_ai::{ChatGptWindow, ChatGptWindows, Model, Provider};

use crate::handover;

/// The file in Arko's folder that holds the windows.
const FILE: &str = "context-windows.json";

/// The windows saved in Arko's folder `root`, for a session to go by. None
/// without the file, or when it can't be read.
pub fn read(root: &Path) -> ChatGptWindows {
    let windows = ChatGptWindows::new();
    windows.replace(load(root));
    windows
}

fn load(root: &Path) -> BTreeMap<String, usize> {
    std::fs::read_to_string(root.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Saves the window of the model `id` in Arko's folder `root`, or removes it
/// with `None`. The file is read and written under a lock, so a window
/// another session sets meanwhile isn't lost. When another session holds the
/// lock, it fails at once rather than wait. It writes a file, so call it off
/// the runtime's threads ([`crate::blocking`]).
pub fn save(root: &Path, id: &str, tokens: Option<usize>) -> Result<(), String> {
    let _lock = lock(root)?;
    let mut windows = load(root);
    match tokens {
        Some(tokens) => windows.insert(id.to_string(), tokens),
        None => windows.remove(id),
    };
    let file = root.join(FILE);
    let text = serde_json::to_string_pretty(&windows).map_err(|error| error.to_string())?;
    crate::session::write_whole(&file, (text + "\n").as_bytes())
        .map_err(|error| format!("Couldn't write {} ({error})", file.display()))
}

fn lock(root: &Path) -> Result<std::fs::File, String> {
    let path = root.join(format!("{FILE}.lock"));
    let file = std::fs::create_dir_all(root)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&path)
        })
        .map_err(|error| format!("Couldn't open {} ({error})", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!(
            "Another session is saving {FILE} in Arko's folder. Try again in a moment."
        )),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(format!("Couldn't lock {} ({error})", path.display()))
        }
    }
}

/// The window of `model` on the ChatGPT login, when it can be raised. An
/// error says why not.
pub fn raisable(model: &Model) -> Result<ChatGptWindow, String> {
    let name = handover::worker_model_label(model);
    if model.provider != Provider::OpenAI {
        return Err(format!(
            "{name} isn't an OpenAI model. The context window is for OpenAI models on the ChatGPT login."
        ));
    }
    let window = arko_ai::chatgpt_oauth_window(&model.id);
    if window.max <= window.default {
        return Err(format!(
            "{name} has a {} window on the ChatGPT login, which can't be raised.",
            handover::shown(window.default)
        ));
    }
    Ok(window)
}

/// The window `size` asks for `model`, whose window on the ChatGPT login is
/// `window`, and whether it was more than the model takes. `default` (or
/// the default's size) is `None`, and `max` or a larger size is the most the
/// model takes. A size under the default is refused.
pub fn parse(
    model: &Model,
    window: ChatGptWindow,
    size: &str,
) -> Result<(Option<usize>, bool), String> {
    let tokens = match size.to_ascii_lowercase().as_str() {
        "default" => return Ok((None, false)),
        "max" => window.max,
        _ => handover::parse_tokens(size)?,
    };
    if tokens < window.default {
        return Err(format!(
            "{}'s window on the ChatGPT login goes from {} to {}.",
            handover::worker_model_label(model),
            handover::shown(window.default),
            handover::shown(window.max)
        ));
    }
    let held = tokens.min(window.max);
    Ok((
        (held != window.default).then_some(held),
        tokens > window.max,
    ))
}

/// What `/context-window` says of `model`'s window in `windows`.
pub fn describe(model: &Model, window: ChatGptWindow, windows: &ChatGptWindows) -> String {
    let name = handover::worker_model_label(model);
    let now = handover::shown(windows.window(&model.id));
    let max = handover::shown(window.max);
    match windows.get(&model.id) {
        Some(_) => format!(
            "{name}'s context window on the ChatGPT login is {now}, raised from {}. It goes up to {max}.",
            handover::shown(window.default)
        ),
        None => {
            format!("{name}'s context window on the ChatGPT login is {now}, and goes up to {max}.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_saved_by_model_and_read_back() {
        let temp = tempfile::tempdir().unwrap();
        assert!(read(temp.path()).all().is_empty());
        save(temp.path(), "gpt-6-astra", Some(872_000)).unwrap();
        save(temp.path(), "gpt-6-luna", Some(500_000)).unwrap();
        save(temp.path(), "gpt-6-luna", None).unwrap();
        let windows = read(temp.path());
        assert_eq!(
            windows.all(),
            BTreeMap::from([("gpt-6-astra".to_string(), 872_000)])
        );
        // A file that doesn't parse leaves every window at its default.
        std::fs::write(temp.path().join(FILE), "not json").unwrap();
        assert!(read(temp.path()).all().is_empty());
    }

    /// A save that finds another session saving fails at once, so a
    /// command never waits on the file.
    #[test]
    fn a_save_doesnt_wait_for_another_session() {
        let temp = tempfile::tempdir().unwrap();
        let held = lock(temp.path()).unwrap();
        let error = save(temp.path(), "gpt-6-astra", Some(872_000)).unwrap_err();
        assert!(error.contains("Another session is saving"), "{error}");
        drop(held);
        save(temp.path(), "gpt-6-astra", Some(872_000)).unwrap();
        assert_eq!(read(temp.path()).get("gpt-6-astra"), Some(872_000));
    }

    #[test]
    fn a_window_is_between_the_default_and_the_most_the_model_takes() {
        let astra = arko_ai::Model::openai_gpt_6_astra();
        let window = raisable(&astra).unwrap();
        assert_eq!(parse(&astra, window, "872k"), Ok((Some(872_000), false)));
        assert_eq!(parse(&astra, window, "max"), Ok((Some(872_000), false)));
        assert_eq!(parse(&astra, window, "500,000"), Ok((Some(500_000), false)));
        assert_eq!(parse(&astra, window, "default"), Ok((None, false)));
        assert_eq!(parse(&astra, window, "272k"), Ok((None, false)));
        // More than the model takes is the most it takes, as /handover-at
        // holds a size.
        assert_eq!(parse(&astra, window, "900k"), Ok((Some(872_000), true)));
        let refused = parse(&astra, window, "100k").unwrap_err();
        assert!(refused.ends_with("goes from 272k to 872k."), "{refused}");
        assert!(parse(&astra, window, "lots").is_err());
        let gpt_5_5 = arko_ai::Model::openai_gpt_5_5();
        assert!(
            raisable(&gpt_5_5)
                .unwrap_err()
                .ends_with("has a 272k window on the ChatGPT login, which can't be raised.")
        );
        let opus = arko_ai::Model::anthropic_claude_opus_5_5();
        assert!(
            raisable(&opus)
                .unwrap_err()
                .contains("isn't an OpenAI model")
        );
    }

    #[test]
    fn the_description_says_the_window_and_its_most() {
        let astra = arko_ai::Model::openai_gpt_6_astra();
        let window = raisable(&astra).unwrap();
        let windows = ChatGptWindows::new();
        assert_eq!(
            describe(&astra, window, &windows),
            "gpt-6-astra's context window on the ChatGPT login is 272k, and goes up to 872k."
        );
        windows.set("gpt-6-astra", Some(600_000));
        assert_eq!(
            describe(&astra, window, &windows),
            "gpt-6-astra's context window on the ChatGPT login is 600k, raised from 272k. It goes up to 872k."
        );
    }
}
