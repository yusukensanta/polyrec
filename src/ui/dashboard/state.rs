//! Feature-scoped pieces of the dashboard `App`'s state -- each struct
//! groups the fields one feature reads and writes together, so `App` itself
//! reads as a list of features rather than ~50 loose fields.

use crate::encode::actor::StoppedItself;
use crate::error::AppError;
use crate::session::SessionManager;
use crate::sources::InstalledApp;
use eframe::egui;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

pub(super) enum ExportState {
    Idle,
    /// With how far it has got, and its Cancel.
    Running(std::sync::Arc<crate::encode::remux::ExportProgress>),
    Done(PathBuf),
    Failed(String),
}

pub(super) enum HighlightSaveState {
    Idle,
    Saving,
    Done(PathBuf),
    Failed(String),
}

pub(super) enum SelfUpdateState {
    Idle,
    Confirming(crate::update_check::AvailableUpdate),
    Working,
    Failed(String),
}

/// Free space on `config.output_dir`'s volume, and the running recording's
/// size, refreshed periodically (see `refresh_free_space`) rather than on
/// every frame -- and asked off the dashboard's thread: on a network or USB
/// drive that stopped answering, either call can take seconds, which froze
/// the whole dashboard (and the hotkeys it polls) every time.
#[derive(Default)]
pub(super) struct FreeSpaceCache {
    pub bytes: Option<u64>,
    /// How full the drive is, in percent, if it's nearly full.
    pub nearly_full: Option<u8>,
    /// The folder whose drive was last said to be nearly full.
    pub nearly_full_said: Option<PathBuf>,
    pub checked_at: Option<Instant>,
    pub checked_dir: Option<PathBuf>,
    /// The size of the file last asked about (the running recording).
    pub file_bytes: Option<(PathBuf, u64)>,
    /// The probe under way, if any: one at a time, so a drive that hangs
    /// doesn't pile up threads.
    pub pending: Option<std::sync::mpsc::Receiver<DiskProbe>>,
}

impl FreeSpaceCache {
    /// The size `file` had at the last probe, if it was the file asked about.
    pub fn file_bytes_of(&self, file: &std::path::Path) -> Option<u64> {
        self.file_bytes
            .as_ref()
            .filter(|(path, _)| path == file)
            .map(|&(_, bytes)| bytes)
    }
}

/// What one disk probe found -- see `FreeSpaceCache`.
pub(super) struct DiskProbe {
    pub dir: PathBuf,
    pub space: Option<crate::disk_space::Space>,
    pub file: Option<(PathBuf, u64)>,
}

impl DiskProbe {
    /// Free space on `dir`'s volume and the size of `file`, asked of the
    /// filesystem (blocking: run it off the dashboard's thread).
    pub fn run(dir: PathBuf, file: Option<PathBuf>) -> Self {
        let space = crate::disk_space::space(&dir).ok();
        let file = file.and_then(|path| {
            let len = std::fs::metadata(&path).ok()?.len();
            Some((path, len))
        });
        Self { dir, space, file }
    }
}

/// The recording status lines' slow parts, refreshed only when the elapsed
/// time ticks over to a new second, not every frame. Previewing a
/// `RecordingNaming::CustomPrefix` name lists a directory
/// (`recording_naming::next_sequence_number`), and the size is a
/// filesystem call.
pub(super) struct RecordingStatusCache {
    /// The elapsed second this was computed at.
    pub secs: u64,
    /// The name the recording will be saved as.
    pub name: String,
    /// The recording file's size so far, if it could be read.
    pub file_bytes: Option<u64>,
}

/// A stopped recording whose recorder is still finalizing the file in the
/// background -- see `stop_recording` / `poll_background_work`.
#[derive(Default)]
pub(super) struct Finalizing {
    pub handle: Option<JoinHandle<Result<SavedRecording, AppError>>>,
    /// A start asked for while this save runs (the start/stop hotkey
    /// pressed again right after Stop): started as soon as the save is
    /// done, instead of refused with "Recording didn't start".
    pub queued_start: Option<crate::types::CaptureSource>,
    /// Why the recorder stopped itself, if it did -- see `StoppedItself`.
    pub stopped_itself: StoppedItself,
    /// What the recording being saved lost before it was stopped.
    pub lost_sources: crate::capture::LostSources,
}

