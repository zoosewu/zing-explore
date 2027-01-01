//! 歡迎畫面：第一次啟動時（程式旁還沒有 session.toml）在視窗中央顯示的卡片，列出常用的設定。
//!
//! - 項目是 `zing_core::prefs::PREFS` 的一部分（`ITEMS`）。以下拉選單（menu.rs）選的選項（語言、主題…）立即套用並寫回
//!   config.toml（`App::set_pref`，與設定頁相同），背後的畫面立即看到效果。
//! - 開關（顯示隱藏檔案、預設的檔案總管、NTFS 索引服務的兩項功能…）按下按鈕才套用（`Welcome::pending`）：第一次啟動時
//!   `ITEMS` 標記的預設開啟；Esc 關閉不套用。需要 UAC 的項目名稱後面註明（`Pref::title`），索引服務的兩項功能一起套用（一次 UAC）。
//! - 說明在名稱右側的 ⓘ（info.rs），游標停住或鍵盤焦點移到那一項時顯示。
//! - 第一幀之後才顯示；開著時攔下滑鼠與鍵盤（↑↓／Tab 移動、Enter／空白鍵切換、Esc 關閉）。
//! - 「更多設定」套用後開啟設定頁；命令 `welcome.show`（「⋯」選單）可再次開啟。

use zing_core::prefs::{BUILTIN_THEMES, Kind, PREFS, choice_label};

use crate::app::App;
use crate::gfx::{Font, Rect};
use crate::info::InfoAt;
use crate::menu::{Action, MenuItem};
use crate::sidepanel::footer_buttons;
use crate::view::Hit;

/// 卡片上的設定（`PREFS` 的 key；空字串的依種類找）與第一次啟動時開關是否預設開啟
const ITEMS: &[(Item, bool)] = &[
    (Item::Key("language"), false),
    (Item::Key("theme"), false),
    (Item::Kind(Kind::DefaultApp), true),
    (Item::Key("startup"), false),
    (Item::Key("show_hidden"), true),
    (Item::Key("update.check"), false),
    (Item::Kind(Kind::IndexSizes), true),
    (Item::Kind(Kind::IndexSearch), true),
];
pub const BUTTONS: [&str; 2] = [tr_key!("更多設定…"), tr_key!("開始使用")];
const CARD_W: f32 = 560.0;

enum Item {
    Key(&'static str),
    /// 沒有設定檔鍵的項目，依種類找
    Kind(Kind),
}

#[derive(Default)]
pub struct Welcome {
    /// 鍵盤焦點：0..項目數是項目，之後是兩個按鈕
    pub focus: usize,
    /// 每個項目的開關按下按鈕時要改成的值（None：沿用目前的值；選項一律 None）
    pub pending: Vec<Option<bool>>,
}

pub struct WelcomeLayout {
    pub card: Rect,
    pub title: Rect,
    /// 每個項目：整列、名稱那一行、控制項
    pub rows: Vec<(Rect, Rect, Rect)>,
    pub buttons: [Rect; 2],
}

/// 卡片上各項目在 `PREFS` 中的索引
pub fn items() -> Vec<usize> {
    ITEMS
        .iter()
        .filter_map(|(it, _)| item_index(it))
        .collect()
}

fn item_index(it: &Item) -> Option<usize> {
    PREFS.iter().position(|p| match it {
        Item::Key(k) => p.key == *k,
        Item::Kind(k) => p.kind == *k,
    })
}

impl App {
    pub fn open_welcome(&mut self) {
        self.close_menu();
        self.close_palette();
        self.close_side_panels();
        self.refresh_default_app(false);
        let first = self.first_run;
        let pending = ITEMS.iter().filter(|(it, _)| item_index(it).is_some()).map(|&(_, on)| (first && on).then_some(true)).collect();
        self.welcome = Some(Welcome { focus: 0, pending });
        self.query_index_features();
        self.invalidate();
    }

