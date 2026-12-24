//! Notifications.

use super::*;

impl Desktop {
    /// Shows a short message for a few seconds.
    pub fn notify(&mut self, text: &str) {
        if self.notices.len() == NOTICES {
            self.notices.remove(0);
        }
        let text = text.chars().filter(|c| !c.is_control()).collect();
        self.notices.push((text, self.now + NOTICE_MS));
        self.damage(self.notices_rect());
    }

    pub(crate) fn notices_rect(&self) -> Rect {
        let w = NOTICE_W.min(self.width - 2 * GAP_L);
        Rect {
            x: self.width - w - GAP_L,
            // Below the title bar of a tiled window.
            y: self.area().y + TITLE_H + GAP_L,
            w,
            h: NOTICES as i32 * (NOTICE_H + GAP_S),
        }
    }

    pub(crate) fn compose_notices(&mut self, clip: Rect) {
        let at = self.notices_rect();
        if damage::intersect(at, clip).is_none() {
            return;
        }
        let theme = &self.config.theme;
        let c = &mut self.frame;
        for (i, (text, _)) in self.notices.iter().enumerate() {
            let r = Rect {
                y: at.y + i as i32 * (NOTICE_H + GAP_S),
                h: NOTICE_H,
                ..at
            };
            ui::card(c, r, self.config.radius, theme);
            let mark = Rect {
                x: r.x + GAP_M,
                y: r.y + GAP_M,
                w: 3,
                h: r.h - 2 * GAP_M,
            };
            ui::round(c, mark, 2, theme.accent, theme.accent);
            let text = ui::fit(text, r.w - 2 * GAP_L, false);
            ui::text(c, r.x + GAP_L, r.y, r.h, &text, theme.text, false);
        }
    }
}
