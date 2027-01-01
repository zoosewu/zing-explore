# 專案：Windows 11 檔案總管 zing-explore（執行檔 zing.exe）

Rust + 原生 Win32（`windows-rs`）+ Direct2D/DirectWrite 自繪 UI，腳本使用 Lua 5.4（`mlua`）。
規格文件：https://claude.ai/code/artifact/335464a0-428e-4b77-b122-94f641201d9f

## 核心開發注意事項：效能是硬性門檻

每次開發（新功能、修正、重構、加相依套件）都必須關注並測試以下指標。
任一指標超標，或相對基準退步（超過 5% 且超過該指標的絕對容差），就不算完成、不合併。

| 指標 | 門檻 | 測法 |
| --- | --- | --- |
| 冷啟動到可操作 | < 150 ms | 程序建立 → 第一幀呈現，10 次中位數 |
| 閒置記憶體（單視窗） | < 30 MB | 啟動 5 秒後讀 Private Working Set |
| 開啟 10 萬檔資料夾首屏 | < 500 ms | 固定測試資料夾，量「進入 → 首屏繪完」 |
| UI 幀時間 | p99 < 16 ms | 捲動 300 幀，3 次取中位數 |
| 執行檔大小 | < 10 MB | release build |
| 主題切換 | < 50 ms | 切換 → 重繪完成 |

