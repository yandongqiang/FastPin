//! 音频混音（纯逻辑）：两路 48 kHz 立体声 f32 → 补静音 → 相加 → 软限幅 → s16le。
//!
//! - 系统声音（WASAPI loopback）在没有声音时**不产生数据包**；麦克风则一直有数据。
//!   所以输出按「真实经过的时间」走：每次 `pull` 都把总样本数补到
//!   `已经过的时间 - 抖动余量`，某一路数据不够就用静音补齐。
//! - 某一路积压太多（设备时钟比 QPC 快、或线程被卡住后一次来一大批）时丢掉最旧的
//!   部分，防止声音越来越落后于画面。
//! - 关掉的一路照常消费数据、只是不计入混音，切换无缝（不用重启 FFmpeg）。

use std::collections::VecDeque;

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// 抖动余量：输出始终比真实时间晚这么多，给采集线程留出交付数据的时间。
pub const LATENCY_FRAMES: u64 = (RATE / 20) as u64; // 50 ms
/// 某一路积压超过这么多就丢旧数据。
pub const MAX_BACKLOG_FRAMES: u64 = (RATE / 4) as u64; // 250 ms

#[derive(Debug, Default)]
struct Source {
    buf: VecDeque<f32>,
    muted: bool,
    dropped_frames: u64,
}

#[derive(Debug)]
pub struct Mixer {
    sources: Vec<Source>,
    emitted: u64,
}

impl Mixer {
    pub fn new(sources: usize) -> Self {
        Self {
            sources: (0..sources).map(|_| Source::default()).collect(),
            emitted: 0,
        }
    }

    /// 追加一段交错立体声样本（长度应为偶数；多出的半帧丢弃）。
    pub fn push(&mut self, src: usize, interleaved: &[f32]) {
        if let Some(s) = self.sources.get_mut(src) {
            let n = interleaved.len() / CHANNELS * CHANNELS;
            s.buf.extend(&interleaved[..n]);
        }
    }

    /// 设备报告「这段是静音」（`AUDCLNT_BUFFERFLAGS_SILENT`）时补零。
    pub fn push_silence(&mut self, src: usize, frames: usize) {
        if let Some(s) = self.sources.get_mut(src) {
            s.buf.extend(std::iter::repeat_n(0.0, frames * CHANNELS));
        }
    }

    pub fn set_muted(&mut self, src: usize, muted: bool) {
        if let Some(s) = self.sources.get_mut(src) {
            s.muted = muted;
        }
    }

    #[cfg(test)]
    pub fn emitted_frames(&self) -> u64 {
        self.emitted
    }

    #[cfg(test)]
    pub fn dropped_frames(&self, src: usize) -> u64 {
        self.sources.get(src).map_or(0, |s| s.dropped_frames)
    }

    /// 清空所有积压（暂停 / 换段时用），输出计数归零。
    pub fn reset(&mut self) {
        for s in &mut self.sources {
            s.buf.clear();
        }
        self.emitted = 0;
    }

    /// 输出到 `elapsed_frames - LATENCY_FRAMES` 为止的样本（s16le 交错），
    /// 返回本次输出的帧数。
    pub fn pull(&mut self, elapsed_frames: u64, out: &mut Vec<i16>) -> u64 {
        let target = elapsed_frames.saturating_sub(LATENCY_FRAMES);
        if target <= self.emitted {
            return 0;
        }
        let need = (target - self.emitted) as usize;
        let mut mix = vec![0f32; need * CHANNELS];
        for s in &mut self.sources {
            let avail = s.buf.len() / CHANNELS;
            // 积压太多：丢最旧的部分，只保留 need + 上限。
            let keep = need + MAX_BACKLOG_FRAMES as usize;
            if avail > keep {
                let drop = avail - keep;
                s.buf.drain(..drop * CHANNELS);
                s.dropped_frames += drop as u64;
            }
            let take = (s.buf.len() / CHANNELS).min(need) * CHANNELS;
            if s.muted {
                s.buf.drain(..take);
            } else {
                for (m, v) in mix.iter_mut().zip(s.buf.drain(..take)) {
                    *m += v;
                }
            }
            // 不够的部分就是静音，不需要额外处理。
        }
        out.reserve(mix.len());
        out.extend(mix.into_iter().map(to_i16));
        self.emitted = target;
        need as u64
    }
}

/// 软限幅：±0.9 以内原样，往外平滑压到 ±1.0 以内，两路同时大声时不爆音。
pub fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.9;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        let over = (a - KNEE) / (1.0 - KNEE);
        x.signum() * (KNEE + (1.0 - KNEE) * over.tanh())
    }
}

fn to_i16(x: f32) -> i16 {
    let y = soft_limit(if x.is_finite() { x } else { 0.0 });
    (y * 32767.0).round().clamp(-32768.0, 32767.0) as i16
}

