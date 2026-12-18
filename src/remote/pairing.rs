//! How a browser gets into the session's web page.
//!
//! The page's link carries a code in its fragment, which browsers don't send
//! to the server. The page trades it once at `POST /api/session` for a
//! session cookie. A code works once and for [`CODE_LIFETIME`], and lives
//! only in this process's memory. Each code that's traded or expires gives
//! way to a new one, and showing the links makes a new one too.
//!
//! The cookie waits until the user lets the device in, at the terminal, in
//! the app, or on a device let in before ([`Pairing::answer`]). Every front
//! end shows the devices waiting ([`Pairing::requests`]). A waiting cookie
//! gets nothing else, so a link that leaked lets no one in by itself, and
//! after [`WAIT_LIFETIME`] without an answer, the device is turned away.
//!
//! The cookies let in outlast the codes, for 12 hours after the page last
//! opened and 7 days at most, but not Arko. Nothing of them is written to
//! disk, where any program running as the user could add one, so after Arko
//! starts again each device opens a new link and is let in again.

use std::collections::VecDeque;
#[cfg(any(test, feature = "remote"))]
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(any(test, feature = "remote"))]
use subtle::ConstantTimeEq;
use tokio::sync::watch;

use super::protocol::DeviceRequest;

/// How long a link's code works, unless it's traded first.
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long a device that traded a code waits for the user's answer.
pub const WAIT_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// A code's random bytes, 192 bits.
const CODE_BYTES: usize = 24;
/// Session cookies let in at once. The ones opened first end first.
pub(crate) const MAX_SESSIONS: usize = 64;
/// How long a session cookie lets the page in after the page last opened or
/// reconnected, which renews it. A phone whose browser closed the page goes
/// on without a new link.
pub(crate) const SESSION_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// How long a session lasts at most after its device was let in, however
/// often it is renewed.
pub(crate) const SESSION_CAP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How far past now a session's renewal may be, in seconds. Further, the
/// clock was set back since, and the session ends rather than lasting
/// longer.
const CLOCK_SKEW: u64 = 5 * 60;
/// The files in which older versions kept the session's key in plain text,
/// and the hashes of the cookies traded for it.
const OLD_FILES: [&str; 2] = ["remote.key", "remote-sessions.json"];

/// A session the page was let in with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageSession {
    /// The cookie's SHA-256, never the cookie itself.
    pub(crate) hash: String,
    /// When its device was let in, in seconds since 1970.
    pub(crate) opened: u64,
    /// When it was last renewed.
    pub(crate) renewed: u64,
}

impl PageSession {
    pub(crate) fn new(hash: String, now: u64) -> Self {
        Self {
            hash,
            opened: now,
            renewed: now,
        }
    }

    fn alive(&self, now: u64) -> bool {
        self.opened <= self.renewed
            && self.renewed <= now.saturating_add(CLOCK_SKEW)
            && now.saturating_sub(self.renewed) < SESSION_LIFETIME.as_secs()
            && now.saturating_sub(self.opened) < SESSION_CAP.as_secs()
    }

    /// The cookie's age limit from `now`, meaning the lifetime, or less near
    /// the cap.
    #[cfg(any(test, feature = "remote"))]
    fn max_age(&self, now: u64) -> u64 {
        let left = SESSION_CAP
            .as_secs()
            .saturating_sub(now.saturating_sub(self.opened));
        SESSION_LIFETIME.as_secs().min(left)
    }
}

/// `text`'s SHA-256, in hex.
#[cfg(any(test, feature = "remote"))]
pub(crate) fn digest(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Now, in seconds since 1970. A clock before 1970 reads as 0.
pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Whether the two texts are equal, in a time that doesn't depend on where
/// they differ.
#[cfg(any(test, feature = "remote"))]
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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

/// Where a cookie stands.
#[cfg(any(test, feature = "remote"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Let in.
    In,
    /// Its device waits for the user's answer.
    Waiting,
    /// Neither, as a cookie that was turned away, ended, or never was.
    Out,
}

