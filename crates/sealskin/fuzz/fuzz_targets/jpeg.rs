// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A JPEG file as an upload brings it, read as `logos::to_png` reads it: Pillow's walk of its
//! markers (`pillow::jpeg::open`), libjpeg-turbo's decode fed as Pillow feeds it
//! (`pillow::jpeg::rgba`), the thumbnail (`pillow::resize`) and the PNG of it, then the JPEG a
//! session thumbnail is written as (`pillow::jpeg::encode`), read back. Nothing may panic, and
//! the sanitizer watches the C half.
#![no_main]

use libfuzzer_sys::fuzz_target;

// The module compiled on its own: what the server alone calls of it is unused here.
#[allow(dead_code)]
#[path = "../../src/pillow.rs"]
mod pillow;

/// The longest edge an upload may have, as `logos::UPLOAD_EDGE`.
const UPLOAD_EDGE: u32 = 4096;

fuzz_target!(|data: &[u8]| {
    let Some(header) = pillow::jpeg::open(data) else {
        return;
    };
    let (width, height) = (header.width, header.height);
    if pillow::bomb(width, height) || width.max(height) > UPLOAD_EDGE {
        return;
    }
    let Some(pixels) = pillow::jpeg::rgba(data, &header) else {
        return;
    };
    assert_eq!(pixels.len(), width as usize * height as usize * 4);
    let filter = if data.len().is_multiple_of(2) {
        pillow::Filter::Bicubic
    } else {
        pillow::Filter::Lanczos
    };
    let (pixels, width, height) = match pillow::thumbnail_size(width, height, (64, 256)) {
        Some(size) => (
            pillow::resize(&pixels, (width, height), size, filter),
            size.0,
            size.1,
        ),
        None => (pixels, width, height),
    };
    assert_eq!(pixels.len(), width as usize * height as usize * 4);
    pillow::png(&pixels, width, height, header.icc.as_deref()).expect("a PNG");
    let rgb: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    let file = pillow::jpeg::encode(&rgb, width, height, 72).expect("a JPEG");
    let again = pillow::jpeg::open(&file).expect("its own file opens");
    assert_eq!((again.width, again.height), (width, height));
    assert!(pillow::jpeg::rgba(&file, &again).is_some());
});
