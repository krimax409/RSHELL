//! Stock tray drawer / DBusMenu rows and typed actions. No real I/O or Wayland ownership.
use crate::{
    asset_glyphs,
    classic_bar_popup_scene::{PopupEntry, PopupGlyph, PopupItem, PopupMenu},
    classic_tray::{ClassicTray, TrayRequest, TrayTarget},
};
use rshell_tray_core::tray::{MenuNode, TrayIcon, TrayItem};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PopupAction {
    Activate(TrayTarget),
    RequestMenu(TrayTarget),
    OpenSubmenu {
        request: TrayRequest,
        path: Vec<usize>,
    },
    SniClick {
        request: TrayRequest,
        id: i32,
    },
    SetHidden {
        request: TrayRequest,
        id: String,
        hidden: bool,
    },
}

impl PopupAction {
    /// At dispatch, validate the original generation and (for context actions)
    /// exact active request, never just the row index or a reused SNI key.
    pub(crate) fn is_current(&self, tray: &ClassicTray, active: Option<&TrayRequest>) -> bool {
        match self {
            Self::Activate(target) | Self::RequestMenu(target) => resolve(tray, target).is_some(),
            Self::OpenSubmenu { request, .. } | Self::SniClick { request, .. } => {
                active == Some(request) && resolve(tray, &request.target).is_some()
            }
            Self::SetHidden { request, id, .. } => {
                active == Some(request)
                    && resolve(tray, &request.target).is_some_and(|item| persisted_id(item) == id)
            }
        }
    }
}

