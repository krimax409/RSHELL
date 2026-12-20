//! Classic launcher state and selection without rendering or platform I/O.
use crate::{native_catalog::Catalog, state::Pin};
use std::collections::HashMap;

pub(crate) const HOME_COLS: usize = 6;
pub(crate) const FOLDER_COLS: usize = 4;
const PIN_ROWS: usize = 2;
const SEARCH_LIMIT: usize = 40;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Item {
    App(usize),
    Folder(usize),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    None,
    Launch(usize),
    Close,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum View {
    Home,
    Search,
    Folder(usize),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Section {
    Pinned,
    All,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Row {
    Gap(u16),
    Header(Section),
    EmptyPins,
    EndZone,
    Pins { start: usize, len: usize },
    Apps { start: usize, len: usize },
}
impl Row {
    fn len(self) -> usize {
        match self {
            Self::Pins { len, .. } | Self::Apps { len, .. } => len,
            _ => 0,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScrollTarget {
    Top,
    HomeRow(usize),
    SearchRow(usize),
    FolderRow(usize),
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Key {
    Text(String),
    Backspace,
    Clear,
    Rename,
    Context,
    Escape,
    Enter,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Tab,
}

pub(crate) struct ClassicMenu {
    query: String,
    preedit: String,
    preedit_caret: Option<usize>,
    pins: Vec<Item>,
    rows: Vec<Row>,
    all_header: usize,
    expanded: bool,
    home_sel: Option<(usize, usize)>,
    results: Vec<usize>,
    search_sel: usize,
    folder: Option<usize>,
    folder_apps: Vec<usize>,
    folder_sel: Option<usize>,
    scroll: Option<ScrollTarget>,
}

impl ClassicMenu {
    pub fn new(catalog: &Catalog) -> Self {
        let by_id: HashMap<_, _> = catalog
            .entries()
            .iter()
            .enumerate()
            .map(|(i, a)| (a.id.as_str(), i))
            .collect();
        let pins = catalog
            .pins()
            .iter()
            .enumerate()
            .filter_map(|(i, pin)| match pin {
                Pin::App(id) => by_id.get(id.as_str()).copied().map(Item::App),
                Pin::Folder { apps, .. }
                    if apps.iter().any(|id| by_id.contains_key(id.as_str())) =>
                {
                    Some(Item::Folder(i))
                }
                Pin::Folder { .. } => None,
            })
            .collect();
        let mut menu = Self {
            query: String::new(),
            preedit: String::new(),
            preedit_caret: Some(0),
            pins,
            rows: Vec::new(),
            all_header: 0,
            expanded: false,
            home_sel: None,
            results: Vec::new(),
            search_sel: 0,
            folder: None,
            folder_apps: Vec::new(),
            folder_sel: None,
            scroll: Some(ScrollTarget::Top),
        };
        menu.rebuild_rows(catalog.entries().len());
        menu
    }
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    pub fn set_preedit(&mut self, text: String) -> bool {
        let end = text.len() as i32;
        self.set_positioned_preedit(text, (end, end))
    }

    pub fn preedit_caret(&self) -> Option<usize> {
        self.preedit_caret
    }

    pub fn set_positioned_preedit(&mut self, text: String, cursor: (i32, i32)) -> bool {
        let next: String = text
            .chars()
            .filter(|ch| !ch.is_control())
            .take(512)
            .collect();
        let caret = match cursor {
            (-1, -1) if !next.is_empty() => None,
            (start, end)
                if start >= 0
                    && end >= 0
                    && text == next
                    && next.is_char_boundary(start as usize)
                    && next.is_char_boundary(end as usize) =>
            {
                Some(end as usize)
            }
            _ => Some(next.len()),
        };
        if self.preedit == next && self.preedit_caret == caret {
            return false;
        }
        self.preedit = next;
        self.preedit_caret = caret;
        true
    }

    pub fn ime_edit(&mut self, catalog: &Catalog, before: u32, after: u32, text: &str) -> bool {
        let cursor = self.query.len();
        let start = cursor.checked_sub(before as usize);
        let mut edited = if let Some(start) = start
            .filter(|&start| after == 0 && self.query.is_char_boundary(start) && start != cursor)
        {
            self.query.truncate(start);
            true
        } else {
            false
        };
        for ch in text.chars().filter(|ch| !ch.is_control()).take(1024) {
            if self.query.len() + ch.len_utf8() > 4000 {
                break;
            }
            self.query.push(ch);
            edited = true;
        }
        if edited {
            self.update_query(catalog);
        }
        edited
    }

    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn view(&self) -> View {
        if !self.query.is_empty() {
            View::Search
        } else {
            self.folder.map_or(View::Home, View::Folder)
        }
    }
    pub fn home_rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn results(&self) -> &[usize] {
        &self.results
    }
    pub fn folder_items(&self) -> &[usize] {
        &self.folder_apps
    }
    pub fn home_selection(&self) -> Option<(usize, usize)> {
        self.home_sel
    }
    pub fn search_selection(&self) -> Option<usize> {
        (self.search_sel < self.results.len()).then_some(self.search_sel)
    }
    pub fn folder_selection(&self) -> Option<usize> {
        self.folder_sel
    }
    pub fn take_scroll_target(&mut self) -> Option<ScrollTarget> {
        self.scroll.take()
    }

    pub fn home_item(&self, row: usize, col: usize) -> Option<Item> {
        match *self.rows.get(row)? {
            Row::Pins { start, len } if col < len => self.pins.get(start + col).copied(),
            Row::Apps { start, len } if col < len => Some(Item::App(start + col)),
            _ => None,
        }
    }

    pub fn toggle_pins_expanded(&mut self, catalog: &Catalog) {
        self.set_pins_expanded(catalog, !self.expanded);
    }

    pub fn refresh_pins(&mut self, catalog: &Catalog) {
        if self.folder.is_some() {
            let selected = self.folder_sel.and_then(|i| self.folder_apps.get(i).copied());
            let prior = &self.folder_apps;
            let ids = catalog.entries();
            let folder = catalog.pins().iter().enumerate().find_map(|(i, pin)| {
                let Pin::Folder { apps, .. } = pin else { return None };
                apps.iter().any(|id| {
                    prior.iter().any(|&index| ids.get(index).is_some_and(|app| &app.id == id))
                }).then_some((i, apps))
            });
            match folder {
                Some((index, apps)) => {
                    self.folder = Some(index);
                    self.folder_apps = apps.iter()
                        .filter_map(|id| ids.iter().position(|app| &app.id == id))
                        .collect();
                    self.folder_sel = selected.and_then(|app| self.folder_apps.iter().position(|&i| i == app));
                    if let Some(i) = self.folder_sel {
                        self.scroll = Some(ScrollTarget::FolderRow(i / FOLDER_COLS));
                    }
                }
                None => {
                    self.folder = None;
                    self.folder_apps.clear();
                    self.folder_sel = None;
                }
            }
        }
        let updated = Self::new(catalog);
        self.pins = updated.pins;
        self.home_sel = None;
        self.rebuild_rows(catalog.entries().len());
    }

    pub fn set_pins_expanded(&mut self, catalog: &Catalog, expanded: bool) {
        if self.expanded != expanded {
            let previous = self.home_sel;
            let was_all = previous.is_some_and(|(r, _)| r > self.all_header);
            let old_header = self.all_header;
            self.expanded = expanded;
            self.rebuild_rows(catalog.entries().len());
            self.home_sel = previous.and_then(|(r, c)| {
                let r = if was_all {
                    self.all_header + (r - old_header)
                } else {
                    r
                };
                self.home_item(r, c).map(|_| (r, c))
            });
        }
    }

    fn rebuild_rows(&mut self, apps: usize) {
        self.rows.clear();
        self.rows
            .extend([Row::Gap(12), Row::Header(Section::Pinned)]);
        let pins = if self.expanded {
            self.pins.len()
        } else {
            self.pins.len().min(HOME_COLS * PIN_ROWS)
        };
        if pins == 0 {
            self.rows.push(Row::EmptyPins);
        }
        for start in (0..pins).step_by(HOME_COLS) {
            self.rows.push(Row::Pins {
                start,
                len: HOME_COLS.min(pins - start),
            });
        }
        self.rows
            .push(if pins != 0 && pins.is_multiple_of(HOME_COLS) {
                Row::EndZone
            } else {
                Row::Gap(18)
            });
        self.all_header = self.rows.len();
        self.rows.push(Row::Header(Section::All));
        for start in (0..apps).step_by(HOME_COLS) {
            self.rows.push(Row::Apps {
                start,
                len: HOME_COLS.min(apps - start),
            });
        }
        self.rows.push(Row::Gap(16));
    }

    pub fn selection(&self) -> Option<Item> {
        match self.view() {
            View::Home => self.home_sel.and_then(|(r, c)| self.home_item(r, c)),
            View::Search => self.results.get(self.search_sel).copied().map(Item::App),
            View::Folder(_) => self
                .folder_sel
                .and_then(|i| self.folder_apps.get(i).copied())
                .map(Item::App),
        }
    }

    pub fn activate(&mut self, catalog: &Catalog, item: Item) -> Action {
        match item {
            Item::App(index) if catalog.entries().get(index).is_some() => Action::Launch(index),
            Item::Folder(index) if matches!(self.view(), View::Home) => {
                if let Some(Pin::Folder { apps, .. }) = catalog.pins().get(index) {
                    self.folder_apps = apps
                        .iter()
                        .filter_map(|id| catalog.entries().iter().position(|a| &a.id == id))
                        .collect();
                    if !self.folder_apps.is_empty() {
                        self.folder = Some(index);
                        self.folder_sel = None;
                        self.scroll = Some(ScrollTarget::Top);
                    }
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    fn update_query(&mut self, catalog: &Catalog) {
        self.folder = None;
        self.folder_apps.clear();
        self.folder_sel = None;
        self.results = catalog.ranked(&self.query, SEARCH_LIMIT);
        self.search_sel = 0;
        self.scroll = Some(ScrollTarget::Top);
    }

    fn next_row(&self, from: isize, step: isize) -> Option<usize> {
        let mut i = from;
        while i >= 0 {
            let row = self.rows.get(i as usize)?;
            if row.len() != 0 {
                return Some(i as usize);
            }
            i += step;
        }
        None
    }

    fn move_home(&mut self, key: Key) {
        let Some(first) = self.next_row(0, 1) else {
            return;
        };
        let r = if let Some((r, _)) = self.home_sel {
            r
        } else {
            if !matches!(key, Key::Home | Key::End | Key::Tab) {
                self.home_sel = Some((first, 0));
                self.scroll = Some(ScrollTarget::Top);
                return;
            }
            first
        };
        let c = self.home_sel.map_or(0, |(_, c)| c);
        let last = self
            .next_row(self.rows.len() as isize - 1, -1)
            .unwrap_or(first);
        let (nr, nc) = match key {
            Key::Home => (first, 0),
            Key::End => (last, self.rows[last].len() - 1),
            Key::Tab if self.home_sel.is_some_and(|(r, _)| r > self.all_header) => {
                self.home_sel = (first < self.all_header).then_some((first, 0));
                self.scroll = Some(ScrollTarget::Top);
                return;
            }
            Key::Tab => {
                if let Some(next) = self.next_row(self.all_header as isize + 1, 1) {
                    self.home_sel = Some((next, 0));
                    self.scroll = Some(ScrollTarget::HomeRow(self.all_header));
                }
                return;
            }
            Key::Left if c > 0 => (r, c - 1),
            Key::Right if c + 1 < self.rows[r].len() => (r, c + 1),
            Key::Left => self
                .next_row(r as isize - 1, -1)
                .map_or((r, c), |x| (x, self.rows[x].len() - 1)),
            Key::Right => self.next_row(r as isize + 1, 1).map_or((r, c), |x| (x, 0)),
            Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
                let step = if matches!(key, Key::Up | Key::PageUp) {
                    -1
                } else {
                    1
                };
                let count = if matches!(key, Key::PageUp | Key::PageDown) {
                    5
                } else {
                    1
                };
                let mut row = r;
                for _ in 0..count {
                    if let Some(next) = self.next_row(row as isize + step, step) {
                        row = next;
                    } else {
                        break;
                    }
                }
                (row, c.min(self.rows[row].len() - 1))
            }
            _ => return,
        };
        self.home_sel = Some((nr, nc));
        let header = nr
            .checked_sub(1)
            .filter(|i| matches!(self.rows[*i], Row::Header(_)));
        self.scroll = Some(if nr == first && header.is_some() {
            ScrollTarget::Top
        } else {
            ScrollTarget::HomeRow(if key == Key::Up {
                header.unwrap_or(nr)
            } else {
                nr
            })
        });
    }

    pub fn key(&mut self, catalog: &Catalog, key: Key) -> Action {
        match key {
            Key::Escape => {
                if self.folder.take().is_some() {
                    self.folder_apps.clear();
                    self.folder_sel = None;
                    self.scroll = self.home_sel.map(|(r, _)| ScrollTarget::HomeRow(r));
                } else if !self.query.is_empty() {
                    self.query.clear();
                    self.update_query(catalog);
                } else {
                    return Action::Close;
                }
            }
            Key::Enter => {
                if let Some(item) = self.selection() {
                    let action = self.activate(catalog, item);
                    if matches!(item, Item::Folder(_)) && !self.folder_apps.is_empty() {
                        self.folder_sel = Some(0);
                    }
                    return action;
                }
            }
            Key::Text(text) => {
                let mut changed = false;
                for ch in text.chars().filter(|ch| !ch.is_control()) {
                    if self.query.len() + ch.len_utf8() > 4000 {
                        break;
                    }
                    if ch == ' ' && self.query.is_empty() {
                        continue;
                    }
                    self.query.push(ch);
                    changed = true;
                }
                if changed {
                    self.update_query(catalog);
                }
            }
            Key::Backspace => {
                if self.query.pop().is_some() {
                    self.update_query(catalog);
                }
            }
            Key::Clear => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.update_query(catalog);
                }
            }
            key => match self.view() {
                View::Home => self.move_home(key),
                View::Search if !self.results.is_empty() => {
                    let end = self.results.len() - 1;
                    self.search_sel = match key {
                        Key::Up => self.search_sel.saturating_sub(1),
                        Key::Down => (self.search_sel + 1).min(end),
                        Key::PageUp => self.search_sel.saturating_sub(8),
                        Key::PageDown => (self.search_sel + 8).min(end),
                        Key::Home => 0,
                        Key::End => end,
                        _ => return Action::None,
                    };
                    self.scroll = Some(if self.search_sel == 0 {
                        ScrollTarget::Top
                    } else {
                        ScrollTarget::SearchRow(self.search_sel + 2)
                    });
                }
                View::Folder(_) if !self.folder_apps.is_empty() => {
                    if !matches!(
                        key,
                        Key::Left | Key::Right | Key::Up | Key::Down | Key::PageUp | Key::PageDown
                    ) {
                        return Action::None;
                    }
                    let n = self.folder_apps.len();
                    let next = if let Some(s) = self.folder_sel {
                        match key {
                            Key::Left => s.saturating_sub(1),
                            Key::Right => (s + 1).min(n - 1),
                            Key::Up if s >= FOLDER_COLS => s - FOLDER_COLS,
                            Key::Down if s + FOLDER_COLS < n => s + FOLDER_COLS,
                            _ => s,
                        }
                    } else {
                        0
                    };
                    self.folder_sel = Some(next);
                    self.scroll = Some(ScrollTarget::FolderRow(next / FOLDER_COLS));
                }
                _ => {}
            },
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::AppEntry;

    #[test]
    fn ime_keeps_preedit_out_of_query_and_rejects_split_character_deletion() {
        let catalog = fixture();
        let mut menu = ClassicMenu::new(&catalog);
        assert!(menu.set_positioned_preedit("日本".into(), (-1, -1)));
        assert_eq!(menu.preedit_caret(), None);
        assert!(menu.set_positioned_preedit("日本".into(), (3, 3)));
        assert_eq!(menu.preedit_caret(), Some(3));
        assert!(menu.set_positioned_preedit("日本".into(), (1, 1)));
        assert_eq!(menu.preedit_caret(), Some(6));
        assert!(menu.set_preedit("に".into()));
        assert!(menu.query().is_empty());
        assert!(menu.ime_edit(&catalog, 0, 0, "日本"));
        assert!(!menu.ime_edit(&catalog, 1, 0, ""));
        assert!(!menu.ime_edit(&catalog, 3, 1, ""));
        assert_eq!(menu.query(), "日本");
        assert!(menu.ime_edit(&catalog, 3, 0, "語"));
        assert_eq!(menu.query(), "日語");
    }

    fn fixture() -> Catalog {
        let apps = (0..1000)
            .map(|i| AppEntry {
                id: format!("app-{i}"),
                name: if i == 999 {
                    "Терминал".to_owned()
                } else {
                    format!("Application {i:04}")
                },
                ..Default::default()
            })
            .collect();
        Catalog::fixture(
            apps,
            vec![
                Pin::App("removed".into()),
                Pin::Folder {
                    name: "Editors".into(),
                    apps: vec![
                        "removed".into(),
                        "app-4".into(),
                        "app-5".into(),
                        "app-6".into(),
                        "app-7".into(),
                        "app-8".into(),
                    ],
                },
                Pin::App("app-12".into()),
            ],
        )
    }

    #[test]
    fn large_catalog_compact_rows_search_cap_and_unicode() {
        let catalog = fixture();
        let mut menu = ClassicMenu::new(&catalog);
        assert_eq!(menu.home_rows().len(), 173);
        assert_eq!(menu.home_item(2, 0), Some(Item::Folder(1)));
        assert_eq!(menu.home_item(2, 1), Some(Item::App(12)));
        menu.key(&catalog, Key::Tab);
        assert_eq!(menu.selection(), Some(Item::App(0)));
        assert!(matches!(
            menu.take_scroll_target(),
            Some(ScrollTarget::HomeRow(_))
        ));
        menu.key(&catalog, Key::End);
        assert_eq!(menu.selection(), Some(Item::App(999)));
        menu.key(&catalog, Key::Text("application".into()));
        assert_eq!(menu.results().len(), 40);
        menu.key(&catalog, Key::PageDown);
        assert_eq!(menu.search_selection(), Some(8));
        menu.key(&catalog, Key::End);
        assert_eq!(menu.key(&catalog, Key::Enter), Action::Launch(39));
        assert_eq!(menu.key(&catalog, Key::Escape), Action::None);
        menu.key(&catalog, Key::Text("Термя".into()));
        menu.key(&catalog, Key::Backspace);
        assert_eq!(menu.query(), "Терм");
        assert_eq!(menu.key(&catalog, Key::Enter), Action::Launch(999));
        assert_eq!(menu.key(&catalog, Key::Escape), Action::None);
        assert_eq!(menu.key(&catalog, Key::Escape), Action::Close);
    }

    #[test]
    fn open_folder_refresh_uses_new_order_and_keeps_keyboard_app() {
        use crate::state::{Dragged, DropAt};
        let mut catalog = fixture();
        let mut menu = ClassicMenu::new(&catalog);
        menu.key(&catalog, Key::Home);
        menu.key(&catalog, Key::Enter);
        assert!(catalog.drop_classic_pin(
            &Dragged::App("app-4".into()),
            &DropAt::InFolder { target: "app-8".into(), after: true },
        ));
        menu.refresh_pins(&catalog);
        assert_eq!(menu.folder_items(), [5, 6, 7, 8, 4], "open folder must follow the persisted order");
        assert_eq!(menu.selection(), Some(Item::App(4)));
        assert_eq!(menu.key(&catalog, Key::Enter), Action::Launch(4));
        for n in 4..8 {
            assert!(catalog.drop_classic_pin(&Dragged::App(format!("app-{n}")), &DropAt::End));
        }
        // The mock has an uninstalled id in the former folder. Visible one-
        // member groups remain real groups, but removal of every live member
        // must close the open view rather than leave stale clickable apps.
        assert!(catalog.drop_classic_pin(&Dragged::App("app-8".into()), &DropAt::End));
        menu.refresh_pins(&catalog);
        assert_eq!(menu.view(), View::Home);
        assert!(menu.folder_items().is_empty());
    }

    #[test]
    fn four_column_folder_and_layered_escape() {
        let catalog = fixture();
        let mut menu = ClassicMenu::new(&catalog);
        menu.key(&catalog, Key::Home);
        assert_eq!(menu.key(&catalog, Key::Enter), Action::None);
        assert_eq!(menu.view(), View::Folder(1));
        assert_eq!(menu.folder_items(), [4, 5, 6, 7, 8]);
        assert_eq!(menu.selection(), Some(Item::App(4)));
        menu.key(&catalog, Key::Down);
        assert_eq!(menu.selection(), Some(Item::App(8)));
        assert_eq!(menu.take_scroll_target(), Some(ScrollTarget::FolderRow(1)));
        assert_eq!(menu.key(&catalog, Key::Escape), Action::None);
        assert_eq!(menu.selection(), Some(Item::Folder(1)));
    }
}
