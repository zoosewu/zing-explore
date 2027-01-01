//! App：整個視窗的狀態、背景結果處理、導覽與命令執行。

use std::sync::mpsc::Receiver;
use std::time::Instant;

use zing_core::builtin::Cmd;
use zing_core::command::{self, Invocation, quote_arg};
use zing_core::config::{Config, TreeSide};
use zing_core::enumerate::drives;
use zing_core::path;
use zing_core::sort::{SortKey, SortSpec, sorted_order};
use zing_core::text::{NameSet, Pattern};
use zing_core::theme::{Backdrop, Color, Mode, Theme};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::menu::{Action, MenuItem};
use crate::jobs::Jobs;
use crate::model::{Children, Expand, Failed, Listed, MenuTarget, NodeKind, Pane, Reveal, Tab, Tree};
use crate::palette::Palette;
use crate::perf::Perf;
use crate::services::{TreeLoad, self, Msg, Notifier, Pool, TabId};
use crate::settings::{self, Session};
use crate::shell::{self, FileOp, FileOps};
use crate::vacate::{Effect, TabSpot, Vacating};
use crate::shellhost::{ShellHost, ShellJob};
use crate::sizes::FolderSizes;
use crate::view::{Hit, Layout};
use crate::window;

pub const TIMER_REFRESH: usize = 1;
pub const TIMER_STATUS: usize = 2;
pub const TIMER_PERF: usize = 3;
pub const TIMER_PERF_GPU: usize = 4;
pub const TIMER_SMOKE: usize = 5;
pub const TIMER_JOBS: usize = 6;
/// 結束時等待檔案作業取消完成的上限
pub const TIMER_EXIT: usize = 7;
/// 輪詢索引服務，確認目前顯示的資料夾大小有沒有變動
pub const TIMER_INDEX: usize = 8;
pub const INDEX_POLL_MS: u32 = 2000;
/// 預覽窗格：焦點停留一段時間才讀取
pub const TIMER_PREVIEW: usize = 9;
/// 以文字編輯器修改主題檔時，每秒檢查是否已存檔
pub const TIMER_THEME_WATCH: usize = 10;
/// 預覽處理常式的看門狗
pub const TIMER_PREVIEW_WATCHDOG: usize = 11;
/// 樹狀列展開中的資料夾有變更：合併短時間內的變更後重新載入
pub const TIMER_TREE_REFRESH: usize = 12;
/// 全磁碟搜尋：輸入停頓後才查詢
pub const TIMER_SEARCH: usize = 13;
/// 游標停留提示（tooltip.rs）
pub const TIMER_TIP: usize = 14;
/// 游標在清單停住後預先準備右鍵選單（shellhost.rs）
pub const TIMER_MENU_PREPARE: usize = 15;
/// 清單的按鍵停住後預先準備鍵盤開啟的右鍵選單
pub const TIMER_KEY_MENU_PREPARE: usize = 16;
/// scripts 資料夾的 .lua 改變後停一下才重新載入（script.rs）
pub const TIMER_SCRIPT_RELOAD: usize = 17;
/// 自動檢查更新（update.rs：啟動 1 分鐘後，之後每小時看一次是否已滿 24 小時）
pub const TIMER_UPDATE: usize = 18;
/// 畫面變動後停一下，工作階段有改變就送出（`App::session_maybe_changed`）
pub const TIMER_SESSION: usize = 19;
/// 拖曳中停在資料夾上一下就打開（spring.rs）
pub const TIMER_SPRING: usize = 20;
/// 畫面變動後多久比對一次工作階段
const SESSION_DELAY_MS: u32 = 2000;

/// 右鍵選單的自訂項目
pub const MENU_NEW_TAB: u32 = shell::EXTRA_ID_BASE + 1;
pub const MENU_FAV_ADD: u32 = shell::EXTRA_ID_BASE + 2;
pub const MENU_FAV_REMOVE: u32 = shell::EXTRA_ID_BASE + 3;
pub const MENU_FAV_UP: u32 = shell::EXTRA_ID_BASE + 4;
pub const MENU_FAV_DOWN: u32 = shell::EXTRA_ID_BASE + 5;
pub const MENU_THUMB_SET: u32 = shell::EXTRA_ID_BASE + 6;
pub const MENU_THUMB_CLEAR: u32 = shell::EXTRA_ID_BASE + 7;
pub const MENU_BATCH_RENAME: u32 = shell::EXTRA_ID_BASE + 8;
pub const MENU_SET_BACKGROUND: u32 = shell::EXTRA_ID_BASE + 9;
pub const MENU_CLEAR_BACKGROUND: u32 = shell::EXTRA_ID_BASE + 10;

/// 超過這個數量的排序交給背景執行緒，避免卡住 UI
const INLINE_SORT_LIMIT: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    List,
    Tree,
    /// 右側面板（`sidepanel.rs`）
    Side,
    /// 內建終端機（`terminal.rs`）：按鍵送給殼層
    Terminal,
}

/// 滑鼠按下後的拖曳狀態
pub enum Press {
    Row { pane: usize, row: usize, x: f32, y: f32, deselect_on_up: bool },
    Scroll { pane: usize, grab: f32 },
    /// 分頁：按下的分頁目前在哪裡（拖曳時跟著移動）；`moved` 表示已開始拖曳；
    /// `out`：游標在視窗外時的螢幕座標（放開時移到其他視窗或新視窗，tabmove.rs）
    Tab { pane: usize, tab: usize, x: f32, y: f32, moved: bool, out: Option<(i32, i32)> },
    /// 分頁群組的標籤：放開時沒有拖曳就收合／展開，拖曳時整組移動
    Group { pane: usize, id: u32, x: f32, y: f32, moved: bool, out: Option<(i32, i32)> },
    /// 命令列的按鈕（`config.cmdbar` 的索引）：放開時沒有拖曳才執行，拖曳時調整順序
    BarButton { item: usize, x: f32, moved: bool },
    /// 樹狀列的我的最愛：按下的是 `favorites` 的第幾個（拖曳時跟著移動）、哪個節點（放開時沒有拖曳才開啟）
    Favorite { index: usize, node: usize, y: f32, moved: bool },
    ColResize { col: usize, start_x: f32, start_w: f32 },
    TreeSplit { start_x: f32, start_w: f32 },
    PreviewSplit { start_x: f32, start_w: f32 },
    /// 終端機上緣的分隔線：往上拖變高
    TermSplit { start_y: f32, start_h: f32 },
    /// 在終端機中拖曳選取文字
    TermSelect,
    /// 主題編輯面板：拖曳數字欄位的滑桿（`row` 是面板中的列）
    ThemeSlider { field: usize, row: usize },
    /// 自訂命令列面板：拖曳按鈕調整順序（`item` 是命令列的第幾個按鈕）
    BarEditDrag { item: usize },
    /// 拖出網路磁碟等的項目：路徑在背景解析，好了（`Msg::DragPidls`）還按著才開始拖曳，放開就取消
    DragOut { id: u32, copy_only: bool },
}

/// 關閉的分頁：重新開啟時回到原本的位置與上一頁／下一頁
struct ClosedTab {
    index: usize,
    path: String,
    back: Vec<String>,
    forward: Vec<String>,
    look: settings::TabLook,
}

const CLOSED_TABS_MAX: usize = 20;

/// 有自己訊息迴圈的動作：必須在釋放 App 借用後才執行（見 window.rs）
pub enum Modal {
    /// 路徑已解析成 PIDL（網路磁碟等在背景解析，見 `Press::DragOut`）
    DragOut { pidls: Vec<crate::shell::Pidl>, copy_only: bool },
    /// 主題編輯器：選色對話框
    PickColor { target: crate::themepanel::Target, initial: String },
    ImportTheme,
    ExportTheme { name: String, text: String },
    /// 匯入的主題與現有的同名：詢問是否覆蓋
    ConfirmThemeOverwrite(crate::themeedit::ImportedTheme),
    /// 主題編輯器：選擇主題的圖片（FIELDS 的索引）
    PickThemeImage { field: usize },
    /// Lua 的 pick_folder()
    PickFolder { title: String, default: String, reply: std::sync::mpsc::SyncSender<Option<String>> },
    /// 設定縮圖：選擇圖片
    PickThumb { path: String },
    /// 自訂命令列：選擇按鈕的圖片
    PickBarIcon { item: usize },
    /// 命令列按鈕自己的背景圖片
    PickBarBackground { item: usize },
    /// 分頁、群組的顏色：自訂…（初始值 #rrggbb；選好後執行 `cmd --color=#rrggbb`）
    PickTabColor { initial: String, cmd: String },
}

/// 輸入框（`ask`）的答案交給誰
pub enum AskReply {
    /// Lua 的 `ask()`：腳本執行緒等待回答
    Script(std::sync::mpsc::SyncSender<Option<String>>),
    /// 命令腳本中的 `{ask:提示}`：收集到所有答案後再執行
    Command { script: String, answers: Vec<(String, String)> },
}

pub use crate::edit::{Edit, EditKind};

