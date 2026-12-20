#!/usr/bin/env python3
"""Local QA-only extension of the V5 overlay; never modify a Git checkout."""
import argparse
import hashlib
from pathlib import Path
import runpy

CRATES = "7dfff61af3d46e0ac0aa87d4892dd8c97f654d03"
RS_SHA = "753c5fe331577848ba58927e36f61f5fde3a9d4275a3354604b0f3a13021f6bb"
V5_SHA = "c56987979d662a187f7ea2d54bbac912837353380f0681a5b4d5f22b6e14d314"
PATH = Path("crates/rshell-native-shm-spike/classic_wayland.rs")


def overlay(src, v5, check_tree=True):
    path = src / PATH
    original = path.read_bytes()
    if hashlib.sha256(original).hexdigest() != RS_SHA:
        raise ValueError("not exact integrated Classic source")
    if hashlib.sha256(v5.read_bytes()).hexdigest() != V5_SHA:
        raise ValueError("not pinned V5 overlay")
    base = runpy.run_path(str(v5))
    if check_tree and base["git_tree"](src / "crates").hex() != CRATES:
        raise ValueError("integrated crates tree mismatch")
    s = base["apply"](original.decode())
    r = base["replace_once"]
    s = r(s, '                println!("qa-key stamp=',
          '''                if accepted {
                    if let Some(m) = st.menu.as_ref().filter(|m| m.generation == generation) {
                        println!("qa-pending generation={} event=accept ns={} pending={} dirty={} due={} configured={} test_t=true", m.generation, accepted_ns, m.pending, m.dirty, m.animation.due, m.layer.configured());
                    }
                }
                println!("qa-key stamp=''')
    s = r(s, '        if !self.outputs.values().any(bar_ready)',
          '''        if self.key_timeline
            && let Some(m) = self.menu.as_ref().filter(|m| m.state.query() == "t")
        {
            println!("qa-pending generation={} event=decision ns={} pending={} dirty={} due={} configured={} test_t=true", m.generation, monotonic_ns(), m.pending, m.dirty, m.animation.due, m.layer.configured());
        }
        if !self.outputs.values().any(bar_ready)''')
    s = r(s, '            let paint_observation = self.key_timeline.then(|| {',
          '''            if self.key_timeline {
                println!("qa-pending generation={} event=paint ns={} pending={} dirty={} due={} configured={} test_t={} reason={}", m.generation, monotonic_ns(), m.pending, m.dirty, m.animation.due, m.layer.configured(), m.state.query() == "t", reason);
            }
            let paint_observation = self.key_timeline.then(|| {''')
    s = r(s, '''            DrawBuffer::Panel(g) => {
                if let Some(m) = st.menu.as_mut().filter(|m| m.generation == g) {
                    m.pending = m.pending.saturating_sub(1);
                }
            }''', '''            DrawBuffer::Panel(g) => {
                if let Some(m) = st.menu.as_mut().filter(|m| m.generation == g) {
                    m.pending = m.pending.saturating_sub(1);
                    if st.key_timeline {
                        println!("qa-pending generation={} event=release ns={} pending={} dirty={} due={} configured={} test_t={}", m.generation, monotonic_ns(), m.pending, m.dirty, m.animation.due, m.layer.configured(), m.state.query() == "t");
                    }
                }
            }''')
    s = r(s, '''                    m.focus_loss = None;
                    m.dirty = true;
                    if st.lab {''', '''                    m.focus_loss = None;
                    m.dirty = true;
                    if st.key_timeline {
                        println!("qa-pending generation={} event=focus ns={} pending={} dirty={} due={} configured={} test_t={}", m.generation, monotonic_ns(), m.pending, m.dirty, m.animation.due, m.layer.configured(), m.state.query() == "t");
                    }
                    if st.lab {''')
    return s.encode()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("archive", type=Path)
    p.add_argument("v5_script", type=Path)
    p.add_argument("--check", action="store_true")
    args = p.parse_args()
    if not args.check and (args.archive / ".git").exists():
        p.error("refusing to alter a Git checkout")
    result = overlay(args.archive, args.v5_script)
    if not args.check:
        source = args.archive / PATH
        temporary = source.with_suffix(".diagnostic.tmp")
        with temporary.open("xb") as f:
            f.write(result)
        temporary.replace(source)
    print(hashlib.sha256(result).hexdigest())


if __name__ == "__main__":
    main()
