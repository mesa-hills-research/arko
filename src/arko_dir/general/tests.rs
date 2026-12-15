use super::*;

use std::sync::Mutex;

/// The folders tests have [`mark`]ed general.
static MARKED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Has [`is_general`] take `dir` for a general folder, as the home folder
/// would be, for a test of what happens there. Each test marks a folder of
/// its own, so tests that run at once don't see each other's.
pub(crate) fn mark(dir: &Path) {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    crate::lock(&MARKED).push(real);
}

pub(super) fn marked(dir: &Path) -> bool {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    crate::lock(&MARKED).contains(&real)
}

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

/// Which of `dirs` `places` takes for general.
fn general<'a>(places: &Places, dirs: &[&'a str]) -> Vec<&'a str> {
    dirs.iter()
        .copied()
        .filter(|dir| places.is_general(Path::new(dir)))
        .collect()
}

/// Linux has `/`, the roots of mounted drives, and the folders that hold
/// them, `/home` and the home folder, the XDG user dirs under their own
/// names (a German desktop's here), the usual English three whether the
/// lookup gives them or not, and the temp folders. Case counts, and a
/// folder below any of them is a project.
#[test]
fn linux_takes_its_drives_xdg_folders_and_the_usual_ones() {
    let places = Places {
        style: Style::Unix,
        home: Some("/home/ada".into()),
        standard: paths(&[
            "/home/ada/Schreibtisch",
            "/home/ada/Dokumente",
            "/home/ada/Musik",
            "/srv/data/Bilder",
        ]),
        temp: paths(&["/tmp", "/var/tmp"]),
        on_disk: false,
    };
    let general_dirs = [
        "/",
        "//",
        "/mnt",
        "/mnt/c",
        "/mnt/data/",
        "/media",
        "/media/ada",
        "/media/ada/USB",
        "/run/media",
        "/run/media/ada",
        "/run/media/ada/Backup",
        "/home",
        "/home/ada",
        "/home/ada/",
        "/home/ada/Schreibtisch",
        "/home/ada/Dokumente/",
        "/home/ada/Musik",
        "/srv/data/Bilder",
        "/home/ada/Desktop",
        "/home/ada/Documents",
        "/home/ada/Downloads",
        "/tmp",
        "/var/tmp",
    ];
    let projects = [
        "/home/ada/proj",
        "/home/ada/Schreibtisch/app",
        "/home/ada/Desktop/app",
        "/home/Ada",
        "/home/ada/desktop",
        "/home/bob",
        "/tmp/build",
        "/mnt/c/Users",
        "/mnt/data/app",
        "/media/ada/USB/app",
        "/run/media/ada/Backup/app",
        "/run",
        "/srv",
        "/srv/www",
        "/Volumes",
        "/Users",
        // Relative paths, as a working directory may be given
        "home",
        "work/home",
        "mnt",
        "media/ada",
    ];
    let all: Vec<&str> = general_dirs.iter().chain(&projects).copied().collect();
    assert_eq!(general(&places, &all), general_dirs);
}

/// Only the conventional folder of homes counts. A home folder elsewhere,
/// such as one a test or a service set up in a project, makes the folder
/// that holds it no general folder.
#[test]
fn the_folder_that_holds_a_home_elsewhere_is_a_project() {
    let places = Places {
        style: Style::Unix,
        home: Some("/home/ada/sandbox".into()),
        standard: Vec::new(),
        temp: Vec::new(),
        on_disk: false,
    };
    assert_eq!(
        general(
            &places,
            &["/home/ada/sandbox", "/home/ada", "/home", "/srv/svc"]
        ),
        ["/home/ada/sandbox", "/home"]
    );
}

/// A mounted drive's root is one by its shape whatever bytes its name has,
/// and with separators doubled.
#[cfg(unix)]
#[test]
fn a_mounts_shape_holds_for_any_name() {
    use std::os::unix::ffi::OsStrExt;
    let raw = |bytes: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    let places = Places {
        style: Style::Unix,
        home: None,
        standard: Vec::new(),
        temp: Vec::new(),
        on_disk: false,
    };
    for path in [
        raw(b"/mnt/disk-\xff"),
        raw(b"/media/ada/usb-\xff"),
        raw(b"/run/media/ada/\xfe"),
        raw(b"/mnt//data"),
        raw(b"//media///ada//usb/"),
    ] {
        assert!(places.is_general(&path), "{}", path.display());
    }
    for path in [raw(b"/mnt/disk-\xff/app"), raw(b"/mnt//data//app")] {
        assert!(!places.is_general(&path), "{}", path.display());
    }
}

