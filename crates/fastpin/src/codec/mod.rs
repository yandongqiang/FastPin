//! WIC image encoding (PNG / JPG / WebP) + CF_DIB clipboard. Used by overlay
//! confirm, the long-capture preview and --once-capture.

use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_ContainerFormatWebp, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapEncoder, IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STATFLAG_NONAME, STATSTG,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, PROPBAG2_TYPE_DATA,
};
use windows::Win32::System::Variant::{VARIANT, VT_R4};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::PCWSTR;

use crate::config::ImageFormat;
use crate::error::{Error, Result};
use crate::image_budget::{BUDGET, BudgetError};

/// Whether WIC can encode `format` on this machine.
///
/// JPEG ships with every Windows install; WebP comes from the optional
/// "Webp Image Extensions" package and is genuinely absent on a clean install
/// (encoding then fails with `WINCODEC_ERR_COMPONENTNOTFOUND`, 0x88982F50).
/// The settings page uses this to offer only formats that work here, and the
/// export path uses it to fall back instead of losing the screenshot.
pub fn format_available(format: ImageFormat) -> bool {
    use std::sync::OnceLock;
    // Probed once: creating an encoder is cheap but not free, and the answer
    // cannot change while the process runs.
    static PNG: OnceLock<bool> = OnceLock::new();
    static JPEG: OnceLock<bool> = OnceLock::new();
    static WEBP: OnceLock<bool> = OnceLock::new();
    let slot = match format {
        ImageFormat::Png => &PNG,
        ImageFormat::Jpeg => &JPEG,
        ImageFormat::Webp => &WEBP,
    };
    if let Some(available) = slot.get() {
        return *available;
    }
    // SAFETY: `probe_encoder` has no caller preconditions beyond FFI; it handles an
    // uninitialised COM apartment itself by returning `None`.
    match unsafe { probe_encoder(format) } {
        // A definitive answer (either way) is worth caching.
        Some(available) => {
            let _ = slot.set(available);
            available
        }
        // COM was not initialized on this thread. Caching `false` here would
        // mark PNG/JPEG unavailable for the rest of the process, so ask again
        // next time instead.
        None => false,
    }
}

/// `Some(available)` once COM can answer; `None` when this thread has not
/// initialized COM, where the failure says nothing about the codec.
///
/// # Safety
///
/// No caller contract beyond the WIC FFI itself: it only creates and drops COM
/// objects, and treats CO_E_NOTINITIALIZED as `None`. Could be a safe fn.
unsafe fn probe_encoder(format: ImageFormat) -> Option<bool> {
    // SAFETY: caller contract documented above; the WIC COM objects are created
    // and dropped locally and CO_E_NOTINITIALIZED is handled.
    unsafe {
        let container = match format {
            ImageFormat::Png => &GUID_ContainerFormatPng,
            ImageFormat::Jpeg => &GUID_ContainerFormatJpeg,
            ImageFormat::Webp => &GUID_ContainerFormatWebp,
        };
        match CoCreateInstance::<_, IWICImagingFactory>(
            &CLSID_WICImagingFactory,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(factory) => Some(factory.CreateEncoder(container, ptr::null()).is_ok()),
            // CO_E_NOTINITIALIZED (0x800401F0): the probe ran on a thread where
            // COM has not been initialized, so the answer is not meaningful.
            Err(e) if e.code().0 as u32 == 0x8004_01F0 => None,
            Err(_) => Some(false),
        }
    }
}

/// The format actually used for an export. A `.webp` selection on a machine
/// without the WebP codec exports PNG rather than failing, so a settings file
/// copied from another PC still saves the screenshot.
pub fn effective_format(requested: ImageFormat) -> ImageFormat {
    if format_available(requested) {
        requested
    } else {
        ImageFormat::Png
    }
}

pub fn encode_png_bgra(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<Vec<u8>> {
    encode_bgra(ImageFormat::Png, 90, pixels, width, height, stride)
}

/// 按统一预算把图片解码成 RGBA：文件大小 → 头部声明尺寸 → 解码后的真实尺寸
/// 三重检查都在这一处完成，输出缓冲也走 `BUDGET` 的可失败分配。历史缩略图、
/// 水印和剪贴板解码原先各自抄了一份同样的检查，现在共用这一份；任一关失败
/// 都返回 `None`，由调用方按原路径降级。
pub fn decode_image_budgeted(path: &Path) -> Option<image::RgbaImage> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    BUDGET.checked_len(meta.len()).ok()?;
    let (header_w, header_h) = image::image_dimensions(path).ok()?;
    BUDGET.checked_dims(header_w as u64, header_h as u64).ok()?;

    let decoded = image::open(path).ok()?.to_rgba8();
    let (w, h) = decoded.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    BUDGET.checked_dims(w as u64, h as u64).ok()?;
    let mut rgba = BUDGET.alloc_rgba(w as u64, h as u64).ok()?;
    rgba.copy_from_slice(decoded.as_raw());
    image::RgbaImage::from_raw(w, h, rgba)
}

/// Decode an image file into a tight BGRA buffer suitable for the clipboard DIB.
///
/// Image files are decoded as RGBA, so the R and B channels are swapped to reach
/// FastPin's internal BGRA convention. Returns `(bgra, width, height)`, or
/// `None` when the file cannot be decoded or has zero dimensions. Shared by the
/// history gallery, the settings grid, the collage and the image-split tools so
/// the channel order stays identical everywhere.
pub fn decode_bgra(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    // 三重检查在 `decode_image_budgeted` 里统一做；这里只负责 RGBA → BGRA。
    rgba_image_to_bgra(decode_image_budgeted(path)?)
}

/// Converts a decoded RGBA image into tight BGRA using the shared budget.
fn rgba_image_to_bgra(decoded: image::RgbaImage) -> Option<(Vec<u8>, u32, u32)> {
    let (w, h) = decoded.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let src = decoded.into_raw();
    // 第二次拷贝（RGBA → BGRA）同样走预算，不能用 infallible `vec!`。
    let mut bgra = BUDGET.alloc_rgba(w as u64, h as u64).ok()?;
    // `as_chunks` yields `&[u8; 4]` / `&mut [u8; 4]` so the swap stays in-bounds
    // and clippy's `chunks_exact` lint is silenced without losing the zip.
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bgra.as_chunks_mut::<4>().0.iter_mut())
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    Some((bgra, w, h))
}

const PNG_SIGNATURE: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10];

/// Decodes a registered `PNG` clipboard block (already sized by the caller).
/// Dimensions from the IHDR are checked against the shared budget before the
/// image crate allocates, then the decoded dimensions are checked again.
fn decode_png_bytes_bgra(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if bytes.len() < 24 || bytes.get(..8)? != PNG_SIGNATURE {
        return None;
    }
    BUDGET.checked_len(bytes.len() as u64).ok()?;
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    let header_w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let header_h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if header_w == 0 || header_h == 0 {
        return None;
    }
    BUDGET.checked_dims(header_w as u64, header_h as u64).ok()?;
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (w, h) = decoded.dimensions();
    BUDGET.checked_dims(w as u64, h as u64).ok()?;
    rgba_image_to_bgra(decoded)
}

