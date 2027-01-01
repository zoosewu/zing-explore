//! Win32 視窗：訊息處理、就地編輯框、模態動作。
//!
//! App 存在 thread_local 的 RefCell 中。右鍵選單、拖放等有自己的訊息迴圈，
//! 期間會重入 wndproc；所以這些動作一律在釋放 App 借用後才執行（`Modal`），
//! 萬一仍遇到重入借用，訊息交給 DefWindowProc 而不是當掉。

use std::cell::RefCell;

use zing_core::path;
use zing_core::text::wide_z;
use zing_core::theme::Color;
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DeleteObject,
    EndPaint, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, PAINTSTRUCT, ScreenToClient, SetBkColor,
    SetTextColor,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{IDropTarget, OleInitialize, RegisterDragDrop, RevokeDragDrop};
use windows::Win32::UI::Controls::{EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::app::{
    App, Edit, EditKind, Modal, TIMER_EXIT, TIMER_JOBS, TIMER_PERF, TIMER_PERF_GPU, TIMER_REFRESH, TIMER_SMOKE, TIMER_STATUS,
};
use crate::edit;
use crate::input::Mods;
use crate::services::{TabId, WM_APP_NOTIFY};
use crate::shell::{self, DropTarget};

pub const WM_APP_EDIT_DONE: u32 = WM_APP + 2;
pub const WM_APP_DEFERRED_INIT: u32 = WM_APP + 3;
/// 批次重新命名的輸入框送來的動作（wParam 為 batch::CMD_*，lParam 為參數）
pub const WM_APP_BATCH: u32 = WM_APP + 5;

thread_local! {
    pub static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static EDIT_STYLE: RefCell<EditStyle> = RefCell::new(EditStyle::default());
    static DROP_TARGET: RefCell<Option<IDropTarget>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct EditStyle {
    font: Option<HFONT>,
    brush: Option<HBRUSH>,
    text: COLORREF,
    bg: COLORREF,
}

/// 取得 App 的可變借用；正在借用中（重入）時回傳 None
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn colorref(c: Color) -> COLORREF {
    COLORREF(c.r as u32 | (c.g as u32) << 8 | (c.b as u32) << 16)
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0 as u32;
    ((v & 0xFFFF) as i16 as i32, (v >> 16) as i16 as i32)
}

/// 註冊視窗類別（每個程序一次；第二個視窗起直接回傳）
pub fn register_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = register_class_once();
    });
}

fn register_class_once() -> windows::core::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("zing.main"),
            // 圖示在第一幀之後才載入（解碼約 1 ms，見 set_window_icons）
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

pub fn create_window(rect: Option<(i32, i32, i32, i32)>) -> windows::core::Result<HWND> {
    let (x, y, w, h) = rect.unwrap_or((CW_USEDEFAULT, CW_USEDEFAULT, 1280, 800));
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("zing.main"),
            w!("Zing Explore"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )
    }
}

pub fn placement(hwnd: HWND) -> Option<crate::settings::WindowState> {
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
    let r = wp.rcNormalPosition;
    Some(crate::settings::WindowState {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
        maximized: wp.showCmd == SW_SHOWMAXIMIZED.0 as u32,
    })
}

pub fn close(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn past_drag_threshold(hwnd: HWND, dx: f32, dy: f32) -> bool {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let scale = dpi as f32 / 96.0;
        dx.abs() * scale >= GetSystemMetricsForDpi(SM_CXDRAG, dpi).max(1) as f32
            || dy.abs() * scale >= GetSystemMetricsForDpi(SM_CYDRAG, dpi).max(1) as f32
    }
}

pub fn focus_main(hwnd: HWND) {
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
}

