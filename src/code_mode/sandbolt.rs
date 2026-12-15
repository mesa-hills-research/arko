//! The [`Interpreter`] on Sandbolt, a JavaScript engine in safe Rust. This
//! is the only file that names Sandbolt. Its global object has the
//! language's own names and `__host`, and no module loader, so the engine
//! has no file, network, or process access of its own.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, PoisonError};

use sandbolt::{Engine, Handle, Source, ValueType};

use super::engine::{Arg, EngineError, EngineLimits, Frame, Interpreter};

/// A Sandbolt engine with its one realm.
pub struct Sandbolt {
    engine: Engine,
    /// The engine or the host panicked, so the engine isn't run again.
    broken: bool,
}

impl Interpreter for Sandbolt {
    fn start(
        limits: EngineLimits,
        stop: Box<dyn FnMut() -> bool + Send>,
        to_host: Box<dyn FnMut(&str) -> String + Send>,
    ) -> Result<Self, EngineError> {
        let started = catch_unwind(AssertUnwindSafe(|| {
            let mut engine = Engine::builder()
                .heap_limit(limits.heap_bytes)
                .stack_limit(limits.stack_bytes)
                // Code may catch running out of memory, and an uncaught one
                // still ends the run as `OutOfMemory`.
                .catchable_out_of_memory(true)
                // Jobs run only in `run_jobs`, which the host loop calls.
                .auto_jobs(false)
                // The prelude settles the run from its own promises, and a
                // rejection it leaves unhandled isn't an error of the run.
                .report_unhandled_rejections(false)
                .build()?;
            // `Atomics.wait` throws, so the code never blocks its thread.
            engine.set_can_block(false);
            // A host function is `Fn + Sync`, and `to_host` is neither. Only
            // the engine's thread calls it, and it never calls back into
            // the engine, so the lock is never contended or taken twice.
            let to_host = Mutex::new(to_host);
            engine.scope(|scope| {
                let bridge = scope.new_raw_function("__host", 1, move |scope, call| {
                    let text: String = match call.args.get(0) {
                        Some(arg) if scope.type_of(arg) == ValueType::String => {
                            scope.from_js(arg)?
                        }
                        _ => return Err(scope.throw_type_error("__host expects a string")),
                    };
                    let answer = {
                        let mut to_host = to_host.lock().unwrap_or_else(PoisonError::into_inner);
                        to_host(&text)
                    };
                    // A stop the host asked for while it answered ends the
                    // run here, before the code can make another call.
                    scope.check_interrupt()?;
                    scope.new_string(&answer)
                })?;
                scope.define_global("__host", bridge)
            })?;
            // Set last, so starting the engine never polls it.
            engine.set_interrupt_handler(stop);
            Ok(engine)
        }));
        match started {
            Ok(Ok(engine)) => Ok(Self {
                engine,
                broken: false,
            }),
            Ok(Err(error)) => Err(error_of(error)),
            Err(panic) => Err(panicked(&*panic)),
        }
    }

    fn eval(&mut self, file: &str, source: &str) -> Result<(), EngineError> {
        let source = Source::new(source).name(file).strict(true);
        self.run(|engine| engine.run(source))
    }

    fn call(&mut self, function: &str, args: &[Arg<'_>]) -> Result<(), EngineError> {
        self.run(|engine| {
            engine.scope(|scope| {
                let global = scope.global()?;
                let callee: Handle<'_> = scope.get(global, function)?;
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(match *arg {
                        Arg::Text(text) => scope.new_string(text)?,
                        Arg::Number(number) => scope.number(number)?,
                        Arg::Bool(value) => scope.boolean(value)?,
                    });
                }
                scope.call::<()>(callee, (), values)
            })
        })
    }

    fn run_jobs(&mut self) -> Result<(), EngineError> {
        self.run(Engine::run_jobs)
    }

    fn heap_bytes(&self) -> u64 {
        self.engine.heap_used() as u64
    }
}

impl Sandbolt {
    /// Runs `f` on the engine. A panic in the engine, or in the `stop` or
    /// `to_host` it calls, is the engine's failure, and the engine isn't
    /// run again. Sandbolt reports its own panics as `Internal` and lets
    /// the host's unwind to here.
    fn run(
        &mut self,
        f: impl FnOnce(&mut Engine) -> Result<(), sandbolt::EngineError>,
    ) -> Result<(), EngineError> {
        if self.broken {
            return Err(EngineError::Failed(
                "The engine failed earlier in the run.".into(),
            ));
        }
        let engine = &mut self.engine;
        match catch_unwind(AssertUnwindSafe(|| f(engine))) {
            Ok(Err(error @ sandbolt::EngineError::Internal { .. })) => {
                self.broken = true;
                Err(error_of(error))
            }
            Ok(ran) => ran.map_err(error_of),
            Err(panic) => {
                self.broken = true;
                Err(panicked(&*panic))
            }
        }
    }
}

/// A panic in the engine as its failure.
fn panicked(panic: &(dyn Any + Send)) -> EngineError {
    let what = if let Some(text) = panic.downcast_ref::<&str>() {
        text
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text
    } else {
        "a panic"
    };
    EngineError::Failed(format!("The engine failed ({what})."))
}

