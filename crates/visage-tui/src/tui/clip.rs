/// `right`/`bottom` are exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Clip {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

impl Clip {
    /// The cells that are in both.
    pub(crate) fn intersect(self, other: Self) -> Self {
        Self {
            x: self.x.max(other.x),
            y: self.y.max(other.y),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    pub(crate) fn contains(self, x: i32, y: i32) -> bool {
        self.x <= x && x < self.right && self.y <= y && y < self.bottom
    }
}

#[cfg(kani)]
mod proofs;
