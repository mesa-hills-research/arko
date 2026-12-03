//! How a browser gets into the session's web page.
//!
//! The page's link carries a code in its fragment, which browsers don't send
//! to the server. The page trades it once at `POST /api/session` for a
//! session cookie. A code works once and for [`CODE_LIFETIME`], and lives
//! only in this process's memory, so nothing on disk lets anyone in. Each
//! code that's traded or expires gives way to a new one, and showing the
//! links makes a new one too.
//!
//! The cookie waits until the user lets the device in, at the terminal, in
//! the app or on a device let in before ([`Pairing::answer`]). Every front
//! end shows the devices waiting ([`Pairing::requests`]). A waiting cookie
//! gets nothing else, so a link that leaked lets no one in by itself, and
//! after [`WAIT_LIFETIME`] without an answer, the device is turned away.
//!
//! The cookies outlast the codes. Their SHA-256 hashes are kept in the
//! session's [`SESSIONS_FILE`](super::SESSIONS_FILE), so a browser goes on
//! after a restart without a new link, for 12 hours after it last opened the
//! page and 7 days at most.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

use super::protocol::DeviceRequest;

/// How long a link's code works, unless it's traded first.
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long a device that traded a code waits for the user's answer.
pub const WAIT_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// A code's random bytes, 192 bits.
const CODE_BYTES: usize = 24;
/// Session cookies kept. The ones opened first end first.
pub(crate) const MAX_SESSIONS: usize = 64;
/// How long a session cookie lets the page in after the page last opened or
/// reconnected, which renews it. A phone whose browser closed the page goes
/// on without a new link.
pub(crate) const SESSION_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// How long a session lasts at most after its code was traded, however often
/// it is renewed.
pub(crate) const SESSION_CAP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How far past now a session's times may be, in seconds. Further, the clock
/// was set back since they were written, and the session ends rather than
/// lasting longer.
///
/// The times are the wall clock's, so that sessions outlast a restart. That
/// can't tell a clock set back by less than this, or set back and forward
/// again while no page ran, from time that passed.
const CLOCK_SKEW: u64 = 5 * 60;
/// How old a session's renewal in the file may grow before a renewal writes
/// it again, in seconds. Until then, the renewal is kept in memory only, and
/// a restart may end the session this much earlier.
pub(crate) const SAVE_RENEWAL_AFTER: u64 = 5 * 60;
/// The largest sessions file read. A larger one keeps no sessions.
pub(crate) const MAX_SESSIONS_FILE: u64 = 256 * 1024;
/// The sessions file's format. Files of other formats are deleted, so the
/// sessions opened with a key kept on disk, as older versions did, end.
pub(crate) const FILE_VERSION: u32 = 2;
/// The file in which older versions kept the session's key in plain text.
pub(crate) const OLD_KEY_FILE: &str = "remote.key";

/// A session the page was let in with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PageSession {
    /// The cookie's SHA-256, never the cookie itself.
    pub(crate) hash: String,
    /// When its code was traded for it, in seconds since 1970.
    pub(crate) opened: u64,
    /// When it was last renewed.
    pub(crate) renewed: u64,
    /// When it was last renewed in the file.
    #[serde(skip)]
    pub(crate) saved: u64,
}

impl PageSession {
    pub(crate) fn new(hash: String, now: u64) -> Self {
        Self {
            hash,
            opened: now,
            renewed: now,
            saved: now,
        }
    }

    fn alive(&self, now: u64) -> bool {
        self.opened <= self.renewed
            && self.renewed <= now.saturating_add(CLOCK_SKEW)
            && now.saturating_sub(self.renewed) < SESSION_LIFETIME.as_secs()
            && now.saturating_sub(self.opened) < SESSION_CAP.as_secs()
    }

