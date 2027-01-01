use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::GetLocalTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Monitor,
    Window,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBackend {
    Auto,
    Dxgi,
    Wgc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolutionPreset {
    Native,
    #[serde(rename = "2160p")]
    P2160,
    #[serde(rename = "1440p")]
    P1440,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "720p")]
    P720,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RateControl {
    Cbr,
    Vbr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioTrackMode {
    Merged,
    Separate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationKind {
    Sound,
    Toast,
    Both,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    Info,
    Debug,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureConfig {
    pub source_kind: SourceKind,
    pub monitor_id: String,
    pub window_exe: String,
    pub window_title: String,
    pub backend: CaptureBackend,
    pub cursor: bool,
    pub auto_reattach_window: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    pub codec: VideoCodec,
    pub fps: u32,
    pub resolution_preset: ResolutionPreset,
    pub custom_width: u32,
    pub custom_height: u32,
    pub downscale_only: bool,
    pub rate_control: RateControl,
    pub bitrate_mbps: u32,
    pub gop_seconds: u32,
    pub allow_software_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BufferConfig {
    pub duration_seconds: u32,
    pub max_ram_mb: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub system_enabled: bool,
    pub system_device_id: String,
    pub system_volume: f32,
    pub mic_enabled: bool,
    pub mic_device_id: String,
    pub mic_volume: f32,
    pub track_mode: AudioTrackMode,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub save: String,
    pub pause_toggle: String,
    pub mic_mute_toggle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    pub directory: String,
    pub filename_pattern: String,
    pub notification: NotificationKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemConfig {
    pub autostart: bool,
    pub log_level: LogLevel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub capture: CaptureConfig,
    pub video: VideoConfig,
    pub buffer: BufferConfig,
    pub audio: AudioConfig,
    pub hotkeys: HotkeysConfig,
    pub output: OutputConfig,
    pub system: SystemConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadImpact {
    NoChange,
    InPlace,
    PipelineRestart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTimeParts {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

impl DateTimeParts {
    pub fn now_local() -> Self {
        let st = unsafe { GetLocalTime() };
        Self {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
            second: st.wSecond,
        }
    }
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            source_kind: SourceKind::Monitor,
            monitor_id: String::new(),
            window_exe: String::new(),
            window_title: String::new(),
            backend: CaptureBackend::Auto,
            cursor: true,
            auto_reattach_window: true,
        }
    }
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H264,
            fps: 60,
            resolution_preset: ResolutionPreset::P1080,
            custom_width: 1920,
            custom_height: 1080,
            downscale_only: true,
            rate_control: RateControl::Cbr,
            bitrate_mbps: 15,
            gop_seconds: 1,
            allow_software_fallback: true,
        }
    }
}

impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            duration_seconds: 60,
            max_ram_mb: 0,
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            system_enabled: true,
            system_device_id: String::new(),
            system_volume: 1.0,
            mic_enabled: false,
            mic_device_id: String::new(),
            mic_volume: 1.0,
            track_mode: AudioTrackMode::Merged,
            bitrate_kbps: 160,
        }
    }
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            save: "Alt+F10".to_string(),
            pause_toggle: "Alt+F9".to_string(),
            mic_mute_toggle: String::new(),
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            directory: String::new(),
            filename_pattern: "rcap_%Y-%m-%d_%H-%M-%S".to_string(),
            notification: NotificationKind::Sound,
        }
    }
}

impl Default for SystemConfig {
    fn default() -> Self {
        Self {
            autostart: false,
            log_level: LogLevel::Error,
        }
    }
}

pub fn app_data_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.trim().is_empty()
    {
        return PathBuf::from(appdata).join("rcap");
    }
    std::env::temp_dir().join("rcap")
}

pub fn default_config_path() -> PathBuf {
    app_data_dir().join("config.toml")
}

