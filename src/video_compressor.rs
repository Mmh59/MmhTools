use crate::hardware::HardwareProfile;
use crate::resource_guard::AutoPauseGate;
use crate::resume::{
    checkpoint_dir_for, checkpoint_file_path, cleanup_part_files, compute_frame_boundary_seek,
    compute_job_id, concat_segments_and_mux_audio, load_and_validate_checkpoint, load_json_opt,
    now_unix_secs, probe_video_frame_pts, remove_checkpoint_dir, save_json_atomic,
    scan_resumable_checkpoints, session_file_path, AudioMuxOptions, CompletedSegment,
    RenderCheckpoint, CHECKPOINT_VERSION,
};
use crate::settings::{execute_post_action, AppSettings, CpuPriority, PostAction};
use crate::theme::{card_frame, status_tag, Palette};
use crate::ui_ext::AnimatedButton;
use crate::video_common::{
    detect_encoders, format_bytes, format_duration_short, format_frame_count,
    get_free_disk_space_bytes, probe_video_info, EncoderKind,
};
#[cfg(windows)]
use crate::video_common::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
use crate::video_player::VideoPlayer;
use egui::{Color32, Margin, RichText, Rounding, Stroke};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum OutputFormat {
    Mp4,
    Mkv,
    Webm,
    Gif,
    AudioOnlyMp3,
    AudioOnlyAac,
}

