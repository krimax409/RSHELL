//! Launcher layout geometry. The bar does not consume any of these settings.
//! The classic design is the default and preserves its geometry.

use super::{GAP_ABOVE_BAR, Section};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Layout {
    #[default]
    Classic,
    Palette,
    Index,
    Deck,
    Folio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TileStyle {
    Classic,
    Shortcut,
    Directory,
    Card,
    Gallery,
    Rail,
}

impl TileStyle {
    pub(super) fn is_row(self) -> bool {
        matches!(self, Self::Directory | Self::Rail)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TileSpec {
    pub width: f32,
    pub height: f32,
    pub icon: f32,
    pub style: TileStyle,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Spec {
    pub width: f32,
    pub height: f32,
    pub min_height: f32,
    pub inset: f32,
    pub footer: f32,
    pub pins: usize,
    pub pin_rows: usize,
    pub apps: usize,
}

impl Layout {
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("palette") => Self::Palette,
            Some("index") => Self::Index,
            Some("deck") => Self::Deck,
            Some("folio") => Self::Folio,
            _ => Self::Classic,
        }
    }

    pub(super) fn spec(self) -> Spec {
        match self {
            Self::Classic => Spec {
                width: 640.,
                height: 720.,
                min_height: 720.,
                inset: 32.,
                footer: 56.,
                pins: 6,
                pin_rows: 2,
                apps: 6,
            },
            Self::Palette => Spec {
                width: 560.,
                height: 466.,
                min_height: 348.,
                inset: 20.,
                footer: 38.,
                pins: 5,
                pin_rows: 1,
                apps: 1,
            },
            Self::Index => Spec {
                width: 570.,
                height: 684.,
                min_height: 360.,
                inset: 24.,
                footer: 42.,
                pins: 3,
                pin_rows: 1,
                apps: 1,
            },
            Self::Deck => Spec {
                width: 790.,
                height: 620.,
                min_height: 382.,
                inset: 24.,
                footer: 44.,
                pins: 6,
                pin_rows: 1,
                apps: 7,
            },
            Self::Folio => Spec {
                width: 782.,
                height: 640.,
                min_height: 370.,
                inset: 20.,
                footer: 44.,
                pins: 1,
                pin_rows: 8,
                apps: 4,
            },
        }
    }

    pub(super) fn side_by_side(self) -> bool {
        self == Self::Folio
    }

    pub(super) fn rail_width(self) -> f32 {
        if self.side_by_side() { 213. } else { 0. }
    }

    pub(super) fn alphabetic(self) -> bool {
        self == Self::Index
    }

    pub(super) fn tile(self, section: Section) -> TileSpec {
        let s = self.spec();
        let count = if section == Section::Pinned {
            s.pins
        } else {
            s.apps
        };
        let pane_width = if self.side_by_side() {
            if section == Section::Pinned {
                self.rail_width() - 1.
            } else {
                s.width - self.rail_width() - 2.
            }
        } else {
            // Reserve the one-pixel panel border on experimental layouts. Classic
            // keeps its original dimensions, including the original six-column grid.
            s.width - if self == Self::Classic { 0. } else { 2. }
        };
        let width = (pane_width - 2. * s.inset) / count as f32;
        let (height, icon, style) = match (self, section) {
            (Self::Classic, _) => (88., 32., TileStyle::Classic),
            (Self::Palette, Section::Pinned) => (58., 25., TileStyle::Shortcut),
            (Self::Palette, Section::All) => (35., 20., TileStyle::Directory),
            (Self::Index, Section::Pinned) => (35., 19., TileStyle::Rail),
            (Self::Index, Section::All) => (38., 22., TileStyle::Directory),
            (Self::Deck, Section::Pinned) => (86., 37., TileStyle::Card),
            (Self::Deck, Section::All) => (77., 32., TileStyle::Gallery),
            (Self::Folio, Section::Pinned) => (37., 20., TileStyle::Rail),
            (Self::Folio, Section::All) => (90., 32., TileStyle::Gallery),
        };
        TileSpec {
            width,
            height,
            icon,
            style,
        }
    }

    /// Palette leaves its search field at the same spot, but drops empty space
    /// under a short result list. Longer lists use the normal scrollable panel.
    pub(super) fn content_height(self, available: f32, matches: Option<usize>) -> f32 {
        match (self, matches) {
            (Self::Palette, Some(0)) => available.min(211.),
            (Self::Palette, Some(count)) => {
                let other = if count > 1 {
                    25. + (count - 1).min(5) as f32 * 40.
                } else {
                    0.
                };
                available.min(280. + other)
            }
            _ => available,
        }
    }

    /// Keep a full-size type scale when a short screen still has room for a scrollable
    /// panel. Only scale down when the minimum panel or its width would not fit.
    /// Classic's minimum equals its normal height, preserving its old behaviour.
    pub(super) fn fit(
        self,
        requested: f32,
        width: f32,
        height: f32,
        bar_margin: f32,
    ) -> (f32, f32) {
        let s = self.spec();
        if width <= 0. || height <= bar_margin {
            return (requested, s.height);
        }
        let margin = GAP_ABOVE_BAR + 8.;
        let scale = requested
            .min(width / (s.width + 16.))
            .min((height - bar_margin) / (s.min_height + margin));
        let height = s.height.min((height - bar_margin) / scale - margin);
        (scale, height)
    }
}
