use std::collections::VecDeque;
use std::sync::Arc;

use crate::clock::HNS_PER_SEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamId {
    Video,
    AudioPrimary,
    AudioSecondary,
}

#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub stream: StreamId,
    pub pts_hns: i64,
    pub duration_hns: i64,
    pub is_keyframe: bool,
    pub data: Arc<[u8]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BufferStats {
    pub buffered_seconds: f64,
    pub buffered_bytes: usize,
    pub max_bytes: usize,
    pub gop_count: usize,
    pub video_packets: usize,
    pub audio_packets: usize,
}

#[derive(Debug, Clone)]
pub struct BufferSnapshot {
    pub video_packets: Vec<EncodedPacket>,
    pub audio_primary_packets: Vec<EncodedPacket>,
    pub audio_secondary_packets: Vec<EncodedPacket>,
    pub base_pts_hns: i64,
    pub duration_hns: i64,
}

struct VideoGop {
    keyframe_pts_hns: i64,
    latest_pts_hns: i64,
    latest_end_hns: i64,
    bytes: usize,
    truncated: bool,
    packets: Vec<EncodedPacket>,
}

pub struct ReplayBuffer {
    target_duration_hns: i64,
    max_bytes: usize,
    gops: VecDeque<VideoGop>,
    video_bytes: usize,
    video_packet_count: usize,
    audio_primary: VecDeque<EncodedPacket>,
    audio_primary_bytes: usize,
    audio_secondary: VecDeque<EncodedPacket>,
    audio_secondary_bytes: usize,
}

impl ReplayBuffer {
    pub fn new(target_duration_hns: i64, max_bytes: usize) -> Self {
        Self {
            target_duration_hns: target_duration_hns.max(HNS_PER_SEC),
            max_bytes: max_bytes.max(1024),
            gops: VecDeque::new(),
            video_bytes: 0,
            video_packet_count: 0,
            audio_primary: VecDeque::new(),
            audio_primary_bytes: 0,
            audio_secondary: VecDeque::new(),
            audio_secondary_bytes: 0,
        }
    }

    #[inline]
    fn total_bytes(&self) -> usize {
        self.video_bytes + self.audio_primary_bytes + self.audio_secondary_bytes
    }

    pub fn update_limits(&mut self, target_duration_hns: i64, max_bytes: usize) {
        self.target_duration_hns = target_duration_hns.max(HNS_PER_SEC);
        self.max_bytes = max_bytes.max(1024);
        self.evict();
    }

    pub fn push(&mut self, pkt: EncodedPacket) {
        let pkt_bytes = pkt.data.len();
        if pkt_bytes > self.max_bytes {
            return;
        }

        match pkt.stream {
            StreamId::Video => {
                if pkt.is_keyframe {
                    let end_hns = pkt.pts_hns.saturating_add(pkt.duration_hns.max(0));
                    let gop = VideoGop {
                        keyframe_pts_hns: pkt.pts_hns,
                        latest_pts_hns: pkt.pts_hns,
                        latest_end_hns: end_hns,
                        bytes: pkt_bytes,
                        truncated: false,
                        packets: vec![pkt],
                    };
                    self.video_bytes += pkt_bytes;
                    self.video_packet_count += 1;
                    self.gops.push_back(gop);
                    if let Some(front) = self.gops.front() {
                        let min_pts = front.keyframe_pts_hns;
                        self.prune_audio_before(min_pts);
                    }
                    self.evict();
                } else {
                    if self.gops.is_empty() {
                        return;
                    }
                    if self.gops.back().is_some_and(|g| g.truncated) {
                        return;
                    }
                    // If only 1 GOP exists and adding this P-frame would breach max_bytes,
                    // freeze this runaway GOP at its decode-valid contiguous prefix until next IDR.
                    if self.gops.len() == 1 && self.total_bytes() + pkt_bytes > self.max_bytes {
                        if let Some(back) = self.gops.back_mut() {
                            back.truncated = true;
                        }
                        return;
                    }
                    if let Some(back) = self.gops.back_mut() {
                        let end_hns = pkt.pts_hns.saturating_add(pkt.duration_hns.max(0));
                        back.latest_pts_hns = back.latest_pts_hns.max(pkt.pts_hns);
                        back.latest_end_hns = back.latest_end_hns.max(end_hns);
                        back.bytes += pkt_bytes;
                        back.packets.push(pkt);
                        self.video_bytes += pkt_bytes;
                        self.video_packet_count += 1;
                    }
                    self.evict();
                }
            }
            StreamId::AudioPrimary => {
                if let Some(front) = self.gops.front()
                    && pkt.pts_hns < front.keyframe_pts_hns
                {
                    return;
                }
                self.audio_primary_bytes += pkt_bytes;
                self.audio_primary.push_back(pkt);
                self.evict();
            }
            StreamId::AudioSecondary => {
                if let Some(front) = self.gops.front()
                    && pkt.pts_hns < front.keyframe_pts_hns
                {
                    return;
                }
                self.audio_secondary_bytes += pkt_bytes;
                self.audio_secondary.push_back(pkt);
                self.evict();
            }
        }
    }

