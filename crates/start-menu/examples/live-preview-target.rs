//! Two-color, CPU-only Wayland client for the per-window live-preview smoke.
use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::fd::AsFd,
    path::PathBuf,
    thread,
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WIDTH: i32 = 960;
const HEIGHT: i32 = 360;
const APP_ID: &str = "rshell-live-preview-target";

#[derive(Default)]
struct State {
    configured: bool,
    closed: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            state.closed = true;
        }
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);

// Host monotonic clock, shared with Python and wp_presentation in the lab.
fn monotonic_ns() -> std::io::Result<i128> {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: stamp is an initialized writable timespec with the correct ABI.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(i128::from(stamp.tv_sec) * 1_000_000_000 + i128::from(stamp.tv_nsec))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(
        env::args_os()
            .nth(1)
            .ok_or("usage: live-preview-target CONTROL_FILE")?,
    );
    let (change_only, width, height) = match env::args_os().nth(2) {
        None => (false, WIDTH, HEIGHT),
        Some(flag) if flag == "--damage-on-change" => (true, WIDTH, HEIGHT),
        Some(flag) if flag == "--damage-on-change-4k" => (true, 3840, 2160),
        Some(_) => return Err("unknown live-preview-target mode".into()),
    };
    if change_only {
        eprintln!("live-preview-target: damage-on-change");
    }
    // The 4K fixture is a real 3840×2160 logical xdg-toplevel: the default
    // wl_surface buffer scale is 1, including on fractional-scale outputs.
    let stride = width * 4;
    let frame = stride * height;
    let variants = if width == WIDTH { 2 } else { 1 };
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("missing XDG_RUNTIME_DIR")?);
    let shm_path = runtime.join(format!("rshell-preview-target-{}.shm", std::process::id()));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&shm_path)?;
    fs::remove_file(shm_path)?;
    // wl_shm XRGB8888 is little-endian B/G/R/X on the CI runner. Both frames
    // are immutable; attaching an already-used buffer never races a CPU write.
    for [red, green, blue] in [[0xef_u8, 0x24, 0xb5], [0x12, 0xda, 0xea]] {
        let mut pixels = [blue, green, red, 0xff].repeat((width * height) as usize);
        if width == 3840 {
            // Fixed nonflat details exercise whole-resampler RGB equivalence;
            // both the dominant color and the central readback spot stay solid.
            for y in 300_usize..1850 {
                let row = &mut pixels[y * stride as usize..(y + 1) * stride as usize];
                for x in (216_usize..1147).chain(2693..3624) {
                    if (x + 3 * y) % 147 < 37 {
                        let shift = ((x / 7 + y / 11) % 63) as u8;
                        row[x * 4..x * 4 + 4].copy_from_slice(&[
                            blue.wrapping_add(shift),
                            green ^ 127,
                            red,
                            0xff,
                        ]);
                    }
                }
            }
        }
        for shade in [0x12, 0xf0].into_iter().take(variants) {
            for row in pixels.chunks_exact_mut(stride as usize).take(16) {
                for pixel in row.as_chunks_mut::<4>().0.iter_mut().take(16) {
                    *pixel = [shade, shade, shade, 0xff];
                }
            }
            file.write_all(&pixels)?;
        }
    }

    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let pool = shm.create_pool(file.as_fd(), (2 * variants) as i32 * frame, &qh, ());
    let buffers: Vec<_> = (0..2 * variants)
        .map(|i| {
            pool.create_buffer(
                i as i32 * frame,
                width,
                height,
                stride,
                wl_shm::Format::Xrgb8888,
                &qh,
                (),
            )
        })
        .collect();
    let surface = compositor.create_surface(&qh, ());
    let role = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = role.get_toplevel(&qh, ());
    toplevel.set_app_id(APP_ID.into());
    toplevel.set_title("RSHELL live preview fixture".into());
    toplevel.set_min_size(width, height);
    toplevel.set_max_size(width, height);
    surface.commit();
    let mut state = State::default();
    let mut last = None;
    let mut pulse = 0;
    while !state.closed {
        queue.roundtrip(&mut state)?;
        if state.configured {
            let command = fs::read_to_string(&path).unwrap_or_default();
            if command.trim() == "quit" {
                break;
            }
            let (code, tag) = match command.trim().split_once(' ') {
                Some((code, tag)) => (code, Some(tag.parse::<u64>()?)),
                None => (command.trim(), None),
            };
            let color = match code {
                "B" => 1,
                "A" | "" => 0,
                _ => {
                    thread::sleep(Duration::from_millis(30));
                    continue;
                }
            };
            // Preserve the animated fixture for older GPUI captures. Native
            // tests also need a genuinely unchanged Wayland surface, with no
            // buffer attach, damage, or commit until the next test color.
            if change_only && last == Some(color) {
                thread::sleep(Duration::from_millis(30));
                continue;
            }
            pulse ^= 1;
            surface.attach(Some(&buffers[color * variants + pulse % variants]), 0, 0);
            let (w, h) = if last != Some(color) {
                (width, height)
            } else {
                (16, 16)
            };
            surface.damage(0, 0, w, h);
            let enqueue_ns = tag.map(|_| monotonic_ns()).transpose()?;
            surface.commit();
            conn.flush()?;
            if let Some((tag, enqueue_ns)) = tag.zip(enqueue_ns) {
                let flushed_ns = monotonic_ns()?;
                eprintln!(
                    "live-preview-target: paced tag={tag} color={code} enqueue_ns={enqueue_ns} flushed_ns={flushed_ns}"
                );
            }
            if last != Some(color) {
                eprintln!("live-preview-target: committed {}", ["A", "B"][color]);
                last = Some(color);
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}
