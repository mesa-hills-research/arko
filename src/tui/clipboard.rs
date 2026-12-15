//! Arko copies text to the system clipboard and through the terminal with
//! OSC 52 (`termelon`'s `copy_to_clipboard`). OSC 52 can reach the user's
//! clipboard over SSH if the terminal supports it. GNOME Terminal doesn't.
//!
//! `arboard` supports macOS, Windows, X11, and Wayland compositors with the
//! data-control protocol. It tries Wayland before X11. On X11 and Wayland,
//! the copying process owns the text. Arko keeps a single clipboard open
//! for the entire run. At exit `arboard` transfers the text to a clipboard
//! manager if available.
//!
//! Arko also sets the primary selection on X11 and Wayland so middle-click
//! pastes the text. Some clipboard bridges read this selection. For
//! example, open-vm-tools sends the host whichever selection changed last.
//! It uses the primary selection if the clipboard doesn't report a change,
//! as happens with both XWayland's copy of a Wayland clipboard and
//! `arboard`. Setting both ensures the host gets the text.
//!
//! On GNOME and other compositors without data-control, `arboard` falls
//! back to XWayland. The compositor forwards both selections to Wayland
//! apps. If `arboard` can't reach a clipboard, Arko tries `wl-copy`,
//! `xclip`, or `xsel` if installed. Without data-control, `wl-copy` opens a
//! window to acquire focus. This makes the taskbar flicker once per
//! selection, so it's only a fallback.

use std::sync::Mutex;

/// What became of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Copied {
    /// The system clipboard has it.
    System,
    /// Only the terminal can take it (OSC 52). Over SSH, or without a
    /// display, this machine's clipboard isn't the user's.
    Terminal,
    /// Nothing could take it, and this is what would fix that.
    Failed(String),
}

/// What the status line says when only the terminal could have taken a copy
/// and it isn't known to take one.
pub const NOT_SENT: &str =
    "Couldn't copy, because this terminal isn't known to take copies (OSC 52)";

/// The clipboard, kept from the first copy to the end of the run.
static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

/// Copies `text` to the system clipboard (the caller sends OSC 52 too).
pub fn copy(text: &str) -> Copied {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return Copied::Terminal;
    }
    let error = match system(text) {
        Ok(()) => return Copied::System,
        Err(error) => error,
    };
    log::info!("the system clipboard didn't take a copy: {error}");
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let wayland = set("WAYLAND_DISPLAY");
        if programs(wayland)
            .iter()
            .any(|program| copy_with(text, program))
        {
            return Copied::System;
        }
        if !set("DISPLAY") && !wayland {
            return Copied::Terminal;
        }
        if wayland {
            return Copied::Failed(
                "Couldn't copy, because this desktop's clipboard needs wl-clipboard (install it)"
                    .into(),
            );
        }
        Copied::Failed(
            "Couldn't copy, because this desktop's clipboard needs xclip (install it)".into(),
        )
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    Copied::Failed(format!("Couldn't copy to the clipboard ({error})"))
}

/// Copies through arboard, with the clipboard kept for the run.
fn system(text: &str) -> Result<(), String> {
    let mut clipboard = CLIPBOARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if clipboard.is_none() {
        *clipboard = Some(arboard::Clipboard::new().map_err(|error| error.to_string())?);
    }
    let result = clipboard.as_mut().map(|clipboard| {
        clipboard.set_text(text.to_string())?;
        #[cfg(all(unix, not(target_os = "macos")))]
        primary(clipboard, text);
        Ok::<(), arboard::Error>(())
    });
    match result {
        Some(Ok(())) => Ok(()),
        Some(Err(error)) => {
            // Opened again next time (the display may have come back).
            *clipboard = None;
            Err(error.to_string())
        }
        None => Err("no clipboard".into()),
    }
}

/// Puts `text` in the primary selection too, where the desktop has one.
/// The copy counts as made without it.
#[cfg(all(unix, not(target_os = "macos")))]
fn primary(clipboard: &mut arboard::Clipboard, text: &str) {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    let set = clipboard
        .set()
        .clipboard(LinuxClipboardKind::Primary)
        .text(text.to_string());
    if let Err(error) = set {
        log::info!("the primary selection didn't take a copy: {error}");
    }
}

/// A clipboard program, with its arguments for the clipboard and for the
/// primary selection.
#[cfg(all(unix, not(target_os = "macos")))]
struct Program<'a> {
    name: &'a str,
    clipboard: &'a [&'a str],
    primary: &'a [&'a str],
}