    /// Whether its hash looks like a SHA-256 in hex.
    fn valid(&self) -> bool {
        self.hash.len() == 64
            && self
                .hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    /// The cookie's age limit from `now`, meaning the lifetime, or less near
    /// the cap.
    fn max_age(&self, now: u64) -> u64 {
        let left = SESSION_CAP
            .as_secs()
            .saturating_sub(now.saturating_sub(self.opened));
        SESSION_LIFETIME.as_secs().min(left)
    }
}

/// What the sessions file holds.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct SessionsFile {
    #[serde(default)]
    pub(crate) version: u32,
    pub(crate) sessions: Vec<PageSession>,
}

/// `text`'s SHA-256, in hex.
pub(crate) fn digest(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Now, in seconds since 1970. A clock before 1970 reads as 0, at which every
/// session kept is in the future, so it ends.
pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Whether the two texts are equal, in a time that doesn't depend on where
/// they differ.
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What reading the sessions file at `path` came to.
enum Read {
    /// The sessions still alive at the time asked, oldest first.
    Sessions(VecDeque<PageSession>),
    /// No file, or one that can't be read.
    Nothing,
    /// A file of another format, such as an older version's.
    Other,
}

/// The sessions kept in `path` that are still alive at `now`, oldest first.
/// Of more than [`MAX_SESSIONS`], those opened last are kept.
fn read_sessions(path: &Path, now: u64) -> Read {
    use std::io::Read as _;
    let mut text = String::new();
    let read = std::fs::File::open(path)
        .and_then(|file| file.take(MAX_SESSIONS_FILE + 1).read_to_string(&mut text));
    if read.is_err() || text.len() as u64 > MAX_SESSIONS_FILE {
        return Read::Nothing;
    }
    let mut sessions: Vec<PageSession> = match serde_json::from_str::<SessionsFile>(&text) {
        Ok(file) if file.version == FILE_VERSION => file
            .sessions
            .into_iter()
            .filter(|session| session.valid() && session.alive(now))
            .collect(),
        _ => return Read::Other,
    };
    sessions.sort_by_key(|session| session.opened);
    let extra = sessions.len().saturating_sub(MAX_SESSIONS);
    Read::Sessions(
        sessions
            .drain(extra..)
            .map(|session| PageSession {
                saved: session.renewed,
                ..session
            })
            .collect(),
    )
}

/// The sessions kept in `path` that are still alive at `now`, as a new
/// [`Pairing`] on it would load them.
#[cfg(test)]
pub(crate) fn kept_sessions(path: &Path, now: u64) -> VecDeque<PageSession> {
    match read_sessions(path, now) {
        Read::Sessions(sessions) => sessions,
        _ => VecDeque::new(),
    }
}

/// The link's code, while one is out.
struct Code {
    text: String,
    made: Instant,
}

impl Code {
    fn new(now: Instant) -> Self {
        Self {
            text: super::random_token(CODE_BYTES),
            made: now,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.made) >= CODE_LIFETIME
    }
}

struct Kept {
    /// Oldest first.
    sessions: VecDeque<PageSession>,
    /// Where they are kept, if anywhere.
    file: Option<PathBuf>,
}

/// A device waiting for the user's answer.
struct Asking {
    request: DeviceRequest,
    /// Its cookie's SHA-256.
    hash: String,
    since: Instant,
}

impl Asking {
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= WAIT_LIFETIME
    }
}

/// The devices waiting, oldest first.
#[derive(Default)]
struct Asked {
    list: Vec<Asking>,
    /// The last request's number.
    last: u64,
}

impl Asked {
    /// Forgets the requests no one answered in time.
    fn prune(&mut self, now: Instant) {
        self.list.retain(|asking| !asking.expired(now));
    }
}

/// Where a cookie stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Let in.
    In,
    /// Its device waits for the user's answer.
    Waiting,
    /// Neither, as a cookie that was turned away, ended or never was.
    Out,
}

