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

    fn bounds(&self, out: usize) -> Range<usize> {
        let center = (out as f32 + 0.5) * self.ratio;
        // Saturate negative bounds at zero and clamp to a nonempty interval.
        let first = ((center - self.support).floor() as usize).min(self.input - 1);
        let last = ((center + self.support).ceil() as usize).clamp(first + 1, self.input);
        first..last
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

/// Downsample without changing channel order or undoing premultiplication.
/// Scratch is O(source width + target width + source height), not a 4×f32 image.
#[inline(always)]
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
            let mut value = accum::Acc::zero();
            for (&weight, src) in weights.iter().zip(window[x..].iter().step_by(width)) {
                value.bytes(*src, weight);
            }
            *dst = value.lanes();
        }

        for (dst, span) in out.as_chunks_mut::<4>().0.iter_mut().zip(&spans) {
            let mut value = accum::Acc::zero();
            for (&weight, src) in x_weights[span.weights.clone()]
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
    Some(output)
}

/// Buffer-coordinate damage, or the destination rectangle recomputed by the
/// partial path. Half-open bounds.
pub(super) struct Region {
    pub x: Range<usize>,
    pub y: Range<usize>,
}

/// Updates only the returned rectangle, writing raw filtered pixels there.
/// The untouched bytes may already be straight-alpha. Callers must do a full
/// resize on None; no pixels were written and the Arc was not copied.
pub(super) fn resize_damage(
    source: &[u8],
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    filter: Filter,
    damage: &[Region],
    previous: &mut std::sync::Arc<Vec<u8>>,
) -> Option<Region> {
    let (w, h) = (width as usize, height as usize);
    let (ow, oh) = (out_width as usize, out_height as usize);
    if ow == 0
        || oh == 0
        || ow > w
        || oh > h
        || (w, h) == (ow, oh)
        || damage.is_empty()
        || damage.len() > 32
        || previous.len() != ow.checked_mul(oh)?.checked_mul(4)?
    {
        return None;
    }
    if damage.iter().any(|r| r.x == (0..w) && r.y == (0..h)) {
        return None;
    }
    let stride = w.checked_mul(4)?;
    let source = source.get(..stride.checked_mul(h)?)?.as_chunks::<4>().0;
    let xa = Axis::new(w, ow, filter);
    let ya = Axis::new(h, oh, filter);

    // Every output whose exact tap bounds intersect a damaged source pixel
    // must be recomputed. Bounds are monotone in destination coordinates.
    fn first_false(mut end: usize, predicate: impl Fn(usize) -> bool) -> usize {
        let mut begin = 0;
        while begin < end {
            let mid = begin + (end - begin) / 2;
            if predicate(mid) {
                begin = mid + 1;
            } else {
                end = mid;
            }
        }
        begin
    }
    let mut rx = Range { start: ow, end: 0 };
    let mut ry = Range { start: oh, end: 0 };
    for r in damage {
        if r.x.start >= r.x.end || r.y.start >= r.y.end || r.x.end > w || r.y.end > h {
            return None;
        }
        rx.start = rx
            .start
            .min(first_false(ow, |x| xa.bounds(x).end <= r.x.start));
        rx.end = rx
            .end
            .max(first_false(ow, |x| xa.bounds(x).start < r.x.end));
        ry.start = ry
            .start
            .min(first_false(oh, |y| ya.bounds(y).end <= r.y.start));
        ry.end = ry
            .end
            .max(first_false(oh, |y| ya.bounds(y).start < r.y.end));
    }
    if rx.is_empty() || ry.is_empty() {
        return None;
    }
    let fx = xa.bounds(rx.start).start..xa.bounds(rx.end - 1).end;
    // Large/dispersed updates use the existing full path. Bound vertical work
    // as well as output work because strong downsampling widens source taps.
    if fx.len().checked_mul(ry.len())? > w.checked_mul(oh)? / 4
        || rx.len().checked_mul(ry.len())? > ow.checked_mul(oh)? / 4
    {
        return None;
    }

    let mut tmp = Vec::new();
    let mut x_weights = Vec::new();
    let mut spans = Vec::with_capacity(rx.len());
    for x in rx.clone() {
        let start = xa.weights(x, &mut tmp);
        let offset = x_weights.len();
        x_weights.extend_from_slice(&tmp);
        spans.push(TapSpan {
            source: start - fx.start,
            weights: offset..x_weights.len(),
        });
    }

    let mut filtered_row = vec![[0.; 4]; fx.len()];
    let previous = std::sync::Arc::make_mut(previous).as_chunks_mut::<4>().0;
    for y in ry.clone() {
        let first = ya.weights(y, &mut tmp);
        let window = &source[first * w..(first + tmp.len()) * w];
        for (x, dst) in fx.clone().zip(&mut filtered_row) {
            let mut value = accum::Acc::zero();
            for (&weight, src) in tmp.iter().zip(window[x..].iter().step_by(w)) {
                value.bytes(*src, weight);
            }
            *dst = value.lanes();
        }
        let dst = &mut previous[y * ow + rx.start..y * ow + rx.end];
        for (dst, span) in dst.iter_mut().zip(&spans) {
            let mut value = accum::Acc::zero();
            for (&weight, src) in x_weights[span.weights.clone()]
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
    Some(Region { x: rx, y: ry })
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
