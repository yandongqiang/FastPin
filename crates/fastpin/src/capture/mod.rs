mod d3d;
mod dxgi_dup;
mod monitors;
mod wgc;

use std::time::Instant;

pub use d3d::{Gpu, GpuShaders, RestoreGpu, drop_gpu_resources};
pub use monitors::{
    MonitorInfo, dxgi_allowed, enumerate_monitors, foreground_covers_monitor,
    monitor_from_foreground, query_d3d_fullscreen_notification, query_monitor_exclusive,
    virtual_desktop,
};
pub use wgc::{WgcLive, start_live};

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};

use crate::error::{Error, Result};
use crate::exclusive::{ExclusiveHints, is_exclusive_fullscreen};
use crate::hdr::REFERENCE_WHITE_NITS;
use crate::perf::PerfSession;

/// How long a single monitor may take to hand back a frame. This sits on the
/// hotkey-to-overlay path, so it is a user-visible stall, not a background wait.
pub(super) const FRAME_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// One monitor whose frame could not be captured. The composite has a hole in
/// this region, so callers must be able to tell the user instead of silently
/// delivering an incomplete "full desktop" screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingRegion {
    pub monitor: usize,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

pub struct CapturedDesktop {
    pub gpu: Gpu,
    /// Device generation this capture was taken on. A capture from an older
    /// generation must never be cropped/presented on the replacement device.
    pub generation: u64,
    /// GPU BGRA8 display texture used as overlay freeze background (no CPU blit).
    pub sdr_display: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub sdr_white_nits: f32,
    pub hdr: bool,
    pub used_dxgi_dup: bool,
    /// 多显示器采集中失败的屏幕区域；为空表示整张桌面都拿到了。
    pub missing_regions: Vec<MissingRegion>,
}

enum WgcOutcome {
    Ready(wgc::WgcReady),
    /// No usable frame: session never started, wait failed, or worker died.
    Missing,
}

/// WGC sessions started and frames waited off the GPU context borrow.
pub struct PreparedCapture {
    gpu: Gpu,
    monitors: Vec<MonitorInfo>,
    target_indices: Vec<usize>,
    capture_all: bool,
    /// 每个 target 一份独占预判（per-monitor），capture 阶段再用本屏的 WGC 近黑
    /// 信号补充。不能用一个全局 guess 决定所有屏是否跳过 WGC。
    exclusive_hints: Vec<ExclusiveHints>,
    any_hdr: bool,
    sdr_white: f32,
    overlay_luid: (u32, i32),
    wgc: Vec<WgcOutcome>,
}

