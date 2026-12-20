#!/usr/bin/env python3
"""Apply a bounded key/frame observer to a disposable exact 91520a1 source copy."""
import argparse
import hashlib
import os
from pathlib import Path
import stat
import tempfile

CRATES_TREE = "101864d8d6990d184f472171c30308c2afac482d"
WAYLAND_SHA256 = "0af46e78d61ac8413d7e3b6fab4a3179ea73023e3befbc6ce70bce60aa5025c5"
WAYLAND = Path("crates/rshell-native-shm-spike/classic_wayland.rs")


def git_object(kind, payload):
    prefix = f"{kind} {len(payload)}\0".encode("ascii")
    return hashlib.sha1(prefix + payload, usedforsecurity=False).digest()


def git_tree(directory):
    entries = []
    for path in directory.iterdir():
        mode = path.lstat().st_mode
        name = os.fsencode(path.name)
        if stat.S_ISLNK(mode):
            git_mode, object_id = b"120000", git_object("blob", os.fsencode(os.readlink(path)))
        elif stat.S_ISDIR(mode):
            git_mode, object_id = b"40000", git_tree(path)
        elif stat.S_ISREG(mode):
            git_mode = b"100755" if mode & stat.S_IXUSR else b"100644"
            object_id = git_object("blob", path.read_bytes())
        else:
            raise ValueError(f"unsupported entry in source tree: {path.name}")
        key = name + (b"/" if git_mode == b"40000" else b"")
        entries.append((key, git_mode + b" " + name + b"\0" + object_id))
    return git_object("tree", b"".join(row for _, row in sorted(entries)))


def replace_once(source, before, after):
    if source.count(before) != 1:
        raise ValueError(f"expected exactly one anchor: {before.splitlines()[0:2]}")
    return source.replace(before, after, 1)


