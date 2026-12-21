//! 刪除前檢查檔案是否被其他程式佔用。
//!
//! 執行中的程式（exe、載入中的 dll）刪除時 Windows 回報「存取被拒」，Shell 的 IFileOperation 因此以為是權限不足，
//! 跳出「需要系統管理員權限」與 UAC 重試，重試照樣失敗，最後只說需要權限、不說檔案正在使用。
//! 所以刪除的作業先在作業執行緒檢查：以寫入與刪除的權限開啟（不寫入，被佔用時是共用違規），被佔用就不交給 Shell，
//! 以 Restart Manager 查出佔用的程式，直接說明。跨磁碟的移動（複製後刪除來源）同樣先檢查來源。
//!
//! 資料夾改名、同磁碟移動資料夾：裡面任何一個檔案被開著（即使允許共用）也是「存取被拒」，但裡面的程式在執行
//! 不影響，事先猜不準，所以先自己改名（`move_dir`）：成功就完成；存取被拒時查資料夾裡的檔案被誰開著，
//! 查到就說明，查不到（真的沒有權限）或其他錯誤（同名已存在要問是否合併…）才交給 Shell。
//! 檔案本身改名不檢查：執行中的 exe 可以改名，被開著時 Windows 回報共用違規，Shell 會照常說明。

use std::os::windows::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_MORE_DATA, ERROR_SHARING_VIOLATION, GENERIC_ACCESS_RIGHTS};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_DATA, MOVE_FILE_FLAGS, MoveFileExW, OPEN_EXISTING,
};
use windows::Win32::UI::Shell::{SHCNE_RENAMEFOLDER, SHCNF_PATHW, SHChangeNotify};
use windows::Win32::System::RestartManager::{CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmStartSession};
use windows::core::{PCWSTR, PWSTR};
use zing_core::path;
use zing_core::tr;

use zing_core::text::wide_z;

/// 資料夾裡最多花多少時間找被佔用的檔案（很大的資料夾找不完就交給 Shell）
const FOLDER_BUDGET: Duration = Duration::from_millis(300);
/// 說明裡最多列出幾個程式
const MAX_APPS: usize = 3;
/// 查資料夾被誰佔用時最多登記幾個檔案（Restart Manager 約 0.2 ms 一個）
const MAX_FILES: usize = 2000;

/// 自己改名或同磁碟移動資料夾的結果
pub enum DirMove {
    Done,
    /// 裡面有檔案被其他程式開著：說明
    Locked(String),
    /// 交給 Shell（沒有權限要提升、同名已存在要問…）
    Shell,
}

/// 是不是要自己先試的資料夾（不是連結）
pub fn is_plain_dir(p: &str) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
}

/// 冒煙測試：最後一次 `move_dir` 的經過（失敗時看得出原因）
#[cfg(feature = "smoke")]
pub static TEST_LAST_MOVE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// 把資料夾 `from` 改名或移動成 `to`（同一個磁碟區）。存取被拒時先短暫重試：防毒、索引、資料夾大小的計算
/// 常會暫時開著裡面的檔案
pub fn move_dir(from: &str, to: &str) -> DirMove {
    zing_core::guard::io("改名或移動資料夾");
    let (f, t) = (wide_z(from), wide_z(to));
    let try_move = || unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) };
    let mut result = try_move();
    for _ in 0..2 {
        match &result {
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                std::thread::sleep(Duration::from_millis(100));
                result = try_move();
            }
            _ => break,
        }
    }
    let outcome = match &result {
        Ok(()) => {
            unsafe { SHChangeNotify(SHCNE_RENAMEFOLDER, SHCNF_PATHW, Some(f.as_ptr() as _), Some(t.as_ptr() as _)) };
            DirMove::Done
        }
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            let apps = holders(&files_under(from));
            #[cfg(feature = "smoke")]
            {
                *TEST_LAST_MOVE.lock().unwrap() = format!("存取被拒，佔用的程式：{apps:?}");
            }
            if apps.is_empty() { DirMove::Shell } else { DirMove::Locked(dir_refusal(from, &apps)) }
        }
        Err(_) => DirMove::Shell,
    };
    #[cfg(feature = "smoke")]
    if let Err(e) = &result
        && e.code() != ERROR_ACCESS_DENIED.to_hresult()
    {
        *TEST_LAST_MOVE.lock().unwrap() = format!("錯誤 {:?}", e.code());
    }
    outcome
}

