//! 拼 FFmpeg 命令行（纯逻辑，Linux harness 上测）。
//!
//! - 录制：`gfxcapture`（WGC）按 HMONITOR + crop 录区域 / 全屏，按 HWND 录窗口；
//!   `ddagrab` 只作显示器的兜底。帧在显卡上，硬件编码器直接吃 D3D11 NV12，
//!   MF / x264 走 `hwdownload`。
//! - 音频：FastPin 自己录好 48 kHz 立体声 s16le，经匿名管道 + `handle:` 协议送进来。
//! - 每段写 MKV，停止时 concat / remux 成 MP4（`segments.rs`）。
//!
//! 所有数值都由代码生成，不经过 shell，没有注入面。

/// 宽高超过这个长边就整体缩小（决策 23）。
pub const MAX_LONG_EDGE: u32 = 3840;
/// 区域太小时 H.264 编码器会拒绝（NVENC 最小 145×49 左右），统一要求 ≥ 64。
pub const MIN_EDGE: u32 = 64;

pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u32 = 2;
pub const AUDIO_BITRATE: &str = "160k";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    Nvenc,
    Qsv,
    Amf,
    Mf,
    X264,
}

impl Encoder {
    /// 自动探测的顺序：硬件优先，最后落到软件编码。
    pub const PROBE_ORDER: [Encoder; 5] = [
        Encoder::Nvenc,
        Encoder::Qsv,
        Encoder::Amf,
        Encoder::Mf,
        Encoder::X264,
    ];

    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::Qsv => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::Mf => "h264_mf",
            Self::X264 => "libx264",
        }
    }

    /// 配置 `record.encoder` 与缓存文件里的写法。
    pub fn key(self) -> &'static str {
        match self {
            Self::Nvenc => "nvenc",
            Self::Qsv => "qsv",
            Self::Amf => "amf",
            Self::Mf => "mf",
            Self::X264 => "x264",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::PROBE_ORDER
            .into_iter()
            .find(|e| e.key().eq_ignore_ascii_case(key.trim()))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVIDIA NVENC",
            Self::Qsv => "Intel Quick Sync",
            Self::Amf => "AMD AMF",
            Self::Mf => "Windows Media Foundation",
            Self::X264 => "x264 软件编码",
        }
    }

    /// 视频链在 D3D11 帧上就能喂给编码器（不用回读到内存）。
    fn zero_copy(self) -> bool {
        matches!(self, Self::Nvenc | Self::Qsv | Self::Amf)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Smooth,
    Standard,
    High,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::Smooth, Quality::Standard, Quality::High];

    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "smooth" => Self::Smooth,
            "high" => Self::High,
            _ => Self::Standard,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::Standard => "standard",
            Self::High => "high",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Smooth => "流畅（文件小）",
            Self::Standard => "标准",
            Self::High => "高清（文件大）",
        }
    }

    fn pick<T>(self, smooth: T, standard: T, high: T) -> T {
        match self {
            Self::Smooth => smooth,
            Self::Standard => standard,
            Self::High => high,
        }
    }
}

/// 物理像素矩形（虚拟桌面坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PxRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl PxRect {
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    /// 与 `other` 的交集；不相交为 `None`。
    pub fn intersect(&self, other: &PxRect) -> Option<PxRect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        (r > x && b > y).then_some(PxRect {
            x,
            y,
            w: r - x,
            h: b - y,
        })
    }
}

/// gfxcapture 的 `crop_*`：从显示器四边各裁掉多少像素。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Crop {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Crop {
    pub fn is_empty(&self) -> bool {
        *self == Crop::default()
    }
}

/// 一块要录的显示器区域，已经裁到显示器内、宽高取偶。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorArea {
    /// 显示器矩形（物理像素）。
    pub monitor: PxRect,
    /// 实际录制的矩形（在 `monitor` 内，宽高为偶数）。
    pub area: PxRect,
    pub crop: Crop,
}

/// 把选区裁到起点所在的显示器（P1 不跨屏，决策 15），宽高向下取偶。
/// 太小（任一边 < [`MIN_EDGE`]）时返回 `None`。
pub fn monitor_area(monitor: PxRect, selection: PxRect) -> Option<MonitorArea> {
    let clipped = monitor.intersect(&selection)?;
    let w = clipped.w & !1;
    let h = clipped.h & !1;
    if (w as u32) < MIN_EDGE || (h as u32) < MIN_EDGE {
        return None;
    }
    let area = PxRect {
        x: clipped.x,
        y: clipped.y,
        w,
        h,
    };
    let crop = Crop {
        left: (area.x - monitor.x) as u32,
        top: (area.y - monitor.y) as u32,
        right: (monitor.right() - area.right()) as u32,
        bottom: (monitor.bottom() - area.bottom()) as u32,
    };
    Some(MonitorArea {
        monitor,
        area,
        crop,
    })
}