impl Config {
    pub fn load_or_default() -> Result<Self, String> {
        let path = default_config_path();
        if !path.exists() {
            let cfg = Self::default();
            let _ = cfg.save_atomic(&path);
            return Ok(cfg);
        }
        Self::load_from_path(&path)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        let cfg: Self = toml::from_str(&raw)
            .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
        }
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| format!("failed serializing config: {e}"))?;
        let tmp_path = path.with_extension("toml.tmp");
        {
            let mut file = fs::File::create(&tmp_path)
                .map_err(|e| format!("failed creating {}: {e}", tmp_path.display()))?;
            file.write_all(encoded.as_bytes())
                .map_err(|e| format!("failed writing {}: {e}", tmp_path.display()))?;
            file.sync_all()
                .map_err(|e| format!("failed syncing {}: {e}", tmp_path.display()))?;
        }
        fs::rename(&tmp_path, path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("failed renaming {} -> {}: {e}", tmp_path.display(), path.display())
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=240).contains(&self.video.fps) {
            return Err(format!("video.fps must be 1..=240, got {}", self.video.fps));
        }
        if !(1..=200).contains(&self.video.bitrate_mbps) {
            return Err(format!(
                "video.bitrate_mbps must be 1..=200, got {}",
                self.video.bitrate_mbps
            ));
        }
        if !(1..=10).contains(&self.video.gop_seconds) {
            return Err(format!(
                "video.gop_seconds must be 1..=10, got {}",
                self.video.gop_seconds
            ));
        }
        if !(64..=7680).contains(&self.video.custom_width)
            || !(64..=4320).contains(&self.video.custom_height)
        {
            return Err("video.custom_width/custom_height out of range (64..=7680 x 64..=4320)".to_string());
        }
        if !(5..=1800).contains(&self.buffer.duration_seconds) {
            return Err(format!(
                "buffer.duration_seconds must be 5..=1800, got {}",
                self.buffer.duration_seconds
            ));
        }
        if self.buffer.max_ram_mb != 0 && !(32..=16384).contains(&self.buffer.max_ram_mb) {
            return Err(format!(
                "buffer.max_ram_mb must be 0 (auto) or 32..=16384, got {}",
                self.buffer.max_ram_mb
            ));
        }
        if !self.audio.system_volume.is_finite() || !(0.0..=2.0).contains(&self.audio.system_volume) {
            return Err(format!(
                "audio.system_volume must be 0.0..=2.0, got {}",
                self.audio.system_volume
            ));
        }
        if !self.audio.mic_volume.is_finite() || !(0.0..=2.0).contains(&self.audio.mic_volume) {
            return Err(format!(
                "audio.mic_volume must be 0.0..=2.0, got {}",
                self.audio.mic_volume
            ));
        }
        if !matches!(self.audio.bitrate_kbps, 96 | 128 | 160 | 192) {
            return Err(format!(
                "audio.bitrate_kbps must be one of 96, 128, 160, 192; got {}",
                self.audio.bitrate_kbps
            ));
        }
        if self.output.filename_pattern.trim().is_empty() {
            return Err("output.filename_pattern cannot be empty".to_string());
        }
        Ok(())
    }

    pub fn active_audio_tracks(&self) -> u32 {
        match (
            self.audio.system_enabled,
            self.audio.mic_enabled,
            self.audio.track_mode,
        ) {
            (false, false, _) => 0,
            (true, true, AudioTrackMode::Separate) => 2,
            _ => 1,
        }
    }

    fn total_nominal_bps(&self) -> u64 {
        let video_bps = (self.video.bitrate_mbps as u64) * 1_000_000;
        let audio_bps = (self.active_audio_tracks() as u64) * (self.audio.bitrate_kbps as u64) * 1_000;
        video_bps + audio_bps
    }

    pub fn estimated_buffer_bytes(&self) -> usize {
        ((self.total_nominal_bps() * self.buffer.duration_seconds as u64) / 8) as usize
    }

    pub fn effective_max_buffer_bytes(&self) -> usize {
        if self.buffer.max_ram_mb > 0 {
            return (self.buffer.max_ram_mb as usize) * 1024 * 1024;
        }
        let horizon_s = (self.buffer.duration_seconds as u64) + (self.video.gop_seconds as u64);
        let nominal_horizon_bytes = (self.total_nominal_bps() * horizon_s) / 8;
        let with_headroom = (nominal_horizon_bytes * 3) / 2;
        (with_headroom as usize).max(64 * 1024 * 1024)
    }

    pub fn resolve_output_dimensions(&self, src_width: u32, src_height: u32) -> (u32, u32) {
        let src_w = src_width.max(64);
        let src_h = src_height.max(64);
        let even_clamp = |v: u32| (v & !1).max(64);

        let (box_w, box_h) = match self.video.resolution_preset {
            ResolutionPreset::Native => return (even_clamp(src_w), even_clamp(src_h)),
            ResolutionPreset::P2160 => (3840u32, 2160u32),
            ResolutionPreset::P1440 => (2560u32, 1440u32),
            ResolutionPreset::P1080 => (1920u32, 1080u32),
            ResolutionPreset::P720 => (1280u32, 720u32),
            ResolutionPreset::Custom => {
                let tw = self.video.custom_width.max(64);
                let th = self.video.custom_height.max(64);
                if self.video.downscale_only && src_w <= tw && src_h <= th {
                    return (even_clamp(src_w), even_clamp(src_h));
                }
                return (even_clamp(tw), even_clamp(th));
            }
        };

        let scale_x = box_w as f64 / src_w as f64;
        let scale_y = box_h as f64 / src_h as f64;
        let mut scale = scale_x.min(scale_y);
        if self.video.downscale_only && scale > 1.0 {
            scale = 1.0;
        }
        let out_w = ((src_w as f64 * scale).round() as u32).max(64);
        let out_h = ((src_h as f64 * scale).round() as u32).max(64);
        (even_clamp(out_w), even_clamp(out_h))
    }

    pub fn resolved_output_dir(&self) -> PathBuf {
        let trimmed = self.output.directory.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return PathBuf::from(profile).join("Videos").join("rcap");
        }
        std::env::temp_dir().join("rcap_videos")
    }

    pub fn format_clip_stem(&self, now: DateTimeParts, source_label: &str) -> String {
        let clean_source = sanitize_token(source_label, "Desktop");
        let pattern = self.output.filename_pattern.replace("{source}", &clean_source);

        let mut expanded = String::with_capacity(pattern.len() + 24);
        let mut chars = pattern.chars();
        while let Some(ch) = chars.next() {
            if ch == '%' {
                match chars.next() {
                    Some('Y') => expanded.push_str(&format!("{:04}", now.year)),
                    Some('y') => expanded.push_str(&format!("{:02}", now.year % 100)),
                    Some('m') => expanded.push_str(&format!("{:02}", now.month)),
                    Some('d') => expanded.push_str(&format!("{:02}", now.day)),
                    Some('H') => expanded.push_str(&format!("{:02}", now.hour)),
                    Some('I') => {
                        let h12 = match now.hour % 12 {
                            0 => 12,
                            v => v,
                        };
                        expanded.push_str(&format!("{:02}", h12));
                    }
                    Some('M') => expanded.push_str(&format!("{:02}", now.minute)),
                    Some('S') => expanded.push_str(&format!("{:02}", now.second)),
                    Some('p') => expanded.push_str(if now.hour < 12 { "AM" } else { "PM" }),
                    Some('%') => expanded.push('%'),
                    Some(other) => {
                        expanded.push('%');
                        expanded.push(other);
                    }
                    None => expanded.push('%'),
                }
            } else {
                expanded.push(ch);
            }
        }

        let trimmed_ext = expanded
            .strip_suffix(".mp4")
            .or_else(|| expanded.strip_suffix(".MP4"))
            .unwrap_or(&expanded);
        sanitize_filename_stem(trimmed_ext)
    }

    pub fn resolve_unique_clip_path(&self, dir: &Path, now: DateTimeParts, source_label: &str) -> PathBuf {
        let stem = self.format_clip_stem(now, source_label);
        let candidate = dir.join(format!("{stem}.mp4"));
        let candidate_tmp = dir.join(format!("{stem}.mp4.tmp"));
        if !candidate.exists() && !candidate_tmp.exists() {
            return candidate;
        }
        for suffix in 1u32..=99_999 {
            let next = dir.join(format!("{stem}_{suffix}.mp4"));
            let next_tmp = dir.join(format!("{stem}_{suffix}.mp4.tmp"));
            if !next.exists() && !next_tmp.exists() {
                return next;
            }
        }
        dir.join(format!("{stem}_{}.mp4", std::process::id()))
    }

    pub fn classify_reload(&self, next: &Config) -> ReloadImpact {
        if self == next {
            return ReloadImpact::NoChange;
        }
        let structural_audio_changed = self.audio.system_enabled != next.audio.system_enabled
            || self.audio.system_device_id != next.audio.system_device_id
            || self.audio.mic_enabled != next.audio.mic_enabled
            || self.audio.mic_device_id != next.audio.mic_device_id
            || self.audio.track_mode != next.audio.track_mode
            || self.audio.bitrate_kbps != next.audio.bitrate_kbps;

        if self.capture != next.capture || self.video != next.video || structural_audio_changed {
            ReloadImpact::PipelineRestart
        } else {
            ReloadImpact::InPlace
        }
    }
}

