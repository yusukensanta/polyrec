use super::App;
use super::actions::{TrackKind, TrackLabel};
use super::icons::{Icon, add_named, icon_button};
use super::state::{ExportState, HighlightSaveState, Popup, RecordingStatusCache};
use super::theme::{
    CORNER_CONTROL, ROUNDING_PRIMARY_BTN, SPACE_GROUP, SPACE_NORMAL, SPACE_SECTION, SPACE_TIGHT,
    TEXT_BODY, TEXT_BUTTON, TEXT_CAPTION, TEXT_DISPLAY, motion, pal, text_px,
};
use super::util::{OutputDirProblem, open_directory, open_folder, output_dir_problem};
use super::widgets::{
    RowIcon, accent_button, caption, centered_action_row, format_bytes, icon_slot, primary_button,
    section_header,
};
use crate::encode::remux::{ExportProgress, export_grouped_with, is_same_file};
use crate::error::AppError;
use crate::i18n::Strings;
use crate::types::{AudioLevel, SessionState};
use eframe::egui;
use rfd::FileDialog;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc;

impl App {
    /// How many audio tracks the running recording has, for the status row
    /// and the overlay HUD. This is the recording's own count, fixed at
    /// start. The live checkboxes can change mid-recording, and an app source
    /// records one track per running process (none while it's idle), not one
    /// per checkbox.
    pub(super) fn recording_track_count(&self) -> usize {
        self.last_recording.audio_labels.len()
    }