/// 选区横跨多块显示器时用「起点所在」的那块；起点不在任何显示器上时取
/// 交集最大的一块。
pub fn pick_monitor(monitors: &[PxRect], selection: PxRect) -> Option<usize> {
    if let Some(i) = monitors
        .iter()
        .position(|m| m.contains_point(selection.x, selection.y))
    {
        return Some(i);
    }
    monitors
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            m.intersect(&selection)
                .map(|r| (i, r.w as i64 * r.h as i64))
        })
        .max_by_key(|(_, a)| *a)
        .map(|(i, _)| i)
}

/// 输出尺寸：长边超过 [`MAX_LONG_EDGE`] 就等比缩小，两边都取偶。
/// 不需要缩放时返回 `None`（gfxcapture 用 `width=-2:height=-2` 自己取偶）。
pub fn downscale(w: u32, h: u32) -> Option<(u32, u32)> {
    let long = w.max(h);
    if long <= MAX_LONG_EDGE || w == 0 || h == 0 {
        return None;
    }
    let k = MAX_LONG_EDGE as f64 / long as f64;
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    Some((even(w as f64 * k), even(h as f64 * k)))
}

/// 录什么。句柄按十进制整数传给 gfxcapture（AVOption 整数类型）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// 显示器区域（整屏时 crop 全为 0）。`output_idx` 是 ddagrab 兜底用的
    /// DXGI 输出序号；找不到时不能走 ddagrab。
    Monitor {
        hmonitor: u64,
        area: MonitorArea,
        output_idx: Option<u32>,
    },
    /// 单个窗口；`size` 是开始时的窗口大小，只用来决定要不要缩放。
    Window { hwnd: u64, size: (u32, u32) },
}

impl Source {
    /// 录到的画面尺寸（缩放前）。
    pub fn frame_size(&self) -> (u32, u32) {
        match self {
            Self::Monitor { area, .. } => (area.area.w as u32, area.area.h as u32),
            Self::Window { size, .. } => *size,
        }
    }
}

/// 采集滤镜。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grabber {
    GfxCapture,
    DdaGrab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPlan {
    pub source: Source,
    pub grabber: Grabber,
    pub fps: u32,
    pub cursor: bool,
    pub encoder: Encoder,
    pub quality: Quality,
}

fn b(v: bool) -> u8 {
    u8::from(v)
}

/// `-filter_complex` 里的视频链，输出标签 `[v]`。ddagrab 对窗口源不可用时
/// 返回 `None`。
pub fn video_filter(plan: &VideoPlan) -> Option<String> {
    let scaled = downscale(plan.source.frame_size().0, plan.source.frame_size().1);
    let mut chain = match (plan.grabber, plan.source) {
        (Grabber::GfxCapture, Source::Monitor { hmonitor, area, .. }) => {
            let mut s = format!("gfxcapture=hmonitor={hmonitor}");
            let c = area.crop;
            if !c.is_empty() {
                s.push_str(&format!(
                    ":crop_left={}:crop_top={}:crop_right={}:crop_bottom={}",
                    c.left, c.top, c.right, c.bottom
                ));
            }
            s
        }
        (Grabber::GfxCapture, Source::Window { hwnd, .. }) => {
            // 窗口中途改变大小时等比缩放加黑边，输出尺寸不变。
            format!("gfxcapture=hwnd={hwnd}:resize_mode=scale_aspect")
        }
        (
            Grabber::DdaGrab,
            Source::Monitor {
                area, output_idx, ..
            },
        ) => {
            let idx = output_idx?;
            let a = area.area;
            let m = area.monitor;
            format!(
                "ddagrab=output_idx={idx}:framerate={}:draw_mouse={}:offset_x={}:offset_y={}:video_size={}x{}",
                plan.fps,
                b(plan.cursor),
                a.x - m.x,
                a.y - m.y,
                a.w,
                a.h
            )
        }
        (Grabber::DdaGrab, Source::Window { .. }) => return None,
    };
    if plan.grabber == Grabber::GfxCapture {
        match scaled {
            Some((w, h)) => chain.push_str(&format!(":width={w}:height={h}")),
            None => chain.push_str(":width=-2:height=-2"),
        }
        chain.push_str(&format!(
            ":max_framerate={}:capture_cursor={}:capture_border=0:display_border=0",
            plan.fps,
            b(plan.cursor)
        ));
    }
    // ddagrab 不会自己缩放，缩放并进 scale_d3d11 / 软件 scale。
    let dda_scale = if plan.grabber == Grabber::DdaGrab {
        scaled
    } else {
        None
    };
    let tail = match plan.encoder {
        Encoder::Nvenc | Encoder::Amf => scale_d3d11(dda_scale),
        Encoder::Qsv => format!(
            "{},hwmap=derive_device=qsv,format=qsv",
            scale_d3d11(dda_scale)
        ),
        Encoder::Mf => format!("hwdownload,format=bgra{},format=nv12", sw_scale(dda_scale)),
        Encoder::X264 => format!(
            "hwdownload,format=bgra{},format=yuv420p",
            sw_scale(dda_scale)
        ),
    };
    debug_assert_eq!(plan.encoder.zero_copy(), tail.starts_with("scale_d3d11"));
    Some(format!("{chain},{tail}[v]"))
}

