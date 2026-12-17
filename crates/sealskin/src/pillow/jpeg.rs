// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JPEG pictures as Pillow opens, loads, and saves them, with the libjpeg-turbo Pillow decodes
//! and encodes with.
//!
//! [`open`] is `JpegImageFile._open`: Pillow's own walk of the markers up to the first scan,
//! which reads the size and the number of components from the last frame header before it and
//! refuses what that walk cannot read (a segment cut short, a frame of other than 8 bits or of
//! other than 1, 3, or 4 components, a frame header whose component list does not divide into
//! threes, a quantization table cut short, a JFIF or Adobe segment too short for its version, an
//! ICC chunk too short for its count, a Photoshop resource cut before its name). [`rgba`] is
//! `load` and `convert("RGBA")`: libjpeg-turbo (`jpeg.c`) with Pillow's suspending source, its
//! silence on warnings, and its refusal of a file that ends early, then Pillow's unpacking (CMYK
//! taken as Adobe's inverted CMYK) and its conversions, gray and colour expanded by libjpeg itself. [`encode`] is `save` with a quality and
//! `optimize=True`. A multi-picture file is read as its first picture, where Pillow names it MPO.

use std::ffi::{c_int, c_uchar, c_uint, c_ulong};

// libjpeg itself, which the C half calls.
use turbojpeg_sys as _;

unsafe extern "C" {
    fn sealskin_jpeg_decode(
        data: *const c_uchar,
        size: usize,
        cmyk: c_int,
        width: c_uint,
        height: c_uint,
        pixels: *mut c_uchar,
    ) -> c_int;
    fn sealskin_jpeg_encode(
        pixels: *const c_uchar,
        width: c_uint,
        height: c_uint,
        quality: c_int,
        out: *mut *mut c_uchar,
        size: *mut c_ulong,
    ) -> c_int;
}

/// What Pillow's open of a JPEG file reads of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// Pixels across, from the last frame header.
    pub width: u32,
    /// Pixels down, from the last frame header.
    pub height: u32,
    /// Components: 1 (L), 3 (RGB), or 4 (CMYK).
    pub components: u8,
    /// Whether the walk reached a scan, without which Pillow has nothing to load.
    pub scan: bool,
    /// The ICC profile of the `APP2` chunks before the last frame header that held any, joined
    /// in their order as Pillow joins them; none where their count is off.
    pub icc: Option<Vec<u8>>,
}

/// The bytes of a file, read as a Python file object reads them.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn read(&mut self, count: usize) -> &'a [u8] {
        let end = self.at.saturating_add(count).min(self.data.len());
        let read = &self.data[self.at..end];
        self.at = end;
        read
    }

    fn byte(&mut self) -> Option<u8> {
        self.read(1).first().copied()
    }

    /// A segment's body: `i16(fp.read(2)) - 2` bytes through `ImageFile._safe_read`.
    fn segment(&mut self) -> Option<&'a [u8]> {
        let length = big16(self.read(2), 0)?;
        let count = usize::from(length).saturating_sub(2);
        let body = self.read(count);
        (body.len() == count).then_some(body)
    }
}

fn big16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn big32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// What Pillow reads of an application segment; `None` where it raises.
fn application<'a>(marker: u8, body: &'a [u8], icc: &mut Vec<&'a [u8]>) -> Option<()> {
    match marker {
        0xe0 if body.starts_with(b"JFIF") => {
            big16(body, 5)?;
        }
        0xe2 if body.starts_with(b"ICC_PROFILE\0") => icc.push(body),
        0xed if body.starts_with(b"Photoshop 3.0\0") => {
            let mut offset = 14_usize;
            // A field cut short ends the walk (`struct.error`), a missing name length raises.
            while body.get(offset..offset.saturating_add(4)) == Some(&b"8BIM"[..]) {
                offset += 4;
                let Some(code) = big16(body, offset) else {
                    break;
                };
                offset += 2;
                let name = *body.get(offset)?;
                offset += 1 + usize::from(name);
                offset += offset & 1;
                let Some(size) = big32(body, offset) else {
                    break;
                };
                offset += 4;
                let size = usize::try_from(size).unwrap_or(usize::MAX);
                if code == 0x03ed {
                    let data = body.get(offset..).unwrap_or_default();
                    let data = &data[..size.min(data.len())];
                    let read = big32(data, 0).and(big16(data, 4));
                    if read.and(big32(data, 8)).and(big16(data, 12)).is_none() {
                        break;
                    }
                }
                offset = offset.saturating_add(size);
                offset += offset & 1;
            }
        }
        0xee if body.starts_with(b"Adobe") => {
            big16(body, 5)?;
        }
        _ => {}
    }
    Some(())
}