/// The link's code, the devices waiting, and the sessions let in, which move
/// from one to the next together, under one lock.
#[derive(Default)]
struct State {
    code: Option<Code>,
    /// The devices waiting, oldest first.
    asked: Vec<Asking>,
    /// The last request's number.
    #[cfg(any(test, feature = "remote"))]
    last: u64,
    /// The sessions let in, oldest first.
    sessions: VecDeque<PageSession>,
}

impl State {
    /// Forgets the waits that ran out at `now`, and the sessions ended at
    /// `secs`.
    #[cfg(any(test, feature = "remote"))]
    fn prune(&mut self, now: Instant, secs: u64) {
        self.asked.retain(|asking| !asking.expired(now));
        self.sessions.retain(|session| session.alive(secs));
    }

    /// Lets in the session with the cookie hash `hash` at `now`. Ended
    /// sessions are forgotten first, then the ones opened first while there
    /// are too many.
    fn add(&mut self, hash: String, now: u64) {
        self.sessions.retain(|session| session.alive(now));
        while self.sessions.len() >= MAX_SESSIONS {
            let first = (0..self.sessions.len()).min_by_key(|&index| self.sessions[index].opened);
            self.sessions.remove(first.unwrap_or_default());
        }
        self.sessions.push_back(PageSession::new(hash, now));
    }
}

/// The session's link code, the devices waiting, and the page's sessions,
/// which every server of the session's page shares (the old and the new
/// one, while the page moves to another port).
pub struct Pairing {
    state: Mutex<State>,
    /// Where a device let in is told, for every client and the transcript.
    feed: Option<super::Feed>,
    /// Counts the changes the status shows (a code traded or made, a device
    /// waiting or answered).
    changed: watch::Sender<u64>,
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
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            feed: None,
            changed: watch::Sender::new(0),
            #[cfg(test)]
            fixed: None,
        }
    }
}

impl Pairing {
    /// A pairing for a test that drives browsers, whose code is always
    /// `code`, for any number of trades, and whose devices go straight in.
    #[cfg(test)]
    pub(crate) fn for_browsers(code: &str) -> Self {
        Self {
            fixed: Some(code.to_string()),
            ..Self::default()
        }
    }

    /// The pairing of the session whose folder is `dir`. The key an older
    /// version kept there in plain text is deleted, and so are the hashes of
    /// the cookies traded for it, which end.
    pub fn open(dir: &Path) -> Self {
        for name in OLD_FILES {
            let old = dir.join(name);
            if std::fs::symlink_metadata(&old).is_ok()
                && let Err(error) = std::fs::remove_file(&old)
            {
                log::warn!(
                    "could not delete the web page's old {} ({error})",
                    old.display()
                );
            }
        }
        Self::default()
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
        let mut state = lock(&self.state);
        match state.code.as_ref() {
            Some(current) if !current.expired(now) => current.text.clone(),
            _ => state.code.insert(Code::new(now)).text.clone(),
        }
    }

    /// Makes a new code for the link, in place of the one out, as showing
    /// the links does, so the link shown works for its whole lifetime.
    pub fn new_code(&self) -> String {
        let text = {
            let mut state = lock(&self.state);
            state.code.insert(Code::new(Instant::now())).text.clone()
        };
        self.ring();
        text
    }

    /// Ends the link's code and turns away the devices waiting, as when the
    /// page stops.
    pub fn end_code(&self) {
        {
            let mut state = lock(&self.state);
            state.code = None;
            state.asked.clear();
        }
        self.ring();
    }

    /// When the status changes next with no one asking, as the code out
    /// expires or a device's wait does.
    pub fn next_expiry(&self) -> Option<Instant> {
        let state = lock(&self.state);
        let code = state.code.as_ref().map(|code| code.made + CODE_LIFETIME);
        let wait = state
            .asked
            .iter()
            .map(|asking| asking.since + WAIT_LIFETIME)
            .min();
        code.into_iter().chain(wait).min()
    }

