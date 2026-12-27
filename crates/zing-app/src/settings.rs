//! 使用者的設定檔、主題檔與工作階段（視窗、分頁、我的最愛）放在 zing.exe 所在的資料夾（可攜式）：
//! 重灌系統或換電腦時連同程式一起複製即可。可重建的快取不放這裡，見 CLAUDE.md「資料存放位置」。

use std::path::PathBuf;

use zing_core::config::Config;
use zing_core::theme::{Style, Theme};
use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

/// 使用者資料的資料夾：zing.exe 所在的資料夾
pub fn app_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."))
    })
    .clone()
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.toml")
}

pub fn themes_dir() -> PathBuf {
    app_dir().join("themes")
}

/// 快速鍵編輯器寫的檔案（優先於 config.toml 的 [[key]]）
pub fn keys_path() -> PathBuf {
    app_dir().join("keys.toml")
}

/// 命令列的按鈕（「自訂命令列」寫的檔案）
pub fn toolbar_path() -> PathBuf {
    app_dir().join("toolbar.toml")
}

fn session_path() -> PathBuf {
    app_dir().join("session.toml")
}

/// 讀取設定。回傳設定與警告訊息（顯示在狀態列）。
pub fn load_config() -> (Config, Vec<String>) {
    zing_core::guard::io("讀取設定檔");
    let user = std::fs::read_to_string(config_path()).ok();
    let keys = std::fs::read_to_string(keys_path()).ok();
    let toolbar = std::fs::read_to_string(toolbar_path()).ok();
    Config::load_files(user.as_deref(), keys.as_deref(), toolbar.as_deref())
}

/// 系統是否使用淺色應用程式主題
pub fn system_prefers_light() -> bool {
    let mut value: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok() && value != 0
}