/// `GlobalLock` / `GlobalUnlock` 的 RAII 配对。HGLOBAL 最终交给
/// `CreateStreamOnHGlobal(..., true)` 释放（内部 `GlobalFree`），若在
/// 编码后的拷贝/预算检查/分配失败路径上提前返回而忘了 `GlobalUnlock`，
/// 这块仍被锁定的内存就释放不掉。guard 保证任何退出路径都解锁。
struct LockedGlobal(HGLOBAL);

impl Drop for LockedGlobal {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the HGLOBAL this guard was created for right after a
        // successful GlobalLock, so exactly one matching unlock runs.
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

/// Encodes a BGRA buffer in `format`. `quality` is 1..=100 and only affects the
/// lossy formats; PNG ignores it.
///
/// JPG has no alpha channel, so it is encoded from a 24bpp BGR copy with the
/// alpha dropped rather than from the BGRA buffer: handing BGRA to the JPEG
/// encoder produces a file whose colours are read as BGRX, which is what a
/// silent alpha-flattened export looked like before this existed.
pub fn encode_bgra(
    format: ImageFormat,
    quality: u8,
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: u32,
) -> Result<Vec<u8>> {
    // Refuse an oversized or short input before touching WIC: `WritePixels`
    // reads `stride * height` bytes from this slice.
    let budget = BUDGET;
    budget.check_image(width as u64, height as u64, stride as u64, pixels.len())?;

    // The BGR copy lives as long as the encoder call it feeds.
    let bgr: Option<Vec<u8>> = if format == ImageFormat::Jpeg {
        Some(bgra_to_bgr(pixels, width, height, stride)?)
    } else {
        None
    };

    // SAFETY: `check_image` proved `pixels` holds stride*height bytes (and the BGR copy
    // width*3*height), which is what WritePixels reads. GlobalLock is null-checked, its
    // guard unlocks on every exit, and the copy reads the stream's logical size, which
    // is checked to fit inside the GlobalSize bytes of that block.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream: IStream =
            CreateStreamOnHGlobal(windows::Win32::Foundation::HGLOBAL::default(), true)?;
        let container = match format {
            ImageFormat::Png => &GUID_ContainerFormatPng,
            ImageFormat::Jpeg => &GUID_ContainerFormatJpeg,
            ImageFormat::Webp => &GUID_ContainerFormatWebp,
        };
        let encoder: IWICBitmapEncoder = factory.CreateEncoder(container, ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut bag: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame.ok_or_else(|| Error::new("WIC CreateNewFrame"))?;
        frame.Initialize(None)?;
        frame.SetSize(width, height)?;

        if let Some(bag) = bag.as_ref() {
            set_encoder_quality(bag, format, quality)?;
        }

        let (mut pf, out_stride) = match format {
            ImageFormat::Jpeg => (GUID_WICPixelFormat24bppBGR, width * 3),
            _ => (GUID_WICPixelFormat32bppBGRA, stride),
        };
        frame.SetPixelFormat(&mut pf)?;
        match bgr.as_deref() {
            Some(buf) => frame.WritePixels(height, out_stride, buf)?,
            None => frame.WritePixels(height, stride, pixels)?,
        }
        frame.Commit()?;
        encoder.Commit()?;

        // The stream's logical size is what the encoder wrote. GlobalSize is the
        // allocation size, which the HGLOBAL stream grows in chunks, so it can
        // be larger and the tail past the written bytes is not encoder output.
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let hg = GetHGlobalFromStream(&stream)?;
        let ptr = GlobalLock(hg);
        if ptr.is_null() {
            return Err(Error::new("GlobalLock failed for image stream"));
        }
        // 之后任何 `?` / 提前返回都由 guard 负责解锁。
        let _unlock = LockedGlobal(hg);
        let size = usize::try_from(stat.cbSize)
            .ok()
            .filter(|&n| n <= GlobalSize(hg))
            .ok_or_else(|| Error::new("image stream size exceeds its HGLOBAL"))?;
        // The encoded bytes of an in-budget image fit the budget; the copy out
        // of the HGLOBAL is fallible instead of an aborting `to_vec`.
        budget.checked_len(size as u64)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| BudgetError::AllocFailed { bytes: size as u64 })?;
        bytes.extend_from_slice(slice::from_raw_parts(ptr as *const u8, size));
        Ok(match format {
            // Kept as a cheap safety net: with the stream size above there is
            // normally nothing past IEND left to trim.
            ImageFormat::Png => trim_png(bytes),
            _ => bytes,
        })
    }
}

/// WIC expects `ImageQuality` as a float in 0.0..=1.0, but the UI exposes
/// 1..=100. Writing the raw byte made every setting above 1 clamp to 1.0 in
/// WIC, so changing 90 -> 10 still exported at maximum quality. Clamp the UI
/// value first, then normalize it into WIC's range. Pure so it can be tested
/// without COM.
fn wic_quality(quality: u32) -> f32 {
    quality.clamp(1, 100) as f32 / 100.0
}

/// Writes `ImageQuality` into the frame's encoder options. Only the lossy
/// formats declare it: asking a PNG encoder for a quality property is an error
/// on some WIC builds, and passing a property the encoder does not know is how
/// `CreateNewFrame` starts failing with `WINCODEC_ERR_UNSUPPORTEDPROPERTY`.
///
/// # Safety
///
/// `bag` must be the live option bag from `CreateNewFrame` (the reference type
/// already guarantees that); `name`/`value` outlive the Write. Could be a safe fn.
unsafe fn set_encoder_quality(bag: &IPropertyBag2, format: ImageFormat, quality: u8) -> Result<()> {
    // SAFETY: caller contract documented above; `bag` is the live option bag
    // from CreateNewFrame and the property names/values outlive this Write.
    unsafe {
        if !format.honours_quality() {
            return Ok(());
        }
        let name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
        let prop = PROPBAG2 {
            dwType: PROPBAG2_TYPE_DATA.0 as u32,
            vt: VT_R4,
            cfType: 0,
            dwHint: 0,
            pstrName: windows::core::PWSTR(name.as_ptr() as *mut u16),
            clsid: windows::core::GUID::zeroed(),
        };
        let mut value = VARIANT::default();
        // WIC's ImageQuality is a 4-byte float, not the byte `quality` reads as
        // elsewhere; VT_UI1 makes `IPropertyBag2::Write` fail with
        // WINCODEC_ERR_BADIMAGE (0x88982F8E, "位图属性类型异常").
        {
            let inner = &mut *value.Anonymous.Anonymous;
            inner.vt = VT_R4;
            inner.Anonymous.fltVal = wic_quality(quality as u32);
        }
        bag.Write(1, &prop, &value)
            .map_err(|e| Error::new(format!("WIC ImageQuality {quality}: {e}")))
    }
}

