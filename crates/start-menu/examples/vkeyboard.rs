//! Persistent virtual keyboard for the private RSHELL UI lab.
//!
//! The single device outlives each input command: some Sway versions drop
//! layer-shell keyboard focus when a short-lived wtype client disconnects.

use std::{
    env,
    error::Error,
    ffi::OsStr,
    fmt::Write as _,
    fs::{self, File},
    io::{BufRead, BufReader, Read as _, Write as _},
    os::{
        fd::{AsFd, FromRawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde::Deserialize;
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_keyboard, wl_registry, wl_seat},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use xkbcommon::xkb;

const MAX_KEYS: usize = 240;
const OFFSET: u32 = 8; // Wayland takes evdev codes; XKB expects evdev + 8.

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

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1);

#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    Text { text: String },
    Keys { keys: Vec<String> },
}

impl Input {
    fn symbols(self) -> Result<Vec<xkb::Keysym>, Box<dyn Error>> {
        let keys: Vec<_> = match self {
            Self::Text { text } => {
                if text.chars().any(char::is_control) {
                    return Err("use named keys for control characters".into());
                }
                text.chars()
                    .map(|value| xkb::utf32_to_keysym(value.into()))
                    .collect()
            }
            Self::Keys { keys } => keys
                .iter()
                .map(|name| {
                    if name.contains('\0') {
                        xkb::Keysym::new(0)
                    } else {
                        xkb::keysym_from_name(name, 0)
                    }
                })
                .collect(),
        };
        if keys.len() > MAX_KEYS || keys.iter().any(|key| key.raw() == 0) {
            return Err("unsupported keysym or over 240 keys".into());
        }
        Ok(keys)
    }
}

fn keymap(keys: &[xkb::Keysym]) -> String {
    let mut map =
        String::from("xkb_keymap {\nxkb_keycodes \"lab\" { minimum = 8; maximum = 255;\n");
    for i in 0..keys.len() {
        let _ = writeln!(map, "<K{i:03}> = {};", i as u32 + OFFSET);
    }
    map.push_str(
        "};\nxkb_types \"lab\" { type \"ONE_LEVEL\" { modifiers = None; level_name[Level1] = \"Any\"; }; };\n\
         xkb_compatibility \"lab\" {};\nxkb_symbols \"lab\" { key.type[Group1] = \"ONE_LEVEL\";\n",
    );
    for (i, key) in keys.iter().enumerate() {
        let _ = writeln!(
            map,
            "key <K{i:03}> {{ [ {} ] }};",
            xkb::keysym_get_name(*key)
        );
    }
    map.push_str("};\n};\n");
    map
}

fn upload(
    keyboard: &zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    keys: &[xkb::Keysym],
) -> std::io::Result<()> {
    // Anonymous fd: the keymap isn't a user-readable file or session resource.
    let fd = unsafe { libc::memfd_create(c"rshell-ui-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let map = keymap(keys);
    file.write_all(map.as_bytes())?;
    file.write_all(b"\0")?;
    keyboard.keymap(
        wl_keyboard::KeymapFormat::XkbV1 as u32,
        file.as_fd(),
        (map.len() + 1) as u32,
    );
    Ok(())
}

fn private_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|info| {
        info.is_dir() && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o077 == 0
    })
}

fn private_display() -> Result<PathBuf, Box<dyn Error>> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("lab runtime missing")?);
    let home = runtime.parent().ok_or("lab home missing")?;
    let display = env::var("WAYLAND_DISPLAY")?;
    if home.parent() != Some(Path::new("/tmp"))
        || !home
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("rs-ui-"))
        || runtime.file_name() != Some(OsStr::new("r"))
        || !private_dir(home)
        || !private_dir(&runtime)
        || !display
            .strip_prefix("wayland-")
            .is_some_and(|num| !num.is_empty() && num.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err("vkeyboard requires a private RSHELL Wayland session".into());
    }
    let display = runtime.join(display);
    let info = fs::symlink_metadata(&display)?;
    if !info.file_type().is_socket() || info.uid() != unsafe { libc::geteuid() } {
        return Err("vkeyboard could not verify the private Wayland socket".into());
    }
    Ok(display)
}

