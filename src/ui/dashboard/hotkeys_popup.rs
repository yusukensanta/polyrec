use super::App;
use super::icons::{add_named, name_for};
use super::state::Popup;
use super::theme::{POPUP_WIDTH, SPACE_NORMAL, pal};
use super::widgets::{accent_button, caption, grid_section_header, popup_window};
use crate::config::HotkeyConfig;
use crate::hotkeys::{HotkeyEvent, HotkeyListener};
use crate::i18n::Strings;
use eframe::egui;

/// Which hotkey binding is currently waiting for a keypress, when the user
/// has clicked "Change" in the Hotkeys popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotkeySlot {
    StartStop,
    Pause,
    ToggleOverlay,
    SaveHighlight,
    Marker,
}

impl HotkeySlot {
    /// Whether it can be left without a key: only Add Marker, which starts
    /// that way (see `HotkeyConfig::marker`).
    fn can_clear(self) -> bool {
        self == Self::Marker
    }
}

impl App {
    /// While waiting for a keypress, consume this frame's key events
    /// directly rather than via any widget -- capture works no matter
    /// where focus happens to be in the popup. Escape cancels (see
    /// `handle_escape`); anything else not registerable as a global hotkey
    /// (a bare modifier, or a key the egui/hotkeys mapping doesn't cover) is
    /// ignored so the prompt keeps waiting instead of silently eating the
    /// keypress.
    fn capture_pending_hotkey(&mut self, ctx: &egui::Context, s: &'static Strings) {
        if let Some(slot) = self.recording_hotkey {
            ctx.input(|i| {
                for event in &i.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } = event
                    {
                        let Some(combo) = hotkey_combo(*key, *modifiers) else {
                            continue;
                        };

                        let Some((vk, mods)) = crate::hotkeys::parse_hotkey(&combo) else {
                            continue;
                        };
                        if crate::hotkeys::try_register(vk, mods) {
                            match slot {
                                HotkeySlot::StartStop => {
                                    self.config.hotkeys.start_stop = combo.clone()
                                }
                                HotkeySlot::Pause => self.config.hotkeys.pause = combo.clone(),
                                HotkeySlot::ToggleOverlay => {
                                    self.config.hotkeys.toggle_overlay = combo.clone()
                                }
                                HotkeySlot::SaveHighlight => {
                                    self.config.hotkeys.save_highlight = combo.clone()
                                }
                                HotkeySlot::Marker => self.config.hotkeys.marker = combo.clone(),
                            }
                            self.hotkey_capture_warning = None;
                        } else {
                            self.hotkey_capture_warning = Some(format!(
                                "{}{combo}{}",
                                s.hotkey_unavailable_prefix, s.hotkey_unavailable_suffix,
                            ));
                        }
                        self.recording_hotkey = None;
                        return;
                    }
                }
            });
        }
    }

    pub(super) fn render_hotkeys_popup(&mut self, ctx: &egui::Context, s: &'static Strings) {
        self.sync_hotkey_listener(ctx, s);
        if self.popup != Popup::Hotkeys {
            return;
        }

        self.capture_pending_hotkey(ctx, s);

        let mut close = false;
        popup_window(ctx, s.hotkeys_title)
            // Explicit width instead of relying on auto-sizing -- the Grid
            // below computes its column width from the widest cell, and
            // grid_section_header's separator (which fills "available width")
            // would otherwise stretch the Grid -- and the whole Window -- out
            // to the full app window's width, since an unconstrained floating
            // Window's content area has no real upper bound of its own.
            // min/max pinned to the same value (shared with the Quality
            // popup) so egui's Resize area can't widen permanently the first
            // time the "press any key" prompt -- wider than any bound-key
            // label -- gets measured; egui only ever grows a Window's
            // remembered size to fit its widest frame, never shrinks it back.
            .default_width(POPUP_WIDTH)
            .min_width(POPUP_WIDTH)
            .max_width(POPUP_WIDTH)
            .show(ctx, |ui| {
                // Caps the popup's height below a typical app window's, so a
                // short window (or a future 5th/6th hotkey row) scrolls
                // instead of forcing the popup taller than its parent.
                egui::ScrollArea::vertical()
                    .max_height(400.0)
                    .show(ui, |ui| {
                        // Grid (not four independent ui.horizontal calls) so the
                        // current-binding label and Change button land in the same
                        // two columns across every row structurally -- previously
                        // each row's Change button drifted left/right depending on
                        // how wide that row's own binding text happened to render.
                        egui::Grid::new("hotkeys_grid")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                self.render_hotkey_row(
                                    ui,
                                    s,
                                    s.hotkey_start_stop_header,
                                    HotkeySlot::StartStop,
                                );
                                self.render_hotkey_row(
                                    ui,
                                    s,
                                    s.hotkey_pause_header,
                                    HotkeySlot::Pause,
                                );
                                self.render_hotkey_row(
                                    ui,
                                    s,
                                    s.hotkey_overlay_header,
                                    HotkeySlot::ToggleOverlay,
                                );
                                self.render_hotkey_row(
                                    ui,
                                    s,
                                    s.hotkey_save_highlight_header,
                                    HotkeySlot::SaveHighlight,
                                );
                                self.render_hotkey_row(
                                    ui,
                                    s,
                                    s.hotkey_marker_header,
                                    HotkeySlot::Marker,
                                );
                            });
                        ui.label(caption(s.hotkey_marker_hint, pal().text_muted));

                        if has_collision(&self.config.hotkeys) {
                            ui.add_space(SPACE_NORMAL);
                            ui.label(caption(s.hotkey_collision_warning, pal().warn));
                        }

                        if let Some(warning) = &self.hotkey_capture_warning {
                            ui.add_space(SPACE_NORMAL);
                            ui.label(caption(warning, pal().warn));
                        }
                    }); // end settings ScrollArea -- Close button stays outside so it's never scrolled out of view

                ui.add_space(SPACE_NORMAL);
                if ui.add(accent_button(s.close_button, pal().link)).clicked() {
                    close = true;
                }
            });
        if close {
            self.close_popup(s);
        }
    }

    /// The keyboard hook takes bound keys before any window sees them, so
    /// it's off while a hotkey is being chosen: a key that was already bound
    /// couldn't be picked, and did its action instead (Start/Stop's F9
    /// started a recording). Once a key is chosen, or choosing is cancelled,
    /// the hook is back with the bindings as they are then, saved: a new
    /// binding works straight away, not only after Close. The hook reads its
    /// bindings once, so that's a new one (`spawn_hotkey_listener`).
    fn sync_hotkey_listener(&mut self, ctx: &egui::Context, s: &'static Strings) {
        match hook_change(
            self.hotkey_listener.is_some(),
            self.recording_hotkey.is_some(),
        ) {
            Some(HookChange::Off) => {
                if let Some(listener) = self.hotkey_listener.take() {
                    listener.stop();
                }
            }
            Some(HookChange::On) => {
                self.save_config_or_report(s);
                self.hotkey_listener = Some(spawn_hotkey_listener(&self.config.hotkeys, ctx));
            }
            None => {}
        }
    }

    /// One hotkey's two grid rows: a header spanning the row, then the
    /// currently bound key (or a "press any key" prompt while
    /// `self.recording_hotkey == Some(slot)`) in column 0 and a Change
    /// button in column 1 -- called from inside an `egui::Grid::show`
    /// closure, so every row's button lands in the same column position.
    fn render_hotkey_row(
        &mut self,
        ui: &mut egui::Ui,
        s: &'static Strings,
        header: &str,
        slot: HotkeySlot,
    ) {
        grid_section_header(ui, header);
        ui.end_row();

        let current = match slot {
            HotkeySlot::StartStop => &self.config.hotkeys.start_stop,
            HotkeySlot::Pause => &self.config.hotkeys.pause,
            HotkeySlot::ToggleOverlay => &self.config.hotkeys.toggle_overlay,
            HotkeySlot::SaveHighlight => &self.config.hotkeys.save_highlight,
            HotkeySlot::Marker => &self.config.hotkeys.marker,
        }
        .clone();
        if self.recording_hotkey == Some(slot) {
            // Stacked, not side-by-side -- the prompt string alone is close to
            // the popup's full pinned width, so keeping "(Esc to cancel)" on
            // the same line would overflow it rather than wrap.
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(s.hotkey_press_any_key_prompt)
                        .color(pal().link)
                        .strong(),
                );
                ui.label(caption(s.hotkey_press_esc_to_cancel, pal().text_muted));
            });
        } else {
            if current.is_empty() {
                ui.label(egui::RichText::new(s.hotkey_not_set).color(pal().text_muted));
            } else {
                ui.label(
                    egui::RichText::new(&current)
                        .strong()
                        .color(pal().text_primary),
                );
            }
            ui.horizontal(|ui| {
                if add_named(
                    ui,
                    true,
                    accent_button(s.hotkey_change_button, pal().link),
                    &name_for(s.hotkey_change_button, header),
                )
                .on_hover_text(s.hotkey_change_tooltip)
                .clicked()
                {
                    self.recording_hotkey = Some(slot);
                    self.hotkey_capture_warning = None;
                }
                if slot.can_clear()
                    && !current.is_empty()
                    && add_named(
                        ui,
                        true,
                        accent_button(s.hotkey_clear_button, pal().link),
                        &name_for(s.hotkey_clear_button, header),
                    )
                    .on_hover_text(s.hotkey_clear_tooltip)
                    .clicked()
                {
                    self.config.hotkeys.marker.clear();
                    self.hotkey_capture_warning = None;
                    // The hook reads its bindings once: a new one without
                    // the key, saved (see `sync_hotkey_listener`).
                    if let Some(listener) = self.hotkey_listener.take() {
                        listener.stop();
                    }
                }
            });
        }
        ui.end_row();
    }
}

