//! Windows Shell 整合：檔案作業、剪貼簿、右鍵選單、拖放、內容對話方塊。
//!
//! 檔案作業（IFileOperation）在專用的 STA 執行緒執行：複製／移動／刪除排成一條佇列依序執行
//! （進度、暫停、取消見 jobs.rs），重新命名與新增資料夾走另一條，不會被大量複製擋住；
//! 右鍵選單與拖放必須在 UI 執行緒（它們有自己的模態訊息迴圈），
//! 呼叫端要在不持有 App 借用的狀態下呼叫，讓重入的視窗訊息能正常處理。

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use zing_core::{guard, path};
use zing_core::text::wide_z;
use windows::Win32::Foundation::{E_FAIL, HGLOBAL, HWND, LPARAM, LRESULT, POINT, POINTL, S_OK, WPARAM};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize, CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropSource, IDropTarget,
    IDropTarget_Impl, OleGetClipboard, OleSetClipboard, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, CMF_CANRENAME, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE,
    CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, DragQueryFileW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, FileOperation, GCS_VERBW, HDROP, IContextMenu,
    IContextMenu2, IContextMenu3, IDataObjectAsyncCapability, IDropTargetHelper, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellFolder, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
    IShellItem, IShellItemArray, ILFindLastID, ILFree, SHBindToObject, SHBindToParent,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHMultiFileProperties,
    SHOP_FILEPATH, SHObjectProperties, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, HMENU, InsertMenuW, MF_BYPOSITION, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};
use windows::core::{HRESULT, Interface, PCSTR, PCWSTR, PSTR, Ref, Result, implement};

use crate::jobs::{JobCtl, JobEvent, JobId};

use crate::hub::Route;
use crate::services::{Msg, Select};

const CMIC_MASK_UNICODE: u32 = 0x4000;
const CMIC_MASK_SHIFT_DOWN: u32 = 0x1000_0000;
const CMIC_MASK_CONTROL_DOWN: u32 = 0x4000_0000;
const ERROR_CANCELLED_HR: i32 = 0x800704C7_u32 as i32;

// ---------------------------------------------------------------- PIDL 工具

/// 擁有所有權的絕對 PIDL
pub(crate) struct Pidl(pub(crate) *mut ITEMIDLIST);

impl Pidl {
    pub(crate) fn parse(p: &str) -> Result<Self> {
        guard::io("解析 Shell 路徑");
        let w = wide_z(p);
        let mut pidl = std::ptr::null_mut();
        unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None)? };
        Ok(Self(pidl))
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

// SAFETY: PIDL 是 CoTaskMemAlloc 配置的一般記憶體，不屬於任何 COM 套間，在哪條執行緒使用、釋放都可以
unsafe impl Send for Pidl {}

/// 冒煙測試：把所有路徑當成網路路徑，一律在背景解析（測試環境沒有網路磁碟）
pub static TEST_PARSE_IN_BACKGROUND: AtomicBool = AtomicBool::new(false);

/// 解析成 PIDL 要不要放到背景：SHParseDisplayName 會讀項目的屬性，網路磁碟、UNC、隨身碟、光碟可能停很久；
/// 本機固定磁碟很快，照樣在 UI 執行緒解析（拖曳、放置目標不必等一個來回）
pub fn parse_in_background(p: &str) -> bool {
    // 壓縮檔裡的路徑：Shell 解析時要打開壓縮檔
    TEST_PARSE_IN_BACKGROUND.load(Ordering::Relaxed) || !crate::services::is_fixed_drive(p) || zing_core::archive::is_inside(p)
}

/// 在背景解析 PIDL，全部成功才回傳。每次一條執行緒：某個網路位置卡住時不影響其他的
pub fn parse_pidls(paths: Vec<String>, done: impl FnOnce(Vec<String>, Option<Vec<Pidl>>) + Send + 'static) {
    let _ = std::thread::Builder::new().name("zing-pidl".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let pidls = paths.iter().map(|p| Pidl::parse(p).ok()).collect();
        done(paths, pidls);
        unsafe { CoUninitialize() };
    });
}

/// 在 UI 執行緒解析本機固定磁碟的路徑（`parse_in_background` 為 false 的）
pub fn parse_local(paths: &[String]) -> Option<Vec<Pidl>> {
    let _allow = guard::allow_io("本機固定磁碟的路徑，解析很快（其他的在背景解析）");
    paths.iter().map(|p| Pidl::parse(p).ok()).collect()
}

fn shell_item(p: &str) -> Result<IShellItem> {
    guard::io("建立 Shell 項目");
    let w = wide_z(p);
    unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }
}

fn item_array(paths: &[String]) -> Result<IShellItemArray> {
    let pidls = paths.iter().map(|p| Pidl::parse(p)).collect::<Result<Vec<_>>>()?;
    let raw: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&raw) }
}

pub fn data_object(paths: &[String]) -> Result<IDataObject> {
    unsafe { item_array(paths)?.BindToHandler(None, &BHID_DataObject) }
}

fn data_object_of(pidls: &[Pidl]) -> Result<IDataObject> {
    let raw: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&raw)?.BindToHandler(None, &BHID_DataObject) }
}

// ---------------------------------------------------------------- 檔案作業

/// 作業從哪裡來：完成時一般作業與重做記進復原的堆疊（undo.rs），復原的作業不記
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Normal,
    Undo,
    Redo,
}

#[derive(Clone, Debug)]
pub enum FileOp {
    Transfer { sources: Vec<String>, dest: String, mov: bool },
    /// 從資源回收筒還原（復原刪除）：（資源回收筒裡的項目的解析名稱, 原本的資料夾, 原本的名稱）
    Restore { items: Vec<(String, String, String)> },
    Delete { paths: Vec<String>, permanent: bool },
    Rename { path: String, new_name: String },
    NewFolder { dir: String },
    /// 新增空白的文字文件，建立後進入重新命名
    NewFile { dir: String },
    /// 以 `data` 為內容新增檔案（名稱是 `stem`，重複時加上編號），建立後進入重新命名（貼上圖片或文字，pastedata.rs）
    NewFileWith { dir: String, stem: String, ext: String, data: Arc<Vec<u8>> },
    /// 同一個資料夾內批次改名：(舊名稱, 新名稱)
    BatchRename { dir: String, pairs: Vec<(String, String)> },
    /// 資料夾同步（compare.rs）：先把 `removes` 送進資源回收筒（被覆蓋的舊檔、鏡像時多出的項目），
    /// 再把每個（來源, 目的資料夾）複製過去；覆蓋不詢問
    Sync { copies: Vec<(String, String)>, removes: Vec<String> },
    /// 設為資料夾背景（backdrop.rs）：先把舊的背景（`removes`）送進資源回收筒，再把圖片複製成 `dir` 裡的
    /// `.background.<副檔名>` 並設為隱藏
    SetBackground { image: String, dir: String, removes: Vec<String> },
}

impl FileOp {
    /// 可能耗時、要顯示在作業佇列的作業
    /// 作業會移走（改名、移動、刪除）的項目。底下有開啟中的監看時 Windows 拒絕移走資料夾，
    /// 所以作業開始時暫停每個視窗在它們之下的監看（`Route::pause_all`），結束時恢復（`Route::resume_all`）
    pub fn vacated(&self) -> Vec<String> {
        match self {
            FileOp::Rename { path, .. } => vec![path.clone()],
            FileOp::Delete { paths, .. } => paths.clone(),
            FileOp::Transfer { sources, mov: true, .. } => sources.clone(),
            FileOp::Sync { removes, .. } | FileOp::SetBackground { removes, .. } => removes.clone(),
            FileOp::BatchRename { dir, pairs } => pairs.iter().filter(|(o, n)| o != n).map(|(o, _)| path::join(dir, o)).collect(),
            FileOp::Transfer { .. } | FileOp::Restore { .. } | FileOp::NewFolder { .. } | FileOp::NewFile { .. } | FileOp::NewFileWith { .. } => {
                Vec::new()
            }
        }
    }

    /// 整個交給 Shell 改名或移動（送進資源回收筒是同磁碟的移動）的項目：其中的資料夾裡有檔案開著（即使允許共用）時
    /// Windows 拒絕，Shell 會當成權限不足而跳出 UAC，所以開始前檢查（`inuse::dirs_in_use`）
    fn shell_moves(&self) -> Vec<String> {
        match self {
            FileOp::Delete { paths, permanent: false } => paths.clone(),
            FileOp::Sync { removes, .. } | FileOp::SetBackground { removes, .. } => removes.clone(),
            FileOp::BatchRename { .. } => self.vacated(),
            _ => Vec::new(),
        }
    }