fn read_request(stream: &UnixStream) -> Result<Vec<xkb::Keysym>, Box<dyn Error>> {
    let mut line = String::new();
    BufReader::new(stream.take(8192)).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err("expected one newline-terminated keyboard request (maximum 8192 bytes)".into());
    }
    serde_json::from_str::<Input>(&line)?.symbols()
}

fn main() -> Result<(), Box<dyn Error>> {
    let target = PathBuf::from(env::args_os().nth(1).ok_or("usage: vkeyboard SOCKET")?);
    let mut args = env::args_os().skip(2);
    let preloaded = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--preload-ascii" => true,
        _ => return Err("usage: vkeyboard SOCKET [--preload-ascii]".into()),
    };
    let display = private_display()?;
    if target.parent() != display.parent().and_then(Path::parent)
        || target.file_name() != Some(OsStr::new("keyboard.sock"))
    {
        return Err("vkeyboard request socket must be inside the lab".into());
    }
    let conn = Connection::from_socket(UnixStream::connect(display)?)?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ())?;
    let manager: zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 =
        globals.bind(&qh, 1..=1, ())?;
    let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
    // A fixed map avoids keymap announcements/server roundtrips in timed input.
    // F8 is needed by the independent focus fixture; Escape resets the menu.
    let fixed = preloaded.then(|| {
        (' '..='~')
            .map(|c| xkb::utf32_to_keysym(c.into()))
            .chain(["Escape", "F8", "F10"].map(|name| xkb::keysym_from_name(name, 0)))
            .collect::<Vec<_>>()
    });
    let initial = [xkb::utf32_to_keysym(' '.into())];
    upload(&keyboard, fixed.as_deref().unwrap_or(&initial))?;
    queue.roundtrip(&mut State)?;

    let requests = UnixListener::bind(target)?;
    let start = Instant::now();
    for stream in requests.incoming() {
        let mut stream = stream?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let keys = match read_request(&stream) {
            Ok(keys) => keys,
            Err(err) => {
                let _ = writeln!(stream, "invalid keyboard request: {err}");
                continue;
            }
        };
        if !keys.is_empty() {
            let indices = if let Some(map) = &fixed {
                let Some(indices) = keys
                    .iter()
                    .map(|key| map.iter().position(|k| k == key))
                    .collect::<Option<Vec<_>>>()
                else {
                    writeln!(stream, "key is not in the preloaded ASCII map")?;
                    continue;
                };
                indices
            } else {
                upload(&keyboard, &keys)?;
                queue.roundtrip(&mut State)?;
                (0..keys.len()).collect()
            };
            for i in indices.into_iter().map(|i| i as u32) {
                let elapsed = start.elapsed().as_millis() as u32;
                keyboard.key(elapsed, i, wl_keyboard::KeyState::Pressed as u32);
                keyboard.key(elapsed, i, wl_keyboard::KeyState::Released as u32);
            }
            if fixed.is_some() {
                conn.flush()?;
            } else {
                queue.roundtrip(&mut State)?;
            }
        }
        let _ = writeln!(stream, "ok");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_keymap_handles_text_and_nonprinting_keys() {
        let mut keys = (Input::Text {
            text: "T Ю🙂".into(),
        })
        .symbols()
        .unwrap();
        keys.extend(
            (Input::Keys {
                keys: vec!["Escape".into()],
            })
            .symbols()
            .unwrap(),
        );
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_string(
            &context,
            keymap(&keys),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("XKB parses the lab's keymap");
        let state = xkb::State::new(&map);
        let rendered: String = (0..4)
            .map(|i| state.key_get_utf8(xkb::Keycode::new(OFFSET + i)))
            .collect();
        assert_eq!(rendered, "T Ю🙂");
        assert_eq!(
            state.key_get_one_sym(xkb::Keycode::new(OFFSET + 4)),
            keys[4]
        );
    }
}
