//! Auto-delete: once recordings take more than the user's limit -- a share
//! of the drive, or a number of files -- the oldest are deleted for good,
//! not moved to the Recycle Bin (`Config::auto_delete`).
//!
//! What it may delete is kept narrow, since nothing brings a file back:
//! finished recordings directly in the `polyrec` folder that still have a
//! name PolyRec gave them. Renaming one, or moving it away, keeps it;
//! Highlight saves and exports are in subfolders and never looked at. The
//! newest recording always stays.

use crate::config::{AutoDeleteLimit, Config};
use crate::disk_space;
use crate::error::AppError;
use crate::recording_naming::{is_recording_name, sanitize_filename_component};
use crate::session::recovery::{open_alone, remove_when_closed};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What one look at the recordings needs from the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub output_dir: PathBuf,
    pub limit: AutoDeleteLimit,
    /// The custom prefix recordings are named with (`<prefix>_NNN`), if one
    /// is set.
    prefix: Option<String>,
}

impl Rules {
    pub fn new(config: &Config, limit: AutoDeleteLimit) -> Self {
        let typed = config.custom_recording_prefix.trim();
        let prefix = (!config.use_process_name_for_recording || !typed.is_empty())
            .then(|| sanitize_filename_component(typed));
        Self {
            output_dir: config.output_dir.clone(),
            limit,
            prefix,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Recording {
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

/// How many recordings, and their size together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub files: usize,
    pub bytes: u64,
}

/// What `delete_over_limit` would delete now.
pub fn over_limit(rules: &Rules) -> Result<Tally, AppError> {
    let found = find(rules)?;
    Ok(Tally {
        files: found.len(),
        bytes: found.iter().map(|r| r.bytes).sum(),
    })
}

/// Deletes the oldest recordings over the limit, for good. One that can't
/// be deleted (open in a player, read-only) stays until the next time, and
/// no newer one goes in its place.
pub fn delete_over_limit(rules: &Rules) -> Result<Tally, AppError> {
    let mut deleted = Tally::default();
    for recording in find(rules)? {
        if delete(&recording) {
            tracing::info!(
                "auto-delete: deleted {} ({} bytes)",
                recording.path.display(),
                recording.bytes
            );
            deleted.files += 1;
            deleted.bytes += recording.bytes;
        } else {
            tracing::warn!(
                "auto-delete: left {}: it's in use, changed or can't be deleted",
                recording.path.display()
            );
        }
    }
    Ok(deleted)
}

fn find(rules: &Rules) -> Result<Vec<Recording>, AppError> {
    let dir = rules.output_dir.join("polyrec");
    // No recording made yet.
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let recordings = recordings_in(&dir, rules.prefix.as_deref())?;
    Ok(match rules.limit {
        AutoDeleteLimit::Files(files) => oldest_over(recordings, files as usize, u64::MAX),
        AutoDeleteLimit::DrivePercent(percent) => {
            let total = disk_space::space(&dir)?.total;
            oldest_over(recordings, usize::MAX, share_of(total, percent))
        }
    })
}

/// `percent` of a drive of `total` bytes. A drive that gives no size has no
/// share to go over: everything fits.
fn share_of(total: u64, percent: u32) -> u64 {
    if total == 0 {
        return u64::MAX;
    }
    (u128::from(total) * u128::from(percent) / 100) as u64
}

/// The finished recordings directly in `dir`.
fn recordings_in(dir: &Path, prefix: Option<&str>) -> Result<Vec<Recording>, AppError> {
    Ok(std::fs::read_dir(dir)?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| is_recording_name(name, prefix))
        })
        .filter_map(|entry| {
            let path = entry.path();
            // Asked of the file, not the folder's listing, which can lag
            // behind it: `delete` compares with this.
            let meta = std::fs::symlink_metadata(&path).ok()?;
            // Empty: only holds the name of one still being saved.
            (meta.is_file() && meta.len() > 0).then_some(())?;
            Some(Recording {
                path,
                bytes: meta.len(),
                modified: meta.modified().ok()?,
            })
        })
        .collect())
}

