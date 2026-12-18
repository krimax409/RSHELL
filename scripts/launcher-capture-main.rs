use gpui::{
    AppContext, Context, Entity, HeadlessAppContext, IntoElement, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    PlatformInput, Point, Render, ScrollDelta, ScrollEvent, Styled, StyledImage, Window,
    WindowHandle, div, img, point, px, size,
};
use std::{path::Path, sync::Arc};

fn frame<V: Render + 'static>(
    context: &mut HeadlessAppContext,
    window: WindowHandle<V>,
    output: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    for _ in 0..3 {
        context.update_window(window.into(), |_, w, cx| {
            w.refresh();
            let _ = w.draw(cx);
        })?;
        context.run_until_parked();
    }
    context.capture_screenshot(window.into())?.save(output)?;
    println!("captured {}", output.file_name().unwrap().to_string_lossy());
    Ok(())
}

struct CaptureSurface {
    menu: Entity<ui::Menu>,
    wallpaper: Option<std::path::PathBuf>,
}
impl Render for CaptureSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .children(self.wallpaper.clone().map(|p| {
                img(p)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
            }))
            .child(self.menu.clone())
    }
}

fn key(
    cx: &mut HeadlessAppContext,
    menu: WindowHandle<CaptureSurface>,
    key: &str,
    text: Option<&str>,
) -> gpui::Result<()> {
    cx.update_window(menu.into(), |_, w, c| {
        w.dispatch_keystroke(
            Keystroke {
                key: key.into(),
                key_char: text.map(str::to_string),
                modifiers: Modifiers::default(),
            },
            c,
        );
    })?;
    cx.run_until_parked();
    Ok(())
}

fn draw(cx: &mut HeadlessAppContext, menu: WindowHandle<CaptureSurface>) -> gpui::Result<()> {
    cx.update_window(menu.into(), |_, w, c| {
        w.refresh();
        let _ = w.draw(c);
    })?;
    cx.run_until_parked();
    Ok(())
}

fn click(
    cx: &mut HeadlessAppContext,
    menu: WindowHandle<CaptureSurface>,
    position: Point<Pixels>,
    button: MouseButton,
) -> gpui::Result<()> {
    cx.update_window(menu.into(), |_, w, c| {
        let modifiers = Modifiers::default();
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                modifiers,
                pressed_button: None,
            }),
            c,
        );
        w.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                modifiers,
                button,
                click_count: 1,
                first_mouse: false,
            }),
            c,
        );
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                modifiers,
                button,
                click_count: 1,
            }),
            c,
        );
    })?;
    draw(cx, menu)
}

fn verify_navigation(
    cx: &mut HeadlessAppContext,
    menu: WindowHandle<CaptureSurface>,
) -> gpui::Result<()> {
    for (keystroke, expect_pin, expect_id) in [
        ("down", true, "code"),
        ("tab", false, "studio"),
        ("right", false, "ark"),
        ("end", false, "code"),
        ("home", true, "code"),
    ] {
        key(cx, menu, keystroke, None)?;
        draw(cx, menu)?;
        let picked = menu.update(cx, |layer, _, c| ui::readme_picked(layer.menu.read(c), c))?;
        assert_eq!(
            picked,
            Some((expect_pin, expect_id.into())),
            "selection after {keystroke}"
        );
    }
    let app = menu.update(cx, |layer, _, c| {
        ui::readme_pin_point(layer.menu.read(c), 0)
    })?;
    click(cx, menu, app, MouseButton::Right)?;
    menu.update(cx, |layer, _, c| {
        assert_eq!(
            ui::readme_open_surfaces(layer.menu.read(c)),
            (Some("code"), None)
        );
    })?;
    key(cx, menu, "escape", None)?;
    draw(cx, menu)?;
    let folder = menu.update(cx, |layer, _, c| {
        ui::readme_pin_point(layer.menu.read(c), 2)
    })?;
    click(cx, menu, folder, MouseButton::Left)?;
    menu.update(cx, |layer, _, c| {
        assert_eq!(
            ui::readme_open_surfaces(layer.menu.read(c)),
            (None, Some("blender"))
        );
    })?;
    key(cx, menu, "escape", None)?;
    draw(cx, menu)?;
    menu.update(cx, |layer, _, c| {
        assert_eq!(ui::readme_open_surfaces(layer.menu.read(c)), (None, None));
    })?;
    println!("keyboard navigation, context menu, folder click and Escape passed");
    Ok(())
}

