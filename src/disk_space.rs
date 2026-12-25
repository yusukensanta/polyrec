//! Free-disk-space checks for the recording output location — used both before
//! starting a recording (refuse to start if there's clearly not enough room) and
//! periodically during one (stop gracefully instead of letting Media Foundation
//! fail mid-write and produce a corrupt/truncated file with no explanation).

use crate::error::{AppError, ResultExt};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::PCWSTR;

/// Below this, refuse to start a new recording and stop an in-progress one.
/// 500 MB is a few seconds of buffer at typical recording bitrates (see
/// `encode::writer::video_bitrate_bps`) — enough to finalize cleanly rather
/// than fail mid-write.
pub const MIN_FREE_BYTES: u64 = 500 * 1024 * 1024;

/// Rate-limited low-disk-space guard shared by every write loop that needs
/// one (the manual-recording actor and the highlight-buffer actor) --
/// checking every frame would mean a syscall 30-60+ times a second for no
/// benefit; a few seconds of lag between "disk went low" and "stopped" is
/// fine given the goal is stopping before Media Foundation fails mid-write,
/// not stopping at the exact byte it would have failed. Checks every
/// `CHECK_INTERVAL`.
pub struct DiskSpaceGuard {
    path: PathBuf,
    last_check: Instant,
}

/// How often a `DiskSpaceGuard` really checks.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);

impl DiskSpaceGuard {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_check: Instant::now(),
        }
    }

    /// A no-op unless `CHECK_INTERVAL` has elapsed since the last real check.
    /// Returns `true` (and sets `disk_full_flag`) once free space on `path`
    /// drops below `MIN_FREE_BYTES` -- the caller should stop its write loop
    /// in that case. `context` (e.g. "recording", "highlight buffering") is
    /// folded into the log message so it's clear which loop stopped.
    pub fn should_stop(&mut self, disk_full_flag: &AtomicBool, context: &str) -> bool {
        if self.last_check.elapsed() < CHECK_INTERVAL {
            return false;
        }
        self.last_check = Instant::now();
        match free_bytes(&self.path) {
            Ok(free) if free < MIN_FREE_BYTES => {
                tracing::warn!(
                    "disk space low ({} MB free on {}) -- stopping {context} early",
                    free / (1024 * 1024),
                    self.path.display()
                );
                disk_full_flag.store(true, Ordering::Relaxed);
                true
            }
            Ok(_) => false,
            Err(e) => {
                tracing::warn!("{context} disk space check failed, continuing: {e}");
                false
            }
        }
    }
}

/// From this much of the drive used on, the dashboard says it's nearly full.
pub const NEARLY_FULL_PERCENT: u8 = 90;

/// A volume's size and what's free on it, in bytes, as far as the current
/// user may use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

impl Space {
    /// How much of the volume is used, in whole percent, if it's
    /// `NEARLY_FULL_PERCENT` or more.
    pub fn nearly_full(self) -> Option<u8> {
        if self.total == 0 {
            return None;
        }
        let used = self.total.saturating_sub(self.free);
        let percent = (u128::from(used) * 100 / u128::from(self.total)) as u8;
        (percent >= NEARLY_FULL_PERCENT).then_some(percent)
    }
}

/// Bytes free to the current user on the volume containing `path`.
pub fn free_bytes(path: &Path) -> Result<u64, AppError> {
    space(path).map(|space| space.free)
}

/// The size of, and space free on, the volume containing `path`. `path` must
/// already exist (a directory, typically) — pass the actual output directory,
/// not a not-yet-created file path within it.
pub fn space(path: &Path) -> Result<Space, AppError> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free = 0u64;
    let mut total = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
        .windows_ctx(format_args!("GetDiskFreeSpaceExW({})", path.display()))?;
    }
    Ok(Space { free, total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_bytes_reports_a_positive_value_for_a_real_directory() {
        let dir = tempfile::tempdir().unwrap();
        let free =
            free_bytes(dir.path()).expect("free_bytes failed for a real, existing directory");
        assert!(
            free > 0,
            "expected some free space on the temp dir's volume"
        );
    }

    #[test]
    fn a_real_drive_is_larger_than_whats_free_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let space = space(dir.path()).unwrap();
        assert!(space.total >= space.free, "{space:?}");
    }

    #[test]
    fn a_drive_is_nearly_full_from_90_percent_used() {
        let used = |used: u64| Space {
            free: 1_000 - used,
            total: 1_000,
        };
        assert_eq!(used(899).nearly_full(), None);
        assert_eq!(used(900).nearly_full(), Some(90));
        assert_eq!(used(1_000).nearly_full(), Some(100));
        assert_eq!(Space { free: 0, total: 0 }.nearly_full(), None);
    }

    #[test]
    fn free_bytes_errors_for_a_nonexistent_path() {
        let bogus = Path::new(r"Z:\this\path\does\not\exist\at\all");
        assert!(free_bytes(bogus).is_err());
    }
}
