// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pictures as Pillow makes them, byte for byte: what the Python server's `logos.to_png` writes
//! of an uploaded picture once it is RGBA pixels.
//!
//! A picture larger than its box is made smaller as `Image.thumbnail` does: the size keeps the
//! aspect as Pillow rounds it, the pixels are premultiplied by their alpha, resampled with
//! Pillow's bicubic filter in its fixed-point arithmetic (22 fractional bits, a horizontal pass
//! over the rows the vertical one reads, then the vertical pass), and unpremultiplied. The PNG is
//! Pillow's: `IHDR`, the rows each under the filter of the least sum of distances from zero
//! (none, up, sub, Paeth, in that order, a tie keeping the earlier), deflated by zlib itself at
//! level 6 with `memLevel` 9 and `Z_FILTERED` into `IDAT` chunks of 64 KiB, and `IEND`. JPEG
//! files are read and written as Pillow reads and writes them ([`jpeg`]).

use std::mem::MaybeUninit;

// Named by its path so that the fuzz target, which compiles this file on its own, finds it too.
#[path = "pillow/jpeg.rs"]
pub mod jpeg;

/// Whether `Image.open` refuses a picture of this size as a decompression bomb: more than twice
/// `Image.MAX_IMAGE_PIXELS`, a quarter of a GiB of 24-bit pixels.
#[must_use]
pub fn bomb(width: u32, height: u32) -> bool {
    const MAX_IMAGE_PIXELS: u64 = 1024 * 1024 * 1024 / 4 / 3;
    u64::from(width.max(1)) * u64::from(height.max(1)) > 2 * MAX_IMAGE_PIXELS
}

/// Fractional bits of Pillow's resampling coefficients.
const PRECISION_BITS: u32 = 22;

/// The size `Image.thumbnail` gives a picture to fit `edge` by `edge`; none where it fits.
#[must_use]
pub fn thumbnail_size(width: u32, height: u32, edge: u32) -> Option<(u32, u32)> {
    if edge >= width && edge >= height {
        return None;
    }
    let aspect = f64::from(width) / f64::from(height);
    let side = f64::from(edge);
    let round_aspect = |number: f64, key: &dyn Fn(f64) -> f64| -> u32 {
        let (floor, ceil) = (number.floor(), number.ceil());
        let chosen = if key(ceil) < key(floor) { ceil } else { floor };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a size"
        )]
        let chosen = chosen as u32;
        chosen.max(1)
    };
    Some(if 1.0 >= aspect {
        (
            round_aspect(side * aspect, &|n| (aspect - n / side).abs()),
            edge,
        )
    } else {
        (
            edge,
            round_aspect(side / aspect, &|n| {
                if n == 0.0 {
                    0.0
                } else {
                    (aspect - side / n).abs()
                }
            }),
        )
    })
}

fn bicubic(x: f64) -> f64 {
    const A: f64 = -0.5;
    let x = x.abs();
    if x < 1.0 {
        ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0
    } else if x < 2.0 {
        (((x - 5.0) * x + 8.0) * x - 4.0) * A
    } else {
        0.0
    }
}

/// Each output pixel's first source pixel and its weights, as Pillow's `precompute_coeffs` and
/// `normalize_coeffs_8bpc` make them.
fn coefficients(in_size: u32, out_size: u32) -> Vec<(usize, Vec<i64>)> {
    let scale = f64::from(in_size) / f64::from(out_size);
    let filter_scale = scale.max(1.0);
    let support = 2.0 * filter_scale;
    (0..out_size)
        .map(|xx| {
            let center = (f64::from(xx) + 0.5) * scale;
            #[expect(clippy::cast_possible_truncation, reason = "C's (int) of a double")]
            let first = ((center - support + 0.5) as i64).max(0);
            #[expect(clippy::cast_possible_truncation, reason = "C's (int) of a double")]
            let last = ((center + support + 0.5) as i64).min(i64::from(in_size));
            #[expect(clippy::cast_precision_loss, reason = "a pixel's index")]
            let weights: Vec<f64> = (first..last)
                .map(|x| bicubic((x as f64 - center + 0.5) / filter_scale))
                .collect();
            let total: f64 = weights.iter().sum();
            let fixed = weights
                .iter()
                .map(|weight| {
                    let weight = if total == 0.0 {
                        *weight
                    } else {
                        weight / total
                    };
                    let scaled = weight * f64::from(1_u32 << PRECISION_BITS);
                    #[expect(clippy::cast_possible_truncation, reason = "C's (int) of a double")]
                    let fixed = if weight < 0.0 {
                        (scaled - 0.5) as i64
                    } else {
                        (scaled + 0.5) as i64
                    };
                    fixed
                })
                .collect();
            (usize::try_from(first).unwrap_or_default(), fixed)
        })
        .collect()
}

