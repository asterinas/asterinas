// SPDX-License-Identifier: MPL-2.0

use ostd::mm::{AnyUFrameMeta, Frame, FrameAllocOptions, UFrame, io::util::HasVmReaderWriter};

use crate::prelude::Result;

/// Copies the contents of an untyped frame into a new frame without metadata.
pub(crate) fn duplicate_frame<M: AnyUFrameMeta + ?Sized>(src: &Frame<M>) -> Result<UFrame> {
    let new_frame = FrameAllocOptions::new().zeroed(false).alloc_frame()?;
    new_frame.writer().write(&mut src.reader());
    Ok(new_frame.into())
}
