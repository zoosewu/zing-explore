#![windows_subsystem = "windows"]
//! zing-explore：Windows 11 檔案總管（執行檔 zing.exe）。

mod about;
mod app;
mod archive;
mod backdrop;
mod batch;
mod cmdbar;
mod cmdbaredit;
mod compare;
mod confirm;
mod ctxmenu;
mod cut;
mod defaultapp;
mod drives;
mod edit;
mod filetools;
mod gfx;
mod hub;
mod icons;
mod index;
mod info;
mod inuse;
mod instance;
mod views;
mod input;
mod jobs;
mod keyspanel;
mod luadebug;
mod menu;
mod model;
mod navkeys;
mod offline;
mod palette;
mod pastedata;
mod perf;
mod pins;
mod prefspage;
mod preview;
mod prevhost;
mod recent;
mod services;
mod settings;
mod shell;
mod shellext;
mod shellhost;
mod shellwin;
mod sidepanel;
mod script;
mod search;
mod sizes;
mod spring;
mod tabmeta;
mod tabmove;
mod taskbar;
mod terminal;
mod themeedit;
mod themepanel;
mod thumbs;
mod tooltip;
mod undo;
mod update;
mod vacate;
#[cfg(feature = "smoke")]
mod smoke;
/// 一般建置不含冒煙測試（tools/smoke.ps1 以 `--features smoke` 建置），不增加執行檔大小
#[cfg(not(feature = "smoke"))]
mod smoke {
    use windows::Win32::Foundation::HWND;

    pub struct Smoke;

    impl Smoke {
        /// 收到冒煙測試參數卻沒有這個功能：直接結束，不要用使用者的工作階段開出一般視窗
        pub fn from_args(args: &[String]) -> Option<Self> {
            if args.iter().any(|a| a.starts_with("--smoke-")) {
                std::process::exit(2);
            }
            None
        }

        pub fn dir(&self) -> &str {
            ""
        }
    }

    pub fn start(_hwnd: HWND, _smoke: Smoke) {}

    pub fn tick(_hwnd: HWND) {}

    pub fn running() -> bool {
        false
    }
}
mod view;
mod welcome;
#[macro_use]
extern crate zing_core;
mod window;
mod workspace;

use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWMAXIMIZED, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, ShowWindow};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // 以系統管理員身分改磁碟區標籤（drives.rs 經 UAC 執行）
    if let Some(code) = drives::elevated_main(&args) {
        std::process::exit(code);
    }
    let perf = perf::Perf::from_args(&args);
    let smoke = smoke::Smoke::from_args(&args);
    perf::mark("main");
    let isolated = perf.is_some() || smoke.is_some();
    // 命令列的資料夾（設為預設的檔案總管後由 Windows 傳入）；隔離模式不看
    let open = match zing_core::startup::parse_args(&args).filter(|_| !isolated) {
        Some(zing_core::startup::Target::Explorer(target)) => return open_in_explorer(&target),
        Some(zing_core::startup::Target::Folder(p)) => Some(p),
        None => None,
    };
    // 已經有 zing 開著：轉給它（有資料夾就開新分頁，沒有就開新視窗）
    if !isolated && !instance::start(open.as_deref()) {
        return;
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    hub::run(hub::WindowInit { perf, smoke, open, primary: true, ..Default::default() });
    update::relaunch();
}

/// 視窗的執行緒（hub.rs）：建立視窗與 App，處理訊息直到視窗關閉
pub fn window_thread(init: hub::WindowInit) {
    zing_core::guard::mark_ui_thread();
    if let Err(e) = run(init) {
        fatal(&tr!("Zing Explore 無法啟動：{e}", e = e.message()));
    }
}

fn run(init: hub::WindowInit) -> windows::core::Result<()> {
    let hub::WindowInit { perf, smoke, open, primary, restore, rect, id, inherit, .. } = init;
    let is_perf = perf.is_some();
    let isolated = is_perf || smoke.is_some() || init.isolated;
    window::register_class();
    let saved = if !primary {
        // 還原的視窗帶著自己的位置；Ctrl+N 開的由呼叫端給位置
        restore.as_ref().and_then(|r| r.window.clone())
    } else if isolated {
        None
    } else {
        let _allow = zing_core::guard::allow_io("啟動時讀取工作階段（第一幀之前必須知道視窗位置）");
        settings::Session::load().window
    };
    // 效能與冒煙測試固定視窗位置與大小，結果才可重現
    let rect = if rect.is_some() {
        rect
    } else if isolated {
        Some((100, 100, 1280, 800))
    } else {
        saved.as_ref().filter(|w| w.w > 200 && w.h > 150).map(|w| (w.x, w.y, w.w, w.h))
    };
    let hwnd = window::create_window(rect)?;
    perf::mark("window");
    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;

    // 先建立 App 並開始背景列舉，再顯示視窗：資料可能在第一幀前就到了
    let info = hub::WinInfo { id, primary, isolated };
    let mut app = app::App::new(hwnd, dpi, perf, smoke.as_ref().map(|s| s.dir().to_string()), open, info, restore)?;
    if let Some(inherit) = inherit {
        app.inherit(inherit);
    }
    app::apply_window_theme(hwnd, &app.theme);
    window::refresh_edit_style(&app);
    window::APP.with(|a| *a.borrow_mut() = Some(app));
    perf::mark("app");

    let maximized = saved.is_some_and(|w| w.maximized);
    unsafe {
        // 冒煙測試不搶前景：使用者可以繼續操作其他視窗
        let show = if isolated && !is_perf {
            SW_SHOWNOACTIVATE
        } else if maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        };
        let _ = ShowWindow(hwnd, show);
        let _ = UpdateWindow(hwnd);
        perf::mark("update_window");
        if !is_perf {
            let _ = PostMessageW(Some(hwnd), window::WM_APP_DEFERRED_INIT, Default::default(), Default::default());
        }
        if let Some(s) = smoke {
            smoke::start(hwnd, s);
        }
        window::pump_until(|| false);
    }
    window::APP.with(|a| a.borrow_mut().take());
    Ok(())
}

/// zing 不支援的位置（控制台、資源回收筒等虛擬資料夾）交給 Windows 檔案總管。
/// 還沒有視窗與 Notifier，所以不經 services::launch；直接指定 explorer.exe，不會再轉回 zing
fn open_in_explorer(target: &str) {
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    if let Err(e) = std::process::Command::new(format!("{windir}\\explorer.exe")).arg(target).spawn() {
        fatal(&tr!("無法以檔案總管開啟 {target}：{e}", target, e));
    }
}

fn fatal(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    let t = zing_core::text::wide_z(text);
    unsafe {
        MessageBoxW(None, windows::core::PCWSTR(t.as_ptr()), windows::core::w!("Zing Explore"), MB_ICONERROR);
    }
}
