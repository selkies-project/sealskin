// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A PNG as a session's container answers it for a screenshot, read as the thumbnail reads it:
//! in the mode Pillow opens it in (`pillow::png_pixels`), shrunk as Pillow's `thumbnail` and
//! `convert("RGB")` shrink it (`pillow::thumbnail_rgb`), into a box small enough to keep each
//! run short. Nothing may panic.
#![no_main]

use libfuzzer_sys::fuzz_target;

// The module compiled on its own: what the server alone calls of it is unused here.
#[allow(dead_code)]
#[path = "../../src/pillow.rs"]
mod pillow;

/// The most pixels a run decodes, so that a run stays short.
const PIXELS: u64 = 1 << 22;

fuzz_target!(|data: &[u8]| {
    let Some((width, height, pixels)) = pillow::png_pixels(data) else {
        return;
    };
    if u64::from(width) * u64::from(height) > PIXELS {
        return;
    }
    let filter = if data.len().is_multiple_of(2) {
        pillow::Filter::Lanczos
    } else {
        pillow::Filter::Bicubic
    };
    if let Ok((rgb, (width, height))) =
        pillow::thumbnail_rgb(pixels, (width, height), (64, 256), filter)
    {
        assert_eq!(rgb.len(), width as usize * height as usize * 3);
    }
});