    /// 作業會刪除（送進資源回收筒、永久刪除、跨磁碟移動時複製後刪除來源）的項目：開始前檢查是否被其他程式佔用（inuse.rs）
    fn deletes(&self) -> Vec<String> {
        match self {
            FileOp::Delete { paths, .. } => paths.clone(),
            FileOp::Sync { removes, .. } | FileOp::SetBackground { removes, .. } => removes.clone(),
            FileOp::Transfer { sources, dest, mov: true } => sources.iter().filter(|s| !same_volume(s, dest)).cloned().collect(),
            _ => Vec::new(),
        }
    }

    pub fn is_long(&self) -> bool {
        // 設為資料夾背景很快，但要經作業佇列的進度回呼記下結果才能復原
        matches!(
            self,
            FileOp::Transfer { .. }
                | FileOp::Delete { .. }
                | FileOp::BatchRename { .. }
                | FileOp::Restore { .. }
                | FileOp::Sync { .. }
                | FileOp::SetBackground { .. }
        )
    }
}

type Queued = (FileOp, Origin, Option<(JobId, Arc<JobCtl>)>);

pub struct FileOps {
    /// 複製、移動、刪除：依序執行
    queue: Sender<Queued>,
    /// 重新命名、新增資料夾：不排在大量複製後面
    quick: Sender<Queued>,
}

/// 工作編號：整個程序唯一（作業佇列介面在每個視窗都顯示全部的作業）
static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl FileOps {
    /// 每個視窗各一組作業執行緒；視窗關閉後排隊中的作業照樣做完（`Route` 把結果送給其他視窗）
    pub fn new(n: Route, use_index: bool) -> Self {
        Self { queue: spawn_worker("zing-fileops", n.clone(), use_index), quick: spawn_worker("zing-fileops-quick", n, use_index) }
    }

    /// 送出作業。耗時的作業回傳工作編號與控制旗標，交給作業佇列介面顯示
    pub fn submit(&mut self, op: FileOp, origin: Origin) -> Option<(JobId, Arc<JobCtl>)> {
        if !op.is_long() {
            let _ = self.quick.send((op, origin, None));
            return None;
        }
        let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
        let ctl = Arc::new(JobCtl::default());
        let _ = self.queue.send((op, origin, Some((id, ctl.clone()))));
        Some((id, ctl))
    }
}

fn spawn_worker(name: &str, n: Route, use_index: bool) -> Sender<Queued> {
    let (tx, rx) = channel::<Queued>();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            }
            for (op, origin, job) in rx {
                if let Some((id, ctl)) = &job
                    && ctl.cancel.load(Ordering::Relaxed)
                {
                    // 排隊中就取消了
                    n.job(*id, JobEvent::Finished { error: None, cancelled: true });
                    // 還沒開始就沒有暫停監看
                    n.done(Msg::FileOpDone { dirs: Vec::new(), error: None, select: None, renamed: None, relocated: Vec::new(), origin, undo: None, job: Some(*id) });
                    continue;
                }
                // 進度回呼記下的（原本的路徑, 新的項目），完成後用來產生復原（undo.rs）
                let log: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
                let original = op.clone();
                let (dirs, select) = affected(&op);
                let vacated = op.vacated();
                let rename = match &op {
                    FileOp::Rename { path: p, new_name } => path::parent(p).map(|d| (p.clone(), path::join(&d, new_name))),
                    _ => None,
                };
                let sink: Option<IFileOperationProgressSink> =
                    job.as_ref().map(|(id, ctl)| Progress::new(*id, ctl.clone(), n.clone(), log.clone()).into());
                if let Some((id, ctl)) = &job {
                    n.job(*id, JobEvent::Running);
                    // 複製（及跨磁碟區的移動）另外計算總大小，介面才能換算速度；同一磁碟區的移動只是改名
                    if let FileOp::Transfer { sources, dest, mov } = &op {
                        let sources: Vec<String> = sources.iter().filter(|s| !*mov || !same_volume(s, dest)).cloned().collect();
                        if !sources.is_empty() {
                            spawn_total(*id, ctl.clone(), sources, n.clone(), use_index);
                        }
                    }
                }
                // 要刪除的檔案被其他程式佔用：不交給 Shell（它會當成權限不足而跳出 UAC），直接說明是哪個程式
                let never = AtomicBool::new(false);
                let cancel_flag = job.as_ref().map_or(&never, |(_, ctl)| &ctl.cancel);
                let locked = crate::inuse::locked(&op.deletes(), cancel_flag);
                let dir_msg = if locked.is_empty() { crate::inuse::dirs_in_use(&op.shell_moves(), cancel_flag) } else { None };
                let result = if !locked.is_empty() {
                    let msg = crate::inuse::refusal(&locked, &crate::inuse::holders(&locked));
                    Err(windows::core::Error::new(windows::Win32::Foundation::ERROR_SHARING_VIOLATION.to_hresult(), msg))
                } else if let Some(msg) = dir_msg {
                    Err(dir_locked(msg))
                } else {
                    // 每個視窗（包括送出的視窗）暫停要移走的資料夾之下的監看
                    n.pause_all(&vacated);
                    let result = perform(n.hwnd(), op, sink.as_ref(), &log);
                    // 改名成功時每個視窗先換掉分頁的路徑再恢復監看（取消、失敗都是 Err），
                    // 不經送出的視窗轉送（它忙碌時，其他視窗的樹狀列監看會先以為資料夾不見了，把分頁移到上層）
                    n.resume_all(&vacated, rename.clone().filter(|_| result.is_ok()));
                    result
                };
                let renamed = rename.filter(|_| result.is_ok());
                // 使用者取消時 Shell 回傳的錯誤碼不一定（ERROR_CANCELLED、E_ABORT、COPYENGINE_E_USER_CANCELLED）
                let user_cancelled = job.as_ref().is_some_and(|(_, ctl)| ctl.cancel.load(Ordering::Relaxed));
                let cancelled = matches!(&result, Err(e) if user_cancelled || is_cancel_code(e.code()));
                let undo = match &result {
                    Ok(created) => crate::undo::undo_of(&original, created.as_deref(), &log.lock().unwrap()),
                    Err(_) => None,
                };
                let relocated = relocated(&original, result.is_ok(), &log.lock().unwrap());
                let (error, select) = match result {
                    Ok(Some(name)) => (None, select.map(|s| Select { names: vec![name], ..s })),
                    // 複製、移動：實際建立的項目（同名時 Shell 會改名、使用者可能略過）
                    Ok(None) if matches!(original, FileOp::Transfer { .. }) => {
                        (None, select.map(|s| Select { names: created_in(&s.dir, &log.lock().unwrap()), ..s }).filter(|s| !s.names.is_empty()))
                    }
                    Ok(None) => (None, select),
                    Err(_) if cancelled => (None, None),
                    Err(e) => (Some(e.message()), None),
                };
                if let Some((id, _)) = &job {
                    n.job(*id, JobEvent::Finished { error: error.clone(), cancelled });
                }
                // 作業佇列介面會顯示錯誤，狀態列不再重複
                let error = if job.is_some() { None } else { error };
                n.done(Msg::FileOpDone { dirs, error, select, renamed, relocated, origin, undo: undo.map(Box::new), job: job.map(|(id, _)| id) });
            }
        })
        .expect("無法建立檔案作業執行緒");
    tx
}

/// 兩個路徑在同一個磁碟區（磁碟代號或 `\\伺服器\共用`）
fn same_volume(a: &str, b: &str) -> bool {
    fn volume(p: &str) -> String {
        if let Some(rest) = p.strip_prefix(r"\\") {
            let mut parts = rest.splitn(3, '\\');
            let (server, share) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            return format!(r"\\{server}\{share}").to_lowercase();
        }
        p.chars().take(2).collect::<String>().to_lowercase()
    }
    volume(a) == volume(b)
}

/// 計算複製來源的總大小，完成後送出 `JobEvent::Total`（取消時不送）。資料夾優先問索引服務，否則逐資料夾加總
fn spawn_total(id: JobId, ctl: Arc<JobCtl>, sources: Vec<String>, n: Route, use_index: bool) {
    let _ = std::thread::Builder::new().name("zing-job-total".into()).spawn(move || {
        zing_core::guard::io("計算複製來源的大小");
        let mut bytes = 0u64;
        for s in &sources {
            bytes += match std::fs::symlink_metadata(s) {
                Ok(m) if m.is_dir() => {
                    let indexed = if use_index { crate::index::folder_bytes(s) } else { None };
                    match indexed {
                        Some(b) => b,
                        None => match zing_core::dirsize::dir_size(s, &ctl.cancel, Duration::from_secs(3600), |_| {}) {
                            Some(d) => d.bytes,
                            None => return,
                        },
                    }
                }
                Ok(m) => m.len(),
                Err(_) => 0,
            };
            if ctl.cancel.load(Ordering::Relaxed) {
                return;
            }
        }
        n.job(id, JobEvent::Total { bytes });
    });
}