fn scale_d3d11(size: Option<(u32, u32)>) -> String {
    match size {
        Some((w, h)) => format!("scale_d3d11=width={w}:height={h}:format=nv12"),
        None => "scale_d3d11=format=nv12".into(),
    }
}

fn sw_scale(size: Option<(u32, u32)>) -> String {
    size.map(|(w, h)| format!(",scale={w}:{h}"))
        .unwrap_or_default()
}

/// 编码参数：三档质量（各家刻度不完全可比，是经验值，真机再调）、GOP 2 秒、
/// 不用 B 帧、BT.709 limited。
pub fn encoder_args(encoder: Encoder, quality: Quality, fps: u32) -> Vec<String> {
    let q = |s: u32, n: u32, h: u32| quality.pick(s, n, h).to_string();
    let mut a: Vec<String> = vec!["-c:v".into(), encoder.ffmpeg_name().into()];
    match encoder {
        Encoder::Nvenc => a.extend(
            ["-preset", "p4", "-rc", "vbr", "-cq"]
                .map(String::from)
                .into_iter()
                .chain([q(28, 24, 21), "-b:v".into(), "0".into()]),
        ),
        Encoder::Qsv => a.extend(["-global_quality".into(), q(28, 24, 21)]),
        Encoder::Amf => a.extend(
            ["-rc", "qvbr", "-qvbr_quality_level"]
                .map(String::from)
                .into_iter()
                .chain([q(28, 24, 21)]),
        ),
        Encoder::Mf => a.extend(
            ["-rate_control", "quality", "-quality"]
                .map(String::from)
                .into_iter()
                .chain([q(60, 70, 80)]),
        ),
        Encoder::X264 => a.extend(
            ["-preset", "veryfast", "-crf"]
                .map(String::from)
                .into_iter()
                .chain([q(26, 23, 20), "-pix_fmt".into(), "yuv420p".into()]),
        ),
    }
    a.extend([
        "-g".to_string(),
        (fps * 2).to_string(),
        "-bf".into(),
        "0".into(),
        "-color_primaries".into(),
        "bt709".into(),
        "-color_trc".into(),
        "bt709".into(),
        "-colorspace".into(),
        "bt709".into(),
        "-color_range".into(),
        "tv".into(),
    ]);
    a
}

/// 公共的开头：不打 banner、只报 warning，进度走 stdout。
pub fn common_head() -> Vec<String> {
    [
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "warning",
        "-progress",
        "pipe:1",
        "-stats_period",
        "0.5",
    ]
    .map(String::from)
    .to_vec()
}

/// 音频输入：FastPin 写的 48k/2ch s16le，从命名管道读。
///
/// 用命名管道而不是 `-handle <N> -i handle:`：FFmpeg 9.1 见到 `handle:` 输入会禁用
/// stdin 交互，停止时写入的 `q` 不再生效；命名管道走普通文件协议，`q` 照常收尾。
/// 另外 FFmpeg 9.x 不允许把 `-thread_queue_size` 用在输入前，这里也不传。
pub fn audio_input_args(pipe_name: &str) -> Vec<String> {
    vec![
        "-f".into(),
        "s16le".into(),
        "-ar".into(),
        AUDIO_RATE.to_string(),
        "-ac".into(),
        AUDIO_CHANNELS.to_string(),
        "-i".into(),
        pipe_name.to_string(),
    ]
}

/// 一段录制的完整参数（不含程序名）。`audio_input` 为 `None` 时不录音轨。
/// `audio_input` 默认用 [`audio_input_args`]；测试里可以换成文件输入。
pub fn record_args(
    plan: &VideoPlan,
    audio_input: Option<Vec<String>>,
    out: &str,
) -> Option<Vec<String>> {
    let filter = video_filter(plan)?;
    let mut a = common_head();
    // 视频源是 lavfi 滤镜，放在 -filter_complex 里；音频是唯一的 -i，编号 0。
    let has_audio = audio_input.is_some();
    if let Some(input) = audio_input {
        a.extend(input);
    }
    a.push("-filter_complex".into());
    a.push(filter);
    a.extend(["-map".into(), "[v]".into()]);
    if has_audio {
        a.extend(
            [
                "-map",
                "0:a",
                "-af",
                "aresample=async=1:first_pts=0",
                "-c:a",
                "aac",
                "-b:a",
                AUDIO_BITRATE,
            ]
            .map(String::from),
        );
    }
    a.extend(encoder_args(plan.encoder, plan.quality, plan.fps));
    a.extend([
        "-fps_mode".to_string(),
        "cfr".into(),
        "-r".into(),
        plan.fps.to_string(),
    ]);
    a.extend(["-f".into(), "matroska".into(), "-y".into(), out.into()]);
    Some(a)
}

