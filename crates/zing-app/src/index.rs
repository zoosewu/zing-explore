//! 與 NTFS 索引服務（zing-index）的互動：資料夾大小、樹狀列的子資料夾、安裝與移除。
//!
//! - 進入資料夾（列舉完成）時向服務查詢所有子資料夾的大小；服務沒有執行、磁碟沒有索引（非 NTFS、
//!   網路磁碟…）或索引還在建立時，改用逐資料夾掃描（`sizes.rs`，設定 `[folder_sizes] auto`）。
//! - 每 2 秒以變動標記輪詢目前顯示的資料夾：沒有變動時服務只回「沒變」，有變動才送新的大小。
//! - 查詢在單一背景執行緒進行（每次約 1 ms），UI 不等待；隔離模式（效能、冒煙測試）不使用索引，結果才可重現。
//! - 啟動時（第一幀之後）詢問服務的版號，比 `SERVICE_VERSION` 舊就以 UAC 執行 `zing-index --install` 更新。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zing_core::dirsize::DirSize;
use zing_core::indexproto::{self, Features, QueryError, Request, Response};
use zing_core::text::{natural_cmp, wide_z};

use crate::app::App;
use crate::model::Children;
use crate::services::{Msg, Pool};
use crate::sizes::{SizeInfo, SizeState, key};

/// 從索引取得資料夾的總大小（位元組）；服務不可用、沒有索引或無權列出時回傳 None
pub fn folder_bytes(path: &str) -> Option<u64> {
    match indexproto::query(&Request::Children { path: path.into(), since: 0 }) {
        Ok(Response::Children { totals, .. }) => Some(totals.bytes),
        _ => None,
    }
}

/// 從索引取得子資料夾（樹狀列用）；服務不可用時回傳 None
pub fn subdirs(path: &str, show_hidden: bool) -> Option<Children> {
    let Ok(Response::Children { children, .. }) = indexproto::query(&Request::Children { path: path.into(), since: 0 })
    else {
        return None;
    };
    let mut v: Vec<(Vec<u16>, String, Option<bool>)> = children
        .into_iter()
        .filter(|c| show_hidden || !c.hidden)
        .map(|c| {
            let sub = if show_hidden { c.subdirs } else { c.visible_subdirs };
            (wide_z(&c.name), c.name, sub)
        })
        .collect();
    v.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    let (names, subdirs) = v.into_iter().map(|(_, n, s)| (n, s)).unzip();
    Some(Children::new(names, subdirs))
}

