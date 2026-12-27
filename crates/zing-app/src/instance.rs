//! 已經有 zing 開著時，再次啟動的 zing 把請求轉給它，不另外執行一個程序（多視窗都在同一個程序裡，hub.rs）：
//! 指定了資料夾（命令列參數）就在它的視窗開新分頁，沒有指定就由它開一個新視窗（與再次執行 explorer.exe 相同）。
//!
//! - 只轉給同一個執行檔（路徑相同）的 zing：不同位置的 zing（開發中的版本、另一份可攜版）各自是一個程序，
//!   設定、工作階段本來就各自放在程式旁；否則從另一個位置啟動的新版會變成舊版開的視窗。
//! - 每個 zing（隔離模式除外）開著依執行檔路徑命名的 mutex：它存在表示同一個執行檔的 zing 在執行（或正在啟動）。
//! - 以 WM_COPYDATA 轉給同一個執行檔、看得見的 zing 視窗。mutex 存在但還沒有看得見的視窗（同時開啟多個資料夾，
//!   第一個還在啟動）就等它出現，最多 3 秒。視窗拒絕（隔離模式、正在結束、權限較高的程序收不到）就自己開視窗。
//! - 轉送前 `AllowSetForegroundWindow`：使用者剛開啟的是這個程序，收到的視窗才能把自己帶到前景。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowExW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, WM_COPYDATA,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::app::App;

/// WM_COPYDATA 的 dwData：開啟資料夾（內容是 UTF-16 路徑，空的是「此電腦」）
pub const OPEN_MAGIC: usize = 0x7a69_6e67;
/// WM_COPYDATA 的 dwData：開新視窗（沒有指定資料夾的啟動）
pub const NEW_WINDOW_MAGIC: usize = 0x7a69_6e68;
/// 路徑的上限（位元組）
const MAX_BYTES: u32 = 64 * 1024;

enum Sent {
    Accepted,
    /// 有看得見的 zing 視窗，但都不接受
    Refused,
    NoWindow,
}

