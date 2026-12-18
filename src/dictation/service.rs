//! The service is one thread per process that runs the speech engine, one
//! dictation at a time. It loads the model on the first recording, keeps it
//! while recordings follow, and drops it after the idle time the settings
//! give. Full cleanup's tagger loads and leaves memory the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use speech::disfluency::{Guards, PACK_DOWNLOAD, Punctuation, Tagger};
use speech::model::ModelType;
use speech::stream::{Event, StreamConfig, Streamer};
use speech::{Fillers, Model, Options, PathLimits, Paths, SpecialWords, Symbols};

use super::capture::{self, Capture};
use super::download;
use super::models::{self, Family, SpeechModel};
use super::settings::{Cleanup, Settings};
use super::{
    DictationError, DictationEvent, DictationOptions, DictationUpdate, Download, Preparing,
    SessionWord, Sink, Source,
};

/// Where speech models download from.
const HUGGING_FACE: &str = "https://huggingface.co";
/// How often a dictation waiting for audio looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(100);
/// The most audio that may wait for the engine, in seconds. More means the
/// computer can't keep up, and the dictation fails rather than fall further
/// behind.
const BACKLOG_SECONDS: usize = 15;
/// Recognition this far behind the audio taken, in seconds, means the
/// computer can't keep up. It also bounds the last flush when a dictation
/// finishes, which can't stop between utterances.
const LAG_SECONDS: f64 = 30.0;
/// What a dictation says when its audio piles up, or recognition falls too
/// far behind it.
const OVERLOADED: &str = "Dictation can't keep up on this computer.";

/// Where models download from.
struct Sources {
    /// Hugging Face, or a server in its place.
    hugging_face: String,
    /// Full cleanup's pack.
    tagger: String,
}

/// Runs dictations, one at a time, on a thread of its own.
pub struct DictationService {
    root: PathBuf,
    jobs: mpsc::Sender<Job>,
    /// A [`Dictation`] is open.
    busy: Arc<AtomicBool>,
    next_id: AtomicU64,
}

/// A dictation for the service's thread.
struct Job {
    id: u64,
    model: &'static SpeechModel,
    audio: mpsc::Receiver<Message>,
    intake: Arc<Intake>,
    sink: Sink,
    idle: Duration,
    /// The settings favour the session's words, when they come.
    session_words: bool,
    /// What to take out of the speech.
    cleanup: Cleanup,
    /// The language for punctuation, even when cleanup and symbols are off.
    language: String,
    /// The spoken symbols to write, for its language, which dictated paths
    /// snap with.
    symbols: Option<Symbols>,
}

enum Message {
    Audio {
        samples: Vec<f32>,
        rate: u32,
    },
    /// More than [`BACKLOG_SECONDS`] of audio waited.
    Overloaded,
    /// The microphone stopped, for this reason.
    CaptureFailed(String),
    /// The words to favour, from the next utterance on ([`WordsSender`]).
    Words(Vec<SessionWord>),
    /// The workspace's paths, which dictated paths snap to from the next
    /// utterance on ([`WordsSender::send_paths_in`]).
    Paths(Arc<Paths>),
    Finish,
}

/// What a dictation's handle, its microphone, and the service's thread share.
#[derive(Default)]
struct Intake {
    cancelled: AtomicBool,
    /// Samples sent and not yet taken.
    queued: AtomicUsize,
    overloaded: AtomicBool,
}

impl Intake {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Sends audio, unless too much already waits, which overloads the
    /// dictation once.
    fn send(&self, sender: &mpsc::Sender<Message>, samples: &[f32], rate: u32) {
        if self.is_cancelled() || self.overloaded.load(Ordering::SeqCst) {
            return;
        }
        let limit = rate as usize * BACKLOG_SECONDS;
        if self.queued.fetch_add(samples.len(), Ordering::SeqCst) + samples.len() > limit {
            self.queued.fetch_sub(samples.len(), Ordering::SeqCst);
            if !self.overloaded.swap(true, Ordering::SeqCst) {
                let _ = sender.send(Message::Overloaded);
            }
            return;
        }
        let _ = sender.send(Message::Audio {
            samples: samples.to_vec(),
            rate,
        });
    }
}

