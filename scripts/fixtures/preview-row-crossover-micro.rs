#![allow(dead_code)]
mod base;
mod row_only;
use std::hint::black_box;
use std::time::Instant;

fn measure(fun: impl FnOnce() -> Vec<u8>) -> f64 {
    let now = Instant::now();
    black_box(fun());
    now.elapsed().as_secs_f64() * 1000.
}
fn rank(a: &mut [f64], p: f64) -> f64 {
    a.sort_by(f64::total_cmp);
    a[((a.len() as f64 * p).ceil() as usize).saturating_sub(1)]
}
fn main() {
    #[cfg(target_arch = "x86_64")]
    assert!(
        std::is_x86_feature_detected!("avx2"),
        "AVX2 crossover requires a suitable runner"
    );
    println!("internal local microbenchmark, scaler-only; does not time the Wayland interface");
    for (w, h, ow, oh, n) in [
        (960, 360, 448, 168, 60),
        (1920, 1080, 444, 250, 42),
        (3840, 2160, 444, 250, 28),
    ] {
        let input: Vec<u8> = (0..w * h * 4)
            .map(|p: u32| p.wrapping_mul(47).rotate_left(4) as u8)
            .collect();
        assert_eq!(
            base::resize(&input, w, h, ow, oh, base::Filter::Triangle),
            row_only::resize(&input, w, h, ow, oh, row_only::Filter::Triangle)
        );
        let mut old = Vec::new();
        let mut new = Vec::new();
        for i in 0..n {
            for j in 0..2 {
                if (i + j) % 2 == 0 {
                    old.push(measure(|| {
                        base::resize(black_box(&input), w, h, ow, oh, base::Filter::Triangle)
                            .unwrap()
                    }));
                } else {
                    new.push(measure(|| {
                        row_only::resize(
                            black_box(&input),
                            w,
                            h,
                            ow,
                            oh,
                            row_only::Filter::Triangle,
                        )
                        .unwrap()
                    }));
                }
            }
        }
        let old50 = rank(&mut old, 0.5);
        let new50 = rank(&mut new, 0.5);
        println!(
            "{w}x{h}->{ow}x{oh}, n={n}: p50 baseline {old50:.3} → {new50:.3}ms ({:.2}%); p95 {:.3} → {:.3}ms",
            100. * (new50 - old50) / old50,
            rank(&mut old, 0.95),
            rank(&mut new, 0.95)
        );
    }
}
