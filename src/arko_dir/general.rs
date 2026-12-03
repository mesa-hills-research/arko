//! General folders hold many unrelated things rather than one project, such
//! as the home folder, a drive's root, Desktop or the temp folder. Arko often
//! starts in one, and then "this project" is that folder, so what agents
//! save for the project lands in its `.arko` folder and reaches every
//! session started there. Agents' saves there wait for the user's approval.
//!
//! These are general.
//!
//! | Folder | Linux | macOS | Windows |
//! |---|---|---|---|
//! | Drives' roots | `/`, `/mnt` and `/mnt/data`, `/media/ada/USB`, `/run/media/ada/USB` | `/`, `/Volumes/USB` | `C:\`, `D:\` and every other drive's, a share's (`\\server\share`) |
//! | The folders that hold them | `/media`, `/media/ada`, `/run/media`, `/run/media/ada` | `/Volumes` | |
//! | The home folder | `/home/ada` | `/Users/ada` | `C:\Users\ada` |
//! | The folder of homes | `/home` | `/Users` | `C:\Users`, and `Users` on any drive |
//! | Standard folders | the XDG user dirs (Desktop, Documents, Downloads, Music, Pictures, Videos, Public, Templates), under their own names | Desktop, Documents, Downloads, Movies, Music, Pictures, Public, iCloud Drive | the Known Folders (Desktop, Documents, Downloads, Music, Pictures, Videos, Public, Templates), OneDrive's root |
//! | Temp folders | `$TMPDIR` or `/tmp`, `/var/tmp` | `$TMPDIR`, `/tmp`, `/var/tmp` | `%TEMP%` |
//!
//! `Desktop`, `Documents` and `Downloads` in the home folder count too, so a
//! system without XDG user dirs has them. A folder below any of these, such
//! as `~/Desktop/app` or `/mnt/data/app`, is an ordinary project.
//!
//! [`Places`] holds what a system's lookups give, so each system's rules can
//! be tested on any of them, and [`is_general`] asks this system's.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// How a system compares paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Linux and the other Unix systems, where case counts.
    Unix,
    /// macOS, whose file systems ignore case unless set up not to.
    Mac,
    /// Windows, which ignores case and reads `/` as `\`.
    Windows,
}

impl Style {
    /// The style of the system Arko runs on.
    pub const NATIVE: Style = if cfg!(windows) {
        Style::Windows
    } else if cfg!(target_os = "macos") {
        Style::Mac
    } else {
        Style::Unix
    };
}

/// The folders a system's own lookups give, which the general folders
/// follow from ([`Places::general`]).
#[derive(Debug, Clone)]
pub struct Places {
    pub style: Style,
    /// The user's home folder.
    pub home: Option<PathBuf>,
    /// The user's standard folders, by the system's names for them, and the
    /// roots of cloud drives.
    pub standard: Vec<PathBuf>,
    /// The temp folders.
    pub temp: Vec<PathBuf>,
    /// These are folders on this computer's disks, so a folder that exists
    /// is compared with them as the disk knows it rather than by its name.
    pub on_disk: bool,
}

/// The folders in the home folder that count whatever the system's lookup
/// says.
const USUAL: [&str; 3] = ["Desktop", "Documents", "Downloads"];

/// The environment variables that hold OneDrive's roots on Windows.
const ONEDRIVE: [&str; 3] = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"];

/// iCloud Drive, in the home folder on macOS.
const ICLOUD: &str = "Library/Mobile Documents/com~apple~CloudDocs";