/// The model in memory, and its pack.
struct Loaded {
    pack: PathBuf,
    model: Arc<Model>,
}

impl DictationService {
    /// A service for Arko's folder `root`, whose thread starts now. Arko
    /// itself uses [`shared`](Self::shared).
    pub fn new(root: &Path) -> Self {
        Self::with_sources(
            root,
            Sources {
                hugging_face: HUGGING_FACE.into(),
                tagger: PACK_DOWNLOAD.url.into(),
            },
        )
    }

    /// A service that downloads models from `base` in place of Hugging Face
    /// and GitHub, full cleanup's pack under its name.
    #[cfg(test)]
    pub(crate) fn downloading_from(root: &Path, base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self::with_sources(
            root,
            Sources {
                hugging_face: base.into(),
                tagger: format!("{base}/{}", PACK_DOWNLOAD.name),
            },
        )
    }

    fn with_sources(root: &Path, sources: Sources) -> Self {
        let (jobs, received) = mpsc::channel();
        let thread_root = root.to_path_buf();
        std::thread::Builder::new()
            .name("arko-dictation".into())
            .spawn(move || serve(&thread_root, &sources, received))
            .expect("a thread for dictation");
        Self {
            root: root.to_path_buf(),
            jobs,
            busy: Arc::default(),
            next_id: AtomicU64::new(0),
        }
    }

    /// The process's service, for Arko's folder `root` (the first caller's).
    pub fn shared(root: &Path) -> &'static DictationService {
        static SHARED: OnceLock<DictationService> = OnceLock::new();
        SHARED.get_or_init(|| DictationService::new(root))
    }

    /// The model the settings choose, meaning theirs, else the one for the language
    /// (the setting's, else the system's), else Granite.
    pub fn model(&self) -> &'static SpeechModel {
        choose(&Settings::load(&self.root))
    }

    /// What a recording would download before it starts, by the settings,
    /// if anything.
    pub fn missing(&self) -> Option<Download> {
        missing(&self.root, &Settings::load(&self.root))
    }

    /// Starts a dictation, whose events go to `sink`. A missing model is
    /// downloaded first only when the user agreed (`options.download`) or
    /// the settings download without asking.
    pub fn open(&self, options: DictationOptions, sink: Sink) -> Result<Dictation, DictationError> {
        let settings = Settings::load(&self.root);
        let model = choose(&settings);
        if !options.download
            && !settings.downloads_without_asking()
            && let Some(download) = missing(&self.root, &settings)
        {
            return Err(DictationError::NeedsDownload(download));
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(DictationError::Busy);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, audio) = mpsc::channel();
        let intake = Arc::new(Intake::default());
        let job = Job {
            id,
            model,
            audio,
            intake: intake.clone(),
            sink,
            idle: settings.idle(),
            session_words: settings.session_words,
            cleanup: cleanup(&settings),
            language: settings.language().unwrap_or_else(|| "en".into()),
            symbols: symbols(&settings),
        };
        let dictation = Dictation {
            id,
            sender,
            intake,
            busy: self.busy.clone(),
            snaps_paths: job.symbols.is_some(),
        };
        if self.jobs.send(job).is_err() {
            return Err(DictationError::Stopped);
        }
        Ok(dictation)
    }
}

/// The model `settings` choose.
fn choose(settings: &Settings) -> &'static SpeechModel {
    if let Some(model) = SpeechModel::named(&settings.model) {
        return model;
    }
    let family = settings
        .language()
        .and_then(|code| ModelType::for_language(&code))
        .unwrap_or(ModelType::DEFAULT);
    match family {
        ModelType::Parakeet => &super::models::PARAKEET,
        ModelType::Granite => &super::models::GRANITE,
    }
}

