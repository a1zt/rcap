use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use crate::autostart::set_autostart_enabled;
use crate::buffer::{BufferSnapshot, ReplayBuffer};
use crate::capture::audio::{
    LiveAudioControls, atomic_f32_new, atomic_f32_store, spawn_audio_pipeline,
};
use crate::capture::d3d::GpuVideoProcessor;
use crate::capture::pacer::FramePacer;
use crate::capture::{CaptureError, find_target_window, open_video_capturer};
use crate::clock::{HNS_PER_SEC, SessionClock};
use crate::config::{Config, DateTimeParts, ReloadImpact, SourceKind};
use crate::encode::SendMediaType;
use crate::encode::video::VideoEncoder;
use crate::ipc::{DaemonState, DaemonStatus};
use crate::log::set_log_level;
use crate::mux::{MuxStreams, mux_snapshot_to_mp4};
use crate::{log_error, log_info, log_warn};

#[derive(Debug, Clone)]
pub enum PipelineEvent {
    ClipSaved { path: PathBuf, bytes: u64 },
    Error { message: String },
    StateChanged,
}

pub fn next_backoff_ms(attempt: u32) -> u64 {
    match attempt {
        0 => 250,
        1 => 500,
        2 => 1000,
        3 => 2000,
        _ => 5000,
    }
}

struct SharedState {
    config: Config,
    buffer: ReplayBuffer,
    video_type: Option<SendMediaType>,
    audio_primary_type: Option<SendMediaType>,
    audio_secondary_type: Option<SendMediaType>,
    source_label: String,
    status: DaemonStatus,
    last_save_trigger: Option<Instant>,
}

struct SaveJob {
    dest_path: PathBuf,
    snapshot: BufferSnapshot,
    streams: MuxStreams,
    reply_tx: Option<SyncSender<Result<PathBuf, String>>>,
}

pub struct PipelineHandle {
    shared: Arc<Mutex<SharedState>>,
    stop_all: Arc<AtomicBool>,
    restart_session: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    system_volume: Arc<AtomicU32>,
    mic_volume: Arc<AtomicU32>,
    save_tx: SyncSender<SaveJob>,
    supervisor_thread: Option<JoinHandle<()>>,
    saver_thread: Option<JoinHandle<()>>,
}

impl PipelineHandle {
    pub fn start<F>(initial_config: Config, on_event: F) -> Self
    where
        F: Fn(PipelineEvent) + Send + Sync + 'static,
    {
        let target_hns = (initial_config.buffer.duration_seconds as i64) * HNS_PER_SEC;
        let max_bytes = initial_config.effective_max_buffer_bytes();

        let status = DaemonStatus {
            state: DaemonState::Reinitializing,
            state_detail: "Starting capture pipeline...".to_string(),
            target_seconds: initial_config.buffer.duration_seconds,
            max_bytes,
            fps: initial_config.video.fps,
            mic_enabled: initial_config.audio.mic_enabled,
            mic_muted: false,
            ..DaemonStatus::default()
        };

        let system_volume = atomic_f32_new(initial_config.audio.system_volume);
        let mic_volume = atomic_f32_new(initial_config.audio.mic_volume);
        let paused = Arc::new(AtomicBool::new(false));
        let mic_muted = Arc::new(AtomicBool::new(false));
        let stop_all = Arc::new(AtomicBool::new(false));
        let restart_session = Arc::new(AtomicBool::new(false));

        let shared = Arc::new(Mutex::new(SharedState {
            config: initial_config,
            buffer: ReplayBuffer::new(target_hns, max_bytes),
            video_type: None,
            audio_primary_type: None,
            audio_secondary_type: None,
            source_label: "Desktop".to_string(),
            status,
            last_save_trigger: None,
        }));

        let on_event = Arc::new(on_event);
        let (save_tx, save_rx) = mpsc::sync_channel::<SaveJob>(2);

        // Background MP4 muxing worker thread so clip saves never block capture
        let shared_saver = Arc::clone(&shared);
        let event_saver = Arc::clone(&on_event);
        let saver_thread = std::thread::Builder::new()
            .name("rcap-saver".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                while let Ok(job) = save_rx.recv() {
                    match mux_snapshot_to_mp4(&job.dest_path, &job.snapshot, &job.streams) {
                        Ok(bytes) => {
                            let now = DateTimeParts::now_local();
                            let stamp = format!(
                                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                                now.year, now.month, now.day, now.hour, now.minute, now.second
                            );
                            let path_str = job.dest_path.to_string_lossy().to_string();
                            if let Ok(mut guard) = shared_saver.lock() {
                                guard.status.last_saved_path = path_str;
                                guard.status.last_saved_time = stamp;
                            }
                            log_info!(
                                "saved replay {} ({:.2} MiB)",
                                job.dest_path.display(),
                                bytes as f64 / (1024.0 * 1024.0)
                            );
                            if let Some(tx) = job.reply_tx {
                                let _ = tx.send(Ok(job.dest_path.clone()));
                            }
                            event_saver(PipelineEvent::ClipSaved {
                                path: job.dest_path,
                                bytes,
                            });
                        }
                        Err(err) => {
                            log_error!("failed saving replay: {err}");
                            if let Ok(mut guard) = shared_saver.lock() {
                                guard.status.last_error = err.clone();
                            }
                            if let Some(tx) = job.reply_tx {
                                let _ = tx.send(Err(err.clone()));
                            }
                            event_saver(PipelineEvent::Error { message: err });
                        }
                    }
                }
            })
            .expect("failed spawning rcap-saver");

