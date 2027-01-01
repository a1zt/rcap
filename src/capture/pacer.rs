use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::clock::{HNS_PER_SEC, SessionClock};

pub struct FramePacer {
    clock: SessionClock,
    timer: HANDLE,
    frame_duration_hns: i64,
    next_deadline_hns: Option<i64>,
}

unsafe impl Send for FramePacer {}

impl FramePacer {
    pub fn new(clock: SessionClock, fps: u32) -> Result<Self, String> {
        let fps = fps.clamp(1, 240);
        let frame_duration_hns = (HNS_PER_SEC / fps as i64).max(10_000);

        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
        }
        .map_err(|e| format!("CreateWaitableTimerExW failed: {e}"))?;

        Ok(Self {
            clock,
            timer,
            frame_duration_hns,
            next_deadline_hns: None,
        })
    }

    pub fn frame_duration_hns(&self) -> i64 {
        self.frame_duration_hns
    }

    pub fn wait_next_pts_hns(&mut self) -> i64 {
        let now = self.clock.now_hns();
        let target = match self.next_deadline_hns {
            None => {
                self.next_deadline_hns = Some(now + self.frame_duration_hns);
                return now;
            }
            Some(deadline) => deadline,
        };

        let wait_hns = target - now;
        if wait_hns > 2_000 {
            // Negative due_time tells Windows SetWaitableTimer to use a relative 100-ns interval
            let due_time = -wait_hns;
            unsafe {
                if SetWaitableTimer(self.timer, &due_time, 0, None, None, false).is_ok() {
                    let max_ms = ((wait_hns / 10_000) as u32).saturating_add(15);
                    let _ = WaitForSingleObject(self.timer, max_ms);
                }
            }
        }

        let emitted_pts = target;
        let after = self.clock.now_hns();
        // If thread fell behind by more than 4 frames (e.g., OS sleep or heavy stall),
        // resync deadline instead of bursting catch-up frames.
        if after - target > self.frame_duration_hns * 4 {
            self.next_deadline_hns = Some(after + self.frame_duration_hns);
        } else {
            self.next_deadline_hns = Some(target + self.frame_duration_hns);
        }
        emitted_pts
    }
}

impl Drop for FramePacer {
    fn drop(&mut self) {
        if !self.timer.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.timer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_pacer_ticks_monotonically_at_configured_fps() {
        let clock = SessionClock::new();
        let mut pacer = FramePacer::new(clock, 60).expect("FramePacer::new");
        assert_eq!(pacer.frame_duration_hns(), HNS_PER_SEC / 60);

        let t0 = pacer.wait_next_pts_hns();
        let t1 = pacer.wait_next_pts_hns();
        let t2 = pacer.wait_next_pts_hns();
        assert!(
            t1 > t0 && t2 > t1,
            "expected strictly increasing PTS: {t0}, {t1}, {t2}"
        );
    }
}
