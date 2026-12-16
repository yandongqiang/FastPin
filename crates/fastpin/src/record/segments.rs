//! 录制分段：临时目录、分段命名、拼接 / 转码导出、输出文件名去重。
//!
//! 只用标准库，Linux harness 上用 Linux 版 FFmpeg 跑真实的 concat / remux。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::cmdline;
use crate::config::RecordFormat;

/// 比这还小的分段视为没录到东西（MKV 头就有几百字节）。
const MIN_SEGMENT_BYTES: u64 = 1024;

#[derive(Debug)]
pub struct Segments {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

impl Segments {
    /// 在 `root` 下建一个本次会话的目录（`<root>\<session>`）。
    pub fn create(root: &Path, session: &str) -> io::Result<Self> {
        let dir = root.join(session);
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            files: Vec::new(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 下一段的路径（`seg-0001.mkv` 起），同时记进列表。
    pub fn next(&mut self) -> PathBuf {
        let p = self
            .dir
            .join(format!("seg-{:04}.mkv", self.files.len() + 1));
        self.files.push(p.clone());
        p
    }

    /// 真正有内容的分段。
    pub fn usable(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .filter(|p| fs::metadata(p).is_ok_and(|m| m.len() >= MIN_SEGMENT_BYTES))
            .cloned()
            .collect()
    }

    /// 拼成 `out`：先写 `<out>.part`，FFmpeg 成功且文件非空才改名。
    /// `format` 决定封装：MP4 直接 remux / concat，GIF / WebP 转码成无声动图。
    /// `run` 执行一条 FFmpeg 命令（参数不含程序名），失败返回中文错误。
    pub fn finalize(
        &self,
        out: &Path,
        format: RecordFormat,
        run: &mut dyn FnMut(&[String]) -> Result<(), String>,
    ) -> Result<(), String> {
        let usable = self.usable();
        if usable.is_empty() {
            return Err("没有录到画面，未生成文件".into());
        }
        let part = part_path(out);
        let _ = fs::remove_file(&part);
        let part_s = part.to_string_lossy().into_owned();

        // 单段直接 `-i`；多段先写 concat 列表再喂给 FFmpeg。
        let mut list_s = None;
        let input: Vec<String> = if usable.len() == 1 {
            vec!["-i".into(), usable[0].to_string_lossy().into_owned()]
        } else {
            let list = self.dir.join("list.txt");
            let names: Vec<String> = usable
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            fs::write(&list, cmdline::concat_list(&names))
                .map_err(|e| format!("写入分段列表失败：{e}"))?;
            let s = list.to_string_lossy().into_owned();
            list_s = Some(s.clone());
            vec![
                "-f".into(),
                "concat".into(),
                "-safe".into(),
                "0".into(),
                "-i".into(),
                s,
            ]
        };

        let result = match format {
            RecordFormat::Mp4 => {
                let args = if let Some(list) = &list_s {
                    cmdline::concat_args(list, &part_s)
                } else {
                    cmdline::remux_args(&usable[0].to_string_lossy(), &part_s)
                };
                run(&args)
            }
            RecordFormat::Gif => {
                let palette = self.dir.join("palette.png");
                let _ = fs::remove_file(&palette);
                let palette_s = palette.to_string_lossy().into_owned();
                run(&cmdline::gif_palette_args(&input, &palette_s))
                    .and_then(|()| run(&cmdline::gif_encode_args(&input, &palette_s, &part_s)))
            }
            RecordFormat::Webp => run(&cmdline::webp_args(&input, &part_s)),
        };
        if let Err(e) = result {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
        if !fs::metadata(&part).is_ok_and(|m| m.len() > 0) {
            let _ = fs::remove_file(&part);
            return Err(format!("导出 {} 失败：输出文件为空", format.name()));
        }
        fs::rename(&part, out).map_err(|e| {
            let _ = fs::remove_file(&part);
            format!("保存录屏文件失败：{e}")
        })
    }

    /// 成功或丢弃后删掉整个临时目录。
    pub fn remove(&self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub fn part_path(out: &Path) -> PathBuf {
    let mut s = out.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// `dir\stem.<ext>`；已存在就 `stem (2).<ext>`、`stem (3).<ext>`…
pub fn unique_output(dir: &Path, stem: &str, extension: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{extension}"));
    if !first.exists() && !part_path(&first).exists() {
        return first;
    }
    for n in 2..10_000 {
        let p = dir.join(format!("{stem} ({n}).{extension}"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    dir.join(format!("{stem} ({}).{extension}", std::process::id()))
}

/// 会话目录名：`rec-<yyyymmdd>-<hhmmss>-<pid>`，便于以后识别残留（恢复在 P2）。
pub fn session_name(date: &str, time: &str, pid: u32) -> String {
    format!("rec-{date}-{time}-{pid}")
}

/// 临时根目录下上次异常中断留下的会话目录。P1 只记日志、不删除。
pub fn leftovers(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rec-"))
        })
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fastpin-seg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn segments_are_numbered_and_filtered() {
        let root = tmp("num");
        let mut s = Segments::create(&root, "rec-1").unwrap();
        let a = s.next();
        let b = s.next();
        let c = s.next();
        assert!(a.ends_with("seg-0001.mkv"));
        assert!(c.ends_with("seg-0003.mkv"));
        fs::write(&a, vec![0u8; 2048]).unwrap();
        fs::write(&b, b"tiny").unwrap();
        assert_eq!(s.usable(), vec![a.clone()]);
        assert_eq!(leftovers(&root), vec![root.join("rec-1")]);
        s.remove();
        assert!(leftovers(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finalize_picks_remux_or_concat_and_renames_part() {
        let root = tmp("fin");
        let out_dir = tmp("fin-out");
        let mut s = Segments::create(&root, "rec-2").unwrap();
        // 没有分段。
        let out = out_dir.join("a.mp4");
        assert!(
            s.finalize(&out, RecordFormat::Mp4, &mut |_| Ok(()))
                .is_err()
        );
        let a = s.next();
        fs::write(&a, vec![1u8; 4096]).unwrap();
        let mut seen = Vec::new();
        let r = s.finalize(&out, RecordFormat::Mp4, &mut |args| {
            seen = args.to_vec();
            fs::write(args.last().unwrap(), b"mp4").unwrap();
            Ok(())
        });
        assert!(r.is_ok(), "{r:?}");
        assert!(seen.join(" ").contains("-i "), "remux: {seen:?}");
        assert!(!seen.contains(&"concat".to_string()));
        assert!(out.exists());
        assert!(!part_path(&out).exists());

        let b = s.next();
        fs::write(&b, vec![1u8; 4096]).unwrap();
        let out2 = unique_output(&out_dir, "a", "mp4");
        assert!(out2.ends_with("a (2).mp4"));
        let r = s.finalize(&out2, RecordFormat::Mp4, &mut |args| {
            seen = args.to_vec();
            fs::write(args.last().unwrap(), b"mp4").unwrap();
            Ok(())
        });
        assert!(r.is_ok());
        assert!(seen.contains(&"concat".to_string()));
        let list = fs::read_to_string(s.dir().join("list.txt")).unwrap();
        assert_eq!(list.matches("file '").count(), 2);

        // FFmpeg 失败：不留 .part、不生成目标。
        let out3 = out_dir.join("c.mp4");
        let r = s.finalize(&out3, RecordFormat::Mp4, &mut |args| {
            fs::write(args.last().unwrap(), b"half").unwrap();
            Err("boom".into())
        });
        assert_eq!(r, Err("boom".into()));
        assert!(!out3.exists() && !part_path(&out3).exists());
        // 成功但空文件。
        let r = s.finalize(&out3, RecordFormat::Mp4, &mut |args| {
            fs::write(args.last().unwrap(), b"").unwrap();
            Ok(())
        });
        assert!(r.is_err());
        assert!(!out3.exists() && !part_path(&out3).exists());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn finalize_transcodes_gif_palette_and_webp() {
        let root = tmp("anim");
        let out_dir = tmp("anim-out");
        let mut s = Segments::create(&root, "rec-3").unwrap();
        let a = s.next();
        fs::write(&a, vec![1u8; 4096]).unwrap();

        let gif = out_dir.join("demo.gif");
        let mut calls = Vec::new();
        let r = s.finalize(&gif, RecordFormat::Gif, &mut |args| {
            calls.push(args.join(" "));
            if args.iter().any(|a| a.contains("palettegen")) {
                // 第一遍生成调色板，不写输出文件。
                fs::write(args.last().unwrap(), b"palette").unwrap();
            } else {
                fs::write(args.last().unwrap(), b"gif").unwrap();
            }
            Ok(())
        });
        assert_eq!(r, Ok(()), "{r:?}");
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].contains("palettegen"), "{calls:?}");
        assert!(calls[0].ends_with("palette.png"), "{calls:?}");
        assert!(calls[1].contains("paletteuse"), "{calls:?}");
        assert!(calls[1].contains("-f gif"), "{calls:?}");
        assert!(calls[1].ends_with("demo.gif.part"), "{calls:?}");
        assert!(gif.exists());
        assert!(!part_path(&gif).exists());

        let webp = unique_output(&out_dir, "demo", "webp");
        assert!(webp.ends_with("demo.webp"));
        let mut seen = Vec::new();
        let r = s.finalize(&webp, RecordFormat::Webp, &mut |args| {
            seen = args.to_vec();
            fs::write(args.last().unwrap(), b"webp").unwrap();
            Ok(())
        });
        assert_eq!(r, Ok(()), "{r:?}");
        assert!(seen.join(" ").contains("libwebp_anim"), "{seen:?}");
        assert!(seen.ends_with(&[
            "-f".to_string(),
            "webp".to_string(),
            "-y".to_string(),
            part_path(&webp).to_string_lossy().into_owned(),
        ]));
        assert!(webp.exists());
        assert!(!part_path(&webp).exists());

        // GIF 第一遍失败：两遍都不再跑，也不留 .part。
        let bad = out_dir.join("bad.gif");
        let mut n = 0;
        let r = s.finalize(&bad, RecordFormat::Gif, &mut |_| {
            n += 1;
            Err("palette boom".into())
        });
        assert_eq!(r, Err("palette boom".into()));
        assert_eq!(n, 1);
        assert!(!bad.exists() && !part_path(&bad).exists());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn session_names() {
        assert_eq!(
            session_name("20261208", "104000", 42),
            "rec-20261208-104000-42"
        );
    }
}