fn is_illegal_win_char(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn sanitize_token(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_underscore = true;
    for ch in raw.chars() {
        if is_illegal_win_char(ch) || ch.is_whitespace() {
            if !last_underscore {
                out.push('_');
                last_underscore = true;
            }
        } else {
            out.push(ch);
            last_underscore = ch == '_';
        }
    }
    let trimmed = out.trim_matches(|c: char| c == '_' || c == '.');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_underscore = false;
    for ch in raw.chars() {
        if is_illegal_win_char(ch) {
            if !last_underscore && !out.is_empty() {
                out.push('_');
                last_underscore = true;
            }
        } else {
            out.push(ch);
            last_underscore = ch == '_';
        }
    }
    let trimmed = out.trim().trim_matches(|c: char| c == '.' || c == ' ');
    if trimmed.is_empty() {
        "rcap_clip".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_spec_and_roundtrips_toml() {
        let cfg = Config::default();
        cfg.validate().expect("default config must be valid");
        assert_eq!(cfg.video.codec, VideoCodec::H264);
        assert_eq!(cfg.video.fps, 60);
        assert_eq!(cfg.video.bitrate_mbps, 15);
        assert_eq!(cfg.buffer.duration_seconds, 60);
        assert_eq!(cfg.hotkeys.save, "Alt+F10");
        assert_eq!(cfg.audio.track_mode, AudioTrackMode::Merged);
        assert!(!cfg.audio.mic_enabled);

        let serialized = toml::to_string_pretty(&cfg).expect("serialize");
        let parsed: Config = toml::from_str(&serialized).expect("deserialize");
        assert_eq!(cfg, parsed);
    }

    #[test]
    fn partial_toml_fills_remaining_fields_from_defaults() {
        let partial = r#"
[video]
bitrate_mbps = 25

[buffer]
duration_seconds = 120
"#;
        let parsed: Config = toml::from_str(partial).expect("partial toml");
        assert_eq!(parsed.video.bitrate_mbps, 25);
        assert_eq!(parsed.buffer.duration_seconds, 120);
        assert_eq!(parsed.video.fps, 60);
        assert_eq!(parsed.hotkeys.save, "Alt+F10");
    }

    #[test]
    fn validation_rejects_out_of_range_values() {
        let mut bad_fps = Config::default();
        bad_fps.video.fps = 0;
        assert!(bad_fps.validate().is_err());

        let mut bad_dur = Config::default();
        bad_dur.buffer.duration_seconds = 2;
        assert!(bad_dur.validate().is_err());

        let mut bad_vol = Config::default();
        bad_vol.audio.system_volume = 2.5;
        assert!(bad_vol.validate().is_err());

        let mut bad_aac = Config::default();
        bad_aac.audio.bitrate_kbps = 111;
        assert!(bad_aac.validate().is_err());
    }

    #[test]
    fn ram_estimation_and_auto_cap_respect_min_64_mib_and_1_5x_headroom() {
        let mut cfg = Config::default();
        let nominal = cfg.estimated_buffer_bytes();
        assert!((112_000_000..=116_000_000).contains(&nominal), "nominal={nominal}");

        let auto_cap = cfg.effective_max_buffer_bytes();
        assert!(auto_cap > nominal);
        assert!(auto_cap >= 64 * 1024 * 1024);

        cfg.video.bitrate_mbps = 2;
        cfg.buffer.duration_seconds = 5;
        assert_eq!(cfg.effective_max_buffer_bytes(), 64 * 1024 * 1024);

        cfg.buffer.max_ram_mb = 256;
        assert_eq!(cfg.effective_max_buffer_bytes(), 256 * 1024 * 1024);
    }

    #[test]
    fn resolve_output_dimensions_enforces_even_sizes_and_downscale_only() {
        let mut cfg = Config::default();
        cfg.video.resolution_preset = ResolutionPreset::P1080;
        cfg.video.downscale_only = true;

        assert_eq!(cfg.resolve_output_dimensions(2560, 1440), (1920, 1080));
        assert_eq!(cfg.resolve_output_dimensions(1279, 719), (1278, 718));

        let (uw_w, uw_h) = cfg.resolve_output_dimensions(3440, 1440);
        assert_eq!(uw_w % 2, 0);
        assert_eq!(uw_h % 2, 0);
        assert!(uw_w <= 1920 && uw_h <= 1080);

        cfg.video.resolution_preset = ResolutionPreset::Native;
        assert_eq!(cfg.resolve_output_dimensions(1919, 1079), (1918, 1078));
    }

    #[test]
    fn filename_formatting_and_collision_safe_unique_paths_work() {
        let mut cfg = Config::default();
        cfg.output.filename_pattern = "rcap_{source}_%Y-%m-%d_%H-%M-%S".to_string();
        let dt = DateTimeParts {
            year: 2027,
            month: 1,
            day: 1,
            hour: 22,
            minute: 10,
            second: 5,
        };
        let stem = cfg.format_clip_stem(dt, "Counter-Strike 2: Match/1*?");
        assert_eq!(stem, "rcap_Counter-Strike_2_Match_1_2027-01-01_22-10-05");

        let tmp_dir = std::env::temp_dir().join(format!("rcap_cfg_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let p0 = cfg.resolve_unique_clip_path(&tmp_dir, dt, "CS2");
        assert!(p0.ends_with("rcap_CS2_2027-01-01_22-10-05.mp4"));
        std::fs::write(&p0, b"x").unwrap();

        let p1 = cfg.resolve_unique_clip_path(&tmp_dir, dt, "CS2");
        assert!(p1.ends_with("rcap_CS2_2027-01-01_22-10-05_1.mp4"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn atomic_save_and_load_roundtrip_and_reload_classification() {
        let tmp_dir = std::env::temp_dir().join(format!("rcap_atomic_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let cfg_path = tmp_dir.join("nested").join("config.toml");

        let base = Config::default();
        base.save_atomic(&cfg_path).expect("atomic save");
        let loaded = Config::load_from_path(&cfg_path).expect("load");
        assert_eq!(base, loaded);
        assert_eq!(base.classify_reload(&loaded), ReloadImpact::NoChange);

        let mut inplace = base.clone();
        inplace.buffer.duration_seconds = 120;
        inplace.audio.system_volume = 0.75;
        inplace.hotkeys.save = "Ctrl+F10".to_string();
        assert_eq!(base.classify_reload(&inplace), ReloadImpact::InPlace);

        let mut restart = base.clone();
        restart.video.codec = VideoCodec::Hevc;
        assert_eq!(base.classify_reload(&restart), ReloadImpact::PipelineRestart);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
