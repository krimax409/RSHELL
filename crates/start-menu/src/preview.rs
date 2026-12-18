//! A window preview card for a taskbar icon: the window's picture, its title and
//! workspace, and — for Spotify — the current track with playback buttons.
//!
//! The card is a non-grabbing anchored popup without keyboard focus, so it never steals
//! input from the window underneath. Clicking the picture focuses the window; the close
//! button closes it. The picture comes from `capture`, which talks to the compositor
//! directly: Hyprland composites windows itself, so a screenshot of the output would show
//! whatever happens to be on top (or nothing for a hidden window).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use futures::StreamExt as _;
use gpui::{
    AnyElement, App, Context, FontWeight, ImageSource, IntoElement, Render, RenderImage,
    SharedString, Task, Window, div, img, prelude::*, px, svg,
};
use zbus::zvariant::OwnedValue;

use crate::assets;
use crate::capture::Thumbnail;
use crate::hypr;
use crate::player;
use crate::raster;
use crate::theme::{self, MONO};

/// Longest window class shown in the card header; longer classes are truncated to fit.
const MAX_CLASS_CHARS: usize = 24;

/// Shrinks a window class for the header to at most [`MAX_CLASS_CHARS`] characters, with
/// `…` at a character boundary.
fn class_label(class: &str) -> String {
    if class.chars().count() <= MAX_CLASS_CHARS {
        class.to_string()
    } else {
        let mut out: String = class.chars().take(MAX_CLASS_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Card width. The picture is one pixel narrower on each side: the card has a 1 px frame.
pub const WIDTH: f32 = 360.;
pub const IMAGE_W: f32 = 358.;
pub const HEADER_H: f32 = 26.;
pub const IMAGE_H: f32 = 202.;
pub const FOOTER_H: f32 = 32.;
pub const PLAYER_H: f32 = 64.;

/// Popup height for a card, with or without the Spotify strip.
pub fn height(player: bool) -> f32 {
    HEADER_H + IMAGE_H + FOOTER_H + 2. + if player { PLAYER_H } else { 0. }
}

/// What the card shows. Built by the bar while the pointer rests on a taskbar cell.
pub struct Data {
    pub address: String,
    pub title: String,
    pub class: String,
    pub workspace: i64,
    pub icon: Option<ImageSource>,
    /// One or two letters for the fallback tile.
    pub monogram: String,
    /// Spotify windows get the playback strip, even before MPRIS answers.
    pub player: bool,
    /// Text in the picture area until the capture arrives ("CAPTURING", "NO PREVIEW").
    pub note: String,
    /// A picture from an earlier capture, not the window as it is now.
    pub badge: Option<String>,
    /// The last captured frame, if the bar still has one. The card draws it on its first
    /// frame, so hovering an icon does not flash an empty picture while a fresh capture
    /// is in flight.
    pub thumb: Option<Thumbnail>,
    /// A live capture stream for this card, if live previews are enabled.
    pub live: Option<crate::capture::Feed>,
    /// Window scale factor that `thumb` was captured for.
    pub scale: f32,
}

/// The card tells the bar when the pointer is over it, so the bar can keep it open, and
/// when the window is gone.
type HoverHook = Rc<dyn Fn(bool, &mut App)>;
type ReleasedHook = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
pub struct Hooks {
    pub hover: HoverHook,
    pub released: ReleasedHook,
}

struct Shot {
    source: ImageSource,
    image: Arc<RenderImage>,
    width: f32,
    height: f32,
}

fn make_shot(thumb: Thumbnail, scale: f32) -> Option<Shot> {
    let image = raster::preview_image(thumb.width, thumb.height, thumb.bgra)?;
    let scale = scale.max(0.1);
    let width = thumb.width as f32 / scale;
    let height = thumb.height as f32 / scale;
    let source = ImageSource::Render(image.clone());
    Some(Shot { source, image, width, height })
}

pub struct Preview {
    data: Data,
    hooks: Hooks,
    shot: Option<Shot>,
    note: String,
    badge: Option<String>,
    player: Option<player::Player>,
    state: Option<player::State>,
    player_failed: bool,
    _task: Option<Task<()>>,
    _live_task: Option<Task<()>>,
}

impl Preview {
    pub fn new(mut data: Data, hooks: Hooks, cx: &mut Context<Self>) -> Self {
        // A live request starts before the dwell timer; sample it when the
        // popup actually opens, not only when the pointer first enters.
        let live = data.live.take();
        let fresh = live
            .as_ref()
            .and_then(|feed| feed.latest.snapshot())
            .and_then(|thumb| make_shot(thumb, data.scale));
        let badge = fresh.is_none().then(|| data.badge.clone()).flatten();
        let shot = fresh.or_else(|| data.thumb.take().and_then(|thumb| make_shot(thumb, data.scale)));
        let note = if shot.is_some() { String::new() } else { data.note.clone() };
        let live_scale = data.scale;
        let live_task = live.map(|mut feed| {
            cx.spawn(async move |this, cx| {
                // The worker may have already published the first frame before the
                // popup task is polled. Consume that queued wake as well.
                let mut seen = 0;
                while feed.wake.next().await.is_some() {
                    let version = feed.latest.version();
                    if version == seen {
                        continue;
                    }
                    seen = version;
                    if feed.latest.error().is_some() {
                        let _ = this.update(cx, |this, cx| {
                            if this.shot.is_none() {
                                this.set_note("NO PREVIEW", cx);
                            }
                        });
                        break;
                    }
                    let Some(thumb) = feed.latest.snapshot() else { continue };
                    let _ = this.update(cx, |this, cx| this.set_thumbnail(thumb, live_scale, cx));
                }
            })
        });
        let released = hooks.released.clone();
        // The texture belongs to this card: drop it when the popup window goes away.
        cx.on_release(move |this, cx| {
            if let Some(shot) = this.shot.take() {
                cx.drop_image(shot.image, None);
            }
            released(cx);
        })
        .detach();

        let mut card = Self {
            data,
            hooks,
            shot,
            note,
            badge,
            player: None,
            state: None,
            player_failed: false,
            _task: None,
            _live_task: live_task,
        };
        card.connect_player(cx);
        card
    }

    /// The captured picture, already scaled down to the card by the capture worker. Its
    /// pixels are device pixels: divide by the window scale to get the layout size.
    pub fn set_thumbnail(&mut self, thumb: Thumbnail, scale: f32, cx: &mut Context<Self>) {
        let Some(shot) = make_shot(thumb, scale) else { return };
        if let Some(old) = self.shot.replace(shot) {
            cx.drop_image(old.image, None);
        }
        self.note.clear();
        // A live capture is a fresh frame: any last-seen badge no longer applies.
        self.badge = None;
        cx.notify();
    }

    /// A fresh capture replaced the last-seen frame: the badge no longer applies.
    pub fn clear_badge(&mut self, cx: &mut Context<Self>) {
        if self.badge.take().is_some() {
            cx.notify();
        }
    }

    pub fn set_note(&mut self, note: &str, cx: &mut Context<Self>) {
        self.note = note.to_string();
        cx.notify();
    }

    fn connect_player(&mut self, cx: &mut Context<Self>) {
        if !self.data.player {
            return;
        }
        self._task = Some(cx.spawn(async move |this, cx| {
            let Some((player, state, mut changed)) = player::Player::connect().await else {
                let _ = this.update(cx, |this, cx| {
                    this.player_failed = true;
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.player = Some(player);
                this.state = Some(state);
                cx.notify();
            });
            while let Some(message) = changed.next().await {
                let Ok((interface, properties, _)) =
                    message.body().deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                if interface != "org.mpris.MediaPlayer2.Player" {
                    continue;
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some(state) = this.state.as_mut() {
                        state.apply(&properties);
                        cx.notify();
                    }
                });
            }
        }));
    }

    fn focus_window(&mut self, window: &mut Window) {
        hypr::focus_window(&self.data.address);
        window.remove_window();
    }

    fn close_window(&mut self, window: &mut Window) {
        hypr::close_window(&self.data.address);
        window.remove_window();
    }

    fn control(
        &self,
        id: &'static str,
        glyph: &'static str,
        enabled: bool,
        command: player::Command,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let connection = self.player.as_ref().map(|player| player.connection().clone());
        div()
            .id(id)
            .size(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_none()
            .when(!enabled, |this| this.opacity(0.35))
            .when(enabled, |this| this.cursor_pointer().hover(|style| style.bg(theme::hover())))
            .child(svg().path(glyph).size(px(14.)).text_color(theme::ink()))
            .on_click(cx.listener(move |this, _, _, cx| {
                // Re-check availability in the handler: state may have changed since render.
                if !this.state.as_ref().is_some_and(|state| command.available(state)) {
                    return;
                }
                if let Some(connection) = connection.clone() {
                    cx.spawn(async move |_, _| player::send(&connection, command).await).detach();
                }
            }))
            .into_any_element()
    }

    fn picture(&self) -> AnyElement {
        match &self.shot {
            Some(shot) => {
                let mut picture = div().relative().child(
                    img(shot.source.clone())
                        .w(px(shot.width))
                        .h(px(shot.height)),
                );
                if let Some(badge) = &self.badge {
                    picture = picture.child(
                        div()
                            .absolute()
                            .left(px(8.))
                            .bottom(px(8.))
                            .px(px(6.))
                            .py(px(2.))
                            .bg(theme::ground(0.88))
                            .border_1()
                            .border_color(theme::rule())
                            .child(theme::tracked(badge, 8.5, 1.2, FontWeight::MEDIUM, theme::ink2())),
                    );
                }
                picture.into_any_element()
            }
            None => {
                let tile: AnyElement = match &self.data.icon {
                    Some(icon) => img(icon.clone()).size(px(64.)).into_any_element(),
                    None => div()
                        .size(px(64.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(theme::rule_strong())
                        .child(theme::tracked(&self.data.monogram, 26., 1., FontWeight::SEMIBOLD, theme::ink2()))
                        .into_any_element(),
                };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.))
                    .child(tile)
                    .child(theme::tracked(&self.note, 9., 1.4, FontWeight::MEDIUM, theme::ink3()))
                    .into_any_element()
            }
        }
    }

    fn player_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.as_ref();
        let title = state.map(|state| state.title.clone()).unwrap_or_default();
        let artist = state.map(|state| state.artist.clone()).unwrap_or_default();
        let (title, artist) = if self.player_failed {
            ("Spotify".to_string(), "NO MPRIS".to_string())
        } else if state.is_none() {
            ("Spotify".to_string(), "CONNECTING".to_string())
        } else if title.is_empty() {
            ("Spotify".to_string(), "NOTHING PLAYING".to_string())
        } else {
            (title, artist)
        };
        let playing = state.is_some_and(|state| state.playing);
        let previous = state.is_some_and(|state| state.can_previous);
        let next = state.is_some_and(|state| state.can_next);
        let toggle = state.is_some_and(|state| if playing { state.can_pause } else { state.can_play });

        let icon: AnyElement = match &self.data.icon {
            Some(icon) => img(icon.clone()).size(px(22.)).flex_none().into_any_element(),
            None => div()
                .size(px(22.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(theme::rule_strong())
                .child(theme::tracked(&self.data.monogram, 9., 0.5, FontWeight::SEMIBOLD, theme::ink2()))
                .into_any_element(),
        };

        div()
            .h(px(PLAYER_H))
            .w_full()
            .flex_none()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .bg(theme::ground(0.95))
            .border_t_1()
            .border_color(theme::rule())
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.))
                            .text_color(theme::ink())
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(10.))
                            .text_color(theme::ink3())
                            .child(SharedString::from(artist)),
                    ),
            )
            .child(self.control("preview-prev", assets::BAR_PREV, previous, player::Command::Previous, cx))
            .child(self.control(
                "preview-toggle",
                if playing { assets::BAR_PAUSE } else { assets::BAR_PLAY },
                toggle,
                player::Command::PlayPause,
                cx,
            ))
            .child(self.control("preview-next", assets::BAR_NEXT, next, player::Command::Next, cx))
            .into_any_element()
    }
}

