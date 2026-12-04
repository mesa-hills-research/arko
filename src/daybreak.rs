//! Daybreak, OpenAI's broader access for authorized cybersecurity work, on
//! the ChatGPT login. `/daybreak on` asks for it on the models the login's
//! catalog offers it for, as Codex's `/daybreak` does
//! ([`arko_ai::Daybreak`]). It is kept in `daybreak.json` in Arko's folder,
//! and is off until turned on. A session reads the file as it opens, and the
//! command changes it there and in its own session at once.

use std::path::Path;

/// The file in Arko's folder that holds the setting.
const FILE: &str = "daybreak.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    on: bool,
}

/// Whether Daybreak is on for the sessions of Arko's folder `root`. Off
/// without the file, or when it can't be read.
pub fn read(root: &Path) -> bool {
    std::fs::read_to_string(root.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Saved>(&text).ok())
        .is_some_and(|saved| saved.on)
}

/// Saves Daybreak on or off for the sessions of Arko's folder `root`. It
/// writes a file, so call it off the runtime's threads ([`crate::blocking`]).
pub fn save(root: &Path, on: bool) -> Result<(), String> {
    let file = root.join(FILE);
    std::fs::create_dir_all(root)
        .and_then(|()| {
            let text = serde_json::to_string_pretty(&Saved { on })?;
            crate::session::write_whole(&file, (text + "\n").as_bytes())
        })
        .map_err(|error| format!("Couldn't write {} ({error})", file.display()))
}

/// What a session says once of a model a request went without Daybreak for,
/// as its catalog didn't confirm it offers Daybreak.
pub fn unconfirmed(model: &str) -> String {
    format!("Daybreak couldn't be confirmed for {model}, so its requests go without it.")
}

/// What follows the error of a request refused before it was sent, as its
/// model doesn't offer Daybreak on the login.
pub const UNAVAILABLE_HINT: &str =
    "Turn it off with /daybreak off, or choose a model that offers it.";

/// The start of the framework's error for such a request, an invalid
/// request of Arko's own, which a provider's error doesn't start with.
pub const UNAVAILABLE: &str = "Invalid request: Daybreak isn't available for ";

#[cfg(test)]
mod tests {
    use super::*;

    /// The setting is off at first, and kept as saved.
    #[test]
    fn the_setting_is_kept_for_every_session() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        assert!(!read(&root));
        save(&root, true).unwrap();
        assert!(read(&root));
        save(&root, false).unwrap();
        assert!(!read(&root));
        std::fs::write(root.join(FILE), "not json").unwrap();
        assert!(!read(&root));
    }
}