/// What `sync_hotkey_listener` does to the keyboard hook.
#[derive(Debug, PartialEq, Eq)]
enum HookChange {
    Off,
    On,
}

/// The hook should be off exactly while a hotkey is being chosen.
fn hook_change(hook_on: bool, choosing: bool) -> Option<HookChange> {
    match (hook_on, choosing) {
        (true, true) => Some(HookChange::Off),
        (false, false) => Some(HookChange::On),
        _ => None,
    }
}

/// The global hotkey listener for `hotkeys`, waking the dashboard (`ctx`)
/// when one is pressed.
pub(super) fn spawn_hotkey_listener(hotkeys: &HotkeyConfig, ctx: &egui::Context) -> HotkeyListener {
    let wake_ctx = ctx.clone();
    HotkeyListener::spawn(
        &[
            (HotkeyEvent::StartStop, &hotkeys.start_stop),
            (HotkeyEvent::Pause, &hotkeys.pause),
            (HotkeyEvent::ToggleOverlay, &hotkeys.toggle_overlay),
            (HotkeyEvent::SaveHighlight, &hotkeys.save_highlight),
            (HotkeyEvent::Marker, &hotkeys.marker),
        ],
        move || wake_ctx.request_repaint(),
    )
}

/// Whether two actions share a key. Keys not set share nothing.
fn has_collision(hotkeys: &HotkeyConfig) -> bool {
    let bindings = [
        &hotkeys.start_stop,
        &hotkeys.pause,
        &hotkeys.toggle_overlay,
        &hotkeys.save_highlight,
        &hotkeys.marker,
    ];
    bindings
        .iter()
        .enumerate()
        .any(|(i, a)| !a.is_empty() && bindings.iter().skip(i + 1).any(|b| a == b))
}

