//! How a finished manual recording or Highlight save gets its filename --
//! either the recorded process's name (historical default) or a
//! user-specified prefix with an auto-incrementing sequence number.

use std::path::{Path, PathBuf};

/// Most names `reserve_finished_recording_path` tries before giving up.
const MAX_NAME_ATTEMPTS: u32 = 10_000;

/// Resolved once (from `Config`, by the caller) when a recording/highlight-
/// save *starts*, then used at *finish* time to build the actual filename --
/// mirroring how the finish-timestamp itself was already only known then,
/// not when recording started (see `session::prepare_recording_paths`'s doc
/// comment), so this doesn't move that decision point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingNaming {
    ProcessName,
    CustomPrefix(String),
}

/// Replaces anything that isn't ASCII alphanumeric/`-`/`_` with `_`, falling
/// back to `"recording"` if that leaves nothing -- the same rule
/// `session::app_name_from_exe` already applies to process names, reused
/// here for user-typed custom prefixes (which come from a free-text field,
/// not a trusted exe name).
pub fn sanitize_filename_component(s: &str) -> String {
    let sanitized: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "recording".to_string()
    } else {
        sanitized
    }
}

/// One past the highest `{prefix}_NNN.mp4` already in `dir` -- self-
/// correcting (always collision-free regardless of deleted files or app
/// restarts, no counter to persist) rather than a value stored in config
/// that could drift from what's actually on disk. A missing/unreadable
/// `dir` is treated the same as "no existing files" (returns 1), not an
/// error -- the caller creates `dir` before writing into it regardless.
fn next_sequence_number(dir: &Path, prefix: &str) -> u32 {
    let pattern_prefix = format!("{prefix}_");
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| {
            let stem = name.strip_suffix(".mp4")?;
            let num_str = stem.strip_prefix(&pattern_prefix)?;
            num_str.parse::<u32>().ok()
        })
        .max()
        .map_or(1, |max| max + 1)
}

/// Filename stem (no extension) for a just-finished recording/highlight-
/// save. `process_app_name` is only used for `RecordingNaming::ProcessName`
/// (already sanitized by `app_name_from_exe`); `dir` is the folder the file
/// is about to be written into -- manual recordings and Highlight saves
/// land in different folders (`polyrec/` vs `polyrec/highlights/`), so each
/// gets its own independent sequence.
pub fn resolve_finished_recording_stem(
    naming: &RecordingNaming,
    process_app_name: &str,
    dir: &Path,
) -> String {
    candidate_stems(naming, process_app_name, dir)
        .next()
        .unwrap_or_else(|| "recording".to_owned())
}

/// The stems a finished recording may be saved as, best first:
/// `resolve_finished_recording_stem`'s, then the ones to fall back on if
/// that's taken by the time the file is saved -- see `numbered_stems`.
fn candidate_stems(
    naming: &RecordingNaming,
    process_app_name: &str,
    dir: &Path,
) -> impl Iterator<Item = String> {
    match naming {
        RecordingNaming::ProcessName => {
            let finish_stamp = file_stamp(local_time(std::time::SystemTime::now()));
            numbered_stems(format!("{process_app_name}_{finish_stamp}"), None)
        }
        RecordingNaming::CustomPrefix(prefix) => {
            let prefix = sanitize_filename_component(prefix.trim());
            let next = next_sequence_number(dir, &prefix);
            numbered_stems(prefix, Some(next))
        }
    }
}

/// `base_NNN` counting up from `first_number`, or without one, `base`
/// itself and then `base_2`, `base_3`, ...
fn numbered_stems(base: String, first_number: Option<u32>) -> impl Iterator<Item = String> {
    (0..MAX_NAME_ATTEMPTS).map(move |i| match first_number {
        Some(first) => format!("{base}_{:03}", first.saturating_add(i)),
        None if i == 0 => base.clone(),
        None => format!("{base}_{}", i + 1),
    })
}

/// Claims the name a just-finished recording or Highlight save is to be
/// saved as in `dir` -- the first of its `candidate_stems` that no file has
/// yet -- by creating it empty, for the caller to move or write the
/// recording over. Two recordings of the same app finishing in the same
/// second, or two custom-prefix saves counting up at once, used to get the
/// same name, and the second replaced the first.
pub fn reserve_finished_recording_path(
    naming: &RecordingNaming,
    process_app_name: &str,
    dir: &Path,
) -> std::io::Result<PathBuf> {
    reserve_first(dir, candidate_stems(naming, process_app_name, dir))
}

/// `at` on this PC's clock (its time zone), for a file name. A time jiff
/// can't hold (far outside years -9999..=9999) reads as the Unix epoch
/// rather than failing a recording's save.
pub fn local_time(at: std::time::SystemTime) -> jiff::civil::DateTime {
    jiff::Timestamp::try_from(at)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .datetime()
}

/// `at` as file names carry it: `2026-07-17-14-18-11`.
pub fn file_stamp(at: jiff::civil::DateTime) -> String {
    at.strftime("%Y-%m-%d-%H-%M-%S").to_string()
}

