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
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WIDTH: i32 = 960;
const HEIGHT: i32 = 360;
const STRIDE: i32 = WIDTH * 4;
const FRAME: i32 = STRIDE * HEIGHT;
const APP_ID: &str = "rshell-live-preview-target";

#[derive(Default)]
struct State {
    configured: bool,
    closed: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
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

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(cap),
        } = event
        {
            if cap.contains(wl_seat::Capability::Keyboard) {
                state
                    .keyboard
                    .get_or_insert_with(|| seat.get_keyboard(qh, ()));
            } else if let Some(keyboard) = state.keyboard.take()
                && keyboard.version() >= 3
            {
                keyboard.release();
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => eprintln!("preview-keyboard enter"),
            wl_keyboard::Event::Leave { .. } => eprintln!("preview-keyboard leave"),
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => eprintln!("preview-keyboard key={key}"),
            _ => {}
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
    let (mut change_only, mut watch_keyboard) = (false, false);
    for flag in env::args_os().skip(2) {
        if flag == "--damage-on-change" && !change_only {
            change_only = true;
        } else if flag == "--watch-keyboard" && !watch_keyboard {
            watch_keyboard = true;
        } else {
            return Err("unexpected live-preview fixture switch".into());
        }
    }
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

    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let _seat: Option<wl_seat::WlSeat> = if watch_keyboard {
        Some(globals.bind(&qh, 1..=8, ())?)
    } else {
        None
    };
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let pool = shm.create_pool(file.as_fd(), 4 * FRAME, &qh, ());
    let buffers = [0, FRAME, 2 * FRAME, 3 * FRAME].map(|offset| {
        pool.create_buffer(
            offset,
            WIDTH,
            HEIGHT,
            STRIDE,
            wl_shm::Format::Xrgb8888,
            &qh,
            (),
        )
    });
    let surface = compositor.create_surface(&qh, ());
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