// ---------------------------------------------------------------- 進度、暫停、取消

fn is_cancel_code(hr: HRESULT) -> bool {
    const E_ABORT: i32 = 0x80004004_u32 as i32;
    const COPYENGINE_E_USER_CANCELLED: i32 = 0x80270000_u32 as i32;
    matches!(hr.0, ERROR_CANCELLED_HR | E_ABORT | COPYENGINE_E_USER_CANCELLED)
}

/// 進度回呼：Shell 在執行作業的執行緒上同步呼叫。暫停時在回呼中等待，取消時回傳錯誤讓 Shell 中止作業
#[implement(IFileOperationProgressSink)]
struct Progress {
    id: JobId,
    ctl: Arc<JobCtl>,
    n: Route,
    state: RefCell<ProgressState>,
    /// 完成的項目：（原本的路徑, 新的完整路徑；刪除到資源回收筒時是回收筒裡的項目的解析名稱）
    log: Arc<Mutex<Vec<(String, String)>>>,
}

struct ProgressState {
    last_sent: Instant,
    fraction: f32,
    current: String,
    done: u32,
}

/// 進度訊息的最短間隔
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// 冒煙測試：每次進度回呼延遲幾毫秒，讓複製慢到可以在中途取消
#[cfg(feature = "smoke")]
pub static TEST_PROGRESS_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Progress {
    fn new(id: JobId, ctl: Arc<JobCtl>, n: Route, log: Arc<Mutex<Vec<(String, String)>>>) -> Self {
        let state = ProgressState { last_sent: Instant::now() - PROGRESS_INTERVAL, fraction: 0.0, current: String::new(), done: 0 };
        Self { id, ctl, n, state: RefCell::new(state), log }
    }

    /// 記下完成的項目（成功且有新的項目時）
    fn record(&self, item: Ref<IShellItem>, hr: HRESULT, new: Ref<IShellItem>, sigdn: SIGDN) {
        if hr.is_err() {
            return;
        }
        // 壓縮檔裡的項目沒有檔案系統路徑，用解析名稱（`D:\a.zip\x.txt`）
        let source = |i: &IShellItem| item_name(i, SIGDN_FILESYSPATH).or_else(|| item_name(i, SIGDN_DESKTOPABSOLUTEPARSING));
        let (Some(old), Some(new)) = (item.as_ref().and_then(source), new.as_ref().and_then(|i| item_name(i, sigdn))) else {
            return;
        };
        self.log.lock().unwrap().push((old, new));
    }

    fn send(&self, event: JobEvent) {
        self.n.job(self.id, event);
    }

    /// 暫停就等到繼續或取消；取消回傳 ERROR_CANCELLED
    fn gate(&self) -> Result<()> {
        if self.ctl.pause.load(Ordering::Relaxed) && !self.ctl.cancel.load(Ordering::Relaxed) {
            self.send(JobEvent::Paused);
            while self.ctl.pause.load(Ordering::Relaxed) && !self.ctl.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(30));
            }
            self.send(JobEvent::Running);
        }
        if self.ctl.cancel.load(Ordering::Relaxed) {
            return Err(HRESULT(ERROR_CANCELLED_HR).into());
        }
        Ok(())
    }

    fn report(&self, force: bool) {
        let mut st = self.state.borrow_mut();
        if !force && st.last_sent.elapsed() < PROGRESS_INTERVAL {
            return;
        }
        st.last_sent = Instant::now();
        self.send(JobEvent::Progress { fraction: st.fraction, current: st.current.clone(), done: st.done });
    }

    fn begin_item(&self, item: Ref<IShellItem>) -> Result<()> {
        if let Some(name) = item.as_ref().and_then(display_name) {
            self.state.borrow_mut().current = name;
        }
        self.report(false);
        self.gate()
    }

    fn end_item(&self) -> Result<()> {
        self.state.borrow_mut().done += 1;
        self.report(false);
        Ok(())
    }
}

fn display_name(item: &IShellItem) -> Option<String> {
    item_name(item, SIGDN_NORMALDISPLAY)
}

fn item_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(sigdn).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

impl IFileOperationProgressSink_Impl for Progress_Impl {
    fn StartOperations(&self) -> Result<()> {
        self.gate()
    }
    fn FinishOperations(&self, _hr: HRESULT) -> Result<()> {
        self.state.borrow_mut().fraction = 1.0;
        self.report(true);
        Ok(())
    }
    fn PreRenameItem(&self, _f: u32, _item: Ref<IShellItem>, _name: &PCWSTR) -> Result<()> {
        self.gate()
    }
    fn PostRenameItem(&self, _f: u32, _item: Ref<IShellItem>, _name: &PCWSTR, _hr: HRESULT, _new: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _f: u32, item: Ref<IShellItem>, _dest: Ref<IShellItem>, _name: &PCWSTR) -> Result<()> {
        self.begin_item(item)
    }
    fn PostMoveItem(&self, _f: u32, item: Ref<IShellItem>, _dest: Ref<IShellItem>, _name: &PCWSTR, hr: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.record(item, hr, new, SIGDN_FILESYSPATH);
        self.end_item()
    }
    fn PreCopyItem(&self, _f: u32, item: Ref<IShellItem>, _dest: Ref<IShellItem>, _name: &PCWSTR) -> Result<()> {
        self.begin_item(item)
    }
    fn PostCopyItem(&self, _f: u32, item: Ref<IShellItem>, _dest: Ref<IShellItem>, _name: &PCWSTR, hr: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.record(item, hr, new, SIGDN_FILESYSPATH);
        self.end_item()
    }
    fn PreDeleteItem(&self, _f: u32, item: Ref<IShellItem>) -> Result<()> {
        self.begin_item(item)
    }
    fn PostDeleteItem(&self, _f: u32, item: Ref<IShellItem>, hr: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        // 移到資源回收筒時 `new` 是回收筒裡的項目（永久刪除時沒有）：記下解析名稱，復原時從這裡移回去
        self.record(item, hr, new, SIGDN_DESKTOPABSOLUTEPARSING);
        self.end_item()
    }
    fn PreNewItem(&self, _f: u32, _dest: Ref<IShellItem>, _name: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _f: u32, _dest: Ref<IShellItem>, _name: &PCWSTR, _tpl: &PCWSTR, _attrs: u32, _hr: HRESULT, _new: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, total: u32, so_far: u32) -> Result<()> {
        #[cfg(feature = "smoke")]
        std::thread::sleep(Duration::from_millis(TEST_PROGRESS_DELAY_MS.load(Ordering::Relaxed)));
        if total > 0 {
            self.state.borrow_mut().fraction = (so_far as f32 / total as f32).clamp(0.0, 1.0);
        }
        self.report(false);
        self.gate()
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

fn affected(op: &FileOp) -> (Vec<String>, Option<Select>) {
    let parent = |p: &String| path::parent(p).unwrap_or_default();
    match op {
        FileOp::Transfer { sources, dest, mov } => {
            let mut dirs = vec![dest.clone()];
            if *mov {
                dirs.extend(sources.iter().map(parent));
            }
            (dirs, Some(Select { dir: dest.clone(), names: Vec::new(), rename: false }))
        }
        FileOp::Delete { paths, .. } => (paths.iter().map(parent).collect(), None),
        FileOp::Restore { items } => (items.iter().map(|(_, dir, _)| dir.clone()).collect(), None),
        FileOp::Rename { path, new_name } => {
            let dir = parent(path);
            (vec![dir.clone()], Some(Select { dir, names: vec![new_name.clone()], rename: false }))
        }
        FileOp::NewFolder { dir } | FileOp::NewFile { dir } | FileOp::NewFileWith { dir, .. } => {
            (vec![dir.clone()], Some(Select { dir: dir.clone(), names: Vec::new(), rename: true }))
        }
        FileOp::BatchRename { dir, .. } => (vec![dir.clone()], None),
        FileOp::Sync { copies, removes } => {
            let mut dirs: Vec<String> = copies.iter().map(|(_, dest)| dest.clone()).chain(removes.iter().map(parent)).collect();
            dirs.sort_by_key(|d| d.to_lowercase());
            dirs.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            (dirs, None)
        }
        FileOp::SetBackground { dir, .. } => (vec![dir.clone()], None),
    }
}

/// 進度記錄中直接建立在 `dir` 的項目的名稱
fn created_in(dir: &str, log: &[(String, String)]) -> Vec<String> {
    log.iter().filter(|(_, new)| path::parent(new).is_some_and(|p| p.eq_ignore_ascii_case(dir))).map(|(_, new)| path::file_name(new).to_string()).collect()
}

/// 作業讓哪些項目換了路徑：（舊的, 新的完整路徑）。移動以進度記錄為準（中途取消時已移走的也算）
fn relocated(op: &FileOp, ok: bool, log: &[(String, String)]) -> Vec<(String, String)> {
    match op {
        FileOp::Rename { path: p, new_name } if ok => path::parent(p).map(|d| (p.clone(), path::join(&d, new_name))).into_iter().collect(),
        FileOp::BatchRename { dir, pairs } if ok => pairs.iter().map(|(o, n)| (path::join(dir, o), path::join(dir, n))).collect(),
        FileOp::Transfer { sources, mov: true, .. } => {
            let sources: std::collections::HashSet<String> = sources.iter().map(|s| s.to_lowercase()).collect();
            log.iter().filter(|(old, _)| sources.contains(&old.to_lowercase())).cloned().collect()
        }
        _ => Vec::new(),
    }
}

/// 一次 IFileOperation 改多個名稱：(完整路徑, 新名稱)
fn rename_pass(hwnd: isize, items: &[(String, String)], sink: Option<&IFileOperationProgressSink>) -> Result<()> {
    unsafe {
        let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        fo.SetOwnerWindow(HWND(hwnd as _))?;
        let silent = if sink.is_some() { FOF_SILENT } else { Default::default() };
        fo.SetOperationFlags(FOF_ALLOWUNDO | silent)?;
        if let Some(s) = sink {
            fo.Advise(s)?;
        }
        for (p, n) in items {
            let name = wide_z(n);
            fo.RenameItem(&shell_item(p)?, PCWSTR(name.as_ptr()), None::<&IFileOperationProgressSink>)?;
        }
        fo.PerformOperations()?;
        if fo.GetAnyOperationsAborted()?.as_bool() {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(ERROR_CANCELLED_HR)));
        }
        Ok(())
    }
}

