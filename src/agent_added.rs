//! Arko records skills and MCP servers added by agents in
//! `agent-added.json` in Arko's folder. Only recorded entries can be
//! removed by an agent or by the user's command for removing agent
//! additions. Keeping the record outside the skill and server configs
//! prevents a cloned repository or an agent from marking a user's own files
//! for removal.
//!
//! Arko records the real path of each skill folder or server file and the
//! device-specific identity ([`FileId`]) of the skill folder or the folder
//! containing the server file. It records these when it opens the folders
//! to save the skill or add the server.
//!
//! Lookups use [`real_path`] so a link to another location can't match the
//! recorded entry. Removal checks the identity of the opened folder too, so
//! a replacement at the same path won't match.
//!
//! Writers lock a file beside the record to preserve changes from
//! concurrent sessions. Reads skip missing skill folders and servers no
//! longer configured in their files. The next write drops those entries.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The record's file, in Arko's folder.
pub const FILE: &str = "agent-added.json";

/// Where an agent added something, in this project or in every project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Project,
    User,
}

/// A file or folder's identity on its device, where the system has one (its
/// device and inode on Unix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

impl From<(u64, u64)> for FileId {
    fn from((device, inode): (u64, u64)) -> Self {
        Self { device, inode }
    }
}

impl From<FileId> for (u64, u64) {
    fn from(id: FileId) -> Self {
        (id.device, id.inode)
    }
}

/// The identity of the file or folder at `path`, without following a link
/// at its end, where the system has one.
pub fn file_id(path: &Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .ok()
            .map(|meta| FileId::from((meta.dev(), meta.ino())))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

impl SkillRecord {
    /// Checks whether `path` resolves to the recorded skill folder. If the
    /// record includes a folder ID, a replacement at the same path won't
    /// match. Older records without an ID use the real path alone.
    pub fn is_at(&self, path: &Path) -> bool {
        self.path == real_path(path) && self.id.is_none_or(|id| file_id(path) == Some(id))
    }
}

/// A skill an agent saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRecord {
    /// The skill's folder, by its real path.
    pub path: PathBuf,
    /// The folder's identity, where the system has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<FileId>,
    pub scope: Scope,
    /// The session it was saved in, by ID.
    pub session: String,
    /// That session's name when the skill was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    pub added: DateTime<Utc>,
    /// Why, in the agent's words.
    pub why: String,
    /// Where the agent took it from (a URL, a folder, or a file), if not its
    /// own writing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl ServerRecord {
    /// Checks whether `file` resolves to the recorded server file. If the
    /// record includes the parent folder's ID, a replacement folder won't
    /// match. Records without an ID use the real path alone.
    pub fn is_in(&self, file: &Path) -> bool {
        let real = real_path(file);
        self.file == real
            && self
                .folder
                .is_none_or(|id| real.parent().and_then(file_id) == Some(id))
    }
}

/// An MCP server an agent added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRecord {
    /// The file its entry is in (a project's `.arko/mcp.json`, or Arko's
    /// `mcp.json`), by its real path.
    pub file: PathBuf,
    /// The identity of the folder the file is in, where the system has one.
    /// (The file's own changes with each save, as it is written whole.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<FileId>,
    pub name: String,
    /// The session it was added in, by ID.
    pub session: String,
    /// That session's name when the server was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    pub added: DateTime<Utc>,
    /// Why, in the agent's words.
    pub why: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    skills: Vec<SkillRecord>,
    #[serde(default)]
    servers: Vec<ServerRecord>,
}

impl Record {
    /// The record without the entries whose skill or server is gone.
    fn present(mut self) -> Self {
        self.skills.retain(|skill| skill.path.is_dir());
        self.servers
            .retain(|server| crate::mcp::sets_up(&server.file, &server.name));
        self
    }
}

fn path(root: &Path) -> PathBuf {
    root.join(FILE)
}

/// The record as the file holds it, or an empty one when there is none.
fn read(root: &Path) -> Result<Record, String> {
    let path = path(root);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Record::default());
        }
        Err(error) => {
            return Err(format!(
                "Couldn't read {} ({}).",
                path.display(),
                crate::profiles::reason_of(&error)
            ));
        }
    };
    serde_json::from_str(&text)
        .map_err(|error| format!("Couldn't read {} ({error}).", path.display()))
}