/// The hotkey string for `key` with `modifiers` held, modifiers in canonical
/// CTRL, ALT, SHIFT order regardless of which order the user physically held
/// them down in -- parse_hotkey accepts any order, but a fixed display order
/// keeps the saved string (and the on-screen binding) consistent. `None` for
/// a key with no hotkey name.
fn hotkey_combo(key: egui::Key, modifiers: egui::Modifiers) -> Option<String> {
    let base_name = egui_key_to_hotkey_string(key)?;
    let mut combo = String::new();
    if modifiers.ctrl {
        combo.push_str("CTRL+");
    }
    if modifiers.alt {
        combo.push_str("ALT+");
    }
    if modifiers.shift {
        combo.push_str("SHIFT+");
    }
    combo.push_str(base_name);
    Some(combo)
}

/// Maps an egui key-press event (from the Hotkeys popup's "press any key to
/// bind" capture) to the base-key string form `hotkeys::parse_hotkey` expects
/// (`hotkey_combo` puts the held modifiers in front). Returns `None` for keys
/// that can't be a hotkey's base key: `Escape` (reserved as this capture
/// flow's own cancel gesture) and bare modifier keys (Ctrl/Shift/Alt/Super
/// alone aren't meaningful `RegisterHotKey` targets without a key to go
/// with).
fn egui_key_to_hotkey_string(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    Some(match key {
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::F13 => "F13",
        Key::F14 => "F14",
        Key::F15 => "F15",
        Key::F16 => "F16",
        Key::F17 => "F17",
        Key::F18 => "F18",
        Key::F19 => "F19",
        Key::F20 => "F20",
        Key::F21 => "F21",
        Key::F22 => "F22",
        Key::F23 => "F23",
        Key::F24 => "F24",
        Key::A => "A",
        Key::B => "B",
        Key::C => "C",
        Key::D => "D",
        Key::E => "E",
        Key::F => "F",
        Key::G => "G",
        Key::H => "H",
        Key::I => "I",
        Key::J => "J",
        Key::K => "K",
        Key::L => "L",
        Key::M => "M",
        Key::N => "N",
        Key::O => "O",
        Key::P => "P",
        Key::Q => "Q",
        Key::R => "R",
        Key::S => "S",
        Key::T => "T",
        Key::U => "U",
        Key::V => "V",
        Key::W => "W",
        Key::X => "X",
        Key::Y => "Y",
        Key::Z => "Z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::Space => "SPACE",
        Key::Tab => "TAB",
        Key::Enter => "ENTER",
        Key::Backspace => "BACKSPACE",
        Key::Delete => "DELETE",
        Key::Insert => "INSERT",
        Key::Home => "HOME",
        Key::End => "END",
        Key::PageUp => "PAGEUP",
        Key::PageDown => "PAGEDOWN",
        Key::ArrowUp => "UP",
        Key::ArrowDown => "DOWN",
        Key::ArrowLeft => "LEFT",
        Key::ArrowRight => "RIGHT",
        _ => return None,
    })
}

