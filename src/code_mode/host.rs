//! Runs the prelude and the async function body on an [`Interpreter`]. The
//! host forwards tool calls and returns their results. It runs on the
//! interpreter thread in the runner process and in engine tests. The host
//! uses its own flags rather than engine messages to decide why execution
//! ended.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::engine::{Arg, EngineError, EngineLimits, Interpreter, line_in};
use super::protocol::{Answer, Call, Done, Ended, Limits, Start};
use super::{MAX_CALL_BYTES, MAX_LOG_BYTES, MAX_MESSAGE_CHARS, MAX_RESULT_CHARS, MAX_UNREAD};
use crate::lock;

/// The prelude's file name in stacks.
const PRELUDE_FILE: &str = "prelude.js";
/// The code's file name in stacks.
const CODE_FILE: &str = "code.js";
const PRELUDE: &str = include_str!("prelude.js");

/// Where the code's calls go and their answers come from.
pub trait Calls: Send {
    /// Sends `call` on. False when nobody takes it.
    fn send(&mut self, call: Call) -> bool;
    /// Waits for the next answer. `None` when none will come.
    fn answer(&mut self) -> Option<Answer>;
}

/// What the prelude tells the host, through `__host`.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum FromPrelude {
    Call {
        id: u64,
        tool: String,
        args: serde_json::Value,
    },
    Log {
        line: String,
    },
    Done {
        value: Option<String>,
        unread: Vec<String>,
    },
    Failed {
        refused: bool,
        tool: Option<String>,
    },
}

/// Why the host itself stopped the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    ComputeLimit,
    CallLimit,
    /// `stop` was set from outside.
    Asked,
}

/// What the prelude has said, and the host's count of the run.
#[derive(Default)]
struct State {
    log: Vec<String>,
    log_bytes: usize,
    log_left_out: u64,
    value_left_out: u64,
    calls: u32,
    /// Calls sent and not answered yet.
    outstanding: u32,
    done: Option<Ended>,
    failed: Option<(bool, Option<String>)>,
    /// A message from the prelude the host couldn't read.
    garbled: Option<String>,
}

/// How long the code has computed, and whether it may go on. The engine's
/// `stop` reads it as the code runs, and the host loop and `__host` keep
/// it, all on the interpreter's thread.
struct Clock {
    limit: Duration,
    times: Mutex<Times>,
}

#[derive(Default)]
struct Times {
    spent: Duration,
    /// When the code began computing, while it computes.
    since: Option<Instant>,
    stopped: Option<Stopped>,
}

impl Times {
    fn used(&self) -> Duration {
        self.spent
            + self.since.map_or(Duration::ZERO, |since| {
                now().saturating_duration_since(since)
            })
    }
}

/// The time now, as the clock of computing reads it.
fn now() -> Instant {
    #[cfg(test)]
    if let Some(now) = HELD.with(std::cell::Cell::get) {
        return now;
    }
    Instant::now()
}

