//! 背景圖片：主題的 `[image.window]`（整個視窗）與資料夾的 `.background.*`（開著那個資料夾的窗格，`Tab::background`）。
//!
//! - 跟縮圖一樣只留畫面上用到的：繪製時以 `get` 登記，`end_frame` 丟掉這一幀沒用到的
//!   （換主題、離開資料夾、關掉窗格就釋放，點陣圖由 `Gfx::drop_keyed` 釋放）。
//! - 在工作池以 Shell 解碼（`thumbs::shell_image`，與檔案總管的縮圖相同的格式），大小是視窗所在螢幕的長邊，
//!   完成後以 `Msg::BackdropLoaded` 送回、重畫；鍵含修改時間，圖片改了就是新的鍵（舊的自然不再使用而釋放）。
//! - 像素只留到點陣圖建好（`App::draw_backdrop`）：螢幕大小的圖片一張約 15 MB，一直留著會讓閒置記憶體超過門檻；
//!   裝置重設（點陣圖不見了）時重新解碼。
//! - 沒有任何圖片時，繪製流程與沒有這個功能時相同（`App::render`）。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::app::App;
use crate::icons::IconPixels;
use crate::services::Msg;
use crate::shell::FileOp;

/// 解碼的長邊上限（像素）
const MAX_PX: u32 = 3840;
/// 物件的圖片解碼的長邊（物件小，不必螢幕大小）
pub const SKIN_PX: u32 = 1024;

enum Slot {
    Loading,
    /// 解碼好、點陣圖還沒建立
    Ready(Arc<IconPixels>),
    /// 點陣圖已建立（`Gfx` 持有），像素已釋放：（寬, 高）
    Drawn(u32, u32),
    Failed,
}

/// 繪製用的圖片
pub struct Backdrop {
    pub key: String,
    pub w: u32,
    pub h: u32,
    /// 點陣圖還沒建立時的像素
    pub px: Option<Arc<IconPixels>>,
}

#[derive(Default)]
pub struct Backdrops {
    slots: RefCell<HashMap<String, Slot>>,
    /// 這一幀用到的鍵
    used: RefCell<HashSet<String>>,
    /// 這一幀新登記、要解碼的：（鍵, 路徑, 長邊的像素；0 是螢幕的長邊）
    pending: RefCell<Vec<(String, String, u32)>>,
}

/// 圖片的鍵（也是點陣圖快取的鍵）：路徑、修改時間、解碼的大小
pub fn key(path: &str, stamp: u64, px: u32) -> String {
    format!("backdrop|{stamp:x}|{px}|{path}")
}

impl Backdrops {
    /// 繪製時取得圖片（並登記這一幀用到它）；`px` 是解碼的長邊（0 是螢幕的長邊）。還沒解碼好或解碼失敗是 None
    pub fn get(&self, path: &str, stamp: u64, px: u32) -> Option<Backdrop> {
        let k = key(path, stamp, px);
        self.used.borrow_mut().insert(k.clone());
        let mut slots = self.slots.borrow_mut();
        match slots.get(&k) {
            Some(Slot::Ready(px)) => Some(Backdrop { w: px.w, h: px.h, px: Some(px.clone()), key: k }),
            Some(Slot::Drawn(w, h)) => Some(Backdrop { w: *w, h: *h, px: None, key: k }),
            Some(_) => None,
            None => {
                slots.insert(k.clone(), Slot::Loading);
                self.pending.borrow_mut().push((k, path.to_string(), px));
                None
            }
        }
    }

    /// 點陣圖已建立：釋放像素
    fn drawn(&self, key: &str) {
        if let Some(slot) = self.slots.borrow_mut().get_mut(key)
            && let Slot::Ready(px) = slot
        {
            *slot = Slot::Drawn(px.w, px.h);
        }
    }

    /// 點陣圖不見了（裝置重設）而像素已釋放：重新解碼
    fn reload(&self, key: &str, path: &str, px: u32) {
        if let Some(slot) = self.slots.borrow_mut().get_mut(key) {
            *slot = Slot::Loading;
            self.pending.borrow_mut().push((key.to_string(), path.to_string(), px));
        }
    }

    /// 繪製結束：丟掉這一幀沒用到的，回傳要釋放的點陣圖鍵
    pub fn end_frame(&self) -> Vec<String> {
        let used = std::mem::take(&mut *self.used.borrow_mut());
        let mut slots = self.slots.borrow_mut();
        let gone: Vec<String> = slots.keys().filter(|k| !used.contains(*k)).cloned().collect();
        for k in &gone {
            slots.remove(k);
        }
        gone
    }

    /// 這一幀新登記的（鍵, 路徑）
    pub fn take_pending(&self) -> Vec<(String, String, u32)> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    /// 解碼完成；已經不用了（鍵不在）就丟掉，回傳是否要重畫
    pub fn loaded(&mut self, key: String, pixels: Option<IconPixels>) -> bool {
        let slots = self.slots.get_mut();
        let Some(slot) = slots.get_mut(&key) else { return false };
        *slot = match pixels {
            Some(px) => Slot::Ready(Arc::new(px)),
            None => Slot::Failed,
        };
        true
    }