/// 批次改名；新名稱與其他項目的舊名稱重疊時先改成暫時名稱，再改成新名稱
fn batch_rename(hwnd: isize, dir: &str, pairs: &[(String, String)], sink: Option<&IFileOperationProgressSink>) -> Result<()> {
    let pairs: Vec<&(String, String)> = pairs.iter().filter(|(o, n)| o != n).collect();
    let owned: Vec<(String, String)> = pairs.iter().map(|p| (*p).clone()).collect();
    if !zing_core::batchrename::needs_two_phase(&owned) {
        let items: Vec<(String, String)> = pairs.iter().map(|(o, n)| (path::join(dir, o), n.clone())).collect();
        return rename_pass(hwnd, &items, sink);
    }
    let tag = format!("{:x}{:x}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
    let temps: Vec<String> = (0..pairs.len()).map(|k| format!("~zing-{tag}-{k}.tmp")).collect();
    let first: Vec<(String, String)> = pairs.iter().zip(&temps).map(|((o, _), t)| (path::join(dir, o), t.clone())).collect();
    rename_pass(hwnd, &first, sink)?;
    let second: Vec<(String, String)> = pairs.iter().zip(&temps).map(|((_, n), t)| (path::join(dir, t), n.clone())).collect();
    rename_pass(hwnd, &second, sink)
}

/// 執行一個作業。新資料夾回傳實際建立的名稱。`sink` 為進度回呼（作業佇列的工作才有）
/// 資料夾裡有檔案被佔用而不能改名、移動
fn dir_locked(msg: String) -> windows::core::Error {
    windows::core::Error::new(windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult(), msg)
}

/// 同磁碟移動的資料夾先自己移（inuse.rs 的 `move_dir`，Shell 會把被佔用當成沒有權限而跳出 UAC）：回傳還要交給 Shell 的來源。
/// 有一個被佔用就把已移動的移回去、整個作業不做；移動成功的記進 `log`（復原用，與進度回呼記的相同）
fn move_dirs_first(sources: Vec<&String>, dest: &str, log: &Mutex<Vec<(String, String)>>) -> Result<Vec<String>> {
    let mut moved: Vec<(String, String)> = Vec::new();
    let mut rest = Vec::new();
    for s in sources {
        if !same_volume(s, dest) || !crate::inuse::is_plain_dir(s) {
            rest.push(s.clone());
            continue;
        }
        let to = path::join(dest, path::file_name(s));
        match crate::inuse::move_dir(s, &to) {
            crate::inuse::DirMove::Done => moved.push((s.clone(), to)),
            crate::inuse::DirMove::Shell => rest.push(s.clone()),
            crate::inuse::DirMove::Locked(msg) => {
                for (from, to) in moved.iter().rev() {
                    let _ = crate::inuse::move_dir(to, from);
                }
                return Err(dir_locked(msg));
            }
        }
    }
    log.lock().unwrap().extend(moved);
    Ok(rest)
}

fn perform(hwnd: isize, op: FileOp, sink: Option<&IFileOperationProgressSink>, log: &Mutex<Vec<(String, String)>>) -> Result<Option<String>> {
    if let FileOp::Rename { path: p, new_name } = &op
        && crate::inuse::is_plain_dir(p)
        && let Some(dir) = path::parent(p)
    {
        match crate::inuse::move_dir(p, &path::join(&dir, new_name)) {
            crate::inuse::DirMove::Done => return Ok(None),
            crate::inuse::DirMove::Locked(msg) => return Err(dir_locked(msg)),
            crate::inuse::DirMove::Shell => {}
        }
    }
    if let FileOp::BatchRename { dir, pairs } = &op {
        return batch_rename(hwnd, dir, pairs, sink).map(|()| None);
    }
    if let FileOp::NewFileWith { dir, stem, ext, data } = &op {
        return new_file_with(dir, stem, ext, data).map(Some);
    }
    unsafe {
        let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        fo.SetOwnerWindow(HWND(hwnd as _))?;
        // 有自己的進度介面時，不顯示 Shell 的進度視窗（衝突、確認對話框仍由 Shell 顯示）
        let silent = if sink.is_some() { FOF_SILENT } else { Default::default() };
        if let Some(s) = sink {
            fo.Advise(s)?;
        }
        let none_sink = None::<&IFileOperationProgressSink>;
        let mut created = None;
        // 設為資料夾背景：複製好之後設為隱藏
        let mut hide = None;
        match op {
            FileOp::Transfer { sources, dest: dest_path, mov } => {
                let same_dir = |s: &String| path::parent(s).is_some_and(|p| p.eq_ignore_ascii_case(&dest_path));
                // 移到原本的資料夾等於沒動作，直接略過
                let sources: Vec<&String> = sources.iter().filter(|s| !(mov && same_dir(s))).collect();
                let sources: Vec<String> = if mov { move_dirs_first(sources, &dest_path, log)? } else { sources.into_iter().cloned().collect() };
                if sources.is_empty() {
                    return Ok(None);
                }
                // 複製到同一個資料夾時自動改名（「名稱 - 複製」），與檔案總管相同
                let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR | silent;
                if !mov && sources.iter().any(&same_dir) {
                    flags |= FOF_RENAMEONCOLLISION;
                }
                fo.SetOperationFlags(flags)?;
                let dest = shell_item(&dest_path)?;
                for s in &sources {
                    let item = shell_item(s)?;
                    if mov {
                        fo.MoveItem(&item, &dest, PCWSTR::null(), none_sink)?;
                    } else {
                        fo.CopyItem(&item, &dest, PCWSTR::null(), none_sink)?;
                    }
                }
            }
            FileOp::Restore { items } => {
                fo.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR | silent)?;
                for (recycled, dir, name) in &items {
                    // 資源回收筒裡的項目以解析名稱找回（不是檔案系統路徑：移出命名空間時 Shell 才會清掉回收筒的記錄）
                    let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide_z(recycled).as_ptr()), None)?;
                    let name = wide_z(name);
                    fo.MoveItem(&item, &shell_item(dir)?, PCWSTR(name.as_ptr()), none_sink)?;
                }
            }
            FileOp::Delete { paths, permanent } => {
                fo.SetOperationFlags(silent | if permanent {
                    FOF_WANTNUKEWARNING
                } else {
                    FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_NOCONFIRMATION
                })?;
                for p in &paths {
                    fo.DeleteItem(&shell_item(p)?, none_sink)?;
                }
            }
            FileOp::Rename { path, new_name } => {
                fo.SetOperationFlags(FOF_ALLOWUNDO)?;
                let name = wide_z(&new_name);
                fo.RenameItem(&shell_item(&path)?, PCWSTR(name.as_ptr()), none_sink)?;
            }
            FileOp::NewFolder { dir } => {
                fo.SetOperationFlags(FOF_ALLOWUNDO)?;
                let name = unique_name(&dir, tr!("新增資料夾"));
                let name_w = wide_z(&name);
                fo.NewItem(&shell_item(&dir)?, FILE_ATTRIBUTE_DIRECTORY.0, PCWSTR(name_w.as_ptr()), PCWSTR::null(), none_sink)?;
                created = Some(name);
            }
            FileOp::NewFile { dir } => {
                fo.SetOperationFlags(FOF_ALLOWUNDO)?;
                let stem = unique_stem(&dir, tr!("新增文字文件"), ".txt");
                let name = format!("{stem}.txt");
                let name_w = wide_z(&name);
                fo.NewItem(&shell_item(&dir)?, windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0, PCWSTR(name_w.as_ptr()), PCWSTR::null(), none_sink)?;
                created = Some(name);
            }
            FileOp::Sync { copies, removes } => {
                // 被覆蓋的舊檔先送進資源回收筒（復原時找得回來），所以複製時不會有衝突
                fo.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR | FOF_NOCONFIRMATION | FOFX_RECYCLEONDELETE | silent)?;
                for p in &removes {
                    fo.DeleteItem(&shell_item(p)?, none_sink)?;
                }
                for (src, dest) in &copies {
                    fo.CopyItem(&shell_item(src)?, &shell_item(dest)?, PCWSTR::null(), none_sink)?;
                }
            }
            FileOp::SetBackground { image, dir, removes } => {
                fo.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOFX_RECYCLEONDELETE | silent)?;
                for p in &removes {
                    fo.DeleteItem(&shell_item(p)?, none_sink)?;
                }
                let name = crate::backdrop::background_name(&image);
                fo.CopyItem(&shell_item(&image)?, &shell_item(&dir)?, PCWSTR(wide_z(&name).as_ptr()), none_sink)?;
                hide = Some(path::join(&dir, &name));
            }
            FileOp::BatchRename { .. } | FileOp::NewFileWith { .. } => unreachable!("在函式開頭處理"),
        }
        fo.PerformOperations()?;
        if fo.GetAnyOperationsAborted()?.as_bool() {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(ERROR_CANCELLED_HR)));
        }
        if let Some(p) = hide {
            crate::backdrop::hide(&p);
        }
        Ok(created)
    }
}