### 每次變更的流程

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets      # 必須 0 警告
pwsh tools/perf.ps1                         # 建置 release 並檢查全部指標，失敗時結束代碼 1
pwsh tools/smoke.ps1                        # 自動化 UI 冒煙測試（debug build，含 I/O 防呆與卡頓監看）
cargo bench -p zing-core --bench core         # 動到排序／篩選／列舉時
```

- 把 `tools/perf.ps1` 的結果表貼進 commit / PR 說明。
- `tools/smoke.ps1` 在程序內送出鍵盤、滑鼠、拖放訊息（`--smoke-*` 模式，見 `smoke.rs`），不動真實游標、不搶前景，
  使用者操作電腦時也能跑；截圖存在 `target\smoke\`。zing 由前景程序啟動而有前景權限，模擬的點擊與輸入框的 `SetFocus`
  會讓它變成前景（之後使用者點別處，輸入框就失去焦點而關閉），所以開始時 `LockSetForegroundWindow`；每一步檢查完若
  zing 是前景視窗就回報造成的步驟。輸入框該出現卻沒有時，訊息附上最後一次失去焦點的情形（`window::last_edit_blur`）。新增會改變操作行為的功能時，在 `smoke.rs` 加上對應步驟。
  剪貼簿：開始前備份使用者的剪貼簿（所有記憶體區塊格式），測試寫入的內容帶 `ZingSmokeTestContent` 標記且不進入剪貼簿歷程，
  結束時剪貼簿上仍有標記就還原（不論步驟成敗），沒有標記但已改變（使用者自己複製）就不動。目前只測文字（Lua `clipboard()`、
  複製路徑）；檔案的複製／貼上（OLE 資料物件）、右鍵選單、刪除（會搶前景、留東西在資源回收筒）仍需手動測試。
- 只有在確認是改善（或刻意接受的取捨）時才執行 `pwsh tools/perf.ps1 -UpdateBaseline` 更新 `perf/baseline.json`，並在說明中寫明原因。
- commit 訊息用慣例式提交（Conventional Commits）：第一行 `類型(範圍): 說明`（說明用繁體中文），類型為 feat、fix、perf、
  refactor、docs、test、build、ci、chore、style、revert，不相容的變更在冒號前加 `!`；內文照舊（效能結果表等）。
  Release 的說明由這些 commit 產生（`cliff.toml`，只列符合格式的）。`git config core.hooksPath tools/hooks` 啟用格式檢查。
- 發佈：在 master 上先以 `pwsh tools/set-version.ps1 <主.次.修補>` 改版本號、commit `chore(release): v<版本>`，再 push master 與
  `v<主.次.修補>` 標籤（`-預先發行` 的標籤只建 prerelease、不改版本號，已安裝的 zing 收不到）。
  `.github/workflows/release.yml` 的 build job 以標籤的版本號（`tools/set-version.ps1`）跑 clippy、單元測試、release 的冒煙測試、
  效能檢查，全部通過才把 `zing-explore-windows-x64.zip`、`perf.json` 上傳成 `release-windows`；release job 交給 zoo-release 的
  共用流程（`release.yml@v1`：簽章 `.sig`、`.sha256`、`latest.json`，說明由 git-cliff 依 `cliff.toml` 產生、後面接
  `.github/release-notes.md`；檔名不含版本，`releases/latest/download/` 永遠是最新版）。CI 不把版本號推回 master
  （ruleset 的必要檢查 `agreement / agreement` 只讓 repo 管理員略過）。簽章的 secrets（`ZOO_SIGNING_KEY`、
  `ZOO_SIGNING_PASSWORD`）由使用者設定。CI 的效能基準是在同一次執行、同一台機器上和上一個 Release 的 zing.exe 交替量（`perf.ps1 -CompareExe`；
  每次分到的機器快慢差很多，拿別台量的結果比較會誤判；同一台也會在量測途中變慢，先後各量一輪也會誤判），量不到時才用 Release 附的 `perf.json`；不用 `perf/baseline.json`。
  相對容差 15%；刻意接受的退步以手動執行（選標籤、勾選 allow_regression）發佈。
  工具鏈固定在 `rust-toolchain.toml`。測試、冒煙測試、效能失敗時 `tools/ci-annotate.ps1` 把原因輸出成錯誤摘要
  （不登入也能從 API 讀：`/repos/<owner>/<repo>/check-runs/<job id>/annotations`；日誌要登入才能下載）。
- 測試資料（單元測試、冒煙測試、效能測試的 10 萬檔資料夾、隔離模式的快取）放在環境變數 `ZING_TEST_DIR` 指定的資料夾，
  沒有設定時用系統暫存資料夾；Rust 端一律經 `zing_core::testdir::dir()`，不要直接用 `std::env::temp_dir()`。
- 效能模式的視窗固定在 (100, 100)、1280×800，結果才可重現。
- 效能模式等硬體 GPU 裝置就緒後才量捲動（最多 3 秒）；等待期間背景結果造成的重繪不會提早結束等待。
  結果的 `scroll_warp` 為 1 表示是用 WARP（軟體）量的，數字不能和基準比較。
- frame_p99 受 OS/GPU 偶發停頓影響，同一版本重跑約有 ±1.5 ms 差異，因此退步容差為 2 ms；繪製成本的實際退步由 frame_p50（容差 0.5 ms）把關。

### 規則

- UI 執行緒禁止：檔案 I/O、網路、等待鎖、會阻塞的 Shell 呼叫。工作交給 `services::Pool`，結果經 `Notifier` 送回。
- 多視窗（`hub.rs`）：每個視窗一條 UI 執行緒、各有一個 `App`（`window::APP` 是 thread_local），一個視窗卡住不影響其他視窗。
  主執行緒是 Hub：開視窗的執行緒（`hub::open_window`，`window.new`／Ctrl+N），最後一個視窗結束時結束程序；視窗送給 Hub 的訊息經 channel，不等待回覆。
  工作階段變更後約兩秒自動存檔，修改我的最愛、關閉視窗及關機或登出時也會儲存；確認關機或登出時會等 Hub 寫完。
  session.toml 只有 Hub 寫：各視窗送快照（`App::save_session` → `hub::snapshot`），第一個視窗在最上層（舊版讀得懂）、
  其餘在 `windows`；關掉的不是最後一個視窗就不再還原它。共用的狀態（設定、主題、我的最愛、快速鍵與命令列的檔案）改了就
  `App::broadcast` 一個 `hub::Shared`，其他視窗在 `on_shared` 套用、不再轉送；新增共用的狀態時同步加一種 `Shared`。
  只做一次的事（檢查更新、索引服務的版本、修正預設的檔案總管、歡迎畫面、還原其他視窗）只在 `WinInfo::primary` 的視窗做。
  檔案作業：每個視窗一組作業執行緒，經 `hub::Route` 回報——進度送給每個視窗（作業佇列介面每個視窗都有全部的作業，
  `Shared::JobAdded`），完成（`FileOpDone`）送給送出的視窗，它已關閉就送給其他視窗；所以關閉不是最後一個的視窗不取消作業。
  作業開始時（不是送出時，排隊中的作業不影響監看）`Route::pause_all` 經 Hub 暫停每個視窗（包括送出的視窗）在 `vacated`
  之下的監看並等它們回報（最多 500 ms），結束後 `Route::resume_all` 恢復；改名成功時恢復的訊息帶著新舊路徑，每個視窗先換掉
  分頁的路徑再恢復監看，不等送出的視窗轉送（它忙碌時，其他視窗的樹狀列監看會先以為資料夾不見了而把分頁移到上層）。
  恢復的訊息比 `FileOpDone` 先到；改名只走這一條，`FileOpDone` 只換我的最愛，`Shared::FilesChanged` 不帶改名。
  復原與重做的堆疊每個視窗一份相同的（`UndoEvent` 轉送；新視窗以 `hub::Inherit` 接手）。
  資料夾大小與檢視設定的快取檔只由 Hub 寫（`hub::save_sizes` 與檔案合併、`hub::folder_view` 同時轉送給其他視窗）。
  程序層級的狀態（`static`）會被所有視窗共用：新增時想清楚是否該依視窗（例：`shellwin` 的狀態依視窗、`guard` 的 UI 執行緒依執行緒）。
- 會阻塞的操作開頭呼叫 `zing_core::guard::io("說明")`。debug build 在 UI 執行緒呼叫時，狀態列會顯示錯誤與程式位置；確有必要的例外用 `let _allow = guard::allow_io("原因")` 包住並寫明原因。debug build 另有卡頓監看：UI 訊息處理超過 100 ms 會回報。
- 不必模擬輸入也能測命令：`zing --perf-out=結果.json --perf-dir=資料夾 --perf-idle-ms=2000 --perf-exec="命令"`，debug build 的防呆回報會寫進結果的 `guard_violations`（應為空陣列）。注意 `--perf-exec` 會真的執行命令，不要拿有外部副作用的命令（如 `config.edit`、檔案作業）在真實資料上測。
- 所有背景任務都必須可取消（換資料夾時中止舊任務），結果分批送回 UI；以 generation 丟棄過時結果。
- 分頁的載入與監看流程只在 `Tab`（model.rs）：載入與監看的世代、重新整理（初次載入中的變更記著、完成後再重新整理）、
  列舉完成後要選取的項目（`select_after_load`／`select_name`：找不到就再等一次列舉完成，還是沒有就放棄）、
  找不到時算錯誤還是資料夾不見了（`shown`）。App 依 `Listed`／`Failed` 執行，不直接改這些欄位；規則的單元測試在 model.rs 的 `load_tests`。
- 檔案作業一律經 `App::submit_op`：複製／移動／刪除進作業佇列（依序執行、顯示進度，可暫停／取消），
  重新命名與新增資料夾走另一條執行緒，不會被大量複製擋住。UI 只透過 `JobCtl` 的 atomic 旗標控制工作，不等待鎖；
  暫停／取消在 Shell 的進度回呼（`shell.rs` 的 `Progress`）中生效。冒煙測試用 `shell::TEST_PROGRESS_DELAY_MS` 放慢複製。
  刪除（`FileOp::deletes`）前在作業執行緒檢查檔案是否被佔用（`inuse.rs`：以寫入＋刪除權限開啟，共用違規就是被佔用；
  資料夾裡最多找 300 ms）：執行中的程式刪除時 Windows 回報存取被拒，Shell 會當成權限不足而跳出 UAC、重試仍失敗，
  所以被佔用就不交給 Shell，以 Restart Manager 查出佔用的程式（rstrtmgr.dll 延遲載入）直接說明；跨磁碟移動的來源同樣檢查（複製後要刪除）。
  資料夾改名、同磁碟移動資料夾：裡面任何檔案被開著（即使允許共用）都是存取被拒，執行中的程式卻不影響，事先猜不準，
  所以先自己 `MoveFileExW`（`inuse::move_dir`，存取被拒時短暫重試）：成功就完成（移動的記進進度的記錄供復原），
  存取被拒時查資料夾裡的檔案被誰開著、查到就說明（多個來源時已移動的移回去），查不到或其他錯誤才交給 Shell。
  送進資源回收筒與批次重新命名的資料夾（`FileOp::shell_moves`）整個交給 Shell、不能先試，開始前以 Restart Manager 查裡面的
  檔案有沒有被開著（`inuse::dirs_in_use`，程式檔不算：執行中只是映像、不妨礙改名）。批次重新命名同樣暫停改名項目之下的監看（`vacated`）。
  工作列按鈕的進度（`taskbar.rs`）：作業的狀態改變時 `App::sync_taskbar` 算出進度、有改變才送給專用執行緒呼叫 ITaskbarList3
  （會等 Explorer，不在 UI 執行緒）；超過 5 秒的作業完成時，送出的視窗（`FileOpDone` 的 `job`）不在前景就閃爍。
- 復原／重做（`undo.rs`，`file.undo`／`file.redo`，Ctrl+Z／Ctrl+Y）：作業完成時檔案作業的執行緒依實際結果產生 `Undo`
  （`undo_of`；複製、移動、刪除的結果來自 `Progress` 的 Post*Item 記錄，刪除到資源回收筒記回收筒裡項目的解析名稱，
  復原時以 `FileOp::Restore` 移回原處）。復原與重做的作業同樣經 `App::submit_op_from`，`Origin` 決定完成時是否記錄；
  新增會產生結果的作業種類時同步更新 `undo_of`。真的 Shell：`cargo test -p zing-app undo_with_shell -- --ignored`（會用到資源回收筒）。
- 清單一律虛擬化：只處理可見的列；昂貴的欄位（圖示、縮圖、屬性）延遲到捲到才計算。
  繪製時不掃過整個清單：選取數由 `Tab` 在選取、清單、篩選改變時更新（`selected` 只經 `Tab` 的方法修改，
  debug build 讀取時會以掃描結果核對）。
- 縮圖同樣只取看得到的格子（`thumbs.rs`）：繪製時登記，繪製結束時取消已不可見、還沒開始的請求；
  分兩階段：先只向 Windows 的縮圖快取要（`SIIGBF_INCACHEONLY`），看得到的都問過才真的產生；本機四條（略低於一般優先權）、
  網路磁碟與光碟一條執行緒（背景模式）。計時記錄：環境變數 `ZING_THUMB_LOG=檔案`；效能模式 `--perf-thumbs` 量到全部完成。執行緒與記憶體中的結果是整個程序共用的（多視窗：同一張只解碼一次、
  合計上限 64 MB；`CACHE` 持有、視窗只持有 `Weak`，丟掉後視窗在 `end_frame` 釋放點陣圖）。記憶體中的結果以項目的修改時間與大小（`thumbs::stamp`）判斷過時；
  資料夾的封面例外：從上層列舉到的子資料夾修改時間不會因為裡面的變更而更新（NTFS 的目錄項目），所以縮圖檢視的分頁改用
  ReadDirectoryChangesW 監看子樹的前兩層（`services::watch` 的 `covers`，`App::sync_cover_watch` 跟著檢視模式切換），
  子資料夾裡有變更就 `Thumbs::forget` 它的封面（`Msg::CoversChanged`，合併 250 ms）。清單與縮圖的幾何一律經 `App::grid`／`App::item_rect`，
  不要再自行以 `row_h` 換算位置。
- 背景圖片（`backdrop.rs`）：主題的 `[image.window]`（themes 資料夾中的圖片，畫在整個視窗）與資料夾的 `.background.*`
  （`Tab::background`，列舉結果改變時找、壓縮檔裡不找；蓋過主題的圖片，範圍是整個窗格、不跟著捲動）。跟縮圖一樣
  繪製時登記、`end_frame` 釋放這一幀沒用到的，在工作池解碼成螢幕長邊的大小。有圖片時 `App::render` 先畫圖片，
  主畫面各區域的底色經 `set_glass` 改成半透明（不透明度 1 − 強度），浮在上面的（選單、對話框、右側面板、作業佇列、
  提示）維持不透明；沒有圖片時繪製流程不變。新增主畫面的區域時畫在 `set_glass(false)` 之前，新增浮在上面的畫在之後。
  設為資料夾背景是檔案作業 `FileOp::SetBackground`（舊的送進資源回收筒、可以復原），匯出主題時圖片以 base64 包進 .zingtheme。
  物件的圖片（`theme::Skin`：分頁、命令列按鈕、底部按鈕、開關、下拉選單、選取、游標停住、對話框與右側面板）一律經 `App::paint_skin`
  畫在物件的底色之後、文字之前（圓角以點陣圖筆刷裁切，不透明度是強度，解碼成長邊 `SKIN_PX`）；新增這些物件的畫法時
  （例：另一種開關）也經它，下拉選單的值經 `App::paint_dropdown`、開關經 `App::paint_switch`，對話框與右側面板的底經 `App::paint_panel_bg`（新增對話框或面板時也經它）。命令列按鈕自己的背景圖片
  是 toolbar.toml 的 `background`（`paint_image_skin`）。點陣圖建好後就釋放解碼的像素（裝置重設時重新解碼）。
- 單行輸入框（`App::edit`，一次一個）的每種行為都在 `edit.rs` 的 `EditKind`：按鍵與失去焦點（`subclass_data`）、
  內容改變（`edit_changed`）、結束（`finish_edit`）、是否屬於右側面板；那裡的 match 不用 `_`。window.rs 只建立輸入框、轉送訊息。
- 批次重新命名（`batch.rs`、`zing_core::batchrename`）：兩個輸入框不佔用 `app.edit`；輸入框的按鍵以 `WM_APP_BATCH`
  post 給主視窗處理（不在輸入框自己的訊息處理中改變面板）。
- 預覽窗格（`preview.rs`）：焦點停留 150 ms 才讀取，在專用的 STA 執行緒只處理最新的請求，以 generation 丟棄過時結果。
  Windows 預覽處理常式（`prevhost.rs`）在專用 STA 執行緒上、以**沒有擁有者**的頂層彈出視窗承載（跨執行緒的父子或擁有者
  關係都會連結輸入佇列）；UI 只用 PostThreadMessage、SWP_ASYNCWINDOWPOS、ShowWindowAsync 操作它，從不等待；
  看門狗 3 秒，逾時就放棄該執行緒並改顯示縮圖。
- 樹狀列同樣只對看得到的節點預先載入子資料夾（`App::schedule_tree_probes`，在繪製前送出、第一幀之後才開始），
  在背景模式的執行緒池執行；有索引時問索引，否則只在本機固定磁碟列舉，網路磁碟、隨身碟不預先載入。
- 不急的背景工作（資料夾大小、預先載入）用 `Pool::background`：磁碟與 CPU 優先權最低，不影響使用者正在做的事。
- 資料夾大小與樹狀列優先向 NTFS 索引服務（`crates/zing-index`）查詢，沒有服務時才逐資料夾掃描。隔離模式
  （效能、冒煙測試）不使用索引，結果才可重現。服務以 LocalSystem 執行，修改時遵守：每個查詢先以呼叫者身分
  （`ImpersonateNamedPipeClient`）開啟資料夾，無權列出就拒絕；只回答大小與名稱（不提供檔案內容）；
  全磁碟搜尋的每個結果都先以呼叫者身分開啟它所在的資料夾，能列出且是索引中的同一個資料夾才回傳；管線拒絕遠端連線；
  修改 zing-index（行為、協定、快照格式）時把 `indexproto::SERVICE_VERSION` 加 1：zing 啟動時比對已安裝服務的版號，
  較舊就以 UAC 執行程式旁的 `zing-index --install` 更新（沿用已開啟的功能）；
  功能（`indexproto::Features`：資料夾大小、全磁碟搜尋）由使用者在設定逐項開啟（各自經 UAC 執行 `--install --features=`），
  記在 `HKLM\SYSTEM\CurrentControlSet\Services\zing-index\Parameters` 的 `Features`（zing 不必提升權限就能讀）；
  服務只回答開啟的功能（其他回 `indexproto::DISABLED`），全磁碟搜尋沒有開啟時不保留檔案的名稱（`VolumeIndex::set_file_names`），
  功能改變時刪除快照重新建立；兩項都關閉就移除服務；
  服務執行檔只放在系統管理員才能寫入的位置；快照與記錄檔只放在 SYSTEM 與系統管理員能讀取的位置。
- 全磁碟搜尋（`search.rs`）沿用命令面板（`Palette::search`），輸入停頓後在工作池查詢，以 generation 丟棄過時的結果；
  冒煙測試以 `search::TEST_RESULTS` 代替服務（`test_search` 在程序內比對與排序）。查詢語法（路徑、篩選、排序）與比對在
  `zing_core::namequery`，索引的名稱、修改時間與搜尋在 `zing_core::volindex`，排序在服務端（`server.rs` 的 `search`）
  （改動時跑 `cargo bench -p zing-core --bench core -- ntfs`，`search_1m_*` 不可明顯退步）。
- 樹狀列展開中的節點由 `services::TreeWatch` 監看（一條執行緒、只看子資料夾名稱，最多 63 個），變更合併 250 ms 後
  以 `TreeLoad::Refresh` 重新載入並 `reconcile`。
- 樹狀列有鍵盤焦點時，檔案命令（複製、剪下、貼上、刪除、內容、複製路徑、重新命名）的對象是焦點節點，與清單相同的按鍵
  （`App::tree_command_target`，與樹狀列的右鍵選單同一個 `tree_menu_target`；`command_paths` 依焦點選對象），
  命令列按鈕的「不能用」也跟著焦點走。我的最愛的節點按 Delete 只從我的最愛移除，磁碟機不能刪除。
- 移走中的路徑（`vacate.rs` 的 `Vacating`，每個視窗一個）：檔案作業正要移走的資料夾，以及因此對分頁與監看的所有決定
  （暫停與恢復監看、作業中「資料夾不見了」的誤報、改名時換掉分頁的路徑、要確認哪些分頁還在、分頁移到上層）。
  它只做路徑的判斷、回傳 `Effect`，由 `App::apply_vacate` 執行；這些規則改在那裡、單元測試也寫在那裡，App 不再自己判斷。
- 資料夾底下有開啟中的監看（分頁、樹狀列）時，Windows 拒絕改名、移動、刪除到資源回收筒（監看它自己不影響）。
  作業開始時暫停 `FileOp::vacated` 之下的監看、結束時恢復（`Msg::PauseWatches`／`ResumeWatches`，見上面的多視窗）；
  新增會移走項目的作業時同步更新 `vacated`。
- 分頁開著的資料夾被刪除或改名（資料夾監看看不到自己被刪除）：上層的子資料夾變更（樹狀列監看）、檔案作業完成時，
  在背景確認它下面的分頁（`Vacating::check_under` → `services::check_gone`）；重新整理時找不到也一樣（`Msg::ListingError` 的 `gone`）。
  還在不在一律用 `archive::folder_exists`（壓縮檔是檔案，`is_dir` 會誤判）。
  不在了就移到仍存在的上層（`App::on_folder_gone`）。只限列舉成功過的路徑（`Tab::shown`），輸入錯的路徑照樣顯示錯誤。
- 壓縮檔當資料夾瀏覽（`zing_core::archive`、zing-app 的 `archive.rs`）：路徑寫成 `D:\下載\專案.zip\src`（與檔案總管相同，
  Shell 也認得），清單一律經 `archive::list_folder`（zip 讀中央目錄、快取最近一個；7z、rar、tar… 經 Shell 的命名空間）。
  開啟、複製、拖出、右鍵選單交給 Shell（開啟以 PIDL 執行，`services::start`）；裡面的壓縮檔先解到暫存資料夾再進入
  （`App::open_nested_archive`：Shell 解出來的在啟動程式後立即刪除）。唯讀：會改變壓縮檔內容的作業在
  `submit_op_from` 擋下（`archive::op_writes_archive`），按鈕停用（`cmd_disabled`）、不能放進去、拖出只能複製、不監看、
  不算資料夾大小。判斷「在壓縮檔裡」只看名稱（`archive::is_inside`）：名稱像壓縮檔的資料夾也算（列舉時才確認是檔案）。
- 資料夾比對與同步（`folder.compare`，compare.rs；比對與同步計畫在 `zing_core::foldercompare`，可單元測試）：比對左右兩個窗格
  目前的資料夾（含子資料夾），在視窗中央的對話框（`SidePanel::Compare`，與設定同樣是 `side_is_dialog`）列出差異。比對在自己的
  執行緒、列舉經 `archive::list_folder`，以 generation 丟棄過時的結果；「比對內容」在背景逐位元組比對大小相同、時間不同的檔案。
  同步經 `App::confirm` 確認後送出一個 `FileOp::Sync`：先把被覆蓋的舊檔與鏡像時多出的項目送進資源回收筒，再複製（覆蓋不詢問），
  所以可以復原（`undo_of`）；作業完成動到比對的資料夾就重新比對（`compare_after_op`）。
- 內建終端機（`terminal.toggle`，Ctrl+`；zing-app 的 terminal.rs，畫面與控制碼解析在 `zing_core::terminal`，可單元測試）：
  視窗底部、窗格下方，殼層以 ConPTY 執行（設定 `terminal.shell`）。UI 執行緒不等待：啟動與關閉（`ClosePseudoConsole` 會等主控台結束）
  在背景執行緒，讀取輸出一條執行緒（經 channel，佇列從空變成有資料時才送 `Msg::TerminalOutput`，UI 每次最多解析 256 KB）、
  寫入一條執行緒。焦點在終端機（`Focus::Terminal`）時按鍵送給殼層，只有 `terminal.*` 的快速鍵照樣作用；字元走 WM_CHAR。
  換資料夾不自動 cd（會打斷執行中的程式），`terminal.cd` 手動切換；殼層結束時窗格關閉。貼上的文字經 ShellHost（`ShellJob::PasteText`）。