#[cfg(all(unix, not(target_os = "macos")))]
const WL_COPY: Program<'static> = Program {
    name: "wl-copy",
    clipboard: &[],
    primary: &["--primary"],
};

#[cfg(all(unix, not(target_os = "macos")))]
const XCLIP: Program<'static> = Program {
    name: "xclip",
    clipboard: &["-selection", "clipboard"],
    primary: &["-selection", "primary"],
};

#[cfg(all(unix, not(target_os = "macos")))]
const XSEL: Program<'static> = Program {
    name: "xsel",
    clipboard: &["--clipboard", "--input"],
    primary: &["--primary", "--input"],
};

/// The clipboard programs tried in turn when arboard can't copy, on a
/// Wayland desktop (`wayland`) or an X11 one.
#[cfg(all(unix, not(target_os = "macos")))]
fn programs(wayland: bool) -> &'static [Program<'static>] {
    if wayland {
        &[WL_COPY, XCLIP]
    } else {
        &[XCLIP, XSEL]
    }
}

/// Copies through `program` to the clipboard, then to the primary
/// selection. Whether the clipboard took it, which is what counts.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_with(text: &str, program: &Program) -> bool {
    if !run(text, program.name, program.clipboard) {
        return false;
    }
    if !run(text, program.name, program.primary) {
        log::info!(
            "{} didn't take a copy for the primary selection",
            program.name
        );
    }
    true
}

/// Copies through the clipboard program `program`, when it is installed.
#[cfg(all(unix, not(target_os = "macos")))]
fn run(text: &str, program: &str, args: &[&str]) -> bool {
    use std::io::Write;
    let child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    // (wl-copy and xclip go on in the background to serve the clipboard,
    // and the program started returns.)
    child.wait().is_ok_and(|status| status.success())
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;

    /// A clipboard program that isn't installed takes nothing, so the next
    /// way is tried.
    #[test]
    fn a_program_that_isnt_installed_takes_nothing() {
        assert!(!run("text", "arko-no-such-clipboard-program", &[]));
    }

    /// When arboard can't copy, wl-copy is tried first on Wayland and
    /// xclip on X11, and each of them sets the primary selection too.
    #[test]
    fn programs_are_tried_by_desktop_and_set_the_primary_selection() {
        let names = |wayland| {
            programs(wayland)
                .iter()
                .map(|program| program.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(true), ["wl-copy", "xclip"]);
        assert_eq!(names(false), ["xclip", "xsel"]);
        for program in programs(true).iter().chain(programs(false)) {
            assert!(
                program.primary.iter().any(|arg| arg.contains("primary")),
                "{} sets the primary selection",
                program.name
            );
        }
    }

    /// Runs a stand-in clipboard program that logs the selection it is
    /// asked for and the text it gets, and fails for the selection
    /// `fails`. Returns what `copy_with` returned and the log.
    fn copy_with_stand_in(fails: &str) -> (bool, String) {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("clipboard.sh");
        let log = dir.path().join("log");
        std::fs::write(
            &script,
            format!("printf '%s=%s\\n' \"$1\" \"$(cat)\" >> \"$2\"\n[ \"$1\" != {fails} ]\n"),
        )
        .unwrap();
        let script = script.to_str().unwrap();
        let log = log.to_str().unwrap();
        // (Run by sh, so the script needn't be executable.)
        let program = Program {
            name: "sh",
            clipboard: &[script, "clipboard", log],
            primary: &[script, "primary", log],
        };
        let copied = copy_with("arko text", &program);
        let log = std::fs::read_to_string(log).unwrap_or_default();
        (copied, log)
    }

    /// A clipboard program gets the text for the clipboard, then for the
    /// primary selection.
    #[test]
    fn a_copy_goes_to_the_clipboard_and_the_primary_selection() {
        assert_eq!(
            copy_with_stand_in("none"),
            (true, "clipboard=arko text\nprimary=arko text\n".into())
        );
    }

    /// The copy counts as made when the clipboard took it, even if the
    /// primary selection didn't.
    #[test]
    fn the_clipboard_alone_counts_as_a_copy() {
        assert_eq!(
            copy_with_stand_in("primary"),
            (true, "clipboard=arko text\nprimary=arko text\n".into())
        );
    }

    /// A program that can't set the clipboard isn't asked for the primary
    /// selection, so the next program sets both.
    #[test]
    fn a_program_that_cant_set_the_clipboard_sets_nothing_else() {
        assert_eq!(
            copy_with_stand_in("clipboard"),
            (false, "clipboard=arko text\n".into())
        );
    }
}