    fn pop_oldest_gop(&mut self) {
        if let Some(removed) = self.gops.pop_front() {
            self.video_bytes = self.video_bytes.saturating_sub(removed.bytes);
            self.video_packet_count = self.video_packet_count.saturating_sub(removed.packets.len());
        }
        if let Some(front) = self.gops.front() {
            let min_pts = front.keyframe_pts_hns;
            self.prune_audio_before(min_pts);
        }
    }

    fn prune_audio_before(&mut self, min_pts_hns: i64) {
        while let Some(front) = self.audio_primary.front() {
            if front.pts_hns < min_pts_hns {
                let p = self.audio_primary.pop_front().unwrap();
                self.audio_primary_bytes = self.audio_primary_bytes.saturating_sub(p.data.len());
            } else {
                break;
            }
        }
        while let Some(front) = self.audio_secondary.front() {
            if front.pts_hns < min_pts_hns {
                let p = self.audio_secondary.pop_front().unwrap();
                self.audio_secondary_bytes = self.audio_secondary_bytes.saturating_sub(p.data.len());
            } else {
                break;
            }
        }
    }

    fn evict(&mut self) {
        // 1. Duration rule: strictly evict whole GOPs on keyframe boundaries
        while self.gops.len() >= 2 {
            let latest_pts = self.gops.back().unwrap().latest_pts_hns;
            let second_oldest_kf = self.gops[1].keyframe_pts_hns;
            if latest_pts.saturating_sub(second_oldest_kf) >= self.target_duration_hns {
                self.pop_oldest_gop();
            } else {
                break;
            }
        }

        // 2. Hard byte-cap rule across GOPs
        while self.total_bytes() > self.max_bytes && self.gops.len() > 1 {
            self.pop_oldest_gop();
        }

        // 3. Single oversized GOP tail trim (e.g. after live max_bytes shrink or burst)
        if self.total_bytes() > self.max_bytes && self.gops.len() == 1 {
            if let Some(gop) = self.gops.front_mut() {
                while self.video_bytes + self.audio_primary_bytes + self.audio_secondary_bytes
                    > self.max_bytes
                    && gop.packets.len() > 1
                {
                    if let Some(tail) = gop.packets.pop() {
                        gop.bytes = gop.bytes.saturating_sub(tail.data.len());
                        self.video_bytes = self.video_bytes.saturating_sub(tail.data.len());
                        self.video_packet_count = self.video_packet_count.saturating_sub(1);
                        gop.truncated = true;
                    }
                }
                if let Some(last) = gop.packets.last() {
                    gop.latest_pts_hns = last.pts_hns;
                    gop.latest_end_hns = last.pts_hns.saturating_add(last.duration_hns.max(0));
                }
            }
        }

        // 4. Audio-only or extreme ceiling safeguard
        while self.total_bytes() > self.max_bytes {
            if let Some(p) = self.audio_primary.pop_front() {
                self.audio_primary_bytes = self.audio_primary_bytes.saturating_sub(p.data.len());
            } else if let Some(p) = self.audio_secondary.pop_front() {
                self.audio_secondary_bytes = self.audio_secondary_bytes.saturating_sub(p.data.len());
            } else {
                self.clear();
                break;
            }
        }
    }