/// What a recording with `settings` in Arko's folder `root` would download
/// first, if anything.
fn missing(root: &Path, settings: &Settings) -> Option<Download> {
    let model = choose(settings);
    let download = Download {
        speech: (!model.is_installed(root)).then_some(model),
        cleanup: (cleanup(settings) == Cleanup::Full && !models::tagger_pack(root).is_file())
            .then_some(PACK_DOWNLOAD.bytes),
    };
    (download.speech.is_some() || download.cleanup.is_some()).then_some(download)
}

/// The cleanup `settings` choose for the language spoken. Telmo's cleanup is
/// for English, so another language gets none. A language neither the
/// settings nor the system name counts as English, as the model choice
/// takes Granite then.
fn cleanup(settings: &Settings) -> Cleanup {
    match settings.language() {
        Some(code) if Fillers::for_language(&code).is_none() => Cleanup::Off,
        _ => settings.cleanup(),
    }
}

/// The spoken symbols `settings` write, for the language spoken. Telmo's
/// are for English, so another language gets none, and a language neither
/// the settings nor the system name counts as English, as for the cleanup.
/// The message box is prose with code in it, so these are prose's symbols,
/// which leave "a dot on the map" as words.
fn symbols(settings: &Settings) -> Option<Symbols> {
    if !settings.workspace_paths {
        return None;
    }
    Symbols::for_language(&settings.language().unwrap_or_else(|| "en".into()))
}

/// The engine's name for a model family.
pub(super) fn engine_type(family: Family) -> ModelType {
    match family {
        Family::Granite => ModelType::Granite,
        Family::Parakeet => ModelType::Parakeet,
    }
}

/// An open dictation. Keep it until [`DictationEvent::Done`] or
/// [`DictationEvent::Failed`] comes. Dropping it cancels the dictation, as
/// [`cancel`](Self::cancel) does, and nothing more is sent.
pub struct Dictation {
    id: u64,
    sender: mpsc::Sender<Message>,
    intake: Arc<Intake>,
    busy: Arc<AtomicBool>,
    /// The settings write spoken symbols, so dictated paths snap.
    snaps_paths: bool,
}

impl Dictation {
    /// The ID its events carry.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Mono audio at `rate` samples a second. Audio before
    /// [`DictationEvent::Listening`] waits for the model. More than 15
    /// seconds of audio waiting fails the dictation, since the computer
    /// can't keep up.
    pub fn push(&self, samples: &[f32], rate: u32) {
        self.intake.send(&self.sender, samples, rate);
    }

    /// Records from `source` into this dictation until the [`Capture`] is
    /// dropped. A microphone that stops fails the dictation.
    pub fn record(&self, source: &Source) -> Result<Capture, String> {
        let (sender, intake) = (self.sender.clone(), self.intake.clone());
        let failed = self.sender.clone();
        capture::open(
            source,
            Box::new(move |samples: &[f32], rate: u32| intake.send(&sender, samples, rate)),
            Box::new(move |why: String| {
                let _ = failed.send(Message::CaptureFailed(why));
            }),
        )
    }

    /// Gives this dictation the words to favour from another thread, once
    /// they're ready ([`super::favour_session_words`]).
    pub(crate) fn words_sender(&self) -> WordsSender {
        WordsSender {
            sender: self.sender.clone(),
            intake: self.intake.clone(),
            paths: self.snaps_paths,
        }
    }

    /// Ends the audio. The last words settle, then [`DictationEvent::Done`]
    /// comes.
    pub fn finish(&mut self) {
        let _ = self.sender.send(Message::Finish);
    }

    /// Ends it at once, with no more events (a download stops, and resumes
    /// with the next dictation).
    pub fn cancel(self) {}
}

