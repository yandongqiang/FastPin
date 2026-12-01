//! 本地条码 / 二维码识别。参照 snow-shot 的 `ScreenshotQrRecognitionService`：
//! 二维码用纯 Rust 的 `rqrr`（无需模型文件、不联网），一维码在整幅灰度图上
//! 直接解码 EAN-13 / EAN-8 / UPC-A（OpenCV BarcodeDetector 支持的同一组
//! EAN/UPC 符号体系）。与 snow-shot 一样：先找二维码，没有结果时才试一维码。

use crate::error::Result;

const L: [&str; 10] = [
    "0001101", "0011001", "0010011", "0111101", "0100011", "0110001", "0101111", "0111011",
    "0110111", "0001011",
];
const G: [&str; 10] = [
    "0100111", "0110011", "0011011", "0100001", "0011101", "0111001", "0000101", "0010001",
    "0001001", "0010111",
];
const R: [&str; 10] = [
    "1110010", "1100110", "1101100", "1000010", "1011100", "1001110", "1010000", "1000100",
    "1001000", "1110100",
];
/// EAN-13 首位数字决定左侧六位的 L/G 奇偶组合。
const EAN13_PARITY: [&str; 10] = [
    "LLLLLL", "LLGLGG", "LLGGLG", "LLGGGL", "LGLLGG", "LGGLLG", "LGGGLL", "LGLGLG", "LGLGGL",
    "LGGLGL",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Qr,
    Ean13,
    Ean8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Barcode {
    pub text: String,
    pub kind: Kind,
}

/// 与 snow-shot 的 `boundedDetectorSize` 一致：解码前限制像素总量与长边，
/// 避免整屏 4K 图让 QR 检测耗时不可控。
const MAX_PIXELS: u64 = 1920 * 1080;
const MAX_EDGE: u32 = 2560;

/// BGRA -> 灰度，并在必要时按 box 平均缩小到解码预算内。
fn gray_image(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<(Vec<u8>, u32, u32)> {
    if width == 0 || height == 0 {
        return Err(crate::error::Error::new("条码选区为空"));
    }
    let area = (width as u64 * height as u64).max(1) as f64;
    let scale = (MAX_PIXELS as f64 / area).sqrt();
    let scale = scale
        .min(MAX_EDGE as f64 / width as f64)
        .min(MAX_EDGE as f64 / height as f64)
        .min(1.0);
    let out_w = ((width as f64 * scale).floor() as u32).max(1);
    let out_h = ((height as f64 * scale).floor() as u32).max(1);
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize)];
    for y in 0..out_h as usize {
        let sy0 = (y * height as usize / out_h as usize).min(height as usize - 1);
        let sy1 = ((y + 1) * height as usize / out_h as usize)
            .max(sy0 + 1)
            .min(height as usize);
        for x in 0..out_w as usize {
            let sx0 = (x * width as usize / out_w as usize).min(width as usize - 1);
            let sx1 = ((x + 1) * width as usize / out_w as usize)
                .max(sx0 + 1)
                .min(width as usize);
            let mut sum = 0u64;
            let mut n = 0u64;
            for sy in sy0..sy1 {
                let row = sy * stride as usize;
                for sx in sx0..sx1 {
                    let i = row + sx * 4;
                    if i + 3 >= pixels.len() {
                        continue;
                    }
                    let yv = (54 * pixels[i + 2] as u64
                        + 183 * pixels[i + 1] as u64
                        + 19 * pixels[i] as u64)
                        / 256;
                    sum += yv;
                    n += 1;
                }
            }
            out[y * out_w as usize + x] = sum.checked_div(n).unwrap_or(0) as u8;
        }
    }
    Ok((out, out_w, out_h))
}

fn decode_qr(gray: &[u8], w: u32, h: u32) -> Vec<Barcode> {
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w as usize, h as usize, |x, y| {
        gray[y * w as usize + x]
    });
    let mut found = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_, text)) = grid.decode() {
            if !text.trim().is_empty() && !found.iter().any(|b: &Barcode| b.text == text) {
                found.push(Barcode {
                    text,
                    kind: Kind::Qr,
                });
            }
        }
    }
    found
}

fn bits_at(row: &[u8], x: f64, mw: f64, count: usize) -> Option<Vec<u8>> {
    let mut bits = Vec::with_capacity(count);
    for i in 0..count {
        let px = (x + (i as f64 + 0.5) * mw).round() as isize;
        if px < 0 || px >= row.len() as isize {
            return None;
        }
        bits.push(u8::from(row[px as usize] < 128));
    }
    Some(bits)
}

