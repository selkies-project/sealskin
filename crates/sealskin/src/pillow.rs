// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pictures as Pillow makes them, byte for byte: what the Python server's `logos.to_png` writes
//! of an uploaded picture once it is RGBA pixels.
//!
//! A picture larger than its box is made smaller as `Image.thumbnail` does: the size keeps the
//! aspect as Pillow rounds it, the pixels are premultiplied by their alpha, averaged over blocks
//! first where the picture is more than twice its box (`reducing_gap`), resampled with Pillow's
//! bicubic filter in its fixed-point arithmetic (22 fractional bits, a horizontal pass over the
//! rows the vertical one reads, then the vertical pass, or the vertical pass first where the
//! height shrinks more), and unpremultiplied. The PNG is
//! Pillow's: `IHDR`, the rows each under the filter of the least sum of distances from zero
//! (none, up, sub, Paeth, in that order, a tie keeping the earlier), deflated by zlib itself at
//! level 6 with `memLevel` 9 and `Z_FILTERED` into `IDAT` chunks of 64 KiB, and `IEND`. JPEG
//! files are read and written as Pillow reads and writes them ([`jpeg`]).

use std::mem::MaybeUninit;
use std::sync::LazyLock;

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

/// The size `Image.thumbnail` gives a picture to fit within `bounds`; none where it fits.
#[must_use]
pub fn thumbnail_size(width: u32, height: u32, bounds: (u32, u32)) -> Option<(u32, u32)> {
    let (x, y) = bounds;
    if x >= width && y >= height {
        return None;
    }
    let aspect = f64::from(width) / f64::from(height);
    let (x, y) = (f64::from(x), f64::from(y));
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
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the bounds given"
    )]
    Some(if x / y >= aspect {
        (
            round_aspect(y * aspect, &|n| (aspect - n / y).abs()),
            y as u32,
        )
    } else {
        (
            x as u32,
            round_aspect(x / aspect, &|n| {
                if n == 0.0 {
                    0.0
                } else {
                    (aspect - x / n).abs()
                }
            }),
        )
    })
}

/// A resampling filter of Pillow's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// `Resampling.BICUBIC`, `thumbnail`'s default.
    Bicubic,
    /// `Resampling.LANCZOS`.
    Lanczos,
}

impl Filter {
    fn support(self) -> f64 {
        match self {
            Self::Bicubic => 2.0,
            Self::Lanczos => 3.0,
        }
    }

    fn weight(self, x: f64) -> f64 {
        match self {
            Self::Bicubic => bicubic(x),
            Self::Lanczos => lanczos(x),
        }
    }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        return 1.0;
    }
    let x = x * std::f64::consts::PI;
    x.sin() / x
}

fn lanczos(x: f64) -> f64 {
    if (-3.0..3.0).contains(&x) {
        sinc(x) * sinc(x / 3.0)
    } else {
        0.0
    }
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

/// Each output pixel's first source pixel and its weights over the source span `from` to `to`,
/// as Pillow's `precompute_coeffs` makes them.
fn weights(
    filter: Filter,
    in_size: usize,
    from: f32,
    to: f32,
    out_size: usize,
) -> Vec<(usize, Vec<f64>)> {
    #[expect(clippy::cast_precision_loss, reason = "a picture's size")]
    let scale = f64::from(to - from) / out_size as f64;
    let filter_scale = scale.max(1.0);
    let support = filter.support() * filter_scale;
    let inverse = 1.0 / filter_scale;
    (0..out_size)
        .map(|xx| {
            #[expect(clippy::cast_precision_loss, reason = "a pixel's index")]
            let center = f64::from(from) + (xx as f64 + 0.5) * scale;
            #[expect(clippy::cast_possible_truncation, reason = "C's (int) of a double")]
            let first = ((center - support + 0.5) as i64).max(0);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_possible_wrap,
                reason = "C's (int) of a double; a picture's size"
            )]
            let last = ((center + support + 0.5) as i64).min(in_size as i64);
            #[expect(clippy::cast_precision_loss, reason = "a pixel's index")]
            let mut weights: Vec<f64> = (first..last)
                .map(|x| filter.weight((x as f64 - center + 0.5) * inverse))
                .collect();
            let total: f64 = weights.iter().sum();
            if total != 0.0 {
                for weight in &mut weights {
                    *weight /= total;
                }
            }
            (usize::try_from(first).unwrap_or_default(), weights)
        })
        .collect()
}

