//! A brief on-screen acknowledgement after a global hotkey: "● Recording",
//! "⏸ Paused" and so on. Global hotkeys are pressed from inside another app,
//! typically a fullscreen game, where nothing else confirms the press landed.

use super::App;
use super::hud_place::HudMonitor;
use super::overlay::{hud_window, keep_on_top_and_out_of_captures};
use super::theme::{HUD_BACKDROP, TEXT_BODY};
use crate::hotkeys::HotkeyEvent;
use crate::i18n::Strings;
use crate::types::SessionState;
use eframe::egui;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;

/// The toast window's title, which also finds it again.
const TOAST_TITLE: &str = "PolyRec Toast";

/// How long a toast stays up.
const TOAST_DURATION: Duration = Duration::from_millis(1500);

pub(super) fn toast_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("polyrec_toast")
}

pub(super) struct Toast {
    text: String,
    until: Instant,
    /// Where to show it: top-centre of the monitor the user was working on
    /// when they pressed the hotkey -- or another, or nowhere (`None`), when
    /// that's a game in exclusive full-screen (see `hud_place`).
    monitor: Option<HudMonitor>,
    /// Where it went, for the log -- see `toast_place`.
    place: &'static str,
    /// Whether the log has said so yet: it does once the toast first comes
    /// up, or would but has nowhere to go.
    logged: bool,
}

impl Toast {
    /// A toast for `text`, on the monitor of whatever window is in front.
    pub(super) fn new(text: String) -> Self {
        let (monitor, place) = foreground_monitor();
        Self {
            text,
            until: Instant::now() + TOAST_DURATION,
            monitor,
            place,
            logged: false,
        }
    }
}

/// Where a toast went, for the log: a window over a game in exclusive
/// full-screen disturbs it, so `hud_place` moves it to another monitor.
/// `shown_on` is the monitor it went on, `front` the one of the window in
/// front.
fn toast_place(shown_on: Option<&RECT>, front: Option<&RECT>) -> &'static str {
    match shown_on {
        None => {
            "not shown: a game in exclusive full-screen is in front, with no other monitor to go to"
        }
        Some(rect) if Some(rect) == front => "shown on the monitor in front",
        Some(_) => "shown on another monitor: a game in exclusive full-screen is in front",
    }
}

/// The toast for `event`, judged by what it actually changed (`before` →
/// `after`). A start that was refused says so -- the dashboard says why,
/// but it's likely behind whatever is being recorded. `None` for anything
/// else that changed nothing, like Pause while idle.
pub(super) fn hotkey_toast(
    event: HotkeyEvent,
    before: &SessionState,
    after: &SessionState,
    overlay_on: bool,
    highlight_saving: bool,
    s: &Strings,
) -> Option<String> {
    use SessionState::{Idle, Paused, Recording};
    let text = match event {
        HotkeyEvent::StartStop => match (before, after) {
            (Idle, Recording) => s.toast_recording,
            (Recording | Paused, Idle) => s.toast_stopped,
            (Idle, Idle) => s.toast_not_started,
            _ => return None,
        },
        HotkeyEvent::Pause => match (before, after) {
            (Recording, Paused) => s.toast_paused,
            (Paused, Recording) => s.toast_resumed,
            _ => return None,
        },
        HotkeyEvent::ToggleOverlay if overlay_on => s.overlay_on,
        HotkeyEvent::ToggleOverlay => s.overlay_off,
        HotkeyEvent::SaveHighlight if highlight_saving => s.highlight_saving_label,
        HotkeyEvent::SaveHighlight => s.toast_highlight_off,
        // Toasted by `handle_marker_hotkey`.
        HotkeyEvent::Marker => return None,
    };
    Some(text.to_owned())
}

/// The monitor the foreground window is on (the primary display if that
/// can't be told) -- or the one `hud_place` moves the toast to; `None` when
/// it shouldn't be shown. With where that is, for the log (`toast_place`).
fn foreground_monitor() -> (Option<HudMonitor>, &'static str) {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let front = unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) };
    let monitor = super::hud_place::hud_monitor_for(front);
    let front_rect = crate::capture::video::monitor_rect(front).ok();
    let place = toast_place(monitor.as_ref().map(|m| &m.rect), front_rect.as_ref());
    (monitor, place)
}