fn clip8(sum: i64) -> u8 {
    u8::try_from((sum >> PRECISION_BITS).clamp(0, 255)).unwrap_or(u8::MAX)
}

fn muldiv255(value: u8, alpha: u8) -> u8 {
    let product = u32::from(value) * u32::from(alpha) + 128;
    u8::try_from(((product >> 8) + product) >> 8).unwrap_or(u8::MAX)
}

/// RGBA pixels made `width` by `height`, as Pillow's `resize` with its bicubic filter makes
/// them of an RGBA picture.
#[must_use]
pub fn resize(pixels: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let in_width = from.0 as usize;
    let premultiplied: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| {
            let alpha = pixel[3];
            [
                muldiv255(pixel[0], alpha),
                muldiv255(pixel[1], alpha),
                muldiv255(pixel[2], alpha),
                alpha,
            ]
        })
        .collect();
    let horizontal = coefficients(from.0, to.0);
    let vertical = coefficients(from.1, to.1);
    let first_row = vertical.first().map_or(0, |(first, _)| *first);
    let last_row = vertical
        .last()
        .map_or(0, |(first, weights)| first + weights.len());
    let out_width = to.0 as usize;
    let mut rows = vec![0_u8; out_width * 4 * (last_row - first_row)];
    let horizontal_needed = to.0 != from.0;
    for (row, target) in (first_row..last_row).zip(rows.chunks_exact_mut(out_width * 4)) {
        let source = &premultiplied[row * in_width * 4..(row + 1) * in_width * 4];
        if !horizontal_needed {
            target.copy_from_slice(source);
            continue;
        }
        for ((first, weights), pixel) in horizontal.iter().zip(target.as_chunks_mut::<4>().0) {
            for (band, value) in pixel.iter_mut().enumerate() {
                let mut sum = 1_i64 << (PRECISION_BITS - 1);
                for (offset, weight) in weights.iter().enumerate() {
                    sum += i64::from(source[(first + offset) * 4 + band]) * weight;
                }
                *value = clip8(sum);
            }
        }
    }
    let mut out = vec![0_u8; out_width * 4 * to.1 as usize];
    if to.1 == from.1 && first_row == 0 {
        let length = out.len();
        out.copy_from_slice(&rows[..length]);
    } else {
        let stride = out_width * 4;
        for ((first, weights), target) in vertical.iter().zip(out.chunks_exact_mut(stride)) {
            let first = first - first_row;
            for (index, value) in target.iter_mut().enumerate() {
                let mut sum = 1_i64 << (PRECISION_BITS - 1);
                for (offset, weight) in weights.iter().enumerate() {
                    sum += i64::from(rows[(first + offset) * stride + index]) * weight;
                }
                *value = clip8(sum);
            }
        }
    }
    for pixel in out.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for band in &mut pixel[..3] {
                *band = u8::try_from((255 * u32::from(*band) / alpha).min(255)).unwrap_or(u8::MAX);
            }
        }
    }
    out
}

fn distance(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .map(|byte| {
            u64::from(if *byte < 128 {
                *byte
            } else {
                byte.wrapping_neg()
            })
        })
        .sum()
}

/// The rows of a picture, each behind the filter Pillow picks for it.
fn filtered(pixels: &[u8], width: usize) -> Vec<u8> {
    const BPP: usize = 4;
    let stride = width * BPP;
    let mut out = Vec::with_capacity(pixels.len() + pixels.len() / stride.max(1));
    let zero = vec![0_u8; stride];
    let mut previous: &[u8] = &zero;
    for row in pixels.chunks_exact(stride) {
        let left = |index: usize| if index >= BPP { row[index - BPP] } else { 0 };
        let mut chosen = (0_u8, row.to_vec());
        let mut best = distance(row);
        let mut consider = |kind: u8, candidate: Vec<u8>, best: &mut u64| {
            let score = distance(&candidate);
            if score < *best {
                *best = score;
                chosen = (kind, candidate);
            }
        };
        if best > 0 {
            let up = row
                .iter()
                .zip(previous)
                .map(|(byte, above)| byte.wrapping_sub(*above))
                .collect();
            consider(2, up, &mut best);
        }
        if best > 0 {
            let sub = (0..stride)
                .map(|index| row[index].wrapping_sub(left(index)))
                .collect();
            consider(1, sub, &mut best);
        }
        if best > 0 {
            let paeth = (0..stride)
                .map(|index| {
                    let (a, b) = (i16::from(left(index)), i16::from(previous[index]));
                    let c = if index >= BPP {
                        i16::from(previous[index - BPP])
                    } else {
                        0
                    };
                    let guess = a + b - c;
                    let (pa, pb, pc) = ((guess - a).abs(), (guess - b).abs(), (guess - c).abs());
                    let predicted = if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    };
                    row[index].wrapping_sub(u8::try_from(predicted).unwrap_or_default())
                })
                .collect();
            consider(4, paeth, &mut best);
        }
        out.push(chosen.0);
        out.extend_from_slice(&chosen.1);
        previous = row;
    }
    out
}