/// The session's link code and the page's sessions, which every server of
/// the session's page shares (the old and the new one, while the page moves
/// to another port).
///
/// Its locks are never held together.
pub struct Pairing {
    /// The link's code.
    code: Mutex<Option<Code>>,
    /// The devices waiting for the user.
    asked: Mutex<Asked>,
    /// The sessions let in.
    kept: Mutex<Kept>,
    /// Where a device let in is told, for every client and the transcript.
    feed: Option<super::Feed>,
    /// Counts the changes the status shows (a code traded or made, a device
    /// waiting or answered).
    changed: watch::Sender<u64>,
    /// How many times the file was written.
    #[cfg(test)]
    writes: std::sync::atomic::AtomicUsize,
    /// The one code of a test that drives browsers ([`Self::for_browsers`]).
    #[cfg(test)]
    fixed: Option<String>,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pairing").finish_non_exhaustive()
    }
}

impl Default for Pairing {
    /// A pairing whose sessions are kept nowhere.
    fn default() -> Self {
        Self::with_sessions(VecDeque::new(), None)
    }
}

impl Pairing {
    fn with_sessions(sessions: VecDeque<PageSession>, file: Option<PathBuf>) -> Self {
        Self {
            code: Mutex::new(None),
            asked: Mutex::default(),
            kept: Mutex::new(Kept { sessions, file }),
            feed: None,
            changed: watch::Sender::new(0),
            #[cfg(test)]
            writes: Default::default(),
            #[cfg(test)]
            fixed: None,
        }
    }

    /// A pairing for a test that drives browsers, whose code is always
    /// `code`, for any number of trades.
    #[cfg(test)]
    pub(crate) fn for_browsers(code: &str) -> Self {
        Self {
            fixed: Some(code.to_string()),
            ..Self::default()
        }
    }

    /// The pairing of the session whose folder is `dir`, with the sessions
    /// kept in its [`SESSIONS_FILE`](super::SESSIONS_FILE). The key an older
    /// version kept in the folder is deleted, and so is a sessions file of an
    /// older format, so the cookies traded for that key end.
    pub fn open(dir: &Path) -> Self {
        let old_key = dir.join(OLD_KEY_FILE);
        if std::fs::symlink_metadata(&old_key).is_ok()
            && let Err(error) = std::fs::remove_file(&old_key)
        {
            log::warn!(
                "could not delete the web page's old key in {} ({error})",
                old_key.display()
            );
        }
        let file = dir.join(super::SESSIONS_FILE);
        let sessions = match read_sessions(&file, now_secs()) {
            Read::Sessions(sessions) => sessions,
            Read::Nothing => VecDeque::new(),
            Read::Other => {
                if let Err(error) = std::fs::remove_file(&file) {
                    log::warn!(
                        "could not delete the web page's old sessions in {} ({error})",
                        file.display()
                    );
                }
                VecDeque::new()
            }
        };
        Self::with_sessions(sessions, Some(file))
    }

    /// The same pairing, telling `feed` of each device let in.
    pub fn with_feed(mut self, feed: super::Feed) -> Self {
        self.feed = Some(feed);
        self
    }

    /// The link's code now. One that was traded or expired gives way to a
    /// new one.
    pub fn code(&self) -> String {
        self.code_at(Instant::now())
    }

    pub(crate) fn code_at(&self, now: Instant) -> String {
        #[cfg(test)]
        if let Some(fixed) = &self.fixed {
            return fixed.clone();
        }
        let mut code = lock(&self.code);
        match code.as_ref() {
            Some(current) if !current.expired(now) => current.text.clone(),
            _ => code.insert(Code::new(now)).text.clone(),
        }
    }

    /// Makes a new code for the link, in place of the one out, as showing
    /// the links does, so the link shown works for its whole lifetime.
    pub fn new_code(&self) -> String {
        let text = lock(&self.code)
            .insert(Code::new(Instant::now()))
            .text
            .clone();
        self.ring();
        text
    }

    /// Ends the link's code and turns away the devices waiting, as when the
    /// page stops.
    pub fn end_code(&self) {
        lock(&self.code).take();
        lock(&self.asked).list.clear();
        self.ring();
    }