impl Finalizing {
    /// Stops `session`'s manual recording and keeps what reporting on its
    /// save needs. Whether there was one to stop: with none -- a second
    /// Stop queued behind the first -- the save under way is left alone.
    pub(super) fn stop(&mut self, session: &mut SessionManager) -> bool {
        let Some(active) = session.active() else {
            return false;
        };
        tracing::info!(
            "recording stop requested, finalizing: {}",
            active.output_path.display()
        );
        self.stopped_itself = active.stopped_itself.clone();
        self.lost_sources = active.lost_sources();
        self.handle = session.stop_capture().map(|save| {
            tokio::spawn(async move {
                let path = match save.await {
                    Ok(saved) => saved?,
                    // Passed on as this task's own panic, so the dashboard
                    // still says the recorder ended unexpectedly.
                    // `resume_unwind` doesn't run the panic hook again.
                    Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
                    Err(join) => return Err(AppError::Capture(format!("recording save: {join}"))),
                };
                Ok(SavedRecording::probe(path).await)
            })
        });
        true
    }
}

/// A recording whose save finished, with how many audio tracks the file
/// really has. Counted on a blocking worker as part of the save: parsing
/// an 18-23 GB file's `moov` on the dashboard's thread froze it (and the
/// hotkeys it polls) for ~120 ms after every Stop.
#[derive(Debug)]
pub(super) struct SavedRecording {
    pub path: PathBuf,
    /// 0 when the file couldn't be read: the export controls stay hidden.
    pub audio_tracks: usize,
}

impl SavedRecording {
    async fn probe(path: PathBuf) -> Self {
        let probe_path = path.clone();
        let counted = tokio::task::spawn_blocking(move || {
            crate::encode::remux::count_audio_tracks(&probe_path)
        })
        .await;
        let audio_tracks = match counted {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                tracing::warn!("count_audio_tracks failed, export controls will stay hidden: {e}");
                0
            }
            Err(e) => {
                tracing::warn!("count_audio_tracks did not finish: {e}");
                0
            }
        };
        Self { path, audio_tracks }
    }
}

/// The manual recording the dashboard reports on and exports: the one under
/// way, or else the last one.
#[derive(Default)]
pub(super) struct LastRecording {
    /// Where it was saved: `None` until it is, and for one that failed.
    pub saved: Option<PathBuf>,
    /// Display label for each of its audio tracks (set when it starts;
    /// devices, then app-audio sources, in the same order
    /// `start_recording_with_source` assigns track ids) -- NOT the live
    /// system device list (`audio_devices`), which reflects whatever's
    /// currently plugged in and has no entries for app-audio sources at
    /// all. The export checkbox list zips this against
    /// `export.track_selection` by position; a length mismatch (e.g. a
    /// device disconnected mid-recording, producing fewer tracks than were
    /// selected) falls back to a generic "Track N" label for the unlabeled
    /// tail rather than panicking or misattributing a name.
    pub audio_labels: Vec<super::actions::TrackLabel>,
    /// Its app name (same derivation as the recording's own filename, via
    /// `session::app_name_from_exe`) -- used to pre-fill the export Save
    /// dialog's default filename. Stored at record-start rather than
    /// re-parsed from the recording's filename, so it can't drift if that
    /// filename format ever changes.
    pub app_name: String,
}

impl LastRecording {
    /// A new recording started, with these tracks; it's the one reported on
    /// from now on. The last one's file goes with the rest of it: kept, it
    /// showed as just saved after a new recording that failed, and Export
    /// used the new recording's track labels on it.
    pub(super) fn started(
        &mut self,
        audio_labels: Vec<super::actions::TrackLabel>,
        app_name: String,
    ) {
        *self = Self {
            saved: None,
            audio_labels,
            app_name,
        };
    }
}

