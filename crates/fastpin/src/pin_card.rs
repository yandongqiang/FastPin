//! 万能贴图里的文件 / 文件夹信息卡片。
//!
//! 剪贴板 `CF_HDROP` 里是非图片文件时，不再把路径拼成一段文本，而是按
//! Windows 资源管理器的信息卡样式渲染成位图：类型徽标、文件名、类型 /
//! 大小 / 修改时间、完整路径。卡片本身就是贴图图像，所以复制、保存、拼接
//! 与普通图片贴图走完全相同的链路。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{Error, Result};
use crate::overlay::bubble::Font;
use crate::overlay::text_raster;

/// 卡片统一宽度，避免多文件时忽宽忽窄。
pub(crate) const CARD_WIDTH: u32 = 420;
const CARD_PAD: u32 = 16;
const ROW_HEIGHT: u32 = 66;
const ROW_GAP: u32 = 8;
const ICON_SIZE: u32 = 42;
const TEXT_X: u32 = CARD_PAD + ICON_SIZE + 12;
const TEXT_MAX_WIDTH: f32 = (CARD_WIDTH - TEXT_X - CARD_PAD) as f32;
/// 一次最多列出 5 项，其余合并成「还有 N 项未显示」，避免超多选时窗口失控。
const MAX_ROWS: usize = 5;

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff" | "ico"
    )
}

/// 可交给图片贴图直接查看的扩展名。
pub(crate) fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| is_image_ext(&ext.to_ascii_lowercase()))
}

/// 把字节数格式化成紧凑、易读的大小。
pub(crate) fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn format_modified(time: SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y-%m-%d %H:%M").to_string()
}

fn kind_for_extension(ext: &str) -> &'static str {
    match ext {
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff" | "ico" => "图片",
        "txt" | "md" | "log" | "ini" | "json" | "toml" | "yaml" | "yml" | "xml" => "文本",
        "doc" | "docx" => "Word 文档",
        "xls" | "xlsx" | "csv" => "Excel 表格",
        "ppt" | "pptx" => "PPT 演示文稿",
        "pdf" => "PDF 文档",
        "zip" | "rar" | "7z" | "tar" | "gz" => "压缩包",
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" => "视频",
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" => "音频",
        "exe" | "msi" => "应用程序",
        _ => "文件",
    }
}

#[derive(Clone, Copy)]
struct Accent {
    /// BGRA 颜色，与贴图缓冲区通道顺序一致。
    bg: [u8; 3],
    fg: [u8; 3],
}

fn accent_for(is_dir: bool, ext: &str) -> Accent {
    if is_dir {
        // 文件夹：暖黄色
        Accent {
            bg: [176, 228, 255],
            fg: [10, 78, 146],
        }
    } else if is_image_ext(ext) {
        // 图片：蓝色
        Accent {
            bg: [254, 232, 214],
            fg: [175, 64, 30],
        }
    } else if matches!(
        ext,
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pdf" | "txt" | "md"
    ) {
        // 文档：绿色
        Accent {
            bg: [224, 246, 224],
            fg: [30, 115, 60],
        }
    } else {
        // 其它文件：中性灰蓝
        Accent {
            bg: [244, 240, 238],
            fg: [81, 65, 55],
        }
    }
}

struct RowInfo {
    name: String,
    detail: String,
    path: String,
    badge: String,
    accent: Accent,
}

fn describe(path: &Path) -> RowInfo {
    let meta = std::fs::metadata(path).ok();
    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let kind = if is_dir {
        "文件夹".to_string()
    } else {
        kind_for_extension(&ext).to_string()
    };
    let mut parts = vec![kind];
    if let Some(meta) = &meta {
        if meta.is_file() {
            parts.push(format_size(meta.len()));
        }
        if let Ok(modified) = meta.modified() {
            parts.push(format_modified(modified));
        }
    }
    let badge = if is_dir {
        "DIR".to_string()
    } else if ext.is_empty() {
        "FILE".to_string()
    } else {
        ext.chars().take(4).collect::<String>().to_ascii_uppercase()
    };
    RowInfo {
        name,
        detail: parts.join(" · "),
        path: path.display().to_string(),
        badge,
        accent: accent_for(is_dir, &ext),
    }
}

