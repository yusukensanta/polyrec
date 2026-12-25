use super::App;
use super::state::{Escape, Popup, SelfUpdateState, escape_target};
use super::theme::{POPUP_WIDTH, SPACE_NORMAL, SPACE_TIGHT, TEXT_BODY, pal, text_px};
use super::util::{open_url, take_if_finished};
use super::widgets::{
    accent_button, caption, choice_row, popup_window, primary_button, section_header,
};
use crate::capture::frame_rate::{FPS_PRESETS, effective_fps, fps_fits_display};
use crate::config::{BitrateKind, Codec, EncoderMode, ResolutionKind};
use crate::i18n::Strings;
use crate::session::FpsSupport;
use eframe::egui;

impl App {
    /// Quality popup: codec, encoder, resolution, fps and bitrate. Fps comes
    /// after the first three because which presets are available depends on
    /// them.
    fn render_encode_settings(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        section_header(ui, s.codec_header);
        choice_row(ui, |ui| {
            ui.selectable_value(&mut self.config.encode.codec, Codec::H264, "H264");
            ui.selectable_value(&mut self.config.encode.codec, Codec::H265, "H265");
        });

        section_header(ui, s.encoder_mode_header);
        choice_row(ui, |ui| {
            ui.selectable_value(
                &mut self.config.encode.encoder_mode,
                EncoderMode::Hardware,
                s.encoder_mode_hardware,
            )
            .on_hover_text(s.encoder_mode_hardware_tooltip);
            ui.selectable_value(
                &mut self.config.encode.encoder_mode,
                EncoderMode::Software,
                s.encoder_mode_software,
            )
            .on_hover_text(s.encoder_mode_software_tooltip);
        });
        // Experimental, and only with the hardware encoder -- see
        // `EncodeConfig::gpu_frames`.
        let gpu_frames = ui
            .add_enabled(
                self.config.encode.encoder_mode == EncoderMode::Hardware,
                egui::Checkbox::new(&mut self.config.encode.gpu_frames, s.gpu_frames_label),
            )
            .on_hover_text(s.gpu_frames_tooltip)
            .on_disabled_hover_text(s.gpu_frames_needs_hardware);
        if gpu_frames.changed() && self.config.encode.gpu_frames {
            crate::encode::gpu::GpuFrames::warm_up();
        }
        ui.checkbox(&mut self.config.record_cursor, s.record_cursor_label)
            .on_hover_text(s.record_cursor_tooltip);

        section_header(ui, s.resolution_header);
        choice_row(ui, |ui| {
            ui.selectable_value(
                &mut self.config.encode.resolution_mode,
                ResolutionKind::Native,
                s.resolution_native,
            );
            ui.selectable_value(
                &mut self.config.encode.resolution_mode,
                ResolutionKind::Display,
                s.resolution_display,
            );
            ui.selectable_value(
                &mut self.config.encode.resolution_mode,
                ResolutionKind::Custom,
                s.resolution_custom,
            );
        });
        if self.config.encode.resolution_mode == ResolutionKind::Custom {
            ui.horizontal(|ui| {
                ui.label(s.width_label);
                ui.add(egui::DragValue::new(&mut self.config.encode.custom_width).range(2..=7680));
                ui.label(s.height_label);
                ui.add(egui::DragValue::new(&mut self.config.encode.custom_height).range(2..=4320));
            });
        }

        section_header(ui, s.fps_header);
        self.render_fps_presets(ui, s);

        section_header(ui, s.bitrate_header);
        choice_row(ui, |ui| {
            ui.selectable_value(
                &mut self.config.encode.bitrate_mode,
                BitrateKind::Auto,
                s.bitrate_auto,
            );
            ui.selectable_value(
                &mut self.config.encode.bitrate_mode,
                BitrateKind::Manual,
                s.bitrate_manual,
            );
        });
        if self.config.encode.bitrate_mode == BitrateKind::Manual {
            ui.horizontal(|ui| {
                ui.label(s.mbps_label);
                ui.add(
                    egui::DragValue::new(&mut self.config.encode.manual_bitrate_mbps)
                        .range(1..=100),
                );
            });
        }
    }