/// Start WGC (CreateFreeThreaded) and wait for frames in parallel. Do not call while
/// holding `with_gpu_context` — only the device (via `Gpu`) is needed here.
pub fn prepare_capture(
    region: bool,
    region_hint: Option<(i32, i32, u32, u32)>,
    device: &ID3D11Device,
    shaders: &GpuShaders,
    overlay_luid: (u32, i32),
) -> Result<PreparedCapture> {
    // Cursor composition is a per-WGC-session switch. Read it once here so
    // every monitor captured by this shot agrees, even if settings are edited
    // while the parallel waits are in flight.
    let show_cursor = crate::config::get().screenshot.show_cursor;
    let gpu = Gpu::bind(device, shaders);
    let monitors = enumerate_monitors()?;
    if monitors.is_empty() {
        return Err(Error::new("no monitors"));
    }
    let fg_idx = monitor_from_foreground(&monitors);
    let focus_idx = fg_idx.unwrap_or(0);

    // QUNS 是整机标志：任意屏的全屏游戏都会置位，不能据此跳过所有屏的 WGC。
    // 这里只记录一次，是否算本屏独占由每 target 的 ExclusiveHints 决定。
    let d3d_fs = query_d3d_fullscreen_notification();

    // 独占现在逐 target 处理，不能因为一块屏独占就把整个虚拟桌面降级成单屏捕获。
    let capture_all = region;
    // A region hint that lands fully inside one monitor only needs that monitor:
    // long-capture polls this every 450 ms, and capturing the whole virtual
    // desktop each tick just to crop it back down is wasted WGC/composite work.
    let hint_idx = region_hint.and_then(|(x, y, w, h)| {
        monitors.iter().position(|m| {
            x >= m.x && y >= m.y && x + w as i32 <= m.x + m.w && y + h as i32 <= m.y + m.h
        })
    });
    let (focus_idx, capture_all) = match hint_idx {
        Some(idx) => (idx, false),
        None => (focus_idx, capture_all),
    };
    let target_indices: Vec<usize> = if capture_all {
        (0..monitors.len()).collect()
    } else {
        vec![focus_idx]
    };

    // 每个 target 独立探测：本屏 DXGI 输出脱离桌面是直接证据；整机 QUNS 只有
    // 在本屏被前台窗口覆盖时才参与判断。
    let exclusive_hints: Vec<ExclusiveHints> = target_indices
        .iter()
        .map(|&i| {
            let mon = &monitors[i];
            ExclusiveHints {
                dxgi_output_detached: query_monitor_exclusive(mon),
                d3d_fullscreen_notification: d3d_fs,
                foreground_covers_monitor: foreground_covers_monitor(mon),
                wgc_frame_near_black: false,
            }
        })
        .collect();

    let any_hdr = target_indices.iter().any(|&i| monitors[i].hdr);
    // 多 HDR 屏的 SDR 白点可能不同。每个 SDR piece 的 white-lift 会按自己那块屏
    // 的 sdr_white_nits 做；最终 tonemap 作用于整张合成图，只能取一个值，这里取
    // 所有目标 HDR 屏的最大值以保留亮部、避免整体偏暗（取舍说明见 capture_for_action）。
    let sdr_white = target_indices
        .iter()
        .map(|&i| &monitors[i])
        .filter(|m| m.hdr)
        .map(|m| m.sdr_white_nits)
        .fold(REFERENCE_WHITE_NITS, f32::max);

    let want_hdr = any_hdr;
    let mut wgc: Vec<WgcOutcome> = Vec::with_capacity(target_indices.len());
    let mut joins = Vec::new();

    for (slot, &idx) in target_indices.iter().enumerate() {
        if is_exclusive_fullscreen(exclusive_hints[slot])
            && dxgi_allowed(&monitors[idx], overlay_luid)
        {
            // 只跳过这一块屏的 WGC，改走 DXGI 独占捕获；其它屏照常 WGC。
            // DXGI 被 LUID 挡住时仍让 WGC 试一次，免得直接留下黑块。
            wgc.push(WgcOutcome::Missing);
            continue;
        }
        match wgc::start_monitor(&gpu, &monitors[idx], want_hdr, show_cursor) {
            Ok(pending) => {
                // Placeholder until the wait thread returns.
                wgc.push(WgcOutcome::Missing);
                joins.push(std::thread::spawn(move || (slot, wgc::wait_frame(pending))));
            }
            Err(_) => wgc.push(WgcOutcome::Missing),
        }
    }

    for join in joins {
        // Wait failure or a panicked worker leaves the slot Missing.
        if let Ok((slot, Ok(ready))) = join.join() {
            wgc[slot] = WgcOutcome::Ready(ready);
        }
    }

    Ok(PreparedCapture {
        gpu,
        monitors,
        target_indices,
        capture_all,
        exclusive_hints,
        any_hdr,
        sdr_white,
        overlay_luid,
        wgc,
    })
}

/// DuplicateOutput 的第一帧即使 `LastPresentTime != 0` 也可能只是黑帧。近黑就
/// 再取一次；第二次仍近黑则照常接受——用户可能本来就是暗屏，不能无限重试。
fn capture_dxgi_checked(
    gpu: &Gpu,
    ctx: &ID3D11DeviceContext,
    mon: &MonitorInfo,
    want_hdr: bool,
    overlay_luid: (u32, i32),
) -> Result<(ID3D11Texture2D, bool)> {
    let mut attempts = 0;
    loop {
        let (tex, hdr) = dxgi_dup::capture_monitor(gpu, ctx, mon, want_hdr, overlay_luid)?;
        if !gpu.texture_is_near_black(ctx, &tex) || attempts >= 1 {
            return Ok((tex, hdr));
        }
        attempts += 1;
        crate::perf::log_app(&format!(
            "capture: monitor ({}, {}) DXGI frame near-black, retrying",
            mon.x, mon.y
        ));
    }
}