/// 1 帧试编码：系统内存里的 NV12 黑帧，能编出来就说明驱动 / 显卡可用。
pub fn probe_args(encoder: Encoder) -> Vec<String> {
    let mut a: Vec<String> = [
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=black:s=256x256:r=30",
        "-frames:v",
        "3",
        "-pix_fmt",
    ]
    .map(String::from)
    .to_vec();
    a.push(if encoder == Encoder::X264 {
        "yuv420p".into()
    } else {
        "nv12".into()
    });
    a.extend(["-c:v".into(), encoder.ffmpeg_name().into()]);
    a.extend(["-f".into(), "null".into(), "-".into()]);
    a
}

/// 解析 `ffmpeg -hide_banner -encoders` 的输出，按探测顺序返回编进构建的候选。
///
/// 行格式：` V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)`。
pub fn parse_encoders(text: &str) -> Vec<Encoder> {
    let names: Vec<&str> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let flags = parts.next()?;
            let name = parts.next()?;
            (flags.len() == 6 && flags.starts_with('V')).then_some(name)
        })
        .collect();
    Encoder::PROBE_ORDER
        .into_iter()
        .filter(|e| names.contains(&e.ffmpeg_name()))
        .collect()
}

/// 一次 `-progress` 汇报（`progress=continue|end` 收尾的一组 `key=value`）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Progress {
    pub frame: u64,
    pub drop_frames: u64,
    pub out_time_us: u64,
    pub speed: Option<f32>,
    pub end: bool,
}

/// 逐行喂入 FFmpeg 的 `-progress` 输出，凑满一组就返回。
#[derive(Debug, Default)]
pub struct ProgressParser {
    cur: Progress,
}

impl ProgressParser {
    pub fn feed(&mut self, line: &str) -> Option<Progress> {
        let (k, v) = line.trim().split_once('=')?;
        let v = v.trim();
        match k.trim() {
            "frame" => self.cur.frame = v.parse().unwrap_or(self.cur.frame),
            "drop_frames" => self.cur.drop_frames = v.parse().unwrap_or(self.cur.drop_frames),
            // `out_time_ms` 其实也是微秒（历史遗留）；两个都认，`N/A` 忽略。
            "out_time_us" | "out_time_ms" => {
                if let Ok(n) = v.parse::<i64>() {
                    self.cur.out_time_us = n.max(0) as u64;
                }
            }
            "speed" => self.cur.speed = v.trim_end_matches('x').trim().parse().ok(),
            "progress" => {
                self.cur.end = v == "end";
                let done = self.cur;
                self.cur.end = false;
                return Some(done);
            }
            _ => {}
        }
        None
    }
}

/// 连接一段段 MKV：concat demuxer 的列表文件内容。路径里的 `'` 按
/// concat 的转义规则写成 `'\''`。
pub fn concat_list(segments: &[String]) -> String {
    let mut s = String::from("ffconcat version 1.0\n");
    for seg in segments {
        s.push_str("file '");
        s.push_str(&seg.replace('\'', "'\\''"));
        s.push_str("'\n");
    }
    s
}

/// 多段：concat + 流拷贝 + faststart 写 MP4。
pub fn concat_args(list: &str, out: &str) -> Vec<String> {
    [
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "error",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
        list,
        "-map",
        "0",
        "-c",
        "copy",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
        "-y",
        out,
    ]
    .map(String::from)
    .to_vec()
}

/// 只有一段：直接 remux。
pub fn remux_args(segment: &str, out: &str) -> Vec<String> {
    [
        "-hide_banner",
        "-nostats",
        "-loglevel",
        "error",
        "-i",
        segment,
        "-map",
        "0",
        "-c",
        "copy",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
        "-y",
        out,
    ]
    .map(String::from)
    .to_vec()
}

/// 动图导出的帧率上限与最大宽度：录屏原尺寸可能很大，需要限制以保证可用体积。
pub const GIF_FPS: u32 = 15;
pub const GIF_MAX_WIDTH: u32 = 960;
pub const WEBP_FPS: u32 = 24;
pub const WEBP_MAX_WIDTH: u32 = 1280;