/// Flattens BGRA to the packed 24bpp BGR the JPEG encoder wants. Alpha is
/// dropped by compositing over white: a transparent screenshot region would
/// otherwise become black, which is not what the user saw on screen.
fn bgra_to_bgr(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<Vec<u8>> {
    let row_src = stride as usize;
    let row_min = width as usize * 4;
    if row_src < row_min {
        return Err(Error::new(format!(
            "JPEG source stride {row_src} is smaller than {row_min} bytes"
        )));
    }
    let row_dst = width as usize * 3;
    let needed = row_src
        .checked_mul(height as usize)
        .ok_or_else(|| Error::new("JPEG source size overflowed"))?;
    if pixels.len() < needed {
        return Err(Error::new(format!(
            "JPEG source needs {needed} bytes, got {}",
            pixels.len()
        )));
    }
    let total = row_dst
        .checked_mul(height as usize)
        .ok_or_else(|| Error::new("JPEG output size overflowed"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| BudgetError::AllocFailed {
            bytes: total as u64,
        })?;
    for y in 0..height as usize {
        let src = &pixels[y * row_src..y * row_src + row_min];
        for px in src.as_chunks::<4>().0 {
            let (b, g, r, a) = (px[0] as u32, px[1] as u32, px[2] as u32, px[3] as u32);
            if a == 255 {
                out.push(b as u8);
                out.push(g as u8);
                out.push(r as u8);
            } else {
                // Composite over white so a transparent pixel is not black.
                let inv = 255 - a;
                out.push(((b * a + 255 * inv) / 255) as u8);
                out.push(((g * a + 255 * inv) / 255) as u8);
                out.push(((r * a + 255 * inv) / 255) as u8);
            }
        }
    }
    Ok(out)
}

fn trim_png(mut bytes: Vec<u8>) -> Vec<u8> {
    const SIG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 8 || &bytes[..8] != SIG {
        return bytes;
    }
    let mut i = 8usize;
    while i + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        let ctype = &bytes[i + 4..i + 8];
        let next = i + 12 + len;
        if next > bytes.len() {
            break;
        }
        if ctype == b"IEND" {
            bytes.truncate(next);
            break;
        }
        i = next;
    }
    bytes
}

pub fn write_png_file(
    path: &Path,
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: u32,
) -> Result<()> {
    write_image_file(path, ImageFormat::Png, 90, pixels, width, height, stride)
}

/// Writes `pixels` to `path` in `format`. The caller owns the extension: this
/// writes bytes and never renames a file to match the format.
pub fn write_image_file(
    path: &Path,
    format: ImageFormat,
    quality: u8,
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: u32,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = encode_bgra(format, quality, pixels, width, height, stride)?;
    let mut f = File::create(path)?;
    f.write_all(&bytes)?;
    Ok(())
}

/// Size of the CF_DIB block `set_clipboard_dib` would allocate for a
/// `width x height` 32bpp image, header included. Pure, so callers can decide
/// to fall back to the PNG clipboard before copying ~1 GiB into a global block.
/// `None` when the dimensions or the total exceed the shared image budget.
pub fn dib_bytes(width: u32, height: u32) -> Option<usize> {
    let budget = BUDGET;
    let image = budget.checked_bytes(width as u64, height as u64, 4).ok()?;
    let header = std::mem::size_of::<BITMAPINFOHEADER>();
    budget.checked_len(image as u64 + header as u64).ok()
}

/// `OpenClipboard` 重试：资源管理器、输入法等程序会瞬时占用剪贴板，只试一次
/// 就把失败弹成错误框对用户是假故障。5 次、每次 30 ms；全部失败才返回错误。
fn open_clipboard_with_retry() -> windows::core::Result<()> {
    const ATTEMPTS: usize = 5;
    let mut last = None;
    for attempt in 0..ATTEMPTS {
        // SAFETY: OpenClipboard with a null owner HWND; no pointer arguments.
        match unsafe { OpenClipboard(Some(HWND::default())) } {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }
    Err(last.expect("clipboard open has at least one attempt"))
}

pub fn set_clipboard_dib(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<()> {
    let budget = BUDGET;
    // Checked before the `u32` math below: `width * 4 * height` used to wrap,
    // and the DIB copy reads `stride * height` bytes from `pixels`.
    budget.check_image(width as u64, height as u64, stride as u64, pixels.len())?;
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let packed_stride = width * 4;
    let image_size = budget.checked_bytes(width as u64, height as u64, 4)?;
    let total = budget.checked_len(image_size as u64 + header_size as u64)?;
    let image_size = image_size as u32;
    // SAFETY: the block is header+w*h*4 bytes and GlobalLock is null-checked; each row
    // copies w*4 bytes from a slice `check_image` proved holds stride*h (stride >= w*4).
    // Ownership passes to the clipboard on success; otherwise it is freed exactly once.
    unsafe {
        let hg = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total)?;
        let ptr = GlobalLock(hg) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err(Error::new("GlobalLock failed for DIB"));
        }
        let header = ptr as *mut BITMAPINFOHEADER;
        (*header).biSize = header_size as u32;
        (*header).biWidth = width as i32;
        // Bottom-up, not top-down: Windows' on-demand CF_DIB -> CF_BITMAP
        // synthesis fails for negative-height DIBs, and most paste targets
        // (WeChat, GDI+ apps) ask for exactly that format.
        (*header).biHeight = height as i32;
        (*header).biPlanes = 1;
        (*header).biBitCount = 32;
        (*header).biCompression = BI_RGB.0;
        (*header).biSizeImage = image_size;
        // 截图链路里 alpha 全 0 是异常（会让 Paste 目标显示黑图）；但用户从
        // 历史/设置里复制的文件可能是有意保留透明度的 PNG，不能一律抹掉。
        let all_alpha_zero = pixels
            .chunks_exact(stride as usize)
            .take(height as usize)
            .all(|row| (0..width as usize).all(|x| row[x * 4 + 3] == 0));
        let dest = ptr.add(header_size);
        for y in 0..height as usize {
            let src = (height as usize - 1 - y) * stride as usize;
            let dst = y * packed_stride as usize;
            std::ptr::copy_nonoverlapping(
                pixels.as_ptr().add(src),
                dest.add(dst),
                packed_stride as usize,
            );
            // 32bpp BI_RGB 的第 4 字节没有正式的 alpha 语义，但微信 / QQ /
            // Office 等 Paste 目标会把它当 alpha 用。桌面捕获的 alpha 有时全为 0
            // （DXGI/WIC 解码链路都可能出现），此时会被渲染成黑图；只在整张图
            // alpha 全 0 时纠正，保留真实透明图片的半透明通道。
            if all_alpha_zero {
                for x in 0..width as usize {
                    *dest.add(dst + x * 4 + 3) = 0xFF;
                }
            }
        }
        let _ = GlobalUnlock(hg);

        if let Err(e) = open_clipboard_with_retry() {
            let _ = GlobalFree(Some(hg));
            return Err(e.into());
        }
        let _ = EmptyClipboard();
        let handed_over = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hg.0)));
        // Close before reporting: an early return here would leave the whole
        // system's clipboard locked by this process.
        let _ = CloseClipboard();
        match handed_over {
            // On success the clipboard owns the block; freeing it would be a
            // double free.
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = GlobalFree(Some(hg));
                Err(e.into())
            }
        }
    }
}

