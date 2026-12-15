# memwarden 接手文件

最後更新：2026-12-15 · 版本 0.2.0

開發進度與下一步請見 [PLAN.md](PLAN.md)。

**目前狀態（2026-11-01）**：M0–M5、M8（記憶體成長追蹤，夜間與白天兩次實機觀察）完成；
M6（瀏覽器擴充功能）、M7（關閉建議、分頁檔資訊）程式完成，部分實機驗證待做（PLAN.md 7.10、8.9）。
M2.4 歷史圖範圍切換已在發佈版實際視窗確認。
**目前進行 M9 發佈**（PLAN.md 第 10 節）：CI、圖示、打包、README 已完成，
repo 已公開於 https://github.com/yuuchilyann/memwarden ，CI 通過。

**下一步**（依序）：

1. memwarden 自身占用（介紹網頁前要處理，目標 160 MB，目前穩定在約 182 MB）：白天的持續增加已查明是外部
   UI Automation 讀取（第 8 節）。螢幕鎖定時一次性約 +30 MB 疑為驅動程式造成，延後到發佈前量測時再檢查（PLAN.md 第 13 節）。
   M8 已完成夜間與白天兩次觀察，門檻數值不需調整。
2. 第一次 Release（做法見 3.1）：`v0.1.0` 標籤已推送，CI 已建立草稿並檢查過檔案（PLAN.md 10.5），
   等擁有者在 GitHub 發佈。
3. 其餘實機驗證：M6 Edge／多設定檔／memwarden 中途關閉（PLAN.md 7.10），
   M7 有視窗程式的關閉結果、記事本未存檔、以系統管理員執行的程式（PLAN.md 8.9）。

## 1. 專案概要

Windows 記憶體儀表板（Rust + egui）。定位是「看懂記憶體被誰吃掉、哪些做法真的有用」，不是一鍵清理：
分清楚實體記憶體與認可記憶體（Commit），找出閒置的應用程式，並只在使用者觸發時：

- 降低記憶體優先權（M4）、修剪工作集（M5）：都可還原，但不會降低 Commit；
- 透過瀏覽器擴充功能丟棄閒置分頁（M6）：會降低 Commit；
- 關閉閒置很久的大型程式（M7）：等同按視窗的 X，逐一確認，這是唯一無法還原的操作；
- 持續成長的程式（M8）：提示重新開啟約可降低多少，沿用 M7 的關閉流程，不自動重新開啟。

不會暫停或強制結束任何程序。分頁檔設定只讀取，調整交給 Windows 的「效能選項」。

## 2. 環境

| 項目 | 版本 / 說明 |
|---|---|
| 作業系統 | Windows 10 以上（開發機：Windows 11 Pro） |
| Rust | 1.99（edition 2024） |
| 主要套件 | `eframe`/`egui` 0.37、`egui_plot` 0.38、`egui_extras` 0.37、`windows` 0.62、`rust-i18n` 4、`serde_json` 1 |
| Git 作者 | `見未亞由 <yuuchilyann@hotmail.com>`（已由專案擁有者同意公開） |
| GitHub | https://github.com/yuuchilyann/memwarden（公開，`master` 分支；`gh` 已登入 `yuuchilyann`） |
| 授權 | `MIT OR Apache-2.0`（使用者二選一）。兩者都不授予商標權，名稱與圖示需另行保護 |

**Git 注意**：`E:\memwarden\.git` 的擁有者是 Administrators，一般使用者執行 git 會出現 `dubious ownership`。
不要改全域設定，用 `git -c safe.directory=E:/memwarden ...`；`gh` 會在內部呼叫 git，改用環境變數：

```bash
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0=E:/memwarden
```

## 3. 建置與執行

Cargo workspace：根目錄是 memwarden，`host/` 是 Native Messaging host（`memwarden-host.exe`）。
`default-members` 包含兩者，所以 `cargo build`／`cargo test` 會一起建置與測試。

```powershell
cargo build                     # 偵錯版，會顯示主控台
cargo build --release           # 發佈版，無主控台視窗（LTO，約 4–7 分鐘）
.\target\release\memwarden.exe
.\scripts\package.ps1           # 建置發佈版並打包 dist\memwarden-<版本>-windows-x64.zip（含 .sha256）
$env:MEMWARDEN_LANG = "ja"; cargo run   # 強制指定語言（zh-TW / en / ja / ko）
```

以系統管理員身分執行可讀取全部程序；否則受保護程序（例如防毒軟體）會被計入「無法讀取」。
例外是虛擬機程序（`vmmem`、`vmwp.exe`、`vmms.exe`、`wslservice.exe` 等）：打不開時改從系統程序清單讀數字，仍會顯示。

### 3.1 發佈流程

1. 把 `Cargo.toml` 與 `extension/manifest.json` 的版本改成新版本並提交（`package.ps1` 只檢查 `Cargo.toml`）。
2. 本機先跑 `.\scripts\package.ps1` 確認 zip 內容。
3. `git tag v<版本>`、`git push origin v<版本>`：`release.yml` 建置、打包並建立**草稿** Release。
4. 由擁有者在 GitHub 檢查草稿（檔案、說明）後按發佈。發佈是對外動作，不要自行發佈。

發佈檔一律由 CI 建置，不要上傳本機建置的執行檔：Rust 會把相依套件原始碼的絕對路徑寫進執行檔，
本機建置會帶出開發者的使用者路徑（`C:\Users\<名稱>\.cargo\...`）。

瀏覽器擴充功能（M6）的安裝：

1. 在 memwarden 標題列勾選「瀏覽器整合」（寫入 HKCU 登錄與 `%LOCALAPPDATA%\memwarden\com.memwarden.host.json`，
   取消勾選即全部刪除）。`memwarden-host.exe` 必須和 memwarden.exe 在同一個資料夾，`cargo build` 會一起產生。
2. 到 `chrome://extensions`（或 `edge://extensions`）開啟開發人員模式，「載入未封裝項目」選 `extension\`，
   確認 ID 是 `jmngjfeoiaihgaabjklldhfmnaejnkga`。

**注意**：Claude desktop app 是 MSIX 套件，從它（包含它的終端機面板）啟動的程式寫入 `HKCU\Software` 與
`%LOCALAPPDATA%` 會被虛擬化，瀏覽器看不到，擴充功能會一直顯示「請在 memwarden 開啟瀏覽器整合」
（錯誤訊息 `Specified native messaging host not found`）。要測試瀏覽器整合時，memwarden 請從一般終端機啟動。

## 4. 架構

```
sampler 執行緒（每 2 秒）                       UI 執行緒（eframe）
  system::query()                ─┐              App::ui()
  Collector::list()  → procs      │                drain_samples() → history
  classify::group(procs) → apps   ├ Samples ────▶ header / kpi_row / composition_card / history_card
  Tracker::update(procs, apps,    │                top_card / apps_card（篩選、類別、狀態）
                  foreground)     │              update_close()：每次新取樣後
  growth::Tracker::update(apps)   │
  pagefile::query()               │                close::blocker / Closing::poll（在 UI 執行緒）
  PageCounters::read()            │                PoolView::show(snap.pool, snap.uptime)
  composition::compose(           │
    classify::residents(procs), …)│
  每 60 秒（啟動時立即）：        │
    pooltag::Reader::read()       │
    → pooltag::Tracker::update   ─┘  （前 30 名 ∪ 成長前 10 名 ∪ 持續增長前 10 名，Arc 共用到下次讀取；
       每第 5 次讀取記一點趨勢歷史）
  system::uptime()（GetTickCount64）
  journal::Record::build（每次取樣，放進 Snapshot.record）
  Feed::offer：保存紀錄開啟且到期時 ──mpsc──▶ journal 執行緒 append（%LOCALAPPDATA%\memwarden\journal）
```

```
瀏覽器擴充功能 ──stdio── memwarden-host.exe ──named pipe── bridge 執行緒（每條連線一個）
                         （每個瀏覽器設定檔一個）              Bridge::browsers() → apps_card 的分頁列
```

`Collector` 會快取每個程序實例 `(pid, 啟動時間)` 的 Chromium 旗標，命令列只讀一次。
`Tracker` 以程序實例計算 CPU／I/O 增量；新出現的程序第一次沒有基準值，不算活動。
`AppUsage.procs` 帶有每個程序的明細（PID、啟動時間、父 PID、記憶體、CPU；WebView2 程序跟著擁有者），
apps_card 展開某個程式時才用 `proctree` 建樹，表格用 `heterogeneous_rows`（程式列 30 px、程序列 24 px）。
`growth::Tracker` 記錄每個程式每分鐘的私有記憶體最低值（保留 6 小時），只在記憶體中，不寫檔。
`Collector::list` 每次取樣讀一次系統程序清單（`NtQuerySystemInformation(SystemProcessInformation)`），
同一份資料同時提供每個程序（含打不開的）的私有工作集與虛擬機程序的補值。
記憶體組成長條（`composition.rs`）在 sampler 執行緒算好放進 `Snapshot`：
`classify::residents` 依 `group` 的規則把私有工作集歸成程式，`compose` 再加上系統各段，各段總和等於 `phys_total`。

```
UI 執行緒                                   pfnmap 執行緒（使用者按「掃描」時才啟動，同時只有一個）
  composition_card「實體分頁地圖…」            ProfilePrivilege::enable（自己的 token；結束時還原）
  → PfnView（egui 視窗）                       Superfetch 範圍 → 每批 65,536 頁 PFN 查詢
      開啟時讀登錄的 RAM 範圍畫輪廓    ◀─mpsc─   → Accumulator（每批立即併入 64×64 格，不留逐頁資料）
      Running::poll、Progress（原子計數）        系統程序清單（掃描前後各一次）+ 私有來源
      網格畫成一個 Mesh，換資料／模式才重建       → resolve（多種比對取最好）→ classify::app_names → PfnMap
