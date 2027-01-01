//! 壓縮檔當資料夾瀏覽（規則與 zip 的讀取在 `zing_core::archive`）：列出壓縮檔裡的資料夾、唯讀的限制。
//!
//! zip 讀中央目錄（快取最近一個），其他格式經 Shell 的命名空間（Windows 內建的壓縮資料夾）列舉。開啟、複製、拖出
//! 裡面的項目交給 Shell，裡面的壓縮檔先解到暫存資料夾再進入（`App::open_nested_archive`）（`SHParseDisplayName` 認得 `專案.zip\src\a.rs` 這種路徑）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::core::{GUID, Interface, PCWSTR};
use zing_core::archive::{ZipIndex, is_zip, splits};
use zing_core::enumerate::{EnumError, enumerate};
use zing_core::listing::{ATTR_DIRECTORY, Listing};
use zing_core::text::wide_z;

use crate::app::App;
use crate::services::Msg;
use crate::shell::FileOp;

/// 列出資料夾；壓縮檔裡的路徑改讀壓縮檔（在背景執行緒呼叫）
pub fn list_folder(path: &str, dirs_only: bool, cancel: &AtomicBool, progress: impl FnMut(&Listing)) -> Result<Listing, EnumError> {
    for (arc, inner) in splits(path) {
        zing_core::guard::io("確認壓縮檔");
        // 名稱像壓縮檔的資料夾照一般資料夾列舉
        if !std::path::Path::new(&zing_core::path::long_form(arc)).is_file() {
            continue;
        }
        return if is_zip(arc) { zip_index(arc)?.list(inner, dirs_only, cancel) } else { shell_list(path, dirs_only, cancel) };
    }
    enumerate(path, dirs_only, cancel, progress)
}

/// 分頁開著的資料夾還在不在。壓縮檔（與裡面的資料夾）看壓縮檔本身：它是檔案，不能只用 `is_dir`
pub fn folder_exists(path: &str) -> bool {
    zing_core::guard::io("確認資料夾是否還在");
    let on_disk = |p: &str| std::path::PathBuf::from(zing_core::path::long_form(p));
    on_disk(path).is_dir() || splits(path).any(|(arc, _)| on_disk(arc).is_file())
}

/// 最近讀過的 zip 目錄（在壓縮檔裡換資料夾不必重讀）：以路徑、大小、修改時間判斷是否過時
static ZIP_CACHE: Mutex<Option<CachedZip>> = Mutex::new(None);

/// (壓縮檔的路徑, 大小, 修改時間, 目錄)
type CachedZip = (String, u64, std::time::SystemTime, Arc<ZipIndex>);

fn zip_index(arc: &str) -> Result<Arc<ZipIndex>, EnumError> {
    let meta = std::fs::metadata(zing_core::path::long_form(arc)).map_err(|_| EnumError::NotFound)?;
    let stamp = (meta.len(), meta.modified().unwrap_or(std::time::UNIX_EPOCH));
    if let Ok(c) = ZIP_CACHE.lock()
        && let Some((p, len, at, idx)) = c.as_ref()
        && p.eq_ignore_ascii_case(arc)
        && (*len, *at) == stamp
    {
        return Ok(idx.clone());
    }
    let idx = Arc::new(ZipIndex::read(arc)?);
    if let Ok(mut c) = ZIP_CACHE.lock() {
        *c = Some((arc.to_string(), stamp.0, stamp.1, idx.clone()));
    }
    Ok(idx)
}

/// System.Size、System.DateModified
const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
const PKEY_DATE_MODIFIED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 14 };

/// 經 Shell 的命名空間列舉（7z、rar、tar…）
fn shell_list(path: &str, dirs_only: bool, cancel: &AtomicBool) -> Result<Listing, EnumError> {
    zing_core::guard::io("經 Shell 列出壓縮檔");
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = unsafe { shell_list_inner(path, dirs_only, cancel) };
    if init.is_ok() {
        unsafe { CoUninitialize() };
    }
    result
}

