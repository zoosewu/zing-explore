//! 版面配置、繪製與點擊判定。
//!
//! 每次繪製與滑鼠事件都重新計算版面（成本很低），只繪製可見的列；
//! 檔名直接從字串池以 UTF-16 交給 DirectWrite，不做轉換。

use zing_core::config::TreeSide;
use zing_core::format;
use crate::cut::CutMarks;
use zing_core::path;
use zing_core::sort::SortKey;
use zing_core::folderview::ViewMode;
use zing_core::grid::Grid;
use zing_core::theme::{AddressStyle, Skin};

use crate::app::{App, Focus};
use crate::gfx::{Font, Rect, glyph};
use crate::icons::IconKey;
use crate::model::NodeKind;

pub const SCROLLBAR_W: f32 = 10.0;
/// 釘選的分頁只有圖示
const PINNED_TAB_W: f32 = 40.0;
/// 置頂的項目右端圖釘的寬度
const PIN_W: f32 = 20.0;
/// 清單每一列左右不屬於項目的空白（點了取消選取、按右鍵是資料夾本身的選單）：選取與游標停住的底色只畫在中間，
/// 項目填滿清單時也有地方可以點
pub const ROW_GUTTER_L: f32 = 8.0;
pub const ROW_GUTTER_R: f32 = 24.0;
/// 預覽窗格最多顯示的屬性列數
const PREVIEW_PROPS: usize = 12;
pub const NAV_BTN: f32 = 32.0;
const SPLITTER_W: f32 = 5.0;
const COL_MIN: f32 = 48.0;

pub const COLUMN_TITLES: [&str; 5] = [tr_key!("名稱"), tr_key!("修改日期"), tr_key!("類型"), tr_key!("大小"), tr_key!("佔比")];
/// 佔比欄依大小排序
pub const COLUMN_KEYS: [SortKey; 5] = [SortKey::Name, SortKey::Modified, SortKey::Type, SortKey::Size, SortKey::Size];
/// 用量長條（佔比欄、「此電腦」的磁碟機）：底是淡色的軌道 `track`，長度是比例 `ratio`（0–1）
pub fn paint_meter(g: &crate::gfx::Gfx, r: Rect, ratio: f64, fill: zing_core::theme::Color, track: zing_core::theme::Color) {
    let radius = r.h() / 2.0;
    g.fill_round(r, radius, track);
    let w = (r.w() * ratio as f32).clamp(0.0, r.w());
    if w > 0.0 {
        g.fill_round(Rect::new(r.l, r.t, r.l + w.max(2.0), r.b), radius, fill);
    }
}

/// 佔比欄右側百分比文字的寬度（左邊是長條）
const SHARE_TEXT_W: f32 = 64.0;

#[derive(Clone, Debug, Default)]
pub struct PaneLayout {
    pub area: Rect,
    pub strip: Rect,
    /// 每個分頁的位置；收合的群組裡看不到的分頁寬度是 0（索引與 `Pane::tabs` 相同）
    pub tabs: Vec<Rect>,
    pub tab_close: Vec<Rect>,
    /// 群組的標籤：（群組編號, 位置），在群組的第一個分頁前面
    pub labels: Vec<(u32, Rect)>,
    pub tab_new: Rect,
    /// 顯示網路位置上次看到的內容時，分頁列下方的一列（整列, 「重試」；offline.rs）
    pub offline: Option<(Rect, Rect)>,
    pub header: Rect,
    /// 各欄的左右邊界：名稱、修改日期、類型、大小、佔比（關閉或收起的欄寬度是 0）
    pub cols: [(f32, f32); 5],
    pub list: Rect,
    pub scrollbar: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub toolbar: Rect,
    pub status: Rect,
    pub nav: [Rect; 4],
    /// 工具列最右側的設定按鈕（固定，不受設定檔的按鈕影響）
    pub settings_btn: Rect,
    pub address: Rect,
    /// 網址列右側的「⌄」：最近去過的資料夾（recent.rs）
    pub recent: Rect,
    pub crumbs: Vec<(Rect, String)>,
    /// 每一層後面的「›」（完整路徑樣式是分隔的「\」）：點了列出那一層的子資料夾（範圍, 那一層的路徑）
    pub crumb_menus: Vec<(Rect, String)>,
    pub crumb_overflow: bool,
    pub filter_chip: Option<Rect>,
    /// 篩選標籤可用位置的右緣（寬度 0；還沒有篩選時也有），輸入法組字視窗以此對齊
    pub filter_slot: Rect,
    pub buttons: Vec<Rect>,
    pub tree: Option<Rect>,
    pub tree_splitter: Option<Rect>,
    /// 右側面板（窗格區域最右側；主題編輯、自訂命令列、快速鍵）；設定是視窗中央的對話框（`side_dialog`）
    pub side_panel: Option<Rect>,
    pub side_dialog: bool,
    /// 命令列（工具列下方）
    pub cmdbar: Option<crate::cmdbar::BarLayout>,
    /// 預覽窗格（窗格區域右側）
    pub preview: Option<Rect>,
    pub preview_splitter: Option<Rect>,
    /// 內建終端機（窗格下方、整個視窗寬）與它上緣的分隔線
    pub terminal: Option<Rect>,
    pub terminal_splitter: Option<Rect>,
    pub panes: Vec<PaneLayout>,
    /// 檔案作業面板（狀態列上方）
    pub jobs: Option<Rect>,
    /// 狀態列上的檔案作業進度（面板收起時）
    pub jobs_indicator: Option<Rect>,
    /// 新版本的橫幅（命令列下方，update.rs）
    pub banner: Option<BannerLayout>,
}

/// 新版本的橫幅：整條、每個目標（按鈕，最後可能是 ✕；依 `Banner::actions` 的順序）、下載進度
#[derive(Clone, Debug, Default)]
pub struct BannerLayout {
    pub bar: Rect,
    pub targets: Vec<Rect>,
    pub progress: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    None,
    /// 歡迎畫面（welcome.rs）：第 k 個項目、底部按鈕、卡片的其他位置與背景
    WelcomeRow(usize),
    WelcomeButton(usize),
    WelcomePanel,
    Nav(usize),
    Crumb(String),
    /// 網址列某一層後面的「›」：列出那一層的子資料夾
    CrumbMenu(String),
    /// 網址列右側的「⌄」
    RecentFolders,
    Address,
    FilterChip,
    Button(usize),
    TreeRow(usize),
    TreeArrow(usize),
    TreeEmpty,
    TreeSplitter,
    /// 批次重新命名面板：選項、輸入框、執行、取消、面板內其他位置
    BatchChip(usize),
    BatchField(usize),
    BatchRun,
    BatchCancel,
    Batch,
    Preview,
    PreviewSplitter,
    /// 內建終端機與它上緣的分隔線
    Terminal,
    TerminalSplitter,
    /// 主題編輯面板（索引是 `ThemeEditor::rows` 的列）：整列、色碼或樣式文字、色票（列, 第幾個）、還原、
    /// 數字的 −／＋、滑桿、刪除檔案顏色、底部按鈕、進階連結、面板其他位置
    ThemeRow(usize),
    ThemeText(usize),
    ThemeCell(usize, usize),
    ThemeReset(usize),
    ThemeStep(usize, bool),
    ThemeSlider(usize),
    ThemeDelete(usize),
    ThemeButton(usize),
    ThemeLink(usize),
    ThemePanel,
    /// 設定對話框：列（`SettingsPage::rows` 的索引）、分頁、「關閉」、對話框其他位置；對話框外（點了關閉）
    SettingsRow(usize),
    /// 說明的 ⓘ（info.rs）：游標停住時顯示說明，點了不做事
    Info(crate::info::InfoAt),
    /// 一列中的第幾個按鈕或連結（「關於」頁：檢查更新、更新的狀態、連結）
    SettingsPart(usize, usize),
    SettingsTab(usize),
    SettingsOutside,
    /// 確認對話框（confirm.rs）：按鈕（0 確認、1 取消）、卡片其他位置、卡片外（點了取消）
    ConfirmButton(usize),
    ConfirmPanel,
    ConfirmOutside,
    /// 工具列的設定按鈕
    SettingsGear,
    /// 命令列：第幾個顯示中的按鈕（`BarLayout::buttons` 的索引）、命令列的空白處
    CmdButton(usize),
    CmdBar,
    /// 下拉選單：（第幾層, 第幾項）、選單內的其他位置
    MenuItem(usize, usize),
    Menu,
    /// 自訂命令列面板（cmdbaredit.rs）：列、列中的按鈕（列, 第幾個）、底部按鈕、面板其他位置
    BarEditRow(usize),
    BarEditPart(usize, usize),
    BarEditButton(usize),
    BarEditPanel,
    /// 自訂命令列的搜尋框（true：清除鈕）
    BarEditSearch(bool),
    /// 快速鍵編輯面板（keyspanel.rs）：列、列中的按鍵或按鈕（列, 第幾個）、底部按鈕、面板其他位置
    KeysRow(usize),
    KeysPart(usize, usize),
    KeysButton(usize),
    KeysPanel,
    /// 比對資料夾（compare.rs）：選項列的部分、底部按鈕、面板空白處
    ComparePart(usize),
    CompareButton(usize),
    ComparePanel,
    SettingsButton(usize),
    SettingsPanel,
    Tab(usize, usize),
    /// 分頁群組的標籤：（窗格, 群組編號）
    GroupLabel(usize, u32),
    TabClose(usize, usize),
    TabNew(usize),
    TabStrip(usize),
    Header(usize, usize),
    HeaderEdge(usize, usize),
    Row(usize, usize),
    ListEmpty(usize),
    Scrollbar(usize),
    /// 命令面板的第幾個符合項目
    PaletteRow(usize),
    /// 命令面板內其他位置
    Palette,
    JobPause(crate::jobs::JobId),
    JobCancel(crate::jobs::JobId),
    JobsClear,
    JobsClose,
    /// 檔案作業面板內其他位置
    JobsPanel,
    /// 狀態列上的檔案作業進度
    JobsIndicator,
    /// 新版本的橫幅：第幾個目標（按鈕，最後可能是 ✕）、橫幅的其他位置
    Banner(usize),
    BannerBar,
    /// 顯示網路位置上次看到的內容時的「重試」（offline.rs）
    OfflineRetry(usize),
}