unsafe extern "C" fn allocate(
    _: libz_sys::voidpf,
    items: libz_sys::uInt,
    size: libz_sys::uInt,
) -> libz_sys::voidpf {
    // SAFETY: calloc takes any counts and answers null where it cannot.
    unsafe { libc::calloc(items as libc::size_t, size as libc::size_t) }
}

unsafe extern "C" fn release(_: libz_sys::voidpf, address: libz_sys::voidpf) {
    // SAFETY: zlib frees only what `allocate` gave it.
    unsafe { libc::free(address) }
}

/// Data deflated by zlib as Pillow's PNG encoder deflates it.
///
/// # Errors
///
/// zlib refused the stream, or the data is past what one call takes.
pub fn deflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let length =
        libz_sys::uInt::try_from(data.len()).map_err(|_| "The picture is too large.".to_owned())?;
    let mut stream = MaybeUninit::<libz_sys::z_stream>::zeroed();
    // SAFETY: a zeroed stream with its allocator set is what deflateInit2_ initializes; the
    // pointers given point into `data` and `out`, which outlive every call on the stream.
    unsafe {
        let pointer = stream.as_mut_ptr();
        std::ptr::addr_of_mut!((*pointer).zalloc).write(allocate);
        std::ptr::addr_of_mut!((*pointer).zfree).write(release);
        let size =
            libc::c_int::try_from(std::mem::size_of::<libz_sys::z_stream>()).unwrap_or_default();
        if libz_sys::deflateInit2_(
            pointer,
            6,
            libz_sys::Z_DEFLATED,
            15,
            9,
            libz_sys::Z_FILTERED,
            libz_sys::zlibVersion(),
            size,
        ) != libz_sys::Z_OK
        {
            return Err("zlib refused the stream.".into());
        }
        let bound = libz_sys::deflateBound(pointer, libz_sys::uLong::from(length));
        let mut out = vec![0_u8; usize::try_from(bound).unwrap_or(usize::MAX)];
        (*pointer).next_in = data.as_ptr().cast_mut();
        (*pointer).avail_in = length;
        (*pointer).next_out = out.as_mut_ptr();
        (*pointer).avail_out = libz_sys::uInt::try_from(out.len()).unwrap_or(libz_sys::uInt::MAX);
        let status = libz_sys::deflate(pointer, libz_sys::Z_FINISH);
        let written = usize::try_from((*pointer).total_out).unwrap_or_default();
        libz_sys::deflateEnd(pointer);
        if status != libz_sys::Z_STREAM_END {
            return Err("zlib did not finish the stream.".into());
        }
        out.truncate(written);
        Ok(out)
    }
}

/// zlib's CRC-32 of `parts` one after another, PNG's chunk checksum and a zip member's.
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc: libz_sys::uLong = 0;
    for piece in parts.iter().flat_map(|part| part.chunks(1 << 30)) {
        let length = libz_sys::uInt::try_from(piece.len()).unwrap_or_default();
        // SAFETY: zlib reads `length` bytes from the start of `piece`, which holds that many.
        crc = unsafe { libz_sys::crc32(crc, piece.as_ptr(), length) };
    }
    u32::try_from(crc).unwrap_or_default()
}

/// Whether a PNG holds together as Pillow's `open` and `verify` read it, which an uploaded
/// brand picture has to (`Image.verify` reads nothing of the other formats): from the signature
/// on, chunks whose type is four letters, digits, or underscores, each whole with a matching
/// checksum, ancillary ones too, up to an `IEND` chunk, whose own checksum Pillow does not read,
/// nor what follows it.
#[must_use]
pub fn png_verifies(data: &[u8]) -> bool {
    chunks_hold(data, &[b"IEND"])
}