/// 資料夾裡的檔案（有時間與數量上限；連結不跟進）
fn files_under(dir: &str) -> Vec<String> {
    let deadline = Instant::now() + FOLDER_BUDGET;
    let (mut files, mut stack) = (Vec::new(), vec![dir.to_string()]);
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            if Instant::now() > deadline || files.len() >= MAX_FILES {
                return files;
            }
            let Ok(m) = e.metadata() else { continue };
            let p = path::join(&d, &e.file_name().to_string_lossy());
            if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                continue;
            }
            if m.is_dir() { stack.push(p) } else { files.push(p) }
        }
    }
    files
}

/// 要刪除的 `paths` 中被其他程式佔用的檔案（資料夾找裡面的檔案，有時間上限）；沒有就是空的
pub fn locked(paths: &[String], cancel: &AtomicBool) -> Vec<String> {
    zing_core::guard::io("檢查要刪除的檔案是否被佔用");
    let deadline = Instant::now() + FOLDER_BUDGET;
    let mut found = Vec::new();
    for p in paths {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 => {
                scan_dir(p, deadline, cancel, &mut found)
            }
            Ok(m) if checkable(m.file_attributes()) && is_locked(p) => found.push(p.clone()),
            _ => {}
        }
    }
    found
}

/// 雲端的預留位置（還沒下載）不開啟：開啟可能觸發下載，也不會有程式佔用；連結不跟進
fn checkable(attrs: u32) -> bool {
    let skip = FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_REPARSE_POINT.0;
    attrs & skip == 0
}

fn scan_dir(dir: &str, deadline: Instant, cancel: &AtomicBool, found: &mut Vec<String>) {
    let mut stack = vec![dir.to_string()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            if Instant::now() > deadline || cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(m) = e.metadata() else { continue };
            let p = path::join(&d, &e.file_name().to_string_lossy());
            if m.is_dir() {
                if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
                    stack.push(p);
                }
            } else if checkable(m.file_attributes()) && is_locked(&p) {
                found.push(p);
            }
        }
    }
}

/// 以寫入與刪除的權限開啟（不寫入任何東西）：其他程式開著它、不允許刪除，或它是執行中的程式時是共用違規。
/// 唯讀、沒有權限等其他錯誤不算（交給 Shell 照常處理）
fn is_locked(p: &str) -> bool {
    let w = wide_z(p);
    let access = GENERIC_ACCESS_RIGHTS(FILE_WRITE_DATA.0 | DELETE.0);
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    match unsafe { CreateFileW(PCWSTR(w.as_ptr()), access.0, share, None, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, None) } {
        Ok(h) => {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
            false
        }
        Err(e) => e.code() == ERROR_SHARING_VIOLATION.to_hresult(),
    }
}

/// 佔用這些檔案的程式名稱（Restart Manager；查不到時是空的）
pub fn holders(files: &[String]) -> Vec<String> {
    zing_core::guard::io("查詢佔用檔案的程式");
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        if RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())).is_err() {
            return Vec::new();
        }
        let wide: Vec<Vec<u16>> = files.iter().map(|f| wide_z(f)).collect();
        let names: Vec<PCWSTR> = wide.iter().map(|w| PCWSTR(w.as_ptr())).collect();
        let mut apps = Vec::new();
        if RmRegisterResources(session, Some(&names), None, None).is_ok() {
            let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
            for _ in 0..3 {
                let (mut needed, mut count, mut reasons) = (0u32, list.len() as u32, 0u32);
                let ptr = if list.is_empty() { None } else { Some(list.as_mut_ptr()) };
                let r = RmGetList(session, &mut needed, &mut count, ptr, &mut reasons);
                if r == ERROR_MORE_DATA {
                    list = vec![RM_PROCESS_INFO::default(); needed as usize];
                    continue;
                }
                if r.is_ok() {
                    list.truncate(count as usize);
                    for info in &list {
                        let n = &info.strAppName;
                        let name = String::from_utf16_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())]);
                        if !name.is_empty() && !apps.contains(&name) {
                            apps.push(name);
                        }
                    }
                }
                break;
            }
        }
        let _ = RmEndSession(session);
        apps
    }
}