    /// 第 k 個項目的開關目前的值與能否切換（選項是 None）
    fn welcome_current(&self, k: usize) -> Option<(bool, bool)> {
        let p = &PREFS[*items().get(k)?];
        match p.kind {
            Kind::Bool => Some((self.config.pref_value(p.key) == "true", true)),
            Kind::DefaultApp => Some((self.default_app == Some(crate::defaultapp::Status::On), self.default_app.is_some())),
            // 還不知道是否已安裝時不能切換（與設定相同）
            Kind::IndexSizes => Some((self.index_features.is_some_and(|f| f.sizes), self.index_features.is_some())),
            Kind::IndexSearch => Some((self.index_features.is_some_and(|f| f.search), self.index_features.is_some())),
            Kind::Choice(_) | Kind::Theme | Kind::Text | Kind::Tabs | Kind::SlowList | Kind::ScriptList | Kind::Action(_) | Kind::About | Kind::AboutLinks | Kind::OtherProjects => None,
        }
    }

    /// 第 k 個項目的開關畫出來的值（按下按鈕後的值）與能否切換
    pub fn welcome_switch(&self, k: usize) -> Option<(bool, bool)> {
        let (current, enabled) = self.welcome_current(k)?;
        let pending = self.welcome.as_ref()?.pending.get(k).copied().flatten();
        Some((pending.unwrap_or(current), enabled))
    }

    /// 按下按鈕：套用與目前不同的開關；索引服務的功能合在一起套用（只跳出一次 UAC）
    fn welcome_apply(&mut self) {
        let Some(pending) = self.welcome.as_ref().map(|w| w.pending.clone()) else { return };
        let mut index = self.index_features;
        for (k, (&i, want)) in items().iter().zip(pending).enumerate() {
            let (Some(on), Some((current, _))) = (want, self.welcome_current(k)) else { continue };
            if on == current {
                continue;
            }
            match PREFS[i].kind {
                Kind::Bool => self.set_pref(i, on.to_string()),
                Kind::DefaultApp => self.set_default_app(on),
                Kind::IndexSizes => index = index.map(|f| zing_core::indexproto::Features { sizes: on, ..f }),
                Kind::IndexSearch => index = index.map(|f| zing_core::indexproto::Features { search: on, ..f }),
                _ => {}
            }
        }
        if let Some(f) = index {
            self.set_index_features(f);
        }
    }

    pub fn close_welcome(&mut self) {
        if self.welcome.take().is_some() {
            self.close_menu();
            self.invalidate();
        }
    }

    pub fn welcome_layout(&self) -> Option<WelcomeLayout> {
        self.welcome.as_ref()?;
        let (w, h) = self.gfx.size();
        let rh = self.row_h();
        let width = CARD_W.min(w - 32.0).max(320.0);
        let list = items();
        let line = (rh + 8.0).max(28.0);
        let button_h = (rh + 6.0).max(28.0);
        let fixed = 18.0 + rh + 14.0 + 12.0 + button_h + 18.0;
        let card_h = fixed + line * list.len() as f32;
        let l = ((w - width) / 2.0).round();
        let t = ((h - card_h) / 2.0).max(8.0).round();
        let card = Rect::new(l, t, l + width, t + card_h);
        let inner = card.inset(18.0, 0.0);
        let title = Rect::new(inner.l, t + 18.0, inner.r, t + 18.0 + rh);
        let value_l = inner.l + (inner.w() * 0.55).min(300.0);
        let mut y = title.b + 14.0;
        let rows = list
            .iter()
            .map(|_| {
                let row = Rect::new(inner.l - 6.0, y, inner.r + 6.0, y + line);
                let first = Rect::new(inner.l, y, inner.r, y + line);
                let control = Rect::new(value_l, y, inner.r, y + line);
                y += line;
                (row, first, control)
            })
            .collect();
        let buttons = footer_buttons(Rect::new(inner.l, y + 12.0, inner.r, y + 12.0 + button_h), rh);
        Some(WelcomeLayout { card, title, rows, buttons })
    }

