# 待辦

完成一項就從這裡移除；效能缺口記在 [CLAUDE.md](CLAUDE.md)「已知的效能缺口」。

## 不重要（暫時不做）

### v2

- 壓縮檔：寫入（加入、刪除、改名裡面的項目）（目前唯讀，見 docs/decisions.md 2026-11-15）
- FTP / SFTP
- 內建終端機：分頁與分割、在終端機中搜尋、連結（路徑）可點

### 小項目

- 全磁碟搜尋：沒有索引時（非 NTFS、網路磁碟）改用逐資料夾掃描目前資料夾底下

### 架構

- 拖放的 PIDL 解析收成一個解析器：拖出（按住不動時沒有定期呼叫，只能等通知）與放置目標（COM 定期呼叫 DragOver）的
  非同步需求不同，共用的規則已集中在 `shell::parse_in_background`／`parse_local`／`parse_pidls`，抽出來大多只是搬移
- 延遲合併（debounce）的計時器收成一個小模組：每種延遲現在要改 app.rs 的常數、window.rs 的分派、App 的欄位三處

### 實機測試

- 拖放到真的網路磁碟：背景解析 PIDL（v0.5.1）只有冒煙測試以 `shell::TEST_PARSE_IN_BACKGROUND` 驗證過，有網路分享資料夾時再試
