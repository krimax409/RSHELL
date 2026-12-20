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

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod accum {
    use std::arch::x86_64::{
        __m128, _mm_add_ps, _mm_cvtepi32_ps, _mm_cvtsi32_si128, _mm_mul_ps, _mm_set1_ps,
        _mm_setr_ps, _mm_setzero_ps, _mm_setzero_si128, _mm_unpacklo_epi8, _mm_unpacklo_epi16,
    };

    pub(super) struct Acc(__m128);

    impl Acc {
        #[inline(always)]
        pub(super) fn zero() -> Self {
            // SAFETY: SSE2 is a baseline feature of x86_64.
            Self(unsafe { _mm_setzero_ps() })
        }

        #[inline(always)]
        pub(super) fn bytes(&mut self, src: [u8; 4], weight: f32) {
            // SAFETY: baseline SSE2; all inputs are register values. Load
            // BGRA into the low 32 bits and zero-extend each lane before conversion.
            unsafe {
                let v = _mm_cvtsi32_si128(i32::from_le_bytes(src));
                let z = _mm_setzero_si128();
                let wide = _mm_unpacklo_epi16(_mm_unpacklo_epi8(v, z), z);
                self.0 = _mm_add_ps(
                    self.0,
                    _mm_mul_ps(_mm_cvtepi32_ps(wide), _mm_set1_ps(weight)),
                );
            }
        }

        #[inline(always)]
        pub(super) fn floats(&mut self, src: [f32; 4], weight: f32) {
            // SAFETY: baseline SSE/SSE2, no memory access through raw pointers.
            // Separate mul/add match the scalar tap arithmetic, without FMA.
            unsafe {
                let v = _mm_setr_ps(src[0], src[1], src[2], src[3]);
                self.0 = _mm_add_ps(self.0, _mm_mul_ps(v, _mm_set1_ps(weight)));
            }
        }

        #[inline(always)]
        pub(super) fn lanes(self) -> [f32; 4] {
            // SAFETY: equal-sized values with four f32 lanes in array order;
            // both types accept every bit pattern. The documented `__m128`
            // layout guarantees the same element order with no padding.
            // This is a by-value conversion, so differing alignment is immaterial.
            unsafe { std::mem::transmute(self.0) }
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
mod accum {
    pub(super) struct Acc([f32; 4]);

    impl Acc {
        pub(super) fn zero() -> Self {
            Self([0.; 4])
        }
        pub(super) fn bytes(&mut self, src: [u8; 4], weight: f32) {
            self.floats(src.map(f32::from), weight);
        }
        pub(super) fn floats(&mut self, src: [f32; 4], weight: f32) {
            for (dst, value) in self.0.iter_mut().zip(src) {
                *dst += value * weight;
            }
        }
        pub(super) fn lanes(self) -> [f32; 4] {
            self.0
        }
    }
}

struct TapSpan {
    source: usize,
    weights: Range<usize>,
}

// Keep the arithmetic and accumulation order identical in the one-shot
// and streaming paths; this helper does not retain anything between frames.
struct Taps {
    spans: Vec<TapSpan>,
    weights: Vec<f32>,
}

impl Taps {
    fn new(axis: Axis, count: usize, current: &mut Vec<f32>) -> Self {
        let mut table = Self {
            spans: Vec::with_capacity(count),
            weights: Vec::new(),
        };
        for out in 0..count {
            let source = axis.weights(out, current);
            let start = table.weights.len();
            table.weights.extend_from_slice(current);
            table.spans.push(TapSpan {
                source,
                weights: start..table.weights.len(),
            });
        }
        table
    }
}

#[inline]
fn vertical_pixel(window: &[[u8; 4]], weights: &[f32], width: usize, x: usize) -> [f32; 4] {
    let mut value = accum::Acc::zero();
    for (&weight, src) in weights.iter().zip(window[x..].iter().step_by(width)) {
        value.bytes(*src, weight);
    }
    value.lanes()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn vertical_avx2_pairs(row: &mut [[f32; 4]], window: &[[u8; 4]], weights: &[f32]) {
    use std::arch::x86_64::{
        _mm_cvtsi64_si128, _mm256_add_ps, _mm256_cvtepi32_ps, _mm256_cvtepu8_epi32, _mm256_mul_ps,
        _mm256_set1_ps, _mm256_setzero_ps, _mm256_storeu_ps,
    };
    let width = row.len();
    let (pairs, tail) = row.as_chunks_mut::<2>();
    for (i, dst) in pairs.iter_mut().enumerate() {
        let start = i * 2;
        let mut sum = _mm256_setzero_ps();
        for (src, weight) in window.chunks_exact(width).zip(weights) {
            let [a, b] = [src[start], src[start + 1]];
            let data = _mm_cvtsi64_si128(i64::from_le_bytes([
                a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3],
            ]));
            let lanes = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(data));
            let weighted = _mm256_mul_ps(lanes, _mm256_set1_ps(*weight));
            sum = _mm256_add_ps(sum, weighted);
        }
        // SAFETY: dst is exactly two contiguous [f32; 4], owned by this
        // mutable iterator; storeu allows any alignment.
        unsafe { _mm256_storeu_ps(dst.as_mut_ptr().cast::<f32>(), sum) };
    }
    if let Some(last) = tail.first_mut() {
        *last = vertical_pixel(window, weights, width, width - 1);
    }
}

#[inline]
fn sample_row(
    output: &mut [u8],
    filtered_row: &mut [[f32; 4]],
    window: &[[u8; 4]],
    vertical: &[f32],
    horizontal: &Taps,
    vector_pairs: bool,
) {
    // AVX2 is only a way to accumulate two independent pixels at a time.
    // Keep multiply and add separate and each tap's order unchanged.
    #[cfg(target_arch = "x86_64")]
    if vector_pairs {
        // SAFETY: resize enables this path only after CPU feature detection.
        unsafe { vertical_avx2_pairs(filtered_row, window, vertical) };
    } else {
        let width = filtered_row.len();
        for (x, dst) in filtered_row.iter_mut().enumerate() {
            *dst = vertical_pixel(window, vertical, width, x);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = vector_pairs;
        let width = filtered_row.len();
        for (x, dst) in filtered_row.iter_mut().enumerate() {
            *dst = vertical_pixel(window, vertical, width, x);
        }
    }
    for (dst, span) in output
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&horizontal.spans)
    {
        let mut value = accum::Acc::zero();
        for (&weight, src) in horizontal.weights[span.weights.clone()]
            .iter()
            .zip(&filtered_row[span.source..])
        {
            value.floats(*src, weight);
        }
        *dst = value
            .lanes()
            .map(|channel| channel.clamp(0., 255.).round() as u8);
    }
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
    let mut weights = Vec::new();
    let horizontal = Taps::new(Axis::new(width, out_width, filter), out_width, &mut weights);
    let y_axis = Axis::new(height, out_height, filter);
    #[cfg(target_arch = "x86_64")]
    let vector_pairs = width >= 256 && std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let vector_pairs = false;
    let mut filtered_row = vec![[0.0_f32; 4]; width];
    for (y, out) in output.chunks_exact_mut(out_stride).enumerate() {
        let first = y_axis.weights(y, &mut weights);
        let window = source[first * stride..(first + weights.len()) * stride]
            .as_chunks::<4>()
            .0;
        sample_row(
            out,
            &mut filtered_row,
            window,
            &weights,
            &horizontal,
            vector_pairs,
        );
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

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_vertical_pairs_match_original_sums_including_odd_tail() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        for width in [1, 2, 3, 31, 448, 513] {
            let weights = [-0.025, 0.125, 0.8, 0.125, -0.025];
            let window = (0..width * weights.len())
                .map(|i| {
                    [
                        i.wrapping_mul(123) as u8,
                        (i >> 2) as u8,
                        (i % 23) as u8,
                        (i % 5) as u8,
                    ]
                })
                .collect::<Vec<_>>();
            let scalar = (0..width)
                .map(|x| vertical_pixel(&window, &weights, width, x))
                .collect::<Vec<_>>();
            let mut paired = vec![[0.0; 4]; width];
            // SAFETY: AVX2 has been checked and input covers all five rows.
            unsafe { vertical_avx2_pairs(&mut paired, &window, &weights) };
            assert_eq!(paired, scalar, "width {width}");
        }
    }

    #[test]
    fn large_odd_fractional_resize_matches_image_oracle_after_dispatch() {
        let (w, h, ow, oh) = (513, 93, 307, 61);
        let mut seed = 0x791b91u32;
        let mut source = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h * 4 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            source.push(seed as u8);
        }
        let image = image::RgbaImage::from_raw(w as u32, h as u32, source.clone()).unwrap();
        for (ours, reference) in [
            (Filter::Triangle, image::imageops::FilterType::Triangle),
            (Filter::Lanczos3, image::imageops::FilterType::Lanczos3),
        ] {
            let expected = image::imageops::resize(&image, ow, oh, reference).into_raw();
            assert_eq!(
                resize(&source, w as u32, h as u32, ow, oh, ours).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn rejects_invalid_buffers_before_sampling() {
        assert!(resize(&[0; 31], 4, 2, 2, 1, Filter::Triangle).is_none());
        assert!(resize(&[0; 32], 4, 2, 0, 1, Filter::Triangle).is_none());
        assert!(resize(&[0; 32], 4, 2, 5, 1, Filter::Triangle).is_none());
    }
}