    /// 開著時所有位置都屬於歡迎畫面（底下的元件點不到）
    pub fn welcome_hit(&self, x: f32, y: f32) -> Option<Hit> {
        let lay = self.welcome_layout()?;
        if let Some(k) = lay.buttons.iter().position(|b| b.contains(x, y)) {
            return Some(Hit::WelcomeButton(k));
        }
        if self.welcome_title_info().is_some_and(|(_, r)| r.contains(x, y)) {
            return Some(Hit::Info(InfoAt::WelcomeTitle));
        }
        if let Some(k) = (0..lay.rows.len()).find(|&k| self.welcome_info(k).is_some_and(|(_, r)| r.contains(x, y))) {
            return Some(Hit::Info(InfoAt::Welcome(k)));
        }
        if let Some(k) = lay.rows.iter().position(|(r, _, _)| r.contains(x, y)) {
            return Some(Hit::WelcomeRow(k));
        }
        Some(Hit::WelcomePanel)
    }

    pub fn welcome_click(&mut self, hit: Hit) {
        match hit {
            Hit::WelcomeRow(k) => {
                if let Some(w) = self.welcome.as_mut() {
                    w.focus = k;
                }
                self.welcome_activate(k);
            }
            Hit::WelcomeButton(b) => self.welcome_button(b),
            _ => {}
        }
        self.invalidate();
    }

    fn welcome_button(&mut self, b: usize) {
        self.welcome_apply();
        self.close_welcome();
        if b == 0 {
            self.open_settings();
        }
    }

    /// 第 k 個項目：選項開下拉選單、開關切換、命令執行
    fn welcome_activate(&mut self, k: usize) {
        let Some(&i) = items().get(k) else { return };
        let p = &PREFS[i];
        match p.kind {
            Kind::Choice(_) | Kind::Theme => {
                let current = self.config.pref_value(p.key);
                let list = match p.kind {
                    Kind::Choice(list) => list,
                    _ => BUILTIN_THEMES,
                };
                let menu: Vec<MenuItem> = list
                    .iter()
                    .map(|(v, _)| {
                        let mut it = MenuItem::new(choice_label(p, v), Action::Pref(i, v.to_string()));
                        it.checked = v.eq_ignore_ascii_case(&current);
                        it
                    })
                    .collect();
                if let Some((_, _, control)) = self.welcome_layout().and_then(|l| l.rows.get(k).copied()) {
                    self.open_menu(menu, control);
                }
            }
            Kind::Bool | Kind::DefaultApp | Kind::IndexSizes | Kind::IndexSearch => {
                if let Some((on, true)) = self.welcome_switch(k)
                    && let Some(slot) = self.welcome.as_mut().and_then(|w| w.pending.get_mut(k))
                {
                    *slot = Some(!on);
                }
            }
            Kind::Text | Kind::Tabs | Kind::SlowList | Kind::ScriptList | Kind::Action(_) | Kind::About | Kind::AboutLinks | Kind::OtherProjects => {}
        }
    }

    /// ↑↓、Tab／Shift+Tab 移動焦點，Enter／空白鍵啟動，Esc 關閉
    pub fn welcome_key(&mut self, vk: u16, shift: bool) -> bool {
        let n = items().len() + BUTTONS.len();
        let Some(w) = self.welcome.as_mut() else { return false };
        match vk {
            0x1B => self.close_welcome(),
            0x26 => w.focus = (w.focus + n - 1) % n,
            0x28 => w.focus = (w.focus + 1) % n,
            0x09 => w.focus = if shift { (w.focus + n - 1) % n } else { (w.focus + 1) % n },
            0x0D | 0x20 => {
                let f = w.focus;
                match f.checked_sub(items().len()) {
                    Some(b) => self.welcome_button(b),
                    None => self.welcome_activate(f),
                }
            }
            _ => {}
        }
        // 焦點移到的項目有說明就顯示
        if let Some(f) = self.welcome.as_ref().map(|w| w.focus) {
            self.sync_focus_info(Some(&Hit::WelcomeRow(f)));
        }
        self.invalidate();
        true
    }