```

實體分頁地圖的結果（`PfnMap`）只放在 `PfnView` 裡，關閉視窗或結束時丟棄，不寫檔、不記錄。

```
UI 執行緒                                   driverscan 執行緒（使用者按「找出可能來源」時才啟動，同時只有一個）
  kpi_row「核心集區」卡片「依驅動程式查看…」    scan_dir(System32\drivers, 表格中的 tag)
  → PoolView（egui 視窗）                        只列 *.sys（不遞迴）→ 每個檔案以 1 MB 區塊比對全部 tag
      表格：snap.pool 的列（依合計／依成長）◀─mpsc─ → 有符合的檔案才讀版本資源（公司、描述）
      Running::poll、Progress（原子計數）            → 每個 tag 最多 3 個檔名 + 總數 + 是否全是 Microsoft
```

`pooltag::Tracker` 記住每個 tag 第一次看到的時間與用量（本機約 4 千個 tag），只在記憶體中。
M13 起它也保留趨勢歷史：每第 5 次讀取（約 5 分鐘）記一點，每個 tag 最多 288 點（24 小時，`VecDeque<u32>`，單位 KB），
只為在某一點達到 1 MB 的 tag 建立（本機 2026-12-15 有 182 個），之後縮小或消失（記 0）仍繼續記。每次記點時以 `classify`（四段最低／最高點）
重算各 tag 的 `Trend`。`TagRow.trend`／`TagRow.history`（`Arc<[u32]>`，到下一點前共用同一份，快照不複製點）與
`PoolTags.history_points`／`history_tags`／`rising` 都標 `#[serde(skip)]`，所以 M11 的紀錄格式不變（`journal.rs` 的
`record_line_is_unchanged` 以 M13 前產生的一行逐字比對）。
`Snapshot.pool` 是 `Result<Arc<PoolTags>, i32>`（錯誤是 NTSTATUS），每 60 秒才換新的一份，之間的取樣共用同一個 `Arc`。
`PoolTags`、`TagRow` 可直接以 serde 序列化（tag 序列化成文字，非可列印位元組與反斜線寫成 `\xNN`），給 M11 的紀錄使用；
`Snapshot.uptime` 是開機後時間（`GetTickCount64`）。驅動程式掃描的結果（`DriverScan`）只放在 `PoolView` 裡，關閉視窗即丟棄。

```
sampler 執行緒（每 2 秒）                     journal 執行緒（啟動時建立，只處理佇列）
  Record::build(Stamp::now(), sys, lists,      Job::Write → append(當天 .jsonl) → clean(30 天前)
    apps, residents, pool, uptime)            Job::DeleteAll → delete_all(.jsonl) → generation + 1
  Feed::offer：開啟時立即一筆（start），  ─▶   結果寫進 Status（筆數、最後時間、錯誤）
    之後每 5 分鐘（interval）                  
UI 執行緒                                    journal-read 執行緒（開啟視窗或重新讀取時）
  標題列「保存紀錄」→ Journal::set_enabled      load_index：每行只解析開頭欄位 → Index
  「紀錄與比較…」→ JournalView                ─▶ group_boots → default_selection
      選一筆 → read_record（只讀那一行）
      compare(當時, Snapshot.record)              journal-tag 執行緒（在 pool tag 區段點一個 tag 時）
      點 pool tag → 曲線視窗              ─────▶   tag_series(dir, tag)：每行只取時間、開機、該 tag 與參考值
        （關閉即丟棄）                     ◀─────   → TagSeries（點、開機分界、壞行數）
  on_exit → Journal::finish（exit，最多等 2 秒）
```

紀錄由 sampler 執行緒產生，不靠 UI 繪製：視窗縮到最小時 eframe 可能不呼叫 `ui()`，但紀錄照常寫入。
比較的「現在」是最新一次取樣的 `Snapshot.record`（同一個建立函式），所以兩邊的欄位與前幾名規則一致。
清單只保留每筆的時間、開機時間、種類與所在行號，選到某一筆才重新讀那一行，一個月約 9 千筆不會整份留在記憶體。

```
UI 執行緒（eframe）                              tray 執行緒（第一次隱藏時建立，之後一直在）
  App::logic（每次喚醒都呼叫，隱藏時也是）        隱藏的最上層視窗（WS_EX_TOOLWINDOW，不顯示）
    drain_samples → history（隱藏時照常）          wndproc：圖示回呼（版本 4）
    close_requested → Gate::close_requested          NIN_SELECT／NIN_KEYSELECT／雙擊 → Event::Open
      Exit：不攔截 → save → on_exit                  WM_CONTEXTMENU → 選單「開啟 memwarden／結束」
      Cancel：CancelClose                            WM_COMMAND → Event::Open／Event::Quit
      Hide：CancelClose + Tray::show（NIM_ADD）     ─mpsc─▶ + ctx.request_repaint()
            + Visible(false)                         TaskbarCreated → 先 NIM_DELETE 再 NIM_ADD（應顯示時）
    Tray::poll：Open → Tray::hide + Visible(true)
                      + Minimized(false) + Focus
                Quit → Gate::quit + Close
  App::ui（只在可見時）：標題列勾選、第一次說明對話框（Modal）
  on_exit → Tray::hide（NIM_DELETE）
```

隱藏時 eframe 不呼叫 `ui()`，但每次 `request_repaint`（sampler 每 2 秒一次、tray 執行緒送出事件時）都會呼叫 `App::logic`，
所以取樣、關閉攔截與圖示事件都在 `logic()` 處理。不過 `logic()` 不保證每次都及時被呼叫（2026-12-15 實測曾在隱藏後停住），
所以 sampler 不再用 mpsc 逐筆送 `Snapshot`：`sampler::Samples` 只保留最新一筆完整快照（約 80 KB，含整份程式清單）
與每次取樣的圖表點（最多 6 小時、10,800 點），`drain_samples` 一次取走。改之前隱藏時快照在佇列堆積，自身私有記憶體每分鐘多約 2.5 MB。圖示只在視窗隱藏時出現；`Shell_NotifyIconW` 從 UI 執行緒與 tray 執行緒
都可能呼叫，以 `Mutex<Shared>`（是否顯示、提示文字）序列化。

```
舊的 memwarden（一般權限）                         新的 memwarden（系統管理員）
  PfnView「以系統管理員身分重新啟動…」／           main()：elevate::parse_after(參數)
  apps_card 同名小按鈕 → ElevateDialog（Modal）       → wait_for_exit(舊實例, 10 秒)
  按「重新啟動」→ Relaunch（背景執行緒）                 系統程序清單確認 PID + 啟動時間 + 映像名稱
    ShellExecuteExW("runas", 自己的 exe,                 open_instance(SYNCHRONIZE) → WaitForSingleObject
                    "--after <pid>:<start>")             （打不開就每 100 ms 看程序清單）
    UAC「否」→ ERROR_CANCELLED → 對話框顯示已取消     → 逾時只印一行警告，照常開啟
    成功 → ViewportCommand::Close                    → eframe::run_native（storage 讀回語言、圖表範圍）
      → on_exit 還原優先權、save 寫入設定 → 結束
```

不交接任何狀態：歷史圖、成長追蹤、閒置計時只在記憶體中，重新開始累積。新實例等舊實例結束才建立視窗，
所以 eframe 設定已寫入、bridge 的 pipe 已釋放（同時有兩個 memwarden 時第二個不顯示，見第 7 節）。