/// 把一段单行文本缩到 `max_width` 内，超出时保留前缀并追加省略号。
fn fit_text(text: &str, size: f64, bold: bool, max_width: f32) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let font = Font { size, bold };
    if text_raster::measure(&flat, font, None).width <= f64::from(max_width) {
        return flat;
    }
    let chars: Vec<char> = flat.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if text_raster::measure(&candidate, font, None).width <= f64::from(max_width) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

fn blend_pixel(dst: &mut [u8], src: &[u8]) {
    let a = src[3] as u32;
    if a == 0 {
        return;
    }
    if a == 255 {
        dst.copy_from_slice(src);
        return;
    }
    let inv = 255 - a;
    for i in 0..3 {
        dst[i] = (src[i] as u32 + (dst[i] as u32 * inv + 127) / 255).min(255) as u8;
    }
    dst[3] = 255;
}

/// 卡片画布（紧致 BGRA，不透明白底）。
struct Canvas {
    w: u32,
    h: u32,
    buf: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Result<Self> {
        let len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| Error::new("文件卡片尺寸溢出"))?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)
            .map_err(|_| Error::new("文件卡片内存不足"))?;
        // 不透明白底（BGRA 与 RGBA 的白相同）。
        buf.resize(len, 255u8);
        Ok(Self { w, h, buf })
    }

    fn fill_rounded_rect(
        &mut self,
        x0: u32,
        y0: u32,
        rw: u32,
        rh: u32,
        radius: f32,
        color: [u8; 3],
    ) {
        for y in 0..rh {
            for x in 0..rw {
                let dx = x as f32 + 0.5;
                let dy = y as f32 + 0.5;
                let cx = dx.min(rw as f32 - dx).max(0.0);
                let cy = dy.min(rh as f32 - dy).max(0.0);
                let outside = if cx < radius && cy < radius {
                    let ox = radius - cx;
                    let oy = radius - cy;
                    ox * ox + oy * oy > radius * radius
                } else {
                    false
                };
                if outside {
                    continue;
                }
                let px = x0 + x;
                let py = y0 + y;
                if px >= self.w || py >= self.h {
                    continue;
                }
                let idx = ((py * self.w + px) * 4) as usize;
                if idx + 4 <= self.buf.len() {
                    self.buf[idx] = color[0];
                    self.buf[idx + 1] = color[1];
                    self.buf[idx + 2] = color[2];
                    self.buf[idx + 3] = 255;
                }
            }
        }
    }

    /// 画一段文字，返回绘制尺寸（失败返回 `None`，调用方忽略装饰即可）。
    fn draw_text(
        &mut self,
        text: &str,
        x: u32,
        y: u32,
        size: f64,
        bold: bool,
        color: [u8; 3],
    ) -> Option<(u32, u32)> {
        if text.is_empty() {
            return None;
        }
        let r = color[2] as u32;
        let g = color[1] as u32;
        let b = color[0] as u32;
        let argb = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        let (src, sw, sh) = text_raster::rasterize_weighted(text, size, bold, argb).ok()?;
        for sy in 0..sh {
            let dy = y + sy;
            if dy >= self.h {
                break;
            }
            for sx in 0..sw {
                let dx = x + sx;
                if dx >= self.w {
                    break;
                }
                let si = ((sy * sw + sx) * 4) as usize;
                let di = ((dy * self.w + dx) * 4) as usize;
                if si + 4 <= src.len() && di + 4 <= self.buf.len() {
                    blend_pixel(&mut self.buf[di..di + 4], &src[si..si + 4]);
                }
            }
        }
        Some((sw, sh))
    }
}