pub struct App {
    pub hwnd: HWND,
    pub gfx: Gfx,
    pub theme: Theme,
    pub rules: Vec<(Pattern, Color)>,
    pub config: Config,
    pub panes: Vec<Pane>,
    pub active_pane: usize,
    pub tree: Tree,
    /// 樹狀列預先載入的執行緒（背景模式）；第一幀之後才建立
    pub tree_pool: Option<Pool>,
    /// 「此電腦」的磁碟機容量
    pub drives: crate::drives::Drives,
    /// 第一幀之後才開始預先載入樹狀列
    pub probes_enabled: bool,
    /// 監看樹狀列展開中的節點；第一次有展開的節點時才建立
    pub tree_watch: Option<services::TreeWatch>,
    /// 檔案作業正要移走的資料夾與因此對分頁、監看的決定（vacate.rs）
    vacating: Vacating,
    /// 內建終端機（`terminal.rs`；關閉時為 None）與上次的高度
    pub terminal: Option<crate::terminal::Terminal>,
    pub terminal_last_height: f32,
    /// 有變更、等著重新載入的樹狀列節點
    pub tree_dirty: Vec<String>,
    pub tree_visible: bool,
    pub preview: crate::preview::Preview,
    /// 批次重新命名面板
    pub batch: Option<crate::batch::Batch>,
    /// 目前主題的名稱（內建名稱或 themes 資料夾中的檔名）
    pub theme_name: String,
    /// 右側面板（設定頁、主題編輯、自訂命令列、快速鍵），一次只開一個（sidepanel.rs）
    pub side: Option<crate::sidepanel::SidePanel>,
    /// 開啟中的下拉選單（menu.rs）
    pub menu: Option<crate::menu::Menu>,
    /// 游標停留提示（tooltip.rs）
    pub tip: Option<crate::tooltip::Tip>,
    /// 以鍵盤（F10）操作命令列時，焦點所在的按鈕（命令列索引）
    pub bar_focus: Option<usize>,
    /// 最後一次請 ShellHost 預先準備右鍵選單的（項目, 資料夾）
    pub menu_prepared: Option<MenuTarget>,
    /// 右側面板的鍵盤焦點（`Focus::Side` 時）
    pub side_cursor: crate::sidepanel::SideCursor,
    /// 精簡右鍵選單的「顯示更多選項」要開的完整選單（ctxmenu.rs）
    pub pending_shell_menu: Option<crate::ctxmenu::PendingShellMenu>,
    /// ShellHost 預先載入的第三方擴充功能項目（精簡右鍵選單的第一層）
    pub menu_exts: Option<crate::ctxmenu::MenuExts>,
    /// 命令列的圖片圖示（路徑 → 讀取結果；None 表示讀取中或讀不到）
    pub cmdbar_images: std::cell::RefCell<std::collections::HashMap<String, Option<std::rc::Rc<crate::icons::IconPixels>>>>,
    pub scripts: crate::script::Scripts,
    /// Lua 腳本的 ask() 等待中的提示與回答通道
    pub ask: Option<(String, AskReply)>,
    /// 以文字編輯器修改中的主題檔：(主題名稱, 上次看到的修改時間)
    pub theme_watch: Option<(String, Option<std::time::SystemTime>)>,
    pub tree_side: TreeSide,
    pub tree_width: f32,
    pub focus: Focus,
    pub show_hidden: bool,
    /// 修改日期、類型、大小、佔比的欄寬（名稱欄填滿其餘空間；佔比欄關閉時不顯示）
    pub cols: [f32; 4],
    pub favorites: Vec<String>,
    pub pool: Pool,
    pub notifier: Notifier,
    rx: Receiver<Msg>,
    pub fileops: FileOps,
    pub jobs: Jobs,
    pub sizes: FolderSizes,
    /// 每個資料夾的檢視設定（排序…），見 views.rs
    pub folder_views: zing_core::folderview::FolderViews,
    /// 已確認結束，等待檔案作業取消完成後關閉視窗
    pub pending_exit: bool,
    pub icons: Icons,
    pub thumbs: crate::thumbs::Thumbs,
    /// 背景圖片（主題的圖片、資料夾的 `.background.*`），見 backdrop.rs
    pub backdrops: crate::backdrop::Backdrops,
    /// 繪製中：目前的區域底下有背景圖片，底色以半透明繪製（`App::render`）
    pub glass: bool,
    pub shell_host: ShellHost,
    next_tab_id: TabId,
    pub status: Option<(String, bool, Instant)>,
    title: String,
    /// 每個窗格上次繪製時顯示的分頁（`App::sync_shown_tabs`）
    pub(crate) shown_tabs: Vec<TabId>,
    /// 最後送出的工作階段（沒變就不再送）；隔離模式只記錄、不送
    pub(crate) session_sent: Option<Session>,
    /// 等著比對工作階段（TIMER_SESSION 已設定）
    session_pending: bool,
    pub hover: Hit,
    pub press: Option<Press>,
    pub activate_on_release: bool,
    pub drag_sources: crate::input::DragSources,
    /// 剪下的項目（畫成半透明，cut.rs）
    pub(crate) cut: crate::cut::CutMarks,
    /// `cut` 是這個視窗剪下的（資料物件在這個視窗的 ShellHost）
    pub(crate) cut_here: bool,
    /// 進行中的 `file.sha256`（再執行一次就取消）
    pub(crate) hash_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// 冒煙測試：最近的狀態列訊息（同一批訊息中後來的會蓋掉先前的，檢查時看不到）
    #[cfg(feature = "smoke")]
    pub(crate) status_log: std::collections::VecDeque<String>,
    /// 拖放進來時游標所在的窗格與列（列為 None 表示放到目前資料夾）
    pub drop_hover: Option<(usize, Option<usize>)>,
    /// 拖放進來時游標所在的分頁（使用中的分頁以外；放到那個分頁的資料夾）
    pub drop_tab: Option<(usize, usize)>,
    /// 拖曳中游標下、停一下就打開的對象（spring.rs）
    pub spring: Option<crate::spring::Spring>,
    pub edit: Option<Edit>,
    pub modal: Option<Modal>,
    pub palette: Option<Palette>,
    pub palette_recent: Vec<String>,
    /// 命令面板以鍵盤確定時：true 為開啟（全磁碟搜尋的 search.openitem），false 為前往；None（滑鼠）時看 Ctrl
    pub palette_open: Option<bool>,
    /// `filter.start` 之後：下一個字元開始篩選（navkeys.rs）
    pub filter_armed: bool,
    /// 「跳到名稱開頭相符的項目」目前的字首與最後一次打字的時間（navkeys.rs）
    pub jump: Option<(String, std::time::Instant)>,
    pub layout: Layout,
    /// 按鍵已觸發命令時，吃掉緊接著的 WM_CHAR
    pub suppress_char: bool,
    pub perf: Option<Perf>,
    /// 效能或冒煙測試：使用預設設定、不讀寫使用者的工作階段
    pub isolated: bool,
    /// 更新的下載與安裝（update.rs）
    pub update: crate::update::Update,
    /// 更新檢查的紀錄（上次檢查、最新版、略過的 主.次；第一個視窗啟動時在背景讀取，還沒讀到時為 None）
    pub update_state: Option<zoo_update::UpdateState>,
    /// 手動檢查中、失敗（「關於」頁）
    pub update_check: crate::update::CheckStatus,
    /// 橫幅按了 ✕（這次執行期間不再顯示）
    pub banner_dismissed: bool,
    /// 鍵盤焦點在橫幅的第幾個目標（按鈕、✕）
    pub banner_focus: Option<usize>,
    /// 是否為預設的檔案總管（defaultapp.rs，登錄在背景讀取；還沒讀到時為 None）
    pub default_app: Option<crate::defaultapp::Status>,
    /// 登記到 ShellWindows（shellwin.rs，設為預設的檔案總管時）
    pub shell_windows: Option<crate::shellwin::Host>,
    /// 歡迎畫面（welcome.rs）
    pub welcome: Option<crate::welcome::Welcome>,
    /// 確認對話框（confirm.rs）
    pub confirm: Option<crate::confirm::Confirm>,
    /// NTFS 索引服務開啟的功能（背景查詢，None 是還不知道；沒有安裝時全部關閉）與狀態的說明（設定的開關下方）：設定與歡迎畫面共用
    pub index_features: Option<zing_core::indexproto::Features>,
    pub index_note: Option<(String, bool)>,
    /// 檔案作業的復原、重做（undo.rs）：重做的是（說明, 原本的作業）
    pub undo_stack: Vec<crate::undo::Undo>,
    pub redo_stack: Vec<(String, crate::shell::FileOp)>,
    /// 從設定對話框開出的編輯器（主題、命令列、快速鍵）：完成後回到設定的這個分頁
    pub side_return: Option<usize>,
    /// 網址列「›」：等待子資料夾清單的那一層（結果回來時仍是它才開啟選單）
    crumb_menu: Option<String>,
    /// 最近關閉的分頁（`tab.reopen`，最新的在最後）
    closed_tabs: Vec<ClosedTab>,
    /// 複製、移動到目前的資料夾、完成後要選取結果的作業：（作業, 分頁, 送出時的 `Tab::touched`）
    pub(crate) selecting_ops: Vec<(crate::jobs::JobId, crate::services::TabId, u64)>,
    /// 第一次啟動（程式旁沒有 session.toml）：第一幀之後顯示歡迎畫面
    pub first_run: bool,
    pub(crate) session: Session,
    /// 這個視窗（多視窗，hub.rs）
    pub win: crate::hub::WinInfo,
    /// 其他視窗切換的主題正在載入：載入完成時不再轉送
    theme_from_hub: Option<String>,
    /// 另一個視窗拖曳中的分頁經過：插入的位置（窗格, 第幾個）（tabmove.rs）
    pub tab_insert: Option<(usize, usize)>,
    /// 拖曳分頁經過的另一個視窗（離開時請它拿掉標示）
    pub tab_hover_target: Option<isize>,
    /// 下一個分頁群組的編號（這個視窗裡不重複，tabmeta.rs）
    pub next_group_id: u32,
    /// 已經算進「開始關閉」（`hub::begin_close`）
    closing: bool,
}