/// Gives a dictation the words to favour, which it takes from the next
/// utterance on, or from the first when they come before it. It's tied to
/// its dictation, so once that ended or was cancelled, they go nowhere.
pub(crate) struct WordsSender {
    sender: mpsc::Sender<Message>,
    intake: Arc<Intake>,
    /// The dictation snaps dictated paths.
    paths: bool,
}

impl WordsSender {
    /// Whether the dictation still wants them.
    pub(crate) fn wanted(&self) -> bool {
        !self.intake.is_cancelled()
    }

    pub(crate) fn send(&self, words: Vec<SessionWord>) {
        if self.wanted() {
            let _ = self.sender.send(Message::Words(words));
        }
    }

    /// Lists the files and folders in `workspace` and gives them to the
    /// dictation, whose dictated paths snap to them, when its settings
    /// snap paths. Listing reads the folders (half a second for 20,000
    /// names the first time), so it runs on the thread that builds the
    /// words. A workspace that can't be listed snaps nothing.
    pub(crate) fn send_paths_in(&self, workspace: &Path) {
        if !self.paths || !self.wanted() || workspace.as_os_str().is_empty() {
            return;
        }
        if let Ok(paths) = Paths::scan(workspace, &PathLimits::default())
            && self.wanted()
        {
            let _ = self.sender.send(Message::Paths(Arc::new(paths)));
        }
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        // (After the dictation ended, this changes nothing.)
        self.intake.cancelled.store(true, Ordering::SeqCst);
        self.busy.store(false, Ordering::SeqCst);
    }
}

/// The service's thread, running each dictation in turn, the model dropped once
/// none came for the idle time.
fn serve(root: &Path, sources: &Sources, jobs: mpsc::Receiver<Job>) {
    let mut loaded: Option<Loaded> = None;
    let mut tagger: Option<Arc<Tagger>> = None;
    let mut idle = Settings::default().idle();
    loop {
        let job = if loaded.is_some() {
            match jobs.recv_timeout(idle) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    loaded = None;
                    tagger = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let mut job = job;
        idle = job.idle;
        // (The full-screen view's panic hook leaves this thread's panics to
        // it, and to the engine's own threads, which it rethrows here.)
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(root, sources, &mut job, &mut loaded, &mut tagger)
        }));
        // The tagger never stays in memory without the model.
        if ran.is_err() || loaded.is_none() {
            tagger = None;
        }
        if ran.is_err() {
            loaded = None;
            if !job.intake.is_cancelled() {
                (job.sink)(DictationUpdate {
                    id: job.id,
                    event: DictationEvent::Failed(
                        "Speech recognition stopped unexpectedly.".into(),
                    ),
                });
            }
        }
    }
}