    /// Quality popup: the Highlight section.
    fn render_highlight_settings(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        ui.add_space(SPACE_TIGHT);
        section_header(ui, s.highlight_header);
        ui.checkbox(
            &mut self.config.highlight.enabled,
            s.highlight_enabled_label,
        )
        .on_hover_text(s.tooltip_highlight_enabled);
        if self.config.highlight.enabled {
            ui.horizontal(|ui| {
                ui.label(s.highlight_buffer_seconds_label);
                ui.add(
                    egui::DragValue::new(&mut self.config.highlight.buffer_seconds).range(
                        crate::config::HIGHLIGHT_BUFFER_SECONDS_MIN
                            ..=crate::config::HIGHLIGHT_BUFFER_SECONDS_MAX,
                    ),
                );
            });
        }
    }

    /// The fps presets, limited to what the selected source can really be
    /// recorded at with the codec, encoder and resolution chosen above (see
    /// `FpsSupportProbe`). A preset its display can't refresh at, or the
    /// encoder rejects at that size, is disabled with the reason on hover.
    /// A setting that stops fitting (e.g. 240 after switching to H264) stays
    /// selected, greyed out, with a caption saying what will be recorded
    /// instead -- recording start steps down the same way.
    fn render_fps_presets(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        let support = self.fps_support.result().cloned();
        let codec = self.config.encode.codec;
        choice_row(ui, |ui| {
            for fps in FPS_PRESETS {
                let blocked = support
                    .as_ref()
                    .and_then(|support| fps_preset_blocked(support, fps, codec, s));
                let response = ui
                    .add_enabled_ui(blocked.is_none(), |ui| {
                        ui.selectable_value(&mut self.config.encode.fps, fps, fps.to_string())
                    })
                    .inner;
                if let Some(reason) = blocked {
                    response.on_disabled_hover_text(reason);
                }
            }
        });
        let Some(support) = support else {
            return;
        };
        if let Some(hz) = support.display_hz {
            ui.label(caption(
                s.fps_display_caption_template
                    .replace("{hz}", &hz.to_string()),
                pal().text_muted,
            ));
        }
        let recorded = support.recorded_fps(self.config.encode.fps());
        if recorded != self.config.encode.fps() {
            ui.label(caption(
                s.fps_recorded_template
                    .replace("{fps}", &recorded.to_string()),
                pal().warn,
            ));
        }
    }

