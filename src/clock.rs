use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const HNS_PER_SEC: i64 = 10_000_000;

#[derive(Debug, Clone, Copy)]
pub struct SessionClock {
    origin_ticks: i64,
    freq: i64,
}

impl SessionClock {
    pub fn new() -> Self {
        let mut freq = 0i64;
        let mut origin_ticks = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
            let _ = QueryPerformanceCounter(&mut origin_ticks);
        }
        Self {
            origin_ticks,
            freq: freq.max(1),
        }
    }

    pub fn now_hns(&self) -> i64 {
        let mut now = 0i64;
        unsafe {
            let _ = QueryPerformanceCounter(&mut now);
        }
        Self::ticks_to_hns(now.saturating_sub(self.origin_ticks), self.freq)
    }

    pub fn ticks_to_hns(delta_ticks: i64, freq: i64) -> i64 {
        if delta_ticks <= 0 || freq <= 0 {
            return 0;
        }
        let scaled = (delta_ticks as i128 * HNS_PER_SEC as i128) / (freq as i128);
        scaled.clamp(0, i64::MAX as i128) as i64
    }
}

impl Default for SessionClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_sub_millisecond_and_multi_hour_qpc_ticks_without_overflow() {
        let freq = 10_000_000i64;
        assert_eq!(SessionClock::ticks_to_hns(0, freq), 0);
        assert_eq!(SessionClock::ticks_to_hns(5_000, freq), 5_000);

        let ticks_24h = 24 * 3600 * freq;
        let expected_hns_24h = 24i64 * 3600 * HNS_PER_SEC;
        assert_eq!(SessionClock::ticks_to_hns(ticks_24h, freq), expected_hns_24h);
    }

    #[test]
    fn clamps_negative_delta_to_zero() {
        assert_eq!(SessionClock::ticks_to_hns(-42, 10_000_000), 0);
    }

    #[test]
    fn live_session_clock_is_monotonic_non_negative() {
        let clk = SessionClock::new();
        let t0 = clk.now_hns();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let t1 = clk.now_hns();
        assert!(t0 >= 0);
        assert!(t1 > t0, "expected t1 ({t1}) > t0 ({t0})");
    }
}