    /// Why REC (and the tray's Start item) can't start a recording right
    /// now, if it can't -- see `why_rec_is_blocked`.
    pub(super) fn rec_blocked_reason(&self, s: &'static Strings) -> Option<&'static str> {
        why_rec_is_blocked(
            self.updating(),
            self.finalizing.handle.is_some(),
            self.selected_source.is_some(),
            self.output_dir_problem,
            s,
        )
    }

    /// The dismissible notice strip at the top of the Status panel -- see
    /// `notices`. The text wraps beside a ✕ that clears it.
    fn render_notice(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        let Some(text) = self.notices.text() else {
            return;
        };
        let mut dismissed = false;
        egui::Frame::NONE
            .fill(pal().warn_bg)
            .stroke(egui::Stroke::new(1.0, pal().warn))
            .corner_radius(CORNER_CONTROL)
            .inner_margin(SPACE_GROUP)
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    // The button and the gap before it: less, and a text that
                    // wraps pushes the whole panel off the window's edge.
                    let dismiss_width = ui.spacing().interact_size.x + ui.spacing().item_spacing.x;
                    ui.allocate_ui(
                        egui::vec2(ui.available_width() - dismiss_width, 0.0),
                        |ui| {
                            ui.add(
                                egui::Label::new(caption(text.as_str(), pal().text_primary)).wrap(),
                            );
                        },
                    );
                    dismissed = add_named(
                        ui,
                        true,
                        egui::Button::new(Icon::Close.rich(text_px(TEXT_CAPTION))).small(),
                        s.close_button,
                    )
                    .on_hover_text(s.close_button)
                    .clicked();
                });
            });
        if dismissed {
            self.notices.clear();
        }
        ui.add_space(SPACE_NORMAL);
    }

    /// One live level meter per audio track of the running recording, each
    /// labelled with its source, so a silent mic or a muted app shows up
    /// while there's still time to fix it rather than in the finished file.
    /// While paused nothing is captured, so the meters fall to empty.
    fn render_audio_meters(&mut self, ui: &mut egui::Ui, is_paused: bool) {
        let peaks: Vec<f32> = self
            .session
            .active()
            .map(|a| a.audio_levels().iter().map(AudioLevel::take_peak).collect())
            .unwrap_or_default();
        if peaks.is_empty() {
            return;
        }
        self.meter_levels.resize(peaks.len(), 0.0);
        ui.add_space(SPACE_TIGHT);
        // Time since the last frame: about 33 ms while the dashboard has
        // focus, up to a second while a game does (see `request_repaints`).
        let dt = ui.input(|i| i.unstable_dt);
        for (i, peak) in peaks.into_iter().enumerate() {
            let fill = if is_paused { 0.0 } else { meter_fill(peak) };
            self.meter_levels[i] = meter_decay(self.meter_levels[i], fill, dt);
        }
        let labels = &self.last_recording.audio_labels;
        let meter_levels = &self.meter_levels;
        ui.scope(|ui| {
            // Compact rows: the theme's 32 px minimum control height would
            // make each meter line as tall as a button.
            ui.spacing_mut().interact_size.y = 16.0;
            ui.spacing_mut().item_spacing.y = 2.0;
            for (i, &fill) in meter_levels.iter().enumerate() {
                let (icon, name) = match labels.get(i) {
                    Some(label) => (label.icon(), label.name.clone()),
                    None => (None, format!("#{}", i + 1)),
                };
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(90.0, 6.0), egui::Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(rect, 2.0, pal().bg_faint);
                    let mut lit = rect;
                    lit.set_width(rect.width() * fill);
                    painter.rect_filled(lit, 2.0, meter_color(fill));
                    icon_slot(ui, icon.map_or(RowIcon::None, RowIcon::Icon));
                    ui.label(caption(name, pal().text_muted));
                });
            }
        });
    }

    /// Makes `dir` the output folder: re-checks whether recordings can be
    /// saved there (`output_dir_problem`) and saves the config.
    fn set_output_dir(&mut self, dir: PathBuf, s: &'static Strings) {
        self.output_dir_problem = output_dir_problem(&dir);
        if dir != self.config.output_dir {
            self.auto_delete_folder_changed(s);
        }
        self.config.output_dir = dir;
        self.refresh_recent();
        self.save_config_or_report(s);
    }

    pub(super) fn render_center_panel(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        let is_recording = self.session.is_recording();
        let frames = self.frame_count.load(Ordering::Relaxed);

        egui::CentralPanel::default().show(ui, |ui| {
            // Cap content width instead of letting it stretch to fill however
            // wide the window happens to be resized -- actual content here
            // (status text, the two settings buttons, the output-dir row) has
            // a natural width well under this; without the cap, widening the
            // window just reopens empty right-side space rather than the
            // window becoming more useful. No wider than there's room for:
            // `set_max_width` sets the width outright, and 440 in a
            // narrower window ran the content off its edge.
            let space = ui.available_width();
            let width = space.min(440.0);
            ui.set_max_width(width);
            let key = (
                self.config.lang(),
                (ui.ctx().global_style().text_styles[&egui::TextStyle::Body].size
                    * ui.ctx().pixels_per_point()
                    * 100.0) as u32,
            );
            self.min_width
                .centre(key, ui.ctx().content_rect().width(), space);
            // The REC row gets its own bottom panel, so it keeps its space
            // however tall the content above gets (e.g. a finished
            // recording's export controls); that content scrolls instead.
            // Laid out in the same ui, the two used to overlap.
            // The line marks where the content above scrolls under the
            // row, so a cut-off box reads as "more below" rather than a
            // glitch.
            egui::Panel::bottom("action_row")
                .resizable(false)
                .show_separator_line(true)
                .frame(egui::Frame::NONE)
                .show(ui, |ui| self.render_action_row(ui, s, is_recording));
            let content = egui::ScrollArea::vertical().show(ui, |ui| {
                self.render_notice(ui, s);
                section_header(ui, s.status_header);

                self.render_status(ui, s, is_recording, frames);

                ui.add_space(SPACE_SECTION);
                section_header(ui, s.output_header);

                self.render_output_settings(ui, s);
                self.render_status_box(ui, s);
                self.render_recent(ui, s);
            });
            // A row that can't shrink makes the content wider than it was
            // laid out: the window is kept wide enough for it.
            self.min_width.centre_content(
                width,
                content.inner_rect.width(),
                content.content_size.x,
            );
        });
    }

    /// The Status section's body: live timer/stats while recording or
    /// paused, "saving" while finalizing, export controls once a
    /// recording finished, otherwise the select-a-source prompt.
    fn render_status(
        &mut self,
        ui: &mut egui::Ui,
        s: &'static Strings,
        is_recording: bool,
        frames: u64,
    ) {
        let is_paused = self.session.is_paused();
        if is_recording || is_paused {
            let elapsed = self
                .session
                .active()
                .map(|a| a.elapsed())
                .unwrap_or_default();
            let secs = elapsed.as_secs();

            // Pulsing dot — alpha oscillates 56%–100% (never fully off)
            let t = ui.ctx().input(|i| i.time) as f32;
            // Steady with Windows' animation effects off.
            let alpha = if motion() {
                ((t * 1.8_f32).sin() * 0.22 + 0.78).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let dot_col = egui::Color32::from_rgba_unmultiplied(
                pal().danger.r(),
                pal().danger.g(),
                pal().danger.b(),
                (alpha * 255.0) as u8,
            );
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 5.0, dot_col);
                let state_label = if is_paused {
                    s.state_paused
                } else {
                    s.state_recording
                };
                // Named tokens, not ad-hoc hex — also fixes RECORDING's label color,
                // which previously computed to 4.18:1 contrast on pal().bg_base (fails
                // WCAG AA's 4.5:1 minimum for normal text). pal().danger is 5.54:1.
                let state_color = if is_paused {
                    pal().accent_text
                } else {
                    pal().danger
                };
                ui.label(caption(state_label, state_color).strong());
            });

            ui.add_space(SPACE_NORMAL);

            // Large monospace timer
            ui.label(
                egui::RichText::new(format!(
                    "{:02}:{:02}:{:02}",
                    secs / 3600,
                    (secs % 3600) / 60,
                    secs % 60,
                ))
                .font(egui::FontId::monospace(text_px(TEXT_DISPLAY)))
                .color(pal().text_primary),
            );

            ui.add_space(SPACE_TIGHT);

            // Recomputed only on a new elapsed second, not every frame --
            // see `RecordingStatusCache`.
            if let Some(active) = self.session.active()
                && self.recording_status.as_ref().map(|c| c.secs) != Some(secs)
            {
                // A custom-prefix name lists the output folder for its
                // number: once a recording, not every second on the
                // dashboard's thread (a big or network folder hitched it).
                // A process name only formats the time.
                let name = match (&active.naming, &self.recording_status) {
                    (crate::recording_naming::RecordingNaming::CustomPrefix(_), Some(cache)) => {
                        cache.name.clone()
                    }
                    _ => format!(
                        "{}.mp4",
                        crate::recording_naming::resolve_finished_recording_stem(
                            &active.naming,
                            &active.app_name,
                            &active.output_dir,
                        )
                    ),
                };
                self.recording_status = Some(RecordingStatusCache {
                    secs,
                    name,
                    // Read off the dashboard's thread -- see `FreeSpaceCache`.
                    file_bytes: self.free_space.file_bytes_of(&active.output_path),
                });
            }

            // Stats row: tracks · the video's fps · size so far; how many
            // of its frames were new pictures on hover.
            let fps = self
                .session
                .active()
                .map_or(self.config.encode.fps(), |active| active.fps.get());
            let bytes = self.recording_status.as_ref().and_then(|c| c.file_bytes);
            ui.label(caption(
                stats_row(s, self.recording_track_count(), fps, bytes),
                pal().text_muted,
            ))
            .on_hover_text(stats_tooltip(s, frames, elapsed, fps));

            ui.add_space(SPACE_TIGHT);
            ui.label(caption(
                self.recording_status
                    .as_ref()
                    .map_or("recording.mp4", |c| c.name.as_str()),
                pal().text_muted,
            ));

            self.render_audio_meters(ui, is_paused);
        } else if self.finalizing.handle.is_some() {
            ui.add_space(SPACE_NORMAL);
            ui.label(
                egui::RichText::new(s.saving_recording)
                    .size(text_px(TEXT_BODY))
                    .color(pal().text_muted),
            );
        } else if let Some(path) = self.last_recording.saved.clone() {
            self.render_export_controls(ui, s, &path);
        } else {
            ui.add_space(SPACE_NORMAL);
            ui.label(
                egui::RichText::new(s.select_source_prompt)
                    .size(text_px(TEXT_BODY))
                    .color(pal().text_muted),
            );
        }
    }

    /// The Output section: Quality/Hotkeys/Audio buttons, audio selection
    /// summary, output folder, and recording-name options.
    fn render_output_settings(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        ui.horizontal(|ui| {
            let body = text_px(TEXT_BODY);
            if add_named(
                ui,
                true,
                icon_button(Icon::Settings, s.quality_button, pal().link, body),
                s.quality_button,
            )
            .on_hover_text(s.quality_tooltip)
            .clicked()
            {
                self.open_popup(Popup::Quality, s);
            }
            if add_named(
                ui,
                true,
                icon_button(Icon::Keyboard, s.hotkeys_button, pal().link, body),
                s.hotkeys_button,
            )
            .on_hover_text(s.hotkeys_tooltip)
            .clicked()
            {
                self.open_popup(Popup::Hotkeys, s);
            }
            if add_named(
                ui,
                true,
                icon_button(Icon::Speaker, s.audio_button, pal().link, body),
                s.audio_button,
            )
            .on_hover_text(s.audio_tooltip)
            .clicked()
            {
                self.open_popup(Popup::Audio, s);
            }
        });
        // Current audio selection at a glance, since it now lives behind
        // the Audio button rather than always-visible in the source
        // panel -- without this, checking what's selected would mean
        // opening the popup every time.
        let audio_selected_count =
            self.selected_audio.iter().filter(|&&b| b).count() + self.app_audio_sources.len();
        ui.label(caption(
            if audio_selected_count == 0 {
                s.no_audio_selected.to_string()
            } else {
                format!("{audio_selected_count} {}", s.audio_sources_word)
            },
            pal().text_muted,
        ));
        ui.add_space(SPACE_NORMAL);

        let row = folder_row(
            ui,
            &mut self.output_dir_input,
            self.output_dir_problem.is_none(),
            s,
        );
        // Opens the `polyrec` subfolder recordings actually land in once
        // there is one, otherwise the chosen folder itself.
        if row.open.on_hover_text(s.open_output_dir_tooltip).clicked() {
            let recordings = self.config.output_dir.join("polyrec");
            open_directory(if recordings.is_dir() {
                &recordings
            } else {
                &self.config.output_dir
            });
        }
        if row.browse.clicked()
            && let Some(path) = FileDialog::new()
                .set_directory(&self.config.output_dir)
                .pick_folder()
        {
            self.output_dir_input = path.to_string_lossy().into_owned();
            self.set_output_dir(path, s);
        }
        if row.field.lost_focus()
            && let Some(dir) = typed_output_dir(&self.output_dir_input, &self.config.output_dir)
        {
            self.output_dir_input = dir.to_string_lossy().into_owned();
            self.set_output_dir(dir, s);
        }
        if let Some(problem) = self.output_dir_problem {
            ui.label(caption(output_dir_problem_text(problem, s), pal().warn));
        }
        ui.add_space(SPACE_TIGHT);
        self.render_auto_delete_button(ui, s);

        ui.add_space(SPACE_NORMAL);
        let checkbox_response = ui
            .checkbox(
                &mut self.config.use_process_name_for_recording,
                s.use_process_name_label,
            )
            .on_hover_text(s.use_process_name_tooltip);
        if checkbox_response.changed() {
            self.save_config_or_report(s);
        }
        if !self.config.use_process_name_for_recording {
            ui.horizontal(|ui| {
                // Under the checkbox's label.
                ui.add_space(ui.spacing().icon_width + ui.spacing().icon_spacing);
                let tf = ui.add(
                    egui::TextEdit::singleline(&mut self.config.custom_recording_prefix)
                        .hint_text(s.custom_recording_prefix_placeholder),
                );
                if tf.lost_focus() {
                    self.save_config_or_report(s);
                }
            });
        }
    }

    /// The framed status box (free space, Highlight buffering, Highlight
    /// save result), shown only when it has something to say.
    fn render_status_box(&self, ui: &mut egui::Ui, s: &'static Strings) {
        let show_free_space = self.free_space.bytes.is_some();
        let show_highlight_active = self.session.is_highlighting();
        let show_highlight_save = !matches!(self.highlight_save.state, HighlightSaveState::Idle);
        // Grouped into one visually distinct region (rather than a flat
        // pile of same-size lines distinguished only by color) so it
        // reads as "the status area" separate from the output-dir
        // controls above it -- same treatment as source cards.
        if show_free_space || show_highlight_active || show_highlight_save {
            ui.add_space(SPACE_NORMAL);
            egui::Frame::NONE
                .fill(pal().bg_faint)
                .stroke(egui::Stroke::new(1.0, pal().border))
                .corner_radius(CORNER_CONTROL)
                .inner_margin(SPACE_GROUP)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let mut first = true;

                    if let Some(free) = self.free_space.bytes {
                        // Same threshold the recording loop itself refuses
                        // to start/continue below (disk_space::MIN_FREE_BYTES)
                        // -- flagging it here too means the user sees it
                        // coming before pressing REC, not just as a
                        // refusal/mid-recording stop after the fact.
                        let mut low = free < crate::disk_space::MIN_FREE_BYTES;
                        let mut text = format!("{}{}", s.free_space_prefix, format_bytes(free));
                        // How long that lasts at the current quality -- so a
                        // nearly full drive shows before REC, not as a
                        // recording cut short.
                        if let Some((left, short)) = self.time_left_text(s) {
                            text.push_str("  ·  ");
                            text.push_str(&left);
                            low |= short;
                        }
                        if let Some(percent) = self.free_space.nearly_full {
                            text.push_str("  ·  ");
                            text.push_str(
                                &s.drive_used_template
                                    .replace("{percent}", &percent.to_string()),
                            );
                            low = true;
                        }
                        let color = if low { pal().warn } else { pal().text_muted };
                        ui.add(egui::Label::new(caption(text, color)).wrap());
                        first = false;
                    }

                    if show_highlight_active {
                        if !first {
                            ui.add_space(SPACE_TIGHT);
                        }
                        ui.label(caption(s.highlight_status_active, pal().text_primary));
                        first = false;
                    }

                    if !first && show_highlight_save {
                        ui.add_space(SPACE_TIGHT);
                    }
                    match &self.highlight_save.state {
                        HighlightSaveState::Idle => {}
                        HighlightSaveState::Saving => {
                            ui.label(caption(s.highlight_saving_label, pal().text_muted));
                        }
                        HighlightSaveState::Done(path) => {
                            ui.label(caption(
                                format!(
                                    "{}{}",
                                    s.highlight_saved_prefix,
                                    path.file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("highlight.mp4")
                                ),
                                pal().success,
                            ));
                        }
                        HighlightSaveState::Failed(msg) => {
                            ui.label(caption(
                                format!("{}{msg}", s.highlight_save_failed_prefix),
                                pal().danger,
                            ));
                        }
                    }
                });
        }
    }

    /// The bottom-anchored REC / STOP+pause / Resume row.
    fn render_action_row(&mut self, ui: &mut egui::Ui, s: &'static Strings, is_recording: bool) {
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            ui.add_space(SPACE_NORMAL);

            let is_paused = self.session.is_paused();

            // Recording/Paused already show their state via the pulsing
            // dot + colored label at the top of this panel -- showing it
            // again here too would just be the same fact twice. Idle has
            // no other indicator, so it's the only state this line adds.
            //
            // Always render this label -- even with empty text -- rather
            // than skipping it outside Idle. Skipping it changed the
            // action row's position in this Ui's widget order between
            // states, which shifted REC/STOP+pause/Resume up or down
            // relative to each other (and separately tripped egui's
            // "widget rect changed id between passes" warning, since the
            // row landing at a given screen rect had a different id from
            // one frame to the next).
            let state_line = if matches!(self.session.state(), SessionState::Idle) {
                format!("{}{}", s.state_prefix, s.session_state_idle)
            } else {
                String::new()
            };
            ui.label(caption(state_line, pal().text_muted));

            // The global hotkeys for what the buttons above do right now.
            // Always rendered (empty when nothing's bound), for the same
            // stable-layout reason as the state line.
            let hotkeys = &self.config.hotkeys;
            ui.label(caption(
                hotkey_hint(self.session.state(), &hotkeys.start_stop, &hotkeys.pause, s),
                pal().text_muted,
            ));

            let stop_btn = || {
                icon_button(
                    Icon::Stop,
                    s.stop_button,
                    pal().on_danger,
                    text_px(TEXT_BUTTON),
                )
                .fill(pal().danger_fill)
                .stroke(egui::Stroke::new(1.0, pal().danger_fill))
                .corner_radius(ROUNDING_PRIMARY_BTN)
                .min_size(egui::Vec2::new(STOP_WIDTH, 52.0))
            };
            if is_paused {
                // Stop stays reachable while paused, next to Resume -- it used
                // to take a Resume first, recording a moment more.
                let content_width = RESUME_WIDTH + ui.spacing().item_spacing.x + STOP_WIDTH;
                centered_action_row(ui, content_width, 52.0, |ui| {
                    let btn = icon_button(
                        Icon::Play,
                        s.resume_button,
                        pal().on_accent,
                        text_px(TEXT_BUTTON),
                    )
                    .fill(pal().accent)
                    .stroke(egui::Stroke::new(1.0, pal().accent))
                    .corner_radius(ROUNDING_PRIMARY_BTN)
                    .min_size(egui::Vec2::new(RESUME_WIDTH, 52.0));
                    if add_named(ui, true, btn, s.resume_button).clicked() {
                        self.handle_pause_button();
                    }
                    if add_named(ui, true, stop_btn(), s.stop_button).clicked() {
                        self.handle_rec_button();
                    }
                });
            } else if is_recording {
                let content_width = STOP_WIDTH + ui.spacing().item_spacing.x + 44.0;
                centered_action_row(ui, content_width, 52.0, |ui| {
                    if add_named(ui, true, stop_btn(), s.stop_button).clicked() {
                        self.handle_rec_button();
                    }

                    let pause_btn =
                        egui::Button::new(Icon::Pause.rich(text_px(TEXT_BUTTON)).color(pal().link))
                            .min_size(egui::Vec2::new(44.0, 52.0));
                    if add_named(ui, true, pause_btn, s.pause_tooltip)
                        .on_hover_text(s.pause_tooltip)
                        .clicked()
                    {
                        self.handle_pause_button();
                    }
                });
            } else {
                centered_action_row(ui, 130.0, 52.0, |ui| {
                    let blocked = self.rec_blocked_reason(s);
                    let rec = add_rec_button(ui, blocked.is_none(), s);
                    if let Some(reason) = blocked {
                        rec.on_disabled_hover_text(reason);
                    } else if rec.clicked() {
                        self.handle_rec_button();
                    }
                });
            }
        });
    }

    /// The export's track checkboxes (one per app/device label, see
    /// `group_tracks_by_label`) and the mix toggle. Returns the groups.
    fn render_export_track_checkboxes(
        &mut self,
        ui: &mut egui::Ui,
        s: &'static Strings,
    ) -> Vec<(TrackLabel, Vec<usize>)> {
        section_header(ui, s.audio_tracks_header);
        // Grouped by resolved label, not one checkbox per raw track -- a
        // multi-process app (e.g. Discord with more than one live audio
        // session at once) gets one checkbox covering all of its tracks
        // instead of one per underlying process, matching how nobody
        // thinks of "Discord" as multiple audio sources. Toggling a group
        // checkbox sets every track in that group together, so they can
        // never end up selected inconsistently.
        let resolved_labels: Vec<TrackLabel> = (0..self.export.track_selection.len())
            .map(|i| match self.last_recording.audio_labels.get(i) {
                Some(label) => label.clone(),
                None => TrackLabel {
                    kind: TrackKind::App,
                    name: format!("{} {}", s.track_label_fallback, i + 1),
                },
            })
            .collect();
        let track_groups = group_tracks_by_label(&resolved_labels);
        for (label, indices) in &track_groups {
            let mut checked = indices.iter().all(|&i| self.export.track_selection[i]);
            let changed = ui
                .horizontal(|ui| {
                    icon_slot(ui, label.icon().map_or(RowIcon::None, RowIcon::Icon));
                    ui.checkbox(&mut checked, label.name.as_str()).changed()
                })
                .inner;
            if changed {
                for &i in indices {
                    self.export.track_selection[i] = checked;
                }
            }
        }
        ui.checkbox(&mut self.export.mix_tracks, s.export_mix_tracks_label)
            .on_hover_text(s.export_mix_tracks_tooltip);
        track_groups
    }

    /// Export clicked: asks where to save, then runs the selected
    /// export (mix, or per-group passthrough/merge) on a worker thread.
    fn start_export(&mut self, path: &std::path::Path, track_groups: &[(TrackLabel, Vec<usize>)]) {
        let default_dir = default_export_dir(&self.config.output_dir);
        let _ = std::fs::create_dir_all(&default_dir);
        let default_name = default_export_file_name(
            &self.last_recording.app_name,
            crate::recording_naming::local_time(std::time::SystemTime::now()),
        );
        if let Some(dest) = rfd::FileDialog::new()
            .add_filter(self.config.lang().strings().mp4_file_type, &["mp4"])
            .set_directory(&default_dir)
            .set_file_name(&default_name)
            .save_file()
        {
            let src = path.to_path_buf();
            // Picked in the Save dialog, which asks only whether to replace
            // it. `export_grouped` refuses it too; this says why in the
            // user's language.
            if is_same_file(&src, &dest) {
                let s = self.config.lang().strings();
                self.export.state = ExportState::Failed(s.export_over_itself.to_owned());
                return;
            }
            if let Some(why) = export_space_problem(self.config.lang().strings(), &src, &dest) {
                self.export.state = ExportState::Failed(why);
                return;
            }
            // Global "Mix into one track" (if checked) still
            // mixes everything selected regardless of app
            // grouping -- selected_groups (same-app tracks
            // merged, everything else kept separate) is only
            // used when that's off.
            let indices: Vec<usize> = self
                .export
                .track_selection
                .iter()
                .enumerate()
                .filter(|&(_, &sel)| sel)
                .map(|(i, _)| i)
                .collect();
            let selected_groups: Vec<Vec<usize>> = track_groups
                .iter()
                .map(|(_, idxs)| {
                    idxs.iter()
                        .copied()
                        .filter(|&i| self.export.track_selection[i])
                        .collect::<Vec<usize>>()
                })
                .filter(|g: &Vec<usize>| !g.is_empty())
                .collect();
            // Mixing everything is one group of everything selected.
            let groups = if self.export.mix_tracks {
                vec![indices]
            } else {
                selected_groups
            };
            let progress = std::sync::Arc::new(ExportProgress::default());
            let (tx, rx) = mpsc::channel();
            let for_export = progress.clone();
            std::thread::spawn(move || {
                let result = match export_grouped_with(&src, &dest, &groups, &for_export) {
                    Ok(path) => Ok(Some(path)),
                    Err(AppError::Cancelled) => Ok(None),
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx.send(result);
            });
            self.export.result_rx = Some(rx);
            self.export.state = ExportState::Running(progress);
        }
    }

    pub(super) fn render_export_controls(
        &mut self,
        ui: &mut egui::Ui,
        s: &'static Strings,
        path: &std::path::Path,
    ) {
        ui.label(caption(s.recording_saved_label, pal().text_muted));
        ui.add_space(SPACE_TIGHT);
        ui.label(caption(path.to_string_lossy().as_ref(), pal().text_primary));
        ui.add_space(SPACE_NORMAL);

        // Fewer than 2 tracks means there's nothing a track-selection export
        // could meaningfully remove -- the raw recording already IS the most
        // that could be exported, so the export button/track list would just
        // be a confusing no-op. Still offer Open Folder either way.
        if self.export.available_tracks < 2 {
            if ui
                .add(accent_button(s.open_folder_button, pal().link))
                .on_hover_text(s.open_folder_tooltip)
                .clicked()
            {
                open_folder(path);
            }
            return;
        }

        let track_groups = self.render_export_track_checkboxes(ui, s);

        ui.add_space(SPACE_NORMAL);

        match export_status_and_actions(ui, s, &self.export.state, path) {
            ExportClick::Export => self.start_export(path, &track_groups),
            ExportClick::Cancel => {
                if let ExportState::Running(progress) = &self.export.state {
                    progress.cancel();
                }
            }
            ExportClick::OpenFolder(of) => open_folder(&of),
            ExportClick::Nothing => {}
        }
    }
}

