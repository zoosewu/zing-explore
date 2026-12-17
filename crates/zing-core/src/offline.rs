//! 網路資料夾的離線快取：上次列舉成功的內容，連不上時顯示（zing-app 的 offline.rs 讀寫）。
//!
//! 檔案格式（小端序）：`ZOFL1`、路徑（u32 長度＋UTF-8）、看到的時間（FILETIME）、項目數（u32）、
//! 每個項目（檔名起點 u32、檔名長度 u32、副檔名起點 u32、屬性 u32、大小 u64、修改時間 u64）、檔名的字串池（u32 長度＋UTF-16）。
//! 檔名是小寫路徑的雜湊（`file_name`），內容記著完整路徑，雜湊碰撞時讀到的路徑不符就當成沒有。

use crate::listing::{Entry, Listing};

const MAGIC: &[u8] = b"ZOFL1";

/// 快取最多記幾個資料夾
pub const MAX_FOLDERS: usize = 200;

/// 快取檔的名稱（不分大小寫的路徑的 FNV-1a 雜湊）
pub fn file_name(path: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in path.to_lowercase().trim_end_matches('\\').bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}.bin")
}

pub fn encode(path: &str, seen: u64, listing: &Listing) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + listing.entries.len() * 32 + listing.names.len() * 2);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(path.len() as u32).to_le_bytes());
    out.extend_from_slice(path.as_bytes());
    out.extend_from_slice(&seen.to_le_bytes());
    out.extend_from_slice(&(listing.entries.len() as u32).to_le_bytes());
    for e in &listing.entries {
        out.extend_from_slice(&e.name_off.to_le_bytes());
        out.extend_from_slice(&e.name_len.to_le_bytes());
        out.extend_from_slice(&e.ext_off.to_le_bytes());
        out.extend_from_slice(&e.attrs.to_le_bytes());
        out.extend_from_slice(&e.size.to_le_bytes());
        out.extend_from_slice(&e.modified.to_le_bytes());
    }
    out.extend_from_slice(&(listing.names.len() as u32).to_le_bytes());
    for u in &listing.names {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// 讀回 (路徑, 看到的時間, 內容)；格式不符、資料不完整時是 None
pub fn decode(bytes: &[u8]) -> Option<(String, u64, Listing)> {
    let mut r = Reader { b: bytes.strip_prefix(MAGIC)? };
    let len = r.u32()? as usize;
    let path = String::from_utf8(r.take(len)?.to_vec()).ok()?;
    let seen = r.u64()?;
    let count = r.u32()? as usize;
    let mut entries = Vec::with_capacity(count.min(1 << 20));
    for _ in 0..count {
        let (name_off, name_len, ext_off, attrs, size, modified) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u64()?, r.u64()?);
        entries.push(Entry { name_off, name_len, ext_off, attrs, size, modified });
    }
    let n = r.u32()? as usize;
    let raw = r.take(n.checked_mul(2)?)?;
    let names: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
    let fits = |e: &Entry| (e.name_off as usize).checked_add(e.name_len as usize).is_some_and(|end| end <= names.len()) && e.ext_off <= e.name_len;
    if !entries.iter().all(fits) || !r.b.is_empty() {
        return None;
    }
    Some((path, seen, Listing { entries, names }))
}

struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.b.split_at_checked(n)?;
        self.b = rest;
        Some(head)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

/// 超過 `max` 個時要刪掉的：最久沒更新的（`files` 是（名稱, 修改時間））
pub fn evict(mut files: Vec<(String, u64)>, max: usize) -> Vec<String> {
    if files.len() <= max {
        return Vec::new();
    }
    files.sort_by_key(|(_, t)| *t);
    let extra = files.len() - max;
    files.into_iter().take(extra).map(|(n, _)| n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut l = Listing::default();
        l.push_str("報告.docx", 0x20, 1234, 99);
        l.push_str("子資料夾", 0x10, 0, 7);
        let bytes = encode(r"\\nas\share\文件", 42, &l);
        let (path, seen, back) = decode(&bytes).unwrap();
        assert_eq!((path.as_str(), seen, back.len()), (r"\\nas\share\文件", 42, 2));
        assert_eq!(back.name_string(0), "報告.docx");
        assert_eq!(back.name_string(1), "子資料夾");
        assert_eq!((back.entries[0].size, back.entries[1].is_dir()), (1234, true));
        assert!(decode(&bytes[..bytes.len() - 1]).is_none());
        assert!(decode(b"nope").is_none());
    }

    #[test]
    fn file_name_ignores_case_and_trailing_slash() {
        assert_eq!(file_name(r"\\NAS\Share\"), file_name(r"\\nas\share"));
        assert_ne!(file_name(r"\\nas\a"), file_name(r"\\nas\b"));
    }

    #[test]
    fn evicts_oldest() {
        let files = vec![("a".to_string(), 3), ("b".to_string(), 1), ("c".to_string(), 2)];
        assert_eq!(evict(files.clone(), 3), Vec::<String>::new());
        assert_eq!(evict(files, 1), vec!["b".to_string(), "c".to_string()]);
    }
}
