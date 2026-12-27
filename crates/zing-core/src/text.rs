//! UTF-16 文字工具：不分大小寫比較、自然排序、篩選比對。
//! 全部直接在 UTF-16 切片上運作，避免排序/篩選時轉換字串。

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::listing::Listing;

/// 單一 UTF-16 單位的小寫折疊。ASCII 走快速路徑；代理字元原樣回傳。
#[inline]
pub fn fold(c: u16) -> u32 {
    if c < 0x80 {
        let b = c as u8;
        return b.to_ascii_lowercase() as u32;
    }
    // 中日韓文字等沒有大小寫的區段直接回傳（排除其中少數有大小寫的區段）
    if c >= 0x2E80 && !matches!(c, 0xA640..=0xA7FF | 0xAB70..=0xABBF | 0xFF21..=0xFF3A) {
        return c as u32;
    }
    match char::from_u32(c as u32) {
        Some(ch) => {
            let mut lower = ch.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(l), None) => l as u32,
                _ => c as u32,
            }
        }
        None => c as u32,
    }
}

#[inline]
fn is_digit(c: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&c)
}

pub fn eq_ignore_case(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x == y || fold(x) == fold(y))
}

/// 一組名稱，不分大小寫查詢（規則與 `eq_ignore_case` 相同）；掃過整個清單時用
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameSet(HashSet<Vec<u16>>);

fn folded(name: impl IntoIterator<Item = u16>) -> impl Iterator<Item = u16> {
    name.into_iter().map(|c| fold(c) as u16)
}

impl NameSet {
    pub fn new(names: &[String]) -> Self {
        Self(names.iter().map(|n| folded(n.encode_utf16()).collect()).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 回傳 false 表示已經有了
    pub fn insert(&mut self, name: &str) -> bool {
        self.0.insert(folded(name.encode_utf16()).collect())
    }

    pub fn contains_str(&self, name: &str) -> bool {
        self.0.contains(&folded(name.encode_utf16()).collect::<Vec<u16>>())
    }

    /// `view` 中名稱在這一組裡的（依順序）
    pub fn find_in(&self, l: &Listing, view: &[u32]) -> Vec<usize> {
        if self.0.is_empty() {
            return Vec::new();
        }
        // 重複使用同一個緩衝區，不為每個名稱配置記憶體
        let mut buf = Vec::new();
        let mut has = |i: u32| {
            buf.clear();
            buf.extend(folded(l.name(i as usize).iter().copied()));
            self.0.contains(&buf)
        };
        (0..view.len()).filter(|&k| has(view[k])).collect()
    }

    /// 把 `view` 中名稱在這一組裡的移到最前面，其餘順序不變；回傳移了幾個
    pub fn bring_to_front(&self, l: &Listing, view: &mut Vec<u32>) -> usize {
        let at = self.find_in(l, view);
        let front: Vec<u32> = at.iter().map(|&k| view[k]).collect();
        let mut next = at.iter().peekable();
        let mut k = 0;
        view.retain(|_| {
            let hit = next.next_if(|&&n| n == k).is_some();
            k += 1;
            !hit
        });
        view.splice(0..0, front);
        at.len()
    }
}

/// 自然排序（類檔案總管）：數字段以數值比較，其餘不分大小寫。
pub fn natural_cmp(a: &[u16], b: &[u16]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (ca, cb) = (a[i], b[j]);
        if is_digit(ca) && is_digit(cb) {
            let si = i;
            let sj = j;
            while i < a.len() && is_digit(a[i]) {
                i += 1;
            }
            while j < b.len() && is_digit(b[j]) {
                j += 1;
            }
            // 去掉前導零後，位數多者較大，位數相同則逐位比較
            let ra = trim_zeros(&a[si..i]);
            let rb = trim_zeros(&b[sj..j]);
            let ord = ra.len().cmp(&rb.len()).then_with(|| ra.cmp(rb));
            if ord != Ordering::Equal {
                return ord;
            }
            continue;
        }
        if ca != cb {
            let ord = fold(ca).cmp(&fold(cb));
            if ord != Ordering::Equal {
                return ord;
            }
        }
        i += 1;
        j += 1;
    }
    (a.len() - i).cmp(&(b.len() - j)).then_with(|| a.cmp(b))
}

fn trim_zeros(s: &[u16]) -> &[u16] {
    let n = s.iter().take_while(|&&c| c == b'0' as u16).count();
    &s[n.min(s.len().saturating_sub(1))..]
}

/// 已折疊的篩選樣式。含 `*` 或 `?` 時以萬用字元比對整個檔名，否則為子字串比對。
#[derive(Clone, Debug, Default)]
pub struct Pattern {
    folded: Vec<u32>,
    glob: bool,
}

impl Pattern {
    pub fn new(pattern: &str) -> Self {
        let folded: Vec<u32> = pattern.encode_utf16().map(fold).collect();
        let glob = folded.iter().any(|&c| c == '*' as u32 || c == '?' as u32);
        Self { folded, glob }
    }

