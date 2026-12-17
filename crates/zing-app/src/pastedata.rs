//! 貼上的不是檔案而是圖片或文字時，在目前的資料夾建立 `.png`／`.txt`（與 Arke、macOS 的 Finder 相同），
//! 建立後進入重新命名（`FileOp::NewFileWith`，可以復原）。
//!
//! 剪貼簿在 ShellHost 的執行緒讀（`ShellJob::Paste`）：圖片優先用程式放的 PNG（保留透明），其次是文字，
//! 最後才是點陣圖（DIB，以 WIC 轉成 PNG）。Excel 等複製儲存格時同時放文字與圖片，這時要的是文字。

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, STATFLAG_NONAME, STREAM_SEEK_SET, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT, OleGetClipboard, ReleaseStgMedium};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{Result, w};

use zing_core::guard;

pub enum Pasted {
    /// PNG 檔的內容
    Image(Vec<u8>),
    Text(String),
}

impl Pasted {
    /// （名稱, 副檔名）
    pub fn name(&self) -> (&'static str, &'static str) {
        match self {
            Pasted::Image(_) => (tr!("貼上的圖片"), ".png"),
            Pasted::Text(_) => (tr!("貼上的文字"), ".txt"),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            Pasted::Image(b) => b,
            Pasted::Text(t) => t.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes(),
        }
    }
}

fn png_format() -> u16 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) as u16 }
}

/// 剪貼簿上有可以貼成檔案的圖片或文字（命令列的「貼上」是否可用；不開啟剪貼簿）
pub fn available() -> bool {
    unsafe { [png_format(), CF_UNICODETEXT.0, CF_DIB.0].iter().any(|&f| IsClipboardFormatAvailable(f as u32).is_ok()) }
}

/// 讀剪貼簿上的圖片或文字（在 ShellHost 的執行緒呼叫）。
/// 其他程式（剪貼簿歷程記錄、剛放上內容的程式）開著剪貼簿時讀不到：格式在卻讀不到就稍等再試
pub fn read() -> Option<Pasted> {
    guard::io("讀取剪貼簿的圖片或文字");
    for _ in 0..10 {
        if let Some(p) = read_once() {
            return Some(p);
        }
        if !available() {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    None
}

fn read_once() -> Option<Pasted> {
    unsafe {
        let obj = OleGetClipboard().ok()?;
        if let Some(png) = hglobal_bytes(&obj, png_format()).filter(|b| b.starts_with(b"\x89PNG")) {
            return Some(Pasted::Image(png));
        }
        if let Some(text) = hglobal_bytes(&obj, CF_UNICODETEXT.0).map(|b| utf16_text(&b)).filter(|t| !t.trim().is_empty()) {
            return Some(Pasted::Text(text));
        }
        let dib = hglobal_bytes(&obj, CF_DIB.0)?;
        dib_to_png(&dib).ok().map(Pasted::Image)
    }
}

unsafe fn hglobal_bytes(obj: &IDataObject, cf: u16) -> Option<Vec<u8>> {
    let fmt = FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    unsafe {
        let mut m = obj.GetData(&fmt).ok()?;
        let mem = m.u.hGlobal;
        let p = GlobalLock(mem) as *const u8;
        let out = (!p.is_null()).then(|| std::slice::from_raw_parts(p, GlobalSize(mem)).to_vec());
        let _ = GlobalUnlock(mem);
        ReleaseStgMedium(&mut m);
        out
    }
}

/// CF_UNICODETEXT：UTF-16、以 0 結尾（記憶體區塊可能比文字大）
fn utf16_text(b: &[u8]) -> String {
    let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).take_while(|&u| u != 0).collect();
    String::from_utf16_lossy(&units)
}

/// DIB（BITMAPINFOHEADER 開頭的點陣圖）轉成 PNG：前面補上 BMP 檔頭交給 WIC 解碼，再編碼成 PNG
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    let u32_at = |k: usize| dib.get(k..k + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let header = u32_at(0) as usize;
    let bits = dib.get(14..16).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
    let compression = u32_at(16);
    let used = u32_at(32) as usize;
    if header < 40 || dib.len() < header {
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
    }
    // BI_BITFIELDS 的遮罩在 BITMAPINFOHEADER 之後（V4、V5 的檔頭裡已經有）
    let masks = if compression == 3 && header == 40 { 12 } else { 0 };
    let colors = if used > 0 { used } else if bits <= 8 { 1 << bits } else { 0 };
    let offset = 14 + header + masks + colors * 4;
    let mut file = Vec::with_capacity(14 + dib.len());
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&(offset as u32).to_le_bytes());
    file.extend_from_slice(dib);
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let input = wic.CreateStream()?;
        input.InitializeFromMemory(&file)?;
        let frame = wic.CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let out = SHCreateMemStream(None).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&out, WICBitmapEncoderNoCache)?;
        let mut fe: Option<IWICBitmapFrameEncode> = None;
        enc.CreateNewFrame(&mut fe, std::ptr::null_mut())?;
        let fe = fe.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        fe.Initialize(None)?;
        fe.WriteSource(&frame, std::ptr::null())?;
        fe.Commit()?;
        enc.Commit()?;
        let mut stat = Default::default();
        out.Stat(&mut stat, STATFLAG_NONAME)?;
        out.Seek(0, STREAM_SEEK_SET, None)?;
        let mut png = vec![0u8; stat.cbSize as usize];
        let mut read = 0u32;
        out.Read(png.as_mut_ptr().cast(), png.len() as u32, Some(&mut read)).ok()?;
        png.truncate(read as usize);
        Ok(png)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_becomes_png() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        // 2×2、24 位元、由下而上；每列補到 4 的倍數
        let mut dib = Vec::new();
        for v in [40u32, 2, 2] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        for v in [0u32, 16, 0, 0, 0, 0] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0, 255, 0, 0, 255, 255, 255, 0, 0]);
        let png = dib_to_png(&dib).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        // IHDR 的寬、高
        assert_eq!(&png[16..24], &[0, 0, 0, 2, 0, 0, 0, 2]);
        assert!(dib_to_png(&dib[..20]).is_err());
    }

    #[test]
    fn text_from_clipboard_units() {
        let b: Vec<u8> = "第一行\r\n二\0垃圾".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(utf16_text(&b), "第一行\r\n二");
        assert_eq!(Pasted::Text("a\nb\r\nc".into()).into_bytes(), b"a\r\nb\r\nc");
    }
}