| 檔案 | 職責 |
|---|---|
| `src/main.rs` | 進入點、視窗設定、`rust_i18n::i18n!` 巨集 |
| `src/app.rs` | 儀表板 UI 與狀態（歷史資料、篩選、語言、程序樹展開狀態、各種操作的確認與結果） |
| `src/sampler.rs` | 背景取樣執行緒，避免列舉程序時卡住 UI；每次取樣建立一筆 `journal::Record` 放進 `Snapshot`，到期時交給 journal 執行緒 |
| `src/system.rs` | 系統層級：`GlobalMemoryStatusEx`、`GetPerformanceInfo`、安裝的 RAM（`GetPhysicallyInstalledSystemMemory`）；`PageCounters` 以 PDH 讀已修改／待命／可用分頁清單與常駐分頁集區（英文計數器路徑，一般權限可讀，查詢在 sampler 執行緒開一次） |
| `src/composition.rs` | 記憶體組成長條的分段計算（純邏輯）：前 8 個程式的私有工作集、其他程式、核心、共用與其他（餘數）、已修改、待命、可用；硬體保留 |
| `src/process.rs` | 程序層級原始資料：Toolhelp 列舉、記憶體、CPU 時間、I/O、Session、Chromium `--type=` 偵測、前景程序；每次取樣讀一次 `NtQuerySystemInformation(SystemProcessInformation)` 的系統程序清單：所有程序的私有工作集（`ProcessInfo::private_ws`），以及打不開的虛擬機程序的數字（`parse_process_list` 為純邏輯，`ProcStats::listed` 標示來源） |
| `src/classify.rs` | 依執行檔名分組成「應用程式」、WebView2 歸屬到擁有者、分類（系統／安全／虛擬機／服務／瀏覽器／Web 技術／一般）；`is_virtual_machine` 決定哪些打不開的程序可從系統程序清單補數字；`residents` 以相同規則把所有程序（含打不開的）的私有工作集歸成程式，只給組成長條用 |
| `src/activity.rs` | 跨取樣追蹤 CPU、I/O、前景，判定使用中／不活躍／閒置；也填入每個程序的 CPU |
| `src/pfnlayout.rs` | 實體分頁地圖用的未公開 Superfetch 結構位元組版面（純邏輯，附出處）：記憶體範圍 V1/V2、登錄 `CM_RESOURCE_LIST`（x64 每個描述元 20 位元組）、PFN 查詢請求、`MMPFN_IDENTITY` 位元欄位、私有來源 |
| `src/pfngrid.rs` | 實體分頁地圖的純邏輯：分頁歸類（六類用途 + 未讀取 + 位址空洞）、分批併入 64×64 格（每格各用途頁數與各程式頁數）、擁有者鍵值比對（多種方式計分取最好，`MIN_COVERAGE` 90%）、依程式名稱合併、單一程式的分布與固定色階 |
| `src/pfnmap.rs` | 實體分頁地圖的掃描（唯讀，背景執行緒）：唯一啟用 `SeProfileSingleProcessPrivilege`（自己的 token，只在掃描期間）與使用 Superfetch 查詢的模組；登錄 RAM 範圍（一般權限）；是否以系統管理員執行 |
| `src/pfnview.rs` | 實體分頁地圖視窗（egui `Window`）：一般權限畫登錄輪廓；掃描按鈕與進度；用途／單一程式兩種檢視；滑鼠停留顯示位址與前 5 名；`MEMWARDEN_PFNMAP_VERIFY` 只供驗證腳本使用 |
| `src/elevate.rs` | 以系統管理員身分重新啟動：唯一會啟動程式的模組（只有 memwarden 自己的執行檔、`runas`、使用者在對話框確認後）；`--after <pid>:<start>` 參數解析（未知參數忽略、格式錯誤不採用）；新實例啟動時等待舊實例結束（只等同一映像名稱的那個實例，逾時照常開啟）；UAC 取消與其他錯誤回報給對話框 |
| `src/pooltag.rs` | 核心集區依 pool tag（唯讀）：`NtQuerySystemInformation(SystemPoolTagInformation = 22)`（一般權限，緩衝區不足依回傳長度重試）、x64 結構解析（純函式）、每個 tag 自 memwarden 第一次看到後的變化與平均每小時速率（滿 30 分鐘才有）、前 30 名 ∪ 成長前 10 名 ∪ 持續增長前 10 名；`Tag` 以文字序列化。M13：趨勢歷史（5 分鐘一點、24 小時、≥ 1 MB 的 tag，只在記憶體）、趨勢判定 `classify`（純函式）；`MEMWARDEN_POOLTAG_VERIFY` 的 `history` 以合成歷史填滿（`verify_series`，`smNp` 用 12-14/15 的實際序列） |
| `src/driverscan.rs` | 找出 pool tag 的可能來源（唯讀，背景執行緒，使用者按下才執行，同時只有一個）：讀 `%SystemRoot%\System32\drivers\*.sys`（不遞迴）比對位元組、`GetFileVersionInfoW`／`VerQueryValueW` 讀公司與描述；每個 tag 最多 3 個檔名（其他公司優先）、總數、是否全是 Microsoft |
| `src/journal.rs` | 記憶體紀錄（M11）：唯一寫紀錄檔的模組。M13 的 `tag_series` 只讀：從全部紀錄取出單一 tag 的時間、開機分組、大小與參考值（Memory Compression、非分頁／分頁集區）。紀錄格式第 1 版（`Record`，只有數字、程式名稱與類別、pool tag）、本機時間與開機時間（`GetLocalTime`／`GetSystemTime` 算 UTC 位移，日期換算為純函式）、`append`（換行修補）、`clean`（只刪 `YYYY-MM-DD.jsonl` 且 30 天以上）、`delete_all`（資料夾內 `.jsonl`）、`load_index`（壞行略過並計數）、`group_boots`、`default_selection`、差異與摘要；`Journal`（開關與寫入執行緒）、`Feed`（sampler 端的到期判定）；`MEMWARDEN_JOURNAL_DIR` 只供驗證使用 |
| `src/tray.rs` | 關閉時縮到通知區域（M12）：唯一呼叫 `Shell_NotifyIconW` 的模組。自己執行緒上的隱藏視窗接收圖示回呼與 `TaskbarCreated`，事件經 channel 交給 UI；memwarden 自己的圖示（資源 1，測試版沒有時用系統預設）、提示文字、右鍵選單；`Gate`：按 X 時結束／取消／隱藏與第一次說明的純邏輯 |
| `src/journalview.rs` | 「紀錄與比較」視窗（egui `Window`）：狀態列、依開機分組的清單（新的在上，記錄清單用 `show_rows`）、當時／現在／差異的摘要一行與四個區段（系統、核心集區、程式、pool tag）、刪除全部紀錄的確認（`Modal`）；M13：pool tag 區段點 tag 名稱開啟跨天曲線視窗（背景讀取，Painter 畫雙軸、開機分界、空白點、可切換參考線，關閉即丟棄）；`MEMWARDEN_JOURNAL_VERIFY` 只供驗證截圖使用 |
| `src/poolview.rs` | 「核心集區依驅動程式」視窗（egui `Window`）：摘要（開機後時間、非分頁／分頁合計、tag 數、觀察時間）與趨勢摘要一句、依合計／依成長／依趨勢排序、掃描按鈕與進度、表格（含平均每小時與趨勢欄：Painter 畫的 80 × 16 小圖與判定，懸停 320 × 120 大圖與說明）與 ⓘ 說明；`MEMWARDEN_POOLTAG_VERIFY` 只供驗證截圖使用 |
| `src/proctree.rs` | 程式內的程序樹：依 parent PID 建樹（父程序不在同一程式、PID 被重用或指向自己時為根，防循環），攤平成可見列與樹線資訊（純邏輯） |
| `src/priority.rs` | `Governor`：降低／還原記憶體優先權、自動還原、當機還原紀錄檔（M4） |
| `src/trim.rs` | 修剪長時間閒置程式的工作集，在背景執行緒進行並回報實際移出量（M5） |
| `src/close.rs` | 關閉建議：判定建議關閉的程式、對其最上層視窗送 `WM_CLOSE`、追蹤結果（M7） |
| `src/growth.rs` | 記憶體成長追蹤：每分鐘私有記憶體底線、重新啟動判定、持續成長判定（M8，唯讀） |
| `src/history.rs` | 歷史圖資料：最近 10 分鐘每次取樣、6 小時內每分鐘的最高值；圖表範圍（10 分／1 小時／6 小時） |
| `src/pagefile.rs` | 分頁檔設定與大小（唯讀）、系統管理時的最大值、開啟 Windows「效能選項」（M7） |
| `src/audio.rs` | Core Audio：找出有作用中播放／錄音工作階段的程序（M5） |
| `src/integration.rs` | 「瀏覽器整合」開關：寫入／刪除 host 資訊清單與 HKCU 的 Native Messaging 機碼（M6） |
| `src/bridge.rs` | 瀏覽器擴充功能的 pipe 伺服器：依 client PID 判定瀏覽器、加總各設定檔的分頁數、轉送使用者觸發的丟棄請求（M6） |
| `host/src/main.rs` | `memwarden-host.exe`：在擴充功能的 stdio 與 memwarden 的 pipe 之間轉送訊框，不解析內容 |
| `host/src/frame.rs` | 訊框格式（4 位元組長度 + JSON，上限 64 KB），host 與 bridge 共用 |
| `host/src/pipe.rs` | named pipe 兩端（overlapped I/O）、只限目前使用者的 DACL |
| `host/src/browser.rs` | 從 PID 沿父程序往上找出 Chrome／Edge 瀏覽器程序 |
| `extension/manifest.json` | Chrome MV3 擴充功能；`key` 讓未封裝載入時 ID 固定為 `jmngjfeoiaihgaabjklldhfmnaejnkga` |
| `extension/tabs.js` | 可丟棄候選判定、分頁計數、丟棄（service worker 與彈出視窗共用） |
| `extension/background.js` | service worker：維持 Native Messaging 連線、回報計數、執行 memwarden 送來的丟棄請求 |
| `extension/icons/` | 擴充功能圖示（由 `scripts/make-icon.py` 產生） |
| `extension/popup.*` | 彈出視窗：連線狀態、閒置門檻、分頁清單、逐一丟棄與「丟棄閒置分頁」（需確認） |
| `extension/_locales/*/messages.json` | 擴充功能的四語系文字 |
| `extension/tests/` | node 測試（打包時排除） |
| `src/theme.rs` | 深色主題配色、依語言載入 Windows 系統字型 |
| `src/i18n.rs` | 語言列舉、偵測 Windows 顯示語言 |
| `locales/*.yml` | 介面文字（每語言一檔，缺字回退英文） |
| `scripts/capture-window.ps1` | 擷取 memwarden 視窗截圖（驗證 UI 用） |
| `scripts/verify-pfnmap.ps1` | 實體分頁地圖驗證：每個畫面以環境變數各啟動一次 memwarden、等標題出現預期狀態後擷圖，再只停止它；`-Scan` 需要系統管理員，`-DryRun` 一般權限跑流程 |
| `scripts/verify-tray.ps1` | 關閉時縮到通知區域驗證（不用滑鼠）：自己啟動 memwarden（已有 memwarden 在執行時拒絕），以 `WM_CLOSE` 與對圖示視窗 `PostMessage` 模擬按 X、點圖示、`TaskbarCreated`、選單「結束」，量測隱藏時 CPU 與私有記憶體，等一筆 5 分鐘紀錄，擷取說明對話框四語系；紀錄寫暫存資料夾，只停止自己啟動的程序 |
| `scripts/verify-pfnmap-admin.ps1` | 在系統管理員 PowerShell 執行上面的腳本加 `-Scan`（使用者執行；Claude 無法按 UAC） |
| `scripts/package.ps1` | 建置發佈版並打包 zip（CI 的 release workflow 也用它）；標籤版本須等於 `Cargo.toml` |
| `scripts/make-icon.py` | 繪製圖示（Python + Pillow），只在修改圖示時執行，產物已提交 |
| `scripts/growth-logger.ps1` | M8 觀察用：每 15 秒讀 `Win32_Process`（不讀命令列），每分鐘把各程式私有記憶體最低值寫入 `reports\growth-log.csv` |
| `scripts/replay-growth.py` | 以 `growth.rs` 的規則重播上面的記錄，比較多組門檻（只用 Python 標準函式庫；常數與排除清單需和 `growth.rs`、`classify.rs` 同步） |
| `assets/` | `memwarden.ico`（執行檔）、`icon-256.png`（視窗） |
| `build.rs` | 把圖示與版本資訊嵌入 memwarden.exe（`embed-resource`） |
| `.github/workflows/` | `ci.yml`：build、clippy（`-D warnings`）、test、擴充功能測試；`release.yml`：推送 `v*` 標籤時建立草稿 Release |

