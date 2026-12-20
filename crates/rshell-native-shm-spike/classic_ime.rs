use super::*;
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3 as manager, zwp_text_input_v3 as input,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Search(u64),
    FolderName(u64, u64),
}
impl Target {
    fn of(menu: &Menu) -> Self {
        menu.folder_edit.as_ref().map_or(Self::Search(menu.generation), |edit| {
            Self::FolderName(menu.generation, edit.generation)
        })
    }

    fn surrounding(menu: &Menu) -> &str {
        menu.folder_edit.as_ref().map_or_else(|| menu.state.query(), |edit| edit.value())
    }
}

#[derive(Default)]
pub(super) struct Ime {
    pub(super) wire: Option<input::ZwpTextInputV3>,
    surface: Option<wl_surface::WlSurface>,
    epoch: Option<u32>,
    target: Option<Target>,
    serial: u32,
    sent: String,
    cursor_rect: Option<(i32, i32, i32, i32)>,
    defer: bool,
    pub(super) external_change: bool,
    batch: Batch,
}
#[derive(Default)]
struct Batch {
    preedit: String,
    preedit_cursor: (i32, i32),
    commit: String,
    before: u32,
    after: u32,
}
impl Ime {
    pub(super) fn sync(&mut self, mut menu: Option<&mut Menu>) {
        let Some(wire) = &self.wire else { return };
        if let Some(m) = menu.as_deref_mut().filter(|m| m.power.is_some()) {
            Self::cancel_preedit(m);
        }
        let menu = menu.filter(|m| {
            m.focused && m.power.is_none() && self.surface.as_ref() == Some(&m.layer.surface)
        });
        let Some(menu) = menu else {
            if self.epoch.take().is_some() && self.surface.is_some() {
                wire.disable();
                wire.commit();
                self.serial = self.serial.wrapping_add(1);
            }
            self.target = None;
            self.batch = Batch::default();
            self.defer = false;
            self.external_change = false;
            return;
        };
        let target = Target::of(menu);
        if self.target != Some(target) {
            // Search and folder naming can share a Wayland surface, but not
            // pending text-input batches. Use a new enable/commit epoch.
            if self.epoch.take().is_some() {
                wire.disable();
                wire.commit();
                self.serial = self.serial.wrapping_add(1);
            }
            self.batch = Batch::default();
            self.defer = false;
            self.external_change = false;
            self.sent.clear();
            self.cursor_rect = None;
            self.target = Some(target);
        }
        let enabling = self.epoch.is_none();
        let cursor_rect = menu.ime_cursor_rect;
        if self.defer
            || (!enabling
                && !self.external_change
                && self.sent == Target::surrounding(menu)
                && self.cursor_rect == cursor_rect)
        {
            return;
        }
        if enabling {
            wire.enable();
            wire.set_content_type(input::ContentHint::None, input::ContentPurpose::Normal);
        }
        if std::mem::take(&mut self.external_change) && !enabling {
            wire.set_text_change_cause(input::ChangeCause::Other);
        }
        self.sent.clear();
        // Protocol messages are capped at 4000 bytes. This field's cursor is at its end.
        let query = Target::surrounding(menu);
        let mut start = query.len().saturating_sub(4000);
        while !query.is_char_boundary(start) {
            start += 1;
        }
        self.sent.push_str(&query[start..]);
        let cursor = self.sent.len() as i32;
        wire.set_surrounding_text(self.sent.clone(), cursor, cursor);
        if let Some((x, y, w, h)) = cursor_rect {
            wire.set_cursor_rectangle(x, y, w, h);
        }
        self.cursor_rect = cursor_rect;
        wire.commit();
        self.serial = self.serial.wrapping_add(1);
        if enabling {
            self.epoch = Some(self.serial);
        }
    }

    pub(super) fn cancel_preedit(menu: &mut Menu) {
        if let Some(edit) = menu.folder_edit.as_mut() {
            menu.dirty |= edit.set_preedit("", 0);
        }
        if !menu.state.preedit().is_empty() {
            menu.state.set_preedit(String::new());
            menu.dirty = true;
        }
    }
}

delegate_noop!(Classic: ignore manager::ZwpTextInputManagerV3);

