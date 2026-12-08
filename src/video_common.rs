use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
pub const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderKind {
    AmfH264,
    AmfHevc,
    AmfAv1,
    NvencH264,
    NvencHevc,
    NvencAv1,
    QsvH264,
    QsvHevc,
    CpuX264,
    CpuX265,
    CpuSvtAv1,
}

impl EncoderKind {
    pub fn label(&self) -> &'static str {
        match self {
            EncoderKind::AmfH264 => "GPU AMD (h264_amf • Matériel)",
            EncoderKind::AmfHevc => "GPU AMD HEVC (hevc_amf • Matériel)",
            EncoderKind::AmfAv1 => "GPU AMD AV1 (av1_amf • Matériel)",
            EncoderKind::NvencH264 => "GPU NVIDIA (h264_nvenc • Matériel)",
            EncoderKind::NvencHevc => "GPU NVIDIA HEVC (hevc_nvenc • Matériel)",
            EncoderKind::NvencAv1 => "GPU NVIDIA AV1 (av1_nvenc • Matériel)",
            EncoderKind::QsvH264 => "GPU Intel (h264_qsv • Matériel)",
            EncoderKind::QsvHevc => "GPU Intel HEVC (hevc_qsv • Matériel)",
            EncoderKind::CpuX264 => "CPU x264 (libx264 • Haute compatibilité)",
            EncoderKind::CpuX265 => "CPU x265 (libx265 • Haute compression)",
            EncoderKind::CpuSvtAv1 => "CPU SVT-AV1 (libsvtav1 • Nouveau standard)",
        }
    }

    pub fn is_gpu(&self) -> bool {
        !matches!(
            self,
            EncoderKind::CpuX264 | EncoderKind::CpuX265 | EncoderKind::CpuSvtAv1
        )
    }
}

#[derive(Clone, Debug)]
pub struct VideoProbeInfo {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub nb_frames: Option<u64>,
    pub original_codec: String,
    pub audio_codec: Option<String>,
    pub has_audio: bool,
}