        // Supervisor + Video Capture/Encode worker thread
        let shared_sup = Arc::clone(&shared);
        let stop_sup = Arc::clone(&stop_all);
        let restart_sup = Arc::clone(&restart_session);
        let paused_sup = Arc::clone(&paused);
        let mic_muted_sup = Arc::clone(&mic_muted);
        let sys_vol_sup = Arc::clone(&system_volume);
        let mic_vol_sup = Arc::clone(&mic_volume);
        let event_sup = Arc::clone(&on_event);

        let supervisor_thread = std::thread::Builder::new()
            .name("rcap-pipeline".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                run_supervisor_loop(
                    shared_sup,
                    stop_sup,
                    restart_sup,
                    paused_sup,
                    mic_muted_sup,
                    sys_vol_sup,
                    mic_vol_sup,
                    event_sup,
                );
            })
            .expect("failed spawning rcap-pipeline");

        Self {
            shared,
            stop_all,
            restart_session,
            paused,
            mic_muted,
            system_volume,
            mic_volume,
            save_tx,
            supervisor_thread: Some(supervisor_thread),
            saver_thread: Some(saver_thread),
        }
    }

    pub fn config(&self) -> Config {
        self.shared
            .lock()
            .map(|g| g.config.clone())
            .unwrap_or_default()
    }

    pub fn status(&self) -> DaemonStatus {
        let Ok(guard) = self.shared.lock() else {
            return DaemonStatus::default();
        };
        let stats = guard.buffer.stats();
        let mut st = guard.status.clone();
        st.buffered_seconds = stats.buffered_seconds;
        st.buffered_bytes = stats.buffered_bytes;
        st.max_bytes = stats.max_bytes;
        st.gop_count = stats.gop_count;
        st.target_seconds = guard.config.buffer.duration_seconds;
        st.mic_enabled = guard.config.audio.mic_enabled;
        st.mic_muted = self.mic_muted.load(Ordering::Relaxed);
        if self.paused.load(Ordering::Relaxed) {
            st.state = DaemonState::Paused;
            st.state_detail = "Paused".to_string();
        }
        st
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        if let Ok(mut guard) = self.shared.lock() {
            if paused {
                guard.status.state = DaemonState::Paused;
                guard.status.state_detail = "Paused".to_string();
            } else if guard.status.state == DaemonState::Paused {
                guard.status.state = DaemonState::Buffering;
                guard.status.state_detail = "Buffering".to_string();
            }
        }
    }

    pub fn toggle_paused(&self) -> bool {
        let next = !self.is_paused();
        self.set_paused(next);
        next
    }

    pub fn is_mic_muted(&self) -> bool {
        self.mic_muted.load(Ordering::Relaxed)
    }

    pub fn set_mic_muted(&self, muted: bool) {
        self.mic_muted.store(muted, Ordering::SeqCst);
    }

    pub fn toggle_mic_muted(&self) -> bool {
        let next = !self.is_mic_muted();
        self.set_mic_muted(next);
        next
    }

    /// Triggers an asynchronous clip save (used by hotkey & tray menu).
    pub fn trigger_save_async(&self) -> Result<(), String> {
        let job = self.prepare_save_job(None, true)?;
        self.save_tx
            .try_send(job)
            .map_err(|_| "another clip save is already in progress".to_string())
    }

    /// Triggers a clip save and waits for completion (used by IPC `SaveClip` / CLI `--save`).
    pub fn save_clip_blocking(&self) -> Result<PathBuf, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let job = self.prepare_save_job(Some(reply_tx), false)?;
        self.save_tx
            .try_send(job)
            .map_err(|_| "another clip save is already in progress".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|e| format!("timed out waiting for clip muxer: {e}"))?
    }

    fn prepare_save_job(
        &self,
        reply_tx: Option<SyncSender<Result<PathBuf, String>>>,
        debounce: bool,
    ) -> Result<SaveJob, String> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| "pipeline mutex poisoned".to_string())?;

        if debounce
            && let Some(prev) = guard.last_save_trigger
            && prev.elapsed() < Duration::from_millis(400)
        {
            return Err("save debounced".to_string());
        }

        let snapshot = guard
            .buffer
            .snapshot()
            .ok_or_else(|| "replay buffer has no video keyframes yet — wait ~1 second".to_string())?;
        let video_type = guard
            .video_type
            .clone()
            .ok_or_else(|| "video encoder stream header not ready yet".to_string())?;

        let streams = MuxStreams {
            video_type,
            audio_primary_type: guard.audio_primary_type.clone(),
            audio_secondary_type: guard.audio_secondary_type.clone(),
        };

        let out_dir = guard.config.resolved_output_dir();
        let dest_path = guard.config.resolve_unique_clip_path(
            &out_dir,
            DateTimeParts::now_local(),
            &guard.source_label,
        );
        guard.last_save_trigger = Some(Instant::now());

        Ok(SaveJob {
            dest_path,
            snapshot,
            streams,
            reply_tx,
        })
    }

    pub fn apply_new_config(&self, next: Config) -> ReloadImpact {
        let impact = {
            let Ok(mut guard) = self.shared.lock() else {
                return ReloadImpact::NoChange;
            };
            let impact = guard.config.classify_reload(&next);
            if impact == ReloadImpact::NoChange {
                return ReloadImpact::NoChange;
            }

            // Always apply live in-place parameters immediately
            atomic_f32_store(&self.system_volume, next.audio.system_volume);
            atomic_f32_store(&self.mic_volume, next.audio.mic_volume);
            let target_hns = (next.buffer.duration_seconds as i64) * HNS_PER_SEC;
            let max_bytes = next.effective_max_buffer_bytes();
            guard.buffer.update_limits(target_hns, max_bytes);
            guard.status.target_seconds = next.buffer.duration_seconds;
            guard.status.max_bytes = max_bytes;
            guard.status.mic_enabled = next.audio.mic_enabled;

            set_log_level(next.system.log_level);
            if let Err(e) = set_autostart_enabled(next.system.autostart) {
                log_warn!("failed syncing autostart registry: {e}");
            }

            if impact == ReloadImpact::PipelineRestart {
                guard.buffer.clear();
                guard.status.state = DaemonState::Reinitializing;
                guard.status.state_detail = "Applying new capture/encoder settings...".to_string();
            }

            guard.config = next;
            impact
        };

        if impact == ReloadImpact::PipelineRestart {
            self.restart_session.store(true, Ordering::SeqCst);
        }
        impact
    }

    pub fn shutdown(&mut self) {
        self.stop_all.store(true, Ordering::SeqCst);
        self.restart_session.store(true, Ordering::SeqCst);
        if let Some(h) = self.supervisor_thread.take() {
            let _ = h.join();
        }
        // Drop dummy channel sender by replacing with disconnected one if needed
        let (dummy_tx, _) = mpsc::sync_channel(1);
        self.save_tx = dummy_tx;
        if let Some(h) = self.saver_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for PipelineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_supervisor_loop(
    shared: Arc<Mutex<SharedState>>,
    stop_all: Arc<AtomicBool>,
    restart_session: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    system_volume: Arc<AtomicU32>,
    mic_volume: Arc<AtomicU32>,
    on_event: Arc<dyn Fn(PipelineEvent) + Send + Sync>,
) {
    let mut backoff_attempt = 0u32;

    while !stop_all.load(Ordering::Relaxed) {
        restart_session.store(false, Ordering::SeqCst);
        let cfg = match shared.lock() {
            Ok(g) => g.config.clone(),
            Err(_) => break,
        };

        // If capturing a specific window and it isn't open yet, wait gently while preserving any existing RAM buffer!
        if cfg.capture.source_kind == SourceKind::Window
            && find_target_window(&cfg.capture.window_exe, &cfg.capture.window_title).is_none()
        {
            if let Ok(mut g) = shared.lock() {
                g.status.state = DaemonState::TargetLost;
                g.status.state_detail = format!(
                    "Waiting for window ({} {})",
                    cfg.capture.window_exe, cfg.capture.window_title
                )
                .trim()
                .to_string();
            }
            on_event(PipelineEvent::StateChanged);
            sleep_interruptible(&stop_all, &restart_session, 1000);
            continue;
        }

        let outcome = run_single_session(
            &cfg,
            &shared,
            &stop_all,
            &restart_session,
            &paused,
            &mic_muted,
            &system_volume,
            &mic_volume,
            &on_event,
        );

        if stop_all.load(Ordering::Relaxed) {
            break;
        }
        if restart_session.load(Ordering::Relaxed) {
            backoff_attempt = 0;
            continue;
        }

        match outcome {
            Ok(()) => {
                backoff_attempt = 0;
            }
            Err(CaptureError::TargetClosed(msg)) => {
                log_info!("target window closed ({msg}); preserving replay buffer");
                if let Ok(mut g) = shared.lock() {
                    g.status.state = DaemonState::TargetLost;
                    g.status.state_detail =
                        "Target window closed — replay buffer preserved".to_string();
                }
                on_event(PipelineEvent::StateChanged);
                backoff_attempt = 0;
                if !cfg.capture.auto_reattach_window {
                    while !stop_all.load(Ordering::Relaxed)
                        && !restart_session.load(Ordering::Relaxed)
                    {
                        sleep_interruptible(&stop_all, &restart_session, 500);
                    }
                } else {
                    sleep_interruptible(&stop_all, &restart_session, 1000);
                }
            }
            Err(CaptureError::DeviceLost(msg)) => {
                let wait_ms = next_backoff_ms(backoff_attempt);
                backoff_attempt = backoff_attempt.saturating_add(1);
                log_warn!("graphics device/access lost ({msg}); retrying in {wait_ms} ms");
                if let Ok(mut g) = shared.lock() {
                    g.status.state = DaemonState::Reinitializing;
                    g.status.state_detail = format!("Display changed, reconnecting ({wait_ms}ms)...");
                    g.status.last_error = msg;
                }
                on_event(PipelineEvent::StateChanged);
                sleep_interruptible(&stop_all, &restart_session, wait_ms);
            }
            Err(CaptureError::Fatal(msg)) => {
                let wait_ms = next_backoff_ms(backoff_attempt);
                backoff_attempt = backoff_attempt.saturating_add(1);
                log_error!("pipeline error ({msg}); retrying in {wait_ms} ms");
                if let Ok(mut g) = shared.lock() {
                    g.status.state = DaemonState::Error;
                    g.status.state_detail = format!("Error: {msg}");
                    g.status.last_error = msg;
                }
                on_event(PipelineEvent::StateChanged);
                sleep_interruptible(&stop_all, &restart_session, wait_ms);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_single_session(
    cfg: &Config,
    shared: &Arc<Mutex<SharedState>>,
    stop_all: &Arc<AtomicBool>,
    restart_session: &Arc<AtomicBool>,
    paused: &Arc<AtomicBool>,
    mic_muted: &Arc<AtomicBool>,
    system_volume: &Arc<AtomicU32>,
    mic_volume: &Arc<AtomicU32>,
    on_event: &Arc<dyn Fn(PipelineEvent) + Send + Sync>,
) -> Result<(), CaptureError> {
    let clock = SessionClock::new();
    let (d3d, mut capturer, source_label) = open_video_capturer(&cfg.capture)?;
    let (src_w, src_h) = capturer.initial_size();
    let (out_w, out_h) = cfg.resolve_output_dimensions(src_w, src_h);

    let mut vp =
        GpuVideoProcessor::new(&d3d, out_w, out_h, 8).map_err(CaptureError::Fatal)?;
    let mut venc =
        VideoEncoder::new(&d3d, &cfg.video, out_w, out_h).map_err(CaptureError::Fatal)?;

    let audio_stop = Arc::new(AtomicBool::new(false));
    let shared_for_audio = Arc::clone(shared);
    let audio_controls = LiveAudioControls {
        system_volume: Arc::clone(system_volume),
        mic_volume: Arc::clone(mic_volume),
        mic_muted: Arc::clone(mic_muted),
        paused: Arc::clone(paused),
    };
    let mut audio_pipe = spawn_audio_pipeline(
        &cfg.audio,
        clock,
        audio_controls,
        Arc::clone(&audio_stop),
        move |pkt| {
            if let Ok(mut g) = shared_for_audio.lock() {
                g.buffer.push(pkt);
            }
        },
    )
    .map_err(CaptureError::Fatal)?;

    {
        if let Ok(mut g) = shared.lock() {
            // Fresh session timestamps start from 0 on the new SessionClock, so reset buffer cleanly
            g.buffer.clear();
            g.video_type = venc.output_media_type();
            g.audio_primary_type = audio_pipe.primary_media_type.take();
            g.audio_secondary_type = audio_pipe.secondary_media_type.take();
            g.source_label = source_label.clone();
            g.status.active_backend = capturer.backend_name().to_string();
            g.status.active_encoder = venc.info().name.clone();
            g.status.capture_target = source_label;
            g.status.width = out_w;
            g.status.height = out_h;
            g.status.fps = cfg.video.fps;
            g.status.state = if paused.load(Ordering::Relaxed) {
                DaemonState::Paused
            } else {
                DaemonState::Buffering
            };
            g.status.state_detail = if paused.load(Ordering::Relaxed) {
                "Paused".to_string()
            } else {
                "Buffering".to_string()
            };
            g.status.last_error.clear();
        }
    }
    on_event(PipelineEvent::StateChanged);
    log_info!(
        "session active: {} -> {} ({}x{} @ {}fps)",
        capturer.backend_name(),
        venc.info().name,
        out_w,
        out_h,
        cfg.video.fps
    );

    let mut pacer = FramePacer::new(clock, cfg.video.fps).map_err(CaptureError::Fatal)?;
    let frame_dur_hns = pacer.frame_duration_hns();
    let mut synced_seq_header = false;

    let mut result = Ok(());
    while !stop_all.load(Ordering::Relaxed) && !restart_session.load(Ordering::Relaxed) {
        let pts_hns = pacer.wait_next_pts_hns();

        if paused.load(Ordering::Relaxed) {
            continue;
        }

        let maybe_frame = match capturer.poll_latest_frame() {
            Ok(f) => f,
            Err(err) => {
                result = Err(err);
                break;
            }
        };

        let Some(frame) = maybe_frame else {
            continue;
        };

        let slot = match vp.convert_bgra_to_nv12(&d3d, &frame.texture, frame.width, frame.height) {
            Ok(s) => s,
            Err(e) => {
                result = Err(CaptureError::DeviceLost(e));
                break;
            }
        };

        let packets = match venc.encode_nv12_slot(&d3d, &slot, pts_hns, frame_dur_hns) {
            Ok(p) => p,
            Err(e) => {
                result = Err(CaptureError::DeviceLost(e));
                break;
            }
        };

        if !packets.is_empty()
            && let Ok(mut g) = shared.lock()
        {
            if !synced_seq_header
                && let Some(mt) = venc.output_media_type()
            {
                g.video_type = Some(mt);
                synced_seq_header = true;
            }
            for pkt in packets {
                g.buffer.push(pkt);
            }
        }
    }

    audio_stop.store(true, Ordering::SeqCst);
    if let Some(th) = audio_pipe.thread.take() {
        let _ = th.join();
    }

    result
}

fn sleep_interruptible(stop: &AtomicBool, restart: &AtomicBool, total_ms: u64) {
    let step = 50u64;
    let mut waited = 0u64;
    while waited < total_ms {
        if stop.load(Ordering::Relaxed) || restart.load(Ordering::Relaxed) {
            break;
        }
        let chunk = step.min(total_ms - waited);
        std::thread::sleep(Duration::from_millis(chunk));
        waited += chunk;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_recovery_backoff_matches_spec_schedule() {
        assert_eq!(next_backoff_ms(0), 250);
        assert_eq!(next_backoff_ms(1), 500);
        assert_eq!(next_backoff_ms(2), 1000);
        assert_eq!(next_backoff_ms(3), 2000);
        assert_eq!(next_backoff_ms(4), 5000);
        assert_eq!(next_backoff_ms(99), 5000);
    }
}
