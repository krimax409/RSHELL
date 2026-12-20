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
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WIDTH: i32 = 960;
const HEIGHT: i32 = 360;
const STRIDE: i32 = WIDTH * 4;
const FRAME: i32 = STRIDE * HEIGHT;
// Fixed client-local physical coordinates; wl_surface buffer scale stays 1.
const DAMAGE: [&[[i32; 4]]; 4] = [
    &[[472, 172, 16, 16]],
    &[[448, 148, 64, 64]],
    &[[416, 116, 128, 128]],
    &[[256, 172, 16, 16], [688, 172, 16, 16]],
];
const DAMAGE_COLORS: [[u8; 3]; 4] = [[255, 215, 0], [59, 255, 45], [96, 95, 255], [255, 120, 0]];
const STRESS_RECT: [[i32; 4]; 1] = [[448, 148, 64, 64]];
const STRESS_COLORS: [[u8; 3]; 2] = [[17, 222, 164], [247, 51, 92]];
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(
        env::args_os()
            .nth(1)
            .ok_or("usage: live-preview-target CONTROL_FILE")?,
    );
    let (change_only, partial) = match env::args_os().nth(2) {
        None => (false, false),
        Some(flag) if flag == "--damage-on-change" => (true, false),
        Some(flag) if flag == "--partial-damage" => (true, true),
        Some(_) => {
            return Err("expected --damage-on-change, --partial-damage or no mode argument".into());
        }
    };
    if change_only {
        eprintln!("live-preview-target: damage-on-change");
    }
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
    if partial {
        let mut pixels = [0xb5, 0x24, 0xef, 0xff].repeat((WIDTH * HEIGHT) as usize);
        file.write_all(&pixels)?;
        for (rects, [red, green, blue]) in DAMAGE.into_iter().zip(DAMAGE_COLORS) {
            for &[x, y, w, h] in rects {
                for iy in y..y + h {
                    for ix in x..x + w {
                        let start = (iy * STRIDE + ix * 4) as usize;
                        pixels[start..start + 4].copy_from_slice(&[blue, green, red, 0xff]);
                    }
                }
            }
            file.write_all(&pixels)?;
        }
        // The last two immutable buffers preserve the split-control image
        // and differ only inside the same 64-by-64 physical source rectangle.
        let [[x, y, w, h]] = STRESS_RECT;
        for [red, green, blue] in STRESS_COLORS {
            for iy in y..y + h {
                for ix in x..x + w {
                    let start = (iy * STRIDE + ix * 4) as usize;
                    pixels[start..start + 4].copy_from_slice(&[blue, green, red, 0xff]);
                }
            }
            file.write_all(&pixels)?;
        }
    } else {
        for [red, green, blue] in [[0xef, 0x24, 0xb5], [0x12, 0xda, 0xea]] {
            let mut pixels = [blue, green, red, 0xff].repeat((WIDTH * HEIGHT) as usize);
            for shade in [0x12, 0xf0] {
                for row in pixels
                    .as_chunks_mut::<{ STRIDE as usize }>()
                    .0
                    .iter_mut()
                    .take(16)
                {
                    for pixel in row.as_chunks_mut::<4>().0.iter_mut().take(16) {
                        *pixel = [shade, shade, shade, 0xff];
                    }
                }
                file.write_all(&pixels)?;
            }
        }
    }

    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let frames = if partial { 7 } else { 4 };
    let pool = shm.create_pool(file.as_fd(), frames * FRAME, &qh, ());
    let buffers: Vec<_> = (0..frames)
        .map(|i| {
            pool.create_buffer(
                i * FRAME,
                WIDTH,
                HEIGHT,
                STRIDE,
                wl_shm::Format::Xrgb8888,
                &qh,
                (),
            )
        })
        .collect();
    let surface = compositor.create_surface(&qh, ());
    if partial && surface.version() < 4 {
        return Err("wl_surface.damage_buffer requires version 4".into());
    }
    let role = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = role.get_toplevel(&qh, ());
    toplevel.set_app_id(APP_ID.into());
    toplevel.set_title("RSHELL live preview fixture".into());
    toplevel.set_min_size(WIDTH, HEIGHT);
    toplevel.set_max_size(WIDTH, HEIGHT);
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
            if partial {
                let next = match (last, command.trim()) {
                    (None, _) => Some(0),
                    (Some(0), "16") => Some(1),
                    (Some(1), "64") => Some(2),
                    (Some(2), "128") => Some(3),
                    (Some(3), "split") => Some(4),
                    (Some(4 | 6), "S0") => Some(5),
                    (Some(5), "S1") => Some(6),
                    _ => None,
                };
                if let Some(next) = next {
                    surface.attach(Some(&buffers[next]), 0, 0);
                    let rects: &[[i32; 4]] = if next == 0 {
                        &[[0, 0, WIDTH, HEIGHT]]
                    } else {
                        if next <= 4 {
                            DAMAGE[next - 1]
                        } else {
                            &STRESS_RECT
                        }
                    };
                    for &[x, y, w, h] in rects {
                        surface.damage_buffer(x, y, w, h);
                    }
                    surface.commit();
                    conn.flush()?;
                    eprintln!("live-preview-target: partial commit {next} rects={rects:?}");
                    last = Some(next);
                }
                thread::sleep(Duration::from_millis(30));
                continue;
            }
            let color = match command.trim() {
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
            surface.attach(Some(&buffers[color * 2 + pulse]), 0, 0);
            let (w, h) = if last != Some(color) {
                (WIDTH, HEIGHT)
            } else {
                (16, 16)
            };
            surface.damage(0, 0, w, h);
            surface.commit();
            conn.flush()?;
            if last != Some(color) {
                eprintln!("live-preview-target: committed {}", ["A", "B"][color]);
                last = Some(color);
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}