impl Default for VideoProbeInfo {
    fn default() -> Self {
        Self {
            duration_secs: 0.0,
            width: 0,
            height: 0,
            fps: 30.0,
            nb_frames: None,
            original_codec: "inconnu".to_string(),
            audio_codec: None,
            has_audio: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct UpscaleCapabilities {
    pub ffmpeg_ready: bool,
    pub has_sr_amf: bool,
    pub has_libplacebo_vulkan: bool,
    pub has_cas: bool,
    pub has_minterpolate: bool,
    pub realesrgan_path: Option<PathBuf>,
    pub realesrgan_models: Vec<String>,
    pub rife_path: Option<PathBuf>,
    pub rife_models: Vec<String>,
    pub available_encoders: Vec<EncoderKind>,
}

#[derive(Deserialize)]
struct FfprobeOutput {
    format: Option<FfprobeFormat>,
    streams: Option<Vec<FfprobeStream>>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    nb_frames: Option<String>,
}

pub fn detect_encoders(ffmpeg_bin: &str) -> Vec<EncoderKind> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(["-hide_banner", "-encoders"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut encs = Vec::new();

    // Détection GPU AMD
    if text.contains("h264_amf") {
        encs.push(EncoderKind::AmfH264);
    }
    if text.contains("hevc_amf") {
        encs.push(EncoderKind::AmfHevc);
    }
    if text.contains("av1_amf") {
        encs.push(EncoderKind::AmfAv1);
    }

    // Détection GPU NVIDIA
    if text.contains("h264_nvenc") {
        encs.push(EncoderKind::NvencH264);
    }
    if text.contains("hevc_nvenc") {
        encs.push(EncoderKind::NvencHevc);
    }
    if text.contains("av1_nvenc") {
        encs.push(EncoderKind::NvencAv1);
    }

    // Détection GPU INTEL
    if text.contains("h264_qsv") {
        encs.push(EncoderKind::QsvH264);
    }
    if text.contains("hevc_qsv") {
        encs.push(EncoderKind::QsvHevc);
    }

    // Fallbacks CPU
    if text.contains("libx264") {
        encs.push(EncoderKind::CpuX264);
    }
    if text.contains("libx265") {
        encs.push(EncoderKind::CpuX265);
    }
    if text.contains("libsvtav1") {
        encs.push(EncoderKind::CpuSvtAv1);
    }

    if encs.is_empty() && output.status.success() {
        encs.push(EncoderKind::CpuX264);
    }

    encs
}

pub fn detect_upscale_capabilities(
    ffmpeg_bin: &str,
    realesrgan_bin: Option<&Path>,
    rife_bin: Option<&Path>,
) -> UpscaleCapabilities {
    let mut caps = UpscaleCapabilities::default();

    let available_encoders = detect_encoders(ffmpeg_bin);
    if available_encoders.is_empty() {
        return caps;
    }
    caps.ffmpeg_ready = true;
    caps.available_encoders = available_encoders;

    // 1. Inspecter les filtres disponibles dans FFmpeg
    let mut fcmd = Command::new(ffmpeg_bin);
    fcmd.args(["-hide_banner", "-filters"]);
    #[cfg(windows)]
    fcmd.creation_flags(CREATE_NO_WINDOW);

    if let Ok(out) = fcmd.output() {
        let text = String::from_utf8_lossy(&out.stdout);
        caps.has_cas = text.contains(" cas ");
        caps.has_minterpolate = text.contains("minterpolate");

        // Micro-test runtime réel (1 frame) pour sr_amf (AMD Video SR 1.1 requiert BGRA)
        if text.contains("sr_amf") {
            caps.has_sr_amf = test_ffmpeg_null_filter(
                ffmpeg_bin,
                &[
                    "-init_hw_device",
                    "d3d11va=d3d",
                    "-init_hw_device",
                    "amf=amf@d3d",
                    "-filter_hw_device",
                    "amf",
                ],
                "format=bgra,hwupload,sr_amf=w=128:h=128:algorithm=sr1-1:sharpness=0.5,hwdownload,format=bgra,format=yuv420p",
            );
        }

        // Micro-test runtime réel (1 frame) pour libplacebo sur Vulkan
        if text.contains("libplacebo") {
            caps.has_libplacebo_vulkan = test_ffmpeg_null_filter(
                ffmpeg_bin,
                &["-init_hw_device", "vulkan=vk", "-filter_hw_device", "vk"],
                "format=yuv420p,hwupload,libplacebo=w=128:h=128:upscaler=ewa_lanczossharp,hwdownload,format=yuv420p",
            );
        }
    }

    // 2. Détecter Real-ESRGAN Vulkan et ses modèles installés
    if let Some(bin_path) = realesrgan_bin {
        if bin_path.is_file() {
            caps.realesrgan_path = Some(bin_path.to_path_buf());
            caps.realesrgan_models = scan_realesrgan_models(bin_path);
        }
    }

    // 3. Détecter RIFE Vulkan (Frame Generation) et ses modèles installés
    if let Some(bin_path) = rife_bin {
        if bin_path.is_file() {
            caps.rife_path = Some(bin_path.to_path_buf());
            caps.rife_models = scan_rife_models(bin_path);
        }
    }

    caps
}

fn test_ffmpeg_null_filter(ffmpeg_bin: &str, pre_args: &[&str], vf: &str) -> bool {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(["-hide_banner", "-v", "error"]);
    cmd.args(pre_args);
    cmd.args([
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=64x64:d=0.04:r=25",
        "-frames:v",
        "1",
        "-vf",
        vf,
        "-f",
        "null",
    ]);
    #[cfg(windows)]
    cmd.arg("NUL");
    #[cfg(not(windows))]
    cmd.arg("/dev/null");

    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.status().map(|s| s.success()).unwrap_or(false)
}

pub fn scan_realesrgan_models(realesrgan_bin: &Path) -> Vec<String> {
    let mut models = Vec::new();
    let Some(parent) = realesrgan_bin.parent() else {
        return models;
    };
    let models_dir = parent.join("models");
    let Ok(entries) = std::fs::read_dir(&models_dir) else {
        return models;
    };

    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("param") {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                // Regrouper realesr-animevideov3-x2/x3/x4 sous le nom de modèle realesr-animevideov3
                let normalized = if stem.starts_with("realesr-animevideov3") {
                    "realesr-animevideov3".to_string()
                } else {
                    stem.to_string()
                };
                if !models.contains(&normalized) {
                    models.push(normalized);
                }
            }
        }
    }
    models.sort();
    models
}

pub fn scan_rife_models(rife_bin: &Path) -> Vec<String> {
    let mut models = Vec::new();
    let Some(parent) = rife_bin.parent() else {
        return models;
    };

    // Cherche dans <rife_dir>/* et <rife_dir>/models/* les dossiers contenant flownet.param
    let search_roots = [parent.to_path_buf(), parent.join("models")];
    for root in search_roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join("flownet.param").is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let s = name.to_string();
                    if !models.contains(&s) {
                        models.push(s);
                    }
                }
            }
        }
    }
    models.sort();
    models
}