/// [`weights`] in Pillow's fixed point (`normalize_coeffs_8bpc`).
fn coefficients(
    filter: Filter,
    in_size: usize,
    from: f32,
    to: f32,
    out_size: usize,
) -> Vec<(usize, Vec<i32>)> {
    weights(filter, in_size, from, to, out_size)
        .into_iter()
        .map(|(first, weights)| {
            let fixed = weights
                .iter()
                .map(|weight| {
                    let scaled = weight * f64::from(1_u32 << PRECISION_BITS);
                    #[expect(clippy::cast_possible_truncation, reason = "C's (int) of a double")]
                    let fixed = if *weight < 0.0 {
                        (scaled - 0.5) as i32
                    } else {
                        (scaled + 0.5) as i32
                    };
                    fixed
                })
                .collect();
            (first, fixed)
        })
        .collect()
}

/// Pillow's `clip8` of a sum of its 32-bit arithmetic.
fn clip8(sum: i32) -> u8 {
    u8::try_from((sum >> PRECISION_BITS).clamp(0, 255)).unwrap_or(u8::MAX)
}

fn muldiv255(value: u8, alpha: u8) -> u8 {
    let product = u32::from(value) * u32::from(alpha) + 128;
    u8::try_from(((product >> 8) + product) >> 8).unwrap_or(u8::MAX)
}

/// The mean of each `scale.0` by `scale.1` block of `B`-band pixels, as Pillow's
/// `ImagingReduce` takes it: the blocks of two, four, and sixteen pixels its own loops average
/// by a shift, every other block and the cut blocks of the last column and row by its single
/// precision reciprocal.
fn reduce<const B: usize>(
    pixels: &[u8],
    from: (usize, usize),
    scale: (usize, usize),
) -> (Vec<u8>, usize, usize) {
    let (width, height) = ((from.0 - 1) / scale.0 + 1, (from.1 - 1) / scale.1 + 1);
    let shift = match scale {
        (1, 2) | (2, 1) => Some(1),
        (2, 2) => Some(2),
        (4, 4) => Some(4),
        _ => None,
    };
    let mean = |count: usize, sum: u32| -> u8 {
        let amend = u32::try_from(count / 2).unwrap_or_default();
        let value = match shift {
            Some(bits) if count == scale.0 * scale.1 => (sum + amend) >> bits,
            _ => {
                #[expect(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "Pillow's division_UINT32, in single precision"
                )]
                let multiplier = (4_294_967_296.0_f32 / (256 * count) as f32) as u32;
                (sum + amend).wrapping_mul(multiplier) >> 24
            }
        };
        u8::try_from(value).unwrap_or(u8::MAX)
    };
    let mut out = vec![0_u8; width * height * B];
    let mut sums = vec![0_u32; width * B];
    for (y, target) in out.chunks_exact_mut(width * B).enumerate() {
        sums.fill(0);
        let rows = y * scale.1..((y + 1) * scale.1).min(from.1);
        let tall = rows.len();
        for row in rows {
            let source = &pixels[row * from.0 * B..(row + 1) * from.0 * B];
            for (x, pixel) in source.as_chunks::<B>().0.iter().enumerate() {
                let sum = &mut sums[x / scale.0 * B..][..B];
                for (total, value) in sum.iter_mut().zip(pixel) {
                    *total += u32::from(*value);
                }
            }
        }
        for (x, (pixel, sum)) in target
            .as_chunks_mut::<B>()
            .0
            .iter_mut()
            .zip(sums.as_chunks::<B>().0)
            .enumerate()
        {
            let wide = (from.0 - x * scale.0).min(scale.0);
            for (value, total) in pixel.iter_mut().zip(sum) {
                *value = mean(wide * tall, *total);
            }
        }
    }
    (out, width, height)
}