impl Places {
    /// This system's folders, as its lookups give them (the XDG user dirs on
    /// Linux, the Known Folders on Windows), [`with_real_paths`](Self::with_real_paths).
    pub fn of_system() -> Self {
        let home = std::env::home_dir().filter(|home| !home.as_os_str().is_empty());
        let mut standard: Vec<PathBuf> = [
            dirs::desktop_dir(),
            dirs::document_dir(),
            dirs::download_dir(),
            dirs::audio_dir(),
            dirs::picture_dir(),
            dirs::video_dir(),
            dirs::public_dir(),
            dirs::template_dir(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if cfg!(windows) {
            standard.extend(
                ONEDRIVE
                    .iter()
                    .filter_map(std::env::var_os)
                    .filter(|root| !root.is_empty())
                    .map(PathBuf::from),
            );
        }
        if cfg!(target_os = "macos")
            && let Some(home) = &home
        {
            standard.push(home.join(ICLOUD));
        }
        let mut temp = vec![std::env::temp_dir()];
        if cfg!(unix) {
            temp.extend(["/tmp", "/var/tmp"].map(PathBuf::from));
        }
        Places {
            style: Style::NATIVE,
            home,
            standard,
            temp,
            on_disk: true,
        }
        .with_real_paths()
    }

    /// These folders with the real path of each, as far as it exists, where
    /// it differs, among the standard ones, so a folder that is a link (macOS's
    /// `/tmp`, a Desktop moved to another disk) matches by what it leads to
    /// as well.
    pub fn with_real_paths(mut self) -> Self {
        // (A folder not made yet, such as a Desktop in a home folder that is
        // a link, takes the real path of the folder that will hold it.)
        let real: Vec<PathBuf> = self
            .general()
            .into_iter()
            .map(|path| (crate::agent_added::real_path(&path), path))
            .filter(|(real, path)| real != path)
            .map(|(real, _)| real)
            .collect();
        self.standard.extend(real);
        self
    }

    /// Every general folder that isn't known by its shape (see
    /// [`by_shape`]), meaning the home folder and the usual folders in it,
    /// the standard folders and the temp folders.
    pub fn general(&self) -> Vec<PathBuf> {
        let mut folders: Vec<PathBuf> = Vec::new();
        if let Some(home) = &self.home {
            folders.push(home.clone());
            folders.extend(USUAL.iter().map(|name| home.join(name)));
        }
        folders.extend(self.standard.iter().cloned());
        folders.extend(self.temp.iter().cloned());
        folders
    }

    /// Whether the folder `dir` is general here. Its shape is read as it is
    /// written (the real path of a folder that exists is asked by
    /// [`is_general`]). With folders [`on_disk`](Self::on_disk), a folder that
    /// exists is one of the others only when it is the same folder on disk,
    /// so a `desktop` beside `Desktop` on a volume where case counts is a
    /// project. Otherwise it is compared by its name, in any case where the
    /// system ignores case.
    pub fn is_general(&self, dir: &Path) -> bool {
        let key = key(dir, self.style);
        if by_shape(&key, self.style) {
            return true;
        }
        let folders = self.general();
        match identity(dir).filter(|_| self.on_disk) {
            Some(id) => folders
                .iter()
                .any(|folder| identity(folder).as_ref() == Some(&id)),
            None => folders
                .iter()
                .any(|folder| self::key(folder, self.style) == key),
        }
    }
}

/// The folder at `path` as the disk knows it, when it exists, meaning its device and
/// inode on Unix, and its real path, in the case the disk keeps, elsewhere.
fn identity(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut id = meta.dev().to_le_bytes().to_vec();
        id.extend(meta.ino().to_le_bytes());
        Some(id)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        std::fs::canonicalize(path)
            .ok()
            .map(|real| real.as_os_str().as_encoded_bytes().to_vec())
    }
}

/// This system's folders ([`Places::of_system`]), looked up once.
pub fn system() -> &'static Places {
    static PLACES: OnceLock<Places> = OnceLock::new();
    PLACES.get_or_init(Places::of_system)
}

/// Whether `dir` is a general folder on this system, as written or by its
/// real path.
pub fn is_general(dir: &Path) -> bool {
    let places = system();
    #[cfg(test)]
    if tests::marked(dir) {
        return true;
    }
    places.is_general(dir) || std::fs::canonicalize(dir).is_ok_and(|real| places.is_general(&real))
}

