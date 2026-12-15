//! The web page uploads files before sending a message. Arko streams each
//! file into `.<id>.part` under the project's `.arko/attachments` folder.
//! When complete, it renames the file without overwriting another file. A
//! message claims the uploads it names. Once sent, they become its
//! attachments ([`crate::attachments`]). Arko removes unsent uploads.
//!
//! The upload table owns each upload until the message goes out. State
//! changes take the table lock in a separate statement. Disk operations run
//! outside that lock.
//!
//! - Reserved counts the slot and bytes against the limits. Uploads
//!   progress through Receiving, Complete, and Claimed before leaving the
//!   table.
//! - Deleting keeps the entry while a separate task waits for pending
//!   writes and removes the files. Cleanup continues even if the caller
//!   stops waiting. If deletion fails, the entry stays Undeleted for a
//!   later retry.
//! - During shutdown the server refuses new uploads and removes released
//!   claims because the page can no longer send them.
//!
//! Arko holds the disk budget lock while checking free space and deciding
//! whether to proceed. A new upload must leave the minimum free space after
//! accounting for all uploads' remaining bytes. A write must leave that
//! space after accounting for other pending writes. Each server has its own
//! budget. Concurrent writes by another Arko process on the same disk can
//! bring free space below the minimum by roughly one write.
//!
//! When resuming an upload, `Upload-Offset` must match the current part
//! file length. The newest request takes precedence because the server may
//! still see an open connection after a phone disconnects and retries. A
//! request ends if no bytes arrive for [`STALL`].
//!
//! The writer slot holds the part file. Each request takes the slot's gate.
//! Disk steps run on the runtime's blocking pool and hold the gate until
//! they finish, even if the request is cancelled. The final step keeps the
//! file open through the rename and marks the upload Complete. After a
//! failure the upload can retry completion.
//!
//! Acquire the gate before the disk budget lock and both before the table
//! lock. Never wait for either while holding the table lock. A sweep only
//! tries to acquire the gate.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::body::Body;
use futures_util::StreamExt as _;
use tokio::sync::{OwnedMutexGuard, watch};

use super::protocol::{UploadState, size};
use crate::arko_dir::Folder;
use crate::attachments::{self, Attached, FOLDER, FileRef, IGNORE_TEXT, Kind};
use crate::lock;

/// The space that must stay free on the disk once a file is saved.
pub(super) const FREE_FLOOR: u64 = 2 << 30;

/// The most uploads that wait to be sent.
const MAX_UNSENT: usize = 32;

/// A request that sends no bytes for this long ends.
pub(super) const STALL: Duration = Duration::from_secs(20);

/// An unsent upload no request touched for this long is removed, and so is
/// a part file left this long by an Arko that stopped.
const ABANDONED: Duration = Duration::from_secs(24 * 60 * 60);

/// How much of a file its kind is read from.
const HEAD_BYTES: usize = 64 * 1024;

/// The bytes a request gathers before it writes them.
const WRITE_BYTES: usize = 256 * 1024;

/// Why the page's files aren't taken on a system other than Linux and
/// macOS. Its file operations check a path, then open or replace what's
/// there, which a link swapped in between could lead elsewhere.
pub(super) const UNSUPPORTED: &str = "This Arko takes files from the page on Linux and macOS.";

/// Why an upload's request didn't do what it asked.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The file is over the size limit, or more came than its size.
    TooLarge(String),
    /// The disk lacks the room.
    NoSpace(String),
    /// The project's folder can't be made or written.
    Unwritable(String),
    /// Too many uploads wait to be sent.
    TooMany(String),
    /// No such upload, or it was removed.
    Gone(String),
    /// A message is sending it.
    Claimed(String),
    /// The request starts elsewhere than at what Arko holds, or a newer
    /// request took over. It holds this many bytes.
    Elsewhere(u64),
    /// The request sent no bytes for [`STALL`], or broke off. It holds
    /// this many bytes.
    Stalled(u64),
    Failed(String),
}

/// An upload's place in its life.
#[derive(Debug, Clone)]
enum State {
    /// Its slot and bytes are held while its part file is made.
    Reserved,
    /// Its bytes come into its part file.
    Receiving,
    /// Whole and saved under its name.
    Complete(FileRef, Kind),
    /// A message with the claim this number names is sending it.
    Claimed(FileRef, Kind, u64),
    /// Its files are being removed, by a task of its own that takes it out
    /// of the table once they're gone. It holds the name of the file saved
    /// whole, when there is one.
    Deleting(Option<String>),
    /// Its files couldn't be removed. It stays, with the name of the file
    /// saved whole, so a later removal tries again.
    Undeleted(Option<String>),
}

impl State {
    /// The state of an upload whose files are to be removed, from this one.
    fn deleting(&self) -> State {
        State::Deleting(match self {
            State::Complete(file, _) | State::Claimed(file, ..) => Some(file.name.clone()),
            State::Deleting(saved) | State::Undeleted(saved) => saved.clone(),
            State::Reserved | State::Receiving => None,
        })
    }

    /// Whether it's being removed, or should have been.
    fn removed(&self) -> bool {
        matches!(self, State::Deleting(_) | State::Undeleted(_))
    }
}

/// An upload as the table holds it.
struct Entry {
    upload: Arc<Upload>,
    state: State,
    /// The bytes still to come, held against the disk's free space.
    reserved: u64,
    /// When a request last used it.
    touched: Instant,
}

/// The uploads, by ID, and whether the server has begun to stop. Behind an
/// `Arc`, so a disk step can record what it did.
type Table = Arc<Mutex<Ledger>>;

/// What the table holds. It reads as its entries.
#[derive(Default)]
struct Ledger {
    entries: HashMap<String, Entry>,
    /// Set once the server begins to stop. No upload is admitted from then
    /// on, and a claim released is removed.
    closing: bool,
}

impl std::ops::Deref for Ledger {
    type Target = HashMap<String, Entry>;

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl std::ops::DerefMut for Ledger {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entries
    }
}

/// The uploads of one server, into the project `workspace`, whose folder
/// follows the settings in Arko's folder `root`.
pub(super) struct Uploads {
    workspace: PathBuf,
    root: PathBuf,
    table: Table,
    /// Held while the disk's free space is read and what was read decides
    /// an upload's admission or a write.
    budget: Arc<tokio::sync::Mutex<()>>,
    /// The bytes of the writes on their way to the disk, counted from
    /// before each starts until it lands.
    writing: Arc<AtomicU64>,
    /// Tells of an upload whose files are gone, out of the table.
    deleted: Arc<tokio::sync::Notify>,
    /// Numbers the messages' claims.
    claims: AtomicU64,
    /// Reads the free space on a disk, as [`free_bytes`] does (a test
    /// gives its own).
    free: fn(&Path) -> Option<u64>,
    #[cfg(test)]
    disk: tests::Disk,
}

/// What doesn't change of an upload.
struct Upload {
    /// The name it is saved under, when no file has it.
    name: String,
    size: u64,
    folder: Folder,
    part: String,
    /// The part file, from when it's made until the upload is whole. A
    /// request takes the gate for its disk steps.
    writer: Arc<tokio::sync::Mutex<Option<File>>>,
    /// The number of the newest request. An older one stops when it grows.
    newest: watch::Sender<u64>,
}

/// The files a message claimed, with their bytes when they may go to the
/// model. The claim is the message's until it is committed or released.
#[derive(Debug)]
pub(super) struct Claim {
    pub(super) number: u64,
    pub(super) files: Vec<Attached>,
}

impl Uploads {
    pub(super) fn new(workspace: PathBuf, root: PathBuf) -> Self {
        Uploads {
            workspace,
            root,
            table: Arc::new(Mutex::new(Ledger::default())),
            budget: Arc::new(tokio::sync::Mutex::new(())),
            writing: Arc::new(AtomicU64::new(0)),
            deleted: Arc::new(tokio::sync::Notify::new()),
            claims: AtomicU64::new(1),
            free: free_bytes,
            #[cfg(test)]
            disk: tests::DISK.with(std::cell::Cell::get),
        }
    }

    /// The project the files go in.
    pub(super) fn workspace(&self) -> &Path {
        &self.workspace
    }

    #[cfg(test)]
    fn with_free(mut self, free: fn(&Path) -> Option<u64>) -> Self {
        self.free = free;
        self
    }

    /// The upload `id` and its state now, touched. One being removed is
    /// gone.
    fn touch(&self, id: &str) -> Result<(Arc<Upload>, State), Refused> {
        let mut table = lock(&self.table);
        let entry = table
            .get_mut(id)
            .filter(|entry| !entry.state.removed())
            .ok_or_else(gone)?;
        entry.touched = Instant::now();
        Ok((entry.upload.clone(), entry.state.clone()))
    }

    /// The state of the upload `id` now, if it is still the upload
    /// `upload`.
    fn state_of(&self, id: &str, upload: &Arc<Upload>) -> Option<State> {
        let table = lock(&self.table);
        table
            .get(id)
            .filter(|entry| Arc::ptr_eq(&entry.upload, upload))
            .map(|entry| entry.state.clone())
    }