    pub(super) fn render_quality_popup(&mut self, ctx: &egui::Context, s: &'static Strings) {
        if self.popup != Popup::Quality {
            return;
        }
        let mut close = false;
        let encode = self.encode_settings();
        let source = self.selected_source.and_then(|i| self.sources.get(i));
        self.fps_support.update(ctx, source, &encode);
        popup_window(ctx, s.quality_title)
            // Explicit width instead of relying on auto-sizing -- an
            // unconstrained floating Window's content area is effectively as
            // wide as the whole app window, and section_header's separator
            // (which fills "available width") would stretch the Grid/Window
            // out to match it otherwise. min/max pinned to the same value so
            // the Window can never grow or shrink away from it either.
            .default_width(POPUP_WIDTH)
            .min_width(POPUP_WIDTH)
            .max_width(POPUP_WIDTH)
            .show(ctx, |ui| {
                // Caps the popup's height below a typical app window's, so a
                // short window (or more settings added later) scrolls instead
                // of forcing the popup taller than its parent. 520 (not the
                // original 400) -- found via a live check that 400 already
                // clipped the default (no Custom resolution, no Manual
                // bitrate) content, hiding the Auto/Manual bitrate choice and
                // the entire Highlight section with no visible scrollbar cue
                // to suggest more was there.
                egui::ScrollArea::vertical()
                    .max_height(520.0)
                    .show(ui, |ui| {
                        self.render_encode_settings(ui, s);

                        self.render_highlight_settings(ui, s);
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

    /// Esc, once, for the pop-up on top -- see `escape_target`.
    pub(super) fn handle_escape(&mut self, ctx: &egui::Context, s: &'static Strings) {
        if !ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            return;
        }
        match escape_target(
            self.error_message.is_some(),
            &self.self_update.state,
            self.recording_hotkey.is_some(),
            self.popup,
        ) {
            Escape::Nothing => {}
            Escape::CloseError => self.error_message = None,
            Escape::DismissUpdate => self.self_update.state = SelfUpdateState::Idle,
            Escape::CancelHotkeyCapture => self.recording_hotkey = None,
            Escape::ClosePopup => self.close_popup(s),
        }
    }

    /// Opens the settings pop-up `popup`, closing the one open, if any, as
    /// its Close would.
    pub(super) fn open_popup(&mut self, popup: Popup, s: &'static Strings) {
        self.close_popup(s);
        self.popup = popup;
    }

    /// The open settings pop-up's Close: Quality saves what was changed in
    /// it, and Hotkeys stops waiting for a key.
    pub(super) fn close_popup(&mut self, s: &'static Strings) {
        match std::mem::take(&mut self.popup) {
            Popup::Quality => self.save_config_or_report(s),
            Popup::Hotkeys => {
                self.recording_hotkey = None;
                self.hotkey_capture_warning = None;
            }
            Popup::Audio | Popup::AutoDelete | Popup::None => {}
        }
    }

    pub(super) fn render_error_banner(&mut self, ctx: &egui::Context, s: &'static Strings) {
        let Some(msg) = self.error_message.clone() else {
            return;
        };
        let mut close = false;
        popup_window(ctx, s.error_title).show(ctx, |ui| {
            ui.label(
                egui::RichText::new(&msg)
                    .size(text_px(TEXT_BODY))
                    .color(pal().danger),
            );
            ui.add_space(SPACE_NORMAL);
            if ui.add(accent_button(s.close_button, pal().link)).clicked() {
                close = true;
            }
        });
        if close {
            self.error_message = None;
        }
    }

    pub(super) fn render_self_update_popup(&mut self, ctx: &egui::Context, s: &'static Strings) {
        // Both this and the error modal are CENTER_CENTER-anchored windows --
        // showing both at once would draw them stacked on top of each other,
        // so this waits until an error is dismissed. Notices don't block
        // it: they show in the Status panel's strip alongside this popup.
        if self.error_message.is_some() {
            return;
        }
        match &self.self_update.state {
            SelfUpdateState::Idle => {}
            SelfUpdateState::Confirming(update) => {
                let update = update.clone();
                enum Choice {
                    Now,
                    NotNow,
                }
                let mut action = None;
                popup_window(ctx, s.update_confirm_title).show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}{}{}",
                            s.update_confirm_prefix, update.version, s.update_confirm_suffix
                        ))
                        .size(text_px(TEXT_BODY))
                        .color(pal().text_primary),
                    );
                    ui.add_space(SPACE_TIGHT);
                    ui.label(caption(s.update_confirm_uac_note, pal().text_muted));
                    ui.add_space(SPACE_NORMAL);
                    ui.horizontal(|ui| {
                        if ui.add(primary_button(s.update_now_button)).clicked() {
                            action = Some(Choice::Now);
                        }
                        if ui
                            .add(accent_button(s.update_not_now_button, pal().link))
                            .clicked()
                        {
                            action = Some(Choice::NotNow);
                        }
                    });
                    if ui.link(s.update_view_release_notes).clicked() {
                        open_url(&update.url);
                    }
                });
                match action {
                    // A recording may have started (the hotkey) or stopped
                    // (now being saved) since the button was clicked.
                    Some(Choice::Now) if self.has_footage_to_lose() => {
                        self.notices.push(s.update_blocked_while_recording);
                        self.self_update.state = SelfUpdateState::Idle;
                    }
                    Some(Choice::Now) => {
                        let version = update.version;
                        self.self_update.handle = Some(tokio::spawn(
                            crate::self_update::perform_self_update(version),
                        ));
                        self.self_update.state = SelfUpdateState::Working;
                    }
                    Some(Choice::NotNow) => self.self_update.state = SelfUpdateState::Idle,
                    None => {}
                }
            }
            SelfUpdateState::Working => {
                popup_window(ctx, s.update_confirm_title).show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(s.update_working_message)
                            .size(text_px(TEXT_BODY))
                            .color(pal().text_primary),
                    );
                });
            }
            SelfUpdateState::Failed(msg) => {
                let msg = msg.clone();
                let mut close = false;
                popup_window(ctx, s.update_confirm_title).show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(format!("{}{msg}", s.update_failed_prefix))
                            .size(text_px(TEXT_BODY))
                            .color(pal().danger),
                    );
                    ui.add_space(SPACE_NORMAL);
                    if ui.add(accent_button(s.close_button, pal().link)).clicked() {
                        close = true;
                    }
                });
                if close {
                    self.self_update.state = SelfUpdateState::Idle;
                }
            }
        }
    }

    /// Polls the self-update background task -- on success the exe has
    /// already been swapped-and-relaunched (portable) or the installer has
    /// already been launched (installed); our only remaining job is to close
    /// our own window so the old process actually exits (portable's file
    /// swap already happened, but the new process is running alongside us
    /// until we do; the installed path also wants this process's file lock
    /// on polyrec.exe released as soon as possible for the installer).
    pub(super) fn poll_self_update_result(&mut self, ctx: &egui::Context) {
        let Some(handle) = take_if_finished(&mut self.self_update.handle) else {
            return;
        };
        match tokio::runtime::Handle::current().block_on(handle) {
            Ok(Ok(())) => self.quit(ctx),
            Ok(Err(e)) => self.self_update.state = SelfUpdateState::Failed(e.to_string()),
            Err(e) => self.self_update.state = SelfUpdateState::Failed(e.to_string()),
        }
    }
}