/// What was clicked under an export's status (`export_status_and_actions`).
#[derive(Debug, PartialEq, Eq)]
enum ExportClick {
    Nothing,
    Export,
    /// Stop the running export.
    Cancel,
    /// Open the folder holding this file.
    OpenFolder(PathBuf),
}

/// How the last export went, if there's been one, then Export and Open
/// Folder -- for `recording`, or the export once it's done. Export used to
/// be there only before the first export: after one failed (picking the
/// recording itself says "Choose another name") or finished, there was no
/// trying again, or exporting other tracks, until the next recording.
fn export_status_and_actions(
    ui: &mut egui::Ui,
    s: &'static Strings,
    state: &ExportState,
    recording: &std::path::Path,
) -> ExportClick {
    let mut folder_of = recording;
    match state {
        ExportState::Running(progress) => {
            section_header(ui, s.exporting_header);
            match progress.fraction() {
                Some(done) => {
                    ui.add(
                        egui::ProgressBar::new(done)
                            .show_percentage()
                            .desired_width(ui.available_width().min(320.0)),
                    );
                }
                None => {
                    ui.label(caption(s.please_wait, pal().text_muted));
                }
            }
            ui.add_space(SPACE_TIGHT);
            let cancel = ui
                .add(accent_button(s.export_cancel_button, pal().link))
                .on_hover_text(s.export_cancel_tooltip)
                .clicked();
            return if cancel {
                ExportClick::Cancel
            } else {
                ExportClick::Nothing
            };
        }
        ExportState::Done(export_path) => {
            section_header(ui, s.export_complete_header);
            ui.label(caption(
                export_path.to_string_lossy().as_ref(),
                pal().text_primary,
            ));
            ui.add_space(SPACE_TIGHT);
            folder_of = export_path;
        }
        ExportState::Failed(msg) => {
            section_header(ui, s.export_failed_header);
            ui.label(caption(msg.as_str(), pal().danger));
            ui.add_space(SPACE_TIGHT);
        }
        ExportState::Idle => {}
    }
    let mut click = ExportClick::Nothing;
    ui.horizontal(|ui| {
        if ui
            .add(primary_button(s.export_button))
            .on_hover_text(s.export_tooltip)
            .clicked()
        {
            click = ExportClick::Export;
        }
        if ui
            .add(accent_button(s.open_folder_button, pal().link))
            .on_hover_text(s.open_folder_tooltip)
            .clicked()
        {
            click = ExportClick::OpenFolder(folder_of.to_path_buf());
        }
    });
    click
}