/// Claims a name, as `reserve_finished_recording_path` does, for a
/// recording recovered after it was cut off (see `session::recovery`):
/// `<app>_<when it started>_recovered`, numbered if that's taken.
pub fn reserve_recovered_recording_path(
    app_name: &str,
    started: jiff::civil::DateTime,
    dir: &Path,
) -> std::io::Result<PathBuf> {
    let stamp = file_stamp(started);
    reserve_first(
        dir,
        numbered_stems(format!("{app_name}_{stamp}_recovered"), None),
    )
}

/// Whether `name` is one PolyRec gives a finished recording: `<app>_<stamp>`
/// or `<app>_<stamp>_recovered`, either numbered from `_2` if that was taken,
/// or with `prefix`, `<prefix>_NNN`. For auto-delete (`crate::retention`),
/// so anything not quite like that isn't one.
pub fn is_recording_name(name: &str, prefix: Option<&str>) -> bool {
    let Some(stem) = name.strip_suffix(".mp4") else {
        return false;
    };
    if let Some(number) = prefix
        .and_then(|prefix| stem.strip_prefix(prefix))
        .and_then(|rest| rest.strip_prefix('_'))
        && number
            .parse::<u32>()
            .is_ok_and(|n| n >= 1 && format!("{n:03}") == number)
    {
        return true;
    }
    let stem = match stem.rsplit_once('_') {
        Some((base, number))
            if number
                .parse::<u32>()
                .is_ok_and(|n| n >= 2 && n.to_string() == number) =>
        {
            base
        }
        _ => stem,
    };
    let stem = stem.strip_suffix("_recovered").unwrap_or(stem);
    stem.rsplit_once('_').is_some_and(|(app, stamp)| {
        !app.is_empty()
            && sanitize_filename_component(app) == app
            && jiff::civil::DateTime::strptime("%Y-%m-%d-%H-%M-%S", stamp)
                .is_ok_and(|at| file_stamp(at) == stamp)
    })
}

