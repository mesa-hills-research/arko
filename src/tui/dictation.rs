//! Dictation in the full-screen view. `/dictate` and Ctrl+R start a
//! recording. While dictation starts or the speech model loads, only Esc
//! cancels. Ctrl+R cancels a download or model packing. Once Arko is
//! listening, Ctrl+R or Enter stops recording.
//!
//! Words go into the box at the cursor as they settle. Tentative words
//! appear dimmed after it. The text stays to edit, and Enter sends it.
//! Esc cancels and removes the words the recording added, even after
//! edits. Anything the user typed stays.
//!
//! The view keeps the recording's state. What it asks of the service and
//! the microphone comes out as [`Dictate`] effects, which the view's loop
//! carries out, and the service's events come back on the view's own
//! channel ([`App::dictation_event`]).

use termelon::event::{KeyCode, KeyEvent, KeyModifiers};

use super::app::{App, Effect};
use super::overlay::Overlay;
use crate::dictation::{
    self, DictationError, DictationEvent, DictationUpdate, Download, ModelKind, Preparing,
};
use crate::remote::Level;

/// What the view asks of the dictation service and the microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dictate {
    /// Open a dictation (`download` means the user agreed to download the
    /// model). The loop answers with [`App::dictation_opened`] or
    /// [`App::dictation_refused`].
    Open { download: bool },
    /// The model listens, so start the microphone. A failure comes to
    /// [`App::dictation_failed`].
    Record,
    /// Stop the microphone, and let the last words settle.
    Finish,
    /// Stop the microphone and end the dictation, with no more words.
    Cancel,
    /// The dictation ended, so let go of it and of the microphone.
    Close,
}

/// Where a recording is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Asked of the service.
    Starting,
    Preparing(Preparing),
    Listening,
    /// Stopped. The last words are coming.
    Finishing,
}

/// The view's recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    /// The dictation's ID, once the service opened it.
    pub id: Option<u64>,
    pub phase: Phase,
    /// Some of its words went into the box.
    wrote: bool,
    /// The models downloaded first, speech and cleanup, which takes
    /// minutes, so the microphone doesn't open by surprise once it's done.
    downloaded: (bool, bool),
}

impl Recording {
    /// Whether it's in a phase that takes Enter and Esc. A download runs
    /// beside the box, which works as usual meanwhile.
    fn takes_keys(&self) -> bool {
        !matches!(
            self.phase,
            Phase::Preparing(Preparing::Downloading { .. } | Preparing::Packing)
        )
    }
}

impl App {
    /// Starts dictation, stops it while listening, or cancels a model
    /// download or packing. Ignores `/dictate` and Ctrl+R during startup,
    /// loading, and finishing.
    pub fn toggle_dictation(&mut self) {
        match self.recording.as_ref().map(|recording| recording.phase) {
            None => self.start_dictation(false),
            Some(Phase::Listening) => self.stop_dictation(),
            Some(Phase::Preparing(Preparing::Downloading { .. } | Preparing::Packing)) => {
                self.cancel_dictation()
            }
            Some(Phase::Starting | Phase::Preparing(Preparing::Loading) | Phase::Finishing) => {}
        }
    }

    fn start_dictation(&mut self, download: bool) {
        self.recording = Some(Recording {
            id: None,
            phase: Phase::Starting,
            wrote: false,
            downloaded: (false, false),
        });
        self.effects_push(Effect::Dictate(Dictate::Open { download }));
        if self.over_ssh {
            self.say(dictation::OVER_SSH);
        }
    }

    /// The service opened the recording as `id`.
    pub fn dictation_opened(&mut self, id: u64) {
        if let Some(recording) = &mut self.recording {
            recording.id = Some(id);
        }
    }

    /// The service couldn't open it. A missing model asks first.
    pub fn dictation_refused(&mut self, error: DictationError) {
        self.recording = None;
        match error {
            DictationError::NeedsDownload(download) => {
                self.overlay = Some(Overlay::Download {
                    download,
                    choice: 0,
                })
            }
            DictationError::Busy | DictationError::Unavailable => {
                self.effects_push(Effect::Notice(Level::Warn, error.to_string()))
            }
            DictationError::Stopped => {
                self.effects_push(Effect::Notice(Level::Error, error.to_string()))
            }
        }
    }

    /// The microphone couldn't start, and the loop let go of the
    /// dictation, so the recording ends, saying why in the transcript.
    pub fn dictation_failed(&mut self, why: String) {
        self.end_recording();
        self.effects_push(Effect::Notice(Level::Error, why));
    }