/// A name that isn't UTF-8 matches only itself, byte for byte.
#[cfg(unix)]
#[test]
fn a_name_that_isnt_utf8_matches_only_itself() {
    use std::os::unix::ffi::OsStrExt;
    let raw = |bytes: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    let places = Places {
        style: Style::Unix,
        home: Some("/home/ada".into()),
        standard: vec![raw(b"/home/ada/Bureau-\xff")],
        temp: Vec::new(),
        on_disk: false,
    };
    assert!(places.is_general(&raw(b"/home/ada/Bureau-\xff")));
    assert!(places.is_general(&raw(b"/home/ada/Bureau-\xff/")));
    assert!(!places.is_general(&raw(b"/home/ada/Bureau-\xfe")));
    assert!(!places.is_general(Path::new("/home/ada/Bureau-\u{fffd}")));
}

/// macOS has `/`, `/Volumes` and each volume's root, `/Users` and the
/// home folder, its own folders and iCloud Drive, and ignores case.
#[test]
fn macos_takes_its_volumes_and_ignores_case() {
    let places = Places {
        style: Style::Mac,
        home: Some("/Users/ada".into()),
        standard: paths(&[
            "/Users/ada/Desktop",
            "/Users/ada/Movies",
            "/Users/ada/Public",
            "/Users/ada/Library/Mobile Documents/com~apple~CloudDocs",
        ]),
        temp: paths(&["/var/folders/x1/abc/T", "/tmp", "/private/tmp"]),
        on_disk: false,
    };
    let general_dirs = [
        "/",
        "/Volumes",
        "/Volumes/Work",
        "/volumes/USB/",
        "/Users",
        "/Users/ada",
        "/users/ADA/",
        "/Users/ada/desktop",
        "/Users/ada/Movies",
        "/Users/ada/Downloads",
        "/Users/ada/Library/Mobile Documents/com~apple~CloudDocs",
        "/var/folders/x1/abc/T/",
        "/private/tmp",
    ];
    let projects = [
        "/Users/ada/Desktop/app",
        "/Users/ada/Developer/app",
        "/Users/ada/Library",
        "/Users/Shared/app",
        "/Volumes/Work/app",
        "/home",
        "/mnt",
    ];
    let all: Vec<&str> = general_dirs.iter().chain(&projects).copied().collect();
    assert_eq!(general(&places, &all), general_dirs);
}