impl OutputFormat {
    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "Vidéo MP4 (Universel)",
            OutputFormat::Mkv => "Vidéo MKV",
            OutputFormat::Webm => "Vidéo WebM",
            OutputFormat::Gif => "Animation GIF optimisée",
            OutputFormat::AudioOnlyMp3 => "Extraction Audio MP3",
            OutputFormat::AudioOnlyAac => "Extraction Audio AAC",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "mp4",
            OutputFormat::Mkv => "mkv",
            OutputFormat::Webm => "webm",
            OutputFormat::Gif => "gif",
            OutputFormat::AudioOnlyMp3 => "mp3",
            OutputFormat::AudioOnlyAac => "aac",
        }
    }

    pub fn is_audio_only(&self) -> bool {
        matches!(self, OutputFormat::AudioOnlyMp3 | OutputFormat::AudioOnlyAac)
    }

    pub fn is_gif(&self) -> bool {
        matches!(self, OutputFormat::Gif)
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "MP4",
            OutputFormat::Mkv => "MKV",
            OutputFormat::Webm => "WebM",
            OutputFormat::Gif => "GIF",
            OutputFormat::AudioOnlyMp3 => "MP3",
            OutputFormat::AudioOnlyAac => "AAC",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum QuickPreset {
    Custom,
    DiscordFree,
    Whatsapp,
    UltraCompactArchive,
    WebFastStreaming,
    HighQualityLossless,
}

impl QuickPreset {
    pub fn label(&self) -> &'static str {
        match self {
            QuickPreset::Custom => "Personnalisé",
            QuickPreset::DiscordFree => "💬 Discord (10 Mo)",
            QuickPreset::Whatsapp => "📱 WhatsApp (16 Mo)",
            QuickPreset::UltraCompactArchive => "📦 Archive HEVC/AV1",
            QuickPreset::WebFastStreaming => "🌐 Streaming Web",
            QuickPreset::HighQualityLossless => "💎 Haute Qualité",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AspectRatioCrop {
    Original,
    Landscape16_9,
    Vertical9_16,
    Square1_1,
}

impl AspectRatioCrop {
    pub fn label(&self) -> &'static str {
        match self {
            AspectRatioCrop::Original => "Ratio original",
            AspectRatioCrop::Landscape16_9 => "16:9 Standard",
            AspectRatioCrop::Vertical9_16 => "9:16 Vertical (TikTok/Reels)",
            AspectRatioCrop::Square1_1 => "1:1 Carré (Instagram/Avatar)",
        }
    }

    pub fn filter(&self) -> Option<&'static str> {
        match self {
            AspectRatioCrop::Original => None,
            AspectRatioCrop::Landscape16_9 => {
                Some("crop='if(gte(a,16/9),ih*16/9,iw)':'if(gte(a,16/9),ih,iw*9/16)'")
            }
            AspectRatioCrop::Vertical9_16 => {
                Some("crop='if(gte(a,9/16),ih*9/16,iw)':'if(gte(a,9/16),ih,iw*16/9)'")
            }
            AspectRatioCrop::Square1_1 => Some("crop='min(iw,ih)':'min(iw,ih)'"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum CompressMode {
    TargetSize,
    QualityCrf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ResolutionLimit {
    Original,
    P1440,
    P1080,
    P720,
    P480,
    P360,
}

impl ResolutionLimit {
    pub fn label(&self) -> &'static str {
        match self {
            ResolutionLimit::Original => "Originale",
            ResolutionLimit::P1440 => "1440p (2K)",
            ResolutionLimit::P1080 => "1080p (FHD)",
            ResolutionLimit::P720 => "720p (HD)",
            ResolutionLimit::P480 => "480p",
            ResolutionLimit::P360 => "360p",
        }
    }

    pub fn ffmpeg_scale(&self) -> Option<&'static str> {
        match self {
            ResolutionLimit::Original => None,
            ResolutionLimit::P1440 => Some("scale='min(2560,iw)':-2"),
            ResolutionLimit::P1080 => Some("scale='min(1920,iw)':-2"),
            ResolutionLimit::P720 => Some("scale='min(1280,iw)':-2"),
            ResolutionLimit::P480 => Some("scale='min(854,iw)':-2"),
            ResolutionLimit::P360 => Some("scale='min(640,iw)':-2"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum FpsLimit {
    Original,
    Fps60,
    Fps30,
    Fps24,
    Fps15,
}

impl FpsLimit {
    pub fn label(&self) -> &'static str {
        match self {
            FpsLimit::Original => "FPS d'origine",
            FpsLimit::Fps60 => "60 FPS",
            FpsLimit::Fps30 => "30 FPS",
            FpsLimit::Fps24 => "24 FPS",
            FpsLimit::Fps15 => "15 FPS (Ultra léger / GIF)",
        }
    }

    pub fn val(&self) -> Option<u32> {
        match self {
            FpsLimit::Original => None,
            FpsLimit::Fps60 => Some(60),
            FpsLimit::Fps30 => Some(30),
            FpsLimit::Fps24 => Some(24),
            FpsLimit::Fps15 => Some(15),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoItem {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    #[serde(default)]
    pub nb_frames: Option<u64>,
    pub original_codec: String,
    #[serde(default)]
    pub audio_codec: Option<String>,
    pub has_audio: bool,

    // Découpage temporel par vidéo
    pub trim_start_secs: f64,
    pub trim_end_secs: f64, // 0.0 = jusqu'à la fin

    pub status: ItemStatus,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ItemStatus {
    Pending,
    Paused {
        progress: f32,
        done_frames: u64,
        total_frames: u64,
    },
    Compressing {
        progress: f32,
        done_frames: u64,
        total_frames: u64,
        current_fps: f32,
        eta_secs: f32,
    },
    Done {
        output_path: PathBuf,
        new_size_bytes: u64,
        duration_took_secs: f32,
    },
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CompressJobConfigSnapshot {
    output_format: OutputFormat,
    active_preset: QuickPreset,
    mode: CompressMode,
    target_mb: f64,
    crf: u32,
    resolution: ResolutionLimit,
    fps_limit: FpsLimit,
    aspect_crop: AspectRatioCrop,
    two_pass: bool,
    keep_audio: bool,
    audio_bitrate_kbps: u32,
    normalize_audio: bool,
    downmix_stereo: bool,
    remove_metadata: bool,
    encoder: EncoderKind,
    trim_start_secs: f64,
    trim_end_secs: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CompressSessionFile {
    items: Vec<VideoItem>,
    selected_item_idx: Option<usize>,
    output_format: OutputFormat,
    active_preset: QuickPreset,
    mode: CompressMode,
    target_mb: f64,
    crf: u32,
    resolution: ResolutionLimit,
    fps_limit: FpsLimit,
    aspect_crop: AspectRatioCrop,
    two_pass: bool,
    keep_audio: bool,
    audio_bitrate_kbps: u32,
    normalize_audio: bool,
    downmix_stereo: bool,
    remove_metadata: bool,
    encoder: EncoderKind,
    #[serde(default = "default_true_flag")]
    skip_completed: bool,
}

fn default_true_flag() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CompressOutcome {
    Completed,
    Paused {
        done_frames: u64,
        total_frames: u64,
        progress: f32,
    },
    Cancelled,
}

enum WorkerEvent {
    ItemProgress {
        index: usize,
        progress: f32,
        done_frames: u64,
        total_frames: u64,
        current_fps: f32,
        eta_secs: f32,
    },
    ItemPreviewFrame {
        frame: egui::ColorImage,
    },
    ItemPaused {
        index: usize,
        progress: f32,
        done_frames: u64,
        total_frames: u64,
    },
    ItemDone {
        index: usize,
        output_path: PathBuf,
        new_size_bytes: u64,
        duration_took_secs: f32,
    },
    ItemFailed {
        index: usize,
        error: String,
    },
    ItemCancelled {
        index: usize,
    },
    AllFinished {
        cancelled: bool,
        paused: bool,
    },
}

pub struct VideoCompressorState {
    pub items: Vec<VideoItem>,
    pub selected_item_idx: Option<usize>,

    // Options d'encodage
    pub output_format: OutputFormat,
    pub active_preset: QuickPreset,
    pub mode: CompressMode,
    pub target_mb: f64,
    pub crf: u32,
    pub resolution: ResolutionLimit,
    pub fps_limit: FpsLimit,
    pub aspect_crop: AspectRatioCrop,
    pub two_pass: bool,

    // Audio
    pub keep_audio: bool,
    pub audio_bitrate_kbps: u32,
    pub normalize_audio: bool,
    pub downmix_stereo: bool,

    // Optimisation Web
    pub remove_metadata: bool,

    // Visualiseur direct pendant l'encodage
    pub show_live_render_view: bool,
    pub live_render_texture: Option<egui::TextureHandle>,

    // Lecteur vidéo intégré pour l'aperçu en direct dans l'application
    pub player: VideoPlayer,
    #[allow(dead_code)]
    pub preview_mode_compressed: bool, // true = voir avec réglages de compression, false = original

    // Encodeurs disponibles
    pub available_encoders: Vec<EncoderKind>,
    pub selected_encoder: usize,
    pub pending_restore_encoder: Option<EncoderKind>,

    // Reprise & options file
    pub skip_completed: bool,
    pub override_post_action: Option<PostAction>,
    pub discovered_checkpoints: Vec<(PathBuf, RenderCheckpoint)>,

    // État d'exécution
    pub is_running: bool,
    pub global_status: String,
    cancel_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    force_stop_flag: Arc<AtomicBool>,
    active_pids: Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: Arc<AutoPauseGate>,
    rx: Option<mpsc::Receiver<WorkerEvent>>,
    encoder_rx: Option<mpsc::Receiver<Vec<EncoderKind>>>,
    pub ffmpeg_ready: bool,
}

impl Default for VideoCompressorState {
    fn default() -> Self {
        let settings = AppSettings::load();
        let (tx, rx) = mpsc::channel();
        let fallback_ffmpeg = settings.resolve_ffmpeg();
        thread::spawn(move || {
            let encs = detect_encoders(&fallback_ffmpeg);
            let _ = tx.send(encs);
        });

        let mut st = Self {
            items: Vec::new(),
            selected_item_idx: None,
            output_format: OutputFormat::Mp4,
            active_preset: QuickPreset::Custom,
            mode: CompressMode::TargetSize,
            target_mb: 8.0,
            crf: 26,
            resolution: ResolutionLimit::Original,
            fps_limit: FpsLimit::Original,
            aspect_crop: AspectRatioCrop::Original,
            two_pass: true,
            keep_audio: true,
            audio_bitrate_kbps: 128,
            normalize_audio: false,
            downmix_stereo: true,
            remove_metadata: true,
            show_live_render_view: false,
            live_render_texture: None,
            player: VideoPlayer::default(),
            preview_mode_compressed: true,
            available_encoders: vec![EncoderKind::CpuX264],
            selected_encoder: 0,
            pending_restore_encoder: None,
            skip_completed: true,
            override_post_action: None,
            discovered_checkpoints: Vec::new(),
            is_running: false,
            global_status: "Prêt • Déposez vos vidéos (reprise anti-crash active)".to_string(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            force_stop_flag: Arc::new(AtomicBool::new(false)),
            active_pids: Arc::new(Mutex::new(Vec::new())),
            auto_pause_gate: Arc::new(AutoPauseGate::new()),
            rx: None,
            encoder_rx: Some(rx),
            ffmpeg_ready: true,
        };
        if !cfg!(test) {
            st.restore_session_and_checkpoints(&settings);
        }
        st
    }
}

impl VideoCompressorState {
    pub fn set_auto_pause_gate(&mut self, gate: Arc<AutoPauseGate>) {
        self.auto_pause_gate = gate;
    }

    pub fn trigger_auto_checkpoint_pause(&mut self) {
        if self.is_running {
            self.force_stop_keep_checkpoint();
            self.global_status =
                "⏸ Pause auto (libération RAM/VRAM) — segments sauvegardés, reprise automatique dès libération..."
                    .to_string();
        }
    }

    pub fn resume_from_auto_pause(&mut self, settings: &AppSettings) {
        if !self.is_running
            && self
                .items
                .iter()
                .any(|i| matches!(i.status, ItemStatus::Paused { .. }))
        {
            self.start_compression(settings);
        }
    }

    pub fn target_dims_for(&self, item: &VideoItem) -> (u32, u32) {
        if item.width == 0 || item.height == 0 {
            return (1280, 720);
        }
        let mut w = item.width as f64;
        let mut h = item.height as f64;
        match self.aspect_crop {
            AspectRatioCrop::Original => {}
            AspectRatioCrop::Landscape16_9 => {
                if (w / h) >= (16.0 / 9.0) {
                    w = h * (16.0 / 9.0);
                } else {
                    h = w * (9.0 / 16.0);
                }
            }
            AspectRatioCrop::Vertical9_16 => {
                if (w / h) >= (9.0 / 16.0) {
                    w = h * (9.0 / 16.0);
                } else {
                    h = w * (16.0 / 9.0);
                }
            }
            AspectRatioCrop::Square1_1 => {
                let m = w.min(h);
                w = m;
                h = m;
            }
        }
        let max_w = match self.resolution {
            ResolutionLimit::Original => f64::INFINITY,
            ResolutionLimit::P1440 => 2560.0,
            ResolutionLimit::P1080 => 1920.0,
            ResolutionLimit::P720 => 1280.0,
            ResolutionLimit::P480 => 854.0,
            ResolutionLimit::P360 => 640.0,
        };
        if w > max_w {
            h = h * (max_w / w);
            w = max_w;
        }
        let even = |v: f64| -> u32 {
            let r = v.round().max(2.0) as u32;
            (r / 2).max(1) * 2
        };
        (even(w), even(h))
    }

    pub fn estimate_item_kbps(&self, item: &VideoItem) -> Option<u64> {
        if self.output_format.is_audio_only()
            || self.output_format.is_gif()
            || self.mode != CompressMode::TargetSize
        {
            return None;
        }
        let (_, dur) = Self::item_effective_window(item);
        let eff_audio = if self.keep_audio && item.has_audio {
            self.audio_bitrate_kbps as u64
        } else {
            0
        };
        let target_bits = (self.target_mb * 1024.0 * 1024.0 * 8.0) * 0.94;
        let total_kbps = (target_bits / dur.max(0.5) / 1000.0).max(60.0) as u64;
        let vkbps = if eff_audio > 0 && total_kbps > eff_audio + 64 {
            total_kbps - eff_audio
        } else if eff_audio > 0 {
            total_kbps.saturating_sub(48).max(40)
        } else {
            total_kbps.max(40)
        };
        Some(vkbps)
    }

    pub fn estimate_item_seconds(&self, item: &VideoItem, hw: &HardwareProfile) -> f32 {
        let (_, dur) = Self::item_effective_window(item);
        let (_, out_frames) = self.item_target_frame_counts(item);
        let (tw, th) = self.target_dims_for(item);
        let px_ratio = ((tw as f32 * th as f32) / (1920.0 * 1080.0)).clamp(0.25, 4.0);
        let enc = self.current_encoder();
        let base_fps = if self.output_format.is_audio_only() {
            600.0
        } else if self.output_format.is_gif() {
            25.0
        } else {
            let speed_fps = match enc {
                EncoderKind::AmfH264 | EncoderKind::NvencH264 | EncoderKind::QsvH264 => 140.0,
                EncoderKind::AmfHevc
                | EncoderKind::NvencHevc
                | EncoderKind::QsvHevc
                | EncoderKind::AmfAv1
                | EncoderKind::NvencAv1 => 115.0,
                EncoderKind::CpuX264 => (hw.cpu_threads as f32 * 4.5).clamp(18.0, 95.0),
                EncoderKind::CpuX265 => (hw.cpu_threads as f32 * 1.9).clamp(8.0, 42.0),
                EncoderKind::CpuSvtAv1 => (hw.cpu_threads as f32 * 2.1).clamp(9.0, 45.0),
            };
            let two_pass_div = if self.mode == CompressMode::TargetSize
                && self.two_pass
                && matches!(enc, EncoderKind::CpuX264 | EncoderKind::CpuX265)
            {
                1.7
            } else {
                1.0
            };
            (speed_fps / px_ratio / two_pass_div).max(2.0)
        };
        (out_frames as f32 / base_fps).max((dur as f32 * 0.03).max(1.0))
    }

    pub fn refresh_encoders(&mut self, ffmpeg_bin: &str) {
        let bin = ffmpeg_bin.to_string();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let encs = detect_encoders(&bin);
            let _ = tx.send(encs);
        });
        self.encoder_rx = Some(rx);
    }

    pub fn apply_preset(&mut self, preset: QuickPreset) {
        self.active_preset = preset;
        match preset {
            QuickPreset::DiscordFree => {
                self.output_format = OutputFormat::Mp4;
                self.mode = CompressMode::TargetSize;
                self.target_mb = 9.8;
                self.resolution = ResolutionLimit::P720;
                self.fps_limit = FpsLimit::Fps30;
                self.keep_audio = true;
                self.audio_bitrate_kbps = 96;
                self.downmix_stereo = true;
                self.two_pass = true;
                self.remove_metadata = true;
            }
            QuickPreset::Whatsapp => {
                self.output_format = OutputFormat::Mp4;
                self.mode = CompressMode::TargetSize;
                self.target_mb = 15.5;
                self.resolution = ResolutionLimit::P720;
                self.fps_limit = FpsLimit::Fps30;
                self.keep_audio = true;
                self.audio_bitrate_kbps = 96;
                self.downmix_stereo = true;
                self.two_pass = true;
                self.remove_metadata = true;
            }
            QuickPreset::UltraCompactArchive => {
                self.output_format = OutputFormat::Mp4;
                self.mode = CompressMode::QualityCrf;
                self.crf = 28;
                self.resolution = ResolutionLimit::Original;
                self.fps_limit = FpsLimit::Original;
                self.keep_audio = true;
                self.audio_bitrate_kbps = 96;
                self.downmix_stereo = true;
                self.two_pass = false;

                if let Some(pos) = self.available_encoders.iter().position(|e| {
                    matches!(
                        e,
                        EncoderKind::AmfHevc
                            | EncoderKind::NvencHevc
                            | EncoderKind::CpuX265
                            | EncoderKind::AmfAv1
                    )
                }) {
                    self.selected_encoder = pos;
                }
            }
            QuickPreset::WebFastStreaming => {
                self.output_format = OutputFormat::Mp4;
                self.mode = CompressMode::QualityCrf;
                self.crf = 24;
                self.resolution = ResolutionLimit::P1080;
                self.fps_limit = FpsLimit::Original;
                self.keep_audio = true;
                self.audio_bitrate_kbps = 128;
                self.remove_metadata = true;
            }
            QuickPreset::HighQualityLossless => {
                self.output_format = OutputFormat::Mp4;
                self.mode = CompressMode::QualityCrf;
                self.crf = 20;
                self.resolution = ResolutionLimit::Original;
                self.fps_limit = FpsLimit::Original;
                self.keep_audio = true;
                self.audio_bitrate_kbps = 192;
            }
            QuickPreset::Custom => {}
        }
    }

    pub fn has_resumable_items(&self) -> bool {
        self.resumable_count() > 0
    }

    pub fn resumable_count(&self) -> usize {
        let paused = self
            .items
            .iter()
            .filter(|i| matches!(i.status, ItemStatus::Paused { .. }))
            .count();
        paused.max(self.discovered_checkpoints.len())
    }

    pub fn item_effective_window(item: &VideoItem) -> (f64, f64) {
        let total_d = if item.duration_secs > 0.1 {
            item.duration_secs
        } else {
            10.0
        };
        let effective_start = item.trim_start_secs.clamp(0.0, total_d);
        let effective_duration = if item.trim_end_secs > effective_start {
            item.trim_end_secs - effective_start
        } else {
            (total_d - effective_start).max(0.1)
        };
        (effective_start, effective_duration)
    }

    pub fn item_target_frame_counts(&self, item: &VideoItem) -> (u64, u64) {
        let (effective_start, effective_duration) = Self::item_effective_window(item);
        let src_fps = if item.fps.is_finite() && item.fps >= 1.0 {
            item.fps
        } else {
            30.0
        };
        let untrimmed = effective_start <= 0.05 && item.trim_end_secs <= 0.0;
        let src_frames = if untrimmed {
            item.nb_frames
                .unwrap_or_else(|| (effective_duration * src_fps).round().max(1.0) as u64)
        } else {
            (effective_duration * src_fps).round().max(1.0) as u64
        };
        let out_fps = self.fps_limit.val().map(|f| f as f64).unwrap_or(src_fps);
        let out_frames = if self.fps_limit.val().is_none() {
            src_frames
        } else {
            (effective_duration * out_fps).round().max(1.0) as u64
        };
        (src_frames, out_frames)
    }

    pub fn queue_frame_totals(&self) -> (u64, u64) {
        let mut remaining_sum = 0u64;
        let mut total_sum = 0u64;
        for item in &self.items {
            let (_, est_out) = self.item_target_frame_counts(item);
            match &item.status {
                ItemStatus::Pending | ItemStatus::Cancelled | ItemStatus::Failed(_) => {
                    total_sum += est_out;
                    remaining_sum += est_out;
                }
                ItemStatus::Paused {
                    done_frames,
                    total_frames,
                    ..
                }
                | ItemStatus::Compressing {
                    done_frames,
                    total_frames,
                    ..
                } => {
                    let tot = (*total_frames).max(est_out).max(1);
                    let done = (*done_frames).min(tot);
                    total_sum += tot;
                    remaining_sum += tot.saturating_sub(done);
                }
                ItemStatus::Done { .. } => {
                    total_sum += est_out;
                }
            }
        }
        (remaining_sum, total_sum)
    }

    fn current_encoder(&self) -> EncoderKind {
        self.available_encoders
            .get(self.selected_encoder)
            .copied()
            .unwrap_or(EncoderKind::CpuX264)
    }

    fn build_job_snapshot(&self, item: &VideoItem) -> CompressJobConfigSnapshot {
        CompressJobConfigSnapshot {
            output_format: self.output_format,
            active_preset: self.active_preset,
            mode: self.mode,
            target_mb: self.target_mb,
            crf: self.crf,
            resolution: self.resolution,
            fps_limit: self.fps_limit,
            aspect_crop: self.aspect_crop,
            two_pass: self.two_pass,
            keep_audio: self.keep_audio,
            audio_bitrate_kbps: self.audio_bitrate_kbps,
            normalize_audio: self.normalize_audio,
            downmix_stereo: self.downmix_stereo,
            remove_metadata: self.remove_metadata,
            encoder: self.current_encoder(),
            trim_start_secs: item.trim_start_secs,
            trim_end_secs: item.trim_end_secs,
        }
    }

    fn item_job_id_and_sig(&self, item: &VideoItem, output_dir: &Path) -> (String, PathBuf, String) {
        let stem = item
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "video".to_string());
        let out_filename = format!("{}_compressed.{}", stem, self.output_format.extension());
        let out_path = output_dir.join(out_filename);
        let snap = self.build_job_snapshot(item);
        let sig = compress_pipeline_signature(&snap);
        let job_id = compute_job_id("compressor", &item.path, item.size_bytes, &out_path, &sig);
        (job_id, out_path, sig)
    }

    pub fn save_session(&self) {
        let sess = CompressSessionFile {
            items: self.items.clone(),
            selected_item_idx: self.selected_item_idx,
            output_format: self.output_format,
            active_preset: self.active_preset,
            mode: self.mode,
            target_mb: self.target_mb,
            crf: self.crf,
            resolution: self.resolution,
            fps_limit: self.fps_limit,
            aspect_crop: self.aspect_crop,
            two_pass: self.two_pass,
            keep_audio: self.keep_audio,
            audio_bitrate_kbps: self.audio_bitrate_kbps,
            normalize_audio: self.normalize_audio,
            downmix_stereo: self.downmix_stereo,
            remove_metadata: self.remove_metadata,
            encoder: self.current_encoder(),
            skip_completed: self.skip_completed,
        };
        let _ = save_json_atomic(&session_file_path("forge_session_compressor.json"), &sess);
    }

    pub fn refresh_checkpoints(&mut self, output_dir: &Path) {
        self.discovered_checkpoints = scan_resumable_checkpoints(output_dir, "compressor");
        let cur_enc = self.current_encoder();
        let snap_base = (
            self.output_format,
            self.active_preset,
            self.mode,
            self.target_mb,
            self.crf,
            self.resolution,
            self.fps_limit,
            self.aspect_crop,
            self.two_pass,
            self.keep_audio,
            self.audio_bitrate_kbps,
            self.normalize_audio,
            self.downmix_stereo,
            self.remove_metadata,
        );
        for item in &mut self.items {
            if matches!(item.status, ItemStatus::Done { .. } | ItemStatus::Compressing { .. }) {
                continue;
            }
            let stem = item
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "video".to_string());
            let out_path = output_dir.join(format!("{}_compressed.{}", stem, snap_base.0.extension()));
            let snap = CompressJobConfigSnapshot {
                output_format: snap_base.0,
                active_preset: snap_base.1,
                mode: snap_base.2,
                target_mb: snap_base.3,
                crf: snap_base.4,
                resolution: snap_base.5,
                fps_limit: snap_base.6,
                aspect_crop: snap_base.7,
                two_pass: snap_base.8,
                keep_audio: snap_base.9,
                audio_bitrate_kbps: snap_base.10,
                normalize_audio: snap_base.11,
                downmix_stereo: snap_base.12,
                remove_metadata: snap_base.13,
                encoder: cur_enc,
                trim_start_secs: item.trim_start_secs,
                trim_end_secs: item.trim_end_secs,
            };
            let sig = compress_pipeline_signature(&snap);
            let job_id = compute_job_id("compressor", &item.path, item.size_bytes, &out_path, &sig);
            if let Some((_, cp)) = self
                .discovered_checkpoints
                .iter()
                .find(|(_, c)| c.job_id == job_id)
            {
                item.status = ItemStatus::Paused {
                    progress: cp.progress_ratio(),
                    done_frames: cp.committed_out_frames,
                    total_frames: cp.total_out_frames.max(1),
                };
            } else if matches!(item.status, ItemStatus::Paused { .. }) {
                item.status = ItemStatus::Pending;
            }
        }
    }

    pub fn restore_session_and_checkpoints(&mut self, settings: &AppSettings) {
        let output_dir = PathBuf::from(&settings.output_dir);
        let ffprobe_bin = settings.resolve_ffprobe();
        if let Some(sess) =
            load_json_opt::<CompressSessionFile>(&session_file_path("forge_session_compressor.json"))
        {
            self.output_format = sess.output_format;
            self.active_preset = sess.active_preset;
            self.mode = sess.mode;
            self.target_mb = sess.target_mb;
            self.crf = sess.crf;
            self.resolution = sess.resolution;
            self.fps_limit = sess.fps_limit;
            self.aspect_crop = sess.aspect_crop;
            self.two_pass = sess.two_pass;
            self.keep_audio = sess.keep_audio;
            self.audio_bitrate_kbps = sess.audio_bitrate_kbps;
            self.normalize_audio = sess.normalize_audio;
            self.downmix_stereo = sess.downmix_stereo;
            self.remove_metadata = sess.remove_metadata;
            self.skip_completed = sess.skip_completed;
            self.pending_restore_encoder = Some(sess.encoder);
            self.items = sess
                .items
                .into_iter()
                .filter(|it| it.path.is_file())
                .map(|mut it| {
                    if let ItemStatus::Compressing {
                        progress,
                        done_frames,
                        total_frames,
                        ..
                    } = &it.status
                    {
                        it.status = ItemStatus::Paused {
                            progress: *progress,
                            done_frames: *done_frames,
                            total_frames: *total_frames,
                        };
                    }
                    it
                })
                .collect();
            self.selected_item_idx = sess
                .selected_item_idx
                .filter(|&idx| idx < self.items.len())
                .or_else(|| if self.items.is_empty() { None } else { Some(0) });
        }

        self.discovered_checkpoints = scan_resumable_checkpoints(&output_dir, "compressor");
        for (_, cp) in &self.discovered_checkpoints {
            if !self.items.iter().any(|i| i.path == cp.input_path) && cp.input_path.is_file() {
                let info = probe_video_info(&cp.input_path, &ffprobe_bin);
                let snap_opt: Option<CompressJobConfigSnapshot> =
                    serde_json::from_value(cp.config_json.clone()).ok();
                let (ts, te) = snap_opt
                    .as_ref()
                    .map(|s| (s.trim_start_secs, s.trim_end_secs))
                    .unwrap_or((0.0, 0.0));
                if let Some(snap) = snap_opt {
                    self.output_format = snap.output_format;
                    self.active_preset = snap.active_preset;
                    self.mode = snap.mode;
                    self.target_mb = snap.target_mb;
                    self.crf = snap.crf;
                    self.resolution = snap.resolution;
                    self.fps_limit = snap.fps_limit;
                    self.aspect_crop = snap.aspect_crop;
                    self.two_pass = snap.two_pass;
                    self.keep_audio = snap.keep_audio;
                    self.audio_bitrate_kbps = snap.audio_bitrate_kbps;
                    self.normalize_audio = snap.normalize_audio;
                    self.downmix_stereo = snap.downmix_stereo;
                    self.remove_metadata = snap.remove_metadata;
                    self.pending_restore_encoder = Some(snap.encoder);
                }
                self.items.push(VideoItem {
                    path: cp.input_path.clone(),
                    name: cp.input_name.clone(),
                    size_bytes: cp.input_size_bytes,
                    duration_secs: info.duration_secs,
                    width: info.width,
                    height: info.height,
                    fps: info.fps,
                    nb_frames: info.nb_frames,
                    original_codec: info.original_codec,
                    audio_codec: info.audio_codec,
                    has_audio: info.has_audio,
                    trim_start_secs: ts,
                    trim_end_secs: te,
                    status: ItemStatus::Paused {
                        progress: cp.progress_ratio(),
                        done_frames: cp.committed_out_frames,
                        total_frames: cp.total_out_frames.max(1),
                    },
                });
            }
        }
        if self.selected_item_idx.is_none() && !self.items.is_empty() {
            self.selected_item_idx = Some(0);
        }
        self.refresh_checkpoints(&output_dir);

        if let Some((_, first_cp)) = self.discovered_checkpoints.first() {
            self.global_status = format!(
                "⏸ Reprise disponible : {} ({}/{} frames sauvegardées • {:.0}%)",
                first_cp.input_name,
                format_frame_count(first_cp.committed_out_frames),
                format_frame_count(first_cp.total_out_frames),
                first_cp.progress_ratio() * 100.0
            );
        }
    }

    pub fn resume_from_checkpoint_index(&mut self, cp_idx: usize, settings: &AppSettings) {
        let Some((_, cp)) = self.discovered_checkpoints.get(cp_idx).cloned() else {
            return;
        };
        if let Ok(snap) = serde_json::from_value::<CompressJobConfigSnapshot>(cp.config_json.clone()) {
            self.output_format = snap.output_format;
            self.active_preset = snap.active_preset;
            self.mode = snap.mode;
            self.target_mb = snap.target_mb;
            self.crf = snap.crf;
            self.resolution = snap.resolution;
            self.fps_limit = snap.fps_limit;
            self.aspect_crop = snap.aspect_crop;
            self.two_pass = snap.two_pass;
            self.keep_audio = snap.keep_audio;
            self.audio_bitrate_kbps = snap.audio_bitrate_kbps;
            self.normalize_audio = snap.normalize_audio;
            self.downmix_stereo = snap.downmix_stereo;
            self.remove_metadata = snap.remove_metadata;
            if let Some(pos) = self
                .available_encoders
                .iter()
                .position(|&e| e == snap.encoder)
            {
                self.selected_encoder = pos;
            } else {
                self.pending_restore_encoder = Some(snap.encoder);
            }
            if let Some(it) = self.items.iter_mut().find(|i| i.path == cp.input_path) {
                it.trim_start_secs = snap.trim_start_secs;
                it.trim_end_secs = snap.trim_end_secs;
            }
        }
        if !self.items.iter().any(|i| i.path == cp.input_path) && cp.input_path.is_file() {
            self.add_paths(vec![cp.input_path.clone()], &settings.resolve_ffprobe());
        }
        self.skip_completed = true;
        self.refresh_checkpoints(&PathBuf::from(&settings.output_dir));
        self.start_compression(settings);
    }

    pub fn reset_item_checkpoint(&mut self, idx: usize, settings: &AppSettings) {
        let output_dir = PathBuf::from(&settings.output_dir);
        if let Some(item) = self.items.get(idx).cloned() {
            let (job_id, _, _) = self.item_job_id_and_sig(&item, &output_dir);
            remove_checkpoint_dir(&checkpoint_dir_for(&output_dir, &job_id));
            let dirs: Vec<PathBuf> = self
                .discovered_checkpoints
                .iter()
                .filter(|(_, c)| c.input_path == item.path)
                .map(|(d, _)| d.clone())
                .collect();
            for d in dirs {
                remove_checkpoint_dir(&d);
            }
        }
        if let Some(item) = self.items.get_mut(idx) {
            item.status = ItemStatus::Pending;
        }
        self.refresh_checkpoints(&output_dir);
        self.save_session();
    }

    pub fn discard_all_checkpoints(&mut self, settings: &AppSettings) {
        let dirs: Vec<PathBuf> = self
            .discovered_checkpoints
            .iter()
            .map(|(d, _)| d.clone())
            .collect();
        for d in dirs {
            remove_checkpoint_dir(&d);
        }
        for item in &mut self.items {
            if matches!(item.status, ItemStatus::Paused { .. }) {
                item.status = ItemStatus::Pending;
            }
        }
        self.discovered_checkpoints.clear();
        self.save_session();
        let _ = settings;
    }

    pub fn shutdown_for_exit(&mut self, _settings: &AppSettings) {
        if self.is_running {
            self.pause_flag.store(true, Ordering::SeqCst);
            self.force_stop_flag.store(true, Ordering::SeqCst);
            self.auto_pause_gate.wake_and_resume_all();
            if let Ok(guard) = self.active_pids.lock() {
                for &pid in guard.iter() {
                    kill_pid(pid);
                }
            }
            for item in &mut self.items {
                if let ItemStatus::Compressing {
                    progress,
                    done_frames,
                    total_frames,
                    ..
                } = &item.status
                {
                    item.status = ItemStatus::Paused {
                        progress: *progress,
                        done_frames: *done_frames,
                        total_frames: *total_frames,
                    };
                }
            }
        }
        self.save_session();
    }

    pub fn poll_events(&mut self, ctx: &egui::Context, settings: &AppSettings) {
        // Encoders
        if let Some(enc_rx) = &self.encoder_rx {
            if let Ok(encs) = enc_rx.try_recv() {
                if encs.is_empty() {
                    self.ffmpeg_ready = false;
                } else {
                    self.available_encoders = encs;
                    if let Some(saved_enc) = self.pending_restore_encoder.take() {
                        if let Some(pos) = self
                            .available_encoders
                            .iter()
                            .position(|&e| e == saved_enc)
                        {
                            self.selected_encoder = pos;
                        }
                    } else if settings.auto_gpu_encoder {
                        if let Some(pos) = self.available_encoders.iter().position(|e| {
                            matches!(
                                e,
                                EncoderKind::AmfH264 | EncoderKind::NvencH264 | EncoderKind::QsvH264
                            )
                        }) {
                            self.selected_encoder = pos;
                        }
                    }
                    self.ffmpeg_ready = true;
                }
                self.encoder_rx = None;
            }
        }

        // Mise à jour du lecteur vidéo intégré
        self.player.update(ctx);

        // Workers
        let total_items = self.items.len();
        let mut finished = false;
        if let Some(rx) = self.rx.take() {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    WorkerEvent::ItemProgress {
                        index,
                        progress,
                        done_frames,
                        total_frames,
                        current_fps,
                        eta_secs,
                    } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = ItemStatus::Compressing {
                                progress,
                                done_frames,
                                total_frames,
                                current_fps,
                                eta_secs,
                            };
                            let eta_text = if eta_secs > 0.0 {
                                format!(" • restant: {}", format_duration_short(eta_secs))
                            } else {
                                String::new()
                            };
                            let fps_text = if current_fps > 0.0 {
                                format!(" ({:.0} fps)", current_fps)
                            } else {
                                String::new()
                            };
                            let rem = total_frames.saturating_sub(done_frames);
                            let fr_text = if total_frames > 0 {
                                format!(
                                    " • {} / {} fr. rest.",
                                    format_frame_count(rem),
                                    format_frame_count(total_frames)
                                )
                            } else {
                                String::new()
                            };

                            self.global_status = format!(
                                "Traitement ({}/{}) : {:.0}%{}{}{}",
                                index + 1,
                                total_items,
                                progress * 100.0,
                                fps_text,
                                fr_text,
                                eta_text
                            );
                        }
                    }
                    WorkerEvent::ItemPreviewFrame { frame } => {
                        if let Some(tex) = &mut self.live_render_texture {
                            tex.set(frame, egui::TextureOptions::LINEAR);
                        } else {
                            self.live_render_texture = Some(ctx.load_texture(
                                "live_render_tex",
                                frame,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                    }
                    WorkerEvent::ItemPaused {
                        index,
                        progress,
                        done_frames,
                        total_frames,
                    } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = ItemStatus::Paused {
                                progress,
                                done_frames,
                                total_frames,
                            };
                        }
                        self.save_session();
                    }
                    WorkerEvent::ItemDone {
                        index,
                        output_path,
                        new_size_bytes,
                        duration_took_secs,
                    } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = ItemStatus::Done {
                                output_path,
                                new_size_bytes,
                                duration_took_secs,
                            };
                        }
                        self.save_session();
                    }
                    WorkerEvent::ItemFailed { index, error } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = ItemStatus::Failed(error);
                        }
                        self.save_session();
                    }
                    WorkerEvent::ItemCancelled { index } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = ItemStatus::Cancelled;
                        }
                        self.save_session();
                    }
                    WorkerEvent::AllFinished { cancelled, paused } => {
                        self.is_running = false;
                        self.live_render_texture = None;
                        finished = true;
                        self.refresh_checkpoints(&PathBuf::from(&settings.output_dir));
                        self.save_session();
                        if paused {
                            self.global_status =
                                "⏸ Encodage mis en pause — progression sauvegardée (reprise possible même après fermeture)"
                                    .to_string();
                        } else if cancelled {
                            self.global_status =
                                "Opération annulée par l'utilisateur".to_string();
                        } else {
                            let ok_count = self
                                .items
                                .iter()
                                .filter(|i| matches!(i.status, ItemStatus::Done { .. }))
                                .count();
                            self.global_status = format!(
                                "✓ Terminé avec succès • {}/{} vidéo(s) traitée(s)",
                                ok_count,
                                self.items.len()
                            );

                            let eff_post = self.override_post_action.unwrap_or(settings.post_action);
                            execute_post_action(eff_post, &PathBuf::from(&settings.output_dir));
                        }
                    }
                }
            }
            if self.is_running {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
            }
            if !finished {
                self.rx = Some(rx);
            }
        }
    }

    pub fn add_paths(&mut self, paths: Vec<PathBuf>, ffprobe_bin: &str) {
        let valid_exts = [
            "mp4", "mkv", "mov", "avi", "webm", "flv", "m4v", "wmv", "ts", "gif",
        ];
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| valid_exts.contains(&e.to_lowercase().as_str()))
                .unwrap_or(false);
            if !ext_ok {
                continue;
            }
            if self.items.iter().any(|i| i.path == path) {
                continue;
            }
            let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "video".to_string());
            let info = probe_video_info(&path, ffprobe_bin);

            self.items.push(VideoItem {
                path,
                name,
                size_bytes,
                duration_secs: info.duration_secs,
                width: info.width,
                height: info.height,
                fps: info.fps,
                nb_frames: info.nb_frames,
                original_codec: info.original_codec,
                audio_codec: info.audio_codec,
                has_audio: info.has_audio,
                trim_start_secs: 0.0,
                trim_end_secs: 0.0,
                status: ItemStatus::Pending,
            });
        }

        if self.selected_item_idx.is_none() && !self.items.is_empty() {
            self.selected_item_idx = Some(0);
        }
        let settings_now = AppSettings::load();
        self.refresh_checkpoints(&PathBuf::from(&settings_now.output_dir));
        self.save_session();
    }

    pub fn show(&mut self, ui: &mut egui::Ui, settings: &AppSettings, hw: &HardwareProfile) {
        let ffprobe_bin = settings.resolve_ffprobe();
        let _tuning = hw.compute_tuning(settings.performance_mode);

        // Drag & drop
        let dropped = ui.ctx().input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() && !self.is_running {
            let paths: Vec<PathBuf> = dropped.into_iter().filter_map(|f| f.path).collect();
            self.add_paths(paths, &ffprobe_bin);
        }

        // En-tête compacte avec badges matériels (identique à Amélioration vidéo)
        let cur_enc = self.current_encoder();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Réduction vidéo")
                    .size(20.0)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.add_space(4.0);
            status_tag(
                ui,
                &format!(
                    "{} • {}",
                    hw.tier.short_badge(),
                    settings.performance_mode.short_label()
                ),
                Palette::ACCENT,
                Palette::ACCENT_SOFT,
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.ffmpeg_ready {
                    status_tag(ui, "FFmpeg introuvable", Palette::DANGER, Palette::DANGER_SOFT);
                } else {
                    status_tag(ui, "Anti-crash", Palette::SUCCESS, Palette::SUCCESS_SOFT);
                    if self.mode == CompressMode::TargetSize
                        && self.two_pass
                        && matches!(cur_enc, EncoderKind::CpuX264 | EncoderKind::CpuX265)
                        && !self.output_format.is_audio_only()
                        && !self.output_format.is_gif()
                    {
                        status_tag(ui, "2-Passes", Palette::ACCENT, Palette::ACCENT_SOFT);
                    }
                    if cur_enc.is_gpu() {
                        status_tag(
                            ui,
                            encoder_short_tag(&cur_enc),
                            Palette::SUCCESS,
                            Palette::SUCCESS_SOFT,
                        );
                    } else {
                        status_tag(
                            ui,
                            encoder_short_tag(&cur_enc),
                            Palette::TEXT_MUTED,
                            Palette::BG_ELEVATED,
                        );
                    }
                }
            });
        });

        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Bannière de reprise après crash / fermeture / pause
                if !self.is_running && !self.discovered_checkpoints.is_empty() {
                    let mut resume_cp_idx: Option<usize> = None;
                    let mut discard_all_cp = false;
                    egui::Frame::none()
                        .fill(Color32::from_rgb(44, 38, 28))
                        .stroke(Stroke::new(1.0_f32, Palette::WARNING))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::symmetric(12.0, 9.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("🔄 Session interrompue détectée (reprise sans perte)")
                                        .size(13.0)
                                        .strong()
                                        .color(Palette::WARNING),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if AnimatedButton::subtle("🗑 Supprimer sauvegardes")
                                            .show(ui)
                                            .clicked()
                                        {
                                            discard_all_cp = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            for (cp_i, (_, cp)) in self.discovered_checkpoints.iter().take(3).enumerate() {
                                let rem = cp.remaining_out_frames();
                                let pct = cp.progress_ratio() * 100.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "• {} — {} / {} frames faites ({} restantes • {:.0}%)",
                                            cp.input_name,
                                            format_frame_count(cp.committed_out_frames),
                                            format_frame_count(cp.total_out_frames),
                                            format_frame_count(rem),
                                            pct
                                        ))
                                        .size(11.5)
                                        .color(Palette::TEXT_PRIMARY),
                                    );
                                    if AnimatedButton::primary("▶ Reprendre ici")
                                        .min_size(egui::vec2(120.0, 24.0))
                                        .show(ui)
                                        .clicked()
                                    {
                                        resume_cp_idx = Some(cp_i);
                                    }
                                });
                            }
                        });
                    ui.add_space(8.0);
                    if discard_all_cp {
                        self.discard_all_checkpoints(settings);
                    } else if let Some(cp_i) = resume_cp_idx {
                        self.resume_from_checkpoint_index(cp_i, settings);
                    }
                }

                // Section 0 : Profils Rapides
                card_frame().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Profils :")
                                .size(12.5)
                                .strong()
                                .color(Palette::TEXT_PRIMARY),
                        );
                        for preset in [
                            QuickPreset::DiscordFree,
                            QuickPreset::Whatsapp,
                            QuickPreset::UltraCompactArchive,
                            QuickPreset::WebFastStreaming,
                            QuickPreset::HighQualityLossless,
                        ] {
                            let is_active = self.active_preset == preset;
                            let idle_bg = if is_active {
                                Palette::ACCENT_SOFT
                            } else {
                                Color32::TRANSPARENT
                            };

                            let btn = AnimatedButton::new(preset.label())
                                .bg(idle_bg, Palette::BG_ELEVATED)
                                .stroke(if is_active {
                                    Stroke::new(1.0_f32, Palette::ACCENT)
                                } else {
                                    Stroke::NONE
                                })
                                .show(ui);

                            if btn.clicked() && !self.is_running {
                                self.apply_preset(preset);
                            }
                        }
                    });
                });

                ui.add_space(8.0);

                // Section 1 : File d'attente avec estimation calibrée
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("File d'attente")
                                .size(13.5)
                                .strong()
                                .color(Palette::TEXT_PRIMARY),
                        );
                        if !self.items.is_empty() {
                            let total_size: u64 = self.items.iter().map(|i| i.size_bytes).sum();
                            let (q_rem, q_tot) = self.queue_frame_totals();
                            ui.label(
                                RichText::new(format!(
                                    "({} fichier(s) • {} • {} / {} fr. rest.)",
                                    self.items.len(),
                                    format_bytes(total_size),
                                    format_frame_count(q_rem),
                                    format_frame_count(q_tot)
                                ))
                                .size(11.5)
                                .color(Palette::TEXT_MUTED),
                            );
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!self.is_running, |ui| {
                                if !self.items.is_empty()
                                    && AnimatedButton::subtle("Effacer").show(ui).clicked()
                                {
                                    self.items.clear();
                                    self.selected_item_idx = None;
                                    self.player.close_and_clear();
                                    self.refresh_checkpoints(&PathBuf::from(&settings.output_dir));
                                    self.save_session();
                                }
                                if AnimatedButton::new("+ Ajouter des vidéos...")
                                    .show(ui)
                                    .clicked()
                                {
                                    if let Some(files) = rfd::FileDialog::new()
                                        .add_filter(
                                            "Vidéos",
                                            &["mp4", "mkv", "mov", "avi", "webm", "m4v", "ts"],
                                        )
                                        .pick_files()
                                    {
                                        self.add_paths(files, &ffprobe_bin);
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(6.0);

                    if self.items.is_empty() {
                        egui::Frame::none()
                            .fill(Palette::BG_INPUT)
                            .stroke(Stroke::new(1.0_f32, Palette::BORDER))
                            .rounding(Rounding::same(6.0))
                            .inner_margin(Margin::symmetric(16.0, 20.0))
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(
                                            "Glissez-déposez vos vidéos ici (MP4, MKV, MOV, WebM...)",
                                        )
                                        .size(13.0)
                                        .color(Palette::TEXT_SECONDARY),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "Calibré auto sur {} : encodeur {} • reprise atomique par segments",
                                            hw.compact_summary(),
                                            encoder_short_tag(&cur_enc)
                                        ))
                                        .size(11.5)
                                        .color(Palette::TEXT_MUTED),
                                    );
                                });
                            });
                    } else {
                        let mut remove_idx: Option<usize> = None;
                        let mut move_action: Option<(usize, isize)> = None;
                        let mut reset_cp_idx: Option<usize> = None;
                        let items_len = self.items.len();
                        for (idx, item) in self.items.iter().enumerate() {
                            let is_selected = self.selected_item_idx == Some(idx);
                            let bg_color = if is_selected {
                                Color32::from_rgb(42, 42, 48)
                            } else {
                                Palette::BG_ELEVATED
                            };

                            let frame_stroke = if is_selected {
                                Stroke::new(1.0_f32, Palette::ACCENT)
                            } else {
                                Stroke::NONE
                            };

                            let (tw, th) = self.target_dims_for(item);
                            let (_, est_out_frames) = self.item_target_frame_counts(item);
                            let est_kbps = self.estimate_item_kbps(item);
                            let low_bitrate = est_kbps.map(|k| k < 450).unwrap_or(false);
                            let est_secs = self.estimate_item_seconds(item, hw);
                            let out_fps_val = self.fps_limit.val().map(|f| f as f64).unwrap_or(item.fps);

                            egui::Frame::none()
                                .fill(bg_color)
                                .stroke(frame_stroke)
                                .rounding(Rounding::same(4.0))
                                .inner_margin(Margin::symmetric(10.0, 7.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let item_click = ui.vertical(|ui| {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(
                                                    RichText::new(&item.name)
                                                        .size(13.0)
                                                        .strong()
                                                        .color(Palette::TEXT_PRIMARY),
                                                );
                                                if !self.output_format.is_audio_only()
                                                    && item.width > 0
                                                    && item.height > 0
                                                {
                                                    let res_str = if tw != item.width
                                                        || th != item.height
                                                    {
                                                        format!(
                                                            "{}×{} → {}×{}",
                                                            item.width, item.height, tw, th
                                                        )
                                                    } else {
                                                        format!("{}×{}", item.width, item.height)
                                                    };
                                                    let fps_str = if self.fps_limit.val().is_some()
                                                        && (out_fps_val - item.fps).abs() > 0.5
                                                    {
                                                        format!(" • {:.0}→{:.0} FPS", item.fps, out_fps_val)
                                                    } else {
                                                        format!(" • {:.0} FPS", item.fps)
                                                    };
                                                    let goal_str = if self.output_format.is_gif() {
                                                        " • GIF".to_string()
                                                    } else if self.mode == CompressMode::TargetSize {
                                                        format!(" • → {:.1} Mo", self.target_mb)
                                                    } else {
                                                        format!(" • CRF {}", self.crf)
                                                    };
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{}{}{}",
                                                            res_str, fps_str, goal_str
                                                        ))
                                                        .size(11.5)
                                                        .strong()
                                                        .color(if low_bitrate {
                                                            Palette::WARNING
                                                        } else {
                                                            Palette::ACCENT
                                                        }),
                                                    );
                                                } else if self.output_format.is_audio_only() {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "Audio {} • {}k",
                                                            self.output_format.short_label(),
                                                            self.audio_bitrate_kbps
                                                        ))
                                                        .size(11.5)
                                                        .strong()
                                                        .color(Palette::ACCENT),
                                                    );
                                                }
                                            });

                                            let is_active_or_done = matches!(
                                                item.status,
                                                ItemStatus::Compressing { .. }
                                                    | ItemStatus::Paused { .. }
                                                    | ItemStatus::Done { .. }
                                            );
                                            let trim_info = if item.trim_start_secs > 0.0
                                                || item.trim_end_secs > 0.0
                                            {
                                                let end_txt = if item.trim_end_secs > 0.0 {
                                                    format!("{:.1}s", item.trim_end_secs)
                                                } else {
                                                    "fin".to_string()
                                                };
                                                format!(
                                                    " • [Découpe {:.1}s→{}]",
                                                    item.trim_start_secs, end_txt
                                                )
                                            } else {
                                                String::new()
                                            };

                                            let subtitle = if is_active_or_done {
                                                format!(
                                                    "{} • {:.0}s • {}{}",
                                                    format_bytes(item.size_bytes),
                                                    item.duration_secs,
                                                    item.original_codec,
                                                    trim_info
                                                )
                                            } else {
                                                let kbps_hint = match est_kbps {
                                                    Some(k) if k < 450 => format!(
                                                        " • ~{} kbps (débit très bas — baissez la résolution)",
                                                        k
                                                    ),
                                                    Some(k) => format!(" • ~{} kbps", k),
                                                    None => String::new(),
                                                };
                                                format!(
                                                    "{} • {:.0}s • {} • {} frames{} • ⏱ ~{} estimé{}",
                                                    format_bytes(item.size_bytes),
                                                    item.duration_secs,
                                                    item.original_codec,
                                                    format_frame_count(est_out_frames),
                                                    kbps_hint,
                                                    format_duration_short(est_secs),
                                                    trim_info
                                                )
                                            };
                                            let sub_color = if !is_active_or_done && low_bitrate {
                                                Palette::WARNING
                                            } else {
                                                Palette::TEXT_MUTED
                                            };

                                            ui.label(
                                                RichText::new(subtitle)
                                                    .size(11.0)
                                                    .color(sub_color),
                                            );
                                        });

                                        if item_click.response.interact(egui::Sense::click()).clicked() {
                                            self.selected_item_idx = Some(idx);
                                        }

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if !self.is_running
                                                    && AnimatedButton::subtle("×")
                                                        .min_size(egui::vec2(22.0, 22.0))
                                                        .show(ui)
                                                        .clicked()
                                                {
                                                    remove_idx = Some(idx);
                                                }

                                                if !self.is_running && items_len > 1 {
                                                    if idx + 1 < items_len
                                                        && AnimatedButton::subtle("▼")
                                                            .min_size(egui::vec2(20.0, 20.0))
                                                            .show(ui)
                                                            .clicked()
                                                    {
                                                        move_action = Some((idx, 1));
                                                    }
                                                    if idx > 0
                                                        && AnimatedButton::subtle("▲")
                                                            .min_size(egui::vec2(20.0, 20.0))
                                                            .show(ui)
                                                            .clicked()
                                                    {
                                                        move_action = Some((idx, -1));
                                                    }
                                                }

                                                match &item.status {
                                                    ItemStatus::Pending => {
                                                        ui.label(
                                                            RichText::new("Prêt")
                                                                .size(11.5)
                                                                .color(Palette::TEXT_MUTED),
                                                        );
                                                    }
                                                    ItemStatus::Paused { progress, .. } => {
                                                        if !self.is_running
                                                            && AnimatedButton::subtle("↺ Zéro")
                                                                .min_size(egui::vec2(52.0, 20.0))
                                                                .show(ui)
                                                                .clicked()
                                                        {
                                                            reset_cp_idx = Some(idx);
                                                        }
                                                        status_tag(
                                                            ui,
                                                            &format!("⏸ Reprise {:.0}%", progress * 100.0),
                                                            Palette::WARNING,
                                                            Color32::from_rgb(56, 44, 24),
                                                        );
                                                    }
                                                    ItemStatus::Compressing {
                                                        progress,
                                                        current_fps,
                                                        eta_secs,
                                                        ..
                                                    } => {
                                                        let eta_p = if *eta_secs > 0.0 {
                                                            format!(" • {}", format_duration_short(*eta_secs))
                                                        } else {
                                                            String::new()
                                                        };
                                                        let label = if *current_fps > 0.0 {
                                                            format!(
                                                                "{:.0}% ({:.0} fps){}",
                                                                progress * 100.0,
                                                                current_fps,
                                                                eta_p
                                                            )
                                                        } else {
                                                            format!("{:.0}%{}", progress * 100.0, eta_p)
                                                        };
                                                        status_tag(
                                                            ui,
                                                            &label,
                                                            Palette::ACCENT,
                                                            Palette::ACCENT_SOFT,
                                                        );
                                                    }
                                                    ItemStatus::Done {
                                                        new_size_bytes,
                                                        duration_took_secs,
                                                        output_path,
                                                    } => {
                                                        let diff = if item.size_bytes > 0 {
                                                            100.0
                                                                - (*new_size_bytes as f64
                                                                    / item.size_bytes as f64
                                                                    * 100.0)
                                                        } else {
                                                            0.0
                                                        };
                                                        status_tag(
                                                            ui,
                                                            &format!(
                                                                "{} (-{:.0}%) en {}",
                                                                format_bytes(*new_size_bytes),
                                                                diff.max(0.0),
                                                                format_duration_short(*duration_took_secs)
                                                            ),
                                                            Palette::SUCCESS,
                                                            Palette::SUCCESS_SOFT,
                                                        );

                                                        let out_clone = output_path.clone();
                                                        if AnimatedButton::subtle("Voir")
                                                            .min_size(egui::vec2(38.0, 20.0))
                                                            .show(ui)
                                                            .clicked()
                                                        {
                                                            #[cfg(windows)]
                                                            {
                                                                let _ = Command::new("explorer")
                                                                    .args([
                                                                        "/select,",
                                                                        &out_clone
                                                                            .to_string_lossy(),
                                                                    ])
                                                                    .spawn();
                                                            }
                                                        }
                                                    }
                                                    ItemStatus::Failed(err) => {
                                                        status_tag(
                                                            ui,
                                                            "Erreur",
                                                            Palette::DANGER,
                                                            Palette::DANGER_SOFT,
                                                        );
                                                        ui.label(
                                                            RichText::new(err)
                                                                .size(11.0)
                                                                .color(Palette::DANGER),
                                                        );
                                                    }
                                                    ItemStatus::Cancelled => {
                                                        ui.label(
                                                            RichText::new("Annulé")
                                                                .size(11.5)
                                                                .color(Palette::TEXT_MUTED),
                                                        );
                                                    }
                                                }
                                            },
                                        );
                                    });

                                    match &item.status {
                                        ItemStatus::Compressing {
                                            progress,
                                            done_frames,
                                            total_frames,
                                            ..
                                        } => {
                                            let tot = (*total_frames).max(1);
                                            let done = (*done_frames).min(tot);
                                            let rem = tot.saturating_sub(done);
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "🎞 Frames restantes : {} / {}  ({} faites)",
                                                        format_frame_count(rem),
                                                        format_frame_count(tot),
                                                        format_frame_count(done)
                                                    ))
                                                    .size(11.0)
                                                    .color(Palette::ACCENT),
                                                );
                                            });
                                            ui.add(
                                                egui::ProgressBar::new(*progress)
                                                    .desired_height(3.5)
                                                    .fill(Palette::ACCENT),
                                            );
                                        }
                                        ItemStatus::Paused {
                                            progress,
                                            done_frames,
                                            total_frames,
                                        } => {
                                            let tot = (*total_frames).max(1);
                                            let done = (*done_frames).min(tot);
                                            let rem = tot.saturating_sub(done);
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "⏸ Sauvegardé : {} / {} frames faites • {} restantes",
                                                    format_frame_count(done),
                                                    format_frame_count(tot),
                                                    format_frame_count(rem)
                                                ))
                                                .size(11.0)
                                                .color(Palette::WARNING),
                                            );
                                            ui.add(
                                                egui::ProgressBar::new(*progress)
                                                    .desired_height(3.5)
                                                    .fill(Palette::WARNING),
                                            );
                                        }
                                        _ => {}
                                    }
                                });
                            ui.add_space(4.0);
                        }
                        if let Some((i, delta)) = move_action {
                            let new_i = (i as isize + delta) as usize;
                            if new_i < self.items.len() {
                                self.items.swap(i, new_i);
                                if self.selected_item_idx == Some(i) {
                                    self.selected_item_idx = Some(new_i);
                                } else if self.selected_item_idx == Some(new_i) {
                                    self.selected_item_idx = Some(i);
                                }
                                self.save_session();
                            }
                        }
                        if let Some(i) = reset_cp_idx {
                            self.reset_item_checkpoint(i, settings);
                        }
                        if let Some(i) = remove_idx {
                            self.items.remove(i);
                            if self.selected_item_idx == Some(i) {
                                self.selected_item_idx = if self.items.is_empty() {
                                    None
                                } else {
                                    Some(0)
                                };
                            } else if let Some(sel) = self.selected_item_idx {
                                if sel > i {
                                    self.selected_item_idx = Some(sel - 1);
                                }
                            }
                            self.refresh_checkpoints(&PathBuf::from(&settings.output_dir));
                            self.save_session();
                        }
                    }
                });

                ui.add_space(8.0);

                // Section 2 : Comparateur Avant / Après HD (Split + Loupe 1:1)
                if self.player.has_any_visual() {
                    self.render_comparator(ui, settings);
                    ui.add_space(8.0);
                }

                // Section 2b : Flux en direct (si activé dans avancés)
                if self.is_running && self.show_live_render_view {
                    card_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("●").size(14.0).color(Palette::DANGER));
                            ui.label(
                                RichText::new("Flux compressé en direct")
                                    .size(13.0)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if AnimatedButton::subtle("✕ Masquer").show(ui).clicked() {
                                        self.show_live_render_view = false;
                                    }
                                },
                            );
                        });
                        if let Some(tex) = &self.live_render_texture {
                            ui.add_space(6.0);
                            ui.vertical_centered(|ui| {
                                let vw = (ui.available_width() - 40.0).clamp(320.0, 560.0);
                                let vh = vw * (9.0 / 16.0);
                                ui.image((tex.id(), egui::vec2(vw, vh)));
                            });
                        } else {
                            ui.vertical_centered(|ui| {
                                ui.add_space(12.0);
                                ui.spinner();
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("Flux vidéo en direct en cours d'initialisation...")
                                        .size(11.5)
                                        .color(Palette::TEXT_MUTED),
                                );
                                ui.add_space(12.0);
                            });
                        }
                    });
                    ui.add_space(8.0);
                }

                // Section 3 : Panneau principal structuré en 2 COLONNES (Compression & Qualité | Dimensions & Sortie)
                ui.add_enabled_ui(!self.is_running, |ui| {
                    ui.columns(2, |cols| {
                        // COLONNE GAUCHE : Compression & Poids cible
                        card_frame().show(&mut cols[0], |ui| {
                            ui.label(
                                RichText::new("🗜 Compression & Qualité")
                                    .size(13.5)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                            ui.add_space(8.0);

                            ui.label(
                                RichText::new("Format de sortie")
                                    .size(11.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            ui.horizontal_wrapped(|ui| {
                                for fmt in [
                                    OutputFormat::Mp4,
                                    OutputFormat::Mkv,
                                    OutputFormat::Webm,
                                    OutputFormat::Gif,
                                    OutputFormat::AudioOnlyMp3,
                                    OutputFormat::AudioOnlyAac,
                                ] {
                                    if ui
                                        .selectable_label(
                                            self.output_format == fmt,
                                            fmt.short_label(),
                                        )
                                        .clicked()
                                    {
                                        self.output_format = fmt;
                                        self.active_preset = QuickPreset::Custom;
                                    }
                                }
                            });
                            if matches!(self.output_format, OutputFormat::Webm) {
                                ui.label(
                                    RichText::new("WebM : encodage AV1 ou VP9 compatible web.")
                                        .size(10.5)
                                        .color(Palette::TEXT_MUTED),
                                );
                            }

                            if !self.output_format.is_audio_only() && !self.output_format.is_gif() {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("Objectif de réduction")
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    let target_sel = self.mode == CompressMode::TargetSize;
                                    if ui
                                        .selectable_label(target_sel, "Poids cible exact (Mo)")
                                        .clicked()
                                    {
                                        self.mode = CompressMode::TargetSize;
                                        self.active_preset = QuickPreset::Custom;
                                    }
                                    if ui
                                        .selectable_label(!target_sel, "Qualité constante (CRF)")
                                        .clicked()
                                    {
                                        self.mode = CompressMode::QualityCrf;
                                        self.active_preset = QuickPreset::Custom;
                                    }
                                });

                                ui.add_space(6.0);
                                match self.mode {
                                    CompressMode::TargetSize => {
                                        ui.horizontal_wrapped(|ui| {
                                            for (label, val) in [
                                                ("8 Mo", 8.0),
                                                ("10 Mo", 10.0),
                                                ("16 Mo", 16.0),
                                                ("25 Mo", 25.0),
                                                ("50 Mo", 50.0),
                                            ] {
                                                let active = (self.target_mb - val).abs() < 0.01;
                                                if ui.selectable_label(active, label).clicked() {
                                                    self.target_mb = val;
                                                    self.active_preset = QuickPreset::Custom;
                                                }
                                            }
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("Cible :")
                                                    .size(11.5)
                                                    .color(Palette::TEXT_MUTED),
                                            );
                                            if ui
                                                .add(
                                                    egui::Slider::new(&mut self.target_mb, 0.5..=500.0)
                                                        .logarithmic(true)
                                                        .suffix(" Mo"),
                                                )
                                                .changed()
                                            {
                                                self.active_preset = QuickPreset::Custom;
                                            }
                                        });

                                        if let Some(idx) = self.selected_item_idx {
                                            if let Some(item) = self.items.get(idx) {
                                                if let Some(est_kbps) = self.estimate_item_kbps(item) {
                                                    let (hint, color) = if est_kbps < 450 {
                                                        (
                                                            "⚠ Débit faible — risque d'artefacts",
                                                            Palette::WARNING,
                                                        )
                                                    } else if est_kbps < 1200 {
                                                        ("Équilibré", Palette::TEXT_SECONDARY)
                                                    } else if est_kbps < 3500 {
                                                        ("✓ Bonne qualité HD", Palette::SUCCESS)
                                                    } else {
                                                        ("✓ Très proche de l'original", Palette::SUCCESS)
                                                    };
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "📊 Débit vidéo estimé : ~{} kbps • {}",
                                                            est_kbps, hint
                                                        ))
                                                        .size(11.0)
                                                        .color(color),
                                                    );
                                                }
                                            }
                                        }

                                        ui.add_space(4.0);
                                        ui.checkbox(
                                            &mut self.two_pass,
                                            "Double passe CPU (précision max sur la taille)",
                                        );
                                    }
                                    CompressMode::QualityCrf => {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("Qualité CRF/CQP :")
                                                    .size(11.5)
                                                    .color(Palette::TEXT_SECONDARY),
                                            );
                                            if ui
                                                .add(egui::Slider::new(&mut self.crf, 16..=38))
                                                .changed()
                                            {
                                                self.active_preset = QuickPreset::Custom;
                                            }
                                        });
                                        let hint = if self.crf <= 20 {
                                            "Quasi sans perte (fichiers plus lourds)"
                                        } else if self.crf <= 26 {
                                            "Équilibré (optimal qualité/poids)"
                                        } else {
                                            "Forte réduction de poids"
                                        };
                                        ui.label(
                                            RichText::new(hint)
                                                .size(11.0)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                    }
                                }
                            } else if self.output_format.is_gif() {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "GIF optimisé avec palette adaptative 128 couleurs et tramage Bayer.",
                                    )
                                    .size(11.5)
                                    .color(Palette::TEXT_MUTED),
                                );
                            } else {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "Extraction audio directe sans piste vidéo.",
                                    )
                                    .size(11.5)
                                    .color(Palette::TEXT_MUTED),
                                );
                            }
                        });

                        // COLONNE DROITE : Dimensions, Encodeur & Audio
                        card_frame().show(&mut cols[1], |ui| {
                            ui.label(
                                RichText::new("⚡ Dimensions, Audio & Sortie")
                                    .size(13.5)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                            ui.add_space(8.0);

                            if !self.output_format.is_audio_only() {
                                ui.label(
                                    RichText::new("Résolution max")
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    for res in [
                                        ResolutionLimit::Original,
                                        ResolutionLimit::P1440,
                                        ResolutionLimit::P1080,
                                        ResolutionLimit::P720,
                                        ResolutionLimit::P480,
                                        ResolutionLimit::P360,
                                    ] {
                                        if ui
                                            .selectable_label(self.resolution == res, res.label())
                                            .clicked()
                                        {
                                            self.resolution = res;
                                            self.active_preset = QuickPreset::Custom;
                                        }
                                    }
                                });

                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("Cadence FPS")
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    for f in [
                                        FpsLimit::Original,
                                        FpsLimit::Fps60,
                                        FpsLimit::Fps30,
                                        FpsLimit::Fps24,
                                        FpsLimit::Fps15,
                                    ] {
                                        if ui
                                            .selectable_label(self.fps_limit == f, f.label())
                                            .clicked()
                                        {
                                            self.fps_limit = f;
                                            self.active_preset = QuickPreset::Custom;
                                        }
                                    }
                                });

                                if !self.output_format.is_gif() {
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new("Encodeur")
                                            .size(11.5)
                                            .color(Palette::TEXT_SECONDARY),
                                    );
                                    egui::ComboBox::from_id_salt("advanced_encoder_combo")
                                        .selected_text(
                                            self.available_encoders
                                                .get(self.selected_encoder)
                                                .map(|e| e.label())
                                                .unwrap_or("CPU"),
                                        )
                                        .width(ui.available_width().clamp(200.0, 420.0))
                                        .show_ui(ui, |ui| {
                                            for (idx, enc) in
                                                self.available_encoders.iter().enumerate()
                                            {
                                                ui.selectable_value(
                                                    &mut self.selected_encoder,
                                                    idx,
                                                    enc.label(),
                                                );
                                            }
                                        });
                                }

                                ui.add_space(8.0);
                                ui.separator();
                                ui.add_space(6.0);
                            }

                            if !self.output_format.is_gif() {
                                ui.horizontal_wrapped(|ui| {
                                    if !self.output_format.is_audio_only() {
                                        ui.checkbox(&mut self.keep_audio, "Conserver l'audio");
                                    }
                                    if self.keep_audio || self.output_format.is_audio_only() {
                                        ui.label(
                                            RichText::new("Débit :")
                                                .size(11.5)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                        for kb in [64, 96, 128, 192] {
                                            if ui
                                                .selectable_label(
                                                    self.audio_bitrate_kbps == kb,
                                                    format!("{}k", kb),
                                                )
                                                .clicked()
                                            {
                                                self.audio_bitrate_kbps = kb;
                                            }
                                        }
                                    }
                                });
                            }

                            ui.add_space(6.0);
                            let seg_hint = if cur_enc.is_gpu() { "20s" } else { "12s" };
                            ui.label(
                                RichText::new(format!(
                                    "⚙ Auto ({}) : {} • segments {} • anti-crash actif",
                                    hw.tier.short_badge(),
                                    encoder_short_tag(&cur_enc),
                                    seg_hint,
                                ))
                                .size(10.5)
                                .color(Palette::SUCCESS),
                            );
                        });
                    });

                    ui.add_space(8.0);

                    // Section 3b : Options avancées repliables (Découpe, Recadrage, Audio, Web, Flux direct)
                    card_frame().show(ui, |ui| {
                        egui::CollapsingHeader::new(
                            RichText::new("⚙ Réglages avancés (Découpe temporelle, Recadrage, Audio, Web, Flux direct)")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        )
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.add_space(4.0);
                            if let Some(idx) = self.selected_item_idx {
                                if let Some(item) = self.items.get_mut(idx) {
                                    let max_d = item.duration_secs.max(1.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("✂ Découpe ({}) :", item.name))
                                                .size(12.0)
                                                .color(Palette::TEXT_SECONDARY),
                                        );
                                        ui.label(
                                            RichText::new("Début")
                                                .size(11.5)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::DragValue::new(&mut item.trim_start_secs)
                                                .range(0.0..=max_d)
                                                .speed(0.5)
                                                .suffix(" s"),
                                        );
                                        ui.label(
                                            RichText::new("Fin (0=max)")
                                                .size(11.5)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::DragValue::new(&mut item.trim_end_secs)
                                                .range(0.0..=max_d)
                                                .speed(0.5)
                                                .suffix(" s"),
                                        );
                                        let effective_duration =
                                            if item.trim_end_secs > item.trim_start_secs {
                                                item.trim_end_secs - item.trim_start_secs
                                            } else {
                                                max_d - item.trim_start_secs
                                            };
                                        ui.label(
                                            RichText::new(format!(
                                                "Durée : {:.1}s",
                                                effective_duration.max(0.1)
                                            ))
                                            .size(11.5)
                                            .color(Palette::ACCENT),
                                        );
                                        if (item.trim_start_secs > 0.0 || item.trim_end_secs > 0.0)
                                            && AnimatedButton::subtle("Reset").show(ui).clicked()
                                        {
                                            item.trim_start_secs = 0.0;
                                            item.trim_end_secs = 0.0;
                                        }
                                    });
                                    ui.add_space(4.0);
                                }
                            }

                            if !self.output_format.is_audio_only() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("Recadrage Ratio :")
                                            .size(12.0)
                                            .color(Palette::TEXT_SECONDARY),
                                    );
                                    for r in [
                                        AspectRatioCrop::Original,
                                        AspectRatioCrop::Landscape16_9,
                                        AspectRatioCrop::Vertical9_16,
                                        AspectRatioCrop::Square1_1,
                                    ] {
                                        if ui
                                            .selectable_label(self.aspect_crop == r, r.label())
                                            .clicked()
                                        {
                                            self.aspect_crop = r;
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                            }

                            if !self.output_format.is_gif() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.checkbox(
                                        &mut self.normalize_audio,
                                        "Normalisation du volume (loudnorm)",
                                    );
                                    ui.add_space(12.0);
                                    ui.checkbox(&mut self.downmix_stereo, "Stéréo optimisée");
                                });
                                ui.add_space(4.0);
                            }

                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(
                                    &mut self.remove_metadata,
                                    "Purger métadonnées privées & faststart",
                                );
                                ui.add_space(12.0);
                                ui.checkbox(
                                    &mut self.show_live_render_view,
                                    "Afficher le flux vidéo en direct (légère charge CPU)",
                                );
                            });
                        });
                    });
                });

                ui.add_space(8.0);

                // Section 4 : Barre d'actions & Progression (alignée sur Amélioration vidéo)
                card_frame().show(ui, |ui| {
                    let overall = self.compute_overall_progress();

                    ui.horizontal(|ui| {
                        let status_text = if self.is_running && self.auto_pause_gate.is_paused() {
                            "⏸ Pause automatique — Ressources occupées par un autre processus"
                                .to_string()
                        } else {
                            self.global_status.clone()
                        };
                        let status_color = if self.is_running && self.auto_pause_gate.is_paused() {
                            Palette::WARNING
                        } else {
                            Palette::TEXT_PRIMARY
                        };
                        ui.label(
                            RichText::new(status_text)
                                .size(12.5)
                                .color(status_color),
                        );
                        if self.is_running {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{:.0}%", overall * 100.0))
                                        .size(12.5)
                                        .strong()
                                        .color(if self.auto_pause_gate.is_paused() {
                                            Palette::WARNING
                                        } else {
                                            Palette::ACCENT
                                        }),
                                );
                            });
                        }
                    });

                    if self.is_running {
                        let active_frames = self.items.iter().find_map(|i| match &i.status {
                            ItemStatus::Compressing {
                                done_frames,
                                total_frames,
                                ..
                            } => Some((*done_frames, *total_frames)),
                            _ => None,
                        });
                        if let Some((done_f, tot_f)) = active_frames {
                            let tot = tot_f.max(1);
                            let done = done_f.min(tot);
                            let rem = tot.saturating_sub(done);
                            let (q_rem, q_tot) = self.queue_frame_totals();
                            let frame_summary = if self.items.len() > 1 {
                                format!(
                                    "🎞 Vidéo : {} / {} frames restantes ({} faites)   •   File totale : {} / {} restantes",
                                    format_frame_count(rem),
                                    format_frame_count(tot),
                                    format_frame_count(done),
                                    format_frame_count(q_rem),
                                    format_frame_count(q_tot)
                                )
                            } else {
                                format!(
                                    "🎞 Frames restantes : {} / {}  ({} traitées)",
                                    format_frame_count(rem),
                                    format_frame_count(tot),
                                    format_frame_count(done)
                                )
                            };
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(frame_summary)
                                    .size(11.5)
                                    .strong()
                                    .color(Palette::ACCENT),
                            );
                        }
                        ui.add_space(4.0);
                        ui.add(
                            egui::ProgressBar::new(overall)
                                .desired_height(5.0)
                                .fill(if self.auto_pause_gate.is_paused() {
                                    Palette::WARNING
                                } else {
                                    Palette::ACCENT
                                }),
                        );
                    }

                    if !self.is_running && !self.items.is_empty() {
                        if let Some(free_b) = get_free_disk_space_bytes(Path::new(&settings.output_dir)) {
                            if free_b < 2 * 1024 * 1024 * 1024 {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "⚠ Espace disque faible sur le dossier de sortie : {} libres",
                                        format_bytes(free_b)
                                    ))
                                    .size(11.5)
                                    .color(Palette::WARNING),
                                );
                            }
                        }
                    }

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        let has_done = self
                            .items
                            .iter()
                            .any(|i| matches!(i.status, ItemStatus::Done { .. }));
                        if has_done {
                            ui.checkbox(
                                &mut self.skip_completed,
                                "Ignorer les vidéos déjà terminées",
                            );
                            ui.add_space(10.0);
                        }
                        let mut eff_post = self.override_post_action.unwrap_or(settings.post_action);
                        ui.label(
                            RichText::new("À la fin :")
                                .size(11.5)
                                .color(Palette::TEXT_MUTED),
                        );
                        egui::ComboBox::from_id_salt("compress_quick_post_action")
                            .selected_text(eff_post.label())
                            .width(195.0)
                            .show_ui(ui, |ui| {
                                for act in [
                                    PostAction::DoNothing,
                                    PostAction::OpenFolder,
                                    PostAction::PlaySound,
                                    PostAction::SleepPc,
                                ] {
                                    if ui.selectable_value(&mut eff_post, act, act.label()).clicked() {
                                        self.override_post_action = Some(act);
                                    }
                                }
                            });
                    });

                    ui.add_space(8.0);

                    let any_paused = self
                        .items
                        .iter()
                        .any(|i| matches!(i.status, ItemStatus::Paused { .. }));

                    ui.horizontal(|ui| {
                        let can_start =
                            !self.is_running && !self.items.is_empty() && self.ffmpeg_ready;
                        ui.add_enabled_ui(can_start, |ui| {
                            let start_label = if any_paused {
                                "▶ Reprendre le rendu"
                            } else {
                                "🗜 Lancer la compression"
                            };
                            if AnimatedButton::primary(start_label)
                                .min_size(egui::vec2(175.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.start_compression(settings);
                            }
                        });

                        let can_preview = can_start
                            && self.selected_item_idx.is_some()
                            && !self.output_format.is_audio_only()
                            && !self.output_format.is_gif();
                        ui.add_enabled_ui(can_preview, |ui| {
                            if AnimatedButton::new("▶ Comparateur Avant / Après (Loupe)")
                                .min_size(egui::vec2(225.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.start_video_player_preview(settings);
                            }
                        });

                        if self.is_running {
                            let pausing = self.pause_flag.load(Ordering::SeqCst);
                            if !pausing {
                                if AnimatedButton::new("⏸ Pause")
                                    .bg(Color32::from_rgb(56, 44, 24), Color32::from_rgb(74, 58, 30))
                                    .stroke(Stroke::new(1.0_f32, Palette::WARNING))
                                    .min_size(egui::vec2(96.0, 32.0))
                                    .show(ui)
                                    .clicked()
                                {
                                    self.pause_compression();
                                }
                            } else if AnimatedButton::new("⏹ Couper net")
                                .bg(Color32::from_rgb(66, 48, 22), Color32::from_rgb(84, 62, 28))
                                .stroke(Stroke::new(1.0_f32, Palette::WARNING))
                                .min_size(egui::vec2(114.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.force_stop_keep_checkpoint();
                            }

                            if AnimatedButton::new("✕ Annuler")
                                .bg(Palette::DANGER_SOFT, Color32::from_rgb(68, 30, 30))
                                .stroke(Stroke::new(1.0_f32, Palette::DANGER))
                                .min_size(egui::vec2(94.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.cancel_compression();
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if AnimatedButton::new("Dossier sortie")
                                .bg(Palette::BG_ELEVATED, Color32::from_rgb(52, 52, 60))
                                .min_size(egui::vec2(125.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                let dir = PathBuf::from(&settings.output_dir);
                                let _ = std::fs::create_dir_all(&dir);
                                #[cfg(windows)]
                                {
                                    let _ = Command::new("explorer").arg(&dir).spawn();
                                }
                            }
                        });
                    });
                });
            });
    }

    fn render_comparator(&mut self, ui: &mut egui::Ui, settings: &AppSettings) {
        card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("🔍 Comparateur Avant / Après HD (Split + Loupe 1:1)")
                        .size(13.5)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(&self.player.status)
                        .size(11.5)
                        .color(Palette::ACCENT),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if AnimatedButton::subtle("Fermer").show(ui).clicked() {
                        self.player.close_and_clear();
                    }
                    let fs_label = if self.player.is_fullscreen {
                        "⛶ Fenêtré"
                    } else {
                        "⛶ Agrandir"
                    };
                    if AnimatedButton::subtle(fs_label).show(ui).clicked() {
                        self.player.is_fullscreen = !self.player.is_fullscreen;
                    }
                });
            });

            if let Some(enc_secs) = self.player.last_encode_secs {
                let est_txt = if let Some(item) =
                    self.selected_item_idx.and_then(|i| self.items.get(i))
                {
                    let warm_secs = (enc_secs - 0.35).max(enc_secs * 0.5) as f64;
                    let ratio = warm_secs / (self.player.duration_secs.max(0.5) as f64);
                    let est_total = (item.duration_secs * ratio) as f32;
                    format!(
                        "Extrait {:.1}s rendu en {:.2}s • Estimation vidéo complète (mesurée) : ~{}",
                        self.player.duration_secs,
                        enc_secs,
                        format_duration_short(est_total)
                    )
                } else {
                    format!("Rendu de l'aperçu en {:.2}s", enc_secs)
                };
                ui.label(RichText::new(est_txt).size(11.0).color(Palette::SUCCESS));
            }

            if let Some(err) = &self.player.last_error {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("⚠ {}", err))
                        .size(12.0)
                        .color(Palette::DANGER),
                );
            }

            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                let has_video = self.player.orig_texture().is_some();
                let has_native = self.player.native_orig_texture().is_some();

                if has_video {
                    if ui
                        .selectable_label(
                            !self.player.still_native_mode,
                            format!("🎬 Vidéo ({:.0} FPS)", self.player.fps),
                        )
                        .clicked()
                    {
                        self.player.still_native_mode = false;
                    }
                }
                if has_native {
                    let (nw, nh) = self.player.native_dims;
                    if ui
                        .selectable_label(
                            self.player.still_native_mode,
                            format!("🖼 Image native 1:1 ({}×{})", nw, nh),
                        )
                        .clicked()
                    {
                        self.player.still_native_mode = true;
                    }
                }

                ui.add_space(8.0);
                ui.label(
                    RichText::new("Zoom :")
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                );
                for z in [1.0_f32, 2.0, 3.0, 4.0, 6.0] {
                    let active = (self.player.zoom_level - z).abs() < 0.05;
                    if ui.selectable_label(active, format!("{}×", z as u32)).clicked() {
                        self.player.zoom_level = z;
                        if z <= 1.01 {
                            self.player.pan_uv = [0.5, 0.5];
                        }
                    }
                }

                if self.player.zoom_level > 1.05
                    && AnimatedButton::subtle("Centrer").show(ui).clicked()
                {
                    self.player.reset_zoom();
                }

                ui.add_space(8.0);
                ui.checkbox(&mut self.player.loupe_enabled, "🔍 Loupe survol");
                if self.player.loupe_enabled {
                    for lz in [2.0_f32, 3.0, 4.0, 6.0] {
                        let active = (self.player.loupe_zoom - lz).abs() < 0.05;
                        if ui.selectable_label(active, format!("{}×", lz as u32)).clicked() {
                            self.player.loupe_zoom = lz;
                        }
                    }
                }
            });

            if self.player.is_loading {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Encodage et synchronisation de l'aperçu...")
                            .size(12.0)
                            .color(Palette::TEXT_SECONDARY),
                    );
                });
            }

            ui.add_space(6.0);

            let use_native = self.player.still_native_mode
                || (self.player.orig_texture().is_none()
                    && self.player.native_orig_texture().is_some());

            let active_orig_id = if use_native {
                self.player.native_orig_texture().map(|t| t.id())
            } else {
                self.player.orig_texture().map(|t| t.id())
            };
            let active_comp_id = if use_native {
                self.player.native_comp_texture().map(|t| t.id())
            } else {
                self.player.comp_texture().map(|t| t.id())
            };

            let loupe_orig_id = self
                .player
                .native_orig_texture()
                .or_else(|| self.player.orig_texture())
                .map(|t| t.id());
            let loupe_comp_id = self
                .player
                .native_comp_texture()
                .or_else(|| self.player.comp_texture())
                .map(|t| t.id());

            let aspect = if self.player.native_dims.0 > 0 && self.player.native_dims.1 > 0 {
                (self.player.native_dims.1 as f32 / self.player.native_dims.0 as f32)
                    .clamp(0.35, 1.35)
            } else {
                9.0 / 16.0
            };

            let view_width = if self.player.is_fullscreen {
                ui.available_width().max(340.0)
            } else {
                (ui.available_width() - 32.0).clamp(340.0, 780.0)
            };
            let view_height = (view_width * aspect).min(560.0);

            ui.vertical_centered(|ui| {
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(view_width, view_height),
                    egui::Sense::click_and_drag(),
                );

                let primary_down = ui.ctx().input(|i| i.pointer.primary_down());
                let secondary_down = ui.ctx().input(|i| i.pointer.secondary_down());

                if (response.dragged() || response.clicked()) && primary_down {
                    if let Some(mpos) = response.interact_pointer_pos() {
                        self.player.split_position =
                            ((mpos.x - rect.min.x) / rect.width()).clamp(0.02, 0.98);
                        self.player.is_dragging_split = true;
                    }
                } else {
                    self.player.is_dragging_split = false;
                }

                if response.dragged() && secondary_down && self.player.zoom_level > 1.01 {
                    let delta = response.drag_delta();
                    let span = 1.0 / self.player.zoom_level;
                    self.player.pan_uv[0] -= (delta.x / rect.width()) * span;
                    self.player.pan_uv[1] -= (delta.y / rect.height()) * span;
                }

                let zoom = self.player.zoom_level.clamp(1.0, 6.0);
                let half_span = 0.5 / zoom;
                self.player.pan_uv[0] = self.player.pan_uv[0].clamp(half_span, 1.0 - half_span);
                self.player.pan_uv[1] = self.player.pan_uv[1].clamp(half_span, 1.0 - half_span);

                let uv_rect = egui::Rect::from_min_max(
                    egui::pos2(
                        self.player.pan_uv[0] - half_span,
                        self.player.pan_uv[1] - half_span,
                    ),
                    egui::pos2(
                        self.player.pan_uv[0] + half_span,
                        self.player.pan_uv[1] + half_span,
                    ),
                );

                if response.hovered() {
                    if secondary_down && zoom > 1.01 {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    } else {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }
                }

                ui.painter()
                    .rect_filled(rect, Rounding::same(4.0), Color32::from_rgb(10, 10, 12));

                let split_x = rect.min.x + rect.width() * self.player.split_position;
                let left_rect =
                    egui::Rect::from_min_max(rect.min, egui::pos2(split_x, rect.max.y));
                let right_rect =
                    egui::Rect::from_min_max(egui::pos2(split_x, rect.min.y), rect.max);

                if let Some(tex_id) = active_orig_id {
                    let p_left = ui.painter().with_clip_rect(left_rect);
                    p_left.image(tex_id, rect, uv_rect, Color32::WHITE);
                }
                if let Some(tex_id) = active_comp_id {
                    let p_right = ui.painter().with_clip_rect(right_rect);
                    p_right.image(tex_id, rect, uv_rect, Color32::WHITE);
                }

                let line_stroke = Stroke::new(2.5_f32, Palette::ACCENT);
                ui.painter().line_segment(
                    [egui::pos2(split_x, rect.min.y), egui::pos2(split_x, rect.max.y)],
                    line_stroke,
                );
                let center_handle = egui::pos2(split_x, rect.center().y);
                ui.painter()
                    .circle_filled(center_handle, 10.0, Palette::BG_SURFACE);
                ui.painter()
                    .circle_stroke(center_handle, 10.0, line_stroke);

                let badge_bg = Color32::from_black_alpha(170);
                let left_badge_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.min.x + 10.0, rect.min.y + 8.0),
                    egui::vec2(205.0, 22.0),
                );
                ui.painter()
                    .rect_filled(left_badge_rect, Rounding::same(4.0), badge_bg);
                ui.painter().text(
                    egui::pos2(left_badge_rect.min.x + 8.0, left_badge_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    &self.player.left_label,
                    egui::FontId::proportional(11.5),
                    Color32::WHITE,
                );

                let right_badge_w = 290.0_f32.min(rect.width() * 0.50);
                let right_badge_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.max.x - right_badge_w - 10.0, rect.min.y + 8.0),
                    egui::vec2(right_badge_w, 22.0),
                );
                ui.painter()
                    .rect_filled(right_badge_rect, Rounding::same(4.0), badge_bg);
                ui.painter().text(
                    egui::pos2(right_badge_rect.max.x - 8.0, right_badge_rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    &self.player.right_label,
                    egui::FontId::proportional(11.5),
                    Palette::ACCENT,
                );

                if self.player.loupe_enabled && response.hovered() && !self.player.is_dragging_split
                {
                    if let (Some(hover_pos), Some(l_orig), Some(l_comp)) =
                        (response.hover_pos(), loupe_orig_id, loupe_comp_id)
                    {
                        let rel_x = ((hover_pos.x - rect.min.x) / rect.width()).clamp(0.0, 1.0);
                        let rel_y = ((hover_pos.y - rect.min.y) / rect.height()).clamp(0.0, 1.0);
                        let tex_u = uv_rect.min.x + rel_x * uv_rect.width();
                        let tex_v = uv_rect.min.y + rel_y * uv_rect.height();

                        let loupe_w = 380.0_f32.min((rect.width() - 24.0).max(240.0));
                        let loupe_h = 220.0_f32.min((rect.height() - 24.0).max(150.0));
                        let header_h = 22.0_f32;

                        let mut lx = hover_pos.x + 20.0;
                        if lx + loupe_w > rect.max.x - 6.0 {
                            lx = hover_pos.x - loupe_w - 20.0;
                        }
                        lx = lx.clamp(rect.min.x + 6.0, (rect.max.x - loupe_w - 6.0).max(rect.min.x));

                        let mut ly = hover_pos.y - loupe_h - 14.0;
                        if ly < rect.min.y + 34.0 {
                            ly = hover_pos.y + 20.0;
                        }
                        ly = ly.clamp(rect.min.y + 6.0, (rect.max.y - loupe_h - 6.0).max(rect.min.y));

                        let box_rect =
                            egui::Rect::from_min_size(egui::pos2(lx, ly), egui::vec2(loupe_w, loupe_h));
                        let img_rect = egui::Rect::from_min_max(
                            egui::pos2(box_rect.min.x + 2.0, box_rect.min.y + header_h),
                            egui::pos2(box_rect.max.x - 2.0, box_rect.max.y - 2.0),
                        );

                        ui.painter().circle_stroke(
                            hover_pos,
                            6.0_f32,
                            Stroke::new(1.5_f32, Palette::ACCENT),
                        );
                        ui.painter().rect_filled(
                            box_rect,
                            Rounding::same(6.0),
                            Color32::from_rgba_unmultiplied(16, 16, 20, 242),
                        );

                        let half_w = (img_rect.width() * 0.5).max(1.0);
                        let loupe_zoom = self.player.loupe_zoom.clamp(2.0, 6.0);
                        let (tex_w, tex_h) = if self.player.native_dims.0 > 0
                            && self.player.native_dims.1 > 0
                        {
                            (
                                self.player.native_dims.0 as f32,
                                self.player.native_dims.1 as f32,
                            )
                        } else {
                            (self.player.width.max(640) as f32, self.player.height.max(360) as f32)
                        };
                        let uv_half_w = (0.5 * (half_w / (tex_w * loupe_zoom))).clamp(0.004, 0.25);
                        let uv_half_h =
                            (0.5 * (img_rect.height() / (tex_h * loupe_zoom))).clamp(0.004, 0.25);

                        let cu = tex_u.clamp(uv_half_w, (1.0 - uv_half_w).max(uv_half_w));
                        let cv = tex_v.clamp(uv_half_h, (1.0 - uv_half_h).max(uv_half_h));

                        let patch_uv = egui::Rect::from_min_max(
                            egui::pos2((cu - uv_half_w).max(0.0), (cv - uv_half_h).max(0.0)),
                            egui::pos2((cu + uv_half_w).min(1.0), (cv + uv_half_h).min(1.0)),
                        );

                        let mid_x = img_rect.center().x;
                        let loupe_left = egui::Rect::from_min_max(
                            img_rect.min,
                            egui::pos2(mid_x - 1.0, img_rect.max.y),
                        );
                        let loupe_right = egui::Rect::from_min_max(
                            egui::pos2(mid_x + 1.0, img_rect.min.y),
                            img_rect.max,
                        );

                        ui.painter()
                            .image(l_orig, loupe_left, patch_uv, Color32::WHITE);
                        ui.painter()
                            .image(l_comp, loupe_right, patch_uv, Color32::WHITE);

                        ui.painter().line_segment(
                            [egui::pos2(mid_x, img_rect.min.y), egui::pos2(mid_x, img_rect.max.y)],
                            Stroke::new(2.0_f32, Palette::ACCENT),
                        );
                        ui.painter().rect_stroke(
                            box_rect,
                            Rounding::same(6.0),
                            Stroke::new(1.5_f32, Palette::ACCENT),
                        );

                        let res_hint = if self.player.native_dims.0 > 0 {
                            format!(
                                "LOUPE {}× ({}×{})",
                                loupe_zoom as u32,
                                self.player.native_dims.0,
                                self.player.native_dims.1
                            )
                        } else {
                            format!("LOUPE {}×", loupe_zoom as u32)
                        };
                        ui.painter().text(
                            egui::pos2(box_rect.min.x + 8.0, box_rect.min.y + header_h * 0.5),
                            egui::Align2::LEFT_CENTER,
                            "AVANT",
                            egui::FontId::proportional(10.5),
                            Palette::TEXT_SECONDARY,
                        );
                        ui.painter().text(
                            egui::pos2(box_rect.center().x, box_rect.min.y + header_h * 0.5),
                            egui::Align2::CENTER_CENTER,
                            res_hint,
                            egui::FontId::proportional(10.5),
                            Color32::WHITE,
                        );
                        ui.painter().text(
                            egui::pos2(box_rect.max.x - 8.0, box_rect.min.y + header_h * 0.5),
                            egui::Align2::RIGHT_CENTER,
                            "APRÈS",
                            egui::FontId::proportional(10.5),
                            Palette::ACCENT,
                        );
                    }
                }
            });

            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                if self.player.is_playing {
                    let play_icon = if self.player.is_paused() {
                        "▶ Reprendre"
                    } else {
                        "⏸ Pause"
                    };
                    if AnimatedButton::new(play_icon)
                        .min_size(egui::vec2(95.0, 26.0))
                        .show(ui)
                        .clicked()
                    {
                        self.player.toggle_pause();
                    }
                }

                if AnimatedButton::subtle("⏪ -2s")
                    .min_size(egui::vec2(54.0, 26.0))
                    .show(ui)
                    .clicked()
                {
                    self.player.seek_relative(-2.0);
                }
                if AnimatedButton::subtle("⏩ +2s")
                    .min_size(egui::vec2(54.0, 26.0))
                    .show(ui)
                    .clicked()
                {
                    self.player.seek_relative(2.0);
                }

                if AnimatedButton::new("🔄 Recalculer")
                    .min_size(egui::vec2(110.0, 26.0))
                    .show(ui)
                    .clicked()
                {
                    self.start_video_player_preview(settings);
                }

                ui.label(
                    RichText::new(
                        "Clic gauche = barre • Clic droit (zoomé) = déplacer • Survol = Loupe 1:1",
                    )
                    .size(11.0)
                    .color(Palette::TEXT_MUTED),
                );
            });
        });
    }

    pub fn overall_progress(&self) -> f32 {
        self.compute_overall_progress()
    }

    fn compute_overall_progress(&self) -> f32 {
        if self.items.is_empty() {
            return 0.0;
        }
        let sum: f32 = self
            .items
            .iter()
            .map(|item| match &item.status {
                ItemStatus::Pending | ItemStatus::Cancelled | ItemStatus::Failed(_) => 0.0,
                ItemStatus::Paused { progress, .. }
                | ItemStatus::Compressing { progress, .. } => *progress,
                ItemStatus::Done { .. } => 1.0,
            })
            .sum();
        (sum / self.items.len() as f32).clamp(0.0, 1.0)
    }

    fn pause_compression(&mut self) {
        self.pause_flag.store(true, Ordering::SeqCst);
        self.global_status =
            "⏸ Mise en pause après le segment en cours (cliquez Couper net pour arrêt immédiat)..."
                .to_string();
    }

    fn force_stop_keep_checkpoint(&mut self) {
        self.pause_flag.store(true, Ordering::SeqCst);
        self.force_stop_flag.store(true, Ordering::SeqCst);
        self.auto_pause_gate.wake_and_resume_all();
        if let Ok(guard) = self.active_pids.lock() {
            for &pid in guard.iter() {
                kill_pid(pid);
            }
        }
        self.global_status = "⏸ Arrêt immédiat — sauvegarde des segments validés...".to_string();
    }

    fn cancel_compression(&mut self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.force_stop_flag.store(true, Ordering::SeqCst);
        self.auto_pause_gate.wake_and_resume_all();
        if let Ok(guard) = self.active_pids.lock() {
            for &pid in guard.iter() {
                kill_pid(pid);
            }
        }
        self.global_status = "Annulation en cours...".to_string();
    }

    fn start_video_player_preview(&mut self, settings: &AppSettings) {
        let Some(idx) = self.selected_item_idx else {
            return;
        };
        let Some(item) = self.items.get(idx) else {
            return;
        };

        let ffmpeg_bin = settings.resolve_ffmpeg();
        let (eff_start, eff_dur) = Self::item_effective_window(item);
        let preview_duration = 3.5_f64.min(eff_dur.max(0.5));
        let half_offset = ((eff_dur - preview_duration) * 0.5).max(0.0);
        let mid_point = (eff_start + half_offset).max(0.0);

        let scale = self.resolution.ffmpeg_scale().or_else(|| {
            if self.aspect_crop != AspectRatioCrop::Original {
                Some("scale=trunc(iw/2)*2:trunc(ih/2)*2")
            } else {
                None
            }
        });
        let crop = self.aspect_crop.filter();

        // Calcul exact du débit réel si mode Taille Cible
        let effective_audio_kbps = if self.keep_audio && item.has_audio {
            self.audio_bitrate_kbps as u64
        } else {
            0
        };
        let total_d = if eff_dur > 0.1 { eff_dur } else { 10.0 };
        let video_kbps = if self.mode == CompressMode::TargetSize {
            let target_bits = (self.target_mb * 1024.0 * 1024.0 * 8.0) * 0.94;
            let total_kbps = (target_bits / total_d / 1000.0).max(60.0) as u64;
            if effective_audio_kbps > 0 && total_kbps > effective_audio_kbps + 64 {
                total_kbps - effective_audio_kbps
            } else if effective_audio_kbps > 0 {
                total_kbps.saturating_sub(48).max(40)
            } else {
                total_kbps.max(40)
            }
        } else {
            0
        };

        let encoder = self.current_encoder();

        let mut actual_encoder_args = Vec::new();
        apply_encoder_args(
            &mut actual_encoder_args,
            &encoder,
            self.mode,
            video_kbps,
            self.crf,
            None,
        );

        let (tw, th) = self.target_dims_for(item);
        let left_label = if item.width > 0 && item.height > 0 {
            format!("ORIGINAL ({}×{})", item.width, item.height)
        } else {
            "ORIGINAL".to_string()
        };
        let right_label = match self.mode {
            CompressMode::TargetSize => {
                format!("COMPRESSÉ ({}×{} • ~{} kbps)", tw, th, video_kbps)
            }
            CompressMode::QualityCrf => format!("COMPRESSÉ ({}×{} • CRF {})", tw, th, self.crf),
        };
        self.player.status = format!("{}×{} • {} • {}", tw, th, right_label, encoder.label());

        self.player.play_synchronized_preview_with_meta(
            &ffmpeg_bin,
            &item.path,
            mid_point,
            preview_duration,
            tw as usize,
            th as usize,
            scale,
            crop,
            actual_encoder_args,
            left_label,
            right_label,
        );
    }

    fn start_compression(&mut self, settings: &AppSettings) {
        let output_dir = PathBuf::from(&settings.output_dir);
        let _ = std::fs::create_dir_all(&output_dir);
        let skip_completed = self.skip_completed;
        for item in &mut self.items {
            if skip_completed && matches!(item.status, ItemStatus::Done { .. }) {
                continue;
            }
            if !matches!(item.status, ItemStatus::Paused { .. }) {
                item.status = ItemStatus::Pending;
            }
        }
        self.is_running = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.pause_flag.store(false, Ordering::SeqCst);
        self.force_stop_flag.store(false, Ordering::SeqCst);
        self.auto_pause_gate.wake_and_resume_all();
        self.global_status = "Démarrage du moteur d'encodage...".to_string();
        self.save_session();

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        let items = self.items.clone();
        let format = self.output_format;
        let active_preset = self.active_preset;
        let mode = self.mode;
        let target_mb = self.target_mb;
        let crf = self.crf;
        let resolution = self.resolution;
        let fps_limit = self.fps_limit;
        let aspect_crop = self.aspect_crop;
        let two_pass = self.two_pass;
        let keep_audio = self.keep_audio;
        let audio_bitrate_kbps = self.audio_bitrate_kbps;
        let normalize_audio = self.normalize_audio;
        let downmix_stereo = self.downmix_stereo;
        let remove_metadata = self.remove_metadata;
        let show_live_render_view = self.show_live_render_view;

        let encoder = self.current_encoder();

        let cancel_flag = Arc::clone(&self.cancel_flag);
        let pause_flag = Arc::clone(&self.pause_flag);
        let force_stop_flag = Arc::clone(&self.force_stop_flag);
        let active_pids = Arc::clone(&self.active_pids);
        let auto_pause_gate = Arc::clone(&self.auto_pause_gate);
        let ffmpeg_bin = settings.resolve_ffmpeg();
        let ffprobe_bin = settings.resolve_ffprobe();
        let cpu_priority = settings.cpu_priority;

        thread::spawn(move || {
            for (idx, item) in items.iter().enumerate() {
                if skip_completed && matches!(item.status, ItemStatus::Done { .. }) {
                    continue;
                }
                auto_pause_gate.wait_if_paused(&cancel_flag, &force_stop_flag);
                if cancel_flag.load(Ordering::SeqCst) {
                    let _ = tx.send(WorkerEvent::ItemCancelled { index: idx });
                    continue;
                }
                if pause_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
                    break;
                }

                let start_item_time = Instant::now();
                let paused_baseline = auto_pause_gate.total_paused_duration();
                let stem = item
                    .path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "video".to_string());
                let out_filename = format!("{}_compressed.{}", stem, format.extension());
                let out_path = output_dir.join(out_filename);

                let (effective_start, effective_duration) = VideoCompressorState::item_effective_window(item);
                let src_fps = if item.fps.is_finite() && item.fps >= 1.0 {
                    item.fps
                } else {
                    30.0
                };
                let untrimmed = effective_start <= 0.05 && item.trim_end_secs <= 0.0;
                let total_src_frames = if untrimmed {
                    item.nb_frames
                        .unwrap_or_else(|| (effective_duration * src_fps).round().max(1.0) as u64)
                } else {
                    (effective_duration * src_fps).round().max(1.0) as u64
                };
                let out_fps = fps_limit.val().map(|f| f as f64).unwrap_or(src_fps);
                let total_out_frames = if fps_limit.val().is_none() {
                    total_src_frames
                } else {
                    (effective_duration * out_fps).round().max(1.0) as u64
                };

                let snap = CompressJobConfigSnapshot {
                    output_format: format,
                    active_preset,
                    mode,
                    target_mb,
                    crf,
                    resolution,
                    fps_limit,
                    aspect_crop,
                    two_pass,
                    keep_audio,
                    audio_bitrate_kbps,
                    normalize_audio,
                    downmix_stereo,
                    remove_metadata,
                    encoder,
                    trim_start_secs: item.trim_start_secs,
                    trim_end_secs: item.trim_end_secs,
                };
                let sig = compress_pipeline_signature(&snap);
                let job_id = compute_job_id("compressor", &item.path, item.size_bytes, &out_path, &sig);
                let cp_dir = checkpoint_dir_for(&output_dir, &job_id);
                let mut checkpoint = load_and_validate_checkpoint(&cp_dir).unwrap_or_else(|| {
                    RenderCheckpoint {
                        version: CHECKPOINT_VERSION,
                        module: "compressor".to_string(),
                        job_id: job_id.clone(),
                        pipeline_signature: sig.clone(),
                        input_path: item.path.clone(),
                        input_name: item.name.clone(),
                        input_size_bytes: item.size_bytes,
                        output_path: out_path.clone(),
                        total_src_frames,
                        total_out_frames,
                        committed_src_frames: 0,
                        committed_out_frames: 0,
                        elapsed_took_secs: 0.0,
                        updated_unix_secs: now_unix_secs(),
                        segments: Vec::new(),
                        pass1_done: false,
                        config_json: serde_json::to_value(&snap).unwrap_or(serde_json::Value::Null),
                    }
                });
                checkpoint.total_src_frames = total_src_frames;
                checkpoint.total_out_frames = total_out_frames;
                checkpoint.config_json = serde_json::to_value(&snap).unwrap_or(serde_json::Value::Null);
                let _ = save_json_atomic(&checkpoint_file_path(&cp_dir), &checkpoint);

                let init_done = checkpoint.committed_out_frames.min(total_out_frames);
                let _ = tx.send(WorkerEvent::ItemProgress {
                    index: idx,
                    progress: checkpoint.progress_ratio(),
                    done_frames: init_done,
                    total_frames: total_out_frames,
                    current_fps: 0.0,
                    eta_secs: 0.0,
                });

                let prior_elapsed = checkpoint.elapsed_took_secs;

                let res = run_compress_item(
                    idx,
                    item,
                    &out_path,
                    format,
                    mode,
                    target_mb,
                    crf,
                    resolution,
                    fps_limit,
                    aspect_crop,
                    two_pass,
                    keep_audio,
                    audio_bitrate_kbps,
                    normalize_audio,
                    downmix_stereo,
                    remove_metadata,
                    show_live_render_view,
                    &encoder,
                    effective_start,
                    effective_duration,
                    &ffmpeg_bin,
                    &ffprobe_bin,
                    cpu_priority,
                    &cp_dir,
                    &mut checkpoint,
                    &cancel_flag,
                    &pause_flag,
                    &force_stop_flag,
                    &active_pids,
                    &auto_pause_gate,
                    &tx,
                    start_item_time,
                    paused_baseline,
                );

                match res {
                    Ok(CompressOutcome::Completed) => {
                        let new_size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
                        let active_secs = auto_pause_gate
                            .active_elapsed(start_item_time, paused_baseline)
                            .as_secs_f32();
                        let took_secs = prior_elapsed + active_secs;
                        let _ = tx.send(WorkerEvent::ItemDone {
                            index: idx,
                            output_path: out_path,
                            new_size_bytes: new_size,
                            duration_took_secs: took_secs,
                        });
                    }
                    Ok(CompressOutcome::Paused {
                        done_frames,
                        total_frames,
                        progress,
                    }) => {
                        let _ = tx.send(WorkerEvent::ItemPaused {
                            index: idx,
                            progress,
                            done_frames,
                            total_frames,
                        });
                        break;
                    }
                    Ok(CompressOutcome::Cancelled) => {
                        remove_checkpoint_dir(&cp_dir);
                        let _ = tx.send(WorkerEvent::ItemCancelled { index: idx });
                    }
                    Err(err) => {
                        if checkpoint.segments.is_empty() && !checkpoint.pass1_done {
                            remove_checkpoint_dir(&cp_dir);
                        }
                        let _ = tx.send(WorkerEvent::ItemFailed {
                            index: idx,
                            error: err,
                        });
                    }
                }
            }

            let cancelled = cancel_flag.load(Ordering::SeqCst);
            let paused = !cancelled && pause_flag.load(Ordering::SeqCst);
            let _ = tx.send(WorkerEvent::AllFinished { cancelled, paused });
        });
    }
}