/// Why `dest`'s drive can't take an export of `src`, if it can't: an export
/// is at most about the recording's size (fewer tracks, or tracks mixed into
/// one, make it smaller), and it runs out partway through otherwise -- after
/// minutes, on a long recording. The drive must keep the margin recordings
/// keep (`disk_space::MIN_FREE_BYTES`) on top.
fn export_space_problem(s: &Strings, src: &Path, dest: &Path) -> Option<String> {
    let needed = std::fs::metadata(src).ok()?.len();
    let free = crate::disk_space::free_bytes(dest.parent()?).ok()?;
    space_shortfall(needed, free).then(|| {
        s.export_no_space_template
            .replace("{needed}", &super::widgets::format_bytes(needed))
            .replace("{free}", &super::widgets::format_bytes(free))
    })
}

/// Whether `free` bytes are too few for an export of `needed` bytes.
fn space_shortfall(needed: u64, free: u64) -> bool {
    free < needed.saturating_add(crate::disk_space::MIN_FREE_BYTES)
}

/// The folder typed into the output folder field, once it loses focus, if
/// it's a change from `current`. Explorer's "Copy as path" puts quotes
/// round the path, which used to be taken literally -- the "drive" `"E:`
/// then wasn't there -- and every Tab or click away from the field saved
/// the settings and re-read the folder, whether anything was typed or not.
fn typed_output_dir(typed: &str, current: &Path) -> Option<PathBuf> {
    let typed = typed.trim();
    let typed = typed
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(typed)
        .trim();
    let dir = PathBuf::from(typed);
    (!typed.is_empty() && dir != current).then_some(dir)
}