/// Applique les arguments d'encodage qualité constante calibrés sur le matériel
/// (`hw_speed`: `"speed"`, `"balanced"` ou `"quality"`).
pub fn apply_quality_encoder_args_tuned(
    args: &mut Vec<String>,
    encoder: &EncoderKind,
    crf: u32,
    hw_speed: &str,
) {
    let crf_str = crf.to_string();
    let amf_q = match hw_speed {
        "speed" => "speed",
        "quality" => "quality",
        _ => "balanced",
    };
    let nvenc_p = match hw_speed {
        "speed" => "p3",
        "quality" => "p6",
        _ => "p4",
    };
    match encoder {
        EncoderKind::AmfH264 => {
            args.extend([
                "-c:v".into(),
                "h264_amf".into(),
                "-usage".into(),
                "transcoding".into(),
                "-quality".into(),
                amf_q.into(),
                "-rc".into(),
                "cqp".into(),
                "-qp_i".into(),
                crf_str.clone(),
                "-qp_p".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::AmfHevc => {
            args.extend([
                "-c:v".into(),
                "hevc_amf".into(),
                "-usage".into(),
                "transcoding".into(),
                "-quality".into(),
                amf_q.into(),
                "-rc".into(),
                "cqp".into(),
                "-qp_i".into(),
                crf_str.clone(),
                "-qp_p".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::AmfAv1 => {
            args.extend([
                "-c:v".into(),
                "av1_amf".into(),
                "-usage".into(),
                "transcoding".into(),
                "-rc".into(),
                "cqp".into(),
                "-qp_i".into(),
                crf_str.clone(),
                "-qp_p".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::NvencH264 => {
            args.extend([
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                nvenc_p.into(),
                "-rc".into(),
                "vbr".into(),
                "-cq".into(),
                crf_str,
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::NvencHevc => {
            args.extend([
                "-c:v".into(),
                "hevc_nvenc".into(),
                "-preset".into(),
                nvenc_p.into(),
                "-rc".into(),
                "vbr".into(),
                "-cq".into(),
                crf_str,
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::NvencAv1 => {
            args.extend([
                "-c:v".into(),
                "av1_nvenc".into(),
                "-preset".into(),
                nvenc_p.into(),
                "-rc".into(),
                "vbr".into(),
                "-cq".into(),
                crf_str,
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::QsvH264 => {
            args.extend([
                "-c:v".into(),
                "h264_qsv".into(),
                "-global_quality".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::QsvHevc => {
            args.extend([
                "-c:v".into(),
                "hevc_qsv".into(),
                "-global_quality".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::CpuX264 => {
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::CpuX265 => {
            args.extend([
                "-c:v".into(),
                "libx265".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        EncoderKind::CpuSvtAv1 => {
            args.extend([
                "-c:v".into(),
                "libsvtav1".into(),
                "-preset".into(),
                "6".into(),
                "-crf".into(),
                crf_str,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
    }
}

/// Échappe un chemin de fichier pour une option de filtre FFmpeg (ex. `libplacebo=custom_shader_path='...'`).
pub fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let forward = raw.replace('\\', "/");
    let escaped_colon = forward.replace(':', "\\:");
    escaped_colon.replace('\'', "\\'")
}

/// Vérifie si le codec audio source peut être copié sans ré-encodage dans le conteneur cible.
pub fn can_stream_copy_audio(audio_codec: Option<&str>, container_ext: &str) -> bool {
    if container_ext.eq_ignore_ascii_case("mkv") {
        return true;
    }
    let Some(codec) = audio_codec else {
        return false;
    };
    matches!(
        codec.to_lowercase().as_str(),
        "aac" | "mp3" | "ac3" | "eac3" | "alac"
    )
}

fn parse_fps(rate_opt: Option<&str>) -> Option<f64> {
    let rate = rate_opt?;
    if let Some((num, den)) = rate.split_once('/') {
        let n: f64 = num.parse().ok()?;
        let d: f64 = den.parse().ok()?;
        if d > 0.0 && n > 0.0 {
            let val = n / d;
            if val.is_finite() && val > 0.5 && val <= 1000.0 {
                return Some(val);
            }
        }
        None
    } else {
        let val: f64 = rate.parse().ok()?;
        if val.is_finite() && val > 0.5 && val <= 1000.0 {
            Some(val)
        } else {
            None
        }
    }
}

pub fn probe_video_info(path: &Path, ffprobe_bin: &str) -> VideoProbeInfo {
    let mut cmd = Command::new(ffprobe_bin);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration:stream=codec_type,codec_name,width,height,r_frame_rate,avg_frame_rate,nb_frames",
        "-of",
        "json",
    ])
    .arg(path);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return VideoProbeInfo::default();
    };
    let Ok(parsed) = serde_json::from_slice::<FfprobeOutput>(&output.stdout) else {
        return VideoProbeInfo::default();
    };

    let duration_secs = parsed
        .format
        .and_then(|f| f.duration)
        .and_then(|d| d.parse::<f64>().ok())
        .unwrap_or(0.0);

    let streams = parsed.streams.unwrap_or_default();
    let audio = streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("audio"));
    let has_audio = audio.is_some();
    let audio_codec = audio.and_then(|a| a.codec_name.clone());

    let video = streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video"));

    let width = video.and_then(|v| v.width).unwrap_or(0);
    let height = video.and_then(|v| v.height).unwrap_or(0);
    let original_codec = video
        .and_then(|v| v.codec_name.clone())
        .unwrap_or_else(|| "h264".to_string());

    let fps = video
        .and_then(|v| {
            parse_fps(v.avg_frame_rate.as_deref()).or_else(|| parse_fps(v.r_frame_rate.as_deref()))
        })
        .unwrap_or(30.0);

    let nb_frames = video
        .and_then(|v| v.nb_frames.as_deref())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0);

    VideoProbeInfo {
        duration_secs,
        width,
        height,
        fps,
        nb_frames,
        original_codec,
        audio_codec,
        has_audio,
    }
}

#[allow(dead_code)]
pub fn probe_video(path: &Path, ffprobe_bin: &str) -> (f64, u32, u32, f64, String, bool) {
    let info = probe_video_info(path, ffprobe_bin);
    (
        info.duration_secs,
        info.width,
        info.height,
        info.fps,
        info.original_codec,
        info.has_audio,
    )
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{} octets", bytes)
    } else if b < MB {
        format!("{:.1} Ko", b / KB)
    } else if b < GB {
        format!("{:.2} Mo", b / MB)
    } else {
        format!("{:.2} Go", b / GB)
    }
}

/// Formate un compteur de frames avec séparateurs de milliers lisibles (ex. `42 150`).
pub fn format_frame_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx) % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// Formate une durée courte en secondes vers `45s`, `12m 08s` ou `1h 24m`.
pub fn format_duration_short(secs: f32) -> String {
    let s = secs.max(0.0).round() as u64;
    if s < 60 {
        format!("{}s", s)
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// Retourne l'espace disque disponible (en octets) sur le volume contenant `path`.
pub fn get_free_disk_space_bytes(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                lpDirectoryName: *const u16,
                lpFreeBytesAvailableToCaller: *mut u64,
                lpTotalNumberOfBytes: *mut u64,
                lpTotalNumberOfFreeBytes: *mut u64,
            ) -> i32;
        }
        let mut probe = path.to_path_buf();
        while !probe.exists() {
            if !probe.pop() {
                break;
            }
        }
        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut avail: u64 = 0;
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok != 0 {
            Some(avail)
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_ffmpeg_filter_path_windows() {
        let p = Path::new(r"C:\Users\User\App Data\O'Brien\FSR.glsl");
        let escaped = escape_ffmpeg_filter_path(p);
        assert_eq!(escaped, r"C\:/Users/User/App Data/O\'Brien/FSR.glsl");
    }

    #[test]
    fn test_can_stream_copy_audio() {
        assert!(can_stream_copy_audio(Some("aac"), "mp4"));
        assert!(can_stream_copy_audio(Some("mp3"), "mp4"));
        assert!(!can_stream_copy_audio(Some("opus"), "mp4"));
        assert!(!can_stream_copy_audio(Some("vorbis"), "mp4"));
        assert!(can_stream_copy_audio(Some("opus"), "mkv"));
        assert!(!can_stream_copy_audio(None, "mp4"));
    }

    #[test]
    fn test_format_frame_count() {
        assert_eq!(format_frame_count(0), "0");
        assert_eq!(format_frame_count(950), "950");
        assert_eq!(format_frame_count(1000), "1 000");
        assert_eq!(format_frame_count(64800), "64 800");
        assert_eq!(format_frame_count(1234567), "1 234 567");
    }
}
