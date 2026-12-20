//! Renderer-neutral Classic SNI state. The caller authenticates the socket, owns
//! Wayland pointer serials and popups, and chooses when a changed snapshot needs paint.
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use rshell_tray_core::tray::{self, MenuNode, Status, TrayCmd, TrayEvent, TrayIcon, TrayItem};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::sync::Arc;

/// Copy from a hit-test result. A new item at the same slot cannot receive the old click.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayTarget {
    key: String,
    generation: u64,
}
impl TrayTarget {
    pub fn key(&self) -> &str {
        &self.key
    }
}

/// The exact request to which the caller's popup, anchor and Wayland serial belong.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayRequest {
    pub id: u64,
    pub target: TrayTarget,
}

pub struct TrayMenuReply {
    pub request: TrayRequest,
    /// None is a matching terminal reply (successful activation, failure, or removal).
    /// Some(empty root) still permits the caller's normal local Hide/Show entry.
    pub root: Option<MenuNode>,
}

#[derive(Default)]
pub struct TrayDrain {
    pub changed: bool,
    pub menu: Option<TrayMenuReply>,
    /// An already opened popup lost its item. Dismiss its Wayland surface.
    pub invalidated_open: Option<TrayRequest>,
}

struct MenuOffer {
    request: TrayRequest,
    clickable: Vec<i32>,
}

struct Pending {
    request: TrayRequest,
    allow_popup: bool,
}

pub struct ClassicTray {
    wake: UnixDatagram,
    rx: UnboundedReceiver<TrayEvent>,
    tx: UnboundedSender<TrayCmd>,
    model: TrayModel,
}

#[derive(Default)]
struct TrayModel {
    entries: Vec<TrayItem>,
    generations: Vec<u64>,
    generation: u64,
    request: u64,
    pending: Option<Pending>,
    offered: Option<MenuOffer>,
    opened: Option<MenuOffer>,
}

