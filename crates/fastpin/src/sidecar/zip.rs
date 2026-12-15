//! 最小 zip 读取器：
//! - `extract_named`：整个包读进内存，按中央目录解出白名单里的几个小文件
//!   （llama.cpp 运行时）。
//! - `stream_entry`：顺着本地头走，把一个大文件流式解压到磁盘，不需要中央目录，
//!   所以对「只下载了 zip 开头一段」也适用（录屏的 FFmpeg）。
//!
//! 包本身先过写死的 SHA-256，所以这里不是在防恶意输入，但仍逐项检查
//! 边界、大小上限和 CRC-32，坏包只会报错，不会越界或写出半截文件。
//! 只认根目录下与白名单完全相同的文件名，不存在路径穿越问题。
//! 依赖 flate2 / crc32fast（都已在 Cargo.lock 里，被 image 等间接使用）。

use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

/// `extract_named` 单个文件解压后的上限（最大的 llama-server-impl.dll 约 10 MB）。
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

/// `stream_entry` 要解的文件：完整条目名、解压后大小上限、期望的 SHA-256。
#[derive(Debug, Clone, Copy)]
pub struct StreamTarget<'a> {
    /// zip 里的完整路径，例如 `ffmpeg-9.1-essentials_build/bin/ffmpeg.exe`。
    pub entry: &'a str,
    pub max_size: u64,
    /// 解压后文件的小写十六进制 SHA-256。
    pub sha256: &'a str,
}

const LOC: u32 = 0x0403_4b50;
/// 走本地头时最多跳过几个条目（目录项等），防止坏包让我们一直走下去。
const MAX_SKIPPED_ENTRIES: usize = 64;

struct LocalHeader {
    flags: u16,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    name: String,
    /// 数据起点（本地头 + 文件名 + extra 之后）。
    data_at: u64,
}

fn read_local_header(file: &mut File, at: u64) -> Result<Option<LocalHeader>, String> {
    let mut head = [0u8; 30];
    file.seek(SeekFrom::Start(at))
        .map_err(|e| format!("读取压缩包失败：{e}"))?;
    if file.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    if u32_at(&head, 0)? != LOC {
        return Ok(None);
    }
    let name_len = u16_at(&head, 26)? as usize;
    let extra_len = u16_at(&head, 28)? as u64;
    let mut name = vec![0u8; name_len];
    file.read_exact(&mut name)
        .map_err(|_| "压缩包被截断（文件名）".to_string())?;
    Ok(Some(LocalHeader {
        flags: u16_at(&head, 6)?,
        method: u16_at(&head, 8)?,
        crc: u32_at(&head, 14)?,
        compressed: u32_at(&head, 18)? as u64,
        size: u32_at(&head, 22)? as u64,
        name: String::from_utf8_lossy(&name).into_owned(),
        data_at: at + 30 + name_len as u64 + extra_len,
    }))
}