/// 把一個項目複製到 `dest`（壓縮檔裡的也可以）。在 STA 執行緒呼叫；久的時候 Shell 顯示進度，可以取消
pub fn copy_out(hwnd: isize, source: &str, dest: &str) -> Result<()> {
    let op = FileOp::Transfer { sources: vec![source.to_string()], dest: dest.to_string(), mov: false };
    perform(hwnd, op, None, &Mutex::new(Vec::new())).map(|_| ())
}

/// 建立新檔案並寫入 `data`（不覆蓋：名稱已存在就加上編號）；回傳實際的名稱
fn new_file_with(dir: &str, stem: &str, ext: &str, data: &[u8]) -> Result<String> {
    use std::io::Write;
    let name = format!("{}{ext}", unique_stem(dir, stem, ext));
    let io_err = |e: std::io::Error| windows::core::Error::from_hresult(HRESULT::from_win32(e.raw_os_error().unwrap_or(1) as u32));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path::join(dir, &name)).map_err(io_err)?;
    f.write_all(data).map_err(io_err)?;
    Ok(name)
}

/// 「新增文字文件.txt」已存在時改用「新增文字文件 (2).txt」…：回傳不含副檔名的部分
fn unique_stem(dir: &str, base: &str, ext: &str) -> String {
    let exists = |n: &str| unsafe { GetFileAttributesW(PCWSTR(wide_z(&path::join(dir, &format!("{n}{ext}"))).as_ptr())) != INVALID_FILE_ATTRIBUTES };
    if !exists(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} ({i})")).find(|n| !exists(n)).unwrap()
}

fn unique_name(dir: &str, base: &str) -> String {
    let exists = |n: &str| unsafe { GetFileAttributesW(PCWSTR(wide_z(&path::join(dir, n)).as_ptr())) != INVALID_FILE_ATTRIBUTES };
    if !exists(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} ({i})")).find(|n| !exists(n)).unwrap()
}

// ---------------------------------------------------------------- 剪貼簿

fn preferred_drop_effect_format() -> u16 {
    unsafe { RegisterClipboardFormatW(windows::core::w!("Preferred DropEffect")) as u16 }
}

fn performed_drop_effect_format() -> u16 {
    unsafe { RegisterClipboardFormatW(windows::core::w!("Performed DropEffect")) as u16 }
}

fn logical_performed_drop_effect_format() -> u16 {
    unsafe { RegisterClipboardFormatW(windows::core::w!("Logical Performed DropEffect")) as u16 }
}

/// 在資料物件上設定一個 DWORD 格式（拖放效果的回報）
fn set_dword(obj: &IDataObject, cf: u16, value: u32) {
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, 4) else { return };
        let p = GlobalLock(mem) as *mut u32;
        if !p.is_null() {
            *p = value;
            let _ = GlobalUnlock(mem);
        }
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: mem },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        let _ = obj.SetData(&hglobal_format(cf), &medium, true);
    }
}

/// 一般檔案系統路徑（不含資源回收筒內部項目，那需要 Shell 的還原邏輯）
fn is_plain_file(p: &str) -> bool {
    let b = p.as_bytes();
    let absolute = (b.len() >= 3 && b[1] == b':' && b[2] == b'\\') || p.starts_with(r"\\");
    absolute && !p.to_ascii_lowercase().contains(r"\$recycle.bin\")
}

fn hglobal_format(cf: u16) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// 把檔案放上剪貼簿（與檔案總管互通）。`cut` 為剪下。回傳放上去的資料物件（判斷剪貼簿是否還是它，`is_current_clipboard`）
pub fn set_clipboard(paths: &[String], cut: bool) -> Result<IDataObject> {
    let obj = data_object(paths)?;
    unsafe {
        let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
        let mem = GlobalAlloc(GMEM_MOVEABLE, 4)?;
        let p = GlobalLock(mem) as *mut u32;
        if !p.is_null() {
            *p = effect.0;
            let _ = GlobalUnlock(mem);
        }
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: mem },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        obj.SetData(&hglobal_format(preferred_drop_effect_format()), &medium, true)?;
        OleSetClipboard(&obj)?;
        Ok(obj)
    }
}

/// 剪貼簿上的還是 `obj`（`set_clipboard` 的結果；在放上去的執行緒呼叫）。
/// windows-rs 的版本把 S_FALSE（不是）當成成功，所以自己宣告
pub fn is_current_clipboard(obj: &IDataObject) -> bool {
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn OleIsCurrentClipboard(obj: *mut std::ffi::c_void) -> windows::core::HRESULT;
    }
    unsafe { OleIsCurrentClipboard(windows::core::Interface::as_raw(obj)) == windows::Win32::Foundation::S_OK }
}

pub fn clear_clipboard() {
    unsafe {
        let _ = OleSetClipboard(None);
    }
}

/// 讀取剪貼簿上的檔案清單與是否為剪下
pub fn read_clipboard() -> Option<(Vec<String>, bool)> {
    guard::io("讀取剪貼簿");
    unsafe {
        let obj = OleGetClipboard().ok()?;
        let paths = hdrop_paths(&obj)?;
        let cut = obj
            .GetData(&hglobal_format(preferred_drop_effect_format()))
            .ok()
            .map(|mut m| {
                let effect = read_u32(m.u.hGlobal);
                ReleaseStgMedium(&mut m);
                effect & DROPEFFECT_MOVE.0 != 0
            })
            .unwrap_or(false);
        Some((paths, cut))
    }
}

unsafe fn read_u32(mem: HGLOBAL) -> u32 {
    unsafe {
        let p = GlobalLock(mem) as *const u32;
        if p.is_null() {
            return 0;
        }
        let v = *p;
        let _ = GlobalUnlock(mem);
        v
    }
}

fn hdrop_paths(obj: &IDataObject) -> Option<Vec<String>> {
    unsafe {
        let mut medium = obj.GetData(&hglobal_format(CF_HDROP.0)).ok()?;
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(String::from_utf16_lossy(&buf[..len]));
        }
        ReleaseStgMedium(&mut medium);
        Some(out)
    }
}

// ---------------------------------------------------------------- 右鍵選單

thread_local! {
    static ACTIVE_MENU: RefCell<(Option<IContextMenu2>, Option<IContextMenu3>)> = const { RefCell::new((None, None)) };
}

