use crate::settings::CpuPriority;
use crate::video_common::{can_stream_copy_audio, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const CHECKPOINT_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompletedSegment {
    pub filename: String,
    pub src_frames: u64,
    pub out_frames: u64,
    pub seg_duration_secs: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenderCheckpoint {
    pub version: u32,
    pub module: String,
    pub job_id: String,
    pub pipeline_signature: String,
    pub input_path: PathBuf,
    pub input_name: String,
    pub input_size_bytes: u64,
    pub output_path: PathBuf,
    pub total_src_frames: u64,
    pub total_out_frames: u64,
    pub committed_src_frames: u64,
    pub committed_out_frames: u64,
    pub elapsed_took_secs: f32,
    pub updated_unix_secs: u64,
    pub segments: Vec<CompletedSegment>,
    #[serde(default)]
    pub pass1_done: bool,
    #[serde(default)]
    pub config_json: serde_json::Value,
}

impl RenderCheckpoint {
    pub fn progress_ratio(&self) -> f32 {
        if self.total_out_frames == 0 {
            return 0.0;
        }
        (self.committed_out_frames as f32 / self.total_out_frames as f32).clamp(0.0, 0.99)
    }

    pub fn remaining_out_frames(&self) -> u64 {
        self.total_out_frames
            .saturating_sub(self.committed_out_frames)
    }
}

#[derive(Clone, Debug, Default)]
pub struct CacheStats {
    pub temp_bytes: u64,
    pub temp_entries: usize,
    pub resume_bytes: u64,
    pub resume_jobs: usize,
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn resume_root_dir(output_dir: &Path) -> PathBuf {
    output_dir.join(".forge_resume")
}

pub fn checkpoint_dir_for(output_dir: &Path, job_id: &str) -> PathBuf {
    resume_root_dir(output_dir).join(job_id)
}

pub fn checkpoint_file_path(cp_dir: &Path) -> PathBuf {
    cp_dir.join("checkpoint.json")
}

pub fn session_file_path(name: &str) -> PathBuf {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    base.join(name)
}

/// Calcule un identifiant déterministe (FNV-1a 128-bit -> 24 caractères hex) pour un job vidéo.
pub fn compute_job_id(
    module: &str,
    input_path: &Path,
    input_size: u64,
    out_path: &Path,
    signature: &str,
) -> String {
    let norm_in = normalize_path_for_hash(input_path);
    let norm_out = normalize_path_for_hash(out_path);
    let payload = format!(
        "{}|{}|{}|{}|{}",
        module, norm_in, input_size, norm_out, signature
    );

    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for b in payload.as_bytes() {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= (*b as u64).wrapping_add(0x9e);
        h2 = h2.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}{:08x}", h1, (h2 & 0xffff_ffff))
}

fn normalize_path_for_hash(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    #[cfg(windows)]
    {
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

pub fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Création dossier: {}", e))?;
    }
    let tmp = path.with_extension("json.tmp");
    let data =
        serde_json::to_string_pretty(value).map_err(|e| format!("Sérialisation JSON: {}", e))?;
    fs::write(&tmp, data).map_err(|e| format!("Écriture JSON: {}", e))?;
    fs::rename(&tmp, path).map_err(|e| format!("Validation atomique JSON: {}", e))?;
    Ok(())
}

pub fn load_json_opt<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Charge un checkpoint et vérifie l'intégrité contiguë de ses segments sur disque.
pub fn load_and_validate_checkpoint(cp_dir: &Path) -> Option<RenderCheckpoint> {
    let cp_path = checkpoint_file_path(cp_dir);
    let mut cp: RenderCheckpoint = load_json_opt(&cp_path)?;
    if cp.version != CHECKPOINT_VERSION || !cp.input_path.is_file() {
        return None;
    }

    // Vérifier que le fichier source n'a pas changé de taille depuis la sauvegarde
    if cp.input_size_bytes > 0 {
        let actual_size = fs::metadata(&cp.input_path).map(|m| m.len()).unwrap_or(0);
        if actual_size != cp.input_size_bytes {
            return None;
        }
    }

    // Supprimer les éventuels fichiers .part incomplets suite à un crash
    cleanup_part_files(cp_dir);

    let mut valid_count = 0usize;
    let mut valid_src = 0u64;
    let mut valid_out = 0u64;
    for seg in &cp.segments {
        let seg_path = cp_dir.join(&seg.filename);
        let ok = fs::metadata(&seg_path)
            .map(|m| m.is_file() && m.len() > 256)
            .unwrap_or(false);
        if !ok {
            break;
        }
        valid_count += 1;
        valid_src += seg.src_frames;
        valid_out += seg.out_frames;
    }

    if valid_count != cp.segments.len() {
        cp.segments.truncate(valid_count);
    }
    cp.committed_src_frames = valid_src;
    cp.committed_out_frames = valid_out;

    if cp.segments.is_empty() && !cp.pass1_done {
        return None;
    }

    Some(cp)
}

pub fn cleanup_part_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.ends_with(".part")
                || name.contains(".part.")
                || name.starts_with("final_mux.")
            {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

pub fn scan_resumable_checkpoints(output_dir: &Path, module: &str) -> Vec<(PathBuf, RenderCheckpoint)> {
    let root = resume_root_dir(output_dir);
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if let Some(cp) = load_and_validate_checkpoint(&dir) {
            if cp.module == module {
                found.push((dir, cp));
            }
        }
    }
    found.sort_by(|a, b| b.1.updated_unix_secs.cmp(&a.1.updated_unix_secs));
    found
}

pub fn remove_checkpoint_dir(cp_dir: &Path) {
    let _ = fs::remove_dir_all(cp_dir);
    if let Some(parent) = cp_dir.parent() {
        if let Ok(mut rd) = fs::read_dir(parent) {
            if rd.next().is_none() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

/// Retourne les timestamps relatifs (en secondes, triés par ordre d'affichage) de chaque frame vidéo.
pub fn probe_video_frame_pts(path: &Path, ffprobe_bin: &str) -> Vec<f64> {
    let mut cmd = Command::new(ffprobe_bin);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "format=start_time:packet=pts_time,dts_time",
        "-of",
        "csv=p=1",
    ])
    .arg(path)
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut raw_pts = Vec::new();
    let mut start_time = 0.0_f64;

    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("packet,") {
            let mut parts = rest.split(',');
            let pts_s = parts.next().unwrap_or("");
            let dts_s = parts.next().unwrap_or("");
            let val = pts_s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .or_else(|| dts_s.trim().parse::<f64>().ok().filter(|v| v.is_finite()));
            if let Some(v) = val {
                raw_pts.push(v);
            }
        } else if let Some(rest) = t.strip_prefix("format,") {
            if let Ok(st) = rest.trim().parse::<f64>() {
                if st.is_finite() {
                    start_time = st;
                }
            }
        }
    }

    for p in &mut raw_pts {
        *p = (*p - start_time).max(0.0);
    }
    raw_pts.sort_by(f64::total_cmp);
    raw_pts
}

/// Calcule le timestamp `-ss` exact (au milieu entre frame `k-1` et `k`) pour reprendre sans saut ni doublon.
pub fn compute_frame_boundary_seek(
    pts: &[f64],
    frame_idx: usize,
    fallback_fps: f64,
    effective_start: f64,
) -> f64 {
    if frame_idx == 0 {
        return effective_start.max(0.0);
    }
    if !pts.is_empty() && frame_idx < pts.len() {
        let prev = pts[frame_idx - 1];
        let curr = pts[frame_idx];
        if curr > prev {
            return ((prev + curr) * 0.5).max(0.0);
        }
        return (curr - 0.0005).max(0.0);
    }
    (effective_start + (frame_idx as f64) / fallback_fps.max(1.0)).max(0.0)
}

pub struct AudioMuxOptions<'a> {
    pub keep_audio: bool,
    pub has_audio: bool,
    pub audio_codec: Option<&'a str>,
    pub audio_bitrate_kbps: u32,
    pub normalize_audio: bool,
    pub downmix_stereo: bool,
    pub remove_metadata: bool,
    pub effective_start: f64,
    pub effective_duration: f64,
    pub has_trim_end: bool,
}

/// Assemble les segments validés par `concat` sans ré-encodage vidéo + remux audio vers un fichier temporaire,
/// puis valide atomiquement vers `out_path`.
#[allow(clippy::too_many_arguments)]
pub fn concat_segments_and_mux_audio(
    ffmpeg_bin: &str,
    cp_dir: &Path,
    segments: &[CompletedSegment],
    input_path: &Path,
    out_path: &Path,
    container_ext: &str,
    audio: &AudioMuxOptions<'_>,
    cpu_priority: CpuPriority,
) -> Result<(), String> {
    if segments.is_empty() {
        return Err("Aucun segment vidéo validé à assembler".to_string());
    }

    let list_path = cp_dir.join("concat_list.txt");
    let mut list_content = String::new();
    for seg in segments {
        let safe_name = seg.filename.replace('\'', "'\\''");
        list_content.push_str(&format!("file '{}'\n", safe_name));
    }
    fs::write(&list_path, list_content).map_err(|e| format!("Écriture concat_list.txt: {}", e))?;

    let tmp_out = cp_dir.join(format!("final_mux.{}", container_ext));
    let _ = fs::remove_file(&tmp_out);

    let mut args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        list_path.to_string_lossy().to_string(),
    ];

    let include_audio = audio.keep_audio && audio.has_audio;
    if include_audio {
        if audio.effective_start > 0.05 {
            args.extend(["-ss".into(), format!("{:.3}", audio.effective_start)]);
        }
        if audio.has_trim_end {
            args.extend(["-t".into(), format!("{:.3}", audio.effective_duration)]);
        }
        args.extend(["-i".into(), input_path.to_string_lossy().to_string()]);
        args.extend(["-map".into(), "0:v:0".into(), "-map".into(), "1:a:0?".into()]);
        args.extend(["-c:v".into(), "copy".into()]);

        let needs_audio_filter = audio.normalize_audio || audio.downmix_stereo;
        if !needs_audio_filter && can_stream_copy_audio(audio.audio_codec, container_ext) {
            args.extend(["-c:a".into(), "copy".into()]);
        } else if container_ext.eq_ignore_ascii_case("webm") {
            args.extend([
                "-c:a".into(),
                "libopus".into(),
                "-b:a".into(),
                format!("{}k", audio.audio_bitrate_kbps.max(64)),
            ]);
            if audio.downmix_stereo {
                args.extend(["-ac".into(), "2".into()]);
            }
            if audio.normalize_audio {
                args.extend(["-af".into(), "loudnorm=I=-16:TP=-1.5:LRA=11".into()]);
            }
        } else {
            args.extend([
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                format!("{}k", audio.audio_bitrate_kbps.max(64)),
            ]);
            if audio.downmix_stereo {
                args.extend(["-ac".into(), "2".into()]);
            }
            if audio.normalize_audio {
                args.extend(["-af".into(), "loudnorm=I=-16:TP=-1.5:LRA=11".into()]);
            }
        }
        // Ne pas utiliser `-shortest` avec `-c:v copy` sur B-frames :
        // FFmpeg couperait les dernières frames vidéo si l'audio AAC finit quelques ms plus tôt.
    } else {
        args.extend(["-map".into(), "0:v:0".into(), "-c:v".into(), "copy".into(), "-an".into()]);
    }

    if audio.remove_metadata {
        args.extend(["-map_metadata".into(), "-1".into()]);
    }
    if container_ext.eq_ignore_ascii_case("mp4") || container_ext.eq_ignore_ascii_case("mov") {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }

    args.push(tmp_out.to_string_lossy().to_string());

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(&args).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        let mut flags = CREATE_NO_WINDOW;
        if cpu_priority == CpuPriority::BelowNormal {
            flags |= BELOW_NORMAL_PRIORITY_CLASS;
        }
        cmd.creation_flags(flags);
    }

    let output = cmd
        .output()
        .map_err(|e| format!("Assemblage final FFmpeg impossible: {}", e))?;

    if !output.status.success() || !tmp_out.is_file() {
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let _ = fs::remove_file(&tmp_out);
        return Err(if msg.is_empty() {
            "Échec de l'assemblage final des segments".to_string()
        } else {
            msg.lines().last().unwrap_or("Erreur assemblage").to_string()
        });
    }

    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if out_path.exists() {
        let _ = fs::remove_file(out_path);
    }
    fs::rename(&tmp_out, out_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_out);
        format!("Déplacement fichier final: {}", e)
    })?;

    Ok(())
}