/// `App::frame` 怎麼畫
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FrameMode {
    /// WM_PAINT：交換鏈還不能收新的一幀（上一幀還沒顯示）就延後，訊息迴圈等它好了再重畫，UI 執行緒不等垂直同步
    Defer,
    /// 現在就畫好整個視窗（改變大小、切換到硬體 GPU、開選單或輸入框前）：最多等一個更新週期
    Now,
}

impl App {
    pub fn row_h(&self) -> f32 {
        self.theme.metrics.row_height
    }

    /// 縮圖檢視時的格狀版面；清單檢視為 None
    pub fn grid(&self, p: usize, list: Rect) -> Option<Grid> {
        let t = self.panes.get(p)?.tab();
        // 「此電腦」：格子放得下磁碟機的容量（drives.rs）
        let text_w = || if t.path.is_empty() { self.drive_space_width() } else { 0.0 };
        (t.mode == ViewMode::Thumbnails).then(|| Grid::new(list.w() - SCROLLBAR_W, t.thumb as f32, self.caption_line_h(), text_w()))
    }

    /// 縮圖下方一行檔名的高度
    pub fn caption_line_h(&self) -> f32 {
        (self.theme.font.size * 1.4).ceil()
    }

    /// 第 `i` 項在視窗中的範圍（清單為整列、縮圖為整格；依上次的版面）
    pub fn item_rect(&self, p: usize, i: usize) -> Option<Rect> {
        let pl = self.layout.panes.get(p)?;
        let scroll = self.panes[p].tab().scroll;
        Some(match self.grid(p, pl.list) {
            Some(g) => {
                let c = g.cell(i);
                let (l, t) = (pl.list.l + c.x, pl.list.t + c.y - scroll);
                Rect::new(l, t, l + c.w, t + c.h)
            }
            None => {
                let y = pl.list.t + i as f32 * self.row_h() - scroll;
                Rect::new(pl.list.l + ROW_GUTTER_L, y, pl.list.r - SCROLLBAR_W - ROW_GUTTER_R, y + self.row_h())
            }
        })
    }

    pub fn compute_layout(&self) -> Layout {
        let (w, h) = self.gfx.size();
        let m = &self.theme.metrics;
        let mut lay = Layout {
            toolbar: Rect::new(0.0, 0.0, w, m.toolbar_height),
            status: Rect::new(0.0, h - m.status_height, w, h),
            ..Default::default()
        };

        // 工具列：導覽按鈕、網址列（麵包屑）、篩選標籤、自訂按鈕
        let tb = lay.toolbar;
        let cy = (tb.t + tb.b) / 2.0;
        // 工具列內元件的半高：隨主題的工具列高度縮放（緊湊風格較矮）
        let hh = ((m.toolbar_height - 6.0) / 2.0).clamp(10.0, 16.0);
        let mut x = 6.0;
        for i in 0..4 {
            lay.nav[i] = Rect::new(x, cy - hh, x + NAV_BTN, cy + hh);
            x += NAV_BTN + 2.0;
        }
        let mut right = w - 6.0;
        lay.settings_btn = Rect::new(right - NAV_BTN, cy - hh, right, cy + hh);
        right -= NAV_BTN + 4.0;
        let tab = self.tab();
        lay.filter_slot = Rect::new(right, cy - hh + 2.0, right, cy + hh - 2.0);
        if !tab.filter.is_empty() {
            // 左側圖示 26 + 右側關閉鈕 22 + 間距（與 ime_anchor 相同）
            let cw = (self.gfx.measure(&tr!("篩選：{filter}", filter = tab.filter), Font::Small) + 54.0).min(280.0);
            lay.filter_chip = Some(Rect::new(right - cw, cy - hh + 2.0, right, cy + hh - 2.0));
            right -= cw + 6.0;
        }
        lay.address = Rect::new(x + 6.0, cy - hh + 1.0, right.max(x + 120.0), cy + hh - 1.0);
        lay.recent = Rect::new(lay.address.r - 26.0, lay.address.t + 2.0, lay.address.r - 2.0, lay.address.b - 2.0);
        match self.theme.chrome.address {
            AddressStyle::Breadcrumb => self.layout_crumbs(&mut lay),
            AddressStyle::Path => self.layout_path_crumbs(&mut lay),
        }

        // 檔案作業面板與狀態列上的進度
        let jobs_h = self.jobs_panel_height();
        if jobs_h > 0.0 {
            lay.jobs = Some(Rect::new(0.0, lay.status.t - jobs_h, w, lay.status.t));
        }
        if let Some(text) = self.jobs_indicator_text() {
            let tw = self.gfx.measure(&text, Font::Small) + 16.0;
            lay.jobs_indicator = Some(Rect::new(w - 8.0 - tw, lay.status.t, w - 4.0, lay.status.b));
        }

        // 主體：樹狀列 + 窗格
        // 命令列（工具列下方）
        let bar_h = self.cmdbar_height();
        if bar_h > 0.0 {
            lay.cmdbar = Some(self.layout_cmdbar(Rect::new(0.0, tb.b, w, tb.b + bar_h)));
        }
        // 新版本的橫幅（命令列下方）
        let banner_top = tb.b + bar_h;
        let banner_h = match self.update_banner() {
            Some(b) => {
                let bl = self.layout_banner(Rect::new(0.0, banner_top, w, banner_top + self.banner_height()), &b);
                let h = bl.bar.h();
                lay.banner = Some(bl);
                h
            }
            None => 0.0,
        };
        let mut body_b = lay.status.t - jobs_h;
        if let Some(th) = self.terminal_height(body_b - tb.b - bar_h - banner_h - 120.0) {
            let top = body_b - th;
            lay.terminal = Some(Rect::new(0.0, top, w, body_b));
            lay.terminal_splitter = Some(Rect::new(0.0, top - SPLITTER_W / 2.0, w, top + SPLITTER_W / 2.0));
            body_b = top - 1.0;
        }
        let body = Rect::new(0.0, banner_top + banner_h, w, body_b);
        let mut panes_area = body;
        let tree_visible = self.tree_visible && self.tree_side != TreeSide::Hidden;
        if tree_visible {
            let tw = self.tree_width.clamp(120.0, (w * 0.6).max(120.0));
            if self.tree_side == TreeSide::Right {
                lay.tree = Some(Rect::new(w - tw, body.t, w, body.b));
                lay.tree_splitter = Some(Rect::new(w - tw - SPLITTER_W / 2.0, body.t, w - tw + SPLITTER_W / 2.0, body.b));
                panes_area.r = w - tw - 1.0;
            } else {
                lay.tree = Some(Rect::new(0.0, body.t, tw, body.b));
                lay.tree_splitter = Some(Rect::new(tw - SPLITTER_W / 2.0, body.t, tw + SPLITTER_W / 2.0, body.b));
                panes_area.l = tw + 1.0;
            }
        }
        if let Some(w) = self.side_width(panes_area.w()) {
            let l = panes_area.r - w;
            lay.side_panel = Some(Rect::new(l, body.t, panes_area.r, body.b));
            panes_area.r = l - 1.0;
        } else if self.side_is_dialog() {
            lay.side_panel = Some(self.side_dialog_rect(w, h));
            lay.side_dialog = true;
        }
        if self.preview.visible {
            let pv = self.preview.width.clamp(200.0, (panes_area.w() * 0.6).max(200.0));
            let l = panes_area.r - pv;
            lay.preview = Some(Rect::new(l, body.t, panes_area.r, body.b));
            lay.preview_splitter = Some(Rect::new(l - SPLITTER_W / 2.0, body.t, l + SPLITTER_W / 2.0, body.b));
            panes_area.r = l - 1.0;
        }
        let n = self.panes.len().max(1) as f32;
        let pw = (panes_area.w() - (n - 1.0)) / n;
        for (i, pane) in self.panes.iter().enumerate() {
            let l = panes_area.l + i as f32 * (pw + 1.0);
            let area = Rect::new(l, panes_area.t, l + pw, panes_area.b);
            lay.panes.push(self.layout_pane(area, pane));
        }
        lay
    }

    fn layout_crumbs(&self, lay: &mut Layout) {
        let segs = path::segments(&self.tab().path);
        let inner_l = lay.address.l + 6.0;
        let inner_r = lay.recent.l - 2.0;
        let sep = 16.0;
        let widths: Vec<f32> = segs.iter().map(|(n, _)| self.gfx.measure(n, Font::Text) + 12.0).collect();
        // 放不下時從前面開始省略，至少保留最後一段
        let mut first = 0;
        let total = |from: usize| widths[from..].iter().sum::<f32>() + sep * (widths.len() - from) as f32;
        while first + 1 < segs.len() && total(first) > inner_r - inner_l - 24.0 {
            first += 1;
        }
        lay.crumb_overflow = first > 0;
        let mut x = inner_l + if first > 0 { 24.0 } else { 0.0 };
        for (k, (_, full)) in segs.iter().enumerate().skip(first) {
            let r = Rect::new(x, lay.address.t + 3.0, (x + widths[k]).min(inner_r), lay.address.b - 3.0);
            lay.crumbs.push((r, full.clone()));
            if r.r + sep <= inner_r {
                lay.crumb_menus.push((Rect::new(r.r, r.t, r.r + sep, r.b), full.clone()));
            }
            x += widths[k] + sep;
        }
    }