def apply(source):
    source = replace_once(source, "    lab: bool,\n    changed: bool,",
                          "    lab: bool,\n    key_timeline: bool,\n    changed: bool,")
    source = replace_once(source, "        lab,\n        changed: false,",
                          '''        lab,
        key_timeline: lab && std::env::var_os("RSHELL_CLASSIC_KEY_TIMELINE").is_some_and(|v| v == "1"),
        changed: false,''')
    start = source.index("    fn input_key(&mut self, key: Key) {")
    end = source.index("\n    fn click(&mut self,", start)
    body = source[start:end]
    body = replace_once(body, "    fn input_key(&mut self, key: Key) {", '''    fn input_key(&mut self, key: Key) {
        let _ = self.input_key_timeline(key, false);
    }

    fn input_key_timeline(&mut self, key: Key, observe_t: bool) -> Option<i128> {''')
    if body.count("return;") != 6:
        raise ValueError("unexpected input_key early exits")
    body = body.replace("return;", "return None;")
    body = replace_once(body, "        let action = m.state.key(&self.catalog, key);", '''        let test_t = observe_t && matches!(&key, Key::Text(s) if s == "t");
        let action = m.state.key(&self.catalog, key);
        let accepted_at = test_t.then(monotonic_ns);
        let accepted_at = accepted_at.filter(|_| {
            m.state.query().len() == old_len + 1 && m.state.query().ends_with('t')
        });''')
    body = replace_once(body, "        self.action(action);\n    }",
                        "        self.action(action);\n        accepted_at\n    }")
    source = source[:start] + body + source[end:]

    pressed = '''            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
'''
    released = '''            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Released),'''
    if source.count(pressed) != 1 or source.count(released) != 1:
        raise ValueError("unexpected keyboard branches")
    start = source.index(pressed)
    end = source.index(released, start)
    body = source[start+len(pressed):end]
    if not body.endswith("            }\n"):
        raise ValueError("unexpected end of pressed branch")
    body = body[:-len("            }\n")]
    body = replace_once(body, "                    st.input_key(decoded);",
                        "                    accepted_at = st.input_key_timeline(decoded, observed.is_some());")
    pressed = pressed.replace("                key,", "                key,\n                time,")
    source = source[:start] + pressed + '''                let observed = (st.key_timeline && key == 20).then(|| {
                    let enter_ns = monotonic_ns();
                    let generation = st.menu.as_ref().map_or(0, |m| m.generation);
                    let focused = st.menu.as_ref().is_some_and(|m| m.focused);
                    (enter_ns, generation, focused)
                });
                let mut accepted_at = None;
                (|| {
''' + "".join("    " + line if line.strip() else line for line in body.splitlines(keepends=True)) + '''                })();
                if let Some((enter_ns, generation, focused)) = observed {
                    let accepted = accepted_at.is_some();
                    let accepted_ns = accepted_at.unwrap_or(0);
                    println!("qa-key stamp={time} generation={generation} focused={focused} enter_ns={enter_ns} accepted={accepted} accepted_ns={accepted_ns}");
                }
            }
''' + source[end:]

    source = replace_once(source, "            let (hits, caret_x) = classic_menu_scene::paint(",
                          '''            let paint_observation = self.key_timeline.then(|| {
                (monotonic_ns(), m.focused, m.state.query() == "t")
            });
            let (hits, caret_x) = classic_menu_scene::paint(''')
    source = replace_once(source, '''            let seq = serial(&mut self.frame_sequence);
            if let Some(presentation) = &self.presentation {
                presentation.feedback(
                    &m.panel,''', '''            let seq = serial(&mut self.frame_sequence);
            let mut feedback_id = 0;
            if let Some(presentation) = &self.presentation {
                let feedback = presentation.feedback(
                    &m.panel,''')
    source = replace_once(source, '''                );
            }
            m.animation.complete(
                sample,
                &m.panel,''', '''                );
                if self.key_timeline {
                    feedback_id = feedback.id().protocol_id();
                }
            }
            m.animation.complete(
                sample,
                &m.panel,''')
    source = replace_once(source, '''            m.pending += 1;
            m.placement = Some(place);''', '''            if let Some((paint_ns, focused, test_t)) = paint_observation {
                // Both commit paths above latch the synchronized panel on its parent.
                let submit_ns = monotonic_ns();
                let generation = m.generation;
                let panel = m.panel.id().protocol_id();
                let parent = m.layer.surface.id().protocol_id();
                println!("qa-menu generation={generation} seq={seq} feedback={feedback_id} panel={panel} parent={parent} paint_ns={paint_ns} submit_ns={submit_ns} focused={focused} test_t={test_t}");
            }
            m.pending += 1;
            m.placement = Some(place);''')
    return source


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="directory with the freshly unpacked exact 91520a1 archive")
    parser.add_argument("--check", action="store_true", help="validate identities and transformation without writing")
    args = parser.parse_args()
    file = args.source / WAYLAND
    try:
        if (args.source / ".git").exists():
            raise ValueError("only a disposable source archive, not a Git checkout")
        content = file.read_bytes()
        if hashlib.sha256(content).hexdigest() != WAYLAND_SHA256:
            raise ValueError("classic_wayland.rs SHA256 does not match exact 91520a1")
        if git_tree(args.source / "crates").hex() != CRATES_TREE:
            raise ValueError("crates Git tree does not match exact 91520a1")
        result = apply(content.decode("utf-8")).encode("utf-8")
        if not args.check:
            with tempfile.NamedTemporaryFile(dir=file.parent, prefix=".qa-wayland-", delete=False) as handle:
                scratch = Path(handle.name)
                try:
                    handle.write(result)
                    handle.flush()
                    os.fchmod(handle.fileno(), stat.S_IMODE(file.stat().st_mode))
                    os.replace(scratch, file)
                finally:
                    scratch.unlink(missing_ok=True)
        print(f"91520a1 diagnostic classic_wayland.rs sha256={hashlib.sha256(result).hexdigest()} check_only={args.check}")
    except (OSError, ValueError) as error:
        parser.exit(1, f"frame-diagnostic-overlay: {error}\n")


if __name__ == "__main__":
    main()