    pub fn clear(&mut self) {
        self.gops.clear();
        self.video_bytes = 0;
        self.video_packet_count = 0;
        self.audio_primary.clear();
        self.audio_primary_bytes = 0;
        self.audio_secondary.clear();
        self.audio_secondary_bytes = 0;
    }

    pub fn stats(&self) -> BufferStats {
        let duration_hns = match (self.gops.front(), self.gops.back()) {
            (Some(first), Some(last)) => (last.latest_end_hns - first.keyframe_pts_hns).max(0),
            _ => 0,
        };
        BufferStats {
            buffered_seconds: duration_hns as f64 / HNS_PER_SEC as f64,
            buffered_bytes: self.total_bytes(),
            max_bytes: self.max_bytes,
            gop_count: self.gops.len(),
            video_packets: self.video_packet_count,
            audio_packets: self.audio_primary.len() + self.audio_secondary.len(),
        }
    }

    pub fn snapshot(&self) -> Option<BufferSnapshot> {
        let first_gop = self.gops.front()?;
        let last_gop = self.gops.back()?;
        let base_pts_hns = first_gop.keyframe_pts_hns;
        let duration_hns = (last_gop.latest_end_hns - base_pts_hns).max(0);

        let mut video_packets = Vec::with_capacity(self.video_packet_count);
        for gop in &self.gops {
            video_packets.extend(gop.packets.iter().cloned());
        }

        let audio_primary_packets = self
            .audio_primary
            .iter()
            .filter(|p| p.pts_hns >= base_pts_hns)
            .cloned()
            .collect();

        let audio_secondary_packets = self
            .audio_secondary
            .iter()
            .filter(|p| p.pts_hns >= base_pts_hns)
            .cloned()
            .collect();

        Some(BufferSnapshot {
            video_packets,
            audio_primary_packets,
            audio_secondary_packets,
            base_pts_hns,
            duration_hns,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pkt(stream: StreamId, pts_ms: i64, dur_ms: i64, keyframe: bool, size: usize) -> EncodedPacket {
        EncodedPacket {
            stream,
            pts_hns: pts_ms * 10_000,
            duration_hns: dur_ms * 10_000,
            is_keyframe: keyframe,
            data: Arc::from(vec![0xABu8; size]),
        }
    }

    #[test]
    fn drops_orphan_non_keyframes_before_first_keyframe() {
        let mut rb = ReplayBuffer::new(5 * HNS_PER_SEC, 10 * 1024 * 1024);
        rb.push(make_pkt(StreamId::Video, 0, 16, false, 1000));
        rb.push(make_pkt(StreamId::Video, 16, 16, false, 1000));
        assert!(rb.snapshot().is_none());
        assert_eq!(rb.stats().video_packets, 0);

        rb.push(make_pkt(StreamId::Video, 33, 16, true, 4000));
        rb.push(make_pkt(StreamId::Video, 50, 16, false, 1000));
        let snap = rb.snapshot().expect("snapshot after keyframe");
        assert_eq!(snap.video_packets.len(), 2);
        assert!(snap.video_packets[0].is_keyframe);
        assert_eq!(snap.base_pts_hns, 33 * 10_000);
    }

    #[test]
    fn evicts_strictly_on_gop_boundaries_and_prunes_both_audio_tracks() {
        let mut rb = ReplayBuffer::new(2 * HNS_PER_SEC, 10 * 1024 * 1024);

        for sec in 0..4i64 {
            let base_ms = sec * 1000;
            rb.push(make_pkt(StreamId::Video, base_ms, 500, true, 2000));
            rb.push(make_pkt(StreamId::AudioPrimary, base_ms, 20, true, 200));
            rb.push(make_pkt(StreamId::AudioSecondary, base_ms, 20, true, 200));
            rb.push(make_pkt(StreamId::Video, base_ms + 500, 500, false, 1000));
            rb.push(make_pkt(StreamId::AudioPrimary, base_ms + 500, 20, true, 200));
            rb.push(make_pkt(StreamId::AudioSecondary, base_ms + 500, 20, true, 200));
        }

        let stats = rb.stats();
        assert_eq!(stats.gop_count, 3);
        let snap = rb.snapshot().expect("snapshot");
        assert_eq!(snap.base_pts_hns, 1000 * 10_000);
        assert!(snap.video_packets[0].is_keyframe);
        assert!(snap.audio_primary_packets.iter().all(|p| p.pts_hns >= snap.base_pts_hns));
        assert!(snap.audio_secondary_packets.iter().all(|p| p.pts_hns >= snap.base_pts_hns));
        assert_eq!(snap.audio_primary_packets.len(), 6);
        assert_eq!(snap.audio_secondary_packets.len(), 6);
    }

    #[test]
    fn enforces_hard_byte_cap_across_gops_and_single_runaway_gop() {
        let mut rb = ReplayBuffer::new(60 * HNS_PER_SEC, 10_000);

        rb.push(make_pkt(StreamId::Video, 0, 33, true, 4_000));
        rb.push(make_pkt(StreamId::Video, 33, 33, false, 2_000));
        rb.push(make_pkt(StreamId::Video, 1000, 33, true, 4_000));
        rb.push(make_pkt(StreamId::Video, 1033, 33, false, 2_000));

        assert_eq!(rb.stats().gop_count, 1);
        assert!(rb.stats().buffered_bytes <= 10_000);

        for i in 2..22i64 {
            rb.push(make_pkt(StreamId::Video, 1000 + i * 33, 33, false, 2_000));
        }
        assert!(
            rb.stats().buffered_bytes <= 10_000,
            "runaway GOP violated byte cap: {}",
            rb.stats().buffered_bytes
        );

        let snap = rb.snapshot().expect("snapshot");
        assert!(snap.video_packets[0].is_keyframe);
        assert_eq!(snap.video_packets.len(), 4);

        rb.push(make_pkt(StreamId::Video, 3000, 33, true, 4_000));
        rb.push(make_pkt(StreamId::Video, 3033, 33, false, 2_000));
        assert!(rb.stats().buffered_bytes <= 10_000);
        let snap2 = rb.snapshot().unwrap();
        assert_eq!(snap2.base_pts_hns, 3000 * 10_000);
    }

    #[test]
    fn live_update_limits_shrinks_horizon_and_snapshot_uses_zero_copy_arcs() {
        let mut rb = ReplayBuffer::new(10 * HNS_PER_SEC, 10 * 1024 * 1024);
        for sec in 0..6i64 {
            rb.push(make_pkt(StreamId::Video, sec * 1000, 500, true, 1500));
            rb.push(make_pkt(StreamId::Video, sec * 1000 + 500, 500, false, 1000));
        }
        assert_eq!(rb.stats().gop_count, 6);

        rb.update_limits(2 * HNS_PER_SEC, 10 * 1024 * 1024);
        assert_eq!(rb.stats().gop_count, 3);

        let snap = rb.snapshot().unwrap();
        let ptr_before = snap.video_packets[0].data.as_ptr();
        rb.clear();
        assert!(rb.snapshot().is_none());
        assert_eq!(snap.video_packets[0].data.as_ptr(), ptr_before);
    }
}