/// The horizontal pass of Pillow's `ImagingResampleInner` over the `rows` of `B`-band pixels
/// `width` across, with the weights of [`coefficients`].
fn horizontal<const B: usize>(
    pixels: &[u8],
    width: usize,
    rows: std::ops::Range<usize>,
    weights: &[(usize, Vec<i32>)],
) -> Vec<u8> {
    let out_width = weights.len();
    let mut out = vec![0_u8; out_width * rows.len() * B];
    // Each source row widened once, which every output pixel's kernel then reads several times.
    let mut wide = vec![[0_i32; B]; width];
    for (row, target) in rows.zip(out.chunks_exact_mut(out_width * B)) {
        let source = &pixels[row * width * B..(row + 1) * width * B];
        for (wide, sample) in wide.iter_mut().zip(source.as_chunks::<B>().0) {
            *wide = sample.map(i32::from);
        }
        for ((first, kernel), pixel) in weights.iter().zip(target.as_chunks_mut::<B>().0) {
            let mut sums = [1_i32 << (PRECISION_BITS - 1); B];
            for (sample, weight) in wide[*first..first + kernel.len()].iter().zip(kernel) {
                for (sum, value) in sums.iter_mut().zip(sample) {
                    *sum = sum.wrapping_add(value.wrapping_mul(*weight));
                }
            }
            for (value, sum) in pixel.iter_mut().zip(sums) {
                *value = clip8(sum);
            }
        }
    }
    out
}

/// The vertical pass of Pillow's `ImagingResampleInner` over `B`-band pixels `width` across.
fn vertical<const B: usize>(pixels: &[u8], width: usize, weights: &[(usize, Vec<i32>)]) -> Vec<u8> {
    let stride = width * B;
    let mut out = vec![0_u8; stride * weights.len()];
    let mut sums = vec![0_i32; stride];
    for ((first, kernel), target) in weights.iter().zip(out.chunks_exact_mut(stride)) {
        sums.fill(1_i32 << (PRECISION_BITS - 1));
        for (offset, weight) in kernel.iter().enumerate() {
            let source = &pixels[(first + offset) * stride..][..stride];
            for (sum, value) in sums.iter_mut().zip(source) {
                *sum = sum.wrapping_add(i32::from(*value).wrapping_mul(*weight));
            }
        }
        for (value, sum) in target.iter_mut().zip(&sums) {
            *value = clip8(*sum);
        }
    }
    out
}

/// `B`-band pixels made `to` in size as Pillow's `resize` with `filter` and a `reducing_gap` of
/// 2 makes them: averaged over blocks first where the picture is more than twice the size in a
/// direction, then resampled, the vertical pass first where the height shrinks by more than
/// twice what the width does.
fn resample<const B: usize>(
    pixels: Vec<u8>,
    from: (u32, u32),
    to: (u32, u32),
    filter: Filter,
) -> Vec<u8> {
    let (in_width, in_height) = (from.0 as usize, from.1 as usize);
    let (out_width, out_height) = (to.0 as usize, to.1 as usize);
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Python's int() of a float quotient"
    )]
    let factor = |from: usize, to: usize| ((from as f64 / to as f64 / 2.0) as usize).max(1);
    let scale = (factor(in_width, out_width), factor(in_height, out_height));
    #[expect(
        clippy::cast_precision_loss,
        reason = "Pillow's box, in single precision"
    )]
    let (pixels, in_width, in_height, span) = if scale == (1, 1) {
        let span = (in_width as f32, in_height as f32);
        (pixels, in_width, in_height, span)
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a C float of a Python float"
        )]
        let span = (
            (in_width as f64 / scale.0 as f64) as f32,
            (in_height as f64 / scale.1 as f64) as f32,
        );
        let (reduced, width, height) = reduce::<B>(&pixels, (in_width, in_height), scale);
        (reduced, width, height, span)
    };
    #[expect(clippy::cast_precision_loss, reason = "a picture's size")]
    let need_horizontal = out_width != in_width || span.0 != out_width as f32;
    #[expect(clippy::cast_precision_loss, reason = "a picture's size")]
    let need_vertical = out_height != in_height || span.1 != out_height as f32;
    #[expect(clippy::cast_possible_wrap, reason = "a picture's size")]
    let horizontal_first = !(in_height > out_height
        && (in_height - out_height) as i64 > (in_width as i64 - out_width as i64) * 2);
    let mut rows = coefficients(filter, in_height, 0.0, span.1, out_height);
    let columns = coefficients(filter, in_width, 0.0, span.0, out_width);
    let mut image = pixels;
    let mut width = in_width;
    if horizontal_first {
        if need_horizontal {
            let first = rows.first().map_or(0, |(first, _)| *first);
            let last = rows
                .last()
                .map_or(0, |(first, weights)| first + weights.len());
            image = horizontal::<B>(&image, width, first..last, &columns);
            width = out_width;
            for (row, _) in &mut rows {
                *row -= first;
            }
        }
        if need_vertical {
            image = vertical::<B>(&image, width, &rows);
        }
    } else {
        if need_vertical {
            image = vertical::<B>(&image, width, &rows);
        }
        if need_horizontal {
            image = horizontal::<B>(&image, width, 0..out_height, &columns);
        }
    }
    image
}