    /// 完整路徑樣式：路徑中每一層（目前的資料夾除外）是可以點的範圍，與檔案總管的網址列相同點了就到那一層；
    /// 每一層後面分隔的「\」點了列出那一層的子資料夾（檔案總管的「›」）；目前的資料夾與右側空白處點了進入編輯
    fn layout_path_crumbs(&self, lay: &mut Layout) {
        let path = &self.tab().path;
        let (inner_l, inner_r) = (lay.address.l + 8.0, lay.recent.l - 4.0);
        let (t, b) = (lay.address.t + 3.0, lay.address.b - 3.0);
        let x = |i: usize| (inner_l + self.gfx.measure(&path[..i], Font::Mono)).min(inner_r);
        let segs = path::segments(path);
        let mut start = 0;
        for (k, (_, full)) in segs.iter().enumerate().skip(1) {
            if !path.starts_with(full.as_str()) {
                break;
            }
            // 這一層的文字到 end 為止，後面是分隔的「\」（磁碟根目錄本身就以「\」結尾）
            let end = full.trim_end_matches('\\').len();
            let (l, r) = (x(start), x(end));
            if l >= inner_r {
                break;
            }
            if k + 1 < segs.len() {
                lay.crumbs.push((Rect::new(l - 2.0, t, r, b), full.clone()));
            }
            if end < path.len() && r < inner_r {
                // 「\」很窄，點擊範圍左右各放寬一點
                lay.crumb_menus.push((Rect::new(r, t, x(end + 1) + 2.0, b), full.clone()));
            }
            start = end + 1;
        }
    }

    fn layout_pane(&self, area: Rect, pane: &crate::model::Pane) -> PaneLayout {
        let m = &self.theme.metrics;
        let strip = Rect::new(area.l, area.t, area.r, area.t + m.tab_height);
        let mut pl = PaneLayout { area, strip, ..Default::default() };
        // 群組：第一個分頁前面放標籤，收合的群組裡看不到的分頁寬度是 0
        let groups = pane.tab_groups();
        let hidden = zing_core::tabgroup::hidden(&groups, &pane.groups, pane.active);
        let label_w = |id: u32| {
            let g = pane.groups.iter().find(|g| g.id == id);
            let name = g.map_or("", |g| g.name.as_str());
            if name.is_empty() { 18.0 } else { (self.gfx.measure(name, Font::Small) + 18.0).min(160.0) }
        };
        let labels_w: f32 = pane.groups.iter().map(|g| label_w(g.id) + 4.0).sum();
        let avail = strip.w() - 36.0 - labels_w;
        let mut widths: Vec<f32> = pane
            .tabs
            .iter()
            .zip(&hidden)
            .map(|(t, &h)| match (h, t.look.pinned) {
                (true, _) => 0.0,
                (false, true) => PINNED_TAB_W,
                (false, false) => (self.gfx.measure(&t.title(), Font::Text) + 52.0).clamp(90.0, 220.0),
            })
            .collect();
        // 放不下時縮小一般的分頁（釘選的本來就只有圖示）
        let pinned_w: f32 = pane.tabs.iter().filter(|t| t.look.pinned).map(|_| PINNED_TAB_W).sum();
        let sum: f32 = widths.iter().sum::<f32>() - pinned_w;
        if sum > avail - pinned_w && sum > 0.0 {
            let k = ((avail - pinned_w) / sum).max(0.0);
            widths.iter_mut().zip(&pane.tabs).filter(|(w, t)| **w > 0.0 && !t.look.pinned).for_each(|(w, _)| *w = (*w * k).max(48.0));
        }
        let mut x = strip.l + 4.0;
        for (t, w) in widths.into_iter().enumerate() {
            if let Some(id) = groups[t].filter(|id| t == 0 || groups[t - 1] != Some(*id)) {
                let lw = label_w(id);
                pl.labels.push((id, Rect::new(x, strip.t + 7.0, x + lw, strip.b - 4.0)));
                x += lw + 4.0;
            }
            let r = Rect::new(x, strip.t + 4.0, x + w, strip.b);
            // 釘選的分頁沒有關閉按鈕（寬度 0 的範圍點不到）
            let closable = w > 0.0 && !pane.tabs[t].look.pinned;
            pl.tab_close.push(if closable { Rect::new(r.r - 26.0, r.t + 5.0, r.r - 6.0, r.b - 5.0) } else { Rect::new(r.r, r.t, r.r, r.t) });
            pl.tabs.push(r);
            if w > 0.0 {
                x += w + 2.0;
            }
        }
        pl.tab_new = Rect::new(x + 2.0, strip.t + 6.0, x + 30.0, strip.b - 2.0);

        let rh = self.row_h();
        // 縮圖檢視沒有欄位標題（依 Ctrl+1–4 排序）
        let header_h = if pane.tab().mode == ViewMode::Thumbnails { 0.0 } else { rh };
        let mut top = strip.b;
        if pane.tab().offline.is_some() {
            let bar = Rect::new(area.l, top, area.r, top + self.banner_height());
            pl.offline = Some((bar, self.offline_retry_rect(bar, pane.tab())));
            top = bar.b;
        }
        pl.header = Rect::new(area.l, top, area.r, top + header_h);
        pl.list = Rect::new(area.l, pl.header.b, area.r, area.b);
        pl.scrollbar = Rect::new(area.r - SCROLLBAR_W, pl.list.t, area.r, pl.list.b);
        let (content_l, content_r) = (area.l + ROW_GUTTER_L, area.r - SCROLLBAR_W - ROW_GUTTER_R);
        let mut widths = self.cols;
        if !self.config.list.share_column {
            widths[3] = 0.0;
        }
        let [cm, ct, cs, cp] = fit_columns(content_r - content_l, widths);
        let share_l = content_r - cp;
        let size_l = share_l - cs;
        let type_l = size_l - ct;
        let name_r = type_l - cm;
        pl.cols = [(content_l, name_r), (name_r, type_l), (type_l, size_l), (size_l, share_l), (share_l, content_r)];
        pl
    }

    /// 捲到底時最後一項下方留兩列高的空白：項目填滿清單時仍有空白處可以點（取消選取、資料夾本身的右鍵選單）
    pub fn max_scroll(&self, pane: usize, list_h: f32) -> f32 {
        let t = self.panes[pane].tab();
        let pad = self.row_h() * 2.0;
        if let Some(g) = self.layout.panes.get(pane).and_then(|pl| self.grid(pane, pl.list)) {
            return (g.content_h(t.view.len()) + pad - list_h).max(0.0);
        }
        (t.view.len() as f32 * self.row_h() + pad - list_h).max(0.0)
    }

    pub fn tree_max_scroll(&self, tree_h: f32) -> f32 {
        (self.tree.nodes.len() as f32 * self.row_h() + 8.0 - tree_h).max(0.0)
    }

    // ------------------------------------------------------------ 點擊判定