/// A frame header as Pillow's `SOF` reads it: its size and components, and the profile of the
/// ICC chunks gathered before it where there were any; `None` where it raises.
#[expect(clippy::type_complexity, reason = "the fields of one frame header")]
fn frame(body: &[u8], icc: &mut Vec<&[u8]>) -> Option<(u32, u32, u8, Option<Option<Vec<u8>>>)> {
    let (height, width) = (big16(body, 1)?, big16(body, 3)?);
    if body[0] != 8 {
        return None;
    }
    let components = *body.get(5)?;
    if !matches!(components, 1 | 3 | 4) {
        return None;
    }
    let mut profile = None;
    if !icc.is_empty() {
        icc.sort_unstable();
        profile = Some(
            (usize::from(*icc[0].get(13)?) == icc.len())
                .then(|| icc.iter().flat_map(|chunk| &chunk[14..]).copied().collect()),
        );
        icc.clear();
    }
    if body.len() > 6 && !(body.len() - 6).is_multiple_of(3) {
        return None;
    }
    Some((u32::from(width), u32::from(height), components, profile))
}

/// Quantization tables as Pillow's `DQT` reads them; `None` for one cut short.
fn tables(mut body: &[u8]) -> Option<()> {
    while let Some(first) = body.first() {
        let length = if first >> 4 == 0 { 65 } else { 129 };
        body = body.get(length..)?;
    }
    Some(())
}

/// What `Image.open` reads of a file starting as a JPEG does; `None` where it raises.
#[must_use]
pub fn open(data: &[u8]) -> Option<Header> {
    let mut file = Reader { data, at: 0 };
    if !file.read(3).starts_with(&[0xff, 0xd8, 0xff]) {
        return None;
    }
    let mut size = None;
    let mut scan = false;
    let mut icc = Vec::new();
    let mut profile = None;
    let mut next = Some(0xff_u8);
    while let Some(byte) = next {
        if byte != 0xff {
            next = file.byte();
            continue;
        }
        let Some(marker) = file.byte() else {
            break;
        };
        match marker {
            0xc0..=0xfe => {
                match marker {
                    0xc8 | 0xd0..=0xd9 | 0xf0..=0xfd => {}
                    0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf | 0xde => {
                        let (width, height, components, read) = frame(file.segment()?, &mut icc)?;
                        size = Some((width, height, components));
                        if let Some(read) = read {
                            profile = read;
                        }
                    }
                    0xdb => tables(file.segment()?)?,
                    0xe0..=0xef => application(marker, file.segment()?, &mut icc)?,
                    _ => {
                        file.segment()?;
                    }
                }
                if marker == 0xda {
                    scan = true;
                    break;
                }
                next = file.byte();
            }
            0xff => next = Some(0xff),
            0x00 => next = file.byte(),
            _ => return None,
        }
    }
    let (width, height, components) = size?;
    (width > 0 && height > 0).then_some(Header {
        width,
        height,
        components,
        scan,
        icc: profile,
    })
}