fn compress_pipeline_signature(cfg: &CompressJobConfigSnapshot) -> String {
    format!(
        "{:?}|{:?}|{:.2}|crf={}|{:?}|{:?}|{:?}|2p={}|ka={}|ab={}|na={}|ds={}|rm={}|{:?}|trim={:.2}:{:.2}",
        cfg.output_format,
        cfg.mode,
        cfg.target_mb,
        cfg.crf,
        cfg.resolution,
        cfg.fps_limit,
        cfg.aspect_crop,
        cfg.two_pass,
        cfg.keep_audio,
        cfg.audio_bitrate_kbps,
        cfg.normalize_audio,
        cfg.downmix_stereo,
        cfg.remove_metadata,
        cfg.encoder,
        cfg.trim_start_secs,
        cfg.trim_end_secs
    )
}

#[allow(clippy::too_many_arguments)]
fn run_compress_item(
    idx: usize,
    item: &VideoItem,
    out_path: &Path,
    format: OutputFormat,
    mode: CompressMode,
    target_mb: f64,
    crf: u32,
    resolution: ResolutionLimit,
    fps_limit: FpsLimit,
    aspect_crop: AspectRatioCrop,
    two_pass: bool,
    keep_audio: bool,
    audio_bitrate_kbps: u32,
    normalize_audio: bool,
    downmix_stereo: bool,
    remove_metadata: bool,
    show_live_render_view: bool,
    encoder: &EncoderKind,
    effective_start: f64,
    effective_duration: f64,
    ffmpeg_bin: &str,
    ffprobe_bin: &str,
    cpu_priority: CpuPriority,
    cp_dir: &Path,
    checkpoint: &mut RenderCheckpoint,
    cancel_flag: &Arc<AtomicBool>,
    pause_flag: &Arc<AtomicBool>,
    force_stop_flag: &Arc<AtomicBool>,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: &Arc<AutoPauseGate>,
    tx: &mpsc::Sender<WorkerEvent>,
    start_item_time: Instant,
    paused_baseline: Duration,
) -> Result<CompressOutcome, String> {
    std::fs::create_dir_all(cp_dir).map_err(|e| format!("Création dossier reprise: {}", e))?;
    cleanup_part_files(cp_dir);

    let src_fps = if item.fps.is_finite() && item.fps >= 1.0 {
        item.fps
    } else {
        30.0
    };
    let out_fps = fps_limit.val().map(|f| f as f64).unwrap_or(src_fps);
    let total_out_frames = checkpoint.total_out_frames.max(1);
    let prior_elapsed = checkpoint.elapsed_took_secs;

    let mut vfilters = Vec::new();
    if let Some(crop) = aspect_crop.filter() {
        vfilters.push(crop.to_string());
    }
    if let Some(scale) = resolution.ffmpeg_scale() {
        vfilters.push(scale.to_string());
    } else if aspect_crop != AspectRatioCrop::Original && !format.is_gif() {
        vfilters.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string());
    }
    if let Some(fps) = fps_limit.val() {
        vfilters.push(format!("fps={}", fps));
    }
    if format.is_gif() {
        vfilters.push(
            "split[s0][s1];[s0]palettegen=max_colors=128[p];[s1][p]paletteuse=dither=bayer"
                .to_string(),
        );
    }
    let filter_str = if !vfilters.is_empty() {
        Some(vfilters.join(","))
    } else {
        None
    };

    let effective_audio_kbps: u64 =
        if (keep_audio || format.is_audio_only()) && item.has_audio && !format.is_gif() {
            audio_bitrate_kbps as u64
        } else {
            0
        };

    let video_kbps = if mode == CompressMode::TargetSize && !format.is_audio_only() {
        let target_bits = (target_mb * 1024.0 * 1024.0 * 8.0) * 0.94;
        let total_kbps = (target_bits / effective_duration / 1000.0).max(60.0) as u64;
        if effective_audio_kbps > 0 && total_kbps > effective_audio_kbps + 64 {
            total_kbps - effective_audio_kbps
        } else if effective_audio_kbps > 0 {
            total_kbps.saturating_sub(48).max(40)
        } else {
            total_kbps.max(40)
        }
    } else {
        0
    };

    let mut active_codec = resolve_effective_encoder_for_format(encoder, format);
    let (seg_ext, seg_muxer) = segment_container_spec(format);
    let is_cpu_two_pass = matches!(
        active_codec,
        EffectiveCodec::HardwareOrStandard(EncoderKind::CpuX264 | EncoderKind::CpuX265)
    );
    let do_two_pass = mode == CompressMode::TargetSize
        && two_pass
        && is_cpu_two_pass
        && !format.is_audio_only()
        && !format.is_gif();

    let use_segmented = !format.is_audio_only()
        && !format.is_gif()
        && (!do_two_pass || effective_duration > 90.0);

    // Cas 1 : Segmentation atomique crash-resumable (1-passe ou 2-passes CPU sur vidéo longue > 90s)
    if use_segmented {
        let seg_secs: f64 = if do_two_pass {
            45.0
        } else if active_codec.is_slow_cpu() {
            12.0
        } else {
            20.0
        };
        let (min_frames, max_frames) = if seg_secs >= 40.0 {
            (480.0, 2400.0)
        } else if seg_secs <= 15.0 {
            (180.0, 720.0)
        } else {
            (300.0, 1200.0)
        };

        let pts = probe_video_frame_pts(&item.path, ffprobe_bin);
        let mut chunks: Vec<(f64, Option<f64>, u64, f64)> = Vec::new();
        if !pts.is_empty() {
            let start_idx = if effective_start > 0.05 {
                pts.partition_point(|&p| p < effective_start - 0.0005)
            } else {
                0
            };
            let end_idx = if item.trim_end_secs > 0.0 {
                pts.partition_point(|&p| p <= item.trim_end_secs + 0.0005)
                    .max(start_idx.saturating_add(1))
                    .min(pts.len())
            } else {
                pts.len()
            };
            let seg_src_frames = (seg_secs * src_fps).round().clamp(min_frames, max_frames) as usize;
            let mut cur = start_idx;
            while cur < end_idx {
                let next = (cur + seg_src_frames).min(end_idx);
                let ss = compute_frame_boundary_seek(&pts, cur, src_fps, effective_start);
                let dur_opt = if next < end_idx {
                    if fps_limit.val().is_none() {
                        let next_ss = compute_frame_boundary_seek(&pts, next, src_fps, effective_start);
                        Some((next_ss - ss).max(0.05))
                    } else {
                        Some((pts[next] - pts[cur]).max(0.05))
                    }
                } else if item.trim_end_secs > 0.0 {
                    Some((item.trim_end_secs - ss).max(0.05))
                } else {
                    None
                };
                let approx_dur = dur_opt.unwrap_or_else(|| ((next - cur) as f64 / src_fps).max(0.1));
                chunks.push((ss, dur_opt, (next - cur) as u64, approx_dur));
                cur = next;
            }
        } else {
            let mut t = effective_start;
            let end_t = effective_start + effective_duration;
            while t < end_t - 0.05 {
                let rem = (end_t - t).max(0.05);
                let seg_d = rem.min(seg_secs);
                let is_tail = t + seg_d >= end_t - 0.05;
                let dur_opt = if is_tail && item.trim_end_secs <= 0.0 {
                    None
                } else {
                    Some(seg_d)
                };
                let src_f = (seg_d * src_fps).round().max(1.0) as u64;
                chunks.push((t, dur_opt, src_f, seg_d));
                t += seg_d;
            }
            if chunks.is_empty() {
                chunks.push((
                    effective_start,
                    if item.trim_end_secs > 0.0 {
                        Some(effective_duration)
                    } else {
                        None
                    },
                    checkpoint.total_src_frames.max(1),
                    effective_duration,
                ));
            }
        }

        let start_seg_idx = checkpoint.segments.len();
        let initial_committed_out = checkpoint.committed_out_frames;

        for (seg_idx, (c_ss, c_dur_opt, c_src_frames, c_approx_dur)) in chunks.into_iter().enumerate() {
            if seg_idx < start_seg_idx {
                continue;
            }
            auto_pause_gate.wait_if_paused(cancel_flag, force_stop_flag);
            if cancel_flag.load(Ordering::SeqCst) {
                return Ok(CompressOutcome::Cancelled);
            }
            if pause_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
                return Ok(CompressOutcome::Paused {
                    done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                    total_frames: total_out_frames,
                    progress: checkpoint.progress_ratio(),
                });
            }

            let seg_filename = format!("seg_{:05}.{}", seg_idx, seg_ext);
            let seg_part_path = cp_dir.join(format!("{}.part", seg_filename));
            let seg_final_path = cp_dir.join(&seg_filename);
            let seg_passlog = cp_dir.join(format!("ffmpeg2pass_seg_{:05}", seg_idx));
            let seg_est_out = (c_approx_dur * out_fps).round().max(1.0) as u64;
            let base_done = checkpoint.committed_out_frames;

            let mut attempt = 0_u8;
            let parsed_frames: u64 = loop {
                attempt += 1;
                let _ = std::fs::remove_file(&seg_part_path);

                let run_result = if do_two_pass {
                    // Passe 1 du segment -> fichier log dédié dans cp_dir
                    let mut args_p1: Vec<String> = vec!["-y".into(), "-hide_banner".into()];
                    if c_ss > 0.001 {
                        args_p1.extend(["-ss".into(), format!("{:.6}", c_ss)]);
                    }
                    args_p1.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
                    if let Some(d) = c_dur_opt {
                        args_p1.extend(["-t".into(), format!("{:.6}", d)]);
                    }
                    if let Some(ref vf) = filter_str {
                        args_p1.extend(["-vf".into(), vf.clone()]);
                    }
                    args_p1.extend(["-map".into(), "0:v:0".into(), "-an".into()]);
                    apply_encoder_args_for_format(
                        &mut args_p1,
                        active_codec,
                        mode,
                        video_kbps,
                        crf,
                        Some(1),
                    );
                    args_p1.extend([
                        "-passlogfile".into(),
                        seg_passlog.to_string_lossy().to_string(),
                        "-progress".into(),
                        "pipe:1".into(),
                        "-nostats".into(),
                    ]);
                    #[cfg(windows)]
                    args_p1.extend(["-f".into(), "null".into(), "NUL".into()]);
                    #[cfg(not(windows))]
                    args_p1.extend(["-f".into(), "null".into(), "/dev/null".into()]);

                    let (p1_ok, p1_err, _) = spawn_and_run_compress_ffmpeg(
                        ffmpeg_bin,
                        &args_p1,
                        cpu_priority,
                        idx,
                        base_done,
                        initial_committed_out,
                        total_out_frames,
                        out_fps,
                        CompressProgressMode::SegmentTwoPassPass1 { seg_est_out },
                        false,
                        start_item_time,
                        paused_baseline,
                        active_pids,
                        auto_pause_gate,
                        cancel_flag,
                        force_stop_flag,
                        tx,
                    )?;
                    if cancel_flag.load(Ordering::SeqCst) {
                        cleanup_segment_passlogs(cp_dir, seg_idx);
                        return Ok(CompressOutcome::Cancelled);
                    }
                    if force_stop_flag.load(Ordering::SeqCst) {
                        cleanup_segment_passlogs(cp_dir, seg_idx);
                        return Ok(CompressOutcome::Paused {
                            done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                            total_frames: total_out_frames,
                            progress: checkpoint.progress_ratio(),
                        });
                    }
                    if !p1_ok {
                        Err(if !p1_err.is_empty() {
                            p1_err
                        } else {
                            "Échec passe 1 du segment FFmpeg".into()
                        })
                    } else {
                        auto_pause_gate.wait_if_paused(cancel_flag, force_stop_flag);
                        if cancel_flag.load(Ordering::SeqCst) {
                            cleanup_segment_passlogs(cp_dir, seg_idx);
                            return Ok(CompressOutcome::Cancelled);
                        }
                        if force_stop_flag.load(Ordering::SeqCst) {
                            cleanup_segment_passlogs(cp_dir, seg_idx);
                            return Ok(CompressOutcome::Paused {
                                done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                                total_frames: total_out_frames,
                                progress: checkpoint.progress_ratio(),
                            });
                        }

                        // Passe 2 du segment -> seg_part_path
                        let mut args_p2: Vec<String> = vec!["-y".into(), "-hide_banner".into()];
                        if c_ss > 0.001 {
                            args_p2.extend(["-ss".into(), format!("{:.6}", c_ss)]);
                        }
                        args_p2.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
                        if let Some(d) = c_dur_opt {
                            args_p2.extend(["-t".into(), format!("{:.6}", d)]);
                        }
                        append_segment_filter_and_codec_args(
                            &mut args_p2,
                            filter_str.as_deref(),
                            show_live_render_view,
                            active_codec,
                            mode,
                            video_kbps,
                            crf,
                            Some(2),
                            Some(&seg_passlog),
                            seg_muxer,
                            &seg_part_path,
                        );
                        let (p2_ok, p2_err, p2_frames) = spawn_and_run_compress_ffmpeg(
                            ffmpeg_bin,
                            &args_p2,
                            cpu_priority,
                            idx,
                            base_done,
                            initial_committed_out,
                            total_out_frames,
                            out_fps,
                            CompressProgressMode::SegmentTwoPassPass2 { seg_est_out },
                            show_live_render_view,
                            start_item_time,
                            paused_baseline,
                            active_pids,
                            auto_pause_gate,
                            cancel_flag,
                            force_stop_flag,
                            tx,
                        )?;
                        let part_valid = p2_ok
                            && std::fs::metadata(&seg_part_path)
                                .map(|m| m.is_file() && m.len() > 256)
                                .unwrap_or(false);
                        if part_valid {
                            Ok(p2_frames)
                        } else {
                            Err(if !p2_err.is_empty() {
                                p2_err
                            } else {
                                "Échec passe 2 du segment FFmpeg".into()
                            })
                        }
                    }
                } else {
                    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into()];
                    if c_ss > 0.001 {
                        args.extend(["-ss".into(), format!("{:.6}", c_ss)]);
                    }
                    args.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
                    if let Some(d) = c_dur_opt {
                        args.extend(["-t".into(), format!("{:.6}", d)]);
                    }
                    append_segment_filter_and_codec_args(
                        &mut args,
                        filter_str.as_deref(),
                        show_live_render_view,
                        active_codec,
                        mode,
                        video_kbps,
                        crf,
                        None,
                        None,
                        seg_muxer,
                        &seg_part_path,
                    );
                    let (ok, err_line, sf) = spawn_and_run_compress_ffmpeg(
                        ffmpeg_bin,
                        &args,
                        cpu_priority,
                        idx,
                        base_done,
                        initial_committed_out,
                        total_out_frames,
                        out_fps,
                        CompressProgressMode::Cumulative,
                        show_live_render_view,
                        start_item_time,
                        paused_baseline,
                        active_pids,
                        auto_pause_gate,
                        cancel_flag,
                        force_stop_flag,
                        tx,
                    )?;
                    let part_valid = ok
                        && std::fs::metadata(&seg_part_path)
                            .map(|m| m.is_file() && m.len() > 256)
                            .unwrap_or(false);
                    if part_valid {
                        Ok(sf)
                    } else {
                        Err(if !err_line.is_empty() {
                            err_line
                        } else {
                            "Échec du processus d'encodage FFmpeg".into()
                        })
                    }
                };

                if cancel_flag.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&seg_part_path);
                    cleanup_segment_passlogs(cp_dir, seg_idx);
                    return Ok(CompressOutcome::Cancelled);
                }
                if force_stop_flag.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&seg_part_path);
                    cleanup_segment_passlogs(cp_dir, seg_idx);
                    return Ok(CompressOutcome::Paused {
                        done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                        total_frames: total_out_frames,
                        progress: checkpoint.progress_ratio(),
                    });
                }

                match run_result {
                    Ok(sf) => {
                        cleanup_segment_passlogs(cp_dir, seg_idx);
                        break sf;
                    }
                    Err(err_msg) => {
                        let _ = std::fs::remove_file(&seg_part_path);
                        cleanup_segment_passlogs(cp_dir, seg_idx);
                        if attempt >= 2 {
                            return Err(err_msg);
                        }
                        if seg_idx == 0 && checkpoint.segments.is_empty() && active_codec.is_gpu() {
                            active_codec = active_codec.cpu_fallback(format);
                        } else {
                            thread::sleep(Duration::from_millis(400));
                        }
                        if cancel_flag.load(Ordering::SeqCst) {
                            return Ok(CompressOutcome::Cancelled);
                        }
                        if force_stop_flag.load(Ordering::SeqCst) {
                            return Ok(CompressOutcome::Paused {
                                done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                                total_frames: total_out_frames,
                                progress: checkpoint.progress_ratio(),
                            });
                        }
                    }
                }
            };

            std::fs::rename(&seg_part_path, &seg_final_path)
                .map_err(|e| format!("Validation segment: {}", e))?;

            let out_f = parsed_frames.max(seg_est_out);
            checkpoint.segments.push(CompletedSegment {
                filename: seg_filename,
                src_frames: c_src_frames,
                out_frames: out_f,
                seg_duration_secs: c_approx_dur,
            });
            checkpoint.committed_src_frames += c_src_frames;
            checkpoint.committed_out_frames += out_f;
            checkpoint.elapsed_took_secs = prior_elapsed
                + auto_pause_gate
                    .active_elapsed(start_item_time, paused_baseline)
                    .as_secs_f32();
            checkpoint.updated_unix_secs = now_unix_secs();
            let _ = save_json_atomic(&checkpoint_file_path(cp_dir), checkpoint);

            if pause_flag.load(Ordering::SeqCst) {
                return Ok(CompressOutcome::Paused {
                    done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                    total_frames: total_out_frames,
                    progress: checkpoint.progress_ratio(),
                });
            }
        }

        let audio_opts = AudioMuxOptions {
            keep_audio,
            has_audio: item.has_audio,
            audio_codec: item.audio_codec.as_deref(),
            audio_bitrate_kbps,
            normalize_audio,
            downmix_stereo,
            remove_metadata,
            effective_start,
            effective_duration,
            has_trim_end: item.trim_end_secs > 0.0,
        };
        concat_segments_and_mux_audio(
            ffmpeg_bin,
            cp_dir,
            &checkpoint.segments,
            &item.path,
            out_path,
            format.extension(),
            &audio_opts,
            cpu_priority,
        )?;
        remove_checkpoint_dir(cp_dir);
        return Ok(CompressOutcome::Completed);
    }

    // Cas 2 : 2-passes CPU court (<= 90s) ou GIF / Audio-only (écriture atomique)
    let passlog_prefix = cp_dir.join("ffmpeg2pass");
    let passes = if do_two_pass { 2 } else { 1 };
    let start_pass = if do_two_pass && checkpoint.pass1_done {
        2
    } else {
        1
    };
    let tmp_out = cp_dir.join(format!("final_mux.{}", format.extension()));
    let _ = std::fs::remove_file(&tmp_out);

    for pass_num in start_pass..=passes {
        auto_pause_gate.wait_if_paused(cancel_flag, force_stop_flag);
        if cancel_flag.load(Ordering::SeqCst) {
            return Ok(CompressOutcome::Cancelled);
        }
        if pause_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
            return Ok(CompressOutcome::Paused {
                done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                total_frames: total_out_frames,
                progress: checkpoint.progress_ratio(),
            });
        }

        let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into()];
        if effective_start > 0.05 {
            args.extend(["-ss".into(), format!("{:.2}", effective_start)]);
        }
        args.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
        if item.trim_end_secs > 0.0 {
            args.extend(["-t".into(), format!("{:.2}", effective_duration)]);
        }

        let is_live_active = show_live_render_view
            && (!do_two_pass || pass_num == passes)
            && !format.is_audio_only()
            && !format.is_gif();

        if format.is_audio_only() {
            args.push("-vn".into());
            match format {
                OutputFormat::AudioOnlyMp3 => {
                    args.extend([
                        "-c:a".into(),
                        "libmp3lame".into(),
                        "-b:a".into(),
                        format!("{}k", effective_audio_kbps),
                    ]);
                }
                OutputFormat::AudioOnlyAac => {
                    args.extend([
                        "-c:a".into(),
                        "aac".into(),
                        "-b:a".into(),
                        format!("{}k", effective_audio_kbps),
                    ]);
                }
                _ => {}
            }
        } else if format.is_gif() {
            if let Some(vf) = &filter_str {
                args.extend(["-vf".into(), vf.clone()]);
            }
        } else {
            if is_live_active {
                let fc = if let Some(ref vf) = filter_str {
                    format!(
                        "[0:v]{},split=2[v_enc][v_live];[v_live]fps=6,scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2[live]",
                        vf
                    )
                } else {
                    "[0:v]split=2[v_enc][v_live];[v_live]fps=6,scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2[live]".to_string()
                };
                args.extend(["-filter_complex".into(), fc, "-map".into(), "[v_enc]".into()]);
            } else if let Some(vf) = &filter_str {
                args.extend(["-vf".into(), vf.clone()]);
            }

            apply_encoder_args_for_format(
                &mut args,
                active_codec,
                mode,
                video_kbps,
                crf,
                if do_two_pass { Some(pass_num) } else { None },
            );
            if do_two_pass {
                args.extend([
                    "-passlogfile".into(),
                    passlog_prefix.to_string_lossy().to_string(),
                ]);
            }

            if do_two_pass && pass_num == 1 {
                args.push("-an".into());
            } else if effective_audio_kbps == 0 {
                args.push("-an".into());
            } else if format == OutputFormat::Webm {
                args.extend([
                    "-c:a".into(),
                    "libopus".into(),
                    "-b:a".into(),
                    format!("{}k", effective_audio_kbps.max(64)),
                ]);
            } else {
                args.extend([
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    format!("{}k", effective_audio_kbps),
                ]);
            }
        }

        if !format.is_gif() && effective_audio_kbps > 0 && (!do_two_pass || pass_num == 2) {
            let mut afilters = Vec::new();
            if normalize_audio {
                afilters.push("loudnorm=I=-16:TP=-1.5:LRA=11".to_string());
            }
            if downmix_stereo {
                args.extend(["-ac".into(), "2".into()]);
            }
            if !afilters.is_empty() {
                args.extend(["-af".into(), afilters.join(",")]);
            }
        }

        if (!do_two_pass || pass_num == 2) && remove_metadata && !format.is_gif() && !format.is_audio_only() {
            args.extend(["-map_metadata".into(), "-1".into()]);
            if format == OutputFormat::Mp4 {
                args.extend(["-movflags".into(), "+faststart".into()]);
            }
        }

        if do_two_pass && pass_num == 1 {
            args.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
            #[cfg(windows)]
            args.extend(["-f".into(), "null".into(), "NUL".into()]);
            #[cfg(not(windows))]
            args.extend(["-f".into(), "null".into(), "/dev/null".into()]);
        } else if is_live_active {
            args.extend([
                "-progress".into(),
                "pipe:2".into(),
                "-nostats".into(),
                tmp_out.to_string_lossy().to_string(),
                "-map".into(),
                "[live]".into(),
                "-c:v".into(),
                "rawvideo".into(),
                "-pix_fmt".into(),
                "rgba".into(),
                "-f".into(),
                "rawvideo".into(),
                "-nostats".into(),
                "-".into(),
            ]);
        } else {
            args.extend([
                "-progress".into(),
                "pipe:1".into(),
                "-nostats".into(),
                tmp_out.to_string_lossy().to_string(),
            ]);
        }

        let progress_mode = if do_two_pass {
            CompressProgressMode::GlobalTwoPass(pass_num)
        } else {
            CompressProgressMode::Cumulative
        };

        let (ok, err_line, _) = spawn_and_run_compress_ffmpeg(
            ffmpeg_bin,
            &args,
            cpu_priority,
            idx,
            0,
            0,
            total_out_frames,
            out_fps,
            progress_mode,
            is_live_active,
            start_item_time,
            paused_baseline,
            active_pids,
            auto_pause_gate,
            cancel_flag,
            force_stop_flag,
            tx,
        )?;

        if cancel_flag.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&tmp_out);
            return Ok(CompressOutcome::Cancelled);
        }
        if force_stop_flag.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&tmp_out);
            return Ok(CompressOutcome::Paused {
                done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                total_frames: total_out_frames,
                progress: checkpoint.progress_ratio(),
            });
        }

        if !ok {
            let _ = std::fs::remove_file(&tmp_out);
            return Err(if !err_line.is_empty() {
                err_line
            } else {
                "Échec du processus d'encodage FFmpeg".into()
            });
        }

        if do_two_pass && pass_num == 1 {
            checkpoint.pass1_done = true;
            checkpoint.committed_out_frames = (total_out_frames * 45) / 100;
            checkpoint.elapsed_took_secs = prior_elapsed
                + auto_pause_gate
                    .active_elapsed(start_item_time, paused_baseline)
                    .as_secs_f32();
            checkpoint.updated_unix_secs = now_unix_secs();
            let _ = save_json_atomic(&checkpoint_file_path(cp_dir), checkpoint);

            if pause_flag.load(Ordering::SeqCst) {
                return Ok(CompressOutcome::Paused {
                    done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                    total_frames: total_out_frames,
                    progress: 0.45,
                });
            }
        }
    }

    if !tmp_out.is_file() {
        return Err("Fichier de sortie manquant après encodage".into());
    }
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if out_path.exists() {
        let _ = std::fs::remove_file(out_path);
    }
    std::fs::rename(&tmp_out, out_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_out);
        format!("Validation finale: {}", e)
    })?;
    remove_checkpoint_dir(cp_dir);
    Ok(CompressOutcome::Completed)
}

