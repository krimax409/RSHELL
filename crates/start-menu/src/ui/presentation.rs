//! Drawing for the experimental layouts. Activation, focus, scrolling, and pin state
//! stay in the shared Menu; this module has no compositor or application side effects.

use super::*;

pub(super) struct TileContent {
    pub glyph: AnyElement,
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub folder: bool,
}

impl Menu {
    pub(super) fn layout_header(&self, cx: &App) -> AnyElement {
        if self.layout == Layout::Classic {
            return self.render_header();
        }
        let spec = self.layout.spec();
        let name = match self.layout {
            Layout::Palette => "PALETTE",
            Layout::Index => "INDEX",
            Layout::Deck => "DECK",
            Layout::Folio => "FOLIO",
            Layout::Classic => unreachable!(),
        };
        let count = self.catalog(cx).apps.len();
        let top = div()
            .h(sp(35.))
            .mx(sp(spec.inset))
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(theme::rule_strong())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(10.))
                    .child(tracked(
                        "RSHELL",
                        10.,
                        1.65,
                        gpui::FontWeight::SEMIBOLD,
                        text1(),
                    ))
                    .child(div().w(sp(1.)).h(sp(12.)).bg(theme::rule_strong()))
                    .child(tracked(name, 9.5, 1.3, gpui::FontWeight::MEDIUM, text2())),
            )
            .child(tracked(
                if self.layout == Layout::Folio {
                    "APPLICATIONS"
                } else {
                    "LOCAL CATALOG"
                },
                8.,
                1.0,
                gpui::FontWeight::NORMAL,
                text2(),
            ));
        let title = match self.layout {
            Layout::Index => Some("APP INDEX"),
            Layout::Deck => Some("LAUNCH DECK"),
            _ => None,
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(top)
            .when_some(title, |d, title| {
                d.child(
                    div()
                        .h(sp(if self.layout == Layout::Deck {
                            60.
                        } else {
                            51.
                        }))
                        .px(sp(spec.inset))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(sp(if self.layout == Layout::Deck {
                                    35.
                                } else {
                                    29.
                                }))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .line_height(sp(38.))
                                .child(title),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(sp(11.))
                                .child(tracked(
                                    &format!("{count:02} APPS"),
                                    9.,
                                    1.3,
                                    gpui::FontWeight::MEDIUM,
                                    text2(),
                                ))
                                .when(self.layout == Layout::Deck, |d| {
                                    d.child(
                                        svg()
                                            .path(assets::MENU_DECK_MARK)
                                            .w(sp(67.))
                                            .h(sp(36.))
                                            .text_color(text1()),
                                    )
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    pub(super) fn layout_search_box(&self, cx: &App) -> AnyElement {
        if self.layout == Layout::Classic {
            return self.render_search_box(cx);
        }
        let spec = self.layout.spec();
        let active =
            matches!(self.layout, Layout::Palette | Layout::Index) || !self.query.is_empty();
        let is_palette = self.layout == Layout::Palette;
        let empty = self.query.is_empty();
        let count = if empty {
            self.catalog(cx).apps.len()
        } else {
            self.results.len()
        };
        let query = if empty {
            "Поиск приложений".to_string()
        } else {
            self.query.clone()
        };
        div()
            .mx(sp(spec.inset))
            .mt(sp(if matches!(self.layout, Layout::Index | Layout::Deck) {
                0.
            } else {
                12.
            }))
            .mb(sp(5.))
            .h(sp(if is_palette { 46. } else { 37. }))
            .px(sp(11.))
            .flex()
            .flex_none()
            .items_center()
            .gap(sp(11.))
            .bg(rgba(0x0000003a))
            .border_1()
            .border_color(if active {
                accent()
            } else {
                theme::rule_strong()
            })
            .child(
                svg()
                    .path(assets::SEARCH)
                    .size(sp(if is_palette { 19. } else { 15. }))
                    .flex_none()
                    .text_color(if active { accent() } else { text2() }),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(sp(if is_palette { 15. } else { 13. }))
                            .text_color(if empty { text2() } else { text1() })
                            .child(query),
                    )
                    .when(self.renaming.is_none(), |d| d.child(self.caret.clone())),
            )
            .child(tracked(
                &format!("{count:02}"),
                9.,
                1.1,
                gpui::FontWeight::NORMAL,
                text2(),
            ))
            .into_any_element()
    }

    pub(super) fn home_tile_frame(
        &self,
        section: Section,
        id: impl Into<gpui::ElementId>,
        selected: bool,
        ordinal: usize,
        content: TileContent,
    ) -> gpui::Stateful<gpui::Div> {
        let TileContent {
            glyph,
            label,
            detail,
            folder,
        } = content;
        let TileSpec {
            width,
            height,
            style,
            ..
        } = self.layout.tile(section);
        if style == TileStyle::Classic {
            return Self::tile_frame(id, selected, ordinal, glyph, label);
        }
        // Cards use inset gutters without narrowing the outer hit/drop target.
        let base = div()
            .id(id)
            .relative()
            .w(sp(width))
            .h(sp(height))
            .flex_none()
            .border_1()
            .border_color(gpui::transparent_black());
        if style.is_row() {
            let directory = style == TileStyle::Directory;
            let with_detail = directory && detail.is_some();
            let inverse = selected && self.layout == Layout::Palette;
            let foreground = if inverse { theme::on_paper() } else { text1() };
            base.flex()
                .items_center()
                .px(sp(8.))
                .gap(sp(8.))
                .when(directory, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(sp(1.))
                            .bg(stroke()),
                    )
                })
                .when(inverse, |d| d.bg(theme::paper()))
                .when(selected && !inverse, |d| d.bg(hover_bg()))
                .hover(move |d| d.bg(if inverse { theme::paper() } else { hover_bg() }))
                .active(|d| d.bg(press_bg()))
                .when(directory, |d| {
                    d.child(
                        div()
                            .w(sp(20.))
                            .flex_none()
                            .text_size(sp(8.5))
                            .text_color(if inverse {
                                theme::on_paper()
                            } else if selected {
                                accent()
                            } else {
                                text2()
                            })
                            .child(format!("{ordinal:02}")),
                    )
                })
                .child(glyph)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(sp(if directory { 12. } else { 11.5 }))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(foreground)
                        .child(label),
                )
                .when(with_detail, |d| {
                    d.child(
                        div()
                            .w(sp(150.))
                            .flex_none()
                            .truncate()
                            .text_size(sp(10.))
                            .text_color(if inverse { theme::on_paper() } else { text2() })
                            .child(detail.unwrap_or_default()),
                    )
                })
                .when(selected, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(sp(5.))
                            .bottom(sp(5.))
                            .w(sp(2.))
                            .bg(accent()),
                    )
                })
                .when(folder && self.layout == Layout::Folio, |d| {
                    d.child(
                        svg()
                            .path(assets::CHEVRON_RIGHT)
                            .size(sp(9.))
                            .flex_none()
                            .text_color(text3()),
                    )
                })
        } else {
            let is_card = style == TileStyle::Card;
            let is_shortcut = style == TileStyle::Shortcut;
            base.px(sp(if is_card { 3. } else { 2. }))
                .py(sp(if is_card { 3. } else { 1. }))
                .hover(|d| d.bg(hover_bg()))
                .active(|d| d.bg(press_bg()))
                .when(selected, |d| d.border_color(accent()).bg(hover_bg()))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(sp(if is_shortcut { 4. } else { 6. }))
                        .when(is_shortcut || is_card, |d| {
                            d.bg(rgba(0xffffff07)).border_1().border_color(stroke())
                        })
                        .child(glyph)
                        .child(Self::tile_label(label).text_color(text1())),
                )
                .when(selected, |d| d.child(theme::marker(sp(4.).into())))
        }
    }

    pub(super) fn layout_section_header(
        &self,
        title: &'static str,
        count: usize,
        button: Option<AnyElement>,
    ) -> AnyElement {
        div()
            .mx(sp(self.layout.spec().inset))
            .h(sp(31.))
            .flex()
            .flex_none()
            .items_center()
            .gap(sp(9.))
            .child(tracked(
                title,
                10.,
                1.2,
                gpui::FontWeight::SEMIBOLD,
                text1(),
            ))
            .child(div().h(sp(1.)).min_w_0().flex_1().bg(theme::rule_strong()))
            .child(tracked(
                &format!("{count:02}"),
                8.5,
                0.8,
                gpui::FontWeight::NORMAL,
                text2(),
            ))
            .children(button)
            .into_any_element()
    }

    pub(super) fn letter_header(letter: &str, inset: f32) -> AnyElement {
        div()
            .mx(sp(inset))
            .h(sp(28.))
            .flex()
            .flex_none()
            .items_center()
            .gap(sp(10.))
            .child(
                div()
                    .w(sp(24.))
                    .text_size(sp(15.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(letter.to_string()),
            )
            .child(div().flex_1().h(sp(1.)).bg(theme::rule_strong()))
            .into_any_element()
    }
}