    /// Starts an upload of `size` bytes, from a file the browser names
    /// `name`, and gives its ID. Its slot among those waiting and its bytes
    /// are held from now on.
    pub(super) async fn create(&self, name: &str, size_bytes: u64) -> Result<String, Refused> {
        if cfg!(not(unix)) {
            return Err(Refused::Unwritable(UNSUPPORTED.into()));
        }
        let name = attachments::sanitize_name(name);
        if size_bytes > attachments::MAX_FILE_BYTES {
            return Err(Refused::TooLarge(format!(
                "{name} is {}, and a file can be {} at most.",
                size(size_bytes),
                size(attachments::MAX_FILE_BYTES)
            )));
        }
        self.remove_abandoned().await;
        let (workspace, root) = (self.workspace.clone(), self.root.clone());
        let opened = tokio::task::spawn_blocking(move || folder(&workspace, &root)).await;
        let folder = match opened {
            Ok(opened) => opened.map_err(|why| Refused::Unwritable(sentence(why)))?,
            Err(error) => return Err(Refused::Failed(format!("Couldn’t save {name} ({error})."))),
        };
        let id = super::random_token(16);
        let upload = Arc::new(Upload {
            part: format!(".{id}.part"),
            name,
            size: size_bytes,
            folder,
            writer: Arc::new(tokio::sync::Mutex::new(None)),
            newest: watch::Sender::new(0),
        });
        // (Taken before the upload is in the table, so a removal that finds
        // it waits for its part file.)
        let gate = upload.writer.clone().lock_owned().await;
        self.admit(&id, &upload).await?;
        // The step goes on if the request is cancelled, so the upload never
        // stays Reserved.
        let (table, made) = (self.table.clone(), id.clone());
        let ready = upload.clone();
        #[cfg(test)]
        let disk = self.disk;
        let done = tokio::task::spawn_blocking(move || {
            let mut slot = gate;
            #[cfg(test)]
            disk.step();
            let file = ready.folder.create_file(&ready.part);
            let mut table = lock(&table);
            let entry = table
                .get_mut(&made)
                .filter(|entry| Arc::ptr_eq(&entry.upload, &ready));
            match (file, entry) {
                (Ok(file), Some(entry)) if matches!(entry.state, State::Reserved) => {
                    *slot = Some(file);
                    entry.state = State::Receiving;
                    Ok(())
                }
                // (Its removal waits for this gate, then removes the file.)
                (Ok(file), _) => {
                    *slot = Some(file);
                    Err(gone())
                }
                (Err(error), entry) => {
                    if entry.is_some_and(|entry| matches!(entry.state, State::Reserved)) {
                        table.remove(&made);
                    }
                    Err(Refused::Unwritable(format!(
                        "Couldn’t write in {} ({}).",
                        ready.folder.path().display(),
                        crate::profiles::reason_of(&error)
                    )))
                }
            }
        })
        .await;
        match done {
            Ok(Ok(())) => Ok(id),
            Ok(Err(refused)) => Err(refused),
            Err(error) => {
                self.remove_where(|key, entry| key == id && matches!(entry.state, State::Reserved));
                Err(Refused::Failed(format!(
                    "Couldn’t save {} ({error}).",
                    upload.name
                )))
            }
        }
    }

    /// Holds a slot among the uploads waiting and `upload`'s bytes, as
    /// `id`, or says why not. The free space is read under the budget, after
    /// the bytes the uploads still need, so a write that lands in between
    /// counts twice rather than not at all. Both checks and the insert are
    /// one step, so uploads started at once can't pass the limits together.
    async fn admit(&self, id: &str, upload: &Arc<Upload>) -> Result<(), Refused> {
        let _budget = self.budget.lock().await;
        let held: u64 = {
            let table = lock(&self.table);
            table.values().map(|entry| entry.reserved).sum()
        };
        let (free, real) = (self.free, upload.folder.real().to_path_buf());
        let left = tokio::task::spawn_blocking(move || free(&real))
            .await
            .map_err(|error| {
                Refused::Failed(format!("Couldn’t save {} ({error}).", upload.name))
            })?;
        let mut table = lock(&self.table);
        if table.closing {
            return Err(Refused::Unwritable("Arko stopped taking files.".into()));
        }
        if table.len() >= MAX_UNSENT {
            return Err(Refused::TooMany(format!(
                "{} files wait to be sent. Send or remove some first.",
                table.len()
            )));
        }
        if let Some(left) = left
            && left < held.saturating_add(upload.size).saturating_add(FREE_FLOOR)
        {
            return Err(Refused::NoSpace(format!(
                "There isn’t room for {}. Arko keeps {} of the computer’s disk free.",
                upload.name,
                size(FREE_FLOOR)
            )));
        }
        table.insert(
            id.to_string(),
            Entry {
                upload: upload.clone(),
                state: State::Reserved,
                reserved: upload.size,
                touched: Instant::now(),
            },
        );
        Ok(())
    }

    /// Writes `body` into the upload `id` from `offset`, which must be what
    /// it holds, and saves the file once whole. It stops when a newer
    /// request for the upload comes, when [`STALL`] passes without bytes,
    /// or when more comes than the file's size.
    pub(super) async fn put(
        &self,
        id: &str,
        offset: u64,
        body: Body,
    ) -> Result<UploadState, Refused> {
        let (upload, _) = self.touch(id)?;
        let (mut newer, mine) = upload.take_over();
        let gate = upload.writer.clone().lock_owned().await;
        match self.state_of(id, &upload) {
            Some(State::Receiving) => {}
            Some(State::Complete(_, kind) | State::Claimed(_, kind, _)) => {
                return Ok(upload.state_now(upload.size, Some(kind)));
            }
            Some(State::Reserved | State::Deleting(_) | State::Undeleted(_)) | None => {
                return Err(gone());
            }
        }
        let (mut gate, held) = self.disk(gate, slot_length).await?;
        let mut received = held.map_err(|error| write_failed(&upload.name, &error))?;
        if *newer.borrow() > mine || offset != received {
            return Err(Refused::Elsewhere(received));
        }
        let mut waiting = Vec::new();
        let mut stream = body.into_data_stream();
        let ended = loop {
            let chunk = tokio::select! {
                chunk = tokio::time::timeout(STALL, stream.next()) => chunk,
                changed = newer.changed() => {
                    if changed.is_err() || *newer.borrow_and_update() > mine {
                        break End::TakenOver;
                    }
                    continue;
                }
            };
            let bytes = match chunk {
                Err(_) | Ok(Some(Err(_))) => break End::Stalled,
                Ok(None) => break End::Body,
                Ok(Some(Ok(bytes))) => bytes,
            };
            if received + (waiting.len() + bytes.len()) as u64 > upload.size {
                break End::TooLarge;
            }
            waiting.extend_from_slice(&bytes);
            if waiting.len() < WRITE_BYTES {
                continue;
            }
            let (back, written) = self
                .append(gate, id, &upload, std::mem::take(&mut waiting))
                .await?;
            gate = back;
            match written {
                Ok(written) => received += written,
                Err(error) => break End::Failed(error),
            }
        };
        // What came counts, whatever ended the request.
        let ended = match ended {
            End::Failed(error) => End::Failed(error),
            ended => {
                let (back, written) = self.append(gate, id, &upload, waiting).await?;
                gate = back;
                match written {
                    Ok(written) => {
                        received += written;
                        ended
                    }
                    Err(error) => End::Failed(error),
                }
            }
        };
        match ended {
            End::Body if received == upload.size => self.complete(gate, id, &upload).await,
            End::Body => Ok(upload.state_now(received, None)),
            End::TakenOver => Err(Refused::Elsewhere(received)),
            End::Stalled => Err(Refused::Stalled(received)),
            End::TooLarge => Err(Refused::TooLarge(format!(
                "More of {} came than its size. Attach it again.",
                upload.name
            ))),
            End::Failed(error) => Err(write_failed(&upload.name, &error)),
        }
    }