/// RGBA pixels made `to` in size, as Pillow's `thumbnail` makes them of an RGBA picture with
/// `filter` and its `reducing_gap` of 2: premultiplied by their alpha, averaged over blocks first
/// where the picture is more than twice the size in a direction, resampled (the vertical pass
/// first where the height shrinks by more than twice what the width does), and unpremultiplied.
#[must_use]
pub fn resize(mut pixels: Vec<u8>, from: (u32, u32), to: (u32, u32), filter: Filter) -> Vec<u8> {
    // `MULDIV255` of every value by every alpha, looked up.
    static PREMULTIPLIED: LazyLock<Box<[u8; 65_536]>> = LazyLock::new(|| {
        let mut table = Box::new([0_u8; 65_536]);
        for alpha in 0..=255_u8 {
            for value in 0..=255_u8 {
                table[usize::from(alpha) << 8 | usize::from(value)] = muldiv255(value, alpha);
            }
        }
        table
    });
    // An opaque picture is its own premultiplied one.
    if pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[3] != 255)
    {
        let table = &**PREMULTIPLIED;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let alpha = usize::from(pixel[3]) << 8;
            for band in &mut pixel[..3] {
                *band = table[(alpha | usize::from(*band)) & 0xffff];
            }
        }
    }
    let mut image = resample::<4>(pixels, from, to, filter);
    for pixel in image.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for band in &mut pixel[..3] {
                *band = u8::try_from((255 * u32::from(*band) / alpha).min(255)).unwrap_or(u8::MAX);
            }
        }
    }
    image
}

/// The pixels of a PNG in the mode Pillow's `open` reads it in (`PngImagePlugin._MODES`):
/// eight-bit samples, the high byte of sixteen-bit ones but in sixteen-bit gray (`I;16`); a
/// transparent colour (`tRNS`) is not applied, as `convert("RGB")` does not apply it.
pub enum Pixels {
    /// `1` and `P`: an index into the palette for each pixel, `1`'s black and white.
    Indexed(Vec<u8>, Vec<[u8; 3]>),
    /// `L`, gray of two and four bits scaled up.
    Gray(Vec<u8>),
    /// `I;16`.
    Gray16(Vec<u16>),
    /// `RGB`.
    Rgb(Vec<u8>),
    /// `RGBA`, and `LA` as the RGBA of its gray.
    Rgba(Vec<u8>),
}