/// Why REC can't start a recording, if it can't: PolyRec is updating itself
/// (it closes when that's done, which would cut the recording off), the last
/// recording is still being saved, no source is selected, or the output
/// folder can't be used. REC used to do nothing at all when clicked without a source, and
/// only failed on start with an unusable output folder; now it says what's
/// missing instead. Starting while a save is running used to drop that
/// save's result, and with it any notice about it (see `Finalizing`).
fn why_rec_is_blocked(
    updating: bool,
    saving: bool,
    has_source: bool,
    output_dir_problem: Option<OutputDirProblem>,
    s: &'static Strings,
) -> Option<&'static str> {
    if updating {
        Some(s.rec_wait_for_update_tooltip)
    } else if saving {
        Some(s.rec_wait_for_save_tooltip)
    } else if !has_source {
        Some(s.rec_needs_source_tooltip)
    } else {
        output_dir_problem.map(|problem| output_dir_problem_text(problem, s))
    }
}

/// The message for an unusable output folder, shown under the folder and on
/// a disabled REC.
fn output_dir_problem_text(problem: OutputDirProblem, s: &Strings) -> &'static str {
    match problem {
        OutputDirProblem::Unavailable => s.output_dir_unavailable,
        OutputDirProblem::NotAFolder => s.output_dir_not_a_folder,
    }
}

/// The STOP and RESUME buttons' widths, as wide as they are with their icon
/// and English label, so the row they share is centered exactly
/// (`centered_action_row` is given the width up front).
const STOP_WIDTH: f32 = 100.0;
const RESUME_WIDTH: f32 = 124.0;