enum Glyph {
    Sni(TrayIcon),
    Svg(&'static str),
}

enum Row {
    Item {
        label: String,
        enabled: bool,
        check: Option<bool>,
        glyph: Glyph,
        submenu: bool,
        primary: Option<PopupAction>,
        secondary: Option<PopupAction>,
    },
    Separator,
}

pub(crate) struct PopupModel {
    title: String,
    tag: String,
    rows: Vec<Row>,
}

impl PopupModel {
    /// Borrow the owned model and temporary scene rows together. An event handler
    /// should clone the selected typed action before leaving the callback.
    pub(crate) fn with_menu<R>(&self, f: impl FnOnce(&PopupMenu<'_, PopupAction>) -> R) -> R {
        let entries = self
            .rows
            .iter()
            .map(|row| match row {
                Row::Separator => PopupEntry::Separator,
                Row::Item {
                    label,
                    enabled,
                    check,
                    glyph,
                    submenu,
                    primary,
                    secondary,
                } => {
                    let glyph = match glyph {
                        Glyph::Sni(TrayIcon::None) => PopupGlyph::None,
                        Glyph::Sni(TrayIcon::Path(p)) => PopupGlyph::File(p),
                        Glyph::Sni(TrayIcon::Pixmap(p)) => PopupGlyph::Tray(p),
                        Glyph::Svg(path) => PopupGlyph::Svg(path),
                    };
                    PopupEntry::Item(PopupItem {
                        label,
                        enabled: *enabled,
                        check: *check,
                        glyph,
                        submenu: *submenu,
                        primary: primary.as_ref(),
                        secondary: secondary.as_ref(),
                    })
                }
            })
            .collect::<Vec<_>>();
        f(&PopupMenu {
            title: &self.title,
            tag: &self.tag,
            entries: &entries,
        })
    }
}

/// Targets come from the painted hit-map, not slot indices captured across tray updates.
pub(crate) fn drawer(tray: &ClassicTray, targets: &[TrayTarget]) -> Option<PopupModel> {
    let rows = targets
        .iter()
        .filter_map(|target| {
            let item = resolve(tray, target)?;
            Some(Row::Item {
                label: tray_name(item),
                enabled: true,
                check: None,
                glyph: Glyph::Sni(item.icon.clone()),
                submenu: false,
                primary: Some(PopupAction::Activate(target.clone())),
                secondary: Some(PopupAction::RequestMenu(target.clone())),
            })
        })
        .collect::<Vec<_>>();
    (!rows.is_empty()).then(|| PopupModel {
        title: "Tray overflow".into(),
        tag: format!("{:02}", rows.len()),
        rows,
    })
}

/// Map the snapshot for exactly one menu level. `path` is child offsets from the
/// DBusMenu root, so repeated node labels do not change submenu identity.
/// `hidden` describes the persisted stock tray-id setting, not simple overflow.
pub(crate) fn context(
    tray: &ClassicTray,
    request: &TrayRequest,
    root: &MenuNode,
    path: &[usize],
    hidden: bool,
) -> Option<PopupModel> {
    let item = resolve(tray, &request.target)?;
    let (parent, children) = submenu_node(root, path)?;
    let mut rows = level_rows(children, path, request);
    let (title, tag) = if path.is_empty() {
        if !rows.is_empty() {
            rows.push(Row::Separator);
        }
        rows.push(Row::Item {
            label: if hidden {
                "Show on the bar"
            } else {
                "Move to hidden icons"
            }
            .into(),
            enabled: true,
            check: None,
            submenu: false,
            glyph: Glyph::Svg(if hidden {
                asset_glyphs::PIN
            } else {
                asset_glyphs::UNPIN
            }),
            primary: Some(PopupAction::SetHidden {
                request: request.clone(),
                id: persisted_id(item).into(),
                hidden: !hidden,
            }),
            secondary: None,
        });
        ("Tray".into(), truncate(&tray_name(item), 18))
    } else {
        (
            format!("‹ {}", truncate(&parent.label, 17)),
            format!(
                "{:02}",
                children
                    .iter()
                    .filter(|n| n.visible && !n.separator)
                    .count()
            ),
        )
    };
    Some(PopupModel { title, tag, rows })
}

fn submenu_node<'a>(root: &'a MenuNode, path: &[usize]) -> Option<(&'a MenuNode, &'a [MenuNode])> {
    let mut parent = root;
    for &offset in path {
        let next = parent.children.get(offset)?;
        if !selectable(next) || next.children.is_empty() {
            return None;
        }
        parent = next;
    }
    Some((parent, &parent.children))
}

fn selectable(node: &MenuNode) -> bool {
    node.visible && node.enabled && !node.separator
}

fn level_rows(nodes: &[MenuNode], prefix: &[usize], request: &TrayRequest) -> Vec<Row> {
    level_rows_with(nodes, prefix, |n, path| {
        path.map_or(
            PopupAction::SniClick {
                request: request.clone(),
                id: n.id,
            },
            |path| PopupAction::OpenSubmenu {
                request: request.clone(),
                path,
            },
        )
    })
}

fn level_rows_with(
    nodes: &[MenuNode],
    prefix: &[usize],
    mut action: impl FnMut(&MenuNode, Option<Vec<usize>>) -> PopupAction,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for (offset, node) in nodes.iter().enumerate().filter(|(_, n)| n.visible) {
        if node.separator {
            if matches!(rows.last(), Some(Row::Item { .. })) {
                rows.push(Row::Separator);
            }
            continue;
        }
        let submenu = !node.children.is_empty();
        let primary = node.enabled.then(|| {
            action(
                node,
                submenu.then(|| {
                    let mut path = prefix.to_vec();
                    path.push(offset);
                    path
                }),
            )
        });
        rows.push(Row::Item {
            label: node.label.clone(),
            enabled: node.enabled,
            check: node.toggle.map(|(_, on)| on),
            glyph: Glyph::Sni(node.icon.clone()),
            submenu,
            primary,
            secondary: None,
        });
    }
    if matches!(rows.last(), Some(Row::Separator)) {
        rows.pop();
    }
    rows
}

fn resolve<'a>(tray: &'a ClassicTray, target: &TrayTarget) -> Option<&'a TrayItem> {
    current_item(tray.entries(), target.key(), target, |i| tray.target(i))
}

fn current_item<'a, T: PartialEq>(
    entries: &'a [TrayItem],
    key: &str,
    target: &T,
    mut current: impl FnMut(usize) -> Option<T>,
) -> Option<&'a TrayItem> {
    entries.iter().enumerate().find_map(|(i, item)| {
        (item.key == key && current(i).as_ref() == Some(target)).then_some(item)
    })
}

pub(crate) fn persisted_id(item: &TrayItem) -> &str {
    if item.id.trim().is_empty() {
        &item.title
    } else {
        &item.id
    }
}