    /// When the status changes next with no one asking, as the code out
    /// expires or a device's wait does.
    pub fn next_expiry(&self) -> Option<Instant> {
        let code = lock(&self.code)
            .as_ref()
            .map(|code| code.made + CODE_LIFETIME);
        let wait = lock(&self.asked)
            .list
            .iter()
            .map(|asking| asking.since + WAIT_LIFETIME)
            .min();
        code.into_iter().chain(wait).min()
    }

    /// Takes `text` as the link's code, if it is the one out and hasn't
    /// expired at `now`. It works only once.
    pub(crate) fn trade(&self, text: &str, now: Instant) -> bool {
        #[cfg(test)]
        if let Some(fixed) = &self.fixed {
            return same(fixed, text);
        }
        let traded = {
            let mut code = lock(&self.code);
            let good = code
                .as_ref()
                .is_some_and(|code| !code.expired(now) && same(&code.text, text));
            if good {
                code.take();
            }
            good
        };
        if traded {
            self.ring();
        }
        traded
    }

    /// Changes as the code and the devices waiting change, for a status
    /// that shows them.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Has the device whose cookie's hash is `hash`, which traded the code
    /// just now, wait for the user, and says where it stands. `agent` is its
    /// User-Agent header and `ip` its address.
    pub(crate) fn admit(&self, hash: String, agent: &str, ip: IpAddr, now: Instant) -> Standing {
        // (A test's browsers go straight in.)
        #[cfg(test)]
        if self.fixed.is_some() {
            self.add(hash, now_secs());
            return Standing::In;
        }
        {
            let mut asked = lock(&self.asked);
            asked.prune(now);
            asked.last += 1;
            let request = DeviceRequest {
                id: asked.last,
                device: device_name(agent),
                from: place(ip),
            };
            asked.list.push(Asking {
                request,
                hash,
                since: now,
            });
        }
        self.ring();
        Standing::Waiting
    }

    /// The devices waiting for the user, oldest first.
    pub fn requests(&self) -> Vec<DeviceRequest> {
        self.requests_at(Instant::now())
    }

    fn requests_at(&self, now: Instant) -> Vec<DeviceRequest> {
        let mut asked = lock(&self.asked);
        asked.prune(now);
        asked
            .list
            .iter()
            .map(|asking| asking.request.clone())
            .collect()
    }

    /// Lets in the device of request `id` when `allow`, else turns it away.
    /// Returns the request, or `None` when no device waits by that number
    /// (it was answered, or waited too long). Who answers is the user, at the
    /// terminal, in the app or on a device let in before, never the device
    /// itself.
    pub fn answer(&self, id: u64, allow: bool) -> Option<DeviceRequest> {
        self.answer_at(id, allow, Instant::now())
    }

    fn answer_at(&self, id: u64, allow: bool, now: Instant) -> Option<DeviceRequest> {
        let asking = {
            let mut asked = lock(&self.asked);
            asked.prune(now);
            let index = asked
                .list
                .iter()
                .position(|asking| asking.request.id == id)?;
            asked.list.remove(index)
        };
        if allow {
            self.add(asking.hash, now_secs());
            if let Some(feed) = &self.feed {
                let text = format!("{} can open the web page.", asking.request.named());
                feed.notice(super::Level::Info, &text);
            }
        }
        self.ring();
        Some(asking.request)
    }

    /// Where the cookie whose hash is `hash` stands at `now`. Ended
    /// sessions are forgotten.
    pub(crate) fn standing(&self, hash: &str, now: u64) -> Standing {
        self.standing_at(hash, now, Instant::now())
    }

    fn standing_at(&self, hash: &str, now: u64, instant: Instant) -> Standing {
        if self.has(hash, now) {
            return Standing::In;
        }
        let mut asked = lock(&self.asked);
        asked.prune(instant);
        if asked.list.iter().any(|asking| same(&asking.hash, hash)) {
            Standing::Waiting
        } else {
            Standing::Out
        }
    }

