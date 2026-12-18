/// Capture-only fixture for the actual BarView renderer, no compositor access.
pub(crate) fn readme_bar(shell: Entity<Shell>, snap: Snapshot, cx: &mut App) -> Entity<Bars> {
    let icons: HashMap<String, Option<PathBuf>> = shell
        .read(cx)
        .catalog()
        .apps
        .iter()
        .map(|app| (app.id.clone(), app.icon_path.clone()))
        .collect();
    let names = shell
        .read(cx)
        .catalog()
        .apps
        .iter()
        .map(|app| (app.id.clone(), app.name.clone()))
        .collect();
    let tray = [
        ("notes", "Notes", "notes"),
        ("message", "Telegram", "org.telegram.desktop"),
        ("network", "Browser", "web"),
    ]
    .into_iter()
    .map(|(id, title, path)| TrayItem {
        key: id.to_owned(),
        id: id.to_owned(),
        title: title.to_owned(),
        tooltip: title.to_owned(),
        status: crate::tray::Status::Active,
        icon: icons
            .get(path)
            .cloned()
            .flatten()
            .map(crate::tray::TrayIcon::Path)
            .unwrap_or(crate::tray::TrayIcon::None),
        has_menu: true,
        item_is_menu: false,
    })
    .collect();
    cx.new(|_| Bars {
        shell,
        config: BarConfig {
            opacity: 0.94,
            live_preview: LivePreview::Never,
            ..BarConfig::default()
        },
        snap: Arc::new(snap),
        clock: Clock {
            time: "17:42".into(),
            date: "FRI · 18 DEC".into(),
            long_date: "FRI · 18 DEC 2026".into(),
        },
        urgent: HashSet::new(),
        dnd: false,
        unread: false,
        icons,
        names,
        icons_pending: HashSet::new(),
        windows: vec![],
        opening_windows: vec![],
        clock_gen: 0,
        menu_open: false,
        peek_until: None,
        peek_gen: 0,
        holds: 0,
        tray,
        tray_tx: None,
        tray_request_id: 0,
        tray_menu: None,
        drawer_open: false,
        capture: crate::capture::Capture::start(),
        _subscriptions: vec![],
    })
}
pub(crate) fn readme_bar_view(
    model: Entity<Bars>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<BarView> {
    let display = cx.primary_display().expect("test display").id();
    cx.new(|cx| BarView::new(model, display, window, cx))
}
pub(crate) fn readme_bar_switch(
    model: &Entity<Bars>,
    workspace: i64,
    menu_open: bool,
    cx: &mut App,
) {
    model.update(cx, |bar, cx| {
        let snap = Arc::make_mut(&mut bar.snap);
        snap.monitors[0].active_workspace = hypr::WorkspaceRef {
            id: workspace,
            name: workspace.to_string(),
        };
        if let Some(client) = snap.clients.iter().find(|c| c.workspace.id == workspace) {
            snap.active_window = client.address.clone();
        }
        bar.menu_open = menu_open;
        cx.notify();
    })
}