#[cfg(test)]
mod hotkey_capture_tests {
    use super::*;

    /// Keys not set (Add Marker's default) aren't two actions on one key.
    #[test]
    fn keys_not_set_are_no_collision() {
        let mut hotkeys = HotkeyConfig::default();
        assert!(!has_collision(&hotkeys));
        hotkeys.marker = "F9".into();
        assert!(has_collision(&hotkeys), "the marker on Start/Stop's key");
        hotkeys.marker = "F6".into();
        assert!(!has_collision(&hotkeys));
        hotkeys.pause = String::new();
        hotkeys.marker = String::new();
        assert!(!has_collision(&hotkeys), "two keys not set");
    }

    #[test]
    fn only_the_marker_key_can_be_left_unset() {
        assert!(HotkeySlot::Marker.can_clear());
        assert!(!HotkeySlot::StartStop.can_clear());
        assert!(!HotkeySlot::SaveHighlight.can_clear());
    }

    /// Choosing a key for Pause with Start/Stop on F9 and pressing F9 used
    /// to start a recording: the hook stayed on and took the key.
    #[test]
    fn the_hook_is_off_exactly_while_a_hotkey_is_being_chosen() {
        assert_eq!(hook_change(true, true), Some(HookChange::Off));
        assert_eq!(hook_change(false, true), None);
        assert_eq!(hook_change(false, false), Some(HookChange::On));
        assert_eq!(hook_change(true, false), None);
    }

    #[test]
    fn egui_key_to_hotkey_string_covers_common_keys() {
        assert_eq!(egui_key_to_hotkey_string(egui::Key::F9), Some("F9"));
        assert_eq!(egui_key_to_hotkey_string(egui::Key::A), Some("A"));
        assert_eq!(egui_key_to_hotkey_string(egui::Key::Num0), Some("0"));
        assert_eq!(egui_key_to_hotkey_string(egui::Key::Space), Some("SPACE"));
        assert_eq!(egui_key_to_hotkey_string(egui::Key::ArrowUp), Some("UP"));
    }

    #[test]
    fn egui_key_to_hotkey_string_excludes_escape() {
        // Escape is reserved as the capture flow's own cancel gesture.
        assert_eq!(egui_key_to_hotkey_string(egui::Key::Escape), None);
    }

    #[test]
    fn every_mapped_hotkey_string_round_trips_through_parse_hotkey() {
        // Every string this mapping can produce must actually be recognized by
        // hotkeys::parse_hotkey, or a captured key would silently fail to bind.
        let keys = [
            egui::Key::F1,
            egui::Key::F13,
            egui::Key::F24,
            egui::Key::A,
            egui::Key::Z,
            egui::Key::Num0,
            egui::Key::Num9,
            egui::Key::Space,
            egui::Key::Tab,
            egui::Key::Enter,
            egui::Key::Backspace,
            egui::Key::Delete,
            egui::Key::Insert,
            egui::Key::Home,
            egui::Key::End,
            egui::Key::PageUp,
            egui::Key::PageDown,
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
        ];
        for key in keys {
            let name = egui_key_to_hotkey_string(key)
                .unwrap_or_else(|| panic!("{key:?} should map to a hotkey string"));
            assert!(
                crate::hotkeys::parse_hotkey(name).is_some(),
                "hotkeys::parse_hotkey doesn't recognize \"{name}\" (produced from {key:?})"
            );
            // And with modifiers prefixed, matching what the real capture flow builds.
            let with_mods = format!("CTRL+ALT+SHIFT+{name}");
            assert!(
                crate::hotkeys::parse_hotkey(&with_mods).is_some(),
                "hotkeys::parse_hotkey doesn't recognize \"{with_mods}\""
            );
        }
    }

    #[test]
    fn hotkey_combo_orders_modifiers_ctrl_alt_shift() {
        let all = egui::Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            hotkey_combo(egui::Key::F9, all).as_deref(),
            Some("CTRL+ALT+SHIFT+F9")
        );
        let shift_only = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            hotkey_combo(egui::Key::F9, shift_only).as_deref(),
            Some("SHIFT+F9")
        );
        assert_eq!(
            hotkey_combo(egui::Key::F9, egui::Modifiers::default()).as_deref(),
            Some("F9")
        );
    }

    #[test]
    fn hotkey_combo_is_none_for_an_unmapped_key() {
        assert_eq!(
            hotkey_combo(egui::Key::Escape, egui::Modifiers::default()),
            None
        );
    }
}
