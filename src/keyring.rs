//! The system's keyring, where Arko keeps the API keys it saves. That is
//! the Keychain on macOS, Credential Manager on Windows, and the Secret
//! Service (GNOME Keyring or KWallet) on Linux and the BSDs. Each key is one
//! entry of the service `arko`, named by its variable (`ANTHROPIC_API_KEY`),
//! so the system's own tool lists it and can remove it. The keys of an Arko
//! folder other than the usual one (ARKO_HOME set elsewhere) are named with
//! the folder too (`ANTHROPIC_API_KEY (/home/ada/arko-work)`), so each
//! folder keeps its own, as each kept its own `.env`.
//!
//! An Arko folder's keys are read from the keyring the first time something
//! in the process asks for one, and kept here as Arko saves and removes
//! them. [`load`] reads them again, for a key another program changed.
//!
//! A call into the keyring may wait, for D-Bus or for the user to unlock
//! it, so each runs as [`crate::blocking`] runs work, one at a time, and
//! never on a thread that runs a view. What was read is found without one.
//! The lock on the calls ([`CALLS`]), taken inside that work, comes before
//! the one on what was read ([`READ`]), which is never held across a
//! call.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::lock;

/// The service every entry is under.
pub(crate) const SERVICE: &str = "arko";

/// The keyring as the user knows it, as a sentence names it ("the
/// Keychain", "Credential Manager", "the keyring").
pub const NAME: &str = if cfg!(target_os = "macos") {
    "the Keychain"
} else if cfg!(windows) {
    "Credential Manager"
} else {
    "the keyring"
};

/// The keyring in a word or two, for a row that says where a key is.
#[cfg(feature = "tui")]
pub(crate) const WORD: &str = if cfg!(target_os = "macos") {
    "Keychain"
} else if cfg!(windows) {
    "Credential Manager"
} else {
    "keyring"
};

/// Why the keyring couldn't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// There is no keyring here, such as no Secret Service on a server or
    /// in an SSH session. Arko keeps keys in its `.env` instead.
    Unreachable(String),
    /// The keyring is there, but it refused or failed, such as when it
    /// stayed locked.
    Failed(String),
}

/// A keyring. [`System`] is the system's, and [`Memory`] one for tests.
pub(crate) trait Store: Send + Sync {
    /// The value of the entry `account`, if there is one.
    fn get(&self, account: &str) -> Result<Option<String>, Problem>;
    /// Sets the entry `account` to `value`, making it with `label` (what the
    /// system's tool shows) when it isn't there.
    fn set(&self, account: &str, label: &str, value: &str) -> Result<(), Problem>;
    /// Removes the entry `account`. One that isn't there is no error.
    fn delete(&self, account: &str) -> Result<(), Problem>;
}

/// The entry name of the key `name` for Arko's folder `root`.
pub(crate) fn account(root: &Path, name: &str) -> String {
    let root = identity(root);
    if crate::session::usual_root().map(|usual| identity(&usual)) == Some(root.clone()) {
        name.to_string()
    } else {
        format!("{name} ({})", root.display())
    }
}

/// Arko's folder `root` as one path however it is written (relative, or
/// through a link), so each folder has one set of keys. That is its
/// absolute path with links resolved, as far as the folder is there, and
/// the rest as given.
pub(crate) fn identity(root: &Path) -> PathBuf {
    let absolute = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let mut there = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(there) {
            let mut path = plain(real);
            path.extend(rest.iter().rev());
            return path;
        }
        match (there.parent(), there.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                there = parent;
            }
            _ => return absolute,
        }
    }
}

/// `path` without the `\\?\` Windows puts before a resolved path on a
/// drive, so it reads as the user writes it.
fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(rest);
        }
    }
    path
}

/// What the system's tool shows for the entry `account`.
fn label(account: &str) -> String {
    format!("Arko {account}")
}

/// The keys read for one Arko folder, and why reading stopped, if it did.
#[derive(Debug, Clone, Default)]
struct Read {
    values: BTreeMap<&'static str, String>,
    problem: Option<Problem>,
}

/// One call into the keyring at a time, with what it read or wrote kept
/// before the next.
static CALLS: Mutex<()> = Mutex::new(());

/// The keys read for each Arko folder.
static READ: Mutex<Vec<(PathBuf, Read)>> = Mutex::new(Vec::new());