/// zing-index 的操作（以 UAC 執行）
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    /// 安裝，或改變已安裝的服務開啟的功能
    Install(Features),
    /// 已安裝的服務比較舊（版號）
    Update(u32),
    Uninstall,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl App {
    fn index_pool(&mut self) -> &Pool {
        self.sizes.query_pool.get_or_insert_with(|| Pool::background(1, "zing-index-query"))
    }

    /// 向索引服務查詢 `parent` 底下所有子資料夾的大小；`since` 為上次的變動標記（0 表示一定要回內容）
    fn query_index_sizes(&mut self, parent: String, since: u64) {
        if !self.sizes.inflight.insert(key(&parent)) {
            return;
        }
        let n = self.notifier.clone();
        self.index_pool().spawn(move || {
            let result = indexproto::query(&Request::Children { path: parent.clone(), since });
            n.send(Msg::IndexSizes { parent, result });
        });
    }

    /// 進入資料夾（列舉完成）時：有索引就查詢，否則依設定逐資料夾計算
    pub fn folder_sizes_on_enter(&mut self, p: usize, t: usize) {
        let path = self.panes[p].tabs[t].path.clone();
        // 壓縮檔裡的資料夾不是真的資料夾，不計算大小
        if path.is_empty() || t != self.panes[p].active || zing_core::archive::is_inside(&path) {
            return;
        }
        if self.isolated {
            self.auto_folder_sizes(p, t);
            return;
        }
        self.query_index_sizes(path, 0);
    }

    pub fn on_index_sizes(&mut self, parent: String, result: Result<Response, QueryError>) {
        let parent_key = key(&parent);
        self.sizes.inflight.remove(&parent_key);
        match result {
            Ok(Response::Children { touched, children, .. }) => {
                self.sizes.index_touched.insert(parent_key.clone(), touched);
                let when = now_secs();
                for c in children {
                    let t = c.totals;
                    let size = DirSize { bytes: t.bytes, files: t.files, dirs: t.dirs, denied: 0 };
                    self.sizes.set_info(&parent, &c.name, SizeInfo { size, state: SizeState::Fresh, when });
                }
                self.sizes.mark_dirty(parent_key);
                self.apply_size_updates();
                self.invalidate();
            }
            Ok(Response::Same { .. }) => {}
            Ok(Response::Scanning { percent }) => {
                // 索引建立完成前先逐資料夾計算，之後輪詢時改用索引
                self.sizes.index_touched.insert(parent_key, 0);
                self.set_background_status(tr!("索引服務正在建立索引（{percent}%），暫時逐資料夾計算大小", percent));
                self.fallback_sizes(&parent);
            }
            Ok(_) | Err(_) => {
                if matches!(result, Err(QueryError::NotRunning)) && !self.sizes.hinted {
                    self.sizes.hinted = true;
                    self.set_background_status(tr!("提示：在設定的「系統」開啟 NTFS 索引服務的「資料夾大小」，就能立即顯示所有資料夾的大小"));
                }
                self.sizes.index_touched.remove(&parent_key);
                self.fallback_sizes(&parent);
            }
        }
    }

    /// 沒有索引時：顯示這個資料夾的分頁依設定逐資料夾計算
    fn fallback_sizes(&mut self, parent: &str) {
        for p in 0..self.panes.len() {
            let t = self.panes[p].active;
            if self.panes[p].tabs[t].path.eq_ignore_ascii_case(parent) {
                self.auto_folder_sizes(p, t);
            }
        }
    }

    /// 定時（TIMER_INDEX）：目前顯示、且有索引的資料夾向服務確認是否有變動
    pub fn poll_index(&mut self) {
        let paths: Vec<String> = self
            .panes
            .iter()
            .map(|pane| pane.tab().path.clone())
            .filter(|p| self.sizes.index_touched.contains_key(&key(p)))
            .collect();
        for path in paths {
            let since = self.sizes.index_touched.get(&key(&path)).copied().unwrap_or(0);
            self.query_index_sizes(path, since);
        }
    }

    /// 啟動時（第一幀之後）：已安裝的服務比這版 zing 舊就更新；沒有安裝時不做任何事
    pub fn check_index_version(&mut self) {
        // 每個程序只檢查一次（多個視窗共用同一個服務）
        static CHECKED: AtomicBool = AtomicBool::new(false);
        if self.isolated || CHECKED.swap(true, Ordering::Relaxed) {
            return;
        }
        let n = self.notifier.clone();
        self.index_pool().spawn(move || {
            let installed = indexproto::installed_version(&indexproto::query(&Request::Version));
            if let Some(v) = installed.filter(|&v| v < indexproto::SERVICE_VERSION) {
                n.send(Msg::IndexOutdated { installed: v });
            }
        });
    }

    /// 在背景查詢索引服務開啟的功能（設定、歡迎畫面的開關；沒有安裝時全部關閉）；隔離模式不使用索引：
    /// 一開始視為沒有安裝，之後保留開關切換的結果（只在記憶體中）
    pub fn query_index_features(&mut self) {
        if self.isolated {
            if self.index_features.is_none() {
                self.on_index_features(Features::NONE);
            }
            return;
        }
        let n = self.notifier.clone();
        self.index_pool().spawn(move || {
            let installed = indexproto::installed_version(&indexproto::query(&Request::Version)).is_some();
            // 版號 5 以前安裝的服務沒有記錄功能：全部開啟
            let features = if installed { Features::installed().unwrap_or(Features::ALL) } else { Features::NONE };
            n.send(Msg::IndexFeatures(features));
        });
    }

    pub fn on_index_outdated(&mut self, installed: u32) {
        self.run_index_tool(Tool::Update(installed));
    }

    /// 命令：index.install、index.uninstall、index.status（開啟設定的「NTFS 索引服務」，狀態顯示在開關下方）
    pub fn index_command(&mut self, cmd: &str) {
        match cmd {
            "index.install" => self.run_index_tool(Tool::Install(Features::ALL)),
            "index.uninstall" => self.run_index_tool(Tool::Uninstall),
            _ => self.open_settings_on(zing_core::prefs::Kind::IndexSizes),
        }
    }

    /// 重新查詢是否已安裝與服務的狀態（設定切到有「NTFS 索引服務」的分頁、安裝或移除之後）
    pub fn refresh_index_info(&mut self) {
        self.query_index_features();
        self.index_status();
    }

    pub fn on_index_features(&mut self, features: Features) {
        self.index_features = Some(features);
        self.invalidate();
    }

    pub fn on_index_status(&mut self, text: String, error: bool) {
        self.index_note = Some((text, error));
        self.invalidate();
    }

    /// 設定的開關：開啟或關閉一項功能（`search`：全磁碟搜尋，否則資料夾大小），每次都經 UAC；
    /// 關閉最後一項就是移除服務，先確認
    pub fn toggle_index_feature(&mut self, search: bool) {
        let Some(mut next) = self.index_features else { return };
        if search {
            next.search = !next.search;
        } else {
            next.sizes = !next.sizes;
        }
        if next.any() {
            self.set_index_features(next);
        } else {
            self.confirm(tr!("確定要移除 NTFS 索引服務嗎？\n資料夾大小改回逐一掃描，全磁碟搜尋無法使用"), tr_key!("移除"), |a| {
                a.set_index_features(Features::NONE)
            });
        }
    }

    /// 讓服務只開啟這些功能（已確認過）：沒有安裝就安裝，全部關閉就移除；隔離模式不跳出 UAC，只在記憶體中切換
    pub fn set_index_features(&mut self, features: Features) {
        if self.index_features == Some(features) {
            return;
        }
        if self.isolated {
            self.on_index_features(features);
            self.index_status();
            return;
        }
        self.run_index_tool(if features.any() { Tool::Install(features) } else { Tool::Uninstall });
    }

    fn index_status(&mut self) {
        // 隔離模式不連到服務：依開關（只在記憶體中）顯示
        if self.isolated {
            let text = if self.index_features.is_some_and(Features::any) { tr!("已啟用") } else { tr!("沒有啟用") };
            self.on_index_status(text.to_string(), false);
            return;
        }
        let n = self.notifier.clone();
        self.index_pool().spawn(move || {
            let (text, error) = match indexproto::query(&Request::Status) {
                Ok(Response::Status(vols)) => {
                    let parts: Vec<String> = vols
                        .iter()
                        .map(|v| match v.state.as_str() {
                            "ready" => tr!("{volume} 就緒（{dirs} 個資料夾）", volume = v.volume, dirs = v.dirs),
                            "scanning" => tr!("{volume} 建立中 {percent}%", volume = v.volume, percent = v.detail),
                            _ => tr!("{volume} 錯誤：{detail}", volume = v.volume, detail = v.detail),
                        })
                        .collect();
                    (parts.join(tr!("、")), false)
                }
                Err(QueryError::NotRunning) => (tr!("沒有啟用").into(), false),
                Ok(_) => (tr!("索引服務回應異常").into(), true),
                Err(QueryError::Failed(e)) => (tr!("無法查詢索引服務：{e}", e), true),
            };
            n.send(Msg::IndexStatus { text, error });
        });
    }

    /// 以系統管理員身分（UAC）執行程式旁的 zing-index，結束後在狀態列回報
    fn run_index_tool(&mut self, tool: Tool) {
        let exe = crate::settings::app_dir().join("zing-index.exe");
        let latest = indexproto::SERVICE_VERSION;
        if !exe.is_file() {
            let text = match tool {
                Tool::Update(v) => tr!("索引服務是舊版（版號 {v}，最新 {latest}），但找不到 {exe} 無法更新", v, latest, exe = exe.display()),
                _ => tr!("找不到 {exe}", exe = exe.display()),
            };
            self.set_status(text, true);
            return;
        }
        self.set_status(
            match tool {
                Tool::Install(_) => tr!("正在設定索引服務（需要系統管理員權限）…").to_string(),
                Tool::Update(v) => tr!("索引服務是舊版（版號 {v}，最新 {latest}），正在更新：請在 UAC 視窗確認", v, latest),
                Tool::Uninstall => tr!("正在移除索引服務…").to_string(),
            },
            false,
        );
        let n = self.notifier.clone();
        // 直接以系統管理員身分（UAC）執行 zing-index，等它結束並依結束代碼回報；
        // 不用 std::process::Command（會多帶約 0.1 MB 的程式碼進執行檔）
        std::thread::spawn(move || {
            // 自動更新不指定功能：服務維持使用者原本開啟的
            let arg = match tool {
                Tool::Install(f) => format!("--install --features={}", f.to_arg()),
                Tool::Update(_) => "--install".into(),
                Tool::Uninstall => "--uninstall".into(),
            };
            let (text, error) = match run_elevated(&exe.to_string_lossy(), &arg) {
                Ok(0) => (
                    match tool {
                        Tool::Install(_) => tr!("已設定索引服務，正在建立索引").to_string(),
                        Tool::Update(_) => tr!("已更新索引服務（版號 {latest}）", latest),
                        Tool::Uninstall => tr!("已移除索引服務").to_string(),
                    },
                    false,
                ),
                Ok(code) => (
                    tr!(
                        "索引服務操作失敗（結束代碼 {code}），詳見 {log}",
                        code,
                        log = r"C:\Windows\System32\config\systemprofile\AppData\Local\zing-explore\index.log"
                    ),
                    true,
                ),
                Err(None) => (
                    if let Tool::Update(_) = tool {
                        tr!("已取消更新索引服務（下次啟動 zing 時會再詢問）").to_string()
                    } else {
                        tr!("已取消").to_string()
                    },
                    false,
                ),
                Err(Some(e)) => (tr!("無法執行 zing-index：{e}", e), true),
            };
            n.send(Msg::IndexAction { text, error, changed: !error });
        });
    }

    pub fn on_index_action(&mut self, text: String, error: bool, changed: bool) {
        self.set_status(text, error);
        if changed {
            self.refresh_index_info();
            // 服務剛安裝或移除：重新查詢目前顯示的資料夾
            self.sizes.index_touched.clear();
            self.sizes_for_shown_tabs();
        }
    }
}

/// 以 UAC 執行程式（不顯示主控台視窗）並等待結束，回傳結束代碼；使用者取消時為 Err(None)
pub(crate) fn run_elevated(file: &str, args: &str) -> Result<u32, Option<String>> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::PCWSTR;

    let (file, args, verb) = (wide_z(file), wide_z(args), wide_z("runas"));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return Err((e.code() != ERROR_CANCELLED.to_hresult()).then(|| e.message()));
        }
        let _ = WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Ok(code)
    }
}