## 5. 開發慣例

- **寫入界線**：會改變其他程序的操作只能放在 `priority.rs`（優先權）與 `trim.rs`（修剪），只能由使用者觸發，
  且不得留下無法還原的狀態。開啟程序一律經 `process::open_instance`（檢查 PID + 啟動時間）。其他模組開啟程序只能用 `PROCESS_QUERY_LIMITED_INFORMATION`。
  `process.rs` 的 `NtQuerySystemInformation(SystemProcessInformation)` 是唯讀查詢，不開啟程序，用來補虛擬機程序的數字，
  並讀取所有程序的私有工作集給組成長條。打不開的程序只貢獻這個數字，不會出現在應用程式表格，也不會有操作按鈕。
  `system.rs` 的 PDH 查詢只讀 `\Memory\*` 計數器。
  `App::apply` 套用降低優先權、修剪、關閉前會再檢查程式的類別（關閉只限一般應用程式與 Web 技術應用），`Governor::lower` 也拒絕非閒置候選的類別，
  所以系統、安全、虛擬機、服務類別的程序不會被開啟。
  `Governor` 由 UI 與取樣執行緒共用（`Arc<Mutex<_>>`）；UI 的操作先收集成 `Action`，畫面繪製完再套用。
  `bridge.rs` 不直接改變任何程序，只在使用者按下按鈕時請擴充功能丟棄閒置分頁，實際丟棄由瀏覽器執行。
  `close.rs` 只在使用者確認關閉某個程式後，對它可見的最上層視窗送 `WM_CLOSE`（等同按 X），
  不結束程序、不開啟具寫入權限的程序控制代碼。這是唯一無法還原的操作，所以只能逐一確認，不做批次或自動關閉。
  `pagefile.rs` 只讀分頁檔設定，不修改；「調整分頁檔…」只開啟 Windows 的「效能選項」，由使用者自己在那裡設定。
  `pfnmap.rs` 是唯一啟用 `SeProfileSingleProcessPrivilege` 的地方：只在使用者按「掃描」後的背景執行緒中，對 memwarden 自己的
  token 啟用，掃描結束就還原成原本的狀態。它也是唯一使用未公開 `SystemSuperfetchInformation` 的模組，只用三個查詢類別
  （記憶體範圍、PFN 查詢、私有來源）；不呼叫 `NtSetSystemInformation` 或任何記憶體清單命令、不開啟其他程序、不啟用
  `SeDebugPrivilege`。擁有者只用系統程序清單（掃描前後各讀一次，只有映像檔名稱）與私有來源比對，不讀命令列。
  `elevate.rs` 是唯一啟動程式的模組：只在使用者於「以系統管理員身分重新啟動」對話框按「重新啟動」後，以 `ShellExecuteExW`
  的 `runas` 啟動 memwarden 自己的執行檔（`current_exe`），只傳 `--after <pid>:<start>`（自己的 PID 與啟動時間），
  不啟動其他程式、不讀其他程序的命令列、不轉交環境變數。新實例只等待同一映像名稱且 PID + 啟動時間相符的舊實例，
  經 `process::open_instance` 以 `SYNCHRONIZE` 開啟（打不開時改看系統程序清單），最多 10 秒。
  成功後舊實例以 `ViewportCommand::Close` 走正常結束流程（`on_exit` 還原降低的優先權、`save` 寫入設定），不直接 `process::exit`。
  `pooltag.rs` 只以 `NtQuerySystemInformation(SystemPoolTagInformation)` 讀取 pool tag 的用量（一般權限、唯讀，sampler 每 60 秒一次）；
  `driverscan.rs` 只在使用者按「找出可能來源」後，在背景執行緒以一般檔案讀取開啟 `System32\drivers` 裡的 `.sys` 檔，
  並以 `GetFileVersionInfoW`（以資料方式對應檔案）讀版本資源。兩者都不載入、卸載、修改任何驅動程式或服務，不開啟其他程序，
  不需要也不要求系統管理員；memwarden 無法釋放核心集區，介面只指出可能來源。
  `journal.rs` 是唯一寫紀錄檔的模組：只在使用者勾選「保存紀錄」（預設關閉，存在 eframe storage 的 `journal` 鍵）後，
  在自己的執行緒把紀錄附加到 `%LOCALAPPDATA%\memwarden\journal\YYYY-MM-DD.jsonl`，寫入時只刪除同一資料夾中 30 天以上的
  `YYYY-MM-DD.jsonl`；「刪除全部紀錄…」經確認後刪除資料夾內的 `.jsonl`（資料夾空了就一併刪除）。不讀寫其他位置的檔案。
  `tray.rs` 是唯一呼叫 `Shell_NotifyIconW` 的模組：只有使用者勾選「關閉時縮到通知區域」（預設關閉，eframe storage 的 `close_to_tray`，
  第一次說明是否看過記在 `tray_hinted`）後按 X，才建立自己的隱藏視窗並加入 memwarden 自己的圖示，叫回或結束時移除。
  不碰其他程序、不寫登錄、不寫檔；以系統管理員執行時只對自己的視窗以 `ChangeWindowMessageFilterEx` 放行圖示回呼與
  `TaskbarCreated` 兩個訊息。圖示選單的「結束」與說明對話框的「結束 memwarden」走正常結束流程（`ViewportCommand::Close`
  且這次不攔截，`on_exit` 照常寫結束紀錄、還原優先權）；「以系統管理員身分重新啟動」也先 `Gate::quit` 再關閉。
- **i18n**：使用者看得到的字串一律加入四個 `locales/*.yml`，用 `t!("key", name = value)`。
  鍵名用「區塊.項目」（例如 `kpi.commit.title`）。
  翻譯在編譯期內嵌，**只改 `.yml` 不會觸發重新編譯**，介面會顯示鍵名；改完先 `touch src/main.rs`
  （PowerShell：`(Get-Item src\main.rs).LastWriteTime = Get-Date`）再建置。
  瀏覽器擴充功能（M6）使用 Chrome 規定的 `extension/_locales/*/messages.json`，同樣四種語言、鍵必須一致。
- **隱私**：
  - 程序命令列只在記憶體中解析必要旗標（例如 Chromium 的 `--type=`），不得顯示、記錄或寫入檔案。
  - 截圖會含本機程序名稱，不要提交到 repo（`/screenshots/` 已被忽略）。
  - 程式不得連網。擴充功能 ↔ host ↔ memwarden 只走本機 stdio 與 named pipe
    （pipe 只允許目前使用者、拒絕遠端連線）。
  - 分頁的 URL、標題只留在擴充功能內；memwarden 只收到分頁計數。擴充功能不載入 favicon（會連網）。
  - 登錄只由 `integration.rs` 在使用者勾選「瀏覽器整合」時寫入 HKCU 的兩個 Native Messaging 機碼，取消勾選即刪除；
    其他模組與 host 都不寫登錄。
  - 實體分頁地圖的掃描結果只在記憶體中，關閉視窗或結束時丟棄，不寫檔、不記錄；程序名稱只顯示在畫面上。
  - pool tag 的起始值、趨勢歷史與驅動程式掃描結果同樣只在記憶體中（掃描結果關閉視窗即丟棄），不寫檔、不記錄。
    單一 tag 的跨天曲線只讀紀錄檔，結果在曲線視窗或紀錄視窗關閉時丟棄。
  - 本機只寫入四類檔案：UI 設定（`%APPDATA%\memwarden`，由 eframe 管理）、啟用瀏覽器整合時的
    host 資訊清單（`%LOCALAPPDATA%\memwarden\com.memwarden.host.json`）、還原紀錄檔
    （`%LOCALAPPDATA%\memwarden\lowered-priorities.txt`，只有數字，沒有降低任何程式時會刪除），
    以及使用者勾選「保存紀錄」時的記憶體紀錄（`%LOCALAPPDATA%\memwarden\journal\YYYY-MM-DD.jsonl`，每天一檔、保留 30 天）。
  - 記憶體紀錄是 memwarden 唯一保存程式名稱的地方，所以預設關閉、取消勾選即停止寫入、可一鍵刪除。每筆只有：版本、種類
    （start／interval／exit）、時間與開機時間（UTC 秒數與本機時間文字）、開機後秒數、實體總量／可用、Commit／上限、
    分頁集區（總量與常駐）／非分頁集區、待命／已修改／空閒、Memory Compression 私有工作集、所有程式私有工作集合計、
    前 15 名程式（執行檔名稱、類別代碼、私有記憶體、私有工作集）、前 20 名 pool tag（tag、分頁、非分頁）。
    **不寫**命令列、PID、啟動時間、視窗標題、分頁網址與標題、使用者名稱或路徑（程式名稱若含路徑分隔字元只留最後一段）；
    `journal.rs` 的 `builds_records_without_identifying_details` 測試檢查允許的欄位。一筆約 2.7 KB（本機實測），一天約 290 筆、約 0.8 MB。