    /// An event of the view's own recording, from its channel, which
    /// changes the box and the status line.
    pub fn dictation_event(&mut self, update: DictationUpdate) {
        let ours = self
            .recording
            .as_ref()
            .is_some_and(|recording| recording.id == Some(update.id));
        if !ours {
            return;
        }
        match update.event {
            DictationEvent::Preparing(step) => {
                if let (Some(recording), Preparing::Downloading { model, .. }) =
                    (&mut self.recording, step)
                {
                    match model {
                        ModelKind::Speech => recording.downloaded.0 = true,
                        ModelKind::Cleanup => recording.downloaded.1 = true,
                    }
                }
                self.set_phase(Phase::Preparing(step));
            }
            DictationEvent::Listening
                if self
                    .recording
                    .as_ref()
                    .is_some_and(|r| r.downloaded != (false, false)) =>
            {
                let (speech, cleanup) = self
                    .recording
                    .as_ref()
                    .map(|r| r.downloaded)
                    .unwrap_or_default();
                self.end_recording();
                self.say(ready(speech, cleanup));
                self.effects_push(Effect::Dictate(Dictate::Cancel));
            }
            DictationEvent::Listening => {
                self.set_phase(Phase::Listening);
                self.effects_push(Effect::Dictate(Dictate::Record));
            }
            DictationEvent::Text { settled, tentative } => self.dictated(&settled, &tentative),
            DictationEvent::Done => {
                self.end_recording();
                self.effects_push(Effect::Dictate(Dictate::Close));
            }
            DictationEvent::Failed(why) => {
                self.end_recording();
                self.effects_push(Effect::Notice(Level::Error, why));
                self.effects_push(Effect::Dictate(Dictate::Close));
            }
        }
    }

    fn set_phase(&mut self, phase: Phase) {
        if let Some(recording) = &mut self.recording {
            recording.phase = phase;
        }
    }

    /// Settled words go in at the cursor, wherever it is, and the tentative
    /// ones show after it.
    fn dictated(&mut self, settled: &str, tentative: &str) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        let editor = &mut self.editor;
        if !settled.is_empty() {
            editor.insert_dictated(&spaced(editor.before_cursor(), recording.wrote, settled));
            recording.wrote = true;
        }
        editor.set_tentative(&spaced(editor.before_cursor(), recording.wrote, tentative));
    }

    /// Ctrl+R or Enter while listening stop the microphone and the last
    /// words come.
    fn stop_dictation(&mut self) {
        self.set_phase(Phase::Finishing);
        self.effects_push(Effect::Dictate(Dictate::Finish));
    }

    /// Esc ends the recording, and the words it put in leave the box.
    fn cancel_dictation(&mut self) {
        if self.recording.take().is_none() {
            return;
        }
        self.editor.remove_dictated();
        self.editor.set_tentative("");
        self.effects_push(Effect::Dictate(Dictate::Cancel));
    }

    /// The recording ended, so its words stay, as the user's.
    fn end_recording(&mut self) {
        self.recording = None;
        self.editor.keep_dictated();
        self.editor.set_tentative("");
    }

    /// Enter and Esc while recording. False for any other key, and while a
    /// download runs beside the box.
    pub(super) fn dictation_key(&mut self, key: KeyEvent) -> bool {
        let Some(recording) = self.recording.as_ref().filter(|r| r.takes_keys()) else {
            return false;
        };
        match key.code {
            KeyCode::Esc => self.cancel_dictation(),
            // (Finishing, because the words aren't all in yet.)
            KeyCode::Enter if key.modifiers.is_empty() => {
                if recording.phase == Phase::Listening {
                    self.stop_dictation();
                }
            }
            _ => return false,
        }
        true
    }

    /// The recording's state for the status line, and its keys.
    pub fn dictation_status(&self) -> Option<(String, &'static [(&'static str, &'static str)])> {
        let recording = self.recording.as_ref()?;
        Some(match recording.phase {
            Phase::Starting => (String::new(), &[("Esc", "cancel")]),
            Phase::Preparing(step @ (Preparing::Downloading { .. } | Preparing::Packing)) => {
                (lowercase(&step.label()), &[("Ctrl+R", "cancel")])
            }
            Phase::Preparing(step) => (lowercase(&step.label()), &[("Esc", "cancel")]),
            Phase::Listening => ("listening".into(), &[("Enter", "stop"), ("Esc", "cancel")]),
            Phase::Finishing => (String::new(), &[("Esc", "cancel")]),
        })
    }

    /// A key on the download question. Download starts the recording that
    /// asked, with the download.
    pub(super) fn download_key(
        &mut self,
        key: KeyEvent,
        download: Download,
        choice: usize,
    ) -> Option<Overlay> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                Some(Overlay::Download {
                    download,
                    choice: 1 - choice.min(1),
                })
            }
            KeyCode::Enter if choice == 0 => {
                self.start_dictation(true);
                None
            }
            KeyCode::Enter | KeyCode::Esc => None,
            KeyCode::Char('c') if ctrl => None,
            _ => Some(Overlay::Download { download, choice }),
        }
    }
}

/// What the status line says once the downloads of the speech model and
/// the cleanup model, as they came, are done.
fn ready(speech: bool, cleanup: bool) -> String {
    format!(
        "{} Press Ctrl+R to dictate.",
        dictation::downloaded(speech, cleanup)
    )
}

/// The status line's words start in lower case, as its others do.
fn lowercase(label: &str) -> String {
    let mut chars = label.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    })
}

/// `text` with a space before it, where it's the recording's first and the
/// box has a word right before the cursor.
fn spaced(before: Option<char>, wrote: bool, text: &str) -> String {
    let joins = !wrote
        && !text.starts_with(char::is_whitespace)
        && before.is_some_and(|c| !c.is_whitespace());
    if joins && !text.is_empty() {
        format!(" {text}")
    } else {
        text.to_string()
    }
}

#[cfg(test)]
#[path = "dictation_tests.rs"]
mod tests;
