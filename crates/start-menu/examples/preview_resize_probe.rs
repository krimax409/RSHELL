//! Synthetic 4K premultiplied BGRA resize, not a Wayland capture benchmark.
use std::{
    env, fs,
    hint::black_box,
    io::{self, Write},
    time::Instant,
};

use image::{ImageBuffer, Rgba, imageops::FilterType};

#[path = "../src/capture/resample.rs"]
mod resample;

const WIDTH: u32 = 3840;
const HEIGHT: u32 = 2160;
const OUT_WIDTH: u32 = 358;
const OUT_HEIGHT: u32 = 202;

fn vm_hwm_kib() -> u64 {
    fs::read_to_string("/proc/self/status")
        .expect("Linux /proc/self/status")
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.split_ascii_whitespace().next()?.parse().ok())
        .expect("VmHWM in KiB")
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let [arm, filter] = args.as_slice() else {
        panic!("usage: preview_resize_probe reference|stream triangle|lanczos3");
    };
    assert!(matches!(arm.as_str(), "reference" | "stream"));
    let (reference_filter, stream_filter) = match filter.as_str() {
        "triangle" => (FilterType::Triangle, resample::Filter::Triangle),
        "lanczos3" => (FilterType::Lanczos3, resample::Filter::Lanczos3),
        _ => panic!("unknown filter"),
    };
    let mut source = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
    let mut seed = 0xcafe_beef_u32;
    for pixel in source.as_chunks_mut::<4>().0 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [b, g, r, a] = seed.to_le_bytes();
        let premul = |v: u8| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
        pixel.copy_from_slice(&[premul(b), premul(g), premul(r), a]);
    }
    let hwm_before = vm_hwm_kib();
    println!("ready");
    io::stdout().flush().unwrap();
    let mut request = String::new();
    io::stdin().read_line(&mut request).unwrap();
    assert_eq!(request.trim(), "go");

    let source = black_box(&source);
    let began = Instant::now();
    let resized = if arm == "reference" {
        let image = ImageBuffer::<Rgba<u8>, _>::from_raw(WIDTH, HEIGHT, source.as_slice()).unwrap();
        image::imageops::resize(&image, OUT_WIDTH, OUT_HEIGHT, reference_filter).into_raw()
    } else {
        resample::resize(source, WIDTH, HEIGHT, OUT_WIDTH, OUT_HEIGHT, stream_filter).unwrap()
    };
    let elapsed_ms = began.elapsed().as_secs_f64() * 1_000.0;
    let hwm_after = vm_hwm_kib();
    assert_eq!(resized.len(), (OUT_WIDTH * OUT_HEIGHT * 4) as usize);
    let digest = resized
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
    println!(
        "{{\"elapsed_ms\":{elapsed_ms},\"rss_peak_kib\":{hwm_after},\"rss_hwm_before_kib\":{hwm_before},\"digest\":\"{digest:016x}\",\"output_bytes\":{}}}",
        resized.len()
    );
}
