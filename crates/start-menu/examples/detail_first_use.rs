use gpui::{
    BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges, PaintedPath, Point, Quad,
    Scene, Shadow, Size, Underline, point, px, size,
};
use std::time::Instant;

fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<gpui::ScaledPixels> {
    Bounds {
        origin: Point {
            x: x.into(),
            y: y.into(),
        },
        size: Size {
            width: w.into(),
            height: h.into(),
        },
    }
}

fn scene(kind: &str) -> Scene {
    let full = bounds(0., 0., 64., 64.);
    let mask = ContentMask { bounds: full };
    let mut scene = Scene::default();
    scene.insert_primitive(Quad {
        order: 0,
        border_style: BorderStyle::Solid,
        bounds: full,
        content_mask: mask,
        background: gpui::white().into(),
        border_color: gpui::white(),
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
    });
    let inner = bounds(20., 20., 24., 24.);
    match kind {
        "shadow" => scene.insert_primitive(Shadow {
            order: 0,
            pad: 0,
            blur_radius: 5.0.into(),
            bounds: bounds(12., 12., 40., 40.),
            color: gpui::black(),
            content_mask: mask,
            corner_radii: Corners::default(),
            shape_bounds: inner,
            shape_corner_radii: Corners::default(),
            inset: false.into(),
        }),
        "underline" => scene.insert_primitive(Underline {
            order: 0,
            pad: 0,
            bounds: bounds(16., 35., 32., 4.),
            content_mask: mask,
            color: gpui::red(),
            thickness: 4.0.into(),
            wavy: false.into(),
        }),
        "path" => {
            let mut builder = gpui::PathBuilder::fill();
            builder.move_to(point(px(16.), px(16.)));
            builder.line_to(point(px(48.), px(16.)));
            builder.line_to(point(px(48.), px(48.)));
            builder.close();
            scene.insert_primitive(PaintedPath::new(
                builder.build().unwrap(),
                1.,
                ContentMask {
                    bounds: Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(64.), px(64.)),
                    },
                },
                gpui::blue().into(),
            ));
        }
        "plain" => (),
        _ => panic!("unknown primitive: {kind}"),
    }
    scene.finish();
    scene
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let kind = args.next().expect("primitive");
    let output = args.next().expect("output PNG");
    let started = Instant::now();
    let mut renderer = gpui_platform::current_headless_renderer()?.expect("Linux WGPU renderer");
    let init = started.elapsed().as_secs_f64() * 1000.;
    let dims = Size {
        width: DevicePixels(64),
        height: DevicePixels(64),
    };
    let plain = scene("plain");
    let detail = scene(&kind);
    let blank = renderer.render_scene_to_image(&plain, dims)?;
    let mut times = Vec::new();
    let mut reference = None;
    for _ in 0..6 {
        let start = Instant::now();
        let image = renderer.render_scene_to_image(&detail, dims)?;
        times.push(start.elapsed().as_secs_f64() * 1000.);
        if let Some(first) = &reference {
            assert_eq!(
                first, &image,
                "same primitive differed between first and repeat draws"
            );
        } else {
            assert!(
                blank
                    .pixels()
                    .zip(image.pixels())
                    .filter(|(a, b)| a != b)
                    .count()
                    > 32,
                "no visible primitive: {kind}"
            );
            reference = Some(image);
        }
    }
    reference.unwrap().save(output)?;
    println!(
        "{}",
        serde_json::json!({"primitive":kind, "init_ms":init, "readback_ms":times})
    );
    Ok(())
}
