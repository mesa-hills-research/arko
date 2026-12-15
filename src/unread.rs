//! Notes the agent didn't read during a turn accompany the next user
//! message in that conversation, including images. Arko stores image files
//! in the session folder so they survive restarts. The conversation record
//! holds paths rather than bytes.
//!
//! Saving, loading, and clearing use an open [`Folder`] below the session
//! folder. Arko reads saved paths by filename only from that folder and
//! never follows links to read, write, or delete an image.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::arko_dir::Folder;
use crate::arko_dir::folder::{Entry, Kind};

/// The folder in the session's folder that holds the unread notes' images.
const IMAGES_DIR: &str = "unread-images";

/// The extensions of the images' files, by their types. Any other type's
/// is the last.
const EXTENSIONS: [(&str, &str); 5] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("", "bin"),
];

/// The images folder of the session's folder `session`, opened without
/// following a link there, the one way saving, loading, and clearing reach
/// it. With `make`, one that isn't there is made, else it's `None`.
fn images(session: &Path, make: bool) -> Result<Option<Folder>, String> {
    let session = Folder::base(session).map_err(|error| error.to_string())?;
    Ok(session.open(IMAGES_DIR, make)?.map(|(folder, _)| folder))
}

/// Whether `name` is one [`save`] gives an image's file, its hash and its
/// type's extension.
fn is_image_name(name: &OsStr) -> bool {
    let Some((hash, extension)) = name.to_str().and_then(|name| name.split_once('.')) else {
        return false;
    };
    let known = if extension == "media" {
        hash.len() == 64
    } else {
        hash.len() == 32 && EXTENSIONS.iter().any(|(_, known)| *known == extension)
    };
    known
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A note the agent never read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    /// The note as the agent reads it.
    pub text: String,
    /// Its images, in order.
    pub images: Vec<ImageFile>,
}

/// An image of an unread note, saved as a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageFile {
    pub path: PathBuf,
    /// Its MIME type, such as `image/png`.
    pub mime: String,
}

impl From<String> for Unread {
    fn from(text: String) -> Self {
        Unread {
            text,
            images: Vec::new(),
        }
    }
}

impl From<&str> for Unread {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

/// A note without images is saved as its text alone, as an older Arko saved
/// every unread note, so either reads the other's.
impl Serialize for Unread {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WithImages<'a> {
            text: &'a str,
            images: &'a [ImageFile],
        }
        match self.images.is_empty() {
            true => serializer.serialize_str(&self.text),
            false => WithImages {
                text: &self.text,
                images: &self.images,
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Unread {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Text(String),
            WithImages {
                text: String,
                #[serde(default)]
                images: Vec<ImageFile>,
            },
        }
        Ok(match Saved::deserialize(deserializer)? {
            Saved::Text(text) => text.into(),
            Saved::WithImages { text, images } => Unread { text, images },
        })
    }
}

/// The note `text` with `images`, kept for the next message, its images saved
/// in the session's folder `session`. An image that can't be saved won't go
/// along, so the note's attachments block no longer says its images follow.
/// Reads and writes files.
pub(crate) fn keep(session: &Path, text: String, images: &[arko_ai::Image]) -> Unread {
    let saved: Vec<ImageFile> = images
        .iter()
        .filter_map(|image| match save(session, image) {
            Ok(file) => Some(file),
            Err(error) => {
                log::warn!("could not keep an unread note's image ({error})");
                None
            }
        })
        .collect();
    if saved.len() < images.len() {
        return crate::attachments::without_images(&text).into();
    }
    Unread {
        text,
        images: saved,
    }
}

/// Saves `image` in the session's folder `session`, once for each image's
/// bytes.
fn save(session: &Path, image: &arko_ai::Image) -> Result<ImageFile, String> {
    use base64::Engine as _;
    use sha2::Digest as _;
    if let arko_ai::Media::Recording(clip) = image {
        let folder = images(session, true)?.ok_or("couldn't create the unread folder")?;
        let name = format!("{}.media", clip.sha256());
        let path = folder.path().join(&name);
        if folder
            .entry(&name)
            .map_err(|err| err.to_string())?
            .is_none()
        {
            let temporary = format!(".{}.new", uuid::Uuid::new_v4());
            let write = || {
                let mut file = folder.create_file(&temporary)?;
                clip.copy_to(&mut file)?;
                file.sync_all()?;
                drop(file);
                folder.rename_new(&temporary, &name)
            };
            if let Err(error) = write() {
                let _ = folder.remove_file(&temporary);
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error.to_string());
                }
            }
        }
        return Ok(ImageFile {
            path,
            mime: clip.mime_type().to_string(),
        });
    }
    let arko_ai::Image::Base64 { data, mime_type } = image else {
        return Err("it has an address, not its bytes".into());
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|error| error.to_string())?;
    let extension = EXTENSIONS
        .iter()
        .find(|(mime, _)| *mime == mime_type.as_str() || mime.is_empty())
        .map_or("bin", |(_, extension)| *extension);
    let hash: String = sha2::Sha256::digest(&bytes)
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = format!("{hash}.{extension}");
    let folder = images(session, true)?.ok_or("its folder couldn't be made")?;
    let path = folder.path().join(&name);
    match folder.entry(&name).map_err(|error| error.to_string())? {
        Some(Entry {
            kind: Kind::File, ..
        }) => {}
        Some(_) => return Err(format!("{} isn't a file", path.display())),
        None => match folder.create_whole(&name, &bytes) {
            // (Saved a moment ago, with these bytes, since its name is theirs.)
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(error.to_string());
            }
            _ => {}
        },
    }
    Ok(ImageFile {
        path,
        mime: mime_type.to_string(),
    })
}

