//! Live progress for long-running work (cache detection, PC Cleanup scan, cache
//! cleaning). Workers bump atomics and post the path they are reading; a UI thread
//! polls `snapshot()` on its own cadence, so reporting never blocks the work.

use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Default)]
pub struct Progress {
    /// Planned steps (0 = unknown). `step` counts the finished ones.
    pub steps: AtomicU64,
    pub step: AtomicU64,
    /// Directories listed so far.
    pub dirs: AtomicU64,
    /// Matching items found so far.
    pub found: AtomicU64,
    /// Bytes of the matching items found (or freed) so far.
    pub bytes: AtomicU64,
    phase: Mutex<String>,
    current: Mutex<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub steps: u64,
    pub step: u64,
    pub dirs: u64,
    pub found: u64,
    pub bytes: u64,
    /// What is being worked on, e.g. "Windows temp" or "Cargo registry & git".
    pub phase: String,
    /// The folder being read right now.
    pub current: String,
}

impl Progress {
    pub fn with_steps(steps: u64) -> Progress {
        let p = Progress::default();
        p.steps.store(steps, Ordering::Relaxed);
        p
    }

    pub fn set_phase(&self, phase: &str) {
        if let Ok(mut slot) = self.phase.lock() {
            phase.clone_into(&mut slot);
        }
    }

    /// Best effort: a contended slot is skipped, the next directory will update it.
    pub fn set_current(&self, path: &Path) {
        if let Ok(mut slot) = self.current.try_lock() {
            *slot = display(path);
        }
    }

    pub fn finish_step(&self) {
        self.step.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            steps: self.steps.load(Ordering::Relaxed),
            step: self.step.load(Ordering::Relaxed),
            dirs: self.dirs.load(Ordering::Relaxed),
            found: self.found.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            phase: self.phase.lock().map(|s| s.clone()).unwrap_or_default(),
            current: self.current.lock().map(|s| s.clone()).unwrap_or_default(),
        }
    }
}

pub(crate) fn display(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reports_phase_current_and_counters() {
        let p = Progress::with_steps(3);
        p.set_phase("Windows temp");
        p.set_current(Path::new(r"\\?\C:\Windows\Temp\x"));
        p.finish_step();
        p.found.fetch_add(2, Ordering::Relaxed);
        let s = p.snapshot();
        assert_eq!((s.steps, s.step, s.found), (3, 1, 2));
        assert_eq!(s.phase, "Windows temp");
        assert_eq!(s.current, r"C:\Windows\Temp\x");
    }
}