fn pattern_digit(bits: &[u8], table: &[&str; 10]) -> Option<usize> {
    let mut best = None;
    for (digit, pattern) in table.iter().enumerate() {
        let distance = bits
            .iter()
            .zip(pattern.bytes())
            .filter(|(b, p)| **b != (p - b'0'))
            .count();
        if distance <= 1 && best.is_none_or(|(_, d)| distance < d) {
            best = Some((digit, distance));
        }
    }
    best.map(|(d, _)| d)
}

/// EAN-13 左侧每位可能是 L（奇）或 G（偶）编码，靠两者的奇偶组合反推首位。
fn pattern_digit_lg(bits: &[u8]) -> Option<(usize, bool)> {
    let mut best: Option<(usize, bool, usize)> = None;
    for (table, is_l) in [(&L, true), (&G, false)] {
        for (digit, pattern) in table.iter().enumerate() {
            let distance = bits
                .iter()
                .zip(pattern.bytes())
                .filter(|(b, p)| **b != (p - b'0'))
                .count();
            if distance <= 1 && best.is_none_or(|(_, _, d)| distance < d) {
                best = Some((digit, is_l, distance));
            }
        }
    }
    best.map(|(digit, is_l, _)| (digit, is_l))
}

fn check_digit(digits: &[u8]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .skip(1) // 校验位本身不参与加权
        .enumerate()
        .map(|(i, d)| (*d as u32) * if i % 2 == 0 { 3 } else { 1 })
        .sum();
    (sum + digits.last().copied().unwrap_or(0) as u32).is_multiple_of(10)
}

/// 从一次扫描行的起点（含起始守卫 101）解出 EAN-13；`mw` 是模块宽度。
fn decode_ean13_row(row: &[u8], x: usize, mw: f64) -> Option<String> {
    let bits = bits_at(row, x as f64, mw, 95)?;
    if bits[0..3] != [1, 0, 1] || bits[45..50] != [0, 1, 0, 1, 0] || bits[92..95] != [1, 0, 1] {
        return None;
    }
    let mut left = Vec::with_capacity(6);
    let mut parity = String::with_capacity(6);
    for i in 0..6 {
        let (digit, is_l) = pattern_digit_lg(&bits[3 + i * 7..10 + i * 7])?;
        left.push(digit as u8);
        parity.push(if is_l { 'L' } else { 'G' });
    }
    let first = EAN13_PARITY.iter().position(|p| *p == parity)?;
    let mut digits = Vec::with_capacity(13);
    digits.push(first as u8);
    digits.extend_from_slice(&left);
    for i in 0..6 {
        digits.push(pattern_digit(&bits[50 + i * 7..57 + i * 7], &R)? as u8);
    }
    if check_digit(&digits) {
        Some(digits.iter().map(|d| (b'0' + *d) as char).collect())
    } else {
        None
    }
}

fn decode_ean8_row(row: &[u8], x: usize, mw: f64) -> Option<String> {
    let bits = bits_at(row, x as f64, mw, 67)?;
    if bits[0..3] != [1, 0, 1] || bits[31..36] != [0, 1, 0, 1, 0] || bits[64..67] != [1, 0, 1] {
        return None;
    }
    let mut digits = Vec::with_capacity(8);
    for i in 0..4 {
        digits.push(pattern_digit(&bits[3 + i * 7..10 + i * 7], &L)? as u8);
    }
    for i in 0..4 {
        digits.push(pattern_digit(&bits[36 + i * 7..43 + i * 7], &R)? as u8);
    }
    if check_digit(&digits) {
        Some(digits.iter().map(|d| (b'0' + *d) as char).collect())
    } else {
        None
    }
}

/// 在一行里找 101 起始守卫，用三条-run 的平均宽度估模块宽，再试 EAN-13 / EAN-8。
fn decode_barcode_row(gray: &[u8], w: usize, y: usize) -> Option<Barcode> {
    let row = &gray[y * w..(y + 1) * w];
    let mut runs: Vec<(bool, usize, usize)> = Vec::new();
    for (x, &v) in row.iter().enumerate() {
        let dark = v < 128;
        match runs.last_mut() {
            Some(last) if last.0 == dark => last.2 += 1,
            _ => runs.push((dark, x, 1)),
        }
    }
    for i in 0..runs.len().saturating_sub(2) {
        let [a, b, c] = [runs[i], runs[i + 1], runs[i + 2]];
        if !(a.0 && !b.0 && c.0) {
            continue;
        }
        let mw = ((a.2 + b.2 + c.2) as f64 / 3.0).round().max(1.0);
        for candidate in [mw - 1.0, mw, mw + 1.0] {
            if candidate < 1.0 {
                continue;
            }
            if let Some(text) = decode_ean13_row(row, a.1, candidate) {
                return Some(Barcode {
                    text,
                    kind: Kind::Ean13,
                });
            }
            if let Some(text) = decode_ean8_row(row, a.1, candidate) {
                return Some(Barcode {
                    text,
                    kind: Kind::Ean8,
                });
            }
        }
    }
    None
}

