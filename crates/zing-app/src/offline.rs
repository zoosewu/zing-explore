//! 網路磁碟離線時顯示上次看到的內容（格式與淘汰規則在 `zing_core::offline`）。
//!
//! 網路位置（UNC、對應的網路磁碟機）列舉成功就記下內容：整個程序共用的記憶體（`MEM`）與
//! `%LOCALAPPDATA%\zing-explore\offline\`（最多 `MAX_FOLDERS` 個，最久沒更新的先刪）。
//! 列舉超過 `SLOW` 還沒結果就先顯示記下的內容（標示「正在連線」），連不上（`EnumError::Offline`）就留著並標示「離線」，
//! 連上了就換成真的內容（services.rs 的 `load_dir`、`Msg::Cached`）。只在工作池的執行緒讀寫，隔離模式只用記憶體。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zing_core::listing::Listing;
use zing_core::offline::{self, MAX_FOLDERS};

use crate::gfx::{Font, Rect};

/// 列舉超過這麼久還沒有結果，就先顯示記下的內容
pub const SLOW: Duration = Duration::from_millis(1500);

/// 記憶體裡最多放多少個項目（所有資料夾合計），超過時丟掉最舊的資料夾（磁碟上還有）
const MEM_ENTRIES: usize = 200_000;

/// 小寫路徑 → (看到的時間, 內容)；`order` 由舊到新
struct Mem {
    map: HashMap<String, (u64, Arc<Listing>)>,
    order: Vec<String>,
}

static MEM: Mutex<Option<Mem>> = Mutex::new(None);

/// 寫進磁碟（隔離模式關閉：效能、冒煙測試不碰使用者的資料）
pub static DISK: AtomicBool = AtomicBool::new(true);

/// 冒煙測試：這個資料夾之下當成網路位置；`TEST_DOWN` 時列舉回報連不上
#[cfg(feature = "smoke")]
pub static TEST_NETWORK: Mutex<Option<String>> = Mutex::new(None);
#[cfg(feature = "smoke")]
pub static TEST_DOWN: AtomicBool = AtomicBool::new(false);

/// UNC 路徑或網路磁碟機（不碰網路：GetDriveTypeW 只看磁碟機的種類）
pub fn is_network(p: &str) -> bool {
    #[cfg(feature = "smoke")]
    if let Some(prefix) = TEST_NETWORK.lock().unwrap().as_deref()
        && zing_core::path::is_ancestor_or_self(prefix, p)
    {
        return true;
    }
    if p.starts_with(r"\\") {
        return !p.starts_with(r"\\?\") && !p.starts_with(r"\\.\");
    }
    if p.len() < 2 || p.as_bytes()[1] != b':' {
        return false;
    }
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    let root: Vec<u16> = format!("{}\\", &p[..2]).encode_utf16().chain([0]).collect();
    unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

/// 冒煙測試：模擬連不上
#[cfg(feature = "smoke")]
pub fn test_down(p: &str) -> bool {
    TEST_DOWN.load(Ordering::Relaxed) && TEST_NETWORK.lock().unwrap().as_deref().is_some_and(|prefix| zing_core::path::is_ancestor_or_self(prefix, p))
}

fn dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("zing-explore").join("offline"))
}

/// 現在的 FILETIME
pub fn now() -> u64 {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (unix.as_secs() + 11_644_473_600) * 10_000_000 + unix.subsec_nanos() as u64 / 100
}

/// 列舉成功：記下內容（工作池的執行緒）
pub fn remember(path: &str, listing: &Arc<Listing>) {
    let seen = now();
    put_mem(path, seen, listing.clone());
    if !DISK.load(Ordering::Relaxed) {
        return;
    }
    zing_core::guard::io("寫入離線快取");
    let Some(dir) = dir() else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let file = dir.join(offline::file_name(path));
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, offline::encode(path, seen, listing)).is_ok() && std::fs::rename(&tmp, &file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    // 超過上限：刪掉最久沒更新的
    let files: Vec<(String, u64)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok().filter(|n| n.ends_with(".bin"))?;
            let t = e.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            Some((name, t))
        })
        .collect();
    for name in offline::evict(files, MAX_FOLDERS) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// 記下的內容：(看到的時間, 內容)；先找記憶體，再讀磁碟（工作池的執行緒）
