//! Launcher power drawer. Lab never invokes system command handlers.
use crate::{
    asset_glyphs as glyph, classic_geometry as g,
    classic_geometry::{Canvas, Rect},
    classic_painter::{Align, Painter},
    classic_text::Weight,
};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Lock,
    Sleep,
    SignOut,
    Restart,
    Shutdown,
}
impl Action {
    const ALL: [Self; 5] = [
        Self::Lock,
        Self::Sleep,
        Self::SignOut,
        Self::Restart,
        Self::Shutdown,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Lock => "Заблокировать",
            Self::Sleep => "Спящий режим",
            Self::SignOut => "Выйти",
            Self::Restart => "Перезагрузка",
            Self::Shutdown => "Завершение работы",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Self::Lock => glyph::LOCK,
            Self::Sleep => glyph::SLEEP,
            Self::SignOut => glyph::SIGN_OUT,
            Self::Restart => glyph::RESTART,
            Self::Shutdown => glyph::POWER,
        }
    }
    fn confirmation(self) -> bool {
        matches!(self, Self::SignOut | Self::Restart | Self::Shutdown)
    }
    pub fn run(self) {
        let session = std::env::var("XDG_SESSION_ID")
            .ok()
            .filter(|s| {
                !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .unwrap_or("self".into());
        let args = match self {
            Self::Lock => vec!["loginctl", "--", "lock-session", &session],
            Self::Sleep => vec!["systemctl", "suspend"],
            Self::SignOut => vec!["loginctl", "--", "terminate-session", &session],
            Self::Restart => vec!["systemctl", "reboot"],
            Self::Shutdown => vec!["systemctl", "poweroff"],
        };
        run_control(args);
    }
}

fn run_control(args: Vec<&str>) {
    let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
    std::thread::spawn(move || {
        match Command::new(&args[0])
            .args(&args[1..])
            .env_remove("LD_LIBRARY_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!("Classic control did not succeed: {status}"),
            Err(err) => eprintln!("Classic control unavailable: {err}"),
        }
    });
}

pub(crate) fn external_panel(which: &'static str) {
    if matches!(which, "home" | "notifications" | "calendar") {
        run_control(vec![
            "noctalia",
            "msg",
            "panel-toggle",
            "control-center",
            which,
        ]);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PowerView {
    Actions,
    Confirm(Action),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PowerChoice {
    Back,
    Dismiss,
    Confirm(Action),
    Run(Action),
}
impl PowerView {
    fn bounds(self) -> Rect {
        let height = match self {
            Self::Actions => 28. + 5. * 34.,
            Self::Confirm(_) => 28. + 33. + 2. * 34.,
        };
        Rect::new(360., 662. - height, 248., height)
    }
    fn row(self, i: usize) -> Rect {
        let w = self.bounds();
        let top = 28.
            + if matches!(self, Self::Confirm(_)) {
                33.
            } else {
                0.
            };
        Rect::new(w.x + 1., w.y + top + i as f32 * 34., w.w - 2., 34.)
    }
    pub fn click(self, x: f64, y: f64) -> PowerChoice {
        match self {
            Self::Actions => Action::ALL
                .into_iter()
                .enumerate()
                .find(|(i, _)| self.row(*i).contains(x, y))
                .map_or(PowerChoice::Dismiss, |(_, a)| {
                    if a.confirmation() {
                        PowerChoice::Confirm(a)
                    } else {
                        PowerChoice::Run(a)
                    }
                }),
            Self::Confirm(_) if self.row(0).contains(x, y) => PowerChoice::Back,
            Self::Confirm(a) if self.row(1).contains(x, y) => PowerChoice::Run(a),
            Self::Confirm(_) => PowerChoice::Dismiss,
        }
    }
    pub fn paint(self, p: &mut Painter, c: &mut Canvas<'_>) {
        c.fill(Rect::new(0., 0., 640., 720.), [0, 0, 0, 0x42]);
        let w = self.bounds();
        c.fill(w, [15, 15, 15, 0xf5]);
        c.frame(w, 1., g::STRONG);
        let mast = Rect::new(w.x + 1., w.y + 1., w.w - 2., 28.);
        c.fill(mast, g::INK);
        let title = match self {
            Self::Actions => "SYSTEM",
            Self::Confirm(a) => a.label(),
        };
        p.label(
            c,
            Rect::new(mast.x + 11., mast.y, mast.w - 56., mast.h),
            Align::Left,
            title,
            11.,
            Weight::Medium,
            g::ON_PAPER,
            0.,
        );
        p.label(
            c,
            Rect::new(mast.right() - 60., mast.y, 48., mast.h),
            Align::Right,
            "PWR",
            8.,
            Weight::Regular,
            g::ON_PAPER,
            1.2,
        );
        let mut item = |i: usize, icon: &'static str, label: &str, confirm: bool| {
            let row = self.row(i);
            p.label(
                c,
                Rect::new(row.x + 9., row.y, 18., row.h),
                Align::Left,
                &format!("{:02}", i + 1),
                8.,
                Weight::Regular,
                g::INK3,
                0.,
            );
            p.glyph(
                c,
                Rect::new(row.x + 31., row.mid_y() - 7., 14., 14.),
                icon,
                g::INK2,
            );
            p.label(
                c,
                Rect::new(row.x + 53., row.y, row.w - 61., row.h),
                Align::Left,
                label,
                11.,
                Weight::Regular,
                g::INK,
                0.,
            );
            if confirm {
                c.frame(row, 1., g::ACCENT);
            }
        };
        match self {
            Self::Actions => {
                for (i, a) in Action::ALL.into_iter().enumerate() {
                    item(i, a.icon(), a.label(), false);
                }
            }
            Self::Confirm(_) => {
                item(0, glyph::BAR_BACK, "Назад", false);
                item(1, glyph::BAR_CHECK, "Подтвердить", true);
                p.label(
                    c,
                    Rect::new(w.x + 11., w.y + 28., w.w - 22., 33.),
                    Align::Left,
                    "Сохраните открытые документы.",
                    11.,
                    Weight::Regular,
                    g::INK2,
                    0.,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn destructive_rows_require_an_independent_confirm_click() {
        let v = PowerView::Actions;
        for (i, a) in [
            (2, Action::SignOut),
            (3, Action::Restart),
            (4, Action::Shutdown),
        ] {
            let r = v.row(i);
            assert_eq!(
                v.click(r.mid_x() as f64, r.mid_y() as f64),
                PowerChoice::Confirm(a)
            );
        }
        let c = PowerView::Confirm(Action::Shutdown);
        let r = c.row(1);
        assert_eq!(
            c.click(r.mid_x() as f64, r.mid_y() as f64),
            PowerChoice::Run(Action::Shutdown)
        );
        assert_eq!(c.click(0., 0.), PowerChoice::Dismiss);
    }
}