/// A PNG as Pillow opens it, its size and its pixels; none where Pillow refuses its chunks
/// ([`png_opens`], [`png_tail_holds`]) or its size (`Image.open`'s decompression bomb check), or
/// it does not decode.
#[must_use]
pub fn png_pixels(data: &[u8]) -> Option<(u32, u32, Pixels)> {
    if !(png_opens(data) && png_tail_holds(data)) {
        return None;
    }
    let mut decoder = png::Decoder::new_with_limits(
        std::io::Cursor::new(data),
        png::Limits { bytes: usize::MAX },
    );
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    if bomb(width, height) {
        return None;
    }
    // Pillow's palette is black past the entries `PLTE` gives.
    let mut palette = vec![[0_u8; 3]; 256];
    if let Some(given) = reader.info().palette.as_deref() {
        for (entry, color) in palette.iter_mut().zip(given.as_chunks::<3>().0) {
            *entry = *color;
        }
    }
    let mut buffer = vec![0_u8; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(frame.line_size * height as usize);
    let count = width as usize;
    // The samples of rows of one, two, or four bits, which start each on a byte.
    let packed = |bits: usize| -> Vec<u8> {
        let mask = (1_u8 << bits) - 1;
        buffer
            .chunks_exact(frame.line_size)
            .flat_map(|row| {
                (0..count).map(move |index| {
                    let bit = index * bits;
                    (row[bit / 8] >> (8 - bits - bit % 8)) & mask
                })
            })
            .collect()
    };
    // Rows of eight or sixteen bits a sample are whole bytes, without padding.
    let high = || -> Vec<u8> { buffer.iter().step_by(2).copied().collect() };
    use png::{BitDepth, ColorType};
    let pixels = match (frame.color_type, frame.bit_depth) {
        (ColorType::Grayscale, BitDepth::One) => {
            let mut two = vec![[0_u8; 3]; 2];
            two[1] = [255; 3];
            Pixels::Indexed(packed(1), two)
        }
        (ColorType::Grayscale, BitDepth::Two) => {
            Pixels::Gray(packed(2).into_iter().map(|v| v * 85).collect())
        }
        (ColorType::Grayscale, BitDepth::Four) => {
            Pixels::Gray(packed(4).into_iter().map(|v| v * 17).collect())
        }
        (ColorType::Grayscale, BitDepth::Sixteen) => Pixels::Gray16(
            buffer
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect(),
        ),
        (ColorType::Indexed, BitDepth::One) => Pixels::Indexed(packed(1), palette),
        (ColorType::Indexed, BitDepth::Two) => Pixels::Indexed(packed(2), palette),
        (ColorType::Indexed, BitDepth::Four) => Pixels::Indexed(packed(4), palette),
        (ColorType::Indexed, _) => Pixels::Indexed(buffer, palette),
        (ColorType::Grayscale, _) => Pixels::Gray(buffer),
        (ColorType::Rgb, BitDepth::Sixteen) => Pixels::Rgb(high()),
        (ColorType::Rgb, _) => Pixels::Rgb(buffer),
        (ColorType::GrayscaleAlpha, depth) => {
            let pairs = if depth == BitDepth::Sixteen {
                high()
            } else {
                buffer
            };
            Pixels::Rgba(
                pairs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .flat_map(|[gray, alpha]| [*gray, *gray, *gray, *alpha])
                    .collect(),
            )
        }
        (ColorType::Rgba, BitDepth::Sixteen) => Pixels::Rgba(high()),
        (ColorType::Rgba, _) => Pixels::Rgba(buffer),
    };
    Some((width, height, pixels))
}

/// Indices made `to` in size as Pillow's `resize` makes them with `NEAREST`, the filter it takes
/// for `1` and `P` whatever is asked (`ImagingScaleAffine`, its source positions summed up a
/// step at a time in double precision).
fn nearest(indices: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let step = |from: u32, to: u32| f64::from(from) / f64::from(to);
    let positions = |from: u32, to: u32| {
        let step = step(from, to);
        let mut at = step * 0.5;
        (0..to)
            .map(|_| {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "C's (int) of a double"
                )]
                let index = at as usize;
                at += step;
                (index < from as usize).then_some(index)
            })
            .collect::<Vec<_>>()
    };
    let (columns, rows) = (positions(from.0, to.0), positions(from.1, to.1));
    let width = from.0 as usize;
    rows.iter()
        .flat_map(|row| {
            columns.iter().map(move |column| match (row, column) {
                (Some(row), Some(column)) => indices[row * width + column],
                _ => 0,
            })
        })
        .collect()
}