unsafe fn shell_list_inner(path: &str, dirs_only: bool, cancel: &AtomicBool) -> Result<Listing, EnumError> {
    let w = wide_z(path);
    let folder: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.map_err(|_| EnumError::NotFound)?;
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }.map_err(|e| EnumError::Other(e.message()))?;
    let mut out = Listing::default();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(EnumError::Cancelled);
        }
        let mut next = [None];
        let mut fetched = 0;
        if unsafe { items.Next(&mut next, Some(&mut fetched)) }.is_err() || fetched == 0 {
            break;
        }
        let Some(item) = next[0].take() else { break };
        // 壓縮檔裡的壓縮檔在 Shell 也是資料夾（同時是資料流），當成檔案
        let attrs = unsafe { item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) }.unwrap_or_default();
        let dir = attrs.0 & SFGAO_FOLDER.0 != 0 && attrs.0 & SFGAO_STREAM.0 == 0;
        if dirs_only && !dir {
            continue;
        }
        let Ok(name) = (unsafe { item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) }) else { continue };
        let text = unsafe { name.to_string() }.unwrap_or_default();
        unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
        let item2 = item.cast::<IShellItem2>().ok();
        let size = if dir { 0 } else { item2.as_ref().and_then(|i| unsafe { i.GetUInt64(&PKEY_SIZE) }.ok()).unwrap_or(0) };
        let modified = item2
            .as_ref()
            .and_then(|i| unsafe { i.GetFileTime(&PKEY_DATE_MODIFIED) }.ok())
            .map_or(0, |f| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64);
        out.push_str(&text, if dir { ATTR_DIRECTORY } else { 0 }, size, modified);
    }
    Ok(out)
}

/// 作業會改變壓縮檔的內容（放進、刪除、改名、移出）：壓縮檔是唯讀的
pub fn op_writes_archive(op: &FileOp) -> bool {
    let inside = |p: &String| zing_core::archive::is_inside(p) && !is_archive_itself(p);
    match op {
        FileOp::Transfer { sources, dest, mov } => inside(dest) || (*mov && sources.iter().any(inside)),
        FileOp::Delete { paths, .. } => paths.iter().any(inside),
        FileOp::Rename { path, .. } => inside(path),
        FileOp::NewFolder { dir } | FileOp::NewFile { dir } | FileOp::NewFileWith { dir, .. } | FileOp::BatchRename { dir, .. } => zing_core::archive::is_inside(dir),
        FileOp::Sync { copies, removes } => copies.iter().any(|(_, dest)| zing_core::archive::is_inside(dest)) || removes.iter().any(inside),
        FileOp::SetBackground { dir, .. } => zing_core::archive::is_inside(dir),
        FileOp::Restore { .. } => false,
    }
}

/// 路徑是壓縮檔本身（`D:\a.zip`）：對它的刪除、改名、移動是一般的檔案作業
fn is_archive_itself(p: &str) -> bool {
    splits(p).next().is_some_and(|(_, inner)| inner.is_empty())
}

/// 解出來的內層壓縮檔放的資料夾：每次開啟一個子資料夾
fn nested_dir(isolated: bool) -> Option<PathBuf> {
    if isolated {
        return Some(zing_core::testdir::dir().join("zing-nested"));
    }
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("zing-explore").join("nested"))
}

/// 刪除 `age` 以前解出來的（最近的可能還開在分頁裡、或要還原的工作階段中）
fn clean_nested(dir: &Path, age: Duration) {
    zing_core::guard::io("清理解出來的內層壓縮檔");
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d >= age));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// 在 `root` 下的新資料夾解出 `file`（壓縮檔裡的路徑），回傳解出來的完整路徑
fn extract_nested(root: &Path, file: &str, hwnd: isize) -> Result<String, String> {
    zing_core::guard::io("解出內層壓縮檔");
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = root.join(format!("{stamp:x}"));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let out = dir.join(zing_core::path::file_name(file));
    let copied = crate::shell::copy_out(hwnd, file, &dir.to_string_lossy()).map_err(|e| e.message());
    match copied {
        Ok(()) if out.is_file() => Ok(out.to_string_lossy().into_owned()),
        r => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(r.err().unwrap_or_else(|| tr!("找不到檔案").to_string()))
        }
    }
}