fn anim_head(input: &[String]) -> Vec<String> {
    let mut a = ["-hide_banner", "-nostats", "-loglevel", "error"]
        .map(String::from)
        .to_vec();
    a.extend(input.iter().cloned());
    a
}

fn push_all(a: &mut Vec<String>, args: &[&str]) {
    a.extend(args.iter().map(|s| String::from(*s)));
}

fn anim_scale_filter(fps: u32, max_width: u32) -> String {
    format!("fps={fps},scale=w='min({max_width},iw)':h=-2:flags=lanczos")
}

/// GIF 第一遍：统计调色板并写出一张 `palette` 图片。
///
/// `input` 是 `-i <分段>` 或 `-f concat -safe 0 -i <列表>` 参数。
pub fn gif_palette_args(input: &[String], palette: &str) -> Vec<String> {
    let mut a = anim_head(input);
    a.push("-vf".into());
    a.push(format!(
        "{},palettegen=max_colors=256:reserve_transparent=0:stats_mode=diff",
        anim_scale_filter(GIF_FPS, GIF_MAX_WIDTH)
    ));
    push_all(&mut a, &["-frames:v", "1", "-update", "1", "-y"]);
    a.push(palette.into());
    a
}

/// GIF 第二遍：用第一遍的调色板编码循环动图（无声）。
pub fn gif_encode_args(input: &[String], palette: &str, out: &str) -> Vec<String> {
    let mut a = anim_head(input);
    a.push("-i".into());
    a.push(palette.into());
    a.push("-filter_complex".into());
    a.push(format!(
        "[0:v:0]{}[v];[v][1:v]paletteuse=dither=sierra2_4a:diff_mode=rectangle[out]",
        anim_scale_filter(GIF_FPS, GIF_MAX_WIDTH)
    ));
    push_all(
        &mut a,
        &["-map", "[out]", "-an", "-loop", "0", "-f", "gif", "-y"],
    );
    a.push(out.into());
    a
}

/// 动画 WebP：直接转码为无声循环动图。
pub fn webp_args(input: &[String], out: &str) -> Vec<String> {
    let mut a = anim_head(input);
    a.push("-vf".into());
    a.push(anim_scale_filter(WEBP_FPS, WEBP_MAX_WIDTH));
    push_all(
        &mut a,
        &[
            "-c:v",
            "libwebp_anim",
            "-lossless",
            "0",
            "-quality",
            "75",
            "-loop",
            "0",
            "-an",
            "-f",
            "webp",
            "-y",
        ],
    );
    a.push(out.into());
    a
}

