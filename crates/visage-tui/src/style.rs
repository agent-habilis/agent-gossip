//! Colors and text attributes, as a component writes them.

use std::ops::BitOr;

use crate::tui::color;

/// The color of text, of a border, or of a background: one of the 16 named
/// colors of the terminal. Its theme says how each one looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    /// The color of the parent. At the root, the default of the terminal.
    #[default]
    Inherit,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

impl Color {
    /// The form that a cell of the screen holds.
    pub(crate) fn packed(self) -> i32 {
        match self {
            Self::Inherit => color::DEFAULT_COLOR,
            Self::Black => 0,
            Self::Red => 1,
            Self::Green => 2,
            Self::Yellow => 3,
            Self::Blue => 4,
            Self::Magenta => 5,
            Self::Cyan => 6,
            Self::White => 7,
            Self::BrightBlack => 8,
            Self::BrightRed => 9,
            Self::BrightGreen => 10,
            Self::BrightYellow => 11,
            Self::BrightBlue => 12,
            Self::BrightMagenta => 13,
            Self::BrightCyan => 14,
            Self::BrightWhite => 15,
        }
    }
}

/// Text attributes. Join them with `|`: `Attrs::BOLD | Attrs::ITALIC`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs(u8);

impl Attrs {
    pub const NONE: Self = Self(0);
    pub const BOLD: Self = Self(color::BOLD);
    pub const DIM: Self = Self(color::DIM);
    pub const ITALIC: Self = Self(color::ITALIC);
    pub const UNDERLINE: Self = Self(color::UNDERLINE);
    /// Swaps the color of the text and of the background.
    pub const INVERSE: Self = Self(color::INVERSE);
    pub const STRIKE: Self = Self(color::STRIKE);

    pub(crate) fn bits(self) -> u8 {
        self.0
    }
}

impl BitOr for Attrs {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}