/// 渲染文件 / 文件夹信息卡片，返回紧致 BGRA 像素与尺寸。
pub(crate) fn render_file_card(paths: &[PathBuf]) -> Result<(Vec<u8>, u32, u32)> {
    if paths.is_empty() {
        return Err(Error::new("没有可贴图的文件"));
    }
    let rows = paths.len().min(MAX_ROWS);
    let overflow = paths.len().saturating_sub(MAX_ROWS);
    let mut height =
        CARD_PAD * 2 + rows as u32 * ROW_HEIGHT + rows.saturating_sub(1) as u32 * ROW_GAP;
    if overflow > 0 {
        height += 24;
    }
    let width = CARD_WIDTH;
    let mut canvas = Canvas::new(width, height)?;

    let name_color = [55u8, 41, 31]; // #1F2937
    let detail_color = [125u8, 110, 100]; // #646E7D
    let path_color = [145u8, 130, 120]; // #788291

    for (i, path) in paths.iter().take(MAX_ROWS).enumerate() {
        let info = describe(path);
        let top = CARD_PAD + i as u32 * (ROW_HEIGHT + ROW_GAP);
        let icon_y = top + (ROW_HEIGHT - ICON_SIZE) / 2;
        canvas.fill_rounded_rect(CARD_PAD, icon_y, ICON_SIZE, ICON_SIZE, 10.0, info.accent.bg);
        // 徽标文字按宽度自适应：长扩展名（DOCX）仍放不下就截短。
        let badge = fit_text(&info.badge, 10.5, true, (ICON_SIZE - 8) as f32);
        let badge_measured = text_raster::measure(
            &badge,
            Font {
                size: 10.5,
                bold: true,
            },
            None,
        );
        canvas.draw_text(
            &badge,
            CARD_PAD + ICON_SIZE.saturating_sub(badge_measured.width.ceil() as u32) / 2,
            icon_y + ICON_SIZE.saturating_sub(badge_measured.height.ceil() as u32) / 2,
            10.5,
            true,
            info.accent.fg,
        );

        let name = fit_text(&info.name, 15.0, true, TEXT_MAX_WIDTH);
        canvas.draw_text(&name, TEXT_X, top + 3, 15.0, true, name_color);
        let detail = fit_text(&info.detail, 11.5, false, TEXT_MAX_WIDTH);
        canvas.draw_text(&detail, TEXT_X, top + 27, 11.5, false, detail_color);
        let path_text = fit_text(&info.path, 11.0, false, TEXT_MAX_WIDTH);
        canvas.draw_text(&path_text, TEXT_X, top + 45, 11.0, false, path_color);
    }

    if overflow > 0 {
        let note = format!("还有 {overflow} 项未显示");
        let y = height - CARD_PAD - 16;
        canvas.draw_text(&note, CARD_PAD, y, 11.5, false, detail_color);
    }
    Ok((canvas.buf, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_extensions_are_case_insensitive() {
        for name in [
            "a.png", "b.JPG", "c.jpeg", "d.WebP", "e.bmp", "f.gif", "g.tiff",
        ] {
            assert!(is_image_path(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "b.pdf", "noext", "folder.png.txt"] {
            assert!(!is_image_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn size_formatting_has_expected_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024 / 2), "1.50 GB");
    }

    #[test]
    fn long_text_is_truncated_with_an_ellipsis() {
        let short = fit_text("hello", 14.0, false, 300.0);
        assert_eq!(short, "hello");
        let long = "很长的文件名".repeat(30);
        let fitted = fit_text(&long, 14.0, false, 120.0);
        assert!(fitted.ends_with('…'), "{fitted}");
        assert!(
            text_raster::measure(
                &fitted,
                Font {
                    size: 14.0,
                    bold: false
                },
                None
            )
            .width
                <= 120.0,
            "fitted text should fit its box: {fitted}"
        );
    }

    #[test]
    fn render_card_returns_bgra_with_expected_width() {
        let path = PathBuf::from("C:\\Windows\\System32\\notepad.exe");
        let (px, w, h) = render_file_card(&[path]).expect("card");
        assert_eq!(w, CARD_WIDTH);
        assert!(h > CARD_PAD * 2, "card needs room for its row: {h}");
        assert_eq!(px.len(), (w * h * 4) as usize);
        // 白底卡片上应当真有深色文字像素，而不是一张空白图。
        assert!(
            px.as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] < 120 && p[1] < 120 && p[2] < 120),
            "card should contain dark text"
        );
    }
}