    /// 目前保留的圖片數（冒煙測試檢查釋放）
    #[cfg_attr(not(feature = "smoke"), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.slots.borrow().len()
    }

    /// 圖片已解碼好（不登記使用；冒煙測試）
    #[cfg_attr(not(feature = "smoke"), allow(dead_code))]
    pub fn ready(&self, path: &str, stamp: u64, px: u32) -> bool {
        matches!(self.slots.borrow().get(&key(path, stamp, px)), Some(Slot::Ready(_) | Slot::Drawn(..)))
    }
}

/// 能當背景的圖片（依副檔名，`theme::IMAGE_EXTS`）
pub fn is_image(path: &str) -> bool {
    let name = zing_core::path::file_name(path);
    name.rsplit_once('.').is_some_and(|(_, ext)| zing_core::theme::IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// 圖片設為資料夾背景時的檔名：`.background.<副檔名（小寫）>`
pub fn background_name(image: &str) -> String {
    let ext = zing_core::path::file_name(image).rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
    format!(".background.{ext}")
}

/// 設為隱藏（保留其他屬性；檔案作業的執行緒，`FileOp::SetBackground`）
pub fn hide(path: &str) {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW};
    let w = zing_core::text::wide_z(&zing_core::path::long_form(path));
    unsafe {
        let a = GetFileAttributesW(windows::core::PCWSTR(w.as_ptr()));
        if a != INVALID_FILE_ATTRIBUTES {
            let _ = SetFileAttributesW(windows::core::PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a | FILE_ATTRIBUTE_HIDDEN.0));
        }
    }
}

