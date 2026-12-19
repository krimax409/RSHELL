//! Window drawer data borrowed from the real current compositor and catalog snapshot.
//! Window operations are dispatched later through the peer-checked bar adapter.
use crate::{
    asset_glyphs,
    classic_bar_popup_scene::{PopupEntry, PopupGlyph, PopupItem, PopupMenu},
    hypr,
    native_catalog::Catalog,
};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub(crate) enum TaskAction {
    Focus(String),
    NewWindow(usize),
    Close(String),
}

struct TaskRow {
    title: String,
    icon: Option<PathBuf>,
    fallback: Option<&'static str>,
    action: TaskAction,
}

pub(crate) struct TaskPopup {
    title: &'static str,
    tag: String,
    rows: Vec<Option<TaskRow>>,
}
fn class(c: &hypr::Client) -> &str {
    if c.class.is_empty() {
        &c.initial_class
    } else {
        &c.class
    }
}
fn launcher(catalog: &Catalog, class: &str) -> Option<usize> {
    if class.is_empty() {
        return None;
    }
    let lower = class.to_lowercase();
    catalog
        .entries()
        .iter()
        .position(|a| a.id == class || a.id == lower)
        .or_else(|| {
            catalog.entries().iter().position(|a| {
                a.wm_class
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(class))
            })
        })
        .or_else(|| {
            catalog.entries().iter().position(|a| {
                let id = a.id.to_lowercase();
                id.ends_with(&format!(".{lower}")) || lower.ends_with(&format!(".{id}"))
            })
        })
        .or_else(|| {
            catalog.entries().iter().position(|a| {
                a.exec
                    .first()
                    .and_then(|e| std::path::Path::new(e).file_name())
                    .is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(class))
            })
        })
        .or_else(|| {
            catalog
                .entries()
                .iter()
                .position(|a| a.name.eq_ignore_ascii_case(class))
        })
}

pub(crate) fn launcher_for_window(
    catalog: &Catalog,
    snap: &hypr::Snapshot,
    address: &str,
) -> Option<usize> {
    launcher(
        catalog,
        class(snap.clients.iter().find(|c| c.address == address)?),
    )
}
impl TaskPopup {
    pub fn drawer(catalog: &Catalog, snap: &hypr::Snapshot, addresses: &[String]) -> Option<Self> {
        let rows: Vec<_> = addresses
            .iter()
            .filter_map(|addr| {
                let c = snap.clients.iter().find(|c| &c.address == addr)?;
                let app = launcher(catalog, class(c)).and_then(|i| catalog.entries().get(i));
                let title = if c.title.is_empty() {
                    app.map_or(class(c), |a| &a.name).to_owned()
                } else {
                    c.title.clone()
                };
                Some(Some(TaskRow {
                    title,
                    icon: app.and_then(|a| a.icon_path.clone()),
                    fallback: None,
                    action: TaskAction::Focus(addr.clone()),
                }))
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        Some(Self {
            title: "Windows",
            tag: format!("{:02}", rows.len()),
            rows,
        })
    }

    pub fn context(catalog: &Catalog, snap: &hypr::Snapshot, address: &str) -> Option<Self> {
        let c = snap.clients.iter().find(|c| c.address == address)?;
        let mut rows = vec![Some(TaskRow {
            title: "Focus".into(),
            icon: None,
            fallback: None,
            action: TaskAction::Focus(address.to_owned()),
        })];
        let app =
            launcher(catalog, class(c)).and_then(|i| catalog.entries().get(i).map(|a| (i, a)));
        if let Some((i, app)) = app {
            rows.push(Some(TaskRow {
                title: format!("New window · {}", app.name),
                icon: app.icon_path.clone(),
                fallback: Some(asset_glyphs::BAR_LAUNCH),
                action: TaskAction::NewWindow(i),
            }));
        }
        rows.push(None);
        rows.push(Some(TaskRow {
            title: "Close window".into(),
            icon: None,
            fallback: Some(asset_glyphs::BAR_CLOSE),
            action: TaskAction::Close(address.to_owned()),
        }));
        let name = app.map_or(class(c), |(_, a)| &a.name);
        Some(Self {
            title: "Window",
            tag: name.chars().take(16).collect(),
            rows,
        })
    }

    pub fn with_menu<R>(&self, render: impl FnOnce(&PopupMenu<'_, TaskAction>) -> R) -> R {
        let entries = self
            .rows
            .iter()
            .map(|row| match row {
                Some(row) => PopupEntry::Item(PopupItem {
                    label: &row.title,
                    enabled: true,
                    check: None,
                    glyph: row
                        .icon
                        .as_deref()
                        .map(PopupGlyph::File)
                        .or_else(|| row.fallback.map(PopupGlyph::Svg))
                        .unwrap_or(PopupGlyph::None),
                    submenu: false,
                    primary: Some(&row.action),
                    secondary: None,
                }),
                None => PopupEntry::Separator,
            })
            .collect::<Vec<_>>();
        render(&PopupMenu {
            title: self.title,
            tag: &self.tag,
            entries: &entries,
        })
    }
}