/// 右鍵選單開啟期間，把「傳送到」「開啟檔案」等子選單的繪製訊息轉給 Shell。
pub fn handle_menu_msg(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    ACTIVE_MENU.with(|m| {
        let m = m.borrow();
        if let Some(cm3) = &m.1 {
            let mut result = LRESULT(0);
            if unsafe { cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) }.is_ok() {
                return Some(result);
            }
        }
        if let Some(cm2) = &m.0
            && unsafe { cm2.HandleMenuMsg(msg, wparam, lparam) }.is_ok() {
                return Some(LRESULT(0));
            }
        None
    })
}

pub enum MenuResult {
    None,
    /// 使用者選了「重新命名」：由程式自己的就地編輯處理
    Rename,
    Invoked,
    /// 選了程式自己加入的項目（`extras` 中的 id）
    Extra(u32),
}

/// 程式自訂項目的 id 範圍，與 Shell 項目（1..0x7FFF）分開
pub const EXTRA_ID_BASE: u32 = 0x8000;

/// 建好、還沒顯示的 Shell 右鍵選單。`QueryContextMenu` 是右鍵選單最慢的一步（Windows 查詢「開啟」「開啟檔案」等動詞，
/// 文字檔約 200 ms；第一次還要載入擴充功能，可達數秒），所以 `ShellHost` 在游標停住時就先建好（`prepare_menu`），
/// 按下右鍵時只剩顯示（`show_menu`）。
pub struct PreparedMenu {
    cm: Option<IContextMenu>,
    menu: HMENU,
    _keep: Vec<Pidl>,
}

impl Drop for PreparedMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.menu);
        }
    }
}

/// 建立選單並讓 Shell 與擴充功能加入項目（不顯示）。`items` 為空時是 `folder` 的背景選單
pub fn prepare_menu(hwnd: HWND, items: &[String], folder: &str, extended: bool) -> Result<PreparedMenu> {
    unsafe {
        let mut keep = Vec::new();
        let cm: Option<IContextMenu> = if items.is_empty() {
            if folder.is_empty() {
                None
            } else {
                let pidl = Pidl::parse(folder)?;
                let sf: IShellFolder = SHBindToObject(None, pidl.0, None)?;
                Some(sf.CreateViewObject(hwnd)?)
            }
        } else {
            let pidls = items.iter().map(|p| Pidl::parse(p)).collect::<Result<Vec<_>>>()?;
            let parent: IShellFolder = SHBindToParent(pidls[0].0, None)?;
            let children: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| ILFindLastID(p.0) as *const _).collect();
            let cm = parent.GetUIObjectOf(hwnd, &children, None)?;
            keep = pidls;
            Some(cm)
        };
        let menu = CreatePopupMenu()?;
        let prepared = PreparedMenu { cm, menu, _keep: keep };
        if let Some(cm) = &prepared.cm {
            let flags = CMF_NORMAL | if items.is_empty() { 0 } else { CMF_CANRENAME } | if extended { CMF_EXTENDEDVERBS } else { 0 };
            cm.QueryContextMenu(menu, 0, 1, EXTRA_ID_BASE - 1, flags).ok()?;
        }
        Ok(prepared)
    }
}

/// 顯示建好的選單並執行選到的項目；`extras` 加在最上面
#[allow(clippy::too_many_arguments)]
pub fn show_menu(
    hwnd: HWND,
    prepared: PreparedMenu,
    has_items: bool,
    folder: &str,
    pt: POINT,
    extras: &[(u32, String)],
    extended: bool,
    ctrl: bool,
    before_show: &mut dyn FnMut() -> Option<HWND>,
    after_close: &dyn Fn(),
) -> Result<MenuResult> {
    unsafe {
        let menu = prepared.menu;
        let cm = &prepared.cm;
        if cm.is_none() && extras.is_empty() {
            return Ok(MenuResult::None);
        }
        for (k, (id, label)) in extras.iter().enumerate() {
            let w = wide_z(label);
            InsertMenuW(menu, k as u32, MF_BYPOSITION | MF_STRING, *id as usize, PCWSTR(w.as_ptr()))?;
        }
        if cm.is_some() && !extras.is_empty() {
            InsertMenuW(menu, extras.len() as u32, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null())?;
        }
        if let Some(cm) = cm {
            ACTIVE_MENU.with(|m| *m.borrow_mut() = (cm.cast().ok(), cm.cast().ok()));
        }
        let Some(owner) = before_show() else {
            ACTIVE_MENU.with(|m| *m.borrow_mut() = (None, None));
            return Ok(MenuResult::None);
        };
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, owner, None).0 as u32;
        ACTIVE_MENU.with(|m| *m.borrow_mut() = (None, None));
        after_close();

        let result = match cm {
            _ if cmd == 0 => MenuResult::None,
            _ if cmd >= EXTRA_ID_BASE => MenuResult::Extra(cmd),
            None => MenuResult::None,
            Some(cm) if has_items && verb(cm, cmd - 1).as_deref() == Some("rename") => MenuResult::Rename,
            Some(cm) => {
                let dir = wide_z(folder);
                let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
                if ctrl {
                    mask |= CMIC_MASK_CONTROL_DOWN;
                }
                if extended {
                    mask |= CMIC_MASK_SHIFT_DOWN;
                }
                let info = CMINVOKECOMMANDINFOEX {
                    cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: mask,
                    hwnd,
                    lpVerb: PCSTR((cmd - 1) as usize as *const u8),
                    lpVerbW: PCWSTR((cmd - 1) as usize as *const u16),
                    lpDirectoryW: if folder.is_empty() { PCWSTR::null() } else { PCWSTR(dir.as_ptr()) },
                    nShow: SW_SHOWNORMAL.0,
                    ptInvoke: pt,
                    ..Default::default()
                };
                cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO)?;
                MenuResult::Invoked
            }
        };
        Ok(result)
    }
}

fn verb(cm: &IContextMenu, id: u32) -> Option<String> {
    let mut buf = [0u16; 64];
    unsafe {
        cm.GetCommandString(id as usize, GCS_VERBW, None, PSTR(buf.as_mut_ptr() as *mut u8), buf.len() as u32).ok()?;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).to_ascii_lowercase())
}

pub fn properties(hwnd: HWND, paths: &[String]) {
    unsafe {
        if let [one] = paths {
            let w = wide_z(one);
            let _ = SHObjectProperties(Some(hwnd), SHOP_FILEPATH, PCWSTR(w.as_ptr()), PCWSTR::null());
        } else if let Ok(obj) = data_object(paths) {
            let _ = SHMultiFileProperties(&obj, 0);
        }
    }
}

// ---------------------------------------------------------------- 拖放

/// 冒煙測試：拖出的項目數（不真的開始拖曳：SHDoDragDrop 看的是真實的滑鼠，會放在使用者的游標下）
pub static TEST_DRAG_OUT: Mutex<Option<usize>> = Mutex::new(None);

/// 從程式拖出檔案（模態，直到放開滑鼠）。路徑已解析成 PIDL（`parse_local`／`parse_pidls`）
/// `copy_only`：來源是唯讀的（壓縮檔裡），不允許移動
pub fn drag_out(hwnd: HWND, pidls: &[Pidl], copy_only: bool) -> Result<DROPEFFECT> {
    if crate::smoke::running() {
        *TEST_DRAG_OUT.lock().unwrap() = Some(pidls.len());
        return Ok(DROPEFFECT_NONE);
    }
    // COM 規定拖曳來源必須在視窗所屬的 UI 執行緒；從 PIDL 建立資料物件不讀磁碟
    let obj = data_object_of(pidls)?;
    let effects = if copy_only { DROPEFFECT_COPY } else { DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK };
    unsafe { SHDoDragDrop(Some(hwnd), &obj, None::<&IDropSource>, effects) }
}

/// 解析過幾次放置目標（冒煙測試用來確認每次拖曳的快取）
pub static DROP_RESOLVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 取得某資料夾在 Shell 中的放置目標，讓拖放行為與檔案總管完全一致。
/// 放置目標的回呼由 COM 在 UI 執行緒呼叫，物件必須在這裡建立；路徑已解析好，這裡不讀磁碟
fn shell_drop_target(hwnd: HWND, pidl: &Pidl) -> Option<IDropTarget> {
    DROP_RESOLVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let mut last = std::ptr::null_mut();
        let parent: IShellFolder = SHBindToParent(pidl.0, Some(&mut last)).ok()?;
        parent.GetUIObjectOf(hwnd, &[last as *const _], None).ok()
    }
}

/// 由視窗層提供：螢幕座標 → 放置目標資料夾；以及拖曳中的游標位置（None 表示離開）
pub type ResolveFn = fn(POINT, bool) -> Option<String>;
pub type HoverFn = fn(Option<POINT>);
/// 放下檔案時交給背景檔案作業：(來源, 目標資料夾, 是否移動, 何時讓來源知道已用完)
pub type TransferFn = fn(Vec<String>, String, bool, DropFinish);

