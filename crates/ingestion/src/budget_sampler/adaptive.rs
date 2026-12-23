//! Bounded read sizes retain backpressure across reporting ticks.
#[derive(Debug)]
pub(super) struct Size<const MAX: usize>(usize);

impl<const MAX: usize> Default for Size<MAX> {
    fn default() -> Self {
        Self(MAX)
    }
}

impl<const MAX: usize> Size<MAX> {
    pub(super) fn get(&self) -> usize {
        self.0
    }
    pub(super) fn timeout(&mut self) {
        self.0 = (self.0 / 2).max(1);
    }
    pub(super) fn success(&mut self, attempted: usize) {
        if attempted >= self.0 {
            self.0 = (self.0 * 2).min(MAX);
        }
    }
}