    pub fn hit_test(&self, lay: &Layout, x: f32, y: f32) -> Hit {
        if self.menu.is_some() {
            return self.menu_hit(x, y).unwrap_or(Hit::None);
        }
        if let Some(h) = self.confirm_hit(x, y) {
            return h;
        }
        if let Some(h) = self.welcome_hit(x, y) {
            return h;
        }
        // 設定對話框：對話框外的元件點不到
        if let Some(sp) = lay.side_panel.filter(|_| lay.side_dialog) {
            return if sp.contains(x, y) { self.side_hit(sp, x, y) } else { Hit::SettingsOutside };
        }
        if let Some(h) = self.batch_hit(x, y) {
            return h;
        }
        if let Some(h) = self.palette_hit(x, y) {
            return h;
        }
        if let Some(h) = self.jobs_hit(lay, x, y) {
            return h;
        }
        if let Some(b) = lay.banner.as_ref().filter(|b| b.bar.contains(x, y)) {
            return b.targets.iter().position(|r| r.contains(x, y)).map_or(Hit::BannerBar, Hit::Banner);
        }
        if lay.toolbar.contains(x, y) {
            if let Some(i) = lay.nav.iter().position(|r| r.contains(x, y)) {
                return Hit::Nav(i);
            }
            if let Some(i) = lay.buttons.iter().position(|r| r.contains(x, y)) {
                return Hit::Button(i);
            }
            if lay.settings_btn.contains(x, y) {
                return Hit::SettingsGear;
            }
            if lay.filter_chip.is_some_and(|r| r.contains(x, y)) {
                return Hit::FilterChip;
            }
            if lay.recent.contains(x, y) {
                return Hit::RecentFolders;
            }
            if let Some((_, p)) = lay.crumb_menus.iter().find(|(r, _)| r.contains(x, y)) {
                return Hit::CrumbMenu(p.clone());
            }
            if let Some((_, p)) = lay.crumbs.iter().find(|(r, _)| r.contains(x, y)) {
                return Hit::Crumb(p.clone());
            }
            if lay.address.contains(x, y) {
                return Hit::Address;
            }
            return Hit::None;
        }
        if lay.tree_splitter.is_some_and(|r| r.contains(x, y)) {
            return Hit::TreeSplitter;
        }
        if let Some(sp) = lay.side_panel.filter(|r| r.contains(x, y)) {
            return self.side_hit(sp, x, y);
        }
        if let Some(bl) = lay.cmdbar.as_ref().filter(|b| b.bar.contains(x, y)) {
            return bl
                .buttons
                .iter()
                .position(|(i, r, _)| r.contains(x, y) && self.config.cmdbar.get(*i).is_some_and(|it| !it.is_separator()))
                .map_or(Hit::CmdBar, Hit::CmdButton);
        }
        if lay.terminal_splitter.is_some_and(|r| r.contains(x, y)) {
            return Hit::TerminalSplitter;
        }
        if lay.terminal.is_some_and(|r| r.contains(x, y)) {
            return Hit::Terminal;
        }
        if lay.preview_splitter.is_some_and(|r| r.contains(x, y)) {
            return Hit::PreviewSplitter;
        }
        if lay.preview.is_some_and(|r| r.contains(x, y)) {
            return Hit::Preview;
        }
        if let Some(tr) = lay.tree.filter(|r| r.contains(x, y)) {
            let rh = self.row_h();
            let i = ((y - tr.t - 4.0 + self.tree.scroll) / rh).floor();
            if i >= 0.0 && (i as usize) < self.tree.nodes.len() {
                let i = i as usize;
                let n = &self.tree.nodes[i];
                let arrow_l = tr.l + 6.0 + n.depth as f32 * 14.0;
                if x >= arrow_l && x < arrow_l + 18.0 {
                    return Hit::TreeArrow(i);
                }
                return Hit::TreeRow(i);
            }
            return Hit::TreeEmpty;
        }
        for (p, pl) in lay.panes.iter().enumerate() {
            if !pl.area.contains(x, y) {
                continue;
            }
            if pl.strip.contains(x, y) {
                if let Some(&(id, _)) = pl.labels.iter().find(|(_, r)| r.contains(x, y)) {
                    return Hit::GroupLabel(p, id);
                }
                for (t, r) in pl.tabs.iter().enumerate() {
                    if r.w() > 0.0 && r.contains(x, y) {
                        if pl.tab_close[t].contains(x, y) && self.panes[p].tabs.len() > 1 {
                            return Hit::TabClose(p, t);
                        }
                        return Hit::Tab(p, t);
                    }
                }
                if pl.tab_new.contains(x, y) {
                    return Hit::TabNew(p);
                }
                return Hit::TabStrip(p);
            }
            if let Some((bar, retry)) = pl.offline
                && bar.contains(x, y)
            {
                return if retry.contains(x, y) { Hit::OfflineRetry(p) } else { Hit::None };
            }
            if pl.header.contains(x, y) {
                for c in 0..5 {
                    let (l, r) = pl.cols[c];
                    // 欄的右緣拖曳改變下一欄的寬度（下一欄看不到時沒有）
                    if c < 4 && pl.cols[c + 1].1 > pl.cols[c + 1].0 && (x - r).abs() <= 4.0 {
                        return Hit::HeaderEdge(p, c);
                    }
                    if x >= l && x < r {
                        return Hit::Header(p, c);
                    }
                }
                return Hit::None;
            }
            if pl.scrollbar.contains(x, y) && self.max_scroll(p, pl.list.h()) > 0.0 {
                return Hit::Scrollbar(p);
            }
            if pl.list.contains(x, y) {
                let t = self.panes[p].tab();
                if let Some(g) = self.grid(p, pl.list) {
                    return match g.index_at(x - pl.list.l, y - pl.list.t + t.scroll, t.view.len()) {
                        Some(i) => Hit::Row(p, i),
                        None => Hit::ListEmpty(p),
                    };
                }
                let i = ((y - pl.list.t + t.scroll) / self.row_h()).floor();
                let in_row = x >= pl.cols[0].0 && x < pl.cols[4].1;
                if in_row && i >= 0.0 && (i as usize) < t.view.len() {
                    return Hit::Row(p, i as usize);
                }
                return Hit::ListEmpty(p);
            }
        }
        Hit::None
    }

    // ------------------------------------------------------------ 繪製

    /// 重新命名框的外框（輸入框本身是子視窗，畫在框線裡）
    fn paint_rename_frame(&self) {
        let Some(f) = self.edit.as_ref().and_then(|e| e.frame) else { return };
        let (c, g) = (&self.theme.color, &self.gfx);
        g.fill_round(f, self.theme.metrics.radius, c.background);
        g.stroke_round(f, self.theme.metrics.radius, c.accent, 1.0);
    }