/// How much of a level meter to fill for a linear peak: a dBFS scale from
/// -60 dB (empty) to 0 dB (full), so quiet but present audio still shows.
fn meter_fill(peak: f32) -> f32 {
    if peak <= 0.0 {
        return 0.0;
    }
    ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// How fast a meter falls back, in meter fills (`meter_fill`) a second:
/// 24 dB/s on its 60 dB scale, about what audio software's peak meters do.
const METER_FALL_PER_SEC: f32 = 0.4;

/// The fill a meter shows (`meter_fill`), `dt` seconds after it showed
/// `shown`: up to a new peak at once, back down steadily, so a brief peak
/// stays readable. By time rather than by frame, so the bar falls at the
/// same speed however often the dashboard redraws.
fn meter_decay(shown: f32, fill: f32, dt: f32) -> f32 {
    fill.max(shown - METER_FALL_PER_SEC * dt).max(0.0)
}

/// Indigo normally, amber above -12 dBFS, red above -3 dBFS (close to
/// clipping), by meter fill (see `meter_fill`).
fn meter_color(fill: f32) -> egui::Color32 {
    if fill >= 0.95 {
        pal().danger
    } else if fill >= 0.8 {
        pal().warn
    } else {
        pal().meter
    }
}

/// The output folder row's controls.
struct FolderRow {
    open: egui::Response,
    browse: egui::Response,
    field: egui::Response,
}

/// The output folder row, laid out right to left: the buttons take whatever
/// width their labels need (which depends on the font and language), and
/// the folder field gets the rest -- a fixed width guess clipped Open. The
/// row is one control tall; a bare `with_layout` would claim all the
/// panel's remaining height. Open is enabled with `can_open`.
fn folder_row(
    ui: &mut egui::Ui,
    input: &mut String,
    can_open: bool,
    s: &'static Strings,
) -> FolderRow {
    let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(
        row,
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            let open = ui.add_enabled(
                can_open,
                accent_button(s.open_output_dir_button, pal().link),
            );
            let browse = ui.add(accent_button(s.browse_button, pal().link));
            // As tall as the buttons and centred on the row like them, so
            // their edges line up. It was given a fixed 22 px, centred, and
            // grew down past that, sitting a few pixels low.
            let field = ui.add(
                egui::TextEdit::singleline(input)
                    .desired_width(ui.available_width().max(60.0))
                    .min_size(egui::vec2(0.0, browse.rect.height()))
                    .align(egui::Align2::LEFT_CENTER),
            );
            FolderRow {
                open,
                browse,
                field,
            }
        },
    )
    .inner
}

/// REC: solid red, like STOP, when it can be pressed (`enabled`); outlined
/// in red on a button's fill when it can't be yet (no source picked), as
/// vivid as the buttons around it.
fn add_rec_button(ui: &mut egui::Ui, enabled: bool, s: &'static Strings) -> egui::Response {
    let p = pal();
    let (fill, text) = if enabled {
        (p.danger_fill, p.on_danger)
    } else {
        (p.bg_button, p.danger)
    };
    let button = icon_button(Icon::Record, s.rec_button, text, text_px(TEXT_BUTTON))
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, p.danger_fill))
        .corner_radius(ROUNDING_PRIMARY_BTN)
        .min_size(egui::Vec2::new(130.0, 52.0));
    // In its own colours when it can't be pressed: not faded on top of them
    // as egui fades a disabled widget, which looked hazy.
    ui.scope(|ui| {
        ui.visuals_mut().disabled_alpha = 1.0;
        add_named(ui, enabled, button, s.rec_button)
    })
    .inner
}

/// The recording's stats row: its audio tracks, its video's frame rate --
/// which the video always runs at exactly (see `encode::cfr`) -- and its
/// file's size so far.
fn stats_row(s: &Strings, tracks: usize, fps: u32, bytes: Option<u64>) -> String {
    let mut stats = vec![format!("{tracks} {}", s.tracks_word), format!("{fps} fps")];
    stats.extend(bytes.map(format_bytes));
    stats.join("  ·  ")
}

/// The stats row's hover text: what the row says, and -- once there's a
/// second of recording to judge by -- how many of the video's `fps` frames a
/// second were new pictures (`frames` of them over `elapsed`), the rest
/// repeating the one before.
fn stats_tooltip(s: &Strings, frames: u64, elapsed: std::time::Duration, fps: u32) -> String {
    match achieved_fps(frames, elapsed) {
        Some(new) => format!(
            "{}

{}",
            s.recording_stats_tooltip,
            s.recording_new_pictures_template
                .replace("{new}", &format!("{new:.0}"))
                .replace("{fps}", &fps.to_string())
        ),
        None => s.recording_stats_tooltip.to_string(),
    }
}

/// Frames per second the recording has achieved so far, averaged over its
/// recorded (pause-excluded) time. `None` for the first second, when a
/// handful of frames over a fraction of a second says little.
fn achieved_fps(frames: u64, elapsed: std::time::Duration) -> Option<f64> {
    let secs = elapsed.as_secs_f64();
    (secs >= 1.0).then(|| frames as f64 / secs)
}

/// The hotkey line under the action buttons, for `state`. Idle explains what
/// the start key really does (it records the window in front, not the
/// selected source -- see `handle_hotkey_start_stop`). Recording and paused
/// list stop plus pause or resume. An unbound key (empty) is left out.
pub(super) fn hotkey_hint(
    state: &SessionState,
    start_stop: &str,
    pause: &str,
    s: &Strings,
) -> String {
    let parts: &[(&str, &str)] = match state {
        SessionState::Idle => &[(s.hotkey_hint_record_front, start_stop)],
        SessionState::Recording => &[
            (s.hotkey_hint_stop, start_stop),
            (s.hotkey_hint_pause, pause),
        ],
        SessionState::Paused => &[
            (s.hotkey_hint_stop, start_stop),
            (s.hotkey_hint_resume, pause),
        ],
    };
    parts
        .iter()
        .filter(|(_, key)| !key.is_empty())
        .map(|(template, key)| template.replace("{key}", key))
        .collect::<Vec<_>>()
        .join("  ·  ")
}

/// Groups raw track indices by their resolved label, preserving each
/// group's first-appearance order -- e.g. "Discord" appearing at indices
/// `[1, 2]` (a multi-process app; see `AppAudioSource::process_ids`'s doc
/// comment for why that happens) groups into one entry covering both,
/// instead of exposing the process-level split as two separate checkboxes.
/// Matches by label text, not adjacency, so it stays correct even if track
/// order in the file doesn't match selection order.
fn group_tracks_by_label<L: PartialEq + Clone>(labels: &[L]) -> Vec<(L, Vec<usize>)> {
    let mut groups: Vec<(L, Vec<usize>)> = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        match groups.iter_mut().find(|(l, _)| l == label) {
            Some((_, indices)) => indices.push(i),
            None => groups.push((label.clone(), vec![i])),
        }
    }
    groups
}

/// `<output_dir>/polyrec/exported/` -- recordings themselves live in
/// `<output_dir>/polyrec/` (see `session::prepare_recording_paths`);
/// exports get their own subdirectory there instead of mixing in with the
/// raw recordings.
fn default_export_dir(output_dir: &std::path::Path) -> PathBuf {
    output_dir.join("polyrec").join("exported")
}

/// `<app_name>_<YYYY-MM-DD-HH-MM-SS>.mp4` -- same convention the original
/// recording's own filename uses (see `encode::actor::spawn_recording_actor`),
/// just stamped with the export moment rather than the recording's finish
/// time, so an exported file reads as "the same thing, exported" instead of
/// a differently-shaped name.
fn default_export_file_name(app_name: &str, now: jiff::civil::DateTime) -> String {
    let name = if app_name.is_empty() {
        "recording"
    } else {
        app_name
    };
    format!("{name}_{}.mp4", crate::recording_naming::file_stamp(now))
}