/// Places PNG bytes on the clipboard under the registered `PNG` format. Used
/// when a CF_DIB copy would exceed the shared image budget (a 16k-tall capture
/// needs ~1 GiB for the DIB alone): browsers, Office and most chat apps paste
/// PNG directly, and targets that only understand CF_DIB get a normal paste
/// error instead of the app dying on a failed allocation.
pub fn set_clipboard_png(png: &[u8]) -> Result<()> {
    let wide: Vec<u16> = "PNG".encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer alive for the call.
    let format = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
    if format == 0 {
        return Err(Error::new("RegisterClipboardFormatW(PNG) failed"));
    }
    // SAFETY: the block is png.len() bytes and GlobalLock is null-checked before the
    // copy; ownership passes to the clipboard on success, otherwise freed exactly once.
    unsafe {
        let hg = GlobalAlloc(GMEM_MOVEABLE, png.len())?;
        let ptr = GlobalLock(hg) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err(Error::new("GlobalLock failed for PNG"));
        }
        std::ptr::copy_nonoverlapping(png.as_ptr(), ptr, png.len());
        let _ = GlobalUnlock(hg);
        if let Err(e) = open_clipboard_with_retry() {
            let _ = GlobalFree(Some(hg));
            return Err(e.into());
        }
        let _ = EmptyClipboard();
        let handed_over = SetClipboardData(format, Some(HANDLE(hg.0)));
        let _ = CloseClipboard();
        match handed_over {
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = GlobalFree(Some(hg));
                Err(e.into())
            }
        }
    }
}

/// Copies OCR / translation output. Mirrors `set_clipboard_dib`, including its
/// close-before-reporting rule.
pub fn set_clipboard_text(text: &str) -> Result<()> {
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    // SAFETY: the block is utf16.len()*2 bytes (NUL included) and GlobalLock is
    // null-checked; ownership passes to the clipboard on success, else freed once.
    unsafe {
        let hg = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, utf16.len() * 2)?;
        let ptr = GlobalLock(hg) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err(Error::new("GlobalLock failed for text"));
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
        let _ = GlobalUnlock(hg);

        if let Err(e) = open_clipboard_with_retry() {
            let _ = GlobalFree(Some(hg));
            return Err(e.into());
        }
        let _ = EmptyClipboard();
        let handed_over = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hg.0)));
        let _ = CloseClipboard();
        match handed_over {
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = GlobalFree(Some(hg));
                Err(e.into())
            }
        }
    }
}

/// Reads plain text (CF_UNICODETEXT) from the clipboard. Selection translation
/// uses it after synthesising Ctrl+C; a non-text clipboard is simply "no text".
pub fn get_clipboard_text() -> Result<Option<String>> {
    // SAFETY: FFI only. `IsClipboardFormatAvailable` takes a plain format id;
    // the clipboard handle is only dereferenced between Open/CloseClipboard.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return Ok(None);
        }
        open_clipboard_with_retry()?;
        let result = match GetClipboardData(CF_UNICODETEXT.0 as u32) {
            Ok(handle) if !handle.0.is_null() => {
                let global = HGLOBAL(handle.0);
                let ptr = GlobalLock(global) as *const u16;
                if ptr.is_null() {
                    Err(Error::new("GlobalLock failed for clipboard text"))
                } else {
                    let units = GlobalSize(global) / 2;
                    let mut text = Vec::with_capacity(units);
                    for i in 0..units {
                        let unit = *ptr.add(i);
                        if unit == 0 {
                            break;
                        }
                        text.push(unit);
                    }
                    let _ = GlobalUnlock(global);
                    Ok(Some(String::from_utf16_lossy(&text)))
                }
            }
            Ok(_) => Ok(None),
            Err(e) => Err(e.into()),
        };
        let _ = CloseClipboard();
        result
    }
}

/// Builds the payload that `SetClipboardData(CF_HDROP)` expects:
///
/// ```text
/// DROPFILES | path1 UTF-16 NUL | ... | pathN UTF-16 NUL | NUL
/// ```
///
/// `pFiles` is the byte offset to the file list, `fWide` is TRUE so the names
/// are UTF-16, and the list ends with *two* NULs (the last path's own NUL plus
/// the list terminator). Kept pure — no clipboard, no global memory — so the
/// layout can be verified by a unit test.
fn dropfiles_payload(paths: &[PathBuf]) -> Option<Vec<u8>> {
    use windows::Win32::UI::Shell::DROPFILES;

    // An empty CF_HDROP has no meaningful file list; refuse it up front.
    if paths.is_empty() {
        return None;
    }
    // DROPFILES is repr(C, packed(1)): DWORD + POINT(2 x LONG) + BOOL + BOOL.
    let header = std::mem::size_of::<DROPFILES>();
    debug_assert_eq!(header, 20);
    let mut bytes: Vec<u8> = Vec::new();

    // pFiles: offset from the start of DROPFILES to the first path.
    bytes.extend_from_slice(&(header as u32).to_le_bytes());
    // pt: POINT { x, y } — meaningful for drag/drop, ignored on the clipboard.
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    // fNC: FALSE — the point is not in the non-client area.
    bytes.extend_from_slice(&0u32.to_le_bytes());
    // fWide: TRUE — paths are UTF-16, not ANSI.
    bytes.extend_from_slice(&1u32.to_le_bytes());
    debug_assert_eq!(bytes.len(), header);

    for path in paths {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0); // per-path terminator
        let len = wide.len().checked_mul(2)?;
        BUDGET.checked_len(len as u64).ok()?;
        bytes.try_reserve_exact(len).ok()?;
        for unit in wide {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    // Extra NUL terminating the list itself (the "double NUL").
    bytes.extend_from_slice(&0u16.to_le_bytes());
    BUDGET.checked_len(bytes.len() as u64).ok()?;
    Some(bytes)
}

/// Puts several files on the clipboard as `CF_HDROP`, exactly like Explorer's
/// "Copy": chat apps and documents paste them as separate image files instead
/// of a single flattened bitmap. The HGLOBAL must be created, filled and handed
/// to `SetClipboardData` while the clipboard is open, so all of it happens in
/// one critical section and `CloseClipboard` runs before any early return.
pub fn set_clipboard_files(paths: &[PathBuf]) -> Result<()> {
    let bytes = dropfiles_payload(paths).ok_or_else(|| Error::new("没有可复制的文件"))?;
    // SAFETY: the block is bytes.len() bytes and GlobalLock is null-checked before the
    // copy; ownership passes to the clipboard on success, otherwise freed exactly once.
    unsafe {
        let hg = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len())?;
        let ptr = GlobalLock(hg) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err(Error::new("GlobalLock failed for CF_HDROP"));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(hg);

        if let Err(e) = open_clipboard_with_retry() {
            let _ = GlobalFree(Some(hg));
            return Err(e.into());
        }
        let _ = EmptyClipboard();
        let handed_over = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hg.0)));
        // Close before reporting, or an early return would leave the system
        // clipboard locked by this process.
        let _ = CloseClipboard();
        match handed_over {
            // On success the clipboard owns the block; freeing it is a double free.
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = GlobalFree(Some(hg));
                Err(e.into())
            }
        }
    }
}

