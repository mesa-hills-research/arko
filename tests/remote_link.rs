//! The links `arko` prints at the line prompt hold codes that reach no file:
//! not its log, even at its finest level, nor any other file in Arko's
//! folder or the workspace. Nor does the cookie a browser gets for one.

#![cfg(all(unix, feature = "tui", feature = "remote"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Ends `arko` when dropped, also when the test fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The lines `arko` prints, as they come.
fn lines(stdout: ChildStdout) -> mpsc::Receiver<String> {
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if send.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// The next link `arko` prints, as (address, code).
fn next_link(lines: &mpsc::Receiver<String>) -> (String, String) {
    let mut seen = Vec::new();
    loop {
        let Ok(line) = lines.recv_timeout(Duration::from_secs(30)) else {
            panic!("arko prints a link, but printed {seen:?}");
        };
        seen.push(line.clone());
        if let Some(at) = line.find("http://") {
            let url = line[at..].split_whitespace().next().unwrap().to_string();
            let (address, code) = url.split_once("/#key=").expect("the link has a code");
            return (
                address.trim_start_matches("http://").to_string(),
                code.to_string(),
            );
        }
    }
}

/// Waits until `arko` prints a line that ends with `end`.
fn wait_for(lines: &mpsc::Receiver<String>, end: &str) {
    let mut seen = Vec::new();
    loop {
        let Ok(line) = lines.recv_timeout(Duration::from_secs(30)) else {
            panic!("arko says {end:?}, but printed {seen:?}");
        };
        if line.ends_with(end) {
            return;
        }
        seen.push(line);
    }
}

/// Sends `request` to `address` and gives the whole answer.
fn http(address: &str, request: &str) -> String {
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

/// Every file under `dir`.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}

#[test]
fn the_printed_links_codes_reach_no_file() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut arko = Command::new(env!("CARGO_BIN_EXE_arko"))
        .args(["--repl", "-m", "luna", "--remote", "127.0.0.1:0"])
        .current_dir(&work)
        .env("ARKO_HOME", temp.path().join("arko"))
        .env("RUST_LOG", "trace")
        .env("NO_COLOR", "1")
        .env("OPENAI_API_KEY", "test-key")
        .env("ARKO_OPENAI_AUTH", "api-key")
        .env_remove("ARKO_CODEX_AUTH")
        .env_remove("ARKO_REMOTE_HOST")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = arko.stdin.take().unwrap();
    let lines = lines(arko.stdout.take().unwrap());
    let arko = Running(arko);
    let mut secrets = Vec::new();

    // The link printed as the page starts, traded for a cookie that waits.
    let (address, code) = next_link(&lines);
    secrets.push(code.clone());
    let body = format!(r#"{{"key": "{code}"}}"#);
    let answer = http(
        &address,
        &format!(
            "POST /api/session HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
    let cookie = answer
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .and_then(|cookie| cookie.split(';').next())
        .unwrap()
        .to_string();
    secrets.push(cookie.split_once('=').unwrap().1.to_string());

    // The user lets it in, and shows the links again.
    writeln!(input, "/remote allow").unwrap();
    wait_for(&lines, "can open the web page.");
    writeln!(input, "/remote").unwrap();
    let (_, code) = next_link(&lines);
    secrets.push(code);
    let answer = http(
        &address,
        &format!(
            "GET /api/session HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(answer.starts_with("HTTP/1.1 204"), "{answer}");
    drop(arko);
    drop(input);

    let files = files_in(temp.path());
    assert!(
        files.iter().any(|path| path.ends_with("arko.log")),
        "the session has its log"
    );
    for path in &files {
        let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
        assert!(!text.contains("#key="), "{} holds a link", path.display());
        for secret in &secrets {
            assert!(
                !text.contains(secret.as_str()),
                "{} holds a code or a cookie",
                path.display()
            );
        }
    }
}