- 網址列每一層後面的「›」（完整路徑樣式是分隔的「\」，`Layout::crumb_menus`）在背景列出那一層的子資料夾
  （`services::crumb_folders`），回來時「›」還在才開啟選單，目前路徑經過的打勾。網址列右端的「⌄」（`nav.recent`，recent.rs）列出最近去過的 20 個資料夾：
  只記使用中的分頁第一次列舉成功的資料夾（打錯的路徑、背景還原的分頁不記），存在 session.toml，所有視窗共用（`Shared::Recent`）。
- 網路位置離線（`offline.rs`，格式在 `zing_core::offline`）：UNC 與網路磁碟機列舉成功就記下內容（整個程序共用的記憶體＋
  `%LOCALAPPDATA%\zing-explore\offline\`，隔離模式只用記憶體）。`load_dir` 超過 1.5 秒沒有結果就先送 `Msg::Cached`
  （「正在連線」），連不上（`EnumError::Offline`，網路類的 Win32 錯誤）且有記錄時送確認的 `Msg::Cached`，不當成錯誤；
  採用與否只在 `Tab::accept_cached`，其他錯誤會拿掉先顯示的內容。窗格的分頁列下方一列顯示看到的時間與「重試」
  （`PaneLayout::offline`）。冒煙測試以 `offline::TEST_NETWORK`／`TEST_DOWN` 模擬。
- 「此電腦」的磁碟機（`drives.rs`，容量、種類、標籤在 `zing_core::drive`）：「此電腦」列舉完成時、樹狀列的磁碟機在第一幀之後，
  每個磁碟機各一條執行緒查詢（連不上的網路磁碟機會等很久，不擋住其他磁碟機、不佔用工作池），經 `Msg::DriveInfo` 送回。
  清單、縮圖、樹狀列顯示「標籤 (C:)」（沒有標籤時是種類）；用量長條旁是「可用 / 總容量」（`drives::space_text`；
  放不下時清單縮短成可用空間，縮圖檢視的格子跟著變寬）：清單在名稱欄右側（大小欄另有總容量），
  縮圖檢視在圖示下緣與名稱下方。長條與佔比欄共用 `view::paint_meter`。重新命名磁碟機是改標籤（`EditKind::DriveLabel`，網路磁碟機、
  光碟不能改，原因在 `App::drive_label_for_edit`）：沒有權限時以 UAC 執行 zing 自己（`--set-volume-label=`，main.rs 一開始就處理、
  改完即結束）；冒煙測試以 `drives::TEST_SET_LABEL` 記下、不真的改。
- 分頁：移動一律經 `App::move_tab`（拖曳、`tab.moveleft`／`moveright`；移到別的窗格時移走唯一分頁的窗格關閉），
  關閉經 `App::close_tab`（記進 `closed_tabs` 供 `tab.reopen`）。拖曳以游標越過的分頁中線決定位置（寬度不同也不會來回跳）。
  右鍵選單的項目都是命令、對使用中的分頁動作，所以按右鍵先切換到那個分頁。拖放檔案到其他分頁上放進那個分頁的資料夾（`drop_tab`）。
  拖到視窗外（`tabmove.rs`）：游標下是另一個 zing 視窗就請它標示插入位置（`Msg::TabHover`），放開時交給它（`Msg::TabDrop`，
  經 Hub、不等待；目標已關閉時 Hub 改開新視窗）；沒有 zing 視窗就在那裡開新視窗（`tab.newwindow` 是對應的命令）。
  其他程式的視窗蓋在上面時，在自己的用戶區內拖曳仍是視窗內的拖曳（冒煙測試以 `tabmove::TEST_WINDOW_AT` 指定目標）。
  分頁自訂的外觀（`Tab::look`：名稱、底部色線的顏色，tabmeta.rs；`tab.rename`、`tab.color`）跟著分頁走：存進
  session.toml（`PaneState::looks`，沒有自訂時不寫）、`ClosedTab`、`TabDrop`；新增分頁的去處時一併帶著 `look`。
  分頁群組（`Pane::groups`，分頁所屬的群組是 `look.group`，排列規則在 `zing_core::tabgroup`、可單元測試）：同一個群組的
  分頁一定相鄰；分頁插入或移動後一律經 `App::settle_tab`（插在群組中間就加入、拖出就離開），移走或關閉後經 `App::regroup`
  拿掉沒有分頁的群組——新增插入分頁的地方時同步呼叫。收合的群組裡只有使用中的分頁看得到（版面中其他分頁寬度是 0，
  命中與繪製都略過）。整組移動（拖曳標籤、`group.newwindow`、拖到別的視窗）經 `tabmove::Moving::Group`，`TabDrop` 帶著
  多個分頁與群組，接手的視窗給群組新的編號（`App::new_group_id`，視窗內不重複）。
  釘選的分頁（`look.pinned`，`tab.pin`）一定在最左邊、不屬於群組：`settle_tab` 先排好（`tabgroup::pinned_first`）；
  只有圖示（寬度固定、沒有關閉按鈕，名稱在提示），`close_tab` 不關它（要先取消釘選）。
  工作區（`workspace.rs`，`workspace.save`／`open`／`delete`）：目前視窗的 `WindowSession`（不含位置）以名稱存在
  session.toml 的 `workspaces`，所有視窗共用（`Shared::Workspaces`、`Inherit`），開啟時以 `WindowInit::restore` 開新視窗；
  選單中的 `workspace.open` 由 `cmd_menu_item` 展開成每個工作區、儲存（`{ask:}` 問名稱）、刪除 ▸。
- 命令列的按鈕、樹狀列的我的最愛可以直接拖曳排序（`Press::BarButton`、`Press::Favorite`）：放開時沒有拖曳才執行／開啟
  （按下就開啟會捲動樹狀列、開出選單，拖曳的對象就不在游標下）。網址列（每一層、空白處）與欄位標題的右鍵選單在 `ctxmenu.rs`。
- 內容對話方塊一律經 `App::show_properties`（命令、樹狀列的右鍵選單、Alt+雙擊清單或樹狀列；冒煙測試以 `ctxmenu::TEST_PROPERTIES` 記下對象）。
- 置頂（`file.pin`，pins.rs；資料與規則在 `zing_core::pins`）：排序不看置頂，`Tab` 產生 `view` 時（`fill_view`，唯一一處）
  才把置頂的移到最前面，`Tab::pinned` 是最前面有幾個（繪製只看它，不逐列查名稱）。名稱在 `App::load` 時給分頁。
  存在 session.toml（`Session::pins`，`Shared::Pins`、`Inherit`）。改名、批次改名、移動時記錄跟著換：`FileOpDone` 的
  `relocated`（shell.rs 的 `relocated`），新增會改變路徑的作業時同步更新；刪除、移走的項目記錄留著，復原後仍是置頂。
- 貼上（複製、移動到目前的資料夾）完成後選取實際建立的項目並捲到看得見（`Select::names` 來自進度記錄）：
  送出時記下分頁與 `Tab::touched`（`App::selecting_ops`），完成時不同（使用者改了選取、換了資料夾）就不換掉選取（`App::op_select`）。
- `WindowInit::inherit` 是 None 時（第一個視窗）共用狀態用 session.toml 讀到的；從視窗開新視窗一律給 `inherit_for_new_window()`。
- 剪下的項目畫成半透明（與隱藏檔相同），直到剪貼簿換掉為止（`cut.rs`：剪貼簿改變時剪下的視窗請它的 ShellHost 以
  `OleIsCurrentClipboard` 確認資料物件還在；不比對剪貼簿序號，其他程式讀取延遲產生的格式時序號也會變；經 `Shared::Cut`、
  `Inherit` 讓每個視窗一致）。
- 右鍵選單、內容對話方塊、剪貼簿一律交給 `ShellHost`（shellhost.rs）：獨立的 STA 執行緒，UI 只送請求不等待，結果以訊息送回。主機忙碌超過 3 秒時下一個請求會改用新主機。
  右鍵選單最慢的是 `QueryContextMenu`（Windows 查詢動詞，文字檔約 200 ms；第一次載入擴充功能可達數秒），所以游標在清單停住 150 ms
  就送 `ShellJob::Prepare` 先建好（`shell::prepare_menu`），按下右鍵時項目相同、剪貼簿序號沒變、沒按 Shift 就直接顯示（`show_menu`）。
  停住與按下右鍵的對象（項目、資料夾）一律經 `Tab::menu_target`（樹狀列 `App::tree_menu_target`），不要另外計算，否則預先準備會悄悄失效。
  鍵盤（Shift+F10、選單鍵）同理：清單的按鍵停住 150 ms 就以 `Tab::key_menu_target`（樹狀列同上）準備，`menu.context` 用同一個函式。
  預先準備中（PREPARING）超過 10 秒才算卡住。各階段耗時：`cargo test --release -p zing-app ctx_menu_timing -- --ignored --nocapture`。
- 清單與樹狀列的右鍵選單預設是兩層（`ctxmenu.rs`，設定 `context_menu.style`）：第一層用 `menu.rs` 自繪（程式的命令＋`entry_menu_extras`＋
  第三方擴充功能；樹狀列的項目只對節點動作，是 `MENU_TREE_*` 而不是命令），立即出現；「顯示更多選項」、Shift+右鍵、「此電腦」才開完整的 Windows 選單。第三方擴充功能在 `shellext.rs`：
  預先準備時在 ShellHost 載入、計時、讀出項目（`Msg::MenuExtensions`），選了再以同一個物件執行（`ShellJob::InvokeExt`）；
  還沒準備好就不放（選單不會在顯示後變長）。緩慢的（依檔案／資料夾／背景分開判斷）不放進第一層（`context_menu.hide_slow`），`allow_slow` 列出的 CLSID 除外
  （設定頁的表格逐一切換，`hide_slow` 關閉時表格為灰階）。子選單中的「解壓縮至 xxx\」移到第一層（`lift_extract_to`）。
  腳本命令由使用者在設定逐一放進清單的第一層（`context_menu.scripts`，`Kind::ScriptList`）。
  這台電腦會放進第一層的項目與耗時：`cargo test --release -p zing-app ext_items_here -- --ignored --nocapture`。
- `ShellHost` 的視窗必須是 message-only，執行緒上不可留下頂層視窗：系統啟用視窗時會同步送 WM_ACTIVATEAPP 給程序內所有頂層視窗，主機卡住會連帶卡住 UI。選單的擁有者視窗只在選單顯示期間存在。
- 拖曳出去與放置目標受 COM 限制必須在 UI 執行緒，透過 `App::modal` 在釋放 App 借用後執行；放置目標每次拖曳只解析一次路徑（快取）。
  會讀磁碟的只有把路徑解析成 PIDL（`SHParseDisplayName`）：本機固定磁碟在 UI 執行緒解析（很快），網路磁碟、UNC、隨身碟、光碟
  （`shell::parse_in_background`）在背景執行緒解析（`shell::parse_pidls`），UI 執行緒只從 PIDL 建立 COM 物件。
  放置目標解析中時回報不能放，COM 在拖曳中一直呼叫 DragOver，好了就進入；拖出時按住超過拖曳距離先 `Press::DragOut`，
  解析好（`Msg::DragPidls`）還按著才開始拖曳，放開就取消。冒煙測試以 `shell::TEST_PARSE_IN_BACKGROUND` 把本機路徑當成網路路徑，
  拖出時不真的開始拖曳（`SHDoDragDrop` 看的是真實的滑鼠），改記在 `shell::TEST_DRAG_OUT`。
  拖曳中停在資料夾（清單、樹狀列節點、其他分頁、網址列的一層）上 0.7 秒就打開它（`spring.rs`：`drop_target_at` 算出對象、
  改變就重新計時，`TIMER_SPRING` 到了才打開；離開、放下時取消）。
  拖出的距離依系統設定（`window::past_drag_threshold`，SM_CXDRAG／SM_CYDRAG）。自己拖出的項目（`App::drag_sources`，
  `input::DragSources`）與它們底下的資料夾不是放置目標，原本所在的資料夾只有按住 Ctrl（複製）才是（與檔案總管相同）。
  zing 在背景時按下清單的項目先不啟用視窗（WM_MOUSEACTIVATE 回傳 MA_NOACTIVATE，`App::activate_on_release`）：
  拖出去時 zing 留在後面、可以放進前景的程式，沒有拖曳就在放開時啟用。
- 測試卡住的 Shell 擴充功能：debug build 設定 `ZING_TEST_SHELL_DELAY_MS=8000`，第一個右鍵選單會延遲；UI 必須仍可操作，3 秒後再按右鍵會改用新主機。
- 新增相依套件前，評估對執行檔大小與啟動時間的影響。
- 介面文字（含錯誤訊息、命令面板標題、Lua API 說明、zing-index 的命令列輸出）一律經 `tr!`（`zing_core::i18n`，原文為繁體中文）；
  常數表裡的原文用 `tr_key!` 標記、顯示時 `i18n::tr()`；Lua（prelude.lua、debugger.lua）用 `tr("…", { 名稱 = 值 })`。
  新增或修改原文時同步補上 `crates/zing-core/i18n/en.toml`、`ja.toml`，`cargo test -p zing-core i18n` 會檢查缺漏、多餘與參數名稱
  （`ZING_I18N_MISSING=1` 列出缺少的條目）。不翻譯：記錄檔、測試、`guard::io` 的說明、協定字串（`indexproto::UNPARSABLE`）。
  隔離模式（效能、冒煙測試）固定用繁體中文；冒煙測試另有切換成英文、日文的步驟（截圖 `14-英文介面`、`15-日文介面`）。
- 設定（`prefspage.rs`，命令 `settings.open`）：視窗中央的對話框（`Layout::side_dialog`，沿用右側面板的機制、位置在中央；
  對話框外點不到、點了關閉，面板沒處理的按鍵不往下傳）。上方是分頁（`Pref::group`：一般、外觀、命令列、系統、關於），
  分頁中依副標題（`Pref::section`）分組，順序依 `PREFS`。從這裡開出的編輯器（主題、命令列、快速鍵）記住分頁
  （`App::side_return`），完成或 Esc 經 `App::leave_side_editor` 回到原本的分頁。不是設定值的項目也放在這裡、結果顯示在那一列：
  NTFS 索引服務的每項功能各是一個開關（`Kind::IndexSizes`、`IndexSearch`：每次切換都經 UAC，關閉最後一項先確認、移除服務；
  最後一列是服務狀態 `App::index_note`），
  「關於」頁（最後一頁，依 zoo-release 的 docs/UI.md）：`Kind::About` 展開成名稱與版本（「檢查更新」）、介紹、更新的狀態
  （`App::about_status`，文字與按鈕）三列，`Kind::AboutLinks` 是連結，`Kind::OtherProjects` 是作者的其他專案（about.rs，
  進入這一頁時先顯示上次的快取（不管多舊），超過一天才在背景更新 apex-code 的專案清單、失敗維持原樣，都沒有就不顯示；
  自動檢查更新成功後也順便更新快取（`about::prefetch`）；封面是 API 的 `thumbnail`、檔名是完整網址的雜湊；卡片是正方形封面、名稱、換行的介紹、
  可執行的平台，高度依介紹的行數（`App::sync_project_rows`，每次繪製前）；副標題右側「查看全部」開啟作品集；連網測試 `cargo test -p zing-app other_projects_live -- --ignored --nocapture`）；一列中有多個按鈕或連結時以 `Hit::SettingsPart` 區分；
  命令 `index.status`、`update.check` 開啟設定並捲到那一列（`open_settings_on`），不只在狀態列顯示。項目定義在
  `zing_core::prefs::PREFS`，新增設定時同步加上 `Config::pref_value`／
  `set_pref`；改變後的副作用只寫在 `App::apply_config`（比較新舊設定，設定頁與 `config.reload` 共用）。寫回 config.toml 只改那一行（`prefs::write_pref`，保留註解），改不了（行內表、
  多行字串）就回報錯誤、不寫入；隔離模式不寫檔。與其他面板共用 `App::side`，一次只開一個。
- 歡迎畫面（`welcome.rs`，命令 `welcome.show`）：程式旁還沒有 session.toml 時（第一次啟動，`App::first_run`）在第一幀之後
  顯示；項目是 `PREFS` 的一部分（`welcome::ITEMS`），改值一律經 `App::set_pref`（與設定頁相同），選項用 menu.rs 的下拉選單
  （`Action::Pref`，立即套用）。開關（預設的檔案總管、顯示隱藏檔案、NTFS 索引服務…）記在 `Welcome::pending`，按下按鈕才套用
  （Esc 不套用）；第一次啟動時 `ITEMS` 標記的預設開啟。開著時攔下滑鼠與鍵盤（命中判定、`on_key` 在下拉選單之後）。隔離模式不是第一次啟動。
- 快速鍵的情境（`zing_core::keymap::Scope`：global、list、filter、tree、popup、search）：`KeyChord` 帶著情境，同一個按鍵在
  不同情境是不同的快速鍵；按下時依 `Scope::chain` 由具體到一般找（`Config::command_in`），彈出清單不往全域找。
  有情境的預設按鍵在 `default_keys.toml`（不複製進使用者的 config.toml），內容必須與原本寫死的行為相同。
  清單、樹狀列、彈出清單的按鍵一律經命令（`navkeys.rs`：`cursor.*`、`filter.*`、`tree.*`、`ui.*`、`search.sort`／`openitem`），
  不要再在 `on_key` 判斷方向鍵；彈出清單的 `ui.*` 轉成標準按鍵交給各自的處理（`App::ui`），沒有綁定的標準按鍵不做事，
  沒有處理的照樣往全域找。篩選中沒有 Ctrl、Alt 的字元鍵一律是篩選文字。命令的情境由名稱決定（`Scope::of_command`，
  快速鍵編輯器以此決定錄下的按鍵屬於哪個情境）；只在某個情境有作用的命令不列在命令面板。
  命令名稱不可與 prelude 的 Lua 函式同名（`list`、`map`…），否則命名空間會把函式變成表格、管線失效（所以是 `cursor.*`）。
- 介面要讓不會寫程式的人也能用：能用 UI 調整的就不要求改設定檔或寫命令（選單、開關、滑桿、色票，改了立即看到效果）；
  設定檔與命令腳本留給進階使用者。主題編輯面板在 `themepanel.rs`（檔案操作在 `themeedit.rs`）。
  命令面板視為只有工程師會用：每個操作都要能從命令列（`cmdbar.rs`，內容在 `zing_core::cmdbar`）、「⋯」選單、右鍵或面板完成
  （搜尋本來就是輸入框，除外）。內建命令只在 `zing_core::builtin` 宣告一次（`builtins!` 一列：`Cmd` 變體、分組、預設圖示、Lua 說明），
  `App::run` 對 `Cmd` 窮舉，漏了實作會編譯失敗；命令面板的標題與命令列的短名稱在同一檔的 `PRESETS`。
  新增命令時同步加進 `zing_core::cmdbar` 的選單（或確認已在其中；設定裡已有的不重複放進「⋯」，見 `MORE_MENU` 的註解）；
  不能用時在 `App::cmd_disabled` 回傳原因（按鈕變灰、提示顯示原因）。圖示按鈕都要有提示（`tooltip.rs`）。
  下拉選單用 `menu.rs`（D2D 自繪、跟著主題；項目比視窗高時以滾輪、方向鍵捲動）。命令列可只用鍵盤操作（F10，`App::bar_focus`、`cmdbar_key`），新的按鈕種類
  也要能用鍵盤啟動。右側面板（設定、主題、自訂命令列、快速鍵）是 `App::side` 一個欄位（`sidepanel.rs`），一次只開一個；
  宿主只經過 `side_hit`／`side_click`／`side_wheel`／`side_escape`／`paint_side`，捲動、列的位置、捲到看得見（`side_reveal`，
  冒煙測試也用它找列）、底部按鈕是共用的。新面板加一個 `SidePanel` 變體與這些分派，不要再在 view.rs、input.rs 各接一次。
  鍵盤（`Focus::Side`：開啟面板或按 Tab 進入）：面板只提供一行中可按的目標（`side_targets`，命中與位置），
  ↑↓←→、Home／End、Enter／空白鍵、焦點框都在 sidepanel.rs；改了面板的命中（`*_hit`）就同步改 `*_targets`，
  冒煙測試「每一行的鍵盤目標與滑鼠命中一致」會檢查。
- 檢查新版本與自動更新（`update.rs`，依 zoo-release 的 docs/UPDATE.md、docs/UI.md；版本比較、提示規則、簽章與 sha256 驗證用
  `zoo-update`）：讀最新 Release 的 `latest.json`（`/releases/latest/download/`，不用 GitHub API）。第一個視窗在第一幀之後讀紀錄、
  1 分鐘後第一次自動檢查，之後每小時看一次是否距上次成功檢查滿 24 小時（`TIMER_UPDATE`）；設定 `update.check`（「關於」的
  「自動檢查更新」）關閉時只有手動檢查。主版或次版較新、沒有略過（記 主.次）時，命令列下方顯示橫幅（`App::update_banner`：
  版本說明、略過此版本、更新、✕；下載中、已下載、失敗也在這裡；鍵盤：命令列按 Tab、沒有命令列時 F10），修補版只顯示在「關於」。
  安裝：重新讀 `latest.json`，不降版、下載網址必須是本 repo 的 Release，下載到記憶體後驗證簽章（必須）與 sha256，
  以系統的 tar.exe 解壓縮（只用相對路徑，tar 以 ANSI 字碼頁讀參數），
  先全部複製成程式旁的 `.new`，再把現有的改名成 `.old`（執行中的 exe 只能改名）、`.new` 換上，失敗就還原；下次啟動刪 `.old`。
  重新啟動照一般方式關閉視窗，訊息迴圈結束後才啟動新版（`update::relaunch`）。winhttp.dll 延遲載入（build.rs）。
  隔離模式不連網、不寫檔，冒煙測試以 `update::TEST_LATEST`、`about::TEST_PROJECTS` 代替；連網的測試：
  `cargo test -p zing-app latest_release -- --ignored --nocapture`；下載最新版安裝到暫存資料夾（整條安裝流程）：
  `cargo test -p zing-app install_latest_release -- --ignored --nocapture`。Release 壓縮檔的內容（檔名、平放在最上層）改變時同步修改這裡。
- 設為預設的檔案總管（`defaultapp.rs`）：只寫 `HKCU\Software\Classes`（`Directory`、`Drive` 的預設動作 `zing-explore`
  與其他程式明確指定的 `open`、`explore`（`HANDOFF`，舊版設定的在啟動時補上）、zip 的 `CompressedFolder\shell\open`（`ZIP_OPEN`）、Win+E 的 `CLSID\{52205fd8-…}\shell\opennewwindow`），關閉時只刪自己寫的；在背景執行緒讀寫，啟動時（第一幀之後）
  發現登錄指向的 zing.exe 已不存在就改成目前的位置。隔離模式只在記憶體中切換；單元測試寫在自己的測試機碼下並刪除。
  命令列的資料夾（`zing_core::startup::parse_args`）：`shell:MyComputerFolder` 是「此電腦」，其他 `shell:`、`::{CLSID}`
  直接交給 `explorer.exe`（不能用 ShellExecute 開資料夾，會再轉回 zing）。已有同一個執行檔的 zing 開著時（`instance.rs`：
  依執行檔路徑命名的 mutex；不同位置的 zing 各自執行）以 WM_COPYDATA 轉給它看得見的視窗：有資料夾就開新分頁（`App::open_folder`，已開著就切換過去），
  沒有就開新視窗（`App::new_window_from_outside`，與再次執行 explorer.exe 相同；同一個執行檔不會有第二個 zing 程序），
  第一個 zing 還沒有視窗時最多等 3 秒；隔離模式的視窗拒絕。啟動時的分頁（`startup`：session／new／tabs）在 `zing_core::startup::initial`。
- 「在資料夾中顯示」（`shellwin.rs`）：設為預設的檔案總管時，視窗登記到 ShellWindows（`SHOpenFolderAndSelectItems` 以此
  找視窗、呼叫 `IShellView::SelectItem`；沒有登記時呼叫端卡 20 秒）。目前的資料夾改變時（重繪時比對，與視窗標題相同）
  先取消再以 `RegisterPending`（執行緒用視窗所屬的 UI 執行緒）＋`Register` 重新登記：只呼叫 `OnNavigate` 等待中的呼叫端
  看不到。登記在專用執行緒；COM 物件是 agile 的，其他程序的呼叫在 RPC 執行緒上執行，狀態放在 `Mutex`，結果以
  `Msg::ShellSelect`／`ShellOpen` 送回 UI。在 SendMessage（WM_COPYDATA）的處理中不能呼叫 COM。跨程序的測試：
  `cargo test -p zing-app shell_select_from_other_process -- --ignored --nocapture`（等待時要處理視窗訊息）。
- 執行外部程式一律經 `services::start`／`services::launch`：`Show::HideConsole`（`run`、Lua 的 `run`）時主控台程式以
  CREATE_NO_WINDOW 執行；開啟檔案、網址列輸入維持 `Show::Normal`（與檔案總管相同）。Lua 的 `os.execute`、`io.popen`
  在 prelude 換成不顯示主控台視窗的版本。
- 冒煙測試工具自己的檔案 I/O（建立測試檔、清理）用 `harness_io` 包住：花的時間不算 UI 停頓（測試資料夾可能在慢的硬碟上），
  同一個訊息中被測程式碼的時間照樣監看；檢查階段整段扣除。
- Lua 腳本（`script.rs`、`prelude.lua`）：
  - 腳本只在腳本執行緒執行；UI 只送工作，腳本要求的動作以訊息送回。每次呼叫都要設定時間上限。
  - scripts 資料夾以 `services::watch_dir` 監看，.lua 的名稱、大小、修改時間改變後停 300 ms 自動重新載入（腳本寫的
    zing.log 不算）。「⋯」選單與自訂命令列的「腳本」分組最上方是 `script.reload`（`cmdbar::SCRIPT_RELOAD`）。
  - 腳本命令的標題是 `---` 註解的第一行，命令列按鈕的名稱是 `---@label`（沒有時同標題）：載入後以
    `cmdbar::set_script_labels` 登記，`cmdbar::label_for` 查得到，所以按鈕的 `label` 留空就跟著腳本改。
  - 腳本自己的設定：`setting(key[, value])`，存在程式旁的 `script-settings.toml`（每個腳本一節，節名是呼叫的腳本檔名，
    prelude 以 `debug.getinfo` 取得）；在腳本執行緒讀寫，隔離模式只放記憶體。
  - release 是 `panic = "abort"`，Lua 的錯誤不可穿過 Rust 的堆疊框架：Rust 提供給 Lua 的函式一律經 `script::lua_fn`
    （參數只收 `Value`、不回傳錯誤）；不用 mlua 的 `set_hook`（時間上限在 prelude 用 `debug.sethook`）；Rust 端讀寫表格只用
    `raw_get`／`raw_set`。`clippy.toml` 的 `disallowed-methods` 會擋下違規；冒煙測試的 debug build 用 `debug-abort` profile
    （同為 abort），違規在 debug 冒煙測試就會當掉。
  - 除錯器：傳輸在 `luadebug.rs`（具名管道，只允許目前使用者、拒絕遠端），除錯邏輯（DAP、JSON、中斷點、單步、變數）在
    `debugger.lua`，VS Code 擴充功能在 `tools/vscode-zing-lua`（管道名稱兩邊要一致）。暫停時腳本執行緒只處理除錯訊息，
    其他工作排隊（`Queue`）、縮圖規則直接回答 None。prelude 的鉤子同時負責時間上限與除錯器，`debugger.lua` 呼叫 `stop`
    時不可寫成尾呼叫（`return stop(...)`），否則框架層級會錯。
  - API 的說明只寫在 `zing_core::scriptapi`（命令的在 `zing_core::builtin`）：新增或修改命令、全域函式、prelude 函式時同步更新（並補上翻譯），再以
    `ZING_UPDATE_DOCS=1 cargo test -p zing-core` 重新產生 `docs/lua.md`、`lua.en.md`、`lua.ja.md`（測試會檢查是否最新）；
    `tools/smoke.ps1` 每次先執行 `tools/check-lua-api.ps1`：
    以 Lua Language Server 檢查定義檔、`examples/scripts` 與 `docs/lua.md` 的每個範例，必須沒有任何問題
    （範例必須是合法的 Lua：管線是運算式，不能單獨成為一行）；沒有安裝 LuaLS 時只警告，修改 API 時務必安裝後執行。
  - `examples/scripts` 的每個範例在 `script.rs` 都有單元測試（`example_*`，以真的檔案與外部程式執行）。
- 啟動路徑上不放非必要初始化，能延後的就延後（OLE、拖放在第一幀之後初始化）。
- 第一幀用 WARP 繪製，硬體 GPU 裝置在第一幀呈現後於背景建立再切換；不要在第一幀前碰硬體裝置（驅動初始化約 130 ms，且會鎖住 DXGI）。
- 交換鏈的呈現佇列最多一幀（frame latency waitable object，`gfx.rs`）：WM_PAINT 時交換鏈還不能收新的一幀就不畫
  （`Gfx::ready_or_defer`），訊息迴圈（main.rs）同時等交換鏈與訊息，好了再重畫，UI 執行緒不等垂直同步。
  繪製一律經 `App::frame`（view.rs），前後的工作（樹狀列預先載入、預覽的目標與處理常式視窗、效能量測）都在那裡，新增時只改一處：
  `FrameMode::Defer` 給 WM_PAINT；`FrameMode::Now`（改變大小、切換到硬體 GPU、開選單或輸入框前）會等交換鏈（最多一個更新週期），
  畫好整個視窗後 `ValidateRect`，不再為同一次改變處理 WM_PAINT（啟動時 WM_SIZE 的這一幀就是第一幀）。
  效能測試只量繪製本身（`App::render`），在計時前等交換鏈。
- 分析工具：`--perf-out` 模式的 `phase_*` 時間點、Windows Performance Recorder/Analyzer（ETW）、`criterion`；需要符號時用 `cargo build --profile profiling`。

### 介面準則

- 直接操作：看得到的物件，能對它做事就有右鍵選單（項目是命令，經 `cmd_menu_item`，與「⋯」、命令列一致）；
  有順序的就能直接拖曳排序（分頁、命令列按鈕、我的最愛）；能放檔案的地方（清單的資料夾、樹狀節點、網址列每一層、
  分頁）都接受拖放並標示目標。每個拖曳都有對應的命令（鍵盤、命令面板也做得到）。
- 清單隨時有空白可以點（取消選取、資料夾本身的右鍵選單），而且看得出來是空白：清單每一列左右各留一段
  （`ROW_GUTTER_L`／`ROW_GUTTER_R`，選取與游標停住的底色不畫到那裡）、縮圖格子之間與外圍留間隔（`zing_core::grid`）、
  捲到底時最後一項下方留兩列高（`max_scroll`）。項目的範圍一律經 `App::item_rect`、`Grid::cell`。
- 自繪的選單在視窗被停用（切到別的視窗）時關閉，與 Windows 的選單相同。
- 歡迎畫面與設定的同一個項目用同一種控制項（同一個 `Pref::kind`：開關、下拉選單），例外要寫明原因；
  歡迎畫面的開關按下按鈕才套用，這是唯一的差別。
- 結果顯示在觸發它的地方：設定裡的動作（查詢狀態、檢查更新）結果顯示在那一列，不只在狀態列。
- 從幾個值中選一個，一律用 menu.rs 的下拉選單（控制項下方彈出、可用鍵盤），不在面板內展開成一列列選項。
- 面板與對話方塊底部的按鈕：同一列同高、同寬；確認與取消成對時確認在左、用強調色（Windows 的慣例），
  一個面板最多一個強調色按鈕；還原、編輯設定檔等其他動作放在最左邊。
- 再確認：還原預設（命令列、快速鍵、主題的 ↺）、移除服務、編輯器的完成／儲存、放棄未儲存的修改，一律先經
  `App::confirm`（confirm.rs，視窗中央的卡片，確認在左、取消在右，Enter／Esc）。確認後回到上一層（`leave_side_editor`）。
- 選單的圖示用來區分項目：同一層裡重複的圖示沒有意義（`menu.rs` 開啟時自動拿掉），只放能一眼分辨的。
- 不寫操作說明：怎麼用要從版面看得出來（拖曳把手、「+」、游標停住的提示）。說明文字只留給畫面上看不到的後果
  （會跳出 UAC、會連網、會改登錄、需要重新啟動）。
- 說明不畫在標題下方（灰字）：一律是標題右側的 ⓘ（`info.rs`：`info_rect`／`paint_info`、`Hit::Info`、`App::info_tip`），
  游標停在上面或鍵盤焦點移到那一列（`sync_focus_info`）時以提示顯示；設定頁、歡迎畫面、主題編輯器、批次重新命名都經它，
  新增有說明的面板時也經它。
- 需要系統管理員權限的選項：標題後面寫「（需要 UAC）」（`Pref::needs_uac`／`Pref::title`），每項權限由使用者自己開啟，
  不把多個需要權限的功能綁成一個開關。
- 強調色只表示狀態（選取、開啟的開關、主要按鈕、焦點框、作用中的分頁），不當文字顏色：下拉選單的值用一般文字加「▾」。
  主題可以把強調色改成任何顏色（紅色會像錯誤訊息）。

### 已知的效能缺口（待處理）

- 拖放：路徑在背景解析，但放置目標（Shell 的 IDropTarget）與拖出的資料物件仍在 UI 執行緒從 PIDL 建立（COM 的限制）；
  這一步一般不讀磁碟，網路位置的 Shell 擴充功能若在這裡讀取仍會短暫延遲。放置目標每次拖曳只建立一次
  （冒煙測試確認：來回經過 12 次只建立 2 次，DragOver 約 1.5 ms）。
- 放下：一般檔案（CF_HDROP）的複製／移動交給 `FileOps` 在背景執行，`Drop` 約 1 ms 返回；效果沿用 Shell 在最後一次
  DragOver 決定的（與檔案總管規則相同），移動時以「最佳化移動」回報來源（回傳 DROPEFFECT_NONE、設定 Performed DropEffect）。
  例外（`shell::DropFinish`）：來源支援非同步（`IDataObjectAsyncCapability`）時作業完成才 `EndOperation`；來源在系統的暫存資料夾
  （7-Zip、WinRAR 拖曳時解壓縮到暫存資料夾，`DoDragDrop` 一返回就刪除）時 `Drop` 等作業完成才返回，等待中以
  `window::pump_until` 照常處理訊息（只有拖曳來源的程式在等）。
  右鍵拖曳、建立捷徑、虛擬檔案（非 CF_HDROP）、資源回收筒內的項目仍交給 Shell 的 `Drop`，會在 UI 執行緒同步執行
  （約 120–190 ms），以 `window::exempt_stall()` 排除在卡頓監看外。
- 連續繪製（捲動、拖曳）約 40 幀後，系統把視窗從桌面合成（Composed: Flip）改成獨立翻轉（Hardware: Independent Flip），
  切換時 GPU 停約 30 ms，那一幀的 `Present` 跟著等（PresentMon 查明，見 docs/decisions.md）。這是系統的行為，
  呈現的佇列限制在一幀後已從約 62 ms 降到約 30 ms；閒置後退回桌面合成，下次連續繪製會再發生一次。
  只在視窗沒有被蓋住時發生（被蓋住時系統不切換），所以效能報告有時有、有時沒有。
  `frames_over_8ms` 與結果 JSON 的 `worst_*` 欄位會顯示每次的狀況。

## 專案結構

- `crates/zing-core`：與 UI 無關、可測試的核心（列舉、排序／篩選、命令語言、快速鍵、主題、設定）。
- `crates/zing-app`：Win32 視窗、繪製（`gfx`、`view`）、輸入、Shell 整合（`shell`）、背景服務（`services`）、效能模式（`perf`）、
  索引服務用戶端（`index`）、Lua 腳本（`script`、`prelude.lua`、除錯器 `luadebug`、`debugger.lua`）。
- `crates/zing-index`：NTFS 索引服務 `zing-index.exe`（Windows 服務）。讀取 MFT 建立資料夾大小索引、跟著變更日誌更新，
  經 named pipe（協定在 `zing_core::indexproto`）回答查詢；MFT 解析與索引資料結構在 `zing_core::ntfs`、`zing_core::volindex`，
  以構造的記錄做單元測試與基準測試（`cargo bench -p zing-core --bench core -- ntfs`）。讀取磁碟區需要系統管理員權限，
  冒煙測試無法涵蓋：實機驗證用系統管理員終端機執行 `zing-index --scan C: --verify 資料夾`。
  圖示的原始檔是 `assets/zing.svg`（24 px 以下用 `zing-small.svg`），修改後執行 `pwsh tools/make-icon.ps1` 重新產生 `zing.ico`；
  圖示與版本資訊由 `build.rs` 以 Windows SDK 的 `rc.exe` 編譯進執行檔。
- 資料存放位置：
  - 使用者的設定與習慣放在 `zing.exe` 所在的資料夾（可攜式，重灌系統不受影響）：`config.toml`（設定）、
    `themes\*.toml`（主題）與主題的圖片、`session.toml`（每個視窗的位置與分頁、我的最愛與其順序、命令面板最近使用、置頂的項目）、
    `keys.toml`（快速鍵編輯器寫的按鍵，只含與預設＋config.toml 不同的，見 `zing_core::keyedit`）、
    `toolbar.toml`（命令列的按鈕，「自訂命令列」寫的，見 `zing_core::cmdbar`）、`script-settings.toml`（腳本的 `setting()`）。
    路徑一律經 `settings::app_dir()`。
  - 系統產生、可重建的資料（資料夾大小快取、縮圖快取…）放在 `%LOCALAPPDATA%\zing-explore\`（只屬於這台電腦、不漫遊，
    刪除只需重新計算），不要放在程式旁或 `%APPDATA%`。目前有：`folder-sizes.tsv`（沒有索引時的資料夾大小，見 `sizes.rs`）、
    `folders.tsv`（每個資料夾的檢視設定，最多 5,000 個，見 `views.rs`、`zing_core::folderview`；沒有記錄的用設定的預設 `App::view_for`）、
    `thumbs\`（外部命令產生的縮圖 PNG，上限 256 MB，見 `thumbs.rs`；Windows 的縮圖只放記憶體，所有視窗合計上限 64 MB）、
    `custom-thumbs\`（手動指定的縮圖，檔名是「磁碟區序號-NTFS 檔案 ID」：鍵只在這台電腦有意義，所以不放在程式旁）、
    `nested\`（從壓縮檔裡解出來的壓縮檔，啟動時刪除一天以前的，見 `archive.rs`）、
    `offline\`（網路位置上次看到的資料夾內容，最多 200 個，見 `offline.rs`）、
    `slow-menu-extensions.tsv`（讓右鍵選單變慢的第三方擴充功能，7 天後失效重新量，見 `shellext.rs`）、
    `update.json`（上次成功檢查的時間、當時的最新版、略過的 主.次，`zoo_update::UpdateState`，見 `update.rs`）、
    `projects\`（「關於」頁的作者的其他專案的原始 JSON 與封面，先顯示、超過一天才在背景更新，見 `about.rs`）、
    `update\`（下載中的更新，安裝完成或失敗後刪除）。
  - 索引服務：執行檔安裝時複製到 `%ProgramFiles%\zing-explore\zing-index.exe`（以 LocalSystem 執行的程式不能放在一般使用者
    可修改的位置）；快照（`<磁碟區序號>.zidx`）與 `index.log` 放在服務帳號的 `%LOCALAPPDATA%`，即
    `C:\Windows\System32\config\systemprofile\AppData\Local\zing-explore`（不用 `%ProgramData%`：一般使用者能先建立同名資料夾）。
  - 不要把 `zing.exe` 放在使用者無法寫入的位置（如 Program Files）；開發時從 `target\release` 執行，設定會在
    `cargo clean` 時一起被刪除。

## 已確認的決策

- 語言 Rust；腳本 Lua。
- 預設佈局：單窗格 + 樹狀列；佈局可自訂（樹狀列可移動、關閉、換位置；窗格可增加）。
- 主題系統：可匯入匯出，主題檔只含資料、不含腳本。
- 介面風格：預設「緊湊」（高密度、直角、網址列顯示完整路徑），另內建「Fluent」與「折衷」
  兩種風格的主題（`zing_core::theme::Style`），各有深色與淺色。強調色是圖示的黃色 `#f2c230`。
  風格的差異只透過主題資料（`metrics`、`color`、`chrome`）表達，繪製程式碼不判斷風格名稱。