    fn ring(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    /// Whether the session with the cookie hash `hash` is alive at `now`.
    /// Ended sessions are forgotten.
    pub(crate) fn has(&self, hash: &str, now: u64) -> bool {
        let mut kept = lock(&self.kept);
        self.prune(&mut kept, now);
        kept.sessions
            .iter()
            .any(|session| same(&session.hash, hash))
    }

    /// Whether the session with the cookie hash `hash` is alive at `now`,
    /// forgetting none.
    pub(crate) fn is_alive(&self, hash: &str, now: u64) -> bool {
        lock(&self.kept)
            .sessions
            .iter()
            .any(|session| same(&session.hash, hash) && session.alive(now))
    }

    /// Renews the session with the cookie hash `hash` at `now`, if it is
    /// alive, and returns the cookie's age limit. The file has the renewal
    /// once the one it holds is [`SAVE_RENEWAL_AFTER`] old.
    pub(crate) fn renew(&self, hash: &str, now: u64) -> Option<u64> {
        let mut kept = lock(&self.kept);
        self.prune(&mut kept, now);
        let session = kept
            .sessions
            .iter_mut()
            .find(|session| same(&session.hash, hash))?;
        session.renewed = session.renewed.max(now);
        let max_age = session.max_age(now);
        if session.renewed.saturating_sub(session.saved) >= SAVE_RENEWAL_AFTER {
            self.save(&mut kept);
        }
        Some(max_age)
    }

    /// Adds a session with the cookie hash `hash`, opened at `now`. Ended
    /// sessions are forgotten first, then the ones opened first while there
    /// are too many.
    pub(crate) fn add(&self, hash: String, now: u64) {
        let mut kept = lock(&self.kept);
        kept.sessions.retain(|session| session.alive(now));
        while kept.sessions.len() >= MAX_SESSIONS {
            let first = (0..kept.sessions.len()).min_by_key(|&index| kept.sessions[index].opened);
            kept.sessions.remove(first.unwrap_or_default());
        }
        kept.sessions.push_back(PageSession::new(hash, now));
        self.save(&mut kept);
    }

    /// Ends every session, the link's code and the devices' waits, and
    /// deletes the file the sessions are kept in. When it can't be deleted, it is emptied, and
    /// when that fails too, the error says what to delete.
    pub fn forget(&self) -> Result<(), String> {
        self.end_code();
        let path = {
            let mut kept = lock(&self.kept);
            kept.sessions.clear();
            kept.file.clone()
        };
        let Some(path) = path else {
            return Ok(());
        };
        let error = match std::fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => error,
        };
        let empty = serde_json::to_string(&SessionsFile {
            version: FILE_VERSION,
            sessions: Vec::new(),
        })
        .unwrap_or_default();
        if super::write_private_replacing(&path, &empty).is_ok() {
            return Ok(());
        }
        Err(format!(
            "Couldn't end the web page's saved sessions ({error}). Delete {} to end them.",
            path.display()
        ))
    }

    /// Forgets the sessions ended at `now`, in the file too.
    fn prune(&self, kept: &mut Kept, now: u64) {
        let before = kept.sessions.len();
        kept.sessions.retain(|session| session.alive(now));
        if kept.sessions.len() != before {
            self.save(kept);
        }
    }

    /// Writes the sessions to their file, readable by the user only.
    fn save(&self, kept: &mut Kept) {
        let Some(path) = &kept.file else {
            return;
        };
        #[cfg(test)]
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = SessionsFile {
            version: FILE_VERSION,
            sessions: kept.sessions.iter().cloned().collect(),
        };
        let written = serde_json::to_string(&file)
            .map_err(std::io::Error::other)
            .and_then(|text| super::write_private_replacing(path, &text));
        match written {
            Ok(()) => {
                for session in &mut kept.sessions {
                    session.saved = session.renewed;
                }
            }
            Err(error) => log::warn!(
                "could not keep the web page's sessions in {} ({error})",
                path.display()
            ),
        }
    }