    /// 標題的 ⓘ：這個畫面的用途
    pub fn welcome_title_info(&self) -> Option<(String, Rect)> {
        let lay = self.welcome_layout()?;
        let title = tr!("歡迎使用 Zing Explore");
        let r = self.info_rect(title, Font::Bold, lay.title.l, lay.title.r, lay.title);
        Some((tr!("先調整幾個常用的設定，按「開始使用」套用；之後都能在設定頁（Ctrl+,）修改").to_string(), r))
    }

    /// 第 k 個項目名稱右側的 ⓘ（沒有說明時是 None）
    pub fn welcome_info(&self, k: usize) -> Option<(String, Rect)> {
        let p = &PREFS[*items().get(k)?];
        if p.hint.is_empty() {
            return None;
        }
        let (_, first, control) = *self.welcome_layout()?.rows.get(k)?;
        let r = self.info_rect(&p.title(), Font::Text, first.l, control.l - 8.0, first);
        Some((zing_core::i18n::tr(p.hint).to_string(), r))
    }

    pub fn paint_welcome(&self) {
        let (Some(w), Some(lay)) = (self.welcome.as_ref(), self.welcome_layout()) else { return };
        let c = &self.theme.color;
        let g = &self.gfx;
        let radius = self.theme.metrics.radius + 2.0;
        let (ww, wh) = g.size();
        g.fill(Rect::new(0.0, 0.0, ww, wh), zing_core::theme::Color { r: 0, g: 0, b: 0, a: 128 });
        let card = lay.card;
        let shadow = zing_core::theme::Color { r: 0, g: 0, b: 0, a: 48 };
        g.fill_round(Rect::new(card.l - 2.0, card.t, card.r + 2.0, card.b + 4.0), radius + 2.0, shadow);
        self.paint_panel_bg(card, radius);
        g.stroke_round(card, radius, c.border, 1.0);
        g.text(tr!("歡迎使用 Zing Explore"), Font::Bold, lay.title, c.text);
        if let Some((_, r)) = self.welcome_title_info() {
            self.paint_info(r, InfoAt::WelcomeTitle);
        }
        for (k, (&i, (row, first, control))) in items().iter().zip(&lay.rows).enumerate() {
            let p = &PREFS[i];
            if self.hover == Hit::WelcomeRow(k) {
                g.fill_round(*row, self.theme.metrics.radius, c.hover);
            }
            if w.focus == k {
                g.stroke_round(row.inset(1.0, 1.0), self.theme.metrics.radius, c.accent, 1.5);
            }
            g.text(&p.title(), Font::Text, Rect::new(first.l, first.t, control.l - 8.0, first.b), c.text);
            if let Some((_, r)) = self.welcome_info(k) {
                self.paint_info(r, InfoAt::Welcome(k));
            }
            match p.kind {
                Kind::Choice(_) | Kind::Theme => {
                    let v = self.config.pref_value(p.key);
                    self.paint_dropdown(*control, &choice_label(p, &v));
                }
                Kind::Bool | Kind::DefaultApp | Kind::IndexSizes | Kind::IndexSearch => {
                    let (on, enabled) = self.welcome_switch(k).unwrap_or_default();
                    let right = self.paint_switch(*first, control.l, on, enabled);
                    let label = if on { tr!("開") } else { tr!("關") };
                    g.text(label, Font::Text, Rect::new(right + 8.0, first.t, control.r, first.b), c.text_secondary);
                }
                Kind::Text | Kind::Tabs | Kind::SlowList | Kind::ScriptList | Kind::Action(_) | Kind::About | Kind::AboutLinks | Kind::OtherProjects => {}
            }
        }
        let n = items().len();
        self.paint_footer_buttons(&lay.buttons, BUTTONS, Some(1), |b| self.hover == Hit::WelcomeButton(b) || w.focus == n + b);
    }
}
