// 以 MSVC 連結器直接嵌入應用程式資訊清單；圖示與版本資訊以 Windows SDK 的 rc.exe 編譯成 .res 後連結
use std::path::{Path, PathBuf};

fn main() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let manifest = assets.join("zing.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    // 只有檢查新版本（update.rs，背景執行緒）用到：延遲到第一次呼叫才載入，不增加啟動時間
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winhttp.dll");
    // 只有刪除時檔案被佔用（inuse.rs，作業執行緒）才用到
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:rstrtmgr.dll");
    println!("cargo:rustc-link-arg-bins=delayimp.lib");

    let template = assets.join("zing.rc");
    println!("cargo:rerun-if-changed={}", template.display());
    println!("cargo:rerun-if-changed={}", assets.join("zing.ico").display());
    println!("cargo:rerun-if-env-changed=RC");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    // 版本資訊（檔案內容的「詳細資料」）用 Cargo.toml 的版本，不寫死在 zing.rc
    let version = env!("CARGO_PKG_VERSION");
    let comma = format!("{},{},{},0", env!("CARGO_PKG_VERSION_MAJOR"), env!("CARGO_PKG_VERSION_MINOR"), env!("CARGO_PKG_VERSION_PATCH"));
    let rc_text = std::fs::read_to_string(&template).expect("讀取 zing.rc").replace("@VERSION_COMMA@", &comma).replace("@VERSION@", version);
    let rc_file = out.join("zing.rc");
    std::fs::write(&rc_file, rc_text).expect("寫入 zing.rc");
    let rc = find_rc().expect("找不到 rc.exe：請安裝 Windows SDK，或以環境變數 RC 指定路徑");
    let res = out.join("zing.res");
    // 產生的 zing.rc 在 OUT_DIR：圖示以 /i 從 assets 找
    let status = std::process::Command::new(&rc)
        .arg("/nologo")
        .arg("/i")
        .arg(&assets)
        .arg("/fo")
        .arg(&res)
        .arg(&rc_file)
        .current_dir(&assets)
        .status()
        .expect("無法執行 rc.exe");
    assert!(status.success(), "rc.exe 編譯資源失敗");
    println!("cargo:rustc-link-arg-bins={}", res.display());
}

/// 環境變數 RC，否則取 Windows Kits 10 中版本最新、符合主機架構的 rc.exe
fn find_rc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RC").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(kits).ok()?.flatten().map(|e| e.path()).collect();
    versions.sort();
    versions.into_iter().rev().map(|v| v.join(arch).join("rc.exe")).find(|p| p.is_file())
}