/// WASAPI 交给我们的 f32 字节流（小端）转成样本。
pub fn f32_from_le_bytes(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// s16 样本写成管道要的小端字节。
pub fn i16_to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_padded_to_wall_clock() {
        let mut m = Mixer::new(2);
        let mut out = Vec::new();
        // 1 秒过去，两路都没有数据（loopback 静音时就是这样）。
        let n = m.pull(RATE as u64, &mut out);
        assert_eq!(n, RATE as u64 - LATENCY_FRAMES);
        assert_eq!(out.len(), n as usize * CHANNELS);
        assert!(out.iter().all(|&s| s == 0));
        // 时间没往前走：什么也不输出。
        assert_eq!(m.pull(RATE as u64, &mut out), 0);
        // 总数始终等于经过的时间（减余量）。
        m.pull(3 * RATE as u64, &mut out);
        assert_eq!(m.emitted_frames(), 3 * RATE as u64 - LATENCY_FRAMES);
        assert_eq!(out.len(), m.emitted_frames() as usize * CHANNELS);
    }

    #[test]
    fn sources_are_summed_and_limited() {
        let mut m = Mixer::new(2);
        let frames = 1000usize;
        m.push(0, &[0.25; 2000]);
        m.push(1, &[0.5; 2000]);
        let mut out = Vec::new();
        m.pull(LATENCY_FRAMES + frames as u64, &mut out);
        assert_eq!(out.len(), frames * 2);
        assert!(out.iter().all(|&s| s == (0.75f32 * 32767.0).round() as i16));
        // 过载：两路都满幅，被压到满幅附近而不是溢出回绕。
        m.push(0, &[1.0; 20]);
        m.push(1, &[1.0; 20]);
        out.clear();
        m.pull(LATENCY_FRAMES + frames as u64 + 10, &mut out);
        assert!(out.iter().all(|&s| s > 30000));
        assert!(soft_limit(2.0) <= 1.0 && soft_limit(1.0) < 1.0 && soft_limit(1.0) > 0.97);
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.95), -soft_limit(0.95));
    }

    #[test]
    fn muted_source_is_consumed_but_silent() {
        let mut m = Mixer::new(2);
        m.set_muted(1, true);
        m.push(0, &[0.1; 200]);
        m.push(1, &[0.9; 200]);
        let mut out = Vec::new();
        m.pull(LATENCY_FRAMES + 100, &mut out);
        assert!(out.iter().all(|&s| s == (0.1f32 * 32767.0).round() as i16));
        // 被静音那一路的数据也消费掉了，取消静音后不会补放旧数据。
        m.set_muted(1, false);
        out.clear();
        m.pull(LATENCY_FRAMES + 200, &mut out);
        assert!(out.iter().all(|&s| s == 0));
    }

    #[test]
    fn short_source_pads_tail_with_silence() {
        let mut m = Mixer::new(1);
        m.push(0, &[0.5; 20]);
        let mut out = Vec::new();
        m.pull(LATENCY_FRAMES + 20, &mut out);
        assert_eq!(out.len(), 40);
        assert!(out[..20].iter().all(|&s| s != 0));
        assert!(out[20..].iter().all(|&s| s == 0));
    }

    #[test]
    fn backlog_is_trimmed_to_stay_in_sync() {
        let mut m = Mixer::new(1);
        // 一次性来了 2 秒数据，但时间只过了 0.1 秒。
        m.push(0, &vec![0.2; RATE as usize * 2 * 2]);
        let mut out = Vec::new();
        let n = m.pull(LATENCY_FRAMES + RATE as u64 / 10, &mut out);
        assert_eq!(n, RATE as u64 / 10);
        let dropped = m.dropped_frames(0);
        assert_eq!(dropped, 2 * RATE as u64 - n - MAX_BACKLOG_FRAMES);
        // 剩下的正好是积压上限。
        let mut out = Vec::new();
        m.pull(
            LATENCY_FRAMES + RATE as u64 / 10 + MAX_BACKLOG_FRAMES,
            &mut out,
        );
        assert!(out.iter().all(|&s| s != 0));
        // 半帧（奇数个样本）被忽略。
        m.push(0, &[0.1, 0.1, 0.1]);
        m.reset();
        assert_eq!(m.emitted_frames(), 0);
    }

    #[test]
    fn byte_conversions() {
        let b: Vec<u8> = [0.5f32, -1.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        assert_eq!(f32_from_le_bytes(&b), vec![0.5, -1.0]);
        assert_eq!(i16_to_le_bytes(&[1, -2]), vec![1, 0, 0xFE, 0xFF]);
        assert_eq!(to_i16(f32::NAN), 0);
    }
}
