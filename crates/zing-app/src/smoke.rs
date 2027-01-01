//! 自動化 UI 冒煙測試（tools/smoke.ps1 使用）。
//!
//! `zing --smoke-out=結果.json --smoke-dir=測試資料夾 [--smoke-shots=截圖資料夾]`
//!
//! 在程序內直接對視窗送出鍵盤、滑鼠訊息，走與真實輸入相同的視窗程序；修飾鍵用 SetKeyboardState
//! 設定本執行緒的按鍵狀態。不移動真實游標、視窗不搶前景，使用者操作電腦時也能執行。
//! 每一步送出輸入後輪詢 App 狀態與磁碟，逾時即失敗並停止；結束時寫出報告並關閉。
//!
//! `--smoke-showcase=zh-TW|en`：改為產生作品集的截圖（`showcase.rs`，tools/screenshots.ps1）。
//!
//! 測試資料夾由 tools/smoke.ps1 建立。不測右鍵選單、剪貼簿、刪除：會搶前景視窗、
//! 覆蓋使用者的剪貼簿、留東西在資源回收筒。

mod showcase;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use zing_core::path;
use zing_core::folderview::ViewMode;
use zing_core::sort::{SortKey, SortSpec};

/// Lua 冒煙測試用的腳本
const SMOKE_LUA: &str = r#"
--- 冒煙測試命令
function smoke_cmd()
  local names = sel() | map(path.name) | list
  msg("smoke:" .. #names .. ":" .. (names[1] or ""))
end

function smoke_go()
  go(path.join(cwd(), "資料夾A"))
end

function smoke_ask()
  local v = ask("名稱？", "預設")
  msg("答案：" .. tostring(v))
end

function smoke_err()
  error("boom")
end

function smoke_loop()
  while true do end
end

function on_navigate(p)
  msg("nav:" .. path.name(p))
end

-- 型別錯誤的參數傳給 Rust 函式：不可丟錯穿過 Rust（release 會直接結束程序）
function smoke_bad()
  __invoke("nav.refresh", 5, 7)
  __msg({}); __exec(nil); __log(print); __is_dir({})
  msg("bad ok")
end

-- 協程裡的無窮迴圈也受時間上限約束
function smoke_coloop()
  coroutine.wrap(function() while true do end end)()
end

-- 執行外部程式：主控台程式不顯示視窗，wait 取得結束代碼；os.execute、io.popen 的替代版本
function smoke_proc()
  local c = run{ "cmd", "/c", "exit 3", wait = true }
  local _, _, e = os.execute("exit 5")
  local out = io.popen("echo hi"):read("l")
  msg("proc:" .. tostring(c) .. ":" .. tostring(e) .. ":" .. out)
end

-- 選擇資料夾（冒煙測試以 TEST_PICK_FOLDER 代答，不顯示對話方塊）
function smoke_pick()
  msg("pick:" .. tostring(pick_folder("選擇", cwd())))
end

-- 除錯器：在 msg 那一行設中斷點（行號由冒煙測試從這段文字算出）
function smoke_dbg()
  local n = 21
  msg("dbg:" .. n * 2) -- 中斷點
end

-- 全域表設了會報錯的 metatable：Rust 端只做 raw 存取，不受影響
function smoke_strict()
  setmetatable(_G, {
    __index = function(_, k) error("未定義的全域變數：" .. tostring(k), 2) end,
    __newindex = function(_, k) error("禁止新增全域變數：" .. tostring(k), 2) end,
  })
  msg("strict")
end
"#;

/// 冒煙測試的除錯器用戶端：以真的具名管道連到自己（luadebug.rs），依序對話
mod dbg_client {
    use std::io::{Read, Write};
    use std::sync::Mutex;

    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub fn log() -> Vec<String> {
        LOG.lock().unwrap().clone()
    }

    pub fn start() {
        std::thread::spawn(|| {
            if let Err(e) = run() {
                LOG.lock().unwrap().push(format!("錯誤：{e}"));
            }
        });
    }

    fn run() -> std::io::Result<()> {
        let name = crate::luadebug::pipe_name(true);
        let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(&name)?;
        let line = super::SMOKE_LUA[..super::SMOKE_LUA.find("-- 中斷點").unwrap()].matches('\n').count() + 1;
        let file = crate::script::scripts_dir().join("smoke.lua").to_string_lossy().replace('\\', "\\\\");
        let mut buf = Vec::new();
        let mut seq = 0;
        let mut request = |pipe: &mut std::fs::File, cmd: &str, args: &str| -> std::io::Result<()> {
            seq += 1;
            let body = format!(r#"{{"seq":{seq},"type":"request","command":"{cmd}","arguments":{args}}}"#);
            pipe.write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes())
        };
        request(&mut pipe, "initialize", r#"{"adapterID":"zing-lua"}"#)?;
        request(&mut pipe, "attach", "{}")?;
        request(&mut pipe, "setBreakpoints", &format!(r#"{{"source":{{"path":"{file}"}},"breakpoints":[{{"line":{line}}}]}}"#))?;
        request(&mut pipe, "configurationDone", "{}")?;
        until(&mut pipe, &mut buf, |m| m.contains(r#""command":"configurationDone""#))?;
        // 等冒煙測試執行命令後停在中斷點
        until(&mut pipe, &mut buf, |m| m.contains(r#""event":"stopped""#))?;
        request(&mut pipe, "stackTrace", r#"{"threadId":1}"#)?;
        until(&mut pipe, &mut buf, |m| m.contains(r#""command":"stackTrace""#))?;
        request(&mut pipe, "evaluate", r#"{"expression":"n * 2","frameId":1,"context":"repl"}"#)?;
        until(&mut pipe, &mut buf, |m| m.contains(r#""command":"evaluate""#))?;
        request(&mut pipe, "continue", r#"{"threadId":1}"#)?;
        until(&mut pipe, &mut buf, |m| m.contains(r#""command":"continue""#))?;
        request(&mut pipe, "disconnect", "{}")?;
        until(&mut pipe, &mut buf, |m| m.contains(r#""command":"disconnect""#))?;
        Ok(())
    }

    /// 讀取訊息（記錄下來）直到符合條件
    fn until(pipe: &mut std::fs::File, buf: &mut Vec<u8>, done: impl Fn(&str) -> bool) -> std::io::Result<()> {
        loop {
            while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let len: usize = head.trim_start_matches("Content-Length:").trim().parse().unwrap_or(0);
                if buf.len() < end + 4 + len {
                    break;
                }
                let body = String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).to_string();
                buf.drain(..end + 4 + len);
                let hit = done(&body);
                LOG.lock().unwrap().push(body);
                if hit {
                    return Ok(());
                }
            }
            let mut chunk = [0u8; 4096];
            let n = pipe.read(&mut chunk)?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }
}

/// 狀態列目前的訊息
fn status(a: &App) -> Option<String> {
    a.status.as_ref().map(|s| s.0.clone())
}

/// 1×1 的 PNG（資料夾封面、外部命令產生器的測試圖）
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01,
    0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41,
    0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];
use zing_core::theme::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, POINTL, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, SetKeyboardState, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_HOME,
    VK_LEFT, VK_MENU, VK_OEM_5, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, ICON_BIG, KillTimer, SendMessageW, SetTimer, WM_ACTIVATE, WM_CHAR, WM_COPYDATA, WM_GETICON, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETTEXT, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONUP,
};

use crate::app::{App, EditKind, Focus, TIMER_SMOKE};
use crate::model::Probe;
use crate::window::with_app;

pub struct Smoke {
    out: PathBuf,
    dir: String,
    shots: Option<PathBuf>,
    /// 作品集的截圖（介面語言）
    showcase: Option<zing_core::i18n::Lang>,
}

impl Smoke {
    pub fn from_args(args: &[String]) -> Option<Self> {
        let get = |k: &str| args.iter().find_map(|a| a.strip_prefix(&format!("--{k}=")).map(String::from));
        let smoke = Self {
            out: PathBuf::from(get("smoke-out")?),
            dir: path::normalize(&get("smoke-dir")?),
            shots: get("smoke-shots").map(PathBuf::from),
            showcase: get("smoke-showcase").and_then(|l| zing_core::i18n::Lang::parse(&l)),
        };
        RUNNING.store(true, std::sync::atomic::Ordering::Relaxed);
        Some(smoke)
    }

    pub fn dir(&self) -> &str {
        &self.dir
    }
}

/// 這個程序在跑冒煙測試（所有視窗）
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn running() -> bool {
    RUNNING.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------- 驅動

type Act = Box<dyn FnOnce(&mut Ctx)>;
type Check = Box<dyn FnMut(&mut Ctx, &mut App) -> Result<(), String>>;

struct Step {
    name: String,
    act: Option<Act>,
    check: Check,
    timeout: Duration,
    /// 這一步故意觸發的錯誤，不算狀態列錯誤
    expect_error: bool,
}

impl Step {
    fn expect_error(mut self) -> Self {
        self.expect_error = true;
        self
    }

    /// 檔案作業、Shell 拖放：給比較長的時間
    fn slow(mut self) -> Self {
        self.timeout = Duration::from_secs(10);
        self
    }
}

fn step(
    name: &str,
    act: impl FnOnce(&mut Ctx) + 'static,
    check: impl FnMut(&mut Ctx, &mut App) -> Result<(), String> + 'static,
) -> Step {
    Step {
        name: name.into(),
        act: Some(Box::new(act)),
        check: Box::new(check),
        timeout: Duration::from_secs(4),
        expect_error: false,
    }
}

/// 步驟之間共用的資料
struct Ctx {
    hwnd: HWND,
    dir: String,
    shots: Option<PathBuf>,
    /// 截圖的平均亮度（名稱, 0–255）
    luma: Vec<(String, f64)>,
    started: Instant,
    /// 數值型的觀察結果（拖放時的解析次數等）
    notes: Vec<(&'static str, String)>,
}

impl Ctx {
    fn sub(&self, name: &str) -> String {
        path::join(&self.dir, name)
    }

    fn note(&self, key: &str) -> Option<&str> {
        self.notes.iter().rev().find(|(k, _)| *k == key).map(|(_, v)| v.as_str())
    }
}

struct Driver {
    ctx: Ctx,
    out: PathBuf,
    steps: VecDeque<Step>,
    results: Vec<(String, bool, f64, String)>,
    /// 執行期間狀態列出現過的錯誤
    errors: Vec<String>,
    last_status: String,
    /// 防呆回報（I/O、卡頓），附上當時進行中的步驟
    violations: Vec<String>,
    /// 上一個計時器週期處理的步驟（卡頓是在訊息處理完後才回報的）
    last_step: String,
    /// 測試開始前使用者的剪貼簿
    clip: ClipBackup,
    /// 已回報過 zing 變成前景視窗（只回報第一次，即造成的那一步）
    took_foreground: bool,
}

thread_local! {
    static DRIVER: RefCell<Option<Driver>> = const { RefCell::new(None) };
}

pub fn start(hwnd: HWND, smoke: Smoke) {
    let ctx = Ctx {
        hwnd,
        dir: smoke.dir,
        shots: smoke.shots,
        luma: Vec::new(),
        started: Instant::now(),
        notes: Vec::new(),
    };
    crate::window::TEST_NO_HISTORY.store(true, std::sync::atomic::Ordering::Relaxed);
    // 不搶前景：zing 由前景程序（終端機）啟動，有前景權限；模擬的點擊、輸入框的 SetFocus 會啟用視窗而變成前景，
    // 之後使用者點別的視窗時輸入框失去焦點而關閉（步驟偶發失敗），打的字也會進到測試中的 zing。
    // 鎖住後使用者按 Alt 或點視窗時系統會自動解除
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::LockSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::LSFW_LOCK);
    }
    let clip = harness_io(clip_backup);
    let driver = Driver {
        clip,
        steps: match smoke.showcase {
            Some(lang) => showcase::steps(&ctx, lang),
            None => steps(&ctx),
        }
        .into(),
        ctx,
        out: smoke.out,
        results: Vec::new(),
        errors: Vec::new(),
        last_status: String::new(),
        violations: Vec::new(),
        last_step: String::new(),
        took_foreground: false,
    };
    DRIVER.with(|d| *d.borrow_mut() = Some(driver));
    unsafe { SetTimer(Some(hwnd), TIMER_SMOKE, 10, None) };
}

/// 計時器呼叫（不在 App 借用中）。動作會同步送出視窗訊息，期間若有巢狀的計時器訊息就略過。
pub fn tick(hwnd: HWND) {
    let Some(mut d) = DRIVER.with(|d| d.borrow_mut().take()) else { return };
    if d.advance() {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_SMOKE);
        }
        d.finish();
        crate::window::close(hwnd);
    } else {
        DRIVER.with(|x| *x.borrow_mut() = Some(d));
    }
}

impl Driver {
    /// 推進一步；全部完成或失敗時回傳 true
    fn advance(&mut self) -> bool {
        for v in zing_core::guard::take_violations() {
            self.violations.push(format!("{v}（步驟：{}）", self.last_step));
        }
        if let Some(step) = self.steps.front() {
            self.last_step.clone_from(&step.name);
        }
        let Some(step) = self.steps.front_mut() else { return true };
        if let Some(act) = step.act.take() {
            // 動作與檢查分在不同的計時器週期，讓動作引發的訊息（繪製、背景結果）先處理
            self.ctx.started = Instant::now();
            act(&mut self.ctx);
            return false;
        }
        let ctx = &mut self.ctx;
        let (errors, last) = (&mut self.errors, &mut self.last_status);
        let expect_error = step.expect_error;
        let r = {
            // 檢查會讀磁碟、寫截圖；被測的程式碼在動作中執行，不受影響。
            // 測試資料夾、截圖可能在慢的硬碟上：檢查花的時間不算 UI 停頓（動作仍受卡頓監看）
            let _allow = zing_core::guard::allow_io("冒煙測試的驗證");
            crate::window::exclude_from_stall(|| with_app(|a| {
                if let Some((text, true, _)) = &a.status
                    && text != last
                {
                    *last = text.clone();
                    if !expect_error {
                        errors.push(text.clone());
                    }
                }
                (step.check)(ctx, a)
            }))
        };
        let elapsed = ctx.started.elapsed();
        let ms = elapsed.as_secs_f64() * 1000.0;
        match r {
            Some(Ok(())) => {
                if !self.took_foreground && foreground_is_zing() {
                    self.took_foreground = true;
                    self.violations.push(format!("zing 變成前景視窗，冒煙測試不可搶前景（步驟：{}）", step.name));
                }
                self.results.push((step.name.clone(), true, ms, String::new()));
                self.steps.pop_front();
                self.steps.is_empty()
            }
            Some(Err(why)) if elapsed > step.timeout => {
                self.results.push((step.name.clone(), false, ms, why));
                true
            }
            _ => false,
        }
    }

    fn finish(mut self) {
        let _allow = zing_core::guard::allow_io("冒煙測試寫出報告");
        // 還原使用者的剪貼簿：剪貼簿上還是測試寫入的內容（帶測試標記）才還原，不論中途有沒有步驟失敗；
        // 沒有標記但已改變表示使用者自己複製了東西，不動
        let ours = unsafe { IsClipboardFormatAvailable(crate::window::test_clipboard_format()) }.is_ok();
        let restored = if ours {
            if harness_io(|| clip_restore(self.ctx.hwnd, &self.clip)) { "restored" } else { "restore_failed" }
        } else if unsafe { GetClipboardSequenceNumber() } == self.clip.seq {
            "untouched"
        } else {
            "changed_by_user"
        };
        self.ctx.notes.push(("clipboard", restored.into()));
        if restored == "restore_failed" {
            self.errors.push("無法還原使用者的剪貼簿（Win+V 的剪貼簿歷程中仍有原本的內容）".into());
        }
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
        let list = |v: &[String]| v.iter().map(|s| format!("\"{}\"", esc(s))).collect::<Vec<_>>().join(", ");
        let mut violations = self.violations.clone();
        violations.extend(zing_core::guard::take_violations());
        let skipped: Vec<String> = self.steps.iter().skip(1).map(|s| s.name.clone()).collect();
        let ok = self.steps.is_empty() && self.errors.is_empty() && violations.is_empty();
        let steps: Vec<String> = self
            .results
            .iter()
            .map(|(name, ok, ms, why)| {
                format!("    {{ \"name\": \"{}\", \"ok\": {ok}, \"ms\": {ms:.1}, \"detail\": \"{}\" }}", esc(name), esc(why))
            })
            .collect();
        let notes: Vec<String> = self.ctx.notes.iter().map(|(k, v)| format!("\"{k}\": \"{}\"", esc(v))).collect();
        let json = format!(
            "{{\n  \"ok\": {ok},\n  \"steps\": [\n{}\n  ],\n  \"notes\": {{ {} }},\n  \"not_run\": [{}],\n  \"status_errors\": [{}],\n  \"guard_violations\": [{}]\n}}\n",
            steps.join(",\n"),
            notes.join(", "),
            list(&skipped),
            list(&self.errors),
            list(&violations),
        );
        let _ = harness_io(|| std::fs::write(&self.out, json));
    }
}

// ---------------------------------------------------------------- 使用者的剪貼簿

/// 測試開始前的剪貼簿：每個能以記憶體區塊複製的格式（文字、檔案清單、DIB 圖片、HTML…）
struct ClipBackup {
    formats: Vec<(u32, Vec<u8>)>,
    /// 備份時的序號
    seq: u32,
}

/// GDI 控制代碼等不是記憶體區塊的格式：無法複製（點陣圖另有 CF_DIB 可以還原）
fn clip_skip(f: u32) -> bool {
    matches!(f, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E) || (0x300..=0x3FF).contains(&f)
}

/// 開啟剪貼簿（別的程式正開著時稍候重試）
fn clip_open(owner: Option<HWND>) -> bool {
    for _ in 0..20 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn clip_backup() -> ClipBackup {
    let mut formats = Vec::new();
    let seq = unsafe { GetClipboardSequenceNumber() };
    if !clip_open(None) {
        return ClipBackup { formats, seq };
    }
    let ours = crate::window::test_clipboard_format();
    unsafe {
        let mut f = 0;
        loop {
            f = EnumClipboardFormats(f);
            if f == 0 {
                break;
            }
            if clip_skip(f) || f == ours {
                continue;
            }
            let Ok(h) = GetClipboardData(f) else { continue };
            let mem = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u8;
            if p.is_null() {
                continue;
            }
            formats.push((f, std::slice::from_raw_parts(p, GlobalSize(mem)).to_vec()));
            let _ = GlobalUnlock(mem);
        }
        let _ = CloseClipboard();
    }
    ClipBackup { formats, seq }
}

/// 放回備份的內容（不再進入剪貼簿歷程：原本的內容已經在歷程裡）
fn clip_restore(owner: HWND, b: &ClipBackup) -> bool {
    if !clip_open(Some(owner)) {
        return false;
    }
    unsafe {
        let ok = EmptyClipboard().is_ok();
        for (f, data) in &b.formats {
            let _ = crate::window::put_clipboard(*f, data);
        }
        if !b.formats.is_empty() {
            crate::window::mark_no_history();
        }
        let _ = CloseClipboard();
        ok
    }
}

// ---------------------------------------------------------------- 送出輸入

fn send(h: HWND, msg: u32, w: usize, l: isize) {
    unsafe {
        SendMessageW(h, msg, Some(WPARAM(w)), Some(LPARAM(l)));
    }
}

/// 在指定的修飾鍵狀態下執行（"c" Ctrl、"s" Shift、"a" Alt），結束後還原
fn with_mods(mods: &str, f: impl FnOnce()) {
    unsafe {
        let mut saved = [0u8; 256];
        let _ = GetKeyboardState(&mut saved);
        let mut state = saved;
        for (c, vk) in [('c', VK_CONTROL), ('s', VK_SHIFT), ('a', VK_MENU)] {
            state[vk.0 as usize] = if mods.contains(c) { 0x80 } else { 0 };
        }
        let _ = SetKeyboardState(&state);
        f();
        let _ = SetKeyboardState(&saved);
    }
}

/// 設定執行緒鍵盤狀態中的一個鍵（跨越多個訊息按住修飾鍵）
fn set_key(vk: VIRTUAL_KEY, down: bool) {
    unsafe {
        let mut state = [0u8; 256];
        let _ = GetKeyboardState(&mut state);
        state[vk.0 as usize] = if down { 0x80 } else { 0 };
        let _ = SetKeyboardState(&state);
    }
}

/// TranslateMessage 會為這個按鍵產生的字元
fn key_char(vk: u16, mods: &str) -> Option<u16> {
    let ctrl = mods.contains('c');
    match vk {
        0x41..=0x5A if ctrl => Some(vk - 0x40),
        0x41..=0x5A if mods.contains('s') => Some(vk),
        0x41..=0x5A => Some(vk + 0x20),
        0x08 | 0x0D | 0x1B if !ctrl => Some(vk),
        0x09 | 0x20 if !ctrl => Some(vk),
        _ => None,
    }
}

/// 按下並放開一個鍵，連同它產生的字元訊息
fn key_to(h: HWND, mods: &str, vk: VIRTUAL_KEY) {
    let alt = mods.contains('a');
    let l = 1 | if alt { 1 << 29 } else { 0 };
    with_mods(mods, || {
        send(h, if alt { WM_SYSKEYDOWN } else { WM_KEYDOWN }, vk.0 as usize, l);
        if let Some(ch) = key_char(vk.0, mods) {
            send(h, if alt { WM_SYSCHAR } else { WM_CHAR }, ch as usize, l);
        }
        send(h, if alt { WM_SYSKEYUP } else { WM_KEYUP }, vk.0 as usize, l | (3 << 30));
    });
}

fn key(ctx: &Ctx, mods: &str, vk: VIRTUAL_KEY) {
    key_to(ctx.hwnd, mods, vk);
}

/// 問其他視窗（hub 轉送）目前的（主題, 我的最愛）；沒有回答時是 None
fn probe_others(a: &App) -> Option<crate::hub::Probe> {
    let (tx, rx) = std::sync::mpsc::channel();
    crate::hub::broadcast(a.win.id, crate::hub::Shared::Probe(tx));
    rx.recv_timeout(Duration::from_millis(50)).ok()
}

fn close_other_windows(c: &Ctx) {
    for (h, _) in other_windows(c.hwnd) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(h), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn tab_total(a: &App) -> usize {
    a.panes.iter().map(|p| p.tabs.len()).sum()
}

/// 另一個視窗分頁列的最右邊（那個視窗自己回報的：位置、大小可能與這個視窗不同），換成這個視窗的用戶區座標（DIP）
fn point_over_other_strip(main: HWND) -> Option<(f32, f32)> {
    let (tx, rx) = std::sync::mpsc::channel();
    with_app(|a| crate::hub::broadcast(a.win.id, crate::hub::Shared::Probe(tx)));
    // 等另一個視窗的執行緒回答：測試工具自己的等待，不算 UI 停頓
    let (x, y) = crate::window::exclude_from_stall(|| rx.recv_timeout(Duration::from_secs(2)).ok())?.strip_end?;
    let mut pt = POINT { x, y };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(main, &mut pt);
    }
    let sc = scale(main);
    Some((pt.x as f32 / sc, pt.y as f32 / sc))
}

/// 這個程序的其他 zing 視窗（多視窗）：(視窗, 標題)
fn other_windows(main: HWND) -> Vec<(HWND, String)> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowTextW, GetWindowThreadProcessId};
    let mut out = Vec::new();
    let mut after: Option<HWND> = None;
    while let Ok(h) = unsafe { FindWindowExW(None, after, windows::core::w!("zing.main"), windows::core::PCWSTR::null()) } {
        after = Some(h);
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if h == main || pid != std::process::id() {
            continue;
        }
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
        out.push((h, String::from_utf16_lossy(&buf[..n])));
    }
    out
}

fn letter(c: char) -> VIRTUAL_KEY {
    VIRTUAL_KEY(c.to_ascii_uppercase() as u16)
}

fn type_to(h: HWND, text: &str) {
    for u in text.encode_utf16() {
        send(h, WM_CHAR, u as usize, 1);
    }
}

/// 系統磁碟機的根目錄（`C:\\`）
fn system_root() -> String {
    format!("{}\\", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()))
}

/// 目前的編輯框（重新命名、網址列）
fn edit_hwnd() -> Option<HWND> {
    with_app(|a| a.edit.as_ref().map(|e| e.hwnd)).flatten()
}

/// 縮圖檢視的重新命名框：垂直置中在焦點格子的檔名第一行、水平置中在檔名區、不超出檔名區；回傳輸入框的寬度（DIP）
fn thumb_rename_centered(c: &Ctx, a: &App) -> Result<f32, String> {
    let e = a.edit.as_ref().filter(|e| matches!(e.kind, EditKind::Rename { .. })).ok_or("重新命名框沒有開啟")?;
    let s = a.gfx.scale();
    let mut r = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(e.hwnd, &mut r);
        let mut pt = [POINT { x: r.left, y: r.top }, POINT { x: r.right, y: r.bottom }];
        windows::Win32::Graphics::Gdi::MapWindowPoints(None, Some(c.hwnd), &mut pt);
        r = RECT { left: pt[0].x, top: pt[0].y, right: pt[1].x, bottom: pt[1].y };
    }
    let (el, et, er, eb) = (r.left as f32 / s, r.top as f32 / s, r.right as f32 / s, r.bottom as f32 / s);
    let p = a.active_pane;
    let pl = a.layout.panes.get(p).ok_or("沒有窗格")?;
    let g = a.grid(p, pl.list).ok_or("不是縮圖檢視")?;
    let t = a.tab();
    let cap = g.caption(g.cell(t.focus));
    let (cl, ct) = (pl.list.l + cap.x, pl.list.t + cap.y - t.scroll);
    let (cr, cb) = (cl + cap.w, ct + g.line_h);
    let off_y = (et + eb) / 2.0 - (ct + cb) / 2.0;
    let off_x = (el + er) / 2.0 - (cl + cr) / 2.0;
    if off_y.abs() > 3.0 || off_x.abs() > 3.0 || el < cl - 2.0 || er > cr + 2.0 {
        return Err(format!("輸入框 ({el:.0},{et:.0})-({er:.0},{eb:.0})，檔名第一行 ({cl:.0},{ct:.0})-({cr:.0},{cb:.0})"));
    }
    Ok(er - el)
}

/// 在編輯框輸入文字後按 Enter
fn edit_commit(text: &str) {
    if let Some(e) = edit_hwnd() {
        type_to(e, text);
        key_to(e, "", VK_RETURN);
    }
}

fn scale(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }
}

/// 用戶區 DIP 座標 → 滑鼠訊息的 lParam
fn mouse_lparam(h: HWND, (x, y): (f32, f32)) -> isize {
    let s = scale(h);
    let (px, py) = ((x * s).round() as i32, (y * s).round() as i32);
    ((py as u16 as isize) << 16) | px as u16 as isize
}

fn screen_point(h: HWND, (x, y): (f32, f32)) -> POINT {
    let s = scale(h);
    let mut pt = POINT { x: (x * s).round() as i32, y: (y * s).round() as i32 };
    unsafe {
        let _ = ClientToScreen(h, &mut pt);
    }
    pt
}

fn mk(mods: &str) -> usize {
    if mods.contains('c') { MK_CONTROL.0 as usize } else { 0 }
}

fn click(ctx: &Ctx, mods: &str, at: Option<(f32, f32)>) {
    let Some(at) = at else { return };
    let (h, l) = (ctx.hwnd, mouse_lparam(ctx.hwnd, at));
    with_mods(mods, || {
        send(h, WM_MOUSEMOVE, mk(mods), l);
        send(h, WM_LBUTTONDOWN, mk(mods) | MK_LBUTTON.0 as usize, l);
        send(h, WM_LBUTTONUP, mk(mods), l);
    });
}

/// 按住左鍵從 `from` 拖到 `to` 再放開
fn drag(ctx: &Ctx, from: Option<(f32, f32)>, to: Option<(f32, f32)>) {
    let (Some(from), Some(to)) = (from, to) else { return };
    let h = ctx.hwnd;
    send(h, WM_MOUSEMOVE, 0, mouse_lparam(h, from));
    send(h, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, mouse_lparam(h, from));
    send(h, WM_MOUSEMOVE, MK_LBUTTON.0 as usize, mouse_lparam(h, to));
    send(h, WM_LBUTTONUP, 0, mouse_lparam(h, to));
}

fn right_click(ctx: &Ctx, at: Option<(f32, f32)>) {
    let Some(at) = at else { return };
    let (h, l) = (ctx.hwnd, mouse_lparam(ctx.hwnd, at));
    send(h, WM_MOUSEMOVE, 0, l);
    send(h, WM_RBUTTONDOWN, MK_RBUTTON.0 as usize, l);
    send(h, WM_RBUTTONUP, 0, l);
}

fn hover_at(ctx: &Ctx, at: Option<(f32, f32)>) {
    let Some(at) = at else { return };
    send(ctx.hwnd, WM_MOUSEMOVE, 0, mouse_lparam(ctx.hwnd, at));
}

/// 命令列上某個命令的按鈕中心
fn bar_button_pos(cmd: &str) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let bl = a.layout.cmdbar.as_ref()?;
        let (_, r, _) = bl.buttons.iter().find(|(i, _, _)| a.config.cmdbar[*i].cmd == cmd)?;
        Some(((r.l + r.r) / 2.0, (r.t + r.b) / 2.0))
    })
    .flatten()
}

/// 新版本橫幅第 k 個目標（按鈕，最後可能是 ✕）的中心
fn banner_pos(k: usize) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        a.layout.banner.as_ref()?.targets.get(k).copied().map(mid)
    })
    .flatten()
}

/// 開啟中的選單第一層第 `i` 個項目的中心
fn menu_index_pos(i: usize) -> Option<(f32, f32)> {
    let label = with_app(|a| a.menu.as_ref()?.levels.first()?.items.get(i).map(|it| it.label.clone())).flatten()?;
    menu_item_pos(0, &label)
}

/// 開啟中的選單第 `level` 層、名稱為 `label` 的項目中心
fn menu_item_pos(level: usize, label: &str) -> Option<(f32, f32)> {
    with_app(|a| {
        let m = a.menu.as_ref()?;
        let lv = m.levels.get(level)?;
        let i = lv.items.iter().position(|it| it.label == label)?;
        let mut y = lv.rect.t + 4.0;
        for it in &lv.items[..i] {
            y += if it.separator { 9.0 } else { (a.row_h() + 4.0).max(26.0) };
        }
        Some(((lv.rect.l + lv.rect.r) / 2.0, y + (a.row_h() + 4.0).max(26.0) / 2.0))
    })
    .flatten()
}

/// 快速鍵面板中某個命令的列，`part` 從該列的各部分中選一個點
fn keys_pos(cmd: &str, part: usize) -> Option<(f32, f32)> {
    use crate::keyspanel::Row;
    with_app(|a| {
        a.layout = a.compute_layout();
        let k = a.keys_rows().iter().position(|r| matches!(r, Row::Cmd(c, _) if c == cmd))?;
        let r = a.side_reveal(k)?;
        let (_, p) = a.key_parts(cmd, r).into_iter().find(|(i, _)| *i == part)?;
        Some(((p.l + p.r) / 2.0, (p.t + p.b) / 2.0))
    })
    .flatten()
}

/// 快速鍵面板：衝突列或搜尋列的部分
fn keys_special_pos(conflict: bool, part: usize) -> Option<(f32, f32)> {
    use crate::keyspanel::Row;
    with_app(|a| {
        a.layout = a.compute_layout();
        let panel = a.layout.side_panel?;
        let (_, list, _, _) = a.keys_layout(panel);
        let scroll = a.keys_panel()?.scroll;
        let r = if conflict {
            let k = a.keys_rows().iter().position(|r| *r == Row::Conflict)?;
            a.conflict_parts(a.keys_row_rect(list, k, scroll))[part]
        } else {
            a.search_parts(a.keys_row_rect(list, 0, scroll))[part]
        };
        Some(((r.l + r.r) / 2.0, (r.t + r.b) / 2.0))
    })
    .flatten()
}

fn keys_button_pos(k: usize) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let (_, _, _, b) = a.keys_layout(a.layout.side_panel?);
        Some(((b[k].l + b[k].r) / 2.0, (b[k].t + b[k].b) / 2.0))
    })
    .flatten()
}

/// 自訂命令列面板中可加入的命令（`avail`）或命令列上的按鈕的列，`part` 為 None 時是整列
fn bar_edit_pos(cmd: &str, avail: bool, part: Option<usize>) -> Option<(f32, f32)> {
    use crate::cmdbaredit::Row;
    with_app(|a| {
        a.layout = a.compute_layout();
        let rows = a.cmdbar_edit_rows();
        let k = rows.iter().position(|r| match r {
            Row::Avail(c, _) => avail && c == cmd,
            Row::Item(i) => !avail && a.config.cmdbar[*i].cmd == cmd,
            _ => false,
        })?;
        let r = a.side_reveal(k)?;
        let p = match part {
            Some(p) => a.bar_parts(&rows[k], r)[p],
            None => crate::gfx::Rect::new(r.l + 60.0, r.t, r.l + 80.0, r.b),
        };
        Some(((p.l + p.r) / 2.0, (p.t + p.b) / 2.0))
    })
    .flatten()
}

fn double_click(ctx: &Ctx, at: Option<(f32, f32)>) {
    let Some(at) = at else { return };
    let (h, l) = (ctx.hwnd, mouse_lparam(ctx.hwnd, at));
    send(h, WM_MOUSEMOVE, 0, l);
    send(h, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, l);
    send(h, WM_LBUTTONUP, 0, l);
    send(h, WM_LBUTTONDBLCLK, MK_LBUTTON.0 as usize, l);
    send(h, WM_LBUTTONUP, 0, l);
}

/// Ctrl+滾輪（wParam 帶 MK_CONTROL）
fn ctrl_wheel(ctx: &Ctx, at: Option<(f32, f32)>, delta: i16) {
    let Some(at) = at else { return };
    let pt = screen_point(ctx.hwnd, at);
    let l = ((pt.y as u16 as isize) << 16) | pt.x as u16 as isize;
    send(ctx.hwnd, WM_MOUSEWHEEL, ((delta as u16 as usize) << 16) | MK_CONTROL.0 as usize, l);
}

fn wheel(ctx: &Ctx, at: Option<(f32, f32)>, delta: i16) {
    let Some(at) = at else { return };
    let pt = screen_point(ctx.hwnd, at);
    let l = ((pt.y as u16 as isize) << 16) | pt.x as u16 as isize;
    send(ctx.hwnd, WM_MOUSEWHEEL, (delta as u16 as usize) << 16, l);
}

// ---------------------------------------------------------------- 讀取畫面位置與狀態

/// 使用中窗格某個項目所在列的中心（DIP）
fn row_pos(name: &str) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let p = a.active_pane;
        let pl = &a.layout.panes[p];
        let t = a.panes[p].tab();
        let i = t.find_view(name)?;
        let r = a.item_rect(p, i)?;
        // 清單點名稱欄；縮圖點格子中央
        if a.grid(p, pl.list).is_some() {
            Some(((r.l + r.r) / 2.0, (r.t + r.b) / 2.0))
        } else {
            Some((pl.cols[0].0 + 40.0, (r.t + r.b) / 2.0))
        }
    })
    .flatten()
}

fn header_pos(col: usize) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let pl = &a.layout.panes[a.active_pane];
        (pl.cols[col].0 + 30.0, (pl.header.t + pl.header.b) / 2.0)
    })
}

/// 命令面板第 `i` 個可見列的中心
fn palette_row_pos(i: usize) -> Option<(f32, f32)> {
    with_app(|a| a.palette_layout().and_then(|l| l.rows.get(i).map(|r| (r.l + 40.0, (r.t + r.b) / 2.0)))).flatten()
}

/// 命令面板目前排第一的命令
fn palette_top(a: &App) -> Option<String> {
    let p = a.palette.as_ref()?;
    p.matches.first().map(|&k| p.entries[k].cmd.clone())
}

fn palette_open(a: &App) -> Result<(), String> {
    match (&a.palette, &a.edit) {
        (Some(_), Some(e)) if matches!(e.kind, EditKind::Palette) => Ok(()),
        _ => Err(edit_missing("命令面板沒有開啟", a)),
    }
}

/// 前景視窗是不是這個程序的（冒煙測試不可搶前景：使用者點別的視窗時，zing 的輸入框會因失去焦點而關閉）
fn foreground_is_zing() -> bool {
    let mut pid = 0;
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow(), Some(&mut pid)) };
    pid == std::process::id()
}

/// 輸入框該出現卻沒有時的訊息：附上最後一次輸入框失去焦點的情形（焦點去了哪裡、前景視窗）
fn edit_missing(what: &str, a: &App) -> String {
    format!("{what}（輸入框：{}；最後一次失去焦點：{}）", if a.edit.is_some() { "有" } else { "無" }, crate::window::last_edit_blur())
}

fn palette_closed(a: &App) -> Result<(), String> {
    if a.palette.is_some() || a.edit.is_some() { Err("命令面板沒有關閉".into()) } else { Ok(()) }
}

/// 在命令面板的輸入框按鍵
fn palette_key(vk: VIRTUAL_KEY) {
    palette_key_mods("", vk);
}

fn palette_key_mods(mods: &str, vk: VIRTUAL_KEY) {
    if let Some(e) = edit_hwnd() {
        key_to(e, mods, vk);
    }
}

/// 預覽處理常式的視窗是否顯示（另一條執行緒的視窗，IsWindowVisible 不會等待它）
fn host_visible(a: &App, want: bool) -> Result<(), String> {
    let visible = a.preview.host.window().is_some_and(|h| unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) }.as_bool());
    expect("主機視窗顯示", visible, want)
}

/// 主題編輯面板中某一列的位置（先捲進可見範圍）；`pick` 從這一列的各個位置中選一個點
fn theme_pos(want: crate::themepanel::Row, pick: impl Fn(&crate::themepanel::RowRects) -> (f32, f32)) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let k = a.theme_rows().iter().position(|r| *r == want)?;
        a.side_reveal(k)?;
        let list = a.theme_panel_layout(a.layout.side_panel?).list;
        Some(pick(&a.theme_row_rects(list, k, a.side_scroll())))
    })
    .flatten()
}

/// 主題編輯器某個欄位標題右側 ⓘ 的中心
fn theme_info_pos(label: &str) -> Option<(f32, f32)> {
    let want = crate::themepanel::Row::Field(theme_field(label));
    theme_pos(want, |_| (0.0, 0.0))?;
    with_app(|a| {
        let k = a.theme_rows().iter().position(|r| *r == want)?;
        a.info_tip(crate::info::InfoAt::Theme(k)).map(|(_, r)| mid(r))
    })
    .flatten()
}

/// 設定頁某個設定標題右側 ⓘ 的中心
fn settings_info_pos(kind: zing_core::prefs::Kind) -> Option<(f32, f32)> {
    let i = zing_core::prefs::PREFS.iter().position(|p| p.kind == kind)?;
    settings_pos(crate::prefspage::Row::Field(i), false)?;
    with_app(|a| {
        let k = a.settings_page()?.rows().iter().position(|r| *r == crate::prefspage::Row::Field(i))?;
        a.info_tip(crate::info::InfoAt::Settings(k)).map(|(_, r)| mid(r))
    })
    .flatten()
}

/// 截圖用：不送滑鼠訊息（不會收到 WM_MOUSELEAVE），直接把游標所在設成 ⓘ 並顯示提示
fn show_info(a: &mut App, at: crate::info::InfoAt) {
    a.layout = a.compute_layout();
    let hit = crate::view::Hit::Info(at);
    a.update_tip(&hit);
    a.hover = hit;
    a.on_tip_timer();
}

/// 截圖 `name`，提示被真實游標補送的 WM_MOUSEMOVE 換掉時重新設定、等下一輪
fn info_screenshot(c: &mut Ctx, a: &mut App, at: crate::info::InfoAt, name: &str) -> Result<(), String> {
    if !a.tip.as_ref().is_some_and(|t| t.shown && t.hit == crate::view::Hit::Info(at)) {
        show_info(a, at);
        return Err("提示被游標換掉，重新設定".into());
    }
    screenshot(c, name)
}

fn settings_info_at(a: &App, kind: zing_core::prefs::Kind) -> crate::info::InfoAt {
    let i = zing_core::prefs::PREFS.iter().position(|p| p.kind == kind).unwrap_or(0);
    let k = a.settings_page().and_then(|p| p.rows().iter().position(|r| *r == crate::prefspage::Row::Field(i))).unwrap_or(0);
    crate::info::InfoAt::Settings(k)
}

/// 目前顯示的提示文字（沒有顯示時是空字串）
fn shown_tip() -> String {
    with_app(|a| a.tip.as_ref().filter(|t| t.shown).map(|t| t.text.joined())).flatten().unwrap_or_default()
}

fn theme_field(label: &str) -> usize {
    zing_core::theme::FIELDS.iter().position(|f| f.label == label).expect("沒有這個欄位")
}

/// 第 `p` 個窗格第 `t` 個分頁的位置：`at` 是左右的比例（0.5 為中心）
fn tab_pos(p: usize, t: usize, at: f32) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let r = *a.layout.panes.get(p)?.tabs.get(t)?;
        Some((r.l + (r.r - r.l) * at, (r.t + r.b) / 2.0))
    })
    .flatten()
}

/// 使用中窗格的分頁 id（依順序）與使用中的分頁
fn tab_ids(a: &App) -> (Vec<crate::services::TabId>, usize) {
    let pane = &a.panes[a.active_pane];
    (pane.tabs.iter().map(|t| t.id).collect(), pane.active)
}

fn mid(r: crate::gfx::Rect) -> (f32, f32) {
    ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0)
}

/// 主題編輯面板中某欄位的位置：`value` 為 true 時是數值處（色碼、選單、數字），否則是名稱處
fn theme_row_pos(label: &str, value: bool) -> Option<(f32, f32)> {
    let i = theme_field(label);
    theme_pos(crate::themepanel::Row::Field(i), move |r| {
        let y = (r.row.t + r.row.b) / 2.0;
        match (value, zing_core::theme::FIELDS[i].kind) {
            (false, _) => (r.row.l + 20.0, y),
            (true, zing_core::theme::FieldKind::Color) => mid(r.text),
            (true, zing_core::theme::FieldKind::Number { .. }) => (r.plus.r + 12.0, y),
            (true, _) => (r.value.l + 20.0, y),
        }
    })
}

/// 設定頁中某個設定的列；`value` 為 true 時是數值處
fn settings_row_pos(key: &str, value: bool) -> Option<(f32, f32)> {
    let i = zing_core::prefs::PREFS.iter().position(|p| p.key == key)?;
    settings_pos(crate::prefspage::Row::Field(i), value)
}

/// 設定對話框的分頁標籤
fn settings_tab_pos(group: &str) -> Option<(f32, f32)> {
    let g = zing_core::prefs::groups().iter().position(|g| *g == group)?;
    with_app(|a| {
        a.layout = a.compute_layout();
        a.settings_layout(a.layout.side_panel?).tabs.get(g).copied().map(mid)
    })
    .flatten()
}

/// 確認對話框的按鈕（0 確認、1 取消）
fn confirm_button_pos(k: usize) -> Option<(f32, f32)> {
    with_app(|a| a.confirm_layout().map(|l| mid(l.buttons[k]))).flatten()
}

fn settings_pos(want: crate::prefspage::Row, value: bool) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let k = a.settings_page()?.rows().iter().position(|r| *r == want)?;
        a.side_reveal(k)?;
        let list = a.settings_layout(a.layout.side_panel?).list;
        let (row, v) = a.settings_row_rects(list, k, a.side_scroll());
        let y = (row.t + row.b) / 2.0;
        Some(if value { (v.l + 20.0, y) } else { (row.l + 20.0, y) })
    })
    .flatten()
}


fn theme_button_pos(k: usize) -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let panel = a.layout.side_panel?;
        let b = a.theme_panel_layout(panel).buttons[k];
        Some(((b.l + b.r) / 2.0, (b.t + b.b) / 2.0))
    })
    .flatten()
}

/// 漸層的 24 位元 BMP（背景圖片的測試圖：Windows 內建就能解碼，截圖看得出漸層）
fn gradient_bmp(w: u32, h: u32, tint: [u8; 3]) -> Vec<u8> {
    let row = (w * 3).div_ceil(4) * 4;
    let size = 54 + row * h;
    let mut b = Vec::with_capacity(size as usize);
    b.extend_from_slice(b"BM");
    for v in [size, 0, 54, 40] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&(w as i32).to_le_bytes());
    b.extend_from_slice(&(h as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    for v in [0u32, row * h, 2835, 2835, 0, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for y in 0..h {
        for x in 0..w {
            let t = (x * 255 / w.max(1)) as u8;
            let s = (y * 255 / h.max(1)) as u8;
            b.extend_from_slice(&[t / 2 + tint[0] / 2, s / 2 + tint[1] / 2, (255 - t) / 2 + tint[2] / 2]);
        }
        b.resize(b.len() + (row - w * 3) as usize, 0);
    }
    b
}

/// 直接執行命令腳本
fn exec(cmd: &str) {
    with_app(|a| a.exec(cmd));
}

fn theme_path(name: &str) -> PathBuf {
    crate::settings::themes_dir().join(format!("{name}.toml"))
}

/// 批次重新命名的兩個輸入框
fn batch_edits() -> (HWND, HWND) {
    with_app(|a| a.batch.as_ref().map(|b| (b.edits[0], b.edits[1]))).flatten().unwrap_or_default()
}

/// 直接設定輸入框內容（會送出 EN_CHANGE）
fn set_text(h: HWND, text: &str) {
    let w = zing_core::text::wide_z(text);
    unsafe {
        SendMessageW(h, WM_SETTEXT, None, Some(LPARAM(w.as_ptr() as isize)));
    }
}

fn palette_type(text: &str) {
    if let Some(e) = edit_hwnd() {
        type_to(e, text);
    }
}

/// 全選後輸入（取代命令面板輸入框的內容）
fn palette_set(text: &str) {
    if let Some(e) = edit_hwnd() {
        key_to(e, "c", letter('a'));
        type_to(e, text);
    }
}

/// 搜尋結果的名稱（依顯示順序）
fn search_names(a: &App) -> Result<Vec<String>, String> {
    let p = a.palette.as_ref().ok_or("面板已關閉")?;
    let r = p.search.as_ref().ok_or("不是搜尋模式")?;
    expect("狀態", &r.state, &crate::search::State::Done)?;
    Ok(p.matches.iter().map(|&k| path::file_name(&r.items[k].path).to_string()).collect())
}

fn list_bottom() -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let pl = &a.layout.panes[a.active_pane];
        ((pl.list.l + pl.list.r) / 2.0, pl.list.b - 10.0)
    })
}

fn list_center() -> Option<(f32, f32)> {
    with_app(|a| {
        a.layout = a.compute_layout();
        let pl = &a.layout.panes[a.active_pane];
        ((pl.list.l + pl.list.r) / 2.0, (pl.list.t + pl.list.b) / 2.0)
    })
}

/// 樹狀列第 `i` 個節點的展開箭頭位置（視窗座標，DIP）
fn tree_arrow_pos(a: &App, i: usize) -> Option<(f32, f32)> {
    let tr = a.layout.tree?;
    let rh = a.row_h();
    let y = tr.t + 4.0 + i as f32 * rh - a.tree.scroll + rh / 2.0;
    if y < tr.t || y > tr.b {
        return None;
    }
    Some((tr.l + 6.0 + a.tree.nodes[i].depth as f32 * 14.0 + 9.0, y))
}

fn names(a: &App) -> Vec<String> {
    let t = a.tab();
    t.view.iter().map(|&e| t.listing.name_string(e as usize)).collect()
}

fn selected(a: &App) -> Vec<String> {
    let t = a.tab();
    t.selected_entries().into_iter().map(|e| t.listing.name_string(e)).collect()
}

/// 使用中分頁已載入完成並停在 `dir`
fn at(a: &App, dir: &str) -> Result<(), String> {
    let t = a.tab();
    if !t.path.eq_ignore_ascii_case(dir) {
        return Err(format!("目前在「{}」", t.path));
    }
    if t.is_loading() {
        return Err("仍在載入".into());
    }
    Ok(())
}

/// 右側面板每一行的鍵盤目標與滑鼠命中一致：目標的中心點命中它自己，橫掃一行時點得到的也都在目標中
/// （只用滑鼠的除外：滑桿、拖曳把手、與 ＋ 相同的快速鍵列空白處）
fn check_side_targets(a: &mut App) -> Result<(), String> {
    use crate::sidepanel::Line;
    use crate::view::Hit;
    a.layout = a.compute_layout();
    let panel = a.layout.side_panel.ok_or("面板位置")?;
    let bar_rows = a.cmdbar_edit_rows();
    let mouse_only = |h: &Hit| match *h {
        Hit::ThemeSlider(_) | Hit::KeysRow(_) => true,
        Hit::BarEditPart(k, p) => p == crate::cmdbaredit::PART_DRAG && matches!(bar_rows.get(k), Some(crate::cmdbaredit::Row::Item(_))),
        _ => false,
    };
    let panel_hit = |h: &Hit| matches!(h, Hit::None | Hit::SettingsPanel | Hit::ThemePanel | Hit::BarEditPanel | Hit::KeysPanel | Hit::ComparePanel);
    for line in a.side_lines() {
        let row = match line {
            Line::Row(k) => a.side_reveal(k),
            _ => None,
        };
        let targets = a.side_targets(line);
        for (hit, r) in &targets {
            let got = a.side_hit(panel, (r.l + r.r) / 2.0, (r.t + r.b) / 2.0);
            if got != *hit {
                return Err(format!("{line:?} 的 {hit:?} 在中心點命中 {got:?}"));
            }
        }
        let Some(r) = row.or_else(|| targets.first().map(|t| t.1)) else { continue };
        let y = (r.t + r.b) / 2.0;
        let mut x = panel.l;
        while x < panel.r {
            let h = a.side_hit(panel, x, y);
            let mine = match line {
                Line::Row(k) => h.side_row() == Some(k),
                _ => h.side_row().is_none() && !panel_hit(&h),
            };
            if mine && !mouse_only(&h) && !targets.iter().any(|(t, _)| *t == h) {
                return Err(format!("{line:?} 在 x={x} 點得到 {h:?}，鍵盤到不了"));
            }
            x += 2.0;
        }
    }
    Ok(())
}

fn expect<T: PartialEq + std::fmt::Debug>(what: &str, got: T, want: T) -> Result<(), String> {
    if got == want { Ok(()) } else { Err(format!("{what}：得到 {got:?}，預期 {want:?}")) }
}

fn exists(p: &str) -> bool {
    std::path::Path::new(p).exists()
}

// ---------------------------------------------------------------- 截圖

/// 擷取視窗用戶區（PrintWindow 可擷取翻轉模型交換鏈的內容，視窗被遮住也可以）
fn capture(h: HWND) -> Option<(i32, i32, Vec<u8>)> {
    unsafe {
        let mut rc = RECT::default();
        GetClientRect(h, &mut rc).ok()?;
        let (w, ht) = (rc.right, rc.bottom);
        if w <= 0 || ht <= 0 {
            return None;
        }
        let wdc = GetDC(Some(h));
        let mdc = CreateCompatibleDC(Some(wdc));
        let bmp = CreateCompatibleBitmap(wdc, w, ht);
        let old = SelectObject(mdc, bmp.into());
        // PW_CLIENTONLY | PW_RENDERFULLCONTENT
        let ok = PrintWindow(h, mdc, PRINT_WINDOW_FLAGS(1 | 2)).as_bool();
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -ht,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * ht * 4) as usize];
        SelectObject(mdc, old);
        let lines = GetDIBits(mdc, bmp, 0, ht as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mdc);
        ReleaseDC(Some(h), wdc);
        (ok && lines == ht).then_some((w, ht, px))
    }
}

/// 32 位元由上而下的 BMP
fn write_bmp(p: &std::path::Path, w: i32, h: i32, px: &[u8]) -> std::io::Result<()> {
    let mut f = Vec::with_capacity(54 + px.len());
    let size = 54 + px.len() as u32;
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&size.to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&w.to_le_bytes());
    f.extend_from_slice(&(-h).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0u8; 24]);
    f.extend_from_slice(px);
    std::fs::write(p, f)
}

/// 截圖並檢查不是空白畫面；記錄平均亮度供之後比較
/// 測試工具自己的檔案 I/O（見 `window::exclude_from_stall`）
fn harness_io<R>(f: impl FnOnce() -> R) -> R {
    let _allow = zing_core::guard::allow_io("冒煙測試工具的檔案");
    crate::window::exclude_from_stall(f)
}

fn screenshot(ctx: &mut Ctx, name: &str) -> Result<(), String> {
    // 等呈現完成（翻轉模型的內容在 Present 之後才會被合成）
    if ctx.started.elapsed() < Duration::from_millis(200) {
        return Err("等待呈現".into());
    }
    let (w, h, px) = capture(ctx.hwnd).ok_or("擷取失敗")?;
    let mut colors = std::collections::HashSet::new();
    let mut sum = 0.0;
    let mut n = 0.0;
    for &[b, g, r, _] in px.as_chunks::<4>().0.iter().step_by(7) {
        colors.insert(u32::from_le_bytes([b, g, r, 0]));
        sum += 0.114 * b as f64 + 0.587 * g as f64 + 0.299 * r as f64;
        n += 1.0;
    }
    if let Some(dir) = &ctx.shots {
        let _ = std::fs::create_dir_all(dir);
        write_bmp(&dir.join(format!("{name}.bmp")), w, h, &px).map_err(|e| e.to_string())?;
    }
    // 有文字（反鋸齒）與圖示的畫面會有大量顏色；空白或全黑只有一兩種
    if colors.len() < 40 {
        return Err(format!("畫面像是空白（只有 {} 種顏色）", colors.len()));
    }
    ctx.luma.push((name.to_string(), sum / n));
    Ok(())
}

fn luma(ctx: &Ctx, name: &str) -> f64 {
    ctx.luma.iter().find(|(n, _)| n == name).map_or(-1.0, |(_, v)| *v)
}

// ---------------------------------------------------------------- 拖放

/// 支援非同步的拖曳來源（IDataObjectAsyncCapability）：包住 Shell 的資料物件（它本身不支援），
/// 記下目標是否呼叫了 StartOperation、EndOperation 回報的效果
#[windows::core::implement(windows::Win32::System::Com::IDataObject, windows::Win32::UI::Shell::IDataObjectAsyncCapability)]
struct AsyncSource {
    inner: windows::Win32::System::Com::IDataObject,
}

/// （已呼叫 StartOperation, EndOperation 的（成功, 效果））
static ASYNC_SOURCE: std::sync::Mutex<(bool, Option<(bool, u32)>)> = std::sync::Mutex::new((false, None));

mod async_source {
    use windows::Win32::System::Com::{
        FORMATETC, IAdviseSink, IBindCtx, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM,
    };
    use windows::Win32::UI::Shell::IDataObjectAsyncCapability_Impl;
    use windows::core::{BOOL, HRESULT, Ref, Result};

    use super::{ASYNC_SOURCE, AsyncSource_Impl};

    impl IDataObject_Impl for AsyncSource_Impl {
        fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
            unsafe { self.inner.GetData(f) }
        }
        fn GetDataHere(&self, f: *const FORMATETC, m: *mut STGMEDIUM) -> Result<()> {
            unsafe { self.inner.GetDataHere(f, m) }
        }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
            unsafe { self.inner.QueryGetData(f) }
        }
        fn GetCanonicalFormatEtc(&self, f: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
            unsafe { self.inner.GetCanonicalFormatEtc(f, out) }
        }
        fn SetData(&self, f: *const FORMATETC, m: *const STGMEDIUM, release: BOOL) -> Result<()> {
            unsafe { self.inner.SetData(f, m, release.as_bool()) }
        }
        fn EnumFormatEtc(&self, dir: u32) -> Result<IEnumFORMATETC> {
            unsafe { self.inner.EnumFormatEtc(dir) }
        }
        fn DAdvise(&self, f: *const FORMATETC, advf: u32, sink: Ref<IAdviseSink>) -> Result<u32> {
            unsafe { self.inner.DAdvise(f, advf, sink.as_ref()) }
        }
        fn DUnadvise(&self, c: u32) -> Result<()> {
            unsafe { self.inner.DUnadvise(c) }
        }
        fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
            unsafe { self.inner.EnumDAdvise() }
        }
    }

    impl IDataObjectAsyncCapability_Impl for AsyncSource_Impl {
        fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
            Ok(())
        }
        fn GetAsyncMode(&self) -> Result<BOOL> {
            Ok(true.into())
        }
        fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
            ASYNC_SOURCE.lock().unwrap().0 = true;
            Ok(())
        }
        fn InOperation(&self) -> Result<BOOL> {
            let s = ASYNC_SOURCE.lock().unwrap();
            Ok((s.0 && s.1.is_none()).into())
        }
        fn EndOperation(&self, hr: HRESULT, _: Ref<IBindCtx>, effect: u32) -> Result<()> {
            ASYNC_SOURCE.lock().unwrap().1 = Some((hr.is_ok(), effect));
            Ok(())
        }
    }
}

/// 對放置目標模擬一次左鍵拖曳（見 `simulate_drop_from`）；來源與檔案總管拖出的相同（Shell 的資料物件，不支援非同步）
fn simulate_drop(ctx: &mut Ctx, source: &str, over: &[(f32, f32)], drop_at: (f32, f32), copy: bool) {
    simulate_drop_from(ctx, source, over, drop_at, copy, false);
}

/// 對放置目標模擬一次左鍵拖曳：經過 `over` 中的各點後放在 `drop_at`（`copy`：按住 Ctrl）。
/// `async_mode`：來源允許目標非同步使用資料（以 `AsyncSource` 包住，記在 `ASYNC_SOURCE`）
fn simulate_drop_from(ctx: &mut Ctx, source: &str, over: &[(f32, f32)], drop_at: (f32, f32), copy: bool, async_mode: bool) {
    let Some(target) = crate::window::drop_target() else {
        ctx.notes.push(("drop_error", "沒有註冊放置目標".into()));
        return;
    };
    // 資料物件在真實拖放中由拖曳來源（其他程式）建立，不算 zing-explore 的 UI 執行緒 I/O
    let data = {
        let _allow = zing_core::guard::allow_io("冒煙測試扮演拖曳來源");
        crate::shell::data_object(&[source.to_string()])
    };
    let data = match data {
        Ok(d) if async_mode => {
            *ASYNC_SOURCE.lock().unwrap() = (false, None);
            Ok(AsyncSource { inner: d }.into())
        }
        other => other,
    };
    let data = match data {
        Ok(d) => d,
        Err(e) => {
            ctx.notes.push(("drop_error", e.message()));
            return;
        }
    };
    let keys = MODIFIERKEYS_FLAGS(MK_LBUTTON.0 | if copy { MK_CONTROL.0 } else { 0 });
    let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    let pt = |p: (f32, f32)| {
        let s = screen_point(ctx.hwnd, p);
        POINTL { x: s.x, y: s.y }
    };
    let before = crate::shell::DROP_RESOLVES.load(std::sync::atomic::Ordering::Relaxed);
    let mut hovered = 0;
    unsafe {
        let mut eff: DROPEFFECT = all;
        let first = pt(over[0]);
        let t = Instant::now();
        let _ = target.DragEnter(&data, keys, first, &mut eff);
        ctx.notes.push(("enter_ms", format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)));
        let t = Instant::now();
        for &p in &over[1..] {
            eff = all;
            let _ = target.DragOver(keys, pt(p), &mut eff);
            if with_app(|a| a.drop_hover.is_some_and(|(_, row)| row.is_some())).unwrap_or(false) {
                hovered += 1;
            }
        }
        ctx.notes.push(("over_ms", format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)));
        let resolves = crate::shell::DROP_RESOLVES.load(std::sync::atomic::Ordering::Relaxed) - before;
        ctx.notes.push(("resolves", resolves.to_string()));
        ctx.notes.push(("hovered", format!("{hovered}/{}", over.len() - 1)));
        ctx.notes.push(("over_effect", eff.0.to_string()));
        eff = all;
        let p = pt(drop_at);
        let _ = target.DragOver(keys, p, &mut eff);
        let t = Instant::now();
        let r = target.Drop(&data, keys, p, &mut eff);
        ctx.notes.push(("drop_ms", format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)));
        ctx.notes.push(("drop_effect", eff.0.to_string()));
        if let Err(e) = r {
            ctx.notes.push(("drop_error", e.message()));
        }
    }
}

/// 放下一般檔案時交給背景檔案作業，Drop 本身應立即返回
fn drop_fast(c: &Ctx) -> Result<(), String> {
    let ms: f64 = c.note("drop_ms").and_then(|v| v.parse().ok()).unwrap_or(f64::MAX);
    if ms > 30.0 { Err(format!("Drop 阻塞 UI 執行緒 {ms:.0} ms")) } else { Ok(()) }
}

// ---------------------------------------------------------------- 測試步驟

/// 測試資料夾的內容（tools/smoke.ps1 建立）：
/// 資料夾A\內層.txt、資料夾B\項目 001–200.txt、a.txt、b.txt、報告 9.txt、報告 10.txt、
/// 拖放來源.txt、.hidden.txt（隱藏）、.jobs\大檔案.bin（隱藏資料夾，384 MB）
const VISIBLE: usize = 7;
const B_FILES: usize = 200;
const BIG_BYTES: u64 = 384 * 1024 * 1024;

fn last_job(a: &App) -> Option<&crate::jobs::Job> {
    a.jobs.list.last()
}

fn job_status(a: &App) -> Option<crate::jobs::JobStatus> {
    last_job(a).map(|j| j.status.clone())
}

fn file_size(p: &str) -> Option<u64> {
    std::fs::metadata(p).ok().map(|m| m.len())
}

/// 點最後一個工作的暫停（`cancel` 為 false）或取消按鈕
fn click_job_button(c: &Ctx, cancel: bool) {
    let pos = with_app(|a| last_job(a).map(|j| j.id).and_then(|id| a.job_button_pos(id, cancel))).flatten();
    click(c, "", pos);
}

fn steps(ctx: &Ctx) -> Vec<Step> {
    let d = ctx.dir.clone();
    let dir_a = ctx.sub("資料夾A");
    let dir_b = ctx.sub("資料夾B");
    let mut v = Vec::new();

    v.push(step("載入測試資料夾", |_| {}, {
        let d = d.clone();
        move |_, a| {
            at(a, &d)?;
            let n = names(a);
            expect("項目數", n.len(), VISIBLE)?;
            expect("資料夾在前", &n[..2], &["資料夾A".to_string(), "資料夾B".to_string()][..])?;
            let pos = |s: &str| n.iter().position(|x| x == s);
            if pos("報告 9.txt") >= pos("報告 10.txt") {
                return Err(format!("自然排序錯誤：{n:?}"));
            }
            if pos(".hidden.txt").is_some() {
                return Err("顯示了隱藏檔".into());
            }
            Ok(())
        }
    }));
    v.push(step(
        "工作階段：換資料夾後約 2 秒自動記下（不必關閉視窗）",
        {
            let dir_a = dir_a.clone();
            move |_| {
                with_app(|a| a.navigate(a.active_pane, dir_a, true));
            }
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| {
                let sent = a.session_sent.as_ref().ok_or("還沒記下工作階段")?;
                let pane = sent.panes.get(sent.active_pane).ok_or("沒有窗格")?;
                expect("記下的分頁", pane.tabs.get(pane.active), Some(&dir_a))
            }
        },
    ));
    v.push(step("工作階段：回到測試資料夾", |_| exec("nav.back"), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    v.push(step("視窗圖示（第一幀之後載入）", |_| {}, |c, _| {
        let icon = unsafe { SendMessageW(c.hwnd, WM_GETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(0))) };
        if icon.0 != 0 { Ok(()) } else { Err("沒有設定視窗圖示".into()) }
    }));
    // ------------------------------------------------ 資料夾大小
    v.push(step("資料夾大小：Ctrl+Shift+S 計算清單中的資料夾", |c| key(c, "cs", letter('s')), {
        let d = d.clone();
        move |_, a| {
            expect("計算中", a.sizes.pending, 0)?;
            let k = crate::sizes::key(&d);
            let get = |n: &str| a.sizes.get(&k, n).map(|i| (i.state, i.size.bytes, i.size.files));
            use crate::sizes::SizeState::Fresh;
            // 資料夾A 的內層.txt 是 "inner" 加換行（7 bytes）；資料夾B 是 200 個空檔案
            expect("資料夾A", get("資料夾A"), Some((Fresh, 7, 1)))?;
            expect("資料夾B", get("資料夾B"), Some((Fresh, 0, 200)))?;
            expect("顯示", a.folder_size_text(&k, "資料夾A").map(|t| t.0), Some("7 B".to_string()))
        }
    }));
    v.push(step("佔比欄：view.sharecolumn 開啟，百分比是佔資料夾合計大小的比例", |_| exec("view.sharecolumn"), {
        let d = d.clone();
        move |_, a| {
            expect("設定", a.config.list.share_column, true)?;
            let (l, r) = a.layout.panes[a.active_pane].cols[4];
            if r - l < 100.0 {
                return Err(format!("佔比欄寬 {}", r - l));
            }
            let t = a.tab();
            expect("子資料夾的大小都算好了", t.sizes_known, true)?;
            // 合計只算看得到的項目（隱藏的只在顯示隱藏檔案時）
            let total: u64 = t.listing.entries.iter().filter(|e| t.counts(e)).map(|e| e.size).sum();
            let k = crate::sizes::key(&d);
            let i = (0..t.listing.len()).find(|&i| t.listing.name_string(i) == "資料夾A").ok_or("沒有資料夾A")?;
            let want = zing_core::format::percent(7.0 / total as f64);
            expect("資料夾A", a.share_text(t, &k, i).map(|s| s.1), Some(want))?;
            // 看得到的項目合計 100%
            let sum: f64 = (0..t.listing.len()).filter(|&i| t.counts(&t.listing.entries[i])).filter_map(|i| t.share_of(i)).sum();
            if (sum - 1.0).abs() > 1e-9 { Err(format!("合計 {sum}")) } else { Ok(()) }
        }
    }));
    v.push(step("截圖：佔比欄", |_| {}, |c, _| screenshot(c, "02b-佔比欄")));
    v.push(step("佔比欄：點欄位標題依大小排序", |c| click(c, "", header_pos(4)), |_, a| {
        expect("排序", a.tab().spec.key, SortKey::Size)
    }));
    v.push(step("佔比欄：Ctrl+1 回到名稱排序", |c| key(c, "c", VIRTUAL_KEY(b'1' as u16)), |_, a| {
        expect("排序", a.tab().spec.key, SortKey::Name)
    }));
    v.push(step("佔比欄：再執行一次關閉，欄寬是 0", |_| exec("view.sharecolumn"), |_, a| {
        expect("設定", a.config.list.share_column, false)?;
        let (l, r) = a.layout.panes[a.active_pane].cols[4];
        expect("佔比欄寬", r - l, 0.0)
    }));
    v.push(step(
        "佔比欄：關閉自動計算時，開啟佔比欄就在背景計算過時的資料夾大小",
        {
            let dir_a = dir_a.clone();
            move |_| {
                with_app(|a| {
                    a.config.folder_sizes.auto = false;
                    a.sizes.mark_stale(&dir_a);
                });
                exec("view.sharecolumn");
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                expect("計算中", a.sizes.pending, 0)?;
                let k = crate::sizes::key(&d);
                expect("資料夾A", a.sizes.get(&k, "資料夾A").map(|i| i.state), Some(crate::sizes::SizeState::Fresh))?;
                expect("子資料夾的大小都算好了", a.tab().sizes_known, true)
            }
        },
    ));
    v.push(step(
        "佔比欄：關閉，恢復自動計算",
        |_| {
            exec("view.sharecolumn");
            with_app(|a| a.config.folder_sizes.auto = true);
        },
        |_, a| expect("設定", a.config.list.share_column, false),
    ));
    v.push(step("資料夾大小：依大小遞減排序（資料夾也依大小）", |c| key(c, "c", VIRTUAL_KEY(b'4' as u16)), |_, a| {
        let s = a.tab().spec;
        expect("排序", (s.key, s.ascending), (SortKey::Size, false))?;
        expect("前兩項", names(a)[..2].to_vec(), vec!["資料夾A".to_string(), "資料夾B".to_string()])
    }));
    v.push(step("資料夾大小：依大小遞增排序", |c| key(c, "c", VIRTUAL_KEY(b'4' as u16)), |_, a| {
        expect("前兩項", names(a)[..2].to_vec(), vec!["資料夾B".to_string(), "資料夾A".to_string()])
    }));
    v.push(step("資料夾大小：Ctrl+1 回到名稱排序", |c| key(c, "c", VIRTUAL_KEY(b'1' as u16)), |_, a| {
        let s = a.tab().spec;
        expect("排序", (s.key, s.ascending), (SortKey::Name, true))
    }));
    v.push(step("截圖：清單（深色）", |_| {}, |c, _| screenshot(c, "01-清單-深色")));

    // ------------------------------------------------ 鍵盤
    v.push(step(
        "鍵盤：Home、↓↓ 移動選取",
        |c| {
            key(c, "", VK_HOME);
            key(c, "", VK_DOWN);
            key(c, "", VK_DOWN);
        },
        |_, a| {
            expect("焦點", a.tab().focus, 2)?;
            expect("選取", selected(a), vec![names(a)[2].clone()])
        },
    ));
    v.push(step("鍵盤：Shift+End 範圍選取", |c| key(c, "s", VK_END), |_, a| expect("選取數", selected(a).len(), VISIBLE - 2)));
    v.push(step("鍵盤：Ctrl+A 全選", |c| key(c, "c", letter('a')), |_, a| expect("選取數", selected(a).len(), VISIBLE)));
    v.push(step("鍵盤：Esc 取消選取", |c| key(c, "", VK_ESCAPE), |_, a| expect("選取數", selected(a).len(), 0)));

    v.push(step(
        "篩選：直接輸入文字",
        |c| type_to(c.hwnd, "報告"),
        |_, a| {
            expect("篩選", a.tab().filter.as_str(), "報告")?;
            expect("結果", names(a), vec!["報告 9.txt".to_string(), "報告 10.txt".to_string()])
        },
    ));
    v.push(step(
        "篩選：輸入法組字視窗對齊篩選標籤的文字結尾",
        |c| {
            use windows::Win32::UI::WindowsAndMessaging::{WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION};
            send(c.hwnd, WM_IME_STARTCOMPOSITION, 0, 0);
            send(c.hwnd, WM_IME_ENDCOMPOSITION, 0, 0);
        },
        |_, a| {
            use windows::Win32::UI::Input::Ime::{COMPOSITIONFORM, ImmGetCompositionWindow, ImmGetContext, ImmReleaseContext};
            let chip = a.layout.filter_chip.ok_or("沒有篩選標籤")?;
            let s = a.gfx.scale();
            let mut cf = COMPOSITIONFORM::default();
            unsafe {
                let himc = ImmGetContext(a.hwnd);
                if himc.0.is_null() {
                    return Ok(()); // 沒有輸入法（IMM 停用）：不檢查
                }
                let _ = ImmGetCompositionWindow(himc, &mut cf);
                let _ = ImmReleaseContext(a.hwnd, himc);
            }
            let (x, y) = (cf.ptCurrentPos.x as f32 / s, cf.ptCurrentPos.y as f32 / s);
            // 在標籤內、「篩選：報告」之後，垂直在標籤範圍內
            if x < chip.l + 60.0 || x > chip.r - 20.0 || y < chip.t - 4.0 || y > chip.b {
                return Err(format!("組字視窗在 ({x:.0}, {y:.0})，標籤 {chip:?}"));
            }
            Ok(())
        },
    ));
    v.push(step("篩選：Backspace 刪字", |c| key(c, "", VK_BACK), |_, a| expect("篩選", a.tab().filter.as_str(), "報")));
    v.push(step("篩選：Esc 清除", |c| key(c, "", VK_ESCAPE), |_, a| {
        expect("篩選", a.tab().filter.as_str(), "")?;
        expect("項目數", names(a).len(), VISIBLE)
    }));

    // ------------------------------------------------ 導覽
    v.push(step(
        "導覽：Enter 進入資料夾",
        |c| {
            key(c, "", VK_HOME);
            key(c, "", VK_RETURN);
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| {
                at(a, &dir_a)?;
                expect("內容", names(a), vec!["內層.txt".to_string()])
            }
        },
    ));
    v.push(step("導覽：Backspace 上一層並選取原資料夾", |c| key(c, "", VK_BACK), {
        let d = d.clone();
        move |_, a| {
            at(a, &d)?;
            expect("選取", selected(a), vec!["資料夾A".to_string()])
        }
    }));
    v.push(step("導覽：Alt+← 上一頁", |c| key(c, "a", VK_LEFT), {
        let dir_a = dir_a.clone();
        move |_, a| at(a, &dir_a)
    }));
    v.push(step("導覽：Alt+→ 下一頁", |c| key(c, "a", VK_RIGHT), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));

    // ------------------------------------------------ 滑鼠
    v.push(step("滑鼠：點選一列", |c| click(c, "", row_pos("b.txt")), |_, a| {
        expect("選取", selected(a), vec!["b.txt".to_string()])
    }));
    v.push(step("滑鼠：Ctrl+點選加選", |c| click(c, "c", row_pos("a.txt")), |_, a| {
        expect("選取", selected(a), vec!["a.txt".to_string(), "b.txt".to_string()])
    }));
    v.push(step("滑鼠：點名稱欄標頭反向排序", |c| click(c, "", header_pos(0)), |_, a| {
        let s = a.tab().spec;
        expect("排序", (s.key, s.ascending), (SortKey::Name, false))?;
        // 反向時資料夾仍在前，名稱由大到小
        expect("第一項", names(a)[0].as_str(), "資料夾B")
    }));
    v.push(step("滑鼠：再點一次恢復", |c| click(c, "", header_pos(0)), |_, a| {
        let s = a.tab().spec;
        expect("排序", (s.key, s.ascending), (SortKey::Name, true))?;
        expect("第一項", names(a)[0].as_str(), "資料夾A")
    }));
    v.push(step("滑鼠：Alt+雙擊開啟內容（不進入資料夾）", |c| with_mods("a", || double_click(c, row_pos("資料夾B"))), {
        let (d, dir_b) = (d.clone(), dir_b.clone());
        move |_, a| {
            at(a, &d)?;
            expect("內容", crate::ctxmenu::TEST_PROPERTIES.lock().unwrap().take(), Some(vec![dir_b.clone()]))
        }
    }));
    v.push(step("滑鼠：雙擊進入資料夾", |c| double_click(c, row_pos("資料夾B")), {
        let dir_b = dir_b.clone();
        move |_, a| {
            at(a, &dir_b)?;
            expect("項目數", names(a).len(), B_FILES)
        }
    }));
    v.push(step("滑鼠：滾輪捲動", |c| wheel(c, list_center(), -360), |_, a| {
        let s = a.tab().scroll;
        if s > 0.0 { Ok(()) } else { Err(format!("scroll = {s}")) }
    }));
    v.push(step("鍵盤：End 捲到最後一列貼齊底部", |c| key(c, "", VK_END), |_, a| {
        expect("焦點", a.tab().focus, B_FILES - 1)?;
        let h = a.layout.panes[a.active_pane].list.h();
        let bottom = a.tab().view.len() as f32 * a.row_h() - h;
        if (a.tab().scroll - bottom).abs() < 1.0 { Ok(()) } else { Err(format!("scroll {} ≠ {bottom}", a.tab().scroll)) }
    }));
    v.push(step("滑鼠：捲到底時最後一列下方是空白處（可以對資料夾本身按右鍵）", |c| wheel(c, list_center(), -1200), |_, a| {
        let p = a.active_pane;
        let list = a.layout.panes[p].list;
        expect("捲到最底", a.tab().scroll, a.max_scroll(p, list.h()))?;
        expect("清單底部", a.hit_test(&a.layout, list.l + 60.0, list.b - 4.0), crate::view::Hit::ListEmpty(p))?;
        // 每一列左右兩側也是空白（項目填滿清單時隨時有地方可以點）
        let row = a.item_rect(p, a.tab().view.len() - 1).ok_or("沒有最後一列")?;
        let y = (row.t + row.b) / 2.0;
        expect("列的中間", a.hit_test(&a.layout, row.l + 60.0, y), crate::view::Hit::Row(p, a.tab().view.len() - 1))?;
        expect("列的左側", a.hit_test(&a.layout, list.l + 3.0, y), crate::view::Hit::ListEmpty(p))?;
        expect("列的右側", a.hit_test(&a.layout, row.r + 10.0, y), crate::view::Hit::ListEmpty(p))
    }));
    v.push(step("滑鼠：側鍵上一頁", |c| send(c.hwnd, WM_XBUTTONUP, 1 << 16, 0), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));

    // ------------------------------------------------ 檔案作業（只在測試資料夾內）
    v.push(
        step("新增資料夾：建立並進入命名", |c| key(c, "cs", letter('n')), {
            let p = ctx.sub("新增資料夾");
            move |_, a| match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.eq_ignore_ascii_case(&p)) => {
                    if exists(&p) { Ok(()) } else { Err("磁碟上沒有新資料夾".into()) }
                }
                _ => Err("重新命名框沒有出現".into()),
            }
        })
        .slow(),
    );
    v.push(
        step("新增資料夾：輸入名稱後 Enter", |_| edit_commit("冒煙測試資料夾"), {
            let (old, new) = (ctx.sub("新增資料夾"), ctx.sub("冒煙測試資料夾"));
            move |_, a| {
                if !exists(&new) || exists(&old) {
                    return Err("磁碟上的名稱沒有改變".into());
                }
                expect("選取", selected(a), vec!["冒煙測試資料夾".to_string()])
            }
        })
        .slow(),
    );
    v.push(step(
        "重新命名：F2 只選取主檔名",
        |c| {
            click(c, "", row_pos("a.txt"));
            key(c, "", VK_F2);
        },
        |_, a| match &a.edit {
            Some(e) if matches!(e.kind, EditKind::Rename { .. }) => {
                expect("內容", crate::window::edit_text(e.hwnd).as_str(), "a.txt")
            }
            _ => Err("重新命名框沒有出現".into()),
        },
    ));
    v.push(
        step("重新命名：輸入後 Enter（保留副檔名）", |_| edit_commit("a2"), {
            let (old, new) = (ctx.sub("a.txt"), ctx.sub("a2.txt"));
            move |_, a| {
                if !exists(&new) || exists(&old) {
                    return Err("磁碟上的名稱沒有改變".into());
                }
                expect("選取", selected(a), vec!["a2.txt".to_string()])
            }
        })
        .slow(),
    );
    v.push(step("重新命名：F2 後 Esc 取消", |c| key(c, "", VK_F2), |_, a| {
        if a.edit.is_some() { Ok(()) } else { Err("重新命名框沒有出現".into()) }
    }));
    v.push(step(
        "重新命名：Esc 不改名",
        |_| {
            if let Some(e) = edit_hwnd() {
                key_to(e, "", VK_ESCAPE);
            }
        },
        {
            let p = ctx.sub("a2.txt");
            move |_, a| {
                if a.edit.is_some() {
                    return Err("編輯框沒有關閉".into());
                }
                if exists(&p) { Ok(()) } else { Err("檔案被改名了".into()) }
            }
        },
    ));
    v.push(step("復原：選單顯示要復原的作業", |_| {}, |_, a| {
        let item = a.cmd_menu_item("file.undo");
        expect("名稱", item.label.as_str(), "復原：重新命名「a.txt」")?;
        expect("可以按", item.enabled, true)?;
        expect("還不能重做", a.cmd_disabled("file.redo").is_some(), true)
    }));
    v.push(
        step("復原：Ctrl+Z 把 a2.txt 改回 a.txt", |c| key(c, "c", letter('z')), {
            let (old, new) = (ctx.sub("a.txt"), ctx.sub("a2.txt"));
            move |_, a| {
                if !exists(&old) || exists(&new) {
                    return Err("磁碟上的名稱沒有改回來".into());
                }
                expect("可以重做", a.cmd_disabled("file.redo").is_none(), true)
            }
        })
        .slow(),
    );
    v.push(
        step("重做：Ctrl+Y 再改成 a2.txt", |c| key(c, "c", letter('y')), {
            let (old, new) = (ctx.sub("a.txt"), ctx.sub("a2.txt"));
            move |_, a| {
                if !exists(&new) || exists(&old) {
                    return Err("磁碟上的名稱沒有再改成 a2.txt".into());
                }
                expect("重做之後又可以復原", a.undo_label().map(String::from), Some("重新命名「a.txt」".to_string()))
            }
        })
        .slow(),
    );

    // ------------------------------------------------ 網址列
    v.push(step("網址列：Ctrl+L 開啟編輯", |c| key(c, "c", letter('l')), |_, a| match &a.edit {
        Some(e) if matches!(e.kind, EditKind::Address) => Ok(()),
        _ => Err(edit_missing("網址列編輯框沒有出現", a)),
    }));
    v.push(step(
        "網址列：輸入路徑後 Enter",
        {
            let dir_a = dir_a.clone();
            move |_| {
                // 全選後輸入，取代原本的路徑
                if let Some(e) = edit_hwnd() {
                    key_to(e, "c", letter('a'));
                }
                edit_commit(&dir_a);
            }
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| at(a, &dir_a)
        },
    ));
    let home = std::env::var("USERPROFILE").unwrap_or_default().trim_end_matches('\\').to_string();
    v.push(step("網址列：~ 開頭是使用者資料夾", |c| {
        key(c, "c", letter('l'));
        if let Some(e) = edit_hwnd() {
            key_to(e, "c", letter('a'));
        }
        edit_commit("~/");
    }, {
        let home = home.clone();
        move |_, a| at(a, &home)
    }));
    v.push(step("網址列：從使用者資料夾回到資料夾A", |c| key(c, "a", VK_LEFT), {
        let dir_a = dir_a.clone();
        move |_, a| at(a, &dir_a)
    }));
    v.push(step("網址列：回到測試資料夾", |c| key(c, "a", VK_LEFT), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    v.push(step(
        "網址列：再進入資料夾A",
        {
            let dir_a = dir_a.clone();
            move |_| {
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, dir_a.clone(), true);
                });
            }
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| at(a, &dir_a)
        },
    ));
    v.push(step(
        "網址列：點完整路徑中的上一層就到那一層（目前的資料夾不是可點的一層）",
        {
            let (d, dir_a) = (d.clone(), dir_a.clone());
            move |c| {
                let crumbs = with_app(|a| a.compute_layout().crumbs).unwrap_or_default();
                let mid = |p: &str| crumbs.iter().find(|(_, q)| q.eq_ignore_ascii_case(p)).map(|(r, _)| ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0));
                c.notes.push(("crumb_self", mid(&dir_a).is_some().to_string()));
                click(c, "", mid(&d));
            }
        },
        {
            let d = d.clone();
            move |c, a| {
                expect("目前的資料夾可以點", c.note("crumb_self"), Some("false"))?;
                at(a, &d)
            }
        },
    ));
    v.push(step(
        "網址列：回到資料夾A",
        {
            let dir_a = dir_a.clone();
            move |_| {
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, dir_a.clone(), true);
                });
            }
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| at(a, &dir_a)
        },
    ));
    v.push(
        step(
            "網址列：點上一層後面的「\\」列出子資料夾（目前經過的打勾）",
            {
                let d = d.clone();
                move |c| {
                    let menus = with_app(|a| a.compute_layout().crumb_menus).unwrap_or_default();
                    let at = menus.iter().find(|(_, q)| q.eq_ignore_ascii_case(&d)).map(|(r, _)| ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0));
                    click(c, "", at);
                }
            },
            |_, a| {
                let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
                let items: Vec<(&str, bool)> = m.levels[0].items.iter().map(|i| (i.label.as_str(), i.checked)).collect();
                expect("資料夾A 打勾", items.iter().find(|(l, _)| *l == "資料夾A").map(|(_, c)| *c), Some(true))?;
                expect("資料夾B", items.iter().find(|(l, _)| *l == "資料夾B").map(|(_, c)| *c), Some(false))?;
                expect("打勾的項目", items.iter().filter(|(_, c)| *c).count(), 1)
            },
        )
        .slow(),
    );
    v.push(step("截圖：網址列的子資料夾", |_| {}, |c, _| screenshot(c, "30-網址列的子資料夾")));
    v.push(step("網址列：選「資料夾B」就到那裡", |c| click(c, "", menu_item_pos(0, "資料夾B")), {
        let dir_b = dir_b.clone();
        move |_, a| {
            expect("選單", a.menu.is_none(), true)?;
            at(a, &dir_b)
        }
    }));
    v.push(step(
        "網址列：「⌄」列出最近去過的資料夾（最近的在上面、目前的打勾）",
        |c| {
            let at = with_app(|a| {
                let r = a.compute_layout().recent;
                ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0)
            });
            click(c, "", at);
        },
        {
            let (dir_a, dir_b) = (dir_a.clone(), dir_b.clone());
            move |_, a| {
                let recent = a.recent_folders();
                let same = |i: usize, p: &str| recent.get(i).is_some_and(|r| r.eq_ignore_ascii_case(p));
                if !same(0, &dir_b) || !same(1, &dir_a) {
                    return Err(format!("最近去過的資料夾：{recent:?}"));
                }
                let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
                let items: Vec<(&str, bool)> = m.levels[0].items.iter().map(|i| (i.label.as_str(), i.checked)).collect();
                expect("項目數", items.len(), recent.len())?;
                expect("第一項打勾", items[0].1, true)?;
                expect("打勾的項目", items.iter().filter(|(_, c)| *c).count(), 1)
            }
        },
    ));
    v.push(step("截圖：最近去過的資料夾", |_| {}, |c, _| screenshot(c, "網址列的最近資料夾")));
    v.push(step(
        "網址列：選最近去過的「資料夾A」就到那裡",
        {
            let dir_a = dir_a.clone();
            move |c| click(c, "", menu_item_pos(0, &dir_a))
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| {
                expect("選單", a.menu.is_none(), true)?;
                at(a, &dir_a)
            }
        },
    ));
    v.push(step("網址列：回到「資料夾B」", {
        let dir_b = dir_b.clone();
        move |_| {
            with_app(|a| {
                let p = a.active_pane;
                a.navigate(p, dir_b.clone(), true);
            });
        }
    }, {
        let dir_b = dir_b.clone();
        move |_, a| at(a, &dir_b)
    }));
    v.push(step(
        "網路位置：列舉成功就記下內容",
        {
            let dir_b = dir_b.clone();
            move |_| {
                *crate::offline::TEST_NETWORK.lock().unwrap() = Some(dir_b.clone());
                exec("nav.refresh");
            }
        },
        {
            let dir_b = dir_b.clone();
            move |_, a| {
                let tab = a.panes[a.active_pane].tab();
                if tab.is_loading() {
                    return Err("還在載入".into());
                }
                let (_, saved) = crate::offline::recall(&dir_b).ok_or("沒有記下內容")?;
                expect("記下的項目數", saved.len(), tab.listing.len())
            }
        },
    ));
    v.push(step(
        "網路位置：連不上時留著上次看到的內容，可以重試",
        |_| {
            crate::offline::TEST_DOWN.store(true, std::sync::atomic::Ordering::Relaxed);
            exec("nav.refresh");
        },
        |_, a| {
            let p = a.active_pane;
            let tab = a.panes[p].tab();
            expect("連不上", tab.offline.map(|o| o.confirmed), Some(true))?;
            expect("錯誤", tab.error.clone(), None)?;
            if tab.view.is_empty() {
                return Err("沒有顯示上次看到的內容".into());
            }
            let (_, retry) = a.compute_layout().panes[p].offline.ok_or("沒有離線的列")?;
            expect("有「重試」", retry.w() > 0.0, true)
        },
    ));
    v.push(step("截圖：網路位置離線", |_| {}, |c, _| screenshot(c, "網路位置離線")));
    v.push(step(
        "網路位置：連上之後「重試」就換成真的內容",
        |c| {
            crate::offline::TEST_DOWN.store(false, std::sync::atomic::Ordering::Relaxed);
            let at = with_app(|a| {
                let (_, r) = a.compute_layout().panes[a.active_pane].offline?;
                Some(((r.l + r.r) / 2.0, (r.t + r.b) / 2.0))
            })
            .flatten();
            click(c, "", at);
        },
        |_, a| {
            let tab = a.panes[a.active_pane].tab();
            expect("載入中", tab.is_loading(), false)?;
            expect("離線", tab.offline.is_none(), true)?;
            expect("離線的列", a.compute_layout().panes[a.active_pane].offline.is_none(), true)
        },
    ));
    v.push(step(
        "網路位置：還原",
        |_| *crate::offline::TEST_NETWORK.lock().unwrap() = None,
        {
            let dir_b = dir_b.clone();
            move |_, a| {
                expect("網路位置", crate::offline::is_network(&dir_b), false)?;
                at(a, &dir_b)
            }
        },
    ));
    v.push(step(
        "選單：項目比視窗高時以滾輪、方向鍵捲動",
        |c| {
            with_app(|a| {
                let items = (0..300).map(|i| crate::menu::MenuItem::new(format!("項目 {i}"), crate::menu::Action::None)).collect();
                a.open_menu_at(items, 40.0, 40.0);
            });
            let mid = with_app(|a| a.menu.as_ref().map(|m| { let r = m.levels[0].rect; ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0) })).flatten();
            wheel(c, mid, -120);
            let after_wheel = with_app(|a| a.menu.as_ref().map(|m| m.levels[0].scroll)).flatten().unwrap_or(0.0);
            c.notes.push(("menu_wheel_scroll", (after_wheel > 0.0).to_string()));
            // 從第一項按 ↑ 繞到最後一項：捲到看得見
            with_app(|a| a.menu_select_first());
            key(c, "", VK_UP);
        },
        |c, a| {
            expect("滾輪捲動", c.note("menu_wheel_scroll"), Some("true"))?;
            let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
            let level = &m.levels[0];
            expect("反白", level.hover, Some(299))?;
            let (w, h) = a.gfx.size();
            if level.rect.b > h || level.rect.r > w {
                return Err(format!("選單超出視窗：{:?}", level.rect));
            }
            if a.menu_hit((level.rect.l + level.rect.r) / 2.0, level.rect.b - 12.0) == Some(crate::view::Hit::MenuItem(0, 299)) { Ok(()) } else { Err("最後一項不在底部".into()) }
        },
    ));
    v.push(step("選單：Esc 關閉", |c| key(c, "", VK_ESCAPE), |_, a| expect("關閉", a.menu.is_none(), true)));
    v.push(step(
        "網址列：回到測試資料夾（結束）",
        {
            let d = d.clone();
            move |_| {
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, d.clone(), true);
                });
            }
        },
        {
            let d = d.clone();
            move |_, a| at(a, &d)
        },
    ));

    // ------------------------------------------------ 分頁、窗格、樹狀列
    v.push(step("分頁：Ctrl+T 新增", |c| key(c, "c", letter('t')), |_, a| {
        let pane = &a.panes[a.active_pane];
        expect("分頁（數量, 使用中）", (pane.tabs.len(), pane.active), (2, 1))
    }));
    v.push(step("分頁：Ctrl+Tab 切換", |c| key(c, "c", VK_TAB), |_, a| expect("使用中分頁", a.panes[a.active_pane].active, 0)));
    v.push(step("分頁：Ctrl+W 關閉", |c| key(c, "c", letter('w')), {
        let d = d.clone();
        move |_, a| {
            expect("分頁數", a.panes[a.active_pane].tabs.len(), 1)?;
            at(a, &d)
        }
    }));
    // 分頁的拖曳與右鍵選單：開成三個分頁（第二個是上一層，用來測試放到分頁上）
    let ids = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (set_ids, parent) = (ids.clone(), path::parent(&d).unwrap_or_default());
    v.push(step("分頁：開成三個分頁", move |_| {
        with_app(|a| {
            a.open_in_new_tab(parent.clone());
            a.exec("tab.new");
            *set_ids.borrow_mut() = tab_ids(a).0;
        });
    }, |_, a| {
        let (ids, active) = tab_ids(a);
        expect("（分頁數, 使用中）", (ids.len(), active), (3, 2))
    }));
    let want = ids.clone();
    v.push(step("分頁：把第一個拖到最右邊", |c| drag(c, tab_pos(0, 0, 0.5), tab_pos(0, 2, 0.9)), move |_, a| {
        let w = want.borrow();
        expect("拖曳結束", a.press.is_none(), true)?;
        expect("（順序, 使用中）", tab_ids(a), (vec![w[1], w[2], w[0]], 2))
    }));
    let want = ids.clone();
    v.push(step("分頁：拖回最左邊", |c| drag(c, tab_pos(0, 2, 0.5), tab_pos(0, 0, 0.1)), move |_, a| {
        let w = want.borrow();
        expect("（順序, 使用中）", tab_ids(a), (w.clone(), 0))
    }));
    v.push(step("分頁：拖放的檔案放到其他分頁上是那個分頁的資料夾", |_| {}, {
        let parent = path::parent(&d).unwrap_or_default();
        move |_, a| {
            let r = *a.compute_layout().panes[0].tabs.get(1).ok_or("找不到分頁")?;
            let folder = a.drop_target_at(r.l + 10.0, (r.t + r.b) / 2.0, false);
            let marked = a.drop_tab;
            a.drop_tab = None;
            a.drop_hover = None;
            expect("目標", folder.as_deref(), Some(parent.as_str()))?;
            expect("標示的分頁", marked, Some((0, 1)))
        }
    }));
    v.push(step("分頁：右鍵選單（第二個分頁）", |c| right_click(c, tab_pos(0, 1, 0.5)), |_, a| {
        expect("使用中", tab_ids(a).1, 1)?;
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        let labels: Vec<&str> = m.levels[0].items.iter().filter(|i| !i.separator).map(|i| i.label.as_str()).collect();
        for want in ["新增分頁", "關閉分頁", "關閉其他分頁", "關閉右側的分頁", "重新開啟關閉的分頁", "分頁往左移", "分頁往右移"] {
            if !labels.contains(&want) {
                return Err(format!("缺少「{want}」：{labels:?}"));
            }
        }
        // 分頁的命令都是同一個圖示，不能用來區分，拿掉；只有「分割窗格」留著
        let icons: Vec<&str> = m.levels[0].items.iter().filter(|i| i.icon.is_some()).map(|i| i.label.as_str()).collect();
        expect("有圖示的項目", icons, vec!["分割窗格"])
    }));
    v.push(step("截圖：分頁的右鍵選單", |_| {}, |c, _| screenshot(c, "31-分頁的右鍵選單")));
    let want = ids.clone();
    v.push(step("分頁：點「關閉其他分頁」", |c| click(c, "", menu_item_pos(0, "關閉其他分頁")), move |_, a| {
        expect("選單關閉", a.menu.is_none(), true)?;
        expect("（順序, 使用中）", tab_ids(a), (vec![want.borrow()[1]], 0))
    }));
    v.push(step("分頁：重新開啟關閉的分頁（回到原本的位置）", |_| {
        with_app(|a| {
            a.exec("tab.reopen");
            a.exec("tab.reopen");
        });
    }, {
        let (d, parent) = (d.clone(), path::parent(&d).unwrap_or_default());
        move |_, a| {
            let pane = &a.panes[a.active_pane];
            let paths: Vec<&str> = pane.tabs.iter().map(|t| t.path.as_str()).collect();
            // 第三個分頁是在上一層開的新分頁；最後重新開啟的是它
            expect("（路徑, 使用中）", (paths, pane.active), (vec![d.as_str(), parent.as_str(), parent.as_str()], 2))?;
            expect("最右邊不能往右移", a.cmd_disabled("tab.moveright").is_some(), true)
        }
    }));
    let moved = std::rc::Rc::new(std::cell::Cell::new(0));
    let set_moved = moved.clone();
    v.push(step("分頁：往左移", move |_| {
        with_app(|a| {
            let (ids, active) = tab_ids(a);
            set_moved.set(ids[active]);
            a.exec("tab.moveleft");
        });
    }, move |_, a| {
        let (ids, active) = tab_ids(a);
        expect("（使用中, 分頁）", (active, ids[active]), (1, moved.get()))
    }));
    v.push(step("分頁：回到第一個分頁、關閉右側的分頁", |_| {
        with_app(|a| {
            a.exec("tab.prev");
            a.exec("tab.closeright");
        });
    }, {
        let d = d.clone();
        move |_, a| {
            expect("分頁數", a.panes[a.active_pane].tabs.len(), 1)?;
            expect("只有一個分頁時不能關閉其他分頁", a.cmd_disabled("tab.closeothers").is_some(), true)?;
            at(a, &d)
        }
    }));
    // ------------------------------------------------ 分頁自訂的名稱與顏色（tabmeta.rs）
    v.push(step(
        "分頁：雙擊分頁文字開啟重新命名的輸入框，輸入後 Enter",
        |c| {
            let r = with_app(|a| a.layout.panes[a.active_pane].tabs[a.panes[a.active_pane].active]).unwrap_or_default();
            double_click(c, Some(((r.l + r.r) / 2.0 - 20.0, (r.t + r.b) / 2.0)));
            let open = with_app(|a| matches!(a.edit.as_ref().map(|e| &e.kind), Some(EditKind::TabRename { .. }))).unwrap_or(false);
            c.notes.push(("tab_rename_open", open.to_string()));
            edit_commit("工作區");
        },
        |c, a| {
            expect("輸入框", c.note("tab_rename_open"), Some("true"))?;
            expect("名稱", a.tab().title(), "工作區".to_string())
        },
    ));
    v.push(step(
        "分頁：換資料夾時保留名稱，tab.color 設定色線",
        {
            let dir_a = dir_a.clone();
            move |_| {
                exec(&format!("nav.goto \"{dir_a}\""));
                exec("tab.color --color=#30a46c");
            }
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| {
                at(a, &dir_a)?;
                expect("名稱", a.tab().title(), "工作區".to_string())?;
                expect("顏色", a.tab().look.color, Some(zing_core::theme::Color::rgb(0x30a46c)))?;
                let s = a.session_snapshot();
                let saved = &s.panes[a.active_pane];
                expect("存進工作階段", saved.look(saved.active), a.tab().look.clone())
            }
        },
    ));
    v.push(step(
        "分頁：右鍵選單的「分頁顏色」是色票（目前的打勾）",
        |c| {
            let r = with_app(|a| a.layout.panes[a.active_pane].tabs[a.panes[a.active_pane].active]).unwrap_or_default();
            right_click(c, Some(((r.l + r.r) / 2.0, (r.t + r.b) / 2.0)));
        },
        |_, a| {
            let m = a.menu.as_ref().ok_or("選單沒開")?;
            let color = m.levels[0].items.iter().find(|i| i.label == "分頁顏色").ok_or("沒有「分頁顏色」")?;
            expect("八色、分隔線、自訂、無", color.sub.len(), 11)?;
            expect("綠色打勾", color.sub.iter().find(|i| i.checked).map(|i| i.label.as_str()), Some("綠"))?;
            expect("有色塊", color.sub[0].swatch.is_some(), true)
        },
    ));
    v.push(step("截圖：分頁的名稱與顏色", |_| {}, |c, _| screenshot(c, "39-分頁的名稱與顏色")));
    v.push(step(
        "分頁：關閉後重新開啟，名稱與顏色跟著回來；清空名稱與顏色",
        |c| {
            key(c, "", VK_ESCAPE);
            with_app(|a| {
                a.exec("tab.new");
                a.exec("tab.prev");
                a.exec("tab.close");
                a.exec("tab.reopen");
            });
        },
        |_, a| {
            expect("名稱", a.tab().title(), "工作區".to_string())?;
            expect("顏色", a.tab().look.color, Some(zing_core::theme::Color::rgb(0x30a46c)))?;
            a.exec("tab.rename --name=\"\"");
            a.exec("tab.color --color=none");
            a.exec("tab.closeothers");
            a.exec("nav.back");
            expect("回到資料夾名稱", a.tab().look.is_default(), true)
        },
    ));
    v.push(step("分頁：回到測試資料夾", |_| {}, {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    // ------------------------------------------------ 釘選分頁（tabmeta.rs）
    v.push(step(
        "釘選分頁：移到最左邊、只顯示圖示，關閉其他分頁時留著",
        |_| {
            with_app(|a| {
                a.exec("tab.new");
                a.exec("tab.pin");
                a.exec("tab.new");
                a.exec("tab.closeothers");
            });
        },
        |_, a| {
            let p = a.active_pane;
            let pane = &a.panes[p];
            let pinned: Vec<bool> = pane.tabs.iter().map(|t| t.look.pinned).collect();
            expect("（釘選, 使用中）", (pinned, pane.active), (vec![true, false], 1))?;
            let lay = a.compute_layout();
            let pl = &lay.panes[p];
            expect("釘選的分頁寬度", pl.tabs[0].w(), 40.0)?;
            expect("沒有關閉按鈕", pl.tab_close[0].w(), 0.0)?;
            if pl.tabs[1].l < pl.tabs[0].r { Err("一般的分頁和釘選的重疊".into()) } else { Ok(()) }
        },
    ));
    v.push(step("截圖：釘選分頁", |_| {}, |c, _| screenshot(c, "釘選分頁")));
    v.push(step(
        "釘選分頁：要先取消釘選才能關閉",
        |_| {
            with_app(|a| {
                a.exec("tab.prev");
                a.exec("tab.close");
            });
        },
        |_, a| {
            expect("分頁數", a.panes[a.active_pane].tabs.len(), 2)?;
            expect("關閉停用", a.cmd_disabled("tab.close").is_some(), true)?;
            expect("加入群組停用", a.cmd_disabled("tab.group").is_some(), true)?;
            a.exec("tab.pin");
            a.exec("tab.close");
            expect("取消釘選後關閉", a.panes[a.active_pane].tabs.len(), 1)
        },
    ));
    v.push(step("釘選分頁：回到測試資料夾", |_| {}, {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    // ------------------------------------------------ 分頁群組（tabmeta.rs、zing_core::tabgroup）
    fn groups_of(a: &App) -> Vec<Option<u32>> {
        a.panes[a.active_pane].tab_groups()
    }
    v.push(step(
        "分頁群組：建立群組（tab.group），新分頁插在群組中間就加入",
        |_| {
            with_app(|a| {
                a.exec("tab.new");
                a.exec("tab.new");
                a.exec("tab.new");
                // 第二個分頁建立群組，第三個加入
                a.panes[a.active_pane].active = 1;
                a.exec("tab.group");
                let id = a.tab().look.group.unwrap_or(0);
                a.panes[a.active_pane].active = 2;
                a.exec(&format!("tab.group --id={id}"));
                a.exec("group.rename --name=\"專案\"");
                // 在群組中間（第二個分頁後面）開新分頁
                a.panes[a.active_pane].active = 1;
                a.exec("tab.new");
            });
        },
        |_, a| {
            let g = groups_of(a);
            let id = g[1].ok_or("第二個分頁不在群組裡")?;
            expect("群組", g, vec![None, Some(id), Some(id), Some(id), None])?;
            let pane = &a.panes[a.active_pane];
            expect("名稱", pane.groups[0].name.as_str(), "專案")?;
            expect("標籤", a.layout.panes[a.active_pane].labels.iter().map(|l| l.0).collect::<Vec<_>>(), vec![id])
        },
    ));
    v.push(step("截圖：分頁群組", |_| {}, |c, _| screenshot(c, "40-分頁群組")));
    v.push(step(
        "分頁群組：點標籤收合（使用中的分頁在群組裡就切到群組外），再點展開",
        |c| {
            let (id, r) = with_app(|a| a.layout.panes[a.active_pane].labels[0]).unwrap_or_default();
            click(c, "", Some(((r.l + r.r) / 2.0, (r.t + r.b) / 2.0)));
            let collapsed = with_app(|a| {
                let pane = &a.panes[a.active_pane];
                let hidden = a.compute_layout().panes[a.active_pane].tabs.iter().filter(|r| r.w() <= 0.0).count();
                (pane.groups.iter().any(|g| g.id == id && g.collapsed), pane.tabs[pane.active].look.group, hidden)
            });
            c.notes.push(("group_collapsed", format!("{collapsed:?}")));
        },
        |c, _| expect("收合、切到群組外、三個分頁看不到", c.note("group_collapsed"), Some("Some((true, None, 3))")),
    ));
    v.push(step(
        "分頁群組：展開，把群組外的分頁拖進群組中間就加入，拖出就離開",
        |_| {
            with_app(|a| {
                let id = a.panes[a.active_pane].groups[0].id;
                a.exec(&format!("group.toggle --id={id}"));
                let p = a.active_pane;
                let last = a.panes[p].tabs.len() - 1;
                a.move_tab(p, last, p, 2);
            });
        },
        |_, a| {
            let g = groups_of(a);
            let id = g[1].ok_or("沒有群組")?;
            expect("加入", g.clone(), vec![None, Some(id), Some(id), Some(id), Some(id)])?;
            expect("展開", a.panes[a.active_pane].groups[0].collapsed, false)
        },
    ));
    v.push(step(
        "分頁群組：工作階段記著群組；從群組移除、取消群組",
        |_| {
            with_app(|a| {
                let p = a.active_pane;
                a.move_tab(p, 2, p, 0);
            });
        },
        |_, a| {
            let g = groups_of(a);
            expect("拖出就離開", g[0], None)?;
            let s = a.session_snapshot();
            let saved = &s.panes[a.active_pane];
            expect("工作階段的群組", saved.groups.len(), 1)?;
            expect("分頁記著群組", (0..saved.tabs.len()).filter(|&t| saved.look(t).group.is_some()).count(), 3)?;
            a.panes[a.active_pane].active = 2;
            a.exec("tab.ungroup");
            expect("從群組移除", groups_of(a).iter().filter(|g| g.is_some()).count(), 2)?;
            a.exec(&format!("group.ungroup --id={}", a.panes[a.active_pane].groups[0].id));
            expect("取消群組", (a.panes[a.active_pane].groups.len(), groups_of(a).iter().all(|g| g.is_none())), (0, true))?;
            expect("沒有群組時不能用", a.cmd_disabled("group.toggle").is_some(), true)?;
            a.exec("tab.closeothers");
            Ok(())
        },
    ));
    v.push(step("分頁群組：回到一個分頁", |_| {}, {
        let d = d.clone();
        move |_, a| {
            expect("分頁數", a.panes[a.active_pane].tabs.len(), 1)?;
            at(a, &d)
        }
    }));
    v.push(step("窗格：Ctrl+\\ 分割", |c| key(c, "c", VK_OEM_5), {
        let d = d.clone();
        move |_, a| {
            expect("（窗格數, 使用中）", (a.panes.len(), a.active_pane), (2, 1))?;
            // 窗格變窄時整欄收起（類型欄先收），留下的欄位不縮小
            for pl in &a.compute_layout().panes {
                let w: Vec<f32> = pl.cols[1..].iter().map(|(l, r)| r - l).collect();
                for (i, &x) in w.iter().enumerate() {
                    if x != 0.0 && (x - a.cols[i]).abs() > 0.5 {
                        return Err(format!("欄寬 {w:?}，設定 {:?}", a.cols));
                    }
                }
            }
            at(a, &d)
        }
    }));
    // 焦點循環：窗格 1 → … → 最後一個窗格 → 樹狀列 → 窗格 1
    v.push(step("焦點：Tab 從最後窗格移到樹狀列", |c| key(c, "", VK_TAB), |_, a| expect("焦點", a.focus, Focus::Tree)));
    v.push(step("焦點：Tab 回到第一個窗格", |c| key(c, "", VK_TAB), |_, a| {
        expect("（焦點, 使用中窗格）", (a.focus, a.active_pane), (Focus::List, 0))
    }));
    v.push(step("窗格：Ctrl+Shift+W 關閉", |c| key(c, "cs", letter('w')), |_, a| expect("窗格數", a.panes.len(), 1)));
    v.push(step("窗格：再分割一次", |_| { with_app(|a| a.exec("pane.split")); }, |_, a| {
        expect("（窗格數, 使用中）", (a.panes.len(), a.active_pane), (2, 1))
    }));
    v.push(step("分頁：把右窗格唯一的分頁拖到左窗格（右窗格關閉）", |c| drag(c, tab_pos(1, 0, 0.5), tab_pos(0, 0, 0.9)), |_, a| {
        expect("窗格數", a.panes.len(), 1)?;
        expect("（分頁數, 使用中）", (a.panes[0].tabs.len(), a.panes[0].active), (2, 1))
    }));
    v.push(step("分頁：Ctrl+W 關閉拖過來的分頁", |c| key(c, "c", letter('w')), {
        let d = d.clone();
        move |_, a| {
            expect("分頁數", a.panes[0].tabs.len(), 1)?;
            at(a, &d)
        }
    }));
    v.push(step("樹狀列：Ctrl+B 隱藏", |c| key(c, "c", letter('b')), |_, a| expect("顯示", a.tree_visible, false)));
    v.push(step("樹狀列：Ctrl+B 顯示", |c| key(c, "c", letter('b')), |_, a| expect("顯示", a.tree_visible, true)));
    v.push(step("檢視：Ctrl+H 顯示隱藏檔", |c| key(c, "c", letter('h')), |_, a| {
        if names(a).iter().any(|n| n == ".hidden.txt") { Ok(()) } else { Err("沒有出現隱藏檔".into()) }
    }));
    v.push(step("檢視：Ctrl+H 再隱藏", |c| key(c, "c", letter('h')), |_, a| {
        if names(a).iter().any(|n| n == ".hidden.txt") { Err("隱藏檔仍在".into()) } else { Ok(()) }
    }));

    // ------------------------------------------------ 主題
    v.push(step("主題：Ctrl+Shift+T 切換為淺色", |c| key(c, "cs", letter('t')), |_, a| {
        expect("模式", a.theme.mode, Mode::Light)
    }));
    v.push(step("截圖：清單（淺色）", |_| {}, |c, _| {
        screenshot(c, "02-清單-淺色")?;
        let (dark, light) = (luma(c, "01-清單-深色"), luma(c, "02-清單-淺色"));
        if light > dark + 60.0 { Ok(()) } else { Err(format!("淺色畫面的亮度 {light:.0} 沒有明顯高於深色 {dark:.0}")) }
    }));
    v.push(step("主題：切回深色", |c| key(c, "cs", letter('t')), |_, a| expect("模式", a.theme.mode, Mode::Dark)));

    // ------------------------------------------------ 命令面板
    v.push(step("命令面板：Ctrl+Shift+P 開啟", |c| key(c, "cs", letter('p')), |_, a| {
        palette_open(a)?;
        let n = a.palette.as_ref().map_or(0, |p| p.matches.len());
        // 只在清單、樹狀列、彈出清單中有作用的命令（cursor.down、ui.accept…）不列出
        let global = zing_core::builtin::palette().filter(|(c, _)| zing_core::keymap::Scope::of_command(c) == zing_core::keymap::Scope::Global).count();
        let scoped = a.palette.as_ref().is_some_and(|p| p.entries.iter().any(|e| zing_core::keymap::Scope::of_command(&e.cmd) != zing_core::keymap::Scope::Global));
        if scoped { return Err("列出了只在特定情境有作用的命令".into()) }
        if n >= global { Ok(()) } else { Err(format!("只列出 {n} 個命令")) }
    }));
    v.push(step(
        "命令面板：主視窗被啟用時輸入框保留焦點（zing 不是前景時開啟輸入框會啟用主視窗）",
        |c| send(c.hwnd, WM_ACTIVATE, 1, 0),
        |_, a| palette_open(a),
    ));
    v.push(step("命令面板：輸入文字篩選", |_| palette_type("隱藏檔"), |_, a| {
        expect("第一項", palette_top(a).as_deref(), Some("view.togglehidden"))
    }));
    v.push(step("截圖：命令面板", |_| {}, |c, _| screenshot(c, "04-命令面板")));
    v.push(step("命令面板：Enter 執行並關閉", |_| palette_key(VK_RETURN), |_, a| {
        palette_closed(a)?;
        expect("顯示隱藏檔", a.show_hidden, true)
    }));
    v.push(step("命令面板：最近使用的排第一", |c| key(c, "cs", letter('p')), |_, a| {
        palette_open(a)?;
        expect("第一項", palette_top(a).as_deref(), Some("view.togglehidden"))
    }));
    v.push(step("命令面板：再執行一次", |_| palette_key(VK_RETURN), |_, a| {
        palette_closed(a)?;
        expect("顯示隱藏檔", a.show_hidden, false)
    }));
    v.push(step(
        "命令面板：↓↓ 移動選取",
        |c| {
            key(c, "cs", letter('p'));
            palette_key(VK_DOWN);
            palette_key(VK_DOWN);
        },
        |_, a| expect("選取", a.palette.as_ref().map(|p| p.sel), Some(2)),
    ));
    v.push(step("命令面板：Esc 關閉", |_| palette_key(VK_ESCAPE), |_, a| palette_closed(a)));
    v.push(step(
        "命令面板：> 直接執行命令腳本",
        {
            let dir_a = dir_a.clone();
            move |c| {
                key(c, "cs", letter('p'));
                palette_type(&format!(">nav.goto \"{dir_a}\""));
                palette_key(VK_RETURN);
            }
        },
        {
            let dir_a = dir_a.clone();
            move |_, a| {
                palette_closed(a)?;
                at(a, &dir_a)
            }
        },
    ));
    v.push(step("命令面板：回到測試資料夾", |c| key(c, "a", VK_LEFT), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));

    // ------------------------------------------------ 全磁碟搜尋（隔離模式不用索引服務：以 TEST_RESULTS 提供結果）
    v.push(step(
        "搜尋：Ctrl+F 開啟搜尋面板",
        {
            let (d, dir_a) = (d.clone(), dir_a.clone());
            move |c| {
                use zing_core::indexproto::SearchItem;
                // 修改時間：2024-05-10、2023-01-01（FILETIME）
                let (may, jan) = (133_597_728_000_000_000, 133_170_048_000_000_000);
                let item = |p: String, dir: bool, hidden: bool, size: u64, modified: u64| SearchItem {
                    path: p,
                    size,
                    dir,
                    hidden,
                    modified,
                };
                *crate::search::TEST_RESULTS.lock().unwrap() = Some(vec![
                    item(path::join(&dir_a, "內層.txt"), false, false, 5, may),
                    item(path::join(&d, "隱藏的內層.txt"), false, true, 5, may),
                    item(path::join(&d, "報告 9.txt"), false, false, 3 << 20, jan),
                    item(path::join(&d, "ÉTÉ.JPG"), false, false, 2 << 20, may),
                    item(path::join(&d, "第10章.md"), false, false, 1, jan),
                    item(path::join(&d, "第2章.md"), false, false, 2, may),
                    item(dir_a.clone(), true, false, 5, 0),
                ]);
                key(c, "c", letter('f'));
            }
        },
        |_, a| expect("搜尋模式", a.palette.as_ref().is_some_and(|p| p.search.is_some()), true),
    ));
    v.push(step("搜尋：輸入名稱列出結果（隱藏項目依設定略過）", |_| palette_type("內層"), |_, a| {
        let p = a.palette.as_ref().ok_or("面板已關閉")?;
        let r = p.search.as_ref().ok_or("不是搜尋模式")?;
        expect("狀態", &r.state, &crate::search::State::Done)?;
        let names: Vec<&str> = p.matches.iter().map(|&k| path::file_name(&r.items[k].path)).collect();
        expect("結果", names, vec!["內層.txt"])
    }));
    v.push(step("截圖：全磁碟搜尋", |_| {}, |c, _| screenshot(c, "11-全磁碟搜尋")));
    v.push(step("搜尋：篩選大小、依大小排序", |_| palette_set("file: size:>1mb sort:size"), |_, a| {
        expect("結果", search_names(a)?, vec!["報告 9.txt".to_string(), "ÉTÉ.JPG".to_string()])
    }));
    v.push(step("搜尋：副檔名、修改日期、非 ASCII 不分大小寫", |_| palette_set("été ext:jpg dm:2024-05"), |_, a| {
        expect("結果", search_names(a)?, vec!["ÉTÉ.JPG".to_string()])
    }));
    v.push(step(
        "搜尋：比對完整路徑、排除",
        {
            let dir_a = dir_a.clone();
            move |_| palette_set(&format!("\"{}\\\" !報告", path::file_name(&dir_a)))
        },
        |_, a| expect("結果", search_names(a)?, vec!["內層.txt".to_string()]),
    ));
    // 排序按鍵改寫查詢：Ctrl+1 名稱（自然排序，第2章在第10章前）、再按一次反向、Ctrl+5 日期、Ctrl+0 取消
    let sort_step = |name: &'static str, digit: u8, query: &'static str, want: [&'static str; 2]| {
        step(name, move |_| palette_key_mods("c", VIRTUAL_KEY(digit as u16)), move |_, a| {
            expect("查詢", a.palette.as_ref().map(|p| p.query.as_str()), Some(query))?;
            expect("結果", search_names(a)?, want.map(String::from).to_vec())
        })
    };
    v.push(step("搜尋：名稱有數字", |_| palette_set("章"), |_, a| expect("結果數", search_names(a)?.len(), 2)));
    v.push(sort_step("搜尋：Ctrl+1 依名稱自然排序", b'1', "章 sort:name", ["第2章.md", "第10章.md"]));
    v.push(sort_step("搜尋：再按 Ctrl+1 反向", b'1', "章 sort:name-desc", ["第10章.md", "第2章.md"]));
    v.push(sort_step("搜尋：Ctrl+5 依日期（新的在前）", b'5', "章 sort:date", ["第2章.md", "第10章.md"]));
    v.push(step("搜尋：Ctrl+0 取消排序", |_| palette_key_mods("c", VIRTUAL_KEY(b'0' as u16)), |_, a| {
        expect("查詢", a.palette.as_ref().map(|p| p.query.as_str()), Some("章"))
    }));
    v.push(step("搜尋：無法解讀的詞不查詢並提示", |_| palette_set("size:abc"), |_, a| {
        let r = a.palette.as_ref().and_then(|p| p.search.as_ref()).ok_or("不是搜尋模式")?;
        expect("狀態", &r.state, &crate::search::State::Invalid("size:abc".into()))
    }));
    v.push(step("搜尋：回到名稱查詢", |_| palette_set("內層"), |_, a| {
        expect("結果", search_names(a)?, vec!["內層.txt".to_string()])
    }));
    v.push(step("搜尋：Enter 前往所在的資料夾並選取", |_| palette_key(VK_RETURN), {
        let dir_a = dir_a.clone();
        move |_, a| {
            palette_closed(a)?;
            at(a, &dir_a)?;
            expect("選取", selected(a), vec!["內層.txt".to_string()])
        }
    }));
    v.push(step("搜尋：回到測試資料夾", |c| key(c, "a", VK_LEFT), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    v.push(step(
        "搜尋：搜尋資料夾",
        |c| {
            key(c, "c", letter('f'));
            palette_type("資料夾A");
        },
        |_, a| {
            let p = a.palette.as_ref().ok_or("面板已關閉")?;
            let r = p.search.as_ref().ok_or("不是搜尋模式")?;
            expect("狀態", &r.state, &crate::search::State::Done)?;
            expect("結果數", p.matches.len(), 1)
        },
    ));
    // Enter 會到上一層並選取它；Ctrl+Enter 進入資料夾
    // 右 Ctrl 一直按著到確認處理完（Enter 的確認是 post 的，真實鍵盤此時 Ctrl 仍按著）；只設右 Ctrl，左右都要認得
    v.push(step("搜尋：右 Ctrl+Enter 開啟（資料夾就進入）", |_| {
        set_key(VK_RCONTROL, true);
        if let Some(e) = edit_hwnd() {
            key_to(e, "", VK_RETURN);
        }
    }, {
        let dir_a = dir_a.clone();
        move |_, a| {
            // 計時器訊息排在 post 的確認之後：檢查時確認已處理完，先放開（失敗時也不會一直按著）
            set_key(VK_RCONTROL, false);
            palette_closed(a)?;
            at(a, &dir_a)
        }
    }));
    v.push(step(
        "搜尋：回到測試資料夾（結束）",
        |c| {
            *crate::search::TEST_RESULTS.lock().unwrap() = None;
            key(c, "a", VK_LEFT);
        },
        {
            let d = d.clone();
            move |_, a| at(a, &d)
        },
    ));
    v.push(step(
        "命令面板：滑鼠點選項目執行",
        |c| {
            key(c, "cs", letter('p'));
            palette_type("新增分頁");
            click(c, "", palette_row_pos(0));
        },
        |_, a| {
            palette_closed(a)?;
            expect("分頁數", a.panes[a.active_pane].tabs.len(), 2)
        },
    ));
    v.push(step("命令面板：關閉新分頁", |c| key(c, "c", letter('w')), |_, a| expect("分頁數", a.panes[a.active_pane].tabs.len(), 1)));
    v.push(step("滑鼠：點選一列（命令面板測試前置）", |c| click(c, "", row_pos("b.txt")), |_, a| {
        expect("選取", selected(a), vec!["b.txt".to_string()])
    }));
    v.push(step(
        "命令面板：點面板外關閉，不影響底下",
        |c| {
            key(c, "cs", letter('p'));
            // 清單底部的空白處（面板下方）：沒有面板時點這裡會取消選取
            click(c, "", list_bottom());
        },
        |_, a| {
            palette_closed(a)?;
            expect("選取", selected(a), vec!["b.txt".to_string()])
        },
    ));
    // 命令開啟自己的編輯框時，面板輸入框失去焦點的通知不可把它取消
    v.push(step(
        "命令面板：執行重新命名，編輯框保持開啟",
        |c| {
            key(c, "cs", letter('p'));
            palette_type("重新命名");
            palette_key(VK_RETURN);
        },
        |c, a| {
            if c.started.elapsed() < Duration::from_millis(300) {
                return Err("等待".into());
            }
            match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.ends_with("b.txt")) => Ok(()),
                _ => Err("重新命名框沒有開啟或被取消".into()),
            }
        },
    ));
    v.push(step("截圖：重新命名", |_| {}, |c, _| screenshot(c, "12-重新命名")));
    v.push(step("命令面板：取消重新命名", |_| palette_key(VK_ESCAPE), |_, a| {
        if a.edit.is_none() { Ok(()) } else { Err("編輯框沒有關閉".into()) }
    }));

    // ------------------------------------------------ 檔案作業佇列
    let big = ctx.sub(".jobs\\大檔案.bin");
    v.push(step(
        "檔案作業：小作業完成且不顯示面板",
        {
            let (src, dir_b) = (ctx.sub("a2.txt"), dir_b.clone());
            move |_| {
                with_app(|a| a.exec(&format!("copy \"{src}\" --to=\"{dir_b}\"")));
            }
        },
        {
            let copied = path::join(&dir_b, "a2.txt");
            move |_, a| {
                expect("狀態", job_status(a), Some(crate::jobs::JobStatus::Done))?;
                expect("面板", a.jobs.visible, false)?;
                if exists(&copied) { Ok(()) } else { Err("沒有複製".into()) }
            }
        },
    ));
    v.push(
        step(
            "檔案作業：複製大檔案並暫停",
            {
                let (big, dir_a) = (big.clone(), dir_a.clone());
                move |c| {
                    with_app(|a| a.exec(&format!("copy \"{big}\" --to=\"{dir_a}\"")));
                    key(c, "c", letter('j'));
                    click_job_button(c, false);
                }
            },
            |_, a| {
                expect("面板", a.jobs.visible, true)?;
                expect("狀態", job_status(a), Some(crate::jobs::JobStatus::Paused))?;
                if !matches!(a.jobs.taskbar, crate::taskbar::Bar::Paused(_)) {
                    return Err(format!("工作列：{:?}", a.jobs.taskbar));
                }
                let f = last_job(a).map_or(1.0, |j| j.fraction);
                if f < 1.0 { Ok(()) } else { Err("暫停前就完成了".into()) }
            },
        )
        .slow(),
    );
    v.push(step("截圖：檔案作業（暫停）", |_| {}, |c, _| screenshot(c, "06-檔案作業")));
    v.push(
        step(
            "檔案作業：暫停時仍可重新命名（不排在後面）",
            |c| {
                click(c, "", row_pos("b.txt"));
                key(c, "", VK_F2);
                edit_commit("b2");
            },
            {
                let (old, new) = (ctx.sub("b.txt"), ctx.sub("b2.txt"));
                move |_, a| {
                    if !exists(&new) || exists(&old) {
                        return Err("沒有改名".into());
                    }
                    expect("大檔案的工作", job_status(a), Some(crate::jobs::JobStatus::Paused))
                }
            },
        )
        .slow(),
    );
    v.push(
        step("檔案作業：繼續後完成（工作列按鈕閃爍、進度消失）", |c| {
            use std::sync::atomic::Ordering::Relaxed;
            crate::taskbar::TEST_LONG_MS.store(1, Relaxed);
            c.notes.push(("flashes", crate::taskbar::TEST_FLASHES.load(Relaxed).to_string()));
            click_job_button(c, false);
        }, {
            let (copied, d) = (path::join(&dir_a, "大檔案.bin"), d.clone());
            move |c, a| {
                use std::sync::atomic::Ordering::Relaxed;
                expect("狀態", job_status(a), Some(crate::jobs::JobStatus::Done))?;
                let before: u32 = c.note("flashes").and_then(|s| s.parse().ok()).unwrap_or(0);
                if crate::taskbar::TEST_FLASHES.load(Relaxed) <= before {
                    return Err("完成時沒有要求閃爍".into());
                }
                crate::taskbar::TEST_LONG_MS.store(0, Relaxed);
                expect("工作列", a.jobs.taskbar, crate::taskbar::Bar::None)?;
                expect("大小", file_size(&copied), Some(BIG_BYTES))?;
                // 複製進資料夾A 後，先前算出的大小標為可能過時
                let shown = a.folder_size_text(&crate::sizes::key(&d), "資料夾A").map(|t| t.0);
                if shown.as_deref().is_some_and(|t| t.starts_with('≈')) { Ok(()) } else { Err(format!("資料夾A 顯示 {shown:?}")) }
            }
        })
        .slow(),
    );
    v.push(
        step(
            "檔案作業：開始複製第二個",
            {
                let (big, dir_b) = (big.clone(), dir_b.clone());
                move |_| {
                    // 放慢複製，才能確定在中途取消
                    crate::shell::TEST_PROGRESS_DELAY_MS.store(20, std::sync::atomic::Ordering::Relaxed);
                    with_app(|a| a.exec(&format!("copy \"{big}\" --to=\"{dir_b}\"")));
                }
            },
            |_, a| {
                let j = last_job(a).ok_or("沒有工作")?;
                if !(j.fraction > 0.02 && j.fraction < 0.9) {
                    return Err(format!("進度 {:.2}", j.fraction));
                }
                if !matches!(a.jobs.taskbar, crate::taskbar::Bar::Normal(v) if v > 0) {
                    return Err(format!("工作列：{:?}", a.jobs.taskbar));
                }
                // 另一條執行緒算出來源的總大小後，以進度換算速度
                expect("總大小", j.total, Some(BIG_BYTES))?;
                if j.speed().is_some_and(|v| v > 0.0) { Ok(()) } else { Err("沒有速度".into()) }
            },
        )
        .slow(),
    );
    v.push(
        step("檔案作業：取消進行中的複製", |c| click_job_button(c, true), {
            let copied = path::join(&dir_b, "大檔案.bin");
            move |_, a| {
                expect("狀態", job_status(a), Some(crate::jobs::JobStatus::Cancelled))?;
                crate::shell::TEST_PROGRESS_DELAY_MS.store(0, std::sync::atomic::Ordering::Relaxed);
                // 取消後 Shell 會刪掉複製到一半的檔案
                if exists(&copied) { Err("留下複製到一半的檔案".into()) } else { Ok(()) }
            }
        })
        .slow(),
    );
    v.push(
        step("檔案作業：全部結束後自動收起", |_| {}, |_, a| {
            if a.jobs.list.is_empty() && !a.jobs.visible { Ok(()) } else { Err(format!("還有 {} 個工作", a.jobs.list.len())) }
        })
        .slow(),
    );
    // 被佔用的檔案不交給 Shell（它會當成權限不足而跳出 UAC）：作業直接失敗、說明被誰佔用，檔案還在
    let held = path::join(&d, "佔用中.txt");
    let holder: std::rc::Rc<std::cell::RefCell<Option<std::fs::File>>> = Default::default();
    v.push(
        step("檔案作業：刪除被其他程式開著的檔案，不跳 UAC、說明被誰佔用", {
            let (held, holder) = (held.clone(), holder.clone());
            move |_| {
                use std::os::windows::fs::OpenOptionsExt;
                let file = harness_io(|| {
                    std::fs::write(&held, "x").ok()?;
                    std::fs::OpenOptions::new().read(true).share_mode(0).open(&held).ok()
                });
                *holder.borrow_mut() = file;
                with_app(|a| a.submit_op(crate::shell::FileOp::Delete { paths: vec![held.clone()], permanent: false }));
            }
        }, {
            let held = held.clone();
            move |_, a| {
                let msg = match job_status(a) {
                    Some(crate::jobs::JobStatus::Failed(m)) => m,
                    s => return Err(format!("狀態：{s:?}")),
                };
                if !(msg.contains("佔用中.txt") && msg.contains("正在被")) {
                    return Err(format!("說明：{msg}"));
                }
                expect("檔案還在", exists(&held), true)
            }
        })
        .slow(),
    );
    v.push(step("截圖：檔案被佔用", |_| {}, |c, _| screenshot(c, "08b-檔案被佔用")));
    v.push(step("檔案作業：關掉佔用的程式後清除失敗的作業（移除測試檔）", move |_| {
        holder.borrow_mut().take();
        harness_io(|| std::fs::remove_file(&held).ok());
        with_app(|a| a.jobs_clear());
    }, |_, a| {
        expect("作業", a.jobs.list.len(), 0)?;
        expect("面板", a.jobs.visible, false)
    }));
    // 資料夾裡的檔案被開著（即使允許共用）時改名、移動資料夾是「存取被拒」：先自己試，說明是誰佔用，不交給 Shell
    let (busy, free) = (path::join(&d, "佔用的資料夾"), path::join(&d, "沒佔用的資料夾"));
    let dir_holder: std::rc::Rc<std::cell::RefCell<Option<std::fs::File>>> = Default::default();
    v.push(
        step("檔案作業：資料夾裡有開著的檔案時改名，不跳 UAC、說明被誰佔用", {
            let (busy, free, dir_holder) = (busy.clone(), free.clone(), dir_holder.clone());
            move |_| {
                let file = harness_io(|| {
                    std::fs::create_dir_all(path::join(&busy, "記錄")).ok()?;
                    std::fs::create_dir_all(&free).ok()?;
                    let log = path::join(&busy, r"記錄\執行記錄.txt");
                    std::fs::write(&log, "x").ok()?;
                    std::fs::File::open(&log).ok()
                });
                *dir_holder.borrow_mut() = file;
                with_app(|a| a.submit_op(crate::shell::FileOp::Rename { path: busy.clone(), new_name: "佔用的資料夾改".into() }));
            }
        }, {
            let busy = busy.clone();
            move |_, a| {
                let st = status(a).unwrap_or_default();
                if !st.contains("「佔用的資料夾」裡有檔案正在被") {
                    let renamed = exists(&format!("{busy}改"));
                    let file = exists(&path::join(&busy, r"記錄\執行記錄.txt"));
                    let last = crate::inuse::TEST_LAST_MOVE.lock().unwrap().clone();
                    return Err(format!("狀態列：{st}（原名稱 {}、新名稱 {renamed}、檔案 {file}、改名：{last}、狀態列記錄：{:?}）", exists(&busy), a.status_log));
                }
                expect("沒有改名", exists(&busy), true)
            }
        })
        .expect_error()
        .slow(),
    );
    v.push(
        step("檔案作業：同時移動兩個資料夾、其中一個有開著的檔案：都不移動，說明被誰佔用", {
            let (busy, free, dir_a) = (busy.clone(), free.clone(), dir_a.clone());
            move |_| {
                with_app(|a| a.submit_op(crate::shell::FileOp::Transfer { sources: vec![free.clone(), busy.clone()], dest: dir_a.clone(), mov: true }));
            }
        }, {
            let (busy, free) = (busy.clone(), free.clone());
            move |_, a| {
                let msg = match job_status(a) {
                    Some(crate::jobs::JobStatus::Failed(m)) => m,
                    s => return Err(format!("狀態：{s:?}")),
                };
                if !msg.contains("「佔用的資料夾」裡有檔案正在被") {
                    return Err(format!("說明：{msg}"));
                }
                expect("（佔用的, 沒佔用的）還在原處", (exists(&busy), exists(&free)), (true, true))
            }
        })
        .slow(),
    );
    // 送進資源回收筒、批次重新命名整個交給 Shell：開始前查資料夾裡的檔案有沒有被開著（失敗時資料夾會真的進資源回收筒）
    let busy_ops: [(&str, crate::shell::FileOp); 2] = [
        ("送進資源回收筒", crate::shell::FileOp::Delete { paths: vec![busy.clone()], permanent: false }),
        ("批次重新命名", crate::shell::FileOp::BatchRename { dir: d.clone(), pairs: vec![("佔用的資料夾".into(), "佔用的資料夾改".into())] }),
    ];
    for (what, op) in busy_ops {
        v.push(
            step(&format!("檔案作業：{what}裡面有開著的檔案的資料夾，不跳 UAC、說明被誰佔用"), move |_| {
                with_app(move |a| {
                    a.jobs_clear();
                    a.submit_op(op);
                });
            }, {
                let busy = busy.clone();
                move |_, a| {
                    let msg = match job_status(a) {
                        Some(crate::jobs::JobStatus::Failed(m)) => m,
                        s => return Err(format!("狀態：{s:?}")),
                    };
                    if !msg.contains("「佔用的資料夾」裡有檔案正在被") {
                        return Err(format!("說明：{msg}"));
                    }
                    expect("資料夾還在", exists(&busy), true)
                }
            })
            .slow(),
        );
    }
    v.push(step("檔案作業：關掉佔用的程式後改名資料夾成功（移除測試資料夾）", {
        let busy = busy.clone();
        move |_| {
            dir_holder.borrow_mut().take();
            with_app(|a| {
                a.jobs_clear();
                a.submit_op(crate::shell::FileOp::Rename { path: busy.clone(), new_name: "佔用的資料夾改".into() });
            });
        }
    }, {
        let (busy, free, d) = (busy.clone(), free.clone(), d.clone());
        move |_, _| {
            let renamed = path::join(&d, "佔用的資料夾改");
            if !exists(&renamed) {
                return Err("還沒改名".into());
            }
            expect("舊名稱", exists(&busy), false)?;
            harness_io(|| {
                let _ = std::fs::remove_dir_all(&renamed);
                let _ = std::fs::remove_dir_all(&free);
            });
            Ok(())
        }
    }).slow());

    v.push(step(
        "命令面板：設定 position = center 時置中",
        |c| {
            with_app(|a| a.config.palette.position = zing_core::config::PalettePosition::Center);
            key(c, "cs", letter('p'));
        },
        |c, a| {
            palette_open(a)?;
            let lay = a.palette_layout().ok_or("沒有版面")?;
            let (_, h) = a.gfx.size();
            // 以填滿時的高度置中：輸入框在視窗上半部、面板（滿版時）上下留白相同
            let full_b = lay.input.b + 6.0 + crate::palette::MAX_ROWS as f32 * a.row_h() + 8.0;
            let (top_gap, bottom_gap) = (lay.card.t, h - full_b);
            if (top_gap - bottom_gap).abs() > 2.0 {
                return Err(format!("上方留白 {top_gap:.0}，下方 {bottom_gap:.0}"));
            }
            c.notes.push(("palette_input_t", lay.input.t.to_string()));
            Ok(())
        },
    ));
    v.push(step("命令面板：篩選後輸入框不移動", |_| palette_type("重新整理"), |c, a| {
        let lay = a.palette_layout().ok_or("沒有版面")?;
        expect("輸入框位置", Some(lay.input.t.to_string()).as_deref(), c.note("palette_input_t"))?;
        expect("結果列數", lay.rows.len(), 1)
    }));
    v.push(step("截圖：命令面板（置中）", |_| {}, |c, _| screenshot(c, "05-命令面板-置中")));
    v.push(step(
        "命令面板：關閉並還原設定",
        |_| {
            palette_key(VK_ESCAPE);
            with_app(|a| a.config.palette.position = zing_core::config::PalettePosition::Top);
        },
        |_, a| palette_closed(a),
    ));
    // ------------------------------------------------ 快速鍵編輯面板（隔離模式不寫 keys.toml）
    let kc = |s: &str| zing_core::keymap::KeyChord::parse(s).unwrap();
    v.push(step("快速鍵：開啟編輯面板", |_| exec("keys.edit"), |_, a| {
        expect("面板", a.keys_panel().is_some(), true)?;
        expect("位置", a.layout.side_panel.is_some(), true)
    }));
    v.push(step("快速鍵：搜尋「重新整理」", |_| with_app(|a| a.keys_query("重新整理".into())).unwrap_or(()), |_, a| {
        let rows = a.keys_rows();
        let found = rows.iter().any(|r| matches!(r, crate::keyspanel::Row::Cmd(c, _) if c == "nav.refresh"));
        expect("找到", found, true)?;
        expect("沒有不相關的", rows.iter().any(|r| matches!(r, crate::keyspanel::Row::Cmd(c, _) if c == "file.copy")), false)
    }));
    v.push(step("快速鍵：點 ＋ 開始錄製", |c| click(c, "", keys_pos("nav.refresh", crate::keyspanel::PART_ADD)), |_, a| {
        expect("錄製中", a.keys_panel().and_then(|k| k.recording.clone()).as_deref(), Some("nav.refresh"))
    }));
    v.push(step("截圖：快速鍵編輯面板（錄製中）", |_| {}, |c, _| screenshot(c, "13-快速鍵編輯器")));
    v.push(step("快速鍵：按下新的組合鍵（保留原本的 F5）", |c| key(c, "cs", VIRTUAL_KEY(0x78)), move |_, a| {
        expect("錄製結束", a.keys_capturing(), false)?;
        expect("新按鍵", a.config.command_for(kc("Ctrl+Shift+F9")), Some("nav.refresh"))?;
        expect("原本的 F5", a.config.command_for(kc("F5")), Some("nav.refresh"))
    }));
    v.push(step("快速鍵：已被使用的按鍵先詢問", |c| {
        click(c, "", keys_pos("nav.refresh", crate::keyspanel::PART_ADD));
        key(c, "c", letter('c'));
    }, move |_, a| {
        expect("衝突", a.keys_panel().and_then(|k| k.conflict.as_ref()).map(|x| x.2.clone()).as_deref(), Some("file.copy"))?;
        expect("還沒搶走", a.config.command_for(kc("Ctrl+C")), Some("file.copy"))
    }));
    v.push(step("快速鍵：取代", |c| click(c, "", keys_special_pos(true, crate::keyspanel::PART_REPLACE)), move |_, a| {
        expect("Ctrl+C", a.config.command_for(kc("Ctrl+C")), Some("nav.refresh"))?;
        expect("衝突列消失", a.keys_panel().is_some_and(|k| k.conflict.is_none()), true)
    }));
    v.push(step("快速鍵：點按鍵方塊移除 Ctrl+Shift+F9", |c| click(c, "", keys_pos("nav.refresh", 1)), move |_, a| {
        expect("Ctrl+Shift+F9", a.config.command_for(kc("Ctrl+Shift+F9")), None)?;
        expect("F5", a.config.command_for(kc("F5")), Some("nav.refresh"))
    }));
    v.push(step("快速鍵：↺ 還原這個命令", |c| click(c, "", keys_pos("nav.refresh", crate::keyspanel::PART_RESET)), move |_, a| {
        expect("Ctrl+C 不再是重新整理", a.config.command_for(kc("Ctrl+C")), None)?;
        expect("F5", a.config.command_for(kc("F5")), Some("nav.refresh"))
    }));
    v.push(step("快速鍵：依按鍵搜尋 Ctrl+A", |c| {
        with_app(|a| a.keys_query(String::new()));
        click(c, "", keys_special_pos(false, crate::keyspanel::PART_BY_KEY));
        key(c, "c", letter('a'));
    }, |_, a| {
        let cmds: Vec<String> = a.keys_rows().into_iter().filter_map(|r| match r {
            crate::keyspanel::Row::Cmd(c, _) => Some(c),
            _ => None,
        }).collect();
        expect("結果", cmds, vec!["sel.all".to_string()])
    }));
    v.push(step("快速鍵：「全部還原」先確認，還沒還原", |c| click(c, "", keys_button_pos(0)), |_, a| {
        expect("確認對話框", a.confirm.is_some(), true)?;
        expect("還沒還原", a.config.keys.len() != a.config.config_keys.len() || a.config.keys != a.config.config_keys, true)
    }));
    v.push(step("快速鍵：確認後還原，「完成」也先確認，確認後關閉", |c| {
        click(c, "", confirm_button_pos(0));
        click(c, "", keys_button_pos(1));
        let asked = with_app(|a| a.confirm.is_some()).unwrap_or(false);
        c.notes.push(("keys_done_confirm", asked.to_string()));
        key(c, "", VK_RETURN);
    }, |c, a| {
        expect("「完成」先確認", c.note("keys_done_confirm"), Some("true"))?;
        expect("面板關閉", a.keys_panel().is_none(), true)?;
        let sorted = |v: &[(zing_core::keymap::KeyChord, String)]| {
            let mut v: Vec<(String, String)> = v.iter().map(|(k, c)| (k.to_string(), c.clone())).collect();
            v.sort();
            v
        };
        if sorted(&a.config.keys) == sorted(&a.config.config_keys) { Ok(()) } else { Err("按鍵沒有全部還原".into()) }
    }));

    // ------------------------------------------------ 命令列（工具列下方）、下拉選單、提示
    v.push(step("命令列：預設顯示，沒有選取時剪下是灰色", |_| exec("sel.none"), |_, a| {
        expect("命令列", a.layout.cmdbar.as_ref().is_some_and(|b| !b.buttons.is_empty()), true)?;
        expect("剪下", a.cmd_disabled("file.cut").is_some(), true)?;
        expect("新增", a.cmd_disabled("file.newfolder").is_none(), true)
    }));
    v.push(step("命令列：點「檢視▾」開啟選單", |c| click(c, "", bar_button_pos(zing_core::cmdbar::MENU_VIEW)), |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
        let labels: Vec<&str> = m.levels[0].items.iter().map(|i| i.label.as_str()).collect();
        expect("有中縮圖", labels.contains(&"中縮圖"), true)?;
        // 目前的檢視打勾
        expect("清單打勾", m.levels[0].items.iter().any(|i| i.label == "清單" && i.checked), true)
    }));
    v.push(step("截圖：命令列與選單", |_| {}, |c, _| screenshot(c, "18-命令列選單")));
    v.push(step("選單：視窗被停用（切到別的視窗）時關閉", |c| send(c.hwnd, WM_ACTIVATE, 0, 0), |_, a| expect("選單", a.menu.is_none(), true)));
    v.push(step("命令列：再點「檢視▾」開啟選單", |c| click(c, "", bar_button_pos(zing_core::cmdbar::MENU_VIEW)), |_, a| {
        expect("選單", a.menu.is_some(), true)
    }));
    v.push(step("命令列：選「中縮圖」", |c| click(c, "", menu_item_pos(0, "中縮圖")), |_, a| {
        expect("選單關閉", a.menu.is_none(), true)?;
        expect("縮圖", (a.tab().mode, a.tab().thumb), (zing_core::folderview::ViewMode::Thumbnails, 128))
    }));
    // 縮圖檢視的重新命名：輸入框在檔名原本的位置（置中在格子的檔名第一行，寬度跟著文字）
    let width_before = std::rc::Rc::new(std::cell::Cell::new(0.0f32));
    let before = width_before.clone();
    v.push(step("縮圖：重新命名的輸入框在檔名的位置（置中）", |_| exec("file.rename"), move |c, a| {
        let w = thumb_rename_centered(c, a)?;
        before.set(w);
        screenshot(c, "07-縮圖重新命名")
    }));
    v.push(step(
        "縮圖：輸入較長的名稱，輸入框變寬並維持置中",
        |_| {
            if let Some(e) = edit_hwnd() {
                set_text(e, "b2 比較長的新名稱.txt");
            }
        },
        move |c, a| {
            let w = thumb_rename_centered(c, a)?;
            if w > width_before.get() + 4.0 { Ok(()) } else { Err(format!("寬度 {w:.0}，輸入前 {:.0}", width_before.get())) }
        },
    ));
    v.push(step("縮圖：Esc 取消重新命名", |c| {
        if let Some(e) = edit_hwnd() {
            key_to(e, "", VK_ESCAPE);
        }
        let _ = c;
    }, |_, a| expect("輸入框", a.edit.is_none(), true)));
    v.push(step("命令列：「⋯」的子選單", |c| {
        // 回到預設的檢視
        with_app(|a| {
            let (p, t) = (a.active_pane, a.panes[a.active_pane].active);
            let d = zing_core::folderview::FolderView::default();
            let tab = a.tab_mut();
            tab.mode = d.mode;
            tab.thumb = d.thumb;
            a.remember_view(p, t);
            a.after_view_change(p, t);
        });
        click(c, "", bar_button_pos(zing_core::cmdbar::MENU_MORE));
        hover_at(c, menu_item_pos(0, "選取"));
    }, |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
        expect("子選單", m.levels.len(), 2)?;
        expect("反向選取", m.levels[1].items.iter().any(|i| i.label == "反向選取"), true)
    }));
    v.push(step("命令列：子選單項目右鍵「加到命令列」", |c| {
        right_click(c, menu_item_pos(1, "反向選取"));
        click(c, "", menu_item_pos(0, "加到命令列"));
    }, |_, a| {
        expect("選單關閉", a.menu.is_none(), true)?;
        expect("加在「⋯」前面", a.config.cmdbar.iter().rev().nth(1).map(|i| i.cmd.as_str()), Some("sel.invert"))
    }));
    v.push(step("命令列：右鍵「從命令列移除」", |c| {
        right_click(c, bar_button_pos("sel.invert"));
        click(c, "", menu_item_pos(0, "從命令列移除"));
    }, |_, a| expect("已移除", a.config.cmdbar.iter().any(|i| i.cmd == "sel.invert"), false)));
    let bar_index = |a: &App, cmd: &str| a.config.cmdbar.iter().position(|i| i.cmd == cmd);
    v.push(step("命令列：把「複製」拖到「貼上」右邊", |c| {
        let to = with_app(|a| {
            a.layout = a.compute_layout();
            let bl = a.layout.cmdbar.as_ref()?;
            let (_, r, _) = bl.buttons.iter().find(|(i, _, _)| a.config.cmdbar[*i].cmd == "file.paste")?;
            Some((r.r - 2.0, (r.t + r.b) / 2.0))
        })
        .flatten();
        drag(c, bar_button_pos("file.copy"), to);
    }, move |_, a| {
        expect("沒有執行複製（拖曳不是點擊）", a.menu.is_none(), true)?;
        expect("拖曳結束", a.press.is_none(), true)?;
        expect("（貼上, 複製）的位置", bar_index(a, "file.copy").zip(bar_index(a, "file.paste")).map(|(c, p)| c == p + 1), Some(true))
    }));
    v.push(step("命令列：拖回「貼上」左邊", |c| {
        let to = with_app(|a| {
            a.layout = a.compute_layout();
            let bl = a.layout.cmdbar.as_ref()?;
            let (_, r, _) = bl.buttons.iter().find(|(i, _, _)| a.config.cmdbar[*i].cmd == "file.paste")?;
            Some((r.l + 2.0, (r.t + r.b) / 2.0))
        })
        .flatten();
        drag(c, bar_button_pos("file.copy"), to);
    }, move |_, a| {
        expect("預設的順序", a.config.cmdbar.iter().map(|i| i.cmd.clone()).collect::<Vec<_>>(), zing_core::cmdbar::defaults().iter().map(|i| i.cmd.clone()).collect::<Vec<_>>())
    }));
    v.push(step("欄位標題：右鍵是排序選單", |c| {
        let at = with_app(|a| {
            a.layout = a.compute_layout();
            let h = a.layout.panes.first()?.header;
            Some((h.l + 40.0, (h.t + h.b) / 2.0))
        })
        .flatten();
        right_click(c, at);
    }, |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        let cmds: Vec<&str> = m.levels[0].items.iter().filter_map(|i| i.cmd.as_deref()).collect();
        expect("依名稱排序", cmds.contains(&"view.sort --by=name"), true)?;
        expect("目前的排序打勾", m.levels[0].items.iter().any(|i| i.checked), true)
    }));
    v.push(step("網址列：右鍵選單對目前的資料夾", |c| {
        with_app(|a| a.close_menu());
        let at = with_app(|a| {
            a.layout = a.compute_layout();
            let r = a.layout.address;
            Some((r.r - 40.0, (r.t + r.b) / 2.0))
        })
        .flatten();
        right_click(c, at);
    }, {
        move |_, a| {
            let m = a.menu.as_ref().ok_or("選單沒開")?;
            let labels: Vec<&str> = m.levels[0].items.iter().filter(|i| !i.separator).map(|i| i.label.as_str()).collect();
            for want in ["在新分頁開啟", "複製路徑", "內容", "編輯網址列"] {
                if !labels.contains(&want) {
                    return Err(format!("缺少「{want}」：{labels:?}"));
                }
            }
            let target = m.levels[0].items.iter().find_map(|i| match &i.action {
                crate::menu::Action::Extra(_, t) => Some(t.clone()),
                _ => None,
            });
            expect("對象", target.as_deref(), Some(a.tab().path.as_str()))
        }
    }));
    v.push(step("網址列：關閉選單", |_| { with_app(|a| a.close_menu()); }, |_, a| expect("選單", a.menu.is_none(), true)));
    // 真的游標不在視窗上，系統隨後會送 WM_MOUSELEAVE 收起提示：在動作中記下當時的提示
    v.push(step("提示：停在複製按鈕上顯示名稱與快速鍵，移到貼上立即切換", |c| {
        let shown = || with_app(|a| a.tip.as_ref().filter(|t| t.shown).map(|t| t.text.joined())).flatten().unwrap_or_default();
        hover_at(c, bar_button_pos("file.copy"));
        let before = shown();
        with_app(|a| a.on_tip_timer());
        let copy = shown();
        hover_at(c, bar_button_pos("file.paste"));
        let paste = shown();
        c.notes.push(("tip_before_timer", before));
        c.notes.push(("tip_copy", copy));
        c.notes.push(("tip_paste", paste));
    }, |c, _| {
        expect("計時前不顯示", c.note("tip_before_timer"), Some(""))?;
        let copy = c.note("tip_copy").unwrap_or_default();
        if !(copy.contains("複製") && copy.contains("Ctrl+C") && copy.contains("請先選取項目")) {
            return Err(format!("複製的提示：{copy}"));
        }
        expect("貼上", c.note("tip_paste").is_some_and(|t| t.starts_with("貼上")), true)
    }));
    // 截圖：不送滑鼠訊息（不會收到 WM_MOUSELEAVE），直接設定游標所在的按鈕。真實游標停在視窗上時，
    // 系統補送的 WM_MOUSEMOVE 會把提示換成游標下的東西：檢查時不在就重新設定、等下一輪
    fn tip_on_delete(a: &mut App) {
        a.layout = a.compute_layout();
        let k = a.layout.cmdbar.as_ref().and_then(|b| b.buttons.iter().position(|(i, _, _)| a.config.cmdbar[*i].cmd == "file.delete"));
        if let Some(k) = k {
            let hit = crate::view::Hit::CmdButton(k);
            a.update_tip(&hit);
            a.hover = hit;
            a.on_tip_timer();
        }
    }
    v.push(step("截圖：提示（不能用的原因在第二行）", |_| {
        with_app(tip_on_delete);
    }, |c, a| {
        if !a.tip.as_ref().is_some_and(|t| t.shown && t.text.detail.is_some()) {
            tip_on_delete(a);
            return Err("提示被游標換掉，重新設定".into());
        }
        screenshot(c, "19-提示")
    }));
    // 右鍵選單本身無法在程序內測試（會搶前景）：確認游標停住後 ShellHost 真的預先建好選單
    let prepared_before = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let before = prepared_before.clone();
    let mut s = step("右鍵選單：游標停在一列後預先準備選單", move |c| {
        before.set(crate::shellhost::PREPARED_COUNT.load(std::sync::atomic::Ordering::Relaxed));
        hover_at(c, row_pos("a2.txt"));
        with_app(|a| a.on_menu_prepare_timer());
        let target = with_app(|a| a.menu_prepared.as_ref().map(|t| t.items.join("|"))).flatten().unwrap_or_default();
        c.notes.push(("menu_prepared", target));
    }, move |c, a| {
        expect("項目", c.note("menu_prepared").is_some_and(|t| t.ends_with("a2.txt")), true)?;
        // 第三方擴充功能（這台電腦可能沒有）：至少要回報過這一列的結果
        if !a.menu_exts.as_ref().is_some_and(|m| m.items.first().is_some_and(|i| i.ends_with("a2.txt"))) {
            return Err("還沒收到擴充功能的項目".into());
        }
        let now = crate::shellhost::PREPARED_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        if now <= prepared_before.get() {
            return Err("ShellHost 還沒建好選單".into());
        }
        Ok(())
    });
    // 第一次要載入 Shell 擴充功能，可能要數秒
    s.timeout = Duration::from_secs(15);
    v.push(s);
    let key_before = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let before = key_before.clone();
    v.push(step("右鍵選單：按鍵停住後預先準備鍵盤開啟的選單", move |c| {
        before.set(crate::shellhost::PREPARED_COUNT.load(std::sync::atomic::Ordering::Relaxed));
        with_app(|a| a.focus = crate::app::Focus::List);
        key(c, "", VK_HOME);
        with_app(|a| a.on_key_menu_prepare_timer());
    }, move |_, a| {
        let want = a.tab().key_menu_target();
        expect("只有焦點項目", want.items.len(), 1)?;
        expect("準備的對象", a.menu_prepared.as_ref() == Some(&want), true)?;
        if crate::shellhost::PREPARED_COUNT.load(std::sync::atomic::Ordering::Relaxed) <= key_before.get() {
            return Err("ShellHost 還沒建好選單".into());
        }
        Ok(())
    }));
    // 精簡的右鍵選單是程式自己畫的，可以測；「顯示更多選項」會開 Windows 的選單（搶前景），不在這裡測
    v.push(step("右鍵選單：在檔案上按右鍵立即顯示精簡選單", |c| right_click(c, row_pos("a2.txt")), |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        let labels: Vec<&str> = m.levels[0].items.iter().map(|i| i.label.as_str()).collect();
        for want in ["開啟", "開啟方式…", "複製路徑", "內容", "顯示更多選項"] {
            if !labels.contains(&want) {
                return Err(format!("缺少「{want}」：{labels:?}"));
            }
        }
        expect("已選取", a.tab().selected_entries().len(), 1)?;
        expect("完整選單待命", a.pending_shell_menu.is_some(), true)
    }));
    v.push(step("截圖：精簡右鍵選單", |_| {}, |c, _| screenshot(c, "21-右鍵選單")));
    v.push(step("右鍵選單：點「重新命名」開始就地編輯", |c| click(c, "", menu_item_pos(0, "重新命名")), |_, a| {
        expect("選單關閉", a.menu.is_none(), true)?;
        match &a.edit {
            Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.ends_with("a2.txt")) => Ok(()),
            _ => Err("沒有進入重新命名".into()),
        }
    }));
    v.push(step("右鍵選單：Esc 取消重新命名", |_| {
        if let Some(e) = edit_hwnd() {
            key_to(e, "", VK_ESCAPE);
        }
    }, |_, a| expect("編輯結束", a.edit.is_none(), true)));
    v.push(step("右鍵選單：空白處按右鍵有「新增」子選單", |c| {
        let at = with_app(|a| {
            a.layout = a.compute_layout();
            let pl = &a.layout.panes[a.active_pane];
            Some((pl.list.l + 60.0, pl.list.b - 10.0))
        })
        .flatten();
        right_click(c, at);
        hover_at(c, menu_item_pos(0, "新增"));
    }, |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        expect("沒有選取", a.tab().selected_entries().len(), 0)?;
        expect("子選單", m.levels.get(1).is_some_and(|l| l.items.iter().any(|i| i.label == "資料夾")), true)
    }));
    v.push(
        step("右鍵選單：「新增 › 資料夾」建立並進入命名", |c| {
            if let Some(p) = with_app(|a| path::join(&a.tab().path, "新增資料夾")) {
                c.notes.push(("menu_new_folder", p));
            }
            click(c, "", menu_item_pos(1, "資料夾"));
        }, |c, a| {
            expect("選單關閉", a.menu.is_none(), true)?;
            let p = c.note("menu_new_folder").ok_or("沒有記下路徑")?.to_string();
            match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.eq_ignore_ascii_case(&p)) => Ok(()),
                _ => Err(format!("重新命名框沒有出現（{}）", if exists(&p) { "磁碟上有新資料夾" } else { "磁碟上沒有新資料夾" })),
            }
        })
        .slow(),
    );
    v.push(step("右鍵選單：Esc 取消命名並移除新資料夾", |c| {
        if let Some(e) = edit_hwnd() {
            key_to(e, "", VK_ESCAPE);
        }
        if let Some(p) = c.note("menu_new_folder").map(str::to_string) {
            let _ = harness_io(|| std::fs::remove_dir(&p));
        }
    }, |_, a| expect("編輯結束", a.edit.is_none(), true)));
    // 樹狀列：目前資料夾的節點（展開到目前資料夾後一定看得到）
    let cur_node = |a: &App| a.tree.nodes.iter().position(|n| n.kind == crate::model::NodeKind::Folder && n.path.eq_ignore_ascii_case(&a.tab().path));
    let cur_node_pos = move || {
        with_app(|a| {
            a.layout = a.compute_layout();
            let k = cur_node(a)?;
            tree_arrow_pos(a, k).map(|(x, y)| (x + 40.0, y))
        })
        .flatten()
    };
    v.push(step(
        "樹狀列：Alt+雙擊節點開啟內容（不展開、不收合）",
        move |c| {
            let expanded = with_app(|a| cur_node(a).map(|k| a.tree.nodes[k].expanded)).flatten();
            c.notes.push(("tree_expanded", format!("{expanded:?}")));
            with_mods("a", || double_click(c, cur_node_pos()));
        },
        move |c, a| {
            expect("展開", Some(format!("{:?}", cur_node(a).map(|k| a.tree.nodes[k].expanded))).as_deref(), c.note("tree_expanded"))?;
            expect("內容", crate::ctxmenu::TEST_PROPERTIES.lock().unwrap().take(), Some(vec![a.tab().path.clone()]))
        },
    ));
    let tree_before = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let before = tree_before.clone();
    v.push(step("右鍵選單（樹狀列）：游標停在節點後預先準備", move |c| {
        before.set(crate::shellhost::PREPARED_COUNT.load(std::sync::atomic::Ordering::Relaxed));
        hover_at(c, cur_node_pos());
        with_app(|a| a.on_menu_prepare_timer());
    }, move |_, a| {
        let want = cur_node(a).and_then(|k| a.tree_menu_target(k)).ok_or("找不到目前資料夾的節點")?;
        expect("準備的對象", a.menu_prepared.as_ref(), Some(&want))?;
        if crate::shellhost::PREPARED_COUNT.load(std::sync::atomic::Ordering::Relaxed) <= tree_before.get() {
            return Err("ShellHost 還沒建好選單".into());
        }
        Ok(())
    }));
    let selected_before = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let before = selected_before.clone();
    v.push(step("右鍵選單（樹狀列）：在資料夾按右鍵顯示精簡選單", move |c| {
        before.set(with_app(|a| a.tab().selected_entries().len()).unwrap_or(0));
        right_click(c, cur_node_pos());
    }, move |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        let labels: Vec<&str> = m.levels[0].items.iter().map(|i| i.label.as_str()).collect();
        for want in ["開啟", "在新分頁開啟", "剪下", "複製", "重新命名", "刪除", "複製路徑", "內容", "顯示更多選項"] {
            if !labels.contains(&want) {
                return Err(format!("缺少「{want}」：{labels:?}"));
            }
        }
        expect("清單的選取不變", a.tab().selected_entries().len(), selected_before.get())?;
        expect("完整選單待命", a.pending_shell_menu.is_some(), true)
    }));
    let tabs_before = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let before = tabs_before.clone();
    v.push(step("右鍵選單（樹狀列）：點「在新分頁開啟」", move |c| {
        before.set(with_app(|a| a.panes[a.active_pane].tabs.len()).unwrap_or(0));
        click(c, "", menu_item_pos(0, "在新分頁開啟"));
    }, move |_, a| {
        expect("選單關閉", a.menu.is_none(), true)?;
        expect("分頁數", a.panes[a.active_pane].tabs.len(), tabs_before.get() + 1)
    }));
    v.push(step("右鍵選單（樹狀列）：選單鍵在焦點節點開啟", move |_| {
        with_app(|a| {
            a.exec("tab.close");
            a.focus = Focus::Tree;
            if let Some(k) = cur_node(a) {
                a.tree.focus = k;
            }
            a.exec("menu.context");
        });
    }, |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        expect("第一項", m.levels[0].items.first().map(|i| i.label.as_str()), Some("開啟"))
    }));
    v.push(step("右鍵選單（樹狀列）：Esc 關閉，焦點回到清單", |c| {
        key(c, "", VK_ESCAPE);
        with_app(|a| a.focus = Focus::List);
    }, |_, a| expect("關閉", a.menu.is_none(), true)));
    v.push(step("命令列：視窗太窄時移進「⋯」", |c| hover_at(c, Some((5.0, 400.0))), |_, a| {
        let narrow = a.layout_cmdbar(crate::gfx::Rect::new(0.0, 0.0, 180.0, 30.0));
        expect("有移出的按鈕", narrow.overflow.is_empty(), false)?;
        expect("「⋯」還在", narrow.buttons.iter().any(|(i, _, _)| a.config.cmdbar[*i].cmd == zing_core::cmdbar::MENU_MORE), true)?;
        expect("提示消失", a.tip.is_none(), true)
    }));
    v.push(step("自訂命令列：開啟面板，加入「反向選取」", |c| {
        exec("cmdbar.edit");
        click(c, "", bar_edit_pos("sel.invert", true, None));
    }, |_, a| {
        expect("面板", a.cmdbar_editor().is_some(), true)?;
        expect("已加入", a.config.cmdbar.iter().any(|i| i.cmd == "sel.invert"), true)
    }));
    v.push(step("自訂命令列：↑ 往前移", |c| click(c, "", bar_edit_pos("sel.invert", false, Some(crate::cmdbaredit::PART_UP))), |_, a| {
        let n = a.config.cmdbar.len();
        expect("位置", a.config.cmdbar.iter().position(|i| i.cmd == "sel.invert"), Some(n - 3))
    }));
    v.push(step("自訂命令列：展開後選圖示", |c| {
        click(c, "", bar_edit_pos("sel.invert", false, None));
        let at = with_app(|a| {
            a.layout = a.compute_layout();
            let panel = a.layout.side_panel?;
            let rows = a.cmdbar_edit_rows();
            let k = rows.iter().position(|r| matches!(r, crate::cmdbaredit::Row::Icons(_, 0)))?;
            let (_, list, _) = a.cmdbar_edit_layout(panel);
            let r = a.bar_row_rect(list, k, a.cmdbar_editor()?.scroll);
            let cell = a.bar_parts(&rows[k], r)[2];
            Some(((cell.l + cell.r) / 2.0, (cell.t + cell.b) / 2.0))
        })
        .flatten();
        click(c, "", at);
    }, |_, a| {
        let it = a.config.cmdbar.iter().find(|i| i.cmd == "sel.invert").ok_or("沒有按鈕")?;
        expect("圖示", it.icon.as_str(), &format!("glyph:{}", zing_core::cmdbar::GLYPHS[2].0))
    }));
    v.push(step("截圖：自訂命令列", |_| {}, |c, _| screenshot(c, "20-自訂命令列")));
    v.push(step("自訂命令列：搜尋「在終端機開啟」後點結果加入", |c| {
        with_app(|a| a.bar_query("在終端機開啟".into()));
        let rows = with_app(|a| a.cmdbar_edit_rows()).unwrap_or_default();
        let only = rows.iter().filter(|r| matches!(r, crate::cmdbaredit::Row::Avail(..))).count();
        c.notes.push(("bar_search_count", only.to_string()));
        click(c, "", bar_edit_pos(zing_core::cmdbar::TERMINAL, true, None));
    }, |c, a| {
        expect("只列出符合的", c.note("bar_search_count"), Some("1"))?;
        expect("已加入", a.config.cmdbar.iter().any(|i| i.cmd == zing_core::cmdbar::TERMINAL), true)
    }));
    v.push(step("自訂命令列：點 × 清除搜尋", |c| {
        let at = with_app(|a| {
            a.layout = a.compute_layout();
            let s = a.bar_search_rect(a.layout.side_panel?);
            Some((s.r - s.h() / 2.0, (s.t + s.b) / 2.0))
        })
        .flatten();
        click(c, "", at);
    }, |_, a| {
        expect("清除", a.cmdbar_editor().map(|e| e.query.as_str()), Some(""))?;
        expect("又看到目前的按鈕", a.cmdbar_edit_rows().iter().any(|r| matches!(r, crate::cmdbaredit::Row::Item(_))), true)
    }));
    v.push(step("自訂命令列：還原預設後 Esc 關閉", |c| {
        with_app(|a| {
            a.config.cmdbar = zing_core::cmdbar::defaults();
            a.cmdbar_changed();
        });
        key(c, "", VK_ESCAPE);
    }, |_, a| {
        expect("面板關閉", a.cmdbar_editor().is_none(), true)?;
        expect("預設", a.config.cmdbar == zing_core::cmdbar::defaults(), true)
    }));

    // ------------------------------------------------ 鍵盤操作命令列（F10）
    let f10 = VIRTUAL_KEY(0x79);
    v.push(step("命令列鍵盤：F10 移到第一個按鈕並顯示提示", move |c| key(c, "", f10), |_, a| {
        let first = a.layout.cmdbar.as_ref().and_then(|b| b.buttons.first()).map(|b| b.0);
        expect("焦點", a.bar_focus, first)?;
        expect("是「新增」", a.bar_focus.map(|i| a.config.cmdbar[i].cmd.as_str()), Some(zing_core::cmdbar::MENU_NEW))?;
        expect("提示", a.tip.as_ref().is_some_and(|t| t.shown), true)
    }));
    v.push(step("命令列鍵盤：→ 略過不能用的按鈕", |c| key(c, "", VK_RIGHT), |_, a| {
        let i = a.bar_focus.ok_or("沒有焦點")?;
        let it = &a.config.cmdbar[i];
        expect("不是分隔線", it.is_separator(), false)?;
        expect("可以用", it.is_menu() || a.cmd_disabled(&it.cmd).is_none(), true)?;
        expect("移動了", it.cmd != zing_core::cmdbar::MENU_NEW, true)
    }));
    v.push(step("命令列鍵盤：Home 後 Enter 開啟「新增」選單並選取第一項", |c| {
        key(c, "", VK_HOME);
        key(c, "", VK_RETURN);
    }, |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        expect("第一項", m.levels[0].hover, Some(0))
    }));
    v.push(step("命令列鍵盤：選單開著時 ← 換到「⋯」並開啟", |c| key(c, "", VK_LEFT), |_, a| {
        expect("焦點", a.bar_focus.map(|i| a.config.cmdbar[i].cmd.as_str()), Some(zing_core::cmdbar::MENU_MORE))?;
        expect("選單", a.menu.is_some(), true)
    }));
    v.push(step("命令列鍵盤：Esc 關閉選單、留在命令列，再按 Esc 離開", |c| {
        key(c, "", VK_ESCAPE);
        let still = with_app(|a| a.menu.is_none() && a.bar_focus.is_some()).unwrap_or(false);
        c.notes.push(("bar_after_esc", still.to_string()));
        key(c, "", VK_ESCAPE);
    }, |c, a| {
        expect("第一次 Esc", c.note("bar_after_esc"), Some("true"))?;
        expect("離開", a.bar_focus, None)?;
        expect("提示消失", a.tip.is_none(), true)
    }));

    // ------------------------------------------------ 介面語言（隔離模式預設繁體中文；切換後檢查幾處文字並截圖）
    let lang_step = |lang: zing_core::i18n::Lang, refresh: &'static str, fav: &'static str, shot: &'static str| {
        step(
            match lang {
                zing_core::i18n::Lang::En => "語言：切換成英文",
                _ => "語言：切換成日文",
            },
            move |c| {
                with_app(|a| a.set_language(lang));
                key(c, "cs", letter('p'));
            },
            move |c, a| {
                palette_open(a)?;
                let p = a.palette.as_ref().ok_or("面板已關閉")?;
                let title = p.entries.iter().find(|e| e.cmd == "nav.refresh").map(|e| e.title.as_str());
                expect("命令面板的標題", title, Some(refresh))?;
                expect("樹狀列", a.tree.nodes.first().map(|n| n.name.as_str()), Some(fav))?;
                screenshot(c, shot)
            },
        )
    };
    v.push(lang_step(zing_core::i18n::Lang::En, "Refresh", "Favorites", "14-英文介面"));
    v.push(step("語言：關閉命令面板", |_| palette_key(VK_ESCAPE), |_, a| palette_closed(a)));
    v.push(lang_step(zing_core::i18n::Lang::Ja, "最新の情報に更新", "お気に入り", "15-日文介面"));
    v.push(step(
        "語言：回到繁體中文",
        |_| {
            palette_key(VK_ESCAPE);
            with_app(|a| a.set_language(zing_core::i18n::Lang::ZhTw));
        },
        |_, a| {
            palette_closed(a)?;
            expect("樹狀列", a.tree.nodes.first().map(|n| n.name.as_str()), Some("我的最愛"))
        },
    ));

    // ------------------------------------------------ 設定對話框（隔離模式只改記憶體中的設定，不寫 config.toml）
    use crate::prefspage::Row;
    let category = |a: &App| a.settings_page().map(|p| p.category);
    let group_index = |g: &str| zing_core::prefs::groups().iter().position(|x| *x == g);
    v.push(step("設定：Ctrl+, 開啟設定對話框（第一個分頁「一般」）", |c| key(c, "c", VIRTUAL_KEY(0xBC)), move |_, a| {
        expect("設定", a.settings_page().is_some(), true)?;
        expect("在視窗中央的對話框", a.layout.side_dialog, true)?;
        expect("分頁", category(a), group_index("一般"))?;
        expect("第一列是副標題", a.settings_page().and_then(|p| p.rows().first().copied()), Some(Row::Section("語言與啟動")))
    }));
    v.push(step("截圖：設定對話框", |_| {}, |c, _| screenshot(c, "22-設定對話框")));
    v.push(step("設定：對話框外的元件點不到", |_| {}, |_, a| {
        let list = a.layout.panes[a.active_pane].list;
        let card = a.layout.side_panel.ok_or("沒有對話框")?;
        let x = if card.l - list.l > 20.0 { list.l + 10.0 } else { list.r - 10.0 };
        expect("清單上", a.hit_test(&a.layout, x, list.t + 10.0), crate::view::Hit::SettingsOutside)
    }));
    v.push(step("設定：點開關顯示隱藏檔案", |c| click(c, "", settings_row_pos("show_hidden", true)), |_, a| {
        expect("顯示隱藏檔案", a.show_hidden, true)?;
        expect("設定", a.config.show_hidden, true)
    }));
    let pref_index = |key: &str| zing_core::prefs::PREFS.iter().position(|p| p.key == key);
    v.push(step("設定：開啟「啟動時開啟」的下拉選單", |c| click(c, "", settings_row_pos("startup", true)), move |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        let i = pref_index("startup").ok_or("沒有 startup")?;
        expect("選項數", m.levels[0].items.len(), a.settings_page().map_or(0, |p| p.options(i).len()))
    }));
    v.push(step("設定：選「指定的分頁」", |c| click(c, "", menu_index_pos(2)), |_, a| {
        expect("startup", a.config.startup, zing_core::config::Startup::Tabs)?;
        expect("選單關閉", a.menu.is_none(), true)
    }));
    let tabs_button_pos = || {
        with_app(|a| {
            let i = zing_core::prefs::PREFS.iter().position(|p| p.key == "start_tabs")?;
            let k = a.settings_page()?.rows().iter().position(|r| *r == Row::Field(i))?;
            a.side_reveal(k)?;
            let list = a.settings_layout(a.layout.side_panel?).list;
            let (row, _) = a.settings_row_rects(list, k, a.side_scroll());
            Some(mid(a.tabs_button(row)))
        })
        .flatten()
    };
    v.push(step("設定：「指定的分頁」只有按鈕可以按", |_| {}, move |_, a| {
        let i = zing_core::prefs::PREFS.iter().position(|p| p.key == "start_tabs").ok_or("沒有 start_tabs")?;
        let k = a.settings_page().and_then(|p| p.rows().iter().position(|r| *r == Row::Field(i))).ok_or("沒有這一列")?;
        let list = a.settings_layout(a.layout.side_panel.ok_or("沒有對話框")?).list;
        let (row, value) = a.settings_row_rects(list, k, a.side_scroll());
        let y = (row.t + row.b) / 2.0;
        expect("數值處", a.hit_test(&a.layout, value.l + 10.0, y), crate::view::Hit::SettingsPanel)?;
        let b = a.tabs_button(row);
        expect("按鈕", a.hit_test(&a.layout, (b.l + b.r) / 2.0, y), crate::view::Hit::SettingsRow(k))
    }));
    v.push(step("設定：按「使用目前的分頁」", move |c| click(c, "", tabs_button_pos()), |_, a| {
        let tabs: Vec<String> =
            a.panes.iter().flat_map(|p| p.tabs.iter().map(|t| zing_core::startup::tab_value(&t.path))).collect();
        expect("start_tabs", &a.config.start_tabs, &tabs)
    }));
    v.push(step("設定：點「系統」分頁", |c| click(c, "", settings_tab_pos("系統")), move |_, a| {
        expect("分頁", category(a), group_index("系統"))?;
        let hidden = pref_index("show_hidden");
        expect("只有這個分頁的項目", a.settings_page().is_some_and(|p| hidden.is_some_and(|t| p.rows().contains(&Row::Field(t)))), false)
    }));
    let default_app_pos = || {
        let i = zing_core::prefs::PREFS.iter().position(|p| p.kind == zing_core::prefs::Kind::DefaultApp)?;
        settings_pos(Row::Field(i), true)
    };
    v.push(step("設定：設為預設的檔案總管（冒煙測試只改記憶體、不寫登錄）", move |c| click(c, "", default_app_pos()), |_, a| {
        expect("狀態", a.default_app.clone(), Some(crate::defaultapp::Status::On))
    }));
    v.push(step("截圖：系統設定", |_| {}, |c, _| screenshot(c, "27-系統設定")));
    v.push(step("設定：再點一次還原為 Windows 檔案總管", move |c| click(c, "", default_app_pos()), |_, a| {
        expect("狀態", a.default_app.clone(), Some(crate::defaultapp::Status::Off))
    }));
    use zing_core::indexproto::Features;
    use zing_core::prefs::Kind as IndexKind;
    let index_pos = |kind: IndexKind| {
        let i = zing_core::prefs::PREFS.iter().position(|p| p.kind == kind)?;
        settings_pos(Row::Field(i), true)
    };
    v.push(step("設定：索引服務的兩項功能各是一個開關、標題寫著需要 UAC，狀態在最後（冒煙測試不使用索引：沒有安裝）", |_| {}, |_, a| {
        expect("沒有安裝", a.index_features, Some(Features::NONE))?;
        let pos = |kind| zing_core::prefs::PREFS.iter().position(|p| p.kind == kind).ok_or("沒有這一項");
        let (sizes, search) = (pos(IndexKind::IndexSizes)?, pos(IndexKind::IndexSearch)?);
        for i in [sizes, search] {
            let title = zing_core::prefs::PREFS[i].title();
            if !title.contains("UAC") {
                return Err(format!("標題沒寫需要 UAC：{title}"));
            }
        }
        let rows = a.settings_page().map(|p| p.rows()).unwrap_or_default();
        let k = rows.iter().position(|r| *r == Row::Field(sizes)).ok_or("沒有這一列")?;
        expect("接著是全磁碟搜尋", rows.get(k + 1).copied(), Some(Row::Field(search)))?;
        expect("再來是狀態", rows.get(k + 2).copied(), Some(Row::Status(search)))
    }));
    v.push(step("設定：游標停在「資料夾大小」的 ⓘ 上，提示說明這項功能", |c| {
        hover_at(c, settings_info_pos(IndexKind::IndexSizes));
        with_app(|a| a.on_tip_timer());
        c.notes.push(("index_info", shown_tip()));
    }, |c, _| {
        let tip = c.note("index_info").unwrap_or_default();
        if !tip.contains("資料夾大小") {
            return Err(format!("提示：{tip}"));
        }
        Ok(())
    }));
    v.push(step("截圖：設定的說明提示", |_| {
        with_app(|a| show_info(a, settings_info_at(a, IndexKind::IndexSizes)));
    }, |c, a| info_screenshot(c, a, settings_info_at(a, IndexKind::IndexSizes), "27b-設定說明")));
    v.push(step("設定：只開啟「資料夾大小」（冒煙測試不跳出 UAC，只在記憶體中切換）", move |c| click(c, "", index_pos(IndexKind::IndexSizes)), |_, a| {
        expect("確認對話框", a.confirm.is_none(), true)?;
        expect("功能", a.index_features, Some(Features { sizes: true, search: false }))
    }));
    v.push(step("設定：再開啟「全磁碟搜尋」", move |c| click(c, "", index_pos(IndexKind::IndexSearch)), |_, a| {
        expect("確認對話框", a.confirm.is_none(), true)?;
        expect("功能", a.index_features, Some(Features::ALL))
    }));
    v.push(step("設定：關閉其中一項不必確認", move |c| click(c, "", index_pos(IndexKind::IndexSearch)), |_, a| {
        expect("確認對話框", a.confirm.is_none(), true)?;
        expect("功能", a.index_features, Some(Features { sizes: true, search: false }))
    }));
    v.push(step("設定：關閉最後一項（會移除服務）先確認", move |c| click(c, "", index_pos(IndexKind::IndexSizes)), |_, a| {
        expect("確認對話框", a.confirm.is_some(), true)?;
        expect("還沒移除", a.index_features, Some(Features { sizes: true, search: false }))
    }));
    v.push(step("截圖：確認對話框", |_| {}, |c, _| screenshot(c, "32-確認對話框")));
    v.push(step("設定：確認對話框按「取消」不執行", |c| click(c, "", confirm_button_pos(1)), |_, a| {
        expect("確認對話框", a.confirm.is_none(), true)?;
        expect("沒有移除", a.index_features, Some(Features { sizes: true, search: false }))?;
        expect("設定仍開著", a.settings_page().is_some(), true)
    }));
    v.push(step("設定：再關一次，按「移除」", move |c| {
        click(c, "", index_pos(IndexKind::IndexSizes));
        click(c, "", confirm_button_pos(0));
    }, |_, a| {
        expect("確認對話框", a.confirm.is_none(), true)?;
        expect("已移除", a.index_features, Some(Features::NONE))
    }));
    v.push(step("設定：點「外觀」分頁", |c| click(c, "", settings_tab_pos("外觀")), move |_, a| {
        expect("分頁", category(a), group_index("外觀"))
    }));
    v.push(step("設定：點樹狀列位置開啟下拉選單", |c| click(c, "", settings_row_pos("layout.tree", false)), |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        expect("目前的值打勾", m.levels[0].items.iter().position(|i| i.checked), Some(0))
    }));
    v.push(step("截圖：設定頁", |_| {}, |c, _| screenshot(c, "16-設定頁")));
    v.push(step("設定：選右側", |c| click(c, "", menu_index_pos(1)), |_, a| {
        expect("樹狀列", a.tree_side, zing_core::config::TreeSide::Right)?;
        expect("選單關閉", a.menu.is_none(), true)?;
        expect("版面", a.layout.tree.zip(a.layout.panes.first()).is_some_and(|(t, p)| t.l > p.list.l), true)
    }));
    v.push(step("設定：「自訂主題…」開啟主題編輯器", |c| {
        let i = zing_core::prefs::PREFS.iter().position(|p| p.kind == zing_core::prefs::Kind::Action("theme.edit"));
        click(c, "", i.and_then(|i| settings_pos(Row::Field(i), false)));
    }, |_, a| {
        expect("主題編輯器", a.theme_editor().is_some(), true)?;
        expect("記住設定的分頁", a.side_return, zing_core::prefs::groups().iter().position(|g| *g == "外觀"))
    }));
    v.push(step("設定：主題編輯器按「取消」（沒有修改）回到設定的「外觀」分頁", |c| click(c, "", theme_button_pos(1)), move |_, a| {
        expect("設定", a.settings_page().is_some(), true)?;
        expect("分頁", category(a), group_index("外觀"))
    }));
    // 緩慢的擴充功能表格：隔離模式的記錄只在記憶體中，放一個假的
    const SLOW_CLSID: &str = "{5a1e7e57-0000-4000-8000-00000000c0de}";
    let slow_row = || {
        with_app(|a| a.settings_page().and_then(|p| p.rows().into_iter().find(|r| matches!(r, Row::Slow(..)))))
            .flatten()
    };
    let allowed = |a: &App| a.config.context_menu.allow_slow.iter().any(|c| c == SLOW_CLSID);
    v.push(step(
        "設定：「右鍵選單」列出緩慢的擴充功能",
        |c| {
            crate::shellext::test_mark_slow(SLOW_CLSID, "SlowTest", "file", 120);
            crate::shellext::test_mark_slow(SLOW_CLSID, "SlowTest", "background", 80);
            click(c, "", settings_tab_pos("一般"));
        },
        move |_, a| {
            expect("分頁", category(a), group_index("一般"))?;
            let page = a.settings_page().ok_or("設定頁")?;
            let e = page.slow.iter().find(|e| e.clsid == SLOW_CLSID).ok_or("表格中沒有 SlowTest")?;
            expect("類型", e.kinds.as_slice(), ["檔案", "空白處"].as_slice())?;
            expect("耗時", e.ms, 120)
        },
    ));
    v.push(step(
        "設定：表格中切換為放在第一層",
        move |c| {
            let k = with_app(|a| a.settings_page().and_then(|p| p.slow.iter().position(|e| e.clsid == SLOW_CLSID))).flatten();
            let row = slow_row().and_then(|r| match r {
                Row::Slow(i, _) => Some(Row::Slow(i, k?)),
                _ => None,
            });
            click(c, "", row.and_then(|r| settings_pos(r, true)));
        },
        move |_, a| expect("allow_slow", allowed(a), true),
    ));
    v.push(step("截圖：右鍵選單的設定", |_| {}, |c, _| screenshot(c, "23-右鍵選單設定")));
    v.push(step("設定：關閉「隱藏緩慢的擴充功能項目」", |c| click(c, "", settings_row_pos("context_menu.hide_slow", true)), |_, a| {
        expect("hide_slow", a.config.context_menu.hide_slow, false)
    }));
    v.push(step(
        "設定：表格變成灰階、不能切換",
        move |c| click(c, "", slow_row().and_then(|r| settings_pos(r, true))),
        move |_, a| {
            expect("可切換", a.slow_table_enabled(), false)?;
            expect("allow_slow 不變", allowed(a), true)
        },
    ));
    v.push(step("截圖：緩慢項目的表格（灰階）", |_| {}, |c, _| screenshot(c, "24-緩慢項目灰階")));
    v.push(step(
        "設定：還原後 Esc 關閉",
        |c| {
            with_app(|a| {
                for (key, value) in [
                    ("show_hidden", "false"),
                    ("layout.tree", "left"),
                    ("startup", "session"),
                    ("start_tabs", ""),
                    ("context_menu.hide_slow", "true"),
                    ("context_menu.allow_slow", ""),
                ] {
                    let i = zing_core::prefs::PREFS.iter().position(|p| p.key == key).unwrap();
                    a.set_pref(i, value.into());
                }
            });
            key(c, "", VK_ESCAPE);
        },
        |_, a| {
            expect("設定頁", a.settings_page().is_none(), true)?;
            expect("樹狀列", a.tree_side, zing_core::config::TreeSide::Left)?;
            expect("顯示隱藏檔案", a.show_hidden, false)?;
            expect("startup", a.config.startup, zing_core::config::Startup::Session)?;
            expect("start_tabs", a.config.start_tabs.len(), 0)?;
            expect("hide_slow", a.config.context_menu.hide_slow, true)?;
            expect("allow_slow", a.config.context_menu.allow_slow.len(), 0)
        },
    ));
    let gear = || with_app(|a| {
        a.layout = a.compute_layout();
        let r = a.layout.settings_btn;
        ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0)
    });
    v.push(step("設定：點工具列的齒輪開啟", move |c| click(c, "", gear()), |_, a| expect("設定頁", a.settings_page().is_some(), true)));
    v.push(step("設定：再點一次關閉", move |c| click(c, "", gear()), |_, a| expect("設定頁", a.settings_page().is_none(), true)));
    // 鍵盤：方向鍵、Enter、空白鍵、Esc、Tab
    use crate::sidepanel::Line;
    let cursor = |a: &App| a.side_cursor.line;
    // 按 ↓ 直到焦點在第 k 列（最多 60 次）
    let down_to = |c: &Ctx, row: Row| {
        for _ in 0..60 {
            let k = with_app(|a| a.settings_page().and_then(|p| p.rows().iter().position(|r| *r == row))).flatten();
            if k.is_none() || with_app(|a| a.side_cursor.line).is_some_and(|l| Some(l) == k.map(Line::Row)) {
                return;
            }
            key(c, "", VK_DOWN);
        }
    };
    let general = group_index("一般").unwrap_or(0);
    let hidden = zing_core::prefs::PREFS.iter().position(|p| p.key == "show_hidden").unwrap_or(0);
    v.push(step("設定（鍵盤）：Ctrl+, 開啟、↓ 顯示焦點框（在分頁列）", |c| {
        key(c, "c", VIRTUAL_KEY(0xBC));
        key(c, "", VK_DOWN);
    }, move |_, a| {
        expect("焦點", a.focus, Focus::Side)?;
        expect("焦點框", a.side_cursor.visible, true)?;
        expect("分頁列", (cursor(a), a.side_cursor.part), (Line::Top(0), general))
    }));
    v.push(step("設定（鍵盤）：→ Enter 切到「外觀」，← Enter 回到「一般」", move |c| {
        key(c, "", VK_RIGHT);
        key(c, "", VK_RETURN);
        let mid_tab = with_app(|a| a.settings_page().map(|p| p.category)).flatten();
        c.notes.push(("settings_key_tab", format!("{mid_tab:?}")));
        key(c, "", VK_LEFT);
        key(c, "", VK_RETURN);
    }, move |c, a| {
        expect("切到外觀", c.note("settings_key_tab"), Some(format!("{:?}", group_index("外觀"))).as_deref())?;
        expect("回到一般", category(a), Some(general))
    }));
    v.push(step("設定（鍵盤）：↓ 到顯示隱藏檔案，空白鍵切換", move |c| {
        down_to(c, Row::Field(hidden));
        key(c, "", VIRTUAL_KEY(0x20));
    }, |_, a| {
        expect("顯示隱藏檔案", a.show_hidden, true)?;
        expect("沒有變成篩選", a.tab().filter.as_str(), "")
    }));
    v.push(step("截圖：設定頁的鍵盤焦點框", |_| {}, |c, _| screenshot(c, "25-設定鍵盤焦點")));
    let list_view = zing_core::prefs::PREFS.iter().position(|p| p.key == "list.view").unwrap_or(0);
    v.push(step("設定（鍵盤）：焦點移到有說明的項目立即顯示說明，移開就收起", move |c| {
        down_to(c, Row::Field(list_view));
        c.notes.push(("settings_key_info", shown_tip()));
        key(c, "", VK_UP);
        c.notes.push(("settings_key_info_gone", shown_tip()));
    }, |c, _| {
        let tip = c.note("settings_key_info").unwrap_or_default();
        if !tip.contains("調整過檢視") {
            return Err(format!("提示：{tip}"));
        }
        expect("移到沒有說明的項目", c.note("settings_key_info_gone"), Some(""))
    }));
    v.push(step("設定（鍵盤）：Home 到分頁列、↑ 不動、End 到「關閉」", |c| {
        key(c, "", VK_HOME);
        key(c, "", VK_UP);
        key(c, "", VK_END);
    }, move |_, a| {
        expect("底部按鈕", cursor(a), Line::Bottom(0))?;
        expect("只有「關閉」", a.side_targets(Line::Bottom(0)).iter().map(|t| t.0.clone()).collect::<Vec<_>>(), vec![crate::view::Hit::SettingsButton(0)])
    }));
    v.push(step("設定（鍵盤）：Tab 與快速鍵不會作用在對話框後面的清單", |c| {
        key(c, "", VK_TAB);
        key(c, "c", letter('t'));
    }, |_, a| {
        expect("焦點", a.focus, Focus::Side)?;
        expect("設定仍開著", a.settings_page().is_some(), true)?;
        expect("沒有開新分頁", a.panes[a.active_pane].tabs.len(), 1)
    }));
    v.push(step("設定（鍵盤）：Enter 按「關閉」", |c| {
        key(c, "", VK_END);
        key(c, "", VK_RETURN);
    }, move |_, a| {
        expect("設定頁", a.settings_page().is_none(), true)?;
        expect("焦點回到清單", a.focus, Focus::List)?;
        a.set_pref(hidden, "false".into());
        expect("還原", a.show_hidden, false)
    }));
    v.push(step("右側面板：每一行的鍵盤目標與滑鼠命中一致", |_| {}, |_, a| {
        use crate::view::Hit;
        // 設定：每個分頁
        a.exec("settings.open");
        for g in 0..zing_core::prefs::groups().len() {
            a.settings_tab(g);
            check_side_targets(a).map_err(|e| format!("設定分頁 {g}：{e}"))?;
        }
        a.close_side_panels();
        // 主題：展開第一個顏色欄位（色票）
        a.exec("theme.edit");
        a.layout = a.compute_layout();
        let color = a.theme_rows().iter().position(|r| matches!(r, crate::themepanel::Row::Field(i) if zing_core::theme::FIELDS[*i].kind == zing_core::theme::FieldKind::Color));
        if let Some(k) = color {
            a.side_click(Hit::ThemeRow(k), 0.0, 0.0);
        }
        check_side_targets(a).map_err(|e| format!("主題：{e}"))?;
        a.close_side_panels();
        // 自訂命令列：展開第一個按鈕（名稱、圖示、圖示動作）
        a.exec("cmdbar.edit");
        a.layout = a.compute_layout();
        if let Some(k) = a.cmdbar_edit_rows().iter().position(|r| matches!(r, crate::cmdbaredit::Row::Item(_))) {
            a.side_click(Hit::BarEditRow(k), 0.0, 0.0);
        }
        check_side_targets(a).map_err(|e| format!("命令列：{e}"))?;
        a.close_side_panels();
        a.exec("keys.edit");
        check_side_targets(a).map_err(|e| format!("快速鍵：{e}"))?;
        a.close_side_panels();
        expect("焦點", a.focus, Focus::List)
    }));
    // 重新載入設定（config.reload）與設定頁走同一條套用路徑（App::apply_config）
    let reload_with = |f: fn(&mut zing_core::config::Config)| {
        with_app(|a| {
            let mut cfg = a.config.clone();
            // 重新載入以設定檔的主題為準：沿用目前的主題，不影響後面的步驟
            cfg.theme = a.theme_name.clone();
            f(&mut cfg);
            let theme = a.theme.clone();
            a.on_service_msg(crate::services::Msg::ConfigLoaded { config: Box::new(cfg), theme: Some(theme), warnings: Vec::new() });
        });
    };
    v.push(step(
        "設定：重新載入改了 show_hidden 的設定檔",
        move |_| {
            with_app(|a| a.menu_prepared = Some(Default::default()));
            reload_with(|c| {
                c.show_hidden = true;
                c.context_menu.hide_slow = false;
            });
        },
        |_, a| {
            expect("顯示隱藏檔案", a.show_hidden, true)?;
            // 放進去的標記被清掉（之後按鍵停住的計時器可能已重新準備了真的對象）
            expect("右鍵選單重新準備", a.menu_prepared != Some(Default::default()), true)
        },
    ));
    v.push(step(
        "設定：重新載入還原",
        move |_| reload_with(|c| {
            c.show_hidden = false;
            c.context_menu.hide_slow = true;
        }),
        |_, a| {
            expect("顯示隱藏檔案", a.show_hidden, false)?;
            expect("hide_slow", a.config.context_menu.hide_slow, true)
        },
    ));

    // position = middle：整個面板永遠置中，輸入框（子視窗）跟著移動
    let centered = |a: &App| -> Result<f32, String> {
        let lay = a.palette_layout().ok_or("沒有版面")?;
        let (_, h) = a.gfx.size();
        let (top_gap, bottom_gap) = (lay.card.t, h - lay.card.b);
        if (top_gap - bottom_gap).abs() > 2.0 {
            return Err(format!("上方留白 {top_gap:.0}，下方 {bottom_gap:.0}"));
        }
        // 輸入框子視窗與面板的輸入區對齊
        let hwnd = a.edit.as_ref().ok_or("沒有輸入框")?.hwnd;
        let mut wr = windows::Win32::Foundation::RECT::default();
        let mut pt = windows::Win32::Foundation::POINT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut wr);
            pt.y = (wr.top + wr.bottom) / 2;
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(a.hwnd, &mut pt);
        }
        let cy = (lay.input.t + lay.input.b) / 2.0 * a.gfx.scale();
        if (pt.y as f32 - cy).abs() > 2.0 {
            return Err(format!("輸入框中心 {}，輸入區中心 {cy:.0}", pt.y));
        }
        Ok(lay.input.t)
    };
    v.push(step(
        "命令面板：position = middle 時整個面板置中",
        |c| {
            with_app(|a| a.config.palette.position = zing_core::config::PalettePosition::Middle);
            key(c, "cs", letter('p'));
        },
        move |c, a| {
            palette_open(a)?;
            let t = centered(a)?;
            c.notes.push(("palette_middle_t", t.to_string()));
            Ok(())
        },
    ));
    v.push(step("命令面板：篩選後仍置中（輸入框跟著移動）", |_| palette_type("重新整理"), move |c, a| {
        let t = centered(a)?;
        if c.note("palette_middle_t") == Some(t.to_string().as_str()) { Err("輸入框沒有移動".into()) } else { Ok(()) }
    }));
    v.push(step(
        "命令面板：關閉並還原設定（middle）",
        |_| {
            palette_key(VK_ESCAPE);
            with_app(|a| a.config.palette.position = zing_core::config::PalettePosition::Top);
        },
        |_, a| palette_closed(a),
    ));

    // ------------------------------------------------ 拖放（直接呼叫視窗的 IDropTarget）
    v.push(
        step(
            "拖放：來回經過兩個資料夾後放下（複製）",
            {
                let src = ctx.sub("拖放來源.txt");
                move |c| {
                    let (Some(pa), Some(pb)) = (row_pos("資料夾A"), row_pos("資料夾B")) else {
                        c.notes.push(("drop_error", "找不到資料夾列".into()));
                        return;
                    };
                    let over: Vec<_> = (0..12).map(|i| if i % 2 == 0 { pa } else { pb }).collect();
                    simulate_drop(c, &src, &over, pb, true);
                }
            },
            {
                let (src, copied) = (ctx.sub("拖放來源.txt"), path::join(&dir_b, "拖放來源.txt"));
                move |c, a| {
                    if let Some(e) = c.note("drop_error") {
                        return Err(e.to_string());
                    }
                    // 每次拖曳只解析一次各資料夾（快取）：兩個資料夾 → 2 次
                    expect("解析放置目標次數", c.note("resolves"), Some("2"))?;
                    expect("經過時標示資料夾列", c.note("hovered"), Some("11/11"))?;
                    expect("經過時的效果（複製）", c.note("over_effect"), Some("1"))?;
                    expect("放下後清除標示", a.drop_hover, None)?;
                    expect("回報給來源的效果（複製）", c.note("drop_effect"), Some("1"))?;
                    drop_fast(c)?;
                    if !exists(&copied) {
                        return Err("檔案沒有複製到資料夾B".into());
                    }
                    if exists(&src) { Ok(()) } else { Err("來源檔案不見了（應為複製）".into()) }
                }
            },
        )
        .slow(),
    );

    v.push(
        step(
            "拖放：同磁碟放下（移動）",
            {
                let src = ctx.sub("報告 9.txt");
                move |c| match row_pos("資料夾A") {
                    Some(pa) => simulate_drop(c, &src, &[pa, pa], pa, false),
                    None => c.notes.push(("drop_error", "找不到資料夾列".into())),
                }
            },
            {
                let (src, moved) = (ctx.sub("報告 9.txt"), path::join(&dir_a, "報告 9.txt"));
                move |c, a| {
                    if let Some(e) = c.note("drop_error") {
                        return Err(e.to_string());
                    }
                    // 最佳化移動：目標自己搬移，回報 DROPEFFECT_NONE，來源不會再刪除原檔
                    expect("回報給來源的效果（無）", c.note("drop_effect"), Some("0"))?;
                    drop_fast(c)?;
                    if !exists(&moved) || exists(&src) {
                        return Err("檔案沒有移到資料夾A".into());
                    }
                    if names(a).iter().any(|n| n == "報告 9.txt") { Err("清單沒有更新".into()) } else { Ok(()) }
                }
            },
        )
        .slow(),
    );

    // 7-Zip、WinRAR 這類來源：拖曳時先解壓縮到暫存資料夾，不支援非同步，DoDragDrop 一返回就刪除暫存資料夾。
    // Drop 必須等作業用完檔案才返回（等待中訊息照常處理），否則背景作業開始時檔案已經不見了
    let unpacked = path::join(&d, "7z暫存");
    v.push(
        step(
            "拖放：來源不支援非同步、放下後立即刪除暫存檔（7-Zip）",
            {
                let unpacked = unpacked.clone();
                move |c| {
                    let src = path::join(&unpacked, "解壓縮的檔案.txt");
                    harness_io(|| {
                        let _ = std::fs::create_dir_all(&unpacked);
                        let _ = std::fs::write(&src, "7-Zip 的暫存檔");
                    });
                    // 這個資料夾當成系統的暫存資料夾（測試資料夾本身可能就在暫存資料夾裡）
                    *crate::shell::TEST_TRANSIENT_DIR.lock().unwrap() = Some(unpacked.clone());
                    match row_pos("資料夾A") {
                        Some(pa) => simulate_drop(c, &src, &[pa, pa], pa, false),
                        None => c.notes.push(("drop_error", "找不到資料夾列".into())),
                    }
                    *crate::shell::TEST_TRANSIENT_DIR.lock().unwrap() = None;
                    // 來源的 DoDragDrop 返回：刪除暫存資料夾
                    harness_io(|| {
                        let _ = std::fs::remove_dir_all(&unpacked);
                    });
                }
            },
            {
                let moved = path::join(&dir_a, "解壓縮的檔案.txt");
                move |c, _| {
                    if let Some(e) = c.note("drop_error") {
                        return Err(e.to_string());
                    }
                    let text = harness_io(|| std::fs::read_to_string(&moved).ok());
                    expect("放進資料夾A的內容", text.as_deref(), Some("7-Zip 的暫存檔"))?;
                    harness_io(|| std::fs::remove_file(&moved)).map_err(|e| e.to_string())
                }
            },
        )
        .slow(),
    );

    v.push(
        step(
            "拖放：來源支援非同步：Drop 立即返回，作業完成才通知來源（EndOperation）",
            {
                let src = ctx.sub("非同步來源.txt");
                move |c| {
                    harness_io(|| {
                        let _ = std::fs::write(&src, "async");
                    });
                    match row_pos("資料夾A") {
                        Some(pa) => simulate_drop_from(c, &src, &[pa, pa], pa, true, true),
                        None => c.notes.push(("drop_error", "找不到資料夾列".into())),
                    }
                }
            },
            {
                let (src, copied) = (ctx.sub("非同步來源.txt"), path::join(&dir_a, "非同步來源.txt"));
                move |c, _| {
                    if let Some(e) = c.note("drop_error") {
                        return Err(e.to_string());
                    }
                    drop_fast(c)?;
                    let state = *ASYNC_SOURCE.lock().unwrap();
                    expect("呼叫 StartOperation", state.0, true)?;
                    // 1 = DROPEFFECT_COPY
                    expect("作業完成後 EndOperation（成功, 複製）", state.1, Some((true, 1)))?;
                    if !exists(&copied) {
                        return Err("檔案沒有複製到資料夾A".into());
                    }
                    harness_io(|| {
                        let _ = std::fs::remove_file(&copied);
                        std::fs::remove_file(&src)
                    })
                    .map_err(|e| e.to_string())
                }
            },
        )
        .slow(),
    );

    // 網路磁碟等的路徑在背景解析（TEST_PARSE_IN_BACKGROUND 把本機路徑當成網路路徑）
    v.push(
        step(
            "拖放：網路位置的放置目標在背景解析，進入時不卡住、好了就能放",
            {
                let src = ctx.sub("拖放來源.txt");
                move |c| {
                    let (Some(target), Some(pa)) = (crate::window::drop_target(), row_pos("資料夾A")) else {
                        c.notes.push(("bg_drop_error", "沒有放置目標或找不到資料夾列".into()));
                        return;
                    };
                    let data = {
                        let _allow = zing_core::guard::allow_io("冒煙測試扮演拖曳來源");
                        crate::shell::data_object(std::slice::from_ref(&src))
                    };
                    let Ok(data) = data else {
                        c.notes.push(("bg_drop_error", "無法建立資料物件".into()));
                        return;
                    };
                    crate::shell::TEST_PARSE_IN_BACKGROUND.store(true, std::sync::atomic::Ordering::Relaxed);
                    let keys = MODIFIERKEYS_FLAGS(MK_LBUTTON.0);
                    let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
                    let s = screen_point(c.hwnd, pa);
                    let pt = POINTL { x: s.x, y: s.y };
                    let before = crate::shell::DROP_RESOLVES.load(std::sync::atomic::Ordering::Relaxed);
                    unsafe {
                        let mut eff = all;
                        let t = Instant::now();
                        let _ = target.DragEnter(&data, keys, pt, &mut eff);
                        c.notes.push(("bg_enter_ms", format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)));
                        c.notes.push(("bg_enter_effect", eff.0.to_string()));
                        // COM 在拖曳中一直呼叫 DragOver：解析好之後的那一次就能放
                        let t = Instant::now();
                        while eff.0 == 0 && t.elapsed() < Duration::from_secs(2) {
                            crate::window::exclude_from_stall(|| std::thread::sleep(Duration::from_millis(10)));
                            eff = all;
                            let _ = target.DragOver(keys, pt, &mut eff);
                        }
                        c.notes.push(("bg_ready_effect", eff.0.to_string()));
                        let _ = target.DragLeave();
                    }
                    let resolves = crate::shell::DROP_RESOLVES.load(std::sync::atomic::Ordering::Relaxed) - before;
                    c.notes.push(("bg_resolves", resolves.to_string()));
                    crate::shell::TEST_PARSE_IN_BACKGROUND.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            },
            |c, a| {
                if let Some(e) = c.note("bg_drop_error") {
                    return Err(e.to_string());
                }
                expect("解析中進入的效果（不能放）", c.note("bg_enter_effect"), Some("0"))?;
                let ms: f64 = c.note("bg_enter_ms").and_then(|v| v.parse().ok()).unwrap_or(f64::MAX);
                if ms > 30.0 {
                    return Err(format!("DragEnter 阻塞 UI 執行緒 {ms:.0} ms"));
                }
                if c.note("bg_ready_effect") == Some("0") {
                    return Err("背景解析好之後仍然不能放".into());
                }
                expect("建立放置目標次數", c.note("bg_resolves"), Some("1"))?;
                expect("離開後清除標示", a.drop_hover, None)
            },
        )
        .slow(),
    );
    v.push(
        step(
            "拖放：停在資料夾上一下就打開它",
            {
                let src = ctx.sub("拖放來源.txt");
                move |c| {
                    let (Some(target), Some(pa)) = (crate::window::drop_target(), row_pos("資料夾A")) else {
                        c.notes.push(("spring_error", "沒有放置目標或找不到資料夾列".into()));
                        return;
                    };
                    let data = {
                        let _allow = zing_core::guard::allow_io("冒煙測試扮演拖曳來源");
                        crate::shell::data_object(std::slice::from_ref(&src))
                    };
                    let Ok(data) = data else {
                        c.notes.push(("spring_error", "無法建立資料物件".into()));
                        return;
                    };
                    let s = screen_point(c.hwnd, pa);
                    let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
                    unsafe {
                        let _ = target.DragEnter(&data, MODIFIERKEYS_FLAGS(MK_LBUTTON.0), POINTL { x: s.x, y: s.y }, &mut eff);
                    }
                }
            },
            {
                let dir_a = dir_a.clone();
                move |c, a| {
                    if let Some(e) = c.note("spring_error") {
                        return Err(e.to_string());
                    }
                    at(a, &dir_a)
                }
            },
        )
        .slow(),
    );
    v.push(step(
        "拖放：離開後回到原本的資料夾",
        |_| {
            if let Some(target) = crate::window::drop_target() {
                unsafe {
                    let _ = target.DragLeave();
                }
            }
            exec("nav.back");
        },
        {
            let d = d.clone();
            move |_, a| {
                expect("停住的對象", a.spring.clone(), None)?;
                at(a, &d)
            }
        },
    ));
    v.push(step("背景拖出：列會延後啟用；略過來源與原資料夾，Ctrl 可複製回原處", |_| {}, |_, a| {
        let pane = a.active_pane;
        let layout = a.compute_layout();
        let pl = &layout.panes[pane];
        let row = |name| {
            let i = a.panes[pane].tab().find_view(name)?;
            let r = a.item_rect(pane, i)?;
            Some((pl.cols[0].0 + 40.0, (r.t + r.b) / 2.0))
        };
        let (sx, sy) = row("資料夾B").ok_or("找不到來源")?;
        let (tx, ty) = row("資料夾A").ok_or("找不到目標")?;
        let (hx, hy) = (sx, (pl.header.t + pl.header.b) / 2.0);
        let dir = a.panes[pane].tab().path.clone();
        expect("清單列延後啟用", a.defers_mouse_activation(sx, sy), true)?;
        expect("欄標題立即啟用", a.defers_mouse_activation(hx, hy), false)?;
        a.drag_sources = crate::input::DragSources::new(vec![path::join(&dir, "資料夾B")]);
        let other = a.drop_target_at(tx, ty, false);
        let source = a.drop_target_at(sx, sy, true);
        let highlight = a.drop_hover;
        let parent = a.drop_target_at(hx, hy, false);
        let copy = a.drop_target_at(hx, hy, true);
        a.drag_sources = Default::default();
        a.drop_hover = None;
        expect("其他資料夾可放置", other, Some(path::join(&dir, "資料夾A")))?;
        expect("來源資料夾不能放置", source, None)?;
        expect("來源無標示", highlight, None)?;
        expect("原處不能移動", parent, None)?;
        expect("原處可複製", copy, Some(dir))
    }));
    v.push(
        step(
            "拖出：網路位置的項目在背景解析，好了還按著才開始拖曳",
            |c| {
                let Some(at) = row_pos("資料夾B") else { return };
                *crate::shell::TEST_DRAG_OUT.lock().unwrap() = None;
                crate::shell::TEST_PARSE_IN_BACKGROUND.store(true, std::sync::atomic::Ordering::Relaxed);
                let h = c.hwnd;
                send(h, WM_MOUSEMOVE, 0, mouse_lparam(h, at));
                send(h, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, mouse_lparam(h, at));
                send(h, WM_MOUSEMOVE, MK_LBUTTON.0 as usize, mouse_lparam(h, (at.0 + 40.0, at.1)));
                let pending = with_app(|a| matches!(a.press, Some(crate::app::Press::DragOut { .. }))).unwrap_or(false);
                c.notes.push(("drag_pending", pending.to_string()));
            },
            |c, a| {
                expect("超過拖曳距離時等背景解析", c.note("drag_pending"), Some("true"))?;
                expect("拖出的項目數", *crate::shell::TEST_DRAG_OUT.lock().unwrap(), Some(1))?;
                expect("開始拖曳後不再按著", a.press.is_none(), true)
            },
        )
        .slow(),
    );
    v.push(step(
        "拖出：解析好之前放開就取消",
        |c| {
            let Some(at) = row_pos("資料夾B") else { return };
            let h = c.hwnd;
            send(h, WM_LBUTTONUP, 0, mouse_lparam(h, (at.0 + 40.0, at.1)));
            *crate::shell::TEST_DRAG_OUT.lock().unwrap() = None;
            send(h, WM_MOUSEMOVE, 0, mouse_lparam(h, at));
            send(h, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, mouse_lparam(h, at));
            send(h, WM_MOUSEMOVE, MK_LBUTTON.0 as usize, mouse_lparam(h, (at.0 + 40.0, at.1)));
            let pending = with_app(|a| matches!(a.press, Some(crate::app::Press::DragOut { .. }))).unwrap_or(false);
            c.notes.push(("drag_pending2", pending.to_string()));
            send(h, WM_LBUTTONUP, 0, mouse_lparam(h, (at.0 + 40.0, at.1)));
        },
        {
            // 背景解析的結果送回來之後才能確定沒有開始拖曳：等 300 ms
            let mut since: Option<Instant> = None;
            move |c, a| {
                let t = *since.get_or_insert_with(Instant::now);
                if t.elapsed() < Duration::from_millis(300) {
                    return Err("等背景解析的結果".into());
                }
                crate::shell::TEST_PARSE_IN_BACKGROUND.store(false, std::sync::atomic::Ordering::Relaxed);
                expect("超過拖曳距離時等背景解析", c.note("drag_pending2"), Some("true"))?;
                expect("放開後沒有開始拖曳", *crate::shell::TEST_DRAG_OUT.lock().unwrap(), None)?;
                expect("沒有按著", a.press.is_none(), true)
            }
        },
    ));

    // ------------------------------------------------ 樹狀列
    v.push(step(
        "樹狀列：可見的節點已預先載入（點擊前就知道能否展開）",
        {
            let d = d.clone();
            move |c| {
                // 前面的步驟進入過子資料夾，目前資料夾的節點已展開：先收合
                let pos = with_app(|a| {
                    a.tree.find(&d).filter(|&i| a.tree.nodes[i].expanded).and_then(|i| tree_arrow_pos(a, i))
                })
                .flatten();
                click(c, "", pos);
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                let i = a.tree.find(&d).ok_or("樹狀列沒有目前資料夾")?;
                let n = &a.tree.nodes[i];
                expect("收合", n.expanded, false)?;
                expect("預先載入", n.probe, Probe::Done)?;
                let names = n.prefetched.as_ref().map(|c| c.names.clone()).unwrap_or_default();
                if !names.iter().any(|x| x == "資料夾A") || !names.iter().any(|x| x == "資料夾B") {
                    return Err(format!("預先載入的子資料夾：{names:?}"));
                }
                if names.iter().any(|x| x == ".jobs") {
                    return Err("包含隱藏資料夾".into());
                }
                expect("箭頭", n.arrow(), true)
            }
        },
    ));
    v.push(step(
        "樹狀列：點箭頭立即展開（不等待列舉）",
        {
            let d = d.clone();
            move |c| {
                let pos = with_app(|a| a.tree.find(&d).and_then(|i| tree_arrow_pos(a, i))).flatten();
                click(c, "", pos);
                // 點擊的訊息處理完時就應該已經展開
                let now = with_app(|a| a.tree.find(&d).is_some_and(|i| a.tree.nodes[i].expanded)).unwrap_or(false);
                c.notes.push(("tree_expand_sync", now.to_string()));
            }
        },
        {
            let (d, dir_a) = (d.clone(), dir_a.clone());
            move |c, a| {
                expect("點擊時已展開", c.note("tree_expand_sync"), Some("true"))?;
                let i = a.tree.find(&d).ok_or("找不到節點")?;
                expect("展開", a.tree.nodes[i].expanded, true)?;
                let k = a.tree.find(&dir_a).ok_or("沒有 資料夾A 子節點")?;
                expect("子節點深度", a.tree.nodes[k].depth, a.tree.nodes[i].depth + 1)
            }
        },
    ));
    v.push(step("樹狀列：沒有子資料夾的節點不顯示箭頭", |_| {}, {
        let dir_a = dir_a.clone();
        move |_, a| {
            let k = a.tree.find(&dir_a).ok_or("沒有 資料夾A 子節點")?;
            let n = &a.tree.nodes[k];
            expect("預先載入", n.probe, Probe::Done)?;
            expect("有子資料夾", n.subdirs, Some(false))?;
            expect("箭頭", n.arrow(), false)
        }
    }));
    // 在別處（不經 zing）新增、刪除子資料夾：展開中的節點自動更新
    let outside = path::join(&d, "樹狀列外部新增");
    v.push(step(
        "樹狀列：在別處新增子資料夾，展開中的節點自動出現",
        {
            let outside = outside.clone();
            // 在背景做：測試資料夾可能在慢的硬碟上
            move |_| drop(std::thread::spawn(move || std::fs::create_dir(&outside)))
        },
        {
            let (d, outside) = (d.clone(), outside.clone());
            move |_, a| {
                let k = a.tree.find(&outside).ok_or("樹狀列還沒有新的子資料夾")?;
                expect("子節點深度", a.tree.nodes[k].depth, a.tree.nodes[a.tree.find(&d).ok_or("找不到節點")?].depth + 1)
            }
        },
    ));
    v.push(step(
        "樹狀列：在別處刪除子資料夾，節點自動移除",
        {
            let outside = outside.clone();
            move |_| drop(std::thread::spawn(move || std::fs::remove_dir(&outside)))
        },
        move |_, a| expect("節點", a.tree.find(&outside), None),
    ));
    // 開著的資料夾被刪除：資料夾監看看不到自己被刪除，由上層的子資料夾變更（樹狀列監看）或重新整理發現，移到仍存在的上層
    let gone_top = path::join(&d, "外部刪除");
    let gone_inner = path::join(&gone_top, "內層");
    v.push(step(
        "目前資料夾被刪除：進入「外部刪除\\內層」",
        {
            let gone_inner = gone_inner.clone();
            move |_| {
                let _ = harness_io(|| std::fs::create_dir_all(&gone_inner));
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, gone_inner.clone(), true);
                });
            }
        },
        {
            let gone_inner = gone_inner.clone();
            move |_, a| {
                expect("路徑", a.tab().path.as_str(), gone_inner.as_str())?;
                expect("列舉完成", a.tab().shown(), true)
            }
        },
    ));
    v.push(step(
        "目前資料夾被刪除：在別處刪除上層，分頁移到仍存在的資料夾",
        {
            let gone_top = gone_top.clone();
            move |_| {
                with_app(|a| a.status_log.clear());
                drop(std::thread::spawn(move || std::fs::remove_dir_all(&gone_top)))
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                expect("路徑", a.tab().path.as_str(), d.as_str())?;
                expect("沒有錯誤", a.tab().error.as_deref(), None)?;
                // 移過去之後 on_navigate 的腳本（nav:…）會在同一批訊息中蓋掉狀態列，所以看記錄
                if a.status_log.iter().any(|s| s.contains("資料夾已不存在")) {
                    Ok(())
                } else {
                    Err(format!("狀態列沒有顯示資料夾已不存在：{:?}", a.status_log))
                }
            }
        },
    ));
    v.push(step(
        "目前資料夾被刪除：進入「外部刪除」",
        {
            let gone_top = gone_top.clone();
            move |_| {
                let _ = harness_io(|| std::fs::create_dir_all(&gone_top));
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, gone_top.clone(), true);
                });
            }
        },
        {
            let gone_top = gone_top.clone();
            move |_, a| {
                expect("路徑", a.tab().path.as_str(), gone_top.as_str())?;
                expect("列舉完成", a.tab().shown(), true)
            }
        },
    ));
    v.push(step(
        "目前資料夾被刪除：刪除後按 F5",
        {
            let gone_top = gone_top.clone();
            move |_| {
                let _ = harness_io(|| std::fs::remove_dir(&gone_top));
                exec("nav.refresh");
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                expect("路徑", a.tab().path.as_str(), d.as_str())?;
                expect("沒有錯誤", a.tab().error.as_deref(), None)
            }
        },
    ));
    v.push(step("目前資料夾被刪除：輸入不存在的路徑只顯示錯誤", {
        let gone_top = gone_top.clone();
        move |_| {
            with_app(|a| {
                let p = a.active_pane;
                a.navigate(p, gone_top.clone(), true);
            });
        }
    }, {
        let gone_top = gone_top.clone();
        move |_, a| {
            expect("路徑", a.tab().path.as_str(), gone_top.as_str())?;
            expect("錯誤", a.tab().error.is_some(), true)
        }
    }));
    v.push(step("目前資料夾被刪除：回到測試資料夾（準備樹狀列改名）", {
        let d = d.clone();
        move |_| {
            with_app(|a| {
                let p = a.active_pane;
                a.navigate(p, d.clone(), true);
            });
        }
    }, {
        let d = d.clone();
        move |_, a| {
            expect("路徑", a.tab().path.as_str(), d.as_str())?;
            expect("列舉完成", a.tab().shown(), true)
        }
    }));
    // 壓縮檔當資料夾瀏覽（zip 讀中央目錄、7z 經 Shell 列出；唯讀）。壓縮檔以系統的 tar.exe 建立（名稱用 ASCII：tar 以 ANSI 字碼頁讀參數）
    let arc_src = path::join(&d, "arc-src");
    let (arc_zip, arc_7z, arc_out) = (path::join(&d, "arc-test.zip"), path::join(&d, "arc-test.7z"), path::join(&d, "arc-out"));
    v.push(
        step(
            "壓縮檔：建立測試用的 zip 與 7z",
            {
                let (d, arc_src) = (d.clone(), arc_src.clone());
                move |_| {
                    harness_io(|| {
                        let _ = std::fs::create_dir_all(path::join(&arc_src, "sub"));
                        let _ = std::fs::write(path::join(&arc_src, "readme.txt"), "zing");
                        let _ = std::fs::write(path::join(&arc_src, r"sub\a.txt"), "a");
                        let tar = std::path::Path::new(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join(r"System32\tar.exe");
                        for name in ["arc-test.zip", "arc-test.7z"] {
                            let _ = crate::services::shell_command(&format!("\"{}\" -a -cf ..\\{name} readme.txt sub", tar.display()), Some(&arc_src)).status();
                        }
                        let _ = crate::services::shell_command(&format!("\"{}\" -a -cf arc-nest.zip arc-test.zip", tar.display()), Some(&d)).status();
                    });
                    with_app(|a| {
                        let p = a.active_pane;
                        a.navigate(p, d.clone(), false);
                    });
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    at(a, &d)?;
                    let n = names(a);
                    expect("zip", n.iter().any(|x| x == "arc-test.zip"), true)?;
                    expect("7z", n.iter().any(|x| x == "arc-test.7z"), true)
                }
            },
        )
        .slow(),
    );
    v.push(step(
        "壓縮檔：開啟 zip 像資料夾一樣進入",
        |_| {
            with_app(|a| {
                let tab = a.tab_mut();
                if let Some(i) = tab.find_view("arc-test.zip") {
                    tab.select_only(i);
                }
                a.focus = Focus::List;
                a.open_focused();
            });
        },
        {
            let arc_zip = arc_zip.clone();
            move |_, a| {
                at(a, &arc_zip)?;
                let mut n = names(a);
                n.sort();
                expect("內容", n, vec!["readme.txt".to_string(), "sub".to_string()])?;
                let t = a.tab();
                let sub = t.view.iter().map(|&e| e as usize).find(|&e| t.listing.name_string(e) == "sub");
                expect("sub 是資料夾", sub.map(|e| t.listing.entries[e].is_dir()), Some(true))?;
                expect("不監看", t.watcher.is_none(), true)
            }
        },
    ));
    v.push(step(
        "壓縮檔：進入 zip 裡的資料夾",
        {
            let arc_zip = arc_zip.clone();
            move |_| {
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, path::join(&arc_zip, "sub"), true);
                });
            }
        },
        {
            let arc_zip = arc_zip.clone();
            move |_, a| {
                at(a, &path::join(&arc_zip, "sub"))?;
                expect("內容", names(a), vec!["a.txt".to_string()])
            }
        },
    ));
    v.push(
        step(
        "壓縮檔：唯讀，刪除的按鈕停用、作業不送出",
        {
            let arc_zip = arc_zip.clone();
            move |_| {
                with_app(|a| {
                    a.tab_mut().select_only(0);
                    a.submit_op(crate::shell::FileOp::Delete { paths: vec![path::join(&arc_zip, r"sub\a.txt")], permanent: false });
                });
            }
        },
        |_, a| {
            expect("刪除停用", a.cmd_disabled("file.delete").is_some(), true)?;
            expect("新資料夾停用", a.cmd_disabled("file.newfolder").is_some(), true)?;
            expect("複製可以", a.cmd_disabled("file.copy"), None)?;
            let status = a.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
            expect("狀態列", status.contains("唯讀"), true)?;
            expect("作業", a.jobs.list.iter().any(|j| j.title.contains("a.txt")), false)
        },
    )
    .expect_error());
    v.push(step(
        "壓縮檔：上一層兩次回到壓縮檔所在的資料夾並選取它",
        |_| {
            with_app(|a| {
                a.go_up();
                a.go_up();
            });
        },
        {
            let d = d.clone();
            move |_, a| {
                at(a, &d)?;
                let t = a.tab();
                expect("焦點", t.focused_entry().map(|e| t.listing.name_string(e)), Some("arc-test.zip".to_string()))
            }
        },
    ));
    v.push(
        step(
            "壓縮檔：進入 zip 裡的 zip 所在的壓縮檔",
            {
                let nest = path::join(&d, "arc-nest.zip");
                move |_| {
                    with_app(|a| a.navigate(a.active_pane, nest.clone(), true));
                }
            },
            |_, a| expect("內容", names(a), vec!["arc-test.zip".to_string()]),
        )
        .slow(),
    );
    v.push(
        step(
            "壓縮檔：開啟 zip 裡的 zip，解出來後在 zing 中進入",
            |_| {
                with_app(|a| {
                    a.tab_mut().select_only(0);
                    a.focus = Focus::List;
                    a.open_focused();
                });
            },
            {
                let d = d.clone();
                move |_, a| {
                    let at = a.tab().path.clone();
                    expect("解出來的檔名", path::file_name(&at), "arc-test.zip")?;
                    expect("不在原本的壓縮檔裡", at.starts_with(&d) && at.contains("arc-nest.zip"), false)?;
                    let mut n = names(a);
                    n.sort();
                    expect("內容", n, vec!["readme.txt".to_string(), "sub".to_string()])
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "壓縮檔：7z 經 Shell 列出",
            {
                let arc_7z = arc_7z.clone();
                move |_| {
                    with_app(|a| {
                        let p = a.active_pane;
                        a.navigate(p, arc_7z.clone(), true);
                    });
                }
            },
            {
                let arc_7z = arc_7z.clone();
                move |_, a| {
                    at(a, &arc_7z)?;
                    let mut n = names(a);
                    n.sort();
                    expect("內容", n, vec!["readme.txt".to_string(), "sub".to_string()])
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "壓縮檔：解壓縮到壓縮檔旁邊後仍留在壓縮檔裡",
            {
                let (arc_7z, d) = (arc_7z.clone(), d.clone());
                move |_| {
                    with_app(|a| {
                        a.submit_op(crate::shell::FileOp::Transfer { sources: vec![path::join(&arc_7z, "readme.txt")], dest: d.clone(), mov: false })
                    });
                }
            },
            {
                let (arc_7z, made) = (arc_7z.clone(), path::join(&d, "readme.txt"));
                // 作業完成後在背景確認分頁的資料夾還在，等它做完（沒有結果可以看）
                let done_at = std::cell::Cell::new(None);
                move |_, a| {
                    if a.jobs.list.iter().any(|j| !j.is_finished()) || !harness_io(|| std::path::Path::new(&made).is_file()) {
                        return Err("還沒完成".into());
                    }
                    let at_time = done_at.get().unwrap_or_else(std::time::Instant::now);
                    done_at.set(Some(at_time));
                    at(a, &arc_7z)?;
                    if at_time.elapsed().as_millis() < 500 { Err("等待確認".into()) } else { Ok(()) }
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "壓縮檔：從 zip 複製出來",
            {
                let (arc_zip, arc_out) = (arc_zip.clone(), arc_out.clone());
                move |_| {
                    let _ = harness_io(|| std::fs::create_dir_all(&arc_out));
                    with_app(|a| {
                        a.submit_op(crate::shell::FileOp::Transfer { sources: vec![path::join(&arc_zip, "readme.txt")], dest: arc_out.clone(), mov: false })
                    });
                }
            },
            {
                let arc_out = arc_out.clone();
                move |_, _| {
                    let out = path::join(&arc_out, "readme.txt");
                    match harness_io(|| std::fs::read_to_string(&out)) {
                        Ok(t) => expect("內容", t.as_str(), "zing"),
                        Err(_) => Err("還沒複製出來".into()),
                    }
                }
            },
        )
        .slow(),
    );
    v.push(
        step("壓縮檔：到目的資料夾貼上 zip 裡的檔案", {
            let arc_out = arc_out.clone();
            move |_| {
                with_app(|a| a.navigate(a.active_pane, arc_out.clone(), true));
            }
        }, {
            let arc_out = arc_out.clone();
            move |_, a| {
                at(a, &arc_out)?;
                let (sources, dest) = (vec![path::join(&arc_zip, r"sub\a.txt")], arc_out.clone());
                a.on_service_msg(crate::services::Msg::Paste { sources, dest, cut: false });
                Ok(())
            }
        })
        .slow(),
    );
    v.push(step("壓縮檔：貼上後選取解壓縮出來的檔案", |_| {}, |_, a| {
        expect("選取", selected(a), vec!["a.txt".to_string()])?;
        expect("可以復原", a.can_undo(), true)
    }).slow());
    v.push(step("壓縮檔：回到測試資料夾（清除這幾步建的檔案）", {
        let d = d.clone();
        let made = [arc_src.clone(), arc_out.clone(), path::join(&d, "arc-test.zip"), path::join(&d, "arc-nest.zip"), arc_7z.clone(), path::join(&d, "readme.txt")];
        move |_| {
            harness_io(|| {
                for p in &made {
                    let _ = std::fs::remove_dir_all(p).or_else(|_| std::fs::remove_file(p));
                }
            });
            with_app(|a| {
                let p = a.active_pane;
                a.navigate(p, d.clone(), true);
            });
        }
    }, {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    // 資料夾比對與同步（compare.rs）：左右兩個窗格。同步只測「只在右邊 → 左邊」的複製（覆蓋、刪除會用到資源回收筒，
    // 計畫的規則由 zing_core::foldercompare 的單元測試涵蓋）
    let (cmp_l, cmp_r) = (path::join(&d, "cmp-left"), path::join(&d, "cmp-right"));
    v.push(
        step(
            "比對：兩個窗格分別開著要比對的資料夾",
            {
                let (cmp_l, cmp_r) = (cmp_l.clone(), cmp_r.clone());
                move |_| {
                    harness_io(|| {
                        let now = std::time::SystemTime::now();
                        let old = now - Duration::from_secs(3600);
                        let put = |dir: &str, rel: &str, text: &str, at: std::time::SystemTime| {
                            let p = path::join(dir, rel);
                            let _ = std::fs::create_dir_all(path::parent(&p).unwrap_or_default());
                            let _ = std::fs::write(&p, text);
                            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p) {
                                let _ = f.set_modified(at);
                            }
                        };
                        put(&cmp_l, "same.txt", "same", old);
                        put(&cmp_r, "same.txt", "same", old);
                        put(&cmp_l, "new.txt", "newer and longer", now);
                        put(&cmp_r, "new.txt", "older", old);
                        put(&cmp_l, "same-content.txt", "identical", now);
                        put(&cmp_r, "same-content.txt", "identical", old);
                        put(&cmp_l, "only-left.txt", "l", now);
                        put(&cmp_r, "only-right.txt", "r", now);
                        put(&cmp_l, r"sub\a.txt", "a2", now);
                        put(&cmp_r, r"sub\a.txt", "a1", old);
                    });
                    with_app(|a| {
                        if a.panes.len() < 2 {
                            a.exec("pane.split");
                        }
                        a.navigate(0, cmp_l.clone(), true);
                        a.navigate(1, cmp_r.clone(), true);
                    });
                }
            },
            {
                let (cmp_l, cmp_r) = (cmp_l.clone(), cmp_r.clone());
                move |_, a| {
                    expect("窗格數", a.panes.len(), 2)?;
                    expect("左", a.panes[0].tab().path.as_str(), cmp_l.as_str())?;
                    expect("右", a.panes[1].tab().path.as_str(), cmp_r.as_str())?;
                    expect("可以比對", a.cmd_disabled("folder.compare"), None)
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "比對：列出差異（含子資料夾），相同的不列",
            |_| {
                with_app(|a| a.exec("folder.compare"));
            },
            |_, a| {
                let cp = a.compare_panel().ok_or("比對的對話框沒有開")?;
                if cp.state != crate::compare::State::Done {
                    return Err(format!("{:?}", cp.state));
                }
                use zing_core::foldercompare::Kind;
                let got: Vec<(String, Kind)> = cp.diffs.iter().map(|d| (d.rel.clone(), d.kind)).collect();
                expect(
                    "差異",
                    got,
                    vec![
                        ("new.txt".to_string(), Kind::LeftNewer),
                        ("only-left.txt".to_string(), Kind::OnlyLeft),
                        ("only-right.txt".to_string(), Kind::OnlyRight),
                        ("same-content.txt".to_string(), Kind::LeftNewer),
                        (r"sub\a.txt".to_string(), Kind::LeftNewer),
                    ],
                )?;
                expect("在視窗中央的對話框", a.layout.side_dialog, true)?;
                check_side_targets(a)
            },
        )
        .slow(),
    );
    v.push(
        step(
            "比對：比對內容，內容相同的從清單拿掉",
            |_| {
                with_app(|a| a.compare_click(crate::view::Hit::ComparePart(crate::compare::PART_CONTENT)));
            },
            |_, a| {
                let cp = a.compare_panel().ok_or("比對的對話框沒有開")?;
                if cp.checking {
                    return Err("比對內容中".into());
                }
                expect("same-content.txt", cp.diffs.iter().any(|d| d.rel == "same-content.txt"), false)?;
                expect("其他差異", cp.diffs.len(), 4)
            },
        )
        .slow(),
    );
    v.push(
        step(
            "比對：方向選「左 ← 右」後同步，只在右邊的複製到左邊，完成後重新比對",
            |_| {
                with_app(|a| {
                    a.set_compare_direction(zing_core::foldercompare::Direction::RightToLeft);
                    a.compare_click(crate::view::Hit::CompareButton(0));
                    // 確認的卡片：Enter 是「同步」
                    a.confirm_key(0x0D);
                });
            },
            {
                let cmp_l = cmp_l.clone();
                move |_, a| {
                    if !harness_io(|| std::path::Path::new(&path::join(&cmp_l, "only-right.txt")).exists()) {
                        return Err("還沒複製過去".into());
                    }
                    let cp = a.compare_panel().ok_or("比對的對話框沒有開")?;
                    if cp.state != crate::compare::State::Done {
                        return Err("重新比對中".into());
                    }
                    expect("only-right.txt", cp.diffs.iter().any(|d| d.rel == "only-right.txt"), false)?;
                    expect("復原", a.undo_label().map(String::from), Some("同步資料夾".to_string()))
                }
            },
        )
        .slow(),
    );
    v.push(step(
        "比對：關閉對話框、回到一個窗格（清除這幾步建的資料夾）",
        {
            let d = d.clone();
            let made = [cmp_l.clone(), cmp_r.clone()];
            move |_| {
                harness_io(|| {
                    for p in &made {
                        let _ = std::fs::remove_dir_all(p);
                    }
                });
                with_app(|a| {
                    a.compare_click(crate::view::Hit::CompareButton(1));
                    a.active_pane = 1;
                    a.exec("pane.close");
                    a.navigate(0, d.clone(), true);
                });
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                expect("對話框", a.compare_panel().is_none(), true)?;
                expect("窗格數", a.panes.len(), 1)?;
                at(a, &d)
            }
        },
    ));
    // 內建終端機（terminal.rs）：以 cmd 執行（啟動快、輸出固定）
    // 檢查時 App 已借用，直接讀傳進來的
    let term_text = |a: &App| a.terminal.as_ref().map(|t| t.screen.text()).unwrap_or_default();
    v.push(
        step(
            "終端機：開啟，位於目前的資料夾",
            |_| {
                with_app(|a| {
                    a.config.terminal.shell = "cmd".into();
                    a.exec("terminal.toggle");
                });
            },
            {
                let d = d.clone();
                move |_, a| {
                    expect("焦點", a.focus, Focus::Terminal)?;
                    expect("窗格", a.layout.terminal.is_some(), true)?;
                    let text = a.terminal.as_ref().map(|t| t.screen.text()).unwrap_or_default();
                    if text.contains(&format!("{d}>")) { Ok(()) } else { Err(format!("還沒有提示字元：{text:?}")) }
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "終端機：輸入命令，輸出顯示在窗格",
            |_| {
                with_app(|a| a.terminal_send_text("echo zing-terminal-ok\r"));
            },
            {
                let d = d.clone();
                move |_, a| {
                    let text = term_text(a);
                    let n = text.matches("zing-terminal-ok").count();
                    if n < 2 {
                        return Err(format!("出現 {n} 次"));
                    }
                    // 提示字元回來了（殼層又在讀輸入）才算完成：否則下一步的 ↑ 太早送出、叫不回這個命令
                    let after = &text[text.rfind("zing-terminal-ok").unwrap_or(0)..];
                    if after.contains(&format!("{d}>")) { Ok(()) } else { Err("提示字元還沒回來".into()) }
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "終端機：↑、Enter 送給殼層（叫回上一個命令再執行）",
            |c| {
                key(c, "", VK_UP);
                key(c, "", VK_RETURN);
            },
            move |_, a| {
                expect("檔案清單的焦點沒動", a.focus, Focus::Terminal)?;
                let n = term_text(a).matches("zing-terminal-ok").count();
                if n >= 4 { Ok(()) } else { Err(format!("出現 {n} 次")) }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "終端機：terminal.cd 切到目前的資料夾",
            {
                let dir_a = dir_a.clone();
                move |_| {
                    with_app(|a| {
                        let p = a.active_pane;
                        a.navigate(p, dir_a.clone(), true);
                        a.exec("terminal.cd");
                    });
                }
            },
            {
                let dir_a = dir_a.clone();
                move |_, a| {
                    let text = term_text(a);
                    if text.contains(&format!("{dir_a}>")) { Ok(()) } else { Err(format!("提示字元沒有換：{text:?}")) }
                }
            },
        )
        .slow(),
    );
    v.push(step("截圖：終端機", |_| {}, |c, _| screenshot(c, "34-終端機")));
    v.push(step(
        "終端機：Ctrl+` 關閉、回到測試資料夾",
        {
            let d = d.clone();
            move |c| {
                key(c, "c", VIRTUAL_KEY(0xC0));
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, d.clone(), true);
                });
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                expect("終端機", a.terminal.is_none(), true)?;
                expect("窗格", a.layout.terminal.is_none(), true)?;
                expect("焦點", a.focus, Focus::List)?;
                at(a, &d)
            }
        },
    ));
    // 樹狀列就地重新命名：開在它裡面的分頁跟著換路徑
    let (ren_old, ren_new) = (path::join(&d, "樹狀列改名"), path::join(&d, "樹狀列改名後"));
    let ren_inner = path::join(&ren_old, "內層");
    v.push(step(
        "樹狀列改名：進入子資料夾後，在樹狀列按 F2",
        {
            let (ren_old, ren_inner) = (ren_old.clone(), ren_inner.clone());
            move |c| {
                let _ = harness_io(|| std::fs::create_dir_all(&ren_inner));
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, ren_inner.clone(), true);
                    a.focus = Focus::Tree;
                    if let Some(k) = a.tree.find(&ren_old) {
                        a.tree.focus = k;
                    }
                });
                if with_app(|a| a.tree.find(&ren_old).is_some()).unwrap_or(false) {
                    key(c, "", VK_F2);
                }
            }
        },
        {
            let ren_old = ren_old.clone();
            move |_, a| match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::TreeRename { path } if path.eq_ignore_ascii_case(&ren_old)) => {
                    expect("內容", crate::window::edit_text(e.hwnd).as_str(), "樹狀列改名")
                }
                _ => Err("重新命名框沒有出現".into()),
            }
        },
    ));
    v.push(
        step("樹狀列改名：輸入後 Enter，分頁跟著換路徑", |_| edit_commit("樹狀列改名後"), {
            let (ren_old, ren_new) = (ren_old.clone(), ren_new.clone());
            move |_, a| {
                if !exists(&ren_new) || exists(&ren_old) {
                    return Err("磁碟上的名稱沒有改變".into());
                }
                expect("分頁", a.tab().path.as_str(), path::join(&ren_new, "內層").as_str())?;
                // 作業時暫停的監看已恢復
                expect("分頁的監看", a.tab().watcher.is_some(), true)?;
                expect("節點", a.tree.find(&ren_new).is_some(), true)
            }
        })
        .slow(),
    );
    v.push(step("樹狀列改名：回到測試資料夾並清除", {
        let (d, ren_new) = (d.clone(), ren_new.clone());
        move |_| {
            with_app(|a| {
                a.focus = Focus::List;
                let p = a.active_pane;
                a.navigate(p, d.clone(), true);
            });
            let _ = harness_io(|| std::fs::remove_dir_all(&ren_new));
        }
    }, {
        let (d, ren_new) = (d.clone(), ren_new.clone());
        move |_, a| {
            expect("路徑", a.tab().path.as_str(), d.as_str())?;
            expect("節點", a.tree.find(&ren_new), None)
        }
    }));
    v.push(step(
        "樹狀列：再點一次收合",
        {
            let d = d.clone();
            move |c| {
                let pos = with_app(|a| a.tree.find(&d).and_then(|i| tree_arrow_pos(a, i))).flatten();
                click(c, "", pos);
            }
        },
        {
            let (d, dir_a) = (d.clone(), dir_a.clone());
            move |_, a| {
                let i = a.tree.find(&d).ok_or("找不到節點")?;
                expect("收合", a.tree.nodes[i].expanded, false)?;
                expect("子節點", a.tree.find(&dir_a), None)
            }
        },
    ));

    // 收合中的節點不在資料夾監看裡：改名後要丟掉預先載入的舊名稱；我的最愛跟著改
    let renamed_b = path::join(&d, "資料夾B改");
    v.push(step(
        "樹狀列：改名資料夾後收合中的節點與我的最愛更新",
        {
            let dir_b = dir_b.clone();
            move |_| {
                with_app(|a| {
                    a.exec(&format!("favorites.add --path=\"{dir_b}\""));
                    a.submit_op(crate::shell::FileOp::Rename { path: dir_b.clone(), new_name: "資料夾B改".into() });
                });
            }
        },
        {
            let (d, renamed_b) = (d.clone(), renamed_b.clone());
            move |_, a| {
                let i = a.tree.find(&d).ok_or("找不到節點")?;
                let names = a.tree.nodes[i].prefetched.as_ref().map(|c| c.names.clone()).unwrap_or_default();
                if !names.iter().any(|n| n == "資料夾B改") || names.iter().any(|n| n == "資料夾B") {
                    return Err(format!("預先載入的子資料夾：{names:?}"));
                }
                expect("我的最愛", a.favorites.contains(&renamed_b), true)
            }
        },
    ));
    v.push(step(
        "樹狀列：改回原名（清掉我的最愛）",
        {
            let renamed_b = renamed_b.clone();
            move |_| {
                with_app(|a| {
                    a.submit_op(crate::shell::FileOp::Rename { path: renamed_b.clone(), new_name: "資料夾B".into() });
                });
            }
        },
        {
            let dir_b = dir_b.clone();
            move |_, a| {
                if !exists(&dir_b) || !a.favorites.contains(&dir_b) {
                    return Err("沒有改回".into());
                }
                Ok(())
            }
        },
    ));
    v.push(step(
        "樹狀列：移除測試用的我的最愛",
        {
            let dir_b = dir_b.clone();
            move |_| {
                with_app(|a| a.exec(&format!("favorites.remove --path=\"{dir_b}\"")));
            }
        },
        {
            let dir_b = dir_b.clone();
            move |_, a| expect("我的最愛", a.favorites.contains(&dir_b), false)
        },
    ));

    // ------------------------------------------------ 我的最愛的順序
    let fav_order = |a: &App| -> Vec<String> {
        a.tree.nodes.iter().filter(|n| n.kind == crate::model::NodeKind::Favorite).map(|n| n.name.clone()).collect()
    };
    v.push(step(
        "我的最愛：加入兩個資料夾",
        {
            let (dir_a, dir_b) = (dir_a.clone(), dir_b.clone());
            move |_| {
                with_app(|a| {
                    a.exec(&format!("favorites.add --path=\"{dir_a}\""));
                    a.exec(&format!("favorites.add --path=\"{dir_b}\""));
                });
            }
        },
        // 重建樹狀列後要再展開到目前資料夾（完成時焦點會移到它）
        move |_, a| {
            let names = fav_order(a);
            expect("順序", &names[names.len() - 2..], &["資料夾A".to_string(), "資料夾B".to_string()][..])?;
            expect("展開到目前資料夾", a.tree.reveal.is_none(), true)
        },
    ));
    v.push(step(
        "我的最愛：樹狀列 Ctrl+↑ 上移",
        {
            let dir_b = dir_b.clone();
            move |c| {
                with_app(|a| {
                    a.focus = Focus::Tree;
                    let k = a.tree.nodes.iter().position(|n| n.kind == crate::model::NodeKind::Favorite && n.path == dir_b);
                    a.tree.focus = k.unwrap_or(0);
                });
                key(c, "c", VIRTUAL_KEY(0x26));
            }
        },
        move |_, a| {
            let names = fav_order(a);
            expect("順序", &names[names.len() - 2..], &["資料夾B".to_string(), "資料夾A".to_string()][..])?;
            expect("焦點", a.tree.nodes.get(a.tree.focus).map(|n| n.name.as_str()), Some("資料夾B"))?;
            expect("記在工作階段", a.session_snapshot().favorite_order.len(), a.favorites.len())
        },
    ));
    v.push(step(
        "我的最愛：favorites.move 下移",
        {
            let dir_b = dir_b.clone();
            move |_| {
                with_app(|a| a.exec(&format!("favorites.move --by=1 --path=\"{dir_b}\"")));
            }
        },
        move |_, a| {
            let names = fav_order(a);
            expect("順序", &names[names.len() - 2..], &["資料夾A".to_string(), "資料夾B".to_string()][..])
        },
    ));
    let fav_row_pos = |path: &str| -> Option<(f32, f32)> {
        with_app(|a| {
            a.layout = a.compute_layout();
            let k = a.tree.nodes.iter().position(|n| n.kind == crate::model::NodeKind::Favorite && n.path == path)?;
            a.ensure_tree_visible(k);
            a.layout = a.compute_layout();
            let tr = a.layout.tree?;
            let rh = a.row_h();
            Some((tr.l + 80.0, tr.t + 4.0 + k as f32 * rh - a.tree.scroll + rh / 2.0))
        })
        .flatten()
    };
    v.push(step(
        "我的最愛：在樹狀列把資料夾B拖到資料夾A上",
        {
            let (dir_a, dir_b) = (dir_a.clone(), dir_b.clone());
            move |c| drag(c, fav_row_pos(&dir_b), fav_row_pos(&dir_a))
        },
        move |_, a| {
            let names = fav_order(a);
            expect("拖曳結束", a.press.is_none(), true)?;
            expect("順序", &names[names.len() - 2..], &["資料夾B".to_string(), "資料夾A".to_string()][..])
        },
    ));
    v.push(step(
        "樹狀列鍵盤：焦點在資料夾節點時，檔案命令的對象是那個節點（不是清單的選取）",
        move |_| {
            with_app(|a| {
                a.focus = Focus::Tree;
                a.tree.focus = cur_node(a).unwrap_or(0);
                a.exec("file.properties");
            });
        },
        move |_, a| {
            let p = a.tab().path.clone();
            expect("對象", a.tree_command_target(), Some((crate::model::NodeKind::Folder, p.clone())))?;
            expect("複製可以按", a.cmd_disabled("file.copy"), None)?;
            expect("內容", crate::ctxmenu::TEST_PROPERTIES.lock().unwrap().take(), Some(vec![p]))
        },
    ));
    v.push(step(
        "樹狀列鍵盤：在我的最愛節點按 Delete 只從我的最愛移除（資料夾還在）",
        {
            let dir_b = dir_b.clone();
            move |c| {
                with_app(|a| {
                    a.focus = Focus::Tree;
                    let k = a.tree.nodes.iter().position(|n| n.kind == crate::model::NodeKind::Favorite && n.path == dir_b);
                    a.tree.focus = k.unwrap_or(0);
                });
                key(c, "", VIRTUAL_KEY(0x2E));
            }
        },
        {
            let dir_b = dir_b.clone();
            move |_, a| {
                expect("從我的最愛移除", a.favorites.iter().any(|f| f.eq_ignore_ascii_case(&dir_b)), false)?;
                expect("資料夾還在", exists(&dir_b), true)
            }
        },
    ));
    v.push(step(
        "我的最愛：移除測試項目",
        {
            let (dir_a, dir_b) = (dir_a.clone(), dir_b.clone());
            move |_| {
                with_app(|a| {
                    a.exec(&format!("favorites.remove --path=\"{dir_a}\""));
                    a.exec(&format!("favorites.remove --path=\"{dir_b}\""));
                    a.focus = Focus::List;
                });
            }
        },
        move |_, a| {
            if fav_order(a).iter().any(|n| n.starts_with("資料夾")) { Err("沒有移除".into()) } else { Ok(()) }
        },
    ));

    // ------------------------------------------------ 每個資料夾的檢視設定
    v.push(step(
        "資料夾檢視：Ctrl+2 依修改日期排序後進入資料夾A（資料夾A 用預設排序）",
        {
            let dir_a = dir_a.clone();
            move |c| {
                key(c, "c", VIRTUAL_KEY(b'2' as u16));
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, dir_a.clone(), true);
                });
            }
        },
        {
            let (d, dir_a) = (d.clone(), dir_a.clone());
            move |_, a| {
                at(a, &dir_a)?;
                expect("資料夾A 的排序", a.tab().spec, SortSpec::default())?;
                expect("記住測試資料夾的排序", a.folder_views.get(&d).map(|v| v.sort), Some(SortSpec { key: SortKey::Modified, ascending: false }))
            }
        },
    ));
    v.push(step("資料夾檢視：回上一頁時恢復記住的排序", |_| {
        with_app(|a| a.go_back());
    }, {
        let d = d.clone();
        move |_, a| {
            at(a, &d)?;
            expect("排序", a.tab().spec, SortSpec { key: SortKey::Modified, ascending: false })
        }
    }));
    v.push(step("資料夾檢視：Ctrl+1 改回名稱排序（與預設相同也記住）", |c| key(c, "c", VIRTUAL_KEY(b'1' as u16)), {
        let d = d.clone();
        move |_, a| {
            expect("排序", a.tab().spec, SortSpec::default())?;
            expect("記錄", a.folder_views.get(&d).map(|v| v.sort), Some(SortSpec::default()))
        }
    }));
    // 預設檢視（設定「一般 → 檔案清單」）：隔離模式只改記憶體
    let set_prefs = |pairs: &[(&str, &str)]| {
        for &(key, value) in pairs {
            with_app(|a| {
                let i = zing_core::prefs::PREFS.iter().position(|p| p.key == key).expect(key);
                a.set_pref(i, value.into());
            });
        }
    };
    let fresh = format!("{d}\\預設檢視");
    v.push(step(
        "預設檢視：改成大縮圖、依大小遞減；調整過的測試資料夾不變",
        move |_| set_prefs(&[("list.view", "large"), ("list.sort", "size"), ("list.order", "desc")]),
        {
            let d = d.clone();
            move |_, a| {
                at(a, &d)?;
                expect("檢視", a.tab().mode, ViewMode::List)?;
                expect("排序", a.tab().spec, SortSpec::default())
            }
        },
    ));
    v.push(step(
        "預設檢視：進入沒調整過的資料夾就用新的預設",
        {
            let fresh = fresh.clone();
            move |_| {
                let _ = harness_io(|| std::fs::create_dir_all(&fresh));
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, fresh.clone(), true);
                });
            }
        },
        {
            let fresh = fresh.clone();
            move |_, a| {
                at(a, &fresh)?;
                expect("記錄", a.folder_views.get(&fresh).is_none(), true)?;
                expect("檢視", (a.tab().mode, a.tab().thumb), (ViewMode::Thumbnails, 192))?;
                expect("排序", a.tab().spec, SortSpec { key: SortKey::Size, ascending: false })
            }
        },
    ));
    v.push(step(
        "預設檢視：改回清單，開著的沒調整過的資料夾立即跟著換",
        move |_| set_prefs(&[("list.view", "list"), ("list.sort", "name"), ("list.order", "asc")]),
        |_, a| {
            expect("檢視", a.tab().mode, ViewMode::List)?;
            expect("排序", a.tab().spec, SortSpec::default())
        },
    ));
    v.push(step(
        "預設檢視：回到測試資料夾",
        {
            let d = d.clone();
            move |_| {
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, d.clone(), true);
                });
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                at(a, &d)?;
                if a.tab().watcher.is_none() { Err("還沒開始監看".into()) } else { Ok(()) }
            }
        },
    ));
    v.push(step(
        "預設檢視：刪掉測試用的資料夾（清單跟著更新）",
        {
            let fresh = fresh.clone();
            move |_| {
                let _ = harness_io(|| std::fs::remove_dir(&fresh));
            }
        },
        {
            let (d, fresh) = (d.clone(), fresh.clone());
            move |_, a| {
                at(a, &d)?;
                // 監看關閉後才刪得掉：還在就再刪一次、等下一次檢查（之後的縮圖步驟會數項目）
                if exists(&fresh) {
                    let _ = harness_io(|| std::fs::remove_dir(&fresh));
                    return Err("測試用的資料夾還沒刪掉".into());
                }
                // 清單是刪除前列出的：等監看重新整理後不再列出
                let t = a.tab();
                if t.view.iter().any(|&e| t.full_path(e as usize).eq_ignore_ascii_case(&fresh)) {
                    return Err("清單還列著測試用的資料夾".into());
                }
                Ok(())
            }
        },
    ));

    // ------------------------------------------------ 縮圖檢視
    v.push(step("縮圖：Ctrl+Shift+3 切換為中縮圖（沒有欄位標題）", |c| key(c, "cs", VIRTUAL_KEY(b'3' as u16)), |_, a| {
        let t = a.tab();
        expect("檢視", (t.mode, t.thumb), (ViewMode::Thumbnails, 128))?;
        let pl = &a.layout.panes[a.active_pane];
        expect("欄位標題高度", pl.header.h(), 0.0)?;
        let g = a.grid(a.active_pane, pl.list).ok_or("沒有格狀版面")?;
        if g.cols < 2 { Err(format!("欄數 {}", g.cols)) } else { Ok(()) }
    }));
    v.push(
        step("縮圖：新增資料夾後進入命名", |c| {
            if let Some(p) = with_app(|a| path::join(&a.tab().path, "新增資料夾")) {
                c.notes.push(("thumb_new_folder", p));
            }
            key(c, "cs", letter('n'));
        }, |c, a| {
            let p = c.note("thumb_new_folder").ok_or("沒有記下路徑")?.to_string();
            match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.eq_ignore_ascii_case(&p)) => Ok(()),
                _ => Err(format!(
                    "重新命名框沒有出現（{}；最後一次失去焦點：{:?}）",
                    if exists(&p) { "磁碟上有新資料夾" } else { "磁碟上沒有新資料夾" },
                    crate::window::last_edit_blur()
                )),
            }
        })
        .slow(),
    );
    // zing 被停用時開啟輸入框，啟用的過程中輸入框會收到焦點交給自己的 WM_KILLFOCUS（冒煙測試鎖住前景，不會真的停用）
    v.push(step("重新命名框：焦點交給自己不結束", |_| {
        if let Some(e) = edit_hwnd() {
            unsafe {
                SendMessageW(e, WM_KILLFOCUS, Some(WPARAM(e.0 as usize)), Some(LPARAM(0)));
            }
        }
    }, |c, a| {
        let p = c.note("thumb_new_folder").ok_or("沒有記下路徑")?;
        match &a.edit {
            Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.eq_ignore_ascii_case(p)) => Ok(()),
            _ => Err("重新命名框關閉了".into()),
        }
    }));
    v.push(step("縮圖：Esc 取消命名並移除新資料夾", |c| {
        if let Some(e) = edit_hwnd() {
            key_to(e, "", VK_ESCAPE);
        }
        if let Some(p) = c.note("thumb_new_folder").map(str::to_string) {
            let _ = harness_io(|| std::fs::remove_dir(&p));
        }
    }, |_, a| expect("編輯結束", a.edit.is_none(), true)));
    v.push(
        step("縮圖：可見的項目都取得縮圖", |_| {}, |_, a| {
            let n = a.tab().view.len();
            let ready = a.thumbs.ready_count();
            if ready >= n { Ok(()) } else { Err(format!("{ready}/{n} 個縮圖就緒")) }
        })
        .slow(),
    );
    v.push(step("縮圖：另一個視窗（另一個 Thumbs）直接用共用的快取，不再產生", |_| {}, |_, a| {
        let t = a.tab();
        let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
        let before = crate::thumbs::Thumbs::produced();
        let other = crate::thumbs::Thumbs::new(a.notifier.clone(), crate::thumbs::cache_dir(true), crate::thumbs::custom_dir(true));
        let ready = t
            .view
            .iter()
            .map(|&e| e as usize)
            .filter(|&e| other.get(&t.full_path(e), t.listing.entries[e].is_dir(), px, crate::thumbs::stamp(&t.listing.entries[e])).is_some())
            .count();
        other.end_frame();
        expect("就緒", ready, t.view.len())?;
        expect("產生的縮圖數", crate::thumbs::Thumbs::produced(), before)
    }));
    v.push(step("截圖：縮圖檢視", |_| {}, |c, _| screenshot(c, "07-縮圖")));
    v.push(step(
        "縮圖：點格子選取",
        |c| {
            let pos = with_app(|a| {
                a.layout = a.compute_layout();
                a.item_rect(a.active_pane, 2).map(|r| ((r.l + r.r) / 2.0, (r.t + r.b) / 2.0))
            })
            .flatten();
            click(c, "", pos);
        },
        |_, a| {
            let want = names(a)[2].clone();
            expect("選取", selected(a), vec![want])
        },
    ));
    v.push(step(
        "縮圖：方向鍵以格子移動（→ 一格、↓ 一列）",
        |c| {
            key(c, "", VK_HOME);
            key(c, "", VK_RIGHT);
            key(c, "", VK_DOWN);
        },
        |_, a| {
            let p = a.active_pane;
            let cols = a.grid(p, a.layout.panes[p].list).map_or(1, |g| g.cols);
            let want = (1 + cols).min(a.tab().view.len() - 1);
            expect("焦點", a.tab().focus, want)
        },
    ));
    v.push(step("縮圖：格子之間是空白處", |_| {}, |_, a| {
        let p = a.active_pane;
        let (first, second) = (a.item_rect(p, 0).ok_or("沒有第一格")?, a.item_rect(p, 1).ok_or("沒有第二格")?);
        let y = (first.t + first.b) / 2.0;
        expect("格子上", a.hit_test(&a.layout, (first.l + first.r) / 2.0, y), crate::view::Hit::Row(p, 0))?;
        expect("兩格之間", a.hit_test(&a.layout, (first.r + second.l) / 2.0, y), crate::view::Hit::ListEmpty(p))
    }));
    v.push(step("縮圖：Ctrl+滾輪縮小一級", |c| ctrl_wheel(c, list_center(), -120), |_, a| {
        expect("縮圖大小（Ctrl+WheelDown 是 view.thumbsize --delta=-16）", a.tab().thumb, 128 - 16)
    }));
    v.push(
        step(
            "縮圖：沒有封面的資料夾用 Windows 的縮圖",
            {
                let d = d.clone();
                move |_| {
                    let _ = harness_io(|| std::fs::create_dir_all(path::join(&d, "封面測試")));
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
                    let p = path::join(&d, "封面測試");
                    expect("來源", a.thumbs.source(&p, px), Some(crate::thumbs::Source::Shell))
                }
            },
        )
        .slow(),
    );
    // 已取得縮圖之後才放進封面：資料夾的修改時間改變，清單更新後重新取得
    v.push(
        step(
            "縮圖：之後放進 Front.PNG（不分大小寫），資料夾的縮圖跟著換成封面",
            {
                let d = d.clone();
                move |_| {
                    let _ = harness_io(|| std::fs::write(path::join(&path::join(&d, "封面測試"), "Front.PNG"), TINY_PNG));
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
                    let p = path::join(&d, "封面測試");
                    expect("來源", a.thumbs.source(&p, px), Some(crate::thumbs::Source::Cover))
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "縮圖：外部命令產生器（設定 [[thumbnailer]]）",
            {
                let d = d.clone();
                move |_| {
                    let cover = path::join(&path::join(&d, "封面測試"), "Front.PNG");
                    let t = zing_core::config::Thumbnailer {
                        pattern: "*.zt".into(),
                        cmd: format!(r#"cmd /c copy /y "{cover}" "{{out}}""#),
                    };
                    with_app(|a| {
                        a.config.thumbnailers = vec![t.clone()];
                        a.thumbs.set_thumbnailers(vec![t]);
                    });
                    let _ = harness_io(|| std::fs::write(path::join(&d, "外部產生.zt"), b"x"));
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
                    let p = path::join(&d, "外部產生.zt");
                    expect("來源", a.thumbs.source(&p, px), Some(crate::thumbs::Source::Command))
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "縮圖：手動指定（thumb.set，優先於其他來源）",
            {
                let d = d.clone();
                move |_| {
                    let (file, img) = (path::join(&d, "自訂縮圖.zt"), path::join(&d, "自訂縮圖來源.png"));
                    let _ = harness_io(|| std::fs::write(&file, b"x"));
                    let _ = harness_io(|| std::fs::write(&img, TINY_PNG));
                    with_app(|a| a.exec(&format!("thumb.set --path=\"{file}\" --image=\"{img}\"")));
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
                    let p = path::join(&d, "自訂縮圖.zt");
                    expect("來源", a.thumbs.source(&p, px), Some(crate::thumbs::Source::Custom))?;
                    expect("右鍵選單可移除", a.thumbs.is_custom(&p), true)
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "縮圖：改名後手動縮圖仍有效（以檔案 ID 為鍵）",
            {
                let d = d.clone();
                move |_| {
                    let (old, new) = (path::join(&d, "自訂縮圖.zt"), path::join(&d, "自訂縮圖2.zt"));
                    let _ = harness_io(|| std::fs::rename(&old, &new));
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
                    expect("來源", a.thumbs.source(&path::join(&d, "自訂縮圖2.zt"), px), Some(crate::thumbs::Source::Custom))
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "縮圖：移除手動縮圖（thumb.clear）",
            {
                let d = d.clone();
                move |_| {
                    with_app(|a| a.exec(&format!("thumb.clear --path=\"{}\"", path::join(&d, "自訂縮圖2.zt"))));
                }
            },
            {
                let d = d.clone();
                move |_, a| {
                    let px = crate::thumbs::bucket(a.tab().thumb as f32 * a.gfx.scale());
                    let src = a.thumbs.source(&path::join(&d, "自訂縮圖2.zt"), px);
                    if src.is_some() && src != Some(crate::thumbs::Source::Custom) { Ok(()) } else { Err(format!("來源 {src:?}")) }
                }
            },
        )
        .slow(),
    );
    v.push(step(
        "縮圖：Ctrl+Shift+1 回到清單（並清掉測試檔案）",
        {
            let d = d.clone();
            move |c| {
                with_app(|a| {
                    a.config.thumbnailers.clear();
                    a.thumbs.set_thumbnailers(Vec::new());
                });
                // 清理在背景做：測試資料夾可能在慢的硬碟上，刪除會被卡頓監看當成 UI 停頓
                // （隔離模式下外部命令的縮圖放在暫存資料夾）
                let (cache, custom) = (crate::thumbs::cache_dir(true), crate::thumbs::custom_dir(true));
                std::thread::spawn(move || {
                    let _ = std::fs::remove_dir_all(path::join(&d, "封面測試"));
                    let _ = std::fs::remove_file(path::join(&d, "外部產生.zt"));
                    let _ = std::fs::remove_file(path::join(&d, "自訂縮圖2.zt"));
                    let _ = std::fs::remove_file(path::join(&d, "自訂縮圖來源.png"));
                    let _ = std::fs::remove_dir_all(cache);
                    let _ = std::fs::remove_dir_all(custom);
                });
                key(c, "cs", VIRTUAL_KEY(b'1' as u16));
            }
        },
        |_, a| {
            expect("檢視", a.tab().mode, ViewMode::List)?;
            if a.layout.panes[a.active_pane].header.h() > 0.0 { Ok(()) } else { Err("沒有欄位標題".into()) }
        },
    ));

    // ------------------------------------------------ 預覽窗格
    v.push(step("預覽：Alt+P 開啟預覽窗格", |c| key(c, "a", letter('p')), |_, a| {
        expect("顯示", a.preview.visible, true)?;
        if a.layout.preview.is_some() { Ok(()) } else { Err("版面沒有預覽窗格".into()) }
    }));
    v.push(
        step("預覽：文字檔顯示內容與屬性", |c| click(c, "", row_pos("報告 10.txt")), {
            let d = d.clone();
            move |_, a| {
                let ld = a.preview.loaded.as_ref().ok_or("還沒有內容")?;
                expect("路徑", ld.path.as_str(), path::join(&d, "報告 10.txt").as_str())?;
                match &ld.body {
                    crate::preview::Body::Text { lines, .. } => expect("第一行", lines.first().map(String::as_str), Some("報告 10.txt"))?,
                    _ => return Err("不是文字預覽".into()),
                }
                if ld.props.is_empty() { Err("沒有屬性".into()) } else { Ok(()) }
            }
        })
        .slow(),
    );
    v.push(
        step("預覽：資料夾顯示項目數", |c| click(c, "", row_pos("資料夾A")), |_, a| {
            let ld = a.preview.loaded.as_ref().ok_or("還沒有內容")?;
            if !ld.path.ends_with("資料夾A") {
                return Err(format!("路徑 {}", ld.path));
            }
            match &ld.body {
                crate::preview::Body::Folder { items: Some(n), .. } if *n > 0 => Ok(()),
                _ => Err("沒有項目數".into()),
            }
        })
        .slow(),
    );
    v.push(
        step(
            "預覽：新增圖片檔（清單自動更新）",
            {
                let d = d.clone();
                // 資料夾監看會讓清單自動重新整理
                move |_| {
                    let _ = harness_io(|| std::fs::write(path::join(&d, "預覽圖.png"), TINY_PNG));
                }
            },
            |_, a| {
                if a.tab().find_view("預覽圖.png").is_none() {
                    return Err("清單還沒有預覽圖.png".into());
                }
                Ok(())
            },
        )
        .slow(),
    );
    v.push(
        step("預覽：點選圖片", |c| click(c, "", row_pos("預覽圖.png")), |_, a| {
            let ld = a.preview.loaded.as_ref().ok_or("還沒有內容")?;
            if !ld.path.ends_with("預覽圖.png") {
                return Err(format!("路徑 {}", ld.path));
            }
            match &ld.body {
                crate::preview::Body::Image(Some(_)) => Ok(()),
                _ => Err("沒有圖片".into()),
            }
        })
        .slow(),
    );
    v.push(step("截圖：預覽窗格", |_| {}, |c, _| screenshot(c, "08-預覽")));
    v.push(step(
        "預覽：Alt+P 關閉",
        {
            let d = d.clone();
            move |c| {
                key(c, "a", letter('p'));
                let _ = harness_io(|| std::fs::remove_file(path::join(&d, "預覽圖.png")));
            }
        },
        |_, a| {
            expect("顯示", a.preview.visible, false)?;
            if a.layout.preview.is_none() { Ok(()) } else { Err("版面仍有預覽窗格".into()) }
        },
    ));

    // ------------------------------------------------ 批次重新命名
    let batch_dir = ctx.sub("批次測試");
    v.push(step(
        "批次：建立測試資料夾並進入",
        {
            let bd = batch_dir.clone();
            move |_| {
                let _ = harness_io(|| std::fs::create_dir_all(&bd));
                for n in ["x1.txt", "x2.txt", "y.txt"] {
                    let _ = harness_io(|| std::fs::write(path::join(&bd, n), n));
                }
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, bd.clone(), true);
                });
            }
        },
        {
            let bd = batch_dir.clone();
            move |_, a| {
                at(a, &bd)?;
                expect("項目數", names(a).len(), 3)
            }
        },
    ));
    v.push(step(
        "批次：全選後 F2 開啟批次重新命名",
        |c| {
            key(c, "c", letter('a'));
            key(c, "", VK_F2);
        },
        |_, a| {
            let b = a.batch.as_ref().ok_or("面板沒有開啟")?;
            expect("項目數", b.items.len(), 3)?;
            expect("單檔重新命名", a.edit.is_none(), true)
        },
    ));
    v.push(step(
        "批次：規則運算式＋編號的預覽",
        |_| {
            let (e0, e1) = batch_edits();
            key_to(e0, "a", letter('r'));
            type_to(e0, r"^x(\d)$");
            key_to(e0, "", VK_TAB);
            type_to(e1, "相片 {n:2}");
        },
        |_, a| {
            let b = a.batch.as_ref().ok_or("面板沒有開啟")?;
            expect("規則運算式", b.rule.regex, true)?;
            expect("焦點欄位", b.field, 1)?;
            let news: Vec<String> = b.plan.as_ref().map_err(|e| e.clone())?.iter().map(|p| p.new.clone()).collect();
            expect("新名稱", news, vec!["相片 01.txt".to_string(), "相片 02.txt".into(), "y.txt".into()])
        },
    ));
    v.push(step("截圖：批次重新命名", |_| {}, |c, _| screenshot(c, "09-批次重新命名")));
    v.push(step("批次：說明在「取代為」的 ⓘ 提示裡，不佔一列", |c| {
        hover_at(c, with_app(|a| a.batch_info().map(|(_, r)| mid(r))).flatten());
        with_app(|a| a.on_tip_timer());
        c.notes.push(("batch_info", shown_tip()));
    }, |c, _| {
        let tip = c.note("batch_info").unwrap_or_default();
        if !tip.contains("{n:3}") {
            return Err(format!("提示：{tip}"));
        }
        Ok(())
    }));
    v.push(step(
        "批次：新名稱重複時不能執行",
        |_| {
            let (_, e1) = batch_edits();
            set_text(e1, "same");
            key_to(e1, "", VK_RETURN);
        },
        |_, a| {
            let b = a.batch.as_ref().ok_or("面板被關閉了")?;
            expect("擋下", b.blocked, true)?;
            expect("衝突數", b.counts().1, 2)
        },
    ));
    v.push(
        step(
            "批次：Enter 執行改名",
            |_| {
                let (_, e1) = batch_edits();
                set_text(e1, "相片 {n:2}");
                key_to(e1, "", VK_RETURN);
            },
            {
                let bd = batch_dir.clone();
                move |_, a| {
                    expect("面板關閉", a.batch.is_none(), true)?;
                    let has = |n: &str| std::path::Path::new(&path::join(&bd, n)).exists();
                    if !(has("相片 01.txt") && has("相片 02.txt") && has("y.txt") && !has("x1.txt")) {
                        return Err("檔案沒有改名".into());
                    }
                    // 清單也要更新完成，下一步才會選到新名稱
                    if a.tab().find_view("相片 01.txt").is_some() && a.tab().find_view("x1.txt").is_none() {
                        Ok(())
                    } else {
                        Err("清單還沒更新".into())
                    }
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "批次：新名稱與舊名稱重疊時經過暫時名稱（01→02、02→03）",
            |c| {
                key(c, "c", letter('a'));
                key(c, "", VK_F2);
                let (e0, e1) = batch_edits();
                key_to(e0, "a", letter('r'));
                type_to(e0, r"^相片 \d+$");
                type_to(e1, "相片 {n:2:2}");
                key_to(e1, "", VK_RETURN);
            },
            {
                let bd = batch_dir.clone();
                move |_, a| {
                    expect("面板關閉", a.batch.is_none(), true)?;
                    let has = |n: &str| std::path::Path::new(&path::join(&bd, n)).exists();
                    let leftovers = std::fs::read_dir(&bd).map(|r| r.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("~zing-")).count()).unwrap_or(0);
                    expect("暫時檔", leftovers, 0)?;
                    if has("相片 02.txt") && has("相片 03.txt") && !has("相片 01.txt") && has("y.txt") {
                        Ok(())
                    } else {
                        Err("連鎖改名不正確".into())
                    }
                }
            },
        )
        .slow(),
    );
    v.push(step(
        "批次：Esc 取消",
        |c| {
            key(c, "c", letter('a'));
            key(c, "", VK_F2);
            let (e0, _) = batch_edits();
            key_to(e0, "", VK_ESCAPE);
        },
        |_, a| expect("面板關閉", a.batch.is_none(), true),
    ));
    // 系統選單本身無法在程序內測試：檢查自訂項目，並直接執行它
    v.push(step(
        "批次：多選時右鍵選單有「批次重新命名」",
        |c| {
            key(c, "c", letter('a'));
            let has = with_app(|a| {
                let (items, folder) = (a.tab().target_paths(), a.tab().path.clone());
                let (extras, _) = a.entry_menu_extras(&items, &folder);
                let has = extras.iter().any(|(id, _)| *id == crate::app::MENU_BATCH_RENAME);
                a.on_menu_extra(crate::app::MENU_BATCH_RENAME, String::new());
                has
            });
            c.notes.push(("ctx_batch", has.unwrap_or(false).to_string()));
        },
        |c, a| {
            expect("選單項目", c.note("ctx_batch"), Some("true"))?;
            expect("面板開啟", a.batch.as_ref().map(|b| b.items.len()), Some(3))
        },
    ));
    v.push(step("批次：關閉面板", |_| with_app(|a| a.close_batch()).unwrap_or(()), |_, a| expect("面板關閉", a.batch.is_none(), true)));
    v.push(step(
        "批次：回到測試資料夾並清除",
        {
            let (d, bd) = (d.clone(), batch_dir.clone());
            move |_| {
                with_app(|a| {
                    let p = a.active_pane;
                    a.navigate(p, d.clone(), true);
                });
                let _ = harness_io(|| std::fs::remove_dir_all(&bd));
            }
        },
        {
            let d = d.clone();
            move |_, a| at(a, &d)
        },
    ));

    // ------------------------------------------------ 主題編輯器
    v.push(step("主題：開啟編輯面板", |_| exec("theme.edit"), |_, a| {
        if a.theme_editor().is_none() || a.layout.side_panel.is_none() {
            return Err("面板沒有開啟".into());
        }
        expect("目前主題", a.theme_name.as_str(), "dark")
    }));
    v.push(step("主題：滾輪調整列高（即時套用）", |c| wheel(c, theme_row_pos("列高", false), 120), |_, a| {
        expect("列高", a.theme.metrics.row_height, 23.0)
    }));
    v.push(step("主題：開啟網址列的下拉選單", |c| click(c, "", theme_row_pos("網址列", true)), |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒開")?;
        let labels: Vec<&str> = m.levels[0].items.iter().map(|i| i.label.as_str()).collect();
        expect("選項", labels, vec!["完整路徑", "麵包屑"])?;
        expect("目前的值打勾", m.levels[0].items[0].checked, true)
    }));
    v.push(step(
        "主題：選麵包屑",
        |c| click(c, "", menu_index_pos(1)),
        |_, a| {
            expect("網址列", a.theme.chrome.address, zing_core::theme::AddressStyle::Breadcrumb)?;
            expect("選單關閉", a.menu.is_none(), true)?;
            // 麵包屑的每一層（含目前的資料夾）後面都有「›」
            let lay = a.compute_layout();
            expect("「›」", lay.crumb_menus.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>(), lay.crumbs.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>())
        },
    ));
    v.push(step("主題：按 ＋ 加大圓角", |c| click(c, "", theme_pos(crate::themepanel::Row::Field(theme_field("圓角")), |r| mid(r.plus))), |_, a| {
        expect("圓角", a.theme.metrics.radius, 1.0)
    }));
    v.push(step("主題：拖曳滑桿到最右", |c| {
        let row = crate::themepanel::Row::Field(theme_field("圓角"));
        let at = theme_pos(row, |r| mid(r.track));
        let end = theme_pos(row, |r| (r.track.r + 30.0, (r.row.t + r.row.b) / 2.0));
        drag(c, at, end);
    }, |_, a| expect("圓角", a.theme.metrics.radius, 16.0)));
    v.push(step("主題：↺ 先確認，還沒還原", |c| click(c, "", theme_pos(crate::themepanel::Row::Field(theme_field("圓角")), |r| mid(r.tail))), |_, a| {
        expect("確認對話框", a.confirm.is_some(), true)?;
        expect("圓角", a.theme.metrics.radius, 16.0)
    }));
    v.push(step("主題：確認後還原圓角", |c| click(c, "", confirm_button_pos(0)), |_, a| {
        expect("確認對話框", a.confirm.is_none(), true)?;
        expect("圓角", a.theme.metrics.radius, 0.0)
    }));
    v.push(step(
        "主題：點色票改資料夾顏色",
        |c| {
            click(c, "", theme_row_pos("資料夾", false));
            let t = crate::themepanel::Target::Field(theme_field("資料夾"));
            click(c, "", theme_pos(crate::themepanel::Row::Swatches(t, 0), |r| (r.row.l + 8.0 + 5.0 * r.row.h() + (r.row.h() - 6.0) / 2.0, (r.row.t + r.row.b) / 2.0)));
        },
        |_, a| expect("資料夾", a.theme.color.folder, zing_core::theme::Color::rgb(zing_core::theme::SWATCHES[5])),
    ));
    v.push(step("截圖：主題編輯器的色票", |_| {}, |c, _| screenshot(c, "17-主題色票")));
    v.push(step("主題：游標停在「次要區域」的 ⓘ 上說明用在哪裡，停在標題上不顯示", |c| {
        hover_at(c, theme_row_pos("次要區域", false));
        with_app(|a| a.on_tip_timer());
        c.notes.push(("theme_title_tip", shown_tip()));
        hover_at(c, theme_info_pos("次要區域"));
        with_app(|a| a.on_tip_timer());
        c.notes.push(("theme_tip", shown_tip()));
    }, |c, _| {
        expect("標題上", c.note("theme_title_tip"), Some(""))?;
        let tip = c.note("theme_tip").unwrap_or_default();
        if !tip.contains("工具列") {
            return Err(format!("提示：{tip}"));
        }
        Ok(())
    }));
    v.push(step(
        "主題：新增「圖片」的檔案顏色",
        |c| {
            let _ = with_app(|a| a.theme_escape());
            click(c, "", theme_pos(crate::themepanel::Row::AddRule, |r| (r.row.l + 20.0, (r.row.t + r.row.b) / 2.0)));
            click(c, "", menu_index_pos(0));
        },
        |_, a| {
            let rules = &a.theme.color.file_rule;
            expect("規則數", rules.len(), 1)?;
            expect("樣式", rules[0].pattern.as_str(), zing_core::theme::FILE_PRESETS[0].1)?;
            expect("顏色規則已套用", a.rules.len(), 1)
        },
    ));
    v.push(step("主題：換成淺色（保留尺寸、網址列與檔案顏色）", |c| {
        click(c, "", theme_pos(crate::themepanel::Row::Mode, |r| (r.value.l + 20.0, (r.row.t + r.row.b) / 2.0)));
        click(c, "", menu_index_pos(1));
    }, |_, a| {
        expect("深淺色", a.theme.mode, zing_core::theme::Mode::Light)?;
        expect("背景", a.theme.color.background, zing_core::theme::Theme::light().color.background)?;
        expect("網址列", a.theme.chrome.address, zing_core::theme::AddressStyle::Breadcrumb)?;
        expect("列高", a.theme.metrics.row_height, 23.0)?;
        expect("檔案顏色", a.theme.color.file_rule.len(), 1)
    }));
    v.push(step("主題：換回深色", |c| {
        click(c, "", theme_pos(crate::themepanel::Row::Mode, |r| (r.value.l + 20.0, (r.row.t + r.row.b) / 2.0)));
        click(c, "", menu_index_pos(0));
    }, |_, a| expect("深淺色", a.theme.mode, zing_core::theme::Mode::Dark)));
    v.push(step(
        "主題：輸入強調色",
        |c| {
            click(c, "", theme_row_pos("強調色", true));
            if let Some(e) = edit_hwnd() {
                set_text(e, "#ff0000");
                key_to(e, "", VK_RETURN);
            }
        },
        |_, a| expect("強調色", a.theme.color.accent, zing_core::theme::Color::rgb(0xff0000)),
    ));
    v.push(step("截圖：主題編輯器", |_| {}, |c, _| screenshot(c, "10-主題編輯器")));
    v.push(
        step(
            "主題：儲存（確認後另存新主題，只存差異），存好後離開編輯器",
            |c| {
                click(c, "", theme_button_pos(0));
                click(c, "", confirm_button_pos(0));
                if let Some(e) = edit_hwnd() {
                    set_text(e, "smoke-theme");
                    key_to(e, "", VK_RETURN);
                }
            },
            |_, a| {
                expect("主題名稱", a.theme_name.as_str(), "smoke-theme")?;
                expect("離開編輯器", a.theme_editor().is_none(), true)?;
                let text = std::fs::read_to_string(theme_path("smoke-theme")).map_err(|e| e.to_string())?;
                if !text.contains("#ff0000") || !text.contains("row_height") || text.contains("background") {
                    return Err(format!("主題檔內容：{text}"));
                }
                Ok(())
            },
        )
        .slow(),
    );
    v.push(step(
        "主題：有修改時「取消」先確認，放棄後還原到上次儲存",
        |c| {
            exec("theme.edit");
            wheel(c, theme_row_pos("列高", false), 120);
            click(c, "", theme_button_pos(1));
            let asked = with_app(|a| a.confirm.is_some()).unwrap_or(false);
            c.notes.push(("theme_cancel_confirm", asked.to_string()));
            click(c, "", confirm_button_pos(0));
        },
        |c, a| {
            expect("先確認", c.note("theme_cancel_confirm"), Some("true"))?;
            expect("面板關閉", a.theme_editor().is_none(), true)?;
            expect("列高", a.theme.metrics.row_height, 23.0)
        },
    ));
    v.push(
        step(
            "主題：匯入 .zingtheme",
            |_| {
                let f = zing_core::testdir::dir().join("smoke-import.zingtheme");
                let _ = harness_io(|| std::fs::write(&f, "name = \"smoke-import\"\nstyle = \"fluent\"\n[color]\naccent = \"#00ff00\"\n"));
                with_app(|a| a.import_theme_file(f.to_string_lossy().into_owned()));
            },
            |_, a| {
                expect("主題名稱", a.theme_name.as_str(), "smoke-import")?;
                expect("強調色", a.theme.color.accent, zing_core::theme::Color::rgb(0x00ff00))?;
                expect("風格", a.theme.style, zing_core::theme::Style::Fluent)
            },
        )
        .slow(),
    );
    v.push(step("主題：開始監看主題檔（記下目前的修改時間）", |_| with_app(|a| a.watch_theme_file()).unwrap_or(()), |_, a| {
        match &a.theme_watch {
            Some((name, Some(_))) if name == "smoke-import" => Ok(()),
            _ => Err("還沒讀到修改時間".into()),
        }
    }));
    v.push(
        step(
            "主題：文字編輯器存檔後自動重新載入",
            |_| {
                let _ = harness_io(|| std::fs::write(theme_path("smoke-import"), "name = \"smoke-import\"\nstyle = \"fluent\"\n[color]\naccent = \"#0000ff\"\n"));
            },
            |_, a| expect("強調色", a.theme.color.accent, zing_core::theme::Color::rgb(0x0000ff)),
        )
        .slow(),
    );
    v.push(step(
        "主題：清除測試主題、回到深色",
        |_| {
            with_app(|a| a.stop_theme_watch());
            for n in ["smoke-theme", "smoke-import"] {
                let _ = harness_io(|| std::fs::remove_file(theme_path(n)));
            }
            let _ = harness_io(|| std::fs::remove_file(zing_core::testdir::dir().join("smoke-import.zingtheme")));
            exec("theme.set dark");
        },
        |_, a| {
            expect("主題名稱", a.theme_name.as_str(), "dark")?;
            expect("列高", a.theme.metrics.row_height, 22.0)
        },
    ));

    // ------------------------------------------------ 背景圖片（backdrop.rs）
    let bg_dir = path::join(&d, "背景測試");
    v.push(
        step(
            "背景圖片：匯入含圖片的 .zingtheme（圖片寫進 themes 資料夾）",
            |_| {
                let text = zing_core::theme::embed_images("name = \"smoke-image\"\n[image.window]\nfile = \"a.bmp\"\nstrength = 60.0\n", |_| {
                    Some(gradient_bmp(320, 200, [40, 120, 200]))
                });
                let f = zing_core::testdir::dir().join("smoke-image.zingtheme");
                let _ = harness_io(|| std::fs::write(&f, text));
                with_app(|a| a.import_theme_file(f.to_string_lossy().into_owned()));
            },
            |_, a| {
                expect("主題名稱", a.theme_name.as_str(), "smoke-image")?;
                expect("圖片檔名", a.theme.image.window.file.as_str(), "smoke-image-window.bmp")?;
                let p = a.theme_backdrop_path().ok_or("沒有圖片的路徑")?;
                expect("圖片寫進 themes 資料夾", std::path::Path::new(&p).is_file(), true)?;
                expect("解碼好了", a.backdrops.ready(&p, 0, 0), true)?;
                // 畫完一幀後主題的顏色還原成不透明
                expect("還原", (a.glass, a.theme.color.surface.a, a.theme.color.background.a), (false, 255, 255))
            },
        )
        .slow(),
    );
    v.push(step("截圖：主題的背景圖片", |_| {}, |c, _| screenshot(c, "35-主題背景圖片")));
    v.push(
        step(
            "背景圖片：在新分頁開啟有圖片的資料夾",
            {
                let bg_dir = bg_dir.clone();
                move |_| {
                    let _ = harness_io(|| std::fs::create_dir_all(&bg_dir));
                    let _ = harness_io(|| std::fs::write(path::join(&bg_dir, "山.bmp"), gradient_bmp(400, 300, [220, 160, 40])));
                    with_app(|a| a.open_in_new_tab(bg_dir));
                }
            },
            {
                let bg_dir = bg_dir.clone();
                move |_, a| {
                    at(a, &bg_dir)?;
                    expect("還沒有資料夾背景", a.tab().background.is_none(), true)?;
                    expect("沒有背景時不能移除", a.cmd_disabled("folder.clearbackground").is_some(), true)
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "背景圖片：設為資料夾背景（folder.setbackground，複製成隱藏的 .background.bmp）",
            {
                let bg_dir = bg_dir.clone();
                move |_| exec(&format!("folder.setbackground --image=\"{}\"", path::join(&bg_dir, "山.bmp")))
            },
            {
                let bg_dir = bg_dir.clone();
                move |_, a| {
                    let bg = path::join(&bg_dir, ".background.bmp");
                    let (p, stamp) = a.tab().background.clone().ok_or("還沒偵測到 .background.bmp")?;
                    expect("路徑", p.as_str(), bg.as_str())?;
                    let attrs = std::fs::metadata(&bg).map(|m| std::os::windows::fs::MetadataExt::file_attributes(&m)).unwrap_or(0);
                    expect("隱藏", attrs & 0x2 != 0, true)?;
                    expect("清單看不到（隱藏檔）", names(a).iter().any(|n| n == ".background.bmp"), false)?;
                    expect("解碼好了", a.backdrops.ready(&p, stamp, 0), true)?;
                    expect("主題的圖片與資料夾背景", a.backdrops.len(), 2)
                }
            },
        )
        .slow(),
    );
    v.push(step("截圖：資料夾背景", |_| {}, |c, _| screenshot(c, "36-資料夾背景")));
    v.push(step(
        "背景圖片：右鍵選單與命令可以移除（不實際送進資源回收筒）",
        |_| {},
        {
            let bg_dir = bg_dir.clone();
            move |_, a| {
                let bg = path::join(&bg_dir, ".background.bmp");
                expect("對象", a.background_to_clear(), Ok(bg))?;
                expect("命令可以用", a.cmd_disabled("folder.clearbackground"), None)?;
                let extras = a.entry_menu_extras(&[], &bg_dir).0;
                expect("資料夾的右鍵選單", extras.iter().any(|(id, _)| *id == crate::app::MENU_CLEAR_BACKGROUND), true)?;
                let img = vec![path::join(&bg_dir, "山.bmp")];
                let extras = a.entry_menu_extras(&img, &bg_dir).0;
                expect("圖片的右鍵選單", extras.iter().any(|(id, _)| *id == crate::app::MENU_SET_BACKGROUND), true)
            }
        },
    ));
    v.push(
        step(
            "背景圖片：背景檔刪掉後窗格不再用它，圖片釋放",
            {
                let bg_dir = bg_dir.clone();
                move |_| {
                    let _ = harness_io(|| std::fs::remove_file(path::join(&bg_dir, ".background.bmp")));
                }
            },
            |_, a| {
                expect("資料夾背景", a.tab().background.clone(), None)?;
                expect("只剩主題的圖片", a.backdrops.len(), 1)
            },
        )
        .slow(),
    );
    v.push(step(
        "背景圖片：關閉分頁、換回深色主題後全部釋放",
        {
            let bg_dir = bg_dir.clone();
            move |_| {
                exec("tab.close");
                for f in ["smoke-image.toml", "smoke-image-window.bmp"] {
                    let _ = harness_io(|| std::fs::remove_file(crate::settings::themes_dir().join(f)));
                }
                let _ = harness_io(|| std::fs::remove_file(zing_core::testdir::dir().join("smoke-image.zingtheme")));
                let _ = harness_io(|| std::fs::remove_dir_all(&bg_dir));
                exec("theme.set dark");
            }
        },
        {
            let d = d.clone();
            move |_, a| {
                at(a, &d)?;
                expect("主題名稱", a.theme_name.as_str(), "dark")?;
                expect("圖片", a.backdrops.len(), 0)
            }
        },
    ));

    // ------------------------------------------------ 物件圖片（主題的 [image.<物件>]、命令列按鈕自己的背景圖片）
    let skin_file = || crate::settings::themes_dir().join("smoke-skin.bmp").to_string_lossy().into_owned();
    v.push(
        step(
            "物件圖片：主題設定分頁、按鈕、開關、下拉選單、選取、游標停住、對話框的圖片",
            move |_| {
                let _ = harness_io(|| std::fs::create_dir_all(crate::settings::themes_dir()));
                let _ = harness_io(|| std::fs::write(skin_file(), gradient_bmp(240, 120, [200, 60, 140])));
                with_app(|a| {
                    let mut t = a.theme.clone();
                    for img in [&mut t.image.tab, &mut t.image.bar_button, &mut t.image.button, &mut t.image.toggle, &mut t.image.dropdown, &mut t.image.selection, &mut t.image.hover, &mut t.image.dialog] {
                        img.file = "smoke-skin.bmp".into();
                        img.strength = 60.0;
                    }
                    a.apply_theme(t);
                    let tab = a.tab_mut();
                    tab.select_only(0);
                });
            },
            move |_, a| {
                // 每種物件用同一張圖：只解碼一次
                expect("解碼好了", a.backdrops.ready(&skin_file(), 0, crate::backdrop::SKIN_PX), true)?;
                expect("只有一張", a.backdrops.len(), 1)
            },
        )
        .slow(),
    );
    v.push(step("截圖：物件圖片（分頁、命令列、選取）", |_| {}, |c, _| screenshot(c, "37-物件圖片")));
    v.push(step("物件圖片：設定對話框的底、按鈕、開關、下拉選單", |_| exec("settings.open"), |_, a| {
        expect("設定開著", a.settings_page().is_some(), true)
    }));
    v.push(step("截圖：物件圖片（設定）", |_| {}, |c, _| screenshot(c, "38-物件圖片-設定")));
    v.push(step(
        "物件圖片：主題編輯器只顯示設了圖片的強度",
        |_| {
            with_app(|a| a.close_side_panels());
            exec("theme.edit");
        },
        |_, a| {
            use crate::themepanel::Row;
            let rows = a.theme_rows();
            let shown = |label: &str| {
                let i = zing_core::theme::FIELDS.iter().position(|f| f.label == label).unwrap();
                rows.contains(&Row::Field(i))
            };
            expect("分頁圖片的強度", shown("分頁圖片的強度"), true)?;
            expect("背景圖片的強度（沒有背景圖片）", shown("背景圖片的強度"), false)
        },
    ));
    v.push(
        step(
            "物件圖片：命令列按鈕自己的背景圖片（右鍵選單）",
            |_| {
                with_app(|a| a.close_side_panels());
                let img = path::join(&zing_core::testdir::dir().to_string_lossy(), "smoke-bar-bg.bmp");
                let _ = harness_io(|| std::fs::write(&img, gradient_bmp(160, 80, [40, 200, 80])));
                with_app(|a| {
                    let i = a.config.cmdbar.iter().position(|it| !it.is_separator() && !it.is_menu()).unwrap_or(0);
                    a.set_bar_background(i, img);
                });
            },
            |_, a| {
                let i = a.config.cmdbar.iter().position(|it| !it.background.is_empty()).ok_or("沒有設定背景圖片的按鈕")?;
                let img = a.config.cmdbar[i].background.clone();
                expect("解碼好了", a.backdrops.ready(&img, 0, crate::backdrop::SKIN_PX), true)?;
                a.cmdbar_right_click(Some(i), 10.0, 10.0);
                let labels: Vec<String> = a.menu.as_ref().map(|m| m.levels[0].items.iter().map(|it| it.label.clone()).collect()).unwrap_or_default();
                a.menu = None;
                expect("右鍵選單可以移除", labels.iter().any(|l| l == "移除背景圖片"), true)
            },
        )
        .slow(),
    );
    v.push(step(
        "物件圖片：移除按鈕的背景圖片、換回深色主題後全部釋放",
        |_| {
            with_app(|a| {
                if let Some(i) = a.config.cmdbar.iter().position(|it| !it.background.is_empty()) {
                    a.set_bar_background(i, String::new());
                }
            });
            let _ = harness_io(|| std::fs::remove_file(path::join(&zing_core::testdir::dir().to_string_lossy(), "smoke-bar-bg.bmp")));
            exec("theme.set dark");
        },
        move |_, a| {
            expect("沒有按鈕有背景圖片", a.config.cmdbar.iter().all(|it| it.background.is_empty()), true)?;
            expect("主題", a.theme_name.as_str(), "dark")?;
            let _ = std::fs::remove_file(skin_file());
            expect("圖片", a.backdrops.len(), 0)
        },
    ));

    // ------------------------------------------------ 預覽處理常式（Windows 的 TXT 預覽處理常式）
    use crate::preview::HostState;
    use std::sync::atomic::Ordering::Relaxed;
    v.push(
        step(
            "預覽處理常式：以獨立視窗顯示",
            |c| {
                crate::prevhost::TEST_FORCE_TEXT.store(true, Relaxed);
                key(c, "a", letter('p'));
                click(c, "", row_pos("報告 10.txt"));
            },
            |_, a| {
                let ld = a.preview.loaded.as_ref().ok_or("還沒有內容")?;
                if ld.handler.is_none() {
                    return Err("找不到 .txt 的預覽處理常式".into());
                }
                expect("狀態", a.preview.host_state, HostState::Shown)?;
                host_visible(a, true)
            },
        )
        .slow(),
    );
    v.push(step("截圖：預覽處理常式", |_| {}, |c, _| screenshot(c, "11-預覽處理常式")));
    v.push(
        step(
            "預覽處理常式：卡住 3 秒後放棄、改顯示縮圖（UI 不受影響）",
            |c| {
                crate::prevhost::TEST_HANG_MS.store(4500, Relaxed);
                click(c, "", row_pos("a2.txt"));
            },
            |_, a| {
                expect("狀態", a.preview.host_state, HostState::Failed)?;
                match a.preview.loaded.as_ref().map(|l| &l.body) {
                    Some(crate::preview::Body::Image(_)) => Ok(()),
                    _ => Err("沒有改顯示縮圖".into()),
                }
            },
        )
        .slow(),
    );
    v.push(
        step("預覽處理常式：之後換新的主機執行緒", |c| click(c, "", row_pos("報告 10.txt")), |_, a| {
            expect("狀態", a.preview.host_state, HostState::Shown)?;
            host_visible(a, true)
        })
        .slow(),
    );
    v.push(step("預覽處理常式：命令面板開啟時暫時隱藏", |c| key(c, "cs", letter('p')), |_, a| {
        expect("狀態", a.preview.host_state, HostState::Suspended)?;
        host_visible(a, false)
    }));
    v.push(
        step("預覽處理常式：命令面板關閉後恢復", |_| palette_key(VK_ESCAPE), |_, a| {
            expect("狀態", a.preview.host_state, HostState::Shown)?;
            host_visible(a, true)
        })
        .slow(),
    );
    v.push(step(
        "預覽處理常式：關閉預覽窗格",
        |c| {
            key(c, "a", letter('p'));
            crate::prevhost::TEST_FORCE_TEXT.store(false, Relaxed);
        },
        |_, a| {
            expect("狀態", a.preview.host_state, HostState::Off)?;
            host_visible(a, false)
        },
    ));

    // ------------------------------------------------ Lua 腳本
    v.push(
        step(
            "Lua：載入腳本（全域函式成為命令，標題取自 --- 註解）",
            |_| {
                let dir = crate::script::scripts_dir();
                let _ = harness_io(|| std::fs::create_dir_all(&dir));
                let _ = harness_io(|| std::fs::write(dir.join("smoke.lua"), SMOKE_LUA));
                exec("script.reload");
            },
            |_, a| {
                let want = ("smoke_cmd".to_string(), "冒煙測試命令".to_string());
                if !a.scripts.commands.contains(&want) {
                    return Err(format!("命令：{:?}", a.scripts.commands));
                }
                expect("on_navigate", a.scripts.on_navigate, true)?;
                let meta = crate::script::scripts_dir().join(".zing").join("zing.d.lua");
                if meta.exists() { Ok(()) } else { Err("沒有寫入自動補全定義".into()) }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "Lua：存檔後自動重新載入（不執行 script.reload），按鈕名稱取自 ---@label",
            |_| {
                let dir = crate::script::scripts_dir();
                let text = format!("{SMOKE_LUA}
--- 自動載入
---@label 自動
function smoke_auto() end
");
                let _ = harness_io(|| std::fs::write(dir.join("smoke.lua"), text));
            },
            |_, a| {
                let want = ("smoke_auto".to_string(), "自動載入".to_string());
                if !a.scripts.commands.contains(&want) {
                    return Err(format!("命令：{:?}", a.scripts.commands));
                }
                // 命令列按鈕的名稱：---@label，沒有時是標題（不是函式名稱）
                expect("按鈕名稱", zing_core::cmdbar::Item::new("smoke_auto").title(), "自動".to_string())?;
                expect("沒有 @label", zing_core::cmdbar::Item::new("smoke_cmd").title(), "冒煙測試命令".to_string())
            },
        )
        .slow(),
    );
    v.push(step(
        "Lua：「⋯」的「腳本」最上方是重新載入，接著是腳本的命令",
        |c| {
            click(c, "", bar_button_pos(zing_core::cmdbar::MENU_MORE));
            hover_at(c, menu_item_pos(0, "腳本"));
        },
        |_, a| {
            let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
            let sub = m.levels.get(1).ok_or("沒有子選單")?;
            expect("第一項", sub.items.first().and_then(|i| i.cmd.as_deref()), Some("script.reload"))?;
            expect("腳本的命令", sub.items.iter().any(|i| i.cmd.as_deref() == Some("smoke_auto")), true)
        },
    ));
    v.push(step(
        "Lua：「腳本」的項目是短名稱（---@label），游標停住時提示標題",
        // 在動作中記下提示：模擬的滑鼠移動之後會收到 WM_MOUSELEAVE（真實游標不在視窗裡）而收起提示
        |c| {
            hover_at(c, menu_item_pos(1, "自動"));
            let tip = with_app(|a| {
                a.on_tip_timer();
                a.tip.as_ref().filter(|t| t.shown).map(|t| t.text.title.clone())
            });
            c.notes.push(("menu_tip", tip.flatten().unwrap_or_default()));
        },
        |c, a| {
            let sub = a.menu.as_ref().and_then(|m| m.levels.get(1)).ok_or("沒有子選單")?;
            let it = sub.items.iter().find(|i| i.cmd.as_deref() == Some("smoke_auto")).ok_or("沒有 smoke_auto")?;
            expect("名稱", it.label.as_str(), "自動")?;
            expect("提示", c.note("menu_tip"), Some("自動載入"))
        },
    ));
    v.push(step("Lua：Esc 關閉選單", |c| {
        key(c, "", VK_ESCAPE);
        key(c, "", VK_ESCAPE);
    }, |_, a| expect("關閉", a.menu.is_none(), true)));
    let script_row = || {
        let k = with_app(|a| a.settings_page().and_then(|p| p.scripts.iter().position(|(n, _)| n == "smoke_cmd"))).flatten()?;
        let i = zing_core::prefs::PREFS.iter().position(|p| p.key == "context_menu.scripts")?;
        settings_pos(Row::Script(i, k), true)
    };
    v.push(step("設定：列出腳本命令，預設不放進右鍵選單", |_| {
        with_app(|a| a.open_settings_at(zing_core::prefs::groups().iter().position(|g| *g == "一般").unwrap_or(0)));
    }, |_, a| {
        expect("smoke_cmd", a.settings_page().is_some_and(|p| p.scripts.iter().any(|(n, l)| n == "smoke_cmd" && l == "冒煙測試命令")), true)?;
        expect("設定", a.config.context_menu.scripts.len(), 0)
    }));
    v.push(step("設定：切換腳本為放進右鍵選單", move |c| click(c, "", script_row()), |_, a| {
        expect("設定", a.config.context_menu.scripts.clone(), vec!["smoke_cmd".to_string()])
    }));
    v.push(step("截圖：右鍵選單中的腳本", |_| {}, |c, _| screenshot(c, "23b-右鍵選單中的腳本")));
    v.push(step("右鍵選單：第一層有設定的腳本", |c| {
        key(c, "", VK_ESCAPE);
        right_click(c, row_pos("a2.txt"));
    }, |_, a| {
        let m = a.menu.as_ref().ok_or("選單沒有開啟")?;
        let cmds: Vec<&str> = m.levels[0].items.iter().filter_map(|i| i.cmd.as_deref()).collect();
        expect("smoke_cmd", cmds.contains(&"smoke_cmd"), true)?;
        expect("沒有開啟的不放", cmds.contains(&"smoke_auto"), false)
    }));
    v.push(
        step("右鍵選單：點腳本對按右鍵的項目執行", |c| click(c, "", menu_item_pos(0, "冒煙測試命令")), |_, a| {
            expect("狀態列", status(a).as_deref(), Some("smoke:1:a2.txt"))
        })
        .slow(),
    );
    v.push(step("設定：還原右鍵選單的腳本", |_| {
        with_app(|a| {
            let i = zing_core::prefs::PREFS.iter().position(|p| p.key == "context_menu.scripts").unwrap();
            a.set_pref(i, String::new());
        });
    }, |_, a| expect("設定", a.config.context_menu.scripts.len(), 0)));
    v.push(
        step(
            "Lua：執行自訂命令（sel、管線、msg）",
            |c| {
                click(c, "", row_pos("a2.txt"));
                exec("smoke_cmd");
            },
            |_, a| expect("狀態列", status(a).as_deref(), Some("smoke:1:a2.txt")),
        )
        .slow(),
    );
    v.push(
        step(
            "Lua：命令面板 = 運算式（惰性串流）",
            |c| {
                key(c, "cs", letter('p'));
                // 一次設定整段文字：逐字輸入在 debug build 單一計時器週期內會超過卡頓門檻
                if let Some(e) = edit_hwnd() {
                    set_text(e, "= seq({1,2,3,4}) | filter(function(x) return x % 2 == 0 end) | map(function(x) return x * 10 end) | list");
                }
                palette_key(VK_RETURN);
            },
            |_, a| expect("狀態列", status(a).as_deref(), Some("= { 20, 40 }")),
        )
        .slow(),
    );

    // ------------------------------------------------ 剪貼簿（開始前已備份使用者的剪貼簿，結束時還原；測試內容不進入剪貼簿歷程）
    const CLIP_TEXT: &str = "zing 冒煙測試：剪貼簿\n第二行";
    let palette_eval = |expr: String| {
        move |c: &mut Ctx| {
            key(c, "cs", letter('p'));
            if let Some(e) = edit_hwnd() {
                set_text(e, &expr);
            }
            palette_key(VK_RETURN);
        }
    };
    let clip_is = |want: String| move |_: &mut Ctx, _: &mut App| expect("剪貼簿", crate::window::clipboard_text(), Some(want.clone()));
    v.push(
        step("剪貼簿：Lua clipboard() 寫入", palette_eval(format!("= clipboard({CLIP_TEXT:?})")), {
            // 剪貼簿裡是 Windows 的換行
            let check = clip_is(CLIP_TEXT.replace('\n', "\r\n"));
            move |c, a| {
                expect("狀態列", status(a).as_deref(), Some("= true"))?;
                check(c, a)
            }
        })
        .slow(),
    );
    v.push(
        step("剪貼簿：Lua clipboard() 讀回（換行為 \\n）", palette_eval(format!("= clipboard() == {CLIP_TEXT:?}")), |_, a| {
            expect("狀態列", status(a).as_deref(), Some("= true"))
        })
        .slow(),
    );
    // 檔案的剪下會改掉使用者的剪貼簿（沒有測試標記，結束時不還原），所以直接送出剪下完成的訊息
    v.push(step(
        "剪下：剪下的項目畫成半透明",
        |c| {
            let first = with_app(|a| a.tab().view.first().map(|&e| a.tab().full_path(e as usize))).flatten();
            if let Some(p) = first {
                c.notes.push(("cut_item", p.clone()));
                with_app(|a| a.on_service_msg(crate::services::Msg::CutMarked { paths: vec![p] }));
            }
        },
        |c, a| {
            let p = c.note("cut_item").ok_or("清單是空的")?;
            expect("剪下", a.cut.contains(p), true)?;
            expect("資料夾", a.cut.in_dir(&a.tab().path).is_some(), true)
        },
    ));
    v.push(step("截圖：剪下的項目", |_| {}, |c, _| screenshot(c, "剪下的項目")));
    v.push(
        step(
            "剪貼簿：複製路徑（選取的項目）",
            |_| {
                with_app(|a| {
                    a.exec("sel.all");
                    a.exec("file.copypath");
                });
            },
            {
                let d = d.clone();
                move |c, a| {
                    at(a, &d)?;
                    // 多個項目以換行分隔
                    let want = a.tab().target_paths().join("\r\n");
                    if a.tab().target_paths().len() < 2 {
                        return Err("全選後選取的項目少於兩個".into());
                    }
                    clip_is(want)(c, a)
                }
            },
        )
        .slow(),
    );
    v.push(step("剪下：剪貼簿換掉後不再半透明", |_| {}, |_, a| expect("剪下的項目", a.cut.is_empty(), true)).slow());
    v.push(
        step(
            "檔案：複製 SHA-256（選取的檔案）",
            |_| {
                with_app(|a| {
                    a.tab_mut().select_name("a2.txt".into(), false);
                    a.exec("file.sha256");
                });
            },
            move |c, a| {
                use sha2::{Digest, Sha256};
                let bytes = harness_io(|| std::fs::read(path::join(&a.tab().path, "a2.txt"))).map_err(|e| e.to_string())?;
                let want: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
                clip_is(want)(c, a)
            },
        )
        .slow(),
    );
    v.push(
        step(
            "檔案：解除封鎖移除「從網路下載」的標記",
            |_| {
                if let Some(p) = with_app(|a| path::join(&a.tab().path, "a2.txt")) {
                    let _ = harness_io(|| std::fs::write(format!("{p}:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n"));
                }
                with_app(|a| a.exec("file.unblock"));
            },
            |_, a| {
                let p = path::join(&a.tab().path, "a2.txt");
                expect("標記", harness_io(|| std::fs::metadata(format!("{p}:Zone.Identifier")).is_ok()), false)?;
                expect("狀態列", status(a).as_deref(), Some("已解除封鎖 1 個檔案"))
            },
        )
        .slow(),
    );
    // 剪貼簿上是上一步複製的雜湊值（文字）
    v.push(
        step("貼上：剪貼簿上是文字時建立「貼上的文字.txt」並進入命名", |_| exec("file.paste"), |_, a| {
            let p = path::join(&a.tab().path, "貼上的文字.txt");
            match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::Rename { path, .. } if path.eq_ignore_ascii_case(&p)) => {}
                _ => {
                    let read = harness_io(|| crate::pastedata::read().map(|p| p.name().0));
                    return Err(format!("重新命名框沒有出現（{}；狀態列：{:?}；剪貼簿：{:?}／{:?}）", if exists(&p) { "檔案已建立" } else { "沒有檔案" }, a.status_log, read, crate::window::clipboard_text()));
                }
            }
            let text = harness_io(|| std::fs::read_to_string(&p)).map_err(|e| e.to_string())?;
            expect("內容", Some(text), crate::window::clipboard_text())
        })
        .slow(),
    );
    v.push(step("貼上：Esc 取消命名並移除檔案", |_| {
        if let Some(e) = edit_hwnd() {
            key_to(e, "", VK_ESCAPE);
        }
        if let Some(p) = with_app(|a| path::join(&a.tab().path, "貼上的文字.txt")) {
            let _ = harness_io(|| std::fs::remove_file(&p));
        }
    }, |_, a| expect("編輯結束", a.edit.is_none(), true)));
    // ------------------------------------------------ 置頂（pins.rs）、貼上後選取
    // 放在隱藏的 .jobs 裡，不影響其他步驟的清單
    let pin_dir = path::join(&d, r".jobs\置頂測試");
    let pin_src = path::join(&d, r".jobs\置頂來源");
    fn first(a: &App, n: usize) -> Vec<String> {
        names(a).into_iter().take(n).collect()
    }
    fn pick(a: &mut App, list: &[&str]) {
        a.focus = Focus::List;
        a.tab_mut().clear_selection();
        for n in list {
            if let Some(i) = a.tab().find_view(n) {
                a.tab_mut().toggle(i);
            }
        }
    }
    v.push(
        step("置頂：開啟測試資料夾", {
            let (pin_dir, pin_src) = (pin_dir.clone(), pin_src.clone());
            move |_| {
                harness_io(|| {
                    let _ = std::fs::create_dir_all(path::join(&pin_dir, "子資料夾"));
                    let _ = std::fs::create_dir_all(&pin_src);
                    for i in 0..120 {
                        let _ = std::fs::write(path::join(&pin_dir, &format!("檔案 {i:03}.txt")), "x");
                    }
                    for n in ["檔案 100a.txt", "檔案 100b.txt"] {
                        let _ = std::fs::write(path::join(&pin_src, n), "貼上");
                    }
                });
                with_app(|a| a.navigate(a.active_pane, pin_dir.clone(), true));
            }
        }, {
            let pin_dir = pin_dir.clone();
            move |_, a| {
                at(a, &pin_dir)?;
                expect("項目數", a.tab().view.len(), 121)
            }
        })
        .slow(),
    );
    v.push(step("置頂：選取的項目移到最前面（資料夾在前），選單變成「取消置頂」", |_| {
        with_app(|a| {
            pick(a, &["檔案 050.txt", "子資料夾", "檔案 007.txt"]);
            a.exec("file.pin");
        });
    }, |_, a| {
        expect("最前面", first(a, 4), ["子資料夾", "檔案 007.txt", "檔案 050.txt", "檔案 000.txt"].map(String::from).to_vec())?;
        expect("置頂的數目", a.tab().pinned, 3)?;
        expect("選取不變", selected(a).len(), 3)?;
        expect("選單", a.cmd_menu_item("file.pin").label.as_str(), "取消置頂")
    }));
    v.push(step("置頂：反向排序後仍在最前面", |_| exec("view.sort --by=name --desc"), |_, a| {
        expect("最前面", first(a, 4), ["子資料夾", "檔案 050.txt", "檔案 007.txt", "檔案 119.txt"].map(String::from).to_vec())
    }));
    v.push(step("截圖：置頂（清單）", |_| {
        with_app(|a| {
            pick(a, &[]);
            a.tab_mut().focus = 6;
            a.tab_mut().scroll = 0.0;
            a.invalidate();
        });
    }, |c, _| screenshot(c, "置頂-清單")));
    v.push(step("截圖：置頂（縮圖）", |_| exec("view.mode medium"), |c, a| {
        expect("最前面", first(a, 1), vec!["子資料夾".to_string()])?;
        screenshot(c, "置頂-縮圖")
    }));
    v.push(
        step("置頂：在 zing 裡改名後仍置頂", {
            let pin_dir = pin_dir.clone();
            move |_| {
                exec("view.mode list");
                exec("view.sort --by=name --asc");
                with_app(|a| a.submit_op(crate::shell::FileOp::Rename { path: path::join(&pin_dir, "檔案 050.txt"), new_name: "改名.txt".into() }));
            }
        }, |_, a| expect("最前面", first(a, 3), ["子資料夾", "改名.txt", "檔案 007.txt"].map(String::from).to_vec()))
        .slow(),
    );
    v.push(
        step("置頂：其他視窗也看得到", {
            let pin_dir = pin_dir.clone();
            move |_| exec(&format!("window.new --path=\"{pin_dir}\""))
        }, |_, a| expect("另一個視窗", probe_others(a).map(|p| p.pinned), Some(3)))
        .slow(),
    );
    v.push(
        step("置頂：取消置頂，其他視窗跟著變", |_| {
            with_app(|a| {
                pick(a, &["改名.txt", "檔案 007.txt"]);
                a.exec("file.pin");
            });
        }, |_, a| {
            expect("最前面", first(a, 3), ["子資料夾", "改名.txt", "檔案 000.txt"].map(String::from).to_vec())?;
            expect("置頂的數目", a.tab().pinned, 1)?;
            expect("另一個視窗", probe_others(a).map(|p| p.pinned), Some(1))
        })
        .slow(),
    );
    v.push(step("置頂：關閉其他視窗", |c| close_other_windows(c), |c, _| expect("其他視窗", other_windows(c.hwnd).len(), 0)).slow());
    fn paste_from(src: &str) {
        with_app(|a| {
            let sources = ["檔案 100a.txt", "檔案 100b.txt"].map(|n| path::join(src, n)).to_vec();
            let dest = a.tab().path.clone();
            // 與 Ctrl+V 的結果相同的訊息（ShellHost 讀完剪貼簿後送來）
            a.on_service_msg(crate::services::Msg::Paste { sources, dest, cut: false });
        });
    }
    v.push(
        step("貼上：完成後選取貼上的檔案並捲到看得見", {
            let pin_src = pin_src.clone();
            move |_| {
                with_app(|a| {
                    pick(a, &["檔案 000.txt"]);
                    a.tab_mut().scroll = 0.0;
                });
                paste_from(&pin_src);
            }
        }, |_, a| {
            expect("選取", selected(a), ["檔案 100a.txt", "檔案 100b.txt"].map(String::from).to_vec())?;
            a.layout = a.compute_layout();
            let (p, list) = (a.active_pane, a.layout.panes[a.active_pane].list);
            for n in ["檔案 100a.txt", "檔案 100b.txt"] {
                let i = a.tab().find_view(n).ok_or("不在清單中")?;
                let r = a.item_rect(p, i).ok_or("沒有位置")?;
                if r.t < list.t - 0.5 || r.b > list.b + 0.5 {
                    return Err(format!("看不到「{n}」：{r:?}，清單 {list:?}"));
                }
            }
            Ok(())
        })
        .slow(),
    );
    v.push(step("截圖：貼上後選取", |_| {}, |c, _| screenshot(c, "貼上後選取")));
    v.push(
        step("貼上：作業途中自己改了選取就不換掉", {
            let pin_src = pin_src.clone();
            let pin_dir = pin_dir.clone();
            move |_| {
                harness_io(|| {
                    for n in ["檔案 100a.txt", "檔案 100b.txt"] {
                        let _ = std::fs::remove_file(path::join(&pin_dir, n));
                    }
                });
                paste_from(&pin_src);
                with_app(|a| pick(a, &["檔案 003.txt"]));
            }
        }, |_, a| {
            if a.jobs.list.iter().any(|j| !j.is_finished()) || a.tab().is_loading() || a.tab().find_view("檔案 100b.txt").is_none() {
                return Err("還沒完成".into());
            }
            expect("選取", selected(a), vec!["檔案 003.txt".to_string()])
        })
        .slow(),
    );
    v.push(step("置頂：回到測試資料夾", |_| {
        with_app(|a| {
            a.jobs_clear();
            a.exec("nav.back");
        });
    }, {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    v.push(
        step("Lua：go() 與 on_navigate 事件", |_| exec("smoke_go"), {
            let dir_a = dir_a.clone();
            move |_, a| {
                at(a, &dir_a)?;
                expect("狀態列", status(a).as_deref(), Some("nav:資料夾A"))
            }
        })
        .slow(),
    );
    v.push(step("Lua：回到測試資料夾", |_| exec("nav.back"), {
        let d = d.clone();
        move |_, a| at(a, &d)
    }));
    v.push(step("Lua：ask() 顯示輸入框", |_| exec("smoke_ask"), |_, a| {
        if a.ask.is_some() && a.edit.is_some() { Ok(()) } else { Err(format!("{}；ask={} 狀態={:?}", edit_missing("沒有輸入框", a), a.ask.is_some(), status(a))) }
    }));
    // 切到別的程式（焦點給了 NULL 或別的執行緒）：輸入框留著，回來可以繼續填（例如去複製密碼）
    v.push(step(
        "Lua：ask() 切到別的程式時輸入框不關閉",
        |_| {
            if let Some(e) = edit_hwnd() {
                send(e, windows::Win32::UI::WindowsAndMessaging::WM_KILLFOCUS, 0, 0);
            }
        },
        |_, a| {
            expect("ask", a.ask.is_some(), true)?;
            expect("輸入框", a.edit.is_some(), true)
        },
    ));
    v.push(
        step(
            "Lua：ask() 回答後腳本繼續",
            |_| {
                if let Some(e) = edit_hwnd() {
                    set_text(e, "abc");
                    key_to(e, "", VK_RETURN);
                }
            },
            |_, a| {
                expect("輸入框", a.ask.is_none(), true)?;
                expect("狀態列", status(a).as_deref(), Some("答案：abc"))
            },
        )
        .slow(),
    );
    // 命令腳本的 {ask:提示}：同樣的提示只問一次，回答後才執行；Esc 取消整個腳本
    v.push(step("命令：{ask:} 先詢問", |_| exec("filter.set --text={ask:篩選}*\nfilter.set --text={ask:篩選}"), |_, a| {
        expect("提示", a.ask.as_ref().map(|q| q.0.as_str()), Some("篩選"))?;
        expect("還沒執行", a.tab().filter.as_str(), "")
    }));
    v.push(step(
        "命令：{ask:} 回答後執行",
        |_| {
            if let Some(e) = edit_hwnd() {
                set_text(e, "報告");
                key_to(e, "", VK_RETURN);
            }
        },
        |_, a| {
            expect("輸入框", a.ask.is_none(), true)?;
            expect("篩選", a.tab().filter.as_str(), "報告")
        },
    ));
    v.push(step("命令：{ask:} Esc 取消", |_| {
        exec("filter.set --text={ask:另一個}");
        palette_key(VK_ESCAPE);
    }, |_, a| {
        expect("輸入框", a.ask.is_none(), true)?;
        expect("篩選不變", a.tab().filter.as_str(), "報告")
    }));
    v.push(step("命令：清除篩選", |_| exec("filter.clear"), |_, a| expect("篩選", a.tab().filter.as_str(), "")));
    v.push(
        step("Lua：錯誤顯示在狀態列並記錄行號", |_| exec("smoke_err"), |_, a| {
            let st = a.status.as_ref().map(|s| (s.0.clone(), s.1));
            match st {
                Some((m, true)) if m.contains("boom") => {}
                other => return Err(format!("狀態列：{other:?}")),
            }
            let log = std::fs::read_to_string(crate::script::scripts_dir().join("error.log")).unwrap_or_default();
            if log.contains("smoke.lua:") { Ok(()) } else {             Err("error.log 沒有檔名與行號".into()) }
        })
        .slow()
        .expect_error(),
    );
    v.push(
        step(
            "Lua：無窮迴圈超過時間上限被中止（UI 不受影響）",
            |_| {
                crate::script::TEST_CALL_LIMIT_MS.store(400, std::sync::atomic::Ordering::Relaxed);
                with_app(|a| a.status = None);
                exec("smoke_loop");
            },
            |_, a| {
                let st = a.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
                if st.contains("中止") { Ok(()) } else { Err(format!("狀態列：{st}")) }
            },
        )
        .slow()
        .expect_error(),
    );
    v.push(
        step(
            "Lua：協程裡的無窮迴圈也會被中止",
            |_| {
                with_app(|a| a.status = None);
                exec("smoke_coloop");
            },
            |_, a| {
                let st = a.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
                if st.contains("中止") { Ok(()) } else { Err(format!("狀態列：{st}")) }
            },
        )
        .slow()
        .expect_error(),
    );
    v.push(
        step("Lua：型別錯誤的參數傳給內部函式不會中止程序", |_| exec("smoke_bad"), |_, a| {
            expect("狀態列", status(a).as_deref(), Some("bad ok"))
        })
        .slow(),
    );
    v.push(
        step("Lua：執行外部程式（不顯示主控台視窗，取得結束代碼與輸出）", |_| exec("smoke_proc"), |_, a| {
            expect("狀態列", status(a).as_deref(), Some("proc:3:5:hi"))
        })
        .slow(),
    );
    v.push(
        step(
            "Lua：pick_folder() 選擇資料夾",
            {
                let dir_a = dir_a.clone();
                move |_| {
                    *crate::script::TEST_PICK_FOLDER.lock().unwrap() = Some(dir_a.clone());
                    exec("smoke_pick");
                }
            },
            {
                let dir_a = dir_a.clone();
                move |_, a| expect("狀態列", status(a), Some(format!("pick:{dir_a}")))
            },
        )
        .slow(),
    );
    v.push(
        step("Lua 除錯：連線並設定中斷點", |_| dbg_client::start(), |_, _| {
            let log = dbg_client::log();
            if log.iter().any(|m| m.contains(r#""command":"setBreakpoints""#) && m.contains(r#""verified":true"#)) {
                Ok(())
            } else {
                Err(format!("除錯器回應：{log:?}"))
            }
        })
        .slow(),
    );
    v.push(
        step(
            "Lua 除錯：命令停在中斷點，求值後繼續（暫停期間畫面照常）",
            |_| exec("smoke_dbg"),
            |_, a| {
                let log = dbg_client::log();
                let stopped = log.iter().any(|m| m.contains(r#""event":"stopped""#) && m.contains(r#""reason":"breakpoint""#));
                let frame = log.iter().any(|m| m.contains(r#""name":"smoke_dbg""#) && m.contains("smoke.lua"));
                let value = log.iter().any(|m| m.contains(r#""result":"42""#));
                if !(stopped && frame && value) {
                    return Err(format!("停住 {stopped}、堆疊 {frame}、求值 {value}：{log:?}"));
                }
                expect("狀態列", status(a).as_deref(), Some("dbg:42"))
            },
        )
        .slow(),
    );
    v.push(
        step(
            "Lua：全域表設了 metatable 後仍可呼叫命令",
            |_| exec("smoke_strict"),
            |_, a| expect("狀態列", status(a).as_deref(), Some("strict")),
        )
        .slow(),
    );
    v.push(
        step(
            "Lua：（同上）再執行命令",
            |c| {
                click(c, "", row_pos("a2.txt"));
                exec("smoke_cmd");
            },
            |_, a| expect("狀態列", status(a).as_deref(), Some("smoke:1:a2.txt")),
        )
        .slow(),
    );
    v.push(
        step(
            "Lua：移除測試腳本並重新載入",
            |_| {
                crate::script::TEST_CALL_LIMIT_MS.store(0, std::sync::atomic::Ordering::Relaxed);
                let dir = crate::script::scripts_dir();
                let _ = harness_io(|| std::fs::remove_file(dir.join("smoke.lua")));
                let _ = harness_io(|| std::fs::remove_file(dir.join("error.log")));
                let _ = harness_io(|| std::fs::remove_file(dir.join("zing.log")));
                exec("script.reload");
            },
            |_, a| {
                if a.scripts.has("smoke_cmd") { Err("測試命令還在".into()) } else { Ok(()) }
            },
        )
        .slow(),
    );

    // ------------------------------------------------ 多視窗（hub.rs）：每個視窗一條 UI 執行緒
    v.push(
        step(
            "多視窗：Ctrl+N 以目前的資料夾開新視窗，在另一條 UI 執行緒",
            |c| key(c, "c", letter('n')),
            |c, a| {
                let others = other_windows(c.hwnd);
                expect("新視窗數", others.len(), 1)?;
                let (h, title) = &others[0];
                expect("標題", title.clone(), format!("{} - Zing Explore", a.tab().title()))?;
                let thread = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(*h, None) };
                let mine = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
                if thread == mine { Err("新視窗在同一條執行緒".into()) } else { Ok(()) }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：切換主題，其他視窗跟著換",
            |_| with_app(|a| a.exec("theme.toggle")).unwrap_or(()),
            |_, a| expect("其他視窗的主題", probe_others(a).map(|p| p.theme), Some(a.theme_name.clone())),
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：加入我的最愛，其他視窗跟著更新",
            |_| with_app(|a| a.exec("favorites.add")).unwrap_or(()),
            |_, a| {
                expect("這個視窗", a.is_favorite(&a.tab().path.clone()), true)?;
                expect("其他視窗的我的最愛", probe_others(a).map(|p| p.favorites), Some(a.favorites.clone()))
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：還原主題與我的最愛（其他視窗同樣還原）",
            |_| {
                with_app(|a| {
                    a.exec("favorites.remove");
                    a.exec("theme.toggle");
                });
            },
            |_, a| {
                expect("主題", a.theme_name.as_str(), "dark")?;
                expect("其他視窗", probe_others(a).map(|p| (p.theme, p.favorites)), Some((a.theme_name.clone(), a.favorites.clone())))
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：關閉新視窗，原本的視窗照常運作",
            |c| {
                for (h, _) in other_windows(c.hwnd) {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(h),
                            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            },
            |c, a| {
                expect("其他視窗", other_windows(c.hwnd).len(), 0)?;
                expect("原本的視窗", a.panes.is_empty(), false)
            },
        )
        .slow(),
    );
    // ------------------------------------------------ 工作區（workspace.rs）
    v.push(step(
        "工作區：把目前的視窗（兩個分頁）存成工作區",
        |_| {
            with_app(|a| {
                a.exec("tab.new");
                a.exec("workspace.save --name=冒煙測試");
                a.exec("tab.close");
            });
        },
        |_, a| {
            let w = a.session.workspaces.iter().find(|w| w.name == "冒煙測試").ok_or("沒有存起來")?;
            expect("分頁數", w.window.panes.iter().map(|p| p.tabs.len()).sum::<usize>(), 2)?;
            expect("這個視窗的分頁數", a.panes[a.active_pane].tabs.len(), 1)?;
            let menu = a.cmd_menu_item("workspace.open");
            expect("選單中的工作區", menu.sub.first().map(|i| i.label.clone()), Some("冒煙測試".to_string()))
        },
    ));
    v.push(step("工作區：沒有名稱時列出工作區", |_| with_app(|a| a.exec("workspace.open")).unwrap_or(()), |c, a| {
        expect("選單", a.menu.is_some(), true)?;
        screenshot(c, "工作區選單")
    }));
    v.push(step("工作區：關閉選單", |_| with_app(|a| a.close_menu()).unwrap_or(()), |_, a| expect("選單", a.menu.is_none(), true)));
    v.push(
        step("工作區：在新視窗開啟", |_| with_app(|a| a.exec("workspace.open --name=冒煙測試")).unwrap_or(()), |c, a| {
            expect("新視窗數", other_windows(c.hwnd).len(), 1)?;
            expect("新視窗的分頁數", probe_others(a).map(|p| p.tabs), Some(2))
        })
        .slow(),
    );
    v.push(
        step(
            "工作區：刪除工作區、關閉新視窗",
            |c| {
                with_app(|a| a.exec("workspace.delete --name=冒煙測試"));
                for (h, _) in other_windows(c.hwnd) {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(h),
                            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            },
            |c, a| {
                expect("其他視窗", other_windows(c.hwnd).len(), 0)?;
                expect("工作區", a.session.workspaces.len(), 0)
            },
        )
        .slow(),
    );
    // 檔案作業：另一個視窗開著的資料夾也能改名（作業前經 Hub 暫停其他視窗的監看），復原的堆疊與作業佇列每個視窗一份
    let mw_dir = path::join(&ctx.dir, "多視窗資料夾");
    let mw_renamed = path::join(&ctx.dir, "多視窗資料夾改");
    v.push(
        step(
            "多視窗：另一個視窗開著測試資料夾",
            {
                let mw_dir = mw_dir.clone();
                move |_| {
                    let _ = harness_io(|| std::fs::create_dir_all(&mw_dir));
                    with_app(|a| a.exec(&format!("window.new --path=\"{mw_dir}\"")));
                }
            },
            {
                let mw_dir = mw_dir.clone();
                move |c, a| {
                    expect("其他視窗", other_windows(c.hwnd).len(), 1)?;
                    expect("其他視窗的分頁", probe_others(a).map(|p| p.tab), Some(mw_dir.clone()))
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：改名另一個視窗開著的資料夾，那個視窗的分頁跟著換，復原的堆疊也一樣",
            {
                let mw_dir = mw_dir.clone();
                move |_| {
                    with_app(|a| a.submit_op(crate::shell::FileOp::Rename { path: mw_dir.clone(), new_name: "多視窗資料夾改".into() }));
                    // 送出的視窗忙碌：作業完成的通知晚到，其他視窗的樹狀列監看（合併 250 ms）先看到資料夾不見了，
                    // 分頁仍要跟著改名，不能移到上層
                    crate::window::exclude_from_stall(|| std::thread::sleep(Duration::from_millis(700)));
                }
            },
            {
                let (mw_dir, mw_renamed) = (mw_dir.clone(), mw_renamed.clone());
                move |_, a| {
                    if !exists(&mw_renamed) || exists(&mw_dir) {
                        return Err("沒有改名（其他視窗的監看沒有暫停？）".into());
                    }
                    let p = probe_others(a).ok_or("其他視窗沒有回答")?;
                    expect("其他視窗的分頁", p.tab, mw_renamed.clone())?;
                    expect("其他視窗的復原", p.undo, a.undo_label().map(String::from))
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：復原改名，其他視窗的堆疊跟著變",
            |_| with_app(|a| a.exec("file.undo")).unwrap_or(()),
            {
                let mw_dir = mw_dir.clone();
                move |_, a| {
                    if !exists(&mw_dir) {
                        return Err("沒有復原".into());
                    }
                    let p = probe_others(a).ok_or("其他視窗沒有回答")?;
                    expect("其他視窗的分頁", p.tab, mw_dir.clone())?;
                    expect("其他視窗的復原", p.undo, a.undo_label().map(String::from))
                }
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：作業佇列在每個視窗都有同一個作業",
            {
                let mw_dir = mw_dir.clone();
                move |c| {
                    let src = c.sub("多視窗複製.txt");
                    let _ = harness_io(|| std::fs::write(&src, "x"));
                    with_app(|a| a.exec(&format!("copy \"{src}\" --to=\"{mw_dir}\"")));
                }
            },
            |_, a| {
                let id = a.jobs.list.last().map(|j| j.id).ok_or("沒有作業")?;
                let p = probe_others(a).ok_or("其他視窗沒有回答")?;
                expect("其他視窗有這個作業", p.jobs.contains(&id), true)
            },
        )
        .slow(),
    );
    // ------------------------------------------------ 分頁在視窗之間移動（tabmove.rs）
    v.push(
        step(
            "多視窗：分頁的「移到新視窗」",
            |c| {
                // 先關掉上面的測試視窗，只看這一步開的
                close_other_windows(c);
                with_app(|a| a.exec("tab.new"));
                let n = with_app(|a| tab_total(a)).unwrap_or(0);
                c.notes.push(("tabs_before_move", n.to_string()));
                with_app(|a| a.exec("tab.newwindow"));
            },
            |c, a| {
                let before: usize = c.note("tabs_before_move").and_then(|s| s.parse().ok()).unwrap_or(0);
                expect("這個視窗的分頁數", tab_total(a), before - 1)?;
                expect("其他視窗", other_windows(c.hwnd).len(), 1)?;
                let p = probe_others(a).ok_or("其他視窗沒有回答")?;
                expect("新視窗的分頁數", p.tabs, 1)?;
                expect("新視窗的資料夾", p.tab, a.tab().path.clone())
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：拖曳分頁經過另一個視窗，那個視窗的分頁列標示插入的位置",
            |c| {
                with_app(|a| a.exec("tab.new"));
                let n = with_app(|a| tab_total(a)).unwrap_or(0);
                c.notes.push(("tabs_before_drag", n.to_string()));
                let Some(other) = other_windows(c.hwnd).first().map(|(h, _)| *h) else { return };
                *crate::tabmove::TEST_WINDOW_AT.lock().unwrap() = Some(other.0 as isize);
                let from = with_app(|a| (a.active_pane, a.panes[a.active_pane].active)).and_then(|(p, t)| tab_pos(p, t, 0.5));
                let Some(from) = from else { return };
                let Some(to) = point_over_other_strip(c.hwnd) else { return };
                c.notes.push(("drag_to", format!("{},{}", to.0, to.1)));
                let h = c.hwnd;
                send(h, WM_MOUSEMOVE, 0, mouse_lparam(h, from));
                send(h, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, mouse_lparam(h, from));
                send(h, WM_MOUSEMOVE, MK_LBUTTON.0 as usize, mouse_lparam(h, to));
            },
            |c, a| {
                let p = probe_others(a).ok_or("其他視窗沒有回答")?;
                if p.tab_insert != Some((0, p.tabs)) {
                    // 按下時擷取滑鼠，系統依真實游標的位置補送 WM_MOUSEMOVE：游標停在這個視窗上時
                    // 拖曳被當成回到自己的視窗、標示被拿掉。再移到目標一次，等那個視窗下一輪回答
                    let to = c.note("drag_to").and_then(|s| s.split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))));
                    if let Some((x, y)) = to {
                        a.on_mouse_move(x, y);
                    }
                }
                expect("插入的位置（最後面）", p.tab_insert, Some((0, p.tabs)))
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：放開，分頁移到那個視窗，標示消失",
            |c| {
                let Some(to) = point_over_other_strip(c.hwnd) else { return };
                send(c.hwnd, WM_LBUTTONUP, 0, mouse_lparam(c.hwnd, to));
            },
            |c, a| {
                let before: usize = c.note("tabs_before_drag").and_then(|s| s.parse().ok()).unwrap_or(0);
                expect("這個視窗的分頁數", tab_total(a), before - 1)?;
                let p = probe_others(a).ok_or("其他視窗沒有回答")?;
                expect("那個視窗的分頁數", p.tabs, 2)?;
                expect("標示", p.tab_insert, None)
            },
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：拖曳分頁到沒有 zing 視窗的地方，開成新視窗",
            |c| {
                with_app(|a| a.exec("tab.new"));
                *crate::tabmove::TEST_WINDOW_AT.lock().unwrap() = Some(0);
                let from = with_app(|a| (a.active_pane, a.panes[a.active_pane].active)).and_then(|(p, t)| tab_pos(p, t, 0.5));
                // 用戶區外
                drag(c, from, Some((5000.0, 10.0)));
            },
            |c, _| expect("其他視窗", other_windows(c.hwnd).len(), 2),
        )
        .slow(),
    );
    v.push(
        step(
            "多視窗：關閉測試的視窗",
            |c| {
                *crate::tabmove::TEST_WINDOW_AT.lock().unwrap() = None;
                close_other_windows(c);
            },
            |c, _| expect("其他視窗", other_windows(c.hwnd).len(), 0),
        )
        .slow(),
    );

    // ------------------------------------------------ 從外部開啟資料夾（設為預設的檔案總管後，其他程序轉來的路徑；instance.rs）
    let tab_paths = |a: &App| a.panes.iter().flat_map(|p| p.tabs.iter().map(|t| t.path.clone())).collect::<Vec<_>>();
    let active_path = |a: &App| a.tab().path.clone();
    v.push(step(
        "外部開啟：隔離模式拒絕其他程序轉來的資料夾",
        move |c| {
            let data: Vec<u16> = c.dir.encode_utf16().collect();
            let cds = windows::Win32::System::DataExchange::COPYDATASTRUCT {
                dwData: crate::instance::OPEN_MAGIC,
                cbData: (data.len() * 2) as u32,
                lpData: data.as_ptr() as *mut _,
            };
            let r = unsafe { SendMessageW(c.hwnd, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize))) };
            c.notes.push(("copydata", r.0.to_string()));
            let tabs = with_app(|a| tab_paths(a).join("|")).unwrap_or_default();
            c.notes.push(("tabs_before", tabs));
        },
        move |c, a| {
            expect("回傳值", c.note("copydata"), Some("0"))?;
            expect("分頁不變", Some(tab_paths(a).join("|")), c.note("tabs_before").map(String::from))
        },
    ));
    v.push(step(
        "外部開啟：隔離模式拒絕其他程序要求開新視窗",
        |c| {
            let cds = windows::Win32::System::DataExchange::COPYDATASTRUCT {
                dwData: crate::instance::NEW_WINDOW_MAGIC,
                cbData: 0,
                lpData: std::ptr::null_mut(),
            };
            let r = unsafe { SendMessageW(c.hwnd, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize))) };
            c.notes.push(("copydata_window", r.0.to_string()));
        },
        |c, _| {
            expect("回傳值", c.note("copydata_window"), Some("0"))?;
            expect("其他視窗", other_windows(c.hwnd).len(), 0)
        },
    ));
    v.push(step(
        "外部開啟：沒開著的資料夾開新分頁並切換過去",
        |c| {
            let target = path::parent(&c.dir).unwrap_or_default();
            with_app(|a| a.open_folder(target));
        },
        move |c, a| {
            let target = path::parent(&c.dir).unwrap_or_default();
            let before = c.note("tabs_before").map_or(0, |t| t.split('|').count());
            expect("分頁數", tab_paths(a).len(), before + 1)?;
            expect("作用中的分頁", active_path(a), target)
        },
    ));
    v.push(step(
        "外部開啟：已開著的資料夾（大小寫不同）切換到那個分頁",
        |c| {
            let target = path::parent(&c.dir).unwrap_or_default().to_uppercase();
            with_app(|a| {
                a.panes[a.active_pane].active = 0;
                a.open_folder(target);
            });
        },
        move |c, a| {
            let target = path::parent(&c.dir).unwrap_or_default();
            let before = c.note("tabs_before").map_or(0, |t| t.split('|').count());
            expect("分頁數不變", tab_paths(a).len(), before + 1)?;
            expect("作用中的分頁", active_path(a), target)
        },
    ));
    v.push(step(
        "外部開啟：Win+E 的「此電腦」",
        |_| {
            let pc = match zing_core::startup::parse_args(&["zing.exe".into(), zing_core::startup::THIS_PC.into()]) {
                Some(zing_core::startup::Target::Folder(p)) => p,
                _ => "解析錯誤".into(),
            };
            with_app(|a| a.open_folder(pc));
        },
        move |_, a| expect("作用中的分頁", active_path(a), String::new()),
    ));
    v.push(
        step("此電腦：系統磁碟機有容量（大小欄是總容量）", |_| {}, |_, a| {
            let root = format!("{}\\", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()));
            let s = a.drives.space(&root).ok_or_else(|| format!("{root} 沒有容量"))?;
            if s.total == 0 || s.free > s.total {
                return Err(format!("{s:?}"));
            }
            expect("大小欄", a.drive_total_text(&root), Some(zing_core::format::size_short(s.total)))
        })
        .slow(),
    );
    v.push(step("此電腦：磁碟機的名稱是「標籤 (C:)」", |_| {}, |_, a| {
        let root = system_root();
        let title = a.drives.title(&root).ok_or("沒有名稱")?;
        if title.ends_with(&format!("({})", root.trim_end_matches('\\'))) { Ok(()) } else { Err(title) }
    }));
    v.push(step(
        "此電腦：F2 編輯系統磁碟機的標籤",
        |c| {
            *crate::drives::TEST_SET_LABEL.lock().unwrap() = Some(Vec::new());
            let root = system_root();
            with_app(|a| {
                let t = a.tab_mut();
                if let Some(i) = t.view.iter().position(|&e| t.listing.name_string(e as usize).eq_ignore_ascii_case(&root)) {
                    t.select_only(i);
                }
            });
            key(c, "", VK_F2);
        },
        |_, a| {
            let root = system_root();
            match &a.edit {
                Some(e) if matches!(&e.kind, EditKind::DriveLabel { root: r } if r.eq_ignore_ascii_case(&root)) => {
                    let label = a.drives.get(&root).and_then(|i| i.label.clone()).unwrap_or_default();
                    expect("內容", crate::window::edit_text(e.hwnd), label)
                }
                _ => Err("標籤的輸入框沒有出現".into()),
            }
        },
    ));
    v.push(
        step("此電腦：輸入標籤後 Enter（冒煙測試不真的改）", |_| edit_commit("冒煙測試標籤"), |_, a| {
            let root = system_root();
            let done = crate::drives::TEST_SET_LABEL.lock().unwrap().clone().unwrap_or_default();
            expect("改標籤", done, vec![(root.clone(), "冒煙測試標籤".to_string())])?;
            expect("名稱", a.drives.title(&root), Some(format!("冒煙測試標籤 ({})", root.trim_end_matches('\\'))))
        })
        .slow(),
    );
    v.push(step(
        "截圖：此電腦",
        |_| *crate::drives::TEST_SET_LABEL.lock().unwrap() = None,
        |c, _| screenshot(c, "41-此電腦"),
    ));
    v.push(step("此電腦：縮圖檢視", |_| exec("view.mode medium"), |_, a| {
        expect("檢視", a.tab().mode, zing_core::folderview::ViewMode::Thumbnails)
    }));
    v.push(step("此電腦：小縮圖的格子也放得下可用與總容量", |_| exec("view.mode small"), |_, a| {
        let s = a.drives.space(&system_root()).ok_or("沒有容量")?;
        a.layout = a.compute_layout();
        let g = a.grid(a.active_pane, a.layout.panes[a.active_pane].list).ok_or("不是縮圖檢視")?;
        let (text, room) = (crate::drives::space_text(s), g.caption(g.cell(0)).w);
        if text.contains(&zing_core::format::size_short(s.total)) && a.gfx.measure(&text, crate::gfx::Font::Text) <= room { Ok(()) } else { Err(format!("{text}：{room}")) }
    }));
    v.push(step("截圖：此電腦（小縮圖）", |_| {}, |c, _| screenshot(c, "41c-此電腦-小縮圖")));
    v.push(step("截圖：此電腦（縮圖）", |_| exec("view.mode medium"), |c, _| screenshot(c, "41b-此電腦-縮圖")));
    v.push(step("此電腦：回到清單檢視", |_| exec("view.mode list"), |_, a| {
        expect("檢視", a.tab().mode, zing_core::folderview::ViewMode::List)
    }));
    v.push(step(
        "外部開啟：其他程式要求選取檔案（瀏覽器的「在資料夾中顯示」）切到那個資料夾並選取",
        |c| {
            let file = c.sub("a2.txt");
            with_app(|a| a.select_from_outside(file, false));
        },
        move |c, a| {
            expect("作用中的分頁", active_path(a), c.dir.clone())?;
            let tab = a.tab();
            let selected: Vec<String> = tab.selected_entries().iter().map(|&e| String::from_utf16_lossy(tab.listing.name(e))).collect();
            expect("選取", selected, vec!["a2.txt".to_string()])
        },
    ));
    v.push(step(
        "外部開啟：關閉這幾步開的分頁",
        |c| {
            let keep: Vec<String> = c.note("tabs_before").unwrap_or_default().split('|').map(String::from).collect();
            with_app(|a| {
                for p in (0..a.panes.len()).rev() {
                    for t in (0..a.panes[p].tabs.len()).rev() {
                        if !keep.contains(&a.panes[p].tabs[t].path) {
                            a.close_tab(p, t);
                        }
                    }
                }
            });
        },
        move |c, a| expect("分頁", Some(tab_paths(a).join("|")), c.note("tabs_before").map(String::from)),
    ));

    // ------------------------------------------------ 更新與「關於」（隔離模式不連網：以 TEST_LATEST、TEST_PROJECTS 代替）
    use crate::update::UpdateAction as UA;
    let banner_text = |a: &App| a.update_banner().map(|b| b.text);
    let about_tab = || zing_core::prefs::groups().iter().position(|g| *g == "關於");
    // 「關於」頁第一個符合的列中第 n 個按鈕或連結的中心（與鍵盤目標相同）
    let about_pos = |want: fn(&Row) -> bool, n: usize| {
        with_app(|a| {
            let k = a.settings_page()?.rows().iter().position(want)?;
            a.side_reveal(k)?;
            let panel = a.layout.side_panel?;
            a.settings_targets(panel, crate::sidepanel::Line::Row(k)).get(n).map(|(_, r)| mid(*r))
        })
        .flatten()
    };
    let is_title: fn(&Row) -> bool = |r| matches!(r, Row::AboutTitle(_));
    let is_status: fn(&Row) -> bool = |r| matches!(r, Row::UpdateStatus(_));
    v.push(step(
        "更新：「檢查更新」開啟設定的「關於」，有功能更新時「關於」與主畫面的橫幅都顯示；也列出作者的其他專案",
        |_| {
            *crate::update::TEST_LATEST.lock().unwrap() = Some("99.1.0".into());
            let project = |id: &str, name: &str, tagline: &str| crate::about::Project {
                name: name.into(),
                tagline: tagline.into(),
                platforms: vec!["Windows".into(), "macOS".into()],
                url: format!("https://github.com/zoosewu/{id}"),
                cover_url: None,
                cover: None,
            };
            *crate::about::TEST_PROJECTS.lock().unwrap() = Some(vec![
                // 很長的介紹：換行、卡片變高，不截斷
                project("zoo-type", "Zoo Type", &"大千排列的繁體注音輸入法，".repeat(8)),
                project("zoo-downloader", "Zoo Downloader", "下載工具"),
                project("waypoint", "waypoint", "書籤"),
            ]);
            exec("update.check");
        },
        move |_, a| {
            expect("設定", a.settings_page().map(|p| p.category), about_tab())?;
            let st = a.about_status();
            expect("關於", (st.text.as_str(), st.error, st.actions), ("有新版本 v99.1.0", false, vec![UA::Notes, UA::Install]))?;
            let b = a.update_banner().ok_or("沒有橫幅")?;
            expect("橫幅", (b.text.as_str(), b.actions, b.close), ("有新版本 v99.1.0", vec![UA::Notes, UA::Skip, UA::Install], true))?;
            a.layout = a.compute_layout();
            expect("橫幅的目標", a.layout.banner.as_ref().map(|b| b.targets.len()), Some(4))?;
            let rows = a.settings_page().map(|p| p.rows()).unwrap_or_default();
            expect("其他專案的副標題", rows.contains(&Row::Section("作者的其他專案")), true)?;
            // 兩個一列（zoo-release 的 docs/ui-layout.svg）：三個專案是兩組；介紹很長的那一組比較高
            let page = a.settings_page().ok_or("設定")?;
            expect("其他專案的組數", page.project_rows.len(), 2)?;
            let (tall, short) = (page.group_rows(0), page.group_rows(1));
            if tall <= short || short < crate::prefspage::PROJECT_LINES {
                return Err(format!("每組的列數：{tall}、{short}"));
            }
            let lines = rows.iter().filter(|r| matches!(r, Row::Project(..))).count();
            expect("其他專案的列", lines, tall + short)?;
            // 副標題右側的「查看全部」是一個目標
            let section = rows.iter().position(|r| *r == Row::Section("作者的其他專案"));
            let see_all = section.zip(a.layout.side_panel).map_or(0, |(k, panel)| a.settings_targets(panel, crate::sidepanel::Line::Row(k)).len());
            expect("查看全部", see_all, 1)?;
            let cards = |g: usize| {
                let k = rows.iter().position(|r| matches!(r, Row::Project(_, x, 0) if *x == g));
                let panel = a.layout.side_panel;
                k.zip(panel).map_or(0, |(k, panel)| a.settings_targets(panel, crate::sidepanel::Line::Row(k)).len())
            };
            expect("每組的卡片", (cards(0), cards(1)), (2, 1))
        },
    ));
    v.push(step("截圖：關於", |_| {}, |c, _| screenshot(c, "33-關於")));
    v.push(step(
        "更新：「關於」的「更新」（隔離模式不安裝），Esc 關閉設定",
        move |c| {
            click(c, "", about_pos(is_status, 1));
            key(c, "", VK_ESCAPE);
        },
        move |_, a| {
            expect("狀態列", status(a).as_deref(), Some("效能與冒煙測試不安裝更新"))?;
            expect("設定", a.settings_page().is_none(), true)
        },
    ));
    v.push(step("截圖：新版本的橫幅", |_| {}, |c, _| screenshot(c, "26-更新橫幅")));
    v.push(step("更新：橫幅的「略過此版本」記下 主.次、橫幅消失", |c| click(c, "", banner_pos(1)), move |_, a| {
        expect("略過", a.update_state.as_ref().and_then(|s| s.skipped.clone()).as_deref(), Some("99.1"))?;
        expect("橫幅", banner_text(a), None)
    }));
    v.push(step(
        "更新：只有功能更新顯示橫幅（修補版只在「關於」），略過涵蓋整個次版本",
        |_| {},
        move |_, a| {
            let cur = crate::update::current();
            let checked = |a: &mut App, latest: String| {
                let mut s = a.update_state.clone().unwrap_or_default();
                s.latest = Some(latest);
                a.on_update_checked(s, None, false);
            };
            let patch = format!("{}.{}.{}", cur.major, cur.minor, cur.patch + 1);
            checked(a, patch.clone());
            expect("修補版的橫幅", banner_text(a), None)?;
            expect("修補版的「關於」", a.about_status().text, format!("有新版本 v{patch}"))?;
            checked(a, "99.1.3".into());
            expect("略過的次版本", banner_text(a), None)?;
            checked(a, "99.2.0".into());
            expect("新的次版本", banner_text(a).as_deref(), Some("有新版本 v99.2.0"))
        },
    ));
    let f10 = VIRTUAL_KEY(0x79);
    v.push(step(
        "更新：F10 進入命令列、Tab 移到橫幅的第一個按鈕",
        move |c| {
            key(c, "", f10);
            key(c, "", VK_TAB);
        },
        |_, a| {
            expect("命令列", a.bar_focus, None)?;
            expect("橫幅", a.banner_focus, Some(0))
        },
    ));
    v.push(step(
        "更新：End 移到 ✕、Enter（稍後）：這次執行不再顯示",
        |c| {
            key(c, "", VK_END);
            key(c, "", VK_RETURN);
        },
        move |_, a| {
            expect("橫幅", banner_text(a), None)?;
            expect("焦點", a.banner_focus, None)
        },
    ));
    v.push(step(
        "更新：關閉自動檢查時不顯示橫幅",
        |_| {
            with_app(|a| {
                a.banner_dismissed = false;
                if let Some(i) = zing_core::prefs::PREFS.iter().position(|p| p.key == "update.check") {
                    a.set_pref(i, "false".into());
                }
            });
        },
        move |_, a| {
            expect("關閉時", banner_text(a), None)?;
            if let Some(i) = zing_core::prefs::PREFS.iter().position(|p| p.key == "update.check") {
                a.set_pref(i, "true".into());
            }
            expect("開啟時", banner_text(a).as_deref(), Some("有新版本 v99.2.0"))
        },
    ));
    v.push(step(
        "更新：已是最新版時，「關於」的「檢查更新」顯示上次檢查的時間",
        move |c| {
            *crate::update::TEST_LATEST.lock().unwrap() = Some(crate::update::current().to_string());
            with_app(|a| a.open_settings_on(zing_core::prefs::Kind::About));
            click(c, "", about_pos(is_title, 0));
        },
        move |_, a| {
            let st = a.about_status();
            let detail = st.detail.unwrap_or_default();
            if st.text != "已是最新版" || !detail.starts_with("（上次檢查：今天 ") {
                return Err(format!("關於：{}{detail}", st.text));
            }
            expect("錯誤與按鈕", (st.error, st.actions), (false, Vec::new()))?;
            expect("橫幅", banner_text(a), None)
        },
    ));
    v.push(step(
        "更新：還原（結束）",
        |_| {
            *crate::update::TEST_LATEST.lock().unwrap() = None;
            *crate::about::TEST_PROJECTS.lock().unwrap() = None;
            with_app(|a| {
                a.close_side_panels();
                a.update_state = None;
                a.status = None;
            });
        },
        |_, a| expect("設定", (a.config.update.check, a.settings_page().is_none()), (true, true)),
    ));

    // ------------------------------------------------ 歡迎畫面（隔離模式不是第一次啟動：以命令開啟；設定只改記憶體）
    // 第 k 個項目的位置：控制項（value）或名稱
    let welcome_pos = |key: &'static str, value: bool| {
        move || {
            with_app(|a| {
                a.layout = a.compute_layout();
                let i = zing_core::prefs::PREFS.iter().position(|p| p.key == key)?;
                let k = crate::welcome::items().iter().position(|&x| x == i)?;
                let (_, first, control) = *a.welcome_layout()?.rows.get(k)?;
                let x = if value { control.l + 12.0 } else { first.l + 12.0 };
                Some((x, (first.t + first.b) / 2.0))
            })
            .flatten()
        }
    };
    // 第 k 個項目的開關（按下按鈕後的值）
    fn welcome_on(a: &App, key: &str, kind: Option<zing_core::prefs::Kind>) -> Option<bool> {
        let i = zing_core::prefs::PREFS.iter().position(|p| if key.is_empty() { Some(p.kind) == kind } else { p.key == key })?;
        let k = crate::welcome::items().iter().position(|&x| x == i)?;
        a.welcome_switch(k).map(|(on, _)| on)
    }
    use zing_core::prefs::Kind as PrefKind;
    v.push(step(
        "歡迎畫面：第一次啟動時預設的檔案總管、顯示隱藏檔案、NTFS 索引服務預設開啟，Esc 關閉不套用",
        |c| {
            let before = with_app(|a| format!("{:?}", a.default_app)).unwrap_or_default();
            c.notes.push(("welcome_default_app", before));
            with_app(|a| {
                a.first_run = true;
                a.open_welcome();
                a.first_run = false;
            });
            let on = with_app(|a| {
                [welcome_on(a, "", Some(PrefKind::DefaultApp)), welcome_on(a, "show_hidden", None), welcome_on(a, "", Some(PrefKind::IndexSizes)), welcome_on(a, "", Some(PrefKind::IndexSearch))]
            });
            c.notes.push(("welcome_first", format!("{on:?}")));
            key(c, "", VK_ESCAPE);
        },
        |c, a| {
            expect("開關", c.note("welcome_first"), Some(format!("{:?}", Some([Some(true); 4])).as_str()))?;
            expect("歡迎畫面", a.welcome.is_none(), true)?;
            expect("顯示隱藏檔案", a.show_hidden, false)?;
            expect("預設的檔案總管不變", Some(format!("{:?}", a.default_app)).as_deref(), c.note("welcome_default_app"))
        },
    ));
    v.push(step("歡迎畫面：從設定「系統 → 歡迎畫面…」開啟（關閉設定）", |c| {
        with_app(|a| a.open_settings_on(PrefKind::Action("welcome.show")));
        let i = zing_core::prefs::PREFS.iter().position(|p| p.kind == PrefKind::Action("welcome.show"));
        click(c, "", i.and_then(|i| settings_pos(Row::Field(i), false)));
    }, |_, a| {
        expect("歡迎畫面", a.welcome.is_some(), true)?;
        expect("設定", a.settings_page().is_none(), true)?;
        expect("第一次啟動", a.first_run, false)?;
        expect("鍵盤焦點", a.welcome.as_ref().map(|w| w.focus), Some(0))
    }));
    v.push(step("截圖：歡迎畫面", |_| {}, |c, _| screenshot(c, "28-歡迎畫面")));
    v.push(step("歡迎畫面：標題的 ⓘ 說明怎麼套用，索引服務的項目寫著需要 UAC", |c| {
        hover_at(c, with_app(|a| a.welcome_title_info().map(|(_, r)| mid(r))).flatten());
        with_app(|a| a.on_tip_timer());
        c.notes.push(("welcome_title_info", shown_tip()));
        let k = crate::welcome::items().iter().position(|&i| zing_core::prefs::PREFS[i].kind == PrefKind::IndexSearch);
        hover_at(c, with_app(|a| k.and_then(|k| a.welcome_info(k)).map(|(_, r)| mid(r))).flatten());
        with_app(|a| a.on_tip_timer());
        c.notes.push(("welcome_info", shown_tip()));
    }, |c, _| {
        let (title, item) = (c.note("welcome_title_info").unwrap_or_default(), c.note("welcome_info").unwrap_or_default());
        if !title.contains("開始使用") || !item.contains("Ctrl+F") {
            return Err(format!("提示：{title}／{item}"));
        }
        Ok(())
    }));
    v.push(step("截圖：歡迎畫面的說明提示", |_| {
        with_app(|a| show_info(a, crate::info::InfoAt::WelcomeTitle));
    }, |c, a| info_screenshot(c, a, crate::info::InfoAt::WelcomeTitle, "28b-歡迎說明")));
    let hidden_pos = welcome_pos("show_hidden", true);
    v.push(step("歡迎畫面：點開關切換顯示隱藏檔案（按下按鈕才套用）", move |c| click(c, "", hidden_pos()), |_, a| {
        expect("開關", welcome_on(a, "show_hidden", None), Some(true))?;
        expect("顯示隱藏檔案", a.show_hidden, false)?;
        expect("歡迎畫面仍開著", a.welcome.is_some(), true)
    }));
    let theme_pos = welcome_pos("theme", true);
    v.push(step("歡迎畫面：點主題開啟下拉選單（目前的打勾）", move |c| click(c, "", theme_pos()), |_, a| {
        let m = a.menu.as_ref().ok_or("沒有選單")?;
        let checked: Vec<&str> = m.levels[0].items.iter().filter(|i| i.checked).map(|i| i.label.as_str()).collect();
        expect("打勾", checked, vec!["緊湊深色"])
    }));
    v.push(step("歡迎畫面：選「緊湊淺色」立即套用", |c| click(c, "", menu_item_pos(0, "緊湊淺色")), |_, a| {
        expect("選單", a.menu.is_none(), true)?;
        expect("主題", a.config.theme.as_str(), "light")?;
        expect("歡迎畫面仍開著", a.welcome.is_some(), true)
    }));
    v.push(step("歡迎畫面：背後的清單點不到", |c| {
        let below = with_app(|a| a.layout.panes.first().map(|p| (p.list.l + 20.0, p.list.t + 10.0))).flatten();
        click(c, "", below);
    }, |_, a| expect("歡迎畫面仍開著", a.welcome.is_some(), true)));
    v.push(step(
        "歡迎畫面：Shift+Tab 到「開始使用」，Enter 關閉",
        |c| {
            // 點過的項目會成為焦點：從第一項開始
            with_app(|a| a.welcome.as_mut().map(|w| w.focus = 0));
            key(c, "s", VK_TAB);
            let f = with_app(|a| a.welcome.as_ref().map(|w| w.focus)).flatten();
            c.notes.push(("welcome_focus", format!("{f:?}")));
            key(c, "", VK_RETURN);
        },
        |c, a| {
            let last = crate::welcome::items().len() + crate::welcome::BUTTONS.len() - 1;
            expect("焦點", c.note("welcome_focus"), Some(format!("{:?}", Some(last)).as_str()))?;
            expect("歡迎畫面", a.welcome.is_none(), true)?;
            expect("套用了顯示隱藏檔案", a.show_hidden, true)
        },
    ));
    v.push(step(
        "歡迎畫面：還原設定（結束）",
        |_| {
            with_app(|a| {
                for (key, value) in [("show_hidden", "false"), ("theme", "dark")] {
                    let i = zing_core::prefs::PREFS.iter().position(|p| p.key == key).unwrap();
                    a.set_pref(i, value.into());
                }
            });
        },
        |_, a| {
            expect("顯示隱藏檔案", a.show_hidden, false)?;
            expect("主題", a.config.theme.as_str(), "dark")
        },
    ));

    // ------------------------------------------------ 快速鍵的情境（隔離模式只改記憶體中的按鍵）
    let kc_in = |s: &str, w: zing_core::keymap::Scope| zing_core::keymap::KeyChord::parse(s).unwrap().in_scope(w);
    use zing_core::keymap::Scope;
    v.push(step(
        "快速鍵情境：回到測試資料夾",
        |c| {
            let dir = c.dir.clone();
            with_app(|a| {
                a.close_side_panels();
                a.focus = crate::app::Focus::List;
                let p = a.active_pane;
                a.navigate(p, dir, true);
            });
        },
        |c, a| {
            expect("資料夾", a.tab().path.as_str(), c.dir.as_str())?;
            if a.tab().is_loading() || a.tab().view.len() < 3 { Err("清單還沒載入".into()) } else { Ok(()) }
        },
    ));
    v.push(step(
        "快速鍵情境：清單中把 J 綁成 cursor.down，J 往下移動（不開始篩選）",
        move |c| {
            with_app(|a| {
                a.config.keys.push((kc_in("J", Scope::List), "cursor.down".into()));
                a.tab_mut().select_only(0);
            });
            key(c, "", letter('j'));
        },
        |_, a| {
            expect("焦點", a.tab().focus, 1)?;
            expect("篩選", a.tab().filter.as_str(), "")
        },
    ));
    v.push(step(
        "快速鍵情境：樹狀列中 J 不作用（只綁在清單）",
        |c| {
            let before = with_app(|a| {
                a.focus = crate::app::Focus::Tree;
                a.tree.focus
            });
            c.notes.push(("tree_focus_before", format!("{before:?}")));
            key(c, "", letter('j'));
            let after = with_app(|a| {
                let f = a.tree.focus;
                a.focus = crate::app::Focus::List;
                f
            });
            c.notes.push(("tree_focus_after", format!("{after:?}")));
        },
        |c, a| {
            expect("樹狀列的焦點", c.note("tree_focus_after"), c.note("tree_focus_before"))?;
            expect("篩選", a.tab().filter.as_str(), "")
        },
    ));
    v.push(step(
        "快速鍵情境：解除清單的 Down 後，Down 不做事",
        move |c| {
            with_app(|a| {
                a.config.keys.retain(|(k, _)| *k != kc_in("Down", Scope::List));
                a.tab_mut().select_only(1);
            });
            key(c, "", VK_DOWN);
        },
        |_, a| expect("焦點", a.tab().focus, 1),
    ));
    v.push(step(
        "快速鍵情境：篩選中字元鍵是篩選文字（J 綁了命令也一樣），Esc 清除",
        |c| {
            key(c, "", letter('a'));
            key(c, "", letter('j'));
            let f = with_app(|a| a.tab().filter.clone()).unwrap_or_default();
            c.notes.push(("filter_typed", f));
            key(c, "", VK_ESCAPE);
        },
        |c, a| {
            expect("篩選文字", c.note("filter_typed"), Some("aj"))?;
            expect("Esc 後", a.tab().filter.as_str(), "")
        },
    ));
    v.push(step(
        "直接打字：跳到名稱開頭相符的項目（list.typing = jump）",
        |c| {
            // 目標：後面的項目中名稱開頭是英數字的；從第 1 個項目開始輪流找
            let plan = with_app(|a| {
                a.config.list.typing = zing_core::config::Typing::Jump;
                a.jump = None;
                let tab = a.tab_mut();
                tab.select_only(0);
                let n = tab.view.len();
                let name = |i: usize| String::from_utf16_lossy(tab.listing.name(tab.view[i] as usize)).to_lowercase();
                let first = (1..n).rev().find_map(|i| name(i).chars().next().filter(|c| c.is_ascii_alphanumeric()))?;
                let expected = (1..=n).map(|k| k % n).find(|&i| name(i).starts_with(first))?;
                Some((first, expected))
            })
            .flatten();
            c.notes.push(("jump_expected", plan.map_or(String::new(), |(_, e)| e.to_string())));
            if let Some((ch, _)) = plan {
                key(c, "", letter(ch));
            }
        },
        |c, a| {
            let expected = c.note("jump_expected").and_then(|e| e.parse::<usize>().ok()).ok_or("找不到可測試的項目")?;
            expect("焦點", a.tab().focus, expected)?;
            expect("篩選", a.tab().filter.as_str(), "")
        },
    ));
    v.push(step(
        "直接打字：不做事；filter.start 之後才開始篩選",
        |c| {
            with_app(|a| a.config.list.typing = zing_core::config::Typing::None);
            key(c, "", letter('x'));
            let f = with_app(|a| a.tab().filter.clone()).unwrap_or_default();
            c.notes.push(("typed_none", f));
            exec("filter.start");
            key(c, "", letter('x'));
        },
        |c, a| {
            expect("不做事", c.note("typed_none"), Some(""))?;
            expect("filter.start 之後", a.tab().filter.as_str(), "x")
        },
    ));
    v.push(step(
        "直接打字：還原（篩選）",
        |_| {
            with_app(|a| {
                a.config.list.typing = zing_core::config::Typing::Filter;
                a.set_filter(String::new());
            });
        },
        |_, a| {
            expect("篩選", a.tab().filter.as_str(), "")?;
            expect("設定", a.config.list.typing, zing_core::config::Typing::Filter)
        },
    ));
    v.push(step(
        "快速鍵情境：命令面板中 Ctrl+J 綁成 ui.down 後往下移動",
        move |c| {
            with_app(|a| a.config.keys.push((kc_in("Ctrl+J", Scope::Popup), "ui.down".into())));
            key(c, "cs", letter('p'));
            if let Some(h) = edit_hwnd() {
                key_to(h, "c", letter('j'));
                key_to(h, "c", letter('j'));
            }
        },
        |_, a| {
            palette_open(a)?;
            let p = a.palette.as_ref().ok_or("面板已關閉")?;
            expect("選取", p.sel, 2)?;
            expect("輸入框", p.query.as_str(), "")
        },
    ));
    v.push(step("快速鍵情境：Esc 關閉命令面板", |_| palette_key(VK_ESCAPE), |_, a| palette_closed(a)));
    v.push(step(
        "快速鍵編輯器：在清單的命令上錄下的按鍵屬於清單情境",
        |c| {
            with_app(|a| {
                a.open_keys_panel();
                if let Some(kp) = a.keys_panel_mut() {
                    kp.query = "清單：向下".into();
                    kp.recording = Some("cursor.down".into());
                }
            });
            key(c, "s", letter('j'));
        },
        move |_, a| {
            expect("清單的 Shift+J", a.config.command_for(kc_in("Shift+J", Scope::List)), Some("cursor.down"))?;
            expect("全域的 Shift+J", a.config.command_for(kc_in("Shift+J", Scope::Global)), None)
        },
    ));
    v.push(step("截圖：快速鍵編輯器（清單的命令）", |_| {}, |c, _| screenshot(c, "29-快速鍵情境")));
    v.push(step(
        "快速鍵情境：還原所有按鍵並關閉面板",
        |_| {
            with_app(|a| {
                a.config.keys = a.config.config_keys.clone();
                a.close_side_panels();
            });
        },
        move |_, a| {
            expect("面板", a.keys_panel().is_none(), true)?;
            expect("清單的 Down", a.config.command_for(kc_in("Down", Scope::List)), Some("cursor.down"))?;
            expect("清單的 J", a.config.command_for(kc_in("J", Scope::List)), None)
        },
    ));

    // 狀態列錯誤與 UI 執行緒 I/O 防呆的回報在 finish() 統一檢查
    v.push(step("截圖：結束畫面", |_| {}, |c, _| screenshot(c, "03-結束")));
    v
}
