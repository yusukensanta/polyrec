//! Auto-delete in the dashboard: its pop-up, and running it (see
//! `crate::retention` for what it deletes). Deleted recordings can't be
//! brought back, so a limit only takes effect once the user has been told
//! what it deletes right away and agreed to that.

use super::App;
use super::state::Popup;
use super::theme::{SPACE_NORMAL, SPACE_TIGHT, TEXT_BODY, pal, text_px};
use super::widgets::{accent_button, caption, choice_row, format_bytes, popup_window};
use crate::config::{
    AUTO_DELETE_FILES, AUTO_DELETE_PERCENT, AutoDeleteConfig, AutoDeleteLimit, AutoDeleteMode,
};
use crate::i18n::Strings;
use crate::retention::{Rules, Tally, delete_over_limit, over_limit};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// What a look at, or a run over, the recordings answers.
type Answer = Result<Tally, String>;

/// Where the pop-up is.
#[derive(Default)]
enum Step {
    /// Choosing the limit.
    #[default]
    Choose,
    /// Finding out what the limit would delete now.
    Check(Receiver<Answer>),
    /// Asking whether to go ahead.
    Agree(Tally),
    /// The recordings couldn't be looked at.
    Failed(String),
}

pub(super) struct AutoDelete {
    /// A run is wanted, once nothing is recording or being saved: at the
    /// start, and after each recording.
    due: bool,
    running: Option<Receiver<Answer>>,
    /// The limit being chosen in the pop-up; `Config::auto_delete` only
    /// takes it once agreed to.
    draft: AutoDeleteConfig,
    step: Step,
}

impl Default for AutoDelete {
    fn default() -> Self {
        Self {
            due: true,
            running: None,
            draft: AutoDeleteConfig::default(),
            step: Step::default(),
        }
    }
}

/// The setting as its button says it.
fn button_text(limit: Option<AutoDeleteLimit>, s: &Strings) -> String {
    match limit {
        None => s.auto_delete_button_off.to_owned(),
        Some(AutoDeleteLimit::DrivePercent(n)) => s
            .auto_delete_button_drive_template
            .replace("{n}", &n.to_string()),
        Some(AutoDeleteLimit::Files(n)) => s
            .auto_delete_button_files_template
            .replace("{n}", &n.to_string()),
    }
}

/// `template` with its `{count}` and `{size}`.
fn with_tally(template: &str, tally: Tally) -> String {
    template
        .replace("{count}", &tally.files.to_string())
        .replace("{size}", &format_bytes(tally.bytes))
}

/// `work` on a thread of its own: a drive can take seconds to answer.
fn in_background(
    ctx: &egui::Context,
    rules: Rules,
    work: fn(&Rules) -> Result<Tally, crate::error::AppError>,
) -> std::io::Result<Receiver<Answer>> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("auto-delete".into())
        .spawn(move || {
            let _ = tx.send(work(&rules).map_err(|e| e.to_string()));
            ctx.request_repaint();
        })?;
    Ok(rx)
}

/// The answer once there is one; a thread that ended without is an error.
fn answer(rx: &Receiver<Answer>) -> Option<Answer> {
    match rx.try_recv() {
        Ok(answer) => Some(answer),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err("the check ended early".to_owned())),
    }
}

/// Whether to say now that the drive of `dir` is nearly full (`percent`
/// used, if it is): once, and again only after it had room in between.
/// `said_for` is the folder it was last said for.
pub(super) fn say_nearly_full(
    said_for: &mut Option<PathBuf>,
    dir: &Path,
    percent: Option<u8>,
) -> Option<u8> {
    let Some(percent) = percent else {
        *said_for = None;
        return None;
    };
    if said_for.as_deref() == Some(dir) {
        return None;
    }
    *said_for = Some(dir.to_path_buf());
    Some(percent)
}

impl App {
    /// A recording was saved: the limit may be passed now.
    pub(super) fn auto_delete_is_due(&mut self) {
        self.auto_delete.due = true;
    }