/// 依名稱取得主題：`system`、內建的 `dark` / `light`，或 themes 資料夾中的 `<名稱>.toml`。
pub fn resolve_theme(name: &str) -> (Theme, Option<String>) {
    let name = name.trim();
    // 內建主題（system、dark、light、fluent、balanced-dark…）；只有用到「跟隨系統」時才讀登錄
    let lower = name.to_ascii_lowercase();
    let follows_system = lower.is_empty() || lower == "system" || Style::parse(&lower).is_some();
    if let Some(t) = Theme::resolve_builtin(name, follows_system && system_prefers_light()) {
        return (t, None);
    }
    zing_core::guard::io("讀取主題檔");
    let file = themes_dir().join(format!("{name}.toml"));
    match std::fs::read_to_string(&file) {
        Ok(src) => match Theme::from_toml(&src) {
            Ok(t) => (t, None),
            Err(e) => (Theme::dark(), Some(tr!("主題「{name}」載入失敗：{e}", name, e))),
        },
        Err(_) => (Theme::dark(), Some(tr!("找不到主題「{name}」（{file}）", name, file = file.display()))),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneState {
    pub tabs: Vec<String>,
    pub active: usize,
    /// 每個分頁自訂的外觀（與 `tabs` 同順序）；都沒有自訂時不寫（舊版讀得懂）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub looks: Vec<TabLook>,
    /// 分頁群組（分頁所屬的群組記在 `looks` 的 `group`）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<zing_core::tabgroup::Group>,
}

impl PaneState {
    /// 一個窗格的分頁：路徑與外觀；都沒有自訂外觀時不記 `looks`
    pub fn of(tabs: impl IntoIterator<Item = (String, TabLook)>, active: usize) -> Self {
        let (tabs, looks): (Vec<String>, Vec<TabLook>) = tabs.into_iter().unzip();
        let looks = if looks.iter().all(TabLook::is_default) { Vec::new() } else { looks };
        PaneState { tabs, active, looks, groups: Vec::new() }
    }

    /// 第 t 個分頁的外觀（沒有記錄是預設）
    pub fn look(&self, t: usize) -> TabLook {
        self.looks.get(t).cloned().unwrap_or_default()
    }
}

/// 分頁自訂的外觀：名稱（換資料夾時保留，空字串是資料夾名稱）、底部色線的顏色
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabLook {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<zing_core::theme::Color>,
    /// 所屬的分頁群組（窗格的 `groups` 中的編號）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    /// 釘選：只顯示圖示、在最左邊、要先取消釘選才能關閉（tabmeta.rs）
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

impl TabLook {
    pub fn is_default(&self) -> bool {
        *self == TabLook::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub window: Option<WindowState>,
    pub panes: Vec<PaneState>,
    pub active_pane: usize,
    pub tree_visible: bool,
    pub tree_width: Option<f32>,
    pub preview_visible: bool,
    /// 最後選用的主題（與設定檔相同時不記）
    pub theme: Option<String>,
    pub preview_width: Option<f32>,
    pub columns: Option<[f32; 3]>,
    /// 佔比欄的寬度（`columns` 之外另存，舊版讀得懂）
    pub share_width: Option<f32>,
    /// 用 Ctrl+D 加入的我的最愛（設定檔中的我的最愛另外合併）
    pub favorites: Vec<String>,
    /// 我的最愛的顯示順序（含設定檔中的）；調整過順序才有，不在其中的排在後面
    pub favorite_order: Vec<String>,
    /// 命令面板最近執行的命令（最新在前）
    pub palette_recent: Vec<String>,
    /// 最近去過的資料夾（最新在前，recent.rs）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_folders: Vec<String>,
    /// 存起來的工作區（workspace.rs）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workspaces: Vec<Workspace>,
    /// 每個資料夾置頂的項目（pins.rs）
    #[serde(skip_serializing_if = "zing_core::pins::Pins::is_empty")]
    pub pins: zing_core::pins::Pins,
    /// 第二個以後的視窗（多視窗）；第一個視窗就是上面的欄位，舊版讀得懂
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowSession>,
}

/// 一個視窗自己的工作階段（位置、窗格、分頁、樹狀列、預覽、欄寬）；其餘（主題、我的最愛…）是所有視窗共用的
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSession {
    pub window: Option<WindowState>,
    pub panes: Vec<PaneState>,
    pub active_pane: usize,
    pub tree_visible: bool,
    pub tree_width: Option<f32>,
    pub preview_visible: bool,
    pub preview_width: Option<f32>,
    pub columns: Option<[f32; 3]>,
    /// 佔比欄的寬度（`columns` 之外另存，舊版讀得懂）
    pub share_width: Option<f32>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            window: None,
            panes: Vec::new(),
            active_pane: 0,
            tree_visible: true,
            tree_width: None,
            preview_visible: false,
            theme: None,
            preview_width: None,
            columns: None,
            share_width: None,
            favorites: Vec::new(),
            favorite_order: Vec::new(),
            palette_recent: Vec::new(),
            recent_folders: Vec::new(),
            workspaces: Vec::new(),
            pins: Default::default(),
            windows: Vec::new(),
        }
    }
}

/// 工作區：一個視窗的窗格與分頁，以名稱存起來（workspace.rs）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
    pub name: String,
    pub window: WindowSession,
}

impl Default for WindowSession {
    fn default() -> Self {
        Session::default().window_part()
    }
}

impl Session {
    /// 這個視窗自己的部分
    pub fn window_part(&self) -> WindowSession {
        WindowSession {
            window: self.window.clone(),
            panes: self.panes.clone(),
            active_pane: self.active_pane,
            tree_visible: self.tree_visible,
            tree_width: self.tree_width,
            preview_visible: self.preview_visible,
            preview_width: self.preview_width,
            columns: self.columns,
            share_width: self.share_width,
        }
    }

    /// 換成另一個視窗的部分（共用的不變）
    pub fn set_window_part(&mut self, w: WindowSession) {
        self.window = w.window;
        self.panes = w.panes;
        self.active_pane = w.active_pane;
        self.tree_visible = w.tree_visible;
        self.tree_width = w.tree_width;
        self.preview_visible = w.preview_visible;
        self.preview_width = w.preview_width;
        self.columns = w.columns;
        self.share_width = w.share_width;
    }

    /// 程式旁已經有 session.toml（不是第一次啟動）
    pub fn exists() -> bool {
        zing_core::guard::io("確認工作階段是否存在");
        session_path().exists()
    }

    pub fn load() -> Self {
        zing_core::guard::io("讀取工作階段");
        std::fs::read_to_string(session_path()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        zing_core::guard::io("儲存工作階段");
        std::fs::create_dir_all(app_dir())?;
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        // 先寫暫存檔再改名，避免寫到一半當機留下損壞的檔案
        let tmp = session_path().with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(tmp, session_path())
    }
}

/// themes 資料夾中的使用者主題（檔名，不含 .toml），依名稱排序
pub fn user_themes() -> Vec<String> {
    zing_core::guard::io("列出使用者主題");
    let mut v: Vec<String> = std::fs::read_dir(themes_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".toml").filter(|s| !s.is_empty()).map(String::from)
        })
        .collect();
    v.sort_by(|a, b| zing_core::namequery::natural_cmp(a.to_lowercase().as_bytes(), b.to_lowercase().as_bytes()));
    v
}