    pub fn is_empty(&self) -> bool {
        self.folded.is_empty()
    }

    pub fn matches(&self, name: &[u16]) -> bool {
        if self.folded.is_empty() {
            return true;
        }
        if self.glob {
            glob_match(&self.folded, name)
        } else {
            contains_folded(name, &self.folded)
        }
    }
}

fn contains_folded(hay: &[u16], needle: &[u32]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    let first = needle[0];
    'outer: for start in 0..=hay.len() - needle.len() {
        if fold(hay[start]) != first {
            continue;
        }
        for (k, &n) in needle.iter().enumerate().skip(1) {
            if fold(hay[start + k]) != n {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

/// 迭代式萬用字元比對（`*` 任意長度、`?` 單一字元），O(n·m) 最壞情況、無遞迴。
fn glob_match(pat: &[u32], name: &[u16]) -> bool {
    let (mut p, mut n) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while n < name.len() {
        if p < pat.len() && (pat[p] == '?' as u32 || pat[p] == fold(name[n])) {
            p += 1;
            n += 1;
        } else if p < pat.len() && pat[p] == '*' as u32 {
            star = p;
            mark = n;
            p += 1;
        } else if star != usize::MAX {
            p = star + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' as u32 {
        p += 1;
    }
    p == pat.len()
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nc(a: &str, b: &str) -> Ordering {
        natural_cmp(&wide(a), &wide(b))
    }

    #[test]
    fn name_set_brings_matches_to_front_in_order() {
        let mut l = Listing::default();
        for n in ["a", "B", "c", "报告", "É"] {
            l.push_str(n, 0, 0, 0);
        }
        let set = NameSet::new(&["é".into(), "b".into(), "不存在".into()]);
        let mut view = vec![4, 3, 2, 1, 0];
        assert_eq!(set.bring_to_front(&l, &mut view), 2);
        assert_eq!(view, [4, 1, 3, 2, 0], "彼此與其餘的順序都不變");
        assert_eq!(NameSet::default().bring_to_front(&l, &mut view), 0);
        assert_eq!(view, [4, 1, 3, 2, 0]);
        assert!(set.contains_str("B") && !set.contains_str("bb"));
    }

    #[test]
    fn natural_order() {
        assert_eq!(nc("file2", "file10"), Ordering::Less);
        assert_eq!(nc("File2", "file2"), Ordering::Less); // 大小寫僅作為最終決勝
        assert_eq!(nc("a", "B"), Ordering::Less);
        assert_ne!(nc("img007", "img7"), Ordering::Equal); // 數值相同時仍有確定順序
        assert_eq!(nc("x", "x1"), Ordering::Less);
        assert_eq!(nc("報告2", "報告10"), Ordering::Less);
    }

    #[test]
    fn patterns() {
        let p = Pattern::new("RS");
        assert!(p.matches(&wide("main.rs")));
        assert!(!p.matches(&wide("main.c")));
        let g = Pattern::new("*.rs");
        assert!(g.matches(&wide("Main.RS")));
        assert!(!g.matches(&wide("main.rsx")));
        assert!(Pattern::new("a?c").matches(&wide("abc")));
        assert!(Pattern::new("文件").matches(&wide("我的文件.docx")));
    }
}