/// One dictation, with the tagger and the model made ready, then the audio
/// until it ends. Nothing is sent once it's cancelled.
fn run(
    root: &Path,
    sources: &Sources,
    job: &mut Job,
    loaded: &mut Option<Loaded>,
    tagger: &mut Option<Arc<Tagger>>,
) {
    let id = job.id;
    let intake = job.intake.clone();
    let sink = &mut job.sink;
    let mut send = |event: DictationEvent| {
        if !intake.is_cancelled() {
            sink(DictationUpdate { id, event });
        }
    };
    // The tagger first, so a broken one fails before the speech model
    // downloads.
    if job.cleanup == Cleanup::Full {
        if !models::tagger_pack(root).is_file() {
            let (url, cancel) = (&sources.tagger, &intake.cancelled);
            let installed = {
                let progress = &mut each_megabyte(&mut send);
                download::install_tagger(root, url, &download::TAGGER, progress, cancel)
            };
            match installed {
                Ok(()) => {}
                Err(download::Error::Cancelled) => return,
                Err(download::Error::Failed(message)) => {
                    send(DictationEvent::Failed(message));
                    return;
                }
            }
        }
        if let Err(why) = load_tagger(root, tagger) {
            send(DictationEvent::Failed(why));
            return;
        }
    } else {
        *tagger = None;
    }
    let pack = job.model.pack(root);
    if !pack.is_file() {
        let installed = {
            let progress = &mut each_megabyte(&mut send);
            let (base, cancel) = (&sources.hugging_face, &intake.cancelled);
            download::install(job.model, root, base, progress, cancel)
        };
        match installed {
            Ok(()) => {}
            Err(download::Error::Cancelled) => return,
            Err(download::Error::Failed(message)) => {
                send(DictationEvent::Failed(message));
                return;
            }
        }
    }
    if intake.is_cancelled() {
        return;
    }
    let model = match loaded.as_ref().filter(|loaded| loaded.pack == pack) {
        Some(loaded) => loaded.model.clone(),
        None => {
            // The other model leaves memory first.
            *loaded = None;
            send(DictationEvent::Preparing(Preparing::Loading));
            match Model::load(&pack, &Options::default()) {
                Ok(model) => {
                    let model = Arc::new(model);
                    *loaded = Some(Loaded {
                        pack,
                        model: model.clone(),
                    });
                    model
                }
                Err(error) => {
                    send(DictationEvent::Failed(format!(
                        "Couldn't load the speech model ({error}). Delete {} to download it again.",
                        job.model.dir(root).display()
                    )));
                    return;
                }
            }
        }
    };
    if intake.is_cancelled() {
        return;
    }
    send(DictationEvent::Listening);
    let base = cleaned(&job.language, job.cleanup, job.symbols, tagger.clone());
    listen(
        &job.audio,
        &intake,
        model,
        job.session_words,
        base,
        &mut send,
    );
}

/// Tells `send` the steps of making a model ready, a download's once each
/// megabyte.
fn each_megabyte(send: &mut dyn FnMut(DictationEvent)) -> impl FnMut(Preparing) + '_ {
    let mut shown = u64::MAX;
    move |step| {
        if let Preparing::Downloading { done, .. } = step {
            if done / 1_000_000 == shown {
                return;
            }
            shown = done / 1_000_000;
        }
        send(DictationEvent::Preparing(step));
    }
}

/// Full cleanup's tagger, in `slot` once loaded from Arko's folder `root`,
/// or the sentence to show when it can't load.
fn load_tagger(root: &Path, slot: &mut Option<Arc<Tagger>>) -> Result<(), String> {
    if slot.is_some() {
        return Ok(());
    }
    let tagger =
        Tagger::load(&models::tagger_pack(root), &Options::default()).map_err(|error| {
            format!(
                "Couldn't load the cleanup model ({}). Delete {} to download it again.",
                error.to_string().trim_end_matches('.'),
                models::tagger_dir(root).display()
            )
        })?;
    *slot = Some(Arc::new(tagger));
    Ok(())
}

/// Builds the word list for each pass. In English, every level fixes punctuation
/// and capitals. The levels that remove words also join more sentences split by pauses.
fn cleaned(
    language: &str,
    cleanup: Cleanup,
    symbols: Option<Symbols>,
    tagger: Option<Arc<Tagger>>,
) -> SpecialWords {
    let mut list = SpecialWords::new();
    list.set_symbols(symbols);
    match cleanup {
        Cleanup::Off => {}
        Cleanup::Light => list.set_fillers(Fillers::for_language(language)),
        Cleanup::Medium => list.set_disfluencies(Some(Arc::new(Tagger::hand_written()))),
        Cleanup::Full => list.set_disfluencies(tagger),
    }
    list.set_guards(Guards::for_language(language));
    let rules = Punctuation::for_language(language);
    list.set_punctuation(match cleanup {
        Cleanup::Off => rules,
        _ => rules.map(Punctuation::joining_more),
    });
    list
}

