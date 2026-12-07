//! 最小 zip 读取器：只为解出 llama.cpp 运行时包里白名单内的几个文件。
//!
//! 包本身先过写死的 SHA-256，所以这里不是在防恶意输入，但仍逐项检查
//! 边界、大小上限和 CRC-32，坏包只会报错，不会越界或写出半截文件。
//! 只认根目录下与白名单完全相同的文件名，不存在路径穿越问题。
//! 依赖 flate2 / crc32fast（都已在 Cargo.lock 里，被 image 等间接使用）。

use std::io::Read;

/// 单个文件解压后的上限（最大的 llama-server-impl.dll 约 10 MB）。
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct Entry {
    pub name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    local_offset: u64,
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| "运行时压缩包已损坏（越界）".to_string())
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "运行时压缩包已损坏（越界）".to_string())
}

/// 列出中央目录。
pub fn entries(zip: &[u8]) -> Result<Vec<Entry>, String> {
    const EOCD: u32 = 0x0605_4b50;
    const CEN: u32 = 0x0201_4b50;
    if zip.len() < 22 {
        return Err("运行时压缩包太小".into());
    }
    let floor = zip.len().saturating_sub(22 + 0xFFFF);
    let eocd = (floor..=zip.len() - 22)
        .rev()
        .find(|&i| u32_at(zip, i).is_ok_and(|s| s == EOCD))
        .ok_or("运行时压缩包缺少目录")?;
    let count = u16_at(zip, eocd + 10)? as usize;
    let cd_offset = u32_at(zip, eocd + 16)?;
    if count == 0xFFFF || cd_offset == u32::MAX {
        return Err("不支持 ZIP64 格式的运行时压缩包".into());
    }
    let mut at = cd_offset as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(zip, at)? != CEN {
            return Err("运行时压缩包目录已损坏".into());
        }
        let method = u16_at(zip, at + 10)?;
        let crc = u32_at(zip, at + 16)?;
        let compressed = u32_at(zip, at + 20)? as u64;
        let size = u32_at(zip, at + 24)? as u64;
        let name_len = u16_at(zip, at + 28)? as usize;
        let extra_len = u16_at(zip, at + 30)? as usize;
        let comment_len = u16_at(zip, at + 32)? as usize;
        let local_offset = u32_at(zip, at + 42)? as u64;
        let name = zip
            .get(at + 46..at + 46 + name_len)
            .ok_or("运行时压缩包目录已损坏")?;
        out.push(Entry {
            name: String::from_utf8_lossy(name).into_owned(),
            method,
            crc,
            compressed,
            size,
            local_offset,
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

/// 解出一个条目的内容（stored 或 deflate），校验大小和 CRC-32。
pub fn read(zip: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    const LOC: u32 = 0x0403_4b50;
    if e.size > MAX_ENTRY_BYTES || e.compressed > MAX_ENTRY_BYTES {
        return Err(format!("运行时文件 {} 过大", e.name));
    }
    let at = e.local_offset as usize;
    if u32_at(zip, at)? != LOC {
        return Err(format!("运行时文件 {} 的头部已损坏", e.name));
    }
    let name_len = u16_at(zip, at + 26)? as usize;
    let extra_len = u16_at(zip, at + 28)? as usize;
    let start = at + 30 + name_len + extra_len;
    let data = zip
        .get(start..start + e.compressed as usize)
        .ok_or_else(|| format!("运行时文件 {} 被截断", e.name))?;
    let bytes = match e.method {
        0 => data.to_vec(),
        8 => {
            let mut out = Vec::with_capacity(e.size as usize);
            flate2::read::DeflateDecoder::new(data)
                .take(e.size + 1)
                .read_to_end(&mut out)
                .map_err(|err| format!("解压 {} 失败：{err}", e.name))?;
            out
        }
        m => return Err(format!("运行时文件 {} 使用了不支持的压缩方式 {m}", e.name)),
    };
    if bytes.len() as u64 != e.size {
        return Err(format!("运行时文件 {} 大小不符", e.name));
    }
    if crc32fast::hash(&bytes) != e.crc {
        return Err(format!("运行时文件 {} 校验失败（CRC）", e.name));
    }
    Ok(bytes)
}

/// 按白名单解出文件：返回 (文件名, 内容)，缺任何一个都报错。
pub fn extract_named(zip: &[u8], names: &[&str]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let all = entries(zip)?;
    names
        .iter()
        .map(|&name| {
            let e = all
                .iter()
                .find(|e| e.name == name)
                .ok_or_else(|| format!("运行时压缩包里缺少 {name}"))?;
            Ok((name.to_string(), read(zip, e)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手工拼一个两项（stored + deflate）的 zip。
    fn sample() -> Vec<u8> {
        use std::io::Write;
        let files: [(&str, &[u8], bool); 2] =
            [("a.txt", b"hello", false), ("b.dll", &[7u8; 5000], true)];
        let mut zip = Vec::new();
        let mut central = Vec::new();
        for (name, data, deflate) in files {
            let body = if deflate {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(data).unwrap();
                enc.finish().unwrap()
            } else {
                data.to_vec()
            };
            let crc = crc32fast::hash(data);
            let offset = zip.len() as u32;
            let method: u16 = if deflate { 8 } else { 0 };
            zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            zip.extend_from_slice(&[20, 0, 0, 0]);
            zip.extend_from_slice(&method.to_le_bytes());
            zip.extend_from_slice(&[0; 4]);
            zip.extend_from_slice(&crc.to_le_bytes());
            zip.extend_from_slice(&(body.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(name.as_bytes());
            zip.extend_from_slice(&body);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&[0; 4]);
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(body.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0; 12]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = zip.len() as u32;
        let cd_len = central.len() as u32;
        zip.extend_from_slice(&central);
        zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        zip.extend_from_slice(&[0; 4]);
        zip.extend_from_slice(&2u16.to_le_bytes());
        zip.extend_from_slice(&2u16.to_le_bytes());
        zip.extend_from_slice(&cd_len.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip
    }

    #[test]
    fn extracts_stored_and_deflated_entries() {
        let zip = sample();
        let out = extract_named(&zip, &["b.dll", "a.txt"]).unwrap();
        assert_eq!(out[0].0, "b.dll");
        assert_eq!(out[0].1, vec![7u8; 5000]);
        assert_eq!(out[1].1, b"hello");
    }

    #[test]
    fn missing_or_corrupt_entries_fail() {
        let zip = sample();
        assert!(extract_named(&zip, &["c.exe"])
            .unwrap_err()
            .contains("缺少 c.exe"));
        let mut bad = zip.clone();
        // 改坏 a.txt 的内容（本地头 30 + 5 字节文件名之后）。
        bad[35] ^= 0xFF;
        assert!(extract_named(&bad, &["a.txt"]).unwrap_err().contains("CRC"));
        assert!(entries(&zip[..10]).is_err());
        assert!(entries(&[0u8; 100]).is_err());
    }
}
