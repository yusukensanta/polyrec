use super::App;
use super::theme::{HUD_BACKDROP, TEXT_BODY, text_px};
use crate::i18n::Strings;
use crate::types::CaptureKind;
use eframe::egui;

pub(super) fn overlay_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("polyrec_overlay")
}

/// The space around the overlay HUD's text, in points.
const HUD_MARGIN: i8 = 6;

/// The overlay HUD's window for a line of text `text` in size: the text and
/// its margins, in whole points (a window's size is in whole pixels; a
/// fraction less cut the last letter off).
fn hud_size(text: egui::Vec2) -> egui::Vec2 {
    (text + egui::Vec2::splat(2.0 * f32::from(HUD_MARGIN))).ceil()
}

/// The overlay HUD window's title, which also finds it again.
const OVERLAY_TITLE: &str = "PolyRec Overlay";

impl App {
    /// Starts and stops the thread that keeps the overlay HUD above a game
    /// (see `OnTop`), with the HUD. From `logic`, which runs however the
    /// dashboard is shown.
    pub(super) fn keep_overlay_on_top(&mut self) {
        self.overlay_on_top
            .keep(OVERLAY_TITLE, self.overlay_visible());
    }

    /// Whether the overlay HUD is up: recording or paused, with Overlay
    /// turned on. It used to vanish while paused, which looked the same as
    /// the recording having stopped.
    pub(super) fn overlay_visible(&self) -> bool {
        self.has_recording() && self.config.overlay.enabled
    }