/// Calcule la taille totale d'un dossier récursivement.
pub fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size_bytes(&p);
        } else if let Ok(m) = entry.metadata() {
            total += m.len();
        }
    }
    total
}

fn is_forge_temp_name(name: &str, include_active_pipelines: bool) -> bool {
    let is_preview = name.starts_with("forge_rife_prev_")
        || name.starts_with("forge_up_prev_")
        || name.starts_with("forge_esr_prev_");
    if is_preview {
        return true;
    }
    if include_active_pipelines {
        return name.starts_with("forge_rife_") || name.starts_with("forge_esrgan_");
    }
    false
}

/// Nettoie les dossiers/fichiers temporaires orphelins de Forge Hub dans `%TEMP%`.
pub fn cleanup_stale_forge_temp_dirs(
    min_age_secs: u64,
    include_active_pipelines: bool,
) -> (usize, u64) {
    let temp = std::env::temp_dir();
    let Ok(entries) = fs::read_dir(&temp) else {
        return (0, 0);
    };
    let now = SystemTime::now();
    let my_pid_tag = format!("_{}_", std::process::id());
    let mut removed_count = 0usize;
    let mut freed_bytes = 0u64;

    for entry in entries.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_forge_temp_name(name, include_active_pipelines) {
            continue;
        }
        // Ne jamais supprimer un dossier appartenant au processus courant sauf nettoyage explicite âgé
        if name.contains(&my_pid_tag) && min_age_secs == 0 {
            continue;
        }
        let age_ok = if min_age_secs == 0 {
            true
        } else {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mt| now.duration_since(mt).ok())
                .map(|d| d.as_secs() >= min_age_secs)
                .unwrap_or(false)
        };
        if !age_ok {
            continue;
        }

        let sz = if p.is_dir() {
            dir_size_bytes(&p)
        } else {
            entry.metadata().map(|m| m.len()).unwrap_or(0)
        };
        let ok = if p.is_dir() {
            fs::remove_dir_all(&p).is_ok()
        } else {
            fs::remove_file(&p).is_ok()
        };
        if ok {
            removed_count += 1;
            freed_bytes += sz;
        }
    }

    (removed_count, freed_bytes)
}