/// `copy_to_owned` / DXGI / composite — must run inside `with_gpu_context`.
pub fn capture_for_action(
    prepared: PreparedCapture,
    perf: &mut PerfSession,
    _device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    _shaders: &GpuShaders,
) -> Result<CapturedDesktop> {
    let _restore = d3d::RestoreGpu::new(ctx);
    let PreparedCapture {
        gpu,
        monitors,
        target_indices,
        capture_all,
        mut exclusive_hints,
        any_hdr,
        sdr_white,
        overlay_luid,
        mut wgc,
    } = prepared;
    let vd = virtual_desktop(&monitors);
    let want_hdr = any_hdr;

    let mut used_dxgi = false;
    // 每块 piece 带上自己显示器的 SDR 白点，合成时各自 white-lift。
    let mut pieces: Vec<(i32, i32, ID3D11Texture2D, bool, f32)> = Vec::new();
    let mut missing: Vec<MissingRegion> = Vec::new();

    for (slot, &idx) in target_indices.iter().enumerate() {
        let mon = &monitors[idx];
        let hints = &mut exclusive_hints[slot];
        let mut got: Option<(ID3D11Texture2D, bool)> = None;

        if let WgcOutcome::Ready(mut ready) = std::mem::replace(&mut wgc[slot], WgcOutcome::Missing)
        {
            // 新建的 WGC 会话第一帧经常是黑的。近黑就再取一帧，最多三帧：
            // 会话/帧池由 `ready` 持有，`drop` 时才关闭，所以后续帧仍可取。
            let deadline = Instant::now() + FRAME_WAIT.saturating_mul(3);
            // 帧数也要封顶：高刷屏 + 整屏暗色时只看时间会连续取上百帧，每帧还
            // 要做 16 次 staging 读回，把热键到覆盖层的路径严重拖慢。
            let mut frames = 0;
            loop {
                if frames >= 3 {
                    break;
                }
                frames += 1;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match ready.next_owned(&gpu, ctx, remaining.min(FRAME_WAIT)) {
                    Ok(frame) => {
                        if gpu.texture_is_near_black(ctx, &frame.texture) {
                            // A near-black frame can mean WGC missed an
                            // exclusive-fullscreen app on **this** monitor;
                            // the global QUNS flag alone must not decide.
                            hints.wgc_frame_near_black = true;
                            crate::perf::log_app(&format!(
                                "capture: monitor {idx} WGC frame near-black, retrying"
                            ));
                            continue;
                        }
                        got = Some((frame.texture, frame.hdr));
                        break;
                    }
                    Err(e) => {
                        crate::perf::log_app(&format!(
                            "capture: monitor {idx} WGC frame unavailable: {e}"
                        ));
                        break;
                    }
                }
            }
        }

        // Every way of reaching `got == None` — create failure, wait failure, a
        // near-black frame, or a session skipped under exclusive fullscreen — wants
        // the same DuplicateOutput1 fallback, so there is nothing left to branch on.
        // Note: DXGI DuplicateOutput1 cannot composite the cursor into a captured
        // frame (unlike WGC's SetIsCursorCaptureEnabled), so `show_cursor` only
        // takes effect on the WGC path above; a DXGI-fallback frame is always
        // cursor-free. This is a platform limitation, not a missed setting.
        if got.is_none() {
            let failure = if dxgi_allowed(mon, overlay_luid) {
                match capture_dxgi_checked(&gpu, ctx, mon, want_hdr, overlay_luid) {
                    Ok((tex, hdr)) => {
                        used_dxgi = true;
                        got = Some((tex, hdr));
                        None
                    }
                    Err(e) => Some((e.to_string(), e)),
                }
            } else {
                Some((
                    "DXGI blocked by adapter LUID mismatch".to_string(),
                    Error::new(
                        "capture unsupported: no WGC frame and DXGI blocked by adapter LUID mismatch",
                    ),
                ))
            };
            if let Some((reason, err)) = failure {
                // 单屏没有「缺一块」可言：保留原来的硬失败，让上层给出可操作提示。
                // 多屏时不能悄悄跳过——记日志并把缺失区域交回调用方展示。
                if target_indices.len() == 1 {
                    return Err(err);
                }
                crate::perf::log_app(&format!(
                    "capture: monitor {idx} ({}, {}, {}x{}) unavailable: {reason}",
                    mon.x, mon.y, mon.w, mon.h
                ));
                missing.push(MissingRegion {
                    monitor: idx,
                    x: mon.x,
                    y: mon.y,
                    w: mon.w.max(0) as u32,
                    h: mon.h.max(0) as u32,
                });
            }
        }

        if let Some((tex, hdr)) = got {
            pieces.push((mon.x, mon.y, tex, hdr, mon.sdr_white_nits));
        }
    }
    perf.mark("T3");

    if pieces.is_empty() {
        return Err(Error::new("no capture frames"));
    }

    let (origin_x, origin_y, width, height) = if capture_all {
        (vd.x, vd.y, vd.w.max(1) as u32, vd.h.max(1) as u32)
    } else {
        let t0 = &monitors[target_indices[0]];
        (t0.x, t0.y, t0.w.max(1) as u32, t0.h.max(1) as u32)
    };

    let format = if any_hdr {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    } else {
        DXGI_FORMAT_B8G8R8A8_UNORM
    };
    let composite = d3d::create_texture(
        &gpu.device,
        width,
        height,
        format,
        windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE
            | windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET,
        windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
        0,
    )?;

    for (mx, my, tex, piece_hdr, piece_white) in &pieces {
        let dst_x = (*mx - origin_x).max(0) as u32;
        let dst_y = (*my - origin_y).max(0) as u32;
        if any_hdr && !*piece_hdr {
            // 每块 SDR piece 用自己那块屏的白点做 white-lift。以前所有 piece 共用
            // 第一块 HDR 屏的 sdr_white_nits，多 HDR 屏白点不同时颜色会错。
            gpu.white_lift_into(ctx, tex, &composite, dst_x, dst_y, *piece_white)?;
        } else {
            // SAFETY: `composite` and `tex` are live textures on the same device and format.
            // Assumes the piece fits at (dst_x, dst_y): its size is not checked against the
            // composite, and D3D11 treats an out-of-bounds destination as an invalid call.
            unsafe {
                ctx.CopySubresourceRegion(&composite, 0, dst_x, dst_y, 0, tex, 0, None);
            }
        }
    }
    perf.mark("T4");

    // 最终 tonemap 作用于整张合成图，只能用一个白点；与 prepare_capture 中的
    // sdr_white 计算保持一致（目标 HDR 屏白点的最大值）。
    let mut sdr_display = gpu.to_sdr_bgra(ctx, &composite, sdr_white)?;
    // Blank-frame guard (C2): an all-zero sdr_display cannot be a real picture
    // (the blit forces alpha to 1), and everything downstream -- overlay, OCR,
    // mosaic, magnifier, save/copy, fullscreen, --once-capture, long capture --
    // reads this texture. Re-run the blit once; if it is still blank, fail so
    // `capture_from_app` can grab a fresh frame instead of showing or exporting
    // an empty image. A failed probe readback is only logged: the crop path has
    // its own guard.
    match gpu.texture_is_blank(ctx, &sdr_display) {
        Ok(false) => {}
        Ok(true) => {
            crate::perf::log_app("capture: sdr_display blank after blit, re-blitting once");
            sdr_display = gpu.to_sdr_bgra(ctx, &composite, sdr_white)?;
            if gpu.texture_is_blank(ctx, &sdr_display).unwrap_or(false) {
                crate::perf::log_app("capture: sdr_display still blank after re-blit");
                return Err(Error::new(crate::black::BLANK_CAPTURE));
            }
        }
        Err(e) => crate::perf::log_app(&format!("capture: blank-frame probe failed: {e}")),
    }
    perf.mark("T5");

    let generation = gpu.generation();
    Ok(CapturedDesktop {
        gpu,
        generation,
        sdr_display,
        width,
        height,
        origin_x,
        origin_y,
        sdr_white_nits: sdr_white,
        hdr: any_hdr,
        used_dxgi_dup: used_dxgi,
        missing_regions: missing,
    })
}

