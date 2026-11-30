//! Remembering the capture source across runs (`Config::last_source`), so a
//! start -- or a game started again -- finds it selected instead of leaving
//! REC disabled until the user picks it once more. Handles change with every
//! run, so a window is known by its exe and a display by its label.

use crate::config::LastSource;
use crate::types::{CaptureKind, CaptureSource};

/// How `source` is remembered.
pub(super) fn remember(source: &CaptureSource) -> LastSource {
    match source.kind {
        CaptureKind::Window => LastSource {
            exe_name: source.exe_name.clone(),
            display: String::new(),
        },
        CaptureKind::Monitor => LastSource {
            exe_name: String::new(),
            display: source.window_title.clone(),
        },
    }
}

/// The index in `sources` of the one `last` remembers, if it's there: the
/// first window of that exe (exe names compared ignoring case, as Windows
/// does), or the display with that label.
pub(super) fn find(sources: &[CaptureSource], last: &LastSource) -> Option<usize> {
    sources.iter().position(|source| match source.kind {
        CaptureKind::Window => {
            !last.exe_name.is_empty() && source.exe_name.eq_ignore_ascii_case(&last.exe_name)
        }
        CaptureKind::Monitor => !last.display.is_empty() && source.window_title == last.display,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(exe: &str, title: &str, hwnd: usize) -> CaptureSource {
        CaptureSource {
            kind: CaptureKind::Window,
            process_id: 1,
            window_title: title.into(),
            exe_name: exe.into(),
            hwnd,
            icon_rgba: None,
        }
    }

    fn display(label: &str, handle: usize) -> CaptureSource {
        CaptureSource {
            kind: CaptureKind::Monitor,
            process_id: 0,
            window_title: label.into(),
            exe_name: String::new(),
            hwnd: handle,
            icon_rgba: None,
        }
    }

    #[test]
    fn a_window_is_found_again_by_its_exe_under_a_new_handle_and_title() {
        let last = remember(&window("r5apex_dx12.exe", "Apex Legends", 0x10));
        let now = [
            display("🖥 Display 1 (2560×1440)", 1),
            window("Discord.exe", "Discord", 0x20),
            window("R5Apex_DX12.EXE", "Apex Legends - lobby", 0x30),
        ];
        assert_eq!(find(&now, &last), Some(2));
    }

    #[test]
    fn a_display_is_found_again_by_its_label() {
        let last = remember(&display("🖥 Display 2 (1920×1080)", 7));
        let now = [
            display("🖥 Display 1 (2560×1440)", 1),
            display("🖥 Display 2 (1920×1080)", 2),
        ];
        assert_eq!(find(&now, &last), Some(1));
    }

    #[test]
    fn nothing_is_picked_when_the_source_is_not_there() {
        let last = remember(&window("FortniteClient-Win64-Shipping.exe", "Fortnite", 1));
        let now = [
            display("🖥 Display 1 (2560×1440)", 1),
            window("x.exe", "X", 2),
        ];
        assert_eq!(find(&now, &last), None);
        // An empty memory never matches a display or a window without an exe.
        assert_eq!(
            find(&[display("", 1), window("", "", 2)], &LastSource::default()),
            None
        );
    }
}