fn read_for(root: &Path) -> Option<Read> {
    lock(&READ)
        .iter()
        .find(|(folder, _)| folder == root)
        .map(|(_, read)| read.clone())
}

/// Keeps `read` as the keys of `root`, or forgets them (`None`).
fn keep(root: &Path, read: Option<Read>) {
    let mut kept = lock(&READ);
    kept.retain(|(folder, _)| folder != root);
    if let Some(read) = read {
        kept.push((root.to_path_buf(), read));
    }
}

/// The value of the key `name` (one of [`crate::credentials::KEYS`]) that
/// Arko saved for its folder `root`, read from the keyring the first time.
pub(crate) fn value(root: &Path, name: &str) -> Option<String> {
    let root = &identity(root);
    load(root, false);
    read_for(root)?.values.get(name).cloned()
}

/// Why the keyring of Arko's folder `root` couldn't be read, if it
/// couldn't, read the first time.
pub(crate) fn problem(root: &Path) -> Option<Problem> {
    let root = &identity(root);
    load(root, false);
    read_for(root)?.problem
}

/// Reads the keys of Arko's folder `root` from the keyring, unless they were
/// read before and not `fresh`.
pub(crate) fn load(root: &Path, fresh: bool) {
    let root = &identity(root);
    if !fresh && read_for(root).is_some() {
        return;
    }
    let store = store_for(root);
    crate::blocking(|| {
        let _calls = lock(&CALLS);
        // (Read while this waited.)
        if !fresh && read_for(root).is_some() {
            return;
        }
        keep(root, Some(read_all(store.as_ref(), root)));
    });
}

/// Every key of `root` in `store`. The first that fails ends the reading,
/// so a keyring that stays locked asks once.
fn read_all(store: &dyn Store, root: &Path) -> Read {
    let mut read = Read::default();
    for name in crate::credentials::KEYS.map(|key| key.name) {
        match store.get(&account(root, name)) {
            Ok(Some(value)) => {
                read.values.insert(name, value);
            }
            Ok(None) => {}
            Err(problem) => {
                read.problem = Some(problem);
                break;
            }
        }
    }
    read
}

/// Saves `value` as the key `name` of Arko's folder `root`, and reads it
/// back, so a key that the keyring didn't keep fails here.
pub(crate) fn save(root: &Path, name: &'static str, value: &str) -> Result<(), Problem> {
    let root = &identity(root);
    let store = store_for(root);
    let account = account(root, name);
    crate::blocking(|| {
        let _calls = lock(&CALLS);
        store.set(&account, &label(&account), value)?;
        match store.get(&account)? {
            Some(kept) if kept == value => {}
            _ => return Err(Problem::Failed("it didn't keep the key".into())),
        }
        changed(store.as_ref(), root, name, Some(value));
        Ok(())
    })
}

/// Removes the key `name` of Arko's folder `root`.
pub(crate) fn delete(root: &Path, name: &'static str) -> Result<(), Problem> {
    let root = &identity(root);
    let store = store_for(root);
    let account = account(root, name);
    crate::blocking(|| {
        let _calls = lock(&CALLS);
        store.delete(&account)?;
        changed(store.as_ref(), root, name, None);
        Ok(())
    })
}

/// Keeps a change `store` took. Keys read with a problem are read again
/// now, since the keyring answers, so what was read stays there to find
/// without a call. (With the calls' lock held.)
fn changed(store: &dyn Store, root: &Path, name: &'static str, value: Option<&str>) {
    let Some(mut read) = read_for(root) else {
        return;
    };
    if read.problem.is_some() {
        keep(root, Some(read_all(store, root)));
        return;
    }
    match value {
        Some(value) => read.values.insert(name, value.to_string()),
        None => read.values.remove(name),
    };
    keep(root, Some(read));
}

/// The keyring the keys of `root` go in.
#[cfg(not(any(test, feature = "testing")))]
fn store_for(_root: &Path) -> Arc<dyn Store> {
    Arc::new(System)
}

/// The keyring the keys of `root` go in, in tests one in memory, which
/// a test may set for its Arko folder ([`use_store`]).
#[cfg(any(test, feature = "testing"))]
fn store_for(root: &Path) -> Arc<dyn Store> {
    static SHARED: std::sync::LazyLock<Arc<Memory>> =
        std::sync::LazyLock::new(|| Arc::new(Memory::default()));
    let chosen = lock(&STORES)
        .iter()
        .find(|(folder, _)| folder == root)
        .map(|(_, store)| store.clone());
    chosen.unwrap_or_else(|| SHARED.clone())
}