    /// Changes as the code and the devices waiting change, for a status
    /// that shows them.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn ring(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    /// Takes `code`, if it is the link's and hasn't expired at `now`, and has
    /// the device whose cookie's hash is `hash` wait for the user. `agent` is
    /// its User-Agent header and `ip` its address. `None` when the code
    /// isn't the link's, which works only once.
    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn admit(
        &self,
        code: &str,
        hash: String,
        agent: &str,
        ip: IpAddr,
        now: Instant,
    ) -> Option<Standing> {
        // (A test's browsers go straight in.)
        #[cfg(test)]
        if let Some(fixed) = &self.fixed {
            if !same(fixed, code) {
                return None;
            }
            lock(&self.state).add(hash, now_secs());
            return Some(Standing::In);
        }
        {
            let mut state = lock(&self.state);
            let good = state
                .code
                .as_ref()
                .is_some_and(|out| !out.expired(now) && same(&out.text, code));
            if !good {
                return None;
            }
            state.code = None;
            state.asked.retain(|asking| !asking.expired(now));
            state.last += 1;
            let request = DeviceRequest {
                id: state.last,
                device: device_name(agent),
                from: place(ip),
            };
            state.asked.push(Asking {
                request,
                hash,
                since: now,
            });
        }
        self.ring();
        Some(Standing::Waiting)
    }

    /// The devices waiting for the user, oldest first.
    pub fn requests(&self) -> Vec<DeviceRequest> {
        self.requests_at(Instant::now())
    }

    fn requests_at(&self, now: Instant) -> Vec<DeviceRequest> {
        let mut state = lock(&self.state);
        state.asked.retain(|asking| !asking.expired(now));
        state
            .asked
            .iter()
            .map(|asking| asking.request.clone())
            .collect()
    }

    /// Lets in the device of request `id` when `allow`, else turns it away.
    /// Returns the request, or `None` when no device waits by that number
    /// (it was answered, or waited too long). Who answers is the user, at the
    /// terminal, in the app, or on a device let in before, never the device
    /// itself.
    pub fn answer(&self, id: u64, allow: bool) -> Option<DeviceRequest> {
        self.answer_at(id, allow, Instant::now())
    }

    fn answer_at(&self, id: u64, allow: bool, now: Instant) -> Option<DeviceRequest> {
        let request = {
            let mut state = lock(&self.state);
            state.asked.retain(|asking| !asking.expired(now));
            let index = state
                .asked
                .iter()
                .position(|asking| asking.request.id == id)?;
            let asking = state.asked.remove(index);
            // In the same step, so the device is always waiting or in.
            if allow {
                state.add(asking.hash, now_secs());
            }
            asking.request
        };
        if allow && let Some(feed) = &self.feed {
            let text = format!("{} can open the web page.", request.named());
            feed.notice(super::Level::Info, &text);
        }
        self.ring();
        Some(request)
    }

    /// Where the cookie whose hash is `hash` stands at `now`. Ended
    /// sessions are forgotten.
    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn standing(&self, hash: &str, now: u64) -> Standing {
        self.standing_at(hash, now, Instant::now())
    }

    #[cfg(any(test, feature = "remote"))]
    fn standing_at(&self, hash: &str, now: u64, instant: Instant) -> Standing {
        let mut state = lock(&self.state);
        state.prune(instant, now);
        if state
            .sessions
            .iter()
            .any(|session| same(&session.hash, hash))
        {
            Standing::In
        } else if state.asked.iter().any(|asking| same(&asking.hash, hash)) {
            Standing::Waiting
        } else {
            Standing::Out
        }
    }

    /// Whether the session with the cookie hash `hash` is let in at `now`.
    /// Ended sessions are forgotten.
    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn has(&self, hash: &str, now: u64) -> bool {
        let mut state = lock(&self.state);
        state.sessions.retain(|session| session.alive(now));
        state
            .sessions
            .iter()
            .any(|session| same(&session.hash, hash))
    }

    /// Whether the session with the cookie hash `hash` is alive at `now`,
    /// forgetting none.
    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn is_alive(&self, hash: &str, now: u64) -> bool {
        lock(&self.state)
            .sessions
            .iter()
            .any(|session| same(&session.hash, hash) && session.alive(now))
    }

