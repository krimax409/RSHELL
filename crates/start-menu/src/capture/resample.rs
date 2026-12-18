//! Streaming separable downsampling for premultiplied Wayland BGRA captures.
//!
//! Match the sample centres, weights, vertical-before-horizontal arithmetic and
//! rounding of image 0.25's Triangle/Lanczos3 resize. Unlike that implementation,
//! only one vertically filtered row is materialized at a time.

use std::ops::Range;

#[derive(Clone, Copy)]
pub(super) enum Filter {
    Triangle,
    Lanczos3,
}

impl Filter {
    fn support(self) -> f32 {
        match self {
            Self::Triangle => 1.,
            Self::Lanczos3 => 3.,
        }
    }

    fn sample(self, x: f32) -> f32 {
        fn sinc(x: f32) -> f32 {
            if x == 0. {
                1.
            } else {
                let t = x * std::f32::consts::PI;
                t.sin() / t
            }
        }

        match self {
            Self::Triangle if x.abs() < 1. => 1. - x.abs(),
            Self::Lanczos3 if x.abs() < 3. => sinc(x) * sinc(x / 3.),
            _ => 0.,
        }
    }
}

struct Axis {
    input: usize,
    ratio: f32,
    scale: f32,
    support: f32,
    filter: Filter,
}

impl Axis {
    fn new(input: usize, output: usize, filter: Filter) -> Self {
        let ratio = input as f32 / output as f32;
        let scale = ratio.max(1.);
        Self {
            input,
            ratio,
            scale,
            support: filter.support() * scale,
            filter,
        }
    }

    fn weights(&self, out: usize, weights: &mut Vec<f32>) -> usize {
        let center = (out as f32 + 0.5) * self.ratio;
        // The casts saturate negative bounds at zero, then clamp to a
        // nonempty interval of source samples.
        let first = ((center - self.support).floor() as usize).min(self.input - 1);
        let last = ((center + self.support).ceil() as usize).clamp(first + 1, self.input);
        let center = center - 0.5;
        let mut total = 0.;
        weights.clear();
        for sample in first..last {
            let weight = self.filter.sample((sample as f32 - center) / self.scale);
            weights.push(weight);
            total += weight;
        }
        for weight in weights {
            *weight /= total;
        }
        first
    }
}

struct TapSpan {
    source: usize,
    weights: Range<usize>,
}

/// Downsample without changing channel order or undoing premultiplication.
/// Scratch is O(source width + target width + source height), not a 4×f32 image.
pub(super) fn resize(
    source: &[u8],
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    filter: Filter,
) -> Option<Vec<u8>> {
    if out_width == 0 || out_height == 0 || out_width > width || out_height > height {
        return None;
    }
    let (width, height) = (width as usize, height as usize);
    let (out_width, out_height) = (out_width as usize, out_height as usize);
    let stride = width.checked_mul(4)?;
    let source = source.get(..stride.checked_mul(height)?)?;
    if (out_width, out_height) == (width, height) {
        return Some(source.to_vec());
    }
    let out_stride = out_width.checked_mul(4)?;
    let mut output = vec![0; out_stride.checked_mul(out_height)?];
    let x_axis = Axis::new(width, out_width, filter);
    let y_axis = Axis::new(height, out_height, filter);
    let mut weights = Vec::new();
    let mut x_weights = Vec::new();
    let mut spans = Vec::with_capacity(out_width);
    for x in 0..out_width {
        let source = x_axis.weights(x, &mut weights);
        let offset = x_weights.len();
        x_weights.extend_from_slice(&weights);
        spans.push(TapSpan {
            source,
            weights: offset..x_weights.len(),
        });
    }

    let mut filtered_row = vec![[0.0_f32; 4]; width];
    for (y, out) in output.chunks_exact_mut(out_stride).enumerate() {
        let first = y_axis.weights(y, &mut weights);
        let window = source[first * stride..(first + weights.len()) * stride]
            .as_chunks::<4>()
            .0;
        // Keep four channel sums local for the full vertical tap span, then
        // write the pixel once. Repeatedly rewriting a full 4K accumulator
        // row was noticeably slower for wide kernels such as Lanczos3.
        for (x, dst) in filtered_row.iter_mut().enumerate() {
            let mut value = [0.0_f32; 4];
            for (&weight, src) in weights.iter().zip(window[x..].iter().step_by(width)) {
                for channel in 0..4 {
                    value[channel] += src[channel] as f32 * weight;
                }
            }
            *dst = value;
        }

        for (dst, span) in out.as_chunks_mut::<4>().0.iter_mut().zip(&spans) {
            let mut value = [0.0_f32; 4];
            for (&weight, src) in x_weights[span.weights.clone()]
                .iter()
                .zip(&filtered_row[span.source..])
            {
                for channel in 0..4 {
                    value[channel] += src[channel] * weight;
                }
            }
            *dst = value.map(|channel| channel.clamp(0., 255.).round() as u8);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba, imageops};

    #[test]
    fn streaming_matches_reference_pixels() {
        for (width, height, out_width, out_height) in [
            (1, 25, 1, 13),
            (25, 1, 13, 1),
            (13, 9, 7, 5),
            (31, 49, 9, 17),
            (17, 15, 17, 11),
            (17, 15, 13, 15),
            (2048, 1, 2047, 1),
            (320, 180, 39, 22),
            (9, 11, 1, 1),
            (9, 11, 9, 11),
        ] {
            let mut rng = 43_u32;
            let source: Vec<_> = (0..width * height * 4)
                .map(|_| {
                    rng ^= rng << 13;
                    rng ^= rng >> 17;
                    rng ^= rng << 5;
                    rng as u8
                })
                .collect();
            let input =
                ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, source.as_slice()).unwrap();
            for (ours, reference) in [
                (Filter::Triangle, imageops::FilterType::Triangle),
                (Filter::Lanczos3, imageops::FilterType::Lanczos3),
            ] {
                let expected =
                    imageops::resize(&input, out_width, out_height, reference).into_raw();
                assert_eq!(
                    resize(&source, width, height, out_width, out_height, ours).unwrap(),
                    expected,
                    "{width}×{height} → {out_width}×{out_height}, {reference:?}"
                );
            }
        }
    }

    #[test]
    fn rejects_invalid_buffers_before_sampling() {
        assert!(resize(&[0; 31], 4, 2, 2, 1, Filter::Triangle).is_none());
        assert!(resize(&[0; 32], 4, 2, 0, 1, Filter::Triangle).is_none());
        assert!(resize(&[0; 32], 4, 2, 5, 1, Filter::Triangle).is_none());
    }
}
