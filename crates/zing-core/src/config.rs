//! 使用者設定：快速鍵、工具列按鈕、主題、佈局、我的最愛。

use serde::{Deserialize, Serialize};

use crate::keymap::{KeyChord, Scope};

pub const DEFAULT_CONFIG: &str = include_str!("default_config.toml");
/// 有情境（`when`）的預設快速鍵：清單、樹狀列、彈出清單的按鍵（不複製進使用者的 config.toml）
const DEFAULT_KEYS: &str = include_str!("default_keys.toml");
/// 英文、日文版的預設設定（只有註解與按鈕名稱不同）：建立使用者設定檔時當作範本
const DEFAULT_CONFIG_EN: &str = include_str!("default_config.en.toml");
const DEFAULT_CONFIG_JA: &str = include_str!("default_config.ja.toml");

/// 建立使用者設定檔時的範本（註解用 `lang` 的語言）
pub fn default_config_for(lang: crate::i18n::Lang) -> &'static str {
    match lang {
        crate::i18n::Lang::ZhTw => DEFAULT_CONFIG,
        crate::i18n::Lang::En => DEFAULT_CONFIG_EN,
        crate::i18n::Lang::Ja => DEFAULT_CONFIG_JA,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeSide {
    #[default]
    Left,
    Right,
    Hidden,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub tree: TreeSide,
}

/// 命令面板的位置
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PalettePosition {
    /// 視窗上方
    #[default]
    Top,
    /// 視窗正中央（以清單填滿時的高度置中，結果變少時輸入框不動）
    Center,
    /// 整個面板永遠置中（結果變少時輸入框跟著移動）
    Middle,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaletteConfig {
    pub position: PalettePosition,
}

/// 命令列（工具列下方的按鈕列）
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandBarConfig {
    pub visible: bool,
    /// false：按鈕只顯示圖示
    pub labels: bool,
}

impl Default for CommandBarConfig {
    fn default() -> Self {
        CommandBarConfig { visible: true, labels: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderSizesConfig {
    /// 沒有索引時，進入本機固定磁碟上的資料夾就逐資料夾計算子資料夾大小
    pub auto: bool,
}

impl Default for FolderSizesConfig {
    fn default() -> Self {
        FolderSizesConfig { auto: true }
    }
}

/// 啟動時開啟的分頁（見 `startup`）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Startup {
    /// 還原上次的工作階段
    #[default]
    Session,
    /// 一個「此電腦」分頁
    New,
    /// `start_tabs` 列出的分頁
    Tabs,
}

/// 內建終端機
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    /// 殼層：auto（有 PowerShell 7 就用它，否則 Windows PowerShell）、pwsh、powershell、cmd
    pub shell: String,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        TerminalConfig { shell: "auto".into() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// 自動檢查更新（啟動 1 分鐘後與之後每 24 小時，見 zing-app 的 update.rs）
    pub check: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        UpdateConfig { check: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub key: String,
    pub cmd: String,
    /// 生效的情境（`keymap::Scope` 的名稱）；省略為全域
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// 在清單中直接打字（沒有綁定命令的字元鍵）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Typing {
    /// 篩選目前的資料夾
    #[default]
    Filter,
    /// 跳到名稱開頭相符的項目（與 Windows 檔案總管相同）
    Jump,
    /// 不做事（字元鍵全部留給快速鍵；`filter.start` 開始篩選）
    None,
}

/// 還沒調整過檢視的資料夾的檢視模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultView {
    #[default]
    List,
    Small,
    Medium,
    Large,
}

impl DefaultView {
    /// 縮圖檢視的邊長（與 `view.mode small／medium／large` 相同）
    pub fn thumb(self) -> Option<u16> {
        match self {
            DefaultView::List => None,
            DefaultView::Small => Some(64),
            DefaultView::Medium => Some(128),
            DefaultView::Large => Some(192),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ListConfig {
    pub typing: Typing,
    /// 還沒調整過檢視的資料夾（`folderview` 沒有記錄）用的檢視、排序、方向
    pub view: DefaultView,
    pub sort: crate::sort::SortKey,
    pub order: SortOrder,
    /// 清單檢視的「佔比」欄：每個項目佔目前資料夾總大小的百分比與長條
    pub share_column: bool,
}

impl ListConfig {
    /// 沒有記錄的資料夾的檢視設定
    pub fn default_view(&self) -> crate::folderview::FolderView {
        let base = crate::folderview::FolderView::default();
        crate::folderview::FolderView {
            sort: crate::sort::SortSpec { key: self.sort, ascending: self.order == SortOrder::Asc },
            mode: if self.view.thumb().is_some() { crate::folderview::ViewMode::Thumbnails } else { crate::folderview::ViewMode::List },
            thumb: self.view.thumb().unwrap_or(base.thumb),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Button {
    pub label: String,
    pub cmd: String,
}

/// 外部命令縮圖產生器：檔名符合 `match`（以 `;` 分隔的萬用字元）時執行 `cmd` 產生 PNG。
/// `cmd` 中的 `{in}` 換成來源檔案、`{out}` 換成要寫入的 PNG、`{size}` 換成邊長（px）；
/// 直接啟動程式、不經過命令殼層（需要時自行寫 `cmd /c …`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thumbnailer {
    #[serde(rename = "match")]
    pub pattern: String,
    pub cmd: String,
}

impl Thumbnailer {
    pub fn matches(&self, name: &[u16]) -> bool {
        self.pattern.split(';').map(str::trim).filter(|p| !p.is_empty()).any(|p| crate::text::Pattern::new(p).matches(name))
    }

    pub fn command_line(&self, input: &str, output: &str, size: u32) -> String {
        self.cmd.replace("{in}", input).replace("{out}", output).replace("{size}", &size.to_string())
    }
}

/// 右鍵選單的樣式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MenuStyle {
    /// 先顯示程式自己的常用項目（立即出現），「顯示更多選項」開啟完整的 Windows 選單（同 Windows 11）
    #[default]
    Compact,
    /// 直接顯示完整的 Windows 選單
    Full,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextMenuConfig {
    pub style: MenuStyle,
    /// 緩慢的第三方擴充功能不放進精簡選單的第一層（只在「顯示更多選項」中）
    pub hide_slow: bool,
    /// 緩慢但照樣放進第一層的擴充功能（CLSID，小寫）；`hide_slow` 為 false 時不起作用
    pub allow_slow: Vec<String>,
    /// 放進清單右鍵選單第一層的腳本命令（函式名稱）
    pub scripts: Vec<String>,
}

impl Default for ContextMenuConfig {
    fn default() -> Self {
        ContextMenuConfig { style: MenuStyle::default(), hide_slow: true, allow_slow: Vec::new(), scripts: Vec::new() }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RawConfig {
    pub language: Option<String>,
    pub theme: Option<String>,
    pub show_hidden: Option<bool>,
    pub startup: Option<Startup>,
    pub start_tabs: Option<Vec<String>>,
    /// 舊版的設定（啟動時開啟的一個資料夾）：有值而沒有 `startup` 時等同 `startup = "tabs"`
    pub start_path: Option<String>,
    pub favorites: Option<Vec<String>>,
    pub layout: Option<Layout>,
    pub palette: Option<PaletteConfig>,
    pub folder_sizes: Option<FolderSizesConfig>,
    pub command_bar: Option<CommandBarConfig>,
    pub context_menu: Option<ContextMenuConfig>,
    pub update: Option<UpdateConfig>,
    pub terminal: Option<TerminalConfig>,
    pub list: Option<ListConfig>,
    pub key: Vec<KeyBinding>,
    pub button: Option<Vec<Button>>,
    pub thumbnailer: Vec<Thumbnailer>,
}

/// `keys.toml`（快速鍵編輯器寫的檔案）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RawKeys {
    key: Vec<KeyBinding>,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// 介面語言：auto（跟隨 Windows 的顯示語言）| zh-TW | en | ja
    pub language: crate::i18n::Lang,
    /// 設定檔中的寫法（`auto`、`zh-TW`、`en`、`ja`）：設定頁顯示用
    pub language_setting: String,
    pub theme: String,
    pub show_hidden: bool,
    pub startup: Startup,
    pub start_tabs: Vec<String>,
    pub favorites: Vec<String>,
    pub layout: Layout,
    pub palette: PaletteConfig,
    pub folder_sizes: FolderSizesConfig,
    pub command_bar: CommandBarConfig,
    pub context_menu: ContextMenuConfig,
    pub update: UpdateConfig,
    pub terminal: TerminalConfig,
    pub list: ListConfig,
    /// 命令列的按鈕（toolbar.toml，沒有時為預設＋舊版的 [[button]]）
    pub cmdbar: Vec<crate::cmdbar::Item>,
    /// 解析後的快速鍵；後定義者優先
    pub keys: Vec<(KeyChord, String)>,
    /// 預設設定＋config.toml 的快速鍵（不含 keys.toml）：快速鍵編輯器以此判斷哪些是改過的
    pub config_keys: Vec<(KeyChord, String)>,
    pub buttons: Vec<Button>,
    /// 外部命令縮圖產生器（預設 + 使用者，使用者的排前面、先比對）
    pub thumbnailers: Vec<Thumbnailer>,
}

impl Config {
    /// 由預設設定與使用者設定（可無）組合。回傳設定與非致命的警告。
    pub fn load(user_src: Option<&str>) -> (Self, Vec<String>) {
        Self::load_with_keys(user_src, None)
    }

    /// 另外套用快速鍵編輯器寫的 `keys.toml`（優先於 config.toml 的 `[[key]]`）
    pub fn load_with_keys(user_src: Option<&str>, keys_src: Option<&str>) -> (Self, Vec<String>) {
        Self::load_files(user_src, keys_src, None)
    }

    /// 另外套用命令列的 `toolbar.toml`
    pub fn load_files(user_src: Option<&str>, keys_src: Option<&str>, toolbar_src: Option<&str>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let base: RawConfig = toml::from_str(DEFAULT_CONFIG).expect("內建預設設定必須合法");
        let user = match user_src.map(toml::from_str::<RawConfig>) {
            Some(Ok(u)) => u,
            Some(Err(e)) => {
                warnings.push(tr!("設定檔格式錯誤，已改用預設值：{e}", e));
                RawConfig::default()
            }
            None => RawConfig::default(),
        };

        let edited = match keys_src.map(toml::from_str::<RawKeys>) {
            Some(Ok(k)) => k.key,
            Some(Err(e)) => {
                warnings.push(tr!("keys.toml 格式錯誤，已忽略：{e}", e));
                Vec::new()
            }
            None => Vec::new(),
        };
        let scoped: RawKeys = toml::from_str(DEFAULT_KEYS).expect("內建的預設快速鍵必須合法");
        let mut keys = Vec::new();
        let mut apply = |list: &[KeyBinding], keys: &mut Vec<(KeyChord, String)>| {
            for b in list {
                let when = b.when.as_deref().unwrap_or("");
                let Some(scope) = Scope::parse(when) else {
                    warnings.push(tr!("快速鍵 {key} 的 when 不是已知的情境：{when}", key = b.key, when));
                    continue;
                };
                match KeyChord::parse(&b.key) {
                    Ok(chord) => {
                        let chord = chord.in_scope(scope);
                        keys.retain(|(c, _)| *c != chord);
                        if !b.cmd.trim().is_empty() {
                            keys.push((chord, b.cmd.clone()));
                        }
                    }
                    Err(e) => warnings.push(e),
                }
            }
        };
        apply(&base.key, &mut keys);
        apply(&scoped.key, &mut keys);
        apply(&user.key, &mut keys);
        let config_keys = keys.clone();
        apply(&edited, &mut keys);

        let language = user.language.or(base.language).unwrap_or_default();
        let (language, language_setting) = match crate::i18n::Lang::parse(&language) {
            Some(l) => (l, language),
            None => {
                warnings.push(tr!("language 需為 auto、zh-TW、en 或 ja：{language}", language));
                (crate::i18n::system(), "auto".into())
            }
        };
        let old_start = user.start_path.filter(|p| !p.trim().is_empty());
        let cfg = Config {
            language,
            language_setting,
            theme: user.theme.or(base.theme).unwrap_or_else(|| "system".into()),
            show_hidden: user.show_hidden.or(base.show_hidden).unwrap_or(false),
            startup: user.startup.or(old_start.as_ref().map(|_| Startup::Tabs)).or(base.startup).unwrap_or_default(),
            start_tabs: user.start_tabs.or(old_start.map(|p| vec![p])).or(base.start_tabs).unwrap_or_default(),
            favorites: user.favorites.or(base.favorites).unwrap_or_default(),
            layout: user.layout.or(base.layout).unwrap_or_default(),
            palette: user.palette.or(base.palette).unwrap_or_default(),
            folder_sizes: user.folder_sizes.or(base.folder_sizes).unwrap_or_default(),
            keys,
            config_keys,
            command_bar: user.command_bar.or(base.command_bar).unwrap_or_default(),
            context_menu: user.context_menu.or(base.context_menu).unwrap_or_default(),
            update: user.update.or(base.update).unwrap_or_default(),
            terminal: user.terminal.or(base.terminal).unwrap_or_default(),
            list: user.list.or(base.list).unwrap_or_default(),
            cmdbar: Vec::new(),
            buttons: user.button.or(base.button).unwrap_or_default(),
            thumbnailers: user.thumbnailer.into_iter().chain(base.thumbnailer).collect(),
        };
        let mut cfg = cfg;
        let (items, warn) = crate::cmdbar::load(toolbar_src, &cfg.buttons);
        cfg.cmdbar = items;
        warnings.extend(warn);
        (cfg, warnings)
    }

    /// 這個按鍵（含情境）綁定的命令
    pub fn command_for(&self, chord: KeyChord) -> Option<&str> {
        self.keys.iter().find(|(c, _)| *c == chord).map(|(_, cmd)| cmd.as_str())
    }

    /// 在 `scope` 按下按鍵時執行的命令：依 `Scope::chain` 由具體到一般找第一個綁定（`chord.when` 不看）
    pub fn command_in(&self, scope: Scope, chord: KeyChord) -> Option<&str> {
        scope.chain().iter().find_map(|&s| self.command_for(chord.in_scope(s)))
    }

    pub fn key_for(&self, cmd: &str) -> Option<KeyChord> {
        self.keys.iter().find(|(_, c)| c == cmd).map(|(k, _)| *k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnailer_match_and_command() {
        let (cfg, w) = Config::load(Some("[[thumbnailer]]\nmatch = \"*.stl; *.3MF\"\ncmd = 'stl-thumb -s {size} \"{in}\" \"{out}\"'"));
        assert!(w.is_empty(), "{w:?}");
        let t = &cfg.thumbnailers[0];
        let w16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert!(t.matches(&w16("模型.STL")) && t.matches(&w16("a.3mf")));
        assert!(!t.matches(&w16("a.stl.txt")));
        assert_eq!(t.command_line(r"C:\a b\x.stl", r"C:\t\1.png", 128), r#"stl-thumb -s 128 "C:\a b\x.stl" "C:\t\1.png""#);
    }

    #[test]
    fn startup_and_old_start_path() {
        let (cfg, w) = Config::load(None);
        assert!(w.is_empty());
        assert_eq!((cfg.startup, cfg.start_tabs.len()), (Startup::Session, 0));
        let (cfg, _) = Config::load(Some("startup = \"tabs\"\nstart_tabs = ['C:\\', 'D:\\x']"));
        assert_eq!((cfg.startup, cfg.start_tabs), (Startup::Tabs, vec!["C:\\".to_string(), "D:\\x".to_string()]));
        // 舊版的 start_path
        let (cfg, _) = Config::load(Some("start_path = 'E:\\a'"));
        assert_eq!((cfg.startup, cfg.start_tabs), (Startup::Tabs, vec!["E:\\a".to_string()]));
        let (cfg, _) = Config::load(Some("start_path = ''"));
        assert_eq!((cfg.startup, cfg.start_tabs.len()), (Startup::Session, 0));
        let (cfg, _) = Config::load(Some("startup = 'new'\nstart_path = 'E:\\a'"));
        assert_eq!(cfg.startup, Startup::New);
    }

    #[test]
    fn scoped_keys() {
        let k = |s: &str| KeyChord::parse(s).unwrap();
        let (cfg, w) = Config::load(None);
        assert!(w.is_empty(), "{w:?}");
        // 同一個按鍵在不同情境
        assert_eq!(cfg.command_in(Scope::List, k("Down")), Some("cursor.down"));
        assert_eq!(cfg.command_in(Scope::Tree, k("Down")), Some("tree.down"));
        assert_eq!(cfg.command_in(Scope::Popup, k("Down")), Some("ui.down"));
        assert_eq!(cfg.command_in(Scope::Global, k("Down")), None);
        // 篩選中的 Backspace 刪字，沒有篩選時是全域的上一層
        assert_eq!(cfg.command_in(Scope::Filter, k("Backspace")), Some("filter.backspace"));
        assert_eq!(cfg.command_in(Scope::List, k("Backspace")), Some("nav.up"));
        // 全域的快速鍵在清單、樹狀列也有效，在彈出清單無效
        assert_eq!(cfg.command_in(Scope::Tree, k("F5")), Some("nav.refresh"));
        assert_eq!(cfg.command_in(Scope::Popup, k("F5")), None);
        assert_eq!(cfg.command_in(Scope::Search, k("Down")), Some("ui.down"));
        assert_eq!(cfg.command_in(Scope::Search, k("Ctrl+4")), Some("search.sort --by=size"));
        assert_eq!(cfg.command_in(Scope::List, k("Ctrl+WheelUp")), Some("view.thumbsize --delta=16"));
        // 使用者以 when 覆蓋、解除，未知的情境警告
        let src = "[[key]]\nkey = \"J\"\ncmd = \"cursor.down\"\nwhen = \"list\"\n\n[[key]]\nkey = \"Down\"\ncmd = \"\"\nwhen = \"list\"\n\n[[key]]\nkey = \"K\"\ncmd = \"x\"\nwhen = \"nowhere\"\n";
        let (cfg, w) = Config::load(Some(src));
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(cfg.command_in(Scope::List, k("J")), Some("cursor.down"));
        assert_eq!(cfg.command_in(Scope::List, k("Down")), None);
        assert_eq!(cfg.command_in(Scope::Tree, k("Down")), Some("tree.down"));
        assert_eq!(cfg.list.typing, Typing::Filter);
        let (cfg, _) = Config::load(Some("[list]\ntyping = \"jump\""));
        assert_eq!(cfg.list.typing, Typing::Jump);
    }

    #[test]
    fn default_folder_view() {
        use crate::folderview::{FolderView, ViewMode};
        use crate::sort::{SortKey, SortSpec};
        // 沒有設定時與原本相同：清單、依名稱遞增
        let (cfg, _) = Config::load(None);
        assert_eq!(cfg.list.default_view(), FolderView::default());
        let (cfg, w) = Config::load(Some("[list]\nview = \"large\"\nsort = \"size\"\norder = \"desc\""));
        assert!(w.is_empty(), "{w:?}");
        let v = cfg.list.default_view();
        assert_eq!((v.mode, v.thumb), (ViewMode::Thumbnails, 192));
        assert_eq!(v.sort, SortSpec { key: SortKey::Size, ascending: false });
        let (cfg, _) = Config::load(Some("[list]\nview = \"small\""));
        assert_eq!((cfg.list.default_view().mode, cfg.list.default_view().thumb), (ViewMode::Thumbnails, 64));
    }

    #[test]
    fn defaults_parse() {
        let (cfg, warn) = Config::load(None);
        assert!(warn.is_empty(), "{warn:?}");
        let k = KeyChord::parse("Ctrl+C").unwrap();
        assert_eq!(cfg.command_for(k), Some("file.copy"));
        assert!(cfg.buttons.is_empty());
        assert_eq!(cfg.cmdbar, crate::cmdbar::defaults());
        assert!(cfg.command_bar.visible && cfg.command_bar.labels);
        assert_eq!(cfg.palette.position, PalettePosition::Top);
    }

    #[test]
    fn localized_templates_match() {
        let summary = |c: &Config| {
            let mut keys: Vec<(String, String)> = c.keys.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            keys.sort();
            let buttons: Vec<String> = c.buttons.iter().map(|b| b.cmd.clone()).collect();
            (keys, buttons, c.theme.clone(), c.show_hidden, c.layout.tree, c.palette.position, c.folder_sizes.auto, c.command_bar.clone())
        };
        let (zh, _) = Config::load(None);
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ja] {
            let (c, warn) = Config::load(Some(default_config_for(lang)));
            assert!(warn.is_empty(), "{lang:?}: {warn:?}");
            assert_eq!(summary(&c), summary(&zh), "{lang:?} 的範本與預設設定不一致");
        }
    }

    #[test]
    fn language() {
        let (cfg, warn) = Config::load(Some("language = \"ja\""));
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(cfg.language, crate::i18n::Lang::Ja);
        let (_, warn) = Config::load(Some("language = \"klingon\""));
        assert_eq!(warn.len(), 1);
    }

    #[test]
    fn palette_position() {
        let (cfg, warn) = Config::load(Some("[palette]\nposition = \"center\"\n"));
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(cfg.palette.position, PalettePosition::Center);
        let (cfg, _) = Config::load(Some("[palette]\nposition = \"middle\"\n"));
        assert_eq!(cfg.palette.position, PalettePosition::Middle);
        let (_, warn) = Config::load(Some("[palette]\nposition = \"left\"\n"));
        assert_eq!(warn.len(), 1, "不合法的值要警告並改用預設");
    }

    #[test]
    fn user_overrides() {
        let (cfg, warn) = Config::load(Some(
            r#"
            theme = "light"
            [layout]
            tree = "right"
            [[key]]
            key = "Ctrl+C"
            cmd = "run notepad {sel}"
            [[key]]
            key = "Delete"
            cmd = ""
            [[key]]
            key = "Bogus+Q"
            cmd = "x"
            "#,
        ));
        assert_eq!(warn.len(), 1);
        assert_eq!(cfg.theme, "light");
        assert_eq!(cfg.layout.tree, TreeSide::Right);
        assert_eq!(cfg.command_for(KeyChord::parse("ctrl+c").unwrap()), Some("run notepad {sel}"));
        assert_eq!(cfg.command_for(KeyChord::parse("Delete").unwrap()), None);
        let (_, warn) = Config::load(Some("theme = ["));
        assert_eq!(warn.len(), 1);
    }
}