/// Gives `base` the workspace's `paths` to snap to, when it writes spoken
/// symbols (paths alone would turn them on), and says whether it did.
fn take_paths(base: &mut SpecialWords, paths: Arc<Paths>) -> bool {
    let takes = base.symbols().is_some();
    if takes {
        base.set_paths(Some(paths));
    }
    takes
}

/// `base` with the words added, best first. Those Telmo refuses are left
/// out.
fn special_words(base: &SpecialWords, words: &[SessionWord]) -> SpecialWords {
    let mut list = base.clone();
    for word in words {
        let _ = if word.code {
            list.add_code_word(&word.text)
        } else {
            list.add(&word.text)
        };
    }
    list
}

/// When to look at the audio next, at the pass that's due, else after
/// [`POLL`], since new audio wakes it anyway.
fn wait_for(next_pass: Option<Instant>, now: Instant) -> Duration {
    match next_pass {
        Some(at) if at > now => (at - now).min(POLL),
        _ => POLL,
    }
}

/// Takes the audio, running passes as Telmo's `Stream` does, until the
/// dictation finishes, fails, or is cancelled. The passes use the list
/// `base`, with the words that come if the settings favour the session's
/// words (`session_words`), and the paths that come if `base` writes
/// spoken symbols.
fn listen(
    audio: &mpsc::Receiver<Message>,
    intake: &Intake,
    model: Arc<Model>,
    session_words: bool,
    mut base: SpecialWords,
    send: &mut dyn FnMut(DictationEvent),
) {
    let mut streamer: Option<Streamer> = None;
    let mut words = base.clone();
    let mut favoured: Vec<SessionWord> = Vec::new();
    let mut shown = Shown::default();
    let mut lag = Lag::default();
    let mut next_pass: Option<Instant> = None;
    let failed = |error: speech::Error| {
        DictationEvent::Failed(format!("Speech recognition failed ({error})."))
    };
    loop {
        let mut finishing = false;
        // Everything waiting is taken before a pass, so passes never fall
        // behind. The backlog's bound keeps that short.
        let mut message = audio.recv_timeout(wait_for(next_pass, Instant::now()));
        loop {
            if intake.is_cancelled() {
                return;
            }
            match message {
                Ok(Message::Audio { samples, rate }) => {
                    intake.queued.fetch_sub(samples.len(), Ordering::SeqCst);
                    let streamer = streamer.get_or_insert_with(|| {
                        let mut streamer = Streamer::new(
                            model.clone(),
                            StreamConfig {
                                input_rate: rate,
                                ..StreamConfig::default()
                            },
                        );
                        streamer.set_special_words(&words);
                        streamer
                    });
                    // (Only voice activity's events, which change no text.)
                    let events = streamer.push(&samples);
                    lag.took(samples.len() as f64 / f64::from(rate.max(1)), &events);
                }
                Ok(Message::Words(given)) if session_words => {
                    favoured = given;
                    words = special_words(&base, &favoured);
                    if let Some(streamer) = &mut streamer {
                        streamer.set_special_words(&words);
                    }
                }
                Ok(Message::Words(_)) => {}
                Ok(Message::Paths(paths)) => {
                    if take_paths(&mut base, paths) {
                        words = special_words(&base, &favoured);
                        if let Some(streamer) = &mut streamer {
                            streamer.set_special_words(&words);
                        }
                    }
                }
                Ok(Message::Overloaded) => return send(DictationEvent::Failed(OVERLOADED.into())),
                Ok(Message::CaptureFailed(why)) => {
                    return send(DictationEvent::Failed(format!(
                        "The microphone stopped ({why})."
                    )));
                }
                Ok(Message::Finish) | Err(RecvTimeoutError::Disconnected) => finishing = true,
                Err(RecvTimeoutError::Timeout) => {}
            }
            match audio.try_recv() {
                Ok(next) => message = Ok(next),
                Err(_) => break,
            }
        }
        if lag.behind() > LAG_SECONDS {
            return send(DictationEvent::Failed(OVERLOADED.into()));
        }
        if finishing {
            if let Some(streamer) = &mut streamer {
                match streamer.finish() {
                    Ok(events) => {
                        if let Some(text) = shown.take(events) {
                            send(text);
                        }
                    }
                    Err(error) => return send(failed(error)),
                }
            }
            return send(DictationEvent::Done);
        }
        let Some(streamer) = &mut streamer else {
            continue;
        };
        if !streamer.in_utterance() {
            next_pass = None;
            continue;
        }
        let now = Instant::now();
        let config = streamer.config().clone();
        let due = *next_pass.get_or_insert(now + config.min_interval);
        if streamer.wants_final() || (now >= due && streamer.has_new_audio()) {
            let start = Instant::now();
            let heard = lag.taken;
            match streamer.pass() {
                Ok(events) => {
                    lag.passed(heard, &events);
                    if let Some(text) = shown.take(events) {
                        send(text);
                    }
                }
                Err(error) => return send(failed(error)),
            }
            let took = start.elapsed();
            next_pass = Some(
                start
                    + config
                        .min_interval
                        .max(took.mul_f64(config.interval_factor)),
            );
        }
    }
}