#[cfg(test)]
mod rec_blocked_tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn rec_waits_for_the_last_save_before_anything_else() {
        let s = Lang::En.strings();
        assert_eq!(
            why_rec_is_blocked(false, true, false, Some(OutputDirProblem::Unavailable), s),
            Some(s.rec_wait_for_save_tooltip)
        );
        assert_eq!(
            why_rec_is_blocked(false, true, true, None, s),
            Some(s.rec_wait_for_save_tooltip)
        );
    }

    #[test]
    fn rec_waits_for_an_update_before_anything_else() {
        let s = Lang::En.strings();
        assert_eq!(
            why_rec_is_blocked(true, true, true, None, s),
            Some(s.rec_wait_for_update_tooltip)
        );
    }

    #[test]
    fn rec_needs_a_source_then_a_usable_folder() {
        let s = Lang::En.strings();
        assert_eq!(
            why_rec_is_blocked(false, false, false, None, s),
            Some(s.rec_needs_source_tooltip)
        );
        assert_eq!(
            why_rec_is_blocked(false, false, true, Some(OutputDirProblem::NotAFolder), s),
            Some(s.output_dir_not_a_folder)
        );
        assert_eq!(why_rec_is_blocked(false, false, true, None, s), None);
    }

    /// The fill and outline of every rectangle painted by a pass that adds
    /// REC.
    fn rec_rects(enabled: bool) -> Vec<(egui::Color32, egui::Color32)> {
        let s = Lang::En.strings();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            add_rec_button(ui, enabled, s);
        });
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect) => Some((rect.fill, rect.stroke.color)),
                _ => None,
            })
            .collect()
    }

    /// Ready to press, REC is solid red, like STOP.
    #[test]
    fn a_rec_ready_to_press_is_solid_red() {
        let p = pal();
        let rects = rec_rects(true);
        assert!(rects.contains(&(p.danger_fill, p.danger_fill)), "{rects:?}");
    }

    /// Not ready -- no source picked, as it stays for anyone who records
    /// with the hotkey -- REC is outlined in red on a button's fill, as
    /// vivid as the buttons around it. It used to be faded to half opacity
    /// as egui fades a disabled widget, which looked hazy, then flat grey.
    #[test]
    fn a_rec_not_ready_is_outlined_in_red_not_faded() {
        let p = pal();
        let rects = rec_rects(false);
        assert!(rects.contains(&(p.bg_button, p.danger_fill)), "{rects:?}");
    }
}

#[cfg(test)]
mod folder_row_tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn a_typed_folder_counts_once_it_changes_and_without_its_quotes() {
        let current = Path::new(r"E:\Videos");
        assert_eq!(
            typed_output_dir(r#""E:\Recordings""#, current),
            Some(PathBuf::from(r"E:\Recordings"))
        );
        assert_eq!(
            typed_output_dir(" \tD:\\Clips  ", current),
            Some(PathBuf::from(r"D:\Clips"))
        );
        // Tabbing through the field changed nothing.
        assert_eq!(typed_output_dir(r"E:\Videos", current), None);
        assert_eq!(typed_output_dir(r#" "E:\Videos" "#, current), None);
        assert_eq!(typed_output_dir("", current), None);
        assert_eq!(typed_output_dir(r#""""#, current), None);
    }

    /// The folder field sat a few pixels below Browse... and Open: it was
    /// given a fixed 22 px, centred in the row, and grew down past that.
    #[test]
    fn the_folder_field_lines_up_with_its_buttons() {
        let _turn = super::super::theme::text_scale_turn();
        let ctx = egui::Context::default();
        super::super::theme::setup_theme(&ctx);
        let s = Lang::En.strings();
        let mut input = String::from(r"E:\recordings");
        let mut row = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            row = Some(folder_row(ui, &mut input, true, s));
        })
        .textures_delta
        .clear();
        let row = row.unwrap();
        for (name, button) in [("Open", &row.open), ("Browse", &row.browse)] {
            let (field, button) = (row.field.rect, button.rect);
            assert!(
                (field.top() - button.top()).abs() < 0.5
                    && (field.bottom() - button.bottom()).abs() < 0.5,
                "field {field:?} vs {name} {button:?}"
            );
        }
    }
}

#[cfg(test)]
mod default_export_tests {
    use super::*;

    #[test]
    fn default_export_dir_is_polyrec_exported_under_output_dir() {
        let output_dir = std::path::Path::new(r"E:\recordings");
        assert_eq!(
            default_export_dir(output_dir),
            std::path::Path::new(r"E:\recordings\polyrec\exported")
        );
    }

    #[test]
    fn default_export_file_name_matches_recording_naming_convention() {
        let now = jiff::civil::date(2026, 7, 17).at(14, 18, 11, 0);
        assert_eq!(
            default_export_file_name("DeadByDaylight-Win64-Shipping", now),
            "DeadByDaylight-Win64-Shipping_2026-07-17-14-18-11.mp4"
        );
    }

    #[test]
    fn default_export_file_name_falls_back_to_recording_when_app_name_empty() {
        let now = jiff::civil::date(2026, 7, 17).at(14, 18, 11, 0);
        assert_eq!(
            default_export_file_name("", now),
            "recording_2026-07-17-14-18-11.mp4"
        );
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    #[test]
    fn meter_fill_is_a_minus_60_to_0_dbfs_scale() {
        assert_eq!(meter_fill(0.0), 0.0);
        assert_eq!(meter_fill(1.0), 1.0);
        assert!((meter_fill(0.1) - 2.0 / 3.0).abs() < 1e-4, "-20 dBFS");
        assert_eq!(meter_fill(0.0001), 0.0, "-80 dBFS is below the scale");
    }

    #[test]
    fn meter_rises_at_once_and_falls_slowly() {
        assert_eq!(meter_decay(0.1, 0.8, 0.033), 0.8);
        let after_one_frame = meter_decay(0.8, 0.0, 0.033);
        assert!(after_one_frame > 0.75 && after_one_frame < 0.8);
        assert_eq!(meter_decay(0.8, 0.0, 10.0), 0.0, "never below empty");
    }

    #[test]
    fn meter_falls_at_the_same_speed_however_often_the_window_redraws() {
        // 30 frames a second while focused, once a second otherwise: after
        // the same time, the bar has fallen the same amount.
        let mut fast = 1.0;
        for _ in 0..30 {
            fast = meter_decay(fast, 0.0, 1.0 / 30.0);
        }
        let slow = meter_decay(1.0, 0.0, 1.0);
        assert!((fast - slow).abs() < 1e-4, "{fast} vs {slow}");
        assert!(slow > 0.0 && slow < 1.0);
    }

    #[test]
    fn meter_turns_amber_then_red_near_full_scale() {
        assert_eq!(meter_color(meter_fill(0.1)), pal().meter); // -20 dBFS
        assert_eq!(meter_color(meter_fill(0.5)), pal().warn); // -6 dBFS
        assert_eq!(meter_color(meter_fill(0.9)), pal().danger); // -0.9 dBFS
    }
}

#[cfg(test)]
mod achieved_fps_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn achieved_fps_averages_over_the_recorded_time() {
        assert_eq!(achieved_fps(600, Duration::from_secs(10)), Some(60.0));
        assert_eq!(achieved_fps(45, Duration::from_millis(1500)), Some(30.0));
    }

    #[test]
    fn achieved_fps_waits_for_the_first_second() {
        assert_eq!(achieved_fps(20, Duration::from_millis(400)), None);
        assert_eq!(achieved_fps(0, Duration::ZERO), None);
    }

    /// The row gives the video's frame rate: every recording runs at exactly
    /// its fps (see `encode::cfr`). It used to give the new pictures a
    /// second instead -- fewer whenever the game made fewer, 55 for a 60 fps
    /// recording -- which read as the recording missing its fps.
    #[test]
    fn the_stats_row_gives_the_videos_frame_rate() {
        let s = crate::i18n::Lang::En.strings();
        assert_eq!(
            stats_row(s, 2, 60, Some(500 * 1024 * 1024)),
            "2 tracks  ·  60 fps  ·  500 MB"
        );
        assert_eq!(stats_row(s, 1, 144, None), "1 tracks  ·  144 fps");
    }

    /// How many of those frames were new pictures goes in the row's hover
    /// text, once there's a second of recording to say it over.
    #[test]
    fn the_stats_hover_says_how_many_frames_were_new_pictures() {
        let s = crate::i18n::Lang::En.strings();
        let early = stats_tooltip(s, 20, Duration::from_millis(400), 60);
        assert_eq!(early, s.recording_stats_tooltip);
        let later = stats_tooltip(s, 550, Duration::from_secs(10), 60);
        assert!(later.starts_with(s.recording_stats_tooltip), "{later}");
        assert!(later.contains("55 of its 60"), "{later}");
        let ja = crate::i18n::Lang::Ja.strings();
        assert!(stats_tooltip(ja, 550, Duration::from_secs(10), 60).contains("60"));
    }
}

#[cfg(test)]
mod hotkey_hint_tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn hotkey_hint_lists_the_keys_for_each_state() {
        let s = Lang::En.strings();
        assert_eq!(
            hotkey_hint(&SessionState::Idle, "F9", "F10", s),
            "F9: record the window in front"
        );
        assert_eq!(
            hotkey_hint(&SessionState::Recording, "F9", "F10", s),
            "F9 stop  ·  F10 pause"
        );
        assert_eq!(
            hotkey_hint(&SessionState::Paused, "F9", "F10", s),
            "F9 stop  ·  F10 resume"
        );
    }

    #[test]
    fn hotkey_hint_leaves_out_unbound_keys() {
        let s = Lang::En.strings();
        assert_eq!(
            hotkey_hint(&SessionState::Recording, "F9", "", s),
            "F9 stop"
        );
        assert_eq!(hotkey_hint(&SessionState::Idle, "", "F10", s), "");
    }
}

#[cfg(test)]
mod group_tracks_by_label_tests {
    use super::*;