/// 啟動時呼叫（建立視窗之前）。`open`：命令列要開啟的資料夾，None 時請執行中的 zing 開新視窗。
/// 回傳 false 表示已轉給執行中的 zing，這個程序直接結束
pub fn start(open: Option<&str>) -> bool {
    let Some(exe) = image_path(unsafe { GetCurrentProcessId() }) else { return true };
    // handle 不關閉：程序結束時才釋放，mutex 在這個執行檔的最後一個 zing 結束後消失
    let existed = match unsafe { CreateMutexW(None, false, &HSTRING::from(mutex_name(&exe))) } {
        Ok(_) => (unsafe { GetLastError() }) == ERROR_ALREADY_EXISTS,
        Err(_) => false,
    };
    if !existed {
        return true;
    }
    let (magic, path) = match open {
        Some(p) => (OPEN_MAGIC, p),
        None => (NEW_WINDOW_MAGIC, ""),
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match send(magic, path, &exe) {
            Sent::Accepted => return false,
            Sent::Refused => return true,
            Sent::NoWindow if Instant::now() >= deadline => return true,
            Sent::NoWindow => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// 執行檔路徑對應的 mutex 名稱（不分大小寫；名稱不能含 `\`，所以用雜湊）
fn mutex_name(exe: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in exe.to_lowercase().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("Local\\zing-explore.instance.{h:016x}")
}

/// 程序的執行檔完整路徑（兩邊都經同一個 API，寫法才一致）；權限不足時 None
fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn send(magic: usize, path: &str, exe: &str) -> Sent {
    let data: Vec<u16> = path.encode_utf16().collect();
    let cds = COPYDATASTRUCT { dwData: magic, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as *mut _ };
    let mut found = false;
    let mut after: Option<HWND> = None;
    while let Ok(h) = unsafe { FindWindowExW(None, after, w!("zing.main"), PCWSTR::null()) } {
        after = Some(h);
        if !unsafe { IsWindowVisible(h) }.as_bool() {
            continue;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        // 另一個位置的 zing 不算
        if !image_path(pid).is_some_and(|p| p.to_lowercase() == exe.to_lowercase()) {
            continue;
        }
        found = true;
        let mut result = 0usize;
        let sent = unsafe {
            let _ = AllowSetForegroundWindow(pid);
            SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG | SMTO_BLOCK, 3000, Some(&mut result))
        };
        if sent.0 != 0 && result == 1 {
            return Sent::Accepted;
        }
    }
    if found { Sent::Refused } else { Sent::NoWindow }
}

/// 收到的 WM_COPYDATA（不是開啟資料夾、開新視窗的回傳 None，交給 DefWindowProc）；接受時回傳 true
pub fn on_copy_data(hwnd: HWND, lparam: LPARAM) -> Option<bool> {
    let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
    if cds.dwData == NEW_WINDOW_MAGIC {
        // 新視窗自己會到前景（它的執行緒由這個程序建立，再次啟動的程序已允許這個程序設定前景）
        return Some(crate::window::with_app(|a| a.new_window_from_outside()).unwrap_or(false));
    }
    if cds.dwData != OPEN_MAGIC {
        return None;
    }
    if cds.cbData > MAX_BYTES || cds.cbData % 2 != 0 {
        return Some(false);
    }
    let path = if cds.cbData == 0 || cds.lpData.is_null() {
        String::new()
    } else {
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2) })
    };
    let accepted = crate::window::with_app(|a| a.open_from_outside(path)).unwrap_or(false);
    if accepted {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
    Some(accepted)
}

impl App {
    /// 另一個程序轉來的資料夾；隔離模式（效能、冒煙測試）與正在結束時不接受
    pub fn open_from_outside(&mut self, path: String) -> bool {
        if self.isolated || self.pending_exit {
            return false;
        }
        self.open_folder(path);
        true
    }

    /// 再次啟動 zing（沒有指定資料夾）：開新視窗，分頁依「啟動時」的設定（還原工作階段時是使用者資料夾）。
    /// 隔離模式與正在結束時不接受
    pub fn new_window_from_outside(&mut self) -> bool {
        if self.isolated || self.pending_exit {
            return false;
        }
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        let (panes, active_pane) = zing_core::startup::initial(self.config.startup, &self.config.start_tabs, &[], 0, &home, None);
        let rect = crate::window::placement(self.hwnd).map(|w| {
            let step = (32.0 * self.gfx.scale()) as i32;
            (w.x + step, w.y + step, w.w, w.h)
        });
        crate::hub::open_window(crate::hub::WindowInit {
            restore: Some(crate::settings::WindowSession {
                panes: panes.into_iter().map(|p| crate::settings::PaneState { tabs: p.tabs, active: p.active, ..Default::default() }).collect(),
                active_pane,
                ..Default::default()
            }),
            rect,
            inherit: Some(self.inherit_for_new_window()),
            ..Default::default()
        });
        true
    }

    /// 開啟資料夾：已經在某個分頁中就切換過去，否則在作用中的窗格加開分頁
    pub fn open_folder(&mut self, path: String) {
        let path = zing_core::path::normalize(&path);
        let found = zing_core::startup::find(self.panes.iter().map(|p| p.tabs.iter().map(|t| t.path.as_str())), &path);
        match found {
            Some((p, t)) => {
                self.active_pane = p;
                self.panes[p].active = t;
                self.sync_tree();
            }
            None => self.open_in_new_tab(path),
        }
        self.focus = crate::app::Focus::List;
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_per_exe() {
        let a = mutex_name(r"E:\Apps\zing\zing.exe");
        assert_eq!(a, mutex_name(r"e:\apps\ZING\Zing.EXE"));
        assert_ne!(a, mutex_name(r"E:\Code\folder\target\release\zing.exe"));
        assert_ne!(mutex_name(r"D:\工具\zing.exe"), mutex_name(r"D:\資料\zing.exe"));
        assert!(!a["Local\\".len()..].contains('\\'));
        // 自己的執行檔路徑讀得到
        let me = image_path(unsafe { GetCurrentProcessId() }).unwrap();
        assert!(std::path::Path::new(&me).is_file(), "{me}");
    }
}
