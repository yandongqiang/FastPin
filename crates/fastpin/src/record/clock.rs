//! 录制时长：扣掉暂停（纯逻辑）。时间点由调用方传入，便于单测。

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default)]
pub struct Clock {
    accumulated: Duration,
    running_since: Option<Instant>,
}

impl Clock {
    pub fn start(&mut self, now: Instant) {
        if self.running_since.is_none() {
            self.running_since = Some(now);
        }
    }

    pub fn pause(&mut self, now: Instant) {
        if let Some(since) = self.running_since.take() {
            self.accumulated += now.saturating_duration_since(since);
        }
    }

    #[cfg(test)]
    pub fn running(&self) -> bool {
        self.running_since.is_some()
    }

    pub fn elapsed(&self, now: Instant) -> Duration {
        self.accumulated
            + self
                .running_since
                .map_or(Duration::ZERO, |s| now.saturating_duration_since(s))
    }
}

/// 控制条上的时长：`mm:ss`，满一小时 `h:mm:ss`。
pub fn format_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// 文件大小：`12.3 MB`。
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MB * 1024.0 {
        format!("{:.2} GB", b / (MB * 1024.0))
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", (b / 1024.0).max(1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_are_not_counted() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut c = Clock::default();
        assert_eq!(c.elapsed(at(5)), Duration::ZERO);
        c.start(at(0));
        assert_eq!(c.elapsed(at(10)), Duration::from_secs(10));
        c.pause(at(10));
        assert!(!c.running());
        assert_eq!(c.elapsed(at(100)), Duration::from_secs(10));
        c.start(at(100));
        c.start(at(105)); // 重复 start 不重置起点
        assert_eq!(c.elapsed(at(110)), Duration::from_secs(20));
        c.pause(at(110));
        c.pause(at(120)); // 重复 pause 无效
        assert_eq!(c.elapsed(at(200)), Duration::from_secs(20));
    }

    #[test]
    fn durations_and_sizes_format() {
        assert_eq!(format_duration(Duration::from_secs(0)), "00:00");
        assert_eq!(format_duration(Duration::from_millis(59_900)), "00:59");
        assert_eq!(format_duration(Duration::from_secs(61)), "01:01");
        assert_eq!(format_duration(Duration::from_secs(3600 + 62)), "1:01:02");
        assert_eq!(format_size(500), "1 KB");
        assert_eq!(format_size(3 * 1024 * 1024 + 300_000), "3.3 MB");
        assert_eq!(format_size(5 * 1024 * 1024 * 1024), "5.00 GB");
    }
}