/// The recordings to delete, oldest first, for the rest to be at most
/// `max_files` and `max_bytes` together. Never the newest one.
fn oldest_over(mut recordings: Vec<Recording>, max_files: usize, max_bytes: u64) -> Vec<Recording> {
    recordings.sort_by(|a, b| (b.modified, &b.path).cmp(&(a.modified, &a.path)));
    let mut bytes = 0u64;
    let fitting = recordings
        .iter()
        .take(max_files)
        .take_while(|r| {
            bytes = bytes.saturating_add(r.bytes);
            bytes <= max_bytes
        })
        .count();
    let mut over = recordings.split_off(fitting.max(1).min(recordings.len()));
    over.reverse();
    over
}

/// Deletes `recording` if nothing else has it open and it's still the file
/// that was found, both checked on the handle that deletes it.
fn delete(recording: &Recording) -> bool {
    let Some(file) = open_alone(&recording.path) else {
        return false;
    };
    let same = file.metadata().is_ok_and(|meta| {
        meta.is_file()
            && meta.len() == recording.bytes
            && meta.modified().ok() == Some(recording.modified)
    });
    same && remove_when_closed(&file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// An output folder with a recording per age in days, `100` bytes each.
    fn with_recordings(ages: &[u64]) -> tempfile::TempDir {
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(out.path().join("polyrec")).unwrap();
        for &age in ages {
            file(out.path(), &day(age), age);
        }
        out
    }

    /// The name of the recording `age` days old.
    fn day(age: u64) -> String {
        format!("game_2026-12-{:02}-10-00-00.mp4", 28 - age)
    }

    fn file(out: &Path, name: &str, age_days: u64) {
        let path = out.join("polyrec").join(name);
        std::fs::write(&path, [1u8; 100]).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age_days * 86_400))
            .unwrap();
    }

    fn has(out: &Path, name: &str) -> bool {
        out.join("polyrec").join(name).exists()
    }

    fn keep_files(out: &Path, files: u32) -> Rules {
        Rules {
            output_dir: out.to_path_buf(),
            limit: AutoDeleteLimit::Files(files),
            prefix: None,
        }
    }

    fn recording(name: &str, bytes: u64, at: u64) -> Recording {
        Recording {
            path: name.into(),
            bytes,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(at),
        }
    }

    fn names(recordings: &[Recording]) -> Vec<&str> {
        recordings
            .iter()
            .map(|r| r.path.to_str().unwrap())
            .collect()
    }

    #[test]
    fn the_oldest_over_the_number_of_files_are_deleted() {
        let out = with_recordings(&[1, 2, 3, 4]);
        let rules = keep_files(out.path(), 2);
        let expected = Tally {
            files: 2,
            bytes: 200,
        };
        // Looking deletes nothing.
        assert_eq!(over_limit(&rules).unwrap(), expected);
        assert!(has(out.path(), &day(4)));
        assert_eq!(delete_over_limit(&rules).unwrap(), expected);
        assert!(has(out.path(), &day(1)) && has(out.path(), &day(2)));
        assert!(!has(out.path(), &day(3)) && !has(out.path(), &day(4)));
        assert_eq!(delete_over_limit(&rules).unwrap(), Tally::default());
    }

    #[test]
    fn the_oldest_go_until_the_rest_fit_the_size() {
        let all = || {
            vec![
                recording("b", 40, 2),
                recording("d", 40, 4),
                recording("a", 5, 1),
                recording("c", 40, 3),
            ]
        };
        assert_eq!(names(&oldest_over(all(), usize::MAX, 80)), ["a", "b"]);
        assert_eq!(names(&oldest_over(all(), usize::MAX, 125)), [""; 0]);
        // One too large on its own is still the newest: kept.
        assert_eq!(names(&oldest_over(all(), usize::MAX, 10)), ["a", "b", "c"]);
        assert_eq!(names(&oldest_over(all(), 0, u64::MAX)), ["a", "b", "c"]);
        assert!(oldest_over(Vec::new(), 0, 0).is_empty());
    }

    #[test]
    fn a_share_of_the_drive() {
        assert_eq!(share_of(1_000, 20), 200);
        assert_eq!(share_of(u64::MAX, 100), u64::MAX);
        // An unknown size must not read as "nothing fits".
        assert_eq!(share_of(0, 20), u64::MAX);
    }

    #[test]
    fn a_small_folder_is_within_a_share_of_the_real_drive() {
        let out = with_recordings(&[1, 2, 3]);
        let rules = Rules {
            limit: AutoDeleteLimit::DrivePercent(1),
            ..keep_files(out.path(), 1)
        };
        assert_eq!(delete_over_limit(&rules).unwrap(), Tally::default());
        assert!(has(out.path(), &day(3)));
    }

    #[test]
    fn only_finished_recordings_under_their_own_names_are_touched() {
        let out = with_recordings(&[0, 1]);
        let others = [
            "best run ever.mp4",
            "holiday.mp4",
            "boss_001.mp4",
            "game_recording_1700000000000.tmp.mp4",
            "game_2026-01-01-10-00-00.txt",
            "highlights/game_2026-01-01-10-00-00.mp4",
            "exported/game_2026-01-01-10-00-00.mp4",
        ];
        for dir in ["highlights", "exported"] {
            std::fs::create_dir(out.path().join("polyrec").join(dir)).unwrap();
        }
        for name in others {
            file(out.path(), name, 20);
        }
        // The empty file that holds the name of one being saved.
        let reserved = "game_2026-01-02-10-00-00.mp4";
        std::fs::write(out.path().join("polyrec").join(reserved), []).unwrap();
        // A folder can have such a name too.
        let folder = "game_2026-01-03-10-00-00.mp4";
        std::fs::create_dir(out.path().join("polyrec").join(folder)).unwrap();

        let deleted = delete_over_limit(&keep_files(out.path(), 1)).unwrap();
        assert_eq!(deleted.files, 1);
        assert!(!has(out.path(), &day(1)));
        for name in others.into_iter().chain([reserved, folder]) {
            assert!(has(out.path(), name), "{name}");
        }
    }

    #[test]
    fn one_in_use_stays_and_no_newer_one_goes_instead() {
        let out = with_recordings(&[1, 2, 3]);
        let playing = std::fs::File::open(out.path().join("polyrec").join(day(3))).unwrap();
        let rules = keep_files(out.path(), 2);
        assert_eq!(delete_over_limit(&rules).unwrap(), Tally::default());
        assert!([1, 2, 3].iter().all(|&age| has(out.path(), &day(age))));
        drop(playing);
        assert_eq!(delete_over_limit(&rules).unwrap().files, 1);
        assert!(!has(out.path(), &day(3)));
    }

    #[test]
    fn a_file_replaced_since_it_was_found_stays() {
        let out = with_recordings(&[1, 2]);
        let found = find(&keep_files(out.path(), 1)).unwrap();
        file(out.path(), &day(2), 0);
        assert!(!delete(&found[0]));
        assert!(has(out.path(), &day(2)));
    }

    #[test]
    fn no_recordings_folder_yet_is_nothing_to_delete() {
        let out = tempfile::tempdir().unwrap();
        assert_eq!(
            over_limit(&keep_files(out.path(), 1)).unwrap(),
            Tally::default()
        );
    }

    #[test]
    fn the_custom_prefix_counts_only_while_its_set() {
        let mut config = Config::default();
        let prefix = |config: &Config| Rules::new(config, AutoDeleteLimit::Files(1)).prefix;
        assert_eq!(prefix(&config), None);
        config.custom_recording_prefix = " My Stream ".into();
        assert_eq!(prefix(&config).as_deref(), Some("My_Stream"));
        config.custom_recording_prefix.clear();
        config.use_process_name_for_recording = false;
        assert_eq!(prefix(&config).as_deref(), Some("recording"));
    }
}