impl Render for Preview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let close = div()
            .id("preview-close")
            .size(px(24.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .child(svg().path(assets::BAR_CLOSE).size(px(12.)).text_color(theme::ink2()))
            .on_click(cx.listener(|this, _, window, _| this.close_window(window)));

        div()
            .id("preview")
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(MONO)
            .text_color(theme::ink())
            .bg(theme::sheet())
            .border_1()
            .border_color(theme::rule_strong())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                (this.hooks.hover)(*hovered, cx);
            }))
            .child(
                div()
                    .h(px(HEADER_H))
                    .w_full()
                    .flex_none()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(theme::paper())
                    .child(theme::tracked("WINDOW", 9.5, 1.4, FontWeight::SEMIBOLD, theme::on_paper()))
                    .child(
                        theme::tracked(&class_label(&self.data.class), 9.5, 1., FontWeight::MEDIUM, theme::on_paper())
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap(),
                    ),
            )
            .child(
                div()
                    .id("preview-picture")
                    .w_full()
                    .h(px(IMAGE_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .cursor_pointer()
                    .bg(theme::ground(1.))
                    .child(self.picture())
                    .on_click(cx.listener(|this, _, window, _| this.focus_window(window))),
            )
            .child(
                div()
                    .h(px(FOOTER_H))
                    .w_full()
                    .flex_none()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("preview-title")
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .child(SharedString::from(self.data.title.clone()))
                            .on_click(cx.listener(|this, _, window, _| this.focus_window(window))),
                    )
                    .child(theme::tracked(&format!("WS {:02}", self.data.workspace), 9.5, 1., FontWeight::MEDIUM, theme::ink3()))
                    .child(close),
            )
            .children(self.data.player.then(|| self.player_strip(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_label_keeps_short_and_unicode_names() {
        assert_eq!(class_label("Firefox"), "Firefox");
        let short = "Приложение";
        assert_eq!(class_label(short), short);
        assert_eq!(class_label("org.gnome.Nautilus"), "org.gnome.Nautilus");
    }

    #[test]
    fn class_label_truncates_long_names_on_char_boundary() {
        let long = "VeryLongWindowClass.αβγδεζηθικλμνξοπρστυφχψω";
        let label = class_label(long);
        assert_eq!(label.chars().count(), MAX_CLASS_CHARS);
        assert!(label.ends_with('…'));
        let expected: String = long.chars().take(MAX_CLASS_CHARS - 1).chain(std::iter::once('…')).collect();
        assert_eq!(label, expected);
        let prefix = &label[..label.len() - '…'.len_utf8()];
        assert!(long.starts_with(prefix));
    }
}
