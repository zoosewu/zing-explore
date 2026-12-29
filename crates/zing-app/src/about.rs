//! 「關於」頁的作者的其他專案（zoo-release 的 docs/UI.md；資料是 apex-code 的專案清單）。
//!
//! - 先顯示上次的資料（API.md 的「快取」）：進入「關於」分頁時（`App::load_other_projects`）在自己的執行緒讀快取
//!   （`%LOCALAPPDATA%\zing-explore\projects\`），不管多舊都馬上顯示；超過一天才下載，成功後換上，失敗維持原樣。
//!   沒有快取又連不上時不顯示整個區塊，下次進入這一頁再試。
//! - 快取的是 API 回傳的原始 JSON（格式正確才覆蓋），顯示時才選語言、排除自己，所以切換語言不必重抓。
//! - 封面是 API 的小圖（`thumbnail`），檔名是完整網址（含 `?v=`）的雜湊：網址沒變就不重抓，不再用到的刪除（`tidy`）。
//!   以 Shell 的縮圖解碼成點陣圖（`thumbs::shell_image`）；沒有小圖或還沒下載時只畫底色，位置不變。
//! - 自動檢查更新成功時順便更新快取（`prefetch`）；關閉自動檢查時不預先抓。
//! - 依 apex-code 的 API 指引：不認得的欄位與值略過；介面語言是繁體中文時用 `zh-TW`，其他用 `en`；
//!   可執行的平台（`platforms`）依 API.md 的對照表顯示名稱。
//! - 隔離模式（效能、冒煙測試）不連網：冒煙測試以 `TEST_PROJECTS` 提供專案。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, TryLockError};

use serde_json::Value;
use zing_core::i18n::Lang;

use crate::app::App;
use crate::icons::IconPixels;
use crate::services::Msg;

const PROJECTS_URL: &str = "https://zoosewu.github.io/apex-code/api/v1/projects.json";
/// 自己在清單中的 id（不列出）
const OWN_ID: &str = "zing-explore";
/// 清單超過多久才在背景更新
const CACHE_SECS: u64 = 24 * 60 * 60;
/// 封面解碼的長邊（小圖是 320×200；取中間的正方形，畫在設定頁 64×64）
const COVER_PX: u32 = 320;

/// 冒煙測試：有值時不連網，以這些專案（沒有封面）代替
#[cfg(feature = "smoke")]
pub static TEST_PROJECTS: Mutex<Option<Vec<Project>>> = Mutex::new(None);

/// 上次顯示的結果與它的語言（整個程序一份）：再次進入「關於」時立即顯示，也不必重新解碼封面
static SHOWN: Mutex<Option<(Lang, Vec<Project>)>> = Mutex::new(None);
/// 更新快取的期間鎖住：同時只有一條執行緒下載
static UPDATING: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
pub struct Project {
    pub name: String,
    pub tagline: String,
    /// 可執行的平台（顯示的名稱，依 API 的順序；不認得的值已略過）
    pub platforms: Vec<String>,
    /// 點了開啟（repo）
    pub url: String,
    /// 封面的網址（API 的 `thumbnail`；沒有時是 None）
    pub cover_url: Option<String>,
    pub cover: Option<Arc<IconPixels>>,
}

fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("zing-explore").join("projects"))
}

fn fresh(p: &Path) -> bool {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() < CACHE_SECS)
}

fn list_file(dir: &Path) -> PathBuf {
    dir.join("projects.json")
}

/// 清單的內容；不是預期的格式時是 None
fn valid_list(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(bytes).ok().filter(|v| v.get("projects").is_some_and(Value::is_array))
}

/// 快取的清單（不管多舊）
fn cached_list(dir: &Path) -> Option<Value> {
    valid_list(&std::fs::read(list_file(dir)).ok()?)
}

/// 封面在快取中的檔案：以完整網址為鍵（內容改變時網址的 `?v=` 會變）
fn cover_file(dir: &Path, url: &str) -> PathBuf {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path.rsplit('.').next().filter(|e| e.len() <= 4 && e.chars().all(|c| c.is_ascii_alphanumeric())).unwrap_or("jpg");
    dir.join(format!("{:016x}.{ext}", crate::thumbs::fnv(&[url.as_bytes()])))
}