/// Sixteen-bit gray made `to` in size as Pillow's `resize` makes `I;16` (its double-precision
/// passes, `ROUND_UP` and `CLIP16`); none where `reducing_gap` would average blocks first,
/// which `reduce` refuses for `I;16`.
fn resample16(
    pixels: &[u16],
    from: (u32, u32),
    to: (u32, u32),
    filter: Filter,
) -> Option<Vec<u16>> {
    let (in_width, in_height) = (from.0 as usize, from.1 as usize);
    let (out_width, out_height) = (to.0 as usize, to.1 as usize);
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Python's int() of a float quotient"
    )]
    let factor = |from: usize, to: usize| (from as f64 / to as f64 / 2.0) as usize;
    if factor(in_width, out_width) > 1 || factor(in_height, out_height) > 1 {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "a picture's size")]
    let span = (in_width as f32, in_height as f32);
    let need_horizontal = out_width != in_width;
    let need_vertical = out_height != in_height;
    #[expect(clippy::cast_possible_wrap, reason = "a picture's size")]
    let horizontal_first = !(in_height > out_height
        && (in_height - out_height) as i64 > (in_width as i64 - out_width as i64) * 2);
    let mut rows = weights(filter, in_height, 0.0, span.1, out_height);
    let columns = weights(filter, in_width, 0.0, span.0, out_width);
    let round = |sum: f64| -> u16 {
        #[expect(clippy::cast_possible_truncation, reason = "C's ROUND_UP")]
        let rounded = if sum >= 0.0 { sum + 0.5 } else { sum - 0.5 } as i64;
        u16::try_from(rounded.clamp(0, 65_535)).unwrap_or(u16::MAX)
    };
    let horizontal = |image: &[u16], width: usize, rows: std::ops::Range<usize>| -> Vec<u16> {
        rows.flat_map(|row| {
            let source = &image[row * width..(row + 1) * width];
            columns.iter().map(move |(first, kernel)| {
                let mut sum = 0.0;
                for (value, weight) in source[*first..first + kernel.len()].iter().zip(kernel) {
                    sum += f64::from(*value) * weight;
                }
                round(sum)
            })
        })
        .collect()
    };
    let vertical = |image: &[u16], width: usize, rows: &[(usize, Vec<f64>)]| -> Vec<u16> {
        rows.iter()
            .flat_map(|(first, kernel)| {
                (0..width).map(move |column| {
                    let mut sum = 0.0;
                    for (offset, weight) in kernel.iter().enumerate() {
                        sum += f64::from(image[(first + offset) * width + column]) * weight;
                    }
                    round(sum)
                })
            })
            .collect()
    };
    let mut image = pixels.to_vec();
    let mut width = in_width;
    if horizontal_first {
        if need_horizontal {
            let first = rows.first().map_or(0, |(first, _)| *first);
            let last = rows
                .last()
                .map_or(0, |(first, weights)| first + weights.len());
            image = horizontal(&image, width, first..last);
            width = out_width;
            for (row, _) in &mut rows {
                *row -= first;
            }
        }
        if need_vertical {
            image = vertical(&image, width, &rows);
        }
    } else {
        if need_vertical {
            image = vertical(&image, width, &rows);
        }
        if need_horizontal {
            image = horizontal(&image, width, 0..out_height);
        }
    }
    Some(image)
}

