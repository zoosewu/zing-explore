//! 分頁群組的排列規則（zing-app 的 tabmeta.rs 執行）。
//!
//! 每個分頁記著所屬群組的編號（`groups[t]`，沒有群組是 None），同一個群組的分頁一定相鄰；
//! 群組前面有一個標籤（名稱、顏色），收合時群組的分頁不顯示（使用中的分頁例外）。
//! 釘選的分頁一定在最左邊（`pinned_first`），不屬於任何群組。

use serde::{Deserialize, Serialize};

use crate::theme::Color;

/// 一個群組（窗格中的分頁群組）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub id: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
}

/// 分頁插到 `t`（`groups` 已含它）之後該屬於哪個群組：
/// - 左右鄰居是同一個群組（插在群組中間）：加入那個群組；
/// - 原本的群組還有一側相鄰：留著；
/// - 群組只有它一個：留著（整個群組跟著移動）；
/// - 其他：離開群組（拖出群組）。
pub fn settle(groups: &[Option<u32>], t: usize) -> Option<u32> {
    let left = t.checked_sub(1).and_then(|i| groups.get(i)).copied().flatten();
    let right = groups.get(t + 1).copied().flatten();
    if let (Some(l), Some(r)) = (left, right)
        && l == r
    {
        return Some(l);
    }
    let own = groups.get(t).copied().flatten()?;
    let alone = !groups.iter().enumerate().any(|(i, g)| i != t && *g == Some(own));
    (left == Some(own) || right == Some(own) || alone).then_some(own)
}

/// 釘選的分頁移到最左邊、其餘依原本的順序：新的順序（原本的索引）；已經是這樣時是 None
pub fn pinned_first(pinned: &[bool]) -> Option<Vec<usize>> {
    let order: Vec<usize> = (0..pinned.len()).filter(|&i| pinned[i]).chain((0..pinned.len()).filter(|&i| !pinned[i])).collect();
    (!order.iter().enumerate().all(|(k, &i)| k == i)).then_some(order)
}

/// 群組的分頁範圍（相鄰；沒有分頁是 None）
pub fn span(groups: &[Option<u32>], id: u32) -> Option<std::ops::Range<usize>> {
    let first = groups.iter().position(|g| *g == Some(id))?;
    let last = groups.iter().rposition(|g| *g == Some(id))?;
    Some(first..last + 1)
}

/// 要整組插入的位置不能把別的群組切開：落在別的群組中間時移到那個群組的後面
pub fn block_insert_at(groups: &[Option<u32>], to: usize) -> usize {
    let to = to.min(groups.len());
    match (to.checked_sub(1).and_then(|i| groups[i]), groups.get(to).copied().flatten()) {
        (Some(l), Some(r)) if l == r => span(groups, l).map_or(to, |s| s.end),
        _ => to,
    }
}

/// 哪些分頁看不到：收合的群組裡、不是使用中的分頁
pub fn hidden(groups: &[Option<u32>], list: &[Group], active: usize) -> Vec<bool> {
    groups
        .iter()
        .enumerate()
        .map(|(t, g)| t != active && g.is_some_and(|id| list.iter().any(|x| x.id == id && x.collapsed)))
        .collect()
}

/// 收合群組時要切換到的分頁：群組外、離 `active` 最近的（右邊優先）；群組外沒有分頁是 None
pub fn nearest_outside(groups: &[Option<u32>], id: u32, active: usize) -> Option<usize> {
    let s = span(groups, id)?;
    if !s.contains(&active) {
        return Some(active);
    }
    (s.end < groups.len()).then_some(s.end).or_else(|| s.start.checked_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_tabs_move_to_the_left_keeping_order() {
        assert_eq!(pinned_first(&[true, true, false]), None);
        assert_eq!(pinned_first(&[false, false]), None);
        assert_eq!(pinned_first(&[false, true, false, true]), Some(vec![1, 3, 0, 2]));
    }

    const A: Option<u32> = Some(1);
    const B: Option<u32> = Some(2);

    #[test]
    fn settle_rules() {
        // 插進群組中間就加入
        assert_eq!(settle(&[A, None, A], 1), A);
        assert_eq!(settle(&[A, B, A], 1), A, "別的群組的分頁插進來也加入");
        // 留在自己群組的一端
        assert_eq!(settle(&[A, A, None], 1), A);
        assert_eq!(settle(&[None, A, A], 1), A);
        // 拖出群組
        assert_eq!(settle(&[A, A, None, A], 3), None, "拖離群組");
        assert_eq!(settle(&[None, A, None], 1), A, "群組只有它：整個群組跟著走");
        assert_eq!(settle(&[A, None, B], 1), None, "兩個群組之間不加入");
        assert_eq!(settle(&[None], 0), None);
    }

    #[test]
    fn spans_and_blocks() {
        let g = [None, A, A, B, B, None];
        assert_eq!(span(&g, 1), Some(1..3));
        assert_eq!(span(&g, 9), None);
        assert_eq!(block_insert_at(&g, 4), 5, "落在 B 中間：移到 B 後面");
        assert_eq!(block_insert_at(&g, 3), 3, "群組之間可以");
        assert_eq!(block_insert_at(&g, 99), 6);
    }

    #[test]
    fn collapse() {
        let g = [None, A, A, None];
        let list = [Group { id: 1, collapsed: true, ..Default::default() }];
        assert_eq!(hidden(&g, &list, 0), [false, true, true, false]);
        assert_eq!(hidden(&g, &list, 2), [false, true, false, false], "使用中的分頁看得到");
        assert_eq!(nearest_outside(&g, 1, 1), Some(3));
        assert_eq!(nearest_outside(&[None, A], 1, 1), Some(0));
        assert_eq!(nearest_outside(&[A, A], 1, 0), None, "群組外沒有分頁");
        assert_eq!(nearest_outside(&g, 1, 0), Some(0), "使用中的分頁不在群組裡");
    }

    #[test]
    fn serde_skips_defaults() {
        let g = Group { id: 3, ..Default::default() };
        let text = toml::to_string(&g).unwrap();
        assert_eq!(text.trim(), "id = 3");
        let back: Group = toml::from_str("id = 3\nname = \"專案\"\ncollapsed = true\n").unwrap();
        assert_eq!((back.name.as_str(), back.collapsed), ("專案", true));
    }
}