#[cfg(test)]
thread_local! {
    /// The time a test holds on the interpreter's thread, in place of the
    /// system's, and moves itself.
    pub(super) static HELD: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

impl Clock {
    fn used(&self) -> Duration {
        lock(&self.times).used()
    }

    fn stopped(&self) -> Option<Stopped> {
        lock(&self.times).stopped
    }

    fn stop(&self, why: Stopped) {
        lock(&self.times).stopped = Some(why);
    }

    /// Whether the code stops now, as the engine polls it. It stops once it
    /// was stopped, when `asked` says so, or once it computed past the limit.
    fn poll(&self, asked: bool) -> bool {
        let mut times = lock(&self.times);
        if times.stopped.is_none() {
            times.stopped = if asked {
                Some(Stopped::Asked)
            } else if times.used() > self.limit {
                Some(Stopped::ComputeLimit)
            } else {
                None
            };
        }
        times.stopped.is_some()
    }

    /// Times `f`, which runs code.
    fn computing<T>(&self, f: impl FnOnce() -> T) -> T {
        lock(&self.times).since = Some(now());
        let result = f();
        let mut times = lock(&self.times);
        times.spent = times.used();
        times.since = None;
        result
    }

    /// Runs `f`, which may wait (for room in Arko's pipe), off the clock.
    fn waiting<T>(&self, f: impl FnOnce() -> T) -> T {
        let computing = {
            let mut times = lock(&self.times);
            let computing = times.since.is_some();
            if computing {
                times.spent = times.used();
                times.since = None;
            }
            computing
        };
        let result = f();
        if computing {
            lock(&self.times).since = Some(now());
        }
        result
    }
}

/// Runs `start`'s code on a fresh `E` and says how it ended. Its calls go
/// to `calls`, at most `start.limits.calls` of them, and `stop` stops it
/// from outside.
pub fn run<E: Interpreter>(
    start: &Start,
    calls: impl Calls + 'static,
    stop: Arc<AtomicBool>,
) -> Done {
    let limits = start.limits;
    let state = Arc::new(Mutex::new(State::default()));
    let clock = Arc::new(Clock {
        limit: Duration::from_millis(limits.compute_ms),
        times: Mutex::default(),
    });
    let calls = Arc::new(Mutex::new(calls));
    let polled = {
        let clock = clock.clone();
        move || clock.poll(stop.load(Ordering::Relaxed))
    };
    let to_host = {
        let (state, clock, calls) = (state.clone(), clock.clone(), calls.clone());
        move |text: &str| hear(text, &state, &clock, &calls, limits)
    };
    let engine_limits = EngineLimits {
        heap_bytes: usize::try_from(limits.heap_bytes).unwrap_or(usize::MAX),
        stack_bytes: usize::try_from(limits.stack_bytes).unwrap_or(usize::MAX),
    };
    let (ended, heap_bytes) = match E::start(engine_limits, Box::new(polled), Box::new(to_host)) {
        Ok(mut engine) => {
            let ended = drive(&mut engine, start, &state, &clock, &calls);
            (ended, engine.heap_bytes())
        }
        Err(error) => (failed(error), 0),
    };
    let state = std::mem::take(&mut *lock(&state));
    Done {
        ended,
        log: state.log,
        log_left_out: state.log_left_out,
        value_left_out: state.value_left_out,
        calls: state.calls,
        heap_bytes,
        compute_ms: u64::try_from(clock.used().as_millis()).unwrap_or(u64::MAX),
    }
}

/// What the host loop finds after the engine ran.
enum Next {
    Ended(Ended),
    /// The code failed, and the prelude kept what it threw.
    Rethrow {
        refused: bool,
        tool: Option<String>,
    },
    /// It waits for an answer.
    Answer,
}

/// The prelude, the code, and then answers in until the code ends.
fn drive<E: Interpreter>(
    engine: &mut E,
    start: &Start,
    state: &Mutex<State>,
    clock: &Clock,
    calls: &Mutex<impl Calls>,
) -> Ended {
    let names = serde_json::to_string(&start.tools).unwrap_or_else(|_| "[]".into());
    let setup = engine
        .eval(PRELUDE_FILE, PRELUDE)
        .and_then(|()| engine.call("__setup", &[Arg::Text(&names)]));
    if let Err(error) = setup {
        return Ended::Failed {
            message: format!("The prelude failed: {error:?}"),
        };
    }
    // On the wrapper's first line, so the code's lines keep their numbers.
    let wrapped = format!("__run(async () => {{{}\n}});", start.code);
    if let Err(error) = clock.computing(|| engine.eval(CODE_FILE, &wrapped)) {
        return ended_by(error, true, clock);
    }
    loop {
        if let Err(error) = clock.computing(|| engine.run_jobs()) {
            return ended_by(error, false, clock);
        }
        if let Some(stopped) = clock.stopped() {
            return limit_ended(stopped);
        }
        let next = {
            let mut current = lock(state);
            if let Some(message) = current.garbled.take() {
                Next::Ended(Ended::Failed { message })
            } else if let Some(done) = current.done.take() {
                Next::Ended(done)
            } else if let Some((refused, tool)) = current.failed.take() {
                Next::Rethrow { refused, tool }
            } else if current.outstanding == 0 {
                Next::Ended(Ended::Unsettled)
            } else {
                Next::Answer
            }
        };
        match next {
            Next::Ended(ended) => return ended,
            // The prelude kept what the code threw, for the engine to tell.
            Next::Rethrow { refused, tool } => {
                return match clock.computing(|| engine.call("__rethrow", &[])) {
                    Err(EngineError::Thrown {
                        message: text,
                        frames,
                    }) => Ended::Threw {
                        line: line_in(&frames, CODE_FILE),
                        message: message(text),
                        compiling: false,
                        refused,
                        tool,
                    },
                    Err(error) => ended_by(error, false, clock),
                    Ok(()) => Ended::Failed {
                        message: "The code failed with nothing thrown.".into(),
                    },
                };
            }
            Next::Answer => {}
        }
        let Some(answer) = lock(calls).answer() else {
            return Ended::Failed {
                message: "Arko stopped answering.".into(),
            };
        };
        lock(state).outstanding -= 1;
        // The result goes in as a string of its own, never through JSON.
        let settled = clock.computing(|| {
            engine.call(
                "__settle",
                &[
                    Arg::Number(answer.id as f64),
                    Arg::Bool(answer.ok),
                    Arg::Text(&answer.text),
                    Arg::Bool(answer.refused),
                ],
            )
        });
        if let Err(error) = settled {
            return ended_by(error, false, clock);
        }
    }
}

/// Handles a prelude message. `__host` replies with an empty string unless
/// the host refuses the call, in which case it returns the reason.
fn hear(
    text: &str,
    state: &Mutex<State>,
    clock: &Clock,
    calls: &Mutex<impl Calls>,
    limits: Limits,
) -> String {
    let too_long = text.len() > MAX_CALL_BYTES;
    let message = match serde_json::from_str::<FromPrelude>(text) {
        Ok(message) => message,
        Err(error) => {
            lock(state).garbled = Some(format!("The prelude said something unreadable ({error})."));
            return String::new();
        }
    };
    match message {
        FromPrelude::Call { id, tool, args } => {
            let made = lock(state).calls;
            if made >= limits.calls {
                clock.stop(Stopped::CallLimit);
                return format!(
                    "The code made {} tool calls, the most a run may make.",
                    limits.calls
                );
            }
            if too_long {
                return format!(
                    "The arguments of tools.{tool} are {} MB, over the {} MB a call may send.",
                    (text.len() + 512 * 1024) / (1024 * 1024),
                    MAX_CALL_BYTES / (1024 * 1024)
                );
            }
            lock(state).calls += 1;
            // Arko may take a while to read it, which isn't computing.
            if !clock.waiting(|| lock(calls).send(Call { id, tool, args })) {
                return "Arko stopped taking calls.".into();
            }
            lock(state).outstanding += 1;
        }
        FromPrelude::Log { line } => {
            let mut state = lock(state);
            if state.log_bytes + line.len() <= MAX_LOG_BYTES {
                state.log_bytes += line.len();
                state.log.push(line);
            } else {
                state.log_left_out += 1;
            }
        }
        FromPrelude::Done { value, unread } => {
            let value = value.map(|value| cut(&value, MAX_RESULT_CHARS));
            let unread = unread
                .iter()
                .take(MAX_UNREAD)
                .map(|line| cut(line, MAX_MESSAGE_CHARS).0)
                .collect();
            let mut state = lock(state);
            let value = value.map(|(kept, left_out)| {
                state.value_left_out = left_out;
                kept
            });
            state.done = Some(Ended::Returned { value, unread });
        }
        FromPrelude::Failed { refused, tool } => lock(state).failed = Some((refused, tool)),
    }
    String::new()
}

/// How the run ended at `error`, from the host's own flags first.
/// `compiling` says the error came as the code was read.
fn ended_by(error: EngineError, compiling: bool, clock: &Clock) -> Ended {
    if let Some(stopped) = clock.stopped() {
        return limit_ended(stopped);
    }
    match error {
        EngineError::Thrown {
            message: text,
            frames,
        } => Ended::Threw {
            line: line_in(&frames, CODE_FILE),
            message: message(text),
            compiling,
            refused: false,
            tool: None,
        },
        EngineError::OutOfMemory => Ended::OutOfMemory { line: None },
        EngineError::Interrupted => Ended::Failed {
            message: "The engine stopped the code without a reason.".into(),
        },
        EngineError::Failed(message) => Ended::Failed { message },
    }
}

/// `text`'s first `most` characters, and how many it left out.
fn cut(text: &str, most: usize) -> (String, u64) {
    match text.char_indices().nth(most) {
        Some((end, _)) => (text[..end].to_string(), text[end..].chars().count() as u64),
        None => (text.to_string(), 0),
    }
}

/// A thrown error's message, cut to what the runner keeps.
fn message(text: String) -> String {
    match cut(&text, MAX_MESSAGE_CHARS) {
        (kept, 0) => kept,
        (kept, left_out) => format!("{kept} [{left_out} more characters left out]"),
    }
}

fn limit_ended(stopped: Stopped) -> Ended {
    match stopped {
        Stopped::ComputeLimit => Ended::ComputeLimit,
        Stopped::CallLimit => Ended::CallLimit,
        Stopped::Asked => Ended::Failed {
            message: "The run was stopped.".into(),
        },
    }
}

fn failed(error: EngineError) -> Ended {
    Ended::Failed {
        message: format!("The engine didn't start: {error:?}"),
    }
}