/// 放下的檔案什麼時候可以讓來源收回。OLE 的規定：放置目標從 `Drop` 返回時就要用完資料，
/// 除非來源支援非同步（`IDataObjectAsyncCapability` 的 GetAsyncMode 為真：目標呼叫 StartOperation，用完再 EndOperation）。
/// 7-Zip、WinRAR 這類來源拖曳時先解壓縮到系統的暫存資料夾、不支援非同步，`DoDragDrop` 一返回就刪除暫存檔，
/// 所以不能放下後才在背景複製（作業開始時檔案已經不見了）。檔案總管拖出的（Shell 的資料物件）也不支援非同步
/// （SetAsyncMode 之後 GetAsyncMode 仍為假），但檔案是使用者的、拖曳結束後還在，等待只會讓檔案總管的視窗卡到複製完，
/// 所以只有暫存資料夾裡的來源才等。
pub enum DropFinish {
    /// 作業完成時（`async_drop_finished`）才呼叫 EndOperation；`Drop` 立即返回
    Async(IDataObjectAsyncCapability),
    /// 等作業完成才從 `Drop` 返回（訊息迴圈照常處理，見 `window::pump_until`）
    Wait,
    /// 檔案在拖曳結束後還在：`Drop` 立即返回、背景複製
    Background,
}

/// 冒煙測試：當成系統暫存資料夾的資料夾（測試資料夾本身可能就在暫存資料夾裡）
pub static TEST_TRANSIENT_DIR: Mutex<Option<String>> = Mutex::new(None);

