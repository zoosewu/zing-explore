//! 對選取的檔案做的小工具：複製 SHA-256（`file.sha256`）、解除封鎖（`file.unblock`）。
//! 讀寫磁碟都在背景執行緒，結果顯示在狀態列；雜湊值經 ShellHost 放上剪貼簿（`Msg::CopyText`）。

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use zing_core::{guard, path};

use crate::app::{App, Focus};
use crate::services::Msg;

impl App {
    /// 選取的檔案（不含資料夾）；樹狀列只有資料夾
    fn selected_files(&self) -> Result<Vec<String>, String> {
        if self.focus == Focus::Tree {
            return Err(tr!("只能對檔案這樣做").into());
        }
        let tab = self.tab();
        let files: Vec<String> =
            tab.targets().into_iter().filter(|&e| !tab.listing.entries[e].is_dir()).map(|e| tab.full_path(e)).collect();
        if files.is_empty() {
            return Err(tr!("請先選取檔案").into());
        }
        Ok(files)
    }

    /// `file.sha256`：在背景計算，完成後放上剪貼簿；再執行一次就取消上一次
    pub fn copy_sha256(&mut self) -> Result<(), String> {
        if zing_core::archive::is_inside(&self.tab().path) {
            return Err(tr!("壓縮檔裡的檔案要先解壓縮").into());
        }
        let files = self.selected_files()?;
        if let Some(old) = self.hash_cancel.replace(Arc::new(AtomicBool::new(false))) {
            old.store(true, Ordering::Relaxed);
        }
        let cancel = self.hash_cancel.clone().unwrap_or_default();
        self.set_status(tr!("正在計算 SHA-256…"), false);
        let n = self.notifier.clone();
        // 大檔案要讀很久，不佔用工作池
        std::thread::spawn(move || {
            guard::io("計算 SHA-256");
            let mut lines = Vec::new();
            for f in &files {
                match sha256_file(f, &cancel) {
                    Ok(Some(h)) => lines.push((h, path::file_name(f).to_string())),
                    Ok(None) => return,
                    Err(e) => {
                        return n.status(tr!("無法讀取「{name}」：{e}", name = path::file_name(f), e), true);
                    }
                }
            }
            let (text, status) = match lines.as_slice() {
                [(h, name)] => (h.clone(), tr!("已複製「{name}」的 SHA-256：{h}", name, h).to_string()),
                _ => (
                    lines.iter().map(|(h, name)| format!("{h} *{name}")).collect::<Vec<_>>().join("\r\n"),
                    tr!("已複製 {n} 個檔案的 SHA-256", n = lines.len()).to_string(),
                ),
            };
            n.send(Msg::CopyText { text, status });
        });
        Ok(())
    }

    /// `file.unblock`：移除選取檔案的「從網路下載」標記（`Zone.Identifier` 資料流）
    pub fn unblock_files(&mut self) -> Result<(), String> {
        let files = self.selected_files()?;
        let n = self.notifier.clone();
        self.pool.spawn(move || {
            guard::io("解除封鎖");
            let mut done = 0;
            for f in &files {
                match unblock(f) {
                    Ok(true) => done += 1,
                    Ok(false) => {}
                    Err(e) => return n.status(tr!("無法解除封鎖「{name}」：{e}", name = path::file_name(f), e), true),
                }
            }
            if done == 0 {
                n.status(tr!("選取的檔案沒有被封鎖"), false);
            } else {
                n.status(tr!("已解除封鎖 {n} 個檔案", n = done), false);
            }
        });
        Ok(())
    }
}

/// 檔案的 SHA-256（小寫十六進位）；取消時回傳 None
fn sha256_file(file: &str, cancel: &AtomicBool) -> std::io::Result<Option<String>> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(file)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
    }
    Ok(Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

/// 刪除 `Zone.Identifier` 資料流；回傳原本是否有（不是 NTFS 的磁碟沒有資料流，當成沒有）
fn unblock(file: &str) -> std::io::Result<bool> {
    match std::fs::remove_file(format!("{file}:Zone.Identifier")) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(123) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_unblock_on_real_files() {
        let dir = zing_core::testdir::dir().join(format!("zing-filetools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("下載.txt");
        std::fs::write(&f, b"abc").unwrap();
        let f = f.to_string_lossy().to_string();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            sha256_file(&f, &cancel).unwrap().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(sha256_file(&f, &cancel).unwrap(), None);
        // 從網路下載的標記
        std::fs::write(format!("{f}:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        assert!(unblock(&f).unwrap());
        assert!(!unblock(&f).unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"abc");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
