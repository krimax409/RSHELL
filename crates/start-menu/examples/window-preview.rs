//! Probe ext-image-copy-capture against the running compositor.
//!
//!   cargo run --example window-preview --            # list foreign toplevels
//!   cargo run --example window-preview -- STABLE_ID [OUT.png]
//!
//! Prints the capture constraints, format and timing. Never opens a window.

use std::collections::HashMap;
use std::error::Error;
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, QueueHandle};

use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{
    self, ExtImageCopyCaptureFrameV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{
    ExtImageCopyCaptureManagerV1, Options,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{
    self, ExtImageCopyCaptureSessionV1,
};

#[derive(Default)]
struct State {
    handles: Vec<ExtForeignToplevelHandleV1>,
    by_id: HashMap<String, ExtForeignToplevelHandleV1>,
    width: u32,
    height: u32,
    formats: Vec<u32>,
    constraints_done: bool,
    stopped: bool,
    ready: bool,
    failed: Option<u32>,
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

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state.handles.push(toplevel);
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } = event {
            state.by_id.insert(identifier, handle.clone());
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => {
                state.width = width;
                state.height = height;
            }
            Event::ShmFormat { format } => state.formats.push(u32::from(format)),
            Event::Done => state.constraints_done = true,
            Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => state.ready = true,
            Event::Failed { reason } => state.failed = Some(u32::from(reason)),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ignore ExtImageCaptureSourceV1);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);

struct Mapped {
    ptr: *mut u8,
    len: usize,
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let wanted = args.get(1).cloned();
    let out = PathBuf::from(args.get(2).cloned().unwrap_or_else(|| "/tmp/rshell-preview.png".into()));

    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();

    let list: ExtForeignToplevelListV1 = globals.bind(&qh, 1..=1, ())?;
    let sources: ExtForeignToplevelImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ())?;
    let capture: ExtImageCopyCaptureManagerV1 = match globals.bind(&qh, 1..=1, ()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("no ext_image_copy_capture_manager_v1: {e}");
            std::process::exit(2);
        }
    };
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;

    let mut state = State::default();
    queue.roundtrip(&mut state)?;
    list.destroy();

    eprintln!("foreign toplevels:");
    let mut ids: Vec<String> = state.by_id.keys().cloned().collect();
    ids.sort();
    for id in &ids {
        eprintln!("  {id}");
    }

    let Some(id) = wanted.or_else(|| ids.first().cloned()) else {
        eprintln!("no foreign toplevels");
        return Ok(());
    };
    let Some(handle) = state.by_id.get(&id).cloned() else {
        return Err(format!("no toplevel with identifier {id}").into());
    };

    let source: ExtImageCaptureSourceV1 = sources.create_source(&handle, &qh, ());
    let session: ExtImageCopyCaptureSessionV1 = capture.create_session(&source, Options::empty(), &qh, ());
    let started = Instant::now();
    for _ in 0..100 {
        queue.roundtrip(&mut state)?;
        if state.constraints_done || state.stopped {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!(
        "constraints after {:?}: {}x{} shm={:?} stopped={}",
        started.elapsed(),
        state.width,
        state.height,
        state.formats,
        state.stopped
    );
    if state.width == 0 || state.height == 0 {
        return Err("capture source has no buffer size".into());
    }
    let (w, h) = (state.width, state.height);

    let (code, name) = if state.formats.contains(&1) {
        (1u32, "XRGB8888")
    } else if state.formats.contains(&0) {
        (0u32, "ARGB8888")
    } else {
        return Err(format!("no supported shm format in {:?}", state.formats).into());
    };
    let format = wl_shm::Format::try_from(code).map_err(|_| format!("unsupported shm format {code}"))?;

    let stride = w * 4;
    let len = stride as usize * h as usize;
    let cname = CString::new("rshell-preview-probe")?;
    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(fd.as_raw_fd(), len as i64) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error().into());
    }
    let mapped = Mapped { ptr: ptr.cast(), len };

    let pool = shm.create_pool(fd.as_fd(), len as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        w as i32,
        h as i32,
        stride as i32,
        format,
        &qh,
        (),
    );
    let frame = session.create_frame(&qh, ());
    frame.attach_buffer(&buffer);
    frame.damage_buffer(0, 0, w as i32, h as i32);
    frame.capture();
    conn.flush()?;

    let capture_started = Instant::now();
    while !state.ready && state.failed.is_none() && !state.stopped {
        if capture_started.elapsed() > Duration::from_secs(3) {
            break;
        }
        queue.roundtrip(&mut state)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!(
        "capture after {:?}: ready={} failed={:?} stopped={}",
        capture_started.elapsed(),
        state.ready,
        state.failed,
        state.stopped
    );

    if state.ready {
        let bytes = unsafe { std::slice::from_raw_parts(mapped.ptr, len) }.to_vec();
        let mut rgba = vec![0u8; w as usize * h as usize * 4];
        for (src, dst) in bytes.as_chunks::<4>().0.iter().zip(rgba.as_chunks_mut::<4>().0) {
            let (b, g, r, a) = (src[0], src[1], src[2], src[3]);
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
            dst[3] = if code == 1 { 255 } else { a };
            if code == 0 && a != 0 && a != 255 {
                let un = |v: u8| ((v as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                dst[0] = un(r);
                dst[1] = un(g);
                dst[2] = un(b);
            }
        }
        let image = image::RgbaImage::from_raw(w, h, rgba)
            .ok_or("image buffer size mismatch")?;
        image.save(&out)?;
        eprintln!("wrote {} ({}x{}, {name})", out.display(), w, h);
    }

    frame.destroy();
    buffer.destroy();
    pool.destroy();
    session.destroy();
    source.destroy();
    sources.destroy();
    capture.destroy();
    drop(mapped);
    Ok(())
}