#[cfg(any(test, feature = "testing"))]
static STORES: Mutex<Vec<(PathBuf, Arc<dyn Store>)>> = Mutex::new(Vec::new());

/// Uses `store` as the keyring of Arko's folder `root` (tests), and reads it
/// afresh.
#[cfg(test)]
pub(crate) fn use_store(root: &Path, store: Arc<dyn Store>) {
    let root = &identity(root);
    {
        let mut stores = lock(&STORES);
        stores.retain(|(folder, _)| folder != root);
        stores.push((root.to_path_buf(), store));
    }
    keep(root, None);
}

/// The system's keyring. (Tests reach it only when asked to, see
/// `the_system_keyring_saves_reads_and_removes_a_key`.)
#[cfg_attr(all(not(test), feature = "testing"), allow(dead_code))]
struct System;

impl Store for System {
    fn get(&self, account: &str) -> Result<Option<String>, Problem> {
        platform::get(account)
    }

    fn set(&self, account: &str, label: &str, value: &str) -> Result<(), Problem> {
        platform::set(account, label, value)
    }

    fn delete(&self, account: &str) -> Result<(), Problem> {
        platform::delete(account)
    }
}

/// The Keychain and Credential Manager, through keyring-core's stores.
#[cfg(any(target_os = "macos", windows))]
#[cfg_attr(all(not(test), feature = "testing"), allow(dead_code))]
mod platform {
    use std::sync::Arc;

    use super::{Problem, SERVICE};

    /// The platform's store, made at the first call. One that can't be made
    /// means there is no keyring here.
    fn store() -> Result<Arc<keyring_core::CredentialStore>, Problem> {
        static STORE: std::sync::OnceLock<Result<Arc<keyring_core::CredentialStore>, String>> =
            std::sync::OnceLock::new();
        STORE
            .get_or_init(|| made().map_err(|error| error.to_string()))
            .clone()
            .map_err(Problem::Unreachable)
    }

    #[cfg(target_os = "macos")]
    fn made() -> keyring_core::Result<Arc<keyring_core::CredentialStore>> {
        Ok(apple_native_keyring_store::keychain::Store::new()?)
    }

    #[cfg(windows)]
    fn made() -> keyring_core::Result<Arc<keyring_core::CredentialStore>> {
        Ok(windows_native_keyring_store::Store::new()?)
    }

    fn entry(account: &str) -> Result<keyring_core::Entry, Problem> {
        let store = store()?;
        let mut modifiers = std::collections::HashMap::new();
        if cfg!(windows) {
            // On this computer only, as Arko's folder is, rather than in a
            // roaming profile.
            modifiers.insert("persistence", "Local");
        }
        keyring_core::Entry::new_in_store_with_modifiers(&store, SERVICE, account, &modifiers)
            .map_err(failed)
    }

    pub(super) fn get(account: &str) -> Result<Option<String>, Problem> {
        match entry(account)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(error) => Err(failed(error)),
        }
    }

    pub(super) fn set(account: &str, _label: &str, value: &str) -> Result<(), Problem> {
        entry(account)?.set_password(value).map_err(failed)
    }

    pub(super) fn delete(account: &str) -> Result<(), Problem> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }

    /// A store's error, as the reason a call failed.
    fn failed(error: keyring_core::Error) -> Problem {
        match error {
            keyring_core::Error::NoStorageAccess(_) => {
                Problem::Failed("it's locked, or access was refused".into())
            }
            keyring_core::Error::NoDefaultStore => Problem::Unreachable(error.to_string()),
            error => Problem::Failed(error.to_string()),
        }
    }
}

/// The Secret Service, over D-Bus. Each key is an item of the default
/// collection (the login keyring) with the attributes `service` and
/// `username`, as `secret-tool` looks them up.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[cfg_attr(all(not(test), feature = "testing"), allow(dead_code))]
mod platform {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use secret_service::blocking::{Item, SecretService};
    use secret_service::{EncryptionType, Error};

    use super::{Problem, SERVICE};
    use crate::lock;

    /// The connection, once one is made. One that fails is made again at
    /// the next call, after a keyring that wasn't running starts, or one
    /// that restarted.
    static CONNECTION: Mutex<Option<SecretService<'static>>> = Mutex::new(None);

