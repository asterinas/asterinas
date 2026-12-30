// SPDX-License-Identifier: MPL-2.0

use core::ops::RangeInclusive;

use aster_core::prelude::*;

/// A two-dimensional size in pixels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DrmSize<T = u32> {
    width: T,
    height: T,
}

impl<T: Copy> DrmSize<T> {
    pub fn new(width: T, height: T) -> Self {
        Self { width, height }
    }

    pub fn width(&self) -> T {
        self.width
    }

    pub fn height(&self) -> T {
        self.height
    }
}

impl DrmSize<u32> {
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns whether the size is within the given inclusive limits.
    pub fn is_within(
        &self,
        width_range: RangeInclusive<u32>,
        height_range: RangeInclusive<u32>,
    ) -> bool {
        width_range.contains(&self.width) && height_range.contains(&self.height)
    }
}

/// A rectangle with origin coordinates of type `T` and dimensions of type `U`.
///
/// Rectangles are checked by their right/bottom edges:
///
/// ```text
/// (x, y)        width        right = x + width
///    +-------------------------+
///    |                         |
///    |                         | height
///    |                         |
///    +-------------------------+
///                            bottom = y + height
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DrmRect<T, U = T> {
    x: T,
    y: T,
    size: DrmSize<U>,
}

/// A rectangle in unsigned integer pixel coordinates.
pub type DrmPixelRect = DrmRect<u32>;

/// A plane's source rectangle in unsigned 16.16 framebuffer coordinates.
pub type DrmSourceRect = DrmRect<DrmFixedPoint>;

/// A plane's destination rectangle in integer CRTC pixels, with a signed origin.
pub type DrmCrtcRect = DrmRect<i32, u32>;

impl<T: Copy, U: Copy> DrmRect<T, U> {
    pub fn new(x: T, y: T, width: U, height: U) -> Self {
        Self {
            x,
            y,
            size: DrmSize::new(width, height),
        }
    }

    pub fn x(&self) -> T {
        self.x
    }

    pub fn y(&self) -> T {
        self.y
    }

    pub fn size(&self) -> DrmSize<U> {
        self.size
    }

    pub fn width(&self) -> U {
        self.size.width()
    }

    pub fn height(&self) -> U {
        self.size.height()
    }

    pub fn set_x(&mut self, x: T) {
        self.x = x;
    }

    pub fn set_y(&mut self, y: T) {
        self.y = y;
    }

    pub fn set_width(&mut self, width: U) {
        self.size.width = width;
    }

    pub fn set_height(&mut self, height: U) {
        self.size.height = height;
    }
}

impl DrmPixelRect {
    pub fn right(&self) -> Option<u32> {
        self.x.checked_add(self.width())
    }

    pub fn bottom(&self) -> Option<u32> {
        self.y.checked_add(self.height())
    }

    /// Returns whether the point is inside the rectangle.
    ///
    /// The left/top edges are inclusive and the right/bottom edges are exclusive.
    pub fn contains_point(&self, x: u32, y: u32) -> bool {
        let Some(right) = self.right() else {
            return false;
        };
        let Some(bottom) = self.bottom() else {
            return false;
        };

        (self.x..right).contains(&x) && (self.y..bottom).contains(&y)
    }

    /// Returns whether `other` is fully contained within `self`.
    pub fn contains_rect(&self, other: &Self) -> bool {
        let Some(self_right) = self.right() else {
            return false;
        };
        let Some(self_bottom) = self.bottom() else {
            return false;
        };
        let Some(other_right) = other.right() else {
            return false;
        };
        let Some(other_bottom) = other.bottom() else {
            return false;
        };

        self.x <= other.x
            && other_right <= self_right
            && self.y <= other.y
            && other_bottom <= self_bottom
    }
}

impl DrmSourceRect {
    /// Returns whether the source rectangle lies entirely within an integer pixel rectangle.
    pub fn is_within_pixel_rect(&self, rect: DrmPixelRect) -> bool {
        let left = u64::from(self.x.raw());
        let top = u64::from(self.y.raw());
        let right = left + u64::from(self.width().raw());
        let bottom = top + u64::from(self.height().raw());

        let rect_left = u64::from(rect.x()) << DrmFixedPoint::FRAC_BITS;
        let rect_top = u64::from(rect.y()) << DrmFixedPoint::FRAC_BITS;
        let rect_right = rect_left + (u64::from(rect.width()) << DrmFixedPoint::FRAC_BITS);
        let rect_bottom = rect_top + (u64::from(rect.height()) << DrmFixedPoint::FRAC_BITS);

        rect_left <= left && rect_top <= top && right <= rect_right && bottom <= rect_bottom
    }

    /// Returns the rectangle in integer pixels, discarding the fractional
    /// parts of the source coordinates and dimensions.
    pub fn as_pixel_rect(&self) -> DrmPixelRect {
        DrmPixelRect::new(
            self.x().integer_part(),
            self.y().integer_part(),
            self.width().integer_part(),
            self.height().integer_part(),
        )
    }
}

impl DrmCrtcRect {
    fn right(&self) -> i64 {
        self.x() as i64 + self.width() as i64
    }

    fn bottom(&self) -> i64 {
        self.y() as i64 + self.height() as i64
    }

    /// Returns whether `other` is fully contained within `self`.
    pub(crate) fn contains_rect(&self, other: &Self) -> bool {
        self.x() <= other.x()
            && self.y() <= other.y()
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }
}

/// An unsigned 16.16 source coordinate or extent in framebuffer pixels.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct DrmFixedPoint(u32);

impl DrmFixedPoint {
    const FRAC_BITS: u32 = 16;

    /// Creates a source value from its 16.16 representation.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the 16.16 representation.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Converts integer pixels to 16.16.
    pub fn try_from_integer(pixels: u32) -> Result<Self> {
        if pixels > u32::from(u16::MAX) {
            return Err(errno!(ERANGE, "the pixel value exceeds the 16.16 range"));
        }
        Ok(Self::from_raw(pixels << Self::FRAC_BITS))
    }

    /// Returns the integer part in pixels, discarding the fractional part.
    pub const fn integer_part(self) -> u32 {
        self.raw() >> Self::FRAC_BITS
    }
}