/// Creates the first of `stems` no file in `dir` has yet, empty.
fn reserve_first(dir: &Path, stems: impl Iterator<Item = String>) -> std::io::Result<PathBuf> {
    for stem in stems {
        let path = dir.join(format!("{stem}.mp4"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "every name for this recording in {} is taken",
            dir.display()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_polyrec_gives_are_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let custom = RecordingNaming::CustomPrefix("My Stream".into());
        for naming in [RecordingNaming::ProcessName, custom] {
            // Twice in one second: the second is numbered.
            for _ in 0..2 {
                let path = reserve_finished_recording_path(&naming, "my_game", dir.path()).unwrap();
                let name = path.file_name().unwrap().to_str().unwrap();
                assert!(is_recording_name(name, Some("My_Stream")), "{name}");
            }
        }
        for _ in 0..2 {
            let at = jiff::civil::date(2026, 7, 17).at(14, 18, 11, 0);
            let path = reserve_recovered_recording_path("game", at, dir.path()).unwrap();
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(is_recording_name(name, None), "{name}");
        }
    }

    #[test]
    fn other_names_are_not_taken_for_a_recordings() {
        for name in [
            "holiday.mp4",
            "2026-07-17-14-18-11.mp4",
            "_2026-07-17-14-18-11.mp4",
            "game_2026-07-17.mp4",
            "game_2026-13-17-14-18-11.mp4",
            "game_2026-07-17-14-18-11.tmp.mp4",
            "game_2026-07-17-14-18-11.mkv",
            "game_2026-07-17-14-18-11 best.mp4",
            "game_2026-07-17-14-18-11_keep.mp4",
            "game_2026-07-17-14-18-11_1.mp4",
            "my game_2026-07-17-14-18-11.mp4",
            "Other_001.mp4",
            "MyStream_1.mp4",
            "MyStream_000.mp4",
            "MyStream_0012.mp4",
            "MyStream_+12.mp4",
            "MyStream_final.mp4",
        ] {
            assert!(!is_recording_name(name, Some("MyStream")), "{name}");
        }
        // A number after a prefix no longer set says nothing.
        assert!(is_recording_name("MyStream_001.mp4", Some("MyStream")));
        assert!(!is_recording_name("MyStream_001.mp4", None));
    }

    #[test]
    fn sanitize_filename_component_replaces_invalid_chars() {
        assert_eq!(sanitize_filename_component("My Stream!"), "My_Stream_");
    }

    #[test]
    fn sanitize_filename_component_empty_falls_back_to_recording() {
        assert_eq!(sanitize_filename_component(""), "recording");
        assert_eq!(sanitize_filename_component("!!!"), "___");
    }

    #[test]
    fn sanitize_filename_component_keeps_alphanumeric_dash_underscore() {
        assert_eq!(sanitize_filename_component("My-Stream_01"), "My-Stream_01");
    }

    #[test]
    fn next_sequence_number_starts_at_one_for_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(next_sequence_number(dir.path(), "MyStream"), 1);
    }

    #[test]
    fn next_sequence_number_returns_one_for_missing_dir() {
        let missing = std::path::Path::new("Z:\\this\\does\\not\\exist\\at\\all");
        assert_eq!(next_sequence_number(missing, "MyStream"), 1);
    }

    #[test]
    fn next_sequence_number_finds_max_plus_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyStream_001.mp4"), b"").unwrap();
        std::fs::write(dir.path().join("MyStream_007.mp4"), b"").unwrap();
        std::fs::write(dir.path().join("MyStream_003.mp4"), b"").unwrap();
        assert_eq!(next_sequence_number(dir.path(), "MyStream"), 8);
    }

    #[test]
    fn next_sequence_number_ignores_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyStream_001.mp4"), b"").unwrap();
        std::fs::write(dir.path().join("OtherApp_099.mp4"), b"").unwrap();
        std::fs::write(dir.path().join("MyStream_notanumber.mp4"), b"").unwrap();
        std::fs::write(dir.path().join("MyStream_002.txt"), b"").unwrap();
        assert_eq!(next_sequence_number(dir.path(), "MyStream"), 2);
    }

    #[test]
    fn next_sequence_number_does_not_confuse_prefix_substrings() {
        // "MyStreamExtra_005" must not be mistaken for a "MyStream" entry --
        // strip_prefix("MyStream_") on "MyStreamExtra_005" fails to match
        // (the literal underscore right after "MyStream" isn't there), so
        // this is really just documenting the expected non-match.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyStreamExtra_005.mp4"), b"").unwrap();
        assert_eq!(next_sequence_number(dir.path(), "MyStream"), 1);
    }

    #[test]
    fn resolve_finished_recording_stem_process_name_uses_app_name_and_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let stem =
            resolve_finished_recording_stem(&RecordingNaming::ProcessName, "vivaldi", dir.path());
        assert!(stem.starts_with("vivaldi_"));
    }

    #[test]
    fn resolve_finished_recording_stem_custom_prefix_uses_sequence_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyStream_001.mp4"), b"").unwrap();
        let stem = resolve_finished_recording_stem(
            &RecordingNaming::CustomPrefix("MyStream".into()),
            "vivaldi",
            dir.path(),
        );
        assert_eq!(stem, "MyStream_002");
    }

    #[test]
    fn resolve_finished_recording_stem_sanitizes_custom_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let stem = resolve_finished_recording_stem(
            &RecordingNaming::CustomPrefix("My Stream!".into()),
            "vivaldi",
            dir.path(),
        );
        assert_eq!(stem, "My_Stream__001");
    }

    #[test]
    fn numbered_stems_without_a_number_append_one_from_two() {
        let stems: Vec<_> = numbered_stems("vivaldi_x".into(), None).take(3).collect();
        assert_eq!(stems, ["vivaldi_x", "vivaldi_x_2", "vivaldi_x_3"]);
    }

    #[test]
    fn numbered_stems_with_a_number_count_up_from_it() {
        let stems: Vec<_> = numbered_stems("clip".into(), Some(9)).take(2).collect();
        assert_eq!(stems, ["clip_009", "clip_010"]);
    }

    #[test]
    fn reserving_skips_names_reserved_by_a_save_still_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyStream_001.mp4"), b"kept").unwrap();
        let naming = RecordingNaming::CustomPrefix("MyStream".into());
        let first = reserve_finished_recording_path(&naming, "vivaldi", dir.path()).unwrap();
        let second = reserve_finished_recording_path(&naming, "vivaldi", dir.path()).unwrap();
        assert_eq!(first, dir.path().join("MyStream_002.mp4"));
        assert_eq!(second, dir.path().join("MyStream_003.mp4"));
        assert!(first.is_file() && second.is_file());
        assert_eq!(
            std::fs::read(dir.path().join("MyStream_001.mp4")).unwrap(),
            b"kept"
        );
    }

    #[test]
    fn reserving_never_reuses_a_process_name_taken_in_the_same_second() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..3)
            .map(|_| {
                reserve_finished_recording_path(
                    &RecordingNaming::ProcessName,
                    "vivaldi",
                    dir.path(),
                )
                .unwrap()
            })
            .collect();
        assert!(paths[0] != paths[1] && paths[1] != paths[2] && paths[0] != paths[2]);
        assert!(paths.iter().all(|p| p.is_file()));
    }

    #[test]
    fn reserving_reports_a_folder_it_cannot_write_to() {
        let missing = std::path::Path::new("Z:\\this\\does\\not\\exist\\at\\all");
        let err =
            reserve_finished_recording_path(&RecordingNaming::ProcessName, "vivaldi", missing)
                .unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn resolve_finished_recording_stem_trims_custom_prefix_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        let stem = resolve_finished_recording_stem(
            &RecordingNaming::CustomPrefix("  MyStream  ".into()),
            "vivaldi",
            dir.path(),
        );
        assert_eq!(stem, "MyStream_001");
    }
}