/// 从剪贴板读取文本（仅 CF_UNICODETEXT）。失败/无内容返回 None。
pub fn clipboard_text() -> Option<String> {
    // SAFETY: the clipboard is open while its handle is used; the locked block is read
    // only within GlobalSize bytes (capped at 1 MiB) and unlocked before closing.
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok();
        let result = handle.and_then(|h| {
            let hg = HGLOBAL(h.0);
            let base = GlobalLock(hg);
            if base.is_null() {
                return None;
            }
            // 剪贴板文本也设上限：文本贴图还会被 text_raster 二次截断，
            // 这里先拒绝异常巨大的块，避免一次性扫完整个 HGLOBAL。
            const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;
            let bytes = GlobalSize(hg);
            if bytes == 0 || bytes > MAX_CLIPBOARD_TEXT_BYTES {
                let _ = GlobalUnlock(hg);
                return None;
            }
            let max_units = bytes / 2;
            let units = slice::from_raw_parts(base as *const u16, max_units);
            let len = units.iter().position(|&u| u == 0).unwrap_or(max_units);
            let text = String::from_utf16_lossy(&units[..len]);
            let _ = GlobalUnlock(hg);
            Some(text)
        });
        let _ = CloseClipboard();
        result.filter(|text| !text.is_empty())
    }
}

/// 从剪贴板读取 CF_HDROP 文件列表。
pub fn clipboard_files() -> Option<Vec<PathBuf>> {
    // SAFETY: the clipboard is open while the HDROP is used; each DragQueryFileW buffer
    // is sized from the length the previous call reported, plus the NUL.
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_HDROP.0 as u32).ok();
        let result = handle.and_then(|h| {
            let drop = HDROP(h.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            if count == 0 {
                return None;
            }
            let mut files = Vec::with_capacity(count as usize);
            for i in 0..count {
                let chars = DragQueryFileW(drop, i, None) as usize;
                if chars == 0 {
                    continue;
                }
                let mut buf = vec![0u16; chars + 1];
                DragQueryFileW(drop, i, Some(&mut buf[..]));
                files.push(PathBuf::from(std::ffi::OsString::from_wide(&buf[..chars])));
            }
            (!files.is_empty()).then_some(files)
        });
        let _ = CloseClipboard();
        result
    }
}

/// 从剪贴板读取图片，返回紧致 BGRA、尺寸与 stride。
///
/// 常见复制来源并不只提供 `CF_DIB + BI_RGB`：浏览器和截图工具常写注册格式
/// `PNG` / `image/png`，部分软件只给 `CF_DIBV5`，也有 32bpp `BI_BITFIELDS`
/// 或只给 `CF_BITMAP` 的程序。逐个尝试并按统一预算校验，任一格式成功即可。
pub fn clipboard_bgra() -> Option<(Vec<u8>, u32, u32, u32)> {
    let png_formats = clipboard_png_formats();
    // SAFETY: the clipboard is opened once and closed on every return path below;
    // each clipboard handle is only used while open, and GlobalLock pairs with
    // LockedGlobal's unlock on every exit (including `?`).
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = read_clipboard_image_bgra(png_formats);
        let _ = CloseClipboard();
        result
    }
}

/// Registers the image format names browsers / screenshot tools commonly use.
/// Zero means the name could not be registered and is skipped.
fn clipboard_png_formats() -> [u32; 2] {
    let mut formats = [0u32; 2];
    for (slot, name) in formats.iter_mut().zip(["PNG", "image/png"]) {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated and alive for the call.
        *slot = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
    }
    formats
}

/// # Safety
/// The clipboard must be open, and the process must not close it before this
/// returns. `format` is a clipboard format id.
unsafe fn read_clipboard_image_bgra(png_formats: [u32; 2]) -> Option<(Vec<u8>, u32, u32, u32)> {
    // SAFETY: the caller guarantees the clipboard is open and each helper only
    // touches clipboard handles / GDI objects while that contract holds.
    unsafe {
        for format in png_formats {
            if format != 0
                && let Some(image) = clipboard_png_bgra(format)
            {
                return Some(image);
            }
        }
        for format in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
            if let Some(image) = clipboard_dib_bgra(format) {
                return Some(image);
            }
        }
        let handle = GetClipboardData(CF_BITMAP.0 as u32).ok()?;
        clipboard_bitmap_bgra(handle)
    }
}

/// # Safety
/// The clipboard must be open for the duration of the call (see
/// [`read_clipboard_image_bgra`]).
unsafe fn clipboard_png_bgra(format: u32) -> Option<(Vec<u8>, u32, u32, u32)> {
    // SAFETY: clipboard is open per the caller's contract.
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        with_clipboard_block(handle, |bytes| {
            let (px, w, h) = decode_png_bytes_bgra(bytes)?;
            Some((px, w, h, w.checked_mul(4)?))
        })
    }
}

/// # Safety
/// The clipboard must be open for the duration of the call (see
/// [`read_clipboard_image_bgra`]).
unsafe fn clipboard_dib_bgra(format: u32) -> Option<(Vec<u8>, u32, u32, u32)> {
    // SAFETY: clipboard is open per the caller's contract.
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        with_clipboard_block(handle, decode_dib_bgra)
    }
}

/// # Safety
/// `handle` must be a live HGLOBAL returned by `GetClipboardData` while the
/// clipboard is open, and the closure must not retain the slice.
unsafe fn with_clipboard_block<R>(handle: HANDLE, f: impl FnOnce(&[u8]) -> Option<R>) -> Option<R> {
    // SAFETY: handle is a live clipboard HGLOBAL per contract; GlobalLock is
    // paired with LockedGlobal's unlock on every exit, and the slice covers the
    // GlobalSize reported by Windows.
    unsafe {
        let hg = HGLOBAL(handle.0);
        let base = GlobalLock(hg);
        if base.is_null() {
            return None;
        }
        // 任何提前返回 / panic 前的路径都会解锁。
        let _unlock = LockedGlobal(hg);
        let size = GlobalSize(hg);
        if size == 0 {
            return None;
        }
        let bytes = slice::from_raw_parts(base as *const u8, size);
        f(bytes)
    }
}

/// # Safety
/// `handle` must be a live HBITMAP returned by `GetClipboardData(CF_BITMAP)`
/// while the clipboard is open.
unsafe fn clipboard_bitmap_bgra(handle: HANDLE) -> Option<(Vec<u8>, u32, u32, u32)> {
    // SAFETY: handle is a live clipboard HBITMAP per contract; every GDI object
    // created here is released before returning.
    unsafe {
        let hbm = HBITMAP(handle.0);
        if hbm.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        let copied = GetObjectW(
            HGDIOBJ(handle.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut c_void),
        );
        if copied == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmPlanes != 1 {
            return None;
        }
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let image_size = BUDGET
            .checked_bytes(bm.bmWidth as u64, bm.bmHeight as u64, 4)
            .ok()?;
        let total = BUDGET
            .checked_len((image_size as u64).checked_add(header_size as u64)?)
            .ok()?;
        let mut buf = BUDGET.alloc_zeroed(total).ok()?;

        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = header_size as u32;
        bmi.bmiHeader.biWidth = bm.bmWidth;
        bmi.bmiHeader.biHeight = bm.bmHeight;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        bmi.bmiHeader.biSizeImage = image_size as u32;
        // 把同一份 header 写进缓冲区，复用 decode_dib_bgra 的行翻转与解码。
        std::ptr::copy_nonoverlapping(
            std::ptr::addr_of!(bmi.bmiHeader) as *const u8,
            buf.as_mut_ptr(),
            header_size,
        );
        let lines = GetDIBits(
            hdc,
            hbm,
            0,
            bm.bmHeight as u32,
            Some(buf.as_mut_ptr().add(header_size) as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        if lines == 0 {
            return None;
        }
        decode_dib_bgra(&buf)
    }
}

fn le_u16(data: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    Some(u16::from_le_bytes(data.get(at..end)?.try_into().ok()?))
}

fn le_u32(data: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(data.get(at..end)?.try_into().ok()?))
}

fn le_i32(data: &[u8], at: usize) -> Option<i32> {
    let end = at.checked_add(4)?;
    Some(i32::from_le_bytes(data.get(at..end)?.try_into().ok()?))
}

/// Scales one masked channel to 0..=255 (rounding), handling arbitrary masks.
fn scale_mask_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = (mask >> shift) as u64;
    if max == 0 {
        return 0;
    }
    let raw = ((value & mask) >> shift) as u64;
    ((raw * 255 + max / 2) / max) as u8
}