/// Sandbolt's error as the interface's. Sandbolt tells an interrupt and an
/// exhausted heap apart from what code throws, so no message is read.
fn error_of(error: sandbolt::EngineError) -> EngineError {
    match error {
        sandbolt::EngineError::Thrown(exception) => EngineError::Thrown {
            message: exception.to_string(),
            frames: frames_of(exception.frames),
        },
        // The RangeError the script didn't catch, which Sandbolt reports on
        // its own. Its message is the one the script would have caught.
        sandbolt::EngineError::StackOverflow { frames } => EngineError::Thrown {
            message: "RangeError: Maximum call stack size exceeded".into(),
            frames: frames_of(frames),
        },
        sandbolt::EngineError::OutOfMemory { .. } => EngineError::OutOfMemory,
        // No deadline is set, so only `stop` ends a run early.
        sandbolt::EngineError::Interrupted { .. }
        | sandbolt::EngineError::DeadlineExceeded { .. } => EngineError::Interrupted,
        sandbolt::EngineError::Failed(message) => EngineError::Failed(message),
        sandbolt::EngineError::Internal { message } => {
            EngineError::Failed(format!("The engine failed ({message})."))
        }
        other => EngineError::Failed(format!("The engine failed ({other}).")),
    }
}

fn frames_of(frames: Vec<sandbolt::Frame>) -> Vec<Frame> {
    frames
        .into_iter()
        .map(|frame| Frame {
            file: frame.file,
            line: frame.line,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_mode::engine::line_in;

    fn limits() -> EngineLimits {
        EngineLimits {
            heap_bytes: 16 * 1024 * 1024,
            stack_bytes: 256 * 1024,
        }
    }

    #[test]
    fn a_panic_in_the_host_fails_the_run_and_the_engine_isnt_run_again() {
        let mut engine = Sandbolt::start(
            limits(),
            Box::new(|| false),
            Box::new(|_: &str| -> String { panic!("the host broke") }),
        )
        .unwrap();
        engine
            .eval("prelude.js", "globalThis.f = () => __host('x');")
            .unwrap();
        assert_eq!(
            engine.call("f", &[]),
            Err(EngineError::Failed(
                "The engine failed (the host broke).".into()
            ))
        );
        assert_eq!(
            engine.eval("code.js", "1;"),
            Err(EngineError::Failed(
                "The engine failed earlier in the run.".into()
            ))
        );
    }

    #[test]
    fn a_call_passes_text_numbers_and_booleans_as_they_are() {
        let heard = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let mut engine = Sandbolt::start(
            limits(),
            Box::new(|| false),
            Box::new({
                let heard = heard.clone();
                move |text: &str| {
                    *heard.lock().unwrap() = text.to_string();
                    String::new()
                }
            }),
        )
        .unwrap();
        engine
            .eval(
                "prelude.js",
                "globalThis.f = (...args) => __host(JSON.stringify(args.map((a) => [typeof a, a])));",
            )
            .unwrap();
        engine
            .call(
                "f",
                &[
                    Arg::Text("a \"quoted\"\nline"),
                    Arg::Number(7.5),
                    Arg::Bool(true),
                ],
            )
            .unwrap();
        assert_eq!(
            *heard.lock().unwrap(),
            r#"[["string","a \"quoted\"\nline"],["number",7.5],["boolean",true]]"#
        );
    }

    #[test]
    fn a_stop_asked_for_during_a_host_call_ends_the_run_before_the_next() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut engine = Sandbolt::start(
            limits(),
            Box::new({
                let calls = calls.clone();
                move || calls.load(std::sync::atomic::Ordering::SeqCst) > 0
            }),
            Box::new({
                let calls = calls.clone();
                move |_: &str| {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    String::new()
                }
            }),
        )
        .unwrap();
        assert_eq!(
            engine.eval("code.js", "__host('one'); __host('two');"),
            Err(EngineError::Interrupted)
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn the_host_takes_only_a_string() {
        let mut engine = Sandbolt::start(
            limits(),
            Box::new(|| false),
            Box::new(|_: &str| -> String { unreachable!() }),
        )
        .unwrap();
        for call in ["__host();", "__host(17);"] {
            match engine.eval("code.js", call) {
                Err(EngineError::Thrown { message, .. }) => {
                    assert_eq!(message, "TypeError: __host expects a string");
                }
                other => panic!("{call} {other:?}"),
            }
        }
    }

    #[test]
    fn eval_is_strict_and_names_its_frames_by_file() {
        let mut engine = Sandbolt::start(
            limits(),
            Box::new(|| false),
            Box::new(|_: &str| String::new()),
        )
        .unwrap();
        match engine.eval("code.js", "\nundeclared = 1;") {
            Err(EngineError::Thrown { message, frames }) => {
                assert!(message.starts_with("ReferenceError"), "{message}");
                assert_eq!(line_in(&frames, "code.js"), Some(2));
            }
            other => panic!("{other:?}"),
        }
    }
}