impl Dispatch<input::ZwpTextInputV3, ()> for Classic {
    fn event(
        st: &mut Self,
        _: &input::ZwpTextInputV3,
        event: input::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            input::Event::Enter { surface } => {
                if let Some(menu) = st.menu.as_mut() {
                    Ime::cancel_preedit(menu);
                }
                st.ime.epoch = None;
                st.ime.target = None;
                st.ime.batch = Batch::default();
                st.ime.defer = false;
                st.ime.external_change = false;
                st.ime.surface = Some(surface);
            }
            input::Event::Leave { surface } if st.ime.surface.as_ref() == Some(&surface) => {
                if let Some(menu) = st.menu.as_mut() {
                    Ime::cancel_preedit(menu);
                }
                st.ime.surface = None;
                st.ime.epoch = None;
                st.ime.target = None;
                st.ime.batch = Batch::default();
                st.ime.defer = false;
                st.ime.external_change = false;
            }
            input::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                st.ime.batch.preedit = text.unwrap_or_default();
                st.ime.batch.preedit_cursor = (cursor_begin, cursor_end);
            }
            input::Event::CommitString { text } => st.ime.batch.commit = text.unwrap_or_default(),
            input::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                st.ime.batch.before = before_length;
                st.ime.batch.after = after_length;
            }
            input::Event::Done { serial } => {
                let b = std::mem::take(&mut st.ime.batch);
                let Some(epoch) = st.ime.epoch else { return };
                if !current_focus_serial(epoch, st.ime.serial, serial) {
                    return;
                }
                let Some(m) = st.menu.as_mut().filter(|m| {
                    m.focused
                        && m.power.is_none()
                        && st.ime.surface.as_ref() == Some(&m.layer.surface)
                }) else {
                    return;
                };
                if st.ime.target != Some(Target::of(m)) {
                    return;
                }
                st.ime.defer = serial != st.ime.serial;
                // Offsets belong to the snapshot acknowledged by this batch.
                let before = safe_delete(
                    serial == st.ime.serial && !st.ime.external_change,
                    Target::surrounding(m),
                    &st.ime.sent,
                    b.before,
                    b.after,
                );
                if let Some(edit) = m.folder_edit.as_mut() {
                    let edited = edit.change(before, &b.commit);
                    let painted = edit.set_preedit(&b.preedit, b.preedit_cursor.1);
                    m.dirty |= edited || painted;
                    if st.lab && (edited || painted) {
                        println!(
                            "classic-folder-ime committed={} deleted={}",
                            edited && !b.commit.is_empty(), before != 0,
                        );
                    }
                    return;
                }
                let edited = m.state.ime_edit(&st.catalog, before, 0, &b.commit);
                let painted = m.state.set_positioned_preedit(b.preedit, b.preedit_cursor);
                m.search_engaged |= edited && !m.state.query().is_empty();
                m.dirty |= edited || painted;
                if let Some(target) = m.state.take_scroll_target() {
                    m.scroll.apply(&m.state, target);
                }
                if st.lab && (edited || painted) {
                    println!(
                        "classic-ime-done committed={} deleted={}",
                        edited && !b.commit.is_empty(),
                        before != 0
                    );
                }
            }
            _ => {}
        }
    }
}

fn safe_delete(current: bool, query: &str, sent: &str, before: u32, after: u32) -> u32 {
    if current
        && query == sent
        && after == 0
        && query
            .len()
            .checked_sub(before as usize)
            .is_some_and(|i| query.is_char_boundary(i))
    {
        before
    } else {
        0
    }
}

fn current_focus_serial(enabled: u32, sent: u32, received: u32) -> bool {
    received.wrapping_sub(enabled) < 1 << 31 && sent.wrapping_sub(received) < 1 << 31
}

#[cfg(test)]
mod tests {
    use super::{current_focus_serial, safe_delete};

    #[test]
    fn rejects_destructive_offsets_against_newer_or_invalid_surrounding_text() {
        assert_eq!(safe_delete(false, "abc", "abc", 1, 0), 0);
        assert_eq!(safe_delete(true, "abc", "ab", 1, 0), 0);
        assert_eq!(safe_delete(true, "aт", "aт", 1, 0), 0);
        assert_eq!(safe_delete(true, "aт", "aт", 2, 1), 0);
        assert_eq!(safe_delete(true, "aт", "aт", 2, 0), 2);
    }
    #[test]
    fn rejects_other_focus_or_future_serials_even_after_wrap() {
        assert!(!current_focus_serial(12, 14, 11));
        assert!(current_focus_serial(12, 14, 13));
        assert!(!current_focus_serial(12, 14, 15));
        assert!(current_focus_serial(u32::MAX, 1, 0));
        assert!(!current_focus_serial(u32::MAX, 1, u32::MAX - 1));
    }
}