fn verify_large_folder(
    cx: &mut HeadlessAppContext,
    menu: WindowHandle<CaptureSurface>,
    shell: &Entity<ui::Shell>,
    output: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if !menu.update(cx, |layer, _, c| {
        ui::readme_folder_scroll(layer.menu.read(c)).is_some()
    })? {
        return Ok(()); // Classic is deliberately unchanged.
    }
    shell.update(cx, |s, c| {
        ui::readme_add_folder_stress(s);
        c.notify();
    });
    draw(cx, menu)?;
    let folder = menu.update(cx, |layer, _, c| {
        ui::readme_pin_point(layer.menu.read(c), 2)
    })?;
    click(cx, menu, folder, MouseButton::Left)?;
    let viewport = menu.update(cx, |layer, _, c| {
        let (viewport, offset, max) = ui::readme_folder_scroll(layer.menu.read(c)).unwrap();
        assert_eq!(offset, px(0.));
        assert!(max > px(0.), "the stress fixture must overflow the folder");
        viewport
    })?;
    let position = viewport.center();
    cx.update_window(menu.into(), |_, w, c| {
        w.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                ..Default::default()
            }),
            c,
        );
        w.dispatch_event(
            PlatformInput::Scroll(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(-240.))),
                ..Default::default()
            }),
            c,
        );
    })?;
    draw(cx, menu)?;
    menu.update(cx, |layer, _, c| {
        assert!(ui::readme_folder_scroll(layer.menu.read(c)).unwrap().1 < px(0.));
    })?;
    // The first arrow key restores selection at the top even after a wheel scroll.
    key(cx, menu, "down", None)?;
    draw(cx, menu)?;
    menu.update(cx, |layer, _, c| {
        let picked = ui::readme_folder_selected(layer.menu.read(c), c).unwrap();
        assert_eq!(picked.0, "blender");
    })?;
    for _ in 0..7 {
        key(cx, menu, "down", None)?;
        draw(cx, menu)?;
    }
    menu.update(cx, |layer, _, c| {
        let (viewport, offset, _) = ui::readme_folder_scroll(layer.menu.read(c)).unwrap();
        let (selected, row) = ui::readme_folder_selected(layer.menu.read(c), c).unwrap();
        assert_eq!(selected, "capture-27");
        assert!(
            offset < px(0.)
                && row.top() >= viewport.top() - px(1.)
                && row.bottom() <= viewport.bottom() + px(1.),
            "keyboard selection must reveal the row: {row:?} in {viewport:?}"
        );
    })?;
    frame(cx, menu, &output.join("folder-overflow.png"))?;
    key(cx, menu, "escape", None)?;
    draw(cx, menu)?;
    click(cx, menu, folder, MouseButton::Left)?;
    menu.update(cx, |layer, _, c| {
        assert_eq!(
            ui::readme_folder_scroll(layer.menu.read(c)).unwrap().1,
            px(0.)
        );
    })?;
    println!("large folder wheel scroll, keyboard reveal and reset passed");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    let fixture_path = Path::new(&args[1]);
    let output = Path::new(&args[2]);
    let source: serde_json::Value = serde_json::from_slice(&std::fs::read(fixture_path)?)?;
    let snap = hypr::Snapshot {
        clients: serde_json::from_value(source["clients"].clone())?,
        monitors: serde_json::from_value(source["monitors"].clone())?,
        workspaces: serde_json::from_value(source["workspaces"].clone())?,
        active_window: serde_json::from_value(source["activewindow"].clone())?,
        keymap: "Russian".to_owned(),
        layouts: vec!["us".into(), "ru".into()],
    };
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_wgpu::CosmicTextSystem::new("Geist Mono")),
        Arc::new(assets::Assets),
        gpui_platform::current_headless_renderer,
    );
    let shell = cx.update(ui::readme_shell);
    let width: f32 = args[3].to_str().unwrap().parse()?;
    let height: f32 = args[4].to_str().unwrap().parse()?;
    let wallpaper = args.get(5).map(std::path::PathBuf::from);
    let menu = cx.open_window(size(px(width), px(height - 40.)), |w, c| {
        let menu = ui::readme_menu(shell.clone(), w, c);
        c.new(|_| CaptureSurface { menu, wallpaper })
    })?;
    frame(&mut cx, menu, &output.join("home.png"))?;
    for (i, key) in ["е", "у", "д"].iter().enumerate() {
        cx.update_window(menu.into(), |_, w, c| {
            w.dispatch_keystroke(
                Keystroke {
                    key: (*key).into(),
                    key_char: Some((*key).into()),
                    modifiers: Modifiers::default(),
                },
                c,
            );
        })?;
        frame(
            &mut cx,
            menu,
            &output.join(if i == 2 {
                "search.png".to_string()
            } else {
                format!("query-{i}.png")
            }),
        )?;
    }
    menu.update(&mut cx, |layer, _w, c| {
        assert_eq!(
            ui::readme_query(layer.menu.read(c)),
            ("еуд", Some("org.telegram.desktop"))
        );
    })?;
    cx.update_window(menu.into(), |_, w, c| {
        w.dispatch_keystroke(
            Keystroke {
                key: "escape".into(),
                key_char: None,
                modifiers: Modifiers::default(),
            },
            c,
        );
    })?;
    frame(&mut cx, menu, &output.join("cleared.png"))?;
    menu.update(&mut cx, |layer, _w, c| {
        assert_eq!(ui::readme_query(layer.menu.read(c)).0, "");
    })?;
    verify_navigation(&mut cx, menu)?;
    let bar_model = cx.update(|c| bar::readme_bar(shell.clone(), snap, c));
    let bar = cx.open_window(size(px(width), px(40.)), |w, c| {
        bar::readme_bar_view(bar_model.clone(), w, c)
    })?;
    for (workspace, filename, open) in [
        (1, "bar-1.png", false),
        (2, "bar-2.png", false),
        (4, "bar-4.png", false),
        (1, "bar-home.png", true),
    ] {
        cx.update(|c| bar::readme_bar_switch(&bar_model, workspace, open, c));
        frame(&mut cx, bar, &output.join(filename))?;
    }
    verify_large_folder(&mut cx, menu, &shell, output)?;
    Ok(())
}