/// 按 `CommandLineToArgvW` / MSVCRT 的规则把一个参数写进命令行：含空白或引号时
/// 加引号；引号前的反斜杠加倍，结尾的反斜杠在收尾引号前加倍。
pub fn quote_arg(arg: &str, out: &mut String) {
    let needs = arg.is_empty() || arg.contains([' ', '\t', '\n', '\x0b', '"']);
    if !needs {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            c => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
}

/// 完整命令行：程序路径 + 参数。
pub fn command_line(exe: &str, args: &[String]) -> String {
    let mut s = String::new();
    quote_arg(exe, &mut s);
    for a in args {
        s.push(' ');
        quote_arg(a, &mut s);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon() -> PxRect {
        PxRect {
            x: 0,
            y: 0,
            w: 2560,
            h: 1440,
        }
    }

    #[test]
    fn region_is_clipped_to_its_monitor_and_made_even() {
        let sel = PxRect {
            x: 101,
            y: 51,
            w: 801,
            h: 601,
        };
        let a = monitor_area(mon(), sel).unwrap();
        assert_eq!(
            a.area,
            PxRect {
                x: 101,
                y: 51,
                w: 800,
                h: 600
            }
        );
        assert_eq!(
            a.crop,
            Crop {
                left: 101,
                top: 51,
                right: 2560 - 901,
                bottom: 1440 - 651
            }
        );
        // 跨出右下角：裁到显示器内。
        let a = monitor_area(
            mon(),
            PxRect {
                x: 2400,
                y: 1300,
                w: 500,
                h: 500,
            },
        )
        .unwrap();
        assert_eq!((a.area.w, a.area.h), (160, 140));
        assert_eq!((a.crop.right, a.crop.bottom), (0, 0));
        // 太小。
        assert!(
            monitor_area(
                mon(),
                PxRect {
                    x: 0,
                    y: 0,
                    w: 63,
                    h: 500
                }
            )
            .is_none()
        );
        // 不相交。
        assert!(
            monitor_area(
                mon(),
                PxRect {
                    x: 3000,
                    y: 0,
                    w: 100,
                    h: 100
                }
            )
            .is_none()
        );
        // 整屏：crop 全 0。
        assert!(monitor_area(mon(), mon()).unwrap().crop.is_empty());
    }

    #[test]
    fn second_monitor_with_negative_origin() {
        let left = PxRect {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let sel = PxRect {
            x: -1000,
            y: 100,
            w: 2000,
            h: 300,
        };
        let i = pick_monitor(&[mon(), left], sel).unwrap();
        assert_eq!(i, 1);
        let a = monitor_area(left, sel).unwrap();
        assert_eq!(a.area.w, 1000);
        assert_eq!(a.crop.left, 920);
        assert_eq!(a.crop.right, 0);
        // 起点不在任何屏上：取交集最大的。
        let sel = PxRect {
            x: -3000,
            y: 0,
            w: 1500,
            h: 100,
        };
        assert_eq!(pick_monitor(&[mon(), left], sel), Some(1));
    }

    #[test]
    fn downscale_caps_long_edge_and_keeps_even() {
        assert_eq!(downscale(3840, 2160), None);
        assert_eq!(downscale(5120, 2880), Some((3840, 2160)));
        assert_eq!(downscale(7680, 2160), Some((3840, 1080)));
        let (w, h) = downscale(5119, 1441).unwrap();
        assert_eq!(w, 3840);
        assert_eq!(h % 2, 0);
        assert_eq!(downscale(2000, 6000), Some((1280, 3840)));
    }

    fn region_plan(encoder: Encoder) -> VideoPlan {
        let area = monitor_area(
            mon(),
            PxRect {
                x: 100,
                y: 50,
                w: 800,
                h: 600,
            },
        )
        .unwrap();
        VideoPlan {
            source: Source::Monitor {
                hmonitor: 65537,
                area,
                output_idx: Some(0),
            },
            grabber: Grabber::GfxCapture,
            fps: 30,
            cursor: true,
            encoder,
            quality: Quality::Standard,
        }
    }

    #[test]
    fn gfxcapture_region_chains_per_encoder() {
        let f = video_filter(&region_plan(Encoder::Nvenc)).unwrap();
        assert_eq!(
            f,
            "gfxcapture=hmonitor=65537:crop_left=100:crop_top=50:crop_right=1660:crop_bottom=790\
             :width=-2:height=-2:max_framerate=30:capture_cursor=1:capture_border=0:display_border=0,\
             scale_d3d11=format=nv12[v]"
        );
        assert!(
            video_filter(&region_plan(Encoder::Qsv))
                .unwrap()
                .ends_with(",scale_d3d11=format=nv12,hwmap=derive_device=qsv,format=qsv[v]")
        );
        assert!(
            video_filter(&region_plan(Encoder::Amf))
                .unwrap()
                .ends_with(",scale_d3d11=format=nv12[v]")
        );
        assert!(
            video_filter(&region_plan(Encoder::Mf))
                .unwrap()
                .ends_with(",hwdownload,format=bgra,format=nv12[v]")
        );
        assert!(
            video_filter(&region_plan(Encoder::X264))
                .unwrap()
                .ends_with(",hwdownload,format=bgra,format=yuv420p[v]")
        );
    }

    #[test]
    fn window_and_fullscreen_and_big_monitor() {
        let mut p = region_plan(Encoder::X264);
        p.source = Source::Window {
            hwnd: 1312766,
            size: (1280, 720),
        };
        p.cursor = false;
        let f = video_filter(&p).unwrap();
        assert!(f.starts_with(
            "gfxcapture=hwnd=1312766:resize_mode=scale_aspect:width=-2:height=-2:max_framerate=30:capture_cursor=0"
        ));
        // 窗口不能走 ddagrab。
        p.grabber = Grabber::DdaGrab;
        assert!(video_filter(&p).is_none());

        // 5K 整屏：gfxcapture 直接输出 3840×2160。
        let big = PxRect {
            x: 0,
            y: 0,
            w: 5120,
            h: 2880,
        };
        let mut p = region_plan(Encoder::Nvenc);
        p.source = Source::Monitor {
            hmonitor: 1,
            area: monitor_area(big, big).unwrap(),
            output_idx: Some(1),
        };
        let f = video_filter(&p).unwrap();
        assert!(f.starts_with("gfxcapture=hmonitor=1:width=3840:height=2160:"));
        // ddagrab 兜底：偏移相对显示器，缩放并进 scale_d3d11。
        p.grabber = Grabber::DdaGrab;
        let f = video_filter(&p).unwrap();
        assert_eq!(
            f,
            "ddagrab=output_idx=1:framerate=30:draw_mouse=1:offset_x=0:offset_y=0:video_size=5120x2880,\
             scale_d3d11=width=3840:height=2160:format=nv12[v]"
        );
        p.encoder = Encoder::X264;
        assert!(
            video_filter(&p)
                .unwrap()
                .ends_with("hwdownload,format=bgra,scale=3840:2160,format=yuv420p[v]")
        );
        // 找不到 DXGI 输出序号就不能用 ddagrab。
        p.source = Source::Monitor {
            hmonitor: 1,
            area: monitor_area(big, big).unwrap(),
            output_idx: None,
        };
        assert!(video_filter(&p).is_none());
    }

    #[test]
    fn quality_tiers_map_per_encoder() {
        let get = |e, q| {
            let a = encoder_args(e, q, 30);
            a.join(" ")
        };
        assert!(get(Encoder::Nvenc, Quality::Smooth).contains("-cq 28"));
        assert!(get(Encoder::Nvenc, Quality::High).contains("-cq 21"));
        assert!(get(Encoder::Qsv, Quality::Standard).contains("-global_quality 24"));
        assert!(get(Encoder::Amf, Quality::High).contains("-qvbr_quality_level 21"));
        assert!(get(Encoder::Mf, Quality::Smooth).contains("-quality 60"));
        assert!(get(Encoder::X264, Quality::Standard).contains("-preset veryfast -crf 23"));
        let a = get(Encoder::X264, Quality::Standard);
        assert!(a.contains("-g 60 -bf 0"), "{a}");
        assert!(get(Encoder::Nvenc, Quality::Standard).contains("-g 60"));
        assert!(
            encoder_args(Encoder::Amf, Quality::Standard, 60)
                .join(" ")
                .contains("-g 120")
        );
        assert_eq!(Quality::from_key("bogus"), Quality::Standard);
        assert_eq!(Quality::from_key("high"), Quality::High);
    }

    #[test]
    fn record_args_with_and_without_audio() {
        let p = region_plan(Encoder::Nvenc);
        let pipe = "\\\\.\\pipe\\FastPinAudio-1-0";
        let a = record_args(&p, Some(audio_input_args(pipe)), "C:\\t\\seg-0001.mkv").unwrap();
        let j = a.join(" ");
        assert!(j.starts_with(
            "-hide_banner -nostats -loglevel warning -progress pipe:1 -stats_period 0.5 "
        ));
        assert!(j.contains(
            "-f s16le -ar 48000 -ac 2 -i \\\\.\\pipe\\FastPinAudio-1-0 -filter_complex gfxcapture="
        ));
        assert!(j.contains(
            "-map [v] -map 0:a -af aresample=async=1:first_pts=0 -c:a aac -b:a 160k -c:v h264_nvenc"
        ));
        assert!(j.ends_with("-fps_mode cfr -r 30 -f matroska -y C:\\t\\seg-0001.mkv"));
        let a = record_args(&p, None, "x.mkv").unwrap().join(" ");
        assert!(!a.contains("-map 0:a"));
        assert!(!a.contains("FastPinAudio"));
        assert!(!a.contains("aac"));
    }

    #[test]
    fn encoders_list_is_parsed_in_probe_order() {
        let text = "Encoders:\n V..... = Video\n ------\n V....D libx264              libx264 H.264 / AVC (codec h264)\n V....D h264_amf             AMD AMF H.264 Encoder (codec h264)\n V....D h264_mf              H264 via MediaFoundation (codec h264)\n V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)\n V..... h264_qsv             H.264 / AVC (Intel Quick Sync Video acceleration) (codec h264)\n A....D aac                  AAC (Advanced Audio Coding)\n";
        assert_eq!(
            parse_encoders(text),
            vec![
                Encoder::Nvenc,
                Encoder::Qsv,
                Encoder::Amf,
                Encoder::Mf,
                Encoder::X264
            ]
        );
        assert_eq!(parse_encoders(" V....D libx264  x\n"), vec![Encoder::X264]);
        assert!(parse_encoders("").is_empty());
        assert_eq!(Encoder::from_key(" QSV "), Some(Encoder::Qsv));
        assert_eq!(Encoder::from_key("auto"), None);
    }

    #[test]
    fn probe_args_shape() {
        assert_eq!(
            probe_args(Encoder::Nvenc).join(" "),
            "-hide_banner -nostats -loglevel error -f lavfi -i color=black:s=256x256:r=30 -frames:v 3 -pix_fmt nv12 -c:v h264_nvenc -f null -"
        );
        assert!(
            probe_args(Encoder::X264)
                .join(" ")
                .contains("-pix_fmt yuv420p -c:v libx264")
        );
    }

    #[test]
    fn progress_blocks_are_parsed() {
        let mut p = ProgressParser::default();
        let block = "frame=42\nfps=30.0\nstream_0_0_q=23.0\nbitrate=N/A\ntotal_size=1024\nout_time_us=1400000\nout_time_ms=1400000\nout_time=00:00:01.400000\ndup_frames=0\ndrop_frames=2\nspeed=1.01x\nprogress=continue\n";
        let mut got = None;
        for line in block.lines() {
            if let Some(g) = p.feed(line) {
                got = Some(g);
            }
        }
        let g = got.unwrap();
        assert_eq!(g.frame, 42);
        assert_eq!(g.drop_frames, 2);
        assert_eq!(g.out_time_us, 1_400_000);
        assert_eq!(g.speed, Some(1.01));
        assert!(!g.end);
        for line in ["out_time_us=N/A", "speed=N/A", "progress=end"] {
            if let Some(g) = p.feed(line) {
                got = Some(g);
            }
        }
        let g = got.unwrap();
        assert!(g.end);
        assert_eq!(g.out_time_us, 1_400_000);
        assert_eq!(g.speed, None);
        assert!(p.feed("garbage").is_none());
    }

    #[test]
    fn command_line_quoting_follows_msvcrt_rules() {
        let q = |a: &str| {
            let mut s = String::new();
            quote_arg(a, &mut s);
            s
        };
        assert_eq!(q("plain"), "plain");
        assert_eq!(q(""), "\"\"");
        assert_eq!(q("a b"), "\"a b\"");
        assert_eq!(q("C:\\Program Files\\"), "\"C:\\Program Files\\\\\"");
        assert_eq!(q("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(q("a\\\"b"), "\"a\\\\\\\"b\"");
        assert_eq!(q("C:\\no\\space"), "C:\\no\\space");
        assert_eq!(
            command_line("C:\\x y\\ffmpeg.exe", &["-i".into(), "handle:".into()]),
            "\"C:\\x y\\ffmpeg.exe\" -i handle:"
        );
    }

    #[test]
    fn concat_list_escapes_quotes() {
        let l = concat_list(&[
            "C:\\a\\seg-0001.mkv".into(),
            "C:\\it's\\seg-0002.mkv".into(),
        ]);
        assert_eq!(
            l,
            "ffconcat version 1.0\nfile 'C:\\a\\seg-0001.mkv'\nfile 'C:\\it'\\''s\\seg-0002.mkv'\n"
        );
        assert!(concat_args("l.txt", "o.mp4.part").join(" ").contains(
            "-f concat -safe 0 -i l.txt -map 0 -c copy -movflags +faststart -f mp4 -y o.mp4.part"
        ));
        assert!(
            remux_args("s.mkv", "o.mp4.part")
                .join(" ")
                .contains("-i s.mkv -map 0 -c copy -movflags +faststart -f mp4 -y o.mp4.part")
        );
    }

    #[test]
    fn animation_export_args_cap_size_and_drop_audio() {
        let input = vec!["-i".to_string(), "s.mkv".to_string()];
        let pal = gif_palette_args(&input, "palette.png").join(" ");
        assert!(pal.starts_with("-hide_banner -nostats -loglevel error -i s.mkv -vf "));
        assert!(
            pal.contains("fps=15,scale=w='min(960,iw)':h=-2:flags=lanczos"),
            "{pal}"
        );
        assert!(
            pal.contains("palettegen=max_colors=256:reserve_transparent=0:stats_mode=diff"),
            "{pal}"
        );
        assert!(
            pal.ends_with("-frames:v 1 -update 1 -y palette.png"),
            "{pal}"
        );

        let gif = gif_encode_args(&input, "palette.png", "o.gif.part").join(" ");
        assert!(gif.contains("-i s.mkv -i palette.png -filter_complex "));
        assert!(gif.contains("[0:v:0]fps=15,scale=w='min(960,iw)':h=-2:flags=lanczos[v]"));
        assert!(gif.contains("[v][1:v]paletteuse=dither=sierra2_4a:diff_mode=rectangle[out]"));
        assert!(
            gif.ends_with("-map [out] -an -loop 0 -f gif -y o.gif.part"),
            "{gif}"
        );

        let webp = webp_args(&input, "o.webp.part").join(" ");
        assert!(webp.contains("-i s.mkv -vf fps=24,scale=w='min(1280,iw)':h=-2:flags=lanczos"));
        assert!(
            webp.contains("-c:v libwebp_anim -lossless 0 -quality 75 -loop 0 -an"),
            "{webp}"
        );
        assert!(webp.ends_with("-f webp -y o.webp.part"), "{webp}");

        let concat_input = ["-f", "concat", "-safe", "0", "-i", "list.txt"]
            .map(String::from)
            .to_vec();
        assert!(
            gif_palette_args(&concat_input, "p.png")
                .join(" ")
                .contains("-f concat -safe 0 -i list.txt -vf ")
        );
    }
}
