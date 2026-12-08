use crate::hardware::{AutoTuning, HardwareProfile};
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
use crate::upscale_shaders::{ensure_shader_with_sharpen, BundledShader};
use crate::video_common::{
    apply_quality_encoder_args_tuned, detect_upscale_capabilities, escape_ffmpeg_filter_path,
    format_bytes, format_duration_short, format_frame_count, get_free_disk_space_bytes,
    probe_video_info, EncoderKind, UpscaleCapabilities,
};
#[cfg(windows)]
use crate::video_common::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
use crate::video_player::{extract_single_rgba_frame, VideoPlayer};
use egui::{Color32, Margin, RichText, Rounding, Stroke};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Instant;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const REALESRGAN_RELEASES_URL: &str = "https://github.com/xinntao/Real-ESRGAN/releases";
const RIFE_RELEASES_URL: &str = "https://github.com/nihui/rife-ncnn-vulkan/releases";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum TargetResolution {
    Original,
    P1080,
    P1440,
    P2160,
    Scale2x,
}

impl TargetResolution {
    pub fn label(&self) -> &'static str {
        match self {
            TargetResolution::Original => "Originale",
            TargetResolution::P1080 => "1080p",
            TargetResolution::P1440 => "1440p (2K)",
            TargetResolution::P2160 => "4K (2160p)",
            TargetResolution::Scale2x => "×2 exact",
        }
    }

    pub fn short_tag(&self) -> &'static str {
        match self {
            TargetResolution::Original => "orig",
            TargetResolution::P1080 => "1080p",
            TargetResolution::P1440 => "1440p",
            TargetResolution::P2160 => "4K",
            TargetResolution::Scale2x => "2x",
        }
    }

    pub fn is_upscaling(&self) -> bool {
        !matches!(self, TargetResolution::Original)
    }

    pub fn compute_target_dims(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let round_even = |v: f64| -> u32 {
            let rounded = v.round().max(2.0) as u32;
            (rounded / 2) * 2
        };

        if matches!(self, TargetResolution::Original) {
            if src_w > 0 && src_h > 0 {
                return (round_even(src_w as f64), round_even(src_h as f64));
            }
            return (1920, 1080);
        }

        if src_w == 0 || src_h == 0 {
            return match self {
                TargetResolution::Original | TargetResolution::P1080 => (1920, 1080),
                TargetResolution::P1440 | TargetResolution::Scale2x => (2560, 1440),
                TargetResolution::P2160 => (3840, 2160),
            };
        }

        match self {
            TargetResolution::Original => unreachable!(),
            TargetResolution::Scale2x => (
                round_even(src_w as f64 * 2.0),
                round_even(src_h as f64 * 2.0),
            ),
            TargetResolution::P1080 | TargetResolution::P1440 | TargetResolution::P2160 => {
                let target_short = match self {
                    TargetResolution::P1080 => 1080.0,
                    TargetResolution::P1440 => 1440.0,
                    TargetResolution::P2160 => 2160.0,
                    TargetResolution::Original | TargetResolution::Scale2x => unreachable!(),
                };
                if src_w >= src_h {
                    let scale = target_short / src_h as f64;
                    (round_even(src_w as f64 * scale), target_short as u32)
                } else {
                    let scale = target_short / src_w as f64;
                    (target_short as u32, round_even(src_h as f64 * scale))
                }
            }
        }
    }

    pub fn is_already_at_or_above(&self, src_w: u32, src_h: u32) -> bool {
        if src_w == 0 || src_h == 0 {
            return false;
        }
        let short_edge = src_w.min(src_h);
        match self {
            TargetResolution::Original | TargetResolution::Scale2x => false,
            TargetResolution::P1080 => short_edge >= 1080,
            TargetResolution::P1440 => short_edge >= 1440,
            TargetResolution::P2160 => short_edge >= 2160,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ClarityBoost {
    Neutral,
    CrispHd,
    Vivid,
}

impl ClarityBoost {
    pub fn label(&self) -> &'static str {
        match self {
            ClarityBoost::Neutral => "Fidèle (doux)",
            ClarityBoost::CrispHd => "Netteté HD • Couleurs fidèles (Recommandé)",
            ClarityBoost::Vivid => "HD + Couleurs vives (optionnel)",
        }
    }

    /// Retourne `(contrast, saturation)` appliqués sur GPU dans `libplacebo` (coût CPU = 0).
    /// Par défaut (`Neutral` et `CrispHd`), les couleurs originales sont préservées à 100 % (1.00 / 1.00).
    pub fn libplacebo_color_params(&self) -> (f32, f32) {
        match self {
            ClarityBoost::Neutral => (1.0, 1.0),
            ClarityBoost::CrispHd => (1.0, 1.0),
            ClarityBoost::Vivid => (1.04, 1.06),
        }
    }

    /// Facteur de netteté ajouté à `adaptive-sharpen.glsl` GPU.
    pub fn sharpen_multiplier(&self) -> f32 {
        match self {
            ClarityBoost::Neutral => 0.65,
            ClarityBoost::CrispHd => 1.05,
            ClarityBoost::Vivid => 1.15,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum FrameGenTarget {
    Off,
    Mult2x,
    Lock60,
    Lock120,
}

impl FrameGenTarget {
    pub fn label(&self) -> &'static str {
        match self {
            FrameGenTarget::Off => "Désactivée",
            FrameGenTarget::Mult2x => "×2 exact",
            FrameGenTarget::Lock60 => "Lock 60 FPS",
            FrameGenTarget::Lock120 => "Lock 120 FPS",
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, FrameGenTarget::Off)
    }

    pub fn compute_target_fps(&self, src_fps: f64) -> (f64, bool) {
        let base = if src_fps.is_finite() && src_fps >= 1.0 {
            src_fps
        } else {
            30.0
        };
        match self {
            FrameGenTarget::Off => (base, false),
            FrameGenTarget::Mult2x => ((base * 2.0).min(240.0), true),
            FrameGenTarget::Lock60 => {
                if base >= 59.5 {
                    (base, false)
                } else {
                    (60.0, true)
                }
            }
            FrameGenTarget::Lock120 => {
                if base >= 119.5 {
                    (base, false)
                } else {
                    (120.0, true)
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum FrameGenEngine {
    RifeVulkan,
    FfmpegMinterpolate,
    FastGpuBlend,
}

impl FrameGenEngine {
    pub fn all() -> [FrameGenEngine; 3] {
        [
            FrameGenEngine::RifeVulkan,
            FrameGenEngine::FfmpegMinterpolate,
            FrameGenEngine::FastGpuBlend,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            FrameGenEngine::RifeVulkan => "RIFE IA Vulkan (GPU • Rapide & très fluide)",
            FrameGenEngine::FfmpegMinterpolate => "FFmpeg Flux Optique (CPU • lent)",
            FrameGenEngine::FastGpuBlend => "Blend GPU Temps Réel (instantané, léger flou)",
        }
    }

    pub fn short_tag(&self) -> &'static str {
        match self {
            FrameGenEngine::RifeVulkan => "RIFE IA",
            FrameGenEngine::FfmpegMinterpolate => "OptFlow",
            FrameGenEngine::FastGpuBlend => "Blend GPU",
        }
    }

    pub fn is_available(&self, caps: &UpscaleCapabilities) -> bool {
        match self {
            FrameGenEngine::RifeVulkan => caps.rife_path.is_some(),
            FrameGenEngine::FfmpegMinterpolate => caps.ffmpeg_ready && caps.has_minterpolate,
            FrameGenEngine::FastGpuBlend => caps.ffmpeg_ready,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum RifeModel {
    V46,
    Anime,
}

impl RifeModel {
    pub fn folder_name(&self) -> &'static str {
        match self {
            RifeModel::V46 => "rife-v4.6",
            RifeModel::Anime => "rife-anime",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            RifeModel::V46 => "rife-v4.6 (Recommandé • Vidéos, Jeux & Animés • ~5× plus rapide)",
            RifeModel::Anime => "rife-anime (Ancien v1.8 • ~5× plus lent, ×2 uniquement)",
        }
    }

    pub fn supports_arbitrary_numframe(&self) -> bool {
        matches!(self, RifeModel::V46)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RifeBatchPlan {
    pub step_in: usize,
    pub extra_overlap: usize,
    pub total_in: usize,
    pub rife_num_out: usize,
    pub emit_out: usize,
}

/// Calcule un plan de lot RIFE sans saccade aux jonctions et sans dérive audio.
pub fn compute_rife_batch_plan(step_in: usize, ratio: f64) -> RifeBatchPlan {
    let step = step_in.max(2);
    let safe_ratio = ratio.clamp(1.01, 8.0);

    let mut best_extra = 1usize;
    let mut best_err = f64::MAX;

    for extra in 1..=5 {
        let total = step + extra;
        let num_out = ((total as f64) * safe_ratio).round().max(total as f64);
        let actual_ratio = num_out / (total as f64);
        let err = (actual_ratio - safe_ratio).abs();
        if err + 1e-9 < best_err {
            best_err = err;
            best_extra = extra;
        }
    }

    let total_in = step + best_extra;
    let rife_num_out = ((total_in as f64) * safe_ratio).round().max(total_in as f64) as usize;
    let emit_out = ((step as f64) * (rife_num_out as f64) / (total_in as f64))
        .round()
        .clamp(1.0, rife_num_out as f64) as usize;

    RifeBatchPlan {
        step_in: step,
        extra_overlap: best_extra,
        total_in,
        rife_num_out,
        emit_out,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum UpscaleEngine {
    Fsrcnnx16Clarity,
    AmdVsr11,
    Fsr1Vulkan,
    Anime4kVulkan,
    RealEsrganVulkan,
    EwaLanczosVulkan,
    CpuLanczosCas,
}

impl UpscaleEngine {
    pub fn all() -> [UpscaleEngine; 7] {
        [
            UpscaleEngine::Fsrcnnx16Clarity,
            UpscaleEngine::AmdVsr11,
            UpscaleEngine::Fsr1Vulkan,
            UpscaleEngine::Anime4kVulkan,
            UpscaleEngine::RealEsrganVulkan,
            UpscaleEngine::EwaLanczosVulkan,
            UpscaleEngine::CpuLanczosCas,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            UpscaleEngine::Fsrcnnx16Clarity => {
                "FSRCNNX-16 IA + Netteté double-échelle GPU (Vulkan • ~65 fps)"
            }
            UpscaleEngine::AmdVsr11 => {
                "AMD Video Super Resolution 1.1 (sr_amf • Ultra rapide ~85 fps)"
            }
            UpscaleEngine::Fsr1Vulkan => "AMD FidelityFX FSR 1.0 + Netteté GPU (Vulkan • ~90 fps)",
            UpscaleEngine::Anime4kVulkan => {
                "Anime4K v4 HQ (Restore VL + Thin/Darken + Upscale VL • ~60 fps)"
            }
            UpscaleEngine::RealEsrganVulkan => {
                "Real-ESRGAN IA Profonde (Vulkan • Reconstruction max, ~5 fps)"
            }
            UpscaleEngine::EwaLanczosVulkan => "Cinéma EWA Lanczos + Netteté GPU (Vulkan)",
            UpscaleEngine::CpuLanczosCas => "CPU Lanczos + CAS (Secours logiciel)",
        }
    }

    pub fn short_tag(&self) -> &'static str {
        match self {
            UpscaleEngine::Fsrcnnx16Clarity => "FSRCNNX-16 HD",
            UpscaleEngine::AmdVsr11 => "AMD VSR 1.1",
            UpscaleEngine::Fsr1Vulkan => "AMD FSR 1.0",
            UpscaleEngine::Anime4kVulkan => "Anime4K HQ",
            UpscaleEngine::RealEsrganVulkan => "Real-ESRGAN IA",
            UpscaleEngine::EwaLanczosVulkan => "EWA Lanczos",
            UpscaleEngine::CpuLanczosCas => "CPU Lanczos",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            UpscaleEngine::Fsrcnnx16Clarity => {
                "Réseau CNN 16 canaux + affinage GPU avant et après mise à l'échelle : défloute nettement le 720p avec couleurs 100 % fidèles."
            }
            UpscaleEngine::AmdVsr11 => {
                "Upscaler matériel AMD AMF très rapide (~85 fps en 1440p) — rendu discret et naturel."
            }
            UpscaleEngine::Fsr1Vulkan => {
                "AMD FSR 1.0 (EASU + RCAS) + pré-affinage GPU Vulkan — très rapide (~90 fps), couleurs fidèles."
            }
            UpscaleEngine::Anime4kVulkan => {
                "Pile officielle Anime4K v4 HQ (Clamp + Restore CNN VL + Darken/Thin HQ + Upscale VL) : traits nets sans saturer les couleurs."
            }
            UpscaleEngine::RealEsrganVulkan => {
                "Vraie reconstruction IA profonde des textures : saut de qualité maximal, recommandé pour clips courts (< 3 min)."
            }
            UpscaleEngine::EwaLanczosVulkan => {
                "Interpolation EWA Lanczos Sharp GPU + affinage adaptatif : fidélité cinéma sans artefacts."
            }
            UpscaleEngine::CpuLanczosCas => {
                "Redimensionnement logiciel universel de secours."
            }
        }
    }

    pub fn is_available(&self, caps: &UpscaleCapabilities) -> bool {
        match self {
            UpscaleEngine::AmdVsr11 => caps.has_sr_amf,
            UpscaleEngine::Fsrcnnx16Clarity
            | UpscaleEngine::Fsr1Vulkan
            | UpscaleEngine::Anime4kVulkan
            | UpscaleEngine::EwaLanczosVulkan => caps.has_libplacebo_vulkan,
            UpscaleEngine::RealEsrganVulkan => caps.realesrgan_path.is_some(),
            UpscaleEngine::CpuLanczosCas => caps.ffmpeg_ready,
        }
    }

    pub fn is_realesrgan(&self) -> bool {
        matches!(self, UpscaleEngine::RealEsrganVulkan)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum RealEsrganModel {
    AnimeVideoV3,
    X4Plus,
    X4PlusAnime,
}

impl RealEsrganModel {
    pub fn cli_name(&self) -> &'static str {
        match self {
            RealEsrganModel::AnimeVideoV3 => "realesr-animevideov3",
            RealEsrganModel::X4Plus => "realesrgan-x4plus",
            RealEsrganModel::X4PlusAnime => "realesrgan-x4plus-anime",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            RealEsrganModel::AnimeVideoV3 => "realesr-animevideov3 (Vidéo rapide • ×2/×3/×4)",
            RealEsrganModel::X4Plus => "realesrgan-x4plus (Textures photo / réel • ×4)",
            RealEsrganModel::X4PlusAnime => "realesrgan-x4plus-anime (Animé HD • ×4)",
        }
    }

    pub fn native_scale(&self, src_w: u32, src_h: u32, target_w: u32, target_h: u32) -> u32 {
        match self {
            RealEsrganModel::AnimeVideoV3 => {
                if src_w == 0 || src_h == 0 {
                    return 2;
                }
                let ratio = (target_w as f64 / src_w as f64).max(target_h as f64 / src_h as f64);
                if ratio <= 2.1 {
                    2
                } else if ratio <= 3.1 {
                    3
                } else {
                    4
                }
            }
            RealEsrganModel::X4Plus | RealEsrganModel::X4PlusAnime => 4,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum DeblockLevel {
    Off,
    Weak,
    Strong,
}

impl DeblockLevel {
    pub fn label(&self) -> &'static str {
        match self {
            DeblockLevel::Off => "Off",
            DeblockLevel::Weak => "Léger",
            DeblockLevel::Strong => "Fort",
        }
    }

    pub fn filter(&self) -> Option<&'static str> {
        match self {
            DeblockLevel::Off => None,
            DeblockLevel::Weak => Some("deblock=filter=weak:block=4"),
            DeblockLevel::Strong => Some("deblock=filter=strong:block=4"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum DenoiseLevel {
    Off,
    Light,
    Medium,
}

impl DenoiseLevel {
    pub fn label(&self) -> &'static str {
        match self {
            DenoiseLevel::Off => "Off",
            DenoiseLevel::Light => "Léger",
            DenoiseLevel::Medium => "Moyen",
        }
    }

    pub fn filter(&self) -> Option<&'static str> {
        match self {
            DenoiseLevel::Off => None,
            DenoiseLevel::Light => Some("hqdn3d=1.5:1.5:4:4"),
            DenoiseLevel::Medium => Some("hqdn3d=3.0:2.0:6:4"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum UpscaleOutputFormat {
    Mp4,
    Mkv,
}

impl UpscaleOutputFormat {
    pub fn label(&self) -> &'static str {
        match self {
            UpscaleOutputFormat::Mp4 => "MP4",
            UpscaleOutputFormat::Mkv => "MKV",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            UpscaleOutputFormat::Mp4 => "mp4",
            UpscaleOutputFormat::Mkv => "mkv",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum UpscaleQuickPreset {
    Custom,
    Turbo1440p60,
    CrispHd1440p,
    Smooth60FpsOnly,
    Anime1440p,
    DeepAiShortClip,
}

impl UpscaleQuickPreset {
    pub fn label(&self) -> &'static str {
        match self {
            UpscaleQuickPreset::Custom => "Personnalisé",
            UpscaleQuickPreset::Turbo1440p60 => "🚀 1440p HD + 60 FPS",
            UpscaleQuickPreset::CrispHd1440p => "✨ Upscale 1440p Net (Rapide)",
            UpscaleQuickPreset::Smooth60FpsOnly => "⚡ 60 FPS seul (RIFE)",
            UpscaleQuickPreset::Anime1440p => "🎨 Animé 1440p",
            UpscaleQuickPreset::DeepAiShortClip => "🧠 IA Real-ESRGAN (Clips)",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreCleanConfig {
    pub deblock: DeblockLevel,
    pub deband: bool,
    pub denoise: DenoiseLevel,
    pub sharpness: f32,
    pub clarity: ClarityBoost,
    pub anime_restore: bool,
}

impl Default for PreCleanConfig {
    fn default() -> Self {
        Self {
            deblock: DeblockLevel::Off, // Off par défaut pour maximiser la vitesse GPU (activable en 1 clic si très compressé)
            deband: true,
            denoise: DenoiseLevel::Off,
            sharpness: 0.65,
            clarity: ClarityBoost::CrispHd,
            anime_restore: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpscaleItem {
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
    pub audio_codec: Option<String>,
    pub has_audio: bool,

    pub trim_start_secs: f64,
    pub trim_end_secs: f64,
    pub status: UpscaleItemStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum UpscaleItemStatus {
    Pending,
    Paused {
        progress: f32,
        done_frames: u64,
        total_frames: u64,
        stage: String,
    },
    Upscaling {
        progress: f32,
        done_frames: u64,
        total_frames: u64,
        current_fps: f32,
        eta_secs: f32,
        stage: String,
    },
    Done {
        output_path: PathBuf,
        new_size_bytes: u64,
        out_w: u32,
        out_h: u32,
        out_fps: f64,
        duration_took_secs: f32,
    },
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct UpscaleJobConfigSnapshot {
    active_preset: UpscaleQuickPreset,
    engine: UpscaleEngine,
    target_resolution: TargetResolution,
    pre_clean: PreCleanConfig,
    realesrgan_model: RealEsrganModel,
    frame_gen_target: FrameGenTarget,
    frame_gen_engine: FrameGenEngine,
    rife_model: RifeModel,
    output_format: UpscaleOutputFormat,
    crf: u32,
    keep_audio: bool,
    encoder: EncoderKind,
    trim_start_secs: f64,
    trim_end_secs: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct UpscaleSessionFile {
    items: Vec<UpscaleItem>,
    selected_item_idx: Option<usize>,
    active_preset: UpscaleQuickPreset,
    engine: UpscaleEngine,
    target_resolution: TargetResolution,
    pre_clean: PreCleanConfig,
    realesrgan_model: RealEsrganModel,
    frame_gen_target: FrameGenTarget,
    frame_gen_engine: FrameGenEngine,
    rife_model: RifeModel,
    output_format: UpscaleOutputFormat,
    crf: u32,
    keep_audio: bool,
    encoder: EncoderKind,
    #[serde(default = "default_true_flag")]
    skip_completed: bool,
}

fn default_true_flag() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PipelineOutcome {
    Completed,
    Paused {
        done_frames: u64,
        total_frames: u64,
        progress: f32,
    },
    Cancelled,
}

enum UpscaleWorkerEvent {
    ItemProgress {
        index: usize,
        progress: f32,
        done_frames: u64,
        total_frames: u64,
        current_fps: f32,
        eta_secs: f32,
        stage: String,
    },
    PreviewFrame {
        frame: egui::ColorImage,
    },
    ItemPaused {
        index: usize,
        progress: f32,
        done_frames: u64,
        total_frames: u64,
        stage: String,
    },
    ItemDone {
        index: usize,
        output_path: PathBuf,
        new_size_bytes: u64,
        out_w: u32,
        out_h: u32,
        out_fps: f64,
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

enum AsyncPreviewEvent {
    StillReady {
        orig: egui::ColorImage,
        up: egui::ColorImage,
        left_label: String,
        right_label: String,
        status: String,
        encode_secs: f32,
    },
    SliceReady {
        ffmpeg_bin: String,
        orig_path: PathBuf,
        slice_path: PathBuf,
        start_secs: f64,
        duration_secs: f64,
        target_w: u32,
        target_h: u32,
        preview_fps: u32,
        encode_secs: f32,
        left_label: String,
        right_label: String,
        status: String,
    },
    Failed(String),
}

pub struct VideoUpscalerState {
    pub items: Vec<UpscaleItem>,
    pub selected_item_idx: Option<usize>,

    // Paramètres d'upscaling
    pub active_preset: UpscaleQuickPreset,
    pub engine: UpscaleEngine,
    pub target_resolution: TargetResolution,
    pub pre_clean: PreCleanConfig,
    pub realesrgan_model: RealEsrganModel,

    // Paramètres de Frame Generation
    pub frame_gen_target: FrameGenTarget,
    pub frame_gen_engine: FrameGenEngine,
    pub rife_model: RifeModel,

    // Sortie
    pub output_format: UpscaleOutputFormat,
    pub crf: u32,
    pub keep_audio: bool,
    pub show_live_render_view: bool,
    pub live_render_texture: Option<egui::TextureHandle>,

    // Comparateur HD avec Zoom & Loupe (jusqu'à 60 FPS)
    pub player: VideoPlayer,
    pub preview_timestamp_secs: f64,
    async_preview_rx: Option<mpsc::Receiver<AsyncPreviewEvent>>,
    pub is_generating_preview: bool,

    // Capacités matérielles & encodeurs détectés
    pub capabilities: UpscaleCapabilities,
    pub selected_encoder: usize,
    pub pending_restore_encoder: Option<EncoderKind>,
    pub caps_loaded: bool,

    // Reprise & options file
    pub skip_completed: bool,
    pub override_post_action: Option<PostAction>,
    pub discovered_checkpoints: Vec<(PathBuf, RenderCheckpoint)>,

    // Exécution en cours
    pub is_running: bool,
    pub global_status: String,
    cancel_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    force_stop_flag: Arc<AtomicBool>,
    active_pids: Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: Arc<AutoPauseGate>,
    rx: Option<mpsc::Receiver<UpscaleWorkerEvent>>,
    caps_rx: Option<mpsc::Receiver<UpscaleCapabilities>>,
}

impl Default for VideoUpscalerState {
    fn default() -> Self {
        let settings = AppSettings::load();
        let ffmpeg_bin = settings.resolve_ffmpeg();
        let esrgan_bin = settings.resolve_realesrgan();
        let rife_bin = settings.resolve_rife();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let caps =
                detect_upscale_capabilities(&ffmpeg_bin, esrgan_bin.as_deref(), rife_bin.as_deref());
            let _ = tx.send(caps);
        });

        let mut st = Self {
            items: Vec::new(),
            selected_item_idx: None,
            active_preset: UpscaleQuickPreset::CrispHd1440p,
            engine: UpscaleEngine::Fsrcnnx16Clarity,
            target_resolution: TargetResolution::P1440,
            pre_clean: PreCleanConfig::default(),
            realesrgan_model: RealEsrganModel::AnimeVideoV3,
            frame_gen_target: FrameGenTarget::Off,
            frame_gen_engine: FrameGenEngine::RifeVulkan,
            rife_model: RifeModel::V46,
            output_format: UpscaleOutputFormat::Mp4,
            crf: 18,
            keep_audio: true,
            show_live_render_view: false, // Désactivé par défaut pour 100 % de bande passante GPU/CPU
            live_render_texture: None,
            player: VideoPlayer::default(),
            preview_timestamp_secs: 0.0,
            async_preview_rx: None,
            is_generating_preview: false,
            capabilities: UpscaleCapabilities {
                ffmpeg_ready: true,
                available_encoders: vec![EncoderKind::CpuX264],
                ..Default::default()
            },
            selected_encoder: 0,
            pending_restore_encoder: None,
            caps_loaded: false,
            skip_completed: true,
            override_post_action: None,
            discovered_checkpoints: Vec::new(),
            is_running: false,
            global_status: "Prêt • Déposez vos vidéos (calibrage GPU/CPU automatique actif)"
                .to_string(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            force_stop_flag: Arc::new(AtomicBool::new(false)),
            active_pids: Arc::new(Mutex::new(Vec::new())),
            auto_pause_gate: Arc::new(AutoPauseGate::new()),
            rx: None,
            caps_rx: Some(rx),
        };
        if !cfg!(test) {
            st.restore_session_and_checkpoints(&settings);
        }
        st
    }
}

impl VideoUpscalerState {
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

    pub fn resume_from_auto_pause(&mut self, settings: &AppSettings, hw: &HardwareProfile) {
        if !self.is_running
            && self
                .items
                .iter()
                .any(|i| matches!(i.status, UpscaleItemStatus::Paused { .. }))
        {
            self.start_processing(settings, hw);
        }
    }

    pub fn overall_progress(&self) -> f32 {
        self.compute_overall_progress()
    }

    pub fn has_resumable_items(&self) -> bool {
        self.resumable_count() > 0
    }

    pub fn resumable_count(&self) -> usize {
        let paused = self
            .items
            .iter()
            .filter(|i| matches!(i.status, UpscaleItemStatus::Paused { .. }))
            .count();
        paused.max(self.discovered_checkpoints.len())
    }

    pub fn item_effective_window(item: &UpscaleItem) -> (f64, f64) {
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

    pub fn item_target_frame_counts(&self, item: &UpscaleItem) -> (u64, u64) {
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
        let (out_fps, fg_active) = self.frame_gen_target.compute_target_fps(src_fps);
        let out_frames = if !fg_active {
            src_frames
        } else {
            (effective_duration * out_fps)
                .round()
                .max(src_frames as f64) as u64
        };
        (src_frames, out_frames)
    }

    pub fn queue_frame_totals(&self) -> (u64, u64) {
        let mut remaining_sum = 0u64;
        let mut total_sum = 0u64;
        for item in &self.items {
            let (_, est_out) = self.item_target_frame_counts(item);
            match &item.status {
                UpscaleItemStatus::Pending | UpscaleItemStatus::Cancelled | UpscaleItemStatus::Failed(_) => {
                    total_sum += est_out;
                    remaining_sum += est_out;
                }
                UpscaleItemStatus::Paused {
                    done_frames,
                    total_frames,
                    ..
                }
                | UpscaleItemStatus::Upscaling {
                    done_frames,
                    total_frames,
                    ..
                } => {
                    let tot = (*total_frames).max(est_out).max(1);
                    let done = (*done_frames).min(tot);
                    total_sum += tot;
                    remaining_sum += tot.saturating_sub(done);
                }
                UpscaleItemStatus::Done { .. } => {
                    total_sum += est_out;
                }
            }
        }
        (remaining_sum, total_sum)
    }

    fn current_encoder(&self) -> EncoderKind {
        self.capabilities
            .available_encoders
            .get(self.selected_encoder)
            .copied()
            .unwrap_or(EncoderKind::CpuX264)
    }

    fn build_job_snapshot(&self, item: &UpscaleItem) -> UpscaleJobConfigSnapshot {
        UpscaleJobConfigSnapshot {
            active_preset: self.active_preset,
            engine: self.engine,
            target_resolution: self.target_resolution,
            pre_clean: self.pre_clean.clone(),
            realesrgan_model: self.realesrgan_model,
            frame_gen_target: self.frame_gen_target,
            frame_gen_engine: self.frame_gen_engine,
            rife_model: self.rife_model,
            output_format: self.output_format,
            crf: self.crf,
            keep_audio: self.keep_audio,
            encoder: self.current_encoder(),
            trim_start_secs: item.trim_start_secs,
            trim_end_secs: item.trim_end_secs,
        }
    }

    fn item_job_id_and_sig(&self, item: &UpscaleItem, output_dir: &Path) -> (String, PathBuf, String) {
        let (out_w, out_h) = self.target_resolution.compute_target_dims(item.width, item.height);
        let (out_fps, fg_active) = self.frame_gen_target.compute_target_fps(item.fps);
        let stem = item
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "video".to_string());
        let out_name = build_output_filename(
            &stem,
            self.target_resolution,
            fg_active,
            out_fps,
            self.output_format.extension(),
        );
        let out_path = output_dir.join(out_name);
        let snap = self.build_job_snapshot(item);
        let sig = upscale_pipeline_signature(&snap, out_w, out_h, out_fps);
        let job_id = compute_job_id("upscaler", &item.path, item.size_bytes, &out_path, &sig);
        (job_id, out_path, sig)
    }

    pub fn save_session(&self) {
        let sess = UpscaleSessionFile {
            items: self.items.clone(),
            selected_item_idx: self.selected_item_idx,
            active_preset: self.active_preset,
            engine: self.engine,
            target_resolution: self.target_resolution,
            pre_clean: self.pre_clean.clone(),
            realesrgan_model: self.realesrgan_model,
            frame_gen_target: self.frame_gen_target,
            frame_gen_engine: self.frame_gen_engine,
            rife_model: self.rife_model,
            output_format: self.output_format,
            crf: self.crf,
            keep_audio: self.keep_audio,
            encoder: self.current_encoder(),
            skip_completed: self.skip_completed,
        };
        let _ = save_json_atomic(&session_file_path("forge_session_upscaler.json"), &sess);
    }

    pub fn refresh_checkpoints(&mut self, output_dir: &Path) {
        self.discovered_checkpoints = scan_resumable_checkpoints(output_dir, "upscaler");
        for item in &mut self.items {
            if matches!(item.status, UpscaleItemStatus::Done { .. } | UpscaleItemStatus::Upscaling { .. }) {
                continue;
            }
            let (out_w, out_h) = self.target_resolution.compute_target_dims(item.width, item.height);
            let (out_fps, fg_active) = self.frame_gen_target.compute_target_fps(item.fps);
            let stem = item
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "video".to_string());
            let out_name = build_output_filename(
                &stem,
                self.target_resolution,
                fg_active,
                out_fps,
                self.output_format.extension(),
            );
            let out_path = output_dir.join(out_name);
            let snap = UpscaleJobConfigSnapshot {
                active_preset: self.active_preset,
                engine: self.engine,
                target_resolution: self.target_resolution,
                pre_clean: self.pre_clean.clone(),
                realesrgan_model: self.realesrgan_model,
                frame_gen_target: self.frame_gen_target,
                frame_gen_engine: self.frame_gen_engine,
                rife_model: self.rife_model,
                output_format: self.output_format,
                crf: self.crf,
                keep_audio: self.keep_audio,
                encoder: self
                    .capabilities
                    .available_encoders
                    .get(self.selected_encoder)
                    .copied()
                    .unwrap_or(EncoderKind::CpuX264),
                trim_start_secs: item.trim_start_secs,
                trim_end_secs: item.trim_end_secs,
            };
            let sig = upscale_pipeline_signature(&snap, out_w, out_h, out_fps);
            let job_id = compute_job_id("upscaler", &item.path, item.size_bytes, &out_path, &sig);

            if let Some((_, cp)) = self
                .discovered_checkpoints
                .iter()
                .find(|(_, c)| c.job_id == job_id)
            {
                item.status = UpscaleItemStatus::Paused {
                    progress: cp.progress_ratio(),
                    done_frames: cp.committed_out_frames,
                    total_frames: cp.total_out_frames.max(1),
                    stage: "Reprise".to_string(),
                };
            } else if matches!(item.status, UpscaleItemStatus::Paused { .. }) {
                item.status = UpscaleItemStatus::Pending;
            }
        }
    }

    pub fn restore_session_and_checkpoints(&mut self, settings: &AppSettings) {
        let output_dir = PathBuf::from(&settings.output_dir);
        let ffprobe_bin = settings.resolve_ffprobe();
        if let Some(sess) =
            load_json_opt::<UpscaleSessionFile>(&session_file_path("forge_session_upscaler.json"))
        {
            self.active_preset = sess.active_preset;
            self.engine = sess.engine;
            self.target_resolution = sess.target_resolution;
            self.pre_clean = sess.pre_clean;
            self.realesrgan_model = sess.realesrgan_model;
            self.frame_gen_target = sess.frame_gen_target;
            self.frame_gen_engine = sess.frame_gen_engine;
            self.rife_model = sess.rife_model;
            self.output_format = sess.output_format;
            self.crf = sess.crf;
            self.keep_audio = sess.keep_audio;
            self.skip_completed = sess.skip_completed;
            self.pending_restore_encoder = Some(sess.encoder);
            self.items = sess
                .items
                .into_iter()
                .filter(|it| it.path.is_file())
                .map(|mut it| {
                    if let UpscaleItemStatus::Upscaling {
                        progress,
                        done_frames,
                        total_frames,
                        stage,
                        ..
                    } = &it.status
                    {
                        it.status = UpscaleItemStatus::Paused {
                            progress: *progress,
                            done_frames: *done_frames,
                            total_frames: *total_frames,
                            stage: stage.clone(),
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

        self.discovered_checkpoints = scan_resumable_checkpoints(&output_dir, "upscaler");

        // Si un checkpoint valide existe sur disque mais n'était pas dans la session, l'ajouter automatiquement
        for (_, cp) in &self.discovered_checkpoints {
            if !self.items.iter().any(|i| i.path == cp.input_path) && cp.input_path.is_file() {
                let info = probe_video_info(&cp.input_path, &ffprobe_bin);
                let snap_opt: Option<UpscaleJobConfigSnapshot> =
                    serde_json::from_value(cp.config_json.clone()).ok();
                let (ts, te) = snap_opt
                    .as_ref()
                    .map(|s| (s.trim_start_secs, s.trim_end_secs))
                    .unwrap_or((0.0, 0.0));
                if let Some(snap) = snap_opt {
                    self.active_preset = snap.active_preset;
                    self.engine = snap.engine;
                    self.target_resolution = snap.target_resolution;
                    self.pre_clean = snap.pre_clean;
                    self.realesrgan_model = snap.realesrgan_model;
                    self.frame_gen_target = snap.frame_gen_target;
                    self.frame_gen_engine = snap.frame_gen_engine;
                    self.rife_model = snap.rife_model;
                    self.output_format = snap.output_format;
                    self.crf = snap.crf;
                    self.keep_audio = snap.keep_audio;
                    self.pending_restore_encoder = Some(snap.encoder);
                }
                self.items.push(UpscaleItem {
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
                    status: UpscaleItemStatus::Paused {
                        progress: cp.progress_ratio(),
                        done_frames: cp.committed_out_frames,
                        total_frames: cp.total_out_frames.max(1),
                        stage: "Reprise".to_string(),
                    },
                });
            }
        }
        if self.selected_item_idx.is_none() && !self.items.is_empty() {
            self.selected_item_idx = Some(0);
        }

        // Réconcilier le statut Paused uniquement si un checkpoint valide est présent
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

    pub fn resume_from_checkpoint_index(
        &mut self,
        cp_idx: usize,
        settings: &AppSettings,
        hw: &HardwareProfile,
    ) {
        let Some((_, cp)) = self.discovered_checkpoints.get(cp_idx).cloned() else {
            return;
        };
        if let Ok(snap) = serde_json::from_value::<UpscaleJobConfigSnapshot>(cp.config_json.clone()) {
            self.active_preset = snap.active_preset;
            self.engine = snap.engine;
            self.target_resolution = snap.target_resolution;
            self.pre_clean = snap.pre_clean;
            self.realesrgan_model = snap.realesrgan_model;
            self.frame_gen_target = snap.frame_gen_target;
            self.frame_gen_engine = snap.frame_gen_engine;
            self.rife_model = snap.rife_model;
            self.output_format = snap.output_format;
            self.crf = snap.crf;
            self.keep_audio = snap.keep_audio;
            if let Some(pos) = self
                .capabilities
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
        self.start_processing(settings, hw);
    }

    pub fn reset_item_checkpoint(&mut self, idx: usize, settings: &AppSettings) {
        let output_dir = PathBuf::from(&settings.output_dir);
        if let Some(item) = self.items.get(idx).cloned() {
            let (job_id, _, _) = self.item_job_id_and_sig(&item, &output_dir);
            let cp_dir = checkpoint_dir_for(&output_dir, &job_id);
            remove_checkpoint_dir(&cp_dir);
            // Supprimer aussi tout autre checkpoint lié à ce fichier source si demandé explicitement
            let matching_dirs: Vec<PathBuf> = self
                .discovered_checkpoints
                .iter()
                .filter(|(_, c)| c.input_path == item.path)
                .map(|(d, _)| d.clone())
                .collect();
            for d in matching_dirs {
                remove_checkpoint_dir(&d);
            }
        }
        if let Some(item) = self.items.get_mut(idx) {
            item.status = UpscaleItemStatus::Pending;
        }
        self.refresh_checkpoints(&output_dir);
        self.save_session();
    }

    pub fn discard_all_checkpoints(&mut self, settings: &AppSettings) {
        let output_dir = PathBuf::from(&settings.output_dir);
        let dirs: Vec<PathBuf> = self
            .discovered_checkpoints
            .iter()
            .map(|(d, _)| d.clone())
            .collect();
        for d in dirs {
            remove_checkpoint_dir(&d);
        }
        for item in &mut self.items {
            if matches!(item.status, UpscaleItemStatus::Paused { .. }) {
                item.status = UpscaleItemStatus::Pending;
            }
        }
        self.discovered_checkpoints.clear();
        self.refresh_checkpoints(&output_dir);
        self.save_session();
    }

    pub fn shutdown_for_exit(&mut self, settings: &AppSettings) {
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
                if let UpscaleItemStatus::Upscaling {
                    progress,
                    done_frames,
                    total_frames,
                    stage,
                    ..
                } = &item.status
                {
                    item.status = UpscaleItemStatus::Paused {
                        progress: *progress,
                        done_frames: *done_frames,
                        total_frames: *total_frames,
                        stage: stage.clone(),
                    };
                }
            }
        }
        self.save_session();
        let _ = settings;
    }

    pub fn refresh_capabilities(&mut self, settings: &AppSettings) {
        let ffmpeg_bin = settings.resolve_ffmpeg();
        let esrgan_bin = settings.resolve_realesrgan();
        let rife_bin = settings.resolve_rife();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let caps =
                detect_upscale_capabilities(&ffmpeg_bin, esrgan_bin.as_deref(), rife_bin.as_deref());
            let _ = tx.send(caps);
        });
        self.caps_rx = Some(rx);
        self.caps_loaded = false;
    }

    fn best_clarity_upscaler(&self) -> UpscaleEngine {
        if self.capabilities.has_libplacebo_vulkan {
            UpscaleEngine::Fsrcnnx16Clarity
        } else if self.capabilities.has_sr_amf {
            UpscaleEngine::AmdVsr11
        } else {
            UpscaleEngine::CpuLanczosCas
        }
    }

    fn best_frame_gen_engine(&self) -> FrameGenEngine {
        if self.capabilities.rife_path.is_some() {
            FrameGenEngine::RifeVulkan
        } else if self.capabilities.has_minterpolate {
            FrameGenEngine::FfmpegMinterpolate
        } else {
            FrameGenEngine::FastGpuBlend
        }
    }

    pub fn apply_preset(&mut self, preset: UpscaleQuickPreset) {
        self.active_preset = preset;
        match preset {
            UpscaleQuickPreset::Turbo1440p60 => {
                self.target_resolution = TargetResolution::P1440;
                self.engine = self.best_clarity_upscaler();
                self.frame_gen_target = FrameGenTarget::Lock60;
                self.frame_gen_engine = self.best_frame_gen_engine();
                self.rife_model = RifeModel::V46;
                self.pre_clean = PreCleanConfig {
                    deblock: DeblockLevel::Off,
                    deband: true,
                    denoise: DenoiseLevel::Off,
                    sharpness: 0.65,
                    clarity: ClarityBoost::CrispHd,
                    anime_restore: false,
                };
                self.crf = 18;
            }
            UpscaleQuickPreset::CrispHd1440p => {
                self.target_resolution = TargetResolution::P1440;
                self.engine = self.best_clarity_upscaler();
                self.frame_gen_target = FrameGenTarget::Off;
                self.pre_clean = PreCleanConfig {
                    deblock: DeblockLevel::Off,
                    deband: true,
                    denoise: DenoiseLevel::Off,
                    sharpness: 0.70,
                    clarity: ClarityBoost::CrispHd,
                    anime_restore: false,
                };
                self.crf = 18;
            }
            UpscaleQuickPreset::Smooth60FpsOnly => {
                self.target_resolution = TargetResolution::Original;
                self.frame_gen_target = FrameGenTarget::Lock60;
                self.frame_gen_engine = self.best_frame_gen_engine();
                self.rife_model = RifeModel::V46;
                self.pre_clean = PreCleanConfig {
                    deblock: DeblockLevel::Off,
                    deband: false,
                    denoise: DenoiseLevel::Off,
                    sharpness: 0.0,
                    clarity: ClarityBoost::Neutral,
                    anime_restore: false,
                };
                self.crf = 18;
            }
            UpscaleQuickPreset::Anime1440p => {
                self.target_resolution = TargetResolution::P1440;
                self.engine = if self.capabilities.has_libplacebo_vulkan {
                    UpscaleEngine::Anime4kVulkan
                } else {
                    self.best_clarity_upscaler()
                };
                self.frame_gen_target = FrameGenTarget::Off;
                // Toujours rife-v4.6 par défaut (~5× plus rapide que l'ancien rife-anime v1.8 et très propre en 2D !)
                self.rife_model = RifeModel::V46;
                self.pre_clean = PreCleanConfig {
                    deblock: DeblockLevel::Off,
                    deband: true,
                    denoise: DenoiseLevel::Off,
                    sharpness: 0.45,
                    clarity: ClarityBoost::CrispHd, // Couleurs 100 % fidèles (1.0 / 1.0)
                    anime_restore: true,
                };
                self.crf = 17;
            }
            UpscaleQuickPreset::DeepAiShortClip => {
                self.target_resolution = TargetResolution::P1440;
                self.engine = if self.capabilities.realesrgan_path.is_some() {
                    UpscaleEngine::RealEsrganVulkan
                } else {
                    self.best_clarity_upscaler()
                };
                self.frame_gen_target = FrameGenTarget::Off;
                self.realesrgan_model = RealEsrganModel::AnimeVideoV3;
                self.pre_clean = PreCleanConfig {
                    deblock: DeblockLevel::Off,
                    deband: false,
                    denoise: DenoiseLevel::Off,
                    sharpness: 0.0,
                    clarity: ClarityBoost::Neutral,
                    anime_restore: false,
                };
                self.crf = 17;
            }
            UpscaleQuickPreset::Custom => {}
        }
    }

    /// Estime la durée réaliste du rendu sur le matériel détecté AVANT de lancer le traitement
    /// (calibré sur mesures réelles : modèle RIFE, contention GPU partagé, I/O JPG vs PNG, filtres CPU et encodeur).
    pub fn estimate_item_seconds(
        &self,
        item: &UpscaleItem,
        tuning: &AutoTuning,
        use_jpg: bool,
    ) -> f32 {
        let dur = if item.trim_end_secs > item.trim_start_secs {
            item.trim_end_secs - item.trim_start_secs
        } else {
            (item.duration_secs - item.trim_start_secs).max(1.0)
        } as f32;

        let (out_w, out_h) = self
            .target_resolution
            .compute_target_dims(item.width, item.height);
        let (out_fps, fg_active) = self.frame_gen_target.compute_target_fps(item.fps);
        let out_frames = dur * out_fps as f32;

        let src_px_ratio =
            ((item.width.max(640) * item.height.max(360)) as f32) / (1280.0 * 720.0);
        let dst_px_ratio = ((out_w * out_h) as f32) / (2560.0 * 1440.0);
        let img_io_mult = if use_jpg { 1.0 } else { 0.65 };

        let fg_fps = if !fg_active {
            f32::INFINITY
        } else {
            match self.frame_gen_engine {
                FrameGenEngine::RifeVulkan => {
                    // Mesuré sur RX 9060 XT : rife-anime (v1.8, 60 Mo) tourne à ~0.19× la vitesse de rife-v4.6 !
                    let rife_model_mult = match self.rife_model {
                        RifeModel::V46 => 1.0,
                        RifeModel::Anime => 0.19,
                    };
                    (tuning.est_rife_720p_fps * rife_model_mult * img_io_mult
                        / src_px_ratio.powf(0.85))
                    .max(2.0)
                }
                FrameGenEngine::FfmpegMinterpolate => (6.0 / src_px_ratio).max(1.5),
                FrameGenEngine::FastGpuBlend => (tuning.est_gpu_upscale_1440p_fps * 1.3).max(18.0),
            }
        };

        let up_fps = if !self.target_resolution.is_upscaling() {
            f32::INFINITY
        } else {
            match self.engine {
                UpscaleEngine::AmdVsr11 => {
                    (tuning.est_gpu_upscale_1440p_fps * 1.22 / dst_px_ratio.max(0.55)).max(14.0)
                }
                UpscaleEngine::Fsr1Vulkan => {
                    (tuning.est_gpu_upscale_1440p_fps * 1.30 / dst_px_ratio.max(0.55)).max(15.0)
                }
                UpscaleEngine::EwaLanczosVulkan => {
                    (tuning.est_gpu_upscale_1440p_fps * 1.05 / dst_px_ratio.max(0.55)).max(12.0)
                }
                UpscaleEngine::Fsrcnnx16Clarity => {
                    (tuning.est_gpu_upscale_1440p_fps * 0.95 / dst_px_ratio.max(0.55)).max(10.0)
                }
                UpscaleEngine::Anime4kVulkan => {
                    let restore_mult = if self.pre_clean.anime_restore { 0.86 } else { 0.96 };
                    (tuning.est_gpu_upscale_1440p_fps * restore_mult / dst_px_ratio.max(0.55))
                        .max(9.0)
                }
                UpscaleEngine::RealEsrganVulkan => {
                    let model_mult = match self.realesrgan_model {
                        RealEsrganModel::AnimeVideoV3 => 1.0,
                        RealEsrganModel::X4PlusAnime => 0.35,
                        RealEsrganModel::X4Plus => 0.18,
                    };
                    (tuning.est_esrgan_720p_fps * model_mult * img_io_mult
                        / src_px_ratio.max(0.5))
                    .max(0.4)
                }
                UpscaleEngine::CpuLanczosCas => (22.0 / dst_px_ratio.max(0.55)).max(5.0),
            }
        };

        // Modélisation réaliste de la contention quand Frame Gen + Upscaler partagent le même GPU :
        // - RIFE + Real-ESRGAN tournent séquentiellement dans l'étage 2 -> 1/(1/fg + 1/up)
        // - RIFE Vulkan + Upscaler GPU (libplacebo/AMF) se partagent le même GPU + pipe RGB24 ->
        //   chevauchement partiel (~65 % de coût cumulé sur la file rapide + ~10 % de surcoût pipe/I/O).
        let mut effective_fps = if fg_active && self.target_resolution.is_upscaling() {
            if self.engine.is_realesrgan() {
                1.0 / (1.0 / fg_fps + 1.0 / up_fps)
            } else if self.frame_gen_engine == FrameGenEngine::RifeVulkan {
                let slow = fg_fps.min(up_fps);
                let fast = fg_fps.max(up_fps);
                (1.0 / (1.0 / slow + 0.65 / fast)) * 0.90
            } else {
                fg_fps.min(up_fps) * 0.88
            }
        } else if fg_active && self.frame_gen_engine == FrameGenEngine::RifeVulkan {
            fg_fps * 0.90
        } else {
            fg_fps.min(up_fps)
        };

        // Coût des filtres CPU optionnels (deblock / denoise)
        if self.pre_clean.deblock != DeblockLevel::Off {
            effective_fps *= 0.82;
        }
        if self.pre_clean.denoise != DenoiseLevel::Off {
            effective_fps *= 0.78;
        }

        // Plafond si l'utilisateur a choisi un encodeur logiciel CPU (x264/x265) au lieu du GPU
        if let Some(enc) = self.capabilities.available_encoders.get(self.selected_encoder) {
            let cpu_cap = match enc {
                EncoderKind::CpuX264 => Some(28.0 / dst_px_ratio.max(0.55)),
                EncoderKind::CpuX265 => Some(9.5 / dst_px_ratio.max(0.55)),
                _ => None,
            };
            if let Some(cap) = cpu_cap {
                effective_fps = effective_fps.min(cap.max(2.0));
            }
        }

        if !effective_fps.is_finite() || effective_fps <= 0.1 {
            return dur * 0.25;
        }
        (out_frames / effective_fps).max(1.0)
    }

    pub fn poll_events(&mut self, ctx: &egui::Context, settings: &AppSettings) {
        if let Some(crx) = &self.caps_rx {
            if let Ok(caps) = crx.try_recv() {
                self.capabilities = caps;
                self.caps_loaded = true;
                self.caps_rx = None;

                if let Some(saved_enc) = self.pending_restore_encoder.take() {
                    if let Some(pos) = self
                        .capabilities
                        .available_encoders
                        .iter()
                        .position(|&e| e == saved_enc)
                    {
                        self.selected_encoder = pos;
                    }
                } else if settings.auto_gpu_encoder {
                    if let Some(pos) = self.capabilities.available_encoders.iter().position(|e| {
                        matches!(
                            e,
                            EncoderKind::AmfHevc
                                | EncoderKind::NvencHevc
                                | EncoderKind::QsvHevc
                                | EncoderKind::AmfH264
                                | EncoderKind::NvencH264
                                | EncoderKind::QsvH264
                        )
                    }) {
                        self.selected_encoder = pos;
                    }
                }

                if !self.engine.is_available(&self.capabilities) {
                    self.engine = self.best_clarity_upscaler();
                }
                if !self.frame_gen_engine.is_available(&self.capabilities) {
                    self.frame_gen_engine = self.best_frame_gen_engine();
                }
            }
        }

        if let Some(arx) = &self.async_preview_rx {
            if let Ok(ev) = arx.try_recv() {
                self.is_generating_preview = false;
                self.async_preview_rx = None;
                match ev {
                    AsyncPreviewEvent::StillReady {
                        orig,
                        up,
                        left_label,
                        right_label,
                        status,
                        encode_secs,
                    } => {
                        self.player.set_static_native_pair(
                            ctx,
                            orig,
                            up,
                            left_label,
                            right_label,
                            status,
                            encode_secs,
                        );
                    }
                    AsyncPreviewEvent::SliceReady {
                        ffmpeg_bin,
                        orig_path,
                        slice_path,
                        start_secs,
                        duration_secs,
                        target_w,
                        target_h,
                        preview_fps,
                        encode_secs,
                        left_label,
                        right_label,
                        status,
                    } => {
                        self.player.still_native_mode = false;
                        self.player.play_precomputed_slice_preview(
                            &ffmpeg_bin,
                            &orig_path,
                            slice_path,
                            start_secs,
                            duration_secs,
                            target_w,
                            target_h,
                            preview_fps,
                            encode_secs,
                            left_label,
                            right_label,
                            status,
                        );
                    }
                    AsyncPreviewEvent::Failed(err) => {
                        self.player.last_error = Some(err.clone());
                        self.player.status = format!("Erreur aperçu : {}", err);
                    }
                }
            }
        }

        self.player.update(ctx);

        let total_items = self.items.len();
        let mut finished = false;
        if let Some(rx) = self.rx.take() {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    UpscaleWorkerEvent::ItemProgress {
                        index,
                        progress,
                        done_frames,
                        total_frames,
                        current_fps,
                        eta_secs,
                        stage,
                    } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = UpscaleItemStatus::Upscaling {
                                progress,
                                done_frames,
                                total_frames,
                                current_fps,
                                eta_secs,
                                stage: stage.clone(),
                            };
                            let fps_txt = if current_fps > 0.0 {
                                format!(" ({:.1} fps)", current_fps)
                            } else {
                                String::new()
                            };
                            let rem_frames = total_frames.saturating_sub(done_frames);
                            let frames_txt = format!(
                                " • {} / {} fr. rest.",
                                format_frame_count(rem_frames),
                                format_frame_count(total_frames)
                            );
                            let eta_txt = if eta_secs > 0.0 {
                                format!(" • restant: {}", format_duration_short(eta_secs))
                            } else {
                                String::new()
                            };
                            self.global_status = format!(
                                "Traitement ({}/{}) • {} : {:.0}%{}{}{}",
                                index + 1,
                                total_items,
                                stage,
                                progress * 100.0,
                                fps_txt,
                                frames_txt,
                                eta_txt
                            );
                        }
                    }
                    UpscaleWorkerEvent::PreviewFrame { frame } => {
                        if let Some(tex) = &mut self.live_render_texture {
                            tex.set(frame, egui::TextureOptions::LINEAR);
                        } else {
                            self.live_render_texture = Some(ctx.load_texture(
                                "upscale_live_render_tex",
                                frame,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                    }
                    UpscaleWorkerEvent::ItemPaused {
                        index,
                        progress,
                        done_frames,
                        total_frames,
                        stage,
                    } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = UpscaleItemStatus::Paused {
                                progress,
                                done_frames,
                                total_frames,
                                stage,
                            };
                        }
                        self.save_session();
                    }
                    UpscaleWorkerEvent::ItemDone {
                        index,
                        output_path,
                        new_size_bytes,
                        out_w,
                        out_h,
                        out_fps,
                        duration_took_secs,
                    } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = UpscaleItemStatus::Done {
                                output_path,
                                new_size_bytes,
                                out_w,
                                out_h,
                                out_fps,
                                duration_took_secs,
                            };
                        }
                        self.save_session();
                    }
                    UpscaleWorkerEvent::ItemFailed { index, error } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = UpscaleItemStatus::Failed(error);
                        }
                        self.save_session();
                    }
                    UpscaleWorkerEvent::ItemCancelled { index } => {
                        if let Some(item) = self.items.get_mut(index) {
                            item.status = UpscaleItemStatus::Cancelled;
                        }
                        self.save_session();
                    }
                    UpscaleWorkerEvent::AllFinished { cancelled, paused } => {
                        self.is_running = false;
                        self.live_render_texture = None;
                        finished = true;
                        self.refresh_checkpoints(&PathBuf::from(&settings.output_dir));
                        self.save_session();
                        if paused {
                            self.global_status =
                                "⏸ Rendu mis en pause — progression sauvegardée (reprise possible même après fermeture)"
                                    .to_string();
                        } else if cancelled {
                            self.global_status =
                                "Amélioration annulée par l'utilisateur".to_string();
                        } else {
                            let ok_count = self
                                .items
                                .iter()
                                .filter(|i| matches!(i.status, UpscaleItemStatus::Done { .. }))
                                .count();
                            self.global_status = format!(
                                "✓ Terminé • {}/{} vidéo(s) améliorée(s)",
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
        if self.is_generating_preview {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
    }

    pub fn add_paths(&mut self, paths: Vec<PathBuf>, ffprobe_bin: &str) {
        let valid_exts = ["mp4", "mkv", "mov", "avi", "webm", "flv", "m4v", "wmv", "ts"];
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| valid_exts.contains(&e.to_lowercase().as_str()))
                .unwrap_or(false);
            if !ext_ok || self.items.iter().any(|i| i.path == path) {
                continue;
            }
            let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "video".to_string());
            let info = probe_video_info(&path, ffprobe_bin);

            self.items.push(UpscaleItem {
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
                status: UpscaleItemStatus::Pending,
            });
        }

        if self.selected_item_idx.is_none() && !self.items.is_empty() {
            self.selected_item_idx = Some(0);
            if let Some(first) = self.items.first() {
                self.preview_timestamp_secs = (first.duration_secs * 0.5).max(0.0);
            }
        }
        let settings_now = AppSettings::load();
        self.refresh_checkpoints(&PathBuf::from(&settings_now.output_dir));
        self.save_session();
    }

    pub fn show(&mut self, ui: &mut egui::Ui, settings: &AppSettings, hw: &HardwareProfile) {
        let ffprobe_bin = settings.resolve_ffprobe();
        let tuning = hw.compute_tuning(settings.performance_mode);

        // Drag & drop
        let dropped = ui.ctx().input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() && !self.is_running {
            let paths: Vec<PathBuf> = dropped.into_iter().filter_map(|f| f.path).collect();
            self.add_paths(paths, &ffprobe_bin);
        }

        // En-tête compacte avec badges matériels
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Amélioration vidéo")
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
                if !self.caps_loaded {
                    status_tag(
                        ui,
                        "Analyse GPU...",
                        Palette::TEXT_MUTED,
                        Palette::BG_ELEVATED,
                    );
                } else if !self.capabilities.ffmpeg_ready {
                    status_tag(ui, "FFmpeg introuvable", Palette::DANGER, Palette::DANGER_SOFT);
                } else {
                    if self.capabilities.realesrgan_path.is_some() {
                        status_tag(
                            ui,
                            "Real-ESRGAN",
                            Palette::SUCCESS,
                            Palette::SUCCESS_SOFT,
                        );
                    }
                    if self.capabilities.rife_path.is_some() {
                        status_tag(ui, "RIFE GPU", Palette::SUCCESS, Palette::SUCCESS_SOFT);
                    }
                    if self.capabilities.has_libplacebo_vulkan {
                        status_tag(ui, "Vulkan", Palette::SUCCESS, Palette::SUCCESS_SOFT);
                    }
                    if self.capabilities.has_sr_amf {
                        status_tag(ui, "AMD VSR", Palette::SUCCESS, Palette::SUCCESS_SOFT);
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
                        self.resume_from_checkpoint_index(cp_i, settings, hw);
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
                            UpscaleQuickPreset::Turbo1440p60,
                            UpscaleQuickPreset::CrispHd1440p,
                            UpscaleQuickPreset::Smooth60FpsOnly,
                            UpscaleQuickPreset::Anime1440p,
                            UpscaleQuickPreset::DeepAiShortClip,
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
                                        RichText::new("Glissez-déposez vos vidéos ici (720p, 1080p...)")
                                            .size(13.0)
                                            .color(Palette::TEXT_SECONDARY),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "Calibré auto sur {} : pipeline parallèle {}T + GPU Vulkan/AMF",
                                            hw.compact_summary(),
                                            tuning.io_threads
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

                            let (tw, th) = self
                                .target_resolution
                                .compute_target_dims(item.width, item.height);
                            let already_high_res = self
                                .target_resolution
                                .is_already_at_or_above(item.width, item.height);
                            let (target_fps, fg_will_run) =
                                self.frame_gen_target.compute_target_fps(item.fps);
                            let (_, est_out_frames) = self.item_target_frame_counts(item);
                            let est_secs = self.estimate_item_seconds(
                                item,
                                &tuning,
                                settings.fast_jpg_temp_frames,
                            );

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
                                                if item.width > 0 && item.height > 0 {
                                                    let res_str = if self.target_resolution.is_upscaling() {
                                                        format!(
                                                            "{}×{} → {}×{}",
                                                            item.width, item.height, tw, th
                                                        )
                                                    } else {
                                                        format!("{}×{}", item.width, item.height)
                                                    };
                                                    let fps_str = if fg_will_run {
                                                        format!(
                                                            " • {:.0}→{:.0} FPS",
                                                            item.fps, target_fps
                                                        )
                                                    } else {
                                                        format!(" • {:.0} FPS", item.fps)
                                                    };
                                                    ui.label(
                                                        RichText::new(format!("{}{}", res_str, fps_str))
                                                            .size(11.5)
                                                            .strong()
                                                            .color(if already_high_res {
                                                                Palette::WARNING
                                                            } else {
                                                                Palette::ACCENT
                                                            }),
                                                    );
                                                }
                                            });

                                            let is_active_or_done = matches!(
                                                item.status,
                                                UpscaleItemStatus::Upscaling { .. }
                                                    | UpscaleItemStatus::Paused { .. }
                                                    | UpscaleItemStatus::Done { .. }
                                            );
                                            let slow_rife_anime = fg_will_run
                                                && self.frame_gen_engine
                                                    == FrameGenEngine::RifeVulkan
                                                && self.rife_model == RifeModel::Anime;
                                            let est_color =
                                                if !is_active_or_done && (est_secs > 2400.0 || slow_rife_anime) {
                                                    Palette::WARNING
                                                } else {
                                                    Palette::TEXT_MUTED
                                                };
                                            let subtitle = if is_active_or_done {
                                                format!(
                                                    "{} • {:.0}s • {}",
                                                    format_bytes(item.size_bytes),
                                                    item.duration_secs,
                                                    item.original_codec,
                                                )
                                            } else {
                                                let long_hint = if slow_rife_anime {
                                                    " (rife-anime ~5× plus lent — passez en rife-v4.6)"
                                                } else if est_secs > 2400.0
                                                    && self.target_resolution.is_upscaling()
                                                    && self.engine.is_realesrgan()
                                                {
                                                    " (IA lourde — passez en Anime4K HQ ou FSRCNNX-16)"
                                                } else {
                                                    ""
                                                };
                                                format!(
                                                    "{} • {:.0}s • {} • {} frames • ⏱ ~{} estimé{}",
                                                    format_bytes(item.size_bytes),
                                                    item.duration_secs,
                                                    item.original_codec,
                                                    format_frame_count(est_out_frames),
                                                    format_duration_short(est_secs),
                                                    long_hint
                                                )
                                            };
                                            ui.label(
                                                RichText::new(subtitle)
                                                    .size(11.0)
                                                    .color(est_color),
                                            );
                                        });

                                        if item_click
                                            .response
                                            .interact(egui::Sense::click())
                                            .clicked()
                                        {
                                            self.selected_item_idx = Some(idx);
                                            self.preview_timestamp_secs =
                                                (item.duration_secs * 0.5).max(0.0);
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
                                                    UpscaleItemStatus::Pending => {
                                                        ui.label(
                                                            RichText::new("Prêt")
                                                                .size(11.5)
                                                                .color(Palette::TEXT_MUTED),
                                                        );
                                                    }
                                                    UpscaleItemStatus::Paused {
                                                        progress,
                                                        ..
                                                    } => {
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
                                                    UpscaleItemStatus::Upscaling {
                                                        progress,
                                                        current_fps,
                                                        eta_secs,
                                                        stage,
                                                        ..
                                                    } => {
                                                        let eta_part = if *eta_secs > 0.0 {
                                                            format!(
                                                                " • {}",
                                                                format_duration_short(*eta_secs)
                                                            )
                                                        } else {
                                                            String::new()
                                                        };
                                                        let speed_mult = if *current_fps > 0.0 && target_fps > 1.0 {
                                                            format!(" • ×{:.2}", *current_fps as f64 / target_fps)
                                                        } else {
                                                            String::new()
                                                        };
                                                        let label = if *current_fps > 0.0 {
                                                            format!(
                                                                "{} • {:.0}% ({:.1} fps{}){}",
                                                                stage,
                                                                progress * 100.0,
                                                                current_fps,
                                                                speed_mult,
                                                                eta_part
                                                            )
                                                        } else {
                                                            format!(
                                                                "{} • {:.0}%{}",
                                                                stage,
                                                                progress * 100.0,
                                                                eta_part
                                                            )
                                                        };
                                                        status_tag(
                                                            ui,
                                                            &label,
                                                            Palette::ACCENT,
                                                            Palette::ACCENT_SOFT,
                                                        );
                                                    }
                                                    UpscaleItemStatus::Done {
                                                        output_path,
                                                        new_size_bytes,
                                                        out_w,
                                                        out_h,
                                                        out_fps,
                                                        duration_took_secs,
                                                    } => {
                                                        status_tag(
                                                            ui,
                                                            &format!(
                                                                "{}×{} @ {:.0}fps • {} en {}",
                                                                out_w,
                                                                out_h,
                                                                out_fps,
                                                                format_bytes(*new_size_bytes),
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
                                                    UpscaleItemStatus::Failed(err) => {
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
                                                    UpscaleItemStatus::Cancelled => {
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

                                    // Mini barre de progression + compteur exact de frames restantes / totales
                                    match &item.status {
                                        UpscaleItemStatus::Upscaling {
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
                                        UpscaleItemStatus::Paused {
                                            progress,
                                            done_frames,
                                            total_frames,
                                            ..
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
                            self.save_session();
                        }
                    }
                });

                ui.add_space(8.0);

                // Section 2 : Comparateur Avant / Après HD (jusqu'à 60 FPS + Loupe 1:1)
                if self.player.has_any_visual() || self.is_generating_preview {
                    self.render_comparator(ui, settings, hw);
                    ui.add_space(8.0);
                }

                // Section 2b : Flux en direct (si activé dans avancés)
                if self.is_running && self.show_live_render_view {
                    card_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("●").size(14.0).color(Palette::DANGER));
                            ui.label(
                                RichText::new("Flux amélioré en direct")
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
                        }
                    });
                    ui.add_space(8.0);
                }

                // Section 3 : Panneau principal structuré en 2 COLONNES (Qualité visuelle | Fluidité & Sortie)
                ui.add_enabled_ui(!self.is_running, |ui| {
                    ui.columns(2, |cols| {
                        // COLONNE GAUCHE : Upscaling & Clarté visuelle
                        card_frame().show(&mut cols[0], |ui| {
                            ui.label(
                                RichText::new("✨ Qualité visuelle & Upscaling")
                                    .size(13.5)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                            ui.add_space(8.0);

                            ui.label(
                                RichText::new("Résolution cible")
                                    .size(11.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            ui.horizontal_wrapped(|ui| {
                                for res in [
                                    TargetResolution::Original,
                                    TargetResolution::P1080,
                                    TargetResolution::P1440,
                                    TargetResolution::P2160,
                                    TargetResolution::Scale2x,
                                ] {
                                    let active = self.target_resolution == res;
                                    if ui.selectable_label(active, res.label()).clicked() {
                                        self.target_resolution = res;
                                        self.active_preset = UpscaleQuickPreset::Custom;
                                    }
                                }
                            });

                            if self.target_resolution.is_upscaling() {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("Moteur d'upscaling GPU / IA")
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                egui::ComboBox::from_id_salt("upscale_engine_combo")
                                    .selected_text(self.engine.label())
                                    .width(ui.available_width().clamp(220.0, 420.0))
                                    .show_ui(ui, |ui| {
                                        for eng in UpscaleEngine::all() {
                                            let avail = eng.is_available(&self.capabilities);
                                            let suffix = if avail {
                                                ""
                                            } else if eng.is_realesrgan() {
                                                " [Non installé]"
                                            } else {
                                                " [Indisponible]"
                                            };
                                            let txt = format!("{}{}", eng.label(), suffix);
                                            ui.add_enabled_ui(
                                                avail || eng.is_realesrgan(),
                                                |ui| {
                                                    if ui
                                                        .selectable_value(
                                                            &mut self.engine,
                                                            eng,
                                                            txt,
                                                        )
                                                        .clicked()
                                                    {
                                                        self.active_preset =
                                                            UpscaleQuickPreset::Custom;
                                                    }
                                                },
                                            );
                                        }
                                    });
                                ui.label(
                                    RichText::new(self.engine.description())
                                        .size(11.0)
                                        .color(Palette::TEXT_MUTED),
                                );

                                if self.engine.is_realesrgan() {
                                    ui.add_space(6.0);
                                    if self.capabilities.realesrgan_path.is_some() {
                                        egui::ComboBox::from_id_salt("realesrgan_model_combo")
                                            .selected_text(self.realesrgan_model.label())
                                            .width(ui.available_width().clamp(220.0, 420.0))
                                            .show_ui(ui, |ui| {
                                                for m in [
                                                    RealEsrganModel::AnimeVideoV3,
                                                    RealEsrganModel::X4Plus,
                                                    RealEsrganModel::X4PlusAnime,
                                                ] {
                                                    ui.selectable_value(
                                                        &mut self.realesrgan_model,
                                                        m,
                                                        m.label(),
                                                    );
                                                }
                                            });
                                    } else {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("⚠ Non installé")
                                                    .size(11.5)
                                                    .color(Palette::WARNING),
                                            );
                                            if AnimatedButton::subtle("🌐 Télécharger")
                                                .show(ui)
                                                .clicked()
                                            {
                                                open_url(REALESRGAN_RELEASES_URL);
                                            }
                                        });
                                    }
                                } else {
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new("Clarté & Netteté HD (100 % GPU)")
                                            .size(11.5)
                                            .color(Palette::TEXT_SECONDARY),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        for c in [
                                            ClarityBoost::Neutral,
                                            ClarityBoost::CrispHd,
                                            ClarityBoost::Vivid,
                                        ] {
                                            if ui
                                                .selectable_label(
                                                    self.pre_clean.clarity == c,
                                                    c.label(),
                                                )
                                                .clicked()
                                            {
                                                self.pre_clean.clarity = c;
                                                self.active_preset = UpscaleQuickPreset::Custom;
                                            }
                                        }
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Piqué :")
                                                .size(11.5)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                        if ui
                                            .add(
                                                egui::Slider::new(
                                                    &mut self.pre_clean.sharpness,
                                                    0.0..=1.0,
                                                )
                                                .fixed_decimals(2),
                                            )
                                            .changed()
                                        {
                                            self.active_preset = UpscaleQuickPreset::Custom;
                                        }
                                    });
                                }

                                if self.engine == UpscaleEngine::Anime4kVulkan {
                                    ui.checkbox(
                                        &mut self.pre_clean.anime_restore,
                                        "Restauration HQ des traits (Restore VL + Thin + Darken)",
                                    );
                                }
                            } else {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "Résolution source conservée — seule la Frame Generation sera appliquée.",
                                    )
                                    .size(11.5)
                                    .color(Palette::TEXT_MUTED),
                                );
                            }
                        });

                        // COLONNE DROITE : Frame Generation & Sortie
                        card_frame().show(&mut cols[1], |ui| {
                            ui.label(
                                RichText::new("⚡ Fluidité (Frame Gen) & Sortie")
                                    .size(13.5)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                            ui.add_space(8.0);

                            ui.label(
                                RichText::new("Cadence cible (Frame Generation)")
                                    .size(11.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            ui.horizontal_wrapped(|ui| {
                                for fg in [
                                    FrameGenTarget::Off,
                                    FrameGenTarget::Mult2x,
                                    FrameGenTarget::Lock60,
                                    FrameGenTarget::Lock120,
                                ] {
                                    if ui
                                        .selectable_label(self.frame_gen_target == fg, fg.label())
                                        .clicked()
                                    {
                                        self.frame_gen_target = fg;
                                        self.active_preset = UpscaleQuickPreset::Custom;
                                    }
                                }
                            });

                            if self.frame_gen_target.is_enabled() {
                                ui.add_space(6.0);
                                egui::ComboBox::from_id_salt("frame_gen_engine_combo")
                                    .selected_text(self.frame_gen_engine.label())
                                    .width(ui.available_width().clamp(220.0, 420.0))
                                    .show_ui(ui, |ui| {
                                        for eng in FrameGenEngine::all() {
                                            let avail = eng.is_available(&self.capabilities);
                                            let txt = if avail {
                                                eng.label().to_string()
                                            } else {
                                                format!("{} [Indisponible]", eng.label())
                                            };
                                            ui.add_enabled_ui(
                                                avail || eng == FrameGenEngine::RifeVulkan,
                                                |ui| {
                                                    if ui
                                                        .selectable_value(
                                                            &mut self.frame_gen_engine,
                                                            eng,
                                                            txt,
                                                        )
                                                        .clicked()
                                                    {
                                                        self.active_preset =
                                                            UpscaleQuickPreset::Custom;
                                                    }
                                                },
                                            );
                                        }
                                    });

                                if self.frame_gen_engine == FrameGenEngine::RifeVulkan {
                                    ui.add_space(4.0);
                                    if self.capabilities.rife_path.is_some() {
                                        egui::ComboBox::from_id_salt("rife_model_combo")
                                            .selected_text(self.rife_model.label())
                                            .width(ui.available_width().clamp(220.0, 420.0))
                                            .show_ui(ui, |ui| {
                                                for m in [RifeModel::V46, RifeModel::Anime] {
                                                    ui.selectable_value(
                                                        &mut self.rife_model,
                                                        m,
                                                        m.label(),
                                                    );
                                                }
                                            });
                                        if self.rife_model == RifeModel::Anime {
                                            ui.label(
                                                RichText::new(
                                                    "⚠ rife-anime (v1.8) est ~5× plus lent que rife-v4.6 (~12 fps vs ~45+ fps).",
                                                )
                                                .size(10.5)
                                                .color(Palette::WARNING),
                                            );
                                        }
                                    } else {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("⚠ RIFE non détecté")
                                                    .size(11.5)
                                                    .color(Palette::WARNING),
                                            );
                                            if AnimatedButton::subtle("🌐 Télécharger")
                                                .show(ui)
                                                .clicked()
                                            {
                                                open_url(RIFE_RELEASES_URL);
                                            }
                                        });
                                    }
                                }
                            }

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(6.0);

                            // Encodeur + Format + Qualité
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_salt("upscale_encoder_combo")
                                    .selected_text(
                                        self.capabilities
                                            .available_encoders
                                            .get(self.selected_encoder)
                                            .map(|e| e.label())
                                            .unwrap_or("CPU"),
                                    )
                                    .width((ui.available_width() - 105.0).clamp(160.0, 290.0))
                                    .show_ui(ui, |ui| {
                                        for (idx, enc) in self
                                            .capabilities
                                            .available_encoders
                                            .iter()
                                            .enumerate()
                                        {
                                            ui.selectable_value(
                                                &mut self.selected_encoder,
                                                idx,
                                                enc.label(),
                                            );
                                        }
                                    });
                                for fmt in [UpscaleOutputFormat::Mp4, UpscaleOutputFormat::Mkv] {
                                    if ui
                                        .selectable_label(self.output_format == fmt, fmt.label())
                                        .clicked()
                                    {
                                        self.output_format = fmt;
                                    }
                                }
                            });

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Qualité CRF/CQP :")
                                        .size(11.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                ui.add(egui::Slider::new(&mut self.crf, 14..=28));
                            });

                            ui.add_space(4.0);
                            let temp_mode = if settings.fast_jpg_temp_frames {
                                "JPG q=95 rapide"
                            } else {
                                "PNG sans perte"
                            };
                            ui.label(
                                RichText::new(format!(
                                    "⚙ Auto ({}) : {}T I/O • lots {} img • {} • {}",
                                    hw.tier.short_badge(),
                                    tuning.io_threads,
                                    tuning.rife_batch_step,
                                    temp_mode,
                                    tuning.hw_encoder_speed
                                ))
                                .size(10.5)
                                .color(Palette::SUCCESS),
                            );
                        });
                    });

                    ui.add_space(8.0);

                    // Section 3b : Options avancées repliables (Trim, Pré-nettoyage CPU, Audio, Flux direct)
                    card_frame().show(ui, |ui| {
                        egui::CollapsingHeader::new(
                            RichText::new("⚙ Réglages avancés (Découpe temporelle, Anti-blocs, Audio, Flux direct)")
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
                                        ui.label(RichText::new("Début").size(11.5).color(Palette::TEXT_MUTED));
                                        ui.add(
                                            egui::DragValue::new(&mut item.trim_start_secs)
                                                .range(0.0..=max_d)
                                                .speed(0.5)
                                                .suffix(" s"),
                                        );
                                        ui.label(RichText::new("Fin (0=max)").size(11.5).color(Palette::TEXT_MUTED));
                                        ui.add(
                                            egui::DragValue::new(&mut item.trim_end_secs)
                                                .range(0.0..=max_d)
                                                .speed(0.5)
                                                .suffix(" s"),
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

                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("Anti-blocs (CPU) :")
                                        .size(12.0)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                for lvl in [DeblockLevel::Off, DeblockLevel::Weak, DeblockLevel::Strong] {
                                    if ui
                                        .selectable_label(self.pre_clean.deblock == lvl, lvl.label())
                                        .clicked()
                                    {
                                        self.pre_clean.deblock = lvl;
                                    }
                                }
                                ui.add_space(12.0);
                                ui.label(
                                    RichText::new("Débruitage :")
                                        .size(12.0)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                for d in [DenoiseLevel::Off, DenoiseLevel::Light, DenoiseLevel::Medium] {
                                    if ui
                                        .selectable_label(self.pre_clean.denoise == d, d.label())
                                        .clicked()
                                    {
                                        self.pre_clean.denoise = d;
                                    }
                                }
                                ui.add_space(12.0);
                                ui.checkbox(&mut self.pre_clean.deband, "Anti-banding GPU");
                            });

                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(
                                    &mut self.keep_audio,
                                    "Conserver l'audio original (copie sans perte)",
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

                // Section 4 : Barre d'actions & Progression
                card_frame().show(ui, |ui| {
                    let overall = self.compute_overall_progress();

                    ui.horizontal(|ui| {
                        let status_text = if self.is_running && self.auto_pause_gate.is_paused() {
                            "⏸ Pause automatique — Ressources occupées par un autre processus".to_string()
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
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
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
                                },
                            );
                        }
                    });

                    if self.is_running {
                        let active_frames = self.items.iter().find_map(|i| match &i.status {
                            UpscaleItemStatus::Upscaling {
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

                    let has_work_selected =
                        self.target_resolution.is_upscaling() || self.frame_gen_target.is_enabled();
                    let upscale_ok = !self.target_resolution.is_upscaling()
                        || self.engine.is_available(&self.capabilities);
                    let fg_ok = !self.frame_gen_target.is_enabled()
                        || self.frame_gen_engine.is_available(&self.capabilities);

                    if !has_work_selected {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "⚠ Choisissez une résolution cible et/ou activez la Frame Generation.",
                            )
                            .size(11.5)
                            .color(Palette::WARNING),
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
                            .any(|i| matches!(i.status, UpscaleItemStatus::Done { .. }));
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
                        egui::ComboBox::from_id_salt("upscale_quick_post_action")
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

                    let can_start = !self.is_running
                        && !self.items.is_empty()
                        && self.capabilities.ffmpeg_ready
                        && has_work_selected
                        && upscale_ok
                        && fg_ok;
                    let any_paused = self
                        .items
                        .iter()
                        .any(|i| matches!(i.status, UpscaleItemStatus::Paused { .. }));

                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(can_start, |ui| {
                            let start_label = if any_paused {
                                "▶ Reprendre le rendu"
                            } else {
                                "✨ Lancer le rendu"
                            };
                            if AnimatedButton::primary(start_label)
                                .min_size(egui::vec2(168.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.start_processing(settings, hw);
                            }
                        });

                        let can_preview = can_start
                            && self.selected_item_idx.is_some()
                            && !self.is_generating_preview;
                        ui.add_enabled_ui(can_preview, |ui| {
                            let prev_label = if self.target_resolution.is_upscaling()
                                && self.engine.is_realesrgan()
                                && !self.frame_gen_target.is_enabled()
                            {
                                "🔍 Comparer 1 image (Loupe IA)"
                            } else if self.frame_gen_target.is_enabled() {
                                "▶ Comparateur 60 FPS + Loupe"
                            } else {
                                "▶ Comparateur Avant / Après (Loupe)"
                            };
                            if AnimatedButton::new(prev_label)
                                .min_size(egui::vec2(225.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.start_preview(settings, hw);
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
                                    self.pause_processing();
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
                                self.cancel_processing();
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

    fn render_comparator(&mut self, ui: &mut egui::Ui, settings: &AppSettings, hw: &HardwareProfile) {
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
                    if self.target_resolution.is_upscaling()
                        && self.engine.is_realesrgan()
                        && !self.frame_gen_target.is_enabled()
                    {
                        let total_frames = (item.duration_secs * item.fps).max(1.0);
                        let est_total = (enc_secs as f64) * total_frames * 0.45; // pipeline par lots ~2× plus rapide qu'1 image à froid
                        format!(
                            "1 image IA en {:.2}s • Estimation vidéo complète ({:.0} img) : ~{}",
                            enc_secs,
                            total_frames,
                            format_duration_short(est_total as f32)
                        )
                    } else {
                        // Soustraire ~0.55s de démarrage processus/shaders à froid sur un court extrait de 2-3s
                        let warm_secs = (enc_secs - 0.55).max(enc_secs * 0.45) as f64;
                        let ratio = warm_secs / (self.player.duration_secs.max(0.5) as f64);
                        let est_total = (item.duration_secs * ratio) as f32;
                        format!(
                            "Extrait {:.1}s rendu en {:.2}s • Estimation vidéo complète (mesurée) : ~{}",
                            self.player.duration_secs,
                            enc_secs,
                            format_duration_short(est_total)
                        )
                    }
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

            if self.player.is_loading || self.is_generating_preview {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Calcul GPU de l'aperçu...")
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

                        // Vrai grossissement pixel-à-pixel sur la texture native (ex. 2560×1440) :
                        // en Loupe 3×, chaque pixel natif est affiché sur 3×3 pts à l'écran !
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

            let uses_async_preview = (self.target_resolution.is_upscaling()
                && self.engine.is_realesrgan())
                || (self.frame_gen_target.is_enabled()
                    && self.frame_gen_engine == FrameGenEngine::RifeVulkan);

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
                    if uses_async_preview {
                        self.preview_timestamp_secs = (self.preview_timestamp_secs - 2.0).max(0.0);
                        self.start_preview(settings, hw);
                    } else {
                        self.player.seek_relative(-2.0);
                    }
                }
                if AnimatedButton::subtle("⏩ +2s")
                    .min_size(egui::vec2(54.0, 26.0))
                    .show(ui)
                    .clicked()
                {
                    if uses_async_preview {
                        self.preview_timestamp_secs += 2.0;
                        self.start_preview(settings, hw);
                    } else {
                        self.player.seek_relative(2.0);
                    }
                }

                if AnimatedButton::new("🔄 Recalculer")
                    .min_size(egui::vec2(110.0, 26.0))
                    .show(ui)
                    .clicked()
                {
                    self.start_preview(settings, hw);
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

    fn compute_overall_progress(&self) -> f32 {
        if self.items.is_empty() {
            return 0.0;
        }
        let sum: f32 = self
            .items
            .iter()
            .map(|item| match &item.status {
                UpscaleItemStatus::Pending
                | UpscaleItemStatus::Cancelled
                | UpscaleItemStatus::Failed(_) => 0.0,
                UpscaleItemStatus::Paused { progress, .. }
                | UpscaleItemStatus::Upscaling { progress, .. } => *progress,
                UpscaleItemStatus::Done { .. } => 1.0,
            })
            .sum();
        (sum / self.items.len() as f32).clamp(0.0, 1.0)
    }

    fn pause_processing(&mut self) {
        self.pause_flag.store(true, Ordering::SeqCst);
        self.auto_pause_gate.wake_and_resume_all();
        self.global_status =
            "⏸ Mise en pause après le lot/segment en cours (cliquez Couper net pour arrêt immédiat)..."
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

    fn cancel_processing(&mut self) {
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

    fn start_preview(&mut self, settings: &AppSettings, hw: &HardwareProfile) {
        let Some(idx) = self.selected_item_idx else {
            return;
        };
        let Some(item) = self.items.get(idx).cloned() else {
            return;
        };

        let tuning = hw.compute_tuning(settings.performance_mode);
        let use_jpg = settings.fast_jpg_temp_frames;
        let (target_w, target_h) = self
            .target_resolution
            .compute_target_dims(item.width, item.height);
        let (target_fps, fg_active) = self.frame_gen_target.compute_target_fps(item.fps);
        let ffmpeg_bin = settings.resolve_ffmpeg();

        let seek_t = if self.preview_timestamp_secs > 0.0
            && self.preview_timestamp_secs < item.duration_secs.max(1.0)
        {
            self.preview_timestamp_secs
        } else {
            (item.duration_secs * 0.5).max(0.0)
        };

        let left_label = if item.height > 0 {
            format!("ORIGINAL {}p • {:.0} FPS", item.height, item.fps)
        } else {
            "ORIGINAL".to_string()
        };

        let right_engine_tag = match (self.target_resolution.is_upscaling(), fg_active) {
            (true, true) => format!(
                "{} + {}",
                self.engine.short_tag(),
                self.frame_gen_engine.short_tag()
            ),
            (true, false) => self.engine.short_tag().to_string(),
            (false, true) => self.frame_gen_engine.short_tag().to_string(),
            (false, false) => "Original".to_string(),
        };
        let right_label = format!(
            "{}×{} @ {:.0} FPS • {}",
            target_w, target_h, target_fps, right_engine_tag
        );

        let encoder = self
            .capabilities
            .available_encoders
            .get(self.selected_encoder)
            .cloned()
            .unwrap_or(EncoderKind::CpuX264);

        // Cas A : RIFE Vulkan actif → aperçu 2s @ 60 FPS via le moteur parallèle rapide
        if fg_active && self.frame_gen_engine == FrameGenEngine::RifeVulkan {
            let Some(rife_bin) = self.capabilities.rife_path.clone() else {
                self.player.last_error = Some("RIFE Vulkan non installé".to_string());
                return;
            };
            self.player.stop();
            self.is_generating_preview = true;
            let preview_dur = item.duration_secs.clamp(0.8, 2.0);
            let safe_start = seek_t.min((item.duration_secs - preview_dur).max(0.0));
            self.player.status = format!(
                "Calcul RIFE {:.1}s ({:.0}→{:.0} FPS)...",
                preview_dur, item.fps, target_fps
            );

            let (tx, rx) = mpsc::channel();
            self.async_preview_rx = Some(rx);

            let rife_model = self.rife_model;
            let target_res = self.target_resolution;
            let upscale_engine = self.engine;
            let pre_clean = self.pre_clean.clone();
            let has_cas = self.capabilities.has_cas;
            let realesrgan_bin = self.capabilities.realesrgan_path.clone();
            let realesrgan_model = self.realesrgan_model;
            let crf = self.crf;
            let preview_fps = target_fps.round().clamp(24.0, 60.0) as u32;

            thread::spawn(move || {
                let start_t = Instant::now();
                let slice_id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let slice_path = std::env::temp_dir().join(format!(
                    "forge_rife_prev_{}_{}.mp4",
                    std::process::id(),
                    slice_id
                ));

                let cancel = Arc::new(AtomicBool::new(false));
                let pause = Arc::new(AtomicBool::new(false));
                let force_stop = Arc::new(AtomicBool::new(false));
                let pids = Arc::new(Mutex::new(Vec::new()));
                let (dummy_tx, _dummy_rx) = mpsc::channel();

                let mut prev_item = item.clone();
                prev_item.trim_start_secs = safe_start;
                prev_item.trim_end_secs = safe_start + preview_dur;
                prev_item.has_audio = false;

                let res = run_rife_video_pipeline_parallel(
                    0,
                    &prev_item,
                    &slice_path,
                    target_res,
                    target_w,
                    target_h,
                    target_fps,
                    safe_start,
                    preview_dur,
                    &ffmpeg_bin,
                    "",
                    &rife_bin,
                    rife_model,
                    upscale_engine,
                    realesrgan_bin.as_deref(),
                    realesrgan_model,
                    &pre_clean,
                    has_cas,
                    &encoder,
                    UpscaleOutputFormat::Mp4,
                    crf,
                    false,
                    false,
                    CpuPriority::Normal,
                    &tuning,
                    use_jpg,
                    None,
                    &cancel,
                    &pause,
                    &force_stop,
                    &pids,
                    None,
                    &dummy_tx,
                    start_t,
                );

                match res {
                    Ok(PipelineOutcome::Completed) => {
                        let enc_secs = start_t.elapsed().as_secs_f32();
                        let _ = tx.send(AsyncPreviewEvent::SliceReady {
                            ffmpeg_bin,
                            orig_path: item.path,
                            slice_path,
                            start_secs: safe_start,
                            duration_secs: preview_dur,
                            target_w,
                            target_h,
                            preview_fps,
                            encode_secs: enc_secs,
                            left_label,
                            right_label,
                            status: format!(
                                "Aperçu RIFE {}×{} @ {} FPS",
                                target_w, target_h, preview_fps
                            ),
                        });
                    }
                    Ok(_) => {
                        let _ = std::fs::remove_file(&slice_path);
                        let _ = tx.send(AsyncPreviewEvent::Failed("Aperçu interrompu".to_string()));
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&slice_path);
                        let _ = tx.send(AsyncPreviewEvent::Failed(e));
                    }
                }
            });
            return;
        }

        // Cas B : Real-ESRGAN seul → aperçu 1 image native 1:1
        if self.target_resolution.is_upscaling() && self.engine.is_realesrgan() {
            let Some(esrgan_bin) = self.capabilities.realesrgan_path.clone() else {
                self.player.last_error = Some("Real-ESRGAN non installé".to_string());
                return;
            };
            self.player.stop();
            self.is_generating_preview = true;
            self.player.status = format!(
                "Calcul IA 1 image ({}) à {:.1}s...",
                self.realesrgan_model.cli_name(),
                seek_t
            );

            let (tx, rx) = mpsc::channel();
            self.async_preview_rx = Some(rx);

            let model = self.realesrgan_model;
            let pre_clean = self.pre_clean.clone();

            thread::spawn(move || {
                let res = render_realesrgan_single_preview(
                    &ffmpeg_bin,
                    &esrgan_bin,
                    &item.path,
                    seek_t,
                    item.width,
                    item.height,
                    target_w,
                    target_h,
                    model,
                    &pre_clean,
                );
                match res {
                    Ok((orig, up, secs)) => {
                        let _ = tx.send(AsyncPreviewEvent::StillReady {
                            orig,
                            up,
                            left_label,
                            right_label,
                            status: format!(
                                "Aperçu IA 1:1 ({}×{}) • {}",
                                target_w,
                                target_h,
                                model.cli_name()
                            ),
                            encode_secs: secs,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(AsyncPreviewEvent::Failed(e));
                    }
                }
            });
            return;
        }

        // Cas C : Pipeline FFmpeg pur (GPU Upscaler et/ou Frame Gen FFmpeg)
        let shader_path = if self.target_resolution.is_upscaling() {
            match resolve_shader_for_engine(self.engine, &self.pre_clean) {
                Ok(p) => p,
                Err(e) => {
                    self.player.last_error = Some(e);
                    return;
                }
            }
        } else {
            None
        };

        let fg_opt = if fg_active {
            Some((self.frame_gen_engine, target_fps))
        } else {
            None
        };

        let (pre_args, vf) = match build_ffmpeg_combined_pipeline(
            self.target_resolution,
            self.engine,
            target_w,
            target_h,
            fg_opt,
            &self.pre_clean,
            shader_path.as_deref(),
            self.capabilities.has_cas,
            self.capabilities.has_libplacebo_vulkan,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.player.last_error = Some(e);
                return;
            }
        };

        let mut enc_args = Vec::new();
        apply_quality_encoder_args_tuned(&mut enc_args, &encoder, self.crf, tuning.hw_encoder_speed);

        let preview_dur = if fg_active && self.frame_gen_engine == FrameGenEngine::FfmpegMinterpolate
        {
            item.duration_secs.clamp(0.8, 2.0)
        } else {
            item.duration_secs.clamp(1.0, 3.0)
        };
        let safe_start = seek_t.min((item.duration_secs - preview_dur).max(0.0));
        let preview_fps = if fg_active {
            target_fps.round().clamp(24.0, 60.0) as u32
        } else {
            24
        };

        self.player.play_upscale_preview(
            &ffmpeg_bin,
            &item.path,
            safe_start,
            preview_dur,
            target_w,
            target_h,
            preview_fps,
            pre_args,
            vf,
            enc_args,
            left_label,
            right_label,
        );
    }

    fn start_processing(&mut self, settings: &AppSettings, hw: &HardwareProfile) {
        let output_dir = PathBuf::from(&settings.output_dir);
        let _ = std::fs::create_dir_all(&output_dir);

        let skip_completed = self.skip_completed;
        for item in &mut self.items {
            if skip_completed && matches!(item.status, UpscaleItemStatus::Done { .. }) {
                continue;
            }
            if !matches!(item.status, UpscaleItemStatus::Paused { .. }) {
                item.status = UpscaleItemStatus::Pending;
            }
        }
        self.is_running = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.pause_flag.store(false, Ordering::SeqCst);
        self.force_stop_flag.store(false, Ordering::SeqCst);
        self.global_status = "Démarrage du pipeline GPU parallèle...".to_string();
        self.save_session();

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        let tuning = hw.compute_tuning(settings.performance_mode);
        let use_jpg = settings.fast_jpg_temp_frames;
        let items = self.items.clone();
        let active_preset = self.active_preset;
        let engine = self.engine;
        let target_res = self.target_resolution;
        let frame_gen_target = self.frame_gen_target;
        let frame_gen_engine = self.frame_gen_engine;
        let rife_model = self.rife_model;
        let pre_clean = self.pre_clean.clone();
        let realesrgan_model = self.realesrgan_model;
        let output_format = self.output_format;
        let crf = self.crf;
        let keep_audio = self.keep_audio;
        let show_live = self.show_live_render_view;
        let has_cas = self.capabilities.has_cas;
        let has_libplacebo_vulkan = self.capabilities.has_libplacebo_vulkan;
        let realesrgan_bin = self.capabilities.realesrgan_path.clone();
        let rife_bin = self.capabilities.rife_path.clone();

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
                if skip_completed && matches!(item.status, UpscaleItemStatus::Done { .. }) {
                    continue;
                }
                auto_pause_gate.wait_if_paused(&cancel_flag, &force_stop_flag);
                if cancel_flag.load(Ordering::SeqCst) {
                    let _ = tx.send(UpscaleWorkerEvent::ItemCancelled { index: idx });
                    continue;
                }
                if pause_flag.load(Ordering::SeqCst) {
                    break;
                }

                let start_time = Instant::now();
                let paused_at_start = auto_pause_gate.total_paused_duration();
                let (out_w, out_h) = target_res.compute_target_dims(item.width, item.height);
                let (out_fps, fg_active) = frame_gen_target.compute_target_fps(item.fps);

                let stem = item
                    .path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "video".to_string());
                let out_name = build_output_filename(
                    &stem,
                    target_res,
                    fg_active,
                    out_fps,
                    output_format.extension(),
                );
                let out_path = output_dir.join(out_name);

                let (effective_start, effective_duration) = VideoUpscalerState::item_effective_window(item);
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
                let total_out_frames = if !fg_active {
                    total_src_frames
                } else {
                    (effective_duration * out_fps)
                        .round()
                        .max(total_src_frames as f64) as u64
                };

                let snap = UpscaleJobConfigSnapshot {
                    active_preset,
                    engine,
                    target_resolution: target_res,
                    pre_clean: pre_clean.clone(),
                    realesrgan_model,
                    frame_gen_target,
                    frame_gen_engine,
                    rife_model,
                    output_format,
                    crf,
                    keep_audio,
                    encoder,
                    trim_start_secs: item.trim_start_secs,
                    trim_end_secs: item.trim_end_secs,
                };
                let sig = upscale_pipeline_signature(&snap, out_w, out_h, out_fps);
                let job_id = compute_job_id("upscaler", &item.path, item.size_bytes, &out_path, &sig);
                let cp_dir = checkpoint_dir_for(&output_dir, &job_id);
                let mut checkpoint = load_and_validate_checkpoint(&cp_dir).unwrap_or_else(|| {
                    RenderCheckpoint {
                        version: CHECKPOINT_VERSION,
                        module: "upscaler".to_string(),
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

                let init_stage = match (target_res.is_upscaling(), fg_active) {
                    (true, true) => {
                        format!("{} + {}", frame_gen_engine.short_tag(), engine.short_tag())
                    }
                    (true, false) => engine.short_tag().to_string(),
                    (false, true) => frame_gen_engine.short_tag().to_string(),
                    (false, false) => "Encodage".to_string(),
                };

                let init_done = checkpoint.committed_out_frames.min(total_out_frames);
                let init_prog = checkpoint.progress_ratio();
                let _ = tx.send(UpscaleWorkerEvent::ItemProgress {
                    index: idx,
                    progress: init_prog,
                    done_frames: init_done,
                    total_frames: total_out_frames,
                    current_fps: 0.0,
                    eta_secs: 0.0,
                    stage: init_stage.clone(),
                });

                let prior_elapsed = checkpoint.elapsed_took_secs;

                let result = if fg_active && frame_gen_engine == FrameGenEngine::RifeVulkan {
                    if let Some(ref rbin) = rife_bin {
                        run_rife_video_pipeline_parallel(
                            idx,
                            item,
                            &out_path,
                            target_res,
                            out_w,
                            out_h,
                            out_fps,
                            effective_start,
                            effective_duration,
                            &ffmpeg_bin,
                            &ffprobe_bin,
                            rbin,
                            rife_model,
                            engine,
                            realesrgan_bin.as_deref(),
                            realesrgan_model,
                            &pre_clean,
                            has_cas,
                            &encoder,
                            output_format,
                            crf,
                            keep_audio,
                            show_live,
                            cpu_priority,
                            &tuning,
                            use_jpg,
                            Some((&cp_dir, &mut checkpoint)),
                            &cancel_flag,
                            &pause_flag,
                            &force_stop_flag,
                            &active_pids,
                            Some(&auto_pause_gate),
                            &tx,
                            start_time,
                        )
                    } else {
                        Err("RIFE Vulkan introuvable".to_string())
                    }
                } else if target_res.is_upscaling() && engine.is_realesrgan() {
                    if let Some(ref ebin) = realesrgan_bin {
                        let fg_opt = if fg_active {
                            Some((frame_gen_engine, out_fps))
                        } else {
                            None
                        };
                        run_realesrgan_video_upscale_parallel(
                            idx,
                            item,
                            &out_path,
                            out_w,
                            out_h,
                            out_fps,
                            fg_opt,
                            effective_start,
                            effective_duration,
                            &ffmpeg_bin,
                            &ffprobe_bin,
                            ebin,
                            realesrgan_model,
                            &pre_clean,
                            &encoder,
                            output_format,
                            crf,
                            keep_audio,
                            show_live,
                            cpu_priority,
                            &tuning,
                            use_jpg,
                            &cp_dir,
                            &mut checkpoint,
                            &cancel_flag,
                            &pause_flag,
                            &force_stop_flag,
                            &active_pids,
                            &auto_pause_gate,
                            &tx,
                            start_time,
                        )
                    } else {
                        Err("Real-ESRGAN introuvable".to_string())
                    }
                } else {
                    let fg_opt = if fg_active {
                        Some((frame_gen_engine, out_fps))
                    } else {
                        None
                    };
                    run_ffmpeg_combined_upscale(
                        idx,
                        item,
                        &out_path,
                        target_res,
                        out_w,
                        out_h,
                        fg_opt,
                        effective_start,
                        effective_duration,
                        &ffmpeg_bin,
                        &ffprobe_bin,
                        engine,
                        &pre_clean,
                        has_cas,
                        has_libplacebo_vulkan,
                        &encoder,
                        output_format,
                        crf,
                        keep_audio,
                        show_live,
                        cpu_priority,
                        &tuning,
                        &cp_dir,
                        &mut checkpoint,
                        &cancel_flag,
                        &pause_flag,
                        &force_stop_flag,
                        &active_pids,
                        &auto_pause_gate,
                        &tx,
                        start_time,
                    )
                };

                match result {
                    Ok(PipelineOutcome::Completed) => {
                        let new_size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
                        let active_secs = auto_pause_gate
                            .active_elapsed(start_time, paused_at_start)
                            .as_secs_f32();
                        let _ = tx.send(UpscaleWorkerEvent::ItemDone {
                            index: idx,
                            output_path: out_path,
                            new_size_bytes: new_size,
                            out_w,
                            out_h,
                            out_fps,
                            duration_took_secs: prior_elapsed + active_secs,
                        });
                    }
                    Ok(PipelineOutcome::Paused {
                        done_frames,
                        total_frames,
                        progress,
                    }) => {
                        let _ = tx.send(UpscaleWorkerEvent::ItemPaused {
                            index: idx,
                            progress,
                            done_frames,
                            total_frames,
                            stage: init_stage,
                        });
                        break;
                    }
                    Ok(PipelineOutcome::Cancelled) => {
                        remove_checkpoint_dir(&cp_dir);
                        let _ = tx.send(UpscaleWorkerEvent::ItemCancelled { index: idx });
                    }
                    Err(err) => {
                        // Conserver le checkpoint si au moins 1 segment a été validé pour reprise après correction !
                        if checkpoint.segments.is_empty() {
                            remove_checkpoint_dir(&cp_dir);
                        }
                        let _ = tx.send(UpscaleWorkerEvent::ItemFailed {
                            index: idx,
                            error: err,
                        });
                    }
                }
            }

            let cancelled = cancel_flag.load(Ordering::SeqCst);
            let paused = !cancelled && pause_flag.load(Ordering::SeqCst);
            let _ = tx.send(UpscaleWorkerEvent::AllFinished { cancelled, paused });
        });
    }
}

fn upscale_pipeline_signature(
    cfg: &UpscaleJobConfigSnapshot,
    out_w: u32,
    out_h: u32,
    out_fps: f64,
) -> String {
    format!(
        "{:?}|{:?}|{}x{}|{:.3}|{:?}|{:?}|{:?}|{:?}|crf={}|audio={}|{:?}|trim={:.2}:{:.2}|pre={:?}/{:?}/{}/{:.2}/{:?}/{}",
        cfg.engine,
        cfg.target_resolution,
        out_w,
        out_h,
        out_fps,
        cfg.realesrgan_model,
        cfg.frame_gen_target,
        cfg.frame_gen_engine,
        cfg.rife_model,
        cfg.crf,
        cfg.keep_audio,
        cfg.encoder,
        cfg.trim_start_secs,
        cfg.trim_end_secs,
        cfg.pre_clean.deblock,
        cfg.pre_clean.denoise,
        cfg.pre_clean.deband,
        cfg.pre_clean.sharpness,
        cfg.pre_clean.clarity,
        cfg.pre_clean.anime_restore
    )
}

pub fn build_output_filename(
    stem: &str,
    target_res: TargetResolution,
    fg_active: bool,
    out_fps: f64,
    ext: &str,
) -> String {
    let fps_tag = format!("{}fps", out_fps.round() as u32);
    match (target_res.is_upscaling(), fg_active) {
        (true, true) => format!(
            "{}_upscaled_{}_{}.{}",
            stem,
            target_res.short_tag(),
            fps_tag,
            ext
        ),
        (true, false) => format!("{}_upscaled_{}.{}", stem, target_res.short_tag(), ext),
        (false, true) => format!("{}_{}.{}", stem, fps_tag, ext),
        (false, false) => format!("{}_enhanced.{}", stem, ext),
    }
}

pub fn resolve_shader_for_engine(
    engine: UpscaleEngine,
    pre: &PreCleanConfig,
) -> Result<Option<PathBuf>, String> {
    let gpu_sharp = if pre.sharpness > 0.05 {
        Some((pre.sharpness * pre.clarity.sharpen_multiplier()).clamp(0.15, 1.4))
    } else {
        None
    };

    match engine {
        UpscaleEngine::Fsrcnnx16Clarity => {
            Ok(Some(ensure_shader_with_sharpen(BundledShader::Fsrcnnx16, gpu_sharp)?))
        }
        UpscaleEngine::Fsr1Vulkan => {
            Ok(Some(ensure_shader_with_sharpen(BundledShader::Fsr1, gpu_sharp)?))
        }
        UpscaleEngine::Anime4kVulkan => {
            let kind = if pre.anime_restore {
                BundledShader::Anime4kRestoreAndUpscale
            } else {
                BundledShader::Anime4kUpscale
            };
            Ok(Some(ensure_shader_with_sharpen(kind, gpu_sharp)?))
        }
        UpscaleEngine::EwaLanczosVulkan => {
            if gpu_sharp.is_some() {
                Ok(Some(ensure_shader_with_sharpen(
                    BundledShader::AdaptiveSharpenOnly,
                    gpu_sharp,
                )?))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

pub fn ffmpeg_temporal_filter_string(engine: FrameGenEngine, target_fps: f64) -> Option<String> {
    let fps_val = format!("{:.3}", target_fps.clamp(10.0, 240.0));
    match engine {
        FrameGenEngine::FfmpegMinterpolate => Some(format!(
            "minterpolate=fps={}:mi_mode=mci:mc_mode=aobmc:me_mode=bilat:vsbmc=1:scd=fdiff",
            fps_val
        )),
        FrameGenEngine::FastGpuBlend => Some(format!("framerate=fps={}:scd=1", fps_val)),
        FrameGenEngine::RifeVulkan => None,
    }
}

/// Construit les arguments pré-input matériels et le filtre `-vf` (100 % GPU pour le sharpening & la clarté !).
#[allow(clippy::too_many_arguments)]
pub fn build_ffmpeg_combined_pipeline(
    target_res: TargetResolution,
    upscale_engine: UpscaleEngine,
    target_w: u32,
    target_h: u32,
    frame_gen: Option<(FrameGenEngine, f64)>,
    pre: &PreCleanConfig,
    shader_path: Option<&Path>,
    has_cas: bool,
    has_libplacebo_vulkan: bool,
) -> Result<(Vec<String>, String), String> {
    let mut pre_filters: Vec<String> = Vec::new();
    if let Some(db) = pre.deblock.filter() {
        pre_filters.push(db.to_string());
    }
    if let Some(dn) = pre.denoise.filter() {
        pre_filters.push(dn.to_string());
    }

    // Cas 1 : Frame Generation SEULE (sans upscaling)
    if !target_res.is_upscaling() {
        if let Some((fg_eng, tfps)) = frame_gen {
            match fg_eng {
                FrameGenEngine::FastGpuBlend if has_libplacebo_vulkan => {
                    let pre_args = vec![
                        "-init_hw_device".into(),
                        "vulkan=vk".into(),
                        "-filter_hw_device".into(),
                        "vk".into(),
                    ];
                    let deband_str = if pre.deband { "true" } else { "false" };
                    let mut chain = pre_filters;
                    chain.push("format=yuv420p".to_string());
                    chain.push("hwupload".to_string());
                    chain.push(format!(
                        "libplacebo=fps={:.3}:frame_mixer=oversample:deband={}",
                        tfps, deband_str
                    ));
                    chain.push("hwdownload".to_string());
                    chain.push("format=yuv420p".to_string());
                    return Ok((pre_args, chain.join(",")));
                }
                _ => {
                    let mut chain = pre_filters;
                    if let Some(tf) = ffmpeg_temporal_filter_string(fg_eng, tfps) {
                        chain.push(tf);
                    }
                    chain.push("format=yuv420p".to_string());
                    return Ok((Vec::new(), chain.join(",")));
                }
            }
        }
        let mut chain = pre_filters;
        chain.push("format=yuv420p".to_string());
        return Ok((Vec::new(), chain.join(",")));
    }

    // Cas 2 : Upscaling GPU/CPU (+ Frame Generation FFmpeg éventuelle)
    let is_vulkan_upscaler = matches!(
        upscale_engine,
        UpscaleEngine::Fsrcnnx16Clarity
            | UpscaleEngine::Fsr1Vulkan
            | UpscaleEngine::Anime4kVulkan
            | UpscaleEngine::EwaLanczosVulkan
    );

    let mut libplacebo_fps_opt = String::new();
    if let Some((fg_eng, tfps)) = frame_gen {
        if is_vulkan_upscaler && fg_eng == FrameGenEngine::FastGpuBlend {
            libplacebo_fps_opt = format!(":fps={:.3}:frame_mixer=oversample", tfps);
        } else if let Some(tf) = ffmpeg_temporal_filter_string(fg_eng, tfps) {
            pre_filters.push(tf);
        }
    }

    match upscale_engine {
        UpscaleEngine::AmdVsr11 => {
            let pre_args = vec![
                "-init_hw_device".into(),
                "d3d11va=d3d".into(),
                "-init_hw_device".into(),
                "amf=amf@d3d".into(),
                "-filter_hw_device".into(),
                "amf".into(),
            ];
            let amf_sharp = (pre.sharpness * pre.clarity.sharpen_multiplier() * 1.4).clamp(0.0, 2.0);
            let mut chain = pre_filters;
            // Pas de gradfun CPU ici (goulot sur 1440p60) -> 89+ FPS natif sur RX 9060 XT !
            chain.push("format=bgra".to_string());
            chain.push("hwupload".to_string());
            chain.push(format!(
                "sr_amf=w={}:h={}:algorithm=sr1-1:sharpness={:.2}:keep-ratio=true",
                target_w, target_h, amf_sharp
            ));
            chain.push("hwdownload".to_string());
            chain.push("format=bgra".to_string());
            chain.push("format=yuv420p".to_string());
            Ok((pre_args, chain.join(",")))
        }
        UpscaleEngine::Fsrcnnx16Clarity
        | UpscaleEngine::Fsr1Vulkan
        | UpscaleEngine::Anime4kVulkan
        | UpscaleEngine::EwaLanczosVulkan => {
            let pre_args = vec![
                "-init_hw_device".into(),
                "vulkan=vk".into(),
                "-filter_hw_device".into(),
                "vk".into(),
            ];
            let deband_str = if pre.deband { "true" } else { "false" };
            let (contrast, saturation) = pre.clarity.libplacebo_color_params();
            let color_opts = if (contrast - 1.0).abs() > 0.005 || (saturation - 1.0).abs() > 0.005 {
                format!(":contrast={:.2}:saturation={:.2}", contrast, saturation)
            } else {
                String::new()
            };

            let mut lp = format!(
                "libplacebo=w={}:h={}{}:upscaler=ewa_lanczossharp:downscaler=mitchell:antiringing=0.8:deband={}{}",
                target_w, target_h, libplacebo_fps_opt, deband_str, color_opts
            );
            if let Some(sp) = shader_path {
                let escaped = escape_ffmpeg_filter_path(sp);
                lp.push_str(&format!(":custom_shader_path='{}'", escaped));
            } else if upscale_engine != UpscaleEngine::EwaLanczosVulkan {
                return Err("Chemin du shader GLSL manquant".to_string());
            }

            // Sharpening exécuté 100 % sur GPU via adaptive-sharpen.glsl (zéro filtre CAS CPU) !
            let mut chain = pre_filters;
            chain.push("format=yuv420p".to_string());
            chain.push("hwupload".to_string());
            chain.push(lp);
            chain.push("hwdownload".to_string());
            chain.push("format=yuv420p".to_string());
            Ok((pre_args, chain.join(",")))
        }
        UpscaleEngine::CpuLanczosCas => {
            let mut chain = pre_filters;
            chain.push(format!(
                "scale={}:{}:flags=lanczos+accurate_rnd+full_chroma_int",
                target_w, target_h
            ));
            if has_cas && pre.sharpness > 0.01 {
                let cas_val = (pre.sharpness * 0.85).clamp(0.0, 0.9);
                chain.push(format!("cas={:.2}", cas_val));
            }
            chain.push("format=yuv420p".to_string());
            Ok((Vec::new(), chain.join(",")))
        }
        UpscaleEngine::RealEsrganVulkan => {
            Err("Real-ESRGAN utilise un pipeline dédié par lots".to_string())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_ffmpeg_combined_upscale(
    idx: usize,
    item: &UpscaleItem,
    out_path: &Path,
    target_res: TargetResolution,
    out_w: u32,
    out_h: u32,
    frame_gen: Option<(FrameGenEngine, f64)>,
    effective_start: f64,
    effective_duration: f64,
    ffmpeg_bin: &str,
    ffprobe_bin: &str,
    engine: UpscaleEngine,
    pre_clean: &PreCleanConfig,
    has_cas: bool,
    has_libplacebo_vulkan: bool,
    encoder: &EncoderKind,
    output_format: UpscaleOutputFormat,
    crf: u32,
    keep_audio: bool,
    show_live: bool,
    cpu_priority: CpuPriority,
    tuning: &AutoTuning,
    cp_dir: &Path,
    checkpoint: &mut RenderCheckpoint,
    cancel_flag: &Arc<AtomicBool>,
    pause_flag: &Arc<AtomicBool>,
    force_stop_flag: &Arc<AtomicBool>,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: &Arc<AutoPauseGate>,
    tx: &mpsc::Sender<UpscaleWorkerEvent>,
    start_time: Instant,
) -> Result<PipelineOutcome, String> {
    let shader_path = if target_res.is_upscaling() {
        resolve_shader_for_engine(engine, pre_clean)?
    } else {
        None
    };

    let (pre_args, vf_core) = build_ffmpeg_combined_pipeline(
        target_res,
        engine,
        out_w,
        out_h,
        frame_gen,
        pre_clean,
        shader_path.as_deref(),
        has_cas,
        has_libplacebo_vulkan,
    )?;

    let src_fps = if item.fps.is_finite() && item.fps >= 1.0 {
        item.fps
    } else {
        30.0
    };
    let out_fps = frame_gen.map(|(_, f)| f).unwrap_or(src_fps);
    let total_out_frames = checkpoint.total_out_frames.max(1);
    let prior_elapsed = checkpoint.elapsed_took_secs;

    let stage_label = match (target_res.is_upscaling(), frame_gen) {
        (true, Some((fg, _))) => format!("{} + {}", fg.short_tag(), engine.short_tag()),
        (true, None) => engine.short_tag().to_string(),
        (false, Some((fg, _))) => fg.short_tag().to_string(),
        (false, None) => "Traitement".to_string(),
    };

    let pts = probe_video_frame_pts(&item.path, ffprobe_bin);
    let mut chunks: Vec<(f64, Option<f64>, u64, f64)> = Vec::new();
    let is_slow_minterp = matches!(frame_gen, Some((FrameGenEngine::FfmpegMinterpolate, _)));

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

        let seg_src_frames = if is_slow_minterp {
            (10.0 * src_fps).round().clamp(120.0, 480.0) as usize
        } else {
            (45.0 * src_fps).round().clamp(480.0, 2400.0) as usize
        };

        let mut cur = start_idx;
        while cur < end_idx {
            let next = (cur + seg_src_frames).min(end_idx);
            let ss = compute_frame_boundary_seek(&pts, cur, src_fps, effective_start);
            let dur_opt = if next < end_idx {
                if frame_gen.is_none() {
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
            let approx_dur = dur_opt.unwrap_or_else(|| {
                ((next - cur) as f64 / src_fps).max(0.1)
            });
            chunks.push((ss, dur_opt, (next - cur) as u64, approx_dur));
            cur = next;
        }
    } else {
        let seg_secs = if is_slow_minterp { 10.0 } else { 45.0 };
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

    std::fs::create_dir_all(cp_dir).map_err(|e| format!("Création dossier reprise: {}", e))?;
    cleanup_part_files(cp_dir);

    let start_seg_idx = checkpoint.segments.len();
    let initial_committed_out = checkpoint.committed_out_frames;

    for (seg_idx, (c_ss, c_dur_opt, c_src_frames, c_approx_dur)) in chunks.into_iter().enumerate() {
        if seg_idx < start_seg_idx {
            continue;
        }
        auto_pause_gate.wait_if_paused(cancel_flag, force_stop_flag);
        if cancel_flag.load(Ordering::SeqCst) {
            return Ok(PipelineOutcome::Cancelled);
        }
        if pause_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
            return Ok(PipelineOutcome::Paused {
                done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                total_frames: total_out_frames,
                progress: checkpoint.progress_ratio(),
            });
        }

        let seg_filename = format!("seg_{:05}.mp4", seg_idx);
        let seg_part_path = cp_dir.join(format!("{}.part", seg_filename));
        let seg_final_path = cp_dir.join(&seg_filename);
        let _ = std::fs::remove_file(&seg_part_path);

        let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into()];
        args.extend(pre_args.clone());

        if c_ss > 0.001 {
            args.extend(["-ss".into(), format!("{:.6}", c_ss)]);
        }
        args.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
        if let Some(d) = c_dur_opt {
            args.extend(["-t".into(), format!("{:.6}", d)]);
        }

        if show_live {
            let fc = format!(
                "[0:v]{core},split=2[v_enc][v_live];\
                 [v_live]fps=3,scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2[live]",
                core = vf_core
            );
            args.extend(["-filter_complex".into(), fc]);
            args.extend(["-map".into(), "[v_enc]".into()]);
        } else {
            args.extend(["-vf".into(), vf_core.clone()]);
            args.extend(["-map".into(), "0:v:0".into()]);
        }

        args.push("-an".into());
        apply_quality_encoder_args_tuned(&mut args, encoder, crf, tuning.hw_encoder_speed);
        args.extend(["-video_track_timescale".into(), "90000".into()]);

        if show_live {
            args.extend([
                "-progress".into(),
                "pipe:2".into(),
                "-nostats".into(),
                "-f".into(),
                "mp4".into(),
                seg_part_path.to_string_lossy().to_string(),
                "-map".into(),
                "[live]".into(),
                "-c:v".into(),
                "rawvideo".into(),
                "-pix_fmt".into(),
                "rgba".into(),
                "-f".into(),
                "rawvideo".into(),
                "-".into(),
            ]);
        } else {
            args.extend([
                "-progress".into(),
                "pipe:1".into(),
                "-nostats".into(),
                "-f".into(),
                "mp4".into(),
                seg_part_path.to_string_lossy().to_string(),
            ]);
        }

        let mut cmd = Command::new(ffmpeg_bin);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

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
        register_pid(active_pids, Some(auto_pause_gate), pid);

        let base_done = checkpoint.committed_out_frames;
        let mut last_error_line = String::new();
        let mut parsed_seg_frames = 0u64;

        if show_live {
            let tx_prev = tx.clone();
            let stdout = child.stdout.take();
            let preview_thread = thread::spawn(move || {
                if let Some(mut stream) = stdout {
                    let fw = 480;
                    let fh = 270;
                    let mut fbuf = vec![0u8; fw * fh * 4];
                    while stream.read_exact(&mut fbuf).is_ok() {
                        let img = egui::ColorImage::from_rgba_unmultiplied([fw, fh], &fbuf);
                        if tx_prev
                            .send(UpscaleWorkerEvent::PreviewFrame { frame: img })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            });

            if let Some(stderr) = child.stderr.take() {
                let (err_l, seg_f) = parse_ffmpeg_progress_stream(
                    stderr,
                    idx,
                    base_done,
                    initial_committed_out,
                    total_out_frames,
                    out_fps,
                    &stage_label,
                    start_time,
                    tx,
                );
                last_error_line = err_l;
                parsed_seg_frames = seg_f;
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
                let (_, seg_f) = parse_ffmpeg_progress_stream(
                    stdout,
                    idx,
                    base_done,
                    initial_committed_out,
                    total_out_frames,
                    out_fps,
                    &stage_label,
                    start_time,
                    tx,
                );
                parsed_seg_frames = seg_f;
            }
            last_error_line = err_thread.join().unwrap_or_default();
        }

        let status = child.wait();
        unregister_pid(active_pids, Some(auto_pause_gate), pid);

        if cancel_flag.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&seg_part_path);
            return Ok(PipelineOutcome::Cancelled);
        }
        if force_stop_flag.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&seg_part_path);
            return Ok(PipelineOutcome::Paused {
                done_frames: checkpoint.committed_out_frames.min(total_out_frames),
                total_frames: total_out_frames,
                progress: checkpoint.progress_ratio(),
            });
        }

        let ok = status.map(|s| s.success()).unwrap_or(false)
            && std::fs::metadata(&seg_part_path)
                .map(|m| m.is_file() && m.len() > 256)
                .unwrap_or(false);
        if !ok {
            let _ = std::fs::remove_file(&seg_part_path);
            return Err(if !last_error_line.is_empty() {
                last_error_line
            } else {
                "Échec du moteur FFmpeg".to_string()
            });
        }

        std::fs::rename(&seg_part_path, &seg_final_path)
            .map_err(|e| format!("Validation segment FFmpeg: {}", e))?;

        let out_f = parsed_seg_frames.max((c_approx_dur * out_fps).round().max(1.0) as u64);
        checkpoint.segments.push(CompletedSegment {
            filename: seg_filename,
            src_frames: c_src_frames,
            out_frames: out_f,
            seg_duration_secs: c_approx_dur,
        });
        checkpoint.committed_src_frames += c_src_frames;
        checkpoint.committed_out_frames += out_f;
        checkpoint.elapsed_took_secs = prior_elapsed + start_time.elapsed().as_secs_f32();
        checkpoint.updated_unix_secs = now_unix_secs();
        let _ = save_json_atomic(&checkpoint_file_path(cp_dir), checkpoint);

        if pause_flag.load(Ordering::SeqCst) {
            return Ok(PipelineOutcome::Paused {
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
        audio_bitrate_kbps: 192,
        normalize_audio: false,
        downmix_stereo: false,
        remove_metadata: false,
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
        output_format.extension(),
        &audio_opts,
        cpu_priority,
    )?;
    remove_checkpoint_dir(cp_dir);
    Ok(PipelineOutcome::Completed)
}

struct ActiveSegmentEncoder {
    child: std::process::Child,
    pid: u32,
    writer: BufWriter<std::process::ChildStdin>,
    err_thread: thread::JoinHandle<String>,
    part_path: PathBuf,
    final_path: PathBuf,
    seg_filename: String,
    seg_src_frames: u64,
    seg_out_frames: u64,
}

#[allow(clippy::too_many_arguments)]
fn wait_child_cancellable<F>(
    mut child: std::process::Child,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: Option<&Arc<AutoPauseGate>>,
    cancel_flag: &Arc<AtomicBool>,
    force_stop_flag: &Arc<AtomicBool>,
    shared_err: &Arc<Mutex<Option<String>>>,
    mut on_tick: F,
) -> Result<(std::process::ExitStatus, String), String>
where
    F: FnMut(),
{
    let pid = child.id();
    register_pid(active_pids, auto_pause_gate, pid);
    let stderr = child.stderr.take();
    let err_thread = thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut se) = stderr {
            let _ = se.read_to_string(&mut s);
        }
        s
    });

    let status = loop {
        if cancel_flag.load(Ordering::SeqCst)
            || force_stop_flag.load(Ordering::SeqCst)
            || shared_err.lock().unwrap().is_some()
        {
            if let Some(gate) = auto_pause_gate {
                gate.wake_and_resume_all();
            }
            kill_pid(pid);
            let st = child.wait().map_err(|e| format!("Attente processus: {}", e))?;
            break st;
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if !auto_pause_gate.map(|g| g.is_paused()).unwrap_or(false) {
                    on_tick();
                }
                thread::sleep(std::time::Duration::from_millis(250));
            }
            Err(e) => {
                unregister_pid(active_pids, auto_pause_gate, pid);
                let _ = err_thread.join();
                return Err(format!("Attente processus: {}", e));
            }
        }
    };

    unregister_pid(active_pids, auto_pause_gate, pid);
    let stderr_text = err_thread.join().unwrap_or_default();
    Ok((status, stderr_text))
}

#[allow(clippy::too_many_arguments)]
fn emit_live_gpu_dir_progress(
    watch_dir: &Path,
    batch_base: usize,
    batch_max_files: usize,
    prior_out_frames: usize,
    total_frames_est: usize,
    live_ui_done: &std::sync::atomic::AtomicU64,
    last_emit: &mut Instant,
    last_count: &mut usize,
    start_time: Instant,
    idx: usize,
    stage: &str,
    tx: &mpsc::Sender<UpscaleWorkerEvent>,
) {
    if last_emit.elapsed().as_millis() < 450 {
        return;
    }
    *last_emit = Instant::now();
    let cur_files = std::fs::read_dir(watch_dir)
        .map(|rd| rd.count())
        .unwrap_or(0)
        .min(batch_max_files);
    if cur_files > *last_count {
        *last_count = cur_files;
    }
    let cand = (batch_base + *last_count) as u64;
    let prev = live_ui_done.fetch_max(cand, Ordering::Relaxed);
    let done_now = cand.max(prev);
    let total_est_u64 = (total_frames_est as u64).max(done_now).max(1);
    let session_done = done_now.saturating_sub(prior_out_frames as u64);
    let elapsed_s = start_time.elapsed().as_secs_f32().max(0.5);
    let cur_fps = if session_done >= 2 {
        session_done as f32 / elapsed_s
    } else {
        0.0
    };
    let remaining = total_est_u64.saturating_sub(done_now) as f32;
    let eta_secs = if cur_fps > 0.05 && remaining > 0.0 {
        remaining / cur_fps
    } else {
        0.0
    };
    let progress = (done_now as f32 / total_est_u64 as f32).clamp(0.0, 0.99);
    let _ = tx.send(UpscaleWorkerEvent::ItemProgress {
        index: idx,
        progress,
        done_frames: done_now,
        total_frames: total_est_u64,
        current_fps: cur_fps,
        eta_secs,
        stage: stage.to_string(),
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_upscale_segment_encoder(
    ffmpeg_bin: &str,
    enc_pre_args: &[String],
    enc_vf_opt: Option<&str>,
    pipe_in_w: u32,
    pipe_in_h: u32,
    out_fps: f64,
    encoder: &EncoderKind,
    crf: u32,
    hw_encoder_speed: &str,
    part_path: PathBuf,
    final_path: PathBuf,
    seg_filename: String,
    segmented_mode: bool,
    cpu_priority: CpuPriority,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: Option<&Arc<AutoPauseGate>>,
) -> Result<ActiveSegmentEncoder, String> {
    let mut enc_args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
    ];
    enc_args.extend(enc_pre_args.iter().cloned());
    enc_args.extend([
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgb24".into(),
        "-s".into(),
        format!("{}x{}", pipe_in_w, pipe_in_h),
        "-r".into(),
        format!("{:.3}", out_fps.max(1.0)),
        "-i".into(),
        "-".into(),
        "-map".into(),
        "0:v:0".into(),
        "-an".into(),
    ]);
    if let Some(vf) = enc_vf_opt {
        enc_args.extend(["-vf".into(), vf.to_string()]);
    }
    apply_quality_encoder_args_tuned(&mut enc_args, encoder, crf, hw_encoder_speed);
    let is_part_file = part_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("part"))
        .unwrap_or(false);
    if segmented_mode {
        enc_args.extend([
            "-video_track_timescale".into(),
            "90000".into(),
            "-f".into(),
            "mp4".into(),
        ]);
    } else {
        enc_args.extend(["-movflags".into(), "+faststart".into()]);
        if is_part_file {
            enc_args.extend(["-f".into(), "mp4".into()]);
        }
    }
    enc_args.push(part_path.to_string_lossy().to_string());

    let mut enc_cmd = Command::new(ffmpeg_bin);
    enc_cmd
        .args(&enc_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        let mut flags = CREATE_NO_WINDOW;
        if cpu_priority == CpuPriority::BelowNormal {
            flags |= BELOW_NORMAL_PRIORITY_CLASS;
        }
        enc_cmd.creation_flags(flags);
    }

    let mut child = enc_cmd
        .spawn()
        .map_err(|e| format!("Erreur lancement encodeur FFmpeg: {}", e))?;
    let pid = child.id();
    register_pid(active_pids, auto_pause_gate, pid);

    let stderr = child.stderr.take();
    let err_thread = thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut se) = stderr {
            let _ = se.read_to_string(&mut s);
        }
        s
    });

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Stdin encodeur indisponible".to_string())?;
    let writer = BufWriter::with_capacity(8 * 1024 * 1024, stdin);

    Ok(ActiveSegmentEncoder {
        child,
        pid,
        writer,
        err_thread,
        part_path,
        final_path,
        seg_filename,
        seg_src_frames: 0,
        seg_out_frames: 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn finish_upscale_segment_encoder(
    mut seg: ActiveSegmentEncoder,
    abort_only: bool,
    fallback_write_err: Option<&str>,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: Option<&Arc<AutoPauseGate>>,
    cp_dir_opt: Option<&Path>,
    checkpoint_opt: Option<&mut RenderCheckpoint>,
    prior_elapsed: f32,
    start_time: Instant,
    src_fps: f64,
) -> Result<(), String> {
    if abort_only {
        drop(seg.writer);
        if let Some(gate) = auto_pause_gate {
            gate.wake_and_resume_all();
        }
        kill_pid(seg.pid);
        let _ = seg.child.wait();
        unregister_pid(active_pids, auto_pause_gate, seg.pid);
        let _ = seg.err_thread.join();
        let _ = std::fs::remove_file(&seg.part_path);
        return Ok(());
    }

    let _ = seg.writer.flush();
    drop(seg.writer);
    let enc_status = seg.child.wait();
    unregister_pid(active_pids, auto_pause_gate, seg.pid);
    let enc_err_text = seg.err_thread.join().unwrap_or_default();

    let min_bytes = if cp_dir_opt.is_some() { 256 } else { 1 };
    let ok = fallback_write_err.is_none()
        && enc_status.map(|s| s.success()).unwrap_or(false)
        && std::fs::metadata(&seg.part_path)
            .map(|m| m.is_file() && m.len() >= min_bytes)
            .unwrap_or(false);

    if !ok {
        let _ = std::fs::remove_file(&seg.part_path);
        let first_err = enc_err_text
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(|s| s.to_string())
            .or_else(|| fallback_write_err.map(|s| s.to_string()))
            .unwrap_or_else(|| "Échec de l'encodage du segment".to_string());
        return Err(first_err);
    }

    if let (Some(cp_dir), Some(cp)) = (cp_dir_opt, checkpoint_opt) {
        std::fs::rename(&seg.part_path, &seg.final_path)
            .map_err(|e| format!("Validation segment: {}", e))?;
        cp.segments.push(CompletedSegment {
            filename: seg.seg_filename,
            src_frames: seg.seg_src_frames,
            out_frames: seg.seg_out_frames,
            seg_duration_secs: seg.seg_src_frames as f64 / src_fps.max(1.0),
        });
        cp.committed_src_frames += seg.seg_src_frames;
        cp.committed_out_frames += seg.seg_out_frames;
        cp.elapsed_took_secs = prior_elapsed + start_time.elapsed().as_secs_f32();
        cp.updated_unix_secs = now_unix_secs();
        let _ = save_json_atomic(&checkpoint_file_path(cp_dir), cp);
    }
    Ok(())
}

fn resolve_rife_model_dir(
    rife_bin: &Path,
    desired: RifeModel,
    exact_2x: bool,
) -> Result<(PathBuf, bool), String> {
    let effective = if !desired.supports_arbitrary_numframe() && !exact_2x {
        RifeModel::V46
    } else {
        desired
    };

    let Some(parent) = rife_bin.parent() else {
        return Err("Dossier parent de RIFE introuvable".to_string());
    };

    let candidates = [
        (
            parent.join(effective.folder_name()),
            effective.supports_arbitrary_numframe(),
        ),
        (
            parent.join("models").join(effective.folder_name()),
            effective.supports_arbitrary_numframe(),
        ),
        (parent.join("rife-v4.6"), true),
        (parent.join("models").join("rife-v4.6"), true),
        (parent.join("rife-anime"), false),
        (parent.join("models").join("rife-anime"), false),
    ];

    for (dir, is_v4) in candidates {
        if dir.join("flownet.param").is_file() {
            return Ok((dir, is_v4));
        }
    }

    Err(format!(
        "Modèle RIFE introuvable dans {} (attendu: {})",
        parent.display(),
        effective.folder_name()
    ))
}

struct PreparedRifeBatch {
    slot: usize,
    rife_num_out: usize,
    emit_out: usize,
    src_step_committed: usize,
    is_last: bool,
}

struct GpuDoneBatch {
    slot: usize,
    read_dir: PathBuf,
    frame_count: usize,
    one_based: bool,
    src_step_committed: usize,
    is_last: bool,
}

/// Pipeline RIFE Vulkan ASYNCHRONE À 3 ÉTAGES (triple-buffering sur 3 slots) avec reprise sur segments :
/// - Étage 1 : Décodage FFmpeg + écriture JPG/PNG parallélisée sur `io_threads` CPU
/// - Étage 2 : RIFE GPU Vulkan (`-j 4:4:4`, grands lots calibrés RAM) (+ Real-ESRGAN éventuel)
/// - Étage 3 : Lecture JPG/PNG parallélisée + Upscaling GPU + Encodage par segments validés atomiquement !
#[allow(clippy::too_many_arguments)]
fn run_rife_video_pipeline_parallel(
    idx: usize,
    item: &UpscaleItem,
    out_path: &Path,
    target_res: TargetResolution,
    out_w: u32,
    out_h: u32,
    target_fps: f64,
    effective_start: f64,
    effective_duration: f64,
    ffmpeg_bin: &str,
    ffprobe_bin: &str,
    rife_bin: &Path,
    rife_model: RifeModel,
    upscale_engine: UpscaleEngine,
    realesrgan_bin: Option<&Path>,
    realesrgan_model: RealEsrganModel,
    pre_clean: &PreCleanConfig,
    has_cas: bool,
    encoder: &EncoderKind,
    output_format: UpscaleOutputFormat,
    crf: u32,
    keep_audio: bool,
    show_live: bool,
    cpu_priority: CpuPriority,
    tuning: &AutoTuning,
    use_jpg: bool,
    mut cp_ctx: Option<(&Path, &mut RenderCheckpoint)>,
    cancel_flag: &Arc<AtomicBool>,
    pause_flag: &Arc<AtomicBool>,
    force_stop_flag: &Arc<AtomicBool>,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: Option<&Arc<AutoPauseGate>>,
    tx: &mpsc::Sender<UpscaleWorkerEvent>,
    start_time: Instant,
) -> Result<PipelineOutcome, String> {
    if item.width == 0 || item.height == 0 {
        return Err("Dimensions vidéo source inconnues".to_string());
    }

    let src_fps = if item.fps.is_finite() && item.fps >= 1.0 {
        item.fps
    } else {
        30.0
    };
    let ratio = (target_fps / src_fps).clamp(1.01, 8.0);
    let is_exact_2x = (ratio - 2.0).abs() < 0.015;
    let (model_dir, is_v4_model) = resolve_rife_model_dir(rife_bin, rife_model, is_exact_2x)?;
    let effective_ratio = if !is_v4_model { 2.0 } else { ratio };
    let effective_out_fps = if !is_v4_model { src_fps * 2.0 } else { target_fps };

    let plan = compute_rife_batch_plan(tuning.rife_batch_step, effective_ratio);
    let src_w = item.width as usize;
    let src_h = item.height as usize;
    let img_ext = if use_jpg { "jpg" } else { "png" };
    let io_threads = tuning.io_threads.max(2);

    let (prior_src_frames, prior_out_frames, prior_elapsed, initial_seg_idx, total_out_est) =
        if let Some((cp_dir, ref cp)) = cp_ctx {
            std::fs::create_dir_all(cp_dir).map_err(|e| format!("Création dossier reprise: {}", e))?;
            cleanup_part_files(cp_dir);
            (
                cp.committed_src_frames as usize,
                cp.committed_out_frames as usize,
                cp.elapsed_took_secs,
                cp.segments.len(),
                cp.total_out_frames.max(1) as usize,
            )
        } else {
            (
                0usize,
                0usize,
                0.0f32,
                0usize,
                (effective_duration * effective_out_fps).round().max(1.0) as usize,
            )
        };

    // Calcul du point de reprise exact à la frame près si prior_src_frames > 0
    let mut decode_start_secs = effective_start;
    let mut decode_dur_opt = if item.trim_end_secs > 0.0 {
        Some(effective_duration)
    } else {
        None
    };

    if prior_src_frames > 0 {
        let pts = probe_video_frame_pts(&item.path, ffprobe_bin);
        let start_idx = if effective_start > 0.05 && !pts.is_empty() {
            pts.partition_point(|&p| p < effective_start - 0.0005)
        } else {
            0
        };
        let target_idx = start_idx + prior_src_frames;
        let end_idx = if item.trim_end_secs > 0.0 && !pts.is_empty() {
            pts.partition_point(|&p| p <= item.trim_end_secs + 0.0005)
        } else {
            pts.len()
        };

        if !pts.is_empty() && target_idx >= end_idx.saturating_sub(1) {
            if let Some((cp_dir, ref cp)) = cp_ctx {
                if !cp.segments.is_empty() {
                    let audio_opts = AudioMuxOptions {
                        keep_audio,
                        has_audio: item.has_audio,
                        audio_codec: item.audio_codec.as_deref(),
                        audio_bitrate_kbps: 192,
                        normalize_audio: false,
                        downmix_stereo: false,
                        remove_metadata: false,
                        effective_start,
                        effective_duration,
                        has_trim_end: item.trim_end_secs > 0.0,
                    };
                    concat_segments_and_mux_audio(
                        ffmpeg_bin,
                        cp_dir,
                        &cp.segments,
                        &item.path,
                        out_path,
                        output_format.extension(),
                        &audio_opts,
                        cpu_priority,
                    )?;
                    remove_checkpoint_dir(cp_dir);
                    return Ok(PipelineOutcome::Completed);
                }
            }
        }

        decode_start_secs =
            compute_frame_boundary_seek(&pts, target_idx, src_fps, effective_start);
        if item.trim_end_secs > 0.0 {
            decode_dur_opt = Some((item.trim_end_secs - decode_start_secs).max(0.05));
        }
    }

    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let work_dir =
        std::env::temp_dir().join(format!("forge_rife_{}_{}", std::process::id(), run_id));

    let use_esrgan = target_res.is_upscaling() && upscale_engine.is_realesrgan();
    let mut slot_dirs: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(3);
    for s in 0..3 {
        let in_d = work_dir.join(format!("s{}_in", s));
        let rife_d = work_dir.join(format!("s{}_rife", s));
        let esr_d = work_dir.join(format!("s{}_esr", s));
        std::fs::create_dir_all(&in_d).map_err(|e| format!("Création dossier temp: {}", e))?;
        std::fs::create_dir_all(&rife_d).map_err(|e| format!("Création dossier temp: {}", e))?;
        if use_esrgan {
            std::fs::create_dir_all(&esr_d)
                .map_err(|e| format!("Création dossier temp: {}", e))?;
        }
        slot_dirs.push((in_d, rife_d, esr_d));
    }

    let cleanup = || {
        let _ = std::fs::remove_dir_all(&work_dir);
    };

    // 1. Décodeur FFmpeg
    let mut dec_args = vec!["-hide_banner".into(), "-v".into(), "error".into()];
    if decode_start_secs > 0.001 {
        dec_args.extend(["-ss".into(), format!("{:.6}", decode_start_secs)]);
    }
    dec_args.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
    if let Some(dur) = decode_dur_opt {
        dec_args.extend(["-t".into(), format!("{:.6}", dur)]);
    }
    let mut dec_filters = Vec::new();
    if let Some(db) = pre_clean.deblock.filter() {
        dec_filters.push(db.to_string());
    }
    if let Some(dn) = pre_clean.denoise.filter() {
        dec_filters.push(dn.to_string());
    }
    if !dec_filters.is_empty() {
        dec_args.extend(["-vf".into(), dec_filters.join(",")]);
    }
    dec_args.extend([
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgb24".into(),
        "-".into(),
    ]);

    let mut dec_cmd = Command::new(ffmpeg_bin);
    dec_cmd
        .args(&dec_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    dec_cmd.creation_flags(CREATE_NO_WINDOW);

    let mut dec_child = match dec_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            cleanup();
            return Err(format!("Erreur lancement décodeur FFmpeg: {}", e));
        }
    };
    let dec_pid = dec_child.id();
    register_pid(active_pids, auto_pause_gate, dec_pid);
    let mut dec_stdout = dec_child.stdout.take().ok_or_else(|| {
        cleanup();
        "Flux décodeur indisponible".to_string()
    })?;

    // 2. Préparation encodeur GPU par segments (+ Upscaler GPU matériel)
    let esr_scale = if use_esrgan {
        realesrgan_model.native_scale(item.width, item.height, out_w, out_h)
    } else {
        1
    };
    let pipe_in_w = item.width * esr_scale;
    let pipe_in_h = item.height * esr_scale;

    let mut enc_pre_args: Vec<String> = Vec::new();
    let mut enc_vf_opt: Option<String> = None;

    if target_res.is_upscaling() && !use_esrgan {
        let mut post_clean = pre_clean.clone();
        post_clean.deblock = DeblockLevel::Off;
        post_clean.denoise = DenoiseLevel::Off;

        let shader_path = match resolve_shader_for_engine(upscale_engine, &post_clean) {
            Ok(p) => p,
            Err(e) => {
                kill_pid(dec_pid);
                let _ = dec_child.wait();
                unregister_pid(active_pids, auto_pause_gate, dec_pid);
                cleanup();
                return Err(e);
            }
        };
        let (p_args, vf) = match build_ffmpeg_combined_pipeline(
            target_res,
            upscale_engine,
            out_w,
            out_h,
            None,
            &post_clean,
            shader_path.as_deref(),
            has_cas,
            true,
        ) {
            Ok(v) => v,
            Err(e) => {
                kill_pid(dec_pid);
                let _ = dec_child.wait();
                unregister_pid(active_pids, auto_pause_gate, dec_pid);
                cleanup();
                return Err(e);
            }
        };
        enc_pre_args = p_args;
        enc_vf_opt = Some(vf);
    } else if use_esrgan && (pipe_in_w != out_w || pipe_in_h != out_h) {
        enc_vf_opt = Some(format!("scale={}:{}:flags=lanczos", out_w, out_h));
    }

    // 3. Orchestration 3 étages parallèles (triple-buffering)
    let (free_tx, free_rx) = mpsc::channel::<usize>();
    for s in 0..3 {
        let _ = free_tx.send(s);
    }
    let (to_gpu_tx, to_gpu_rx) = mpsc::sync_channel::<PreparedRifeBatch>(2);
    let (to_enc_tx, to_enc_rx) = mpsc::sync_channel::<GpuDoneBatch>(2);

    let shared_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let live_ui_done: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(prior_out_frames as u64));
    let uhd_mode = item.width > 1920 || item.height > 1080;
    let stage_name = if target_res.is_upscaling() {
        format!("RIFE + {}", upscale_engine.short_tag())
    } else {
        format!("RIFE ({:.0} FPS)", effective_out_fps)
    };

    let batches_per_seg = if cp_ctx.is_none() {
        usize::MAX
    } else if use_esrgan {
        1
    } else {
        (240 / plan.step_in.max(1)).clamp(1, 2)
    };

    let item_w = item.width;
    let item_h = item.height;
    let rife_j = tuning.rife_threads_arg;
    let esr_j = tuning.esrgan_threads_arg;
    let hw_speed = tuning.hw_encoder_speed;

    thread::scope(|scope| {
        // --- ÉTAGE 1 : Décodeur FFmpeg + Écriture JPG/PNG parallèle ---
        let s1_slots = &slot_dirs;
        let s1_err = Arc::clone(&shared_err);
        let s1_cancel = Arc::clone(cancel_flag);
        let s1_pause = Arc::clone(pause_flag);
        let s1_force = Arc::clone(force_stop_flag);
        scope.spawn(move || {
            let frame_bytes = src_w * src_h * 3;
            let mut pending: Vec<Vec<u8>> = Vec::with_capacity(plan.total_in);
            let mut eof = false;

            while !s1_cancel.load(Ordering::SeqCst)
                && !s1_pause.load(Ordering::SeqCst)
                && !s1_force.load(Ordering::SeqCst)
                && s1_err.lock().unwrap().is_none()
            {
                while !eof && pending.len() < plan.total_in {
                    if s1_cancel.load(Ordering::SeqCst)
                        || s1_pause.load(Ordering::SeqCst)
                        || s1_force.load(Ordering::SeqCst)
                    {
                        break;
                    }
                    let mut buf = vec![0u8; frame_bytes];
                    match dec_stdout.read_exact(&mut buf) {
                        Ok(()) => pending.push(buf),
                        Err(_) => {
                            eof = true;
                            break;
                        }
                    }
                }

                if s1_cancel.load(Ordering::SeqCst)
                    || s1_pause.load(Ordering::SeqCst)
                    || s1_force.load(Ordering::SeqCst)
                    || pending.len() < 2
                {
                    break;
                }

                if let Some(gate) = auto_pause_gate {
                    gate.wait_if_paused(&s1_cancel, &s1_force);
                }
                let Ok(slot) = free_rx.recv() else {
                    break;
                };
                if s1_cancel.load(Ordering::SeqCst)
                    || s1_pause.load(Ordering::SeqCst)
                    || s1_force.load(Ordering::SeqCst)
                    || s1_err.lock().unwrap().is_some()
                {
                    break;
                }

                let is_last = eof || pending.len() < plan.total_in;
                let batch_in = pending.len();
                let (rife_num_out, emit_out, src_step_committed) = if !is_last {
                    (plan.rife_num_out, plan.emit_out, plan.step_in)
                } else {
                    let n_out = if is_v4_model {
                        ((batch_in as f64) * effective_ratio)
                            .round()
                            .max(batch_in as f64) as usize
                    } else {
                        batch_in * 2
                    };
                    (n_out, n_out, batch_in)
                };

                let in_dir = &s1_slots[slot].0;
                clear_dir_files(in_dir);

                if let Err(e) =
                    write_frames_parallel(in_dir, &pending, item_w, item_h, use_jpg, io_threads)
                {
                    set_first_err(&s1_err, e);
                    break;
                }

                if to_gpu_tx
                    .send(PreparedRifeBatch {
                        slot,
                        rife_num_out,
                        emit_out,
                        src_step_committed,
                        is_last,
                    })
                    .is_err()
                {
                    break;
                }

                if is_last {
                    break;
                }
                pending.drain(0..plan.step_in);
            }
            drop(to_gpu_tx);
        });

        // --- ÉTAGE 2 : GPU RIFE Vulkan (+ Real-ESRGAN éventuel) ---
        let s2_slots = &slot_dirs;
        let s2_err = Arc::clone(&shared_err);
        let s2_cancel = Arc::clone(cancel_flag);
        let s2_force = Arc::clone(force_stop_flag);
        let s2_pids = Arc::clone(active_pids);
        let s2_tx = tx.clone();
        let s2_stage = stage_name.clone();
        let s2_live_done = Arc::clone(&live_ui_done);
        scope.spawn(move || {
            let pattern_arg = format!("%08d.{}", img_ext);
            let mut gpu_completed_out: usize = 0;
            while let Ok(batch) = to_gpu_rx.recv() {
                if let Some(gate) = auto_pause_gate {
                    gate.wait_if_paused(&s2_cancel, &s2_force);
                }
                if s2_cancel.load(Ordering::SeqCst)
                    || s2_force.load(Ordering::SeqCst)
                    || s2_err.lock().unwrap().is_some()
                {
                    break;
                }
                let (ref in_dir, ref rife_out_dir, ref esr_out_dir) = s2_slots[batch.slot];
                clear_dir_files(rife_out_dir);
                if use_esrgan {
                    clear_dir_files(esr_out_dir);
                }

                let mut rcmd = Command::new(rife_bin);
                if let Some(parent) = rife_bin.parent() {
                    rcmd.current_dir(parent);
                }
                rcmd.args([
                    "-i",
                    &in_dir.to_string_lossy(),
                    "-o",
                    &rife_out_dir.to_string_lossy(),
                    "-m",
                    &model_dir.to_string_lossy(),
                    "-f",
                    &pattern_arg,
                    "-j",
                    rife_j,
                ]);
                if is_v4_model {
                    rcmd.args(["-n", &batch.rife_num_out.to_string()]);
                }
                if uhd_mode {
                    rcmd.arg("-u");
                }
                rcmd.stdout(Stdio::null()).stderr(Stdio::piped());
                #[cfg(windows)]
                {
                    let mut flags = CREATE_NO_WINDOW;
                    if cpu_priority == CpuPriority::BelowNormal {
                        flags |= BELOW_NORMAL_PRIORITY_CLASS;
                    }
                    rcmd.creation_flags(flags);
                }

                match rcmd.spawn() {
                    Ok(rchild) => {
                        let batch_base = prior_out_frames + gpu_completed_out;
                        let mut last_ui_emit = Instant::now() - std::time::Duration::from_secs(1);
                        let mut last_dir_count = 0usize;
                        match wait_child_cancellable(
                            rchild,
                            &s2_pids,
                            auto_pause_gate,
                            &s2_cancel,
                            &s2_force,
                            &s2_err,
                            || {
                                if !use_esrgan {
                                    emit_live_gpu_dir_progress(
                                        rife_out_dir,
                                        batch_base,
                                        batch.emit_out,
                                        prior_out_frames,
                                        total_out_est,
                                        &s2_live_done,
                                        &mut last_ui_emit,
                                        &mut last_dir_count,
                                        start_time,
                                        idx,
                                        &s2_stage,
                                        &s2_tx,
                                    );
                                }
                            },
                        ) {
                            Ok((st, msg)) => {
                                if s2_cancel.load(Ordering::SeqCst)
                                    || s2_force.load(Ordering::SeqCst)
                                    || s2_err.lock().unwrap().is_some()
                                {
                                    break;
                                }
                                if !st.success() {
                                    let trimmed = msg.trim();
                                    set_first_err(
                                        &s2_err,
                                        if trimmed.is_empty() {
                                            "Échec de rife-ncnn-vulkan".to_string()
                                        } else {
                                            trimmed.lines().last().unwrap_or("Erreur RIFE").to_string()
                                        },
                                    );
                                    break;
                                }
                            }
                            Err(e) => {
                                set_first_err(&s2_err, e);
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        set_first_err(&s2_err, format!("Lancement RIFE: {}", e));
                        break;
                    }
                }

                let read_dir = if use_esrgan {
                    for extra_i in (batch.emit_out + 1)..=batch.rife_num_out {
                        let _ = std::fs::remove_file(
                            rife_out_dir.join(format!("{:08}.{}", extra_i, img_ext)),
                        );
                    }
                    let Some(ebin) = realesrgan_bin else {
                        set_first_err(&s2_err, "Real-ESRGAN introuvable".to_string());
                        break;
                    };
                    if let Some(gate) = auto_pause_gate {
                        gate.wait_if_paused(&s2_cancel, &s2_force);
                    }
                    let mut ecmd = Command::new(ebin);
                    if let Some(p) = ebin.parent() {
                        ecmd.current_dir(p);
                    }
                    ecmd.args([
                        "-i",
                        &rife_out_dir.to_string_lossy(),
                        "-o",
                        &esr_out_dir.to_string_lossy(),
                        "-n",
                        realesrgan_model.cli_name(),
                        "-s",
                        &esr_scale.to_string(),
                        "-f",
                        img_ext,
                        "-j",
                        esr_j,
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                    #[cfg(windows)]
                    ecmd.creation_flags(CREATE_NO_WINDOW);

                    match ecmd.spawn() {
                        Ok(echild) => {
                            let batch_base = prior_out_frames + gpu_completed_out;
                            let mut last_ui_emit = Instant::now() - std::time::Duration::from_secs(1);
                            let mut last_dir_count = 0usize;
                            match wait_child_cancellable(
                                echild,
                                &s2_pids,
                                auto_pause_gate,
                                &s2_cancel,
                                &s2_force,
                                &s2_err,
                                || {
                                    emit_live_gpu_dir_progress(
                                        esr_out_dir,
                                        batch_base,
                                        batch.emit_out,
                                        prior_out_frames,
                                        total_out_est,
                                        &s2_live_done,
                                        &mut last_ui_emit,
                                        &mut last_dir_count,
                                        start_time,
                                        idx,
                                        &s2_stage,
                                        &s2_tx,
                                    );
                                },
                            ) {
                                Ok((st, msg)) => {
                                    if s2_cancel.load(Ordering::SeqCst)
                                        || s2_force.load(Ordering::SeqCst)
                                        || s2_err.lock().unwrap().is_some()
                                    {
                                        break;
                                    }
                                    if !st.success() {
                                        let trimmed = msg.trim();
                                        set_first_err(
                                            &s2_err,
                                            if trimmed.is_empty() {
                                                "Échec Real-ESRGAN après RIFE".to_string()
                                            } else {
                                                trimmed
                                                    .lines()
                                                    .last()
                                                    .unwrap_or("Erreur Real-ESRGAN")
                                                    .to_string()
                                            },
                                        );
                                        break;
                                    }
                                }
                                Err(e) => {
                                    set_first_err(&s2_err, e);
                                    break;
                                }
                            }
                        }
                        Err(e) => {
                            set_first_err(&s2_err, format!("Lancement Real-ESRGAN: {}", e));
                            break;
                        }
                    }
                    esr_out_dir.clone()
                } else {
                    rife_out_dir.clone()
                };

                gpu_completed_out += batch.emit_out;
                let cand = (prior_out_frames + gpu_completed_out) as u64;
                s2_live_done.fetch_max(cand, Ordering::Relaxed);

                if to_enc_tx
                    .send(GpuDoneBatch {
                        slot: batch.slot,
                        read_dir,
                        frame_count: batch.emit_out,
                        one_based: true,
                        src_step_committed: batch.src_step_committed,
                        is_last: batch.is_last,
                    })
                    .is_err()
                {
                    break;
                }
            }
            drop(to_enc_tx);
        });

        // --- ÉTAGE 3 : Décodage JPG/PNG parallèle + Encodage segmenté atomique ---
        let s3_err = Arc::clone(&shared_err);
        let s3_cancel = Arc::clone(cancel_flag);
        let s3_pause = Arc::clone(pause_flag);
        let s3_force = Arc::clone(force_stop_flag);
        let s3_pids = Arc::clone(active_pids);
        let s3_tx = tx.clone();
        let s3_stage = stage_name.clone();
        let s3_pre_args = &enc_pre_args;
        let s3_vf_opt = enc_vf_opt.as_deref();
        let s3_cp_ctx = &mut cp_ctx;
        let s3_live_done = Arc::clone(&live_ui_done);

        scope.spawn(move || {
            let mut active_enc: Option<ActiveSegmentEncoder> = None;
            let mut seg_idx = initial_seg_idx;
            let mut batches_in_seg: usize = 0;
            let mut session_written: usize = 0;
            let mut last_tick = start_time;
            let mut ema_fps: f32 = 0.0;
            let mut batches_done: usize = 0;

            while let Ok(done) = to_enc_rx.recv() {
                if let Some(gate) = auto_pause_gate {
                    gate.wait_if_paused(&s3_cancel, &s3_force);
                }
                if s3_cancel.load(Ordering::SeqCst)
                    || s3_force.load(Ordering::SeqCst)
                    || s3_err.lock().unwrap().is_some()
                {
                    let _ = free_tx.send(done.slot);
                    break;
                }

                let paths: Vec<PathBuf> = (0..done.frame_count)
                    .map(|k| {
                        if done.one_based {
                            done.read_dir.join(format!("{:08}.{}", k + 1, img_ext))
                        } else {
                            done.read_dir.join(format!("f_{:05}.{}", k, img_ext))
                        }
                    })
                    .collect();

                let frames = match read_frames_parallel(&paths, io_threads) {
                    Ok(f) => f,
                    Err(e) => {
                        set_first_err(&s3_err, e);
                        let _ = free_tx.send(done.slot);
                        break;
                    }
                };

                // Libérer immédiatement le slot disque pour que l'Étage 1 prépare déjà le lot suivant
                let _ = free_tx.send(done.slot);

                if active_enc.is_none() {
                    let (part_path, final_path, seg_filename, segmented_mode) =
                        if let Some((cp_dir, _)) = s3_cp_ctx.as_ref() {
                            let fname = format!("seg_{:05}.mp4", seg_idx);
                            (
                                cp_dir.join(format!("{}.part", fname)),
                                cp_dir.join(&fname),
                                fname,
                                true,
                            )
                        } else {
                            (
                                out_path.to_path_buf(),
                                out_path.to_path_buf(),
                                String::new(),
                                false,
                            )
                        };

                    match spawn_upscale_segment_encoder(
                        ffmpeg_bin,
                        s3_pre_args,
                        s3_vf_opt,
                        pipe_in_w,
                        pipe_in_h,
                        effective_out_fps,
                        encoder,
                        crf,
                        hw_speed,
                        part_path,
                        final_path,
                        seg_filename,
                        segmented_mode,
                        cpu_priority,
                        &s3_pids,
                        auto_pause_gate,
                    ) {
                        Ok(enc) => active_enc = Some(enc),
                        Err(e) => {
                            set_first_err(&s3_err, e);
                            break;
                        }
                    }
                }

                let batch_frames = frames.len();
                let mut batch_written: u64 = 0;
                let mut write_aborted = false;
                let mut write_err_msg: Option<String> = None;

                if let Some(enc) = active_enc.as_mut() {
                    for (local_i, (raw_rgb, fw_in, fh_in)) in frames.into_iter().enumerate() {
                        if s3_cancel.load(Ordering::SeqCst) || s3_force.load(Ordering::SeqCst) {
                            write_aborted = true;
                            break;
                        }
                        if show_live && local_i == 0 {
                            if let Some(img_buf) =
                                image::RgbImage::from_raw(fw_in, fh_in, raw_rgb.clone())
                            {
                                let thumb = image::imageops::resize(
                                    &img_buf,
                                    480,
                                    270,
                                    image::imageops::FilterType::Triangle,
                                );
                                let mut rgba = Vec::with_capacity(480 * 270 * 4);
                                for px in thumb.pixels() {
                                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                                }
                                let _ = s3_tx.send(UpscaleWorkerEvent::PreviewFrame {
                                    frame: egui::ColorImage::from_rgba_unmultiplied([480, 270], &rgba),
                                });
                            }
                        }

                        if let Err(e) = enc.writer.write_all(&raw_rgb) {
                            write_err_msg = Some(format!("Écriture FFmpeg: {}", e));
                            write_aborted = true;
                            break;
                        }
                        session_written += 1;
                        batch_written += 1;
                    }

                    if !write_aborted {
                        enc.seg_src_frames += done.src_step_committed as u64;
                        enc.seg_out_frames += batch_written;
                        batches_in_seg += 1;
                    }
                }

                if write_aborted {
                    if let Some(err_str) = write_err_msg {
                        if let Some(enc) = active_enc.take() {
                            let (cp_dir_opt, cp_opt) = match s3_cp_ctx.as_mut() {
                                Some((d, cp)) => (Some(*d), Some(&mut **cp)),
                                None => (None, None),
                            };
                            let final_err = finish_upscale_segment_encoder(
                                enc,
                                false,
                                Some(&err_str),
                                &s3_pids,
                                auto_pause_gate,
                                cp_dir_opt,
                                cp_opt,
                                prior_elapsed,
                                start_time,
                                src_fps,
                            )
                            .err()
                            .unwrap_or(err_str);
                            set_first_err(&s3_err, final_err);
                        } else {
                            set_first_err(&s3_err, err_str);
                        }
                    }
                    break;
                }

                batches_done += 1;
                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f32().max(0.05);
                last_tick = now;
                let batch_fps = batch_frames as f32 / dt;
                if batches_done <= 2 || ema_fps <= 0.1 {
                    ema_fps = batch_fps;
                } else {
                    ema_fps = 0.40 * batch_fps + 0.60 * ema_fps;
                }

                let enc_done = (prior_out_frames + session_written) as u64;
                let prev = s3_live_done.fetch_max(enc_done, Ordering::Relaxed);
                let total_done_now = enc_done.max(prev);
                let total_est_u64 = (total_out_est as u64).max(total_done_now);
                let progress = (total_done_now as f32 / total_est_u64.max(1) as f32).clamp(0.0, 0.99);
                let remaining = total_est_u64.saturating_sub(total_done_now) as f32;
                let eta_secs = if ema_fps > 0.1 && remaining > 0.0 {
                    remaining / ema_fps
                } else {
                    0.0
                };
                let _ = s3_tx.send(UpscaleWorkerEvent::ItemProgress {
                    index: idx,
                    progress,
                    done_frames: total_done_now,
                    total_frames: total_est_u64,
                    current_fps: ema_fps,
                    eta_secs,
                    stage: s3_stage.clone(),
                });

                let should_commit_seg = s3_cp_ctx.is_some()
                    && (batches_in_seg >= batches_per_seg
                        || done.is_last
                        || s3_pause.load(Ordering::SeqCst));
                if should_commit_seg {
                    if let Some(enc) = active_enc.take() {
                        let (cp_dir_opt, cp_opt) = match s3_cp_ctx.as_mut() {
                            Some((d, cp)) => (Some(*d), Some(&mut **cp)),
                            None => (None, None),
                        };
                        if let Err(e) = finish_upscale_segment_encoder(
                            enc,
                            false,
                            None,
                            &s3_pids,
                            auto_pause_gate,
                            cp_dir_opt,
                            cp_opt,
                            prior_elapsed,
                            start_time,
                            src_fps,
                        ) {
                            set_first_err(&s3_err, e);
                            break;
                        }
                        seg_idx += 1;
                        batches_in_seg = 0;
                    }
                    if s3_pause.load(Ordering::SeqCst) {
                        break;
                    }
                }
            }

            if let Some(enc) = active_enc.take() {
                let abort = s3_cancel.load(Ordering::SeqCst)
                    || s3_force.load(Ordering::SeqCst)
                    || s3_err.lock().unwrap().is_some()
                    || enc.seg_out_frames == 0;
                let (cp_dir_opt, cp_opt) = match s3_cp_ctx.as_mut() {
                    Some((d, cp)) => (Some(*d), Some(&mut **cp)),
                    None => (None, None),
                };
                if let Err(e) = finish_upscale_segment_encoder(
                    enc,
                    abort,
                    None,
                    &s3_pids,
                    auto_pause_gate,
                    cp_dir_opt,
                    cp_opt,
                    prior_elapsed,
                    start_time,
                    src_fps,
                ) {
                    set_first_err(&s3_err, e);
                }
            }
        });
    });

    let _ = dec_child.kill();
    let _ = dec_child.wait();
    unregister_pid(active_pids, auto_pause_gate, dec_pid);
    cleanup();

    if cancel_flag.load(Ordering::SeqCst) {
        return Ok(PipelineOutcome::Cancelled);
    }
    if pause_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
        if let Some((_, ref cp)) = cp_ctx {
            let tot = cp.total_out_frames.max(1);
            return Ok(PipelineOutcome::Paused {
                done_frames: cp.committed_out_frames.min(tot),
                total_frames: tot,
                progress: cp.progress_ratio(),
            });
        }
        return Ok(PipelineOutcome::Cancelled);
    }
    if let Some(err) = shared_err.lock().unwrap().take() {
        return Err(err);
    }

    if let Some((cp_dir, ref cp)) = cp_ctx {
        if cp.segments.is_empty() {
            return Err("Aucun segment produit par le pipeline RIFE".to_string());
        }
        let audio_opts = AudioMuxOptions {
            keep_audio,
            has_audio: item.has_audio,
            audio_codec: item.audio_codec.as_deref(),
            audio_bitrate_kbps: 192,
            normalize_audio: false,
            downmix_stereo: false,
            remove_metadata: false,
            effective_start,
            effective_duration,
            has_trim_end: item.trim_end_secs > 0.0,
        };
        concat_segments_and_mux_audio(
            ffmpeg_bin,
            cp_dir,
            &cp.segments,
            &item.path,
            out_path,
            output_format.extension(),
            &audio_opts,
            cpu_priority,
        )?;
        remove_checkpoint_dir(cp_dir);
    } else if !out_path.is_file() {
        return Err("Échec de l'aperçu RIFE".to_string());
    }

    Ok(PipelineOutcome::Completed)
}

/// Pipeline Real-ESRGAN Vulkan ASYNCHRONE À 3 ÉTAGES avec reprise sur segments atomiques.
#[allow(clippy::too_many_arguments)]
fn run_realesrgan_video_upscale_parallel(
    idx: usize,
    item: &UpscaleItem,
    out_path: &Path,
    out_w: u32,
    out_h: u32,
    out_fps: f64,
    frame_gen: Option<(FrameGenEngine, f64)>,
    effective_start: f64,
    effective_duration: f64,
    ffmpeg_bin: &str,
    ffprobe_bin: &str,
    realesrgan_bin: &Path,
    model: RealEsrganModel,
    pre_clean: &PreCleanConfig,
    encoder: &EncoderKind,
    output_format: UpscaleOutputFormat,
    crf: u32,
    keep_audio: bool,
    show_live: bool,
    cpu_priority: CpuPriority,
    tuning: &AutoTuning,
    use_jpg: bool,
    cp_dir: &Path,
    checkpoint: &mut RenderCheckpoint,
    cancel_flag: &Arc<AtomicBool>,
    pause_flag: &Arc<AtomicBool>,
    force_stop_flag: &Arc<AtomicBool>,
    active_pids: &Arc<Mutex<Vec<u32>>>,
    auto_pause_gate: &Arc<AutoPauseGate>,
    tx: &mpsc::Sender<UpscaleWorkerEvent>,
    start_time: Instant,
) -> Result<PipelineOutcome, String> {
    if item.width == 0 || item.height == 0 {
        return Err("Dimensions vidéo source inconnues".to_string());
    }

    let src_fps = if item.fps.is_finite() && item.fps >= 1.0 {
        item.fps
    } else {
        30.0
    };
    let native_scale = model.native_scale(item.width, item.height, out_w, out_h);
    let up_w = item.width * native_scale;
    let up_h = item.height * native_scale;
    let src_w = item.width as usize;
    let src_h = item.height as usize;
    let img_ext = if use_jpg { "jpg" } else { "png" };
    let io_threads = tuning.io_threads.max(2);
    // Real-ESRGAN traite ~1 à 6 fps : des lots modérés (20–45 frames) permettent un retour visuel
    // et une sauvegarde de checkpoint toutes les ~5 à 15s tout en gardant le GPU occupé à ~99%.
    let batch_size = (tuning.esrgan_batch_size / 4).clamp(20, 45);
    let esr_j = tuning.esrgan_threads_arg;
    let hw_speed = tuning.hw_encoder_speed;

    std::fs::create_dir_all(cp_dir).map_err(|e| format!("Création dossier reprise: {}", e))?;
    cleanup_part_files(cp_dir);

    let prior_src_frames = checkpoint.committed_src_frames as usize;
    let prior_out_frames = checkpoint.committed_out_frames as usize;
    let prior_elapsed = checkpoint.elapsed_took_secs;
    let total_frames_est = checkpoint.total_out_frames.max(1) as usize;
    let initial_seg_idx = checkpoint.segments.len();

    let mut decode_start_secs = effective_start;
    let mut decode_dur_opt = if item.trim_end_secs > 0.0 {
        Some(effective_duration)
    } else {
        None
    };

    if prior_src_frames > 0 {
        let pts = probe_video_frame_pts(&item.path, ffprobe_bin);
        let start_idx = if effective_start > 0.05 && !pts.is_empty() {
            pts.partition_point(|&p| p < effective_start - 0.0005)
        } else {
            0
        };
        let target_idx = start_idx + prior_src_frames;
        let end_idx = if item.trim_end_secs > 0.0 && !pts.is_empty() {
            pts.partition_point(|&p| p <= item.trim_end_secs + 0.0005)
        } else {
            pts.len()
        };

        if !pts.is_empty() && target_idx >= end_idx && !checkpoint.segments.is_empty() {
            let audio_opts = AudioMuxOptions {
                keep_audio,
                has_audio: item.has_audio,
                audio_codec: item.audio_codec.as_deref(),
                audio_bitrate_kbps: 192,
                normalize_audio: false,
                downmix_stereo: false,
                remove_metadata: false,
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
                output_format.extension(),
                &audio_opts,
                cpu_priority,
            )?;
            remove_checkpoint_dir(cp_dir);
            return Ok(PipelineOutcome::Completed);
        }

        decode_start_secs =
            compute_frame_boundary_seek(&pts, target_idx, src_fps, effective_start);
        if item.trim_end_secs > 0.0 {
            decode_dur_opt = Some((item.trim_end_secs - decode_start_secs).max(0.05));
        }
    }

    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let work_dir =
        std::env::temp_dir().join(format!("forge_esrgan_{}_{}", std::process::id(), run_id));

    let mut slot_dirs: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(3);
    for s in 0..3 {
        let in_d = work_dir.join(format!("s{}_in", s));
        let out_d = work_dir.join(format!("s{}_out", s));
        std::fs::create_dir_all(&in_d).map_err(|e| format!("Création dossier temp: {}", e))?;
        std::fs::create_dir_all(&out_d).map_err(|e| format!("Création dossier temp: {}", e))?;
        slot_dirs.push((in_d, out_d));
    }

    let cleanup = || {
        let _ = std::fs::remove_dir_all(&work_dir);
    };

    let mut dec_args = vec!["-hide_banner".into(), "-v".into(), "error".into()];
    if decode_start_secs > 0.001 {
        dec_args.extend(["-ss".into(), format!("{:.6}", decode_start_secs)]);
    }
    dec_args.extend(["-i".into(), item.path.to_string_lossy().to_string()]);
    if let Some(dur) = decode_dur_opt {
        dec_args.extend(["-t".into(), format!("{:.6}", dur)]);
    }

    let mut dec_filters = Vec::new();
    if let Some(db) = pre_clean.deblock.filter() {
        dec_filters.push(db.to_string());
    }
    if let Some(dn) = pre_clean.denoise.filter() {
        dec_filters.push(dn.to_string());
    }
    if let Some((fg_eng, tfps)) = frame_gen {
        if let Some(tf) = ffmpeg_temporal_filter_string(fg_eng, tfps) {
            dec_filters.push(tf);
        }
    }
    if !dec_filters.is_empty() {
        dec_args.extend(["-vf".into(), dec_filters.join(",")]);
    }
    dec_args.extend([
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgb24".into(),
        "-".into(),
    ]);

    let mut dec_cmd = Command::new(ffmpeg_bin);
    dec_cmd
        .args(&dec_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    dec_cmd.creation_flags(CREATE_NO_WINDOW);

    let mut dec_child = match dec_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            cleanup();
            return Err(format!("Erreur lancement décodeur FFmpeg: {}", e));
        }
    };
    let dec_pid = dec_child.id();
    register_pid(active_pids, Some(auto_pause_gate), dec_pid);
    let mut dec_stdout = dec_child.stdout.take().ok_or_else(|| {
        cleanup();
        "Flux décodeur indisponible".to_string()
    })?;

    let enc_vf_opt = if up_w != out_w || up_h != out_h {
        Some(format!("scale={}:{}:flags=lanczos", out_w, out_h))
    } else {
        None
    };

    let (free_tx, free_rx) = mpsc::channel::<usize>();
    for s in 0..3 {
        let _ = free_tx.send(s);
    }
    let (to_gpu_tx, to_gpu_rx) = mpsc::sync_channel::<(usize, usize)>(2);
    let (to_enc_tx, to_enc_rx) = mpsc::sync_channel::<GpuDoneBatch>(2);
    let shared_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let live_ui_done: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(prior_out_frames as u64));
    let item_w = item.width;
    let item_h = item.height;
    let stage_label = format!("IA Real-ESRGAN ({})", model.cli_name());
    let fg_ratio = if frame_gen.is_some() {
        (out_fps.max(1.0) / src_fps.max(1.0)).max(1.0)
    } else {
        1.0
    };

    thread::scope(|scope| {
        let s1_slots = &slot_dirs;
        let s1_err = Arc::clone(&shared_err);
        let s1_cancel = Arc::clone(cancel_flag);
        let s1_pause = Arc::clone(pause_flag);
        let s1_force = Arc::clone(force_stop_flag);
        scope.spawn(move || {
            let frame_bytes = src_w * src_h * 3;
            let mut eof = false;
            while !eof
                && !s1_cancel.load(Ordering::SeqCst)
                && !s1_pause.load(Ordering::SeqCst)
                && !s1_force.load(Ordering::SeqCst)
                && s1_err.lock().unwrap().is_none()
            {
                let mut frames = Vec::with_capacity(batch_size);
                for _ in 0..batch_size {
                    if s1_cancel.load(Ordering::SeqCst)
                        || s1_pause.load(Ordering::SeqCst)
                        || s1_force.load(Ordering::SeqCst)
                    {
                        break;
                    }
                    let mut buf = vec![0u8; frame_bytes];
                    match dec_stdout.read_exact(&mut buf) {
                        Ok(()) => frames.push(buf),
                        Err(_) => {
                            eof = true;
                            break;
                        }
                    }
                }
                if frames.is_empty()
                    || s1_cancel.load(Ordering::SeqCst)
                    || s1_pause.load(Ordering::SeqCst)
                    || s1_force.load(Ordering::SeqCst)
                {
                    break;
                }
                auto_pause_gate.wait_if_paused(&s1_cancel, &s1_force);
                let Ok(slot) = free_rx.recv() else {
                    break;
                };
                if s1_cancel.load(Ordering::SeqCst)
                    || s1_pause.load(Ordering::SeqCst)
                    || s1_force.load(Ordering::SeqCst)
                {
                    break;
                }
                let in_dir = &s1_slots[slot].0;
                clear_dir_files(in_dir);
                if let Err(e) =
                    write_frames_parallel(in_dir, &frames, item_w, item_h, use_jpg, io_threads)
                {
                    set_first_err(&s1_err, e);
                    break;
                }
                if to_gpu_tx.send((slot, frames.len())).is_err() {
                    break;
                }
            }
            drop(to_gpu_tx);
        });

        let s2_slots = &slot_dirs;
        let s2_err = Arc::clone(&shared_err);
        let s2_cancel = Arc::clone(cancel_flag);
        let s2_force = Arc::clone(force_stop_flag);
        let s2_pids = Arc::clone(active_pids);
        let s2_tx = tx.clone();
        let s2_stage = stage_label.clone();
        let s2_live_done = Arc::clone(&live_ui_done);
        scope.spawn(move || {
            let mut gpu_completed_batches: usize = 0;
            while let Ok((slot, count)) = to_gpu_rx.recv() {
                auto_pause_gate.wait_if_paused(&s2_cancel, &s2_force);
                if s2_cancel.load(Ordering::SeqCst)
                    || s2_force.load(Ordering::SeqCst)
                    || s2_err.lock().unwrap().is_some()
                {
                    break;
                }
                let (ref in_dir, ref out_dir) = s2_slots[slot];
                clear_dir_files(out_dir);

                let mut ecmd = Command::new(realesrgan_bin);
                if let Some(p) = realesrgan_bin.parent() {
                    ecmd.current_dir(p);
                }
                ecmd.args([
                    "-i",
                    &in_dir.to_string_lossy(),
                    "-o",
                    &out_dir.to_string_lossy(),
                    "-n",
                    model.cli_name(),
                    "-s",
                    &native_scale.to_string(),
                    "-f",
                    img_ext,
                    "-j",
                    esr_j,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
                #[cfg(windows)]
                {
                    let mut flags = CREATE_NO_WINDOW;
                    if cpu_priority == CpuPriority::BelowNormal {
                        flags |= BELOW_NORMAL_PRIORITY_CLASS;
                    }
                    ecmd.creation_flags(flags);
                }

                match ecmd.spawn() {
                    Ok(echild) => {
                        let batch_base = prior_out_frames + gpu_completed_batches;
                        let mut last_ui_emit = Instant::now() - std::time::Duration::from_secs(1);
                        let mut last_dir_count = 0usize;
                        let res = wait_child_cancellable(
                            echild,
                            &s2_pids,
                            Some(auto_pause_gate),
                            &s2_cancel,
                            &s2_force,
                            &s2_err,
                            || {
                                emit_live_gpu_dir_progress(
                                    out_dir,
                                    batch_base,
                                    count,
                                    prior_out_frames,
                                    total_frames_est,
                                    &s2_live_done,
                                    &mut last_ui_emit,
                                    &mut last_dir_count,
                                    start_time,
                                    idx,
                                    &s2_stage,
                                    &s2_tx,
                                );
                            },
                        );
                        match res {
                            Ok((st, msg)) => {
                                if s2_cancel.load(Ordering::SeqCst)
                                    || s2_force.load(Ordering::SeqCst)
                                    || s2_err.lock().unwrap().is_some()
                                {
                                    break;
                                }
                                if !st.success() {
                                    let trimmed = msg.trim();
                                    set_first_err(
                                        &s2_err,
                                        if trimmed.is_empty() {
                                            "Échec de realesrgan-ncnn-vulkan".to_string()
                                        } else {
                                            trimmed
                                                .lines()
                                                .last()
                                                .unwrap_or("Erreur Real-ESRGAN")
                                                .to_string()
                                        },
                                    );
                                    break;
                                }
                            }
                            Err(e) => {
                                set_first_err(&s2_err, e);
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        set_first_err(&s2_err, format!("Lancement Real-ESRGAN: {}", e));
                        break;
                    }
                }

                gpu_completed_batches += count;
                let cand = (prior_out_frames + gpu_completed_batches) as u64;
                s2_live_done.fetch_max(cand, Ordering::Relaxed);

                let src_equiv = if frame_gen.is_some() {
                    ((count as f64) / fg_ratio).round().max(1.0) as usize
                } else {
                    count
                };

                if to_enc_tx
                    .send(GpuDoneBatch {
                        slot,
                        read_dir: out_dir.clone(),
                        frame_count: count,
                        one_based: false,
                        src_step_committed: src_equiv,
                        is_last: false,
                    })
                    .is_err()
                {
                    break;
                }
            }
            drop(to_enc_tx);
        });

        let s3_err = Arc::clone(&shared_err);
        let s3_cancel = Arc::clone(cancel_flag);
        let s3_pause = Arc::clone(pause_flag);
        let s3_force = Arc::clone(force_stop_flag);
        let s3_pids = Arc::clone(active_pids);
        let s3_tx = tx.clone();
        let s3_stage = stage_label.clone();
        let s3_vf = enc_vf_opt.as_deref();
        let s3_cp = &mut *checkpoint;
        let s3_live_done = Arc::clone(&live_ui_done);
        scope.spawn(move || {
            let mut seg_idx = initial_seg_idx;
            let mut session_written: usize = 0;
            let mut last_tick = start_time;
            let mut ema_fps: f32 = 0.0;
            let mut batches_done: usize = 0;

            while let Ok(done) = to_enc_rx.recv() {
                auto_pause_gate.wait_if_paused(&s3_cancel, &s3_force);
                if s3_cancel.load(Ordering::SeqCst)
                    || s3_force.load(Ordering::SeqCst)
                    || s3_err.lock().unwrap().is_some()
                {
                    let _ = free_tx.send(done.slot);
                    break;
                }
                let paths: Vec<PathBuf> = (0..done.frame_count)
                    .map(|k| done.read_dir.join(format!("f_{:05}.{}", k, img_ext)))
                    .collect();

                let frames = match read_frames_parallel(&paths, io_threads) {
                    Ok(f) => f,
                    Err(e) => {
                        set_first_err(&s3_err, e);
                        let _ = free_tx.send(done.slot);
                        break;
                    }
                };
                let _ = free_tx.send(done.slot);

                let fname = format!("seg_{:05}.mp4", seg_idx);
                let part_path = cp_dir.join(format!("{}.part", fname));
                let final_path = cp_dir.join(&fname);
                let mut enc = match spawn_upscale_segment_encoder(
                    ffmpeg_bin,
                    &[],
                    s3_vf,
                    up_w,
                    up_h,
                    out_fps,
                    encoder,
                    crf,
                    hw_speed,
                    part_path,
                    final_path,
                    fname,
                    true,
                    cpu_priority,
                    &s3_pids,
                    Some(auto_pause_gate),
                ) {
                    Ok(e) => e,
                    Err(e) => {
                        set_first_err(&s3_err, e);
                        break;
                    }
                };

                let batch_frames = frames.len();
                let mut write_aborted = false;
                let mut write_err_msg: Option<String> = None;
                for (local_i, (raw_rgb, fw_in, fh_in)) in frames.into_iter().enumerate() {
                    if s3_cancel.load(Ordering::SeqCst) || s3_force.load(Ordering::SeqCst) {
                        write_aborted = true;
                        break;
                    }
                    if show_live && local_i == 0 {
                        if let Some(img_buf) =
                            image::RgbImage::from_raw(fw_in, fh_in, raw_rgb.clone())
                        {
                            let thumb = image::imageops::resize(
                                &img_buf,
                                480,
                                270,
                                image::imageops::FilterType::Triangle,
                            );
                            let mut rgba = Vec::with_capacity(480 * 270 * 4);
                            for px in thumb.pixels() {
                                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                            }
                            let _ = s3_tx.send(UpscaleWorkerEvent::PreviewFrame {
                                frame: egui::ColorImage::from_rgba_unmultiplied([480, 270], &rgba),
                            });
                        }
                    }
                    if let Err(e) = enc.writer.write_all(&raw_rgb) {
                        write_err_msg = Some(format!("Écriture FFmpeg: {}", e));
                        write_aborted = true;
                        break;
                    }
                    session_written += 1;
                    enc.seg_out_frames += 1;
                }
                enc.seg_src_frames = done.src_step_committed as u64;

                let user_aborted =
                    s3_cancel.load(Ordering::SeqCst) || s3_force.load(Ordering::SeqCst);
                if let Err(e) = finish_upscale_segment_encoder(
                    enc,
                    user_aborted && write_aborted && write_err_msg.is_none(),
                    write_err_msg.as_deref(),
                    &s3_pids,
                    Some(auto_pause_gate),
                    Some(cp_dir),
                    Some(&mut *s3_cp),
                    prior_elapsed,
                    start_time,
                    src_fps,
                ) {
                    set_first_err(&s3_err, e);
                    break;
                }
                if write_aborted {
                    if let Some(err_str) = write_err_msg {
                        set_first_err(&s3_err, err_str);
                    }
                    break;
                }
                seg_idx += 1;

                batches_done += 1;
                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f32().max(0.05);
                last_tick = now;
                let batch_fps = batch_frames as f32 / dt;
                if batches_done <= 2 || ema_fps <= 0.1 {
                    ema_fps = batch_fps;
                } else {
                    ema_fps = 0.40 * batch_fps + 0.60 * ema_fps;
                }

                let enc_done = (prior_out_frames + session_written) as u64;
                let prev = s3_live_done.fetch_max(enc_done, Ordering::Relaxed);
                let total_done_now = enc_done.max(prev);
                let total_est_u64 = (total_frames_est as u64).max(total_done_now);
                let progress =
                    (total_done_now as f32 / total_est_u64.max(1) as f32).clamp(0.0, 0.99);
                let remaining = total_est_u64.saturating_sub(total_done_now) as f32;
                let eta_secs = if ema_fps > 0.1 && remaining > 0.0 {
                    remaining / ema_fps
                } else {
                    0.0
                };
                let _ = s3_tx.send(UpscaleWorkerEvent::ItemProgress {
                    index: idx,
                    progress,
                    done_frames: total_done_now,
                    total_frames: total_est_u64,
                    current_fps: ema_fps,
                    eta_secs,
                    stage: s3_stage.clone(),
                });

                if s3_pause.load(Ordering::SeqCst) {
                    break;
                }
            }
        });
    });

    let _ = dec_child.kill();
    let _ = dec_child.wait();
    unregister_pid(active_pids, Some(auto_pause_gate), dec_pid);
    cleanup();

    if cancel_flag.load(Ordering::SeqCst) {
        return Ok(PipelineOutcome::Cancelled);
    }
    if pause_flag.load(Ordering::SeqCst) || force_stop_flag.load(Ordering::SeqCst) {
        let tot = checkpoint.total_out_frames.max(1);
        return Ok(PipelineOutcome::Paused {
            done_frames: checkpoint.committed_out_frames.min(tot),
            total_frames: tot,
            progress: checkpoint.progress_ratio(),
        });
    }
    if let Some(err) = shared_err.lock().unwrap().take() {
        return Err(err);
    }

    if checkpoint.segments.is_empty() {
        return Err("Aucun segment produit par Real-ESRGAN".to_string());
    }

    let audio_opts = AudioMuxOptions {
        keep_audio,
        has_audio: item.has_audio,
        audio_codec: item.audio_codec.as_deref(),
        audio_bitrate_kbps: 192,
        normalize_audio: false,
        downmix_stereo: false,
        remove_metadata: false,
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
        output_format.extension(),
        &audio_opts,
        cpu_priority,
    )?;
    remove_checkpoint_dir(cp_dir);
    Ok(PipelineOutcome::Completed)
}

#[allow(clippy::too_many_arguments)]
fn parse_ffmpeg_progress_stream<R: Read>(
    stream: R,
    idx: usize,
    base_done_frames: u64,
    prior_session_done_frames: u64,
    total_out_frames: u64,
    out_fps: f64,
    stage: &str,
    start_time: Instant,
    tx: &mpsc::Sender<UpscaleWorkerEvent>,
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
                let done_frames = (base_done_frames + seg_frames).min(total_out_frames.max(1));
                let total = total_out_frames.max(done_frames).max(1);
                let progress = (done_frames as f32 / total as f32).clamp(0.0, 0.99);
                let rem_frames = total.saturating_sub(done_frames) as f32;
                let session_done = done_frames.saturating_sub(prior_session_done_frames);
                let eta_secs = if cur_fps > 0.5 && rem_frames > 0.0 {
                    rem_frames / cur_fps
                } else if session_done > 20 {
                    let elapsed = start_time.elapsed().as_secs_f32();
                    (elapsed / session_done as f32) * rem_frames
                } else {
                    0.0
                };
                let _ = tx.send(UpscaleWorkerEvent::ItemProgress {
                    index: idx,
                    progress,
                    done_frames,
                    total_frames: total,
                    current_fps: cur_fps,
                    eta_secs,
                    stage: stage.to_string(),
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

/// Écrit un lot d'images RGB24 en parallèle sur `num_threads` cœurs CPU (JPG q=95 ou PNG rapide).
fn write_frames_parallel(
    dir: &Path,
    frames: &[Vec<u8>],
    w: u32,
    h: u32,
    use_jpg: bool,
    num_threads: usize,
) -> Result<(), String> {
    let total = frames.len();
    if total == 0 {
        return Ok(());
    }
    let workers = num_threads.clamp(1, total);
    let chunk_size = total.div_ceil(workers);
    let first_err: Mutex<Option<String>> = Mutex::new(None);
    let ext = if use_jpg { "jpg" } else { "png" };

    thread::scope(|s| {
        for (chunk_idx, chunk) in frames.chunks(chunk_size).enumerate() {
            let base_i = chunk_idx * chunk_size;
            let err_ref = &first_err;
            s.spawn(move || {
                for (offset, rgb) in chunk.iter().enumerate() {
                    let p = dir.join(format!("f_{:05}.{}", base_i + offset, ext));
                    let res = if use_jpg {
                        write_fast_rgb_jpg(&p, w, h, rgb)
                    } else {
                        write_fast_rgb_png(&p, w, h, rgb)
                    };
                    if let Err(e) = res {
                        let mut g = err_ref.lock().unwrap();
                        if g.is_none() {
                            *g = Some(e);
                        }
                        break;
                    }
                }
            });
        }
    });

    if let Some(e) = first_err.into_inner().unwrap() {
        Err(e)
    } else {
        Ok(())
    }
}

/// Décode un lot d'images JPG/PNG en parallèle sur `num_threads` cœurs CPU tout en préservant l'ordre exact.
fn read_frames_parallel(
    paths: &[PathBuf],
    num_threads: usize,
) -> Result<Vec<(Vec<u8>, u32, u32)>, String> {
    let total = paths.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    let workers = num_threads.clamp(1, total);
    let chunk_size = total.div_ceil(workers);
    let mut results: Vec<Option<(Vec<u8>, u32, u32)>> = vec![None; total];
    let first_err: Mutex<Option<String>> = Mutex::new(None);

    thread::scope(|s| {
        for (chunk_paths, chunk_out) in paths.chunks(chunk_size).zip(results.chunks_mut(chunk_size))
        {
            let err_ref = &first_err;
            s.spawn(move || {
                for (p, slot) in chunk_paths.iter().zip(chunk_out.iter_mut()) {
                    match image::open(p) {
                        Ok(im) => {
                            let rgb = im.to_rgb8();
                            let (w, h) = rgb.dimensions();
                            *slot = Some((rgb.into_raw(), w, h));
                        }
                        Err(e) => {
                            let mut g = err_ref.lock().unwrap();
                            if g.is_none() {
                                *g = Some(format!("Lecture {}: {}", p.display(), e));
                            }
                            break;
                        }
                    }
                }
            });
        }
    });

    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }

    let mut out = Vec::with_capacity(total);
    for item in results {
        match item {
            Some(v) => out.push(v),
            None => return Err("Frame décodée manquante".to_string()),
        }
    }
    Ok(out)
}

fn write_fast_rgb_jpg(path: &Path, w: u32, h: u32, rgb: &[u8]) -> Result<(), String> {
    let file =
        std::fs::File::create(path).map_err(|e| format!("Création JPG temporaire: {}", e))?;
    let writer = BufWriter::new(file);
    let mut encoder = JpegEncoder::new_with_quality(writer, 95);
    encoder
        .encode(rgb, w, h, ColorType::Rgb8.into())
        .map_err(|e| format!("Encodage JPG temporaire: {}", e))
}

fn write_fast_rgb_png(path: &Path, w: u32, h: u32, rgb: &[u8]) -> Result<(), String> {
    let file =
        std::fs::File::create(path).map_err(|e| format!("Création PNG temporaire: {}", e))?;
    let writer = BufWriter::new(file);
    let encoder = PngEncoder::new_with_quality(writer, CompressionType::Fast, FilterType::NoFilter);
    encoder
        .write_image(rgb, w, h, ColorType::Rgb8.into())
        .map_err(|e| format!("Encodage PNG temporaire: {}", e))
}

#[allow(clippy::too_many_arguments)]
fn render_realesrgan_single_preview(
    ffmpeg_bin: &str,
    realesrgan_bin: &Path,
    video_path: &Path,
    seek_secs: f64,
    src_w: u32,
    src_h: u32,
    target_w: u32,
    target_h: u32,
    model: RealEsrganModel,
    pre_clean: &PreCleanConfig,
) -> Result<(egui::ColorImage, egui::ColorImage, f32), String> {
    let start = Instant::now();
    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tmp =
        std::env::temp_dir().join(format!("forge_esr_prev_{}_{}", std::process::id(), run_id));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let in_png = tmp.join("in.png");
    let out_png = tmp.join("out.png");

    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
        "-ss".into(),
        format!("{:.2}", seek_secs.max(0.0)),
        "-i".into(),
        video_path.to_string_lossy().to_string(),
        "-frames:v".into(),
        "1".into(),
    ];
    let mut pre = Vec::new();
    if let Some(db) = pre_clean.deblock.filter() {
        pre.push(db.to_string());
    }
    if let Some(dn) = pre_clean.denoise.filter() {
        pre.push(dn.to_string());
    }
    if !pre.is_empty() {
        args.extend(["-vf".into(), pre.join(",")]);
    }
    args.push(in_png.to_string_lossy().to_string());

    let mut ext_cmd = Command::new(ffmpeg_bin);
    ext_cmd.args(&args).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    ext_cmd.creation_flags(CREATE_NO_WINDOW);
    if !ext_cmd.status().map(|s| s.success()).unwrap_or(false) || !in_png.is_file() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err("Impossible d'extraire l'image source".to_string());
    }

    let scale = model.native_scale(src_w, src_h, target_w, target_h);
    let mut esr = Command::new(realesrgan_bin);
    if let Some(parent) = realesrgan_bin.parent() {
        esr.current_dir(parent);
    }
    esr.args([
        "-i",
        &in_png.to_string_lossy(),
        "-o",
        &out_png.to_string_lossy(),
        "-n",
        model.cli_name(),
        "-s",
        &scale.to_string(),
        "-f",
        "png",
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    esr.creation_flags(CREATE_NO_WINDOW);

    let esr_out = esr
        .output()
        .map_err(|e| format!("Lancement Real-ESRGAN impossible: {}", e))?;
    if !esr_out.status.success() || !out_png.is_file() {
        let msg = String::from_utf8_lossy(&esr_out.stderr).trim().to_string();
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(if msg.is_empty() {
            "Erreur Real-ESRGAN lors de l'aperçu".to_string()
        } else {
            msg
        });
    }

    let elapsed = start.elapsed().as_secs_f32();
    let tw = target_w.clamp(320, 3840) as usize;
    let th = target_h.clamp(180, 2160) as usize;

    let orig_img = extract_single_rgba_frame(
        ffmpeg_bin,
        &video_path.to_string_lossy(),
        seek_secs,
        tw,
        th,
        "bilinear",
    )
    .ok_or_else(|| "Erreur extraction original".to_string())?;

    let up_dyn = image::open(&out_png)
        .map_err(|e| format!("Lecture image IA: {}", e))?
        .resize_exact(tw as u32, th as u32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let up_img = egui::ColorImage::from_rgba_unmultiplied([tw, th], up_dyn.as_raw());

    let _ = std::fs::remove_dir_all(&tmp);
    Ok((orig_img, up_img, elapsed))
}

fn set_first_err(slot: &Arc<Mutex<Option<String>>>, msg: String) {
    if let Ok(mut g) = slot.lock() {
        if g.is_none() {
            *g = Some(msg);
        }
    }
}

fn clear_dir_files(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn register_pid(pids: &Arc<Mutex<Vec<u32>>>, gate: Option<&Arc<AutoPauseGate>>, pid: u32) {
    if let Ok(mut guard) = pids.lock() {
        guard.push(pid);
    }
    if let Some(g) = gate {
        g.register_child_pid(pid);
    }
}

fn unregister_pid(pids: &Arc<Mutex<Vec<u32>>>, gate: Option<&Arc<AutoPauseGate>>, pid: u32) {
    if let Ok(mut guard) = pids.lock() {
        guard.retain(|&p| p != pid);
    }
    if let Some(g) = gate {
        g.unregister_child_pid(pid);
    }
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
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
    }
}

fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_target_dims_landscape_and_portrait() {
        assert_eq!(TargetResolution::Original.compute_target_dims(1280, 720), (1280, 720));
        assert_eq!(TargetResolution::P1080.compute_target_dims(1280, 720), (1920, 1080));
        assert_eq!(TargetResolution::P1440.compute_target_dims(1280, 720), (2560, 1440));
        assert_eq!(TargetResolution::P2160.compute_target_dims(1280, 720), (3840, 2160));
        assert_eq!(TargetResolution::Scale2x.compute_target_dims(1280, 720), (2560, 1440));
        assert_eq!(TargetResolution::P1080.compute_target_dims(720, 1280), (1080, 1920));
        assert_eq!(TargetResolution::P1440.compute_target_dims(720, 1280), (1440, 2560));

        let (w, h) = TargetResolution::P1080.compute_target_dims(853, 480);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn test_compute_target_fps() {
        assert_eq!(FrameGenTarget::Off.compute_target_fps(30.0), (30.0, false));
        assert_eq!(FrameGenTarget::Mult2x.compute_target_fps(30.0), (60.0, true));
        assert_eq!(FrameGenTarget::Mult2x.compute_target_fps(24.0), (48.0, true));
        assert_eq!(FrameGenTarget::Lock60.compute_target_fps(24.0), (60.0, true));
        assert_eq!(FrameGenTarget::Lock60.compute_target_fps(60.0), (60.0, false));
        assert_eq!(FrameGenTarget::Lock120.compute_target_fps(60.0), (120.0, true));
    }

    #[test]
    fn test_compute_rife_batch_plan_zero_drift() {
        let p2 = compute_rife_batch_plan(240, 2.0);
        assert_eq!(p2.total_in, 241);
        assert_eq!(p2.rife_num_out, 482);
        assert_eq!(p2.emit_out, 480);

        let p25 = compute_rife_batch_plan(240, 2.5);
        assert_eq!(p25.total_in, 242);
        assert_eq!(p25.rife_num_out, 605);
        assert_eq!(p25.emit_out, 600);

        let p24 = compute_rife_batch_plan(240, 2.4);
        assert_eq!(p24.total_in, 245);
        assert_eq!(p24.rife_num_out, 588);
        assert_eq!(p24.emit_out, 576);
    }

    #[test]
    fn test_build_pipeline_fsrcnnx16_color_faithful_default_and_vivid_opt_in() {
        let pre = PreCleanConfig::default();
        let shader = Path::new(r"C:\Temp\forge_FSRCNNX_16_v2_s14.glsl");
        let (pre_args, vf) = build_ffmpeg_combined_pipeline(
            TargetResolution::P1440,
            UpscaleEngine::Fsrcnnx16Clarity,
            2560,
            1440,
            None,
            &pre,
            Some(shader),
            true,
            true,
        )
        .unwrap();
        assert!(pre_args.contains(&"vulkan=vk".to_string()));
        // Par défaut (CrispHd), aucune altération de saturation/contraste !
        assert!(!vf.contains("saturation="));
        assert!(!vf.contains("contrast="));
        assert!(vf.contains("custom_shader_path='C\\:/Temp/forge_FSRCNNX_16_v2_s14.glsl'"));
        assert!(!vf.contains("cas="));

        // En mode Vivid explicite, la saturation optionnelle s'active bien
        let mut vivid = pre.clone();
        vivid.clarity = ClarityBoost::Vivid;
        let (_, vf_vivid) = build_ffmpeg_combined_pipeline(
            TargetResolution::P1440,
            UpscaleEngine::Fsrcnnx16Clarity,
            2560,
            1440,
            None,
            &vivid,
            Some(shader),
            true,
            true,
        )
        .unwrap();
        assert!(vf_vivid.contains("contrast=1.04:saturation=1.06"));
    }

    #[test]
    fn test_estimate_item_seconds_rife_v46_vs_anime_and_gpu_contention() {
        use crate::hardware::{GpuVendor, HardwareProfile, HardwareTier, PerformanceMode};

        let hw = HardwareProfile {
            cpu_name: "AMD Ryzen 7 5800X".to_string(),
            cpu_cores: 8,
            cpu_threads: 16,
            ram_total_gb: 64.0,
            gpu_name: "AMD Radeon RX 9060 XT".to_string(),
            gpu_vendor: GpuVendor::Amd,
            tier: HardwareTier::Ultra,
            detected: true,
        };
        let tuning = hw.compute_tuning(PerformanceMode::Auto);

        let mut st = VideoUpscalerState::default();
        st.capabilities.has_libplacebo_vulkan = true;
        st.capabilities.available_encoders = vec![EncoderKind::AmfHevc];
        st.selected_encoder = 0;

        // Preset Animé doit sélectionner rife-v4.6 (rapide) et couleurs fidèles !
        st.apply_preset(UpscaleQuickPreset::Anime1440p);
        assert_eq!(st.rife_model, RifeModel::V46);
        assert_eq!(st.pre_clean.clarity.libplacebo_color_params(), (1.0, 1.0));

        let sao_item = UpscaleItem {
            path: PathBuf::from("SAO.mp4"),
            name: "SAO.mp4".to_string(),
            size_bytes: 200_000_000,
            duration_secs: 1423.0,
            width: 1280,
            height: 720,
            fps: 24.0,
            nb_frames: None,
            original_codec: "h264".to_string(),
            audio_codec: Some("aac".to_string()),
            has_audio: true,
            trim_start_secs: 0.0,
            trim_end_secs: 0.0,
            status: UpscaleItemStatus::Pending,
        };

        st.frame_gen_target = FrameGenTarget::Mult2x;
        st.frame_gen_engine = FrameGenEngine::RifeVulkan;

        // Avec rife-v4.6 : ~25-35 min estimé (cohérent avec ~37-45 fps réels en pipeline complet)
        st.rife_model = RifeModel::V46;
        let est_v46 = st.estimate_item_seconds(&sao_item, &tuning, true);
        assert!(
            (1400.0..=2400.0).contains(&est_v46),
            "rife-v4.6 estimate should be ~23-40m, got {}s",
            est_v46
        );

        // Avec rife-anime : ~85-110 min estimé (cohérent avec 11.9 fps / ~95 min réels observés !)
        st.rife_model = RifeModel::Anime;
        let est_anime = st.estimate_item_seconds(&sao_item, &tuning, true);
        assert!(
            (4800.0..=6600.0).contains(&est_anime),
            "rife-anime estimate should be ~80-110m, got {}s",
            est_anime
        );
        assert!(est_anime > est_v46 * 2.5);
    }

    #[test]
    fn test_build_pipeline_amd_vsr_fast_no_cpu_gradfun() {
        let pre = PreCleanConfig::default();
        let (pre_args, vf) = build_ffmpeg_combined_pipeline(
            TargetResolution::P1440,
            UpscaleEngine::AmdVsr11,
            2560,
            1440,
            None,
            &pre,
            None,
            true,
            true,
        )
        .unwrap();
        assert!(pre_args.contains(&"amf=amf@d3d".to_string()));
        assert!(vf.contains("format=bgra,hwupload,sr_amf=w=2560:h=1440:algorithm=sr1-1"));
        assert!(!vf.contains("gradfun"));
    }

    #[test]
    fn test_parallel_jpg_roundtrip() {
        let dir = std::env::temp_dir().join(format!("forge_par_jpg_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let frames: Vec<Vec<u8>> = (0..6).map(|i| vec![(i * 40) as u8; 32 * 32 * 3]).collect();
        write_frames_parallel(&dir, &frames, 32, 32, true, 4).unwrap();
        let paths: Vec<PathBuf> = (0..6).map(|i| dir.join(format!("f_{:05}.jpg", i))).collect();
        let decoded = read_frames_parallel(&paths, 4).unwrap();
        assert_eq!(decoded.len(), 6);
        assert_eq!(decoded[0].1, 32);
        assert_eq!(decoded[0].2, 32);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_output_filename_variants() {
        assert_eq!(
            build_output_filename("clip", TargetResolution::P1440, true, 60.0, "mp4"),
            "clip_upscaled_1440p_60fps.mp4"
        );
        assert_eq!(
            build_output_filename("clip", TargetResolution::Original, true, 60.0, "mp4"),
            "clip_60fps.mp4"
        );
        assert_eq!(
            build_output_filename("clip", TargetResolution::P1080, false, 30.0, "mkv"),
            "clip_upscaled_1080p.mkv"
        );
    }

    #[test]
    fn test_upscale_frame_counts_and_config_snapshot() {
        let mut st = VideoUpscalerState::default();
        st.frame_gen_target = FrameGenTarget::Mult2x;
        let mut item = UpscaleItem {
            path: PathBuf::from("ep.mp4"),
            name: "ep.mp4".to_string(),
            size_bytes: 50_000_000,
            duration_secs: 100.0,
            width: 1280,
            height: 720,
            fps: 24.0,
            nb_frames: Some(2400),
            original_codec: "h264".to_string(),
            audio_codec: Some("aac".to_string()),
            has_audio: true,
            trim_start_secs: 0.0,
            trim_end_secs: 0.0,
            status: UpscaleItemStatus::Pending,
        };

        let (src0, out0) = st.item_target_frame_counts(&item);
        assert_eq!(src0, 2400);
        assert_eq!(out0, 4800);

        item.trim_start_secs = 10.0;
        item.trim_end_secs = 30.0;
        let (src_trim, out_trim) = st.item_target_frame_counts(&item);
        assert_eq!(src_trim, 480);
        assert_eq!(out_trim, 960);

        st.items = vec![
            item.clone(),
            UpscaleItem {
                status: UpscaleItemStatus::Paused {
                    progress: 0.5,
                    done_frames: 480,
                    total_frames: 960,
                    stage: "Pause".to_string(),
                },
                ..item
            },
        ];
        let (rem, tot) = st.queue_frame_totals();
        assert_eq!(tot, 1920);
        assert_eq!(rem, 960 + 480);
        assert!(st.has_resumable_items());
        assert_eq!(st.resumable_count(), 1);

        let snap = st.build_job_snapshot(&st.items[0]);
        let json = serde_json::to_value(&snap).unwrap();
        let restored: UpscaleJobConfigSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(restored.frame_gen_target, FrameGenTarget::Mult2x);
        assert_eq!(restored.trim_start_secs, 10.0);
        assert_eq!(restored.trim_end_secs, 30.0);
    }

    #[test]
    fn test_spawn_segment_encoder_part_mp4_atomic() {
        let settings = crate::settings::AppSettings::load();
        let ffmpeg = settings.resolve_ffmpeg();
        let ffprobe = settings.resolve_ffprobe();

        let dir = std::env::temp_dir().join(format!("forge_seg_enc_part_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cp_dir = checkpoint_dir_for(&dir, "segtest");
        std::fs::create_dir_all(&cp_dir).unwrap();

        let part_path = cp_dir.join("seg_00000.mp4.part");
        let final_path = cp_dir.join("seg_00000.mp4");
        let pids = Arc::new(Mutex::new(Vec::new()));
        let mut cp = RenderCheckpoint {
            version: CHECKPOINT_VERSION,
            module: "upscaler".to_string(),
            job_id: "segtest".to_string(),
            pipeline_signature: "sig".to_string(),
            input_path: dir.join("dummy.mp4"),
            input_name: "dummy.mp4".to_string(),
            input_size_bytes: 100,
            output_path: dir.join("out.mp4"),
            total_src_frames: 12,
            total_out_frames: 12,
            committed_src_frames: 0,
            committed_out_frames: 0,
            elapsed_took_secs: 0.0,
            updated_unix_secs: 0,
            segments: Vec::new(),
            pass1_done: false,
            config_json: serde_json::Value::Null,
        };

        let mut enc = spawn_upscale_segment_encoder(
            &ffmpeg,
            &[],
            None,
            320,
            180,
            24.0,
            &EncoderKind::CpuX264,
            23,
            "fast",
            part_path.clone(),
            final_path.clone(),
            "seg_00000.mp4".to_string(),
            true,
            CpuPriority::Normal,
            &pids,
            None,
        )
        .expect("spawn_upscale_segment_encoder doit démarrer");

        let raw_frame = vec![64u8; 320 * 180 * 3];
        for _ in 0..12 {
            enc.writer.write_all(&raw_frame).expect("write raw RGB24");
        }
        enc.seg_src_frames = 12;
        enc.seg_out_frames = 12;

        finish_upscale_segment_encoder(
            enc,
            false,
            None,
            &pids,
            None,
            Some(&cp_dir),
            Some(&mut cp),
            0.0,
            Instant::now(),
            24.0,
        )
        .expect("encodage segment .mp4.part avec -f mp4 doit réussir");

        assert!(!part_path.exists());
        assert!(final_path.is_file());
        assert_eq!(cp.segments.len(), 1);
        assert_eq!(cp.committed_out_frames, 12);

        let info = probe_video_info(&final_path, &ffprobe);
        assert_eq!(info.nb_frames, Some(12));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