impl App {
    /// `smoke_dir`：冒煙測試的起始資料夾（使用預設設定與深色主題，結果才可重現）；`open`：命令列要開啟的資料夾
    /// `win`：這是哪個視窗；`restore`：還原上次的視窗（第二個以後的視窗）
    pub fn new(
        hwnd: HWND,
        dpi: f32,
        perf: Option<Perf>,
        smoke_dir: Option<String>,
        open: Option<String>,
        win: crate::hub::WinInfo,
        restore: Option<settings::WindowSession>,
    ) -> windows::core::Result<Self> {
        let isolated = win.isolated;
        let mut first_run = false;
        // 第一幀之前必須知道設定與主題；檔案很小且在本機，屬於明確的例外
        // 冒煙測試（與它開出的視窗）用預設設定
        let (mut config, warnings, mut session, theme, theme_warning, theme_name) = if smoke_dir.is_some() || (isolated && perf.is_none()) {
            let (config, warnings) = Config::load(None);
            (config, warnings, Session::default(), Theme::dark(), None, "dark".to_string())
        } else {
            let _allow = zing_core::guard::allow_io("啟動時讀取設定、主題與工作階段");
            first_run = !isolated && win.primary && !Session::exists();
            let (config, warnings) = settings::load_config();
            let session = if isolated { Session::default() } else { Session::load() };
            // 最後選用的主題優先於設定檔
            let theme_name = session.theme.clone().unwrap_or_else(|| config.theme.clone());
            let (theme, theme_warning) = settings::resolve_theme(&theme_name);
            (config, warnings, session, theme, theme_warning, theme_name)
        };
        // 第二個以後的視窗：共用的部分（我的最愛、主題…）照讀，視窗自己的是還原的或新的
        if !win.primary {
            session.set_window_part(restore.unwrap_or_default());
            session.windows.clear();
        }
        // 隔離模式（效能、冒煙測試）固定用繁體中文，結果才可重現
        if isolated {
            config.language = zing_core::i18n::Lang::ZhTw;
            crate::offline::DISK.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        zing_core::i18n::set(config.language);
        crate::perf::mark("config");
        let gfx = Gfx::new(hwnd, dpi, &theme)?;
        crate::perf::mark("gfx");
        let (notifier, rx) = Notifier::new(hwnd);
        crate::hub::register(win.id, notifier.clone());
        let reporter = notifier.clone();
        zing_core::guard::set_reporter(move |m| reporter.status(m, true));
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        let pool = Pool::new(threads);
        let fileops = FileOps::new(crate::hub::Route { win: win.id, n: notifier.clone() }, !isolated);
        let icons = Icons::new(notifier.clone());
        let thumbs = crate::thumbs::Thumbs::new(notifier.clone(), crate::thumbs::cache_dir(isolated), crate::thumbs::custom_dir(isolated));
        thumbs.set_thumbnailers(config.thumbnailers.clone());
        let shell_host = ShellHost::new(notifier.clone(), hwnd);

        let mut favorites = config.favorites.clone();
        for f in &session.favorites {
            if !favorites.iter().any(|x| x.eq_ignore_ascii_case(f)) {
                favorites.push(f.clone());
            }
        }
        crate::model::order_favorites(&mut favorites, &session.favorite_order);
        let tree = Tree::build(&favorites, &drives());
        let mut app = App {
            hwnd,
            gfx,
            rules: theme.compiled_rules(),
            tree_side: config.layout.tree,
            tree_visible: session.tree_visible,
            batch: None,
            theme_name,
            side: None,
            menu: None,
            tip: None,
            bar_focus: None,
            menu_prepared: None,
            side_cursor: Default::default(),
            pending_shell_menu: None,
            menu_exts: None,
            cmdbar_images: Default::default(),
            scripts: Default::default(),
            ask: None,
            theme_watch: None,
            preview: crate::preview::Preview::new(session.preview_visible, session.preview_width.unwrap_or(360.0)),
            tree_width: session.tree_width.unwrap_or(theme.metrics.tree_width),
            cols: {
                let [m, t, s] = session.columns.unwrap_or([150.0, 120.0, 100.0]);
                [m, t, s, session.share_width.unwrap_or(140.0)]
            },
            theme,
            show_hidden: config.show_hidden,
            config,
            panes: Vec::new(),
            active_pane: 0,
            tree,
            tree_pool: None,
            drives: Default::default(),
            probes_enabled: false,
            tree_watch: None,
            vacating: Vacating::default(),
            terminal: None,
            terminal_last_height: crate::terminal::DEFAULT_HEIGHT,
            tree_dirty: Vec::new(),
            focus: Focus::List,
            favorites,
            pool,
            notifier,
            rx,
            fileops,
            jobs: Jobs::default(),
            sizes: FolderSizes::default(),
            folder_views: Default::default(),
            pending_exit: false,
            icons,
            thumbs,
            backdrops: Default::default(),
            glass: false,
            shell_host,
            next_tab_id: 1,
            status: None,
            title: String::new(),
            shown_tabs: Vec::new(),
            session_sent: None,
            session_pending: false,
            hover: Hit::None,
            press: None,
            activate_on_release: false,
            drag_sources: Default::default(),
            cut: Default::default(),
            cut_here: false,
            hash_cancel: None,
            #[cfg(feature = "smoke")]
            status_log: Default::default(),
            drop_hover: None,
            drop_tab: None,
            spring: None,
            edit: None,
            modal: None,
            palette: None,
            palette_recent: session.palette_recent.clone(),
            palette_open: None,
            filter_armed: false,
            jump: None,
            layout: Layout::default(),
            suppress_char: false,
            perf,
            isolated,
            update: Default::default(),
            default_app: None,
            shell_windows: None,
            welcome: None,
            confirm: None,
            index_features: None,
            index_note: None,
            update_state: None,
            update_check: Default::default(),
            banner_dismissed: false,
            banner_focus: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            side_return: None,
            crumb_menu: None,
            closed_tabs: Vec::new(),
            selecting_ops: Vec::new(),
            first_run,
            session,
            win,
            theme_from_hub: None,
            tab_insert: None,
            tab_hover_target: None,
            next_group_id: 1,
            closing: false,
        };

        // 起始分頁：效能測試固定從「此電腦」開始；否則依設定（startup）與命令列要開啟的資料夾
        use zing_core::startup::PaneTabs;
        let (start, active_pane) = if let Some(d) = smoke_dir {
            (vec![PaneTabs { tabs: vec![d], active: 0 }], 0)
        } else if app.perf.is_some() {
            (vec![PaneTabs { tabs: vec![String::new()], active: 0 }], 0)
        } else if !app.win.primary {
            // 還原的視窗照它的分頁；Ctrl+N 開的視窗只有要開的資料夾
            let panes: Vec<PaneTabs> =
                app.session.panes.iter().map(|p| PaneTabs { tabs: p.tabs.clone(), active: p.active }).collect();
            if panes.is_empty() {
                (vec![PaneTabs { tabs: vec![open.clone().unwrap_or_default()], active: 0 }], 0)
            } else {
                (panes, app.session.active_pane)
            }
        } else {
            let session: Vec<PaneTabs> =
                app.session.panes.iter().map(|p| PaneTabs { tabs: p.tabs.clone(), active: p.active }).collect();
            let home = std::env::var("USERPROFILE").unwrap_or_default();
            let c = &app.config;
            zing_core::startup::initial(c.startup, &c.start_tabs, &session, app.session.active_pane, &home, open.as_deref())
        };
        for (pi, pane) in start.into_iter().enumerate() {
            let mut tabs: Vec<Tab> = pane.tabs.into_iter().map(|p| app.new_tab(p)).collect();
            // 還原工作階段時帶回自訂的外觀（同一個位置、同一個資料夾的分頁才算）
            if let Some(saved) = app.session.panes.get(pi) {
                for (t, tab) in tabs.iter_mut().enumerate() {
                    if saved.tabs.get(t) == Some(&tab.path) {
                        tab.look = saved.look(t);
                    }
                }
            }
            let mut pane = Pane::new(tabs, pane.active);
            if let Some(saved) = app.session.panes.get(pi) {
                pane.groups = saved.groups.clone();
            }
            app.next_group_id = app.next_group_id.max(pane.groups.iter().map(|g| g.id + 1).max().unwrap_or(0));
            app.panes.push(pane);
            app.regroup(pi);
            for t in 0..app.panes[pi].tabs.len() {
                app.load(pi, t);
            }
        }
        if app.panes.is_empty() {
            let t = app.new_tab(String::new());
            app.panes.push(Pane::new(vec![t], 0));
            app.load(0, 0);
        }
        app.active_pane = active_pane.min(app.panes.len() - 1);
        app.sync_tree();
        if let Some(w) = warnings.into_iter().chain(theme_warning).next() {
            app.set_status(w, true);
        }
        Ok(app)
    }

    pub fn session_snapshot(&self) -> Session {
        Session {
            window: window::placement(self.hwnd),
            panes: self
                .panes
                .iter()
                .map(|p| settings::PaneState { groups: p.groups.clone(), ..settings::PaneState::of(p.tabs.iter().map(|t| (t.path.clone(), t.look.clone())), p.active) })
                .collect(),
            active_pane: self.active_pane,
            tree_visible: self.tree_visible,
            tree_width: Some(self.tree_width),
            preview_visible: self.preview.visible,
            theme: (self.theme_name != self.config.theme).then(|| self.theme_name.clone()),
            preview_width: Some(self.preview.width),
            columns: Some([self.cols[0], self.cols[1], self.cols[2]]),
            share_width: Some(self.cols[3]),
            favorites: self.session.favorites.clone(),
            favorite_order: self.session.favorite_order.clone(),
            palette_recent: self.palette_recent.clone(),
            recent_folders: self.session.recent_folders.clone(),
            workspaces: self.session.workspaces.clone(),
            pins: self.session.pins.clone(),
            windows: Vec::new(),
        }
    }

    /// 送出工作階段的快照，Hub 合併所有視窗後寫入 session.toml（不等待；隔離模式不送）
    pub fn save_session(&mut self) {
        self.send_session(self.session_snapshot());
    }

    fn send_session(&mut self, snap: Session) {
        if !self.isolated {
            crate::hub::snapshot(self.win.id, snap.clone());
        }
        self.session_sent = Some(snap);
    }

    /// 工作階段可能改變了（重繪、視窗移動）：停 `SESSION_DELAY_MS` 再比對，
    /// 連續的變動只比對一次；當掉時最多少掉這段時間的變更
    pub fn session_maybe_changed(&mut self) {
        if self.session_pending || self.closing {
            return;
        }
        self.session_pending = true;
        unsafe { SetTimer(Some(self.hwnd), TIMER_SESSION, SESSION_DELAY_MS, None) };
    }

    pub fn on_session_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SESSION);
        }
        self.session_pending = false;
        // 關閉中：關閉時已經送過（不是最後一個視窗時 Hub 會移除它，不能再送）
        if !self.closing {
            let snap = self.session_snapshot();
            if self.session_sent.as_ref() != Some(&snap) {
                self.send_session(snap);
            }
        }
    }

    /// 這個視窗開始關閉：回傳是不是最後一個（只算一次）
    pub fn begin_close(&mut self) -> bool {
        if std::mem::replace(&mut self.closing, true) {
            return false;
        }
        crate::hub::begin_close()
    }

    /// 使用者取消了關閉
    pub fn cancel_close(&mut self) {
        if std::mem::replace(&mut self.closing, false) {
            crate::hub::cancel_close();
        }
    }

    /// 共用的變更轉送給其他視窗
    pub fn broadcast(&self, shared: crate::hub::Shared) {
        crate::hub::broadcast(self.win.id, shared);
    }

    /// 上次開著的其他視窗（第一個視窗在第一幀之後；啟動時開啟「還原上次的分頁」才還原）
    pub fn restore_other_windows(&mut self) {
        if !self.win.primary || self.isolated || self.config.startup != zing_core::config::Startup::Session {
            return;
        }
        for w in std::mem::take(&mut self.session.windows) {
            crate::hub::open_window(crate::hub::WindowInit { restore: Some(w), inherit: Some(self.inherit_for_new_window()), ..Default::default() });
        }
    }

    /// 開新視窗（`window.new`，Ctrl+N）：目前的資料夾，位置比這個視窗往右下錯開
    pub fn open_new_window(&mut self, path: String) {
        let rect = window::placement(self.hwnd).map(|w| {
            let step = (32.0 * self.gfx.scale()) as i32;
            (w.x + step, w.y + step, w.w, w.h)
        });
        let (isolated, inherit) = (self.isolated, Some(self.inherit_for_new_window()));
        crate::hub::open_window(crate::hub::WindowInit { open: Some(path), rect, isolated, inherit, ..Default::default() });
    }

    /// 新視窗接手的：復原與重做的堆疊、進行中的作業
    pub fn inherit_for_new_window(&self) -> crate::hub::Inherit {
        let jobs = self
            .jobs
            .list
            .iter()
            .filter(|j| !j.is_finished())
            .map(|j| crate::jobs::JobInfo { id: j.id, title: j.title.clone(), glyph: j.glyph, ctl: j.ctl.clone() })
            .collect();
        crate::hub::Inherit { undo: self.undo_stack.clone(), redo: self.redo_stack.clone(), jobs, cut: self.cut.clone(), recent: self.session.recent_folders.clone(),
            workspaces: self.session.workspaces.clone(),
            pins: self.session.pins.clone(),
        }
    }

    /// 接手開這個視窗的視窗的復原堆疊與進行中的作業
    pub fn inherit(&mut self, inherit: crate::hub::Inherit) {
        self.undo_stack = inherit.undo;
        self.redo_stack = inherit.redo;
        self.cut = inherit.cut;
        self.session.recent_folders = inherit.recent;
        self.session.workspaces = inherit.workspaces;
        self.on_shared_pins(inherit.pins);
        for j in inherit.jobs {
            self.add_job(j);
        }
    }

    /// 我的最愛改變：記到工作階段、通知其他視窗
    fn favorites_changed(&mut self) {
        self.save_session();
        self.broadcast(crate::hub::Shared::Favorites {
            all: self.favorites.clone(),
            session: self.session.favorites.clone(),
            order: self.session.favorite_order.clone(),
        });
    }

    /// 檔案作業改變了這些資料夾（這個視窗的作業，或其他視窗轉送來的 `Shared::FilesChanged`）：
    /// 資料夾大小過時、樹狀列與分頁重新載入；`select`：作業結果要選取的項目（只在送出作業的視窗）
    fn on_dirs_changed(&mut self, dirs: &[String], select: Option<&crate::services::Select>) {
        for d in dirs {
            self.sizes.mark_stale(d);
            // 樹狀列：資料夾監看可能沒有涵蓋這個節點（收合中、超過監看數量），直接重新載入
            self.tree.invalidate(d);
            if self.tree.nodes.iter().any(|n| n.expanded && n.path.eq_ignore_ascii_case(d)) {
                self.load_tree(d.clone(), TreeLoad::Refresh);
            }
        }
        // 開在被刪除、移走的資料夾（或它裡面）的分頁
        self.apply_vacate(Vacating::check_under(dirs, &spots(&self.panes)));
        for p in 0..self.panes.len() {
            for t in 0..self.panes[p].tabs.len() {
                let tp = self.panes[p].tabs[t].path.clone();
                if !dirs.iter().any(|d| d.eq_ignore_ascii_case(&tp)) {
                    continue;
                }
                if let Some(s) = select
                    && s.dir.eq_ignore_ascii_case(&tp) && p == self.active_pane && t == self.panes[p].active {
                        self.panes[p].tabs[t].select_all_after_load(&s.names, s.rename);
                    }
                self.refresh(p, t);
            }
        }
    }

    /// 其他視窗的共用變更（不再轉送）
    fn on_shared(&mut self, shared: crate::hub::Shared) {
        use crate::hub::Shared;
        match shared {
            Shared::Pref { key, value } => {
                let old = self.config.clone();
                // 主題另外以 Shared::Theme 送來
                if self.config.set_pref(&key, &value).is_ok() {
                    self.apply_config(&old);
                }
            }
            Shared::Theme(name) => {
                if name != self.theme_name {
                    self.theme_from_hub = Some(name.clone());
                    self.load_theme_by_name(name);
                }
            }
            Shared::Favorites { all, session, order } => {
                self.favorites = all;
                self.session.favorites = session;
                self.session.favorite_order = order;
                self.rebuild_tree();
            }
            Shared::ConfigFiles => self.reload_config(false),
            Shared::JobAdded(info) => self.add_job(info),
            // 改名的資料夾已經由 `Msg::ResumeWatches` 換掉分頁的路徑
            Shared::FilesChanged { dirs } => self.on_dirs_changed(&dirs, None),
            Shared::Undo(event) => self.on_undo_event(event),
            Shared::FolderView { path, view, when } => self.folder_views.set(&path, view, when),
            Shared::Cut(marks) => self.on_shared_cut(marks),
            Shared::Recent(list) => self.on_shared_recent(list),
            Shared::Workspaces(list) => self.on_shared_workspaces(list),
            Shared::Pins(pins) => self.on_shared_pins(pins),
            #[cfg(feature = "smoke")]
            Shared::Probe(tx) => {
                self.layout = self.compute_layout();
                let strip_end = self.layout.panes.first().map(|p| {
                    let pt = self.client_to_screen(p.strip.r - 4.0, (p.strip.t + p.strip.b) / 2.0);
                    (pt.x, pt.y)
                });
                let _ = tx.send(crate::hub::Probe {
                    theme: self.theme_name.clone(),
                    favorites: self.favorites.clone(),
                    tab: self.tab().path.clone(),
                    tabs: self.panes.iter().map(|p| p.tabs.len()).sum(),
                    tab_insert: self.tab_insert,
                    strip_end,
                    jobs: self.jobs.list.iter().map(|j| j.id).collect(),
                    undo: self.undo_label().map(String::from),
                    pinned: self.tab().pinned,
                });
            }
        }
    }

    /// 載入完成的主題是不是其他視窗切換的（是就不再轉送）
    pub fn theme_loaded_from_hub(&mut self, name: &str) -> bool {
        if self.theme_from_hub.as_deref() == Some(name) {
            self.theme_from_hub = None;
            return true;
        }
        false
    }

    // ------------------------------------------------------------ 存取工具

    pub fn tab(&self) -> &Tab {
        self.panes[self.active_pane].tab()
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        self.panes[self.active_pane].tab_mut()
    }

    pub(crate) fn new_tab(&mut self, p: String) -> Tab {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let view = self.view_for(&p);
        Tab::new(id, p, view)
    }

    pub fn find_tab(&self, id: TabId) -> Option<(usize, usize)> {
        self.panes.iter().enumerate().find_map(|(p, pane)| pane.tabs.iter().position(|t| t.id == id).map(|t| (p, t)))
    }

    /// 視窗標題顯示目前資料夾（工作列與 Alt+Tab 看得到）
    pub fn update_title(&mut self) {
        let title = format!("{} - Zing Explore", self.tab().title());
        if title != self.title {
            let w = zing_core::text::wide_z(&title);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(self.hwnd, windows::core::PCWSTR(w.as_ptr()));
            }
            self.title = title;
        }
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error, Instant::now()));
        #[cfg(feature = "smoke")]
        if let Some((s, ..)) = &self.status {
            if self.status_log.len() >= 32 {
                self.status_log.pop_front();
            }
            self.status_log.push_back(s.clone());
        }
        unsafe { SetTimer(Some(self.hwnd), TIMER_STATUS, if error { 6000 } else { 3000 }, None) };
        self.invalidate();
    }

    /// 背景工作的消息（例：資料夾大小算完）：不蓋掉還顯示著的錯誤，使用者才來得及看到
    pub fn set_background_status(&mut self, text: impl Into<String>) {
        if !matches!(self.status, Some((_, true, _))) {
            self.set_status(text, false);
        }
    }

    pub fn clear_status(&mut self) {
        self.status = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_STATUS);
        }
        self.invalidate();
    }

    // ------------------------------------------------------------ 載入與導覽

    /// 開始載入分頁目前的路徑（取消先前的載入）
    pub(crate) fn load(&mut self, p: usize, t: usize) {
        let notifier = self.notifier.clone();
        let paused = self.vacating.blocks_watch(&self.panes[p].tabs[t].path);
        let tab = &mut self.panes[p].tabs[t];
        tab.set_pins(NameSet::new(self.session.pins.names(&tab.path)));
        let load = tab.begin_load();
        services::load_dir(&self.pool, &notifier, tab.id, load.generation, tab.path.clone(), tab.spec, load.cancel);
        if load.restart_watch {
            if paused {
                tab.unwatch();
            } else {
                tab.watch(&notifier);
            }
        }
    }

    /// 檢視模式改變後：縮圖檢視才監看子資料夾的內容（封面），監看的種類不符就重新開始
    pub fn sync_cover_watch(&mut self, p: usize, t: usize) {
        let notifier = self.notifier.clone();
        let tab = &mut self.panes[p].tabs[t];
        if tab.watch_kind_stale() {
            tab.watch(&notifier);
        }
    }

    /// 檔案作業開始：暫停 `vacated` 之下的分頁與樹狀列監看（Windows 拒絕移走底下有開啟中監看的資料夾）
    fn pause_watches(&mut self, vacated: Vec<String>) {
        let effects = self.vacating.pause(vacated, &spots(&self.panes));
        self.apply_vacate(effects);
    }

    /// 檔案作業結束：先換掉改名的分頁的路徑，再恢復 `vacated` 之下的監看（作業失敗、取消時分頁仍在原處，要重新監看）
    fn finish_vacating(&mut self, vacated: &[String], renamed: Option<&(String, String)>) {
        let renamed = renamed.map(|(old, new)| (old.as_str(), new.as_str()));
        let effects = self.vacating.finish(vacated, renamed, &spots(&self.panes));
        self.apply_vacate(effects);
    }

    /// 執行 `Vacating` 的決定
    fn apply_vacate(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Unwatch((p, t)) => self.panes[p].tabs[t].unwatch(),
                Effect::Watch((p, t)) => {
                    let notifier = self.notifier.clone();
                    let tab = &mut self.panes[p].tabs[t];
                    if tab.watcher.is_none() {
                        tab.watch(&notifier);
                    }
                }
                Effect::Renamed { at: (p, t), path } => {
                    // 同一個資料夾換了名字：保留內容與選取
                    self.panes[p].tabs[t].path = path;
                    if p == self.active_pane && t == self.panes[p].active {
                        self.sync_tree();
                    }
                    self.load(p, t);
                }
                Effect::Gone { at: (p, t), path } => {
                    if t == self.panes[p].active {
                        self.navigate(p, path, false);
                    } else {
                        self.retarget_tab(p, t, path);
                    }
                }
                Effect::Check(path) => services::check_gone(&self.pool, &self.notifier, path),
                Effect::SyncTreeWatch => self.sync_tree_watch(),
            }
        }
    }

    pub fn navigate(&mut self, p: usize, target: String, record: bool) {
        let target = path::normalize(&target);
        let tab = self.panes[p].tab_mut();
        if record && !target.eq_ignore_ascii_case(&tab.path) {
            let old = std::mem::take(&mut tab.path);
            tab.back.push(old);
            tab.forward.clear();
        }
        let t = self.panes[p].active;
        self.retarget_tab(p, t, target);
        if p == self.active_pane {
            self.sync_tree();
        }
        if self.scripts.on_navigate {
            let (ctx, n) = (self.script_ctx(), self.notifier.clone());
            let path = self.panes[p].tabs[t].path.clone();
            self.scripts.navigate(&n, &path, ctx);
        }
        self.invalidate();
    }

    /// 分頁換到另一個資料夾（不記進上一頁）：套用那個資料夾記住的檢視、清空內容、重新載入
    fn retarget_tab(&mut self, p: usize, t: usize, target: String) {
        let view = self.view_for(&target);
        let tab = &mut self.panes[p].tabs[t];
        // 套用這個資料夾記住的排序方式
        tab.spec = view.sort;
        tab.mode = view.mode;
        tab.thumb = view.thumb;
        tab.path = target;
        tab.reset_contents();
        tab.watcher = None;
        tab.size_cancel = crate::sizes::new_cancel(&tab.size_cancel);
        self.load(p, t);
    }

    pub(crate) fn refresh(&mut self, p: usize, t: usize) {
        if self.panes[p].tabs[t].begin_refresh() {
            self.load(p, t);
        }
    }

    pub fn go_back(&mut self) {
        let p = self.active_pane;
        let tab = self.tab_mut();
        if let Some(prev) = tab.back.pop() {
            let cur = std::mem::take(&mut tab.path);
            tab.forward.push(cur.clone());
            self.navigate(p, prev, false);
            self.tab_mut().select_after_load(path::file_name(&cur).to_string(), false);
        }
    }

    pub fn go_forward(&mut self) {
        let p = self.active_pane;
        let tab = self.tab_mut();
        if let Some(next) = tab.forward.pop() {
            let cur = std::mem::take(&mut tab.path);
            tab.back.push(cur);
            self.navigate(p, next, false);
        }
    }

    pub fn go_up(&mut self) {
        let cur = self.tab().path.clone();
        if let Some(parent) = path::parent(&cur) {
            let p = self.active_pane;
            self.navigate(p, parent, true);
            // 回到上一層時選取剛剛所在的資料夾
            let name = if path::is_root(&cur) { cur.clone() } else { path::file_name(&cur).to_string() };
            self.tab_mut().select_after_load(name, false);
        }
    }

    /// 開啟焦點項目：資料夾就進入，檔案交給系統開啟
    pub fn open_focused(&mut self) {
        if self.focus == Focus::Tree {
            self.open_tree_node(self.tree.focus);
            return;
        }
        let tab = self.tab();
        let Some(e) = tab.focused_entry() else { return };
        // 壓縮檔像資料夾一樣進入（壓縮檔裡的壓縮檔要先解出來）
        let archive = zing_core::archive::is_archive_name(&tab.listing.name_string(e));
        if archive && !tab.listing.entries[e].is_dir() && zing_core::archive::is_inside(&tab.path) {
            let file = tab.full_path(e);
            return self.open_nested_archive(file);
        }
        if tab.listing.entries[e].is_dir() || archive {
            let p = self.active_pane;
            let target = tab.full_path(e);
            self.navigate(p, target, true);
            return;
        }
        let files: Vec<String> = tab
            .targets()
            .into_iter()
            .filter(|&i| !tab.listing.entries[i].is_dir())
            .take(16)
            .map(|i| tab.full_path(i))
            .collect();
        let dir = tab.path.clone();
        for f in files {
            services::launch(&self.notifier, f, None, Some(dir.clone()), None, services::Show::Normal);
        }
    }

    pub fn open_tree_node(&mut self, i: usize) {
        let Some(n) = self.tree.nodes.get(i) else { return };
        if matches!(n.kind, crate::model::NodeKind::FavRoot) {
            return;
        }
        let target = n.path.clone();
        let p = self.active_pane;
        self.navigate(p, target, true);
    }

    pub fn toggle_tree_node(&mut self, i: usize) {
        if i >= self.tree.nodes.len() {
            return;
        }
        if self.tree.nodes[i].expanded {
            self.tree.collapse(i);
        } else {
            match self.tree.begin_expand(i) {
                Expand::Load(p) => self.load_tree(p, TreeLoad::Expand),
                // 以預先載入的內容立即展開；內容放了一陣子時在背景重新確認
                Expand::Done { path, stale: true } => self.load_tree(path, TreeLoad::Refresh),
                Expand::Done { .. } | Expand::No => {}
            }
        }
        self.invalidate();
    }

    /// 網址列「›」：在背景列出那一層的子資料夾，回來後開啟選單
    pub fn open_crumb_menu(&mut self, folder: String) {
        self.crumb_menu = Some(folder.clone());
        services::crumb_folders(&self.pool, &self.notifier, folder, self.show_hidden, !self.isolated);
    }

    /// 子資料夾的選單：目前路徑經過的那一個打勾；還在同一個資料夾、「›」還在才開啟
    pub fn on_crumb_folders(&mut self, folder: String, names: Vec<String>) {
        if self.crumb_menu.as_deref() != Some(folder.as_str()) {
            return;
        }
        self.crumb_menu = None;
        self.layout = self.compute_layout();
        let Some(anchor) = self.layout.crumb_menus.iter().find(|(_, p)| *p == folder).map(|(r, _)| *r) else { return };
        let current = self.tab().path.to_lowercase();
        let mut items: Vec<MenuItem> = names
            .into_iter()
            .map(|name| {
                let child = zing_core::path::join(&folder, &name);
                let lower = child.to_lowercase();
                let on_path = current == lower || current.starts_with(&format!("{}\\", lower.trim_end_matches('\\')));
                MenuItem { checked: on_path, ..MenuItem::new(name, Action::Go(child)) }
            })
            .collect();
        if items.is_empty() {
            items.push(MenuItem { enabled: false, ..MenuItem::new(tr!("沒有子資料夾"), Action::None) });
        }
        self.open_menu(items, anchor);
    }

    fn load_tree(&mut self, path: String, kind: TreeLoad) {
        let use_index = !self.isolated;
        let show_hidden = self.show_hidden;
        // 使用者展開走一般的工作池（不排在預先載入後面）
        let pool = match kind {
            TreeLoad::Probe => self.tree_pool.get_or_insert_with(|| Pool::background(2, "zing-tree")),
            _ => &self.pool,
        };
        services::tree_children(pool, &self.notifier, path, show_hidden, use_index, kind);
    }

    /// 繪製前：樹狀列可見範圍內還沒預先載入的節點送出預先載入（第一幀之後才開始）
    pub fn schedule_tree_probes(&mut self) {
        if !self.probes_enabled {
            return;
        }
        let Some(tr) = self.layout.tree else { return };
        let rh = self.row_h();
        let first = (self.tree.scroll / rh).floor().max(0.0) as usize;
        // 多取幾列，捲動時下一批已經準備好
        let count = (tr.h() / rh).ceil() as usize + 8;
        for path in self.tree.take_probes(first.saturating_sub(4), count + 4) {
            self.load_tree(path, TreeLoad::Probe);
        }
        self.sync_tree_watch();
    }

    /// 監看展開中的節點（資料夾監看只看清單中的資料夾，樹狀列的子資料夾要另外看）
    fn sync_tree_watch(&mut self) {
        let dirs: Vec<&str> = self
            .tree
            .nodes
            .iter()
            .filter(|n| n.expanded && !n.path.is_empty() && !self.vacating.blocks_watch(&n.path))
            .map(|n| n.path.as_str())
            .collect();
        if dirs.is_empty() && self.tree_watch.is_none() {
            return;
        }
        if self.tree_watch.is_none() {
            self.tree_watch = services::TreeWatch::new(&self.notifier);
        }
        if let Some(w) = &mut self.tree_watch {
            w.set(&dirs);
        }
    }

    pub fn on_tree_dir_changed(&mut self, path: String) {
        if !self.tree_dirty.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
            self.tree_dirty.push(path);
        }
        unsafe { SetTimer(Some(self.hwnd), TIMER_TREE_REFRESH, 250, None) };
    }

    pub fn on_tree_refresh_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TREE_REFRESH);
        }
        let dirty = std::mem::take(&mut self.tree_dirty);
        // 子資料夾有刪除或改名：開在它們裡面的分頁可能已不存在（資料夾監看看不到自己被刪除或改名）
        self.apply_vacate(Vacating::check_under(&dirty, &spots(&self.panes)));
        for path in dirty {
            if self.tree.nodes.iter().any(|n| n.expanded && n.path.eq_ignore_ascii_case(&path)) {
                self.load_tree(path, TreeLoad::Refresh);
            }
        }
    }

    /// 分頁的資料夾已不存在：開在它（或它裡面）的分頁都移到仍存在的上層（檔案作業還在移走它時不理會，見 vacate.rs）
    fn on_folder_gone(&mut self, gone: &str, existing: String) {
        let effects = self.vacating.folder_gone(gone, &existing, &spots(&self.panes));
        let moved = !effects.is_empty();
        self.apply_vacate(effects);
        if moved {
            let up = if existing.is_empty() { tr!("此電腦").to_string() } else { existing };
            self.set_status(tr!("資料夾已不存在，移到 {up}：{gone}", up, gone), false);
        }
    }

    /// 樹狀列展開到目前資料夾
    pub fn sync_tree(&mut self) {
        self.tree.reveal = Some(self.tab().path.clone());
        self.step_tree_reveal();
    }

    fn step_tree_reveal(&mut self) {
        match self.tree.step_reveal() {
            Reveal::Load(p) => self.load_tree(p, TreeLoad::Expand),
            Reveal::Done(Some(i)) => {
                self.tree.focus = i;
                self.ensure_tree_visible(i);
            }
            Reveal::Done(None) => {}
        }
    }

    pub fn ensure_tree_visible(&mut self, i: usize) {
        let Some(tr) = self.layout.tree else { return };
        let rh = self.row_h();
        let y = i as f32 * rh;
        if y < self.tree.scroll {
            self.tree.scroll = y;
        } else if y + rh + 8.0 > self.tree.scroll + tr.h() {
            self.tree.scroll = y + rh + 8.0 - tr.h();
        }
        self.tree.scroll = self.tree.scroll.clamp(0.0, self.tree_max_scroll(tr.h()));
    }

    pub fn ensure_visible(&mut self, p: usize) {
        let list = self.layout.panes.get(p).map(|pl| pl.list);
        let list_h = list.map_or(400.0, |l| l.h());
        let max = self.max_scroll(p, list_h);
        let focus = self.panes[p].tab().focus;
        // 清單：一列；縮圖：一格
        let (y, h) = match list.and_then(|l| self.grid(p, l)) {
            Some(g) => {
                let c = g.cell(focus);
                (c.y, c.h)
            }
            None => (focus as f32 * self.row_h(), self.row_h()),
        };
        let tab = self.panes[p].tab_mut();
        if y < tab.scroll {
            tab.scroll = y;
        } else if y + h > tab.scroll + list_h {
            tab.scroll = y + h - list_h;
        }
        tab.scroll = tab.scroll.clamp(0.0, max);
    }

    /// 捲到看得見選取的項目：放得下就全部，放不下時從第一個開始；焦點在第一個
    fn reveal_selection(&mut self, p: usize) {
        let tab = self.panes[p].tab_mut();
        let first = tab.focus;
        if let Some(last) = (first..tab.view.len()).rev().find(|&i| tab.is_selected_view(i)) {
            tab.focus = last;
            self.ensure_visible(p);
            self.panes[p].tab_mut().focus = first;
        }
        self.ensure_visible(p);
    }

    pub fn set_sort(&mut self, key: SortKey, ascending: Option<bool>) {
        let tab = self.tab_mut();
        let asc = ascending.unwrap_or(if tab.spec.key == key { !tab.spec.ascending } else { key == SortKey::Name });
        tab.spec = SortSpec { key, ascending: asc };
        let (p, t) = (self.active_pane, self.panes[self.active_pane].active);
        self.remember_view(p, t);
        self.resort(p, t);
        self.ensure_visible(p);
        self.invalidate();
    }

    /// 依分頁目前的排序方式重新排序（大量項目交給背景）
    pub fn resort(&mut self, p: usize, t: usize) {
        let show_hidden = self.show_hidden;
        let tab = &mut self.panes[p].tabs[t];
        if tab.listing.len() <= INLINE_SORT_LIMIT {
            tab.sorted = sorted_order(&tab.listing, tab.spec);
            tab.rebuild_view(show_hidden);
        } else {
            let (id, generation, listing, spec) = (tab.id, tab.generation(), tab.listing.clone(), tab.spec);
            services::sort_job(&self.pool, &self.notifier, id, generation, listing, spec);
        }
        self.invalidate();
    }

    fn sizes_dirty(&mut self, path_key: String) {
        self.sizes.mark_dirty(path_key);
    }

    pub fn set_filter(&mut self, text: String) {
        let show_hidden = self.show_hidden;
        self.tab_mut().set_filter(text, show_hidden);
        self.invalidate();
    }

    // ------------------------------------------------------------ 背景結果

    pub fn process_notifications(&mut self) {
        self.notifier.acknowledge();
        while let Ok(msg) = self.rx.try_recv() {
            self.on_service_msg(msg);
        }
        self.apply_size_updates();
        self.invalidate();
    }

    pub(crate) fn on_service_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Listing { tab, generation, listing, sorted, done } => {
                let Some((p, t)) = self.find_tab(tab) else { return };
                let show_hidden = self.show_hidden;
                let is_active = p == self.active_pane && t == self.panes[p].active;
                let first = !self.panes[p].tabs[t].shown();
                let listed = self.panes[p].tabs[t].accept_listing(generation, listing, sorted, done, show_hidden);
                if listed == Listed::Ignored {
                    return;
                }
                if let Listed::Done { selected, refresh } = listed {
                    if first && is_active {
                        let path = self.panes[p].tabs[t].path.clone();
                        self.remember_folder(&path);
                    }
                    // 已知的資料夾大小寫進新清單；設定為自動時計算
                    let path_key = crate::sizes::key(&self.panes[p].tabs[t].path);
                    if self.sizes.has_parent(&path_key) {
                        self.sizes_dirty(path_key);
                    }
                    self.folder_sizes_on_enter(p, t);
                    if self.panes[p].tabs[t].path.is_empty() {
                        self.query_listed_drives(p, t);
                    }
                    if let Some(rename) = selected {
                        if t == self.panes[p].active {
                            self.reveal_selection(p);
                        }
                        if rename && is_active {
                            self.start_rename();
                        }
                    }
                    // 初次載入途中資料夾有變更：再重新整理一次
                    if refresh {
                        self.refresh(p, t);
                    }
                }
                if is_active
                    && let Some(perf) = &mut self.perf {
                        perf.on_listing(self.panes[p].tabs[t].view.len(), done);
                    }
            }
            Msg::Cached { tab, generation, listing, sorted, seen, offline } => {
                let show_hidden = self.show_hidden;
                if let Some((p, t)) = self.find_tab(tab)
                    && self.panes[p].tabs[t].accept_cached(generation, listing, sorted, crate::model::Offline { seen, confirmed: offline }, show_hidden)
                {
                    self.invalidate();
                }
            }
            Msg::ListingError { tab, generation, error, gone } => {
                if let Some((p, t)) = self.find_tab(tab)
                    && let Failed::Gone(existing) = self.panes[p].tabs[t].listing_failed(generation, error, gone)
                {
                    let path = self.panes[p].tabs[t].path.clone();
                    self.on_folder_gone(&path, existing);
                }
            }
            Msg::FolderGone { path, existing } => self.on_folder_gone(&path, existing),
            Msg::Sorted { tab, generation, spec, sorted } => {
                if let Some((p, t)) = self.find_tab(tab) {
                    let show_hidden = self.show_hidden;
                    self.panes[p].tabs[t].accept_sorted(generation, spec, sorted, show_hidden);
                }
            }
            Msg::TreeDirChanged(path) => self.on_tree_dir_changed(path),
            Msg::SearchResults { generation, result } => self.on_search_results(generation, result),
            // 顯示隱藏檔案改變前送出的預先載入：節點已重設、新的請求在途中，不能被舊結果填上
            Msg::TreeChildren { kind: TreeLoad::Probe | TreeLoad::Refresh, show_hidden, .. } if show_hidden != self.show_hidden => {}
            Msg::TreeChildren { path, children, kind, .. } => match kind {
                TreeLoad::Probe => self.tree.set_probe(&path, children),
                TreeLoad::Refresh => {
                    if let Some(c) = children {
                        self.tree.reconcile(&path, c);
                    }
                }
                TreeLoad::Expand => {
                    let empty = || Children::new(Vec::new(), Vec::new());
                    self.tree.insert_children(&path, children.unwrap_or_else(empty));
                    if self.tree.reveal.is_some() {
                        self.step_tree_reveal();
                    }
                }
            },
            Msg::DirChanged { tab, generation } => {
                if let Some((p, t)) = self.find_tab(tab) {
                    let tab = &mut self.panes[p].tabs[t];
                    if tab.dir_changed(generation) {
                        self.sizes.mark_stale(&tab.path);
                        // 合併短時間內的大量變更
                        unsafe { SetTimer(Some(self.hwnd), TIMER_REFRESH, 250, None) };
                    }
                }
            }
            Msg::CoversChanged { tab, generation, folders } => {
                if let Some((p, t)) = self.find_tab(tab) {
                    let tab = &self.panes[p].tabs[t];
                    if tab.is_current_watch(generation) {
                        let folders = folders.unwrap_or_else(|| {
                            (0..tab.listing.len()).filter(|&e| tab.listing.entries[e].is_dir()).map(|e| tab.listing.name_string(e)).collect()
                        });
                        for f in folders {
                            self.thumbs.forget(&path::join(&tab.path, &f));
                        }
                        self.invalidate();
                    }
                }
            }
            Msg::FileOpDone { dirs, error, select, renamed, relocated, origin, undo, job } => {
                let select = self.op_select(job, select);
                self.notify_job_done(job);
                if let Some(e) = error {
                    self.set_status(e, true);
                }
                self.record_undo(origin, undo.map(|u| *u));
                // 分頁的路徑與監看已由 `Msg::ResumeWatches` 處理
                if let Some((old, new)) = &renamed {
                    self.rename_favorites(old, new);
                }
                self.relocate_pins(&relocated, &dirs);
                self.broadcast(crate::hub::Shared::FilesChanged { dirs: dirs.clone() });
                self.on_dirs_changed(&dirs, select.as_ref());
                self.compare_after_op(&dirs);
            }
            Msg::PauseWatches { paths, ack } => {
                self.pause_watches(paths);
                let _ = ack.send(crate::hub::PauseAck::Paused);
            }
            Msg::ResumeWatches { paths, renamed } => self.finish_vacating(&paths, renamed.as_ref()),
            Msg::TabHover(screen) => self.on_tab_hover(screen),
            Msg::TabDrop(drop) => self.on_tab_drop(*drop),
            Msg::Status { text, error } => self.set_status(text, error),
            Msg::Icon { id, pixels } => self.icons.store(id, pixels),
            Msg::MenuRename => self.start_rename(),
            Msg::CompareProgress { generation, scanned } => self.on_compare_progress(generation, scanned),
            Msg::TerminalReady { generation, started } => self.on_terminal_ready(generation, *started),
            Msg::TerminalOutput { generation } => self.on_terminal_output(generation),
            Msg::TerminalExited { generation } => self.on_terminal_exited(generation),
            Msg::TerminalFailed { generation, error } => self.on_terminal_failed(generation, error),
            Msg::TerminalPaste(text) => self.terminal_send_text(&text),
            Msg::CompareDone { generation, result } => self.on_compare_done(generation, result),
            Msg::CompareContent { generation, same } => self.on_compare_content(generation, same),
            Msg::DragPidls { id, paths, pidls } => {
                if let Some(Press::DragOut { id: d, copy_only }) = self.press
                    && d == id
                {
                    self.press = None;
                    unsafe {
                        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                    }
                    if let Some(pidls) = pidls {
                        self.drag_sources = crate::input::DragSources::new(paths);
                        self.modal = Some(Modal::DragOut { pidls, copy_only });
                    }
                }
            }
            Msg::MenuExtra { id, target } => self.on_menu_extra(id, target),
            Msg::MenuExtensions { items, folder, menus, hidden } => self.menu_exts = Some(crate::ctxmenu::MenuExts { items, folder, menus, hidden }),
            Msg::Job { id, event } => self.on_job_event(id, event),
            Msg::FolderSize { parent, name, size, done } => self.on_folder_size(parent, name, size, done),
            Msg::FolderSizesLoaded(lines) => self.on_size_cache_loaded(lines),
            Msg::FolderViewsLoaded(v) => self.on_folder_views_loaded(v),
            Msg::Preview { generation, loaded } => self.on_preview_loaded(generation, *loaded),
            Msg::PreviewHost { generation, ok } => self.on_preview_host(generation, ok),
            Msg::ScriptRun(invs) => {
                for inv in invs {
                    if let Err(e) = self.run(&inv) {
                        self.set_status(e, true);
                    }
                }
                self.invalidate();
            }
            Msg::ScriptExec(script) => self.exec(&script),
            Msg::ScriptAsk { prompt, default, reply } => self.open_ask(prompt, default, AskReply::Script(reply)),
            Msg::ScriptPickFolder { title, default, reply } => self.open_pick_folder(title, default, reply),
            Msg::ScriptClipboard { text, reply } => {
                self.shell_host.submit(ShellJob::SetText { text, status: String::new(), reply: Some(reply) })
            }
            Msg::ScriptsLoaded(l) => self.on_scripts_loaded(l),
            Msg::Thumb { id, thumb } => {
                self.thumbs.store(id, thumb);
                self.invalidate();
            }
            Msg::ThumbCustom { path: p, set, result } => {
                match result {
                    Ok(()) => {
                        self.thumbs.forget(&p);
                        let name = path::file_name(&p);
                        self.set_status(if set { tr!("已設定縮圖：{name}", name) } else { tr!("已移除自訂縮圖：{name}", name) }, false);
                    }
                    Err(e) => self.set_status(tr!("無法設定縮圖：{e}", e), true),
                }
                self.invalidate();
            }
            Msg::IndexSizes { parent, result } => self.on_index_sizes(parent, result),
            Msg::IndexAction { text, error, changed } => self.on_index_action(text, error, changed),
            Msg::IndexOutdated { installed } => self.on_index_outdated(installed),
            Msg::IndexFeatures(f) => self.on_index_features(f),
            Msg::IndexStatus { text, error } => self.on_index_status(text, error),
            Msg::ScriptsChanged => self.on_scripts_changed(),
            Msg::CrumbFolders { folder, names } => self.on_crumb_folders(folder, names),
            Msg::UpdateChecked { state, error, manual } => self.on_update_checked(*state, error, manual),
            Msg::OtherProjects(list) => self.on_other_projects(list),
            Msg::UpdateProgress { percent } => self.on_update_progress(percent),
            Msg::UpdateInstalled(result) => self.on_update_installed(result),
            Msg::DefaultApp { result, toggled } => self.on_default_app(result, toggled),
            Msg::ShellOpen(path) => self.open_folder(path),
            Msg::ShellSelect { path, rename } => self.select_from_outside(path, rename),
            Msg::DriveInfo { root, info } => {
                self.drives.store(&root, info);
                self.invalidate();
            }
            Msg::Paste { sources, dest, cut } => self.submit_op(FileOp::Transfer { sources, dest, mov: cut }),
            Msg::CutMarked { paths } => self.on_cut_marked(&paths),
            Msg::CutCleared => self.clear_cut(),
            Msg::PasteData { dest, stem, ext, data } => self.submit_op(FileOp::NewFileWith { dir: dest, stem, ext, data: std::sync::Arc::new(data) }),
            Msg::CopyText { text, status } => self.shell_host.submit(ShellJob::SetText { text, status, reply: None }),
            Msg::ConfigLoaded { mut config, theme, warnings } => {
                if self.isolated {
                    config.language = self.config.language;
                }
                let old = std::mem::replace(&mut self.config, *config);
                self.apply_config(&old);
                match (&theme, warnings.into_iter().next()) {
                    (_, Some(w)) => self.set_status(w, true),
                    // 其他視窗改了快速鍵、命令列：主題不變、不顯示訊息
                    (None, None) => {}
                    (Some(_), None) => self.set_status(tr!("已重新載入設定"), false),
                }
                // 重新載入設定時以設定檔的主題為準
                if let Some(theme) = theme {
                    self.theme_name = self.config.theme.clone();
                    self.apply_theme(theme);
                }
            }
            Msg::Shared(shared) => self.on_shared(shared),
            Msg::CloseWindow => window::close(self.hwnd),
            Msg::ThemeLoaded { name, result } => self.on_theme_loaded(name, result),
            Msg::ThemeSaved { name, result } => self.on_theme_saved(name, result),
            Msg::ThemeFileTime { name, mtime } => self.on_theme_file_time(name, mtime),
            Msg::ThemeImport(result) => self.on_theme_import(result),
            Msg::ThemeImageCopied { field, result } => self.on_theme_image_copied(field, result),
            Msg::BackdropLoaded { key, pixels } => self.on_backdrop_loaded(key, pixels),
            Msg::UserThemes(themes) => self.on_user_themes(themes),
            Msg::SlowMenuExts(list) => self.on_slow_menu_exts(list),
            Msg::NestedArchive { from, file } => self.on_nested_archive(&from, file),
            Msg::Fonts(fonts) => self.on_fonts(fonts),
            Msg::CmdBarImage { path, pixels } => self.on_cmdbar_image(path, pixels),
            Msg::AddressResolved { pane, target, normalized, is_dir, cwd } => {
                if is_dir && pane < self.panes.len() {
                    self.navigate(pane, normalized, true);
                } else {
                    // 不是資料夾：交給系統開啟（檔案、網址、程式名稱都可以）
                    services::launch(&self.notifier, target, None, Some(cwd), None, services::Show::Normal);
                }
            }
        }
    }

    pub fn on_refresh_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_REFRESH);
        }
        for p in 0..self.panes.len() {
            for t in 0..self.panes[p].tabs.len() {
                if self.panes[p].tabs[t].refresh_due() {
                    self.refresh(p, t);
                }
            }
        }
    }

    // ------------------------------------------------------------ 主題

    pub fn apply_theme(&mut self, theme: Theme) {
        self.rules = theme.compiled_rules();
        let _ = self.gfx.apply_theme(&theme);
        self.theme = theme;
        apply_window_theme(self.hwnd, &self.theme);
        window::refresh_edit_style(self);
        self.invalidate();
    }

    /// 在背景重新讀取設定（`with_theme`：連同設定檔的主題），完成後以 Msg::ConfigLoaded 套用
    pub fn reload_config(&mut self, with_theme: bool) {
        let n = self.notifier.clone();
        self.pool.spawn(move || {
            let (config, mut warnings) = settings::load_config();
            let theme = with_theme.then(|| {
                let (theme, warn) = settings::resolve_theme(&config.theme);
                warnings.extend(warn);
                theme
            });
            n.send(Msg::ConfigLoaded { config: Box::new(config), theme, warnings });
        });
    }

    // ------------------------------------------------------------ 命令

    /// 執行命令腳本（快速鍵、按鈕、選單都經由這裡）
    pub fn exec(&mut self, script: &str) {
        self.exec_with(script, Vec::new());
    }

    /// `answers`：已回答的 `{ask:提示}`（提示, 答案）。還有沒回答的就先顯示輸入框，回答後再執行（Esc 取消整個腳本）；
    /// 同樣的提示只問一次
    pub fn exec_with(&mut self, script: &str, answers: Vec<(String, String)>) {
        let mut missing: Option<String> = None;
        let parsed = {
            let mut vars = |name: &str, param: Option<&str>| {
                if name != "ask" {
                    return self.variable(name, param);
                }
                let prompt = param.filter(|p| !p.trim().is_empty()).unwrap_or(tr!("輸入")).to_string();
                match answers.iter().find(|(p, _)| *p == prompt) {
                    Some((_, a)) => Ok(Some(vec![a.clone()])),
                    None => {
                        missing.get_or_insert(prompt);
                        Ok(Some(vec![String::new()]))
                    }
                }
            };
            command::parse(script, &mut vars)
        };
        if parsed.is_ok()
            && let Some(prompt) = missing
        {
            self.open_ask(prompt, String::new(), AskReply::Command { script: script.to_string(), answers });
            return;
        }
        match parsed {
            Ok(invocations) => {
                for inv in invocations {
                    if let Err(e) = self.run(&inv) {
                        self.set_status(e, true);
                        break;
                    }
                }
            }
            Err(e) => self.set_status(e, true),
        }
        self.invalidate();
    }

    fn variable(&self, name: &str, param: Option<&str>) -> Result<Option<Vec<String>>, String> {
        let tab = self.tab();
        let focused = tab.focused_entry();
        let one = |s: String| Ok(Some(vec![s]));
        match name {
            "sel" => Ok(Some(tab.target_paths())),
            "selnames" => Ok(Some(tab.targets().into_iter().map(|i| tab.listing.name_string(i)).collect())),
            "path" => one(tab.path.clone()),
            "dest" => match self.dest_path() {
                Some(d) => one(d),
                None => Err(tr!("沒有目標窗格：先用 Ctrl+\\ 分割窗格").into()),
            },
            "file" => one(focused.map(|i| tab.full_path(i)).unwrap_or_default()),
            "name" => one(focused.map(|i| tab.listing.name_string(i)).unwrap_or_default()),
            "stem" | "ext" => {
                let n = focused.map(|i| tab.listing.name_string(i)).unwrap_or_default();
                let (stem, ext) = match n.rfind('.') {
                    Some(k) if k > 0 => (n[..k].to_string(), n[k + 1..].to_string()),
                    _ => (n, String::new()),
                };
                one(if name == "stem" { stem } else { ext })
            }
            "date" => one(format_now(param.unwrap_or("%Y-%m-%d"))),
            _ => Ok(None),
        }
    }

    /// 另一個窗格（目前窗格的下一個）的路徑
    fn dest_path(&self) -> Option<String> {
        if self.panes.len() < 2 {
            return None;
        }
        Some(self.panes[(self.active_pane + 1) % self.panes.len()].tab().path.clone())
    }

    fn run(&mut self, inv: &Invocation) -> Result<(), String> {
        let Some(cmd) = Cmd::parse(&inv.name) else {
            // Lua 腳本定義的命令（全域函式）
            let other = inv.name.as_str();
            if !self.scripts.has(other) {
                return Err(tr!("未知命令：{other}", other));
            }
            let ctx = self.script_ctx();
            let n = self.notifier.clone();
            self.scripts.call(&n, other, ctx);
            return Ok(());
        };
        let p = self.active_pane;
        match cmd {
            Cmd::NavBack => self.go_back(),
            Cmd::NavForward => self.go_forward(),
            Cmd::NavUp => self.go_up(),
            Cmd::NavOpen => self.open_focused(),
            Cmd::NavRefresh => {
                let t = self.panes[p].active;
                self.refresh(p, t);
            }
            Cmd::NavHome => self.navigate(p, std::env::var("USERPROFILE").unwrap_or_default(), true),
            Cmd::NavGoto => {
                let target = inv.flag("path").or_else(|| inv.positional().next()).ok_or(tr!("nav.goto 需要路徑"))?;
                self.navigate(p, target.to_string(), true);
            }
            Cmd::AddressEdit => window::begin_address_edit(self),
            Cmd::NavRecent => self.open_recent_menu(),
            Cmd::PaletteOpen => self.open_palette(),
            Cmd::SearchOpen => self.open_search(),
            Cmd::KeysEdit => self.open_keys_panel(),
            Cmd::FolderCompare => self.open_compare(),
            Cmd::TerminalToggle => self.toggle_terminal(),
            Cmd::TerminalCd => self.terminal_cd(),
            Cmd::TerminalCopy => {
                self.terminal_copy();
            }
            Cmd::TerminalPaste => self.terminal_paste(),
            Cmd::SettingsOpen => self.open_settings(),
            Cmd::CmdbarEdit => self.open_cmdbar_editor(),
            Cmd::CmdbarHide => {
                if let Some(i) = zing_core::prefs::PREFS.iter().position(|p| p.key == "command_bar.visible") {
                    self.set_pref(i, "false".into());
                    self.set_status(tr!("已隱藏命令列；可在設定頁重新顯示"), false);
                }
            }
            Cmd::JobsToggle => self.jobs_toggle(),
            Cmd::JobsClear => self.jobs_clear(),
            Cmd::FileCopy | Cmd::FileCut => {
                let paths = self.command_paths();
                if paths.is_empty() {
                    return Ok(());
                }
                let cut = cmd == Cmd::FileCut;
                self.shell_host.submit(ShellJob::SetClipboard { paths, cut });
            }
            Cmd::FilePaste => {
                // 焦點在樹狀列：貼到焦點節點的資料夾
                let dest = match self.tree_command_target() {
                    Some((_, p)) => p,
                    None => self.tab().path.clone(),
                };
                if dest.is_empty() {
                    return Err(tr!("無法貼到「此電腦」").into());
                }
                self.shell_host.submit(ShellJob::Paste { dest });
            }
            Cmd::FileDelete => {
                let permanent = inv.has("permanent");
                match self.tree_command_target() {
                    // 樹狀列：我的最愛只從我的最愛移除，磁碟機不能刪除
                    Some((NodeKind::Favorite, p)) => self.remove_favorite(&p)?,
                    Some((NodeKind::Drive, _)) => return Err(tr!("磁碟機不能刪除").into()),
                    Some((_, p)) => self.submit_op(FileOp::Delete { paths: vec![p], permanent }),
                    None if self.focus == Focus::Tree => {}
                    None => {
                        let paths = self.tab().target_paths();
                        if !paths.is_empty() && !self.tab().path.is_empty() {
                            self.submit_op(FileOp::Delete { paths, permanent });
                        }
                    }
                }
            }
            // 選取多個項目時開啟批次重新命名
            Cmd::FileRename => {
                if self.focus == Focus::Tree {
                    let i = self.tree.focus;
                    window::begin_tree_rename(self, i);
                } else if !self.open_batch_rename() {
                    self.start_rename();
                }
            }
            Cmd::FileBatchrename => {
                if !self.open_batch_rename() {
                    return Err(tr!("請先選取兩個以上的項目").into());
                }
            }
            Cmd::FileNewfolder => {
                let dir = self.tab().path.clone();
                if dir.is_empty() {
                    return Err(tr!("無法在「此電腦」建立資料夾").into());
                }
                self.submit_op(FileOp::NewFolder { dir });
            }
            Cmd::FileNewfile => {
                let dir = self.tab().path.clone();
                if dir.is_empty() {
                    return Err(tr!("無法在「此電腦」建立檔案").into());
                }
                self.submit_op(FileOp::NewFile { dir });
            }
            Cmd::FilePin => self.toggle_pins()?,
            Cmd::FileSha256 => self.copy_sha256()?,
            Cmd::FileUnblock => self.unblock_files()?,
            Cmd::FileProperties => {
                let paths = self.command_paths();
                let paths = if paths.is_empty() { vec![self.tab().path.clone()] } else { paths };
                self.show_properties(paths);
            }
            Cmd::MenuContext => {
                // 鍵盤開啟右鍵選單：顯示在焦點項目下方
                self.layout = self.compute_layout();
                if self.focus == Focus::Tree {
                    let i = self.tree.focus;
                    let Some((tr, n)) = self.layout.tree.zip(self.tree.nodes.get(i)) else { return Ok(()) };
                    let x = tr.l + 6.0 + n.depth as f32 * 14.0 + 30.0;
                    let y = (tr.t + 4.0 + (i + 1) as f32 * self.row_h() - self.tree.scroll).clamp(tr.t, tr.b);
                    let pt = self.client_to_screen(x, y);
                    self.open_tree_menu(i, x, y, pt);
                    return Ok(());
                }
                let tab = self.tab();
                let pl = &self.layout.panes[p];
                // 與按鍵停住時預先準備的相同（`Tab::key_menu_target`）
                let MenuTarget { items, folder } = tab.key_menu_target();
                let item = self.item_rect(p, tab.focus);
                let y = match item {
                    Some(r) if !items.is_empty() => r.b,
                    _ => pl.list.t,
                };
                let x = if self.grid(p, pl.list).is_some() { item.map_or(pl.list.l, |r| r.l) + 16.0 } else { pl.cols[0].0 + 40.0 };
                let y = y.clamp(pl.list.t, pl.list.b);
                let pt = self.client_to_screen(x, y);
                self.open_context_menu(items, folder, x, y, pt);
            }
            Cmd::FileUndo => self.undo(),
            Cmd::FileRedo => self.redo(),
            Cmd::FileCopypath => {
                let paths = self.command_paths();
                let text = if paths.is_empty() { self.tab().path.clone() } else { paths.join("\r\n") };
                self.shell_host.submit(ShellJob::SetText { text, status: tr!("已複製路徑").into(), reply: None });
            }
            Cmd::Copy => {
                let dest = inv.flag("to").filter(|d| !d.is_empty()).ok_or(tr!("copy 需要 --to=目的地"))?;
                let mut sources: Vec<String> = inv.positional().map(String::from).collect();
                if sources.is_empty() {
                    sources = self.tab().target_paths();
                }
                if sources.is_empty() {
                    return Err(tr!("沒有選取任何項目").into());
                }
                self.submit_op(FileOp::Transfer { sources, dest: dest.to_string(), mov: inv.has("move") });
            }
            Cmd::Run => {
                let mut args = inv.positional();
                let program = args.next().ok_or(tr!("run 需要程式名稱"))?.to_string();
                let params: Vec<String> = args.map(quote_arg).collect();
                let dir = self.tab().path.clone();
                // 主控台程式預設不顯示視窗；--console 用於互動式終端機（cmd、pwsh…）
                let how = if inv.has("console") { services::Show::Normal } else { services::Show::HideConsole };
                services::launch(&self.notifier, program, Some(params.join(" ")), Some(dir), None, how);
            }
            Cmd::Open => {
                for f in inv.positional() {
                    services::launch(&self.notifier, f.to_string(), None, None, None, services::Show::Normal);
                }
            }
            Cmd::SelAll => self.tab_mut().select_all(),
            Cmd::SelNone => self.tab_mut().clear_selection(),
            Cmd::SelInvert => self.tab_mut().invert_selection(),
            Cmd::TabNew => {
                let target = inv.flag("path").map(String::from).unwrap_or_else(|| self.tab().path.clone());
                self.open_in_new_tab(target);
            }
            Cmd::WindowNew => {
                let target = inv.flag("path").map(String::from).unwrap_or_else(|| self.tab().path.clone());
                self.open_new_window(target);
            }
            Cmd::TabNewwindow => self.tab_to_new_window(p, crate::tabmove::Moving::Tab(self.panes[p].active), None),
            Cmd::TabRename => self.tab_rename(inv.flag("name").or_else(|| inv.positional().next())),
            Cmd::TabColor => self.tab_color(inv.flag("color").or_else(|| inv.positional().next()))?,
            Cmd::TabGroup => self.tab_group(inv.flag("id").or_else(|| inv.positional().next()))?,
            Cmd::TabUngroup => self.tab_ungroup()?,
            Cmd::GroupRename => self.group_rename(inv.flag("id"), inv.flag("name"))?,
            Cmd::GroupColor => self.group_color(inv.flag("id"), inv.flag("color"))?,
            Cmd::GroupToggle => self.group_toggle(inv.flag("id"))?,
            Cmd::GroupClose => self.group_close(inv.flag("id"))?,
            Cmd::GroupUngroup => self.group_ungroup(inv.flag("id"))?,
            Cmd::GroupNewwindow => self.group_new_window(inv.flag("id"))?,
            Cmd::TabClose => self.close_tab(p, self.panes[p].active),
            Cmd::TabPin => self.tab_pin(),
            Cmd::WorkspaceOpen => self.workspace_open(inv.flag("name").or_else(|| inv.positional().next()))?,
            Cmd::WorkspaceSave => self.workspace_save(inv.flag("name").or_else(|| inv.positional().next()))?,
            Cmd::WorkspaceDelete => self.workspace_delete(inv.flag("name").or_else(|| inv.positional().next()))?,
            Cmd::TabCloseothers | Cmd::TabCloseright => {
                let active = self.panes[p].active;
                // 由右往左關，前面的索引不變
                for t in (0..self.panes[p].tabs.len()).rev() {
                    if t > active || (cmd == Cmd::TabCloseothers && t < active) {
                        self.close_tab(p, t);
                    }
                }
            }
            Cmd::TabReopen => {
                if let Some(c) = self.closed_tabs.pop() {
                    let mut tab = self.new_tab(c.path);
                    tab.back = c.back;
                    tab.forward = c.forward;
                    tab.look = c.look;
                    let pane = &mut self.panes[p];
                    let t = c.index.min(pane.tabs.len());
                    pane.tabs.insert(t, tab);
                    pane.active = t;
                    self.settle_tab(p, t);
                    self.load(p, t);
                    self.sync_tree();
                }
            }
            Cmd::TabMoveleft | Cmd::TabMoveright => {
                let t = self.panes[p].active;
                let to = if cmd == Cmd::TabMoveleft { t.checked_sub(1) } else { Some(t + 1).filter(|&k| k < self.panes[p].tabs.len()) };
                if let Some(to) = to {
                    self.move_tab(p, t, p, to);
                }
            }
            Cmd::TabNext | Cmd::TabPrev => {
                let pane = &mut self.panes[p];
                let n = pane.tabs.len();
                pane.active = if cmd == Cmd::TabNext { (pane.active + 1) % n } else { (pane.active + n - 1) % n };
                self.sync_tree();
            }
            Cmd::PaneSplit => {
                let target = self.tab().path.clone();
                let tab = self.new_tab(target);
                self.panes.insert(p + 1, Pane::new(vec![tab], 0));
                self.load(p + 1, 0);
                self.active_pane = p + 1;
            }
            Cmd::PaneClose => {
                if self.panes.len() > 1 {
                    self.panes.remove(p);
                    self.active_pane = p.min(self.panes.len() - 1);
                    self.sync_tree();
                }
            }
            Cmd::PaneFocusnext => {
                // 窗格 → 樹狀列 → 右側面板 → 第一個窗格
                let tree_visible = self.layout.tree.is_some();
                let side = self.side.is_some();
                match self.focus {
                    Focus::List if p + 1 < self.panes.len() => self.active_pane = p + 1,
                    Focus::List if tree_visible => self.focus = Focus::Tree,
                    Focus::List | Focus::Tree if side => {
                        self.focus = Focus::Side;
                        self.side_cursor.visible = true;
                        self.side_settle();
                    }
                    Focus::List | Focus::Tree | Focus::Side | Focus::Terminal => {
                        self.focus = Focus::List;
                        self.active_pane = 0;
                    }
                }
                self.sync_tree();
            }
            Cmd::TreeToggle => {
                if self.tree_side == TreeSide::Hidden {
                    self.tree_side = TreeSide::Left;
                    self.tree_visible = true;
                } else {
                    self.tree_visible = !self.tree_visible;
                }
                if !self.tree_visible {
                    self.focus = Focus::List;
                }
            }
            Cmd::ViewSort => {
                let asc = if inv.has("desc") { Some(false) } else if inv.has("asc") { Some(true) } else { None };
                // 只有 --asc／--desc：維持目前的排序欄位
                let key = match inv.flag("by") {
                    Some(b) => SortKey::parse(b).ok_or(tr!("view.sort 需要 --by=name|modified|type|size"))?,
                    None if asc.is_some() => self.tab().spec.key,
                    None => return Err(tr!("view.sort 需要 --by=name|modified|type|size").into()),
                };
                self.set_sort(key, asc);
            }
            Cmd::ViewFoldersizes => self.compute_folder_sizes(p, false, false),
            Cmd::ViewPreview => self.toggle_preview(),
            Cmd::ThemeEdit => self.open_theme_editor(),
            Cmd::ThemeEditfile => self.open_theme_file(),
            Cmd::ThemeImport => self.modal = Some(Modal::ImportTheme),
            Cmd::ThumbSet | Cmd::ThumbClear => {
                let target = match inv.flag("path") {
                    Some(p) => p.to_string(),
                    None => {
                        let tab = self.tab();
                        tab.focused_entry().filter(|_| !tab.view.is_empty()).map(|e| tab.full_path(e)).ok_or(tr!("沒有選取項目"))?
                    }
                };
                match (cmd, inv.flag("image")) {
                    (Cmd::ThumbClear, _) => self.thumbs.set_custom(target, None),
                    (_, Some(img)) => self.thumbs.set_custom(target, Some(img.to_string())),
                    _ => self.modal = Some(Modal::PickThumb { path: target }),
                }
            }
            Cmd::FolderSetbackground => self.set_folder_background(inv.flag("image").map(String::from))?,
            Cmd::FolderClearbackground => self.clear_folder_background()?,
            Cmd::ThemeExport => self.export_theme(),
            Cmd::ViewMode => {
                let mode = inv.flag("mode").or_else(|| inv.positional().next()).unwrap_or("list").to_string();
                self.set_view_mode(p, &mode)?;
            }
            Cmd::ViewThumbsize => {
                let delta = inv.flag("delta").and_then(|d| d.parse::<i32>().ok()).ok_or(tr!("view.thumbsize 需要 --delta="))?;
                self.zoom_thumbs(p, delta);
            }
            Cmd::IndexInstall | Cmd::IndexUninstall | Cmd::IndexStatus => self.index_command(&inv.name),
            Cmd::ViewSharecolumn => {
                if let Some(i) = zing_core::prefs::PREFS.iter().position(|p| p.key == "list.share_column") {
                    self.set_pref(i, (!self.config.list.share_column).to_string());
                }
            }
            Cmd::ViewTogglehidden => {
                self.set_show_hidden(!self.show_hidden);
                let show_hidden = self.show_hidden;
                self.set_status(if show_hidden { tr!("顯示隱藏檔案") } else { tr!("不顯示隱藏檔案") }, false);
            }
            Cmd::FilterClear => self.set_filter(String::new()),
            Cmd::FilterSet => self.set_filter(inv.flag("text").unwrap_or_default().to_string()),
            Cmd::FavoritesAdd => {
                let target = inv.flag("path").map(String::from).unwrap_or_else(|| self.tab().path.clone());
                self.add_favorite(target)?;
            }
            Cmd::FavoritesRemove => {
                let target = inv.flag("path").map(String::from).unwrap_or_else(|| self.tab().path.clone());
                self.remove_favorite(&target)?;
            }
            Cmd::FavoritesMove => {
                let by = inv.flag("by").and_then(|d| d.parse::<isize>().ok()).ok_or(tr!("favorites.move 需要 --by=（負數往上）"))?;
                // 預設：樹狀列焦點所在的我的最愛，否則目前資料夾
                let focused = self.tree.nodes.get(self.tree.focus).filter(|n| self.focus == Focus::Tree && n.kind == NodeKind::Favorite);
                let target = match inv.flag("path") {
                    Some(p) => p.to_string(),
                    None => focused.map_or_else(|| self.tab().path.clone(), |n| n.path.clone()),
                };
                self.move_favorite(&target, by)?;
            }
            Cmd::ThemeSet => {
                let name = inv.flag("name").or_else(|| inv.positional().next()).ok_or(tr!("theme.set 需要 --name="))?.to_string();
                self.load_theme_by_name(name);
            }
            Cmd::ThemeToggle => {
                // 同一風格的另一種深淺色
                let theme = self.theme.toggled();
                self.theme_name = theme.name.clone();
                self.broadcast(crate::hub::Shared::Theme(theme.name.clone()));
                self.apply_theme(theme);
            }
            Cmd::ConfigEdit => {
                let n = self.notifier.clone();
                self.pool.spawn(move || match settings::ensure_user_config() {
                    Ok(p) => services::launch(
                        &n,
                        "notepad.exe".into(),
                        Some(quote_arg(&p.to_string_lossy())),
                        None,
                        None,
                        services::Show::Normal,
                    ),
                    Err(e) => n.status(tr!("無法建立設定檔：{e}", e), true),
                });
            }
            Cmd::ConfigReload => {
                self.reload_config(true);
                self.broadcast(crate::hub::Shared::ConfigFiles);
            }
            Cmd::ScriptReload => {
                let n = self.notifier.clone();
                self.scripts.load(&n, self.isolated);
            }
            // 關閉所有視窗；最後一個關閉的視窗照常詢問進行中的檔案作業
            Cmd::AppExit => crate::hub::close_all(),
            Cmd::UpdateCheck => {
                // 結果顯示在設定的「關於」頁
                self.open_settings_on(zing_core::prefs::Kind::About);
                self.check_update_now();
            }
            Cmd::WelcomeShow => self.open_welcome(),
            Cmd::ListUp | Cmd::ListDown | Cmd::ListLeft | Cmd::ListRight | Cmd::ListPageup | Cmd::ListPagedown | Cmd::ListFirst
            | Cmd::ListLast => {
                use crate::navkeys::Move;
                let dir = match cmd {
                    Cmd::ListUp => Move::Up,
                    Cmd::ListDown => Move::Down,
                    Cmd::ListLeft => Move::Left,
                    Cmd::ListRight => Move::Right,
                    Cmd::ListPageup => Move::PageUp,
                    Cmd::ListPagedown => Move::PageDown,
                    Cmd::ListFirst => Move::First,
                    _ => Move::Last,
                };
                self.list_move(dir, inv.has("extend"), inv.has("keep"));
            }
            Cmd::ListSelect => self.list_select(false),
            Cmd::ListToggle => self.list_select(true),
            Cmd::FilterBackspace => self.filter_backspace(),
            Cmd::FilterStart => self.filter_start(),
            Cmd::TreeUp => self.tree_step(false),
            Cmd::TreeDown => self.tree_step(true),
            Cmd::TreeExpand => self.tree_expand(),
            Cmd::TreeCollapse => self.tree_collapse(),
            Cmd::TreeOpen => self.tree_open(),
            Cmd::TreeLeave => self.tree_leave(),
            Cmd::TreeMoveup => self.tree_move_favorite(-1),
            Cmd::TreeMovedown => self.tree_move_favorite(1),
            Cmd::UiUp | Cmd::UiDown | Cmd::UiLeft | Cmd::UiRight | Cmd::UiPageup | Cmd::UiPagedown | Cmd::UiFirst | Cmd::UiLast
            | Cmd::UiAccept | Cmd::UiCancel | Cmd::UiSelect | Cmd::UiNext | Cmd::UiPrev => {
                if let Some(a) = crate::navkeys::UiAction::parse(cmd.name()) {
                    self.ui(a);
                }
            }
            Cmd::SearchSort => {
                let key = match inv.flag("by").or_else(|| inv.positional().next()).unwrap_or("none") {
                    "none" => None,
                    w => Some(zing_core::namequery::SortKey::ALL.into_iter().find(|k| k.word() == w).ok_or_else(|| tr!("search.sort 的 --by 不是已知的欄位：{w}", w))?),
                };
                self.search_sort(key);
            }
            Cmd::SearchOpenitem => {
                if self.palette.as_ref().is_some_and(|p| p.search.is_some()) {
                    self.palette_open = Some(true);
                    self.run_palette(None);
                }
            }
            Cmd::CmdbarFocus => {
                if self.config.command_bar.visible {
                    self.cmdbar_focus_toggle();
                }
            }
        }
        Ok(())
    }

    /// 視窗內的座標（DIP）換成螢幕座標
    pub(crate) fn client_to_screen(&self, x: f32, y: f32) -> POINT {
        let s = self.gfx.scale();
        let mut pt = POINT { x: (x * s) as i32, y: (y * s) as i32 };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.hwnd, &mut pt);
        }
        pt
    }

    /// 交給 Shell 主機顯示右鍵選單（不等待結果，選擇的項目以訊息送回）
    pub fn show_context_menu(&mut self, items: Vec<String>, folder: String, pt: POINT, extras: Vec<(u32, String)>, target: String) {
        let mods = crate::input::Mods::current();
        self.shell_host.submit(ShellJob::ContextMenu { items, folder, pt, extras, target, extended: mods.shift, ctrl: mods.ctrl });
    }

    pub fn is_favorite(&self, p: &str) -> bool {
        self.favorites.iter().any(|f| f.eq_ignore_ascii_case(p))
    }

    pub fn add_favorite(&mut self, p: String) -> Result<(), String> {
        let p = path::normalize(&p);
        if p.is_empty() {
            return Err(tr!("「此電腦」不能加入我的最愛").into());
        }
        if self.is_favorite(&p) {
            return Ok(());
        }
        self.favorites.push(p.clone());
        self.session.favorites.push(p.clone());
        self.favorites_changed();
        self.rebuild_tree();
        self.set_status(tr!("已加入我的最愛：{p}", p), false);
        Ok(())
    }

    /// 設定改變後的副作用：設定頁（`set_pref`）與重新載入（`Msg::ConfigLoaded`）都經過這裡，
    /// 依 `old` 與 `self.config` 的差異執行，所以新增設定時只要在這裡加一個比較，兩條路都生效。
    /// 主題除外：設定頁在背景載入新主題，重新載入時主題已隨設定讀好，由呼叫端套用。
    pub fn apply_config(&mut self, old: &Config) {
        if self.config.language != old.language {
            self.set_language(self.config.language);
        }
        if self.config.show_hidden != old.show_hidden {
            self.set_show_hidden(self.config.show_hidden);
        }
        if self.config.layout.tree != old.layout.tree {
            self.tree_side = self.config.layout.tree;
            // 選了左側或右側就顯示樹狀列
            if self.tree_side != TreeSide::Hidden {
                self.tree_visible = true;
            }
        }
        if self.config.thumbnailers != old.thumbnailers {
            self.thumbs.set_thumbnailers(self.config.thumbnailers.clone());
        }
        let (was, now) = (old.list.default_view(), self.config.list.default_view());
        if was != now {
            self.apply_default_view(now);
        }
        // 下次游標停住時以新的設定重新準備右鍵選單
        if self.config.context_menu != old.context_menu {
            self.menu_prepared = None;
        }
        // 開啟佔比欄：顯示中的資料夾的子資料夾大小在背景計算
        if self.config.list.share_column && !old.list.share_column {
            self.sizes_for_shown_tabs();
        }
        self.invalidate();
    }

    pub fn set_show_hidden(&mut self, show_hidden: bool) {
        self.show_hidden = show_hidden;
        for pane in &mut self.panes {
            for t in &mut pane.tabs {
                t.rebuild_view(show_hidden);
            }
        }
        // 佔比欄：算進合計的子資料夾變了，重新判斷大小是否都已算好
        for p in 0..self.panes.len() {
            for t in 0..self.panes[p].tabs.len() {
                self.patch_tab_sizes(p, t);
            }
        }
        // 開始顯示隱藏的資料夾：它們也算進佔比的合計，要有大小
        if show_hidden && self.config.list.share_column {
            self.sizes_for_shown_tabs();
        }
        self.tree.reset_probes();
        self.invalidate();
    }

    /// 切換介面語言（設定檔的 language）：大部分文字在繪製時翻譯，樹狀列的根節點要重建
    pub fn set_language(&mut self, lang: zing_core::i18n::Lang) {
        self.config.language = lang;
        if zing_core::i18n::lang() == lang {
            return;
        }
        zing_core::i18n::set(lang);
        // 文字格式的語系跟著換（中日韓文字的字形）
        let _ = self.gfx.apply_theme(&self.theme);
        self.rebuild_tree();
        self.invalidate();
    }

    /// 資料夾改名後：我的最愛中的舊路徑換成新路徑（送出作業的視窗；其他視窗由 `Shared` 的我的最愛收到）。
    /// 分頁的路徑由 `Vacating::finish` 換
    fn rename_favorites(&mut self, old: &str, new: &str) {
        let replace = |v: &mut Vec<String>| {
            let mut changed = false;
            for f in v.iter_mut() {
                if let Some(p) = crate::model::replace_prefix(f, old, new) {
                    *f = p;
                    changed = true;
                }
            }
            changed
        };
        if replace(&mut self.favorites) {
            replace(&mut self.session.favorites);
            replace(&mut self.session.favorite_order);
            self.favorites_changed();
            self.rebuild_tree();
        }
    }

    /// 我的最愛往下移 `by` 個位置（負數往上）；順序記在工作階段（設定檔中的也能調整）
    pub fn move_favorite(&mut self, p: &str, by: isize) -> Result<(), String> {
        let i = self.favorites.iter().position(|f| f.eq_ignore_ascii_case(p)).ok_or_else(|| tr!("不在我的最愛中：{p}", p))?;
        let j = (i as isize + by).clamp(0, self.favorites.len() as isize - 1) as usize;
        if i == j {
            return Ok(());
        }
        let f = self.favorites.remove(i);
        self.favorites.insert(j, f.clone());
        self.session.favorite_order = self.favorites.clone();
        self.favorites_changed();
        // 原地重排（不重建樹狀列，展開的子樹與焦點都保留）
        self.tree.reorder_favorites(&self.favorites);
        // 焦點跟著移動的項目
        if let Some(k) = self.tree.nodes.iter().position(|n| n.kind == NodeKind::Favorite && n.path.eq_ignore_ascii_case(&f)) {
            self.tree.focus = k;
            self.ensure_tree_visible(k);
        }
        self.invalidate();
        Ok(())
    }

    pub fn remove_favorite(&mut self, p: &str) -> Result<(), String> {
        if self.config.favorites.iter().any(|f| f.eq_ignore_ascii_case(p)) {
            return Err(tr!("這個項目定義在設定檔的 favorites 中，請在設定檔移除（Ctrl+,）").into());
        }
        self.favorites.retain(|f| !f.eq_ignore_ascii_case(p));
        self.session.favorites.retain(|f| !f.eq_ignore_ascii_case(p));
        self.session.favorite_order.retain(|f| !f.eq_ignore_ascii_case(p));
        self.favorites_changed();
        self.rebuild_tree();
        self.set_status(tr!("已從我的最愛移除：{p}", p), false);
        Ok(())
    }

    /// 清單項目右鍵選單的自訂項目：只選了一個資料夾時提供「在新分頁開啟」與我的最愛；
    /// 選了多個項目時提供批次重新命名（系統選單沒有）；沒有選取時（背景選單）提供把目前資料夾加入我的最愛。
    /// 複製路徑、在終端機開啟 Windows 11 的選單已經有，不重複加
    pub fn entry_menu_extras(&self, items: &[String], folder: &str) -> (Vec<(u32, String)>, String) {
        let tab = self.tab();
        let single_dir = match tab.targets().as_slice() {
            [e] if items.len() == 1 => tab.listing.entries[*e].is_dir(),
            _ => false,
        };
        if let [one] = items {
            let mut extras = if single_dir { self.folder_extras(one) } else { Vec::new() };
            extras.push((MENU_THUMB_SET, tr!("設定縮圖…").into()));
            if self.thumbs.is_custom(one) {
                extras.push((MENU_THUMB_CLEAR, tr!("移除自訂縮圖").into()));
            }
            if crate::backdrop::is_image(one) && !single_dir {
                extras.push((MENU_SET_BACKGROUND, tr!("設為資料夾背景").into()));
            }
            (extras, one.clone())
        } else if items.len() > 1 {
            (vec![(MENU_BATCH_RENAME, tr!("批次重新命名").into())], String::new())
        } else if items.is_empty() && !folder.is_empty() {
            let mut extras = Vec::new();
            if !self.is_favorite(folder) {
                extras.push((MENU_FAV_ADD, tr!("將此資料夾加入我的最愛").into()));
            }
            if tab.background.is_some() {
                extras.push((MENU_CLEAR_BACKGROUND, tr!("移除資料夾背景").into()));
            }
            (extras, folder.to_string())
        } else {
            (Vec::new(), String::new())
        }
    }

    pub fn folder_extras(&self, p: &str) -> Vec<(u32, String)> {
        let fav = if self.is_favorite(p) {
            (MENU_FAV_REMOVE, tr!("從我的最愛移除").to_string())
        } else {
            (MENU_FAV_ADD, tr!("加入我的最愛").to_string())
        };
        vec![(MENU_NEW_TAB, tr!("在新分頁開啟").into()), fav]
    }

    pub fn on_menu_extra(&mut self, id: u32, target: String) {
        let result = match id {
            MENU_NEW_TAB => {
                self.open_in_new_tab(target);
                Ok(())
            }
            MENU_FAV_ADD => self.add_favorite(target),
            MENU_FAV_REMOVE => self.remove_favorite(&target),
            MENU_FAV_UP => self.move_favorite(&target, -1),
            MENU_THUMB_SET => {
                self.modal = Some(Modal::PickThumb { path: target });
                Ok(())
            }
            MENU_SET_BACKGROUND => self.set_folder_background(Some(target)),
            MENU_CLEAR_BACKGROUND => self.clear_folder_background(),
            MENU_THUMB_CLEAR => {
                self.thumbs.set_custom(target, None);
                Ok(())
            }
            MENU_FAV_DOWN => self.move_favorite(&target, 1),
            MENU_BATCH_RENAME => {
                self.exec("file.batchrename");
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.set_status(e, true);
        }
        self.invalidate();
    }

    /// 在目前窗格開新分頁並切換過去
    pub fn open_in_new_tab(&mut self, target: String) {
        let p = self.active_pane;
        let tab = self.new_tab(path::normalize(&target));
        let pane = &mut self.panes[p];
        pane.tabs.insert(pane.active + 1, tab);
        pane.active += 1;
        let t = pane.active;
        self.settle_tab(p, t);
        self.load(p, t);
        self.sync_tree();
    }

    fn rebuild_tree(&mut self) {
        let scroll = self.tree.scroll;
        self.tree = Tree::build(&self.favorites, &drives());
        self.tree.scroll = scroll;
        self.sync_tree();
        self.query_tree_drives();
    }

    /// 釘選的分頁不關（要先取消釘選）
    pub fn close_tab(&mut self, p: usize, t: usize) {
        if self.panes[p].tabs[t].look.pinned {
            return;
        }
        if self.panes[p].tabs.len() <= 1 {
            if self.panes.len() > 1 {
                self.panes.remove(p);
                self.active_pane = self.active_pane.min(self.panes.len() - 1);
                self.sync_tree();
            }
            return;
        }
        let mut tab = self.take_tab(p, t);
        tab.cancel_load();
        if self.closed_tabs.len() >= CLOSED_TABS_MAX {
            self.closed_tabs.remove(0);
        }
        self.closed_tabs.push(ClosedTab {
            index: t,
            path: std::mem::take(&mut tab.path),
            back: std::mem::take(&mut tab.back),
            forward: std::mem::take(&mut tab.forward),
            look: std::mem::take(&mut tab.look),
        });
        self.regroup(p);
        self.sync_tree();
        self.invalidate();
    }

    /// 鍵盤焦點在樹狀列時檔案命令的對象：焦點節點的種類與路徑（與樹狀列的右鍵選單相同，`tree_menu_target`）；
    /// 焦點不在樹狀列、或節點沒有路徑（我的最愛、此電腦的標題）時是 None
    pub fn tree_command_target(&self) -> Option<(NodeKind, String)> {
        if self.focus != Focus::Tree {
            return None;
        }
        let i = self.tree.focus;
        self.tree_menu_target(i)?;
        self.tree.nodes.get(i).map(|n| (n.kind, n.path.clone()))
    }

    /// 檔案命令（複製、剪下、內容、複製路徑）的對象：焦點在樹狀列時是焦點節點，否則是清單的選取（沒有選取時是焦點項目）
    pub fn command_paths(&self) -> Vec<String> {
        match self.tree_command_target() {
            Some((_, p)) => vec![p],
            None if self.focus == Focus::Tree => Vec::new(),
            None => self.tab().target_paths(),
        }
    }

    pub fn has_closed_tabs(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    /// 從窗格取出分頁（窗格至少還有一個分頁時），使用中的分頁維持不變或移到相鄰的
    pub(crate) fn take_tab(&mut self, p: usize, t: usize) -> Tab {
        let pane = &mut self.panes[p];
        let tab = pane.tabs.remove(t);
        if pane.active >= pane.tabs.len() || pane.active > t {
            pane.active = pane.active.saturating_sub(1);
        }
        tab
    }

    /// 把第 `p` 個窗格的第 `t` 個分頁移到第 `to_p` 個窗格的第 `to_t` 個位置並切換過去；
    /// 移走窗格唯一的分頁時關閉那個窗格。回傳分頁的新位置
    pub fn move_tab(&mut self, p: usize, t: usize, to_p: usize, to_t: usize) -> (usize, usize) {
        let mut to_p = to_p;
        let tab = if p == to_p || self.panes[p].tabs.len() > 1 {
            self.take_tab(p, t)
        } else {
            if to_p > p {
                to_p -= 1;
            }
            self.panes.remove(p).tabs.remove(0)
        };
        let pane = &mut self.panes[to_p];
        let to_t = to_t.min(pane.tabs.len());
        pane.tabs.insert(to_t, tab);
        pane.active = to_t;
        self.active_pane = to_p;
        // 插在群組中間就加入、拖出群組就離開；移到別的窗格時原本的群組由 regroup 整理
        self.settle_tab(to_p, to_t);
        if to_p != p && p < self.panes.len() {
            self.regroup(p);
        }
        self.sync_tree();
        self.invalidate();
        (to_p, to_t)
    }

    pub fn start_rename(&mut self) {
        let tab = self.tab();
        // 「此電腦」：改磁碟機的標籤
        if tab.path.is_empty() {
            let Some(root) = tab.focused_entry().map(|e| tab.listing.name_string(e)) else { return };
            match self.drive_label_for_edit(&root) {
                Ok(label) => {
                    let p = self.active_pane;
                    self.ensure_visible(p);
                    self.frame(crate::view::FrameMode::Now);
                    window::begin_drive_label(self, root, &label);
                }
                Err(why) => self.set_status(why, true),
            }
            return;
        }
        if let Some(e) = tab.focused_entry() {
            let (id, full) = (tab.id, tab.full_path(e));
            let p = self.active_pane;
            self.ensure_visible(p);
            self.frame(crate::view::FrameMode::Now);
            window::begin_rename(self, id, full);
        }
    }
}

/// 分頁的資料夾監看：縮圖檢視時連子資料夾的內容一起看（封面）
/// 給 `Vacating` 的分頁現況
fn spots(panes: &[Pane]) -> Vec<TabSpot<'_>> {
    panes
        .iter()
        .enumerate()
        .flat_map(|(p, pane)| pane.tabs.iter().enumerate().map(move |(t, tab)| TabSpot { at: (p, t), path: &tab.path, watching: tab.watcher.is_some() }))
        .collect()
}

pub fn apply_window_theme(hwnd: HWND, theme: &Theme) {
    unsafe {
        let dark: i32 = (theme.mode == Mode::Dark) as i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        // DWMSBT_MAINWINDOW = 2（Mica），DWMSBT_NONE = 1
        let backdrop: i32 = if theme.effects.backdrop == Backdrop::Mica { 2 } else { 1 };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop as *const _ as *const _, 4);
    }
}

/// `{date:%Y%m%d}` 用的簡易格式化（本地時間）
fn format_now(fmt: &str) -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    fmt.replace("%Y", &format!("{:04}", t.wYear))
        .replace("%m", &format!("{:02}", t.wMonth))
        .replace("%d", &format!("{:02}", t.wDay))
        .replace("%H", &format!("{:02}", t.wHour))
        .replace("%M", &format!("{:02}", t.wMinute))
        .replace("%S", &format!("{:02}", t.wSecond))
}
