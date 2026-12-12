//! Markers set during a recording (the Marker hotkey), and the chapters
//! they become in the finished file.
//!
//! Each marker is appended to a sidecar file next to the recording the
//! moment it's set, so a recording cut off keeps its markers: whichever
//! finish runs -- the sink's at Stop, or `soft_remux::finish_in_place` at
//! the next start -- reads them back. The title is written by the
//! dashboard, in its language at the time, since the finish runs where no
//! language is known.
//!
//! They go into the `moov` as a Nero `chpl` box (in `udta`): start times
//! and titles only, which ffmpeg (and so mpv and MPC-HC's LAV) and VLC
//! read. Apple's chapter track would need a text track with samples in the
//! `mdat`, which a finish in place can't add without moving the media.

use super::boxes::{Out, boxed};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `chpl` counts its chapters in one byte.
pub const MAX_CHAPTERS: usize = 255;
/// `chpl` gives a title's length in one byte.
const MAX_TITLE_BYTES: usize = 255;

/// One marker: where in the recording, on the recording's clock (the
/// time the file plays it at), and its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub at: Duration,
    pub title: String,
}

/// The sidecar holding `recording`'s markers: `<recording>.markers`.
pub fn sidecar(recording: &Path) -> PathBuf {
    let mut name = recording.as_os_str().to_owned();
    name.push(".markers");
    PathBuf::from(name)
}

/// Adds a marker to `recording`'s sidecar, on the disk before it returns:
/// one line, `<milliseconds>\t<title>`.
pub fn append(recording: &Path, chapter: &Chapter) -> io::Result<()> {
    let title = one_line(&chapter.title);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sidecar(recording))?;
    writeln!(file, "{}\t{title}", chapter.at.as_millis())?;
    file.sync_all()
}

/// `recording`'s markers, in time order, at most `MAX_CHAPTERS`. No
/// sidecar is no markers; a line that doesn't read (the last one, cut off
/// by a crash mid-write) is skipped.
pub fn read(recording: &Path) -> Vec<Chapter> {
    std::fs::read_to_string(sidecar(recording))
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Removes `recording`'s sidecar, once its markers are in the file (or
/// can't be).
pub fn remove(recording: &Path) {
    let path = sidecar(recording);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("couldn't remove {} ({e})", path.display()),
    }
}

fn parse(text: &str) -> Vec<Chapter> {
    let mut chapters: Vec<Chapter> = text
        .lines()
        .filter_map(|line| {
            let (millis, title) = line.split_once('\t')?;
            Some(Chapter {
                at: Duration::from_millis(millis.parse().ok()?),
                title: title.to_owned(),
            })
        })
        .collect();
    chapters.sort_by_key(|c| c.at);
    chapters.truncate(MAX_CHAPTERS);
    chapters
}

/// `title` without line breaks or tabs, which would break the sidecar's lines.
fn one_line(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The `udta` holding `chapters` as a Nero `chpl`, or `None` for no
/// chapters. Times are in 100 ns units; a title is cut to 255 bytes, at a
/// character's end.
pub fn udta(chapters: &[Chapter]) -> Option<Vec<u8>> {
    if chapters.is_empty() {
        return None;
    }
    let chapters = &chapters[..chapters.len().min(MAX_CHAPTERS)];
    let chpl = boxed(b"chpl", |o: &mut Out| {
        // Version 1, no flags, then 4 reserved bytes: what ffmpeg writes
        // and reads.
        o.u32(0x0100_0000).u32(0);
        o.bytes(&[chapters.len() as u8]);
        for chapter in chapters {
            let title = truncated(&chapter.title, MAX_TITLE_BYTES);
            o.u64(u64::try_from(chapter.at.as_nanos() / 100).unwrap_or(u64::MAX));
            o.bytes(&[title.len() as u8]).bytes(title.as_bytes());
        }
    });
    Some(boxed(b"udta", |o| {
        o.bytes(&chpl);
    }))
}

fn truncated(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let end = (0..=max)
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0);
    &s[..end]
}

#[cfg(test)]
mod tests;
