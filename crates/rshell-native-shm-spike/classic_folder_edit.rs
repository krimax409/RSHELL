//! One transient, explicitly opened folder title edit. No filesystem work
//! is performed until the dedicated confirmation can use the catalog writer.
use crate::native_catalog::{Catalog, FolderRenameTarget};

const LIMIT: usize = 40;

pub(crate) struct FolderEdit {
    pub generation: u64,
    target: FolderRenameTarget,
    value: String,
    preedit: String,
    preedit_caret: Option<usize>,
    pub refused: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct FolderTitle<'a> {
    pub text: &'a str,
    pub preedit: &'a str,
    pub preedit_caret: Option<usize>,
    pub refused: bool,
    pub focused: bool,
}

impl FolderEdit {
    pub fn new(target: FolderRenameTarget, generation: u64) -> Self {
        Self {
            generation,
            value: target.name().to_owned(),
            target,
            preedit: String::new(),
            preedit_caret: Some(0),
            refused: false,
        }
    }

    pub fn view(&self, focused: bool) -> FolderTitle<'_> {
        FolderTitle {
            text: &self.value,
            preedit: &self.preedit,
            preedit_caret: self.preedit_caret,
            refused: self.refused,
            focused,
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn composing(&self) -> bool {
        !self.preedit.is_empty()
    }

    pub fn change(&mut self, before: u32, text: &str) -> bool {
        let changed = edit(&mut self.value, before, text);
        self.refused &= !changed;
        changed
    }

    pub fn backspace(&mut self) -> bool {
        let changed = self.value.pop().is_some();
        self.refused &= !changed;
        changed
    }

    pub fn clear(&mut self) -> bool {
        let changed = !self.value.is_empty();
        self.value.clear();
        self.refused &= !changed;
        changed
    }

    pub fn set_preedit(&mut self, text: &str, cursor: i32) -> bool {
        let next: String = text
            .chars()
            .filter(|c| !c.is_control())
            .take(LIMIT.saturating_sub(self.value.chars().count()))
            .collect();
        let caret = usize::try_from(cursor).ok().map(|pos| {
            let mut end = pos.min(next.len());
            while !next.is_char_boundary(end) {
                end -= 1;
            }
            end
        });
        if self.preedit == next && self.preedit_caret == caret {
            return false;
        }
        self.preedit = next;
        self.preedit_caret = caret;
        true
    }

    pub fn commit(&mut self, catalog: &mut Catalog) -> bool {
        if self.composing() {
            return false;
        }
        let name = self.value.trim();
        if self.value == self.target.name()
            || name == self.target.name()
            || name.is_empty() && self.target.name() == crate::state::DEFAULT_FOLDER_NAME
        {
            // Accept an unchanged edit without using the persistent writer.
            return true;
        }
        let accepted = catalog.commit_folder_rename(&self.target, &self.value);
        self.refused = !accepted;
        accepted
    }
}

fn edit(value: &mut String, before: u32, text: &str) -> bool {
    let len = value.len();
    let mut changed = false;
    if let Some(start) = len
        .checked_sub(before as usize)
        .filter(|&i| i < len && value.is_char_boundary(i))
    {
        value.truncate(start);
        changed = true;
    }
    let space = LIMIT.saturating_sub(value.chars().count());
    for ch in text.chars().filter(|c| !c.is_control()).take(space) {
        changed = true;
        value.push(ch);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inline_draft_does_not_cut_utf8_or_allow_controls_and_respects_the_cap() {
        let mut name = "Печать".into();
        assert!(!edit(&mut name, 1, ""));
        assert_eq!(name, "Печать");
        assert!(edit(&mut name, 2, "\nян"));
        assert_eq!(name, "Печатян");
        assert!(edit(&mut name, 0, &"Я".repeat(80)));
        assert_eq!(name.chars().count(), LIMIT);
        assert!(std::str::from_utf8(name.as_bytes()).is_ok());
        assert!(!edit(&mut name, 0, "а"));
        let mut long = "я".repeat(45);
        assert!(!edit(&mut long, 0, "ш"));
        assert_eq!(long.chars().count(), 45);
        assert!(edit(&mut long, 12, "к"));
        assert_eq!(long.chars().count(), 40);
    }
}