    /// Second OS window (click-through, always-on-top) showing a compact
    /// timer/track-count HUD while recording -- opt-in via the Overlay toggle
    /// in the menu bar.
    pub(super) fn render_overlay_viewport(&mut self, ctx: &egui::Context, s: &'static Strings) {
        if !self.overlay_visible() {
            return;
        }

        let track_count = self.recording_track_count();
        let elapsed_secs = self
            .session
            .active()
            .map(|a| a.elapsed().as_secs())
            .unwrap_or(0);

        // Position on whichever monitor the recording is actually on -- falls
        // back to the primary display (matching query_capture_size's existing
        // graceful-degradation convention) if the handle is gone, the monitor
        // query fails, or (for a `Window` source) the window closed.
        //
        // Not over a game in exclusive full-screen, though: there it goes on
        // another monitor, or isn't shown (see `hud_place`).
        let active_target = self.session.active().map(|a| (a.hwnd, a.kind));
        let target_monitor = active_target
            .map(|(hwnd_val, kind)| match kind {
                CaptureKind::Window => unsafe {
                    windows::Win32::Graphics::Gdi::MonitorFromWindow(
                        windows::Win32::Foundation::HWND(hwnd_val as *mut core::ffi::c_void),
                        windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                    )
                },
                CaptureKind::Monitor => {
                    windows::Win32::Graphics::Gdi::HMONITOR(hwnd_val as *mut core::ffi::c_void)
                }
            })
            .unwrap_or_else(super::hud_place::primary_monitor);
        let Some(monitor) = super::hud_place::hud_monitor_for(target_monitor) else {
            return;
        };
        let tracks_word = s.tracks_word;
        // Paused: a pause mark and how to resume. Recording: the red dot and
        // how to stop. The key is whatever is bound right now, not a hardcoded
        // default -- it's freely rebindable (see render_hotkeys_popup).
        let paused = self.session.is_paused();
        let (mark, hint_template, key) = if paused {
            ("⏸", s.hotkey_hint_resume, &self.config.hotkeys.pause)
        } else {
            ("●", s.hotkey_hint_stop, &self.config.hotkeys.start_stop)
        };
        let key_hint = if key.is_empty() {
            String::new()
        } else {
            format!("  |  {}", hint_template.replace("{key}", key))
        };

        // As wide as its text, at Windows' text size: it was a fixed 400
        // points of 14-point text, which a long hint (Japanese, a hotkey
        // with three modifiers) or a larger text size ran out of.
        let text = format!(
            "{mark} {:02}:{:02}:{:02}  |  {track_count} {tracks_word}{key_hint}",
            elapsed_secs / 3600,
            (elapsed_secs % 3600) / 60,
            elapsed_secs % 60,
        );
        let font = egui::FontId::proportional(text_px(TEXT_BODY));
        let text_size = ctx.fonts_mut(|f| {
            f.layout_no_wrap(text.clone(), font.clone(), egui::Color32::WHITE)
                .size()
        });
        let size = hud_size(text_size);
        self.overlay_window.show(
            ctx,
            overlay_viewport_id(),
            hud_window(OVERLAY_TITLE).with_inner_size(size),
            move |ctx| {
                // CentralPanel::show(ctx, ...) is soft-deprecated in favor of
                // show_inside(ui, ...), but this closure only ever receives a
                // fresh viewport's &Context -- there's no pre-existing Ui to
                // nest inside here, so the ctx-based form is unavoidable.
                #[allow(deprecated)]
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::NONE
                            .fill(HUD_BACKDROP)
                            .inner_margin(HUD_MARGIN),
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

        // In place and out of captures, each pass. What keeps it above a
        // game between passes -- a second apart while the game has focus --
        // is `OnTop`.
        keep_on_top_and_out_of_captures(OVERLAY_TITLE, monitor.top_right(size, 10.0));
    }
}

/// Keeps a window above the others, from a thread of its own, for as long
/// as it's wanted.
///
/// `with_always_on_top()` only sets WS_EX_TOPMOST once, at window creation.
/// Fullscreen games commonly re-assert their own topmost z-order on every
/// frame or focus change (so their own overlays/UI stay above everything),
/// which silently demotes ours behind them. Putting it back on top
/// `OnTop::TIMES_A_SECOND` fights that back.
///
/// That used to ride on the dashboard's passes, so with the overlay on the
/// whole dashboard was laid out and drawn 30 times a second for as long as
/// the recording ran -- on the graphics card the game is using -- to show a
/// clock that changes once a second. The thread asks Windows the same thing
/// as often and draws nothing.
#[derive(Default)]
pub(super) struct OnTop {
    /// Dropped to end the thread.
    running: Option<std::sync::mpsc::Sender<()>>,
}

impl OnTop {
    const TIMES_A_SECOND: u32 = 30;

    /// Starts keeping the window titled `title` on top, or stops.
    pub(super) fn keep(&mut self, title: &'static str, wanted: bool) {
        if !wanted {
            self.running = None;
            return;
        }
        if self.running.is_some() {
            return;
        }
        let (running, stop) = std::sync::mpsc::channel::<()>();
        let every = std::time::Duration::from_secs(1) / Self::TIMES_A_SECOND;
        let spawned = std::thread::Builder::new()
            .name("hud-on-top".into())
            .spawn(move || {
                use std::sync::mpsc::RecvTimeoutError::Timeout;
                while stop.recv_timeout(every) == Err(Timeout) {
                    put_on_top(title);
                }
            });
        match spawned {
            Ok(_) => self.running = Some(running),
            // Asked again on the next pass.
            Err(e) => tracing::warn!("the overlay isn't kept above a game: {e}"),
        }
    }
}

/// Puts the window titled `title` above the others where it is, if there is
/// one. `SWP_ASYNCWINDOWPOS`: from another thread than the window's, the
/// request is posted to it either way; the flag also keeps this thread from
/// waiting on a busy UI thread.
fn put_on_top(title: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SetWindowPos,
    };
    unsafe {
        let Ok(hwnd) = FindWindowW(None, &windows::core::HSTRING::from(title)) else {
            return;
        };
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

/// The window for one of PolyRec's own on-screen displays (the overlay HUD,
/// the hotkey toast): borderless, see-through, always on top and
/// click-through -- and never activated when it appears. These come up on
/// Start and Stop, typically while a fullscreen game has focus; a window
/// that took focus as it was shown pulled the player out of the game, and
/// they had to switch back to it before they could play on.
pub(super) fn hud_window(title: &str) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title(title)
        .with_active(false)
        .with_always_on_top()
        .with_decorations(false)
        .with_transparent(true)
        .with_mouse_passthrough(true)
}

/// One of PolyRec's own on-screen windows (the overlay HUD, the hotkey
/// toast), kept hidden until it has been drawn. A window shows whatever it
/// has the moment it appears, and before its first frame that's blank
/// white: a white box flashed up before a hotkey's toast -- for a frame or
/// two normally, longer with a game keeping the graphics card busy, which
/// is when hotkeys get pressed.
#[derive(Default)]
pub(super) struct HudWindow {
    /// The pass it was last drawn on (`Context::cumulative_pass_nr`).
    drawn_on: Option<u64>,
}

impl HudWindow {
    /// Shows it for this pass, drawn by `ui`. Called on every pass it's
    /// wanted: egui closes the window on a pass that doesn't show it.
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        id: egui::ViewportId,
        builder: egui::ViewportBuilder,
        mut ui: impl FnMut(&mut egui::Ui),
    ) {
        let pass = ctx.cumulative_pass_nr();
        // Up and drawn only if it was drawn on the pass before this one.
        let drawn = self.drawn_on.is_some_and(|on| on + 1 >= pass);
        let mut drawn_now = false;
        show_viewport_immediate(ctx, id, builder.with_visible(drawn), |viewport_ui, _| {
            drawn_now = true;
            ui(viewport_ui);
        });
        if drawn_now {
            self.drawn_on = Some(pass);
            if !drawn {
                // Drawn while hidden: shown next pass, with that picture.
                ctx.request_repaint();
            }
        }
    }
}

/// The panic message egui gives when eframe returns from showing an
/// immediate viewport without running its UI -- see `show_viewport_immediate`.
const NO_WINDOW_YET_PANIC: &str = "the user callback was never called";

/// Whether a panic with `message` is one PolyRec catches and recovers from,
/// which isn't worth a `crash_log` entry: the one `show_viewport_immediate`
/// catches, or wgpu's poll on a lost device (see `graphics_device`).
pub fn is_caught_on_purpose(message: &str) -> bool {
    message.contains(NO_WINDOW_YET_PANIC) || super::graphics_device::is_caught_on_purpose()
}

/// `ctx.show_viewport_immediate` for one of PolyRec's own on-screen windows
/// (the overlay HUD, the hotkey toast), except that a pass that can't create
/// the window yet skips it instead of taking PolyRec down.
///
/// eframe 0.37 runs the passes of a hidden dashboard (hidden in the tray)
/// from `check_redraw_requests` in `new_events`, outside its event-loop
/// context, where an immediate viewport that has no window yet can't get
/// one: eframe returns without running the viewport's UI, and egui panics
/// with "egui backend is implemented incorrectly - the user callback was
/// never called". That crashed PolyRec when a recording started with the
/// overlay on, or a hotkey's toast came up, while it was hidden in the tray.
///
/// Nothing is left half-done when that panic is raised: eframe has already
/// registered the viewport, and creates its window at the start of its next
/// pass, through a path that does have the event loop. So the panic is
/// caught, that one pass goes without the window, and it comes up a pass
/// later. Any other panic is passed on.
pub(super) fn show_viewport_immediate(
    ctx: &egui::Context,
    id: egui::ViewportId,
    builder: egui::ViewportBuilder,
    ui: impl FnMut(&mut egui::Ui, egui::ViewportClass),
) {
    let shown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.show_viewport_immediate(id, builder, ui);
    }));
    if let Err(panic) = shown {
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied());
        if !message.is_some_and(|message| message.contains(NO_WINDOW_YET_PANIC)) {
            std::panic::resume_unwind(panic);
        }
        tracing::debug!("{id:?} has no window yet; it comes up on the next pass");
    }
}