fn encoder_short_tag(enc: &EncoderKind) -> &'static str {
    match enc {
        EncoderKind::AmfH264 => "AMD H264",
        EncoderKind::AmfHevc => "AMD HEVC",
        EncoderKind::AmfAv1 => "AMD AV1",
        EncoderKind::NvencH264 => "NVENC H264",
        EncoderKind::NvencHevc => "NVENC HEVC",
        EncoderKind::NvencAv1 => "NVENC AV1",
        EncoderKind::QsvH264 => "QSV H264",
        EncoderKind::QsvHevc => "QSV HEVC",
        EncoderKind::CpuX264 => "CPU x264",
        EncoderKind::CpuX265 => "CPU x265",
        EncoderKind::CpuSvtAv1 => "CPU AV1",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EffectiveCodec {
    HardwareOrStandard(EncoderKind),
    LibVpxVp9,
}

impl EffectiveCodec {
    fn is_gpu(self) -> bool {
        matches!(self, Self::HardwareOrStandard(e) if e.is_gpu())
    }

    fn is_slow_cpu(self) -> bool {
        matches!(
            self,
            Self::HardwareOrStandard(EncoderKind::CpuX265 | EncoderKind::CpuSvtAv1)
                | Self::LibVpxVp9
        )
    }

    fn cpu_fallback(self, format: OutputFormat) -> Self {
        if format == OutputFormat::Webm {
            return match self {
                Self::HardwareOrStandard(e) if matches!(e, EncoderKind::AmfAv1 | EncoderKind::NvencAv1 | EncoderKind::CpuSvtAv1) => {
                    Self::HardwareOrStandard(EncoderKind::CpuSvtAv1)
                }
                _ => Self::LibVpxVp9,
            };
        }
        match self {
            Self::HardwareOrStandard(EncoderKind::AmfHevc | EncoderKind::NvencHevc | EncoderKind::QsvHevc) => {
                Self::HardwareOrStandard(EncoderKind::CpuX265)
            }
            Self::HardwareOrStandard(EncoderKind::AmfAv1 | EncoderKind::NvencAv1) => {
                Self::HardwareOrStandard(EncoderKind::CpuSvtAv1)
            }
            _ => Self::HardwareOrStandard(EncoderKind::CpuX264),
        }
    }
}

fn resolve_effective_encoder_for_format(encoder: &EncoderKind, format: OutputFormat) -> EffectiveCodec {
    if format == OutputFormat::Webm {
        if matches!(
            encoder,
            EncoderKind::AmfAv1 | EncoderKind::NvencAv1 | EncoderKind::CpuSvtAv1
        ) {
            EffectiveCodec::HardwareOrStandard(*encoder)
        } else {
            EffectiveCodec::LibVpxVp9
        }
    } else {
        EffectiveCodec::HardwareOrStandard(*encoder)
    }
}

fn segment_container_spec(format: OutputFormat) -> (&'static str, &'static str) {
    match format {
        OutputFormat::Mkv => ("mkv", "matroska"),
        OutputFormat::Webm => ("webm", "webm"),
        _ => ("mp4", "mp4"),
    }
}

fn apply_encoder_args_for_format(
    args: &mut Vec<String>,
    codec: EffectiveCodec,
    mode: CompressMode,
    video_kbps: u64,
    crf: u32,
    pass: Option<usize>,
) {
    match codec {
        EffectiveCodec::HardwareOrStandard(enc) => {
            apply_encoder_args(args, &enc, mode, video_kbps, crf, pass);
        }
        EffectiveCodec::LibVpxVp9 => {
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-row-mt".into(),
                "1".into(),
                "-deadline".into(),
                "good".into(),
                "-cpu-used".into(),
                "4".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if let Some(p) = pass {
                args.extend(["-pass".into(), p.to_string()]);
            }
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), format!("{}k", video_kbps)]);
            } else {
                args.extend(["-crf".into(), crf.to_string(), "-b:v".into(), "0".into()]);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_segment_filter_and_codec_args(
    args: &mut Vec<String>,
    filter_str: Option<&str>,
    show_live_render_view: bool,
    codec: EffectiveCodec,
    mode: CompressMode,
    video_kbps: u64,
    crf: u32,
    pass: Option<usize>,
    passlogfile: Option<&Path>,
    seg_muxer: &str,
    seg_part_path: &Path,
) {
    if show_live_render_view {
        let fc = if let Some(vf) = filter_str {
            format!(
                "[0:v]{},split=2[v_enc][v_live];[v_live]fps=6,scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2[live]",
                vf
            )
        } else {
            "[0:v]split=2[v_enc][v_live];[v_live]fps=6,scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2[live]".to_string()
        };
        args.extend(["-filter_complex".into(), fc, "-map".into(), "[v_enc]".into()]);
    } else {
        if let Some(vf) = filter_str {
            args.extend(["-vf".into(), vf.to_string()]);
        }
        args.extend(["-map".into(), "0:v:0".into()]);
    }

    args.push("-an".into());
    apply_encoder_args_for_format(args, codec, mode, video_kbps, crf, pass);
    if let Some(log) = passlogfile {
        args.extend([
            "-passlogfile".into(),
            log.to_string_lossy().to_string(),
        ]);
    }
    if seg_muxer == "mp4" {
        args.extend(["-video_track_timescale".into(), "90000".into()]);
    }

    if show_live_render_view {
        args.extend([
            "-progress".into(),
            "pipe:2".into(),
            "-nostats".into(),
            "-f".into(),
            seg_muxer.into(),
            seg_part_path.to_string_lossy().to_string(),
            "-map".into(),
            "[live]".into(),
            "-c:v".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "rgba".into(),
            "-f".into(),
            "rawvideo".into(),
            "-nostats".into(),
            "-".into(),
        ]);
    } else {
        args.extend([
            "-progress".into(),
            "pipe:1".into(),
            "-nostats".into(),
            "-f".into(),
            seg_muxer.into(),
            seg_part_path.to_string_lossy().to_string(),
        ]);
    }
}

fn cleanup_segment_passlogs(cp_dir: &Path, seg_idx: usize) {
    let prefix = format!("ffmpeg2pass_seg_{:05}", seg_idx);
    if let Ok(rd) = std::fs::read_dir(cp_dir) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with(&prefix) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum CompressProgressMode {
    Cumulative,
    GlobalTwoPass(usize),
    SegmentTwoPassPass1 { seg_est_out: u64 },
    SegmentTwoPassPass2 { seg_est_out: u64 },
}

fn register_pid(
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: &Arc<AutoPauseGate>,
    pid: u32,
) {
    if let Ok(mut guard) = active_pids.lock() {
        if !guard.contains(&pid) {
            guard.push(pid);
        }
    }
    auto_pause_gate.register_child_pid(pid);
}

fn unregister_pid(
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: &Arc<AutoPauseGate>,
    pid: u32,
) {
    if let Ok(mut guard) = active_pids.lock() {
        guard.retain(|&p| p != pid);
    }
    auto_pause_gate.unregister_child_pid(pid);
}

fn kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F", "/T"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .output();
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_and_run_compress_ffmpeg(
    ffmpeg_bin: &str,
    args: &[String],
    cpu_priority: CpuPriority,
    idx: usize,
    base_done: u64,
    prior_session_done: u64,
    total_out_frames: u64,
    out_fps: f64,
    progress_mode: CompressProgressMode,
    is_live_active: bool,
    start_item_time: Instant,
    paused_baseline: Duration,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: &Arc<AutoPauseGate>,
    cancel_flag: &Arc<AtomicBool>,
    force_stop_flag: &Arc<AtomicBool>,
    tx: &mpsc::Sender<WorkerEvent>,
) -> Result<(bool, String, u64), String> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        let mut flags = CREATE_NO_WINDOW;
        if cpu_priority == CpuPriority::BelowNormal {
            flags |= BELOW_NORMAL_PRIORITY_CLASS;
        }
        cmd.creation_flags(flags);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Erreur lancement FFmpeg: {}", e))?;
    let pid = child.id();
    register_pid(active_pids, auto_pause_gate, pid);

    if cancel_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
        kill_pid(pid);
    } else {
        // Si le ResourceGuard vient juste d'activer la pause auto pendant spawn(),
        // on s'assure que le PID nouvellement créé est aussi suspendu.
        auto_pause_gate.register_child_pid(pid);
    }

    let mut parsed_frames = 0_u64;
    let mut err_line = String::new();

    if is_live_active {
        let tx_preview = tx.clone();
        let stdout = child.stdout.take();
        let preview_thread = thread::spawn(move || {
            if let Some(mut stream) = stdout {
                let fw = 480;
                let fh = 270;
                let mut fbuf = vec![0u8; fw * fh * 4];
                while stream.read_exact(&mut fbuf).is_ok() {
                    let img = egui::ColorImage::from_rgba_unmultiplied([fw, fh], &fbuf);
                    if tx_preview
                        .send(WorkerEvent::ItemPreviewFrame { frame: img })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
        if let Some(stderr) = child.stderr.take() {
            let (el, sf) = parse_compress_progress_stream(
                stderr,
                idx,
                base_done,
                prior_session_done,
                total_out_frames,
                out_fps,
                progress_mode,
                start_item_time,
                paused_baseline,
                auto_pause_gate,
                tx,
            );
            err_line = el;
            parsed_frames = sf;
        }
        let _ = preview_thread.join();
    } else {
        let stderr = child.stderr.take();
        let err_thread = thread::spawn(move || {
            let mut last = String::new();
            if let Some(se) = stderr {
                for line in BufReader::new(se).lines().map_while(Result::ok) {
                    let t = line.trim();
                    if !t.is_empty()
                        && (t.contains("Error") || t.contains("Invalid") || t.contains("Failed"))
                    {
                        last = t.to_string();
                    }
                }
            }
            last
        });
        if let Some(stdout) = child.stdout.take() {
            let (_, sf) = parse_compress_progress_stream(
                stdout,
                idx,
                base_done,
                prior_session_done,
                total_out_frames,
                out_fps,
                progress_mode,
                start_item_time,
                paused_baseline,
                auto_pause_gate,
                tx,
            );
            parsed_frames = sf;
        }
        err_line = err_thread.join().unwrap_or_default();
    }

    let status = child.wait();
    unregister_pid(active_pids, auto_pause_gate, pid);
    let ok = status.map(|s| s.success()).unwrap_or(false);
    Ok((ok, err_line, parsed_frames))
}

fn compute_compress_progress_metrics(
    mode: CompressProgressMode,
    base_done_frames: u64,
    total_out_frames: u64,
    seg_frames: u64,
) -> (u64, f32, bool) {
    let total = total_out_frames.max(1);
    match mode {
        CompressProgressMode::GlobalTwoPass(1) => {
            let f = seg_frames.min(total);
            let p = ((f as f32 / total as f32) * 0.45).clamp(0.0, 0.45);
            (f, p, true)
        }
        CompressProgressMode::GlobalTwoPass(2) => {
            let f = seg_frames.min(total);
            let p = (0.45 + (f as f32 / total as f32) * 0.54).clamp(0.45, 0.99);
            (f, p, false)
        }
        CompressProgressMode::SegmentTwoPassPass1 { seg_est_out } => {
            let clamped = seg_frames.min(seg_est_out.max(1));
            let f = (base_done_frames + clamped / 2).min(total);
            let p = (f as f32 / total as f32).clamp(0.0, 0.99);
            (f, p, true)
        }
        CompressProgressMode::SegmentTwoPassPass2 { seg_est_out } => {
            let half = seg_est_out.max(1) / 2;
            let clamped = (seg_frames / 2).min(seg_est_out.max(1).saturating_sub(half));
            let f = (base_done_frames + half + clamped).min(total);
            let p = (f as f32 / total as f32).clamp(0.0, 0.99);
            (f, p, false)
        }
        CompressProgressMode::Cumulative | CompressProgressMode::GlobalTwoPass(_) => {
            let f = (base_done_frames + seg_frames).min(total);
            let p = (f as f32 / total as f32).clamp(0.0, 0.99);
            (f, p, false)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_compress_progress_stream<R: Read>(
    stream: R,
    idx: usize,
    base_done_frames: u64,
    prior_session_done_frames: u64,
    total_out_frames: u64,
    out_fps: f64,
    progress_mode: CompressProgressMode,
    start_time: Instant,
    paused_baseline: Duration,
    auto_pause_gate: &AutoPauseGate,
    tx: &mpsc::Sender<WorkerEvent>,
) -> (String, u64) {
    let reader = BufReader::new(stream);
    let mut cur_fps = 0.0_f32;
    let mut cur_frame: Option<u64> = None;
    let mut last_frame = 0_u64;
    let mut last_err = String::new();

    for line in reader.lines().map_while(Result::ok) {
        if let Some(val) = line.strip_prefix("frame=") {
            if let Ok(f) = val.trim().parse::<u64>() {
                cur_frame = Some(f);
                last_frame = f;
            }
        } else if let Some(val) = line.strip_prefix("fps=") {
            if let Ok(f) = val.trim().parse::<f32>() {
                cur_fps = f;
            }
        } else if let Some(val) = line.strip_prefix("out_time_us=") {
            if let Ok(us) = val.trim().parse::<f64>() {
                let secs = (us / 1_000_000.0).max(0.0);
                let seg_frames = cur_frame.unwrap_or_else(|| (secs * out_fps.max(1.0)).round() as u64);
                last_frame = seg_frames;
                let total = total_out_frames.max(1);
                let (done_frames, progress, is_pass1) =
                    compute_compress_progress_metrics(progress_mode, base_done_frames, total, seg_frames);
                let rem_frames = total.saturating_sub(done_frames) as f32;
                let session_done = done_frames.saturating_sub(prior_session_done_frames);
                let eta_secs = if cur_fps > 0.5 && rem_frames > 0.0 && !is_pass1 {
                    rem_frames / cur_fps
                } else if session_done > 20 {
                    let elapsed = auto_pause_gate
                        .active_elapsed(start_time, paused_baseline)
                        .as_secs_f32();
                    (elapsed / session_done as f32) * rem_frames
                } else {
                    0.0
                };

                let _ = tx.send(WorkerEvent::ItemProgress {
                    index: idx,
                    progress,
                    done_frames,
                    total_frames: total,
                    current_fps: cur_fps,
                    eta_secs,
                });
            }
        } else {
            let t = line.trim();
            if t.contains("Error") || t.contains("Invalid") || t.contains("Failed") {
                last_err = t.to_string();
            }
        }
    }

    (last_err, last_frame)
}

fn apply_encoder_args(
    args: &mut Vec<String>,
    encoder: &EncoderKind,
    mode: CompressMode,
    video_kbps: u64,
    crf: u32,
    pass: Option<usize>,
) {
    let bv = format!("{}k", video_kbps);
    let maxrate = format!("{}k", (video_kbps * 12) / 10);
    let bufsize = format!("{}k", video_kbps * 2);

    match encoder {
        // --- GPU AMD AMF ---
        EncoderKind::AmfH264 => {
            args.extend([
                "-c:v".into(),
                "h264_amf".into(),
                "-usage".into(),
                "transcoding".into(),
                "-quality".into(),
                "quality".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-rc".into(), "vbr_peak".into(), "-b:v".into(), bv]);
            } else {
                args.extend(["-rc".into(), "cqp".into(), "-qp_p".into(), crf.to_string()]);
            }
        }
        EncoderKind::AmfHevc => {
            args.extend([
                "-c:v".into(),
                "hevc_amf".into(),
                "-usage".into(),
                "transcoding".into(),
                "-quality".into(),
                "quality".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-rc".into(), "vbr_peak".into(), "-b:v".into(), bv]);
            } else {
                args.extend(["-rc".into(), "cqp".into(), "-qp_p".into(), crf.to_string()]);
            }
        }
        EncoderKind::AmfAv1 => {
            args.extend([
                "-c:v".into(),
                "av1_amf".into(),
                "-usage".into(),
                "transcoding".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-rc".into(), "cqp".into(), "-qp_p".into(), crf.to_string()]);
            }
        }

        // --- GPU NVIDIA NVENC ---
        EncoderKind::NvencH264 => {
            args.extend([
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                "p4".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend([
                    "-b:v".into(),
                    bv,
                    "-maxrate".into(),
                    maxrate,
                    "-bufsize".into(),
                    bufsize,
                ]);
            } else {
                args.extend(["-cq".into(), crf.to_string()]);
            }
        }
        EncoderKind::NvencHevc => {
            args.extend([
                "-c:v".into(),
                "hevc_nvenc".into(),
                "-preset".into(),
                "p4".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-cq".into(), crf.to_string()]);
            }
        }
        EncoderKind::NvencAv1 => {
            args.extend([
                "-c:v".into(),
                "av1_nvenc".into(),
                "-preset".into(),
                "p4".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-cq".into(), crf.to_string()]);
            }
        }

        // --- GPU INTEL QSV ---
        EncoderKind::QsvH264 => {
            args.extend([
                "-c:v".into(),
                "h264_qsv".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-global_quality".into(), crf.to_string()]);
            }
        }
        EncoderKind::QsvHevc => {
            args.extend([
                "-c:v".into(),
                "hevc_qsv".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-global_quality".into(), crf.to_string()]);
            }
        }

        // --- CPU ---
        EncoderKind::CpuX264 => {
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "fast".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if let Some(p) = pass {
                args.extend(["-pass".into(), p.to_string()]);
            }
            if mode == CompressMode::TargetSize {
                args.extend([
                    "-b:v".into(),
                    bv,
                    "-maxrate".into(),
                    maxrate,
                    "-bufsize".into(),
                    bufsize,
                ]);
            } else {
                args.extend(["-crf".into(), crf.to_string()]);
            }
        }
        EncoderKind::CpuX265 => {
            args.extend([
                "-c:v".into(),
                "libx265".into(),
                "-preset".into(),
                "fast".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if let Some(p) = pass {
                args.extend(["-pass".into(), p.to_string()]);
            }
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-crf".into(), crf.to_string()]);
            }
        }
        EncoderKind::CpuSvtAv1 => {
            args.extend([
                "-c:v".into(),
                "libsvtav1".into(),
                "-preset".into(),
                "7".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            if mode == CompressMode::TargetSize {
                args.extend(["-b:v".into(), bv]);
            } else {
                args.extend(["-crf".into(), crf.to_string()]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compress_frame_counts_and_config_snapshot() {
        let mut st = VideoCompressorState::default();
        st.fps_limit = FpsLimit::Fps30;

        let item = VideoItem {
            path: PathBuf::from("clip.mp4"),
            name: "clip.mp4".to_string(),
            size_bytes: 25_000_000,
            duration_secs: 60.0,
            width: 1920,
            height: 1080,
            fps: 60.0,
            nb_frames: Some(3600),
            original_codec: "h264".to_string(),
            audio_codec: Some("aac".to_string()),
            has_audio: true,
            trim_start_secs: 0.0,
            trim_end_secs: 0.0,
            status: ItemStatus::Pending,
        };

        let (src, out) = st.item_target_frame_counts(&item);
        assert_eq!(src, 3600);
        assert_eq!(out, 1800);

        st.items = vec![
            item.clone(),
            VideoItem {
                status: ItemStatus::Paused {
                    progress: 0.5,
                    done_frames: 900,
                    total_frames: 1800,
                },
                ..item
            },
        ];
        let (rem, tot) = st.queue_frame_totals();
        assert_eq!(tot, 3600);
        assert_eq!(rem, 1800 + 900);
        assert!(st.has_resumable_items());
        assert_eq!(st.resumable_count(), 1);

        let snap = st.build_job_snapshot(&st.items[0]);
        let json = serde_json::to_value(&snap).unwrap();
        let restored: CompressJobConfigSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(restored.fps_limit, FpsLimit::Fps30);
    }

    #[test]
    fn test_resolve_effective_encoder_and_containers() {
        assert_eq!(
            resolve_effective_encoder_for_format(&EncoderKind::AmfH264, OutputFormat::Webm),
            EffectiveCodec::LibVpxVp9
        );
        assert_eq!(
            resolve_effective_encoder_for_format(&EncoderKind::AmfAv1, OutputFormat::Webm),
            EffectiveCodec::HardwareOrStandard(EncoderKind::AmfAv1)
        );
        assert_eq!(
            resolve_effective_encoder_for_format(&EncoderKind::CpuSvtAv1, OutputFormat::Webm),
            EffectiveCodec::HardwareOrStandard(EncoderKind::CpuSvtAv1)
        );
        assert_eq!(
            resolve_effective_encoder_for_format(&EncoderKind::NvencH264, OutputFormat::Mp4),
            EffectiveCodec::HardwareOrStandard(EncoderKind::NvencH264)
        );
        assert_eq!(segment_container_spec(OutputFormat::Mp4), ("mp4", "mp4"));
        assert_eq!(segment_container_spec(OutputFormat::Mkv), ("mkv", "matroska"));
        assert_eq!(segment_container_spec(OutputFormat::Webm), ("webm", "webm"));
    }

    #[test]
    fn test_target_dims_and_progress_metrics() {
        let mut st = VideoCompressorState::default();
        let item = VideoItem {
            path: PathBuf::from("test.mp4"),
            name: "test.mp4".to_string(),
            size_bytes: 10_000_000,
            duration_secs: 60.0,
            width: 1920,
            height: 1080,
            fps: 30.0,
            nb_frames: Some(1800),
            original_codec: "h264".to_string(),
            audio_codec: Some("aac".to_string()),
            has_audio: true,
            trim_start_secs: 0.0,
            trim_end_secs: 0.0,
            status: ItemStatus::Pending,
        };
        assert_eq!(st.target_dims_for(&item), (1920, 1080));

        st.aspect_crop = AspectRatioCrop::Vertical9_16;
        st.resolution = ResolutionLimit::P720;
        let (w, h) = st.target_dims_for(&item);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert_eq!((w, h), (608, 1080));

        st.aspect_crop = AspectRatioCrop::Original;
        st.resolution = ResolutionLimit::P720;
        assert_eq!(st.target_dims_for(&item), (1280, 720));

        let (f1, p1, is_p1) = compute_compress_progress_metrics(
            CompressProgressMode::SegmentTwoPassPass1 { seg_est_out: 200 },
            400,
            1000,
            200,
        );
        assert!(is_p1);
        assert_eq!(f1, 500);
        assert!((p1 - 0.5).abs() < 0.01);

        let (f2, p2, is_p1_2) = compute_compress_progress_metrics(
            CompressProgressMode::SegmentTwoPassPass2 { seg_est_out: 200 },
            400,
            1000,
            200,
        );
        assert!(!is_p1_2);
        assert_eq!(f2, 600);
        assert!((p2 - 0.6).abs() < 0.01);
    }
}
