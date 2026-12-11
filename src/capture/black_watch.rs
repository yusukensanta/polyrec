//! Notices a recording whose picture stays completely black. Windows'
//! capture gives black frames for what it isn't allowed to or can't see --
//! protected (DRM) video, some games in exclusive full-screen -- and nothing
//! else says so: the recording looks fine until it's played back. A sparse
//! grid of pixels is sampled a few times a second, which costs next to
//! nothing beside the readback itself; only a long run of pure black counts,
//! so a loading screen or a fade doesn't.

use std::time::Duration;

/// How long the picture must stay black to be reported: longer than a
/// loading screen or a cut to black in a game or film.
pub const BLACK_FOR: Duration = Duration::from_secs(10);
/// How often a frame is sampled, in recorded time.
const SAMPLE_EVERY: Duration = Duration::from_millis(250);
/// Pixels sampled across and down.
const GRID: (usize, usize) = (32, 18);
/// The brightest a channel may be for a pixel to count as black: pure
/// black, not a dark scene.
const MAX_LEVEL: u8 = 2;

/// Watches one recording's frames -- see the module doc.
#[derive(Debug, Default)]
pub struct BlackWatch {
    /// When the current run of black frames began, if one is running.
    black_since: Option<Duration>,
    last_sample: Option<Duration>,
    reported: bool,
}

impl BlackWatch {
    /// Looks at the BGRA frame `pixels` (`width` × `height`, rows packed)
    /// recorded at `pts`, if one is due. `true` exactly once: the first
    /// time the picture has been black for `BLACK_FOR`.
    pub fn note(&mut self, pixels: &[u8], width: u32, height: u32, pts: Duration) -> bool {
        if self.reported {
            return false;
        }
        if self
            .last_sample
            .is_some_and(|last| pts < last + SAMPLE_EVERY && pts >= last)
        {
            return false;
        }
        self.last_sample = Some(pts);
        if !is_black(pixels, width as usize, height as usize) {
            self.black_since = None;
            return false;
        }
        let since = *self.black_since.get_or_insert(pts);
        if pts.saturating_sub(since) >= BLACK_FOR {
            self.reported = true;
            return true;
        }
        false
    }
}

/// Whether every sampled pixel of the BGRA frame is black. A frame too
/// small for its size (never expected) is not.
fn is_black(pixels: &[u8], width: usize, height: usize) -> bool {
    if width == 0 || height == 0 || pixels.len() < width * height * 4 {
        return false;
    }
    let (across, down) = GRID;
    (0..down).all(|row| {
        let y = (row * 2 + 1) * height / (down * 2);
        (0..across).all(|col| {
            let x = (col * 2 + 1) * width / (across * 2);
            let at = (y * width + x) * 4;
            pixels[at..at + 3].iter().all(|&level| level <= MAX_LEVEL)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 64;
    const H: u32 = 36;

    fn frame(level: u8) -> Vec<u8> {
        vec![level; (W * H * 4) as usize]
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn black_is_pure_black_only() {
        assert!(is_black(&frame(0), W as usize, H as usize));
        assert!(is_black(&frame(MAX_LEVEL), W as usize, H as usize));
        assert!(
            !is_black(&frame(20), W as usize, H as usize),
            "a dark scene"
        );
        let mut spot = frame(0);
        // One lit pixel on the sampling grid: the centre of the middle cell.
        let (x, y) = (
            (2 * 16 + 1) * W as usize / 64,
            (2 * 9 + 1) * H as usize / 36,
        );
        spot[(y * W as usize + x) * 4 + 1] = 200;
        assert!(!is_black(&spot, W as usize, H as usize));
        assert!(!is_black(&[], W as usize, H as usize), "short buffer");
        assert!(!is_black(&frame(0), 0, 0));
    }

    #[test]
    fn reported_once_after_ten_seconds_of_black() {
        let mut watch = BlackWatch::default();
        let black = frame(0);
        let mut said = Vec::new();
        // Frames every 100 ms; samples fall at 0, 300, ... (250 ms apart at
        // least), so the first one 10 s in is at 10.2 s.
        for t in (0..=12_000).step_by(100) {
            if watch.note(&black, W, H, ms(t)) {
                said.push(t);
            }
        }
        assert_eq!(said, vec![10_200]);
    }

    #[test]
    fn a_picture_in_between_starts_the_count_again() {
        let mut watch = BlackWatch::default();
        let (black, lit) = (frame(0), frame(128));
        for t in (0..=9_000).step_by(250) {
            assert!(!watch.note(&black, W, H, ms(t)));
        }
        assert!(!watch.note(&lit, W, H, ms(9_250)));
        for t in (9_500..=19_000).step_by(250) {
            assert!(!watch.note(&black, W, H, ms(t)), "at {t}");
        }
        assert!(watch.note(&black, W, H, ms(19_500)));
    }

    #[test]
    fn frames_between_samples_are_not_looked_at() {
        let mut watch = BlackWatch::default();
        assert!(!watch.note(&frame(0), W, H, ms(0)));
        // Lit, but not due: the run of black isn't broken.
        assert!(!watch.note(&frame(128), W, H, ms(100)));
        for t in (250..10_000).step_by(250) {
            assert!(!watch.note(&frame(0), W, H, ms(t)));
        }
        assert!(watch.note(&frame(0), W, H, ms(10_000)));
    }
}