/// A PNG's pixels as the RGB of Pillow's `thumbnail(bounds, filter)` and `convert("RGB")`, with
/// their size: `1` and `P` resized nearest, `L`, `RGB`, and `RGBA` as [`resize`] and its kin,
/// `I;16` in sixteen bits and then its low byte where its high one is 0, else white.
///
/// # Errors
///
/// `I;16` more than twice the size of `bounds`, which Pillow's `reduce` refuses.
pub fn thumbnail_rgb(
    pixels: Pixels,
    from: (u32, u32),
    bounds: (u32, u32),
    filter: Filter,
) -> Result<(Vec<u8>, (u32, u32)), String> {
    let size = thumbnail_size(from.0, from.1, bounds);
    let to = size.unwrap_or(from);
    let rgb = match pixels {
        Pixels::Indexed(indices, palette) => {
            let indices = match size {
                Some(to) => nearest(&indices, from, to),
                None => indices,
            };
            indices
                .iter()
                .flat_map(|index| palette[usize::from(*index)])
                .collect()
        }
        Pixels::Gray(gray) => {
            let gray = match size {
                Some(to) => resample::<1>(gray, from, to, filter),
                None => gray,
            };
            gray.iter().flat_map(|value| [*value; 3]).collect()
        }
        Pixels::Gray16(gray) => {
            let gray = match size {
                Some(to) => resample16(&gray, from, to, filter)
                    .ok_or_else(|| "image has wrong mode".to_owned())?,
                None => gray,
            };
            gray.iter()
                .flat_map(|value| {
                    let [high, low] = value.to_be_bytes();
                    [if high == 0 { low } else { 255 }; 3]
                })
                .collect()
        }
        Pixels::Rgb(rgb) => match size {
            Some(to) => resample::<3>(rgb, from, to, filter),
            None => rgb,
        },
        Pixels::Rgba(rgba) => {
            let rgba = match size {
                Some(to) => resize(rgba, from, to, filter),
                None => rgba,
            };
            rgba.as_chunks::<4>()
                .0
                .iter()
                .flat_map(|[red, green, blue, _]| [*red, *green, *blue])
                .collect()
        }
    };
    Ok((rgb, to))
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
    deflate_with(data, 9, libz_sys::Z_FILTERED)
}

/// Data deflated by zlib at level 6 with `mem_level` and `strategy`.
fn deflate_with(
    data: &[u8],
    mem_level: libc::c_int,
    strategy: libc::c_int,
) -> Result<Vec<u8>, String> {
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
            mem_level,
            strategy,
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

/// RGBA pixels as the PNG Pillow saves of them, with the ICC profile a picture carries in an
/// `iCCP` chunk named `ICC Profile` and deflated as Python's `zlib.compress` deflates it.
///
/// # Errors
///
/// zlib could not deflate them.
pub fn png(pixels: &[u8], width: u32, height: u32, icc: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let compressed = deflate(&filtered(pixels, width as usize))?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &header);
    if let Some(icc) = icc.filter(|icc| !icc.is_empty()) {
        let mut profile = b"ICC Profile\0\0".to_vec();
        profile.extend(deflate_with(icc, 8, libz_sys::Z_DEFAULT_STRATEGY)?);
        chunk(&mut out, *b"iCCP", &profile);
    }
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
        assert_eq!(thumbnail_size(256, 256, (192, 192)), Some((192, 192)));
        assert_eq!(thumbnail_size(301, 173, (192, 192)), Some((192, 110)));
        assert_eq!(thumbnail_size(800, 400, (192, 192)), Some((192, 96)));
        assert_eq!(thumbnail_size(10, 4000, (192, 192)), Some((1, 192)));
        assert_eq!(thumbnail_size(150, 90, (192, 192)), None);
        assert_eq!(thumbnail_size(1920, 1080, (640, 2560)), Some((640, 360)));
        assert_eq!(thumbnail_size(1366, 768, (640, 2560)), Some((640, 360)));
        assert_eq!(thumbnail_size(500, 3000, (640, 2560)), Some((427, 2560)));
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
        assert_eq!(expected.len(), 10);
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
    fn a_picture_past_twice_its_box_is_averaged_then_resampled_as_pillow_does() {
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pictures");
        let expected: serde_json::Value = serde_json::from_slice(
            &std::fs::read(folder.join("shrunk.json")).expect("the fixture"),
        )
        .expect("JSON");
        let expected = expected.as_object().expect("an object");
        assert_eq!(expected.len(), 3);
        for (name, kept) in expected {
            let data = std::fs::read(folder.join(name)).expect("a picture");
            let edge = u32::try_from(kept["edge"].as_u64().expect("an edge")).expect("an edge");
            let png = crate::logos::to_png(&data, edge).expect("a PNG");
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