/// 顺着本地头找到 `target.entry`，流式解压到 `dest`：先写 `<dest>.part`，
/// 大小、CRC-32 与 SHA-256 全部对上才改名。失败时删掉 `.part`。
pub fn stream_entry(zip_path: &Path, target: StreamTarget<'_>, dest: &Path) -> Result<(), String> {
    let mut file = File::open(zip_path).map_err(|e| format!("打开压缩包失败：{e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("读取压缩包失败：{e}"))?
        .len();
    let mut at = 0u64;
    let header = 'find: {
        for _ in 0..MAX_SKIPPED_ENTRIES {
            let Some(h) = read_local_header(&mut file, at)? else {
                break;
            };
            if h.name == target.entry {
                break 'find h;
            }
            if h.flags & 0x0008 != 0 {
                // 带数据描述符的条目在本地头里没有大小，没法跳过去。
                break;
            }
            at = h.data_at + h.compressed;
        }
        return Err(format!("压缩包里找不到 {}", target.entry));
    };
    if header.flags & 0x0001 != 0 {
        return Err(format!("{} 已加密，无法解压", target.entry));
    }
    if header.flags & 0x0008 != 0 || header.size == u32::MAX as u64 {
        return Err(format!("{} 的压缩格式不受支持", target.entry));
    }
    if header.size > target.max_size {
        return Err(format!("{} 过大", target.entry));
    }
    if header.data_at + header.compressed > file_len {
        return Err(format!("{} 被截断，请重新下载", target.entry));
    }
    file.seek(SeekFrom::Start(header.data_at))
        .map_err(|e| format!("读取压缩包失败：{e}"))?;
    let raw = BufReader::with_capacity(256 * 1024, file).take(header.compressed);
    let mut reader: Box<dyn Read> = match header.method {
        0 => Box::new(raw),
        8 => Box::new(flate2::read::DeflateDecoder::new(raw)),
        m => return Err(format!("{} 使用了不支持的压缩方式 {m}", target.entry)),
    };
    let part = super::download::part_path(dest);
    let result = (|| {
        let mut out =
            File::create(&part).map_err(|e| format!("写入 {} 失败：{e}", part.display()))?;
        let mut crc = crc32fast::Hasher::new();
        let mut sha = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut written = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("解压 {} 失败：{e}", target.entry))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > header.size {
                return Err(format!("{} 大小不符", target.entry));
            }
            crc.update(&buf[..n]);
            sha.update(&buf[..n]);
            out.write_all(&buf[..n])
                .map_err(|e| format!("写入 {} 失败：{e}", part.display()))?;
        }
        out.flush()
            .map_err(|e| format!("写入 {} 失败：{e}", part.display()))?;
        if written != header.size {
            return Err(format!("{} 大小不符", target.entry));
        }
        if crc.finalize() != header.crc {
            return Err(format!("{} 校验失败（CRC）", target.entry));
        }
        let actual = super::download::hex(&sha.finalize());
        if !actual.eq_ignore_ascii_case(target.sha256) {
            return Err(format!("{} 校验失败（SHA-256 不符）", target.entry));
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    let _ = fs::remove_file(dest);
    fs::rename(&part, dest).map_err(|e| format!("保存 {} 失败：{e}", dest.display()))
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

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("fastpin-zip-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sha_hex(data: &[u8]) -> String {
        super::super::download::hex(&Sha256::digest(data))
    }

    #[test]
    fn streams_entry_from_prefix_and_full_zip() {
        let zip = sample();
        let dir = tmp_dir("stream");
        let dest = dir.join("b.dll");
        let target = StreamTarget {
            entry: "b.dll",
            max_size: 1 << 20,
            sha256: &sha_hex(&[7u8; 5000]),
        };
        // 整包
        let full = dir.join("full.zip");
        fs::write(&full, &zip).unwrap();
        stream_entry(&full, target, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), vec![7u8; 5000]);
        // 只有前缀：切到 b.dll 数据末尾，中央目录不在
        let all = entries(&zip).unwrap();
        let b = all.iter().find(|e| e.name == "b.dll").unwrap();
        let end = b.local_offset as usize + 30 + 5 + b.compressed as usize;
        let prefix = dir.join("prefix.zip");
        fs::write(&prefix, &zip[..end]).unwrap();
        fs::remove_file(&dest).unwrap();
        stream_entry(&prefix, target, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), vec![7u8; 5000]);
        // 截断一字节 → 报错且不留 .part
        fs::write(&prefix, &zip[..end - 1]).unwrap();
        assert!(
            stream_entry(&prefix, target, &dest)
                .unwrap_err()
                .contains("截断")
        );
        assert!(!super::super::download::part_path(&dest).exists());
        // SHA 不符
        let bad = StreamTarget {
            sha256: &sha_hex(b"x"),
            ..target
        };
        assert!(
            stream_entry(&full, bad, &dest)
                .unwrap_err()
                .contains("SHA-256")
        );
        // 上限
        let small = StreamTarget {
            max_size: 100,
            ..target
        };
        assert!(
            stream_entry(&full, small, &dest)
                .unwrap_err()
                .contains("过大")
        );
        // 找不到
        let none = StreamTarget {
            entry: "c.exe",
            ..target
        };
        assert!(
            stream_entry(&full, none, &dest)
                .unwrap_err()
                .contains("找不到")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_corrupt_entries_fail() {
        let zip = sample();
        assert!(
            extract_named(&zip, &["c.exe"])
                .unwrap_err()
                .contains("缺少 c.exe")
        );
        let mut bad = zip.clone();
        // 改坏 a.txt 的内容（本地头 30 + 5 字节文件名之后）。
        bad[35] ^= 0xFF;
        assert!(extract_named(&bad, &["a.txt"]).unwrap_err().contains("CRC"));
        assert!(entries(&zip[..10]).is_err());
        assert!(entries(&[0u8; 100]).is_err());
    }
}
