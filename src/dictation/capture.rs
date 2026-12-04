//! [`open`] hands mono audio and its rate to a callback until the [`Capture`]
//! is dropped. A source that fails after starting says why once.

use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::Source;

/// What takes the audio, meaning mono samples and their rate.
pub type OnAudio = Box<dyn FnMut(&[f32], u32) + Send>;
/// What hears that the source stopped after it started, and why.
pub type OnFailure = Box<dyn FnMut(String) + Send>;

/// A source being recorded, until dropped.
pub struct Capture {
    _source: Recording,
}

enum Recording {
    Microphone { _stream: capta::Capture },
    File { _stop: mpsc::Sender<()> },
}

/// Starts recording `source` into `on_audio`.
pub fn open(
    source: &Source,
    on_audio: OnAudio,
    mut on_failure: OnFailure,
) -> Result<Capture, String> {
    let recording = match source {
        Source::Microphone => {
            let stream = capta::open(&capta::Options::default(), on_audio, move |error| {
                log::warn!("microphone: {error}");
                on_failure(error.to_string());
            })
            .map_err(|error| format!("Couldn't open the microphone ({error})."))?;
            Recording::Microphone { _stream: stream }
        }
        Source::File(path) => Recording::File {
            _stop: wav_file(path, on_audio)?,
        },
    };
    Ok(Capture { _source: recording })
}

/// The length of the pieces a WAV file is played in.
const PIECE: Duration = Duration::from_millis(20);

/// Plays a WAV file in real time, in 20 ms pieces, then silence, as a
/// microphone would. Each piece ends where 20 ms more of the file does, so
/// a rate that 50 doesn't divide keeps time.
fn wav_file(path: &Path, mut on_audio: OnAudio) -> Result<mpsc::Sender<()>, String> {
    let audio = speech::wav::read(path).map_err(|error| match error {
        // (It names the file.)
        speech::Error::Io { .. } => format!("{error}."),
        other => format!("Couldn't read {} ({other}).", path.display()),
    })?;
    let rate = audio.sample_rate;
    let (stop, stopped) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("arko-dictation-file".into())
        .spawn(move || {
            let silence = vec![0.0; rate as usize / 50 + 1];
            let (mut sent, mut pieces) = (0usize, 1u64);
            let mut next = Instant::now();
            loop {
                let end = (pieces * u64::from(rate) / 50) as usize;
                let count = end - sent;
                match audio.samples.get(sent..end) {
                    Some(piece) => on_audio(piece, rate),
                    None => {
                        let left = audio.samples.get(sent..).unwrap_or_default();
                        let mut piece = left.to_vec();
                        piece.extend_from_slice(&silence[..count - left.len()]);
                        on_audio(&piece, rate);
                    }
                }
                sent = end;
                pieces += 1;
                next += PIECE;
                match stopped.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
            }
        })
        .map_err(|error| format!("Couldn't start recording ({error})."))?;
    Ok(stop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A WAV file of `seconds` of a tone at `rate`, 16-bit mono.
    pub(crate) fn tone_wav(path: &Path, rate: u32, seconds: f32) {
        let count = (rate as f32 * seconds) as usize;
        let mut data = Vec::with_capacity(count * 2);
        for n in 0..count {
            let value = (n as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 8000.0;
            data.extend_from_slice(&(value as i16).to_le_bytes());
        }
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    /// A file plays in real time, in 20 ms pieces at its own rate, then
    /// silence, and stops when the capture is dropped.
    #[test]
    fn a_wav_file_plays_like_a_microphone_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        tone_wav(&path, 48_000, 0.1);
        let got: Arc<Mutex<Vec<(usize, u32, bool)>>> = Arc::default();
        let into = got.clone();
        let start = Instant::now();
        let capture = open(
            &Source::File(path),
            Box::new(move |samples, rate| {
                let silent = samples.iter().all(|s| *s == 0.0);
                into.lock().unwrap().push((samples.len(), rate, silent));
            }),
            Box::new(|why| panic!("{why}")),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        drop(capture);
        let pieces = got.lock().unwrap().clone();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(got.lock().unwrap().len(), pieces.len(), "stopped");
        assert!(start.elapsed() >= Duration::from_millis(200));
        // About ten pieces in 200 ms, the first five of the tone.
        assert!((7..=12).contains(&pieces.len()), "{pieces:?}");
        assert!(
            pieces
                .iter()
                .all(|(len, rate, _)| *len == 960 && *rate == 48_000)
        );
        assert!(pieces[..5].iter().all(|(_, _, silent)| !silent));
        assert!(pieces[5..].iter().all(|(_, _, silent)| *silent));
    }

    /// At a rate 50 doesn't divide, the pieces take turns being a sample
    /// longer, so 20 ms of pieces hold 20 ms of audio.
    #[test]
    fn a_wav_file_keeps_time_at_any_rate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        tone_wav(&path, 11_025, 0.2);
        let got: Arc<Mutex<Vec<usize>>> = Arc::default();
        let into = got.clone();
        let capture = open(
            &Source::File(path),
            Box::new(move |samples, _| into.lock().unwrap().push(samples.len())),
            Box::new(|why| panic!("{why}")),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(260));
        drop(capture);
        let pieces = got.lock().unwrap().clone();
        assert!(pieces.len() >= 10, "{pieces:?}");
        assert!(
            pieces.iter().all(|len| *len == 220 || *len == 221),
            "{pieces:?}"
        );
        assert_eq!(pieces[..10].iter().sum::<usize>(), 2205);
    }

    #[test]
    fn a_file_that_isnt_there_says_so() {
        let Err(error) = open(
            &Source::File("/nowhere/clip.wav".into()),
            Box::new(|_, _| {}),
            Box::new(|_| {}),
        ) else {
            panic!("opened");
        };
        assert!(
            error.starts_with("Couldn't read /nowhere/clip.wav ("),
            "{error}"
        );
        assert_eq!(error.matches("/nowhere/clip.wav").count(), 1, "{error}");
    }
}