/// The record as it is now. One that can't be read counts as empty, and
/// says so in the log.
fn current(root: &Path) -> Record {
    match read(root) {
        Ok(record) => record.present(),
        Err(error) => {
            log::warn!("{error}");
            Record::default()
        }
    }
}

/// Changes the record with `change` under the lock, writing it back only
/// when `change` says it changed something, without the entries that are
/// gone.
fn update<T>(root: &Path, change: impl FnOnce(&mut Record) -> (T, bool)) -> Result<T, String> {
    let _lock = lock_record(root)?;
    let read = read(root)?;
    let before = (read.skills.len(), read.servers.len());
    let mut record = read.present();
    let pruned = before != (record.skills.len(), record.servers.len());
    let (result, changed) = change(&mut record);
    if changed || pruned {
        let text = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
        let path = path(root);
        crate::session::write_whole(&path, text.as_bytes()).map_err(|error| {
            format!(
                "Couldn't save {} ({}).",
                path.display(),
                crate::profiles::reason_of(&error)
            )
        })?;
    }
    Ok(result)
}

fn lock_record(root: &Path) -> Result<std::fs::File, String> {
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
        .map_err(|error| format!("Couldn't open {} ({error}).", path.display()))?;
    file.lock()
        .map_err(|error| format!("Couldn't lock {} ({error}).", path.display()))?;
    Ok(file)
}

/// `path` as it really is, meaning absolute, without `.` and `..`, and with every
/// link on the way resolved, as far as it exists. A record holds a skill's
/// folder by it.
pub fn real_path(path: &Path) -> PathBuf {
    let normal = arko_agents::utils::normalize_path(
        &std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()),
    );
    // The part that exists, resolved, then the rest as it is.
    let mut rest = Vec::new();
    let mut at = normal.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(real, |path, part| path.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return normal,
        }
    }
}

/// The skills agents saved whose folders are still there.
pub fn skills(root: &Path) -> Vec<SkillRecord> {
    current(root).skills
}

/// The record of the skill in the folder `path`, if an agent saved it.
pub fn skill_at(root: &Path, path: &Path) -> Option<SkillRecord> {
    skills(root).into_iter().find(|skill| skill.is_at(path))
}

/// The one of `records` for the skill in the folder `path`, for a list of
/// skills.
pub fn added_skill<'a>(records: &'a [SkillRecord], path: &Path) -> Option<&'a SkillRecord> {
    records.iter().find(|record| record.is_at(path))
}

/// Records a saved skill, replacing any entry for the same folder. Uses the
/// real path checked during the save because a link may have replaced a
/// folder since then.
pub fn record_skill(root: &Path, record: SkillRecord) -> Result<(), String> {
    update(root, |kept| {
        kept.skills.retain(|skill| skill.path != record.path);
        kept.skills.push(record);
        ((), true)
    })
}

/// Drops the record of the skill in the folder `path`. Says whether it had
/// one.
pub fn forget_skill(root: &Path, path: &Path) -> Result<bool, String> {
    let real = real_path(path);
    update(root, |kept| {
        let before = kept.skills.len();
        kept.skills
            .retain(|skill| skill.path != path && skill.path != real);
        let removed = kept.skills.len() != before;
        (removed, removed)
    })
}

/// The MCP servers agents added that their files still set up.
pub fn servers(root: &Path) -> Vec<ServerRecord> {
    current(root).servers
}

/// The record of the server `name` in `file`, if an agent added it there
/// ([`ServerRecord::is_in`]).
pub fn server_in(root: &Path, file: &Path, name: &str) -> Option<ServerRecord> {
    servers(root)
        .into_iter()
        .find(|server| server.name == name && server.is_in(file))
}

/// Records a server an agent added, in place of an entry for the same name
/// in the same file. Its file is the real path its add opened.
pub fn record_server(root: &Path, record: ServerRecord) -> Result<(), String> {
    update(root, |kept| {
        kept.servers
            .retain(|server| !(server.file == record.file && server.name == record.name));
        kept.servers.push(record);
        ((), true)
    })
}

/// Drops the record of the server `name` in `file`. Says whether it had one.
pub fn forget_server(root: &Path, file: &Path, name: &str) -> Result<bool, String> {
    let real = real_path(file);
    update(root, |kept| {
        let before = kept.servers.len();
        kept.servers.retain(|server| {
            !((server.file == file || server.file == real) && server.name == name)
        });
        let removed = kept.servers.len() != before;
        (removed, removed)
    })
}

#[cfg(test)]
mod tests;