- **平台程式碼**：Windows API 呼叫集中在 `system.rs`、`process.rs`（及 M3 新增模組）與 `host/src/`，UI 不直接呼叫 Win32。
- **字型**：不打包字型檔，執行時讀取 `C:\Windows\Fonts`。
- **自身占用**：新增功能後用發佈版量測 memwarden 的私有記憶體，目標 < 160 MB（2026-12-13 M11：關閉 136.3 MB、開啟 136.7 MB、開啟並開著紀錄視窗 137.3 MB，各啟動 75 秒；M12：可見 135.2 MB、CPU 2.9%（單核心），縮到通知區域後 143.2 MB、2.3%；2026-12-15 M13：M13 前 135.6 MB、M13 136.8 MB、開核心集區視窗並填滿 24 小時趨勢 139.7 MB，逐次差異約 ±2 MB）。

## 6. egui 0.37 API 注意事項

網路上多數範例是舊版 API，以下是本專案已踩過的差異：

| 舊版 | 0.37 |
|---|---|
| `fn update(&mut self, ctx, frame)` | `fn ui(&mut self, ui: &mut Ui, frame)` |
| `TopBottomPanel::top(..).show(ctx, ..)` | `Panel::top(..).show(ui, ..)` |
| `CentralPanel::default().show(ctx, ..)` | `CentralPanel::default().show(ui, ..)` |
| `ctx.style_mut(..)` | `ctx.style_mut_of(Theme::Dark, ..)` |
| `Frame::none()`、`Rounding` | `Frame::new()`、`CornerRadius`（整數） |
| `Line::new(points)` | `Line::new(name, points)` |
| `ui.id()` | `ui.scope_id()`（`id()` 已棄用）。**並排的子 Ui（例如 `ui.columns` 的各欄）共用同一個 scope**，
  自訂互動 ID 要再加上可區分的鹽值（例如卡片標題），否則 ID 重複、只有最後一個有效 |

eframe 必須維持 `default-features = false` 並啟用 `glow`；預設的 `wgpu` 會讓自身記憶體升到約 420 MB。

## 7. 驗證方式

1. `cargo build` 和 `cargo test` 都必須沒有錯誤與警告（目前 memwarden 152 項 + host 10 項，另有 7 項 `#[ignore]` 實機診斷），
   `cargo clippy --all-targets -- -D warnings` 也要通過（CI 會檢查）。
   CI 上略過需要互動式桌面的 `closes_a_real_window`，所以 `close.rs` 的視窗測試只在本機執行。
   純邏輯：`classify.rs` 分類與 WebView2 歸屬（含 `residents`）、`process.rs` 系統程序清單解析與虛擬機程序補值、
   `composition.rs` 前 N 名加「其他」、負餘數夾成 0、總和等於總量、無計數器時的合併段、`proctree.rs` 程序樹、`activity.rs` 狀態轉換、`bridge.rs` 訊息處理、
   `close.rs` 建議條件與結果判定、`pagefile.rs` 設定解析與最大值、`growth.rs` 底線彙總與成長判定、
   `pfnlayout.rs` Superfetch 結構與登錄 `CM_RESOURCE_LIST`（本機實際值）、`pfngrid.rs` 分頁歸類、格子彙總、擁有者比對、色階、
   `pfnview.rs` 數字格式與 4,096 格的 Mesh 建立耗時、`elevate.rs` 的 `--after` 解析與輪詢等待（逾時、結束、清單讀不到）、
   `pooltag.rs` 合成位元組解析（多筆、空清單、長度不足與溢位的筆數）、tag 文字往返與序列化、變化與速率（30 分鐘門檻）、前 N 名聯集、
   `pooltag.rs` 的趨勢（M13）：17.3 的驗收序列（`smNp` 實際序列 → 上下波動、線性上升加雜訊與階梯 → 持續增長、固定值與小幅雜訊 → 持平、
   下降與消失記 0 → 減少、不足 24 點 → 資料不足、來回擺動 → 上下波動）、5 分鐘取點、288 點上限、1 MB 門檻、tag 消失記 0、快照間共用同一份點、
   持續增長的 tag 一律列入、驗證用合成歷史；`journal.rs` 的 `record_line_is_unchanged`（M11 紀錄一行逐字相同）與 `tag_series`（多天、兩次開機、
   空白點、壞行與其他版本計數、不改檔案），`poolview.rs` 小圖縱軸下限、降取樣與依趨勢排序。
   `driverscan.rs` 跨 1 MB 區塊邊界的比對、暫存目錄假 .sys 檔（多 tag、上限 3 個、不讀子資料夾與其他副檔名、無版本資源）、
   「Windows 元件」判定與排序、實際讀 `ntfs.sys` 的版本資源，`poolview.rs` 大小／正負號／時間格式。
   `journal.rs` 日期換算與檔名判定、紀錄的欄位限制與序列化往返、附加（含被截斷的上一行）與 30 天清理（暫存目錄、假日期）、
   壞行與其他版本略過計數、依開機分組（時鐘微調、開機後時間倒退）與「上一次開機最後一筆」、程式與 tag 聯集的差異排序與摘要、
   `Feed` 的開啟／5 分鐘／結束三種紀錄（暫存目錄），`journalview.rs` 時間文字截短。
   `tray.rs` 的 `Gate`（未勾選、第一次說明、說明被關掉、隱藏中再收到關閉、從選單或說明結束、取消勾選）、提示文字截斷（不留半個代理對），
   以及實際建立圖示視窗並對它 `PostMessage` 圖示回呼與選單命令（不加入圖示，通知區域不會出現東西）。
   `cargo test tray_icon_on -- --ignored --nocapture` 實際把圖示加入通知區域 5 秒（含一次 `TaskbarCreated` 重新加入）再移除。
   `elevate.rs` 的等待測試以測試執行檔自己再啟動一次當作「舊實例」（同一映像名稱，`MEMWARDEN_TEST_ELEVATE_SLEEP` 讓它睡 30 秒），
   確認逾時、結束後立即返回、不等自己、不等其他映像（`cmd.exe`）的程序。`pfnmap.rs` 的一般測試只讀登錄並確認一般權限下拒絕掃描。
   會呼叫 Win32 的測試只操作測試自己啟動的子程序：`priority.rs`、`trim.rs`（`cmd.exe`），
   `close.rs`（以 PowerShell 開一個縮小的 WinForms 視窗再送 `WM_CLOSE`，測試期間工作列會短暫出現它），
   `integration.rs`（暫時的 `HKCU\Software\memwarden-test-*` 機碼）。
2. 執行 `scripts/capture-window.ps1` 擷取四種語言的截圖並目視檢查：
   ```powershell
   .\scripts\capture-window.ps1 -Exe .\target\debug\memwarden.exe -OutDir .\screenshots -Langs zh-TW,en,ja,ko
   ```
   這個腳本用 `PrintWindow` 只擷取 memwarden 視窗，不會截到其他視窗。
   閒置狀態需要 `-WaitSeconds 370`（5 分鐘以上）；修剪按鈕需要 `-WaitSeconds 970`（15 分鐘以上）；
   關閉建議需要 30 分鐘以上；持續成長需要 120 分鐘以上，且要有程式的底線成長 500 MB 以上、最近兩小時仍在上升。
   已經有另一個 memwarden 在執行時，新開的視窗不會顯示（截圖只有 16×16），先關掉原本的再截圖。
   懸停說明（tooltip）無法用這個腳本驗證，需要在實際視窗上用滑鼠確認。
   要展開程序樹等需要點擊的畫面，可對自己啟動的 memwarden 視窗（依 PID 取 `MainWindowHandle`）`PostMessage`
   `WM_MOUSEMOVE` + `WM_LBUTTONDOWN/UP`（client 座標）；只移動滑鼠並等 2–3 秒也能讓懸停說明出現在截圖中。
   文字輸入要送 `WM_KEYDOWN/UP`（winit 由按鍵產生文字），另外送 `WM_CHAR` 會重複輸入。