impl App {
    /// `folder.setbackground` 的對象：（目前的資料夾, 圖片）；`image` 沒有給就是焦點所在的項目。不能設定時是原因
    /// （命令列按鈕的「不能用」也用這裡）
    pub fn background_to_set(&self, image: Option<String>) -> Result<(String, String), &'static str> {
        let tab = self.tab();
        if tab.path.is_empty() {
            return Err(tr!("「此電腦」不能設定背景"));
        }
        if zing_core::archive::is_inside(&tab.path) {
            return Err(tr!("壓縮檔是唯讀的"));
        }
        let image = match image {
            Some(i) => i,
            None => tab.focused_entry().filter(|&e| !tab.listing.entries[e].is_dir()).map(|e| tab.full_path(e)).unwrap_or_default(),
        };
        if !is_image(&image) {
            return Err(tr!("請先選取一張圖片（jpg、png、webp、bmp、gif）"));
        }
        if tab.background.as_ref().is_some_and(|(bg, _)| bg.eq_ignore_ascii_case(&image)) {
            return Err(tr!("這張圖片已經是資料夾背景"));
        }
        Ok((tab.path.clone(), image))
    }

    /// `folder.clearbackground` 的對象：目前資料夾的背景圖片
    pub fn background_to_clear(&self) -> Result<String, &'static str> {
        self.tab().background.as_ref().map(|(p, _)| p.clone()).ok_or(tr!("這個資料夾沒有背景圖片"))
    }

    /// 把圖片設為目前資料夾的背景（舊的送進資源回收筒；可以復原）
    pub fn set_folder_background(&mut self, image: Option<String>) -> Result<(), String> {
        let (dir, image) = self.background_to_set(image)?;
        let removes = self.tab().background.iter().map(|(p, _)| p.clone()).collect();
        self.submit_op(FileOp::SetBackground { image, dir, removes });
        Ok(())
    }

    /// 移除目前資料夾的背景（送進資源回收筒）
    pub fn clear_folder_background(&mut self) -> Result<(), String> {
        let p = self.background_to_clear()?;
        self.submit_op(FileOp::Delete { paths: vec![p], permanent: false });
        Ok(())
    }

    /// 在 `r` 畫背景圖片（蓋滿、置中裁切），回傳是否有畫：還沒解碼好、解碼失敗、裝置還沒就緒都是 false
    pub fn draw_backdrop(&self, path: &str, stamp: u64, r: crate::gfx::Rect) -> bool {
        self.draw_image(path, stamp, 0, r, 0.0, 1.0)
    }

    /// 物件的圖片（主題的 `[image.<物件>]`）畫在 `r`（圓角 `radius`），不透明度是強度；沒有設定就不畫。
    /// 畫在物件的底色之後、文字之前
    pub fn paint_skin(&self, skin: zing_core::theme::Skin, r: crate::gfx::Rect, radius: f32) {
        let img = self.theme.image.skin(skin);
        if img.is_set() {
            let path = crate::settings::themes_dir().join(&img.file);
            self.draw_image(&path.to_string_lossy(), 0, SKIN_PX, r, radius, img.strength / 100.0);
        }
    }

    /// 對話框與右側面板的底：底色（`radius` 是 0 時不畫圓角）加上主題的 `[image.dialog]`
    pub fn paint_panel_bg(&self, r: crate::gfx::Rect, radius: f32) {
        let surface = self.theme.color.surface;
        if radius > 0.0 {
            self.gfx.fill_round(r, radius, surface);
        } else {
            self.gfx.fill(r, surface);
        }
        self.paint_skin(zing_core::theme::Skin::Dialog, r, radius);
    }

    /// 任意路徑的圖片畫在 `r`（命令列按鈕個別的背景圖片）；強度同主題的命令列按鈕
    pub fn paint_image_skin(&self, path: &str, skin: zing_core::theme::Skin, r: crate::gfx::Rect, radius: f32) {
        self.draw_image(path, 0, SKIN_PX, r, radius, self.theme.image.skin(skin).strength / 100.0);
    }

    fn draw_image(&self, path: &str, stamp: u64, px: u32, r: crate::gfx::Rect, radius: f32, opacity: f32) -> bool {
        let Some(img) = self.backdrops.get(path, stamp, px) else { return false };
        let drawn = self.gfx.cover_image(&img.key, img.px.as_deref(), (img.w, img.h), r, radius, opacity);
        match (drawn, &img.px) {
            (true, Some(_)) => self.backdrops.drawn(&img.key),
            (false, None) => self.backdrops.reload(&img.key, path, px),
            _ => {}
        }
        drawn
    }

    /// 主題的背景圖片的路徑（沒有設定是 None）
    pub fn theme_backdrop_path(&self) -> Option<String> {
        let img = &self.theme.image.window;
        img.is_set().then(|| crate::settings::themes_dir().join(&img.file).to_string_lossy().into_owned())
    }

    /// 繪製時：接下來的區域底下有背景圖片（`on`），底色、次要區域、滑過的顏色改成半透明（不透明度 1 − 強度）；
    /// `opaque` 是主題原本的顏色（關掉時還原）
    pub fn set_glass(&mut self, on: bool, opaque: &zing_core::theme::Colors) {
        if self.glass == on {
            return;
        }
        self.glass = on;
        let veil = if on { self.theme.image.window.veil() } else { 1.0 };
        let thin = |c: zing_core::theme::Color| c.with_alpha((c.a as f32 * veil).round() as u8);
        let col = &mut self.theme.color;
        col.background = thin(opaque.background);
        col.surface = thin(opaque.surface);
        col.hover = thin(opaque.hover);
    }

    /// 繪製後：這一幀新登記的圖片送到工作池解碼
    pub fn load_backdrops(&mut self) {
        let pending = self.backdrops.take_pending();
        if pending.is_empty() {
            return;
        }
        let screen = self.monitor_long_side().min(MAX_PX);
        for (key, path, px) in pending {
            let px = if px == 0 { screen } else { px };
            let n = self.notifier.clone();
            self.pool.spawn(move || {
                zing_core::guard::io("解碼背景圖片");
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
                }
                let pixels = crate::thumbs::shell_image(&path, px);
                n.send(Msg::BackdropLoaded { key, pixels });
            });
        }
    }

    pub fn on_backdrop_loaded(&mut self, key: String, pixels: Option<IconPixels>) {
        if self.backdrops.loaded(key, pixels) {
            self.invalidate();
        }
    }

    /// 視窗所在螢幕的長邊（像素）
    fn monitor_long_side(&self) -> u32 {
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return 1920;
            }
        }
        let r = mi.rcMonitor;
        (r.right - r.left).max(r.bottom - r.top).max(1) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_file_names() {
        assert!(is_image(r"D:\相片\山.JPG") && is_image("a.webp"));
        assert!(!is_image("a.txt") && !is_image("jpg") && !is_image(r"D:\x.jpg\a"));
        assert_eq!(background_name(r"D:\相片\山.JPG"), ".background.jpg");
    }

    #[test]
    fn keeps_only_what_the_frame_used() {
        let mut b = Backdrops::default();
        assert!(b.get(r"C:\a.jpg", 1, 0).is_none(), "第一次登記、還沒解碼");
        assert_eq!(b.take_pending(), [(key(r"C:\a.jpg", 1, 0), r"C:\a.jpg".to_string(), 0)]);
        assert!(b.end_frame().is_empty());
        assert!(b.loaded(key(r"C:\a.jpg", 1, 0), Some(IconPixels { w: 1, h: 1, bgra: vec![0; 4] })));
        assert!(b.get(r"C:\a.jpg", 1, 0).and_then(|i| i.px).is_some());
        assert!(b.take_pending().is_empty(), "已有的不再解碼");
        b.drawn(&key(r"C:\a.jpg", 1, 0));
        let img = b.get(r"C:\a.jpg", 1, 0).unwrap();
        assert!(img.px.is_none() && (img.w, img.h) == (1, 1), "點陣圖建好後釋放像素");
        b.reload(&key(r"C:\a.jpg", 1, 0), r"C:\a.jpg", 0);
        assert_eq!(b.take_pending().len(), 1, "裝置重設後重新解碼");
        b.end_frame();
        // 下一幀沒用到就釋放；之後才送回的結果丟掉
        assert_eq!(b.end_frame(), [key(r"C:\a.jpg", 1, 0)]);
        assert_eq!(b.len(), 0);
        assert!(!b.loaded(key(r"C:\a.jpg", 1, 0), None));
    }
}