    /// Renews the session with the cookie hash `hash` at `now`, if it is
    /// alive, and returns the cookie's age limit.
    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn renew(&self, hash: &str, now: u64) -> Option<u64> {
        let mut state = lock(&self.state);
        state.sessions.retain(|session| session.alive(now));
        let session = state
            .sessions
            .iter_mut()
            .find(|session| same(&session.hash, hash))?;
        session.renewed = session.renewed.max(now);
        Some(session.max_age(now))
    }

    /// Lets in the session with the cookie hash `hash`, opened at `now`, as
    /// a device let in does.
    #[cfg(test)]
    pub(crate) fn add(&self, hash: String, now: u64) {
        lock(&self.state).add(hash, now);
    }

    /// Ends every session, the link's code, and the devices' waits.
    pub fn forget(&self) {
        {
            let mut state = lock(&self.state);
            state.code = None;
            state.asked.clear();
            state.sessions.clear();
        }
        self.ring();
    }

    /// The sessions let in, oldest first.
    #[cfg(test)]
    pub(crate) fn sessions(&self) -> Vec<PageSession> {
        lock(&self.state).sessions.iter().cloned().collect()
    }

    /// Changes the session with the cookie hash `hash`.
    #[cfg(test)]
    pub(crate) fn change(&self, hash: &str, edit: impl FnOnce(&mut PageSession)) {
        let mut state = lock(&self.state);
        edit(
            state
                .sessions
                .iter_mut()
                .find(|session| session.hash == hash)
                .unwrap(),
        );
    }
}

/// What a device's User-Agent header says it is, in words of Arko's own
/// ("Safari on iPhone", "curl"), so no text a client chose reaches a screen
/// but a program's plain name.
#[cfg(any(test, feature = "remote"))]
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