/// Windows has every drive's root and a share's, `Users` on any drive and
/// the profile folder, the Known Folders (here moved into OneDrive),
/// OneDrive's root, and the temp folder. Case doesn't count, `/` is `\`,
/// and a path taken as written (`\\?\`) is the same folder.
#[test]
fn windows_takes_every_drive_known_folders_and_onedrive() {
    let places = Places {
        style: Style::Windows,
        home: Some(r"C:\Users\ada".into()),
        standard: paths(&[
            r"C:\Users\ada\OneDrive\Desktop",
            r"C:\Users\ada\OneDrive\Documents",
            r"C:\Users\ada\Downloads",
            r"C:\Users\Public",
            r"C:\Users\ada\OneDrive",
        ]),
        temp: paths(&[r"C:\Users\ada\AppData\Local\Temp\"]),
        on_disk: false,
    };
    let general_dirs = [
        r"C:\",
        "c:/",
        r"D:\",
        r"z:\",
        r"\\?\E:\",
        r"\\server\share",
        r"\\?\UNC\server\share\",
        r"C:\Users",
        r"D:\Users\",
        r"c:\users\ADA",
        r"C:\Users\ada\",
        "C:/Users/ada/OneDrive/Desktop",
        r"\\?\C:\Users\ada\OneDrive",
        r"C:\Users\ada\Desktop",
        r"C:\Users\ada\Documents",
        r"C:\Users\Public",
        r"C:\Users\ada\AppData\Local\Temp",
    ];
    let projects = [
        r"C:\Users\ada\source\repos\app",
        r"C:\Users\ada\OneDrive\Desktop\notes",
        r"C:\Users\bob",
        r"D:\Work",
        r"D:\Users\ada",
        r"\\server\share\team",
        r"C:\Users\ada\AppData",
        "C:",
    ];
    let all: Vec<&str> = general_dirs.iter().chain(&projects).copied().collect();
    assert_eq!(general(&places, &all), general_dirs);
}

/// With no home folder, the roots, the standard folders, and the temp folder
/// are still general.
#[test]
fn a_system_without_a_home_folder_has_the_others() {
    let places = Places {
        style: Style::Unix,
        home: None,
        standard: Vec::new(),
        temp: paths(&["/tmp"]),
        on_disk: false,
    };
    assert_eq!(
        general(&places, &["/", "/tmp", "/home", "/home/ada"]),
        ["/", "/tmp", "/home"]
    );
}

/// With the folders on disk, one that exists is general only as the same
/// folder, so under macOS's rules a `desktop` beside `Desktop` (a volume
/// where case counts, as every Linux disk is) is a project, and another
/// spelling of a general folder is general. One that doesn't exist goes by
/// its name.
#[test]
fn a_folder_on_disk_is_compared_as_the_disk_knows_it() {
    let temp = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(temp.path()).unwrap().join("ada");
    for name in ["Desktop", "desktop", "Movies"] {
        std::fs::create_dir_all(home.join(name)).unwrap();
    }
    let places = Places {
        style: Style::Mac,
        home: Some(home.clone()),
        standard: vec![home.join("Movies")],
        temp: Vec::new(),
        on_disk: true,
    };
    assert!(places.is_general(&home.join("Desktop")));
    assert!(!places.is_general(&home.join("desktop")));
    assert!(places.is_general(&home.join("desktop").join("..").join("Movies")));
    assert!(places.is_general(&home.join("Movies").join("..")));
    // Not there, so by name, in any case.
    assert!(places.is_general(&home.join("DOWNLOADS")));
    assert!(!places.is_general(&home.join("Downloads").join("app")));
    let by_name = Places {
        on_disk: false,
        ..places
    };
    assert!(by_name.is_general(&home.join("desktop")));
}

/// A home folder that is a link makes the real path of a usual folder in it
/// general before that folder is made.
#[cfg(unix)]
#[test]
fn a_home_that_is_a_link_covers_folders_not_made_yet() {
    let temp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let real_home = base.join("real-home");
    std::fs::create_dir_all(&real_home).unwrap();
    let home = base.join("link-home");
    std::os::unix::fs::symlink(&real_home, &home).unwrap();
    let places = Places {
        style: Style::NATIVE,
        home: Some(home.clone()),
        standard: Vec::new(),
        temp: Vec::new(),
        on_disk: true,
    }
    .with_real_paths();
    assert!(places.is_general(&home.join("Desktop")));
    assert!(places.is_general(&real_home.join("Desktop")));
    assert!(places.is_general(&real_home));
    assert!(!places.is_general(&real_home.join("Desktop").join("app")));
}

/// A folder a test marks is general to that test, as the home folder is.
#[test]
fn a_marked_folder_is_general() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    assert!(!is_general(&home));
    mark(&home);
    assert!(is_general(&home));
    assert!(!is_general(&home.join("app")));
}

/// This system's own lookups find its home folder and its temp folder, and
/// a folder made in the temp folder is a project.
#[test]
fn this_system_finds_its_own_folders() {
    let places = Places::of_system();
    assert_eq!(places.style, Style::NATIVE);
    if let Some(home) = std::env::home_dir().filter(|home| !home.as_os_str().is_empty()) {
        assert!(is_general(&home));
        assert!(is_general(&home.join("Desktop")));
        assert!(!is_general(&home.join("Desktop").join("app")));
    }
    assert!(is_general(&std::env::temp_dir()));
    let project = tempfile::tempdir().unwrap();
    assert!(!is_general(project.path()));
    let root = project.path().ancestors().last().unwrap();
    assert!(is_general(root), "{}", root.display());
}

/// A link to a general folder is general, by its real path, and a usual
/// folder in the home folder that leads elsewhere makes where it leads
/// general too.
#[cfg(unix)]
#[test]
fn links_count_by_where_they_lead() {
    let temp = tempfile::tempdir().unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(std::env::temp_dir(), &link).unwrap();
    assert!(is_general(&link));
    assert!(!is_general(&temp.path().join("other")));

    let home = temp.path().join("home");
    let moved = temp.path().join("disk").join("Desk");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&moved).unwrap();
    std::os::unix::fs::symlink(&moved, home.join("Desktop")).unwrap();
    let places = Places {
        style: Style::NATIVE,
        home: Some(home.clone()),
        standard: Vec::new(),
        temp: Vec::new(),
        on_disk: true,
    }
    .with_real_paths();
    assert!(places.is_general(&home.join("Desktop")));
    assert!(places.is_general(&std::fs::canonicalize(&moved).unwrap()));
    assert!(!places.is_general(&moved.join("app")));
}