/// 拒絕刪除時的說明：哪個檔案、被哪些程式佔用
pub fn refusal(files: &[String], apps: &[String]) -> String {
    let name = files.first().map(|f| path::file_name(f).to_string()).unwrap_or_default();
    let n = files.len();
    let apps = app_list(apps);
    match (n, apps.is_empty()) {
        (0 | 1, true) => tr!("「{name}」正在被其他程式使用，關閉它之後再試一次", name).to_string(),
        (0 | 1, false) => tr!("「{name}」正在被 {apps} 使用，關閉它之後再試一次", name, apps).to_string(),
        (_, true) => tr!("「{name}」等 {n} 個檔案正在被其他程式使用，關閉它們之後再試一次", name, n).to_string(),
        (_, false) => tr!("「{name}」等 {n} 個檔案正在被 {apps} 使用，關閉它們之後再試一次", name, n, apps).to_string(),
    }
}

fn app_list(apps: &[String]) -> String {
    let mut shown: Vec<&str> = apps.iter().take(MAX_APPS).map(String::as_str).collect();
    if apps.len() > MAX_APPS {
        shown.push("…");
    }
    shown.join(tr!("、"))
}

/// 資料夾不能改名、移動時的說明
fn dir_refusal(dir: &str, apps: &[String]) -> String {
    let (name, apps) = (path::file_name(dir), app_list(apps));
    tr!("「{name}」裡有檔案正在被 {apps} 使用，關閉它之後再試一次", name, apps).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_names_file_and_programs() {
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(refusal(&f(&[r"C:\a\x.exe"]), &[]), "「x.exe」正在被其他程式使用，關閉它之後再試一次");
        assert_eq!(refusal(&f(&[r"C:\a\x.exe"]), &f(&["X"])), "「x.exe」正在被 X 使用，關閉它之後再試一次");
        assert_eq!(
            refusal(&f(&[r"C:\a\x.exe", r"C:\a\y.dll"]), &f(&["A", "B", "C", "D"])),
            "「x.exe」等 2 個檔案正在被 A、B、C、… 使用，關閉它們之後再試一次"
        );
    }

    /// 開著不允許共用的檔案被找到（資料夾裡的也是），也查得到佔用的程式（測試程序自己）；關掉之後就不算
    #[test]
    fn finds_open_file_and_its_holder() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = zing_core::testdir::dir().join(format!("zing-inuse-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("sub").join("held.txt");
        std::fs::write(&file, "x").unwrap();
        std::fs::write(dir.join("free.txt"), "y").unwrap();
        let (d, f) = (dir.to_string_lossy().to_string(), file.to_string_lossy().to_string());
        let cancel = AtomicBool::new(false);
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
        assert_eq!(locked(std::slice::from_ref(&f), &cancel), vec![f.clone()]);
        assert_eq!(locked(std::slice::from_ref(&d), &cancel), vec![f.clone()]);
        assert!(!holders(std::slice::from_ref(&f)).is_empty(), "Restart Manager 應找到測試程序");
        drop(held);
        assert!(locked(std::slice::from_ref(&d), &cancel).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 資料夾裡有檔案開著（即使允許共用）不能改名：說明是誰；關掉之後自己改名成功；同名已存在交給 Shell
    #[test]
    fn move_dir_reports_holder_then_succeeds() {
        let dir = zing_core::testdir::dir().join(format!("zing-inuse-dir-{}", std::process::id()));
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(a.join("sub").join("log.txt"), "x").unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().to_string();
        let held = std::fs::File::open(a.join("sub").join("log.txt")).unwrap();
        match move_dir(&s(&a), &s(&b)) {
            DirMove::Locked(m) => assert!(m.starts_with("「a」裡有檔案正在被"), "{m}"),
            _ => panic!("應說明被佔用"),
        }
        drop(held);
        assert!(matches!(move_dir(&s(&a), &s(&c)), DirMove::Shell), "同名已存在");
        assert!(matches!(move_dir(&s(&a), &s(&b)), DirMove::Done));
        assert!(b.join("sub").join("log.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 執行中的程式：刪除時 Windows 回報存取被拒（Shell 因此要求系統管理員權限），這裡要認得出是被佔用
    #[test]
    fn finds_running_program() {
        use std::os::windows::process::CommandExt;
        let dir = zing_core::testdir::dir().join(format!("zing-inuse-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("pingcopy.exe");
        std::fs::copy(r"C:\Windows\System32\PING.EXE", &exe).unwrap();
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = std::process::Command::new(&exe).args(["-n", "20", "127.0.0.1"]).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let e = exe.to_string_lossy().to_string();
        let found = locked(std::slice::from_ref(&e), &AtomicBool::new(false));
        let apps = holders(std::slice::from_ref(&e));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found, vec![e.clone()]);
        assert!(!apps.is_empty(), "Restart Manager 應找到執行中的程式");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