    /// Runs `work` on the connection, made first if there is none. When
    /// one made before fails (the keyring restarted, or stopped), a new one
    /// is made and `work` runs once more on it.
    fn with<T>(work: impl Fn(&SecretService<'static>) -> Result<T, Error>) -> Result<T, Problem> {
        let mut connection = lock(&CONNECTION);
        let mut reused = connection.is_some();
        loop {
            let service = match connection.take() {
                Some(service) => service,
                None => SecretService::connect(EncryptionType::Dh)
                    .map_err(|error| Problem::Unreachable(error.to_string()))?,
            };
            let done = work(&service);
            match &done {
                Err(error) if !matches!(error, Error::Locked | Error::Prompt | Error::NoResult) => {
                    if std::mem::take(&mut reused) {
                        continue;
                    }
                }
                _ => *connection = Some(service),
            }
            return done.map_err(failed);
        }
    }

    fn attributes(account: &str) -> HashMap<&str, &str> {
        HashMap::from([("service", SERVICE), ("username", account)])
    }

    /// The items of `account`, unlocked (which may ask the user).
    fn items<'a>(service: &'a SecretService<'a>, account: &str) -> Result<Vec<Item<'a>>, Error> {
        let found = service.search_items(attributes(account))?;
        if !found.locked.is_empty() {
            service.unlock_all(&found.locked.iter().collect::<Vec<_>>())?;
        }
        Ok(found.unlocked.into_iter().chain(found.locked).collect())
    }

    pub(super) fn get(account: &str) -> Result<Option<String>, Problem> {
        let secret = with(|service| match items(service, account)?.first() {
            Some(item) => item.get_secret().map(Some),
            None => Ok(None),
        })?;
        secret
            .map(|bytes| {
                String::from_utf8(bytes).map_err(|_| Problem::Failed("it holds no text".into()))
            })
            .transpose()
    }

    pub(super) fn set(account: &str, label: &str, value: &str) -> Result<(), Problem> {
        with(|service| {
            let found = items(service, account)?;
            if let Some(item) = found.first() {
                return item.set_secret(value.as_bytes(), "text/plain");
            }
            let collection = service.get_default_collection()?;
            collection.ensure_unlocked()?;
            collection
                .create_item(
                    label,
                    attributes(account),
                    value.as_bytes(),
                    true,
                    "text/plain",
                )
                .map(|_| ())
        })
    }

    pub(super) fn delete(account: &str) -> Result<(), Problem> {
        with(|service| {
            for item in items(service, account)? {
                item.delete()?;
            }
            Ok(())
        })
    }

    /// The Secret Service's error, as the reason a call failed.
    fn failed(error: Error) -> Problem {
        match error {
            Error::Locked | Error::Prompt | Error::NoResult => {
                Problem::Failed("it's locked, or access was refused".into())
            }
            Error::Unavailable => Problem::Unreachable(error.to_string()),
            error => Problem::Failed(error.to_string()),
        }
    }
}

/// Elsewhere there is no keyring Arko can use.
#[cfg(any(target_os = "ios", target_os = "android", not(any(unix, windows))))]
#[cfg_attr(all(not(test), feature = "testing"), allow(dead_code))]
mod platform {
    use super::Problem;

    fn none() -> Problem {
        Problem::Unreachable("this system has no keyring Arko can use".into())
    }

    pub(super) fn get(_account: &str) -> Result<Option<String>, Problem> {
        Err(none())
    }

    pub(super) fn set(_account: &str, _label: &str, _value: &str) -> Result<(), Problem> {
        Err(none())
    }

    pub(super) fn delete(_account: &str) -> Result<(), Problem> {
        Err(none())
    }
}

/// A keyring in memory, for tests. It can stand for a system without one,
/// or one that refuses.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub(crate) struct Memory {
    entries: Mutex<BTreeMap<String, String>>,
    /// What every call fails with, when set.
    problem: Mutex<Option<Problem>>,
}

#[cfg(test)]
impl Memory {
    /// One whose every call fails with `problem`.
    pub(crate) fn failing(problem: Problem) -> Self {
        Self {
            problem: Mutex::new(Some(problem)),
            ..Self::default()
        }
    }

    /// Makes every call fail with `problem` from now on, or none.
    pub(crate) fn fail(&self, problem: Option<Problem>) {
        *lock(&self.problem) = problem;
    }