/// Decodes a CF_DIB / CF_DIBV5 memory block into tight BGRA. Pure so the
/// layout variants can be unit-tested without touching the global clipboard.
///
/// Supports 16/24/32bpp `BI_RGB`, `BI_BITFIELDS` and `BI_ALPHABITFIELDS`,
/// bottom-up and top-down rows, masks embedded in V4/V5 headers or following a
/// 40-byte BITMAPINFOHEADER. Anything outside the shared budget is rejected.
fn decode_dib_bgra(data: &[u8]) -> Option<(Vec<u8>, u32, u32, u32)> {
    const MIN_HEADER: usize = std::mem::size_of::<BITMAPINFOHEADER>();
    const BI_BITFIELDS_VALUE: u32 = 3;
    const BI_ALPHABITFIELDS_VALUE: u32 = 6;

    if data.len() < MIN_HEADER {
        return None;
    }
    let header_size = usize::try_from(le_u32(data, 0)?).ok()?;
    // 只接受标准 40 字节头与常见 V2/V3/V4/V5 扩展头；未知布局不能猜像素偏移。
    if !matches!(header_size, 40 | 52 | 56 | 108 | 124) || data.len() < header_size {
        return None;
    }
    let raw_height = le_i32(data, 8)?;
    let width = le_i32(data, 4)?.unsigned_abs() as u64;
    let height = raw_height.unsigned_abs() as u64;
    let planes = le_u16(data, 12)?;
    let bpp = le_u16(data, 14)? as u32;
    let compression = le_u32(data, 16)?;
    let clr_used = le_u32(data, 32)? as u64;
    if width == 0 || height == 0 || planes != 1 || !matches!(bpp, 16 | 24 | 32) {
        return None;
    }
    let top_down = raw_height < 0;

    let bitfields = match compression {
        0 => false,
        BI_BITFIELDS_VALUE | BI_ALPHABITFIELDS_VALUE => true,
        _ => return None,
    };
    let extra_mask_bytes: u64 = if bitfields && header_size == 40 {
        if compression == BI_ALPHABITFIELDS_VALUE {
            16
        } else {
            12
        }
    } else {
        0
    };
    let (r_mask, g_mask, b_mask, a_mask) = if bitfields {
        let r = le_u32(data, 40)?;
        let g = le_u32(data, 44)?;
        let b = le_u32(data, 48)?;
        let a =
            if header_size >= 56 || (header_size == 40 && compression == BI_ALPHABITFIELDS_VALUE) {
                le_u32(data, 52)?
            } else {
                0
            };
        if r == 0 || g == 0 || b == 0 {
            return None;
        }
        if bpp < 32 && [r, g, b, a].iter().any(|&mask| (mask >> bpp) != 0) {
            return None;
        }
        (r, g, b, a)
    } else if bpp == 16 {
        (0x7C00, 0x03E0, 0x001F, 0)
    } else {
        (0, 0, 0, 0)
    };

    BUDGET.checked_dims(width, height).ok()?;
    let palette_bytes = clr_used.checked_mul(4)?;
    let offset = (header_size as u64)
        .checked_add(extra_mask_bytes)?
        .checked_add(palette_bytes)?;
    let stride = width.checked_mul(bpp as u64)?.div_ceil(32).checked_mul(4)?;
    let data_len = stride.checked_mul(height)?;
    let needed = offset.checked_add(data_len)?;
    if needed > data.len() as u64 {
        return None;
    }
    let offset = usize::try_from(offset).ok()?;
    let stride = usize::try_from(stride).ok()?;
    let data_len = usize::try_from(data_len).ok()?;
    let src = data.get(offset..offset.checked_add(data_len)?)?;

    let w_usize = usize::try_from(width).ok()?;
    let h_usize = usize::try_from(height).ok()?;
    let bytes_per_pixel = (bpp / 8) as usize;
    let mut out = BUDGET.alloc_rgba(width, height).ok()?;
    for y in 0..h_usize {
        let row = if top_down { y } else { (h_usize - 1) - y };
        let line_start = row.checked_mul(stride)?;
        let line = src.get(line_start..line_start.checked_add(stride)?)?;
        let row_base = y.checked_mul(w_usize)?.checked_mul(4)?;
        for x in 0..w_usize {
            let s = x.checked_mul(bytes_per_pixel)?;
            let px = line.get(s..s.checked_add(bytes_per_pixel)?)?;
            let (b, g, r, a) = if bitfields {
                let value = match bpp {
                    16 => u32::from(le_u16(px, 0)?),
                    24 => (px[0] as u32) | ((px[1] as u32) << 8) | ((px[2] as u32) << 16),
                    _ => u32::from_le_bytes(px.try_into().ok()?),
                };
                (
                    scale_mask_channel(value, b_mask),
                    scale_mask_channel(value, g_mask),
                    scale_mask_channel(value, r_mask),
                    if a_mask != 0 {
                        scale_mask_channel(value, a_mask)
                    } else {
                        255
                    },
                )
            } else if bpp == 16 {
                let value = u32::from(le_u16(px, 0)?);
                (
                    scale_mask_channel(value, 0x001F),
                    scale_mask_channel(value, 0x03E0),
                    scale_mask_channel(value, 0x7C00),
                    255,
                )
            } else if bpp == 24 {
                (px[0], px[1], px[2], 255)
            } else {
                (px[0], px[1], px[2], px[3])
            };
            let d = row_base.checked_add(x.checked_mul(4)?)?;
            let dst = out.get_mut(d..d.checked_add(4)?)?;
            dst.copy_from_slice(&[b, g, r, a]);
        }
    }
    Some((out, width as u32, height as u32, width as u32 * 4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    const SIG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10];

    #[test]
    fn wic_quality_normalizes_the_ui_range() {
        assert_eq!(
            wic_quality(1),
            0.01_f32,
            "1 maps to the lowest non-zero WIC quality"
        );
        assert_eq!(
            wic_quality(50),
            0.5_f32,
            "50 maps to the middle of WIC's range"
        );
        assert_eq!(
            wic_quality(100),
            1.0_f32,
            "100 maps to the top of WIC's range"
        );
        assert_eq!(wic_quality(0), 0.01_f32, "values below 1 clamp up");
        assert_eq!(wic_quality(101), 1.0_f32, "values above 100 clamp down");
        assert_eq!(
            wic_quality(u32::MAX),
            1.0_f32,
            "a far out-of-range value still clamps down"
        );
    }

    #[test]
    fn encode_png_has_signature_and_iend() {
        // SAFETY: COM init on the test thread; no pointer arguments.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let pixels: Vec<u8> = vec![
            0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
        ];
        let bytes = encode_png_bgra(&pixels, 2, 2, 8).expect("png");
        assert_eq!(&bytes[..8], SIG, "missing PNG signature");
        assert!(bytes.windows(4).any(|w| w == b"IEND"));
        assert!(bytes.len() > 32);
    }

    #[test]
    fn encode_png_rejects_short_and_oversized_buffers() {
        // 2x2 at stride 8 needs 16 bytes; fewer must be an error rather than
        // a read past the slice inside WIC.
        let err = encode_png_bgra(&[0u8; 8], 2, 2, 8).unwrap_err();
        assert!(err.to_string().contains("16"), "{err}");
        // A side past the shared budget is refused before WIC is created.
        let err = encode_png_bgra(&[], 16_385, 1, 16_385 * 4).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("16385"), "{msg}");
        assert!(msg.contains("16384"), "{msg}");
    }

    #[test]
    fn jpeg_and_webp_encoders_produce_their_own_containers() {
        // SAFETY: COM init on the test thread; no pointer arguments.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // A 16x16 opaque BGRA block: big enough for both encoders to work.
        let mut pixels = vec![0u8; 16 * 16 * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[40, 80, 120, 255]);
        }

        assert!(format_available(ImageFormat::Png), "PNG ships with WIC");
        let jpg = encode_bgra(ImageFormat::Jpeg, 85, &pixels, 16, 16, 64).expect("jpeg");
        assert_eq!(&jpg[..2], &[0xFF, 0xD8], "JPEG SOI");
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9], "JPEG EOI");
        // The output is exactly the stream's bytes: a second encode of the same
        // input is byte-identical (no uninitialised allocation tail).
        let jpg2 = encode_bgra(ImageFormat::Jpeg, 85, &pixels, 16, 16, 64).expect("jpeg");
        assert_eq!(jpg, jpg2);

        let png = encode_bgra(ImageFormat::Png, 85, &pixels, 16, 16, 64).expect("png");
        assert_eq!(&png[..8], SIG);

        // WebP is an optional Windows codec. When present it must encode; when
        // absent the export path must fall back rather than lose the image.
        if format_available(ImageFormat::Webp) {
            let webp = encode_bgra(ImageFormat::Webp, 85, &pixels, 16, 16, 64).expect("webp");
            assert_eq!(&webp[..4], b"RIFF");
            assert_eq!(&webp[8..12], b"WEBP");
            // RIFF size + 8 header bytes is the whole file: nothing trails it.
            let riff = u32::from_le_bytes(webp[4..8].try_into().unwrap()) as usize;
            assert_eq!(webp.len(), riff + 8, "no bytes past the RIFF chunk");
        } else {
            assert_eq!(
                effective_format(ImageFormat::Webp),
                ImageFormat::Png,
                "a missing WebP codec falls back to PNG"
            );
        }
    }

    /// JPEG has no alpha. A transparent region must flatten to white, not to
    /// the black a naive alpha drop produces.
    #[test]
    fn jpeg_flattens_transparency_over_white() {
        // Two pixels: opaque red, fully transparent.
        let pixels: Vec<u8> = vec![0, 0, 255, 255, 0, 0, 0, 0];
        let bgr = bgra_to_bgr(&pixels, 2, 1, 8).expect("bgr");
        assert_eq!(&bgr[..3], &[0, 0, 255], "opaque red stays red");
        assert_eq!(&bgr[3..], &[255, 255, 255], "transparent becomes white");
    }

    #[test]
    fn jpeg_refuses_a_short_source_buffer() {
        // 2x1 at stride 8 needs 8 bytes; 4 must be refused, not read past.
        let err = bgra_to_bgr(&[0u8; 4], 2, 1, 8).unwrap_err();
        assert!(err.to_string().contains('8'), "{err}");
    }

    /// Diagnosis for 'copy-only pastes nothing' / 'pasted image is black': the
    /// DIB must come back out of the clipboard with the same RGB pixels and an
    /// opaque alpha byte. The clipboard is process-global, so all DIB assertions
    /// live in this one test to avoid parallel tests racing for ownership.
    #[test]
    fn clipboard_dib_round_trip() {
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, OpenClipboard,
        };
        use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

        // Input alpha is zero on purpose: capture/DXGI/WIC paths can produce
        // that, and a 32bpp CF_DIB with alpha=0 pastes as a black image in
        // several chat apps. `set_clipboard_dib` must force it to 255.
        let pixels: Vec<u8> = vec![1, 2, 3, 0, 5, 6, 7, 0, 9, 10, 11, 0, 13, 14, 15, 0];
        set_clipboard_dib(&pixels, 2, 2, 8).expect("set_clipboard_dib");

        // SAFETY: test-only; the clipboard is open, GlobalLock is asserted non-null, and
        // the slice covers GlobalSize bytes of the block set just above (header + 16).
        unsafe {
            OpenClipboard(Some(HWND::default())).expect("OpenClipboard");
            let h = GetClipboardData(CF_DIB.0 as u32).expect("GetClipboardData(CF_DIB)");
            let h = windows::Win32::Foundation::HGLOBAL(h.0 as *mut _);
            let size = GlobalSize(h);
            let ptr = GlobalLock(h) as *const u8;
            assert!(!ptr.is_null());
            let data = std::slice::from_raw_parts(ptr, size);
            let header = &*(data.as_ptr() as *const BITMAPINFOHEADER);
            assert_eq!(header.biWidth, 2);
            assert_eq!(header.biHeight, 2, "bottom-up DIB");
            let image = &data[std::mem::size_of::<BITMAPINFOHEADER>()..];
            // Bottom-up: the first stored row is the last source row.
            assert_eq!(
                image,
                &[9, 10, 11, 255, 13, 14, 15, 255, 1, 2, 3, 255, 5, 6, 7, 255]
            );
            let _ = GlobalUnlock(h);
            let _ = CloseClipboard();
        }
    }

    #[test]
    fn dib_bytes_is_bounded_and_matches_the_header_math() {
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        assert_eq!(dib_bytes(0, 0), Some(header));
        assert_eq!(dib_bytes(2, 3), Some(2 * 3 * 4 + header));
        // The largest square the side caps allow is exactly 1 GiB + header,
        // still inside the 1 GiB + 128 MiB budget.
        assert_eq!(dib_bytes(16_384, 16_384), Some(1024 * 1024 * 1024 + header));
        // One pixel over a side, and a wrapped u32 product, are refused.
        assert_eq!(dib_bytes(16_385, 1), None);
        assert_eq!(dib_bytes(u32::MAX, u32::MAX), None);
    }

    /// Pure CF_HDROP layout check — no clipboard access. The header must be a
    /// valid DROPFILES, and the file list must be UTF-16 with a double NUL.
    #[test]
    fn dropfiles_payload_is_unicode_and_double_nul_terminated() {
        use windows::Win32::UI::Shell::DROPFILES;

        assert!(dropfiles_payload(&[]).is_none(), "empty lists are refused");
        let paths = vec![
            PathBuf::from(r"C:\pics\一.png"),
            PathBuf::from(r"D:\pics\second.jpg"),
        ];
        let bytes = dropfiles_payload(&paths).expect("payload");
        let header_size = std::mem::size_of::<DROPFILES>();
        assert_eq!(header_size, 20);
        assert!(bytes.len() >= header_size);

        let header: DROPFILES =
            // SAFETY: `bytes` holds at least size_of::<DROPFILES>() bytes (asserted above);
            // read_unaligned copes with the packed layout.
            unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const DROPFILES) };
        assert_eq!(
            header.pFiles as usize, header_size,
            "wrong file-list offset"
        );
        // DROPFILES is packed(1): copy the packed fields out before asserting,
        // otherwise `assert_eq!` would take an unaligned reference to them.
        let f_nc = header.fNC.0;
        let f_wide = header.fWide.0;
        assert_eq!(f_nc, 0, "clipboard data is not a non-client drag");
        assert_eq!(f_wide, 1, "paths must be UTF-16");

        let list = &bytes[header_size..];
        assert_eq!(list.len() % 2, 0, "UTF-16 payload must be word aligned");
        let units: Vec<u16> = list
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let expected: Vec<u16> = paths
            .iter()
            .flat_map(|p| {
                let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
                wide.push(0);
                wide
            })
            .chain([0])
            .collect();
        assert_eq!(units, expected, "paths must be NUL separated + list NUL");
        assert_eq!(units.iter().rev().take(2).filter(|&&u| u == 0).count(), 2);
    }

    fn dib_header(w: i32, h: i32, bpp: u16, compression: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&40u32.to_le_bytes()); // biSize
        bytes.extend_from_slice(&w.to_le_bytes());
        bytes.extend_from_slice(&h.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        bytes.extend_from_slice(&bpp.to_le_bytes());
        bytes.extend_from_slice(&compression.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
        bytes.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        bytes.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        bytes.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        bytes.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
        assert_eq!(bytes.len(), 40);
        bytes
    }

    #[test]
    fn decode_dib_bi_rgb_24_bottom_up_and_32_top_down() {
        // 2x2 24bpp bottom-up: stored rows are bottom (blue, green) then top
        // (red, white); each row is padded to 4 bytes.
        let mut data = dib_header(2, 2, 24, 0);
        data.extend_from_slice(&[
            255, 0, 0, 0, 255, 0, 0, 0, // bottom row: blue, green, pad
            0, 0, 255, 255, 255, 255, 0, 0, // top row: red, white, pad
        ]);
        let (px, w, h, stride) = decode_dib_bgra(&data).expect("24bpp BI_RGB");
        assert_eq!((w, h, stride), (2, 2, 8));
        assert_eq!(
            px,
            vec![
                0, 0, 255, 255, 255, 255, 255, 255, // top: red, white
                255, 0, 0, 255, 0, 255, 0, 255, // bottom: blue, green
            ]
        );

        // Negative height is top-down; 32bpp BI_RGB keeps the fourth byte.
        let mut top = dib_header(2, -1, 32, 0);
        top.extend_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);
        let (px, w, h, stride) = decode_dib_bgra(&top).expect("32bpp top-down");
        assert_eq!((w, h, stride), (2, 1, 8));
        assert_eq!(px, vec![10, 20, 30, 40, 50, 60, 70, 80]);
    }

    #[test]
    fn decode_dib_bi_bitfields_with_40_byte_header_uses_following_masks() {
        let mut data = dib_header(1, 1, 32, 3); // BI_BITFIELDS
        data.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        data.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        data.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        data.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]); // BGRX pixel
        let (px, w, h, _) = decode_dib_bgra(&data).expect("BI_BITFIELDS 40");
        assert_eq!((w, h), (1, 1));
        assert_eq!(px, vec![0x33, 0x22, 0x11, 255]);
    }

    #[test]
    fn decode_dib_v4_bitfields_uses_header_masks_and_alpha() {
        let mut data = dib_header(1, 1, 32, 3);
        data.resize(108, 0); // BITMAPV4HEADER
        data[0..4].copy_from_slice(&108u32.to_le_bytes());
        data[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        data[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        data[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        data[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        data.extend_from_slice(&[0x33, 0x22, 0x11, 0x80]);
        let (px, w, h, _) = decode_dib_bgra(&data).expect("V4 BI_BITFIELDS");
        assert_eq!((w, h), (1, 1));
        assert_eq!(px, vec![0x33, 0x22, 0x11, 0x80]);
    }

    #[test]
    fn decode_dib_bi_alphabitfields_reads_four_masks() {
        let mut data = dib_header(1, 1, 32, 6); // BI_ALPHABITFIELDS
        data.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        data.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        data.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        data.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
        data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0x80]);
        let (px, w, h, _) = decode_dib_bgra(&data).expect("BI_ALPHABITFIELDS");
        assert_eq!((w, h), (1, 1));
        assert_eq!(px, vec![0xAA, 0xBB, 0xCC, 0x80]);
    }

    #[test]
    fn decode_dib_rejects_unsupported_or_truncated_blocks() {
        assert!(decode_dib_bgra(&[]).is_none());
        assert!(decode_dib_bgra(&dib_header(1, 1, 32, 0)[..20]).is_none());

        let mut unknown_header = dib_header(1, 1, 32, 0);
        unknown_header[0..4].copy_from_slice(&64u32.to_le_bytes());
        assert!(decode_dib_bgra(&unknown_header).is_none());

        assert!(decode_dib_bgra(&dib_header(1, 1, 8, 0)).is_none());
        assert!(decode_dib_bgra(&dib_header(1, 1, 32, 4)).is_none());
        assert!(decode_dib_bgra(&dib_header(1, 1, 32, 3)).is_none());
        assert!(decode_dib_bgra(&dib_header(16_385, 1, 32, 0)).is_none());

        let mut short = dib_header(1, 1, 32, 0);
        short.extend_from_slice(&[0u8; 3]);
        assert!(decode_dib_bgra(&short).is_none());
    }

    #[test]
    fn decode_png_bytes_checks_signature_and_ihdr_budget() {
        assert!(decode_png_bytes_bgra(&[]).is_none());
        assert!(decode_png_bytes_bgra(b"not a png at all, still too short").is_none());

        let mut header = Vec::new();
        header.extend_from_slice(SIG);
        header.extend_from_slice(&13u32.to_be_bytes());
        header.extend_from_slice(b"IHDR");
        header.extend_from_slice(&16_385u32.to_be_bytes());
        header.extend_from_slice(&1u32.to_be_bytes());
        assert!(
            decode_png_bytes_bgra(&header).is_none(),
            "oversized IHDR must be rejected before decoding"
        );
    }

    #[test]
    fn decode_png_bytes_round_trips_bgra_through_png_encoder() {
        // SAFETY: COM init on the test thread; no pointer arguments.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let pixels: Vec<u8> = vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ];
        let png = encode_png_bgra(&pixels, 2, 2, 8).expect("png");
        let (decoded, w, h) = decode_png_bytes_bgra(&png).expect("clipboard PNG decode");
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, pixels);
    }
}