    /// 畫一幀；一律經這裡，前後的工作才不會漏：樹狀列預先載入、預覽的目標與處理常式視窗、效能量測
    pub fn frame(&mut self, mode: FrameMode) {
        if mode == FrameMode::Defer && !self.gfx.ready_or_defer() {
            return;
        }
        self.schedule_tree_probes();
        self.sync_shown_tabs();
        self.update_preview_target();
        self.render();
        self.load_backdrops();
        self.sync_preview_host();
        // 會改變工作階段的操作（分頁、資料夾、版面）都會重繪
        self.session_maybe_changed();
        if mode == FrameMode::Now {
            // 已畫好整個視窗：等待中的 WM_PAINT 不必再處理（啟動時 WM_SIZE 的這一幀就是第一幀）
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(self.hwnd), None);
            }
        }
        crate::perf::after_paint(self);
    }

    /// 只繪製（效能測試量的就是這一段）；平常經 `frame`
    pub fn render(&mut self) {
        let lay = self.compute_layout();
        if let Some(sp) = lay.side_panel {
            self.sync_project_rows(sp);
        }
        if let Some(r) = lay.terminal {
            self.sync_terminal_size(r);
        }
        let c = self.theme.color.clone();
        if self.icons.take_evicted() {
            self.gfx.clear_icons();
        }
        if !self.gfx.begin(c.background) {
            return;
        }
        crate::perf::mark("begin_draw");
        // 背景圖片（backdrop.rs）：主題的圖片畫在整個視窗，各區域的底色改成半透明（`set_glass`）；沒有圖片時流程不變
        let glass = self.theme_backdrop_path().is_some_and(|p| {
            let (w, h) = self.gfx.size();
            self.draw_backdrop(&p, 0, Rect::new(0.0, 0.0, w, h))
        });
        if glass {
            self.set_glass(true, &c);
        }
        self.paint_toolbar(&lay);
        self.paint_cmdbar(&lay);
        self.paint_banner(&lay);
        if let Some(tr) = lay.tree {
            self.paint_tree(tr);
        }
        for p in 0..lay.panes.len() {
            // 資料夾背景蓋過主題的圖片，範圍是整個窗格、不跟著捲動
            let folder_img =
                self.panes[p].tab().background.as_ref().is_some_and(|(path, stamp)| self.draw_backdrop(path, *stamp, lay.panes[p].area));
            if folder_img {
                self.set_glass(true, &c);
            }
            self.paint_pane(p, &lay.panes[p]);
            if folder_img && !glass {
                self.set_glass(false, &c);
            }
            if p > 0 {
                let x = lay.panes[p].area.l - 1.0;
                self.gfx.vline(x, lay.panes[p].area.t, lay.panes[p].area.b, c.border);
            }
        }
        if let Some(tr) = lay.tree {
            let x = if self.tree_side == TreeSide::Right { tr.l - 1.0 } else { tr.r };
            self.gfx.vline(x, tr.t, tr.b, c.border);
        }
        if let Some(sp) = lay.side_panel.filter(|_| !lay.side_dialog) {
            // 面板維持不透明（設定值要看得清楚）
            self.set_glass(false, &c);
            self.paint_side(sp);
            self.set_glass(glass, &c);
        }
        if let Some(pr) = lay.preview {
            self.paint_preview(pr);
            self.gfx.vline(pr.l - 1.0, pr.t, pr.b, c.border);
        }
        // 縮圖：釋放快取丟掉的點陣圖；這一幀沒要求、還在排隊的工作取消
        let evicted = self.thumbs.take_evicted();
        if !evicted.is_empty() {
            self.gfx.drop_thumbs(&evicted);
        }
        self.thumbs.end_frame();
        if let Some(r) = lay.terminal {
            self.paint_terminal(r);
        }
        self.paint_status(&lay);
        // 以下是浮在上面的：輸入框的外框、作業佇列、命令面板、對話框、選單、提示，一律不透明
        self.set_glass(false, &c);
        self.paint_rename_frame();
        self.paint_jobs(&lay);
        self.paint_palette();
        self.paint_batch();
        self.paint_ask();
        if let Some(sp) = lay.side_panel.filter(|_| lay.side_dialog) {
            self.paint_dialog_frame(sp);
            self.paint_side(sp);
        }
        self.paint_welcome();
        self.paint_confirm();
        self.paint_menu();
        self.paint_tip();
        self.gfx.end();
        let gone = self.backdrops.end_frame();
        if !gone.is_empty() {
            self.gfx.drop_keyed(&gone);
        }
        self.layout = lay;
        self.update_title();
        self.report_shell_location();
    }

    fn paint_toolbar(&self, lay: &Layout) {
        let c = &self.theme.color;
        let g = &self.gfx;
        g.fill(lay.toolbar, c.surface);
        g.hline(0.0, lay.toolbar.r, lay.toolbar.b - 1.0, c.border);
        let tab = self.tab();
        let enabled = [!tab.back.is_empty(), !tab.forward.is_empty(), !tab.path.is_empty(), true];
        let icons = [glyph::BACK, glyph::FORWARD, glyph::UP, glyph::REFRESH];
        for i in 0..4 {
            if self.hover == Hit::Nav(i) && enabled[i] {
                g.fill_round(lay.nav[i], self.theme.metrics.radius, c.hover);
            }
            let col = if enabled[i] { c.text } else { c.text_secondary.with_alpha(110) };
            g.text(icons[i], Font::Glyph, lay.nav[i], col);
        }

        // 網址列
        g.fill_round(lay.address, self.theme.metrics.radius, c.background);
        g.stroke_round(lay.address, self.theme.metrics.radius, c.border, 1.0);
        if self.theme.chrome.address == AddressStyle::Path {
            // 完整路徑；點一下進入編輯（與麵包屑的空白處相同）
            let a = lay.address;
            let r = Rect::new(a.l + 8.0, a.t, lay.recent.l - 4.0, a.b);
            if let Some((h, _)) = lay.crumbs.iter().find(|(_, p)| self.hover == Hit::Crumb(p.clone())) {
                g.fill_round(*h, 3.0, c.hover);
            }
            if let Some((h, _)) = lay.crumb_menus.iter().find(|(_, p)| self.hover == Hit::CrumbMenu(p.clone())) {
                g.fill_round(*h, 3.0, c.hover);
            }
            if tab.path.is_empty() {
                // 「此電腦」用一般字型：等寬字型沒有中文字形，啟動的第一幀會多一次字型後備查詢（約 1 ms）
                g.text(tr!("此電腦"), Font::Text, r, c.text_secondary);
            } else {
                g.text(&tab.path, Font::Mono, r, c.text);
            }
        }
        if self.hover == Hit::RecentFolders {
            g.fill_round(lay.recent, 3.0, c.hover);
        }
        g.text(glyph::CHEVRON_DOWN_SMALL, Font::GlyphSmall, lay.recent, c.text_secondary);
        if lay.crumb_overflow {
            g.text("…", Font::Text, Rect::new(lay.address.l + 8.0, lay.address.t, lay.address.l + 28.0, lay.address.b), c.text_secondary);
        }
        let segs = path::segments(&tab.path);
        let first = segs.len() - lay.crumbs.len();
        let crumbs = if self.theme.chrome.address == AddressStyle::Breadcrumb { &lay.crumbs[..] } else { &[] };
        for (k, (r, p)) in crumbs.iter().enumerate() {
            if self.hover == Hit::Crumb(p.clone()) {
                g.fill_round(*r, 4.0, c.hover);
            }
            let name = &segs[first + k].0;
            let last = k + 1 == lay.crumbs.len();
            g.text(name, if last { Font::Bold } else { Font::Text }, Rect::new(r.l + 6.0, r.t, r.r, r.b), c.text);
        }
        for (r, p) in lay.crumb_menus.iter().filter(|_| self.theme.chrome.address == AddressStyle::Breadcrumb) {
            if self.hover == Hit::CrumbMenu(p.clone()) {
                g.fill_round(*r, 4.0, c.hover);
            }
            g.text(glyph::CHEVRON_RIGHT, Font::GlyphSmall, Rect::new(r.l + 2.0, r.t, r.r, r.b), c.text_secondary);
        }

        if let Some(chip) = lay.filter_chip {
            g.fill_round(chip, 14.0, c.accent.with_alpha(40));
            g.text(glyph::FILTER, Font::GlyphSmall, Rect::new(chip.l + 6.0, chip.t, chip.l + 24.0, chip.b), c.accent);
            g.text(&tr!("篩選：{filter}", filter = tab.filter), Font::Small, Rect::new(chip.l + 26.0, chip.t, chip.r - 22.0, chip.b), c.text);
            g.text(glyph::CLOSE, Font::GlyphSmall, Rect::new(chip.r - 22.0, chip.t, chip.r - 4.0, chip.b), c.text_secondary);
        }
        // 設定按鈕：設定頁開著時以強調色顯示
        if self.hover == Hit::SettingsGear {
            g.fill_round(lay.settings_btn, self.theme.metrics.radius, c.hover);
        }
        let gear = if self.settings_page().is_some() { c.accent } else { c.text };
        g.text(glyph::SETTINGS, Font::Glyph, lay.settings_btn, gear);
        for (i, r) in lay.buttons.iter().enumerate() {
            g.fill_round(*r, self.theme.metrics.radius, if self.hover == Hit::Button(i) { c.hover } else { c.surface });
            g.stroke_round(*r, self.theme.metrics.radius, c.border, 1.0);
            g.text(&zing_core::i18n::tr_str(&self.config.buttons[i].label), Font::Small, Rect::new(r.l + 10.0, r.t, r.r - 6.0, r.b), c.text);
        }
    }

    /// 輸入法組字視窗的位置（DIP）：篩選標籤中文字的結尾，還沒有篩選時為標籤將出現的位置。
    /// 回傳 (文字結尾的 x, 標籤的範圍)
    pub fn ime_anchor(&self) -> (f32, Rect) {
        let slot = self.layout.filter_slot;
        let tw = self.gfx.measure(&tr!("篩選：{filter}", filter = self.tab().filter), Font::Small);
        let cw = (tw + 54.0).min(280.0);
        let chip = Rect::new(slot.r - cw, slot.t, slot.r, slot.b);
        ((chip.l + 26.0 + tw).min(chip.r - 22.0), chip)
    }

    fn paint_tree(&self, tr: Rect) {
        let c = &self.theme.color;
        let g = &self.gfx;
        g.fill(tr, c.surface);
        g.push_clip(tr);
        let rh = self.row_h();
        let current = self.tree.find(&self.tab().path);
        let first = (self.tree.scroll / rh).floor().max(0.0) as usize;
        let count = (tr.h() / rh).ceil() as usize + 1;
        for i in first..(first + count).min(self.tree.nodes.len()) {
            let n = &self.tree.nodes[i];
            let y = tr.t + 4.0 + i as f32 * rh - self.tree.scroll;
            let row = Rect::new(tr.l + 4.0, y, tr.r - 4.0, y + rh);
            let is_current = current == Some(i) && n.kind != NodeKind::Favorite;
            let x = tr.l + 6.0 + n.depth as f32 * 14.0;
            if is_current {
                let sel = if self.theme.chrome.selection_after_icon { Rect::new(x + 40.0, row.t, row.r, row.b) } else { row };
                g.fill_round(sel, self.theme.metrics.radius, if self.focus == Focus::Tree { c.selection } else { c.selection_inactive });
                self.paint_skin(Skin::Selection, sel, self.theme.metrics.radius);
            } else if self.hover == Hit::TreeRow(i) || self.hover == Hit::TreeArrow(i) {
                g.fill_round(row, self.theme.metrics.radius, c.hover);
                self.paint_skin(Skin::Hover, row, self.theme.metrics.radius);
            }
            if self.focus == Focus::Tree && self.tree.focus == i {
                let ring = if is_current { c.ring_on_selection() } else { c.accent };
                g.stroke_round(row, self.theme.metrics.radius, ring, 1.0);
            }
            let header = matches!(n.kind, NodeKind::FavRoot | NodeKind::Pc);
            if n.arrow() {
                let arrow = if n.expanded { glyph::CHEVRON_DOWN_SMALL } else { glyph::CHEVRON_RIGHT_SMALL };
                g.text(arrow, Font::GlyphSmall, Rect::new(x, y, x + 18.0, y + rh), c.text_secondary);
            }
            let (icon, icol) = match n.kind {
                NodeKind::FavRoot => (glyph::STAR, c.accent),
                NodeKind::Pc => (glyph::PC, c.text_secondary),
                NodeKind::Drive => (glyph::DRIVE, c.text_secondary),
                _ => (glyph::FOLDER, c.folder),
            };
            let key = match n.kind {
                NodeKind::Drive => Some(IconKey::Path(n.path.clone())),
                NodeKind::Folder | NodeKind::Favorite => Some(IconKey::Folder),
                _ => None,
            };
            let icon_r = Rect::new(x + 18.0, y, x + 40.0, y + rh);
            let cut = n.kind == NodeKind::Folder && self.cut.contains(&n.path);
            let drawn = key.and_then(|k| self.icons.get(k)).is_some_and(|id| g.icon(id, &self.icons, icon_r, if cut { 0.5 } else { 1.0 }));
            if !drawn {
                g.text(icon, Font::Glyph, icon_r, icol);
            }
            let font = if header { Font::Bold } else { Font::Text };
            let name = if n.kind == NodeKind::Drive { self.drives.title(&n.path) } else { None };
            let name = name.as_deref().unwrap_or(&n.name);
            let label = if n.loading { format!("{name}…") } else { name.to_string() };
            let text_col = if is_current && self.focus == Focus::Tree { c.selection_text } else if cut { c.text_secondary } else { c.text };
            g.text(&label, font, Rect::new(x + 44.0, y, row.r - 4.0, y + rh), text_col);
        }
        g.pop_clip();
    }

    fn paint_pane(&self, p: usize, pl: &PaneLayout) {
        let c = &self.theme.color;
        let g = &self.gfx;
        let pane = &self.panes[p];
        let tab = pane.tab();
        let active_pane = p == self.active_pane;
        let rh = self.row_h();
        let radius = self.theme.metrics.radius;

        // 分頁列
        g.fill(pl.strip, c.surface);
        for &(id, r) in &pl.labels {
            let Some(gr) = pane.groups.iter().find(|g| g.id == id) else { continue };
            let col = gr.color.unwrap_or(c.text_secondary);
            g.fill_round(r, (r.h() / 2.0).min(6.0), col);
            if self.hover == Hit::GroupLabel(p, id) {
                g.stroke_round(r, (r.h() / 2.0).min(6.0), c.text, 1.0);
            }
            let n = pane.tabs.iter().filter(|t| t.look.group == Some(id)).count();
            let text = match (gr.name.is_empty(), gr.collapsed) {
                (true, false) => String::new(),
                (true, true) => n.to_string(),
                (false, false) => gr.name.clone(),
                (false, true) => format!("{} {n}", gr.name),
            };
            if !text.is_empty() {
                let w = g.measure(&text, Font::Small);
                g.text(&text, Font::Small, Rect::new(r.l + ((r.w() - w) / 2.0).max(4.0), r.t, r.r - 2.0, r.b), crate::themepanel::contrast(col));
            }
        }
        for (t, r) in pl.tabs.iter().enumerate() {
            if r.w() <= 0.0 {
                continue;
            }
            let active = t == pane.active;
            if active {
                g.fill_round(Rect::new(r.l, r.t, r.r, r.b + radius), radius, c.background);
                let multi = self.panes.len() > 1;
                if self.theme.chrome.tab_accent || (active_pane && multi) {
                    // 多窗格時只有作用中的窗格用強調色
                    let line = if active_pane || !multi { c.accent } else { c.border };
                    g.fill(Rect::new(r.l + radius, r.t, r.r - radius, r.t + 2.0), line);
                }
            } else if self.hover == Hit::Tab(p, t) || self.hover == Hit::TabClose(p, t) || self.drop_tab == Some((p, t)) {
                g.fill_round(r.inset(0.0, 2.0), radius, c.hover);
            }
            self.paint_skin(Skin::Tab, *r, radius);
            // 自訂的顏色：底部一條色線（分頁自己的顏色優先於群組的顏色）
            let group_color = pane.tabs[t].look.group.and_then(|id| pane.groups.iter().find(|g| g.id == id)).and_then(|g| g.color);
            if let Some(col) = pane.tabs[t].look.color.or(group_color) {
                g.fill(Rect::new(r.l + radius.max(3.0), r.b - 3.0, r.r - radius.max(3.0), r.b), col);
            }
            if self.drop_tab == Some((p, t)) {
                g.stroke_round(r.inset(1.0, 3.0), radius, c.accent, 2.0);
            }
            if pane.tabs[t].look.pinned {
                // 只有圖示（名稱在游標停住的提示）
                let w = g.measure(glyph::FOLDER, Font::Glyph);
                let l = r.l + (r.w() - w) / 2.0;
                g.text(glyph::FOLDER, Font::Glyph, Rect::new(l, r.t, r.r, r.b), c.folder);
                continue;
            }
            let title = pane.tabs[t].title();
            let text_r = if pane.tabs.len() > 1 { pl.tab_close[t].l } else { r.r - 8.0 };
            g.text(glyph::FOLDER, Font::Glyph, Rect::new(r.l + 6.0, r.t, r.l + 28.0, r.b), c.folder);
            g.text(&title, Font::Text, Rect::new(r.l + 30.0, r.t, text_r, r.b), if active { c.text } else { c.text_secondary });
            if pane.tabs.len() > 1 && (active || self.hover == Hit::Tab(p, t) || self.hover == Hit::TabClose(p, t)) {
                if self.hover == Hit::TabClose(p, t) {
                    g.fill_round(pl.tab_close[t], 4.0, c.hover);
                }
                g.text(glyph::CLOSE, Font::GlyphSmall, pl.tab_close[t], c.text_secondary);
            }
        }
        // 另一個視窗拖曳中的分頁要插入的位置
        if let Some((ip, it)) = self.tab_insert
            && ip == p
        {
            let x = pl.tabs.get(it).map_or_else(|| pl.tabs.last().map_or(pl.strip.l, |r| r.r), |r| r.l);
            g.fill(Rect::new(x - 1.0, pl.strip.t + 4.0, x + 1.0, pl.strip.b - 4.0), c.accent);
        }
        if self.hover == Hit::TabNew(p) {
            g.fill_round(pl.tab_new, radius, c.hover);
        }
        g.text(glyph::ADD, Font::GlyphSmall, pl.tab_new, c.text_secondary);

        // 底下有背景圖片：欄位標題與清單的底色（沒有圖片時是清除畫面的底色，不必再畫）
        if self.glass {
            g.fill(Rect::new(pl.area.l, pl.strip.b, pl.area.r, pl.area.b), c.background);
        }
        self.paint_offline(p, pl);
        // 欄位標題（縮圖檢視沒有）
        let has_header = pl.header.h() > 0.0;
        if has_header {
        if !self.glass {
            g.fill(pl.header, c.background);
        }
        for col in 0..5 {
            let (l, r) = pl.cols[col];
            if r - l < 8.0 {
                continue;
            }
            if self.hover == Hit::Header(p, col) {
                g.fill(Rect::new(l, pl.header.t, r, pl.header.b), c.hover);
            }
            let font = if col >= 3 { Font::SmallRight } else { Font::Small };
            let sorted_here = tab.spec.key == COLUMN_KEYS[col];
            let text_r = r - 22.0;
            g.text(zing_core::i18n::tr(COLUMN_TITLES[col]), font, Rect::new(l + 12.0, pl.header.t, text_r, pl.header.b), c.text_secondary);
            if sorted_here {
                let arrow = if tab.spec.ascending { glyph::SORT_UP } else { glyph::SORT_DOWN };
                g.text(arrow, Font::GlyphSmall, Rect::new(r - 20.0, pl.header.t, r - 4.0, pl.header.b), c.text_secondary);
            }
            if col < 4 && pl.cols[col + 1].1 > pl.cols[col + 1].0 {
                g.vline(r, pl.header.t + 6.0, pl.header.b - 6.0, c.border);
            }
        }
        g.hline(pl.area.l, pl.area.r, pl.header.b - 1.0, c.border);
        }

        // 清單：只繪製可見的列
        let list = pl.list;
        g.push_clip(list);
        let first = (tab.scroll / rh).floor().max(0.0) as usize;
        let visible = (list.h() / rh).ceil() as usize + 1;
        let list_focused = active_pane && self.focus == Focus::List;
        let drop_row = self.drop_hover.filter(|(dp, _)| *dp == p).and_then(|(_, r)| r);
        let size_key = crate::sizes::key(&tab.path);
        let cut = self.cut.in_dir(&tab.path);
        let grid = self.grid(p, list);
        if let Some(gr) = &grid {
            self.paint_grid(p, list, gr, list_focused, drop_row);
        }
        for i in first..(first + visible).min(tab.view.len()) {
            if grid.is_some() {
                break;
            }
            let e = tab.view[i] as usize;
            let entry = &tab.listing.entries[e];
            let y = list.t + i as f32 * rh - tab.scroll;
            let row = Rect::new(pl.cols[0].0, y, pl.cols[4].1, y + rh);
            let selected = tab.is_selected(e);
            // 焦點所在的選取列：文字一律用選取文字色（自訂主題的實心選取色上才看得見）
            let on_selection = selected && list_focused && drop_row != Some(i);
            if drop_row == Some(i) {
                g.fill_round(row, radius, c.accent.with_alpha(70));
            } else if selected {
                let (nl, _) = pl.cols[0];
                let sel = if self.theme.chrome.selection_after_icon { Rect::new(nl + 34.0, row.t, row.r, row.b) } else { row };
                g.fill_round(sel, radius, if list_focused { c.selection } else { c.selection_inactive });
                self.paint_skin(Skin::Selection, sel, radius);
            } else if self.hover == Hit::Row(p, i) {
                g.fill_round(row, radius, c.hover);
                self.paint_skin(Skin::Hover, row, radius);
            }
            if list_focused && i == tab.focus {
                // 選取底色不含圖示時框也只框住文字部分
                let ring_r = if on_selection && self.theme.chrome.selection_after_icon {
                    Rect::new(pl.cols[0].0 + 34.0, row.t, row.r, row.b)
                } else {
                    row
                };
                g.stroke_round(ring_r, radius, if on_selection { c.ring_on_selection() } else { c.accent }, 1.0);
            }
            let name = tab.listing.name(e);
            let dir = entry.is_dir();
            // 隱藏檔與剪下的項目（cut.rs）畫得淡一些，與檔案總管相同
            let dimmed = entry.is_hidden() || (cut.is_some() && CutMarks::has(cut, &tab.listing.name_string(e)));
            let mut text_col = if dimmed { c.text_secondary } else { c.text };
            if !dir
                && let Some((_, col)) = self.rules.iter().find(|(pat, _)| pat.matches(name)) {
                    text_col = *col;
                }
            let secondary = if on_selection { c.selection_text } else { c.text_secondary };
            if on_selection {
                text_col = c.selection_text;
            }
            let (nl, nr) = pl.cols[0];
            // 系統圖示；尚未載入時先畫字型圖示
            let icon_r = Rect::new(nl + 8.0, y, nl + 32.0, y + rh);
            let opacity = if dimmed { 0.5 } else { 1.0 };
            let key = IconKey::for_entry(&tab.path, &tab.listing, e);
            if !self.icons.get(key).is_some_and(|id| g.icon(id, &self.icons, icon_r, opacity)) {
                g.text(if dir { glyph::FOLDER } else { glyph::FILE }, Font::Glyph, icon_r, if dir { c.folder } else { c.text_secondary });
            }
            let mut name_r = Rect::new(nl + 36.0, y, nr - 6.0, y + rh);
            // 置頂的項目（pins.rs）：名稱欄右端的圖釘，與其他項目之間一條分隔線
            if i < tab.pinned {
                name_r.r -= PIN_W;
                g.text(glyph::PIN, Font::GlyphSmall, Rect::new(name_r.r, y, name_r.r + PIN_W, y + rh), secondary);
                if i + 1 == tab.pinned && tab.pinned < tab.view.len() {
                    g.hline(row.l, row.r, row.b - 1.0, c.border);
                }
            }
            // 「此電腦」：磁碟機顯示「標籤 (C:)」，右側是用量（drives.rs）
            if tab.path.is_empty() {
                let root = tab.listing.name_string(e);
                let title = self.drives.title(&root).unwrap_or(root.clone());
                g.text(&title, Font::Text, name_r, text_col);
                let name_end = name_r.l + g.measure(&title, Font::Text);
                self.paint_drive_space(&root, name_end, nr - 12.0, y, y + rh, secondary);
            } else {
                g.text_w(name, Font::Text, name_r, text_col);
            }
            let (ml, mr) = pl.cols[1];
            if mr - ml > 20.0 {
                g.text(&format::filetime_local(entry.modified), Font::Text, Rect::new(ml + 12.0, y, mr - 6.0, y + rh), secondary);
            }
            let (tl, tr) = pl.cols[2];
            if tr - tl > 20.0 {
                let label = if tab.path.is_empty() { tr!("磁碟機").to_string() } else { format::type_label(dir, tab.listing.ext(e)) };
                g.text(&label, Font::Text, Rect::new(tl + 12.0, y, tr - 6.0, y + rh), secondary);
            }
            let (sl, sr) = pl.cols[3];
            if sr - sl > 20.0 {
                let r = Rect::new(sl + 6.0, y, sr - 12.0, y + rh);
                if !dir {
                    g.text(&format::size_kb(entry.size), Font::TextRight, r, secondary);
                } else if tab.path.is_empty() {
                    if let Some(total) = self.drive_total_text(&tab.listing.name_string(e)) {
                        g.text(&total, Font::TextRight, r, secondary);
                    }
                } else if let Some((text, computing)) = self.folder_size_text(&size_key, &tab.listing.name_string(e)) {
                    g.text(&text, Font::TextRight, r, if computing && !on_selection { c.accent } else { secondary });
                }
            }
            let (pl_, pr) = pl.cols[4];
            if pr - pl_ > 20.0
                && let Some((ratio, text)) = self.share_text(tab, &size_key, e)
            {
                let text_l = (pr - 12.0 - SHARE_TEXT_W).max(pl_ + 6.0);
                g.text(&text, Font::TextRight, Rect::new(text_l, y, pr - 12.0, y + rh), secondary);
                let (bl, br) = (pl_ + 12.0, text_l - 8.0);
                if br - bl >= 16.0 {
                    let mid = y + rh / 2.0;
                    paint_meter(g, Rect::new(bl, mid - 3.0, br, mid + 3.0), ratio, secondary.with_alpha(170), secondary.with_alpha(40));
                }
            }
        }
        // 空狀態
        if tab.view.is_empty() {
            let msg = if let Some(e) = &tab.error {
                Some((e.clone(), c.error))
            } else if tab.is_loading() {
                Some((tr!("正在載入…").to_string(), c.text_secondary))
            } else if !tab.filter.is_empty() {
                Some((tr!("沒有符合「{filter}」的項目（Esc 清除篩選）", filter = tab.filter), c.text_secondary))
            } else {
                Some((tr!("這個資料夾是空的").to_string(), c.text_secondary))
            };
            if let Some((m, col)) = msg {
                g.text(&m, Font::Text, Rect::new(list.l + 20.0, list.t + 8.0, list.r - 20.0, list.t + 8.0 + rh), col);
            }
        }
        if drop_row.is_none() && self.drop_hover.is_some_and(|(dp, r)| dp == p && r.is_none()) {
            g.stroke_round(list.inset(2.0, 2.0), radius, c.accent, 2.0);
        }
        g.pop_clip();

        // 捲軸
        let max = self.max_scroll(p, list.h());
        if max > 0.0 {
            let track = pl.scrollbar.inset(2.0, 2.0);
            let thumb_h = (track.h() * list.h() / (list.h() + max)).max(24.0);
            let thumb_t = track.t + (track.h() - thumb_h) * (tab.scroll / max);
            let wide = matches!(self.hover, Hit::Scrollbar(hp) if hp == p) || matches!(self.press, Some(crate::app::Press::Scroll { pane, .. }) if pane == p);
            let tw = if wide { 6.0 } else { 3.0 };
            let thumb = Rect::new(track.r - tw, thumb_t, track.r, thumb_t + thumb_h);
            g.fill_round(thumb, tw / 2.0, c.text_secondary.with_alpha(if wide { 200 } else { 120 }));
        }
    }

    /// 縮圖檢視：只畫可見的格子，縮圖未就緒時先畫圖示
    fn paint_grid(&self, p: usize, list: Rect, gr: &Grid, list_focused: bool, drop_row: Option<usize>) {
        let c = &self.theme.color;
        let g = &self.gfx;
        let tab = self.panes[p].tab();
        let radius = self.theme.metrics.radius;
        let px = crate::thumbs::bucket(gr.thumb * g.scale());
        let cut = self.cut.in_dir(&tab.path);
        let renaming = match self.edit.as_ref().map(|e| &e.kind) {
            Some(crate::edit::EditKind::Rename { path, .. } | crate::edit::EditKind::DriveLabel { root: path }) => Some(path.as_str()),
            _ => None,
        };
        let at = |x: f32, y: f32, w: f32, h: f32| {
            let (l, t) = (list.l + x, list.t + y - tab.scroll);
            Rect::new(l, t, l + w, t + h)
        };
        for i in gr.visible(tab.scroll, list.h(), tab.view.len()) {
            let e = tab.view[i] as usize;
            let entry = &tab.listing.entries[e];
            let cell = gr.cell(i);
            let r = at(cell.x, cell.y, cell.w, cell.h).inset(2.0, 2.0);
            let selected = tab.is_selected(e);
            let on_selection = selected && list_focused && drop_row != Some(i);
            if drop_row == Some(i) {
                g.fill_round(r, radius, c.accent.with_alpha(70));
            } else if selected {
                g.fill_round(r, radius, if list_focused { c.selection } else { c.selection_inactive });
                self.paint_skin(Skin::Selection, r, radius);
            } else if self.hover == Hit::Row(p, i) {
                g.fill_round(r, radius, c.hover);
                self.paint_skin(Skin::Hover, r, radius);
            }
            if list_focused && i == tab.focus {
                g.stroke_round(r, radius, if on_selection { c.ring_on_selection() } else { c.accent }, 1.0);
            }
            let tb = gr.thumb_box(cell);
            let boxr = at(tb.x, tb.y, tb.w, tb.h);
            let dir = entry.is_dir();
            let dimmed = entry.is_hidden() || (cut.is_some() && CutMarks::has(cut, &tab.listing.name_string(e)));
            let opacity = if dimmed { 0.5 } else { 1.0 };
            let full = if tab.path.is_empty() { tab.listing.name_string(e) } else { tab.full_path(e) };
            let stamp = crate::thumbs::stamp(entry);
            let drawn = self.thumbs.get(&full, dir, px, stamp).is_some_and(|id| g.thumb(id, &self.thumbs, boxr, opacity));
            if !drawn {
                let key = IconKey::for_entry(&tab.path, &tab.listing, e);
                if !self.icons.get(key).is_some_and(|id| g.icon(id, &self.icons, boxr, opacity)) {
                    g.text(if dir { glyph::FOLDER } else { glyph::FILE }, Font::Glyph, boxr, if dir { c.folder } else { c.text_secondary });
                }
            }
            // 置頂的項目：右上角的圖釘（墊底色，疊在縮圖上也看得清楚）
            if i < tab.pinned {
                let pin = Rect::new(r.r - PIN_W - 4.0, r.t + 4.0, r.r - 4.0, r.t + 4.0 + PIN_W);
                g.fill_round(pin, radius, c.surface);
                g.text(glyph::PIN, Font::GlyphSmall, pin, c.text_secondary);
            }
            // 「此電腦」：磁碟機的用量長條在圖示下緣，容量在名稱下方
            let space = self.drives.space(&full).filter(|_| tab.path.is_empty());
            let secondary = if on_selection { c.selection_text } else { c.text_secondary };
            if let Some(space) = space {
                let fill = crate::drives::bar_color(space, secondary.with_alpha(170), c.error);
                let w = (boxr.w() * 0.7).max(24.0);
                let l = boxr.l + (boxr.w() - w) / 2.0;
                paint_meter(g, Rect::new(l, boxr.b - 6.0, l + w, boxr.b), space.used(), fill, secondary.with_alpha(40));
            }
            // 重新命名中：檔名由輸入框顯示（兩行的檔名不會從框線下露出）
            if renaming == Some(full.as_str()) {
                continue;
            }
            let cap = gr.caption(cell);
            let capr = at(cap.x, cap.y, cap.w, cap.h);
            let col = if on_selection { c.selection_text } else if dimmed { c.text_secondary } else { c.text };
            g.push_clip(capr);
            match self.drives.title(&full).filter(|_| tab.path.is_empty()) {
                Some(title) => {
                    let mut title_r = capr;
                    if let Some(space) = space {
                        title_r.b = capr.t + gr.line_h;
                        g.text(&crate::drives::space_text(space), Font::Caption, Rect::new(capr.l, title_r.b, capr.r, capr.b), secondary);
                    }
                    // 名稱只有一行時，太長而換行的部分不能露到容量上
                    g.push_clip(title_r);
                    g.text(&title, Font::Caption, title_r, col);
                    g.pop_clip();
                }
                None => g.text_w(tab.listing.name(e), Font::Caption, capr, col),
            }
            g.pop_clip();
        }
    }

    /// 預覽窗格內各區塊：(名稱列, 內容, 屬性區)
    pub fn preview_rects(&self, r: Rect) -> (Rect, Rect, Rect) {
        let rh = self.row_h();
        let inner = r.inset(12.0, 10.0);
        let rows = self.preview.loaded.as_ref().map_or(0, |l| {
            let folder = matches!(l.body, crate::preview::Body::Folder { items: Some(_), .. }) as usize;
            l.props.len().min(PREVIEW_PROPS) + folder
        });
        let props_h = rows as f32 * rh;
        let name = Rect::new(inner.l, inner.t, inner.r, inner.t + rh);
        let props = Rect::new(inner.l, inner.b - props_h, inner.r, inner.b);
        let content = Rect::new(inner.l, name.b + 8.0, inner.r, (props.t - if rows > 0 { 10.0 } else { 0.0 }).max(name.b + 8.0));
        (name, content, props)
    }

    fn paint_preview(&self, r: Rect) {
        let c = &self.theme.color;
        let g = &self.gfx;
        g.fill(r, c.surface);
        let (name_r, content, props_r) = self.preview_rects(r);
        let rh = self.row_h();
        let Some(ld) = self.preview.loaded.as_ref().filter(|l| l.path == self.preview.target) else {
            let msg = if self.preview.target.is_empty() { tr!("選取檔案以預覽") } else { tr!("載入中…") };
            g.text(msg, Font::Text, name_r, c.text_secondary);
            return;
        };
        let name = path::file_name(&ld.path);
        g.text(if name.is_empty() { &ld.path } else { name }, Font::Bold, name_r, c.text);
        // 預覽處理常式的視窗蓋在內容區上：載入中顯示提示，完成後不畫
        match self.preview.host_state {
            crate::preview::HostState::Waiting => {
                g.text(tr!("載入預覽…"), Font::Text, Rect::new(content.l, content.t, content.r, content.t + rh), c.text_secondary);
            }
            crate::preview::HostState::Shown => {}
            _ => self.paint_preview_body(ld, content),
        }
        self.paint_preview_props(ld, props_r);
    }

    fn paint_preview_body(&self, ld: &crate::preview::Loaded, content: Rect) {
        use crate::preview::Body;
        let c = &self.theme.color;
        let g = &self.gfx;
        let rh = self.row_h();
        match &ld.body {
            Body::Image(Some(p)) | Body::Folder { image: Some(p), .. } => {
                g.preview_image(self.preview.image_id, p, content);
            }
            Body::Image(None) | Body::Folder { image: None, .. } => {
                g.text(tr!("沒有可用的預覽"), Font::Text, Rect::new(content.l, content.t, content.r, content.t + rh), c.text_secondary);
            }
            Body::Text { lines, truncated } => {
                let lh = self.caption_line_h();
                g.push_clip(content);
                let first = (self.preview.scroll / lh).floor().max(0.0) as usize;
                for (k, line) in lines.iter().enumerate().skip(first) {
                    let y = content.t + k as f32 * lh - self.preview.scroll;
                    if y > content.b {
                        break;
                    }
                    g.text(line, Font::Mono, Rect::new(content.l, y, content.r + 2000.0, y + lh), c.text);
                }
                if *truncated && first + ((content.h() / lh) as usize) >= lines.len() {
                    let y = content.t + lines.len() as f32 * lh - self.preview.scroll;
                    g.text(tr!("（只顯示檔案開頭）"), Font::Small, Rect::new(content.l, y, content.r, y + lh), c.text_secondary);
                }
                g.pop_clip();
            }
        }
    }

    fn paint_preview_props(&self, ld: &crate::preview::Loaded, props_r: Rect) {
        use crate::preview::Body;
        let c = &self.theme.color;
        let g = &self.gfx;
        let rh = self.row_h();
        // 屬性：名稱與值兩欄
        let label_w = (props_r.w() * 0.4).min(130.0);
        let mut y = props_r.t;
        let mut row = |label: &str, value: &str| {
            g.text(label, Font::Small, Rect::new(props_r.l, y, props_r.l + label_w, y + rh), c.text_secondary);
            g.text(value, Font::Small, Rect::new(props_r.l + label_w + 8.0, y, props_r.r, y + rh), c.text);
            y += rh;
        };
        if let Body::Folder { items: Some(n), .. } = &ld.body {
            row(tr!("項目"), &tr!("{n} 個", n));
        }
        for (l, v) in ld.props.iter().take(PREVIEW_PROPS) {
            row(l, v);
        }
    }

    fn paint_status(&self, lay: &Layout) {
        let c = &self.theme.color;
        let g = &self.gfx;
        let s = lay.status;
        g.fill(s, c.surface);
        g.hline(0.0, s.r, s.t, c.border);
        let tab = self.tab();
        let (n_sel, bytes) = tab.selection_count();
        let mut left = tr!("{n} 個項目", n = tab.view.len());
        if tab.view.len() != tab.listing.len() {
            left.push_str(&tr!("（共 {n}）", n = tab.listing.len()));
        }
        if n_sel > 0 {
            left.push_str(&tr!("　已選取 {n_sel} 個", n_sel));
            if bytes > 0 {
                left.push_str(&tr!("（{size}）", size = format::size_short(bytes)));
            }
        }
        if tab.is_loading() {
            left.push_str(tr!("　載入中…"));
        }
        if self.sizes.pending > 0 {
            left.push_str(&tr!("　計算資料夾大小（剩 {n} 個）", n = self.sizes.pending));
        }
        g.text(&left, Font::Small, Rect::new(12.0, s.t, s.r * 0.5, s.b), c.text_secondary);
        let right_edge = s.r - 12.0;
        if let (Some(r), Some(text)) = (lay.jobs_indicator, self.jobs_indicator_text()) {
            if self.hover == Hit::JobsIndicator {
                g.fill_round(r.inset(0.0, 3.0), self.theme.metrics.radius, c.hover);
            }
            g.text(&text, Font::Small, Rect::new(r.l + 8.0, r.t, r.r, r.b), c.accent);
        } else if let Some((msg, err, _)) = &self.status {
            g.text(msg, Font::SmallRight, Rect::new(s.r * 0.35, s.t, right_edge, s.b), if *err { c.error } else { c.text });
        } else {
            let mut right = Vec::new();
            if self.show_hidden {
                right.push(tr!("顯示隱藏檔").to_string());
            }
            right.push(tr!(
                "排序：{col}{arrow}",
                col = zing_core::i18n::tr(COLUMN_TITLES[COLUMN_KEYS.iter().position(|k| *k == tab.spec.key).unwrap_or(0)]),
                arrow = if tab.spec.ascending { "↑" } else { "↓" }
            ));
            g.text(&right.join(tr!("　")), Font::SmallRight, Rect::new(s.r * 0.5, s.t, right_edge, s.b), c.text_secondary);
        }
    }
}