/// Why `fps` can't be picked for the probed source, or `None` if it can.
fn fps_preset_blocked(support: &FpsSupport, fps: u32, codec: Codec, s: &Strings) -> Option<String> {
    if !fps_fits_display(fps, support.display_hz) {
        let hz = support.display_hz?.to_string();
        let recorded = effective_fps(fps, support.display_hz).to_string();
        return Some(
            s.fps_above_display_template
                .replace("{hz}", &hz)
                .replace("{fps}", &recorded),
        );
    }
    let (width, height) = support.output;
    (!support.encoder_accepts(fps)).then(|| {
        s.fps_encoder_limit_template
            .replace("{codec}", &format!("{codec:?}"))
            .replace("{fps}", &fps.to_string())
            .replace("{w}", &width.to_string())
            .replace("{h}", &height.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{EN, JA};

    #[test]
    fn a_preset_above_the_display_says_which_rate_it_records_at() {
        let support = FpsSupport::new(Some(165), (2560, 1440), vec![120, 144, 240]);
        let slow = FpsSupport::new(Some(50), (2560, 1440), vec![]);
        for s in [&EN, &JA] {
            let reason = fps_preset_blocked(&support, 240, Codec::H265, s).unwrap();
            assert!(reason.contains("165 Hz"), "{reason}");
            assert!(reason.contains("144 fps"), "{reason}");
            assert!(!reason.contains("165 fps"), "{reason}");
            let reason = fps_preset_blocked(&slow, 60, Codec::H265, s).unwrap();
            assert!(reason.contains("50 Hz"), "{reason}");
            assert!(reason.contains("50 fps"), "{reason}");
            assert!(
                !reason.contains("of these") && !reason.contains("この中で"),
                "50 isn't a preset: {reason}"
            );
        }
    }
}
