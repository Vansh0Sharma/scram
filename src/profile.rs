//! Opt-in numeric stage timings for isolated benchmark processes. Redirect
//! stderr to a local file. Never pass request data as a label.
use std::{
    sync::LazyLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
pub static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("SCRAM_PROFILE").is_some());
pub fn sample(label: &'static str, id: u64, value: u128) {
    if *ENABLED {
        use std::io::Write;
        let _ = writeln!(std::io::stderr().lock(), "stage {label} {id} {value}");
    }
}
pub fn mark(label: &'static str, id: u64, start: Instant) {
    if *ENABLED {
        sample(label, id, start.elapsed().as_micros());
    }
}
pub fn stamp(label: &'static str, id: u64) {
    if *ENABLED {
        sample(
            label,
            id,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros(),
        );
    }
}
pub struct Span(&'static str, Option<Instant>);
pub fn span(label: &'static str) -> Span {
    Span(label, ENABLED.then(Instant::now))
}
impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            mark(self.0, 0, start)
        }
    }
}