/// For one of PolyRec's own on-screen windows (the overlay HUD, the hotkey
/// toast), found by its exact window title, since egui doesn't expose a
/// viewport's native HWND through its public API. A miss (the window not
/// created yet, e.g. its very first frame) is silently ignored; the next
/// frame's call picks it up. Three things, every frame it's shown:
///
/// - **Out of captures.** `WDA_EXCLUDEFROMCAPTURE` keeps the window out of
///   screen captures, PolyRec's own included: a display recording used to
///   contain the HUD. Windows 10 2004+; it fails harmlessly before that.
/// - **On top.** It re-asserts the window as topmost via a direct
///   `SetWindowPos`, on top of egui/winit's one-time `with_always_on_top()`
///   hint; see `OnTop` for why once isn't enough, and for what does it
///   between frames for the overlay.
/// - **In place.** At `at`, the top-left corner in physical pixels (see
///   `hud_place::HudMonitor`). egui takes a window's position in points,
///   and turns them into pixels with the scale of whichever monitor the
///   window is on at the time -- not the one it's going to -- so at
///   125 % or 150 % the window landed off target. Done here, the window
///   still hidden on its first frame is in place before it's shown.
///
/// `SWP_ASYNCWINDOWPOS` is required here, not optional: this runs on the
/// same thread that owns the window and is mid-repaint of it via egui/winit
/// when called. Without it, `SetWindowPos` sends
/// WM_WINDOWPOSCHANGING/CHANGED synchronously to that window's own message
/// pump on this same thread -- reentering winit's event handling from inside
/// its own repaint reliably crashed the process in testing. The async flag
/// posts the request instead of sending it, avoiding the reentrant call.
pub(super) fn keep_on_top_and_out_of_captures(title: &str, at: (i32, i32)) {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE,
        SetWindowDisplayAffinity, SetWindowPos, WDA_EXCLUDEFROMCAPTURE,
    };
    unsafe {
        let Ok(hwnd) = FindWindowW(None, &windows::core::HSTRING::from(title)) else {
            return;
        };
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            at.0,
            at.1,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The overlay and the toast come up on Start and Stop, typically over
    /// a game that has focus: they're shown without taking it, and clicks go
    /// through them.
    #[test]
    fn hud_windows_never_take_focus() {
        let window = hud_window(OVERLAY_TITLE);
        assert_eq!(window.active, Some(false));
        assert_eq!(window.mouse_passthrough, Some(true));
    }

    /// A window of the test's own, made topmost as the overlay is, that
    /// something then took out of the topmost band is back in it soon
    /// after, with no dashboard pass run; and left alone once not wanted.
    ///
    /// (A game covers the overlay by going topmost above it rather than by
    /// taking it out of the band, which a test can't see without looking at
    /// the screen; the request that undoes either is the same one.)
    #[test]
    fn a_window_is_put_back_on_top_between_passes() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GetWindowLongW,
            HWND_NOTOPMOST, MSG, PM_REMOVE, PeekMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SetWindowPos, WS_EX_TOPMOST, WS_POPUP,
        };
        const TITLE: &str = "PolyRec test: kept on top";
        // Never shown: a window's place in the z-order doesn't need it.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                windows::core::w!("STATIC"),
                &windows::core::HSTRING::from(TITLE),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("a test window");
        let topmost =
            |hwnd: HWND| unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
        // The requests are posted to this thread, the window's: it has to
        // take them, as the dashboard's event loop does.
        let pump_until = |want: bool, for_ms: u64| {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(for_ms);
            while std::time::Instant::now() < until && topmost(hwnd) != want {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&msg) };
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            topmost(hwnd)
        };
        let demote = || unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        };
        assert!(topmost(hwnd));

        let mut on_top = OnTop::default();
        on_top.keep(TITLE, true);
        for round in 0..2 {
            demote();
            assert!(!topmost(hwnd));
            assert!(pump_until(true, 5_000), "put back on top (round {round})");
        }

        on_top.keep(TITLE, false);
        // Whatever the thread had already asked for is taken first.
        pump_until(false, 200);
        demote();
        assert!(!pump_until(true, 300), "left alone once not wanted");
        unsafe { DestroyWindow(hwnd).unwrap() };
    }

    #[test]
    fn the_hud_is_as_big_as_its_text_and_margins_in_whole_points() {
        assert_eq!(hud_size(egui::vec2(301.2, 17.5)), egui::vec2(314.0, 30.0));
    }

    /// Runs one dashboard pass per entry of `passes` against a stand-in for
    /// eframe's window backend, with a `HudWindow` shown on the passes that
    /// want it (`.0`). The backend draws the window only when it can
    /// (`.1`; it can't on a pass where the window can't be created yet --
    /// see `show_viewport_immediate`). Returns, for each pass the window was
    /// shown on, the visibility it asked the backend for.
    fn visibility_asked_for(passes: &[(bool, bool)]) -> Vec<Option<bool>> {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;
        let asked = Rc::new(RefCell::new(Vec::new()));
        let can_draw = Rc::new(Cell::new(true));
        {
            let (asked, can_draw) = (Rc::clone(&asked), Rc::clone(&can_draw));
            egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
                asked.borrow_mut().push(viewport.builder.visible);
                if can_draw.get() {
                    let mut input = egui::RawInput {
                        viewport_id: viewport.ids.this,
                        ..Default::default()
                    };
                    input
                        .viewports
                        .insert(viewport.ids.this, Default::default());
                    ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui))
                        .textures_delta
                        .clear();
                }
            });
        }
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let mut window = HudWindow::default();
        for &(wanted, drawable) in passes {
            can_draw.set(drawable);
            ctx.run_ui(egui::RawInput::default(), |ui| {
                if wanted {
                    window.show(
                        ui.ctx(),
                        egui::ViewportId::from_hash_of("test hud"),
                        hud_window("Test HUD"),
                        |_| {},
                    );
                }
            })
            .textures_delta
            .clear();
        }
        asked.take()
    }

    /// A window shows whatever it has on screen the moment it appears --
    /// before its first frame, blank white: the white box that flashed up
    /// before a hotkey's toast.
    #[test]
    fn a_hud_window_stays_hidden_until_it_has_been_drawn() {
        assert_eq!(
            visibility_asked_for(&[(true, true), (true, true), (true, true)]),
            [Some(false), Some(true), Some(true)]
        );
    }

    #[test]
    fn a_hud_window_that_could_not_be_created_yet_is_still_hidden_next_time() {
        assert_eq!(
            visibility_asked_for(&[(true, false), (true, true), (true, true)]),
            [Some(false), Some(false), Some(true)]
        );
    }

    /// egui closes the window of a pass that doesn't show it; the next one
    /// is a new window, blank until drawn.
    #[test]
    fn a_hud_window_that_went_away_is_hidden_again_until_drawn() {
        assert_eq!(
            visibility_asked_for(&[(true, true), (true, true), (false, true), (true, true)]),
            [Some(false), Some(true), Some(false)]
        );
    }
}
