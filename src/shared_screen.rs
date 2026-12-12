//! The screen a windowed front end paints. The game draws its usual terminal cells off screen,
//! from its own thread, and the window reads the latest frame, says how many cells fit, and
//! learns when the game has ended.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::sync::{Arc, Mutex, MutexGuard};

/// Cells across and down for frames drawn before the window says how many fit.
pub const DEFAULT_SIZE: (u16, u16) = (80, 30);

/// The latest frame and the window's size, shared between the game thread and the window.
#[derive(Clone, Default)]
pub struct SharedScreen {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    buffer: Buffer,
    size: (u16, u16),
    frames: u64,
    finished: bool,
}

impl Default for Inner {
    fn default() -> Self {
        let (width, height) = DEFAULT_SIZE;
        Self {
            buffer: Buffer::empty(Rect::new(0, 0, width, height)),
            size: DEFAULT_SIZE,
            frames: 0,
            finished: false,
        }
    }
}

impl SharedScreen {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many cells across and down the window has room for.
    pub fn size(&self) -> (u16, u16) {
        self.lock().size
    }

    /// Records how many cells fit in the window, for the next frame drawn.
    pub fn set_size(&self, width: u16, height: u16) {
        self.lock().size = (width.max(1), height.max(1));
    }

    /// Makes a newly drawn frame the one the window paints.
    pub fn publish(&self, buffer: &Buffer) {
        let mut inner = self.lock();
        inner.buffer.clone_from(buffer);
        inner.frames += 1;
    }

    /// How many frames have been published, so the window can tell when to repaint.
    pub fn frames(&self) -> u64 {
        self.lock().frames
    }

    /// Runs `paint` on the latest frame.
    pub fn with_frame<R>(&self, paint: impl FnOnce(&Buffer) -> R) -> R {
        paint(&self.lock().buffer)
    }

    /// Records that the game has ended, so the window should close.
    pub fn finish(&self) {
        self.lock().finished = true;
    }

    pub fn is_finished(&self) -> bool {
        self.lock().finished
    }

    // A panic on one side should not take the other side down with a poisoned lock.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_publishing_a_frame_counts_it_and_replaces_the_last() {
        let screen = SharedScreen::new();
        assert_eq!(screen.frames(), 0);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 1));
        buffer[(1, 0)].set_symbol("X");
        screen.publish(&buffer);
        assert_eq!(screen.frames(), 1);
        assert_eq!(
            screen.with_frame(|frame| frame[(1, 0)].symbol().to_string()),
            "X"
        );
    }

    #[test]
    fn test_size_starts_at_the_default_and_is_never_zero() {
        let screen = SharedScreen::new();
        assert_eq!(screen.size(), DEFAULT_SIZE);
        screen.set_size(0, 0);
        assert_eq!(screen.size(), (1, 1));
    }

    #[test]
    fn test_finishing_is_seen_by_every_clone() {
        let screen = SharedScreen::new();
        let window_side = screen.clone();
        assert!(!window_side.is_finished());
        screen.finish();
        assert!(window_side.is_finished());
    }
}