impl App {
    /// Shows the current toast, if any, as its own click-through,
    /// always-on-top window -- but only while the dashboard isn't focused:
    /// with it in front, its own controls already show the change.
    pub(super) fn render_toast_viewport(&mut self, ctx: &egui::Context) {
        let Some(toast) = &mut self.toast else {
            return;
        };
        let now = Instant::now();
        if now >= toast.until {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(toast.until - now);
        if ctx.input(|i| i.viewport().focused) == Some(true) {
            return;
        }
        if !toast.logged {
            toast.logged = true;
            tracing::info!("toast {:?} {}", toast.text, toast.place);
        }

        let font = egui::FontId::proportional(super::theme::text_px(TEXT_BODY));
        let text_size = ctx.fonts_mut(|f| {
            f.layout_no_wrap(toast.text.clone(), font.clone(), egui::Color32::WHITE)
                .size()
        });
        let size = text_size + egui::vec2(24.0, 14.0);
        let Some(monitor) = toast.monitor else {
            return;
        };
        let text = toast.text.clone();
        self.toast_window.show(
            ctx,
            toast_viewport_id(),
            hud_window(TOAST_TITLE).with_inner_size(size),
            move |ctx| {
                // Same ctx-only form as the overlay HUD -- see the comment
                // in `render_overlay_viewport`.
                #[allow(deprecated)]
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::NONE
                            .fill(HUD_BACKDROP)
                            .corner_radius(6u8)
                            .inner_margin(egui::Margin::symmetric(12, 7)),
                    )
                    .show(ctx, |ui| {
                        ui.label(
                            egui::RichText::new(&text)
                                .font(font.clone())
                                .color(egui::Color32::WHITE),
                        );
                    });
            },
        );
        keep_on_top_and_out_of_captures(TOAST_TITLE, monitor.top_centre(size, 40.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use SessionState::{Idle, Paused, Recording};

    fn toast(event: HotkeyEvent, before: SessionState, after: SessionState) -> Option<String> {
        hotkey_toast(event, &before, &after, false, false, Lang::En.strings())
    }

    /// The marker's own handler says what it did (see `handle_marker_hotkey`).
    #[test]
    fn a_marker_gets_no_state_change_toast() {
        assert_eq!(toast(HotkeyEvent::Marker, Recording, Recording), None);
        assert_eq!(toast(HotkeyEvent::Marker, Idle, Idle), None);
    }

    #[test]
    fn the_log_says_whether_a_toast_went_over_the_window_in_front() {
        let left = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let right = RECT {
            left: 2560,
            top: 0,
            right: 4480,
            bottom: 1080,
        };
        assert_eq!(
            toast_place(Some(&left), Some(&left)),
            "shown on the monitor in front"
        );
        assert_eq!(
            toast_place(Some(&right), Some(&left)),
            "shown on another monitor: a game in exclusive full-screen is in front"
        );
        assert!(toast_place(None, Some(&left)).starts_with("not shown"));
    }

    #[test]
    fn start_stop_and_pause_toasts_follow_what_actually_changed() {
        let s = Lang::En.strings();
        assert_eq!(
            toast(HotkeyEvent::StartStop, Idle, Recording).as_deref(),
            Some(s.toast_recording)
        );
        assert_eq!(
            toast(HotkeyEvent::StartStop, Recording, Idle).as_deref(),
            Some(s.toast_stopped)
        );
        assert_eq!(
            toast(HotkeyEvent::StartStop, Paused, Idle).as_deref(),
            Some(s.toast_stopped)
        );
        assert_eq!(
            toast(HotkeyEvent::Pause, Recording, Paused).as_deref(),
            Some(s.toast_paused)
        );
        assert_eq!(
            toast(HotkeyEvent::Pause, Paused, Recording).as_deref(),
            Some(s.toast_resumed)
        );
    }

    #[test]
    fn a_refused_start_says_so() {
        let s = Lang::En.strings();
        assert_eq!(
            toast(HotkeyEvent::StartStop, Idle, Idle).as_deref(),
            Some(s.toast_not_started)
        );
    }

    #[test]
    fn pause_while_idle_gets_no_toast() {
        assert_eq!(toast(HotkeyEvent::Pause, Idle, Idle), None);
    }

    #[test]
    fn overlay_and_highlight_toasts_report_the_new_state() {
        let s = Lang::En.strings();
        let with =
            |event, overlay_on, saving| hotkey_toast(event, &Idle, &Idle, overlay_on, saving, s);
        assert_eq!(
            with(HotkeyEvent::ToggleOverlay, true, false).as_deref(),
            Some(s.overlay_on)
        );
        assert_eq!(
            with(HotkeyEvent::ToggleOverlay, false, false).as_deref(),
            Some(s.overlay_off)
        );
        assert_eq!(
            with(HotkeyEvent::SaveHighlight, false, true).as_deref(),
            Some(s.highlight_saving_label)
        );
        assert_eq!(
            with(HotkeyEvent::SaveHighlight, false, false).as_deref(),
            Some(s.toast_highlight_off)
        );
    }
}