    /// Runs every frame: takes a finished run's answer, and starts the next
    /// if one is due and nothing is recording, being saved or recovered.
    pub(super) fn poll_auto_delete(&mut self, ctx: &egui::Context, s: &'static Strings) {
        if let Some(rx) = &self.auto_delete.running {
            let Some(answer) = answer(rx) else {
                return;
            };
            self.auto_delete.running = None;
            match answer {
                Ok(deleted) if deleted.files > 0 => {
                    self.notices
                        .push(with_tally(s.notice_auto_deleted_template, deleted));
                    self.refresh_recent();
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("auto-delete: couldn't look at the recordings: {e}"),
            }
        }
        if !self.auto_delete.due || self.has_footage_to_lose() || self.recovery_rx.is_some() {
            return;
        }
        self.auto_delete.due = false;
        let Some(limit) = self.config.auto_delete.limit() else {
            return;
        };
        match in_background(ctx, Rules::new(&self.config, limit), delete_over_limit) {
            Ok(rx) => self.auto_delete.running = Some(rx),
            Err(e) => tracing::warn!("auto-delete: couldn't start: {e}"),
        }
    }

    /// The output folder was changed. The limit was agreed to for the old
    /// one, and this one may be full of recordings to keep: turned off.
    pub(super) fn auto_delete_folder_changed(&mut self, s: &'static Strings) {
        if self.popup == Popup::AutoDelete {
            self.close_popup(s);
        }
        if self.config.auto_delete.mode != AutoDeleteMode::Off {
            self.config.auto_delete.mode = AutoDeleteMode::Off;
            self.notices.push(s.notice_auto_delete_folder_changed);
        }
    }

    /// The button under the output folder: the limit in use, opening the
    /// pop-up to change it.
    pub(super) fn render_auto_delete_button(&mut self, ui: &mut egui::Ui, s: &'static Strings) {
        let text = button_text(self.config.auto_delete.limit(), s);
        if ui
            .add(accent_button(&text, pal().link))
            .on_hover_text(s.auto_delete_tooltip)
            .clicked()
        {
            self.open_popup(Popup::AutoDelete, s);
            self.auto_delete.draft = self.config.auto_delete;
            self.auto_delete.step = Step::Choose;
        }
    }

    pub(super) fn render_auto_delete_popup(&mut self, ctx: &egui::Context, s: &'static Strings) {
        if self.popup != Popup::AutoDelete {
            return;
        }
        if let Step::Check(rx) = &self.auto_delete.step
            && let Some(answer) = answer(rx)
        {
            self.auto_delete.step = match answer {
                Ok(tally) => Step::Agree(tally),
                Err(e) => Step::Failed(e),
            };
        }
        let (mut next, mut agreed, mut back, mut close) = (false, false, false, false);
        let AutoDelete { draft, step, .. } = &mut self.auto_delete;
        let changed = draft.limit() != self.config.auto_delete.limit();
        popup_window(ctx, s.auto_delete_title).show(ctx, |ui| {
            // Fixed, or each step would resize the window under the pointer.
            ui.set_width(super::theme::POPUP_WIDTH);
            match step {
                Step::Choose | Step::Check(_) => {
                    let checking = matches!(step, Step::Check(_));
                    ui.add_enabled_ui(!checking, |ui| limit_controls(ui, draft, s));
                    ui.add_space(SPACE_NORMAL);
                    ui.horizontal(|ui| {
                        let label = if checking {
                            s.auto_delete_checking
                        } else if draft.mode == AutoDeleteMode::Off {
                            s.auto_delete_turn_off_button
                        } else {
                            s.auto_delete_next_button
                        };
                        next = ui
                            .add_enabled(changed && !checking, accent_button(label, pal().link))
                            .clicked();
                        close = ui
                            .add(accent_button(s.auto_delete_cancel_button, pal().link))
                            .clicked();
                    });
                }
                Step::Agree(tally) => {
                    ui.label(body(button_text(draft.limit(), s)));
                    ui.add_space(SPACE_TIGHT);
                    ui.label(body(if tally.files == 0 {
                        s.auto_delete_nothing_now.to_owned()
                    } else {
                        with_tally(s.auto_delete_now_template, *tally)
                    }));
                    ui.add_space(SPACE_TIGHT);
                    ui.label(caption(s.auto_delete_permanent, pal().warn));
                    ui.add_space(SPACE_NORMAL);
                    ui.horizontal(|ui| {
                        let label = if tally.files == 0 {
                            s.auto_delete_turn_on_button
                        } else {
                            s.auto_delete_agree_button
                        };
                        agreed = ui.add(accent_button(label, pal().danger)).clicked();
                        back = ui
                            .add(accent_button(s.auto_delete_back_button, pal().link))
                            .clicked();
                    });
                }
                Step::Failed(why) => {
                    ui.label(
                        egui::RichText::new(format!("{}{why}", s.auto_delete_check_failed_prefix))
                            .size(text_px(TEXT_BODY))
                            .color(pal().danger),
                    );
                    ui.add_space(SPACE_NORMAL);
                    back = ui
                        .add(accent_button(s.auto_delete_back_button, pal().link))
                        .clicked();
                }
            }
        });
        if next {
            let draft = self.auto_delete.draft;
            match draft.limit() {
                // Turning it off deletes nothing: no need to ask.
                None => agreed = true,
                Some(limit) => {
                    self.auto_delete.step =
                        match in_background(ctx, Rules::new(&self.config, limit), over_limit) {
                            Ok(rx) => Step::Check(rx),
                            Err(e) => Step::Failed(e.to_string()),
                        };
                }
            }
        }
        if agreed {
            self.config.auto_delete = self.auto_delete.draft;
            self.save_config_or_report(s);
            self.auto_delete.due = true;
            close = true;
        }
        if back {
            self.auto_delete.step = Step::Choose;
        }
        if close {
            self.close_popup(s);
        }
    }
}

fn body(text: String) -> egui::RichText {
    egui::RichText::new(text)
        .size(text_px(TEXT_BODY))
        .color(pal().text_primary)
}

/// The pop-up's choice of limit, and its number.
fn limit_controls(ui: &mut egui::Ui, draft: &mut AutoDeleteConfig, s: &'static Strings) {
    choice_row(ui, |ui| {
        for (mode, label) in [
            (AutoDeleteMode::Off, s.auto_delete_mode_off),
            (AutoDeleteMode::Drive, s.auto_delete_mode_drive),
            (AutoDeleteMode::Files, s.auto_delete_mode_files),
        ] {
            ui.selectable_value(&mut draft.mode, mode, label);
        }
    });
    match draft.mode {
        AutoDeleteMode::Off => {}
        AutoDeleteMode::Drive => {
            ui.horizontal(|ui| {
                ui.label(s.auto_delete_drive_label);
                ui.add(
                    egui::DragValue::new(&mut draft.drive_percent)
                        .range(AUTO_DELETE_PERCENT)
                        .suffix("%"),
                );
            });
        }
        AutoDeleteMode::Files => {
            ui.horizontal(|ui| {
                ui.label(s.auto_delete_files_label);
                ui.add(egui::DragValue::new(&mut draft.files).range(AUTO_DELETE_FILES));
            });
        }
    }
    ui.add_space(SPACE_TIGHT);
    ui.label(caption(s.auto_delete_explanation, pal().text_muted));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn a_nearly_full_drive_is_said_once_until_it_had_room_again() {
        let (d, e) = (Path::new("D:\\"), Path::new("E:\\"));
        let mut said = None;
        assert_eq!(say_nearly_full(&mut said, d, None), None);
        assert_eq!(say_nearly_full(&mut said, d, Some(91)), Some(91));
        assert_eq!(say_nearly_full(&mut said, d, Some(92)), None);
        // Another folder's drive is news.
        assert_eq!(say_nearly_full(&mut said, e, Some(95)), Some(95));
        assert_eq!(say_nearly_full(&mut said, e, None), None);
        assert_eq!(say_nearly_full(&mut said, e, Some(90)), Some(90));
    }

    #[test]
    fn the_button_says_the_limit_in_use() {
        let s = Lang::En.strings();
        assert_eq!(button_text(None, s), "Auto-delete: OFF");
        assert_eq!(
            button_text(Some(AutoDeleteLimit::DrivePercent(20)), s),
            "Auto-delete: over 20% of the drive"
        );
        assert_eq!(
            button_text(Some(AutoDeleteLimit::Files(50)), s),
            "Auto-delete: over 50 recordings"
        );
    }

    #[test]
    fn what_will_be_deleted_is_said_in_every_language() {
        let tally = Tally {
            files: 12,
            bytes: 3 * 1024 * 1024 * 1024,
        };
        for lang in [Lang::En, Lang::Ja] {
            let s = lang.strings();
            for template in [s.auto_delete_now_template, s.notice_auto_deleted_template] {
                let text = with_tally(template, tally);
                assert!(text.contains("12"), "{text}");
                assert!(text.contains(&format_bytes(tally.bytes)), "{text}");
            }
        }
    }

    #[test]
    fn a_check_that_died_is_an_error_not_a_wait_forever() {
        let (tx, rx) = channel::<Answer>();
        assert!(answer(&rx).is_none());
        drop(tx);
        assert!(answer(&rx).is_some_and(|a| a.is_err()));
    }
}
