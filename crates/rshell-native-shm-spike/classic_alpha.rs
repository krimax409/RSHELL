//! CPU opacity curve for the stock GPUI Classic grayscale text.
//!
//! The reference is gpui-fast-wgpu 0.1.22's monochrome sprite shader with
//! the Linux defaults (gamma 1.8, enhanced grayscale contrast 1.0). The
//! curve and its coefficients are adapted from Microsoft Terminal's
//! DirectWrite approximation, Copyright (c) Microsoft Corporation, MIT.

const COLORS: usize = 12;
const STEPS: usize = 256;

struct Curve {
    rgb: [u8; 3],
    coverage: [u8; STEPS],
}

/// About 3 KiB, filled only on first use of a foreground color. Blending a
/// glyph still performs one bounded lookup per pixel, with no GPU dependency.
#[derive(Default)]
pub(crate) struct Palette {
    curves: [Option<Curve>; COLORS],
    next: usize,
}

impl Palette {
    pub(crate) fn for_rgb(&mut self, rgb: [u8; 3]) -> &[u8; STEPS] {
        let slot = if let Some(i) = self
            .curves
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|entry| entry.rgb == rgb))
        {
            i
        } else {
            let i = self.next;
            self.next = (self.next + 1) % COLORS;
            self.curves[i] = Some(Curve {
                rgb,
                coverage: correction(rgb),
            });
            i
        };
        &self.curves[slot]
            .as_ref()
            .expect("cached opacity curve")
            .coverage
    }
}

fn correction([r, g, b]: [u8; 3]) -> [u8; STEPS] {
    // Coefficients selected by the stock gamma of 1.8; the shader's normalization
    // is kept explicit so the source does not depend on device subpixel order.
    const NORM_13: f32 = 65_536. / (255. * 255.);
    const NORM_24: f32 = 256. / 255.;
    let brightness = (f32::from(r) * 0.30 + f32::from(g) * 0.59 + f32::from(b) * 0.11) / 255.;
    let boost = (4. * (0.75 - brightness)).clamp(0., 1.);
    let m = (0.1469 * NORM_13) * brightness - 0.8911 * NORM_24;
    let n = (1.4644 * NORM_13) * brightness - 0.3234 * NORM_24;
    std::array::from_fn(|i| {
        let a = i as f32 / 255.;
        let contrasted = a * (boost + 1.) / (a * boost + 1.);
        ((contrasted + contrasted * (1. - contrasted) * (m * contrasted + n)) * 255.)
            .round()
            .clamp(0., 255.) as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_and_empty_coverage_stay_intact_and_curves_are_monotonic() {
        for rgb in [
            [0; 3],
            [255; 3],
            [236, 235, 230],
            [156, 155, 150],
            [255, 107, 26],
        ] {
            let a = correction(rgb);
            assert_eq!(a[0], 0);
            assert_eq!(a[255], 255);
            assert!(a.windows(2).all(|pair| pair[0] <= pair[1]));
        }
        assert_eq!(correction([156, 155, 150])[64], 105);
        assert_eq!(correction([236, 235, 230])[64], 104);
    }

    #[test]
    fn finite_palette_recreates_evicted_colors() {
        let mut palette = Palette::default();
        let first = *palette.for_rgb([1, 2, 3]);
        for i in 0..50 {
            assert_eq!(*palette.for_rgb([0, i, 0]), correction([0, i, 0]));
        }
        assert_eq!(palette.curves.iter().flatten().count(), COLORS);
        assert_eq!(*palette.for_rgb([1, 2, 3]), first);
    }
}