/// 是圖片（JPEG、PNG）：以網址為鍵的檔案不會重抓，不能把別的內容存進去
fn is_image(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// 先寫暫存檔再改名：同時在讀的執行緒（或另一個 zing）不會讀到一半的內容
fn write_whole(file: &Path, bytes: &[u8]) -> bool {
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    let _ = file.parent().map(std::fs::create_dir_all);
    let ok = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, file)).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

fn code_of(lang: Lang) -> &'static str {
    if lang == Lang::ZhTw { "zh-TW" } else { "en" }
}

/// 平台的值 → 顯示的名稱（apex-code 的 docs/API.md 的對照表；不認得的是 None）
fn platform_name(value: &str, zh: bool) -> Option<&'static str> {
    Some(match value {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        "browser" if zh => "瀏覽器",
        "browser" => "Browser",
        "vscode" => "VS Code",
        "docker" => "Docker",
        _ => return None,
    })
}

/// `projects.json` 的內容 → 自己以外的專案（還沒有封面的圖片）
fn parse(json: &Value, lang: Lang, own_id: &str) -> Vec<Project> {
    let code = code_of(lang);
    let text = |v: &Value| -> Option<String> { Some(v.get(code).or_else(|| v.get("en"))?.as_str()?.to_string()) };
    let Some(list) = json.get("projects").and_then(|p| p.as_array()) else { return Vec::new() };
    list.iter()
        .filter_map(|p| {
            let id = p.get("id")?.as_str()?;
            let url = p.get("links")?.get("repo")?.as_str()?.to_string();
            (id != own_id && url.starts_with("https://")).then(|| Project {
                name: p.get("name").and_then(|n| n.as_str()).unwrap_or(id).to_string(),
                tagline: p.get("tagline").and_then(text).unwrap_or_default(),
                platforms: p
                    .get("platforms")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| platform_name(v.as_str()?, lang == Lang::ZhTw))
                    .map(String::from)
                    .collect(),
                cover_url: p.get("thumbnail").and_then(|t| t.get("src")).and_then(text).filter(|u| u.starts_with("https://")),
                url,
                cover: None,
            })
        })
        .collect()
}

/// 取中間的正方形（卡片左邊的封面是正方形的縮圖，zoo-release 的 docs/UI.md）
fn square(px: &IconPixels) -> IconPixels {
    let side = px.w.min(px.h);
    let (x0, y0) = ((px.w - side) / 2, (px.h - side) / 2);
    let mut bgra = Vec::with_capacity((side * side * 4) as usize);
    for y in y0..y0 + side {
        let start = ((y * px.w + x0) * 4) as usize;
        bgra.extend_from_slice(&px.bgra[start..start + (side * 4) as usize]);
    }
    IconPixels { w: side, h: side, bgra }
}

/// 更新快取：清單超過一天（或 `force`）才下載，格式正確才覆蓋；封面只下載還沒有的。
/// 可以顯示新內容時呼叫 `changed`：原本沒有清單時先顯示文字、封面到了再一次；原本有的等封面到齊才換上
fn refresh(dir: &Path, lang: Lang, force: bool, get: &dyn Fn(&str) -> Result<Vec<u8>, String>, changed: &mut dyn FnMut()) {
    let old = cached_list(dir);
    let had = old.is_some();
    let mut new = None;
    if force || !had || !fresh(&list_file(dir)) {
        // 連不上或內容不對：維持原樣，封面也不必試
        let Some((bytes, list)) = get(PROJECTS_URL).ok().and_then(|b| valid_list(&b).map(|v| (b, v))) else { return };
        if !had && write_whole(&list_file(dir), &bytes) {
            changed();
        }
        new = Some((bytes, list));
    }
    let Some(list) = new.as_ref().map(|(_, v)| v).or(old.as_ref()) else { return };
    let mut any = false;
    for url in parse(list, lang, OWN_ID).into_iter().filter_map(|p| p.cover_url) {
        let file = cover_file(dir, &url);
        if !file.exists()
            && let Some(bytes) = get(&url).ok().filter(|b| is_image(b))
        {
            any |= write_whole(&file, &bytes);
        }
    }
    if let Some((bytes, list)) = &new {
        if had {
            any |= write_whole(&list_file(dir), bytes);
        }
        tidy(dir, list);
    }
    if any {
        changed();
    }
}