pub fn crop_sdr_bgra(
    cap: &CapturedDesktop,
    ctx: &ID3D11DeviceContext,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, u32, u32, u32)> {
    if !crate::gpu_lifecycle::is_usable(cap.generation) {
        return Err(Error::new(format!(
            "stale capture: generation {} is no longer usable",
            cap.generation
        )));
    }
    let _restore = d3d::RestoreGpu::new(ctx);
    let first = cap
        .gpu
        .read_bgra_region(ctx, &cap.sdr_display, x, y, w, h)?;
    if !crate::black::is_blank(&first.0) {
        return Ok(first);
    }
    // Readback guard (C2), before any annotation is composited: every crop of
    // sdr_display (OCR / translate / pin, save / copy, fullscreen,
    // --once-capture, long capture, mosaic preview, magnifier) goes through
    // here. An all-zero crop is never a real picture; retry the copy once,
    // then refuse rather than hand back an empty image.
    crate::perf::log_app(&format!(
        "capture: crop ({x},{y},{w},{h}) read back blank, retrying once"
    ));
    let second = cap
        .gpu
        .read_bgra_region(ctx, &cap.sdr_display, x, y, w, h)?;
    if crate::black::is_blank(&second.0) {
        return Err(Error::new(crate::black::BLANK_READBACK));
    }
    Ok(second)
}