/// The post-recording export controls -- see `render_export_controls`.
pub(super) struct ExportUi {
    /// How many audio streams the last finished recording actually contains,
    /// probed from the file itself (see `remux::count_audio_tracks`) rather
    /// than trusted from the pre-recording device selection. Export controls
    /// only make sense with 2+ tracks to choose between -- with 0 or 1,
    /// there's nothing a track-selection export could meaningfully remove.
    pub available_tracks: usize,
    pub track_selection: Vec<bool>,
    /// "Mix selected tracks into one" export checkbox -- unchecked by
    /// default.
    pub mix_tracks: bool,
    pub state: ExportState,
    /// The running export's end: the file, or `None` if cancelled -- or
    /// why it failed.
    pub result_rx: Option<mpsc::Receiver<Result<Option<PathBuf>, String>>>,
}

/// Nothing to export until a recording finishes: its tracks are counted
/// and all selected then (see `background.rs`).
impl Default for ExportUi {
    fn default() -> Self {
        Self {
            available_tracks: 0,
            track_selection: Vec::new(),
            mix_tracks: false,
            state: ExportState::Idle,
            result_rx: None,
        }
    }
}

/// The Audio popup's "+ Add app" picker -- opens inline instead of going
/// straight to a native file browser, so an app can be found and pinned via
/// `Config::register_app_audio` by searching (currently open windows, or
/// installed-but-not-running apps found via Start Menu shortcuts) instead of
/// needing to know where it's installed. A native file browser remains as a
/// fallback ("Browse for .exe instead…") for the rare app neither search
/// source finds.
#[derive(Default)]
pub(super) struct AddAppPicker {
    pub open: bool,
    /// Live text from the picker's search box -- filters both currently open
    /// windows and installed-but-not-running apps by exe/display name, same
    /// convention as `source_filter`.
    pub search: String,
    /// Installed apps found by resolving Start Menu shortcuts, so the picker
    /// can also find one that isn't running yet -- scanned once when the
    /// picker opens (`enumerate_installed_apps` walks every `.lnk` under two
    /// Start Menu folders and resolves each via COM, too slow to redo every
    /// frame), not refreshed again until it's reopened. Populated
    /// asynchronously (see `installed_rx`) rather than on the UI thread --
    /// open-window candidates still show immediately in the meantime, since
    /// those come from the already-available `sources`.
    pub installed: Vec<InstalledApp>,
    /// One-shot channel for the background `enumerate_installed_apps` scan
    /// kicked off when the picker opens -- polled in `poll_background_work`,
    /// same pattern as `update_check_rx`. `None` once the result has arrived
    /// (or the picker was never opened).
    pub installed_rx: Option<mpsc::Receiver<Vec<InstalledApp>>>,
    /// Textures for picker candidates -- keyed by lowercased exe_name (not
    /// list index, unlike `app_audio_icon_textures`) since the candidate
    /// list's order and membership shift on every keystroke as the search
    /// filter changes; keying by identity means a texture already loaded for
    /// a still-matching candidate is never needlessly reloaded. Persists for
    /// the app's lifetime once loaded, same "clear on list change, rebuild
    /// lazily" spirit as the other icon caches, just never needing the clear
    /// since the key is stable.
    pub icon_textures: HashMap<String, egui::TextureHandle>,
}

/// A Highlight save in flight and its last result.
pub(super) struct HighlightSave {
    pub state: HighlightSaveState,
    pub handle: Option<JoinHandle<Result<PathBuf, AppError>>>,
}

impl Default for HighlightSave {
    fn default() -> Self {
        Self {
            state: HighlightSaveState::Idle,
            handle: None,
        }
    }
}

/// How long Highlight buffering waits to start again after failing (its
/// writer couldn't start, or gave out), the first time in a row; each
/// failure after doubles it, up to `HIGHLIGHT_RETRY_MAX`.
const HIGHLIGHT_RETRY_FIRST: Duration = Duration::from_secs(10);
const HIGHLIGHT_RETRY_MAX: Duration = Duration::from_secs(300);

/// When Highlight buffering may start again after failing. It used to start
/// again on the next pass: a writer that can't start for a window fails
/// again at once, and again, a restart loop with nothing shown. Only the
/// window it failed on waits; another may start at once.
#[derive(Default)]
pub(super) struct HighlightRetry {
    failing: Option<HighlightFailing>,
}

struct HighlightFailing {
    hwnd: usize,
    in_a_row: u32,
    until: Instant,
}