/// The RGBA pixels of a JPEG file `open` read as `header`, as Pillow's `convert("RGBA")` makes
/// them; `None` where its `load` raises.
#[must_use]
pub fn rgba(data: &[u8], header: &Header) -> Option<Vec<u8>> {
    if !header.scan {
        return None;
    }
    let cmyk = header.components == 4;
    let size = (header.width as usize)
        .checked_mul(header.height as usize)?
        .checked_mul(4)?;
    let mut pixels = vec![0_u8; size];
    // SAFETY: `pixels` holds `height` rows of `width` four-byte pixels, which is all the C half
    // writes; `data` is read within its length.
    let status = unsafe {
        sealskin_jpeg_decode(
            data.as_ptr(),
            data.len(),
            c_int::from(cmyk),
            header.width,
            header.height,
            pixels.as_mut_ptr(),
        )
    };
    if status != 0 {
        return None;
    }
    // Any other picture comes as RGBX, which libjpeg-turbo writes with X at 255.
    if cmyk {
        // `CMYK;I`, then `cmyk2rgb`, in sixteen bits so that it runs as one vector loop.
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let black = u16::from(pixel[3]);
            for band in &mut pixel[..3] {
                let product = (255 - u16::from(*band)) * black + 128;
                *band = (black - (((product >> 8) + product) >> 8)).to_le_bytes()[0];
            }
            pixel[3] = 255;
        }
    }
    Some(pixels)
}

/// RGB pixels, `width` by `height`, as the JPEG Pillow saves of them with `quality` and
/// `optimize=True`.
///
/// # Errors
///
/// libjpeg refused the picture (an empty one).
pub fn encode(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let needed = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(3));
    if needed != Some(rgb.len()) {
        return Err("The pixels are not the picture's size.".into());
    }
    let mut out: *mut c_uchar = std::ptr::null_mut();
    let mut size: c_ulong = 0;
    // SAFETY: `rgb` holds `height` rows of `width * 3` bytes, which is all libjpeg reads.
    let status = unsafe {
        sealskin_jpeg_encode(
            rgb.as_ptr(),
            width,
            height,
            c_int::from(quality),
            &raw mut out,
            &raw mut size,
        )
    };
    if status != 0 || out.is_null() {
        return Err("libjpeg could not write the picture.".into());
    }
    // SAFETY: libjpeg's memory destination malloc'd `size` bytes at `out`, freed here once copied.
    let file = unsafe {
        let file =
            std::slice::from_raw_parts(out, usize::try_from(size).unwrap_or_default()).to_vec();
        libc::free(out.cast());
        file
    };
    Ok(file)
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    fn cases() -> Vec<serde_json::Value> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pictures/jpegs.json");
        serde_json::from_slice(&std::fs::read(path).expect("the fixture")).expect("JSON")
    }

    fn data(case: &serde_json::Value) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(case["data"].as_str().expect("data"))
            .expect("base64")
    }

    #[test]
    fn every_jpeg_is_kept_or_refused_as_pillow_keeps_or_refuses_it() {
        let cases = cases();
        assert_eq!(cases.len(), 17);
        for case in &cases {
            let icon = match crate::logos::to_png(&data(case), 192) {
                Ok(png) => {
                    let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &png);
                    let hex: String = hash
                        .as_ref()
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect();
                    serde_json::json!({ "length": png.len(), "sha256": hex })
                }
                Err(why) => serde_json::json!({ "refused": why }),
            };
            assert_eq!(icon, case["icon"], "{}", case["name"]);
        }
    }

    #[test]
    fn pixels_written_are_the_file_pillow_writes_of_them() {
        let pixels: Vec<u8> = (0..97_u32 * 61 * 3)
            .map(|index| u8::try_from((index * 7 + index / 291 * 13) % 256).expect("a byte"))
            .collect();
        let file = super::encode(&pixels, 97, 61, 72).expect("a JPEG");
        let header = super::open(&file).expect("opened");
        assert_eq!(
            (header.width, header.height, header.components),
            (97, 61, 3)
        );
        assert!(super::encode(&pixels, 96, 61, 72).is_err());
        assert!(super::encode(&[], 0, 0, 72).is_err());
    }
}
