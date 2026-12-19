//! A long-lived virtual pointer for checks in a headless compositor (never the user's).
//!
//!   vpointer FIFO [WIDTH HEIGHT]
//!
//! Reads commands from FIFO, one per line, reopening it after each writer:
//!   abs X Y            move to X,Y on the output (default 2560x1440)
//!   click left|right|middle
//!   down BTN / up BTN
//!   scroll DY          vertical wheel in 120ths of a notch (negative is up)
//!   quit
//!
//! `wlrctl pointer` creates and destroys its device per command, so clients never bind a
//! wl_pointer in time and its events are lost; this keeps one device alive.

use std::io::BufRead;

use wayland_client::protocol::{wl_pointer, wl_registry, wl_seat};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop, globals::GlobalListContents,
    globals::registry_queue_init,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

struct State;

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
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1);

fn button_code(name: &str) -> u32 {
    match name {
        "right" => 0x111,
        "middle" => 0x112,
        _ => 0x110,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let fifo = args
        .get(1)
        .expect("usage: vpointer FIFO [WIDTH HEIGHT]")
        .clone();
    let w: u32 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(2560);
    let h: u32 = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(1440);

    let conn = Connection::connect_to_env().expect("no Wayland display");
    let (globals, mut queue) = registry_queue_init::<State>(&conn).expect("registry");
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).expect("no wl_seat");
    let manager: zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 = globals
        .bind(&qh, 1..=2, ())
        .expect("no zwlr_virtual_pointer_manager_v1");
    let pointer = manager.create_virtual_pointer(Some(&seat), &qh, ());
    queue.roundtrip(&mut State).expect("roundtrip");
    let start = std::time::Instant::now();
    let time = || start.elapsed().as_millis() as u32;
    eprintln!("vpointer: ready on {fifo}");

    loop {
        let file = std::fs::File::open(&fifo).expect("cannot open FIFO");
        for line in std::io::BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                ["abs", x, y] => {
                    let (x, y): (u32, u32) = (x.parse().unwrap_or(0), y.parse().unwrap_or(0));
                    pointer.motion_absolute(time(), x.min(w - 1), y.min(h - 1), w, h);
                }
                ["click", b] => {
                    pointer.button(time(), button_code(b), wl_pointer::ButtonState::Pressed);
                    pointer.frame();
                    pointer.button(time(), button_code(b), wl_pointer::ButtonState::Released);
                }
                ["down", b] => {
                    pointer.button(time(), button_code(b), wl_pointer::ButtonState::Pressed)
                }
                ["up", b] => {
                    pointer.button(time(), button_code(b), wl_pointer::ButtonState::Released)
                }
                ["scroll", dy] => {
                    // GPUI's Wayland backend ignores wl_pointer.axis for a wheel and
                    // reads axis_discrete instead. One notch is 120 units; send the
                    // step count with a matching non-zero axis value.
                    let steps = (dy.parse::<f32>().unwrap_or(0.) / 120.).round() as i32;
                    if steps != 0 {
                        pointer.axis_source(wl_pointer::AxisSource::Wheel);
                        pointer.axis_discrete(
                            time(),
                            wl_pointer::Axis::VerticalScroll,
                            f64::from(steps) * 120.,
                            steps,
                        );
                    }
                }
                ["quit"] => return,
                _ => {
                    eprintln!("vpointer: unknown command {line:?}");
                    continue;
                }
            }
            pointer.frame();
            let _ = queue.roundtrip(&mut State);
        }
    }
}