impl HighlightRetry {
    /// Notes that buffering `hwnd` failed at `now`. Whether to say so: the
    /// first failure in a row.
    pub fn failed(&mut self, hwnd: usize, now: Instant) -> bool {
        let in_a_row = match &self.failing {
            Some(failing) if failing.hwnd == hwnd => failing.in_a_row + 1,
            _ => 1,
        };
        let wait = HIGHLIGHT_RETRY_FIRST
            .saturating_mul(1 << (in_a_row - 1).min(16))
            .min(HIGHLIGHT_RETRY_MAX);
        self.failing = Some(HighlightFailing {
            hwnd,
            in_a_row,
            until: now + wait,
        });
        in_a_row == 1
    }

    pub fn may_start(&self, hwnd: usize, now: Instant) -> bool {
        self.failing
            .as_ref()
            .is_none_or(|failing| failing.hwnd != hwnd || now >= failing.until)
    }

    /// Buffering works again: the next failure counts from one.
    pub fn working(&mut self) {
        self.failing = None;
    }

    pub fn is_failing(&self) -> bool {
        self.failing.is_some()
    }
}

/// The in-app self-update flow (confirm -> download/verify/install).
pub(super) struct SelfUpdate {
    pub state: SelfUpdateState,
    pub handle: Option<JoinHandle<Result<(), AppError>>>,
}

impl Default for SelfUpdate {
    fn default() -> Self {
        Self {
            state: SelfUpdateState::Idle,
            handle: None,
        }
    }
}

/// The things worth knowing that don't stop anything, shown together in
/// the Status panel's strip (`render_notice`) until dismissed or a new
/// recording starts. One slot used to keep only the latest: the frame-rate
/// warning, 10 s in, replaced the silent-microphone one from the same moment.
#[derive(Default)]
pub(super) struct Notices(Vec<String>);

impl Notices {
    /// Adds `message`, unless it's already showing.
    pub fn push(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.0.contains(&message) {
            self.0.push(message);
        }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Everything showing, a line each; `None` while there's nothing.
    pub fn text(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| {
            self.0.join(
                "
",
            )
        })
    }
}

/// The settings pop-up that's open. One at a time: they all sit at the
/// window's centre, so a second used to land exactly on the first, and it
/// took a Close per pop-up to get back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Popup {
    #[default]
    None,
    Quality,
    Hotkeys,
    Audio,
    AutoDelete,
}

/// What Esc does (`escape_target`).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Escape {
    Nothing,
    /// The error pop-up's Close.
    CloseError,
    /// The update pop-up's Not Now, or its Close after a failure.
    DismissUpdate,
    /// Back out of choosing a hotkey, the Hotkeys pop-up left open.
    CancelHotkeyCapture,
    /// The settings pop-up's Close.
    ClosePopup,
}