    /// The sessions let in, oldest first.
    #[cfg(test)]
    pub(crate) fn sessions(&self) -> Vec<PageSession> {
        lock(&self.kept).sessions.iter().cloned().collect()
    }

    /// Changes the session with the cookie hash `hash`.
    #[cfg(test)]
    pub(crate) fn change(&self, hash: &str, edit: impl FnOnce(&mut PageSession)) {
        let mut kept = lock(&self.kept);
        edit(
            kept.sessions
                .iter_mut()
                .find(|session| session.hash == hash)
                .unwrap(),
        );
    }

    /// How many times the sessions file was written.
    #[cfg(test)]
    pub(crate) fn writes(&self) -> usize {
        self.writes.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// What a device's User-Agent header says it is, in words of Arko's own
/// ("Safari on iPhone", "curl"), so no text a client chose reaches a screen
/// but a program's plain name.
pub(crate) fn device_name(agent: &str) -> String {
    let has = |word: &str| agent.contains(word);
    let system = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("CrOS", "ChromeOS"),
        ("Macintosh", "Mac"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ]
    .into_iter()
    .find(|(word, _)| has(word))
    .map(|(_, name)| name);
    // In this order, since each names the ones after it too.
    let browser = if has("Firefox/") || has("FxiOS/") {
        Some("Firefox")
    } else if has("Edg/") || has("EdgA/") || has("EdgiOS/") {
        Some("Edge")
    } else if has("OPR/") || has("OPT/") {
        Some("Opera")
    } else if has("SamsungBrowser/") {
        Some("Samsung Internet")
    } else if has("Chrome/") || has("CriOS/") {
        Some("Chrome")
    } else if has("Safari/") {
        Some("Safari")
    } else {
        None
    };
    match (browser, system) {
        (Some(browser), Some(system)) => format!("{browser} on {system}"),
        (Some(browser), None) => browser.to_string(),
        (None, Some(system)) => format!("A browser on {system}"),
        (None, None) => {
            // A program's name, as "curl/8.5.0" starts.
            let name: String = agent
                .split(['/', ' '])
                .next()
                .unwrap_or_default()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .take(24)
                .collect();
            if name.is_empty() {
                "A program".to_string()
            } else {
                name
            }
        }
    }
}

/// Where a request came from, as the user is told it: its address, or
/// "this computer" for a loopback one (a browser here, an SSH tunnel's or a
/// proxy's).
fn place(ip: IpAddr) -> String {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        ip => ip,
    };
    if ip.is_loopback() {
        "this computer".to_string()
    } else {
        ip.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code works once, until it expires, and the next takes its place.
    #[test]
    fn a_code_works_once_and_for_ten_minutes() {
        let pairing = Pairing::default();
        let start = Instant::now();
        let code = pairing.code_at(start);
        assert!(code.len() >= 32, "{code}");
        assert_eq!(pairing.code_at(start), code, "it stays until used");
        assert!(!pairing.trade("not-the-code", start));
        assert!(pairing.trade(&code, start + Duration::from_secs(60)));
        assert!(!pairing.trade(&code, start + Duration::from_secs(61)));
        let next = pairing.code_at(start + Duration::from_secs(61));
        assert_ne!(next, code);
        let late = start + Duration::from_secs(61) + CODE_LIFETIME;
        assert!(!pairing.trade(&next, late), "expired");
        let after = pairing.code_at(late);
        assert_ne!(after, next);
        assert!(pairing.trade(&after, late));
        // A new code ends the one out.
        let out = pairing.code();
        let fresh = pairing.new_code();
        assert_ne!(fresh, out);
        assert!(!pairing.trade(&out, Instant::now()));
        // So does the page stopping.
        let out = pairing.code();
        pairing.end_code();
        assert!(!pairing.trade(&out, Instant::now()));
    }

    /// A device that traded the code waits until the user lets it in or
    /// turns it away, and for 10 minutes at most. Each change rings the
    /// status, and a device let in is told in the transcript.
    #[test]
    fn a_device_waits_for_the_users_answer() {
        let feed = super::super::Feed::new("main");
        let pairing = Pairing::default().with_feed(feed.clone());
        let mut changes = pairing.changes();
        let now = Instant::now();
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 19_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.1 Mobile/15E148 Safari/604.1";
        let lan: IpAddr = "192.168.1.23".parse().unwrap();
        let standing = pairing.admit(digest("phone"), iphone, lan, now);
        assert_eq!(standing, Standing::Waiting);
        assert!(changes.has_changed().unwrap());
        assert_eq!(
            pairing.standing(&digest("phone"), now_secs()),
            Standing::Waiting
        );
        assert!(
            !pairing.has(&digest("phone"), now_secs()),
            "it isn't in yet"
        );
        let asked = pairing.requests();
        assert_eq!(
            asked,
            [DeviceRequest {
                id: 1,
                device: "Safari on iPhone".into(),
                from: "192.168.1.23".into(),
            }]
        );
        assert_eq!(
            asked[0].asks(),
            "Safari on iPhone (192.168.1.23) asks to open the web page"
        );
        pairing.admit(
            digest("script"),
            "curl/8.5.0",
            "127.0.0.1".parse().unwrap(),
            now,
        );
        assert_eq!(pairing.requests()[1].named(), "curl (this computer)");

        changes.mark_unchanged();
        assert_eq!(pairing.answer(1, true).unwrap().id, 1);
        assert!(changes.has_changed().unwrap());
        assert_eq!(pairing.standing(&digest("phone"), now_secs()), Standing::In);
        assert_eq!(pairing.answer(1, true), None, "answered once");
        assert_eq!(pairing.answer(2, false).unwrap().id, 2);
        assert_eq!(
            pairing.standing(&digest("script"), now_secs()),
            Standing::Out
        );
        assert!(pairing.requests().is_empty());
        let told: Vec<String> = feed
            .subscribe()
            .0
            .items
            .into_iter()
            .map(|item| item.text)
            .collect();
        assert_eq!(
            told,
            ["Safari on iPhone (192.168.1.23) can open the web page."]
        );

        // Unanswered, a device is turned away after 10 minutes.
        pairing.admit(digest("late"), iphone, lan, now);
        let late = now + WAIT_LIFETIME;
        let just = late - Duration::from_secs(1);
        assert_eq!(
            pairing.standing_at(&digest("late"), now_secs(), just),
            Standing::Waiting
        );
        assert_eq!(
            pairing.standing_at(&digest("late"), now_secs(), late),
            Standing::Out
        );
        assert!(pairing.requests_at(late).is_empty());
        assert_eq!(pairing.answer_at(3, true, late), None);

        // The page stopping turns the devices waiting away, and so does
        // ending its sessions.
        for end in [Pairing::end_code as fn(&Pairing), |pairing| {
            pairing.forget().unwrap()
        }] {
            pairing.admit(digest("waiting"), iphone, lan, Instant::now());
            end(&pairing);
            assert_eq!(
                pairing.standing(&digest("waiting"), now_secs()),
                Standing::Out
            );
            assert!(pairing.requests().is_empty());
        }
    }

    /// When the status changes next with no one asking.
    #[test]
    fn the_status_changes_as_the_code_or_a_wait_expires() {
        let pairing = Pairing::default();
        assert_eq!(pairing.next_expiry(), None);
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        pairing.code_at(later);
        assert_eq!(pairing.next_expiry(), Some(later + CODE_LIFETIME));
        pairing.admit(digest("phone"), "", "10.0.0.2".parse().unwrap(), start);
        assert_eq!(pairing.next_expiry(), Some(start + WAIT_LIFETIME));
    }

    /// A device is named by its browser and system, a program by its plain
    /// name, and an address on this computer as such.
    #[test]
    fn devices_are_named_in_arkos_words() {
        for (agent, name) in [
            (
                "Mozilla/5.0 (Linux; Android 16; Pixel 10) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Mobile Safari/537.36",
                "Chrome on Android",
            ),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 19_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/151.0 Mobile/15E148 Safari/604.1",
                "Chrome on iPhone",
            ),
            (
                "Mozilla/5.0 (X11; Linux x86_64; rv:150.0) Gecko/20100101 Firefox/150.0",
                "Firefox on Linux",
            ),
            (
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.1 Safari/605.1.15",
                "Safari on Mac",
            ),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36 Edg/151.0.0.0",
                "Edge on Windows",
            ),
            ("python-requests/2.32.3", "python-requests"),
            ("\u{1b}[31mEvil\u{7}/1.0", "31mEvil"),
            ("", "A program"),
        ] {
            assert_eq!(device_name(agent), name, "{agent}");
        }
        assert_eq!(place("127.0.0.1".parse().unwrap()), "this computer");
        assert_eq!(place("::1".parse().unwrap()), "this computer");
        assert_eq!(place("::ffff:127.0.0.1".parse().unwrap()), "this computer");
        assert_eq!(place("::ffff:192.168.1.9".parse().unwrap()), "192.168.1.9");
        assert_eq!(place("100.101.2.3".parse().unwrap()), "100.101.2.3");
    }

