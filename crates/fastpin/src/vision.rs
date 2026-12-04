//! Shared image encoding for OpenAI-compatible vision requests.
//!
//! Table recognition, Markdown recognition and cloud translation all send the
//! cropped screenshot as a PNG `data:` URL. Keeping the encoder here means all
//! callers cannot drift on stride handling or base64 framing.

use base64::Engine as _;

use crate::codec::encode_png_bgra;
use crate::error::Result;

/// Wrap encoded PNG bytes as a `data:image/png;base64,...` URL (pure, no COM).
fn png_data_url(png: &[u8]) -> String {
    let mut url = String::with_capacity(png.len() * 4 / 3 + 32);
    url.push_str("data:image/png;base64,");
    url.push_str(&base64::engine::general_purpose::STANDARD.encode(png));
    url
}

/// `WIC` 编码器要求调用线程已进入 COM 单元。视觉请求跑在 GPUI 的线程池上，
/// 那里没有 `CoInitializeEx`；不加入单元的话 `CoCreateInstance` 会返回
/// `CO_E_NOTINITIALIZED`，表格识别和图片翻译会稳定失败。
struct ComApartment {
    uninit: bool,
}

impl ComApartment {
    fn join() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        // S_OK / S_FALSE 都算成功，需要和一次 CoUninitialize 配对；
        // RPC_E_CHANGED_MODE（线程已经是 STA）则不配对。
        // SAFETY: FFI only; reserved pointer is None. The guard is a local in the
        // calling function, so init and the paired uninit happen on the same thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { uninit: hr.is_ok() }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: balances the successful CoInitializeEx in `join` on the same thread
            // (guard is a function local); COM objects were created after it, so drop first.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Encode a BGRA image (with its real stride) and wrap it as a data URL.
/// Safe to call from a GPUI background thread: joins an MTA for WIC.
pub(crate) fn image_data_url(
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: u32,
) -> Result<String> {
    let _apartment = ComApartment::join();
    let png = encode_png_bgra(pixels, width, height, stride)?;
    Ok(png_data_url(&png))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GPUI 后台线程没有 COM 单元；这里独占一个新线程验证 `image_data_url`
    /// 自己会把 WIC 需要的 MTA 建起来（修复前必然返回 CO_E_NOTINITIALIZED）。
    #[test]
    fn image_data_url_works_on_a_bare_worker_thread() {
        std::thread::spawn(|| {
            let pixels = vec![
                0u8, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
            ];
            let url = image_data_url(&pixels, 2, 2, 8).expect("WIC encode on worker thread");
            assert!(url.starts_with("data:image/png;base64,"));
        })
        .join()
        .expect("worker thread");
    }

    #[test]
    fn png_data_url_prefixes_and_encodes() {
        let png = [137u8, 80, 78, 71, 13, 10, 26, 10]; // PNG magic
        let url = png_data_url(&png);
        assert!(url.starts_with("data:image/png;base64,"));
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(url.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        assert_eq!(decoded, png);
    }
}