/// Returns the request's source address for display. Loopback requests
/// appear as “this computer”, including requests from a local browser, SSH
/// tunnel, or proxy.
#[cfg(any(test, feature = "remote"))]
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

    const LAN: &str = "192.168.1.23";

    /// Trades the code out at `now` for the device of the cookie `cookie`,
    /// which then waits.
    fn ask(pairing: &Pairing, cookie: &str, agent: &str, from: &str, now: Instant) -> Standing {
        let code = pairing.code_at(now);
        let ip = from.parse().unwrap();
        pairing
            .admit(&code, digest(cookie), agent, ip, now)
            .unwrap()
    }

    /// Whether `code` trades at `now`.
    fn trades(pairing: &Pairing, code: &str, now: Instant) -> bool {
        let ip = LAN.parse().unwrap();
        pairing.admit(code, digest(code), "", ip, now).is_some()
    }

    /// A code works once, until it expires, and the next takes its place.
    #[test]
    fn a_code_works_once_and_for_ten_minutes() {
        let pairing = Pairing::default();
        let start = Instant::now();
        let code = pairing.code_at(start);
        assert!(code.len() >= 32, "{code}");
        assert_eq!(pairing.code_at(start), code, "it stays until used");
        assert!(!trades(&pairing, "not-the-code", start));
        assert!(trades(&pairing, &code, start + Duration::from_secs(60)));
        assert!(!trades(&pairing, &code, start + Duration::from_secs(61)));
        let next = pairing.code_at(start + Duration::from_secs(61));
        assert_ne!(next, code);
        let late = start + Duration::from_secs(61) + CODE_LIFETIME;
        assert!(!trades(&pairing, &next, late), "expired");
        let after = pairing.code_at(late);
        assert_ne!(after, next);
        assert!(trades(&pairing, &after, late));
        // A new code ends the one out.
        let out = pairing.code();
        let fresh = pairing.new_code();
        assert_ne!(fresh, out);
        assert!(!trades(&pairing, &out, Instant::now()));
        // So does the page stopping.
        let out = pairing.code();
        pairing.end_code();
        assert!(!trades(&pairing, &out, Instant::now()));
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
        let standing = ask(&pairing, "phone", iphone, LAN, now);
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
                from: LAN.into(),
            }]
        );
        assert_eq!(
            asked[0].asks(),
            "Safari on iPhone (192.168.1.23) asks to open the web page"
        );
        ask(&pairing, "script", "curl/8.5.0", "127.0.0.1", now);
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
        ask(&pairing, "late", iphone, LAN, now);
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
        // ending its sessions, which ends those let in too.
        for end in [Pairing::end_code, Pairing::forget] {
            ask(&pairing, "waiting", iphone, LAN, Instant::now());
            end(&pairing);
            assert_eq!(
                pairing.standing(&digest("waiting"), now_secs()),
                Standing::Out
            );
            assert!(pairing.requests().is_empty());
        }
        assert_eq!(
            pairing.standing(&digest("phone"), now_secs()),
            Standing::Out
        );
    }

    /// A device the user lets in is waiting or in at every moment, never
    /// out, while its page asks where it stands from other threads.
    #[test]
    fn a_device_let_in_is_never_out_on_the_way() {
        const ROUNDS: usize = 200;
        let pairing = std::sync::Arc::new(Pairing::default());
        for round in 0..ROUNDS {
            let deadline = Instant::now() + Duration::from_secs(10);
            let cookie = format!("phone-{round}");
            ask(&pairing, &cookie, "", LAN, Instant::now());
            let id = pairing.requests().last().unwrap().id;
            let pollers: Vec<_> = (0..3)
                .map(|_| {
                    let pairing = pairing.clone();
                    let hash = digest(&cookie);
                    std::thread::spawn(move || {
                        loop {
                            match pairing.standing(&hash, now_secs()) {
                                Standing::In => return true,
                                Standing::Waiting if Instant::now() < deadline => {
                                    std::thread::yield_now()
                                }
                                _ => return false,
                            }
                        }
                    })
                })
                .collect();
            pairing.answer(id, true).unwrap();
            for poller in pollers {
                assert!(poller.join().unwrap(), "round {round} saw it out");
            }
        }
    }

    /// When the status changes next with no one asking.
    #[test]
    fn the_status_changes_as_the_code_or_a_wait_expires() {
        let pairing = Pairing::default();
        assert_eq!(pairing.next_expiry(), None);
        let start = Instant::now();
        ask(&pairing, "phone", "", "10.0.0.2", start);
        let later = start + Duration::from_secs(60);
        pairing.code_at(later);
        assert_eq!(pairing.next_expiry(), Some(start + WAIT_LIFETIME));
        pairing.answer(1, false);
        assert_eq!(pairing.next_expiry(), Some(later + CODE_LIFETIME));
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
        assert!(trades(&pairing, &code, Instant::now()));
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        pairing.new_code();
        assert!(changes.has_changed().unwrap());
    }

    /// Opening a session's folder deletes the key an older version kept in
    /// plain text and the hashes of the cookies traded for it, and a file
    /// planted there lets no one in, in an older version's format or this
    /// one's.
    #[test]
    fn files_in_the_sessions_folder_let_no_one_in() {
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("remote.key");
        std::fs::write(&key, "Kq3xv9TnWb2LmzR8cYd5HsQw\n").unwrap();
        let sessions = temp.path().join("remote-sessions.json");
        let now = now_secs();
        let session = serde_json::json!({"hash": digest("cookie"), "opened": now, "renewed": now});
        for planted in [
            serde_json::json!({"key": digest("Kq3xv9TnWb2LmzR8cYd5HsQw"), "sessions": [session]}),
            serde_json::json!({"version": 2, "sessions": [session]}),
        ] {
            std::fs::write(&sessions, planted.to_string()).unwrap();
            let pairing = Pairing::open(temp.path());
            assert!(!key.exists());
            assert!(!sessions.exists());
            assert_eq!(pairing.standing(&digest("cookie"), now), Standing::Out);
        }
        // Nothing of a device let in is written there.
        let pairing = Pairing::open(temp.path());
        ask(&pairing, "phone", "", LAN, Instant::now());
        pairing.answer(1, true).unwrap();
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