    /// Its entries, by account.
    pub(crate) fn entries(&self) -> BTreeMap<String, String> {
        lock(&self.entries).clone()
    }
}

#[cfg(any(test, feature = "testing"))]
impl Memory {
    fn check(&self) -> Result<(), Problem> {
        match lock(&self.problem).clone() {
            Some(problem) => Err(problem),
            None => Ok(()),
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl Store for Memory {
    fn get(&self, account: &str) -> Result<Option<String>, Problem> {
        self.check()?;
        Ok(lock(&self.entries).get(account).cloned())
    }

    fn set(&self, account: &str, _label: &str, value: &str) -> Result<(), Problem> {
        self.check()?;
        lock(&self.entries).insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), Problem> {
        self.check()?;
        lock(&self.entries).remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys of a folder are read once, kept as they change, and read
    /// again when asked.
    #[test]
    fn keys_are_read_once_and_kept_as_they_change() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let store = Arc::new(Memory::default());
        use_store(&root, store.clone());
        let account = |name| account(&root, name);
        store
            .set(&account("ANTHROPIC_API_KEY"), "", "sk-ant-one")
            .unwrap();
        assert_eq!(
            value(&root, "ANTHROPIC_API_KEY").as_deref(),
            Some("sk-ant-one")
        );
        // Changed by another program, it's seen once read again.
        store
            .set(&account("ANTHROPIC_API_KEY"), "", "sk-ant-two")
            .unwrap();
        assert_eq!(
            value(&root, "ANTHROPIC_API_KEY").as_deref(),
            Some("sk-ant-one")
        );
        load(&root, true);
        assert_eq!(
            value(&root, "ANTHROPIC_API_KEY").as_deref(),
            Some("sk-ant-two")
        );
        // Saved and removed here, it's kept at once.
        save(&root, "VOYAGE_API_KEY", "pa-one").unwrap();
        assert_eq!(value(&root, "VOYAGE_API_KEY").as_deref(), Some("pa-one"));
        assert_eq!(
            store
                .entries()
                .get(&account("VOYAGE_API_KEY"))
                .map(String::as_str),
            Some("pa-one")
        );
        delete(&root, "ANTHROPIC_API_KEY").unwrap();
        assert_eq!(value(&root, "ANTHROPIC_API_KEY"), None);
        assert!(!store.entries().contains_key(&account("ANTHROPIC_API_KEY")));
        // Removing one that isn't there is no error.
        delete(&root, "ANTHROPIC_API_KEY").unwrap();
        assert_eq!(problem(&root), None);
    }

    /// A keyring that can't be reached, or refuses, says so, and one that
    /// answers again is read again.
    #[test]
    fn a_keyring_that_fails_says_why_and_is_read_again_once_it_answers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let store = Arc::new(Memory::failing(Problem::Unreachable(
            "no Secret Service".into(),
        )));
        use_store(&root, store.clone());
        assert_eq!(value(&root, "OPENAI_API_KEY"), None);
        assert_eq!(
            problem(&root),
            Some(Problem::Unreachable("no Secret Service".into()))
        );
        assert_eq!(
            save(&root, "OPENAI_API_KEY", "sk-one"),
            Err(Problem::Unreachable("no Secret Service".into()))
        );
        store.fail(Some(Problem::Failed("it's locked".into())));
        load(&root, true);
        assert_eq!(problem(&root), Some(Problem::Failed("it's locked".into())));
        store.fail(None);
        save(&root, "OPENAI_API_KEY", "sk-one").unwrap();
        assert_eq!(problem(&root), None);
        assert_eq!(value(&root, "OPENAI_API_KEY").as_deref(), Some("sk-one"));
    }

    /// The usual Arko folder's keys are named by their variable, and any
    /// other folder's by the folder too, so each keeps its own.
    #[test]
    fn entries_are_named_by_variable_and_by_folder_when_it_is_not_the_usual_one() {
        if let Some(usual) = crate::session::usual_root() {
            assert_eq!(account(&usual, "ANTHROPIC_API_KEY"), "ANTHROPIC_API_KEY");
        }
        let other = Path::new("/home/ada/arko-work");
        assert_eq!(
            account(other, "ANTHROPIC_API_KEY"),
            format!("ANTHROPIC_API_KEY ({})", other.display())
        );
        assert_eq!(label("VOYAGE_API_KEY"), "Arko VOYAGE_API_KEY");
    }

    /// A folder written through a link, or with `..` in it, is the same
    /// folder, with the same keys and entry names. One that isn't there yet
    /// is named as it will be.
    #[cfg(unix)]
    #[test]
    fn a_folder_has_one_set_of_keys_however_it_is_written() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        std::fs::create_dir_all(&root).unwrap();
        let link = temp.path().join("linked");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let store = Arc::new(Memory::default());
        use_store(&link, store.clone());
        save(&link, "VOYAGE_API_KEY", "pa-through-link").unwrap();
        let dotted = root.join("..").join("arko");
        for written in [&root, &link, &dotted] {
            assert_eq!(
                value(written, "VOYAGE_API_KEY").as_deref(),
                Some("pa-through-link"),
                "{}",
                written.display()
            );
            assert_eq!(
                account(written, "VOYAGE_API_KEY"),
                account(&root, "VOYAGE_API_KEY")
            );
        }
        assert_eq!(store.entries().len(), 1);
        let later = link.join("later");
        let named = account(&later, "VOYAGE_API_KEY");
        std::fs::create_dir_all(&later).unwrap();
        assert_eq!(account(&later, "VOYAGE_API_KEY"), named);
        assert_eq!(account(&root.join("later"), "VOYAGE_API_KEY"), named);
    }

    /// The system's keyring saves, reads and removes a key. It uses the
    /// keyring of the computer it runs on, so it runs only when asked:
    /// `cargo test --lib the_system_keyring -- --ignored`. With
    /// `ARKO_TEST_KEYRING=none` it checks instead that a system without one
    /// (no D-Bus session, say) says so.
    #[test]
    #[ignore]
    fn the_system_keyring_saves_reads_and_removes_a_key() {
        let account = format!("ARKO_TEST_KEY ({})", std::process::id());
        let started = std::time::Instant::now();
        if std::env::var("ARKO_TEST_KEYRING").as_deref() == Ok("none") {
            let got = System.get(&account);
            assert!(matches!(got, Err(Problem::Unreachable(_))), "{got:?}");
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            return;
        }
        System
            .set(&account, &label(&account), "test-value")
            .unwrap();
        assert_eq!(System.get(&account).unwrap().as_deref(), Some("test-value"));
        // The system's own tool finds it, by service and name, with its label.
        #[cfg(target_os = "linux")]
        if let Ok(found) = std::process::Command::new("secret-tool")
            .args(["search", "service", SERVICE, "username", &account])
            .output()
        {
            let found = String::from_utf8_lossy(&found.stdout).into_owned()
                + &String::from_utf8_lossy(&found.stderr);
            assert!(
                found.contains(&format!("label = {}", label(&account))),
                "{found}"
            );
            assert!(found.contains("secret = test-value"), "{found}");
        }
        System
            .set(&account, &label(&account), "test-value-2")
            .unwrap();
        assert_eq!(
            System.get(&account).unwrap().as_deref(),
            Some("test-value-2")
        );
        System.delete(&account).unwrap();
        assert_eq!(System.get(&account).unwrap(), None);
        System.delete(&account).unwrap();
    }

    /// Many threads reading, saving and removing keep what the keyring
    /// holds, so the last save of each key wins, and nothing waits forever.
    #[test]
    fn calls_from_many_threads_keep_the_keyring_and_what_was_read_alike() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let store = Arc::new(Memory::default());
        use_store(&root, store.clone());
        let (done, finished) = std::sync::mpsc::channel();
        for thread in 0..6 {
            let (root, done) = (root.clone(), done.clone());
            std::thread::spawn(move || {
                for round in 0..200 {
                    match round % 4 {
                        0 => save(&root, "OPENROUTER_API_KEY", &format!("sk-or-{thread}")).unwrap(),
                        1 => load(&root, true),
                        2 => {
                            let _ = value(&root, "OPENROUTER_API_KEY");
                        }
                        _ => delete(&root, "VOYAGE_API_KEY").unwrap(),
                    }
                }
                done.send(()).unwrap();
            });
        }
        for _ in 0..6 {
            finished
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("every thread finishes");
        }
        // What was kept is what the keyring holds, with no reading that
        // started before a save kept after it.
        assert_eq!(
            value(&root, "OPENROUTER_API_KEY"),
            store
                .entries()
                .get(&account(&root, "OPENROUTER_API_KEY"))
                .cloned()
        );
    }
}