/// Mesure l'espace disque utilisé par les fichiers temporaires Forge Hub et les checkpoints de reprise.
pub fn measure_forge_cache_usage(output_dir: &Path) -> CacheStats {
    let mut stats = CacheStats::default();
    let temp = std::env::temp_dir();
    if let Ok(entries) = fs::read_dir(&temp) {
        for entry in entries.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_forge_temp_name(name, true) {
                stats.temp_entries += 1;
                stats.temp_bytes += if p.is_dir() {
                    dir_size_bytes(&p)
                } else {
                    entry.metadata().map(|m| m.len()).unwrap_or(0)
                };
            }
        }
    }

    let rroot = resume_root_dir(output_dir);
    if let Ok(entries) = fs::read_dir(&rroot) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && checkpoint_file_path(&p).is_file() {
                stats.resume_jobs += 1;
                stats.resume_bytes += dir_size_bytes(&p);
            }
        }
    }

    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_job_id_deterministic_and_sensitive() {
        let a = compute_job_id(
            "upscaler",
            Path::new(r"C:\Videos\SAO.mp4"),
            1000,
            Path::new(r"C:\Sortie\SAO_1440p.mp4"),
            "sig_1440p_48fps",
        );
        let b = compute_job_id(
            "upscaler",
            Path::new(r"C:\Videos\SAO.mp4"),
            1000,
            Path::new(r"C:\Sortie\SAO_1440p.mp4"),
            "sig_1440p_48fps",
        );
        let c = compute_job_id(
            "upscaler",
            Path::new(r"C:\Videos\SAO.mp4"),
            1000,
            Path::new(r"C:\Sortie\SAO_1440p.mp4"),
            "sig_2160p_60fps",
        );
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 24);
    }

    #[test]
    fn test_compute_frame_boundary_seek_midpoint() {
        let pts = vec![0.0, 0.041708, 0.083417, 0.125125];
        assert!((compute_frame_boundary_seek(&pts, 0, 24.0, 0.0) - 0.0).abs() < 1e-6);
        let mid2 = compute_frame_boundary_seek(&pts, 2, 24.0, 0.0);
        assert!((mid2 - 0.0625625).abs() < 1e-6);
        assert!(mid2 > pts[1] && mid2 < pts[2]);

        // Fallback when pts empty
        let fb = compute_frame_boundary_seek(&[], 48, 24.0, 10.0);
        assert!((fb - 12.0).abs() < 1e-6);
    }

    #[test]
    fn test_checkpoint_validation_truncates_missing_segment() {
        let root = std::env::temp_dir().join(format!("forge_cp_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let dummy_in = root.join("in.mp4");
        fs::write(&dummy_in, vec![1u8; 512]).unwrap();

        let s0 = root.join("seg_00000.mp4");
        let s1 = root.join("seg_00001.mp4");
        let s2_part = root.join("seg_00002.mp4.part");
        fs::write(&s0, vec![2u8; 1024]).unwrap();
        fs::write(&s1, vec![3u8; 1024]).unwrap();
        fs::write(&s2_part, vec![4u8; 128]).unwrap();

        let cp = RenderCheckpoint {
            version: CHECKPOINT_VERSION,
            module: "upscaler".to_string(),
            job_id: "testjob".to_string(),
            pipeline_signature: "sig".to_string(),
            input_path: dummy_in.clone(),
            input_name: "in.mp4".to_string(),
            input_size_bytes: 512,
            output_path: root.join("out.mp4"),
            total_src_frames: 1000,
            total_out_frames: 2000,
            committed_src_frames: 720,
            committed_out_frames: 1440,
            elapsed_took_secs: 15.0,
            updated_unix_secs: 100,
            segments: vec![
                CompletedSegment {
                    filename: "seg_00000.mp4".into(),
                    src_frames: 240,
                    out_frames: 480,
                    seg_duration_secs: 10.0,
                },
                CompletedSegment {
                    filename: "seg_00001.mp4".into(),
                    src_frames: 240,
                    out_frames: 480,
                    seg_duration_secs: 10.0,
                },
                CompletedSegment {
                    filename: "seg_00002.mp4".into(), // manquant !
                    src_frames: 240,
                    out_frames: 480,
                    seg_duration_secs: 10.0,
                },
            ],
            pass1_done: false,
            config_json: serde_json::Value::Null,
        };

        save_json_atomic(&checkpoint_file_path(&root), &cp).unwrap();
        let loaded = load_and_validate_checkpoint(&root).expect("must validate prefix");
        assert_eq!(loaded.segments.len(), 2);
        assert_eq!(loaded.committed_src_frames, 480);
        assert_eq!(loaded.committed_out_frames, 960);
        assert!(!s2_part.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_measure_cache_usage_scan_and_temp_cleanup() {
        let root = std::env::temp_dir().join(format!("forge_cache_unit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let cp_dir = checkpoint_dir_for(&root, "job_unit_01");
        fs::create_dir_all(&cp_dir).unwrap();

        let seg0 = cp_dir.join("seg_00000.mp4");
        fs::write(&seg0, vec![7u8; 2048]).unwrap();
        let dummy_in = root.join("src.mp4");
        fs::write(&dummy_in, vec![1u8; 256]).unwrap();

        let cp = RenderCheckpoint {
            version: CHECKPOINT_VERSION,
            module: "upscaler".to_string(),
            job_id: "job_unit_01".to_string(),
            pipeline_signature: "sig".to_string(),
            input_path: dummy_in,
            input_name: "src.mp4".to_string(),
            input_size_bytes: 256,
            output_path: root.join("src_out.mp4"),
            total_src_frames: 100,
            total_out_frames: 200,
            committed_src_frames: 50,
            committed_out_frames: 100,
            elapsed_took_secs: 4.5,
            updated_unix_secs: now_unix_secs(),
            segments: vec![CompletedSegment {
                filename: "seg_00000.mp4".into(),
                src_frames: 50,
                out_frames: 100,
                seg_duration_secs: 2.0,
            }],
            pass1_done: false,
            config_json: serde_json::Value::Null,
        };
        save_json_atomic(&checkpoint_file_path(&cp_dir), &cp).unwrap();

        let found = scan_resumable_checkpoints(&root, "upscaler");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.committed_out_frames, 100);

        let stats = measure_forge_cache_usage(&root);
        assert_eq!(stats.resume_jobs, 1);
        assert!(stats.resume_bytes >= 2048);

        // Fichier temporaire orphelin dans %TEMP% avec faux PID (donc nettoyable avec min_age = 0)
        let dummy_prev = std::env::temp_dir().join(format!(
            "forge_rife_prev_99999999_{}.png",
            std::process::id()
        ));
        fs::write(&dummy_prev, vec![9u8; 1024]).unwrap();
        assert!(dummy_prev.exists());
        let (removed, freed) = cleanup_stale_forge_temp_dirs(0, false);
        assert!(removed >= 1 && freed >= 1024);
        assert!(!dummy_prev.exists());

        remove_checkpoint_dir(&cp_dir);
        assert!(scan_resumable_checkpoints(&root, "upscaler").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_e2e_ffmpeg_bframe_segmented_crash_resume() {
        let settings = crate::settings::AppSettings::load();
        let ffmpeg = settings.resolve_ffmpeg();
        let ffprobe = settings.resolve_ffprobe();

        let root = std::env::temp_dir().join(format!("forge_e2e_resume_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let input = root.join("bframe_input.mp4");
        let gen_out = Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x180:rate=24000/1001",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=4.5",
                "-frames:v",
                "96",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-bf",
                "3",
                "-g",
                "24",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&input)
            .output()
            .expect("ffmpeg doit être disponible");
        assert!(
            gen_out.status.success(),
            "génération testsrc: {}",
            String::from_utf8_lossy(&gen_out.stderr)
        );

        let info = crate::video_common::probe_video_info(&input, &ffprobe);
        assert_eq!(info.nb_frames, Some(96));
        assert!(info.has_audio);

        let pts = probe_video_frame_pts(&input, &ffprobe);
        assert_eq!(pts.len(), 96, "ffprobe doit lister 96 PTS");

        let out_dir = root.join("sortie");
        fs::create_dir_all(&out_dir).unwrap();
        let out_path = out_dir.join("final_resumed.mp4");
        let job_id = compute_job_id("compressor", &input, 1234, &out_path, "e2e_sig");
        let cp_dir = checkpoint_dir_for(&out_dir, &job_id);
        fs::create_dir_all(&cp_dir).unwrap();

        // Phase 1 : encodage segment 0 (frames 0..48) vers .part puis renommage atomique
        let seg0_name = "seg_00000.mp4";
        let seg0_part = cp_dir.join("seg_00000.mp4.part");
        let seg0_path = cp_dir.join(seg0_name);
        let enc0 = Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-ss",
                "0.000000",
                "-i",
            ])
            .arg(&input)
            .args([
                "-frames:v",
                "48",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-an",
                "-video_track_timescale",
                "90000",
                "-f",
                "mp4",
            ])
            .arg(&seg0_part)
            .output()
            .unwrap();
        assert!(
            enc0.status.success(),
            "seg0: {}",
            String::from_utf8_lossy(&enc0.stderr)
        );
        fs::rename(&seg0_part, &seg0_path).unwrap();

        // Simuler un crash juste au milieu de seg_00001.mp4 : un .part incomplet traîne
        // et checkpoint.json référence à tort seg_00001.mp4 non abouti
        let stale_part = cp_dir.join("seg_00001.mp4.part");
        fs::write(&stale_part, vec![0xFFu8; 512]).unwrap();
        let crashed_cp = RenderCheckpoint {
            version: CHECKPOINT_VERSION,
            module: "compressor".to_string(),
            job_id: job_id.clone(),
            pipeline_signature: "e2e_sig".to_string(),
            input_path: input.clone(),
            input_name: "bframe_input.mp4".to_string(),
            input_size_bytes: fs::metadata(&input).unwrap().len(),
            output_path: out_path.clone(),
            total_src_frames: 96,
            total_out_frames: 96,
            committed_src_frames: 96,
            committed_out_frames: 96,
            elapsed_took_secs: 1.0,
            updated_unix_secs: now_unix_secs(),
            segments: vec![
                CompletedSegment {
                    filename: seg0_name.into(),
                    src_frames: 48,
                    out_frames: 48,
                    seg_duration_secs: 48.0 / info.fps,
                },
                CompletedSegment {
                    filename: "seg_00001.mp4".into(),
                    src_frames: 48,
                    out_frames: 48,
                    seg_duration_secs: 48.0 / info.fps,
                },
            ],
            pass1_done: false,
            config_json: serde_json::Value::Null,
        };
        save_json_atomic(&checkpoint_file_path(&cp_dir), &crashed_cp).unwrap();

        // Phase 2 : Reprise après crash -> troncature propre au préfixe valide + nettoyage .part
        let mut recovered = load_and_validate_checkpoint(&cp_dir).expect("checkpoint récupérable");
        assert!(!stale_part.exists());
        assert_eq!(recovered.segments.len(), 1);
        assert_eq!(recovered.committed_src_frames, 48);

        let seek1 = compute_frame_boundary_seek(
            &pts,
            recovered.committed_src_frames as usize,
            info.fps,
            0.0,
        );
        let seg1_name = "seg_00001.mp4";
        let seg1_part = cp_dir.join("seg_00001.mp4.part");
        let seg1_path = cp_dir.join(seg1_name);
        let enc1 = Command::new(&ffmpeg)
            .args(["-y", "-v", "error", "-ss", &format!("{:.6}", seek1), "-i"])
            .arg(&input)
            .args([
                "-frames:v",
                "48",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-an",
                "-video_track_timescale",
                "90000",
                "-f",
                "mp4",
            ])
            .arg(&seg1_part)
            .output()
            .unwrap();
        assert!(
            enc1.status.success(),
            "seg1: {}",
            String::from_utf8_lossy(&enc1.stderr)
        );
        fs::rename(&seg1_part, &seg1_path).unwrap();

        recovered.segments.push(CompletedSegment {
            filename: seg1_name.into(),
            src_frames: 48,
            out_frames: 48,
            seg_duration_secs: 48.0 / info.fps,
        });

        // Assemblage final + remux audio AAC sans ré-encodage vidéo
        concat_segments_and_mux_audio(
            &ffmpeg,
            &cp_dir,
            &recovered.segments,
            &input,
            &out_path,
            "mp4",
            &AudioMuxOptions {
                keep_audio: true,
                has_audio: true,
                audio_codec: info.audio_codec.as_deref(),
                audio_bitrate_kbps: 128,
                normalize_audio: false,
                downmix_stereo: false,
                remove_metadata: false,
                effective_start: 0.0,
                effective_duration: info.duration_secs,
                has_trim_end: false,
            },
            CpuPriority::Normal,
        )
        .expect("assemblage final sans erreur");

        assert!(out_path.is_file());
        assert!(!cp_dir.join("final_mux.mp4").exists());

        // Vérifier le nombre exact de frames vidéo et la présence de l'audio via ffprobe
        let probe_frames = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-count_frames",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=nb_read_frames",
                "-of",
                "default=nw=1:nk=1",
            ])
            .arg(&out_path)
            .output()
            .unwrap();
        assert!(probe_frames.status.success());
        let nb_read = String::from_utf8_lossy(&probe_frames.stdout)
            .trim()
            .parse::<u64>()
            .unwrap();
        assert_eq!(nb_read, 96, "la reprise doit préserver exactement 96 frames");

        let out_info = crate::video_common::probe_video_info(&out_path, &ffprobe);
        assert!(out_info.has_audio, "l'audio doit être préservé après remux");

        remove_checkpoint_dir(&cp_dir);
        let _ = fs::remove_dir_all(&root);
    }
}