impl ClassicTray {
    /// Start the full RSHELL SNI backend on an already authenticated fd, without
    /// consulting environment variables, resolving the session bus or reconnecting.
    pub fn new(stream: UnixStream, observe_typed_pixmaps: bool) -> io::Result<Self> {
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (events, rx) = unbounded();
        let tx = tray::spawn_private_traced(events, stream, observe_typed_pixmaps, move || {
            // A full wake buffer is already readable. The actual events remain queued.
            let _ = send.send(&[1]);
        });
        Ok(Self {
            wake,
            rx,
            tx,
            model: TrayModel::default(),
        })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    /// Stock registration order, including Passive. The renderer owns visible slots,
    /// remembered hidden IDs and abbreviated/wide layout policy.
    pub fn entries(&self) -> &[TrayItem] {
        &self.model.entries
    }

    pub fn target(&self, index: usize) -> Option<TrayTarget> {
        self.model.target(index)
    }

    /// UI calls after the wake fd is readable. This does not schedule frames.
    pub fn drain(&mut self) -> io::Result<TrayDrain> {
        let mut bytes = [0; 64];
        loop {
            match self.wake.recv(&mut bytes) {
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        let mut result = TrayDrain::default();
        while let Ok(event) = self.rx.try_recv() {
            if let Some(close) = self.model.event(event, &mut result) {
                self.send(TrayCmd::MenuClosed {
                    request_id: close.id,
                    key: close.target.key,
                });
            }
        }
        Ok(result)
    }

    pub fn activate(&mut self, target: &TrayTarget, (x, y): (i32, i32)) -> Option<TrayRequest> {
        self.start(target, Action::Primary { x, y })
    }

    pub fn secondary(&mut self, target: &TrayTarget, (x, y): (i32, i32)) -> Option<TrayRequest> {
        self.start(target, Action::Secondary { x, y })
    }

    pub fn request_menu(&mut self, target: &TrayTarget) -> Option<TrayRequest> {
        self.start(target, Action::Menu)
    }

    pub fn scroll(&self, target: &TrayTarget, delta: i32, horizontal: bool) -> bool {
        delta != 0
            && self.model.index(target).is_some()
            && self.send(TrayCmd::Scroll {
                key: target.key.clone(),
                delta,
                horizontal,
            })
    }

    fn send(&self, cmd: TrayCmd) -> bool {
        self.tx.unbounded_send(cmd).is_ok()
    }

    fn start(&mut self, target: &TrayTarget, action: Action) -> Option<TrayRequest> {
        let (pending, cmd) = self.model.request(target, action)?;
        if !self.send(cmd) {
            return None;
        }
        let request = pending.request.clone();
        self.model.pending = Some(pending);
        self.model.offered = None;
        Some(request)
    }

    /// Opening a different panel/focus-loss invalidates a deferred menu reply.
    /// The caller must also close an actual popup separately, if present.
    pub fn cancel_pending(&mut self) {
        self.model.pending = None;
        self.model.offered = None;
    }

    /// Notify SNI only once the real popup opens. Close an earlier popup before replacing it.
    pub fn menu_opened(&mut self, request: &TrayRequest) -> bool {
        if self.model.opened.is_some()
            || self.model.index(&request.target).is_none()
            || self
                .model
                .offered
                .as_ref()
                .is_none_or(|o| &o.request != request)
            || !self.send(TrayCmd::MenuOpened {
                request_id: request.id,
                key: request.target.key.clone(),
            })
        {
            return false;
        }
        self.model.opened = self.model.offered.take();
        true
    }

    pub fn menu_clicked(&self, request: &TrayRequest, id: i32) -> bool {
        self.model.index(&request.target).is_some()
            && self
                .model
                .opened
                .as_ref()
                .is_some_and(|o| &o.request == request && o.clickable.contains(&id))
            && self.send(TrayCmd::MenuClicked {
                request_id: request.id,
                key: request.target.key.clone(),
                id,
            })
    }

    pub fn menu_closed(&mut self, request: &TrayRequest) -> bool {
        if self
            .model
            .opened
            .as_ref()
            .is_none_or(|o| &o.request != request)
        {
            return false;
        }
        self.model.opened = None;
        self.send(TrayCmd::MenuClosed {
            request_id: request.id,
            key: request.target.key.clone(),
        })
    }
}

enum Action {
    Primary { x: i32, y: i32 },
    Secondary { x: i32, y: i32 },
    Menu,
}

impl TrayModel {
    fn target(&self, index: usize) -> Option<TrayTarget> {
        let entry = self.entries.get(index)?;
        (entry.status != Status::Passive).then(|| TrayTarget {
            key: entry.key.clone(),
            generation: self.generations[index],
        })
    }

    fn index(&self, target: &TrayTarget) -> Option<usize> {
        self.entries
            .iter()
            .zip(&self.generations)
            .position(|(e, &generation)| {
                generation == target.generation
                    && e.key == target.key
                    && e.status != Status::Passive
            })
    }

    fn request(&mut self, target: &TrayTarget, action: Action) -> Option<(Pending, TrayCmd)> {
        let index = self.index(target)?;
        let request_id = self.request.checked_add(1)?;
        self.request = request_id;
        let key = target.key.clone();
        let (cmd, allow_popup) = match action {
            Action::Primary { x, y } if !self.entries[index].item_is_menu => (
                TrayCmd::Activate {
                    request_id,
                    key,
                    x,
                    y,
                },
                true,
            ),
            Action::Secondary { x, y } => (
                TrayCmd::SecondaryActivate {
                    request_id,
                    key,
                    x,
                    y,
                },
                false,
            ),
            Action::Primary { .. } | Action::Menu => (TrayCmd::OpenMenu { request_id, key }, true),
        };
        Some((
            Pending {
                request: TrayRequest {
                    id: request_id,
                    target: target.clone(),
                },
                allow_popup,
            },
            cmd,
        ))
    }

    fn event(&mut self, event: TrayEvent, out: &mut TrayDrain) -> Option<TrayRequest> {
        match event {
            TrayEvent::Items(next) => {
                if self.entries.len() == next.len()
                    && self.entries.iter().zip(&next).all(|(a, b)| same(a, b))
                {
                    return None;
                }
                let mut generations = Vec::with_capacity(next.len());
                for item in &next {
                    // NewIcon and reordering keep the target; a removed then re-registered
                    // key receives a new token even when both snapshots land in one drain.
                    if let Some(i) = self.entries.iter().position(|e| {
                        e.key == item.key
                            && (e.status == Status::Passive) == (item.status == Status::Passive)
                    }) {
                        generations.push(self.generations[i]);
                    } else {
                        self.generation = self.generation.wrapping_add(1);
                        generations.push(self.generation);
                    }
                }
                out.changed = true;
                self.entries = next;
                self.generations = generations;
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| self.index(&p.request.target).is_none())
                {
                    let request = self.pending.take().expect("checked pending").request;
                    out.menu = Some(TrayMenuReply {
                        request,
                        root: None,
                    });
                }
                if self
                    .offered
                    .as_ref()
                    .is_some_and(|m| self.index(&m.request.target).is_none())
                {
                    let request = self.offered.take().expect("checked offer").request;
                    out.menu = Some(TrayMenuReply {
                        request,
                        root: None,
                    });
                }
                if self
                    .opened
                    .as_ref()
                    .is_some_and(|m| self.index(&m.request.target).is_none())
                {
                    let request = self.opened.take().expect("checked open").request;
                    out.invalidated_open = Some(request.clone());
                    return Some(request);
                }
            }
            TrayEvent::Menu {
                request_id,
                key,
                root,
            } => {
                if self
                    .pending
                    .as_ref()
                    .is_none_or(|p| p.request.id != request_id || p.request.target.key != key)
                {
                    return None;
                }
                let pending = self.pending.take().expect("checked pending");
                let root = if pending.allow_popup && self.index(&pending.request.target).is_some() {
                    root
                } else {
                    None
                };
                if let Some(root) = &root {
                    let mut clickable = Vec::new();
                    menu_items(&root.children, &mut clickable);
                    self.offered = Some(MenuOffer {
                        request: pending.request.clone(),
                        clickable,
                    });
                }
                out.menu = Some(TrayMenuReply {
                    request: pending.request,
                    root,
                });
            }
        }
        None
    }
}

fn menu_items(nodes: &[MenuNode], out: &mut Vec<i32>) {
    for node in nodes
        .iter()
        .filter(|n| n.visible && n.enabled && !n.separator)
    {
        out.push(node.id);
        menu_items(&node.children, out);
    }
}

fn same(a: &TrayItem, b: &TrayItem) -> bool {
    a.key == b.key
        && a.id == b.id
        && a.title == b.title
        && a.tooltip == b.tooltip
        && a.status == b.status
        && a.has_menu == b.has_menu
        && a.item_is_menu == b.item_is_menu
        && same_icon(&a.icon, &b.icon)
}

fn same_icon(a: &TrayIcon, b: &TrayIcon) -> bool {
    match (a, b) {
        (TrayIcon::None, TrayIcon::None) => true,
        (TrayIcon::Path(a), TrayIcon::Path(b)) => a == b,
        // The shared backend interns byte-equal rasters. Avoid comparing large icon files
        // or pixel allocations on the renderer's input thread.
        (TrayIcon::Pixmap(a), TrayIcon::Pixmap(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture() -> (
        ClassicTray,
        UnboundedSender<TrayEvent>,
        UnboundedReceiver<TrayCmd>,
    ) {
        let (wake, _peer) = UnixDatagram::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let (events, rx) = unbounded();
        let (tx, cmds) = unbounded();
        (
            ClassicTray {
                wake,
                rx,
                tx,
                model: TrayModel::default(),
            },
            events,
            cmds,
        )
    }

    fn item(key: &str, menu: bool) -> TrayItem {
        TrayItem {
            key: key.into(),
            id: key.into(),
            title: key.into(),
            tooltip: String::new(),
            status: Status::Active,
            icon: TrayIcon::Path(PathBuf::from("icon.svg")),
            has_menu: menu,
            item_is_menu: menu,
        }
    }

    fn menu(id: i32, children: Vec<MenuNode>) -> MenuNode {
        MenuNode {
            id,
            label: id.to_string(),
            enabled: true,
            visible: true,
            separator: false,
            toggle: None,
            icon: TrayIcon::None,
            children,
        }
    }

    fn snapshot(tx: &UnboundedSender<TrayEvent>, items: Vec<TrayItem>) {
        tx.unbounded_send(TrayEvent::Items(items)).unwrap();
    }

    fn reply(tx: &UnboundedSender<TrayEvent>, id: u64, key: &str, root: Option<MenuNode>) {
        tx.unbounded_send(TrayEvent::Menu {
            request_id: id,
            key: key.into(),
            root,
        })
        .unwrap();
    }

    #[test]
    fn path_icon_and_identity_survive_reordering_and_new_icon_not_reregistration() {
        let (mut t, events, mut cmds) = fixture();
        snapshot(&events, vec![item("A", false), item("B", false)]);
        assert!(t.drain().unwrap().changed);
        let a = t.target(0).unwrap();
        snapshot(&events, vec![item("A", false), item("B", false)]);
        assert!(!t.drain().unwrap().changed);
        let mut a_new = item("A", false);
        a_new.icon = TrayIcon::Path(PathBuf::from("other.svg"));
        snapshot(&events, vec![item("B", false), a_new]);
        assert!(t.drain().unwrap().changed);
        assert!(matches!(&t.entries()[1].icon,TrayIcon::Path(p) if p==&PathBuf::from("other.svg")));
        assert_eq!(t.target(1).unwrap(), a);
        let request = t.activate(&a, (11, 22)).unwrap();
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::Activate{request_id,key,x:11,y:22} if request_id==request.id && key=="A")
        );
        snapshot(&events, vec![item("B", false)]);
        snapshot(&events, vec![item("B", false), item("A", false)]);
        let result = t.drain().unwrap();
        assert_eq!(result.menu.unwrap().request, request);
        assert!(t.activate(&a, (0, 0)).is_none());
        assert_ne!(t.target(1).unwrap(), a);
    }

    #[test]
    fn item_is_menu_and_secondary_match_stock() {
        let (mut t, events, mut cmds) = fixture();
        snapshot(&events, vec![item("menu", true)]);
        t.drain().unwrap();
        let target = t.target(0).unwrap();
        let primary = t.activate(&target, (11, 22)).unwrap();
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::OpenMenu{request_id,key} if request_id==primary.id && key=="menu")
        );
        let second = t.secondary(&target, (-3, 4)).unwrap();
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::SecondaryActivate{request_id,key,x:-3,y:4} if request_id==second.id && key=="menu")
        );
        reply(&events, primary.id, "menu", Some(menu(0, vec![])));
        reply(&events, second.id, "not-matching", Some(menu(0, vec![])));
        reply(&events, second.id, "menu", Some(menu(0, vec![])));
        let present = t.drain().unwrap().menu.unwrap();
        assert_eq!(present.request, second);
        assert!(present.root.is_none());
        assert!(!t.menu_opened(&second));
        assert!(t.scroll(&target, -2, true));
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::Scroll{key,delta:-2,horizontal:true} if key=="menu")
        );
    }

    #[test]
    fn exact_menu_instance_and_disable_flags_gate_commands() {
        let (mut t, events, mut cmds) = fixture();
        snapshot(&events, vec![item("A", false)]);
        t.drain().unwrap();
        let target = t.target(0).unwrap();
        let request = t.request_menu(&target).unwrap();
        assert!(matches!(cmds.try_recv().unwrap(), TrayCmd::OpenMenu { .. }));
        let mut disabled = menu(3, vec![menu(4, vec![])]);
        disabled.enabled = false;
        reply(
            &events,
            request.id,
            "A",
            Some(menu(0, vec![menu(2, vec![]), disabled])),
        );
        assert!(t.drain().unwrap().menu.unwrap().root.is_some());
        assert!(!t.menu_clicked(&request, 2));
        assert!(t.menu_opened(&request));
        assert!(!t.menu_opened(&request));
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::MenuOpened{request_id,key} if request_id==request.id && key=="A")
        );
        assert!(!t.menu_clicked(&request, 3));
        assert!(!t.menu_clicked(&request, 4));
        assert!(t.menu_clicked(&request, 2));
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::MenuClicked{request_id,key,id:2} if request_id==request.id && key=="A")
        );
        snapshot(&events, vec![]);
        assert_eq!(t.drain().unwrap().invalidated_open, Some(request.clone()));
        assert!(
            matches!(cmds.try_recv().unwrap(),TrayCmd::MenuClosed{request_id,key} if request_id==request.id && key=="A")
        );
        assert!(!t.menu_closed(&request));
        assert!(!t.menu_clicked(&request, 2));
    }

    #[test]
    fn cancelled_and_terminal_requests_never_open_a_popup() {
        let (mut t, events, _cmds) = fixture();
        snapshot(&events, vec![item("A", false)]);
        t.drain().unwrap();
        let target = t.target(0).unwrap();
        let aborted = t.request_menu(&target).unwrap();
        t.cancel_pending();
        reply(&events, aborted.id, "A", Some(menu(0, vec![])));
        assert!(t.drain().unwrap().menu.is_none());
        let current = t.activate(&target, (0, 0)).unwrap();
        reply(&events, current.id, "A", None);
        let terminal = t.drain().unwrap().menu.unwrap();
        assert_eq!(terminal.request, current);
        assert!(terminal.root.is_none() && !t.menu_opened(&current));
    }
}
