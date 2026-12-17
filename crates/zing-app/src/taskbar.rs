//! 工作列按鈕：檔案作業的進度（ITaskbarList3：進行中、暫停是黃色、有失敗是紅色），
//! 長時間的作業完成時 zing 不在前景就閃爍按鈕。
//!
//! ITaskbarList3 的呼叫要等 Explorer 回應（Explorer 忙碌時會卡住），所以在專用的執行緒執行（整個程序一條）；
//! UI 只在進度改變時送出最新的狀態，執行緒一次只套用每個視窗最新的一筆。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_ERROR, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TBPFLAG, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetForegroundWindow};

use crate::app::App;
use crate::jobs::JobStatus;

/// 作業執行超過這麼久（不含暫停），完成時才閃爍
const LONG: Duration = Duration::from_secs(5);

/// 工作列按鈕上的進度；數值是千分比
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bar {
    #[default]
    None,
    Normal(u32),
    Paused(u32),
    Error(u32),
}

/// 進行中的作業（進度 0–1, 是否暫停）與是否有失敗的作業 → 工作列的進度。
/// 沒有進行中的作業時不顯示（失敗的作業留在面板裡，不必一直紅著）
fn bar_of(active: &[(f32, bool)], failed: bool) -> Bar {
    if active.is_empty() {
        return Bar::None;
    }
    let value = (active.iter().map(|(f, _)| f.clamp(0.0, 1.0)).sum::<f32>() / active.len() as f32 * 1000.0).round() as u32;
    if failed {
        Bar::Error(value)
    } else if active.iter().all(|(_, paused)| *paused) {
        Bar::Paused(value)
    } else {
        Bar::Normal(value)
    }
}

fn sender() -> &'static Sender<(isize, Bar)> {
    static TX: OnceLock<Sender<(isize, Bar)>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = channel::<(isize, Bar)>();
        let _ = std::thread::Builder::new().name("zing-taskbar".into()).spawn(move || {
            let list: Option<ITaskbarList3> = unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok().filter(|l: &ITaskbarList3| l.HrInit().is_ok())
            };
            while let Ok(first) = rx.recv() {
                // 排在後面的較新：每個視窗只套用最新的一筆
                let mut latest: HashMap<isize, Bar> = HashMap::from([first]);
                latest.extend(rx.try_iter());
                let Some(list) = &list else { continue };
                for (hwnd, bar) in latest {
                    apply(list, HWND(hwnd as _), bar);
                }
            }
        });
        tx
    })
}

fn apply(list: &ITaskbarList3, hwnd: HWND, bar: Bar) {
    let (state, value): (TBPFLAG, Option<u32>) = match bar {
        Bar::None => (TBPF_NOPROGRESS, None),
        Bar::Normal(v) => (TBPF_NORMAL, Some(v)),
        Bar::Paused(v) => (TBPF_PAUSED, Some(v)),
        Bar::Error(v) => (TBPF_ERROR, Some(v)),
    };
    unsafe {
        // 先設數值再設狀態：從「沒有進度」切換時不會先閃一下舊的數值
        if let Some(v) = value {
            let _ = list.SetProgressValue(hwnd, v as u64, 1000);
        }
        let _ = list.SetProgressState(hwnd, state);
    }
}

/// 冒煙測試：要求閃爍的次數（不論 zing 是否在前景）、把「長時間」縮短（毫秒，0 是預設）
#[cfg(feature = "smoke")]
pub static TEST_FLASHES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "smoke")]
pub static TEST_LONG_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn long() -> Duration {
    #[cfg(feature = "smoke")]
    {
        let ms = TEST_LONG_MS.load(std::sync::atomic::Ordering::Relaxed);
        if ms > 0 {
            return Duration::from_millis(ms);
        }
    }
    LONG
}

impl App {
    /// 作業的狀態改變了：工作列的進度跟著改（沒變就不送）
    pub fn sync_taskbar(&mut self) {
        let active: Vec<(f32, bool)> = self.jobs.list.iter().filter(|j| !j.is_finished()).map(|j| (j.fraction, j.paused())).collect();
        let failed = self.jobs.list.iter().any(|j| matches!(j.status, JobStatus::Failed(_)));
        let bar = bar_of(&active, failed);
        if bar != self.jobs.taskbar {
            self.jobs.taskbar = bar;
            let _ = sender().send((self.hwnd.0 as isize, bar));
        }
    }

    /// 這個視窗送出的作業完成了：執行得夠久、zing 不在前景就閃爍工作列按鈕，直到切回來
    pub fn notify_job_done(&mut self, job: Option<crate::jobs::JobId>) {
        let Some(j) = job.and_then(|id| self.jobs.list.iter().find(|j| j.id == id)) else { return };
        if matches!(j.status, JobStatus::Cancelled) || j.elapsed() < long() {
            return;
        }
        #[cfg(feature = "smoke")]
        TEST_FLASHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if unsafe { GetForegroundWindow() } == self.hwnd {
            return;
        }
        let info = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: self.hwnd,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_follows_active_jobs() {
        assert_eq!(bar_of(&[], false), Bar::None);
        assert_eq!(bar_of(&[], true), Bar::None);
        assert_eq!(bar_of(&[(0.2, false), (0.6, true)], false), Bar::Normal(400));
        assert_eq!(bar_of(&[(0.5, true)], false), Bar::Paused(500));
        assert_eq!(bar_of(&[(0.5, true)], true), Bar::Error(500));
        assert_eq!(bar_of(&[(1.5, false)], false), Bar::Normal(1000));
    }
}