fn decode_barcodes(gray: &[u8], w: u32, h: u32) -> Vec<Barcode> {
    // 隔行扫描已足够：屏幕上的条码通常有数个像素的模块宽度。
    let step = (h as usize / 96).clamp(1, 4);
    let mut y = step / 2;
    while y < h as usize {
        if let Some(barcode) = decode_barcode_row(gray, w as usize, y) {
            return vec![barcode];
        }
        y += step;
    }
    Vec::new()
}

/// 识别选区中的全部可读内容：二维码优先，未找到时再解一维 EAN/UPC 条码。
pub fn recognize(pixels: &[u8], width: u32, height: u32, stride: u32) -> Result<Vec<Barcode>> {
    let (gray, w, h) = gray_image(pixels, width, height, stride)?;
    let qr = decode_qr(&gray, w, h);
    if !qr.is_empty() {
        return Ok(qr);
    }
    Ok(decode_barcodes(&gray, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bgra_from_gray(gray: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32, u32) {
        let stride = w * 4;
        let mut px = vec![0u8; (stride * h) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = gray[y * w as usize + x];
                let i = y * stride as usize + x * 4;
                px[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        (px, w, h, stride)
    }

    #[test]
    fn check_digit_accepts_a_valid_ean13() {
        let digits: Vec<u8> = b"4006381333931".iter().map(|b| b - b'0').collect();
        assert!(check_digit(&digits));
        let mut bad = digits;
        *bad.last_mut().unwrap() = 2;
        assert!(!check_digit(&bad));
    }

    #[test]
    fn ean13_encodes_and_decodes_from_a_synthetic_row() {
        // 用真实的 L/G/R 表生成一条 EAN-13，再走完整解码链路。
        let code = "4006381333931";
        let digits: Vec<usize> = code.bytes().map(|b| (b - b'0') as usize).collect();
        let parity = EAN13_PARITY[digits[0]].as_bytes();
        let mut bits = vec![1u8, 0, 1];
        for i in 0..6 {
            let table = if parity[i] == b'L' {
                L[digits[1 + i]]
            } else {
                G[digits[1 + i]]
            };
            bits.extend(table.bytes().map(|b| b - b'0'));
        }
        bits.extend_from_slice(&[0, 1, 0, 1, 0]);
        for d in digits.iter().skip(7) {
            bits.extend(R[*d].bytes().map(|b| b - b'0'));
        }
        bits.extend_from_slice(&[1, 0, 1]);

        let w = 95 * 4usize;
        let h = 12usize;
        let mut gray = vec![255u8; w * h];
        for (i, &bit) in bits.iter().enumerate() {
            for m in 0..4 {
                gray[(i * 4 + m) + 2 * w] = if bit == 1 { 0 } else { 255 };
            }
        }
        let (px, w, h, stride) = bgra_from_gray(&gray, w as u32, h as u32);
        let found = recognize(&px, w, h, stride).expect("decode");
        assert!(
            found
                .iter()
                .any(|b| b.kind == Kind::Ean13 && b.text == code),
            "{found:?}"
        );
    }

    #[test]
    fn qr_code_decodes_from_a_generated_image() {
        use qrcode::{Color, QrCode};
        let text = b"https://example.com/snow-shot-guide-fixture";
        let qr = QrCode::new(text).expect("qr");
        let modules = qr.to_colors();
        let quiet = 4usize;
        let scale = 6usize;
        let w = (qr.width() + quiet * 2) * scale;
        let mut gray = vec![255u8; w * w];
        for (i, color) in modules.iter().enumerate() {
            if *color != Color::Dark {
                continue;
            }
            let mx = quiet + i % qr.width();
            let my = quiet + i / qr.width();
            for dy in 0..scale {
                for dx in 0..scale {
                    gray[(my * scale + dy) * w + mx * scale + dx] = 0;
                }
            }
        }
        let (px, w, h, stride) = bgra_from_gray(&gray, w as u32, w as u32);
        let found = recognize(&px, w, h, stride).expect("decode");
        assert!(
            found
                .iter()
                .any(|b| b.kind == Kind::Qr && b.text.as_bytes() == text),
            "{found:?}"
        );
    }

    #[test]
    fn blank_image_has_no_barcodes() {
        let gray = vec![255u8; 64 * 64];
        let (px, w, h, stride) = bgra_from_gray(&gray, 64, 64);
        assert!(recognize(&px, w, h, stride).expect("decode").is_empty());
    }
}