pub fn set_clipboard_text(hwnd: HWND, text: &str) -> windows::core::Result<()> {
    zing_core::guard::io("寫入剪貼簿");
    const CF_UNICODETEXT: u32 = 13;
    let bytes: Vec<u8> = wide_z(text).iter().flat_map(|c| c.to_le_bytes()).collect();
    unsafe {
        // 別的程式（剪貼簿歷程、剛被通知的監看程式）正開著剪貼簿時稍候重試；在 ShellHost 執行緒，不影響 UI
        let mut opened = OpenClipboard(Some(hwnd));
        for _ in 0..10 {
            if opened.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            opened = OpenClipboard(Some(hwnd));
        }
        opened?;
        let result = (|| {
            EmptyClipboard()?;
            put_clipboard(CF_UNICODETEXT, &bytes)?;
            #[cfg(feature = "smoke")]
            if TEST_NO_HISTORY.load(std::sync::atomic::Ordering::Relaxed) {
                mark_no_history();
                let _ = put_clipboard(test_clipboard_format(), &[1]);
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

/// 剪貼簿已開啟時放入一個格式的資料（記憶體交給系統）
///
/// # Safety
/// 呼叫端必須已經以 OpenClipboard 開啟並 EmptyClipboard
pub unsafe fn put_clipboard(format: u32, data: &[u8]) -> windows::core::Result<()> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
        let p = GlobalLock(mem) as *mut u8;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(mem);
        }
        SetClipboardData(format, Some(HANDLE(mem.0)))?;
        Ok(())
    }
}

/// 冒煙測試寫入的內容另外帶這個格式：結束時剪貼簿上還有它，就是測試留下的，要還原使用者的內容
#[cfg(feature = "smoke")]
pub fn test_clipboard_format() -> u32 {
    unsafe { windows::Win32::System::DataExchange::RegisterClipboardFormatW(w!("ZingSmokeTestContent")) }
}

/// 冒煙測試：寫入剪貼簿時加上標記，不進入剪貼簿歷程（Win+V）與雲端同步
#[cfg(feature = "smoke")]
pub static TEST_NO_HISTORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 不進入剪貼簿歷程與雲端同步的標記（剪貼簿已開啟時呼叫）
#[cfg(feature = "smoke")]
pub fn mark_no_history() {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    for name in [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
        unsafe {
            let f = RegisterClipboardFormatW(name);
            let _ = put_clipboard(f, &0u32.to_le_bytes());
        }
    }
}

/// 剪貼簿的文字（不需要視窗，任何執行緒都可以讀；別的程式正開著剪貼簿時稍候重試）。沒有文字時為 None
pub fn clipboard_text() -> Option<String> {
    zing_core::guard::io("讀取剪貼簿");
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        let mut opened = OpenClipboard(None).is_ok();
        for _ in 0..10 {
            if opened {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            opened = OpenClipboard(None).is_ok();
        }
        if !opened {
            return None;
        }
        let text = (|| {
            let h = GetClipboardData(CF_UNICODETEXT).ok()?;
            let mem = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            let all = std::slice::from_raw_parts(p, GlobalSize(mem) / 2);
            let len = all.iter().position(|&c| c == 0).unwrap_or(all.len());
            let s = String::from_utf16_lossy(&all[..len]);
            let _ = GlobalUnlock(mem);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}

fn place_ime(app: &mut App) {
    use windows::Win32::Graphics::Gdi::LOGFONTW;
    use windows::Win32::UI::Input::Ime::{
        CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow,
        ImmSetCompositionFontW, ImmSetCompositionWindow,
    };
    app.layout = app.compute_layout();
    let s = app.gfx.scale();
    let (x, chip) = app.ime_anchor();
    let size = (app.theme.font.size - 1.0) * s;
    let x = (x * s).round() as i32;
    let y = ((chip.t + chip.b) / 2.0 * s - size * 0.67).round() as i32;
    let px = |v: f32| (v * s).round() as i32;
    let mut font = LOGFONTW { lfHeight: -(size.round() as i32), lfCharSet: DEFAULT_CHARSET, ..Default::default() };
    for (d, c) in font.lfFaceName.iter_mut().zip(app.theme.font.family.encode_utf16().take(31)) {
        *d = c;
    }
    unsafe {
        let himc = ImmGetContext(app.hwnd);
        if himc.0.is_null() {
            return;
        }
        let _ = ImmSetCompositionFontW(himc, &font);
        let comp = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: POINT { x, y }, rcArea: RECT::default() };
        let _ = ImmSetCompositionWindow(himc, &comp);
        let area = RECT { left: px(chip.l), top: px(chip.t), right: px(chip.r), bottom: px(chip.b) };
        let cand = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: POINT { x, y }, rcArea: area };
        let _ = ImmSetCandidateWindow(himc, &cand);
        let _ = ImmReleaseContext(app.hwnd, himc);
    }
}

// ---------------------------------------------------------------- 就地編輯框

pub fn refresh_edit_style(app: &App) {
    let scale = app.gfx.scale();
    let c = &app.theme.color;
    EDIT_STYLE.with(|s| {
        let mut s = s.borrow_mut();
        unsafe {
            if let Some(f) = s.font.take() {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
            if let Some(b) = s.brush.take() {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            let family = wide_z("Segoe UI");
            s.font = Some(CreateFontW(
                -((app.theme.font.size * scale).round() as i32),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                PCWSTR(family.as_ptr()),
            ));
            s.brush = Some(CreateSolidBrush(colorref(c.background)));
            s.text = colorref(c.text);
            s.bg = colorref(c.background);
        }
    });
    if let Some(e) = &app.edit {
        unsafe {
            let font = EDIT_STYLE.with(|s| s.borrow().font);
            if let Some(f) = font {
                SendMessageW(e.hwnd, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            }
        }
    }
}

/// 編輯框子類別資料：批次重新命名的輸入框（按鍵轉給面板、失去焦點不結束）。
/// `App::edit` 的輸入框用 `EditKind::subclass_data` 的旗標
const EDIT_BATCH: usize = 0x100;

/// 建立編輯框。`rect` 為 DIP；`sel_end` 為預設選取的結尾（UTF-16 單位）
fn create_edit(app: &mut App, rect: crate::gfx::Rect, text: &str, sel_end: usize, kind: EditKind) {
    if let Some(old) = app.edit.take() {
        destroy_edit(old.hwnd);
    }
    if let Some(hwnd) = make_edit(app, rect, text, sel_end, kind.subclass_data()) {
        focus_edit(hwnd);
        app.edit = Some(Edit { hwnd, kind, frame: None, fit: None });
    }
}

/// 重新命名框的框線與輸入框之間的距離（DIP）：框線 1 + 內距 3，文字對齊清單中名稱的位置
const RENAME_PAD: f32 = 4.0;

/// 重新命名框的框線（上下緣 `t`、`b`）：寬度是文字寬度加上游標的空間，介於最小寬度與 `fit` 的範圍之間；
/// `fit.center` 時置中（縮圖檢視的檔名置中在格子裡），否則從左緣開始
fn rename_frame(app: &App, t: f32, b: f32, fit: edit::Fit, text: &str) -> crate::gfx::Rect {
    let avail = fit.r - fit.l;
    let w = (app.gfx.measure(text, crate::gfx::Font::Text) + 2.0 * RENAME_PAD + 24.0).max(80.0f32.min(avail)).min(avail);
    let l = if fit.center { (fit.l + fit.r - w) / 2.0 } else { fit.l };
    crate::gfx::Rect::new(l, t, l + w, b)
}

/// 框線內的輸入框；右邊多留一點，文字不會被框線蓋住
fn rename_inner(frame: crate::gfx::Rect) -> crate::gfx::Rect {
    crate::gfx::Rect::new(frame.l + RENAME_PAD, frame.t + 1.0, frame.r - RENAME_PAD + 3.0, frame.b - 1.0)
}

/// 重新命名框的內容改變：框線與輸入框跟著文字調整寬度（置中時也調整位置）
pub fn rename_text_changed(app: &mut App, text: &str) {
    let Some((hwnd, frame, fit)) = app.edit.as_ref().and_then(|e| Some((e.hwnd, e.frame?, e.fit?))) else { return };
    let f = rename_frame(app, frame.t, frame.b, fit, text);
    if f == frame {
        return;
    }
    move_edit(app, hwnd, rename_inner(f));
    if let Some(e) = app.edit.as_mut() {
        e.frame = Some(f);
    }
    app.invalidate();
}

/// 批次重新命名的輸入框（不佔用 `app.edit`）
pub fn make_batch_edit(app: &App, rect: crate::gfx::Rect) -> Option<HWND> {
    make_edit(app, rect, "", 0, EDIT_BATCH)
}

pub fn focus_edit(hwnd: HWND) {
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
}

/// 輸入框子視窗的實際位置（像素）：高度依字型，垂直置中於 `rect`（DIP）
fn edit_geometry(app: &App, rect: crate::gfx::Rect) -> (i32, i32, i32, i32) {
    let s = app.gfx.scale();
    let h = (app.theme.font.size * s * 1.45).round();
    let cy = (rect.t + rect.b) / 2.0 * s;
    ((rect.l * s).round() as i32, (cy - h / 2.0).round() as i32, (rect.w() * s).round() as i32, h as i32)
}

/// 移動輸入框（位置沒變就不動）
pub fn move_edit(app: &App, hwnd: HWND, rect: crate::gfx::Rect) {
    let (x, y, w, h) = edit_geometry(app, rect);
    unsafe {
        let mut wr = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wr);
        let mut pt = POINT { x: wr.left, y: wr.top };
        let _ = ScreenToClient(app.hwnd, &mut pt);
        if (pt.x, pt.y, wr.right - wr.left, wr.bottom - wr.top) != (x, y, w, h) {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

fn make_edit(app: &App, rect: crate::gfx::Rect, text: &str, sel_end: usize, data: usize) -> Option<HWND> {
    let (x, y, w, h) = edit_geometry(app, rect);
    let text_w = wide_z(text);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            PCWSTR(text_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x80), // ES_AUTOHSCROLL
            x,
            y,
            w,
            h,
            Some(app.hwnd),
            None,
            GetModuleHandleW(None).ok().map(|m| m.into()),
            None,
        )
    };
    let hwnd = hwnd.ok()?;
    unsafe {
        if let Some(f) = EDIT_STYLE.with(|st| st.borrow().font) {
            SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(0)));
        }
        SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(sel_end as isize)));
        let _ = SetWindowSubclass(hwnd, Some(edit_proc), 1, data);
    }
    Some(hwnd)
}

pub fn begin_rename(app: &mut App, tab: TabId, full: String) {
    let name = path::file_name(&full).to_string();
    let t = app.panes[app.active_pane].tab();
    let is_dir = t.focused_entry().is_some_and(|e| t.listing.entries[e].is_dir());
    // 預設只選取主檔名，不含副檔名
    let sel_end = match name.rfind('.') {
        Some(k) if k > 0 && !is_dir => name[..k].encode_utf16().count(),
        _ => name.encode_utf16().count(),
    };
    rename_focused(app, &name, sel_end, EditKind::Rename { tab, path: full });
}

/// 「此電腦」的焦點項目（磁碟機 `root`）改標籤：輸入框的位置與重新命名相同，內容是目前的標籤
pub fn begin_drive_label(app: &mut App, root: String, label: &str) {
    rename_focused(app, label, label.encode_utf16().count(), EditKind::DriveLabel { root });
}

/// 在使用中窗格的焦點項目上開啟重新命名框
fn rename_focused(app: &mut App, name: &str, sel_end: usize, kind: EditKind) {
    let p = app.active_pane;
    app.layout = app.compute_layout();
    let Some(pl) = app.layout.panes.get(p) else { return };
    let t = app.panes[p].tab();
    let rh = app.row_h();
    // 框線：縮圖時置中在檔名第一行（與檔名的位置相同），清單時從名稱的位置開始；寬度都跟著文字
    let (fit, t0, t1) = match app.grid(p, pl.list) {
        Some(g) => {
            let c = g.caption(g.cell(t.focus));
            let (l, top) = (pl.list.l + c.x, pl.list.t + c.y - t.scroll);
            let mid = top + g.line_h / 2.0;
            (edit::Fit { l, r: l + c.w, center: true }, mid - rh / 2.0, mid + rh / 2.0)
        }
        None => {
            let y = pl.list.t + t.focus as f32 * rh - t.scroll;
            let (nl, nr) = pl.cols[0];
            (edit::Fit { l: nl + 36.0 - RENAME_PAD, r: nr - 4.0, center: false }, y + 1.0, y + rh - 1.0)
        }
    };
    let frame = rename_frame(app, t0, t1, fit, name);
    open_rename_edit(app, frame, fit, name, sel_end, kind);
}

/// 樹狀列的節點 `i` 就地重新命名（一般資料夾；磁碟機是改標籤）：框線從名稱的位置開始、寬度跟著文字
pub fn begin_tree_rename(app: &mut App, i: usize) {
    use crate::model::NodeKind;
    app.layout = app.compute_layout();
    let Some(tr) = app.layout.tree else { return };
    let Some(n) = app.tree.nodes.get(i) else { return };
    let (full, depth) = (n.path.clone(), n.depth);
    let (name, kind) = match n.kind {
        NodeKind::Folder => (n.name.clone(), EditKind::TreeRename { path: full }),
        NodeKind::Drive => match app.drive_label_for_edit(&full) {
            Ok(label) => (label, EditKind::DriveLabel { root: full }),
            Err(why) => return app.set_status(why, true),
        },
        NodeKind::Favorite | NodeKind::FavRoot | NodeKind::Pc => return,
    };
    let rh = app.row_h();
    let y = tr.t + 4.0 + i as f32 * rh - app.tree.scroll;
    let x = tr.l + 6.0 + depth as f32 * 14.0;
    let fit = edit::Fit { l: x + 44.0 - RENAME_PAD, r: tr.r - 4.0, center: false };
    let frame = rename_frame(app, y + 1.0, y + rh - 1.0, fit, &name);
    let len = name.encode_utf16().count();
    open_rename_edit(app, frame, fit, &name, len, kind);
}

fn open_rename_edit(app: &mut App, frame: crate::gfx::Rect, fit: edit::Fit, name: &str, sel_end: usize, kind: EditKind) {
    create_edit(app, rename_inner(frame), name, sel_end, kind);
    if let Some(e) = app.edit.as_mut() {
        e.frame = Some(frame);
        e.fit = Some(fit);
    }
    app.invalidate();
}

pub fn begin_address_edit(app: &mut App) {
    app.layout = app.compute_layout();
    let r = app.layout.address.inset(8.0, 3.0);
    let text = if app.tab().path.is_empty() { tr!("此電腦").to_string() } else { app.tab().path.clone() };
    let len = text.encode_utf16().count();
    create_edit(app, r, &text, len, EditKind::Address);
    app.invalidate();
}

/// 一般的單行輸入框（主題編輯器的欄位、名稱）
pub fn begin_edit(app: &mut App, rect: crate::gfx::Rect, text: &str, sel_end: usize, kind: EditKind) {
    create_edit(app, rect, text, sel_end, kind);
    app.invalidate();
}

pub fn begin_palette_edit(app: &mut App, rect: crate::gfx::Rect) {
    create_edit(app, rect, "", 0, EditKind::Palette);
}

pub fn edit_text(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 32 * 1024];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

pub fn destroy_edit(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    unsafe {
        let parent = GetParent(hwnd).unwrap_or_default();
        let done = |commit: bool| {
            let _ = PostMessageW(Some(parent), WM_APP_EDIT_DONE, WPARAM(commit as usize), LPARAM(hwnd.0 as isize));
        };
        // 批次重新命名：按鍵轉成面板動作（post，避免在輸入框自己的訊息處理中銷毀它）
        if data == EDIT_BATCH {
            let post = |cmd: usize, arg: isize| {
                let _ = PostMessageW(Some(parent), WM_APP_BATCH, WPARAM(cmd), LPARAM(arg));
            };
            let alt_toggle = |vk: usize| match vk as u8 {
                b'R' => Some(0),
                b'C' => Some(1),
                b'E' => Some(2),
                b'U' => Some(3),
                _ => None,
            };
            match msg {
                WM_GETDLGCODE => return LRESULT(DLGC_WANTALLKEYS as isize),
                WM_KEYDOWN => {
                    let page = crate::batch::ROWS as isize;
                    let act = match wparam.0 {
                        0x0D => Some((crate::batch::CMD_RUN, 0)),
                        0x1B => Some((crate::batch::CMD_CANCEL, 0)),
                        0x09 => Some((crate::batch::CMD_TAB, 0)),
                        0x26 => Some((crate::batch::CMD_SCROLL, -1)),
                        0x28 => Some((crate::batch::CMD_SCROLL, 1)),
                        0x21 => Some((crate::batch::CMD_SCROLL, -page)),
                        0x22 => Some((crate::batch::CMD_SCROLL, page)),
                        _ => None,
                    };
                    if let Some((cmd, arg)) = act {
                        post(cmd, arg);
                        return LRESULT(0);
                    }
                    if wparam.0 == b'A' as usize && Mods::current().ctrl {
                        SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                        return LRESULT(0);
                    }
                }
                WM_SYSKEYDOWN => {
                    if let Some(i) = alt_toggle(wparam.0) {
                        post(crate::batch::CMD_TOGGLE, i);
                        return LRESULT(0);
                    }
                }
                // 不讓 Enter、Esc、Tab、Ctrl+A、Alt+字母發出提示音或輸入字元
                WM_CHAR if matches!(wparam.0, 0x0D | 0x1B | 0x09 | 0x01) => return LRESULT(0),
                WM_SYSCHAR if alt_toggle((wparam.0 as u8).to_ascii_uppercase() as usize).is_some() => return LRESULT(0),
                _ => {}
            }
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        // 命令面板、全磁碟搜尋：按鍵先找 popup（搜尋時 search）情境的命令（navkeys.rs）
        if msg == WM_KEYDOWN && data & edit::LIST_KEYS != 0 {
            let m = Mods::current();
            let vk = wparam.0 as u16;
            let chord = zing_core::keymap::KeyChord { ctrl: m.ctrl, shift: m.shift, alt: m.alt, vk, when: Default::default() };
            let key = with_app(|a| {
                let scope = if a.palette.as_ref().is_some_and(|p| p.search.is_some()) {
                    zing_core::keymap::Scope::Search
                } else {
                    zing_core::keymap::Scope::Popup
                };
                a.popup_key(chord, scope)
            });
            let page = crate::palette::MAX_ROWS as isize;
            // Home、End、←→ 在輸入框中是移動游標
            let text_key = !m.ctrl && !m.alt && !m.shift && matches!(vk, 0x23 | 0x24 | 0x25 | 0x27);
            match key {
                Some(crate::navkeys::PopupKey::Cmd(cmd)) => {
                    let name = cmd.split_whitespace().next().unwrap_or("");
                    let mv = match name {
                        "ui.up" => Some(-1),
                        "ui.down" => Some(1),
                        "ui.pageup" => Some(-page),
                        "ui.pagedown" => Some(page),
                        "ui.first" if !text_key => Some(isize::MIN / 2),
                        "ui.last" if !text_key => Some(isize::MAX / 2),
                        _ => None,
                    };
                    if let Some(d) = mv {
                        with_app(|a| a.palette_move(d));
                        return LRESULT(0);
                    }
                    match name {
                        "ui.accept" | "search.openitem" => {
                            with_app(|a| a.palette_open = Some(name == "search.openitem"));
                            done(true);
                            return LRESULT(0);
                        }
                        "ui.cancel" => {
                            done(false);
                            return LRESULT(0);
                        }
                        // 依欄位排序（再按一次反向）：改寫輸入框的內容（EN_CHANGE 會照常查詢）；
                        // 在 with_app 之外設定，EN_CHANGE 才能再借用 App
                        "search.sort" => {
                            if let Some(key) = crate::navkeys::sort_key_of(&cmd)
                                && let Some(Some(text)) = with_app(|a| a.search_sort_text(key))
                            {
                                let w = zing_core::text::wide_z(&text);
                                let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
                                let n = text.encode_utf16().count();
                                SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
                            }
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                // 解除了的標準按鍵（命令面板原本攔下的那些）不做事；輸入框自己的按鍵照常
                Some(crate::navkeys::PopupKey::Unbound) if !text_key && matches!(vk, 0x0D | 0x1B | 0x21 | 0x22 | 0x26 | 0x28) => {
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        match msg {
            WM_GETDLGCODE => return LRESULT(DLGC_WANTALLKEYS as isize),
            WM_KEYDOWN if wparam.0 == 0x0D || wparam.0 == 0x1B => {
                done(wparam.0 == 0x0D);
                return LRESULT(0);
            }
            // Ctrl+A 全選（舊版 EDIT 控制項不支援）
            WM_KEYDOWN if wparam.0 == b'A' as usize && Mods::current().ctrl => {
                SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
            WM_CHAR if wparam.0 == 0x0D || wparam.0 == 0x1B || wparam.0 == 0x01 => return LRESULT(0),
            // 命令面板：Ctrl+字母綁定的快速鍵（例如 Ctrl+J 往下）產生的控制字元不輸入、不發出提示音
            WM_CHAR if data & edit::LIST_KEYS != 0 && wparam.0 < 0x20 && wparam.0 != 0x08 => return LRESULT(0),
            // 失去焦點：重新命名、網址列、面板的欄位視為確認；命令面板、ask() 視為取消（ask() 切到別的程式時留著）
            WM_KILLFOCUS => {
                #[cfg(feature = "smoke")]
                record_edit_blur(parent, HWND(wparam.0 as _));
                // 切到別的程式時焦點給的是 NULL 或別的執行緒的視窗
                let to = HWND(wparam.0 as _);
                // 交給自己不是失去焦點：zing 不是使用中的視窗時開啟輸入框（例：Shell 建立新資料夾時短暫停用了視窗），
                // SetFocus 先啟用主視窗，WM_ACTIVATE 把焦點放回輸入框，外層的 SetFocus 接著送出交給自己的 WM_KILLFOCUS
                if to == hwnd {
                    return DefSubclassProc(hwnd, msg, wparam, lparam);
                }
                let own = !to.0.is_null() && GetWindowThreadProcessId(to, None) == windows::Win32::System::Threading::GetCurrentThreadId();
                if data & edit::KEEP_ON_LEAVE != 0 && !own {
                    return DefSubclassProc(hwnd, msg, wparam, lparam);
                }
                done(data & edit::BLUR_CANCELS == 0)
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

// ---------------------------------------------------------------- 模態動作

thread_local! {
    /// 這次訊息處理中執行過模態動作（拖放）：時間長是正常的，卡頓監看略過
    static IN_MODAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(debug_assertions, feature = "smoke"))]
thread_local! {
    /// 這次訊息處理中，冒煙測試工具自己的 I/O 花的時間（不算在 UI 停頓中）
    static EXCLUDED: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// 冒煙測試工具自己的 I/O（建立測試檔案、寫截圖）：花的時間從這次訊息處理的停頓中扣除，
/// 測試資料夾在慢的硬碟上也不會誤報；同一個訊息中被測程式碼的時間照樣監看
#[cfg(feature = "smoke")]
pub fn exclude_from_stall<R>(f: impl FnOnce() -> R) -> R {
    let t = std::time::Instant::now();
    let r = f();
    EXCLUDED.with(|e| e.set(e.get() + t.elapsed()));
    r
}

#[cfg(feature = "smoke")]
thread_local! {
    /// 最後一次輸入框失去焦點時焦點去了哪裡、前景視窗是誰（冒煙測試的輸入框步驟失敗時附在訊息中）
    static LAST_EDIT_BLUR: RefCell<String> = const { RefCell::new(String::new()) };
}

#[cfg(feature = "smoke")]
fn record_edit_blur(main: HWND, to: HWND) {
    fn describe(main: HWND, h: HWND) -> String {
        if h.0.is_null() {
            return "（無）".into();
        }
        if h == main {
            return "主視窗".into();
        }
        let mut class = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut class) }.max(0) as usize;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let own = if pid == std::process::id() { "本程序" } else { "其他程序" };
        format!("{}（{own} {pid}）", String::from_utf16_lossy(&class[..n]))
    }
    let fg = unsafe { GetForegroundWindow() };
    let text = format!("焦點給了 {}，前景視窗是 {}", describe(main, to), describe(main, fg));
    LAST_EDIT_BLUR.with(|b| *b.borrow_mut() = text);
}

/// 冒煙測試：最後一次輸入框失去焦點的情形
#[cfg(feature = "smoke")]
pub fn last_edit_blur() -> String {
    LAST_EDIT_BLUR.with(|b| b.borrow().clone())
}

/// 視窗執行緒的訊息迴圈，直到 `done()` 為真或收到 WM_QUIT（回傳 false；巢狀時重新送出 WM_QUIT 給外層）。
/// 有延後的重畫（gfx::ready_or_defer）時同時等交換鏈與訊息。主迴圈是 `pump_until(|| false)`；
/// 巢狀使用（放下的來源不支援非同步時，`drop_transfer` 等作業完成）時介面照常更新、可以操作。
pub fn pump_until(mut done: impl FnMut() -> bool) -> bool {
    let mut msg = MSG::default();
    let dispatch = |msg: &MSG| unsafe {
        let _ = TranslateMessage(msg);
        #[cfg(debug_assertions)]
        let started = std::time::Instant::now();
        DispatchMessageW(msg);
        #[cfg(debug_assertions)]
        check_stall(msg, started.elapsed());
    };
    let quit = |msg: &MSG| unsafe { PostQuitMessage(msg.wParam.0 as i32) };
    while !done() {
        let waitable = APP.with(|a| a.borrow().as_ref().and_then(|a| a.gfx.deferred_waitable()));
        unsafe {
            let Some(h) = waitable else {
                if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    quit(&msg);
                    return false;
                }
                dispatch(&msg);
                continue;
            };
            if MsgWaitForMultipleObjectsEx(Some(&[h]), windows::Win32::System::Threading::INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
                == windows::Win32::Foundation::WAIT_OBJECT_0
            {
                with_app(|a| a.gfx.frame_signaled());
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    quit(&msg);
                    return false;
                }
                dispatch(&msg);
            }
        }
    }
    true
}

/// 這次訊息處理中有已知會阻塞、但受 COM 限制必須在 UI 執行緒的 Shell 呼叫（見 CLAUDE.md 已知缺口）
pub fn exempt_stall() {
    IN_MODAL.with(|m| m.set(true));
}

/// debug build：UI 訊息處理超過 100 ms 就回報（debug 程式碼比 release 慢數倍，所以門檻放寬）。
/// 視窗拖曳／縮放、系統選單有自己的訊息迴圈，略過。
#[cfg(debug_assertions)]
pub fn check_stall(msg: &MSG, elapsed: std::time::Duration) {
    let modal = IN_MODAL.with(|m| m.replace(false));
    let elapsed = elapsed.saturating_sub(EXCLUDED.with(|e| e.replace(std::time::Duration::ZERO)));
    if modal || matches!(msg.message, WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_SYSCOMMAND | WM_NCLBUTTONDBLCLK) {
        return;
    }
    if elapsed.as_millis() > 100 {
        zing_core::guard::report(format!("UI 訊息 0x{:04X} 處理了 {} ms", msg.message, elapsed.as_millis()));
    }
}

fn run_modal(hwnd: HWND, modal: Modal) {
    IN_MODAL.with(|m| m.set(true));
    match modal {
        Modal::DragOut { pidls, copy_only } => {
            let _ = shell::drag_out(hwnd, &pidls, copy_only);
            with_app(|a| {
                a.drag_sources = Default::default();
                a.drop_hover = None;
                a.drop_tab = None;
                a.spring_hover(None);
                a.invalidate();
            });
        }
        Modal::PickColor { target, initial } => {
            if let Some(hex) = crate::themeedit::pick_color(hwnd, &initial) {
                with_app(|a| a.theme_pick_color(target, hex));
            }
        }
        Modal::ImportTheme => {
            if let Some(path) = crate::themeedit::theme_file_dialog(hwnd, false, "") {
                with_app(|a| a.import_theme_file(path));
            }
        }
        Modal::ExportTheme { name, text } => {
            if let Some(path) = crate::themeedit::theme_file_dialog(hwnd, true, &name) {
                with_app(|a| a.write_export(path, text));
            }
        }
        Modal::PickFolder { title, default, reply } => {
            let _ = reply.send(crate::script::folder_dialog(hwnd, &title, &default));
        }
        Modal::PickThumb { path } => {
            if let Some(img) = crate::thumbs::image_dialog(hwnd) {
                with_app(|a| a.thumbs.set_custom(path, Some(img)));
            }
        }
        Modal::PickTabColor { initial, cmd } => {
            if let Some(hex) = crate::themeedit::pick_color(hwnd, &initial) {
                with_app(|a| a.exec(&format!("{cmd} --color={hex}")));
            }
        }
        Modal::PickBarBackground { item } => {
            if let Some(img) = crate::thumbs::image_dialog(hwnd) {
                with_app(|a| a.set_bar_background(item, img));
            }
        }
        Modal::PickBarIcon { item } => {
            if let Some(img) = crate::thumbs::image_dialog(hwnd) {
                with_app(|a| a.set_bar_image(item, img));
            }
        }
        Modal::PickThemeImage { field } => {
            if let Some(img) = crate::thumbs::image_dialog(hwnd) {
                with_app(|a| a.copy_theme_image(field, img));
            }
        }
        Modal::ConfirmThemeOverwrite(t) => {
            let msg = wide_z(&tr!("已有名為「{name}」的主題，要覆蓋嗎？", name = t.name));
            let ok = unsafe {
                MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), PCWSTR(wide_z(tr!("匯入主題")).as_ptr()), MB_YESNO | MB_ICONQUESTION)
            } == IDYES;
            if ok {
                with_app(|a| a.write_theme(t.name, t.text, t.images, true));
            }
        }
    }
}

fn screen_to_dip(hwnd: HWND, pt: POINT) -> (f32, f32) {
    let mut p = pt;
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    let s = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    (p.x as f32 / s, p.y as f32 / s)
}

/// 視窗註冊的放置目標（冒煙測試直接呼叫它模擬拖放）
#[cfg(feature = "smoke")]
pub fn drop_target() -> Option<IDropTarget> {
    DROP_TARGET.with(|d| d.borrow().clone())
}

fn drop_resolve(pt: POINT, ctrl: bool) -> Option<String> {
    with_app(|a| {
        let (x, y) = screen_to_dip(a.hwnd, pt);
        a.drop_target_at(x, y, ctrl)
    })
    .flatten()
}

/// 放下的檔案交給背景檔案作業佇列（完成後重新整理相關分頁）。
/// 來源在暫存資料夾、不支援非同步時（7-Zip 等先解壓縮到暫存資料夾、`DoDragDrop` 返回就刪除，見 `shell::DropFinish`），
/// 等作業結束才從 `Drop` 返回，
/// 等待中照常處理訊息（`pump_until`）：介面可以操作、作業佇列顯示進度，只有拖曳來源的程式在等（與檔案總管相同）
fn drop_transfer(sources: Vec<String>, dest: String, mov: bool, finish: shell::DropFinish) {
    // 拖進來的全是 .zingtheme：匯入主題，不複製檔案
    let theme = |p: &String| p.to_ascii_lowercase().ends_with(".zingtheme");
    if !sources.is_empty() && sources.iter().all(theme) {
        with_app(|a| {
            for p in sources {
                a.import_theme_file(p);
            }
        });
        finish.end_now(true);
        return;
    }
    let id = with_app(|a| a.submit_op_from(shell::FileOp::Transfer { sources, dest, mov }, shell::Origin::Normal)).flatten();
    match (id, finish) {
        (Some(id), shell::DropFinish::Async(a)) => shell::async_drop_started(id, a, mov),
        (Some(id), shell::DropFinish::Wait) => {
            pump_until(|| with_app(|a| a.job_ended(id)).unwrap_or(true));
            // 外層的這個訊息（COM 呼叫 Drop）包含了整個等待；等待中的訊息各自受卡頓監看
            exempt_stall();
        }
        (Some(_), shell::DropFinish::Background) => {}
        (None, finish) => finish.end_now(false),
    }
}

fn drop_hover(pt: Option<POINT>) {
    if pt.is_none() {
        with_app(|a| {
            a.drop_hover = None;
            a.drop_tab = None;
            a.spring_hover(None);
            a.invalidate();
        });
    }
}

/// 視窗圖示：執行檔資源中的 ICON 1（zing.rc），依視窗的 DPI 取大小圖示
fn set_window_icons(hwnd: HWND) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let dpi = GetDpiForWindow(hwnd);
        for (metric, which) in [(SM_CXICON, ICON_BIG), (SM_CXSMICON, ICON_SMALL)] {
            let size = GetSystemMetricsForDpi(metric, dpi);
            if let Ok(icon) = LoadImageW(Some(instance.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
    }
}

/// 第一幀之後才做的初始化：OLE（剪貼簿、拖放）、視窗圖示，不影響啟動時間
fn deferred_init(hwnd: HWND) {
    set_window_icons(hwnd);
    // 剪貼簿換掉時取消剪下項目的半透明（cut.rs）；視窗結束時系統自動移除
    unsafe {
        let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(hwnd);
    }
    with_app(|a| {
        a.load_size_cache();
        a.load_folder_views();
        // 效能模式不載入腳本，結果才可重現
        if a.perf.is_none() {
            let n = a.notifier.clone();
            a.scripts.load(&n, a.isolated);
        }
        a.probes_enabled = true;
        // 樹狀列的磁碟機名稱顯示標籤（drives.rs）
        a.query_tree_drives();
        a.invalidate();
        if !a.isolated {
            unsafe {
                SetTimer(Some(hwnd), crate::app::TIMER_INDEX, crate::app::INDEX_POLL_MS, None);
            }
            // 只在程式啟動時的第一個視窗做一次（索引服務的更新會跳出 UAC）
            if a.win.primary {
                a.check_index_version();
                a.startup_update();
                a.clean_nested_archives();
                a.restore_other_windows();
            }
            a.refresh_default_app(a.win.primary);
            if a.first_run {
                a.open_welcome();
            }
        }
    });
    unsafe {
        let _ = OleInitialize(None);
        let target: IDropTarget = DropTarget::new(hwnd, drop_resolve, drop_hover, drop_transfer).into();
        if RegisterDragDrop(hwnd, &target).is_ok() {
            DROP_TARGET.with(|d| *d.borrow_mut() = Some(target));
        }
    }
}

// ---------------------------------------------------------------- 視窗程序

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(r) = shell::handle_menu_msg(msg, wparam, lparam) {
        return r;
    }
    let result = handle(hwnd, msg, wparam, lparam);
    // 模態動作在釋放借用後執行
    if let Some(Some(modal)) = with_app(|a| a.modal.take()) {
        run_modal(hwnd, modal);
    }
    match result {
        Some(r) => r,
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let scale = || unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    let dip = |lp: LPARAM| {
        let (x, y) = lparam_xy(lp);
        let s = scale();
        (x as f32 / s, y as f32 / s)
    };
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut ps);
            }
            with_app(|a| a.frame(crate::view::FrameMode::Defer));
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            Some(LRESULT(0))
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_SIZE => {
            let (w, h) = lparam_xy(lparam);
            with_app(|a| {
                a.gfx.resize(w as u32, h as u32);
                if let Some(e) = a.edit.take() {
                    destroy_edit(e.hwnd);
                }
                a.palette = None;
                a.close_batch();
                a.frame(crate::view::FrameMode::Now);
            });
            Some(LRESULT(0))
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as f32;
            let r = unsafe { &*(lparam.0 as *const RECT) };
            with_app(|a| {
                a.gfx.set_dpi(dpi);
                refresh_edit_style(a);
            });
            unsafe {
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            Some(LRESULT(0))
        }
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            let s = scale();
            info.ptMinTrackSize = POINT { x: (520.0 * s) as i32, y: (320.0 * s) as i32 };
            Some(LRESULT(0))
        }
        WM_MOUSEMOVE => {
            let (x, y) = dip(lparam);
            with_app(|a| a.on_mouse_move(x, y));
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            with_app(|a| a.on_mouse_leave());
            Some(LRESULT(0))
        }
        WM_MOUSEACTIVATE => {
            let left = ((lparam.0 >> 16) as u32) == WM_LBUTTONDOWN;
            let defer = left && unsafe { GetForegroundWindow() } != hwnd && {
                let (x, y) = lparam_xy(LPARAM(unsafe { GetMessagePos() } as isize));
                let (x, y) = screen_to_dip(hwnd, POINT { x, y });
                with_app(|a| a.defers_mouse_activation(x, y)).unwrap_or(false)
            };
            with_app(|a| a.activate_on_release = defer);
            defer.then_some(LRESULT(MA_NOACTIVATE as isize))
        }
        WM_LBUTTONDOWN => {
            let (x, y) = dip(lparam);
            // 點命令面板內部時保留輸入框的焦點
            if !with_app(|a| a.activate_on_release || a.palette_contains(x, y)).unwrap_or(false) {
                focus_main(hwnd);
            }
            with_app(|a| a.on_lbutton_down(x, y));
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if with_app(|a| std::mem::take(&mut a.activate_on_release)).unwrap_or(false) {
                unsafe { let _ = SetForegroundWindow(hwnd); }
                focus_main(hwnd);
            }
            with_app(|a| a.on_lbutton_up());
            Some(LRESULT(0))
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = dip(lparam);
            with_app(|a| a.on_double_click(x, y));
            Some(LRESULT(0))
        }
        WM_RBUTTONUP => {
            let (x, y) = dip(lparam);
            let (px, py) = lparam_xy(lparam);
            let mut pt = POINT { x: px, y: py };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
            }
            focus_main(hwnd);
            with_app(|a| a.on_rbutton_up(x, y, pt));
            Some(LRESULT(0))
        }
        WM_MBUTTONUP => {
            let (x, y) = dip(lparam);
            with_app(|a| a.on_mbutton_up(x, y));
            Some(LRESULT(0))
        }
        WM_XBUTTONUP => {
            // 滑鼠側鍵當成虛擬按鍵（VK_XBUTTON1 = 5、VK_XBUTTON2 = 6），可在設定檔綁定
            let vk = if (wparam.0 >> 16) & 0xFFFF == 1 { 0x05 } else { 0x06 };
            with_app(|a| a.on_key(vk, Mods::current()));
            Some(LRESULT(1))
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            let (px, py) = lparam_xy(lparam);
            let (x, y) = screen_to_dip(hwnd, POINT { x: px, y: py });
            // MK_CONTROL：Ctrl+滾輪調整縮圖大小
            let ctrl = wparam.0 & 0x0008 != 0;
            with_app(|a| a.on_wheel(x, y, delta, ctrl));
            Some(LRESULT(0))
        }
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let vertical = with_app(|a| {
                a.hover == crate::view::Hit::TerminalSplitter || matches!(a.press, Some(crate::app::Press::TermSplit { .. }))
            })
            .unwrap_or(false);
            if vertical {
                unsafe {
                    SetCursor(LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_SIZENS).ok());
                }
                return Some(LRESULT(1));
            }
            let resize = with_app(|a| {
                matches!(
                    a.hover,
                    crate::view::Hit::HeaderEdge(..) | crate::view::Hit::TreeSplitter | crate::view::Hit::PreviewSplitter
                ) || matches!(
                    a.press,
                    Some(
                        crate::app::Press::ColResize { .. }
                            | crate::app::Press::TreeSplit { .. }
                            | crate::app::Press::PreviewSplit { .. }
                    )
                )
            })
            .unwrap_or(false);
            if resize {
                unsafe {
                    SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                }
                return Some(LRESULT(1));
            }
            None
        }
        WM_CAPTURECHANGED => {
            with_app(|a| {
                a.press = None;
                a.activate_on_release = false;
            });
            Some(LRESULT(0))
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            // 單獨按下修飾鍵不處理
            if matches!(vk, 0x10..=0x12) {
                return None;
            }
            match with_app(|a| a.on_key(vk, Mods::current())) {
                Some(true) => Some(LRESULT(0)),
                _ => None,
            }
        }
        // Shift+F10 與選單鍵：由 DefWindowProc 轉成 WM_CONTEXTMENU（lParam = -1），
        // 在按鍵放開後才開選單，避免 F10 放開時把選單關掉
        WM_CONTEXTMENU if lparam.0 == -1 || lparam.0 as u32 == u32::MAX => {
            with_app(|a| a.exec("menu.context"));
            Some(LRESULT(0))
        }
        WM_CHAR => {
            with_app(|a| a.on_char(wparam.0 as u16));
            Some(LRESULT(0))
        }
        // 在清單直接打字篩選時的輸入法：組字視窗放在篩選標籤的文字結尾，候選字視窗避開標籤
        // （輸入框是各自的 EDIT 視窗，輸入法自己會對齊游標）
        WM_IME_STARTCOMPOSITION => {
            with_app(place_ime);
            None
        }
        WM_SYSCHAR => {
            if with_app(|a| std::mem::take(&mut a.suppress_char)).unwrap_or(false) {
                return Some(LRESULT(0));
            }
            None
        }
        WM_APP_NOTIFY => {
            with_app(|a| a.process_notifications());
            Some(LRESULT(0))
        }
        // 輸入框內容改變：依種類處理（edit.rs）
        WM_COMMAND if (wparam.0 >> 16) & 0xFFFF == EN_CHANGE as usize => {
            let edit = HWND(lparam.0 as _);
            let text = edit_text(edit);
            with_app(|a| {
                if !a.batch_text_changed(edit, text.clone()) {
                    a.edit_changed(edit, text);
                }
            });
            Some(LRESULT(0))
        }
        // 主視窗啟用時會蓋到預覽處理常式的視窗（另一條執行緒的頂層視窗）：放回上層（非同步）
        WM_ACTIVATE => {
            // 停用（切到別的視窗、點了預覽窗格）：自繪的下拉選單、右鍵選單跟著關閉（與 Windows 的選單相同）
            if wparam.0 & 0xFFFF == 0 {
                with_app(|a| a.close_menu());
            }
            if wparam.0 & 0xFFFF != 0 {
                with_app(|a| a.preview.host.raise());
                // DefWindowProc 會把焦點設給主視窗，開著的輸入框就失去焦點而關閉（zing 不是前景時開啟輸入框，
                // SetFocus 會先啟用主視窗）：焦點留在輸入框。這時通常正在建立輸入框（App 借用中），所以直接找子視窗
                let edit = unsafe { FindWindowExW(Some(hwnd), None, w!("EDIT"), PCWSTR::null()) };
                if let Ok(edit) = edit {
                    focus_edit(edit);
                    return Some(LRESULT(0));
                }
            }
            None
        }
        WM_APP_BATCH => {
            with_app(|a| a.batch_command(wparam.0, lparam.0));
            Some(LRESULT(0))
        }
        WM_APP_EDIT_DONE => {
            with_app(|a| a.finish_edit(wparam.0 == 1, HWND(lparam.0 as _)));
            Some(LRESULT(0))
        }
        WM_CLIPBOARDUPDATE => {
            with_app(|a| a.on_clipboard_update());
            Some(LRESULT(0))
        }
        WM_APP_DEFERRED_INIT => {
            deferred_init(hwnd);
            Some(LRESULT(0))
        }
        // 另一個 zing 程序轉來要開啟的資料夾（instance.rs）
        WM_COPYDATA => crate::instance::on_copy_data(hwnd, lparam).map(|ok| LRESULT(ok as isize)),
        crate::gfx::WM_APP_GPU_READY => {
            with_app(|a| {
                if a.gfx.adopt_hardware() {
                    a.frame(crate::view::FrameMode::Now);
                }
            });
            Some(LRESULT(0))
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_REFRESH => {
                    with_app(|a| a.on_refresh_timer());
                }
                TIMER_STATUS => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_STATUS);
                    }
                    with_app(|a| a.clear_status());
                }
                TIMER_PERF_GPU => {
                    with_app(crate::perf::after_paint);
                }
                TIMER_SMOKE => crate::smoke::tick(hwnd),
                crate::app::TIMER_THEME_WATCH => {
                    with_app(|a| a.on_theme_watch_timer());
                }
                crate::app::TIMER_UPDATE => {
                    with_app(|a| a.on_update_timer());
                }
                crate::app::TIMER_SESSION => {
                    with_app(|a| a.on_session_timer());
                }
                crate::app::TIMER_SPRING => {
                    with_app(|a| a.spring_fire());
                }
                crate::app::TIMER_SCRIPT_RELOAD => {
                    with_app(|a| a.on_script_reload_timer());
                }
                crate::app::TIMER_PREVIEW_WATCHDOG => {
                    with_app(|a| a.on_preview_watchdog());
                }
                crate::app::TIMER_TREE_REFRESH => {
                    with_app(|a| a.on_tree_refresh_timer());
                }
                crate::app::TIMER_SEARCH => {
                    with_app(|a| a.on_search_timer());
                }
                crate::app::TIMER_TIP => {
                    with_app(|a| a.on_tip_timer());
                }
                crate::app::TIMER_MENU_PREPARE => {
                    with_app(|a| a.on_menu_prepare_timer());
                }
                crate::app::TIMER_KEY_MENU_PREPARE => {
                    with_app(|a| a.on_key_menu_prepare_timer());
                }
                crate::app::TIMER_PREVIEW => {
                    with_app(|a| a.on_preview_timer());
                }
                crate::app::TIMER_INDEX => {
                    with_app(|a| a.poll_index());
                }
                TIMER_JOBS => {
                    with_app(|a| a.jobs_tick());
                }
                // 等待檔案作業取消逾時：直接結束
                TIMER_EXIT => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                TIMER_PERF => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_PERF);
                    }
                    with_app(crate::perf::finish);
                }
                _ => {}
            }
            Some(LRESULT(0))
        }
        WM_SETTINGCHANGE => {
            let changed = if lparam.0 != 0 {
                let s = unsafe { PCWSTR(lparam.0 as *const u16).to_string().unwrap_or_default() };
                s == "ImmersiveColorSet"
            } else {
                false
            };
            if changed {
                with_app(|a| {
                    if a.config.theme.eq_ignore_ascii_case("system") {
                        let (t, _) = crate::settings::resolve_theme("system");
                        a.apply_theme(t);
                    }
                });
            }
            None
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as _);
            let (brush, text, bg) = EDIT_STYLE.with(|s| {
                let s = s.borrow();
                (s.brush, s.text, s.bg)
            });
            unsafe {
                SetTextColor(hdc, text);
                SetBkColor(hdc, bg);
            }
            brush.map(|b| LRESULT(b.0 as isize))
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            if msg == WM_KILLFOCUS {
                with_app(|a| a.leave_cmdbar());
            }
            with_app(|a| a.invalidate());
            None
        }
        // F10 放開：DefWindowProc 會進入（沒有選單列的）選單模式並吞掉下一個按鍵；F10 已由命令列處理。
        // Shift+F10 照常交給 DefWindowProc（轉成 WM_CONTEXTMENU）
        WM_SYSKEYUP if wparam.0 == 0x79 && !Mods::current().shift => Some(LRESULT(0)),
        // 只移動位置不會重繪：一樣記進工作階段
        WM_MOVE => {
            with_app(|a| a.session_maybe_changed());
            None
        }
        // Windows 關機、登出、重新開機：不會收到 WM_CLOSE，在這裡記下工作階段（回傳後程序可能隨時被結束，所以等 Hub 寫完）
        WM_QUERYENDSESSION => {
            with_app(|a| a.save_session());
            None
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                with_app(|a| a.save_session());
                crate::hub::flush(std::time::Duration::from_secs(3));
                exempt_stall();
            }
            Some(LRESULT(0))
        }
        WM_CLOSE => {
            // 已確認結束、等作業停止的視窗（計時器或作業結束時再送 WM_CLOSE）
            if with_app(|a| a.pending_exit).unwrap_or(false) {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Some(LRESULT(0));
            }
            // 最後一個視窗、還有檔案作業：確認後取消它們，隱藏視窗，等作業停止（最多 5 秒）再結束。
            // 還有其他視窗時作業照樣進行（作業佇列介面在每個視窗都看得到，結果送給其他視窗）
            let active = with_app(|a| a.jobs.active()).unwrap_or(0);
            let last = with_app(|a| a.begin_close()).unwrap_or(false);
            if active > 0 && last {
                exempt_stall();
                let text = wide_z(&tr!("還有 {active} 個檔案作業尚未完成，結束 Zing Explore 會取消這些作業。\n\n要結束嗎？", active));
                let answer = unsafe { MessageBoxW(Some(hwnd), PCWSTR(text.as_ptr()), w!("Zing Explore"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) };
                if answer == IDYES {
                    with_app(|a| {
                        a.save_session();
                        a.cancel_all_jobs();
                        a.pending_exit = true;
                    });
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        SetTimer(Some(hwnd), TIMER_EXIT, 5000, None);
                    }
                } else {
                    with_app(|a| a.cancel_close());
                }
                return Some(LRESULT(0));
            }
            with_app(|a| a.save_session());
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            Some(LRESULT(0))
        }
        WM_DESTROY => {
            with_app(|a| {
                // 沒經過 WM_CLOSE 就結束的視窗也要算關閉了
                a.begin_close();
                a.clear_cut();
                crate::hub::unregister(a.win.id);
                a.shell_host.shutdown();
                if let Some(h) = a.shell_windows.take() {
                    h.stop();
                }
            });
            unsafe {
                let _ = RevokeDragDrop(hwnd);
            }
            DROP_TARGET.with(|d| d.borrow_mut().take());
            unsafe { PostQuitMessage(0) };
            Some(LRESULT(0))
        }
        _ => None,
    }
}