    /// Each code traded or made rings the status.
    #[test]
    fn codes_ring_the_status() {
        let pairing = Pairing::default();
        let mut changes = pairing.changes();
        let code = pairing.code();
        assert!(!changes.has_changed().unwrap());
        assert!(pairing.trade(&code, Instant::now()));
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        pairing.new_code();
        assert!(changes.has_changed().unwrap());
    }

    /// Opening a session's folder deletes the key an older version kept in
    /// plain text, and a sessions file of the older format, whose cookies
    /// were traded for that key.
    #[test]
    fn an_older_versions_key_and_sessions_are_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join(OLD_KEY_FILE);
        std::fs::write(&key, "Kq3xv9TnWb2LmzR8cYd5HsQw\n").unwrap();
        let file = temp.path().join(super::super::SESSIONS_FILE);
        let now = now_secs();
        let old = serde_json::json!({
            "key": digest("Kq3xv9TnWb2LmzR8cYd5HsQw"),
            "sessions": [{"hash": digest("cookie"), "opened": now, "renewed": now}],
        });
        std::fs::write(&file, old.to_string()).unwrap();
        let pairing = Pairing::open(temp.path());
        assert!(!key.exists());
        assert!(!file.exists());
        assert!(!pairing.has(&digest("cookie"), now));

