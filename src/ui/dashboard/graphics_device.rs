//! Keeping a lost graphics device -- a driver update or reset, or a game
//! that crashed the GPU -- from taking PolyRec down. egui's renderer can't
//! go on without its device and has no way to get a new one, so PolyRec
//! closes as on any exit, saving a recording that was running, and a new
//! copy starts on a new device (see `restart`).

use eframe::egui_wgpu::wgpu;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    /// Set while `poll_guarded` runs its poll, so the crash log's panic hook
    /// can tell the panic it catches from a real crash.
    static IN_GUARDED_POLL: Cell<bool> = const { Cell::new(false) };
}

/// For the crash log's panic hook: whether this panic is the one
/// `poll_guarded` catches (wgpu's poll panicking on a lost device), which
/// isn't a crash.
pub(super) fn is_caught_on_purpose() -> bool {
    IN_GUARDED_POLL.with(Cell::get)
}

/// Runs `poll` unless the device is already known lost, and takes a panic in
/// it as the device being lost: wgpu's `Device::poll` returns only the errors
/// it has a `PollError` for and panics on the rest -- a lost device among
/// them ("Error in Device::poll: ... Parent device is lost"), which took
/// PolyRec down three times on 0.5.164-0.5.172, right after the device-lost
/// callback had fired. Polling a device known lost is pointless, so that's
/// skipped; the first poll that finds the loss itself is caught.
fn poll_guarded(lost: &AtomicBool, poll: impl FnOnce()) {
    if lost.load(Ordering::Relaxed) {
        return;
    }
    IN_GUARDED_POLL.with(|f| f.set(true));
    let result = catch_unwind(AssertUnwindSafe(poll));
    IN_GUARDED_POLL.with(|f| f.set(false));
    if let Err(panic) = result {
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("(no message)");
        tracing::error!("graphics device poll failed, taking the device as lost: {message}");
        lost.store(true, Ordering::Relaxed);
    }
}

/// The dashboard's graphics device, watched for being lost.
pub(super) struct GraphicsDevice {
    /// `None` without a wgpu renderer, which never happens in practice.
    device: Option<wgpu::Device>,
    /// Set by wgpu's device-lost callback.
    lost: Arc<AtomicBool>,
}

impl GraphicsDevice {
    /// Starts watching the dashboard's device.
    ///
    /// wgpu's errors are logged rather than panicked on, as wgpu does by
    /// default: on a lost device every call errors, and a panic with a frame
    /// in flight panicked again while unwinding (the frame was still held),
    /// which aborted PolyRec on the spot -- without saving the recording.
    pub(super) fn watch(cc: &eframe::CreationContext<'_>) -> Self {
        let lost = Arc::new(AtomicBool::new(false));
        let Some(render_state) = &cc.wgpu_render_state else {
            return Self { device: None, lost };
        };
        let device = render_state.device.clone();
        device.on_uncaptured_error(Arc::new(|e: wgpu::Error| {
            tracing::error!("graphics error: {e}");
        }));
        let flag = Arc::clone(&lost);
        let ctx = cc.egui_ctx.clone();
        device.set_device_lost_callback(move |reason, message| {
            tracing::error!("graphics device lost ({reason:?}): {message}");
            flag.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        Self {
            device: Some(device),
            lost,
        }
    }

    /// Whether the device has been lost, checked anew: wgpu notices some
    /// losses only while tidying up after finished work, which a poll (not
    /// waiting for anything) does -- so it's seen before the next frame is
    /// drawn on a device that's gone. Once a frame.
    pub(super) fn check(&self) -> bool {
        if let Some(device) = &self.device {
            poll_guarded(&self.lost, || {
                let _ = device.poll(wgpu::PollType::Poll);
            });
        }
        self.was_lost()
    }

    /// Whether the device has been lost, as of the last `check` (or the
    /// device-lost callback).
    pub(super) fn was_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicking_poll_marks_the_device_lost_and_is_caught_on_purpose() {
        let lost = AtomicBool::new(false);
        let mut guarded_in_poll = false;
        poll_guarded(&lost, || {
            guarded_in_poll = is_caught_on_purpose();
            panic!("Error in Device::poll: Validation Error");
        });
        assert!(
            guarded_in_poll,
            "the panic hook must see the poll as guarded"
        );
        assert!(lost.load(Ordering::Relaxed));
        assert!(!is_caught_on_purpose(), "only while polling");
    }

    #[test]
    fn a_device_known_lost_is_not_polled_again() {
        let lost = AtomicBool::new(true);
        let mut polled = false;
        poll_guarded(&lost, || polled = true);
        assert!(!polled);
    }

    #[test]
    fn a_working_poll_leaves_the_device_alone() {
        let lost = AtomicBool::new(false);
        let mut polled = false;
        poll_guarded(&lost, || polled = true);
        assert!(polled);
        assert!(!lost.load(Ordering::Relaxed));
    }
}