- 選取（清單、樹狀列、命令面板、終端機）的底色一律是半透明的淡色，不用實心色塊：使用中是圖示黃的淡色、非作用中是文字色的淡色
  （`theme::selection_colors`，所有內建主題同一條規則）；實心的只留給開關、主要按鈕這類控制項。
- 自用為主，但會開源。

## 發布、更新與授權（zoo-release: v2）

發布流程、更新機制、相關 UI 與授權依 https://github.com/zoosewu/zoo-release 的規範：
- commit 使用慣例式提交；推 tag `vX.Y.Z` 發布（docs/RELEASE.md）
- 更新檢查、提示與安裝（docs/UPDATE.md），新版本橫幅與「關於」頁（docs/UI.md）
- 授權依 docs/LICENSING.md：產品 AGPL-3.0-only＋商業授權、函式庫與工具 MIT；加入 GPL／AGPL 的相依套件前先問使用者
- 外部 PR 必須勾選同意 CONTRIBUTING.md 的貢獻授權才能合併；不要合併沒有同意的 PR
- 修改發布、更新或「關於」頁前先讀對應的規範，不要自行偏離；規範不適用時回報使用者
- 使用者說「更新 zoo-release 規範」時：讀 docs/ADOPTION.md 的「變更紀錄」，只做從目前版本到最新版本列出的「專案要做的事」，最後把上面標題的版本號改成最新版

## 作品集（apex-code）

本專案列在 zoosewu 的作品集：https://zoosewu.github.io/apex-code/
- 截圖：依 https://github.com/zoosewu/apex-code/blob/main/docs/SCREENSHOTS.md 放在 `docs/screenshots/`；
  介面有明顯改變時一併更新截圖與 captions.json
- 要顯示「作者的其他專案」時：依 https://github.com/zoosewu/apex-code/blob/main/docs/API.md 讀取 API，不要把清單寫死在本專案
- 截圖以 `pwsh tools/screenshots.ps1` 重新產生（繁中、英文各五張，1280×800）：示範資料以 `subst` 掛成磁碟機，
  zing 以冒煙測試的 `--smoke-showcase` 模式（`smoke/showcase.rs`）操作並截圖，不動真實游標。
  示範資料的名稱兩邊要一致；新增或更換截圖時同步修改兩邊與 captions（在 screenshots.ps1）。