/// The folder `dir` as the user reads it, with the home folder as `~`.
pub fn shown(dir: &Path) -> String {
    let home = crate::skills::home();
    match home.as_deref().and_then(|home| dir.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => dir.display().to_string(),
    }
}

/// `path` as `style` compares it, without a separator at its end, and where
/// case doesn't count, in lower case. On Windows `/` is `\`, and the `\\?\`
/// that marks a path to be taken as written is left out. A name that isn't
/// Unicode keeps its bytes, so it never matches another.
fn key(path: &Path, style: Style) -> Vec<u8> {
    let Some(text) = path.to_str().filter(|_| style != Style::Unix) else {
        let bytes = path.as_os_str().as_encoded_bytes();
        let trimmed = trim_end(bytes, b'/');
        return trimmed.to_vec();
    };
    match style {
        Style::Unix | Style::Mac => {
            String::from_utf8_lossy(trim_end(text.as_bytes(), b'/')).to_lowercase()
        }
        Style::Windows => {
            let text = text.replace('/', "\\");
            let text = if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{share}")
            } else if let Some(rest) = text.strip_prefix(r"\\?\") {
                rest.to_string()
            } else {
                text
            };
            let trimmed = text.trim_end_matches('\\');
            // (A drive's root keeps its separator, as `C:` alone means that
            // drive's current folder.)
            let text = if trimmed.len() == 2 && trimmed.ends_with(':') && text.len() > 2 {
                format!("{trimmed}\\")
            } else {
                trimmed.to_string()
            };
            text.to_lowercase()
        }
    }
    .into_bytes()
}

/// `bytes` without `separator`s at their end, but for a root of separators
/// alone, which is one of them.
fn trim_end(bytes: &[u8], separator: u8) -> &[u8] {
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == separator {
        end -= 1;
    }
    if end == 1 && bytes[0] == separator {
        return &bytes[..1];
    }
    &bytes[..end]
}

/// Whether the folder whose [`key`] is `key` is general by its shape, meaning a
/// drive's root (`/`, `C:\`, a share's `\\server\share`, a mounted
/// volume's), a folder that holds drives (`/Volumes`, `/media/ada`), or the
/// folder that holds the users' homes (`/home`, `/Users`, `C:\Users`).
fn by_shape(key: &[u8], style: Style) -> bool {
    match style {
        Style::Unix | Style::Mac => {
            // (A relative path is no root, nor in one by its first names.)
            let Some(inside) = key.strip_prefix(b"/") else {
                return false;
            };
            // The names, by their bytes, so a mount's name needn't be UTF-8.
            let parts: Vec<&[u8]> = inside
                .split(|byte| *byte == b'/')
                .filter(|part| !part.is_empty())
                .collect();
            parts.is_empty()
                || if style == Style::Mac {
                    matches!(parts.as_slice(), [b"users"])
                        || matches!(parts.as_slice(), [b"volumes", rest @ ..] if rest.len() <= 1)
                } else {
                    matches!(parts.as_slice(), [b"home"])
                        || matches!(parts.as_slice(), [b"mnt", rest @ ..] if rest.len() <= 1)
                        || matches!(parts.as_slice(), [b"media", rest @ ..] if rest.len() <= 2)
                        || matches!(parts.as_slice(), [b"run", b"media", rest @ ..] if rest.len() <= 2)
                }
        }
        Style::Windows => {
            let Ok(text) = std::str::from_utf8(key) else {
                return false;
            };
            let bytes = text.as_bytes();
            let drive = bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\';
            let root = drive && bytes.len() == 3;
            let users = drive && &text[3..] == "users";
            let share = text.strip_prefix(r"\\").is_some_and(|rest| {
                let parts: Vec<&str> = rest.split('\\').collect();
                parts.len() == 2 && parts.iter().all(|part| !part.is_empty())
            });
            root || users || share
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
