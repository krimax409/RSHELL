/// Capture-only hook in the independent copy. Uses the real catalog and Menu.
pub(crate) fn readme_shell(cx: &mut App) -> Entity<Shell> {
    theme::load_fonts(cx);
    cx.new(|_| {
        let mut shell = Shell::new();
        shell.reload_config();
        shell.catalog = Arc::new(Catalog::load());
        eprintln!("capture catalog: {} entries", shell.catalog.apps.len());
        shell
    })
}
pub(crate) fn readme_menu(shell: Entity<Shell>, window: &mut Window, cx: &mut App) -> Entity<Menu> {
    cx.new(|cx| Menu::new(shell, window, cx))
}
pub(crate) fn readme_query(menu: &Menu) -> (&str, Option<&str>) {
    (&menu.query, menu.results.first().map(String::as_str))
}

/// (is favorite, stable id), observed after driving real keys through Window.
pub(crate) fn readme_picked(menu: &Menu, cx: &App) -> Option<(bool, String)> {
    let (row, _) = menu.home_sel?;
    let rows = menu.home_rows(cx);
    let is_pin = matches!(rows.get(row)?, HomeRow::Pins(..));
    match menu.picked(cx)? {
        Picked::App(id) | Picked::Folder(id) => Some((is_pin, id)),
    }
}

/// Center of a visible pin, using the laid-out scroll bounds. The fixture puts
/// the first app and its folder in the unexpanded shelf on every layout.
pub(crate) fn readme_pin_point(menu: &Menu, index: usize) -> Point<Pixels> {
    let bounds = menu.pinned_scroll().bounds();
    let spec = menu.layout.spec();
    let tile = menu.layout.tile(Section::Pinned);
    let head = if menu.layout == Layout::Classic {
        42.
    } else {
        39.
    };
    point(
        bounds.left() + sp(spec.inset + (index % spec.pins) as f32 * tile.width + tile.width / 2.),
        bounds.top() + sp(head + (index / spec.pins) as f32 * tile.height + tile.height / 2.),
    )
}

pub(crate) fn readme_open_surfaces(menu: &Menu) -> (Option<&str>, Option<&str>) {
    (
        menu.context_menu.as_ref().map(|(id, _)| id.as_str()),
        menu.open_folder.as_deref(),
    )
}

/// Make a large private fixture folder after the normal gallery and bar frames.
pub(crate) fn readme_add_folder_stress(shell: &mut Shell) {
    let catalog = &shell.catalog;
    let mut catalog = Catalog {
        apps: catalog.apps.clone(),
        rows: catalog.apps.iter().map(SearchRow::new).collect(),
        by_id: catalog.by_id.clone(),
    };
    let template = catalog.apps[catalog.by_id["blender"]].clone();
    let mut ids = vec![template.id.clone()];
    for i in 0..28 {
        let id = format!("capture-{i:02}");
        let mut app = template.clone();
        app.id.clone_from(&id);
        app.name = format!("Sample {i:02}");
        catalog.by_id.insert(id.clone(), catalog.apps.len());
        catalog.rows.push(SearchRow::new(&app));
        catalog.apps.push(app);
        ids.push(id);
    }
    shell.catalog = Arc::new(catalog);
    shell.state.pinned[2] = Pin::Folder {
        name: "Test catalogue".into(),
        apps: ids,
    };
}

pub(crate) fn readme_folder_scroll(menu: &Menu) -> Option<(Bounds<Pixels>, Pixels, Pixels)> {
    let scroll = menu.folder_scroll.as_ref()?;
    Some((scroll.bounds(), scroll.offset().y, scroll.max_offset().y))
}

pub(crate) fn readme_folder_selected(menu: &Menu, cx: &App) -> Option<(String, Bounds<Pixels>)> {
    let Picked::App(id) = menu.picked(cx)? else {
        return None;
    };
    let (_, PinView::Folder { apps, .. }) = menu.resolved_open_folder(cx)? else {
        return None;
    };
    let catalog = menu.catalog(cx);
    let offset = apps.iter().position(|&i| catalog.apps[i].id == id)?;
    let scroll = menu.folder_scroll.as_ref()?;
    let mut bounds = scroll.bounds_for_item(offset / FOLDER_COLS)?;
    bounds.origin.y += scroll.offset().y;
    Some((id, bounds))
}