/// The name of the session's image that a note's saved `path` names. It's
/// one [`save`] gives, in an images folder. Only the name counts, so it's
/// read from the session's own folder, wherever that was when it was saved.
fn cached_name(path: &Path) -> Option<&OsStr> {
    let name = path.file_name()?;
    (path.parent()?.file_name()? == IMAGES_DIR && is_image_name(name)).then_some(name)
}

/// The texts of `notes` as the agent reads them, and their images, in
/// order, read from the session's folder `session` ([`load_each`]).
#[cfg(test)]
pub(crate) fn load(session: &Path, notes: &[Unread]) -> (Vec<String>, Vec<arko_ai::Image>) {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for (text, own) in load_each(session, notes) {
        texts.push(text);
        images.extend(own);
    }
    (texts, images)
}

/// Each of `notes` as the agent reads it, with its images, read from the
/// session's folder `session`. A note whose image can't be read goes
/// without its images, and its attachments block no longer says they
/// follow. Reads files.
pub(crate) fn load_each(session: &Path, notes: &[Unread]) -> Vec<(String, Vec<arko_ai::Image>)> {
    let cache = if notes.iter().any(|note| !note.images.is_empty()) {
        images(session, false)
    } else {
        Ok(None)
    };
    let read_image = |image: &ImageFile| -> Result<arko_ai::Media, String> {
        let path = &image.path;
        let name = cached_name(path)
            .ok_or_else(|| format!("{} isn't one of the session's images", path.display()))?;
        let folder = match &cache {
            Ok(Some(folder)) => folder,
            Ok(None) => return Err("the session has no images".into()),
            Err(why) => return Err(why.clone()),
        };
        if path.extension() == Some(OsStr::new("media")) {
            let input = folder.open_file(name).map_err(|err| err.to_string())?;
            let limit = if image.mime.starts_with("audio/") {
                arko_ai::media::MAX_AUDIO_BYTES
            } else {
                crate::attachments::MAX_VIDEO_BYTES as usize
            };
            let clip = arko_ai::Recording::from_reader(input, &image.mime, limit)
                .map_err(|err| err.to_string())?;
            if path.file_stem() != Some(OsStr::new(clip.sha256())) {
                return Err("the recording changed".into());
            }
            return Ok(arko_ai::Media::Recording(clip));
        }
        folder
            .read(name)
            .map(|bytes| arko_ai::Image::from_bytes(&bytes, &image.mime))
            .map_err(|error| error.to_string())
    };
    notes
        .iter()
        .map(|note| {
            let read: Result<Vec<arko_ai::Image>, String> =
                note.images.iter().map(read_image).collect();
            match read {
                Ok(read) => (note.text.clone(), read),
                Err(error) => {
                    log::warn!("could not read an unread note's image ({error})");
                    (crate::attachments::without_images(&note.text), Vec::new())
                }
            }
        })
        .collect()
}