fn tray_name(item: &TrayItem) -> String {
    if !item.title.trim().is_empty() {
        return item.title.clone();
    }
    let id = item.id.trim();
    let id = id
        .rsplit_once("_status_icon_")
        .filter(|(_, suffix)| suffix.chars().all(|c| c.is_ascii_digit()))
        .map_or(id, |(app, _)| app);
    if id.is_empty() {
        "App".into()
    } else {
        id.into()
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().take(max + 1).count() <= max {
        return s.into();
    }
    let mut prefix = s.chars().take(max.saturating_sub(1)).collect::<String>();
    prefix.push('…');
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshell_tray_core::tray::{Status, ToggleKind};
    use std::path::PathBuf;

    fn item(key: &str, id: &str, title: &str) -> TrayItem {
        TrayItem {
            key: key.into(),
            id: id.into(),
            title: title.into(),
            tooltip: String::new(),
            status: Status::Active,
            icon: TrayIcon::None,
            has_menu: true,
            item_is_menu: false,
        }
    }

    fn node(id: i32, label: &str) -> MenuNode {
        MenuNode {
            id,
            label: label.into(),
            enabled: true,
            visible: true,
            separator: false,
            toggle: None,
            icon: TrayIcon::None,
            children: Vec::new(),
        }
    }

    #[test]
    fn disabled_rows_keep_actual_label_check_and_named_glyph_but_have_no_action() {
        let mut separator = node(0, "");
        separator.separator = true;
        let mut disabled = node(23, "Уведомления");
        disabled.enabled = false;
        disabled.toggle = Some((ToggleKind::Checkmark, true));
        disabled.icon = TrayIcon::Path(PathBuf::from("notifications.svg"));
        let mut hidden = node(27, "Not displayed");
        hidden.visible = false;
        let rows = level_rows_with(
            &[separator.clone(), disabled, hidden, separator],
            &[],
            |_, _| panic!("a disabled, hidden or separator row must not construct an action"),
        );
        let model = PopupModel {
            title: "Tray".into(),
            tag: "App".into(),
            rows,
        };
        model.with_menu(|menu| {
            assert_eq!(menu.entries.len(),1);
            let PopupEntry::Item(row)=&menu.entries[0] else { panic!("expected disabled row") };
            assert_eq!(row.label,"Уведомления");
            assert_eq!(row.check,Some(true));
            assert!(!row.enabled);
            assert!(row.primary.is_none() && row.secondary.is_none());
            assert!(matches!(row.glyph,PopupGlyph::File(p) if p==std::path::Path::new("notifications.svg")));
        });
    }

    #[test]
    fn child_offsets_follow_same_title_submenus_and_reject_inactive_paths() {
        let mut a = node(1, "Same");
        a.children.push(node(8, "A"));
        let mut b = node(2, "Same");
        b.children.push(node(9, "B"));
        let mut inactive = node(3, "Inactive");
        inactive.children.push(node(10, "Invalid"));
        inactive.enabled = false;
        let mut root = node(0, "");
        root.children.extend([a, b, inactive]);
        assert_eq!(submenu_node(&root, &[0]).unwrap().1[0].label, "A");
        assert_eq!(submenu_node(&root, &[1]).unwrap().1[0].label, "B");
        assert!(submenu_node(&root, &[2]).is_none());
        assert!(submenu_node(&root, &[0, 0]).is_none());
        assert!(submenu_node(&root, &[99]).is_none());
    }

    #[test]
    fn target_generation_rejects_removed_and_reused_keys_but_allows_reordering() {
        let reordered = [item("other", "o", "other"), item("key", "sni", "visible")];
        let generation = 5;
        let active = |i| [Some(8), Some(generation)].get(i).copied().flatten();
        assert_eq!(
            current_item(&reordered, "key", &generation, active)
                .unwrap()
                .title,
            "visible"
        );
        assert!(
            current_item(&reordered, "key", &generation, |i| [Some(8), Some(9)]
                .get(i)
                .copied()
                .flatten())
            .is_none()
        );
        assert!(current_item(&reordered[..1], "key", &generation, active).is_none());
        assert!(current_item(&reordered, "key", &generation, |_| None).is_none());
    }

    #[test]
    fn drawer_labels_and_persisted_identity_match_stock() {
        let electron = item("bus", "Example_status_icon_2", "");
        assert_eq!(tray_name(&electron), "Example");
        assert_eq!(persisted_id(&electron), "Example_status_icon_2");
        let blank = item("bus", " ", "My App");
        assert_eq!(tray_name(&blank), "My App");
        assert_eq!(persisted_id(&blank), "My App");
        assert_eq!(truncate("тест", 3), "те…");
    }
}