3. 核心集區依驅動程式：`cargo test --release pooltag_on -- --ignored --nocapture` 讀 10 次 pool tag 並印出耗時、自身私有記憶體前後、
   前 10 名與 tag 合計對 `GetPerformanceInfo` 的分頁／非分頁集區（同一數量級即通過）；`cargo test --release driverscan_on -- --ignored --nocapture`
   實際掃描 `System32\drivers` 找 `GWGD`、`GVM_` 等並印出耗時。視窗截圖用 `MEMWARDEN_POOLTAG_VERIFY`（逗號分隔：`open` 啟動時開視窗、
   `scan` 再開始掃描、`growth` 依成長排序；視窗固定在 (40, 40)，沒有設定時介面行為不變），截圖放 `reports\pooltag\`：
   ```powershell
   $env:MEMWARDEN_POOLTAG_VERIFY = "scan"; .\scripts\capture-window.ps1 -Exe .\target\debug\memwarden.exe -OutDir .\reports\pooltag -Langs zh-TW,en,ja,ko -WaitSeconds 30; Remove-Item Env:MEMWARDEN_POOLTAG_VERIFY
   ```
   偵錯版掃描約 6–9 秒，`-WaitSeconds` 要留足；每小時速率要 `-WaitSeconds 1900` 以上才會出現。
   趨勢（M13）的旗標：`history` 第一次讀取時以合成歷史填滿（所有 ≥ 1 MB 的 tag 各 288 點，依大小輪流套用持續增長、上下波動、持平、減少、
   階梯、資料不足；`smNp` 用 12-14/15 的實際序列），`trend` 依趨勢排序，`hover=TAG`（大小寫有別）不用滑鼠直接顯示該 tag 的懸停大圖：
   ```powershell
   $env:MEMWARDEN_JOURNAL_DIR = "$env:TEMP\memwarden-m13-journal"; $env:MEMWARDEN_POOLTAG_VERIFY = "history,trend,hover=smNp"
   .\scripts\capture-window.ps1 -Exe .\target\debug\memwarden.exe -OutDir .\reports\pooltag\m13-trend-hover-smNp -Langs zh-TW,en,ja,ko -WaitSeconds 25
   Remove-Item Env:MEMWARDEN_POOLTAG_VERIFY, Env:MEMWARDEN_JOURNAL_DIR
   ```
   **注意**：驗證時一律設 `MEMWARDEN_JOURNAL_DIR`。使用者的 eframe 設定若勾選了「保存紀錄」，偵錯版啟動時會讀到同一份設定，
   沒設資料夾就會把開啟那一筆寫進真正的紀錄（2026-12-15 驗證時因此多寫了 8 筆 start，見 PLAN 17.8）。
   音訊偵測可對真實系統執行診斷：`cargo test audio -- --ignored --nocapture`（印出正在播放／錄音的 PID）。
   虛擬機程序：`cargo test vm_processes -- --ignored --nocapture`（以目前權限印出虛擬機類別各程序的私有記憶體、工作集、
   是否取自系統程序清單，以及「無法讀取」的數量），可和 `Get-Process vmmem*,vmwp,vmcompute,vmms,wslservice` 對照。
   `process.rs` 的 `real_list_matches_get_process_times` 以本程序檢查系統程序清單的啟動時間位置，
   `real_list_private_working_set_matches_memory_counters` 以 `PROCESS_MEMORY_COUNTERS_EX2` 檢查私有工作集的位置（Windows 改版時先看它們）。
   記憶體組成：`cargo test composition_on -- --ignored --nocapture` 印出本機各段數字、每一步的耗時與開啟 PDH 前後的自身私有記憶體；
   `system.rs` 的 `page_lists_fit_in_physical_memory` 實際讀一次計數器。
   組成長條的懸停說明可用第 2 點的 `PostMessage` 作法擷圖，但 memwarden 要由 Claude 的 PowerShell 工具啟動、視窗在前景
   （標題列是藍色）時才會出現；從 Bash 轉呼叫 `powershell` 啟動時視窗不在前景，懸停說明不顯示。
   PowerShell 函式不要取名 `LP`（是 `Out-Printer` 的別名）。
   實體分頁地圖：`cargo test pfnmap_scan -- --ignored --nocapture` 在系統管理員終端機實際掃描一次並印出各用途大小、
   擁有者對應比例與前 10 個程式（一般權限只會失敗在啟動）。視窗驗證用 `scripts\verify-pfnmap.ps1`（一般權限）與
   `scripts\verify-pfnmap-admin.ps1`（系統管理員 PowerShell，由使用者執行），截圖在 `reports\pfnmap\`。
   腳本每個畫面各啟動一次 memwarden（用途、三個格子、前兩名程式的單一程式檢視與一個格子），不需要滑鼠：
   `MEMWARDEN_PFNMAP_VERIFY=open|scan` 讓視窗在啟動時打開（`scan` 再開始掃描）、固定在 (40, 40)、顯示繪製耗時並忽略真正的滑鼠；
   `MEMWARDEN_PFNMAP_VIEW=program[:N]` 掃描完切到第 N 名程式；`MEMWARDEN_PFNMAP_HOVER=col,row` 讓側欄顯示該格，如同滑鼠停留。
   驗證模式下 OS 視窗標題結尾是地圖狀態（例如 `[pfnmap scanned program:0 cell:20,30 autoscan:started]`，不翻譯），
   腳本等到預期狀態才擷圖，逾時就印出看到的標題（可看出環境變數沒傳到、沒有提升權限或掃描錯誤），每個狀態印 OK／FAILED，
   有失敗時結束代碼 1。`-DryRun` 在一般權限跑完所有狀態（不掃描），用來先驗證腳本流程。
   注意：`Stop-Process` 後 `Get-Process -Id` 與 `Wait-Process` 立刻視為已結束，但依名稱列舉仍會列出正在關閉的 memwarden
   一小段時間，所以腳本等到它從名稱清單消失才啟動下一個。
   腳本開頭與每次啟動都印出「執行中請勿操作或關閉 memwarden 視窗」：使用者關閉地圖視窗會丟棄掃描結果（標題變回 `outline … autoscan:started`，腳本會指出這點），關閉 memwarden 或另外開啟一個則會讓腳本找不到視窗。
   `verify-pfnmap-admin.ps1` 在新的 PowerShell 程序中執行（同一個工作階段重跑時 `Add-Type` 的型別名稱會衝突）。
   沒有設定時介面行為不變。原本用 `PostMessage` 送滑鼠移動與點擊，但 Windows 會持續回報真正游標的位置，
   停留與點擊都會被蓋掉或遺失（第一次系統管理員驗證中，切換檢視、關閉與重新開啟都沒有生效），所以改成這個做法。
   關閉視窗即丟棄結果、從組成卡重新開啟，這兩個操作已由使用者在實際視窗用滑鼠確認（2026-12-12），腳本不再驗證。
   以系統管理員身分重新啟動：`MEMWARDEN_ELEVATE_VERIFY=confirm` 讓確認對話框在啟動時打開，`cancelled`／`failed` 再顯示
   UAC 取消或錯誤（範例文字）的結果，可以不點擊、不出現 UAC 就擷圖（截圖在 `reports\elevate\`）；沒有設定時介面行為不變。
   分頁地圖視窗裡的按鈕可加 `MEMWARDEN_PFNMAP_VERIFY=open` 擷圖。以 `PostMessage` 點擊按鈕在這裡同樣沒有生效（真正游標優先），
   所以按鈕到對話框、UAC 的「否」與「是」、新實例以系統管理員身分出現並可掃描，都要由使用者在實際視窗確認
   （Claude 不能替使用者按 UAC）。
4. 記憶體紀錄（M11）：`MEMWARDEN_JOURNAL_VERIFY`（逗號分隔：`on` 本次執行開啟保存紀錄但不改變保存的設定、`open` 啟動時開視窗並固定在 (40, 40)、
   `kernel`／`programs`／`ws`／`tags` 切換區段、`delete` 開啟刪除確認；沒有設定時介面行為不變）；`MEMWARDEN_JOURNAL_DIR` 改用指定資料夾
   （截圖用測試資料，不碰真正的紀錄）。截圖放 `reports\journal\`：
   ```powershell
   $env:MEMWARDEN_JOURNAL_DIR = "E:\memwarden\reports\journal\data"; $env:MEMWARDEN_JOURNAL_VERIFY = "on,open"
   .\scripts\capture-window.ps1 -Exe .\target\debug\memwarden.exe -OutDir .\reports\journal\system -Langs zh-TW,en,ja,ko -WaitSeconds 25
   Remove-Item Env:MEMWARDEN_JOURNAL_DIR, Env:MEMWARDEN_JOURNAL_VERIFY
   ```
   跨天曲線（M13）：`curve=TAG`（大小寫有別）啟動時開啟該 tag 的曲線視窗並固定在 (70, 250)，`ref=compression`／`ref=nonpaged`／`ref=paged`
   選參考線。要畫真實紀錄時先把 `%LOCALAPPDATA%\memwarden\journal\*.jsonl` 複製到 `reports\pooltag\journal-copy\`，再以 `MEMWARDEN_JOURNAL_DIR`
   指向複本（`MEMWARDEN_JOURNAL_VERIFY = "open,tags,curve=smNp,ref=compression"`）。
   偵錯版開著紀錄視窗時 `-WaitSeconds 12` 有時擷到全白的畫面（剛建置完更明顯），25 秒穩定；截圖後檢查中間的像素不是白色。
   正常結束的紀錄要用 `CloseMainWindow()`（送 `WM_CLOSE`，走 `on_exit`）；`capture-window.ps1` 的 `Stop-Process` 不會寫結束那一筆。
   從 Claude desktop app 的 PowerShell 工具啟動時，紀錄實際寫在 `C:\Users\<名稱>\AppData\Local\memwarden\journal\`
   （2026-12-13 確認套件的 `LocalCache\Local` 沒有 memwarden 資料夾），和第 3 節瀏覽器整合登錄被虛擬化的情況不同；
   從其他環境啟動時仍先確認實際位置。
5. 關閉時縮到通知區域（M12）：`MEMWARDEN_TRAY_VERIFY`（逗號分隔：`on`／`off` 本次執行開啟或關閉設定、`fresh`／`hinted` 當作還沒看過或已看過說明、
   `hint` 啟動時就打開第一次說明對話框、`hide`（含 `on,hinted`）第一次取樣顯示後直接縮到通知區域，以上都不保存；有設定時把圖示事件與
   關閉判定印到 stderr，沒有設定時介面行為不變）。`scripts\verify-tray.ps1` 不用滑鼠跑完整流程（見下）並印出 OK／FAILED：
   ```powershell
   .\scripts\verify-tray.ps1 -Exe .\target\release\memwarden.exe -OutDir .\reports\tray
   ```
   約 7 分鐘（要等一筆 5 分鐘紀錄）；已有 memwarden 在執行時拒絕執行。紀錄寫在暫存資料夾（`MEMWARDEN_JOURNAL_DIR`）、
   設定以驗證旗標覆寫且不保存。只要說明對話框截圖：
   ```powershell
   $env:MEMWARDEN_JOURNAL_DIR = "$env:TEMP\memwarden-tray-journal"; $env:MEMWARDEN_TRAY_VERIFY = "on,fresh,hint"
   .\scripts\capture-window.ps1 -Exe .\target\debug\memwarden.exe -OutDir .\reports\tray\hint -Langs zh-TW,en,ja,ko -WaitSeconds 15
   Remove-Item Env:MEMWARDEN_JOURNAL_DIR, Env:MEMWARDEN_TRAY_VERIFY
   ```
   不用滑鼠模擬按 X 與圖示：對自己啟動的 memwarden 主視窗 `CloseMainWindow()`（`WM_CLOSE`，等同按 X）；圖示視窗是類別
   `memwarden-tray` 的隱藏最上層視窗（用 `EnumWindows` 找屬於該 PID 的），對它 `PostMessage` `WM_APP+1`、lParam `0x10400`（`NIN_SELECT`，
   等同左鍵）叫回，`WM_COMMAND`、wParam `2` 等同選單「結束」，`RegisterWindowMessage("TaskbarCreated")` 等同 Explorer 重新啟動。
   測試寫紀錄時一律設 `MEMWARDEN_JOURNAL_DIR`，不碰使用者的紀錄。真正點圖示、右鍵選單的外觀與位置、叫回後是否真的到前景，要在實際桌面確認。
6. 擴充功能：`node --test "extension/tests/*.test.mjs"`（需要 Node.js；只測不需瀏覽器的邏輯與四語系一致性）。
   彈出視窗的版面可以在暫存目錄複製一份 `extension/`，在 `popup.js` 前加一個假的 `chrome` 物件
   （`i18n`、`tabs`、`storage`、`runtime`），用本機 HTTP 伺服器開啟 `popup.html` 檢查。
7. 不經真實瀏覽器驗證 bridge 與分頁列：把 `powershell.exe` 複製成暫存目錄裡的 `chrome.exe`，
   由它啟動 `memwarden-host.exe` 並在收到 `connected:true` 時送出 `tabs` 訊息（格式見 PLAN.md 7.5）。
   memwarden 會把它當成瀏覽器，在應用程式卡片顯示分頁列。測試完記得結束這些程序。
8. 發佈版量測自身記憶體（工作管理員或 `Get-Process memwarden`）。
9. M8 實機觀察：把 `dist\memwarden-<版本>-windows-x64.zip` 解壓縮到 repo 以外的資料夾，從檔案總管或一般終端機
   啟動（不要從 Claude desktop app 啟動，視窗不會顯示；也不要直接執行 `target\release` 的檔案，開著時會鎖住、
   之後無法重新建置）。開著數小時，記錄被標示「持續成長」的程式、懸停說明的數字與折線，以及 memwarden 自身占用。
   介面只顯示已達門檻的程式，所以同時在背景執行外部記錄器，結束後重播：
   ```powershell
   Start-Process pwsh -ArgumentList '-NoProfile', '-File', 'scripts\growth-logger.ps1' -WindowStyle Hidden -PassThru
   # 結束時 Stop-Process -Id <上面的 PID>，再：
   python -I scripts\replay-growth.py reports\growth-log.csv
   ```
   記錄器本身約 50 MB、每次取樣約 0.5 秒的 WMI 工作；在 memwarden 中顯示為 `pwsh.exe`。
   結束前可用 `PrintWindow` 擷取正在執行的 memwarden 視窗（`capture-window.ps1` 的作法，對既有 PID 的 `MainWindowHandle`），
   截圖放 `screenshots\`。

## 8. 已知問題與限制

- 閒置判定與記憶體成長都只能從 memwarden 啟動後開始累計；成長的門檻（`growth.rs` 開頭）是初值，待實測調整。
- UWP 應用程式的前景視窗屬於 `ApplicationFrameHost.exe`，前景偵測無法對應到實際的 UWP 程序；
  它們仍可由 CPU／I/O 判定活動。
- 分類依賴 `classify.rs` 中的已知清單；不在清單內的安全軟體會被歸為一般應用程式。
- 虛擬機程序（`vmmem` 等）只顯示主機看得到的總量，看不到虛擬機內部。`vmmem` 的私有記憶體與工作集可能差很多
  （實測 vmmem 私有約 862 MB、工作集約 39 MB；vmmemCmZygote 私有約 817 MB、工作集 0），
  工作管理員「記憶體」欄顯示的是私有工作集，所以和 memwarden 的兩個數字都可能不同。
  WSL 2 的數字包含 Linux 檔案快取，要等 Linux 釋放才會還給 Windows（取決於 `.wslconfig` 的 `autoMemoryReclaim`）。
  一般權限時這些數字取自系統程序清單（`SYSTEM_PROCESS_INFORMATION`），啟動時間與 CPU／I/O 位於 Windows SDK 標為保留的欄位，
  版面自 Vista 起未變，`Get-Process` 也讀同一份資料；若 Windows 改版造成錯位，`real_list_matches_get_process_times` 會失敗。
  同名的多個 `vmmem` 程序合併成一列（展開可看各 PID）；Microsoft 文件只說明啟動虛擬機或容器時會建立 vmmem 程序，
  沒有說明是否每台各一個。`wslhost.exe`、`wslrelay.exe` 等在使用者工作階段執行的 WSL 輔助程序不在虛擬機清單，仍歸為一般應用程式。
- 記憶體組成長條（`composition.rs`）：
  - 各段順序是大小，不是位址。Windows 以 4 KB 分頁配置，程式的分頁散布在整個 RAM；ⓘ 說明裡有寫，但仍可能被誤解成「記憶體地圖」。
  - 程式的段是私有工作集（`SYSTEM_PROCESS_INFORMATION.WorkingSetPrivateSize`，`Reserved1` 開頭 8 位元組，Windows 7 起有）。
    多程式共用的分頁（DLL、對應檔案）不歸任何程式，落在「共用與其他」。「Memory Compression」的私有工作集就是壓縮存放區，以程式的段顯示。
  - 「使用中」= `phys_total` − 可用 − 已修改（與工作管理員相同）。可用來自 `GlobalMemoryStatusEx`（和實體記憶體卡片一致），
    只用 PDH 的「可用（含歸零）」把它拆成待命與可用，所以待命 = 可用 − 空閒，和 PDH 三個 Standby 計數器的合計可能差幾 MB。
  - 核心 = 非分頁集區（`GetPerformanceInfo`）+ PDH `Pool Paged Resident Bytes`。核心集區卡片的「分頁」是分頁集區總量（含已換出），所以比長條大。
    系統程式碼與驅動程式的常駐分頁（`System Code/Driver Resident Bytes`）、系統快取工作集、分頁表等不另外估算，都在「共用與其他」。
  - 「共用與其他」是餘數：使用中 − 各程式私有工作集 − 核心。理論上不會是負的，但程序清單、`GlobalMemoryStatusEx`、PDH 是先後讀取，
    記憶體快速變化時可能算出負值。此時餘數夾成 0，程式與核心各段按比例縮小到剛好等於「使用中」，ⓘ 說明會加一段文字註明，
    讓總和仍等於 `phys_total`。快照之間新啟動或結束的程序也會讓餘數多或少一點。
  - PDH 計數器讀不到時（例如效能計數器被停用），待命與可用合成一段，已修改算在使用中，核心只有非分頁集區。
  - 開啟 PDH 查詢讓自身私有記憶體多約 6 MB（`composition_on_this_machine` 量測），自身占用目標 160 MB 要把它算進去。
  - 硬體保留 = `GetPhysicallyInstalledSystemMemory` − `phys_total`；部分虛擬機或韌體不回報安裝量，此時不顯示。
  - 工作管理員只能以一般權限對照 PDH 計數器（工作管理員讀同一份資料）；本機的工作管理員以系統管理員身分執行，
    `PrintWindow` 擷到的是白畫面，無法自動擷圖並排比對。
- 實體分頁地圖（`pfnmap.rs`、`pfnlayout.rs`、`pfngrid.rs`、`pfnview.rs`）：
  - **全部是未公開介面**：`SystemSuperfetchInformation`（版本 45、magic `kuhC`）、PFN 請求第 1 版、私有來源第 8 版，
    以及 `SystemExtendedProcessInformation` 的 `UniqueProcessKey`。Microsoft 可以不經公告改變或限制；查詢被拒時顯示
    「此 Windows 版本不支援（NTSTATUS）」，不會當掉。只在開發機（Windows 11 build 26300，32 GB）驗證過，只支援 x64。
  - 私有分頁的擁有者鍵值意義會變：舊研究資料中是 EPROCESS 位址，build 26300 上就是 PID。所以保留多種比對方式
    （程序清單的鍵值、私有來源的鍵值與 EProcess，各取低 48 位元或右移 9 位元，以及 PID 本身），依能解釋的頁數取最好的；
    對應比例低於 90% 時不顯示各程式，只顯示「無法對應擁有者」。PID 鍵值理論上有 PID 重用的風險，掃描約 2 秒、
    程序清單在前後各讀一次，實務上影響很小。
  - 清單 5（公開標頭稱為壞頁清單）實測約 40–55 MB，數量與位置每次掃描都不同、核心回報的壞頁數是 0、`{badmemory}`
    沒有 badmemorylist、沒有 WHEA 事件，所以判斷**不是壞記憶體**，顯示為「未分類（清單 5）」，說明文字不提「壞」。
    確切用途無法以公開資料確認（推測是記憶體管理員處理中的暫時狀態或保留給 VBS／hypervisor 的分頁）。
  - 「核心」包含分頁表、集區、驅動程式鎖定、核心堆疊、AWE、工作階段私有，以及沒有公開名稱的用途（例如 12）。
    「檔案與共用」是使用中的檔案對應、中繼檔案與可共用（分頁檔對應）分頁；待命清單上的一律算「待命」。
    已修改清單上的私有分頁算「程式私有」，所以和私有工作集相比會多一點（評估中 AdguardSvc、dwm 較明顯）。
  - 沒有驗證 SysMain 服務停用時是否還能查詢；失敗時同樣顯示不支援。
  - **虛擬機執行時，它的記憶體會算在「核心」**，無法可靠分開。12-12 10:37 的系統管理員掃描（debug 版 6.4 秒，當時 Hyper-V
    虛擬機執行中，vmmem 有 2 個程序）核心 12.68 GB，可行性驗證時約 7.3 GB，核心集區卡片只有 5.6 GB；多出的部分集中在
    RAM 最上端（約 30.6 GB 起）與 5.5 GB 附近的大片連續區塊，很可能是配置給虛擬機的記憶體。無法分開的原因：PFN 資訊只有
    程序私有分頁帶擁有者鍵值，其他分頁沒有擁有者；用途欄位（驅動程式鎖定、AWE 等）和一般驅動程式共用（沒有虛擬機時也有約
    400 MB 驅動程式鎖定）；PFN 資訊也不標示大分頁。以虛擬位址支援的虛擬機（WSL 2、Windows 沙箱等）若記憶體是 `vmmem` 的私有
    分頁，會正常算成 vmmem 這個程式。所以不另設「虛擬機」類別：掃描時有 `vmmem*` 或 `vmwp.exe` 就在摘要列顯示
    「虛擬機執行中：它的記憶體會算在核心」，ⓘ 說明與「核心」的說明也寫明。用途檢視的圖例在「核心」下列出各 MMPFNUSE 細目
    （分頁表、集區、驅動程式鎖定等），可看出多出的部分屬於哪個用途，但仍無法得知屬於哪台虛擬機。
  - 格數固定 4,096（64×64），32 GB 時每格約 8 MB。更細的格子實測只會變成雜訊（私有分頁平均每段只連續約 1.3 頁）。
  - 一般權限只能從登錄 `HKLM\HARDWARE\RESOURCEMAP\System Resources\Physical Memory` 讀 RAM 範圍與位址空洞。
  - 掃描本身約 1.9 秒（評估時），批次緩衝區 1.5 MB；格子與程式統計估計數 MB，關閉視窗即釋放。
- 核心集區依驅動程式（`pooltag.rs`、`driverscan.rs`、`poolview.rs`）：
  - `SystemPoolTagInformation` 的 `SYSTEM_POOLTAG` 結構不在 Windows SDK 中，版面取自公開的研究資料，只在開發機（x64 Windows 11
    build 26300）驗證，只支援 x64。查詢被拒時視窗顯示「無法讀取」與 NTSTATUS，不影響其他功能。
  - tag 的合計比 `GetPerformanceInfo` 的分頁／非分頁集區小（12-13 實測分頁 926 MB 對 1,310 MB、非分頁 1,181 MB 對 1,368 MB），
    集區的管理資料等不一定記在 tag 下；卡片與視窗摘要的數字因此不同，ⓘ 說明有寫。
  - 「變化」與速率只能從 memwarden 啟動後算起；開機後已累積的部分要看合計與開機後時間判斷（跨重開機比較用 M11 的紀錄與比較）。
  - 趨勢（M13）同樣從 memwarden 啟動後才累積，要 2 小時（24 點）才有判定，結束即清空；判定依點數不依時鐘，睡眠期間不讀取，
    醒來後的點直接接在後面（時段文字是第一點到最後一點的經過時間）。只看最近 24 小時：一天內來回一次的 tag 是「上下波動」，
    但比 24 小時更慢的洩漏可能被判成「上下波動」或「持平」，要用紀錄與比較的跨天曲線看。
  - 跨天曲線只能畫紀錄中前 20 名的時段（紀錄格式第 1 版不變），小的 tag 大多是空白；記錄間隔超過 15 分鐘或換了開機就斷開。
  - 可能來源是位元組比對：常見位元組會誤判（例如 `Thre` 出現在含 "Thread" 字串的檔案，`File` 符合 204 個檔案），同一個 tag
    也可能由多個驅動程式共用。只掃 `System32\drivers` 第一層：Windows 核心本身（`ntoskrnl.exe` 的 `Mm*`、`Cc*` 等）與從 `DriverStore`
    直接載入的驅動程式（例如顯示卡的 `NVRM`）找不到來源，顯示「找不到」並在懸停說明原因。
  - 檔案描述來自版本資源，`GetFileVersionInfoW` 依 Windows 顯示語言載入 MUI 文字，所以 Microsoft 驅動程式的描述是 Windows 的語言，
    不跟 memwarden 的語言切換（英文介面也可能顯示中文描述）。
  - 掃描（503 個檔案、157 MB）發佈設定約 0.9 秒、偵錯版約 6–9 秒；每個檔案以 1 MB 區塊讀取，不整個讀進記憶體。
- 記憶體紀錄與比較（`journal.rs`、`journalview.rs`）：
  - 「開機」以 UTC 時間減開機後時間（`GetTickCount64`，含睡眠與休眠）算出，相差 120 秒內且開機後時間沒有倒退就算同一次開機。
    啟用「快速啟動」時關機再開機會延續同一次開機（核心集區也沒清空），只有「重新啟動」才是新的一次；ⓘ 說明有寫。
    時鐘大幅調整（超過 2 分鐘）會被當成新的開機。
  - 程式與 pool tag 只保存前 15／20 名；某一邊不在前幾名時以 0 計算，差異只是上限（懸停說明有寫）。
  - 摘要的「程式」是所有程式私有工作集的合計（含打不開的程序），「核心集區」是非分頁加常駐分頁集區，「快取與其他」是使用中減去兩者的餘數；
    讀不到 PDH 計數器時常駐分頁集區改用分頁集區總量，會高估。
  - 紀錄由 sampler 執行緒每次取樣判斷是否到期，所以實際間隔是 5 分鐘再加最多一次取樣（2 秒）。結束那一筆最多等 2 秒寫入，
    磁碟卡住時放棄（不影響結束）。
  - 本機時間文字以寫入當時的 UTC 位移計算；跨時區或日光節約時間切換後，舊紀錄仍顯示當時的本機時間，檔名也依當時的本機日期。
- 有程式透過 UI Automation 讀取 memwarden 的介面時（eframe 的 `accesskit`；例如輔助工具、會讀取其他視窗的 AI
  或翻譯工具），memwarden 的私有記憶體會隨讀取次數增加（實測每 2 秒讀一次約 +3 MB／分），對方結束或釋放後歸還。
  量測自身占用時要確認沒有這類程式（`Get-Process -Id <pid> -Module` 出現 `uiautomationcore.dll` 表示曾被讀取）。
- 螢幕鎖定或顯示變化時，自身占用可能一次增加約 30 MB 且不歸還（疑為 OpenGL 驅動程式），延後檢查（PLAN.md 第 13 節）。
- CJK 字型占自身記憶體約 30–60 MB（正黑體約 20 MB、Malgun Gothic 約 13 MB）。
- 日文模式為了基線一致，Latin 文字也用 Yu Gothic 繪製。
- 歷史圖例的排序由 egui_plot 依名稱決定，各語言順序不同。
- UI 沒有自動化測試，靠截圖目視驗證。
- 閒置門檻（30 秒平均、單核心 5%、512 KB/s、5 分鐘）是依開發機實測訂的經驗值，常數在 `activity.rs` 開頭。
- 同時開兩個 memwarden 時，只有第一個能建立 pipe，第二個不顯示分頁資訊。
- 以系統管理員身分執行 memwarden 時，一般權限的 host 能否連上尚未實測。
- 以系統管理員身分重新啟動（`elevate.rs`）：
  - 歷史圖、持續成長追蹤（重新累積需 2 小時以上）、閒置計時都會清空，只有語言與圖表範圍經 eframe storage 保留。刻意不做跨程序交接（不寫檔）。
  - 如果目前帳戶不是系統管理員，UAC 會要求另一個系統管理員帳戶的密碼，新的 memwarden 以那個帳戶執行：
    設定（`%APPDATA%`）與「瀏覽器整合」（HKCU）都是那個帳戶的，語言與圖表範圍不會沿用。新實例可能打不開舊實例，此時改看系統程序清單等待。
  - 舊實例 10 秒內沒有結束時，新實例照常開啟（偵錯版在主控台印一行警告，發佈版沒有主控台），此時新視窗可能不顯示（見第 7 節）。
  - 從 Claude desktop app 等 MSIX 套件啟動的 memwarden（第 3 節的登錄與 `%LOCALAPPDATA%` 虛擬化），重新啟動後的實例是否仍在同一個套件環境中，沒有實測。
- 關閉建議：只剩系統匣圖示的程式（LINE 等）無法由 memwarden 關閉，只能提示；檔案同步程式
  （`close::KEEP_RUNNING`）不列入建議。按 X 只是縮到系統匣的程式，關閉後會顯示「仍在背景執行」。
- 關閉時縮到通知區域（`tray.rs`）：
  - 圖示只在視窗隱藏時出現。Windows 11 預設把新圖示收在「^」（隱藏的圖示）裡，第一次說明有寫；要固定顯示由使用者在工作列設定調整。
  - 隱藏時再開一個 memwarden，新的那個不會叫回舊的（同時兩個 memwarden 時第二個不顯示，見第 7 節），列為後續。
  - 登出或關機時 winit 不處理 `WM_QUERYENDSESSION`／`WM_ENDSESSION`，不論是否隱藏都不會呼叫 `on_exit`（沒有結束紀錄），也不會卡住關機。
  - 叫回時以 `ViewportCommand::Focus` 移到前景；使用者剛點過圖示，Windows 通常允許，但前景限制下可能只在工作列閃爍。
  - 圖示加不進去時改為最小化（仍在執行，可從工作列找回）。
- 執行檔沒有程式碼簽章，第一次執行會出現 SmartScreen 警告（README 有說明）。
- CI 的 Windows runner 會讓子程序繼承 Low 記憶體優先權；測試不能假設新程序是 Normal（見 `priority.rs` 測試）。
- 分頁檔由系統管理時的最大值依 Microsoft 文件計算（RAM × 3 或 4 GB 取大、不超過磁碟 1/8、受剩餘空間限制），
  只在開發機（自動管理、單一 C:）實測過。