/// Removes the images in the session's folder `session` that none of
/// `notes` has, those of notes that went with a message. Only the files
/// [`save`] names are removed, and an images folder that is a link is left
/// alone. Reads and writes files.
pub(crate) fn sweep<'a>(session: &Path, notes: impl IntoIterator<Item = &'a Unread>) {
    // (By name. A name is its image's hash, so it's the same image wherever
    // a note has it.)
    let kept: std::collections::HashSet<&OsStr> = notes
        .into_iter()
        .flat_map(|note| note.images.iter().filter_map(|file| file.path.file_name()))
        .collect();
    let folder = match images(session, false) {
        Ok(Some(folder)) => folder,
        Ok(None) => return,
        Err(error) => {
            log::warn!("could not clear the unread notes' images ({error})");
            return;
        }
    };
    let Ok(names) = folder.names() else {
        return;
    };
    for name in names {
        if kept.contains(name.as_os_str()) || !is_image_name(&name) {
            continue;
        }
        if let Ok(Some(Entry {
            kind: Kind::File, ..
        })) = folder.entry(&name)
        {
            let _ = folder.remove_file(&name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel() -> arko_ai::Image {
        arko_ai::Image::new_base64(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
            "image/png",
        )
    }

    #[tokio::test]
    async fn unread_recordings_survive_a_restart_and_a_cache_sweep() {
        let temp = tempfile::tempdir().unwrap();
        let clip = arko_ai::Media::Recording(
            arko_ai::Recording::from_bytes(b"ID3\x04\0", "audio/mpeg").unwrap(),
        );
        let note = keep(temp.path(), "Listen.".into(), &[clip, pixel()]);
        let saved = serde_json::to_string(&note).unwrap();
        let path = note.images[0].path.clone();
        drop(note);
        let restored = serde_json::from_str(&saved).unwrap();
        let (_, media) = load(temp.path(), &[restored]);
        sweep(temp.path(), std::iter::empty());
        assert!(!path.exists());
        let arko_ai::Media::Recording(recording) = &media[0] else {
            panic!()
        };
        assert_eq!(recording.read().await.unwrap(), b"ID3\x04\0");
        assert_eq!(media[1], pixel());
    }

    /// A note's image is saved once, read back the same, and a note keeps
    /// its paths across a save of its record, written as an older Arko reads
    /// it when it has no images.
    #[test]
    fn a_notes_images_are_kept_as_files_and_come_back() {
        let temp = tempfile::tempdir().unwrap();
        let note = keep(temp.path(), "Look at this too.".into(), &[pixel(), pixel()]);
        assert_eq!(note.images.len(), 2);
        assert_eq!(note.images[0], note.images[1]);
        assert!(
            note.images[0]
                .path
                .starts_with(temp.path().join(IMAGES_DIR))
        );
        let saved = serde_json::to_string(&vec![note.clone(), Unread::from("Plain.")]).unwrap();
        let back: Vec<Unread> = serde_json::from_str(&saved).unwrap();
        assert_eq!(back, vec![note.clone(), "Plain.".into()]);
        assert!(saved.contains("\"Plain.\""), "{saved}");
        // As an older Arko saved them.
        let older: Vec<Unread> = serde_json::from_str(r#"["Also the docs."]"#).unwrap();
        assert_eq!(older, vec![Unread::from("Also the docs.")]);
        let (texts, images) = load(temp.path(), &back);
        assert_eq!(texts, ["Look at this too.", "Plain."]);
        assert_eq!(images, vec![pixel(), pixel()]);
    }

    /// The images of notes that went are removed, and those of notes still
    /// waiting stay, one image of both too.
    #[test]
    fn the_images_of_notes_that_went_are_removed() {
        let temp = tempfile::tempdir().unwrap();
        let other = arko_ai::Image::from_bytes(b"GIF89a....", "image/gif");
        let went = keep(temp.path(), "went".into(), &[pixel(), other]);
        let waits = keep(temp.path(), "waits".into(), &[pixel()]);
        sweep(temp.path(), [&waits]);
        assert!(waits.images[0].path.is_file());
        assert!(!went.images[1].path.exists());
        sweep(temp.path(), []);
        assert!(!waits.images[0].path.exists());
    }

    /// The sweep leaves a linked images folder and what it leads to alone.
    #[cfg(unix)]
    #[test]
    fn the_sweep_never_follows_a_link() {
        let temp = tempfile::tempdir().unwrap();
        let (session, outside) = (temp.path().join("session"), temp.path().join("outside"));
        std::fs::create_dir(&session).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let named = format!("{}.png", "0".repeat(32));
        for name in ["keep.txt", named.as_str()] {
            std::fs::write(outside.join(name), b"not an unread image").unwrap();
        }
        std::os::unix::fs::symlink(&outside, session.join(IMAGES_DIR)).unwrap();
        sweep(&session, []);
        assert!(outside.join("keep.txt").is_file());
        assert!(outside.join(named).is_file());
    }

    /// The sweep removes only the files Arko names as it saves an image.
    #[test]
    fn the_sweep_removes_only_the_images_arko_saved() {
        let temp = tempfile::tempdir().unwrap();
        let went = keep(temp.path(), "went".into(), &[pixel()]);
        let dir = temp.path().join(IMAGES_DIR);
        for name in ["notes.txt", "Photo.png", "0123.png"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.join(format!("{}.png", "1".repeat(32)))).unwrap();
        sweep(temp.path(), []);
        assert!(!went.images[0].path.exists());
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "0123.png".to_string(),
                format!("{}.png", "1".repeat(32)),
                "Photo.png".into(),
                "notes.txt".into()
            ]
        );
    }

    /// An image isn't saved through a linked images folder, and the note
    /// goes without it.
    #[cfg(unix)]
    #[test]
    fn an_image_isnt_saved_through_a_link() {
        let temp = tempfile::tempdir().unwrap();
        let (session, outside) = (temp.path().join("session"), temp.path().join("outside"));
        std::fs::create_dir(&session).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, session.join(IMAGES_DIR)).unwrap();
        let note = keep(&session, "Look.".into(), &[pixel()]);
        assert!(note.images.is_empty());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    /// A note's image swapped for a link isn't read through it.
    #[cfg(unix)]
    #[test]
    fn an_image_swapped_for_a_link_isnt_read() {
        let temp = tempfile::tempdir().unwrap();
        let secret = temp.path().join("id_ed25519");
        std::fs::write(&secret, "secret").unwrap();
        let note = keep(temp.path(), "Look.".into(), &[pixel()]);
        std::fs::remove_file(&note.images[0].path).unwrap();
        std::os::unix::fs::symlink(&secret, &note.images[0].path).unwrap();
        let (texts, images) = load(temp.path(), &[note]);
        assert!(images.is_empty());
        assert_eq!(texts, ["Look."]);
    }

    /// Loading never reads through an images folder swapped for a link.
    #[cfg(unix)]
    #[test]
    fn loading_never_follows_a_linked_images_folder() {
        let temp = tempfile::tempdir().unwrap();
        let note = keep(temp.path(), "Look.".into(), &[pixel()]);
        let name = note.images[0].path.file_name().unwrap().to_owned();
        let images = temp.path().join(IMAGES_DIR);
        std::fs::rename(&images, temp.path().join("moved")).unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join(name), b"not the image").unwrap();
        std::os::unix::fs::symlink(&outside, &images).unwrap();
        let (texts, read) = load(temp.path(), &[note]);
        assert!(read.is_empty());
        assert_eq!(texts, ["Look."]);
    }

    /// A note's saved path is read only as an image of the session's
    /// folder, so one that names a file elsewhere isn't read.
    #[test]
    fn a_path_outside_the_images_folder_isnt_read() {
        let temp = tempfile::tempdir().unwrap();
        let named = format!("{}.png", "a".repeat(32));
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join(&named), b"secret").unwrap();
        std::fs::write(temp.path().join("id_ed25519"), b"secret").unwrap();
        for path in [elsewhere.join(&named), temp.path().join("id_ed25519")] {
            let note = Unread {
                text: "Look.".into(),
                images: vec![ImageFile {
                    path,
                    mime: "image/png".into(),
                }],
            };
            let (_, read) = load(temp.path(), &[note]);
            assert!(read.is_empty());
        }
        // The session's own image is read by its name, wherever its record
        // says the session's folder was.
        let note = keep(temp.path(), "Look.".into(), &[pixel()]);
        let moved = Path::new("/moved/session").join(IMAGES_DIR);
        let path = moved.join(note.images[0].path.file_name().unwrap());
        let note = Unread {
            images: vec![ImageFile {
                path,
                mime: "image/png".into(),
            }],
            ..note
        };
        assert_eq!(load(temp.path(), &[note]).1, vec![pixel()]);
    }

    /// An image that's gone by the next message doesn't go along, and the
    /// note's block no longer says it follows.
    #[test]
    fn a_note_whose_image_is_gone_says_so_no_more() {
        let temp = tempfile::tempdir().unwrap();
        let text = "<attachments>\n<file name=\"bug.png\" type=\"image/png\" size=\"70 bytes\" bytes=\"70\" path=\"/w/bug.png\" shown=\"as an image after this message\"/>\n</attachments>\n\nLook.";
        let note = keep(temp.path(), text.into(), &[pixel()]);
        std::fs::remove_file(&note.images[0].path).unwrap();
        let (texts, images) = load(temp.path(), &[note]);
        assert!(images.is_empty());
        assert!(!texts[0].contains("shown="), "{}", texts[0]);
        assert!(
            texts[0].contains("bug.png") && texts[0].ends_with("Look."),
            "{}",
            texts[0]
        );
        // One that can't be saved doesn't claim it either.
        let address = arko_ai::Image::new_url("https://example.com/a.png");
        let note = keep(temp.path(), text.into(), &[address]);
        assert!(note.images.is_empty());
        assert!(!note.text.contains("shown="), "{}", note.text);
    }
}
