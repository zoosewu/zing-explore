//! 說明的 ⓘ：標題右側的小圖示，游標停在上面（或鍵盤焦點停在那一列）時以提示（tooltip.rs）顯示說明。
//! 設定頁、歡迎畫面、主題編輯器、批次重新命名共用；說明不畫在標題下方。
//! 每個地方提供自己的命中（`Hit::Info`）與說明（`App::info_tip`）；畫法與位置一律經這裡。

use crate::app::App;
use crate::gfx::{Font, Rect, glyph};
use crate::view::Hit;

/// ⓘ 屬於哪裡
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfoAt {
    /// 設定頁的第 k 列（`SettingsPage::rows`）
    Settings(usize),
    /// 主題編輯器的第 k 列
    Theme(usize),
    /// 歡迎畫面的標題、第 k 個項目
    WelcomeTitle,
    Welcome(usize),
    /// 批次重新命名的「取代為」
    Batch,
}

/// ⓘ 的大小（DIP）
const SIZE: f32 = 18.0;

impl App {
    /// 標題 `title`（從 `l` 開始、字型 `font`）右側 ⓘ 的位置，垂直置中於 `row`；最右到 `max_r`
    pub fn info_rect(&self, title: &str, font: Font, l: f32, max_r: f32, row: Rect) -> Rect {
        let x = (l + self.gfx.measure(title, font) + 4.0).min(max_r - SIZE);
        let mid = (row.t + row.b) / 2.0;
        Rect::new(x, mid - SIZE / 2.0, x + SIZE, mid + SIZE / 2.0)
    }

    /// 畫 ⓘ（游標停在上面時用一般文字色）
    pub fn paint_info(&self, r: Rect, at: InfoAt) {
        let c = &self.theme.color;
        let hot = self.hover == Hit::Info(at);
        self.gfx.text(glyph::INFO, Font::GlyphSmall, r, if hot { c.text } else { c.text_secondary });
    }

    /// ⓘ 的說明與位置（提示用）
    pub fn info_tip(&self, at: InfoAt) -> Option<(String, Rect)> {
        match at {
            InfoAt::Settings(k) => self.settings_info(k),
            InfoAt::Theme(k) => self.theme_info(k),
            InfoAt::WelcomeTitle => self.welcome_title_info(),
            InfoAt::Welcome(k) => self.welcome_info(k),
            InfoAt::Batch => self.batch_info(),
        }
    }

    /// 鍵盤焦點移到 `hit`：那一列有說明就立即顯示，沒有就收起鍵盤帶出的說明
    pub fn sync_focus_info(&mut self, hit: Option<&Hit>) {
        let at = match hit {
            Some(&Hit::SettingsRow(k)) => Some(InfoAt::Settings(k)),
            Some(&Hit::ThemeRow(k) | &Hit::ThemeText(k) | &Hit::ThemeCell(k, _) | &Hit::ThemeStep(k, _)) => Some(InfoAt::Theme(k)),
            Some(&Hit::WelcomeRow(k)) => Some(InfoAt::Welcome(k)),
            _ => None,
        };
        match at.filter(|&a| self.info_tip(a).is_some()) {
            Some(a) => self.show_tip_now(&Hit::Info(a)),
            None if self.tip.as_ref().is_some_and(|t| matches!(t.hit, Hit::Info(_))) => self.hide_tip(),
            None => {}
        }
    }
}