pub fn clamp_col(w: f32) -> f32 {
    w.clamp(COL_MIN, 600.0)
}

/// 名稱欄至少保留的寬度
const NAME_MIN: f32 = 180.0;

/// 窗格太窄時整欄收起（不縮小欄寬，日期、大小不會被截斷）：先收起類型，再收起佔比、大小，最後是修改日期。
/// `widths` 為修改日期、類型、大小、佔比的寬度（關閉的欄為 0），`avail` 為清單的內容寬度；
/// 收起的欄位寬度為 0，多出的空間給名稱欄
fn fit_columns(avail: f32, widths: [f32; 4]) -> [f32; 4] {
    let mut w = widths;
    let room = (avail - NAME_MIN).max(0.0);
    for i in [1, 3, 2, 0] {
        if w.iter().sum::<f32>() <= room {
            break;
        }
        w[i] = 0.0;
    }
    w
}

#[cfg(test)]
mod column_tests {
    use super::*;

    #[test]
    fn narrow_panes_drop_whole_columns() {
        // 佔比欄關閉
        let cols = [150.0, 120.0, 90.0, 0.0];
        assert_eq!(fit_columns(1000.0, cols), cols);
        // 依序收起類型、大小、修改日期
        assert_eq!(fit_columns(180.0 + 300.0, cols), [150.0, 0.0, 90.0, 0.0]);
        assert_eq!(fit_columns(180.0 + 200.0, cols), [150.0, 0.0, 0.0, 0.0]);
        assert_eq!(fit_columns(180.0 + 100.0, cols), [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(fit_columns(50.0, cols), [0.0, 0.0, 0.0, 0.0]);
        // 佔比欄在類型之後收起
        let cols = [150.0, 120.0, 90.0, 140.0];
        assert_eq!(fit_columns(1000.0, cols), cols);
        assert_eq!(fit_columns(180.0 + 390.0, cols), [150.0, 0.0, 90.0, 140.0]);
        assert_eq!(fit_columns(180.0 + 300.0, cols), [150.0, 0.0, 90.0, 0.0]);
    }
}