/// Whether the chunks before a PNG's image data hold together as Pillow's `open` reads them,
/// which an uploaded icon has to: as [`png_verifies`], up to the first `IDAT`, `fdAT`, or `IEND`.
#[must_use]
pub fn png_opens(data: &[u8]) -> bool {
    chunks_hold(data, &[b"IDAT", b"fdAT", b"IEND"])
}

/// Whether the chunks after a PNG's image data read as Pillow's `load_end` reads them: each
/// chunk up to `IEND` whole, its checksum unread; a header cut short or a type that is no name
/// ends the read, a chunk whose length runs past the end refuses the picture.
#[must_use]
pub fn png_tail_holds(data: &[u8]) -> bool {
    let Some(mut rest) = data.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    let mut past_image = false;
    while let Some((head, after)) = rest.split_first_chunk::<8>() {
        let kind = &head[4..];
        if !kind
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            || kind == b"IEND"
        {
            return true;
        }
        let length = usize::try_from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]))
            .unwrap_or(usize::MAX);
        let image = kind == b"IDAT";
        if past_image && !image && after.len() < length {
            return false;
        }
        past_image |= image;
        let Some(after) = after.get(length.saturating_add(4)..) else {
            return true;
        };
        rest = after;
    }
    true
}

/// Whether a PNG's chunks hold together up to the first of `ends`, which is not read.
fn chunks_hold(data: &[u8], ends: &[&[u8; 4]]) -> bool {
    let Some(mut rest) = data.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    loop {
        let Some((head, after)) = rest.split_first_chunk::<8>() else {
            return false;
        };
        let kind = &head[4..];
        if !kind
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        {
            return false;
        }
        if ends.iter().any(|end| end.as_slice() == kind) {
            return true;
        }
        let length = usize::try_from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]))
            .unwrap_or(usize::MAX);
        let Some((body, after)) = after.split_at_checked(length) else {
            return false;
        };
        let Some((checksum, after)) = after.split_first_chunk::<4>() else {
            return false;
        };
        if crc32(&[kind, body]) != u32::from_be_bytes(*checksum) {
            return false;
        }
        rest = after;
    }
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap_or_default().to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&[&out[start..]]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// RGBA pixels as the PNG Pillow saves of them.
///
/// # Errors
///
/// zlib could not deflate them.
pub fn png(pixels: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let compressed = deflate(&filtered(pixels, width as usize))?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &header);
    let block = (width as usize * 4).max(65_536);
    for part in compressed.chunks(block) {
        chunk(&mut out, *b"IDAT", part);
    }
    if compressed.is_empty() {
        chunk(&mut out, *b"IDAT", &[]);
    }
    chunk(&mut out, *b"IEND", &[]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_keep_the_aspect_as_pillow_rounds_it() {
        assert_eq!(thumbnail_size(256, 256, 192), Some((192, 192)));
        assert_eq!(thumbnail_size(301, 173, 192), Some((192, 110)));
        assert_eq!(thumbnail_size(800, 400, 192), Some((192, 96)));
        assert_eq!(thumbnail_size(10, 4000, 192), Some((1, 192)));
        assert_eq!(thumbnail_size(150, 90, 192), None);
    }

    #[test]
    fn an_upload_is_the_png_pillow_makes_of_it() {
        let logo = include_bytes!("../../../tests/parity/fixtures/logo.png");
        let png = crate::logos::to_png(logo, 192).expect("a picture");
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &png);
        let hex: String = hash
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            (png.len(), hex.as_str()),
            (
                4862,
                "28d5078222de773a7ac9610fa0f078f17fee39ad2f3623787ccd8f4ff44f019a"
            )
        );
    }

    #[test]
    fn every_format_an_upload_may_be_is_kept_as_pillow_keeps_it() {
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pictures");
        let expected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(folder.join("pngs.json")).expect("the fixture"))
                .expect("JSON");
        let expected = expected.as_object().expect("an object");
        assert_eq!(expected.len(), 7);
        for (name, kept) in expected {
            let data = std::fs::read(folder.join(name)).expect("a picture");
            let png = crate::logos::to_png(&data, 192).expect("a PNG");
            let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &png);
            let hex: String = hash
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(
                (serde_json::json!(png.len()), serde_json::json!(hex)),
                (kept["length"].clone(), kept["sha256"].clone()),
                "{name}"
            );
        }
    }

    #[test]
    fn the_checksum_is_png_s() {
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
    }
}