    /// Runs `work` on the writer's slot on the runtime's blocking pool,
    /// holding the gate, and gives the gate back with what it did. Cancelled
    /// while it runs, the step finishes and opens the gate itself.
    async fn disk<T: Send + 'static>(
        &self,
        mut gate: OwnedMutexGuard<Option<File>>,
        work: impl FnOnce(&mut Option<File>) -> std::io::Result<T> + Send + 'static,
    ) -> Result<(OwnedMutexGuard<Option<File>>, std::io::Result<T>), Refused> {
        tokio::task::spawn_blocking(move || {
            let done = work(&mut gate);
            (gate, done)
        })
        .await
        .map_err(|error| Refused::Failed(format!("Couldn’t save the file ({error}).")))
    }

    /// Writes `bytes` at the end of the upload `id`'s part file, when the
    /// disk keeps its floor after them and the other writes on their way,
    /// and counts them off its reservation. Gives the gate back with how
    /// many bytes it wrote.
    async fn append(
        &self,
        gate: OwnedMutexGuard<Option<File>>,
        id: &str,
        upload: &Upload,
        bytes: Vec<u8>,
    ) -> Result<(OwnedMutexGuard<Option<File>>, std::io::Result<u64>), Refused> {
        if bytes.is_empty() {
            return Ok((gate, Ok(0)));
        }
        let budget = self.budget.clone().lock_owned().await;
        let (table, id, free) = (self.table.clone(), id.to_string(), self.free);
        let writing = self.writing.clone();
        let folder = upload.folder.real().to_path_buf();
        #[cfg(test)]
        let disk = self.disk;
        let write = move |slot: &mut Option<File>| {
            use std::io::Write as _;
            let file = slot
                .as_mut()
                .ok_or_else(|| std::io::Error::other("the file is gone"))?;
            let written = bytes.len() as u64;
            // (The writes on their way are read before the disk, so one
            // that lands in between counts twice rather than not at all.)
            let on_their_way = writing.load(Ordering::SeqCst);
            if let Some(left) = free(&folder)
                && left
                    < FREE_FLOOR
                        .saturating_add(on_their_way)
                        .saturating_add(written)
            {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull));
            }
            let _charged = Charged::new(writing, written);
            drop(budget);
            #[cfg(test)]
            disk.step();
            file.write_all(&bytes)?;
            if let Some(entry) = lock(&table).get_mut(&id) {
                entry.reserved = entry.reserved.saturating_sub(written);
                entry.touched = Instant::now();
            }
            Ok(written)
        };
        #[cfg(test)]
        if disk.on_worker {
            let mut gate = gate;
            let done = write(&mut gate);
            return Ok((gate, done));
        }
        self.disk(gate, write).await
    }

    /// Saves the whole part file of the upload `id` under its name, or the
    /// first numbered one no file has, and records it as Complete, in one
    /// disk step. The part file stays open until it has its name, so a step
    /// that fails leaves the upload to complete again. If the upload is
    /// being removed meanwhile, the step removes the file it saved.
    async fn complete(
        &self,
        gate: OwnedMutexGuard<Option<File>>,
        id: &str,
        upload: &Arc<Upload>,
    ) -> Result<UploadState, Refused> {
        let (table, id, saving) = (self.table.clone(), id.to_string(), upload.clone());
        let (_gate, done) = self
            .disk(gate, move |slot| {
                if let Some(file) = slot.as_mut() {
                    file.sync_all()?;
                }
                let (file, kind) = saving.save()?;
                *slot = None;
                let unowned = {
                    let mut table = lock(&table);
                    match table
                        .get_mut(&id)
                        .filter(|entry| Arc::ptr_eq(&entry.upload, &saving))
                    {
                        Some(entry) if matches!(entry.state, State::Receiving) => {
                            entry.state = State::Complete(file, kind);
                            entry.reserved = 0;
                            entry.touched = Instant::now();
                            return Ok(Some(kind));
                        }
                        // (Its removal waits for this gate, then removes
                        // the file saved too.)
                        Some(Entry {
                            state: State::Deleting(saved),
                            ..
                        }) => {
                            *saved = Some(file.name);
                            None
                        }
                        _ => Some(file),
                    }
                };
                if let Some(file) = unowned
                    && let Err(error) = saving.folder.remove_file(&file.name)
                {
                    log::warn!("could not remove the upload {} ({error})", file.name);
                }
                Ok(None)
            })
            .await?;
        match done {
            Ok(Some(kind)) => Ok(upload.state_now(upload.size, Some(kind))),
            Ok(None) => Err(gone()),
            Err(error) => Err(write_failed(&upload.name, &error)),
        }
    }

    /// What the upload `id` holds. A request still writing it stops first,
    /// so the page can go on from there.
    pub(super) async fn state(&self, id: &str) -> Result<UploadState, Refused> {
        let (upload, _) = self.touch(id)?;
        let _ = upload.take_over();
        let gate = upload.writer.clone().lock_owned().await;
        match self.state_of(id, &upload) {
            Some(State::Receiving) => {}
            Some(State::Complete(_, kind) | State::Claimed(_, kind, _)) => {
                return Ok(upload.state_now(upload.size, Some(kind)));
            }
            Some(State::Reserved | State::Deleting(_) | State::Undeleted(_)) | None => {
                return Err(gone());
            }
        }
        let (_gate, held) = self.disk(gate, slot_length).await?;
        match held {
            Ok(held) => Ok(upload.state_now(held, None)),
            Err(error) => Err(write_failed(&upload.name, &error)),
        }
    }

    /// Removes the upload `id` and its file, unless a message is sending
    /// it, once no request is writing it, and says why when a file can't be
    /// removed. The removal runs as a task of its own, so it ends whether
    /// the caller waits or not.
    pub(super) async fn remove(&self, id: &str) -> Result<(), Refused> {
        let upload = {
            let mut table = lock(&self.table);
            let Some(entry) = table.get_mut(id) else {
                return Err(Refused::Gone("Arko no longer has this file.".into()));
            };
            match &entry.state {
                State::Claimed(file, ..) => {
                    return Err(Refused::Claimed(format!("{} is being sent.", file.name)));
                }
                State::Deleting(_) => return Ok(()),
                state => {
                    entry.state = state.deleting();
                    entry.upload.clone()
                }
            }
        };
        match self.discard(id.to_string(), upload).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(why)) => Err(Refused::Failed(why)),
            Err(error) => Err(Refused::Failed(format!(
                "Couldn’t remove the file ({error})."
            ))),
        }
    }

    /// Marks the uploads `pick` chooses Deleting, in one step, and hands
    /// each to a task of its own that removes it
    /// ([`discard`](Self::discard)). One a message is sending, or one
    /// already being removed, is never chosen.
    fn remove_where(&self, mut pick: impl FnMut(&str, &Entry) -> bool) -> Vec<Removal> {
        let marked: Vec<(String, Arc<Upload>)> = {
            let mut table = lock(&self.table);
            table
                .iter_mut()
                .filter(|(id, entry)| {
                    !matches!(entry.state, State::Claimed(..) | State::Deleting(_))
                        && pick(id, entry)
                })
                .map(|(id, entry)| {
                    entry.state = entry.state.deleting();
                    (id.clone(), entry.upload.clone())
                })
                .collect()
        };
        marked
            .into_iter()
            .map(|(id, upload)| self.discard(id, upload))
            .collect()
    }

    /// Removes the upload `id`, just marked Deleting, in a task of its own.
    /// The task stops the upload's requests, waits for the one writing it,
    /// and deletes its files, those the entry names once nothing writes
    /// them. Then it takes the entry out of the table, or leaves it
    /// Undeleted and gives the error when a file couldn't be deleted. It
    /// tries once, and goes on when its caller stops waiting.
    fn discard(&self, id: String, upload: Arc<Upload>) -> Removal {
        let (table, deleted) = (self.table.clone(), self.deleted.clone());
        tokio::spawn(async move {
            let _ = upload.take_over();
            let gate = upload.writer.clone().lock_owned().await;
            // (A completion may have saved the file meanwhile.)
            let saved = {
                let table = lock(&table);
                match table.get(&id) {
                    Some(Entry {
                        upload: theirs,
                        state: State::Deleting(saved),
                        ..
                    }) if Arc::ptr_eq(theirs, &upload) => saved.clone(),
                    _ => None,
                }
            };
            let (removing, names) = (upload.clone(), saved.clone());
            let removed = tokio::task::spawn_blocking(move || {
                let mut gate = gate;
                // (Closed before it's removed.)
                *gate = None;
                let mut failed = Ok(());
                for name in std::iter::once(removing.part.clone()).chain(names) {
                    match removing.folder.remove_file(&name) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            log::warn!("could not remove the upload {name} ({error})");
                            if failed.is_ok() {
                                failed = Err(format!(
                                    "Couldn’t remove {} ({}).",
                                    removing.folder.path().join(&name).display(),
                                    crate::profiles::reason_of(&error)
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                failed
            })
            .await
            .unwrap_or_else(|error| Err(format!("Couldn’t remove {} ({error}).", upload.name)));
            {
                let mut table = lock(&table);
                let ours = table
                    .get(&id)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.upload, &upload));
                match &removed {
                    Ok(()) if ours => {
                        table.remove(&id);
                    }
                    Err(_) if ours => {
                        if let Some(entry) = table.get_mut(&id) {
                            entry.state = State::Undeleted(saved);
                            entry.reserved = 0;
                            entry.touched = Instant::now();
                        }
                    }
                    _ => {}
                }
            }
            deleted.notify_waiters();
            removed
        })
    }

    /// Waits until no upload is being removed.
    async fn deletions_end(&self) {
        loop {
            let deleted = self.deleted.notified();
            tokio::pin!(deleted);
            deleted.as_mut().enable();
            let deleting = {
                let table = lock(&self.table);
                table
                    .values()
                    .any(|entry| matches!(entry.state, State::Deleting(_)))
            };
            if !deleting {
                return;
            }
            deleted.await;
        }
    }

    /// Claims the uploads `ids` for a message, all or none. Each must be
    /// whole, not claimed by another message, and named once. Their files
    /// come with their bytes when they may go to the model. The claim holds
    /// until [`commit`](Self::commit) or [`release`](Self::release).
    pub(super) async fn take(&self, ids: &[String]) -> Result<Claim, String> {
        if ids.len() > attachments::MAX_FILES {
            return Err(format!(
                "A message takes {} files at most. Remove some, and send them with another.",
                attachments::MAX_FILES
            ));
        }
        let number = self.claims.fetch_add(1, Ordering::Relaxed);
        let claimed = self.claim(ids, number)?;
        let read = tokio::task::spawn_blocking(move || {
            let mut remaining = attachments::MAX_RECORDING_BYTES;
            claimed
                .into_iter()
                .map(|(upload, file, kind)| read_for_send(&upload, file, kind, &mut remaining))
                .collect::<Result<Vec<_>, String>>()
        })
        .await
        .unwrap_or_else(|error| Err(format!("Couldn’t read the files ({error}).")));
        match read {
            Ok(files) => Ok(Claim { number, files }),
            Err(why) => {
                self.release(number);
                Err(why)
            }
        }
    }

    /// Marks the uploads `ids` Claimed by the claim `number`, in one step,
    /// or none of them when one can't be.
    fn claim(
        &self,
        ids: &[String],
        number: u64,
    ) -> Result<Vec<(Arc<Upload>, FileRef, Kind)>, String> {
        let mut table = lock(&self.table);
        let mut seen = HashSet::new();
        let mut claimed = Vec::new();
        for id in ids {
            let gone = || "Arko no longer has a file you attached. Attach it again.".to_string();
            let Some(entry) = table.get(id) else {
                return Err(gone());
            };
            if !seen.insert(id) {
                return Err(format!("{} is attached twice.", entry.upload.name));
            }
            match &entry.state {
                State::Complete(file, kind) => {
                    claimed.push((entry.upload.clone(), file.clone(), *kind))
                }
                State::Claimed(file, ..) => {
                    return Err(format!("{} is being sent with another message.", file.name));
                }
                State::Reserved | State::Receiving => {
                    return Err(format!("{} isn’t uploaded yet.", entry.upload.name));
                }
                State::Deleting(_) | State::Undeleted(_) => return Err(gone()),
            }
        }
        for (id, (_, file, kind)) in ids.iter().zip(&claimed) {
            if let Some(entry) = table.get_mut(id) {
                entry.state = State::Claimed(file.clone(), *kind, number);
                entry.touched = Instant::now();
            }
        }
        Ok(claimed)
    }

    /// The message of the claim `number` went, so its uploads are files of
    /// the project now.
    pub(super) fn commit(&self, number: u64) {
        lock(&self.table).retain(
            |_, entry| !matches!(entry.state, State::Claimed(.., claim) if claim == number),
        );
    }

    /// The message of the claim `number` didn't go, so its uploads wait to
    /// be sent again. Once the server has begun to stop, no page can send
    /// them again, so they're removed.
    pub(super) fn release(&self, number: u64) {
        let closing: Vec<(String, Arc<Upload>)> = {
            let mut table = lock(&self.table);
            let closing = table.closing;
            let mut removing = Vec::new();
            for (id, entry) in table.iter_mut() {
                let State::Claimed(file, kind, claim) = &entry.state else {
                    continue;
                };
                if *claim != number {
                    continue;
                }
                entry.state = if closing {
                    removing.push((id.clone(), entry.upload.clone()));
                    entry.state.deleting()
                } else {
                    State::Complete(file.clone(), *kind)
                };
                entry.touched = Instant::now();
            }
            removing
        };
        for (id, upload) in closing {
            drop(self.discard(id, upload));
        }
    }

    /// Removes every upload not being sent, with its file, as the server
    /// stops, and waits until every removal has ended. From then on no
    /// upload is admitted, and a claim released is removed.
    pub(super) async fn remove_unsent(&self) {
        lock(&self.table).closing = true;
        let _removing = self.remove_where(|_, _| true);
        self.deletions_end().await;
    }

    /// Removes the uploads no request touched for [`ABANDONED`], deciding
    /// and marking in one step from each as it is then, and tries again
    /// those whose files couldn't be removed. One a request is writing
    /// stays.
    async fn remove_abandoned(&self) {
        let now = Instant::now();
        let removing = self.remove_where(|_, entry| {
            (matches!(entry.state, State::Undeleted(_))
                || now.duration_since(entry.touched) > ABANDONED)
                && entry.upload.writer.try_lock().is_ok()
        });
        futures_util::future::join_all(removing).await;
    }
}

/// A removal's task, which ends with the error when a file couldn't be
/// removed.
type Removal = tokio::task::JoinHandle<Result<(), String>>;

/// Bytes counted with the writes on their way to the disk, until dropped.
struct Charged {
    writing: Arc<AtomicU64>,
    bytes: u64,
}

impl Charged {
    fn new(writing: Arc<AtomicU64>, bytes: u64) -> Self {
        writing.fetch_add(bytes, Ordering::SeqCst);
        Charged { writing, bytes }
    }
}

impl Drop for Charged {
    fn drop(&mut self) {
        self.writing.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// How a request's bytes stopped coming.
enum End {
    Body,
    TakenOver,
    Stalled,
    TooLarge,
    Failed(std::io::Error),
}

impl Upload {
    /// Makes this request the newest, which stops an older one, and gives
    /// what tells of a newer one and this one's number. The number is taken
    /// in the same step that raises it, so no two requests share one.
    fn take_over(&self) -> (watch::Receiver<u64>, u64) {
        let newer = self.newest.subscribe();
        let mut mine = 0;
        self.newest.send_modify(|newest| {
            *newest += 1;
            mine = *newest;
        });
        (newer, mine)
    }

    fn state_now(&self, received: u64, kind: Option<Kind>) -> UploadState {
        UploadState {
            received,
            size: self.size,
            done: kind.is_some(),
            kind,
        }
    }

    /// Renames the whole part file to the upload's name, or the first
    /// numbered one no file has, with its type, its kind, and a text's
    /// lines. Blocks.
    fn save(&self) -> std::io::Result<(FileRef, Kind)> {
        let (kind, mime, lines) = self.kind()?;
        let mut name = self.name.clone();
        for n in 2.. {
            match self.folder.rename_new(&self.part, &name) {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => {
                    name = attachments::numbered_name(&self.name, n);
                }
                Err(error) => return Err(error),
            }
        }
        let file = FileRef {
            path: self.folder.path().join(&name),
            name,
            mime: mime.to_string(),
            bytes: self.size,
            lines: (kind == Kind::Text).then_some(lines),
        };
        Ok((file, kind))
    }

    /// The part file's kind and type, from its first [`HEAD_BYTES`], and a
    /// text's lines. Blocks.
    fn kind(&self) -> std::io::Result<(Kind, &'static str, u64)> {
        use std::io::Read as _;
        let mut file = self.folder.open_file(&self.part)?;
        let mut head = Vec::with_capacity(HEAD_BYTES);
        (&mut file).take(HEAD_BYTES as u64).read_to_end(&mut head)?;
        let (kind, mime) = attachments::sniff(&head, &self.name);
        if kind != Kind::Text {
            return Ok((kind, mime, 0));
        }
        let breaks = |bytes: &[u8]| bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
        let (mut lines, mut last) = (breaks(&head), head.last().copied());
        let mut buffer = vec![0; HEAD_BYTES];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            lines += breaks(&buffer[..read]);
            last = Some(buffer[read - 1]);
        }
        // A last line without a line break counts too.
        Ok((
            kind,
            mime,
            lines + u64::from(last.is_some_and(|last| last != b'\n')),
        ))
    }
}

/// The length of the part file in `slot`.
fn slot_length(slot: &mut Option<File>) -> std::io::Result<u64> {
    let file = slot
        .as_ref()
        .ok_or_else(|| std::io::Error::other("the file is gone"))?;
    Ok(file.metadata()?.len())
}

/// The file `file` of `upload` as a message sends it, with its bytes when
/// they may go to the model, read from one handle opened without following
/// a link. A file whose length, kind, or type is no longer what was recorded
/// (an agent may edit it) isn't sent, and no more than its recorded length
/// is read. Blocks.
fn read_for_send(
    upload: &Upload,
    file: FileRef,
    kind: Kind,
    remaining: &mut u64,
) -> Result<Attached, String> {
    use std::io::Read as _;
    let unreadable = |error: std::io::Error| {
        format!(
            "Couldn’t read {} ({}).",
            file.path.display(),
            crate::profiles::reason_of(&error)
        )
    };
    let changed = || {
        format!(
            "{} changed since it was attached. Attach it again.",
            file.name
        )
    };
    let mut opened = upload.folder.open_file(&file.name).map_err(unreadable)?;
    if opened.metadata().map_err(unreadable)?.len() != file.bytes {
        return Err(changed());
    }
    let most = match kind {
        Kind::Image => attachments::MAX_IMAGE_BYTES,
        Kind::Text => attachments::INLINE_MAX_BYTES as u64,
        Kind::File => 0,
    };
    let whole = file.bytes <= most;
    let wanted = if whole {
        file.bytes
    } else {
        file.bytes.min(HEAD_BYTES as u64)
    };
    let mut bytes = Vec::new();
    // (Read whole, one byte past the length tells of a file that grew
    // meanwhile.)
    (&mut opened)
        .take(wanted + u64::from(whole))
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    let head = &bytes[..bytes.len().min(HEAD_BYTES)];
    if bytes.len() as u64 != wanted
        || attachments::sniff(head, &file.name) != (kind, file.mime.as_str())
    {
        return Err(changed());
    }
    let mut recording = None;
    if kind == Kind::File
        && let Some((media, mime)) = arko_ai::media::Kind::sniff(head, &file.name)
    {
        let limit = match media {
            arko_ai::media::Kind::Audio => arko_ai::media::MAX_AUDIO_BYTES as u64,
            arko_ai::media::Kind::Video => attachments::MAX_VIDEO_BYTES,
        };
        if file.bytes <= limit.min(*remaining) {
            let snapshot =
                arko_ai::Recording::from_reader(head.chain(opened), mime, file.bytes as usize)
                    .map_err(unreadable)?;
            if snapshot.len() as u64 != file.bytes {
                return Err(changed());
            }
            *remaining -= file.bytes;
            recording = Some(snapshot);
        }
    }
    Ok(Attached {
        recording,
        content: whole.then(|| Arc::from(bytes)),
        file,
        kind,
    })
}

fn gone() -> Refused {
    Refused::Gone("Arko no longer has this file. Attach it again.".into())
}

fn write_failed(name: &str, error: &std::io::Error) -> Refused {
    if error.kind() == std::io::ErrorKind::StorageFull {
        return Refused::NoSpace("The computer’s disk is full.".into());
    }
    Refused::Failed(format!(
        "Couldn’t save {name} ({}).",
        crate::profiles::reason_of(error)
    ))
}

/// `words` ending with a full stop.
fn sentence(words: String) -> String {
    if words.ends_with('.') {
        words
    } else {
        format!("{words}.")
    }
}

/// The project `workspace`'s attachments folder, made as the `.arko`
/// folders of other project files are ([`crate::arko_dir::ensure_in`],
/// which follows the setting in Arko's folder `root`), with a `.gitignore`
/// of its own whenever it has none. Refuses a `.arko` or an `attachments`
/// that is a link. It reads and writes files, so call it off the runtime.
pub(super) fn folder(workspace: &Path, root: &Path) -> Result<Folder, String> {
    let folder = crate::arko_dir::ensure_in(workspace, root, FOLDER)?;
    if folder
        .entry(crate::arko_dir::IGNORE_FILE)
        .is_ok_and(|entry| entry.is_some())
    {
        return Ok(folder);
    }
    match folder.create_whole(crate::arko_dir::IGNORE_FILE, IGNORE_TEXT.as_bytes()) {
        Ok(()) => Ok(folder),
        // (Whatever is there, a file the user edited too, stays.)
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(folder),
        Err(error) => Err(format!(
            "Couldn't write {} ({})",
            folder.path().join(crate::arko_dir::IGNORE_FILE).display(),
            crate::profiles::reason_of(&error)
        )),
    }
}

/// The project `workspace`'s attachments folder, when there is one. Refuses
/// a link as [`folder`] does.
pub(super) fn existing_folder(workspace: &Path) -> Result<Option<Folder>, String> {
    crate::arko_dir::open_in(workspace, &[crate::arko_dir::DIR, FOLDER], false)
}

/// The bytes this user may still write on the disk that holds `path`, or
/// `None` when the system doesn't say.
pub(super) fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `statvfs` is plain data, which zeroes make valid.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` is a C string, and `stats` is ours to write.
        if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
            return None;
        }
        #[allow(clippy::useless_conversion)]
        Some(u64::from(stats.f_bavail).saturating_mul(u64::from(stats.f_frsize)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        // SAFETY: `wide` ends with a NUL, `free` is ours to write, and the
        // totals not asked for are null.
        let done = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (done != 0).then_some(free)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// Removes the part files an Arko left in the project `workspace`'s
/// attachments folder more than [`ABANDONED`] ago. A newer one may be
/// another session's upload. Blocks.
pub(super) fn remove_left_parts(workspace: &Path) {
    let Ok(Some(folder)) = existing_folder(workspace) else {
        return;
    };
    let Ok(names) = folder.names() else {
        return;
    };
    let now = SystemTime::now();
    for name in names {
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with('.') && name.ends_with(".part")) {
            continue;
        }
        let old = folder
            .open_file(name)
            .and_then(|file| file.metadata())
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() > ABANDONED);
        if old {
            let _ = folder.remove_file(name);
        }
    }
}

#[cfg(test)]
#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// How a test's disk writes. Each write and each part file made first
    /// waits `delay`, and a step made on the `worker` thread is recorded.
    /// With `on_worker` a write runs on the runtime's worker that asked, as
    /// a blocking write would.
    #[derive(Debug, Clone, Copy, Default)]
    pub(crate) struct Disk {
        pub delay: Duration,
        pub on_worker: bool,
        pub worker: Option<std::thread::ThreadId>,
    }

    /// The workers a disk step was made on.
    static STEPPED_ON: Mutex<Vec<std::thread::ThreadId>> = Mutex::new(Vec::new());

    impl Disk {
        /// What the disk does at a step, before the step itself.
        pub(crate) fn step(self) {
            std::thread::sleep(self.delay);
            let here = std::thread::current().id();
            if self.worker == Some(here) {
                lock(&STEPPED_ON).push(here);
            }
        }
    }

    thread_local! {
        /// The disk of the uploads made on this thread, for a test of a
        /// whole server.
        pub(crate) static DISK: std::cell::Cell<Disk> = const {
            std::cell::Cell::new(Disk {
                delay: Duration::ZERO,
                on_worker: false,
                worker: None,
            })
        };
    }

    /// Uploads whose disk takes `ms` for each write and each part file made.
    fn slow(store: Uploads, ms: u64) -> Arc<Uploads> {
        Arc::new(Uploads {
            disk: Disk {
                delay: Duration::from_millis(ms),
                ..Disk::default()
            },
            ..store
        })
    }

    /// The names in `work`'s attachments folder once they're `wanted`, or
    /// after five seconds.
    async fn names_once(work: &Path, wanted: &[&str]) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let now = names(work);
            if now == wanted || Instant::now() > until {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A removal whose caller goes while a write it waits for goes on (a
    /// DELETE whose connection drops) still removes the part file once the
    /// write ends, and the upload is gone from then on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_removal_whose_caller_goes_still_removes_the_part() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let store = slow(store, 500);
        let id = store.create("video.mp4", 600_000).await.unwrap();
        let writing = tokio::spawn({
            let (store, id) = (store.clone(), id.clone());
            async move { store.put(&id, 0, stalled(&data(300_000))).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let removing = tokio::spawn({
            let (store, id) = (store.clone(), id.clone());
            async move { store.remove(&id).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        removing.abort();
        let _ = removing.await;
        assert!(matches!(store.state(&id).await, Err(Refused::Gone(_))));
        let _ = tokio::time::timeout(Duration::from_secs(5), writing)
            .await
            .unwrap();
        assert_eq!(names_once(&work, &[".gitignore"]).await, [".gitignore"]);
    }

    /// A stop whose caller goes while writes go on still removes every
    /// unsent file once they end.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stop_whose_caller_goes_still_removes_every_part() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let store = slow(store, 500);
        let mut writing = Vec::new();
        for name in ["a.mp4", "b.mp4"] {
            let id = store.create(name, 600_000).await.unwrap();
            writing.push(tokio::spawn({
                let store = store.clone();
                async move { store.put(&id, 0, stalled(&data(300_000))).await }
            }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let stopping = tokio::spawn({
            let store = store.clone();
            async move { store.remove_unsent().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        stopping.abort();
        let _ = stopping.await;
        for writing in writing {
            let _ = tokio::time::timeout(Duration::from_secs(5), writing)
                .await
                .unwrap();
        }
        assert_eq!(names_once(&work, &[".gitignore"]).await, [".gitignore"]);
    }

    /// A sweep of old uploads dropped after its first step still removes
    /// every one it chose.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sweep_dropped_midway_still_removes_every_old_upload() {
        use futures_util::FutureExt as _;
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        for name in ["a.bin", "b.bin", "c.bin"] {
            let id = store.create(name, 1).await.unwrap();
            store.put(&id, 0, whole(&[0])).await.unwrap();
        }
        for entry in lock(&store.table).values_mut() {
            entry.touched = Instant::now() - ABANDONED - Duration::from_secs(1);
        }
        assert!(store.remove_abandoned().now_or_never().is_none());
        assert_eq!(names_once(&work, &[".gitignore"]).await, [".gitignore"]);
    }

    /// A stop while an upload's part file is still being made removes the
    /// file once it's made, and the upload is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stop_while_a_part_file_is_made_removes_it() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let store = slow(store, 300);
        let creating = tokio::spawn({
            let store = store.clone();
            async move { store.create("a.bin", 10).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        store.remove_unsent().await;
        let created = creating.await.unwrap();
        assert!(matches!(created, Err(Refused::Gone(_))), "{created:?}");
        assert_eq!(names_once(&work, &[".gitignore"]).await, [".gitignore"]);
    }

    /// A save that fails (the folder can't be written for a moment) leaves
    /// the upload whole and open, and it's saved when asked again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_save_is_saved_when_asked_again() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let bytes = data(300_000);
        let id = store.create("video.mp4", 300_000).await.unwrap();
        let folder = folder_of(&work);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let saved = store.put(&id, 0, whole(&bytes)).await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        // (Root may write anywhere.)
        if saved.is_ok() {
            return;
        }
        let state = store.state(&id).await.unwrap();
        assert_eq!((state.received, state.done), (300_000, false));
        assert!(store.put(&id, 300_000, whole(&[])).await.unwrap().done);
        assert_eq!(std::fs::read(folder.join("video.mp4")).unwrap(), bytes);
        assert_eq!(names(&work), [".gitignore", "video.mp4"]);
    }

    /// A removal whose files can't be deleted says why and keeps the
    /// upload, and the next DELETE or the stop tries again.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_that_fails_says_why_and_is_tried_again() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let mut ids = Vec::new();
        for name in ["again.bin", "at-stop.bin"] {
            let id = store.create(name, 1).await.unwrap();
            store.put(&id, 0, whole(&[0])).await.unwrap();
            ids.push(id);
        }
        let folder = folder_of(&work);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        // (Root may delete anywhere.)
        if std::fs::write(folder.join("root"), b"").is_ok() {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let mut removed = Vec::new();
        for id in &ids {
            removed.push(store.remove(id).await);
        }
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        for removed in removed {
            let Err(Refused::Failed(why)) = removed else {
                panic!("{removed:?}");
            };
            assert!(why.starts_with("Couldn’t remove"), "{why}");
        }
        assert_eq!(names(&work), [".gitignore", "again.bin", "at-stop.bin"]);
        // Requests treat it as gone meanwhile.
        assert!(matches!(store.state(&ids[0]).await, Err(Refused::Gone(_))));
        assert!(store.take(std::slice::from_ref(&ids[0])).await.is_err());
        store.remove(&ids[0]).await.unwrap();
        assert_eq!(names(&work), [".gitignore", "at-stop.bin"]);
        store.remove_unsent().await;
        assert_eq!(names(&work), [".gitignore"]);
        assert!(lock(&store.table).is_empty());
    }

    /// A message refused once the server began to stop takes its file
    /// along, and one sent keeps it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_refused_after_the_stop_takes_its_file_along() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let mut claims = Vec::new();
        for name in ["refused.bin", "sent.bin"] {
            let id = store.create(name, 1).await.unwrap();
            store.put(&id, 0, whole(&[0])).await.unwrap();
            claims.push(store.take(std::slice::from_ref(&id)).await.unwrap());
        }
        store.remove_unsent().await;
        store.release(claims[0].number);
        store.commit(claims[1].number);
        assert_eq!(
            names_once(&work, &[".gitignore", "sent.bin"]).await,
            [".gitignore", "sent.bin"]
        );
    }

    /// No upload starts once the server began to stop.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_upload_starts_once_the_server_stops() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        store.create("a.bin", 1).await.unwrap();
        store.remove_unsent().await;
        assert_eq!(
            store.create("b.bin", 1).await,
            Err(Refused::Unwritable("Arko stopped taking files.".into()))
        );
        assert_eq!(names(&work), [".gitignore"]);
    }

    static STALE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static STALE_SAMPLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static STALE_GO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static STALE_LEFT: AtomicU64 = AtomicU64::new(FREE_FLOOR + 100);

    /// The free space as [`STALE_LEFT`] has it when asked. The second
    /// reading is given only once [`STALE_GO`] lets it go, or after a
    /// second.
    fn stale_free(_: &Path) -> Option<u64> {
        let sampled = STALE_LEFT.load(Ordering::SeqCst);
        if STALE_CALLS.fetch_add(1, Ordering::SeqCst) == 1 {
            STALE_SAMPLED.store(true, Ordering::SeqCst);
            let until = Instant::now() + Duration::from_secs(1);
            while !STALE_GO.load(Ordering::SeqCst) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Some(sampled)
    }

    /// An upload admitted on a reading of the disk taken before another
    /// upload's bytes landed still counts those bytes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_old_reading_of_the_disk_counts_the_bytes_written_since() {
        let temp = tempfile::tempdir().unwrap();
        let (store, _) = uploads(temp.path());
        let store = Arc::new(store.with_free(stale_free));
        let first = store.create("first.bin", 60).await.unwrap();
        let second = tokio::spawn({
            let store = store.clone();
            async move { store.create("second.bin", 60).await }
        });
        while !STALE_SAMPLED.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // The second has read the disk. The first writes its 60 bytes, and
        // they leave its reservation.
        store.put(&first, 0, whole(&data(60))).await.unwrap();
        STALE_LEFT.store(FREE_FLOOR + 40, Ordering::SeqCst);
        STALE_GO.store(true, Ordering::SeqCst);
        let admitted = second.await.unwrap();
        assert!(
            matches!(admitted, Err(Refused::NoSpace(_))),
            "60 bytes were let in with 40 left above the floor: {admitted:?}"
        );
    }

    static RACE_WRITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static RACE_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// 120 bytes above the floor, until [`RACE_WRITING`]. Then another
    /// program has taken 60 of them, and the files in `path` take the rest.
    /// Each reading then waits (up to half a second) for a second one.
    fn race_free(path: &Path) -> Option<u64> {
        if !RACE_WRITING.load(Ordering::SeqCst) {
            return Some(FREE_FLOOR + 120);
        }
        let used = held_bytes(path);
        RACE_READS.fetch_add(1, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_millis(500);
        while RACE_READS.load(Ordering::SeqCst) < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        Some((FREE_FLOOR + 60).saturating_sub(used))
    }

    /// The bytes of the files in the attachments folder `path`. When a file
    /// is renamed while they're counted, as a finished upload's part file
    /// is, they're counted again.
    fn held_bytes(path: &Path) -> u64 {
        loop {
            let lengths: std::io::Result<Vec<u64>> = std::fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_name() != ".gitignore")
                .map(|entry| entry.metadata().map(|metadata| metadata.len()))
                .collect();
            match lengths {
                Ok(lengths) => return lengths.iter().sum(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    /// Two writes at once can't both use the room left above the floor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn writes_at_once_keep_the_floor_together() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let store = Arc::new(store.with_free(race_free));
        let first = store.create("first.bin", 60).await.unwrap();
        let second = store.create("second.bin", 60).await.unwrap();
        RACE_WRITING.store(true, Ordering::SeqCst);
        let puts: Vec<_> = [first, second]
            .into_iter()
            .map(|id| {
                let store = store.clone();
                tokio::spawn(async move { store.put(&id, 0, whole(&data(60))).await })
            })
            .collect();
        let mut refused = 0;
        for put in puts {
            if put.await.unwrap() == Err(Refused::NoSpace("The computer’s disk is full.".into()))
            {
                refused += 1;
            }
        }
        let used = held_bytes(&folder_of(&work));
        assert!(
            used <= 60,
            "the writes took {used} bytes, with 60 above the floor"
        );
        assert_eq!(refused, 1);
    }

    fn uploads(temp: &Path) -> (Uploads, PathBuf) {
        let work = temp.join("work");
        std::fs::create_dir_all(&work).unwrap();
        (Uploads::new(work.clone(), temp.join("arko")), work)
    }

    fn folder_of(work: &Path) -> PathBuf {
        work.join(".arko").join(FOLDER)
    }

    /// Bytes that aren't text.
    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn whole(bytes: &[u8]) -> Body {
        Body::from(bytes.to_vec())
    }

    /// A body of `chunks`, each as it comes.
    fn chunks(chunks: Vec<Vec<u8>>) -> Body {
        let chunks = chunks
            .into_iter()
            .map(|chunk| Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk)));
        Body::from_stream(futures_util::stream::iter(chunks.collect::<Vec<_>>()))
    }

    /// A body that sends `bytes`, then breaks off.
    fn cut(bytes: &[u8]) -> Body {
        let chunks = vec![
            Ok(axum::body::Bytes::from(bytes.to_vec())),
            Err(std::io::Error::other("the connection broke")),
        ];
        Body::from_stream(futures_util::stream::iter(chunks))
    }

    /// A body that sends `bytes`, then nothing more and no end.
    fn stalled(bytes: &[u8]) -> Body {
        let first = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(
            axum::body::Bytes::from(bytes.to_vec()),
        )]);
        Body::from_stream(first.chain(futures_util::stream::pending()))
    }

    fn sha(bytes: &[u8]) -> Vec<u8> {
        use sha2::Digest as _;
        sha2::Sha256::digest(bytes).to_vec()
    }

    fn names(work: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder_of(work))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A whole file goes under its own name, for its owner alone, and no
    /// part file is left.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_whole_file_is_saved_under_its_name() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let bytes = data(700_000);
        let id = uploads
            .create("../../x/RPReplay.MP4", bytes.len() as u64)
            .await
            .unwrap();
        let state = uploads.put(&id, 0, whole(&bytes)).await.unwrap();
        assert_eq!(
            state,
            UploadState {
                received: 700_000,
                size: 700_000,
                done: true,
                kind: Some(Kind::File),
            }
        );
        let saved = folder_of(&work).join("RPReplay.MP4");
        assert_eq!(std::fs::read(&saved).unwrap(), bytes);
        assert_eq!(names(&work), [".gitignore", "RPReplay.MP4"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&saved).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Asked again, it says the same.
        assert_eq!(uploads.state(&id).await.unwrap(), state);
        assert_eq!(uploads.put(&id, 0, whole(b"")).await.unwrap(), state);
    }

    /// An upload whose connection broke goes on from what Arko holds,
    /// and only from there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_broken_upload_goes_on_from_what_arko_holds() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let bytes = data(1_000_000);
        let id = uploads
            .create("screen.mov", bytes.len() as u64)
            .await
            .unwrap();
        let first = 600_000;
        let broke = uploads.put(&id, 0, cut(&bytes[..first])).await;
        assert_eq!(broke, Err(Refused::Stalled(first as u64)));
        assert_eq!(uploads.state(&id).await.unwrap().received, first as u64);
        assert_eq!(
            uploads.put(&id, 0, whole(&bytes)).await,
            Err(Refused::Elsewhere(first as u64))
        );
        let state = uploads
            .put(&id, first as u64, whole(&bytes[first..]))
            .await
            .unwrap();
        assert!(state.done);
        let saved = std::fs::read(folder_of(&work).join("screen.mov")).unwrap();
        assert_eq!(sha(&saved), sha(&bytes));
    }

    /// A request still waiting on a dropped connection ends as soon as a
    /// newer one asks, and what it got counts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_newest_request_takes_over_from_a_stalled_one() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let uploads = Arc::new(uploads);
        let bytes = data(300_000);
        let id = uploads.create("a.bin", bytes.len() as u64).await.unwrap();
        let first = 100_000;
        let old = tokio::spawn({
            let (uploads, id, bytes) = (uploads.clone(), id.clone(), bytes.clone());
            async move { uploads.put(&id, 0, stalled(&bytes[..first])).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = Instant::now();
        let state = uploads.state(&id).await.unwrap();
        assert_eq!(state.received, first as u64);
        assert_eq!(old.await.unwrap(), Err(Refused::Elsewhere(first as u64)));
        let done = uploads
            .put(&id, first as u64, whole(&bytes[first..]))
            .await
            .unwrap();
        assert!(done.done);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            std::fs::read(folder_of(&work).join("a.bin")).unwrap(),
            bytes
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_over_its_size_or_the_limit_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let refused = uploads.create("huge.mov", (1 << 30) + 1).await.unwrap_err();
        assert_eq!(
            refused,
            Refused::TooLarge("huge.mov is 1.0 GB, and a file can be 1.0 GB at most.".into())
        );
        assert!(!folder_of(&work).exists(), "nothing is made for it");
        let id = uploads.create("a.bin", 10).await.unwrap();
        let refused = uploads.put(&id, 0, whole(&data(11))).await.unwrap_err();
        assert!(matches!(refused, Refused::TooLarge(_)), "{refused:?}");
        assert_eq!(uploads.state(&id).await.unwrap().received, 0);
    }

    /// A file that would leave less than the floor free is refused before
    /// any of it comes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_with_no_room_on_the_disk_is_refused_first() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let uploads = uploads.with_free(|_| Some(FREE_FLOOR + 50));
        assert!(uploads.create("small.txt", 50).await.is_ok());
        let refused = uploads.create("large.mov", 51).await.unwrap_err();
        assert_eq!(
            refused,
            Refused::NoSpace(
                "There isn’t room for large.mov. Arko keeps 2.0 GB of the computer’s disk free."
                    .into()
            )
        );
        assert_eq!(names(&work).len(), 2, "{:?}", names(&work));
    }

    /// Files of one name get the next free number, never one over another.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn files_of_one_name_never_replace_each_other() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let uploads = Arc::new(uploads);
        std::fs::create_dir_all(folder_of(&work)).unwrap();
        std::fs::write(folder_of(&work).join("image.jpg"), b"kept").unwrap();
        let tasks: Vec<_> = (0..8u8)
            .map(|n| {
                let uploads = uploads.clone();
                tokio::spawn(async move {
                    let bytes = vec![0xFF, 0xD8, 0xFF, n];
                    let id = uploads.create("image.jpg", 4).await.unwrap();
                    uploads.put(&id, 0, whole(&bytes)).await.unwrap();
                    let taken = uploads.take(std::slice::from_ref(&id)).await.unwrap();
                    (n, taken.files[0].file.name.clone())
                })
            })
            .collect();
        let mut saved = Vec::new();
        for task in tasks {
            let (n, name) = task.await.unwrap();
            let bytes = std::fs::read(folder_of(&work).join(&name)).unwrap();
            assert_eq!(bytes, [0xFF, 0xD8, 0xFF, n], "{name}");
            saved.push(name);
        }
        saved.sort();
        let mut wanted: Vec<String> = (2..=9).map(|n| format!("image-{n}.jpg")).collect();
        wanted.sort();
        assert_eq!(saved, wanted);
        assert_eq!(
            std::fs::read(folder_of(&work).join("image.jpg")).unwrap(),
            b"kept"
        );
    }

    /// A PNG of one pixel.
    fn pixel() -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recording_snapshots_include_the_body_and_survive_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, _) = uploads(temp.path());
        let mut video = vec![0; HEAD_BYTES + 2048];
        video[..12].copy_from_slice(b"....ftypisom");
        let mut ids = Vec::new();
        for (name, bytes) in [("clip.txt", &video[..]), ("sound.wav", b"RIFF....WAVE")] {
            let id = uploads.create(name, bytes.len() as u64).await.unwrap();
            uploads.put(&id, 0, whole(bytes)).await.unwrap();
            ids.push(id);
        }
        let claim = uploads.take(&ids).await.unwrap();
        for (file, expected) in claim.files.iter().zip([&video[..], b"RIFF....WAVE"]) {
            assert!(file.content.is_none());
            std::fs::write(&file.file.path, b"different").unwrap();
            let snapshot = file.recording.as_ref().unwrap();
            assert_eq!(snapshot.read().await.unwrap(), expected);
            assert_eq!(snapshot.mime_type(), file.file.mime);
        }
    }

    /// The bytes of an image and of a short text go with a message, and a
    /// text's lines are counted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_takes_the_bytes_that_may_reach_the_model() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, _work) = uploads(temp.path());
        let mut ids = Vec::new();
        for (name, bytes) in [
            ("bug.png", pixel()),
            ("notes.md", b"# Notes\nOne more line".to_vec()),
            ("RPReplay.MP4", data(5_000)),
        ] {
            let id = uploads.create(name, bytes.len() as u64).await.unwrap();
            uploads.put(&id, 0, whole(&bytes)).await.unwrap();
            ids.push(id);
        }
        let claim = uploads.take(&ids).await.unwrap();
        let taken = &claim.files;
        assert_eq!(taken[0].kind, Kind::Image);
        assert_eq!(taken[0].file.mime, "image/png");
        assert_eq!(taken[0].content.as_deref(), Some(&pixel()[..]));
        assert_eq!(taken[1].kind, Kind::Text);
        assert_eq!(taken[1].file.lines, Some(2));
        assert_eq!(
            taken[1].content.as_deref(),
            Some(&b"# Notes\nOne more line"[..])
        );
        assert_eq!(taken[2].kind, Kind::File);
        assert_eq!(taken[2].file.lines, None);
        assert_eq!(taken[2].content, None);
        // Claimed, they can't go with another message until released, and
        // they stay once sent.
        assert!(uploads.take(&ids).await.is_err());
        uploads.release(claim.number);
        let again = uploads.take(&ids).await.unwrap();
        uploads.commit(again.number);
        uploads.remove_unsent().await;
        assert!(uploads.take(&ids).await.is_err());
        assert!(taken.iter().all(|attached| attached.file.path.is_file()));
    }

    /// Checks that a file changed after upload cannot be read past its
    /// saved size or sent as the original. Arko refuses the message and
    /// leaves the upload available for another attempt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_changed_since_its_upload_isnt_sent() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let id = uploads.create("small.txt", 1).await.unwrap();
        uploads.put(&id, 0, whole(b"x")).await.unwrap();
        let saved = folder_of(&work).join("small.txt");
        std::fs::write(&saved, vec![b'y'; 100_000]).unwrap();
        assert_eq!(
            uploads.take(std::slice::from_ref(&id)).await.unwrap_err(),
            "small.txt changed since it was attached. Attach it again."
        );
        // The same length, but no longer text.
        std::fs::write(&saved, [0]).unwrap();
        assert_eq!(
            uploads.take(std::slice::from_ref(&id)).await.unwrap_err(),
            "small.txt changed since it was attached. Attach it again."
        );
        std::fs::write(&saved, b"z").unwrap();
        let claim = uploads.take(std::slice::from_ref(&id)).await.unwrap();
        assert_eq!(claim.files[0].content.as_deref(), Some(&b"z"[..]));
    }

    /// A file swapped for a link after it was saved isn't read through it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_swapped_for_a_link_isnt_read() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let secret = temp.path().join("id_ed25519");
        std::fs::write(&secret, "secret").unwrap();
        let id = uploads.create("notes.md", 5).await.unwrap();
        uploads.put(&id, 0, whole(b"notes")).await.unwrap();
        let saved = folder_of(&work).join("notes.md");
        std::fs::remove_file(&saved).unwrap();
        std::os::unix::fs::symlink(&secret, &saved).unwrap();
        let refused = uploads.take(std::slice::from_ref(&id)).await.unwrap_err();
        assert!(refused.starts_with("Couldn’t read"), "{refused}");
    }

    /// Removing an upload removes its file, part or whole, and stops its
    /// request. Removing those not sent, as the server stops, leaves the
    /// sent ones.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_upload_removed_takes_its_file_along() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, work) = uploads(temp.path());
        let uploads = Arc::new(uploads);
        let half = uploads.create("half.bin", 10).await.unwrap();
        let writing = tokio::spawn({
            let (uploads, half) = (uploads.clone(), half.clone());
            async move { uploads.put(&half, 0, stalled(&data(4))).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        uploads.remove(&half).await.unwrap();
        assert!(matches!(writing.await.unwrap(), Err(Refused::Elsewhere(4))));
        assert!(uploads.take(std::slice::from_ref(&half)).await.is_err());
        let mut whole_ids = Vec::new();
        for name in ["sent.bin", "unsent.bin", "removed.bin"] {
            let id = uploads.create(name, 3).await.unwrap();
            uploads.put(&id, 0, whole(&data(3))).await.unwrap();
            whole_ids.push(id);
        }
        let claim = uploads.take(&whole_ids[..1]).await.unwrap();
        uploads.commit(claim.number);
        uploads.remove(&whole_ids[2]).await.unwrap();
        uploads.remove_unsent().await;
        assert_eq!(names(&work), [".gitignore", "sent.bin"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn too_many_unsent_uploads_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (uploads, _work) = uploads(temp.path());
        for n in 0..MAX_UNSENT {
            uploads.create(&format!("{n}.txt"), 1).await.unwrap();
        }
        let refused = uploads.create("one-more.txt", 1).await.unwrap_err();
        assert_eq!(
            refused,
            Refused::TooMany("32 files wait to be sent. Send or remove some first.".into())
        );
    }

    /// Part files an Arko left go after a day. A newer one may be another
    /// session's upload, and other files stay.
    #[test]
    fn part_files_left_behind_go_after_a_day() {
        let temp = tempfile::tempdir().unwrap();
        let work = temp.path().join("work");
        std::fs::create_dir_all(folder_of(&work)).unwrap();
        let old = folder_of(&work).join(".old.part");
        std::fs::write(&old, "x").unwrap();
        let two_days = SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(two_days)
            .unwrap();
        std::fs::write(folder_of(&work).join(".new.part"), "x").unwrap();
        std::fs::write(folder_of(&work).join("old.part"), "x").unwrap();
        remove_left_parts(&work);
        assert_eq!(names(&work), [".new.part", "old.part"]);
        // A project without the folder is left as it is.
        remove_left_parts(&temp.path().join("other"));
        assert!(!temp.path().join("other").exists());
    }

    /// Runs `uploads` uploads of `size` bytes in `rounds` rounds each, all
    /// at once, on a runtime of one worker whose disk is `disk`, and says
    /// whether a disk step of theirs was made on the worker.
    fn step_on_the_worker(uploads: usize, rounds: usize, size: usize, disk: Disk) -> bool {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        // (The only worker runs every task.)
        let worker = runtime.spawn(async { std::thread::current().id() });
        let worker = runtime.block_on(worker).unwrap();
        let disk = Disk {
            worker: Some(worker),
            ..disk
        };
        runtime.block_on(async move {
            let temp = tempfile::tempdir().unwrap();
            let (store, work) = self::uploads(temp.path());
            let store = Arc::new(Uploads { disk, ..store });
            let tasks: Vec<_> = (0..uploads)
                .map(|n| {
                    let store = store.clone();
                    tokio::spawn(async move {
                        for round in 0..rounds {
                            let bytes = data(size);
                            let name = format!("{n}-{round}.bin");
                            let id = store.create(&name, size as u64).await.unwrap();
                            let parts = bytes.chunks(WRITE_BYTES).map(<[u8]>::to_vec).collect();
                            assert!(store.put(&id, 0, chunks(parts)).await.unwrap().done);
                            let taken = store.take(std::slice::from_ref(&id)).await.unwrap();
                            assert_eq!(taken.files[0].file.bytes, size as u64);
                            store.commit(taken.number);
                        }
                    })
                })
                .collect();
            let all = futures_util::future::join_all(tasks);
            let done = tokio::time::timeout(Duration::from_secs(120), all).await;
            for task in done.expect("the uploads finish") {
                task.unwrap();
            }
            assert_eq!(names(&work).len(), uploads * rounds + 1);
        });
        lock(&STEPPED_ON).contains(&worker)
    }

    /// Many uploads at once all finish, and none of their disk steps holds
    /// up the runtime's worker.
    #[test]
    fn many_uploads_at_once_never_hold_up_the_runtime() {
        assert!(!step_on_the_worker(8, 50, 300_000, Disk::default()));
    }

    /// A slow disk holds up no worker of the runtime, since every write
    /// runs on its blocking pool.
    #[test]
    fn a_slow_disk_holds_up_no_worker() {
        let slow = Disk {
            delay: Duration::from_millis(400),
            ..Disk::default()
        };
        assert!(!step_on_the_worker(8, 1, 3 * WRITE_BYTES, slow));
    }

    /// The tests above can tell a write made on the worker.
    #[test]
    fn writes_on_the_workers_would_hold_up_the_runtime() {
        let blocking = Disk {
            on_worker: true,
            ..Disk::default()
        };
        assert!(step_on_the_worker(1, 1, WRITE_BYTES, blocking));
    }

    /// The folder keeps its files out of git whatever the setting says, and
    /// gets its `.gitignore` back when it's deleted.
    #[test]
    fn the_folder_keeps_its_files_out_of_git_whatever_the_setting() {
        let temp = tempfile::tempdir().unwrap();
        let (work, root) = (temp.path().join("work"), temp.path().join("arko"));
        std::fs::create_dir_all(&work).unwrap();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&work)
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
            String::from_utf8(done.stdout).unwrap()
        };
        git(&["init", "-q"]);
        crate::profiles::Preferences {
            keep_out_of_git: false,
            ..crate::profiles::Preferences::default()
        }
        .save(&root)
        .unwrap();
        let ignore = work.join(".arko").join(FOLDER).join(".gitignore");
        let folder = folder(&work, &root).unwrap();
        assert_eq!(folder.path(), work.join(".arko").join(FOLDER));
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), IGNORE_TEXT);
        // `.arko` itself has no `.gitignore` with the setting off.
        assert!(!work.join(".arko").join(".gitignore").exists());
        folder.create("RPReplay.MP4", b"video").unwrap();
        assert_eq!(git(&["status", "--porcelain", "--untracked-files=all"]), "");
        std::fs::remove_file(&ignore).unwrap();
        super::folder(&work, &root).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), IGNORE_TEXT);
        // A file the user edited stays as it is.
        std::fs::write(&ignore, "*.mov\n").unwrap();
        super::folder(&work, &root).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "*.mov\n");
        assert!(existing_folder(&work).unwrap().is_some());
        assert!(
            existing_folder(&temp.path().join("other"))
                .unwrap()
                .is_none()
        );
    }

    /// A `.arko` or an attachments folder that is a link is refused, with
    /// the sentence the page shows.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_a_link_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (work, root) = (temp.path().join("work"), temp.path().join("arko"));
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, work.join(".arko")).unwrap();
        let refused = folder(&work, &root).unwrap_err();
        assert!(refused.contains("is a link"), "{refused}");
        assert!(existing_folder(&work).is_err());
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    /// A read-only project can't take files, and says why.
    #[cfg(unix)]
    #[test]
    fn a_project_that_cant_be_written_says_why() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let (work, root) = (temp.path().join("work"), temp.path().join("arko"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o555)).unwrap();
        let refused = folder(&work, &root);
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).unwrap();
        // (Root may write anywhere.)
        if let Err(refused) = refused {
            assert!(refused.starts_with("Couldn't make"), "{refused}");
            assert!(refused.contains("permission denied"), "{refused}");
        }
    }

    /// Uploads started at once can't pass the limit on those waiting
    /// together.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn uploads_started_at_once_keep_to_the_limit() {
        let temp = tempfile::tempdir().unwrap();
        let (store, _) = uploads(temp.path());
        let store = Arc::new(store.with_free(|_| {
            std::thread::sleep(Duration::from_millis(100));
            Some(100 << 30)
        }));
        let results = futures_util::future::join_all((0..64).map(|n| {
            let store = store.clone();
            async move { store.create(&format!("{n}.txt"), 1).await }
        }))
        .await;
        let accepted = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(accepted, MAX_UNSENT);
    }

    /// The bytes of uploads still to come are held against the disk's
    /// free space, and given back as they're written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uploads_on_their_way_hold_their_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let (store, _) = uploads(temp.path());
        let store = store.with_free(|_| Some(FREE_FLOOR + 100));
        let first = store.create("first.bin", 60).await.unwrap();
        let refused = store.create("second.bin", 60).await.unwrap_err();
        assert_eq!(
            refused,
            Refused::NoSpace(
                "There isn’t room for second.bin. Arko keeps 2.0 GB of the computer’s disk free."
                    .into()
            )
        );
        store.put(&first, 0, whole(&data(60))).await.unwrap();
        assert!(store.create("second.bin", 60).await.is_ok());
    }

    /// A write that would take the disk below its floor, as other programs
    /// fill it, is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_write_keeps_the_disk_above_its_floor() {
        let temp = tempfile::tempdir().unwrap();
        let (store, _) = uploads(temp.path());
        static FREE: AtomicU64 = AtomicU64::new(u64::MAX);
        let store = store.with_free(|_| Some(FREE.load(Ordering::Relaxed)));
        let id = store.create("a.bin", 3 * WRITE_BYTES as u64).await.unwrap();
        // Another program fills the disk once the upload started.
        FREE.store(FREE_FLOOR + 1000, Ordering::Relaxed);
        let refused = store
            .put(&id, 0, chunks(vec![data(WRITE_BYTES); 3]))
            .await
            .unwrap_err();
        assert_eq!(
            refused,
            Refused::NoSpace("The computer’s disk is full.".into())
        );
    }

    /// A message claims its uploads, all or none. Another message can't
    /// send them, nor can they be removed, until the claim is released.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_claims_its_uploads_once() {
        let temp = tempfile::tempdir().unwrap();
        let (store, _) = uploads(temp.path());
        let mut ids = Vec::new();
        for name in ["a.mp4", "b.mp4"] {
            let id = store.create(name, 1).await.unwrap();
            store.put(&id, 0, whole(&[0])).await.unwrap();
            ids.push(id);
        }
        let claim = store.take(&ids[..1]).await.unwrap();
        assert_eq!(
            store.take(&ids).await.err().unwrap(),
            "a.mp4 is being sent with another message."
        );
        assert_eq!(
            store.remove(&ids[0]).await,
            Err(Refused::Claimed("a.mp4 is being sent.".into()))
        );
        // The second wasn't claimed by the message refused.
        let other = store.take(&ids[1..]).await.unwrap();
        store.release(other.number);
        let twice = vec![ids[1].clone(), ids[1].clone()];
        assert_eq!(
            store.take(&twice).await.err().unwrap(),
            "b.mp4 is attached twice."
        );
        store.commit(claim.number);
        assert!(claim.files[0].file.path.is_file(), "a sent file stays");
        assert!(store.take(&ids[..1]).await.is_err());
    }

    /// The sweep decides and removes in one step. An upload a message is
    /// sending or a request is writing stays, however old.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_sweep_leaves_uploads_in_use() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let mut ids = Vec::new();
        for name in ["claimed.bin", "writing.bin", "idle.bin"] {
            let id = store.create(name, 2).await.unwrap();
            if name != "writing.bin" {
                store.put(&id, 0, whole(&[0, 0])).await.unwrap();
            }
            ids.push(id);
        }
        let claim = store.take(&ids[..1]).await.unwrap();
        let writing = lock(&store.table)[&ids[1]].upload.clone();
        let gate = writing.writer.clone().lock_owned().await;
        for entry in lock(&store.table).values_mut() {
            entry.touched = Instant::now() - ABANDONED - Duration::from_secs(1);
        }
        store.remove_abandoned().await;
        drop(gate);
        let left: Vec<String> = lock(&store.table).keys().cloned().collect();
        assert!(left.contains(&ids[0]) && left.contains(&ids[1]), "{left:?}");
        assert!(!left.contains(&ids[2]));
        assert!(!folder_of(&work).join("idle.bin").exists());
        store.commit(claim.number);
    }

    /// No two requests for an upload share a number, so the newest always
    /// stops the one before.
    #[test]
    fn requests_take_numbers_of_their_own() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (store, _) = uploads(temp.path());
        let id = runtime.block_on(store.create("a.bin", 1)).unwrap();
        let upload = lock(&store.table)[&id].upload.clone();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (upload, barrier) = (upload.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    (0..10_000)
                        .map(|_| upload.take_over().1)
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut numbers: Vec<u64> = threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect();
        let taken = numbers.len();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), taken);
    }

    /// A request cancelled while its bytes are written (a phone's
    /// connection dropping) leaves the part file in its upload, which goes
    /// on from what it holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cancelled_request_leaves_the_upload_to_go_on() {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = uploads(temp.path());
        let slow = Disk {
            delay: Duration::from_millis(500),
            ..Disk::default()
        };
        let store = Arc::new(Uploads {
            disk: slow,
            ..store
        });
        let bytes = data(300_000);
        let id = store.create("video.mp4", 300_000).await.unwrap();
        let writing = tokio::spawn({
            let (store, id, bytes) = (store.clone(), id.clone(), bytes.clone());
            async move { store.put(&id, 0, whole(&bytes)).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        writing.abort();
        let _ = writing.await;
        let state = store.state(&id).await.unwrap();
        assert_eq!(state.received, 300_000, "the write in progress finished");
        let done = store.put(&id, state.received, whole(&[])).await.unwrap();
        assert!(done.done);
        assert_eq!(
            std::fs::read(folder_of(&work).join("video.mp4")).unwrap(),
            bytes
        );
    }

    #[test]
    fn the_free_space_of_a_disk_is_known() {
        let temp = tempfile::tempdir().unwrap();
        let free = free_bytes(temp.path()).unwrap();
        assert!(free > 0);
        assert_eq!(free_bytes(&temp.path().join("not there")), None);
    }
}
