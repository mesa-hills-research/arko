//! The time the terminal view counts its times from: how long a call has
//! run, a worker's time and the cache's timer. A test can hold it still, so
//! what it draws doesn't change with how long the test takes.

/// The time now, in Unix milliseconds.
pub(super) fn now_ms() -> i64 {
    #[cfg(test)]
    if let Some(now) = HELD.get() {
        return now;
    }
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
thread_local! {
    /// The time a test holds on its thread, in place of the clock's.
    pub(super) static HELD: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Holds the clock at a time a test chose until it's dropped.
#[cfg(test)]
pub(super) struct Held;

#[cfg(test)]
impl Held {
    pub(super) fn at(now: i64) -> Self {
        HELD.set(Some(now));
        Held
    }
}

#[cfg(test)]
impl Drop for Held {
    fn drop(&mut self) {
        HELD.set(None);
    }
}