    fn labels(strs: &[&str]) -> Vec<String> {
        strs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn each_unique_label_becomes_its_own_group() {
        let groups = group_tracks_by_label(&labels(&["Mic", "Speakers", "Spotify"]));
        assert_eq!(
            groups,
            vec![
                ("Mic".to_string(), vec![0]),
                ("Speakers".to_string(), vec![1]),
                ("Spotify".to_string(), vec![2]),
            ]
        );
    }

    #[test]
    fn repeated_label_groups_all_its_indices_together() {
        // Mirrors a multi-process app: "Discord" showing up at tracks 1 and 2.
        let groups = group_tracks_by_label(&labels(&["Mic", "Discord", "Discord"]));
        assert_eq!(
            groups,
            vec![
                ("Mic".to_string(), vec![0]),
                ("Discord".to_string(), vec![1, 2])
            ]
        );
    }

    #[test]
    fn groups_by_label_text_not_just_adjacency() {
        // Same label at non-adjacent indices still ends up in one group.
        let groups = group_tracks_by_label(&labels(&["Discord", "Mic", "Discord"]));
        assert_eq!(
            groups,
            vec![
                ("Discord".to_string(), vec![0, 2]),
                ("Mic".to_string(), vec![1])
            ]
        );
    }

    #[test]
    fn empty_input_produces_no_groups() {
        assert!(group_tracks_by_label::<String>(&[]).is_empty());
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use crate::i18n::Lang;

    fn flatten(shapes: Vec<egui::Shape>) -> Vec<egui::Shape> {
        shapes
            .into_iter()
            .flat_map(|shape| match shape {
                egui::Shape::Vec(inner) => flatten(inner),
                shape => vec![shape],
            })
            .collect()
    }

    /// The text `state`'s status and actions paint.
    fn painted_text(state: &ExportState) -> Vec<String> {
        let s = Lang::En.strings();
        let ctx = egui::Context::default();
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                export_status_and_actions(ui, s, state, std::path::Path::new(r"E:\rec.mp4"));
            });
            output.textures_delta.clear();
            texts = flatten(output.shapes.into_iter().map(|c| c.shape).collect())
                .into_iter()
                .filter_map(|shape| match shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
        }
        texts
    }

    #[test]
    fn an_export_can_be_tried_again_once_the_last_one_is_over() {
        let s = Lang::En.strings();
        let over_itself = ExportState::Failed(s.export_over_itself.to_owned());
        let done = ExportState::Done(PathBuf::from(r"E:\export.mp4"));
        for state in [&ExportState::Idle, &over_itself, &done] {
            let texts = painted_text(state);
            assert!(texts.iter().any(|t| t == s.export_button), "{texts:?}");
            assert!(texts.iter().any(|t| t == s.open_folder_button), "{texts:?}");
        }
        assert!(
            painted_text(&over_itself)
                .iter()
                .any(|t| t == s.export_over_itself)
        );
        assert!(
            !painted_text(&ExportState::Running(Default::default()))
                .iter()
                .any(|t| t == s.export_button)
        );
    }

    /// A running export shows Cancel, and no Export.
    #[test]
    fn a_running_export_can_be_cancelled() {
        let s = Lang::En.strings();
        let texts = painted_text(&ExportState::Running(Default::default()));
        assert!(
            texts.iter().any(|t| t == s.export_cancel_button),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == s.please_wait),
            "length not known yet"
        );
    }

    #[test]
    fn an_export_needs_its_size_and_the_margin_free() {
        let margin = crate::disk_space::MIN_FREE_BYTES;
        let gb = 1 << 30;
        assert!(!space_shortfall(4 * gb, 4 * gb + margin));
        assert!(space_shortfall(4 * gb, 4 * gb + margin - 1));
        assert!(space_shortfall(4 * gb, gb));
        assert!(!space_shortfall(0, margin));
    }
}