/// 設定頁：把 config.toml 中的 `key` 改成 `literal`（只改那一行，見 `zing_core::prefs::write_pref`）。
/// 設定頁連續修改時依序寫入
pub fn write_pref(key: &str, literal: &str) -> Result<(), String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    zing_core::guard::io("寫入設定檔");
    let path = ensure_user_config().map_err(|e| tr!("無法建立設定檔：{e}", e))?;
    let src = std::fs::read_to_string(&path).map_err(|e| tr!("無法讀取 {path}：{e}", path = path.display(), e))?;
    let out = zing_core::prefs::write_pref(&src, key, literal)?;
    if out != src {
        std::fs::write(&path, out).map_err(|e| tr!("無法寫入 {path}：{e}", path = path.display(), e))?;
    }
    Ok(())
}

/// 使用者設定檔不存在時，以預設設定為範本建立
pub fn ensure_user_config() -> std::io::Result<PathBuf> {
    zing_core::guard::io("建立設定檔");
    let p = config_path();
    if !p.exists() {
        std::fs::create_dir_all(app_dir())?;
        std::fs::write(&p, zing_core::config::default_config_for(zing_core::i18n::lang()))?;
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_roundtrip_and_old_session_reads() {
        assert!(!toml::to_string(&Session::default()).unwrap().contains("pins"), "沒有置頂就不寫");
        let mut s = Session { workspaces: vec![Workspace::default()], windows: vec![WindowSession::default()], ..Default::default() };
        s.pins.set(r"D:\專案 a.b", &["說明.md".into(), "[x] 'y'".into()], true);
        let back: Session = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        assert!(toml::from_str::<Session>("active_pane = 0").unwrap().pins.is_empty());
    }

    #[test]
    fn tab_looks_only_when_customized() {
        let plain = PaneState::of([("C:/a".to_string(), TabLook::default())], 0);
        assert!(plain.looks.is_empty(), "沒有自訂就不寫");
        assert!(!toml::to_string(&plain).unwrap().contains("looks"));
        let look = TabLook { title: "工作".into(), color: Some(zing_core::theme::Color::rgb(0x30a46c)), group: Some(3), pinned: true };
        let p = PaneState::of([("C:/a".to_string(), TabLook::default()), ("C:/b".to_string(), look.clone())], 1);
        let back: PaneState = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!((back.look(0), back.look(1), back.look(5)), (TabLook::default(), look, TabLook::default()));
        // 舊版的工作階段（沒有 looks）照樣讀得懂
        let old: PaneState = toml::from_str("tabs = ['C:/a']\nactive = 0\n").unwrap();
        assert_eq!(old.look(0), TabLook::default());
    }
}