/// 在系統的暫存資料夾裡：拖曳來源的暫存檔，拖曳結束就可能被刪除
fn is_transient(p: &str) -> bool {
    static TEMP: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let under = |dir: &str| {
        let dir = dir.trim_end_matches('\\');
        p.get(..dir.len()).is_some_and(|head| head.eq_ignore_ascii_case(dir)) && p.as_bytes().get(dir.len()) == Some(&b'\\')
    };
    if crate::smoke::running() {
        return TEST_TRANSIENT_DIR.lock().unwrap().as_deref().is_some_and(under);
    }
    // GetTempPath 可能是 8.3 短檔名的形式：連長檔名的形式一起比對（第一次放下時讀一次，暫存資料夾在本機）
    let dirs = TEMP.get_or_init(|| {
        let _allow = zing_core::guard::allow_io("讀取暫存資料夾的長檔名（本機、只讀一次）");
        let raw = std::env::temp_dir().to_string_lossy().into_owned();
        let long = std::fs::canonicalize(&raw).map(|l| l.to_string_lossy().trim_start_matches(r"\\?\").to_string());
        let mut v = vec![raw];
        v.extend(long.ok().filter(|l| !v[0].eq_ignore_ascii_case(l)));
        v
    });
    dirs.iter().any(|d| under(d))
}

impl DropFinish {
    fn of(data: &IDataObject, paths: &[String]) -> Self {
        if let Ok(a) = data.cast::<IDataObjectAsyncCapability>() {
            unsafe {
                if a.GetAsyncMode().is_ok_and(|m| m.as_bool()) && a.StartOperation(None).is_ok() {
                    return DropFinish::Async(a);
                }
            }
        }
        if paths.iter().any(|p| is_transient(p)) { DropFinish::Wait } else { DropFinish::Background }
    }

    /// 沒有送出作業（例如匯入主題、壓縮檔裡不能放）：`ok` 表示已經在 `Drop` 中處理完
    pub fn end_now(self, ok: bool) {
        if let DropFinish::Async(a) = self {
            end_operation(&a, ok, DROPEFFECT_COPY);
        }
    }
}

fn end_operation(a: &IDataObjectAsyncCapability, ok: bool, effect: DROPEFFECT) {
    let (hr, effect) = if ok { (S_OK, effect) } else { (E_FAIL, DROPEFFECT_NONE) };
    unsafe {
        let _ = a.EndOperation(hr, None, effect.0);
    }
}

thread_local! {
    /// 非同步放下的作業：（工作編號, 來源, 是否移動），完成時呼叫 EndOperation。COM 物件屬於這個 UI 執行緒
    static ASYNC_DROPS: RefCell<Vec<(crate::jobs::JobId, IDataObjectAsyncCapability, bool)>> = const { RefCell::new(Vec::new()) };
}

pub fn async_drop_started(id: crate::jobs::JobId, a: IDataObjectAsyncCapability, mov: bool) {
    ASYNC_DROPS.with(|d| d.borrow_mut().push((id, a, mov)));
}

/// 作業結束（完成、失敗、取消）：通知非同步放下的來源可以收回資料。
/// 移動已由目標搬好（最佳化移動），回報 DROPEFFECT_NONE，來源不要再刪除原檔
pub fn async_drop_finished(id: crate::jobs::JobId, ok: bool) {
    let found = ASYNC_DROPS.with(|d| {
        let mut d = d.borrow_mut();
        d.iter().position(|e| e.0 == id).map(|i| d.swap_remove(i))
    });
    if let Some((_, a, mov)) = found {
        end_operation(&a, ok, if mov { DROPEFFECT_NONE } else { DROPEFFECT_COPY });
    }
}


#[implement(IDropTarget)]
pub struct DropTarget {
    hwnd: HWND,
    resolve: ResolveFn,
    hover: HoverFn,
    transfer: TransferFn,
    state: RefCell<DropState>,
}

#[derive(Default)]
struct DropState {
    data: Option<IDataObject>,
    folder: Option<String>,
    inner: Option<IDropTarget>,
    helper: Option<IDropTargetHelper>,
    /// 這次拖曳已解析過的放置目標：游標來回移動時不重複解析路徑
    cache: std::collections::HashMap<String, Option<IDropTarget>>,
    /// 在背景解析中的資料夾（網路磁碟等）與解析好的結果；每次拖曳換一份，晚到的結果寫進舊的
    parsing: std::collections::HashSet<String>,
    parsed: Arc<Mutex<std::collections::HashMap<String, Option<Pidl>>>>,
    /// 右鍵拖曳：放下時由 Shell 顯示選單
    right_button: bool,
}

impl DropState {
    /// 拖曳開始或結束：丟掉這次拖曳的快取
    fn forget(&mut self) {
        self.cache.clear();
        self.parsing.clear();
        self.parsed = Arc::default();
    }
}

impl DropTarget {
    pub fn new(hwnd: HWND, resolve: ResolveFn, hover: HoverFn, transfer: TransferFn) -> Self {
        let helper = unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        Self { hwnd, resolve, hover, transfer, state: RefCell::new(DropState { helper, ..Default::default() }) }
    }

    /// 游標移到不同資料夾時，切換轉發對象
    fn retarget(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let p = POINT { x: pt.x, y: pt.y };
        let folder = (self.resolve)(p, keys.contains(MK_CONTROL));
        let mut st = self.state.borrow_mut();
        if folder != st.folder {
            if let Some(inner) = st.inner.take() {
                unsafe {
                    let _ = inner.DragLeave();
                }
            }
            st.folder = folder;
        } else if let Some(inner) = &st.inner {
            unsafe { inner.DragOver(keys, *pt, effect)? };
            return Ok(());
        }
        // 換了資料夾，或同一個資料夾還在背景解析：解析好之前不能放（COM 在拖曳中一直呼叫 DragOver，好了就進入）
        st.inner = st.folder.clone().and_then(|f| self.target_for(&mut st, f));
        if let (Some(inner), Some(data)) = (&st.inner, &st.data) {
            unsafe { inner.DragEnter(data, keys, *pt, effect)? };
        } else {
            unsafe { *effect = DROPEFFECT_NONE };
        }
        Ok(())
    }

    /// 資料夾的放置目標：本機固定磁碟立即解析；其他的在背景解析，還沒好時回傳 None
    fn target_for(&self, st: &mut DropState, folder: String) -> Option<IDropTarget> {
        if let Some(t) = st.cache.get(&folder) {
            return t.clone();
        }
        let pidl = if !parse_in_background(&folder) {
            parse_local(std::slice::from_ref(&folder)).and_then(|mut v| v.pop())
        } else {
            // 背景執行緒只在寫入時拿鎖；拿不到就當作還沒好，下一次 DragOver 再看
            match st.parsed.try_lock().ok().and_then(|mut m| m.remove(&folder)) {
                Some(pidl) => pidl,
                None => {
                    if st.parsing.insert(folder.clone()) {
                        let (parsed, key) = (st.parsed.clone(), folder.clone());
                        parse_pidls(vec![folder], move |_, r| {
                            if let Ok(mut m) = parsed.lock() {
                                m.insert(key, r.and_then(|mut v| v.pop()));
                            }
                        });
                    }
                    return None;
                }
            }
        };
        let t = pidl.and_then(|p| shell_drop_target(self.hwnd, &p));
        st.cache.insert(folder, t.clone());
        t
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        {
            let mut st = self.state.borrow_mut();
            st.data = data.cloned();
            st.folder = None;
            st.inner = None;
            st.forget();
            st.right_button = keys.0 & MK_RBUTTON.0 != 0;
            if let (Some(h), Some(d)) = (&st.helper, &st.data) {
                unsafe {
                    let _ = h.DragEnter(self.hwnd, d, &POINT { x: pt.x, y: pt.y }, *effect);
                }
            }
        }
        self.retarget(keys, pt, effect)?;
        (self.hover)(Some(POINT { x: pt.x, y: pt.y }));
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.retarget(keys, pt, effect)?;
        if let Some(h) = &self.state.borrow().helper {
            unsafe {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        (self.hover)(Some(POINT { x: pt.x, y: pt.y }));
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        let mut st = self.state.borrow_mut();
        if let Some(inner) = st.inner.take() {
            unsafe {
                let _ = inner.DragLeave();
            }
        }
        if let Some(h) = &st.helper {
            unsafe {
                let _ = h.DragLeave();
            }
        }
        st.data = None;
        st.folder = None;
        st.forget();
        drop(st);
        (self.hover)(None);
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.retarget(keys, pt, effect)?;
        let mut st = self.state.borrow_mut();
        if let Some(h) = &st.helper {
            unsafe {
                let _ = h.Drop(data.as_ref(), &POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        let inner = st.inner.take();
        let folder = st.folder.take();
        let right_button = st.right_button;
        st.data = None;
        st.forget();
        drop(st);
        (self.hover)(None);
        match (inner, data.as_ref()) {
            (Some(inner), Some(d)) => {
                // 一般檔案的複製／移動交給背景檔案作業：Shell 的 Drop 會在 UI 執行緒同步複製（約 120–190 ms）。
                // 效果沿用 Shell 在最後一次 DragOver 決定的（修飾鍵、同磁碟移動／跨磁碟複製，與檔案總管相同）。
                let chosen = unsafe { *effect };
                let transfer = (chosen == DROPEFFECT_COPY || chosen == DROPEFFECT_MOVE) && !right_button;
                if let Some(dest) = folder.filter(|_| transfer)
                    && let Some(paths) = hdrop_paths(d).filter(|p| !p.is_empty() && p.iter().all(|p| is_plain_file(p)))
                {
                    unsafe {
                        let _ = inner.DragLeave();
                    }
                    let mov = chosen == DROPEFFECT_MOVE;
                    if mov {
                        // 最佳化移動：已由目標搬移，告知來源不要再刪除原檔
                        set_dword(d, performed_drop_effect_format(), DROPEFFECT_NONE.0);
                        set_dword(d, logical_performed_drop_effect_format(), DROPEFFECT_MOVE.0);
                        unsafe { *effect = DROPEFFECT_NONE };
                    }
                    let finish = DropFinish::of(d, &paths);
                    (self.transfer)(paths, dest, mov, finish);
                    return Ok(());
                }
                // 其他情況（右鍵選單、建立捷徑、虛擬檔案、資源回收筒）仍交給 Shell，同步執行，COM 規定必須在 UI 執行緒
                crate::window::exempt_stall();
                unsafe { inner.Drop(d, keys, *pt, effect) }
            }
            _ => {
                unsafe { *effect = DROPEFFECT_NONE };
                Ok(())
            }
        }
    }
}

/// 右鍵選單各階段的耗時（不顯示選單）：`cargo test -p zing-app ctx_menu_timing -- --ignored --nocapture`
#[cfg(test)]
mod ctx_menu_timing {
    use super::*;

    fn build(items: &[String], folder: &str) -> [f64; 4] {
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        unsafe {
            let t = Instant::now();
            let pidls: Vec<Pidl> = if items.is_empty() { vec![Pidl::parse(folder).unwrap()] } else { items.iter().map(|p| Pidl::parse(p).unwrap()).collect() };
            let parse = ms(t);
            let t = Instant::now();
            let cm: IContextMenu = if items.is_empty() {
                let sf: IShellFolder = SHBindToObject(None, pidls[0].0, None).unwrap();
                sf.CreateViewObject(HWND::default()).unwrap()
            } else {
                let parent: IShellFolder = SHBindToParent(pidls[0].0, None).unwrap();
                let children: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| ILFindLastID(p.0) as *const _).collect();
                parent.GetUIObjectOf(HWND::default(), &children, None).unwrap()
            };
            let bind = ms(t);
            let menu = CreatePopupMenu().unwrap();
            let t = Instant::now();
            let extra = std::env::var("ZING_CTX_FLAGS").ok().and_then(|v| u32::from_str_radix(&v, 16).ok()).unwrap_or(0);
            let flags = CMF_NORMAL | if items.is_empty() { 0 } else { CMF_CANRENAME };
            let _ = cm.QueryContextMenu(menu, 1, 1, EXTRA_ID_BASE - 1, flags | extra);
            if std::env::var_os("ZING_CTX_COUNT").is_some() {
                println!("  項目數 {}", windows::Win32::UI::WindowsAndMessaging::GetMenuItemCount(Some(menu)));
            }
            let query = ms(t);
            let t = Instant::now();
            drop(cm);
            let _ = DestroyMenu(menu);
            [parse, bind, query, ms(t)]
        }
    }

    #[test]
    #[ignore]
    fn ctx_menu_timing() {
        let _allow = guard::allow_io("測試");
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let dir = zing_core::testdir::dir().join("zing-ctxmenu-timing");
        let _ = std::fs::create_dir_all(dir.join("子資料夾"));
        for n in ["a.txt", "b.jpg", "c.zip"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let d = dir.to_string_lossy().into_owned();
        let p = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("文字檔", vec![p("a.txt")]),
            ("圖片", vec![p("b.jpg")]),
            ("zip", vec![p("c.zip")]),
            ("資料夾", vec![p("子資料夾")]),
            ("三個檔案", vec![p("a.txt"), p("b.jpg"), p("c.zip")]),
            ("背景", vec![]),
        ];
        println!("{:<10} {:>8} {:>8} {:>10} {:>8}", "", "parse", "bind", "query", "release");
        for round in 0..3 {
            for (name, items) in &cases {
                let [a, b, c, e] = build(items, &d);
                println!("{:<10} {a:>8.1} {b:>8.1} {c:>10.1} {e:>8.1}   (第 {} 輪)", name, round + 1);
            }
        }
    }

    /// 每個右鍵選單擴充功能各自的耗時：ZING_CTX_HANDLERS="名稱|{CLSID};…"、ZING_CTX_FILE=檔案
    #[test]
    #[ignore]
    fn ctx_handler_timing() {
        use windows::Win32::UI::Shell::IShellExtInit;
        use windows::core::GUID;
        let _allow = guard::allow_io("測試");
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        let file = std::env::var("ZING_CTX_FILE").unwrap();
        let list = std::env::var("ZING_CTX_HANDLERS").unwrap();
        let parent = Pidl::parse(&path::parent(&file).unwrap_or_else(|| "C:\\".into())).unwrap();
        for round in 0..2 {
            for entry in list.split(';').filter(|s| !s.is_empty()) {
                let (name, clsid) = entry.split_once('|').unwrap();
                let Ok(g) = GUID::try_from(clsid.trim_matches(|c| c == '{' || c == '}')) else { continue };
                let t = Instant::now();
                let r = (|| -> Result<(f64, f64)> { unsafe {
                    let init: IShellExtInit = CoCreateInstance(&g, None, CLSCTX_INPROC_SERVER)?;
                    let obj = data_object(std::slice::from_ref(&file))?;
                    init.Initialize(Some(parent.0), &obj, Default::default())?;
                    let created = t.elapsed().as_secs_f64() * 1000.0;
                    let cm: IContextMenu = init.cast()?;
                    let menu = CreatePopupMenu()?;
                    let t2 = Instant::now();
                    let _ = cm.QueryContextMenu(menu, 0, 1, 0x7000, CMF_NORMAL);
                    let q = t2.elapsed().as_secs_f64() * 1000.0;
                    let _ = DestroyMenu(menu);
                    Ok((created, q))
                } })();
                match r {
                    Ok((c, q)) => println!("{name:<28} 建立 {c:>8.1}  QueryContextMenu {q:>8.1}   (第 {} 輪)", round + 1),
                    Err(e) => println!("{name:<28} 失敗 {:?}", e.code()),
                }
            }
        }
    }
}