/// How far recognition lags behind the audio taken, in seconds of audio. It
/// follows the engine's utterances. While one started and hasn't had a pass
/// over all its audio, recognition is behind by the audio taken since the
/// last pass that caught up. A pass catches up when at most the utterance
/// being spoken is left open, since Telmo's passes cover all of it, and an
/// utterance waiting for its final pass keeps recognition behind.
#[derive(Default)]
struct Lag {
    taken: f64,
    /// The audio taken when recognition last caught up.
    caught_up: f64,
    /// The utterances that started and haven't ended.
    open: BTreeSet<u64>,
}

impl Lag {
    /// `seconds` of audio taken, with the engine's events for it.
    fn took(&mut self, seconds: f64, events: &[Event]) {
        self.taken += seconds;
        self.follow(events);
        if self.open.is_empty() {
            self.caught_up = self.taken;
        }
    }

    /// A pass that began when `heard` seconds were taken ended with
    /// `events`.
    fn passed(&mut self, heard: f64, events: &[Event]) {
        self.follow(events);
        if self.open.len() <= 1 {
            self.caught_up = self.caught_up.max(heard);
        }
        if self.open.is_empty() {
            self.caught_up = self.taken;
        }
    }

    fn follow(&mut self, events: &[Event]) {
        for event in events {
            match event {
                Event::SpeechStart { utterance, .. } => {
                    self.open.insert(*utterance);
                }
                Event::UtteranceEnd { utterance, .. } => {
                    self.open.remove(utterance);
                }
                Event::Tentative { .. } | Event::Settled { .. } => {}
            }
        }
    }

    fn behind(&self) -> f64 {
        self.taken - self.caught_up
    }
}

/// The tentative words shown, by utterance, since an utterance's last pass can
/// come after the next one has started.
#[derive(Default)]
struct Shown {
    tentative: BTreeMap<u64, String>,
}

impl Shown {
    /// What a batch of the engine's events changes, as one event.
    fn take(&mut self, events: Vec<Event>) -> Option<DictationEvent> {
        let before = self.tentative();
        let mut settled = String::new();
        for event in events {
            match event {
                Event::Settled { text, .. } => settled.push_str(&text),
                Event::Tentative { utterance, text } => {
                    self.tentative.insert(utterance, text);
                }
                Event::UtteranceEnd { utterance, .. } => {
                    self.tentative.remove(&utterance);
                }
                Event::SpeechStart { .. } => {}
            }
        }
        let tentative = self.tentative();
        (!settled.is_empty() || tentative != before)
            .then_some(DictationEvent::Text { settled, tentative })
    }

    fn tentative(&self) -> String {
        self.tentative.values().map(String::as_str).collect()
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