pub fn recall(path: &str) -> Option<(u64, Arc<Listing>)> {
    let key = path.to_lowercase();
    if let Some(Some(hit)) = MEM.lock().ok().map(|m| m.as_ref().and_then(|m| m.map.get(&key).cloned())) {
        return Some(hit);
    }
    if !DISK.load(Ordering::Relaxed) {
        return None;
    }
    zing_core::guard::io("讀取離線快取");
    let bytes = std::fs::read(dir()?.join(offline::file_name(path))).ok()?;
    let (saved, seen, listing) = offline::decode(&bytes)?;
    if saved.to_lowercase() != key {
        return None;
    }
    let listing = Arc::new(listing);
    put_mem(path, seen, listing.clone());
    Some((seen, listing))
}

fn put_mem(path: &str, seen: u64, listing: Arc<Listing>) {
    let Ok(mut guard) = MEM.lock() else { return };
    let mem = guard.get_or_insert_with(|| Mem { map: HashMap::new(), order: Vec::new() });
    let key = path.to_lowercase();
    mem.order.retain(|k| *k != key);
    mem.order.push(key.clone());
    mem.map.insert(key, (seen, listing));
    let total = |m: &Mem| m.map.values().map(|(_, l)| l.len()).sum::<usize>();
    while mem.order.len() > 1 && (mem.order.len() > MAX_FOLDERS || total(mem) > MEM_ENTRIES) {
        let old = mem.order.remove(0);
        mem.map.remove(&old);
    }
}


/// 連不上（不是還在連線）
fn offline_down(tab: &crate::model::Tab) -> bool {
    tab.offline.is_some_and(|o| o.confirmed) && !tab.is_loading()
}

const RETRY: &str = zing_core::tr_key!("重試");

impl crate::app::App {
    /// 列的右側「重試」的範圍（與更新的橫幅的按鈕相同大小）；還在連線時沒有
    pub fn offline_retry_rect(&self, bar: Rect, tab: &crate::model::Tab) -> Rect {
        if !offline_down(tab) {
            return Rect::new(bar.r, bar.t, bar.r, bar.t);
        }
        let h = (bar.h() - 10.0).max(18.0);
        let w = self.gfx.measure(zing_core::i18n::tr(RETRY), Font::Text) + 24.0;
        let t = bar.t + (bar.h() - h) / 2.0;
        Rect::new(bar.r - 8.0 - w, t, bar.r - 8.0, t + h)
    }

    /// 分頁列下方的一列：顯示的是什麼時候看到的內容、還在連線或連不上
    pub fn paint_offline(&self, p: usize, pl: &crate::view::PaneLayout) {
        let (Some((bar, retry)), Some(off)) = (pl.offline, self.panes[p].tab().offline) else { return };
        let c = &self.theme.color;
        let g = &self.gfx;
        let time = zing_core::format::filetime_local(off.seen);
        let down = offline_down(self.panes[p].tab());
        let text = if down {
            zing_core::tr!("無法連線，顯示的是 {time} 看到的內容", time)
        } else {
            zing_core::tr!("正在連線…先顯示 {time} 看到的內容", time)
        };
        g.fill(bar, c.background);
        g.fill(bar, if down { c.error } else { c.accent }.with_alpha(0x2a));
        g.hline(bar.l, bar.r, bar.b - 1.0, c.border);
        g.text(&text, Font::Text, Rect::new(bar.l + 16.0, bar.t, retry.l - 8.0, bar.b), c.text);
        if down {
            self.paint_button(retry, RETRY, false, self.hover == crate::view::Hit::OfflineRetry(p));
        }
    }

    /// 「重試」：重新列舉這個窗格使用中的分頁
    pub fn offline_retry(&mut self, p: usize) {
        let t = self.panes[p].active;
        self.refresh(p, t);
        self.invalidate();
    }
}
