//! 磁碟機（「此電腦」）：容量、種類、磁碟區標籤與顯示的名稱。讀取容量與標籤會碰磁碟
//! （網路磁碟機連不上時等很久），在背景呼叫。

use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW, SetVolumeLabelW};
use windows::core::PCWSTR;

use crate::path;

/// 磁碟機的容量
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriveSpace {
    /// 目前使用者可用的位元組（有配額時是配額內的，與檔案總管相同）
    pub free: u64,
    pub total: u64,
}

impl DriveSpace {
    /// 已使用的比例（0–1）
    pub fn used(&self) -> f64 {
        if self.total == 0 { 0.0 } else { 1.0 - self.free.min(self.total) as f64 / self.total as f64 }
    }
}

/// 磁碟機的種類（`GetDriveTypeW`，不碰磁碟）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Ram,
    Other,
}

impl DriveKind {
    pub fn of(root: &str) -> Self {
        let w = path::to_wide_z(root);
        match unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } {
            2 => DriveKind::Removable,
            3 => DriveKind::Fixed,
            4 => DriveKind::Network,
            5 => DriveKind::Optical,
            6 => DriveKind::Ram,
            _ => DriveKind::Other,
        }
    }

    /// 能不能改磁碟區標籤（網路磁碟機的標籤屬於伺服器、光碟是唯讀的）
    pub fn label_editable(self) -> bool {
        matches!(self, DriveKind::Fixed | DriveKind::Removable | DriveKind::Ram)
    }

    /// 沒有標籤時顯示的名稱（與檔案總管相同）
    fn type_name(self) -> &'static str {
        match self {
            DriveKind::Fixed | DriveKind::Ram | DriveKind::Other => tr!("本機磁碟"),
            DriveKind::Removable => tr!("卸除式磁碟"),
            DriveKind::Network => tr!("網路磁碟機"),
            DriveKind::Optical => tr!("光碟機"),
        }
    }
}

/// 磁碟機的資訊；沒有媒體、連不上時 `space` 與 `label` 是 None
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    pub kind: DriveKind,
    pub label: Option<String>,
    pub space: Option<DriveSpace>,
}

impl DriveInfo {
    /// 在背景呼叫：網路磁碟機可能很慢
    pub fn query(root: &str) -> Self {
        crate::guard::io("讀取磁碟機資訊");
        Self { kind: DriveKind::of(root), label: volume_label(root), space: drive_space(root) }
    }

    /// 顯示的名稱：「標籤 (C:)」，沒有標籤時是種類（「本機磁碟 (C:)」）
    pub fn title(&self, root: &str) -> String {
        let letter = root.trim_end_matches('\\');
        match self.label.as_deref().filter(|l| !l.is_empty()) {
            Some(l) => format!("{l} ({letter})"),
            None => format!("{} ({letter})", self.kind.type_name()),
        }
    }
}

fn drive_space(root: &str) -> Option<DriveSpace> {
    let w = path::to_wide_z(root);
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some(DriveSpace { free, total })
}

fn volume_label(root: &str) -> Option<String> {
    let w = path::to_wide_z(root);
    let mut name = [0u16; 261];
    unsafe { GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut name), None, None, None, None) }.ok()?;
    let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..n]))
}

/// 改磁碟區標籤（空字串是移除標籤）。本機磁碟通常需要系統管理員權限（ERROR_ACCESS_DENIED）
pub fn set_label(root: &str, label: &str) -> windows::core::Result<()> {
    crate::guard::io("變更磁碟區標籤");
    let (r, l) = (path::to_wide_z(root), path::to_wide_z(label));
    unsafe { SetVolumeLabelW(PCWSTR(r.as_ptr()), PCWSTR(l.as_ptr())) }
}

/// 以系統管理員身分改標籤時傳給 zing 自己的參數：`--set-volume-label=C,<標籤的 UTF-8 十六進位>`
/// （標籤可能有空白、引號，編碼後不必處理命令列的跳脫）
pub const SET_LABEL_ARG: &str = "--set-volume-label=";

pub fn set_label_arg(root: &str, label: &str) -> String {
    let letter = root.chars().next().unwrap_or('C');
    let hex: String = label.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{SET_LABEL_ARG}{letter},{hex}")
}

/// `set_label_arg` 的反向：（根目錄, 標籤）
pub fn parse_set_label_arg(arg: &str) -> Option<(String, String)> {
    let (letter, hex) = arg.strip_prefix(SET_LABEL_ARG)?.split_once(',')?;
    let mut chars = letter.chars();
    let l = chars.next().filter(|c| c.is_ascii_alphabetic() && chars.next().is_none())?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
    Some((format!("{}:\\", l.to_ascii_uppercase()), String::from_utf8(bytes).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_drive_info() {
        let root = format!("{}\\", std::env::var("SystemDrive").unwrap());
        let info = DriveInfo::query(&root);
        assert_eq!(info.kind, DriveKind::Fixed);
        assert!(info.label.is_some());
        let s = info.space.unwrap();
        assert!(s.total > 0 && s.free <= s.total, "{s:?}");
        assert!((0.0..=1.0).contains(&s.used()));
        assert_eq!(DriveSpace { free: 25, total: 100 }.used(), 0.75);
        assert_eq!(DriveSpace { free: 0, total: 0 }.used(), 0.0);
    }

    #[test]
    fn title_uses_label_or_kind() {
        let info = |label: Option<&str>, kind| DriveInfo { kind, label: label.map(String::from), space: None };
        assert_eq!(info(Some("資料"), DriveKind::Fixed).title("D:\\"), "資料 (D:)");
        assert_eq!(info(Some(""), DriveKind::Fixed).title("C:\\"), "本機磁碟 (C:)");
        assert_eq!(info(None, DriveKind::Removable).title("E:\\"), "卸除式磁碟 (E:)");
        assert!(DriveKind::Removable.label_editable() && !DriveKind::Network.label_editable());
    }

    #[test]
    fn set_label_arg_round_trip() {
        for label in ["", "資料 \"備份\"", "a,b c"] {
            let arg = set_label_arg("d:\\", label);
            assert_eq!(parse_set_label_arg(&arg), Some(("D:\\".to_string(), label.to_string())));
        }
        assert_eq!(parse_set_label_arg("--set-volume-label=CD,00"), None);
        assert_eq!(parse_set_label_arg("--set-volume-label=C,0"), None);
        assert_eq!(parse_set_label_arg("--other"), None);
    }
}
