//! `flash` — M0's proof-of-life animation: fill the overlay with one
//! color for a duration, then hand the overlay back to transparent idle.

use std::time::Duration;

use super::Animation;

pub struct FlashAnim {
    color: [f32; 4],
    duration: Duration,
}

impl FlashAnim {
    pub fn new(color: [f32; 4], duration: Duration) -> Self {
        Self { color, duration }
    }
}

impl Animation for FlashAnim {
    fn frame(&mut self, elapsed: Duration) -> Option<[f32; 4]> {
        (elapsed < self.duration).then_some(self.color)
    }

    fn duration(&self) -> Duration {
        self.duration
    }
}