/// 刪除清單不再用到的封面（這個資料夾只放程式自己下載的檔案；兩種語言的都算用到）
fn tidy(dir: &Path, list: &Value) {
    let used: Vec<PathBuf> =
        [Lang::ZhTw, Lang::En].iter().flat_map(|&l| parse(list, l, "")).filter_map(|p| Some(cover_file(dir, &p.cover_url?))).collect();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let image = p.extension().and_then(|x| x.to_str()).is_some_and(|x| matches!(x, "jpg" | "jpeg" | "png" | "webp"));
        if image && !used.contains(&p) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// 快取中的專案與封面（解碼過的沿用 `shown`）；沒有清單時是 None
fn from_cache(dir: &Path, lang: Lang, shown: &[Project]) -> Option<Vec<Project>> {
    let mut projects = parse(&cached_list(dir)?, lang, OWN_ID);
    for p in &mut projects {
        let Some(url) = &p.cover_url else { continue };
        p.cover = shown.iter().find(|s| s.cover_url.as_ref() == Some(url)).and_then(|s| s.cover.clone()).or_else(|| {
            let file = cover_file(dir, url);
            let px = file.exists().then(|| crate::thumbs::shell_image(&file.to_string_lossy(), COVER_PX))??;
            Some(Arc::new(square(&px)))
        });
    }
    Some(projects)
}

/// 進入「關於」時的背景工作：先顯示快取，再視需要更新
fn load(n: &crate::services::Notifier) {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    zing_core::guard::io("讀取作者的其他專案");
    let Some(dir) = cache_dir() else { return };
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let mut show = || {
        let lang = zing_core::i18n::lang();
        let shown = SHOWN.lock().unwrap().as_ref().map(|(_, l)| l.clone()).unwrap_or_default();
        if let Some(list) = from_cache(&dir, lang, &shown) {
            *SHOWN.lock().unwrap() = Some((lang, list.clone()));
            n.send(Msg::OtherProjects(list));
        }
    };
    show();
    match UPDATING.try_lock() {
        Ok(_turn) => refresh(&dir, zing_core::i18n::lang(), false, &crate::update::http::get_bytes, &mut show),
        // 別的執行緒正在更新：等它結束，顯示它的結果
        Err(TryLockError::WouldBlock) => {
            drop(UPDATING.lock());
            show();
        }
        Err(TryLockError::Poisoned(_)) => {}
    }
    if com {
        unsafe { CoUninitialize() };
    }
}

/// 自動檢查更新成功後（在它的執行緒）：順便更新清單與封面的快取，不解碼、不顯示。
/// 不看清單多舊：檢查本來就一天一次，而清單總是比檢查晚幾秒寫入，看時間會隔天才更新
pub fn prefetch() {
    if let Some(dir) = cache_dir()
        && let Ok(_turn) = UPDATING.try_lock()
    {
        refresh(&dir, zing_core::i18n::lang(), true, &crate::update::http::get_bytes, &mut || {});
    }
}

impl App {
    /// 進入「關於」分頁時：這次執行顯示過就立即顯示，並在背景讀快取、視需要更新（隔離模式不連網）
    pub fn load_other_projects(&mut self) {
        #[cfg(feature = "smoke")]
        if let Some(list) = TEST_PROJECTS.lock().unwrap().clone() {
            return self.on_other_projects(list);
        }
        if self.isolated {
            return;
        }
        let shown = SHOWN.lock().unwrap().clone().filter(|(lang, _)| *lang == zing_core::i18n::lang());
        if let Some((_, list)) = shown {
            self.on_other_projects(list);
        }
        let n = self.notifier.clone();
        std::thread::spawn(move || load(&n));
    }

    pub fn on_other_projects(&mut self, list: Vec<Project>) {
        if let Some(page) = self.settings_page_mut() {
            page.projects = list;
            self.invalidate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SAMPLE: &str = r#"{
        "apiVersion": "1.3.0", "futureField": [1, 2],
        "projects": [
            { "id": "zing-explore", "name": "zing-explore", "tagline": { "zh-TW": "檔案總管", "en": "File manager" },
              "links": { "repo": "https://github.com/zoosewu/zing-explore" },
              "thumbnail": { "src": { "en": "https://x.test/own.jpg?v=1" } } },
            { "id": "zoo-type", "name": "Zoo Type", "tagline": { "zh-TW": "輸入法", "en": "Input method" }, "status": "new-value",
              "platforms": ["windows", "browser", "amiga", "macos"],
              "links": { "repo": "https://github.com/zoosewu/zoo-type" },
              "screenshots": [ { "src": { "en": "https://x.test/full.png" } } ],
              "thumbnail": { "src": { "zh-TW": "https://x.test/zh.jpg?v=1", "en": "https://x.test/en.jpg?v=1" }, "width": 320, "height": 200 } },
            { "id": "no-image", "links": { "repo": "https://github.com/zoosewu/no-image" }, "thumbnail": null,
              "screenshots": [ { "src": { "en": "https://x.test/full.png" } } ] },
            { "id": "no-repo", "name": "壞的", "links": {} },
            { "id": "insecure", "name": "壞的", "links": { "repo": "http://example.com" } }
        ]
    }"#;
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0];

    /// 假的網路：記下要了哪些網址，`list` 是清單的回應（None 是離線）
    struct Net {
        list: Option<Vec<u8>>,
        image: &'static [u8],
        asked: RefCell<Vec<String>>,
    }

    impl Net {
        fn new(list: Option<&str>) -> Net {
            Net { list: list.map(|s| s.as_bytes().to_vec()), image: JPEG, asked: RefCell::default() }
        }

        /// 更新一次；回傳（要了哪些網址, 每次可以顯示時的專案數與有封面檔案的數量）
        fn refresh(&self, dir: &Path, force: bool) -> (Vec<String>, Vec<(usize, usize)>) {
            let mut shown = Vec::new();
            let get = |url: &str| {
                self.asked.borrow_mut().push(url.to_string());
                let list = self.list.clone().ok_or("離線")?;
                Ok(if url == PROJECTS_URL { list } else { self.image.to_vec() })
            };
            refresh(dir, Lang::ZhTw, force, &get, &mut || {
                let list = parse(&cached_list(dir).unwrap(), Lang::ZhTw, OWN_ID);
                let covers = list.iter().filter(|p| p.cover_url.as_ref().is_some_and(|u| cover_file(dir, u).exists())).count();
                shown.push((list.len(), covers));
            });
            (self.asked.take(), shown)
        }
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = zing_core::testdir::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_old(file: &Path) {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(CACHE_SECS + 60);
        std::fs::File::options().write(true).open(file).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn parses_projects_and_skips_unknown_fields() {
        let v = valid_list(SAMPLE.as_bytes()).unwrap();
        let zh = parse(&v, Lang::ZhTw, OWN_ID);
        assert_eq!(zh.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Zoo Type", "no-image"], "排除自己、沒有 repo、不是 https 的");
        assert_eq!(zh[0].tagline, "輸入法");
        assert_eq!(zh[0].platforms, ["Windows", "瀏覽器", "macOS"], "依 API 的順序、略過不認得的值");
        assert_eq!(zh[0].cover_url.as_deref(), Some("https://x.test/zh.jpg?v=1"));
        assert_eq!(zh[1].cover_url, None, "沒有小圖時不用原圖");
        let ja = parse(&v, Lang::Ja, OWN_ID);
        assert_eq!((ja[0].tagline.as_str(), ja[0].platforms[1].as_str()), ("Input method", "Browser"), "日文用英文");
        assert_eq!(ja[0].cover_url.as_deref(), Some("https://x.test/en.jpg?v=1"));
        assert!(valid_list(b"not json").is_none());
        assert!(valid_list(br#"{"projects": 3}"#).is_none());
    }

    #[test]
    fn square_cover_takes_the_middle() {
        // 4×2，每個像素的藍色是 x
        let px = IconPixels { w: 4, h: 2, bgra: (0..2).flat_map(|_| (0..4u8).flat_map(|x| [x, 0, 0, 255])).collect() };
        let sq = square(&px);
        assert_eq!((sq.w, sq.h), (2, 2));
        assert_eq!(sq.bgra.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [1, 2, 1, 2]);
    }

    #[test]
    fn cover_is_keyed_by_the_whole_url() {
        let d = Path::new("d");
        let (a, b) = (cover_file(d, "https://x.test/a.jpg?v=1"), cover_file(d, "https://x.test/a.jpg?v=2"));
        assert_ne!(a, b);
        assert_eq!(a.extension().unwrap(), "jpg");
        assert_eq!(a, cover_file(d, "https://x.test/a.jpg?v=1"));
    }

    /// 過期的快取而且離線：照常有內容、快取不變；沒有快取又離線：沒有內容（區塊不顯示）
    #[test]
    fn offline_shows_the_cache_however_old() {
        let dir = test_dir("zing-about-offline");
        let off = Net::new(None);
        assert_eq!(off.refresh(&dir, false), (vec![PROJECTS_URL.into()], vec![]));
        assert!(from_cache(&dir, Lang::ZhTw, &[]).is_none(), "沒有快取");

        std::fs::write(list_file(&dir), SAMPLE).unwrap();
        make_old(&list_file(&dir));
        let before = from_cache(&dir, Lang::ZhTw, &[]).unwrap();
        assert_eq!(before.len(), 2, "還沒更新就有內容");
        assert_eq!(off.refresh(&dir, false), (vec![PROJECTS_URL.into()], vec![]));
        assert_eq!(std::fs::read(list_file(&dir)).unwrap(), SAMPLE.as_bytes());
        // 切換語言不必重抓
        assert_eq!(from_cache(&dir, Lang::En, &[]).unwrap()[0].tagline, "Input method");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_downloads_only_what_changed() {
        let dir = test_dir("zing-about-refresh");
        let cover = "https://x.test/zh.jpg?v=1".to_string();
        // 第一次：先有文字，封面到了再一次
        assert_eq!(Net::new(Some(SAMPLE)).refresh(&dir, false), (vec![PROJECTS_URL.into(), cover.clone()], vec![(2, 0), (2, 1)]));
        // 一天內：不連網；自動檢查更新時照樣更新清單，封面的網址沒變就不重抓
        assert_eq!(Net::new(Some(SAMPLE)).refresh(&dir, false), (vec![], vec![]));
        assert_eq!(Net::new(Some(SAMPLE)).refresh(&dir, true).0, [PROJECTS_URL]);
        // 過期、內容不是清單：不覆蓋
        make_old(&list_file(&dir));
        for bad in ["<html>", r#"{"projects": 3}"#] {
            assert_eq!(Net::new(Some(bad)).refresh(&dir, false), (vec![PROJECTS_URL.into()], vec![]));
        }
        assert_eq!(std::fs::read(list_file(&dir)).unwrap(), SAMPLE.as_bytes());
        // 過期、封面換了：到齊才換上一次，舊的封面（與舊版以 id 命名的）刪除
        std::fs::write(dir.join("zoo-type-zh-TW.png"), b"old").unwrap();
        let new = SAMPLE.replace("zh.jpg?v=1", "zh.jpg?v=2");
        let cover2 = "https://x.test/zh.jpg?v=2".to_string();
        assert_eq!(Net::new(Some(&new)).refresh(&dir, false), (vec![PROJECTS_URL.into(), cover2.clone()], vec![(2, 1)]));
        assert!(!cover_file(&dir, &cover).exists() && !dir.join("zoo-type-zh-TW.png").exists());
        assert!(cover_file(&dir, &cover2).exists() && fresh(&list_file(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 封面下載到的不是圖片：不存，下次再抓
    #[test]
    fn a_failed_cover_is_retried() {
        let dir = test_dir("zing-about-cover");
        let bad = Net { image: b"<html>", ..Net::new(Some(SAMPLE)) };
        assert_eq!(bad.refresh(&dir, false).1, [(2, 0)]);
        assert_eq!(Net::new(Some(SAMPLE)).refresh(&dir, false), (vec!["https://x.test/zh.jpg?v=1".into()], vec![(2, 1)]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 連網：讀真的 apex-code 清單與封面到測試資料夾
    /// （`cargo test -p zing-app other_projects_live -- --ignored --nocapture`）
    #[test]
    #[ignore]
    fn other_projects_live() {
        let dir = test_dir("zing-about-live");
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        refresh(&dir, Lang::ZhTw, false, &crate::update::http::get_bytes, &mut || {});
        let list = from_cache(&dir, Lang::ZhTw, &[]).unwrap_or_default();
        for p in &list {
            println!("{} | {} | {:?} | {:?} {:?}", p.name, p.tagline, p.platforms, p.cover_url, p.cover.as_ref().map(|c| (c.w, c.h)));
        }
        assert!(!list.is_empty() && list.iter().all(|p| !p.url.ends_with("/zing-explore")));
        assert!(list.iter().any(|p| p.cover_url.is_some()));
        assert!(list.iter().all(|p| p.cover_url.is_none() || p.cover.as_ref().is_some_and(|c| (c.w, c.h) == (200, 200))), "每張小圖");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