/// What Esc does: it closes the pop-up on top, and only that one. Each
/// pop-up used to check for Esc itself, so one press closed an error and the
/// Quality and Audio pop-ups under it together.
pub(super) fn escape_target(
    error_shown: bool,
    update: &SelfUpdateState,
    choosing_hotkey: bool,
    popup: Popup,
) -> Escape {
    if error_shown {
        return Escape::CloseError;
    }
    match update {
        SelfUpdateState::Confirming(_) | SelfUpdateState::Failed(_) => {
            return Escape::DismissUpdate;
        }
        SelfUpdateState::Working => return Escape::Nothing,
        SelfUpdateState::Idle => {}
    }
    if choosing_hotkey {
        Escape::CancelHotkeyCapture
    } else if popup == Popup::None {
        Escape::Nothing
    } else {
        Escape::ClosePopup
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_waits_longer_after_each_failure_in_a_row() {
        let mut retry = HighlightRetry::default();
        let mut at = Instant::now();
        for seconds in [10, 20, 40, 80, 160, 300, 300] {
            retry.failed(1, at);
            let wait = Duration::from_secs(seconds);
            assert!(!retry.may_start(1, at + wait - Duration::from_millis(1)));
            assert!(retry.may_start(1, at + wait), "after {seconds} s");
            at += wait;
        }
    }

    #[test]
    fn only_the_first_highlight_failure_in_a_row_is_said() {
        let mut retry = HighlightRetry::default();
        let now = Instant::now();
        assert!(retry.failed(1, now));
        assert!(!retry.failed(1, now));
        retry.working();
        assert!(!retry.is_failing());
        assert!(retry.failed(1, now));
    }

    /// The failure was likely that window's: one too small to encode, say.
    #[test]
    fn another_window_may_start_while_one_waits_out_a_failure() {
        let mut retry = HighlightRetry::default();
        let now = Instant::now();
        retry.failed(1, now);
        assert!(!retry.may_start(1, now));
        assert!(retry.may_start(2, now));
        assert!(retry.failed(2, now), "a failure of its own, said");
    }

    /// The silent-microphone check and the frame-rate check both speak up
    /// 10 s into a recording; only the second used to be seen.
    #[test]
    fn every_notice_shows_until_dismissed() {
        let mut notices = Notices::default();
        assert_eq!(notices.text(), None);
        notices.push("The microphone is silent.");
        notices.push("Only 20 of 60 frames a second.");
        notices.push("The microphone is silent.");
        assert_eq!(
            notices.text().as_deref(),
            Some("The microphone is silent.\nOnly 20 of 60 frames a second.")
        );
        notices.clear();
        assert_eq!(notices.text(), None);
    }

    #[test]
    fn esc_closes_only_the_pop_up_on_top() {
        use Escape::*;
        let idle = SelfUpdateState::Idle;
        let confirming = SelfUpdateState::Confirming(crate::update_check::AvailableUpdate {
            version: "9.9.9".into(),
            url: String::new(),
        });
        let failed = SelfUpdateState::Failed("offline".into());

        assert_eq!(escape_target(false, &idle, false, Popup::None), Nothing);
        assert_eq!(
            escape_target(false, &idle, false, Popup::Quality),
            ClosePopup
        );
        // An error sits over a settings pop-up; the update pop-up waits for
        // it (`render_self_update_popup`).
        assert_eq!(
            escape_target(true, &idle, false, Popup::Quality),
            CloseError
        );
        assert_eq!(
            escape_target(true, &confirming, false, Popup::None),
            CloseError
        );
        assert_eq!(
            escape_target(false, &confirming, false, Popup::Audio),
            DismissUpdate
        );
        assert_eq!(
            escape_target(false, &failed, false, Popup::None),
            DismissUpdate
        );
        // Nothing interrupts an update that's under way, or reaches past it.
        assert_eq!(
            escape_target(false, &SelfUpdateState::Working, false, Popup::Hotkeys),
            Nothing
        );
        assert_eq!(
            escape_target(false, &idle, true, Popup::Hotkeys),
            CancelHotkeyCapture
        );
        assert_eq!(
            escape_target(false, &idle, false, Popup::Hotkeys),
            ClosePopup
        );
    }

    /// The last recording's file stayed the one reported on through a new
    /// recording: if that one failed, the old file still showed as just
    /// saved -- and Export used the new recording's track labels on it.
    #[test]
    fn a_new_recording_takes_over_from_the_last_one_saved() {
        let mut last = LastRecording {
            saved: Some(PathBuf::from(r"E:\recordings\polyrec\game.mp4")),
            audio_labels: Vec::new(),
            app_name: "game".into(),
        };
        last.started(Vec::new(), "editor".into());
        assert_eq!(last.saved, None);
        assert_eq!(last.app_name, "editor");
    }

    /// The start/stop hotkey pressed twice before the dashboard caught up
    /// (a game holding the GPU, say) queues two Stops. The second finds
    /// nothing left to stop -- and must leave the save the first one
    /// started alone, or the saved recording's panel, and any disk-full or
    /// lost-source notice, never show.
    #[tokio::test]
    async fn a_second_stop_leaves_the_first_ones_save_alone() {
        let mut session = SessionManager::recording_stuck();
        let mut finalizing = Finalizing::default();
        assert!(finalizing.stop(&mut session));
        assert!(finalizing.handle.is_some());
        assert!(!finalizing.stop(&mut session));
        assert!(finalizing.handle.is_some());
    }
}