        // A file of this format is kept, with its live sessions.
        pairing.add(digest("cookie"), now);
        let again = Pairing::open(temp.path());
        assert!(again.has(&digest("cookie"), now));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("\"cookie\""), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// Forgetting ends the sessions and the code, and deletes their file.
    /// When it can't be deleted or replaced, the error says what to delete.
    #[test]
    fn forgetting_ends_the_sessions_and_the_code() {
        let temp = tempfile::tempdir().unwrap();
        let pairing = Pairing::open(temp.path());
        let now = now_secs();
        pairing.add(digest("cookie"), now);
        let code = pairing.code();
        let file = temp.path().join(super::super::SESSIONS_FILE);
        assert!(file.exists());
        assert_eq!(pairing.forget(), Ok(()));
        assert!(!file.exists());
        assert!(!pairing.has(&digest("cookie"), now));
        assert!(!pairing.trade(&code, Instant::now()));
        assert_eq!(pairing.forget(), Ok(()), "none were kept");

        // Sessions added after are kept again.
        pairing.add(digest("later"), now);
        assert!(Pairing::open(temp.path()).has(&digest("later"), now));

        // A folder in the file's place can be neither.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        std::fs::write(file.join("inside"), "").unwrap();
        let error = pairing.forget().unwrap_err();
        assert!(
            error.starts_with("Couldn't end the web page's saved sessions (")
                && error.ends_with(&format!("Delete {} to end them.", file.display())),
            "{error}"
        );
        let names: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "no file is left behind: {names:?}");
    }
}