impl App {
    /// 開啟壓縮檔裡的壓縮檔：先解到暫存資料夾，再像一般的壓縮檔進入。不交給 Shell 開啟：它解出來的暫存檔在啟動程式後
    /// 立即刪除，預設的檔案總管是 zing 時（defaultapp.rs）傳來的路徑就不存在了
    pub fn open_nested_archive(&mut self, file: String) {
        let Some(root) = nested_dir(self.isolated) else { return };
        let name = zing_core::path::file_name(&file).to_string();
        self.set_status(tr!("正在解壓縮 {name}…", name), false);
        let (n, from) = (self.notifier.clone(), self.tab().path.clone());
        std::thread::spawn(move || {
            let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            match extract_nested(&root, &file, n.hwnd()) {
                Ok(file) => n.send(Msg::NestedArchive { from, file }),
                Err(e) => n.status(tr!("無法解壓縮 {name}：{e}", name, e), true),
            }
            if init.is_ok() {
                unsafe { CoUninitialize() };
            }
        });
    }

    /// 解好了：還在原本的壓縮檔裡才進入（使用者已經去別的地方就不打斷）
    pub fn on_nested_archive(&mut self, from: &str, file: String) {
        self.status = None;
        if self.tab().path == from {
            self.navigate(self.active_pane, file, true);
        }
        self.invalidate();
    }

    /// 啟動時（第一幀之後）刪除一天以前解出來的
    pub fn clean_nested_archives(&self) {
        if let Some(dir) = nested_dir(self.isolated).filter(|_| !self.isolated) {
            self.pool.spawn(move || clean_nested(&dir, Duration::from_secs(24 * 3600)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_nested_archives_are_cleaned() {
        let dir = zing_core::testdir::dir().join(format!("zing-nested-clean-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join(r"a\inner.zip"), b"x").unwrap();
        clean_nested(&dir, Duration::from_secs(3600));
        assert!(dir.join(r"a\inner.zip").is_file(), "剛解出來的留著");
        clean_nested(&dir, Duration::ZERO);
        assert!(!dir.join("a").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_open_archive_still_exists() {
        let dir = zing_core::testdir::dir().join(format!("zing-archive-exists-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let arc = dir.join("a.zip");
        std::fs::write(&arc, "x").unwrap();
        let p = |s: &str| dir.join(s).to_string_lossy().into_owned();
        let found = [p(""), p("a.zip"), p(r"a.zip\sub"), p("b.zip"), p(r"b.zip\sub"), p("c")].map(|x| folder_exists(x.trim_end_matches('\\')));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, [true, true, true, false, false, false]);
    }

    #[test]
    fn only_changes_inside_an_archive_are_refused() {
        let t = |sources: &[&str], dest: &str, mov| FileOp::Transfer { sources: sources.iter().map(|s| s.to_string()).collect(), dest: dest.into(), mov };
        assert!(!op_writes_archive(&t(&[r"D:\a.zip\x.txt"], r"D:\out", false)), "複製出來可以");
        assert!(op_writes_archive(&t(&[r"D:\a.zip\x.txt"], r"D:\out", true)), "移出來會刪除壓縮檔裡的項目");
        assert!(op_writes_archive(&t(&[r"D:\x.txt"], r"D:\a.zip\src", false)));
        assert!(!op_writes_archive(&t(&[r"D:\a.zip"], r"D:\out", true)), "移動壓縮檔本身可以");
        assert!(op_writes_archive(&FileOp::Delete { paths: vec![r"D:\a.zip\x".into()], permanent: false }));
        assert!(!op_writes_archive(&FileOp::Delete { paths: vec![r"D:\a.zip".into()], permanent: false }));
        assert!(op_writes_archive(&FileOp::Rename { path: r"D:\a.7z\x".into(), new_name: "y".into() }));
        assert!(op_writes_archive(&FileOp::NewFolder { dir: r"D:\a.zip".into() }));
        assert!(!op_writes_archive(&FileOp::NewFolder { dir: r"D:\資料".into() }));
    }
}
