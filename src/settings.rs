use crate::hardware::{HardwareProfile, PerformanceMode};
use crate::resource_guard::AutoPauseMode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn default_true() -> bool {
    true
}

fn default_cpu_thresh() -> u32 {
    55
}

fn default_ram_thresh() -> u32 {
    85
}

fn default_gpu_thresh() -> u32 {
    55
}

fn default_trigger_secs() -> u32 {
    3
}

fn default_resume_secs() -> u32 {
    6
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    DarkZinc,
    DarkSlate,
    DarkTrueBlack,
}

impl ThemeMode {
    pub fn label(&self) -> &'static str {
        match self {
            ThemeMode::DarkZinc => "Zinc (Gris neutre)",
            ThemeMode::DarkSlate => "Slate (Gris ardoise)",
            ThemeMode::DarkTrueBlack => "OLED Noir profond",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CpuPriority {
    BelowNormal,
    Normal,
}

impl CpuPriority {
    pub fn label(&self) -> &'static str {
        match self {
            CpuPriority::BelowNormal => "Basse / Anti-lag (Recommandé)",
            CpuPriority::Normal => "Normale (Plein régime)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PostAction {
    DoNothing,
    OpenFolder,
    PlaySound,
    SleepPc,
}

impl PostAction {
    pub fn label(&self) -> &'static str {
        match self {
            PostAction::DoNothing => "Ne rien faire",
            PostAction::OpenFolder => "Ouvrir le dossier de sortie",
            PostAction::PlaySound => "Signal sonore système",
            PostAction::SleepPc => "Mettre le PC en veille",
        }
    }
}

pub fn execute_post_action(post_action: PostAction, output_dir: &Path) {
    match post_action {
        PostAction::OpenFolder => {
            let _ = std::fs::create_dir_all(output_dir);
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("explorer").arg(output_dir).spawn();
            }
        }
        PostAction::PlaySound => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("powershell")
                    .args(["-c", "[System.Media.SystemSounds]::Asterisk.Play()"])
                    .creation_flags(0x0800_0000)
                    .spawn();
            }
        }
        PostAction::SleepPc => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("powershell")
                    .args([
                        "-NoProfile",
                        "-c",
                        "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)",
                    ])
                    .creation_flags(0x0800_0000)
                    .spawn();
            }
        }
        PostAction::DoNothing => {}
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AppSettings {
    // Dossiers
    pub output_dir: String,
    pub open_folder_on_finish: bool,
    pub post_action: PostAction,

    // Binaires
    pub custom_ffmpeg_path: String,
    pub custom_ffprobe_path: String,
    pub custom_sevenzip_path: String,
    #[serde(default)]
    pub custom_realesrgan_path: String,
    #[serde(default)]
    pub custom_rife_path: String,

    // Performance & Système
    pub cpu_priority: CpuPriority,
    pub thread_concurrency: usize,
    pub auto_gpu_encoder: bool,
    #[serde(default)]
    pub performance_mode: PerformanceMode,
    #[serde(default = "default_true")]
    pub fast_jpg_temp_frames: bool,

    // Pause automatique sur ressources externes
    #[serde(default = "default_true")]
    pub auto_pause_enabled: bool,
    #[serde(default)]
    pub auto_pause_mode: AutoPauseMode,
    #[serde(default = "default_true")]
    pub auto_pause_cpu_enabled: bool,
    #[serde(default = "default_cpu_thresh")]
    pub auto_pause_cpu_threshold: u32,
    #[serde(default = "default_true")]
    pub auto_pause_ram_enabled: bool,
    #[serde(default = "default_ram_thresh")]
    pub auto_pause_ram_threshold: u32,
    #[serde(default = "default_true")]
    pub auto_pause_gpu_enabled: bool,
    #[serde(default = "default_gpu_thresh")]
    pub auto_pause_gpu_threshold: u32,
    #[serde(default = "default_trigger_secs")]
    pub auto_pause_trigger_secs: u32,
    #[serde(default = "default_resume_secs")]
    pub auto_pause_resume_delay_secs: u32,
    #[serde(default)]
    pub auto_pause_excluded_processes: String,

    // Apparence
    pub theme_mode: ThemeMode,
    pub remember_window_size: bool,
    pub confirm_cancel: bool,

    // Favoris (IDs des modules mis en favoris par l'utilisateur)
    pub favorites: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        let default_output = std::env::current_dir()
            .map(|p| p.join("sortie").to_string_lossy().to_string())
            .unwrap_or_else(|_| "sortie".to_string());

        Self {
            output_dir: default_output,
            open_folder_on_finish: false,
            post_action: PostAction::DoNothing,
            custom_ffmpeg_path: String::new(),
            custom_ffprobe_path: String::new(),
            custom_sevenzip_path: String::new(),
            custom_realesrgan_path: String::new(),
            custom_rife_path: String::new(),
            cpu_priority: CpuPriority::BelowNormal,
            thread_concurrency: 4,
            auto_gpu_encoder: true,
            performance_mode: PerformanceMode::Auto,
            fast_jpg_temp_frames: true,
            auto_pause_enabled: true,
            auto_pause_mode: AutoPauseMode::AutoSmart,
            auto_pause_cpu_enabled: true,
            auto_pause_cpu_threshold: 55,
            auto_pause_ram_enabled: true,
            auto_pause_ram_threshold: 85,
            auto_pause_gpu_enabled: true,
            auto_pause_gpu_threshold: 55,
            auto_pause_trigger_secs: 3,
            auto_pause_resume_delay_secs: 6,
            auto_pause_excluded_processes: String::new(),
            theme_mode: ThemeMode::DarkZinc,
            remember_window_size: true,
            confirm_cancel: false,
            favorites: vec!["video_compressor".to_string()],
        }
    }
}

impl AppSettings {
    pub fn config_path() -> PathBuf {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        base.join("settings.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if path.is_file() {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(settings) = serde_json::from_str::<AppSettings>(&content) {
                    return settings;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Erreur de sérialisation: {}", e))?;
        fs::write(path, json).map_err(|e| format!("Erreur d'écriture: {}", e))?;
        Ok(())
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.favorites.iter().any(|f| f == id)
    }

    pub fn toggle_favorite(&mut self, id: &str) {
        if let Some(pos) = self.favorites.iter().position(|f| f == id) {
            self.favorites.remove(pos);
        } else {
            self.favorites.push(id.to_string());
        }
        let _ = self.save();
    }

    pub fn resolve_ffmpeg(&self) -> String {
        let bin_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        if let Some(p) =
            resolve_tool_binary(&self.custom_ffmpeg_path, &["ffmpeg", "ffmpeg/bin"], bin_name, true)
        {
            return p.to_string_lossy().to_string();
        }
        "ffmpeg".to_string()
    }

    pub fn resolve_ffprobe(&self) -> String {
        let bin_name = if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        };
        if let Some(p) = resolve_tool_binary(
            &self.custom_ffprobe_path,
            &["ffmpeg", "ffmpeg/bin"],
            bin_name,
            true,
        ) {
            return p.to_string_lossy().to_string();
        }
        "ffprobe".to_string()
    }

    pub fn is_ffmpeg_available(&self) -> bool {
        Path::new(&self.resolve_ffmpeg()).is_file()
    }

    pub fn is_ffprobe_available(&self) -> bool {
        Path::new(&self.resolve_ffprobe()).is_file()
    }

    pub fn resolve_realesrgan(&self) -> Option<PathBuf> {
        let bin_name = if cfg!(windows) {
            "realesrgan-ncnn-vulkan.exe"
        } else {
            "realesrgan-ncnn-vulkan"
        };
        resolve_tool_binary(&self.custom_realesrgan_path, &["realesrgan"], bin_name, true)
    }

    pub fn resolve_rife(&self) -> Option<PathBuf> {
        let bin_name = if cfg!(windows) {
            "rife-ncnn-vulkan.exe"
        } else {
            "rife-ncnn-vulkan"
        };
        resolve_tool_binary(&self.custom_rife_path, &["rife"], bin_name, true)
    }

    /// Liste les dépendances externes non encore détectées sur le système ou dans ./tools/
    pub fn missing_tools(&self) -> Vec<ExternalToolKind> {
        let mut missing = Vec::new();
        if !self.is_ffmpeg_available() || !self.is_ffprobe_available() {
            missing.push(ExternalToolKind::FfmpegSuite);
        }
        if self.resolve_realesrgan().is_none() {
            missing.push(ExternalToolKind::RealEsrgan);
        }
        if self.resolve_rife().is_none() {
            missing.push(ExternalToolKind::Rife);
        }
        missing
    }

    /// Détecte le matériel et applique la configuration technique optimale
    pub fn apply_recommended_hardware_profile(&mut self, hw: &HardwareProfile) -> String {
        let tuning = hw.compute_tuning(PerformanceMode::Auto);
        self.performance_mode = PerformanceMode::Auto;
        self.fast_jpg_temp_frames = true;
        self.thread_concurrency = match hw.cpu_threads {
            1..=4 => 2,
            5..=8 => 3,
            9..=16 => 4,
            _ => 6,
        };
        self.cpu_priority = CpuPriority::BelowNormal;
        self.auto_gpu_encoder = true;

        let _ = self.save();

        format!(
            "Calibré ({}) : {} • {} threads I/O, lots {} img, RIFE {}",
            hw.tier.short_badge(),
            hw.compact_summary(),
            tuning.io_threads,
            tuning.rife_batch_step,
            tuning.rife_threads_arg
        )
    }
}

fn resolve_tool_binary(
    custom_path: &str,
    sub_dirs: &[&str],
    bin_name: &str,
    search_path: bool,
) -> Option<PathBuf> {
    if !custom_path.trim().is_empty() {
        let p = PathBuf::from(custom_path.trim());
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for sub in sub_dirs {
            let cand = cwd.join("tools").join(sub).join(bin_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for sub in sub_dirs {
                let cand = dir.join("tools").join(sub).join(bin_name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    if search_path {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(bin_name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    None
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExternalToolKind {
    FfmpegSuite,
    RealEsrgan,
    Rife,
}

impl ExternalToolKind {
    pub fn label(&self) -> &'static str {
        match self {
            ExternalToolKind::FfmpegSuite => "FFmpeg + FFprobe",
            ExternalToolKind::RealEsrgan => "Real-ESRGAN Vulkan",
            ExternalToolKind::Rife => "RIFE Vulkan",
        }
    }

    pub fn folder_name(&self) -> &'static str {
        match self {
            ExternalToolKind::FfmpegSuite => "ffmpeg",
            ExternalToolKind::RealEsrgan => "realesrgan",
            ExternalToolKind::Rife => "rife",
        }
    }

    pub fn size_hint(&self) -> &'static str {
        match self {
            ExternalToolKind::FfmpegSuite => "~90 Mo",
            ExternalToolKind::RealEsrgan => "~35 Mo",
            ExternalToolKind::Rife => "~75 Mo",
        }
    }

    pub fn download_url(&self) -> &'static str {
        match self {
            ExternalToolKind::FfmpegSuite => {
                "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"
            }
            ExternalToolKind::RealEsrgan => {
                "https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesrgan-ncnn-vulkan-20220424-windows.zip"
            }
            ExternalToolKind::Rife => {
                "https://github.com/nihui/rife-ncnn-vulkan/releases/download/20221029/rife-ncnn-vulkan-20221029-windows.zip"
            }
        }
    }

    pub fn primary_binary(&self) -> &'static str {
        match self {
            ExternalToolKind::FfmpegSuite => {
                if cfg!(windows) {
                    "ffmpeg.exe"
                } else {
                    "ffmpeg"
                }
            }
            ExternalToolKind::RealEsrgan => {
                if cfg!(windows) {
                    "realesrgan-ncnn-vulkan.exe"
                } else {
                    "realesrgan-ncnn-vulkan"
                }
            }
            ExternalToolKind::Rife => {
                if cfg!(windows) {
                    "rife-ncnn-vulkan.exe"
                } else {
                    "rife-ncnn-vulkan"
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum ToolDownloadEvent {
    Progress(String),
    Finished {
        tool: ExternalToolKind,
        result: Result<PathBuf, String>,
    },
    BatchDone {
        installed: usize,
        errors: Vec<String>,
    },
}

pub fn tools_root_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("tools")
}

/// Télécharge et installe un outil externe officiel dans `./tools/<outil>/`.
pub fn download_and_install_tool<F>(
    tool: ExternalToolKind,
    mut on_status: F,
) -> Result<PathBuf, String>
where
    F: FnMut(&str),
{
    #[cfg(not(windows))]
    {
        let _ = (&tool, &mut on_status);
        return Err(format!(
            "Installation automatique Windows uniquement. Téléchargez {} depuis {}",
            tool.label(),
            tool.download_url()
        ));
    }

    #[cfg(windows)]
    {
        let tools_dir = tools_root_dir();
        fs::create_dir_all(&tools_dir)
            .map_err(|e| format!("Impossible de créer '{}': {}", tools_dir.display(), e))?;

        let tmp_dir = tools_dir.join(format!("_tmp_{}", tool.folder_name()));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir)
            .map_err(|e| format!("Impossible de créer le dossier temporaire: {}", e))?;

        let res = install_tool_inner(tool, &tools_dir, &tmp_dir, &mut on_status);
        let _ = fs::remove_dir_all(&tmp_dir);
        res
    }
}

#[cfg(windows)]
fn install_tool_inner<F>(
    tool: ExternalToolKind,
    tools_dir: &Path,
    tmp_dir: &Path,
    on_status: &mut F,
) -> Result<PathBuf, String>
where
    F: FnMut(&str),
{
    let zip_path = tmp_dir.join(format!("{}.zip", tool.folder_name()));
    let extract_dir = tmp_dir.join("extracted");
    let staged_dir = tmp_dir.join("staged");
    fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("Erreur création dossier d'extraction: {}", e))?;
    fs::create_dir_all(&staged_dir)
        .map_err(|e| format!("Erreur création dossier temporaire: {}", e))?;

    on_status(&format!(
        "Téléchargement de {} ({})...",
        tool.label(),
        tool.size_hint()
    ));

    let mut curl_cmd = Command::new("curl.exe");
    curl_cmd
        .args(["-L", "--fail", "--silent", "--show-error", "-o"])
        .arg(&zip_path)
        .arg(tool.download_url())
        .creation_flags(CREATE_NO_WINDOW);

    let curl_out = curl_cmd
        .output()
        .map_err(|e| format!("Impossible de lancer curl.exe: {}", e))?;

    if !curl_out.status.success() {
        let stderr = String::from_utf8_lossy(&curl_out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("Échec du téléchargement (code {:?})", curl_out.status.code())
        } else {
            format!("Échec du téléchargement : {}", stderr)
        });
    }

    let zip_size = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
    if zip_size < 100_000 {
        return Err("Archive téléchargée invalide ou vide.".into());
    }

    on_status(&format!("Extraction de {}...", tool.label()));

    // bsdtar (tar.exe natif Windows 10/11) est rapide; repli sur PowerShell Expand-Archive si besoin
    let mut tar_cmd = Command::new("tar.exe");
    tar_cmd
        .arg("-xf")
        .arg(&zip_path)
        .arg("-C")
        .arg(&extract_dir)
        .creation_flags(CREATE_NO_WINDOW);

    let tar_ok = tar_cmd
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !tar_ok {
        let ps_script = format!(
            "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            zip_path.to_string_lossy().replace('\'', "''"),
            extract_dir.to_string_lossy().replace('\'', "''")
        );
        let mut ps_cmd = Command::new("powershell");
        ps_cmd
            .args(["-NoProfile", "-Command", &ps_script])
            .creation_flags(CREATE_NO_WINDOW);
        let ps_out = ps_cmd
            .output()
            .map_err(|e| format!("Impossible d'extraire l'archive ZIP: {}", e))?;
        if !ps_out.status.success() {
            let err = String::from_utf8_lossy(&ps_out.stderr).trim().to_string();
            return Err(format!("Échec extraction ZIP : {}", err));
        }
    }

    on_status(&format!("Installation de {} dans tools/...", tool.label()));

    let primary = tool.primary_binary();
    let src_dir = find_dir_containing_file(&extract_dir, primary, 4).ok_or_else(|| {
        format!(
            "Exécutable '{}' introuvable dans l'archive téléchargée.",
            primary
        )
    })?;

    if tool == ExternalToolKind::FfmpegSuite {
        for name in ["ffmpeg.exe", "ffprobe.exe"] {
            let src = src_dir.join(name);
            if !src.is_file() {
                return Err(format!("{} introuvable dans l'archive FFmpeg.", name));
            }
            fs::copy(&src, staged_dir.join(name))
                .map_err(|e| format!("Erreur copie {}: {}", name, e))?;
        }
        if let Ok(entries) = fs::read_dir(&src_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("dll") {
                    if let Some(fname) = p.file_name() {
                        let _ = fs::copy(&p, staged_dir.join(fname));
                    }
                }
            }
        }
    } else {
        copy_dir_recursive(&src_dir, &staged_dir)?;
    }

    if !staged_dir.join(primary).is_file() {
        return Err(format!("Vérification échouée : {} absent.", primary));
    }

    let final_dir = tools_dir.join(tool.folder_name());
    if final_dir.exists() {
        fs::remove_dir_all(&final_dir).map_err(|e| {
            format!(
                "Impossible de remplacer '{}' (fermez les processus actifs) : {}",
                final_dir.display(),
                e
            )
        })?;
    }

    fs::rename(&staged_dir, &final_dir)
        .map_err(|e| format!("Impossible de finaliser '{}': {}", final_dir.display(), e))?;

    Ok(final_dir.join(primary))
}

/// Lance l'installation en arrière-plan d'une liste d'outils externes.
pub fn spawn_tools_installer(tools: Vec<ExternalToolKind>) -> mpsc::Receiver<ToolDownloadEvent> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut installed = 0usize;
        let mut errors = Vec::new();
        for tool in tools {
            let result = download_and_install_tool(tool, |msg| {
                let _ = tx.send(ToolDownloadEvent::Progress(msg.to_string()));
            });
            match &result {
                Ok(_) => installed += 1,
                Err(err) => errors.push(format!("{} : {}", tool.label(), err)),
            }
            let _ = tx.send(ToolDownloadEvent::Finished { tool, result });
        }
        let _ = tx.send(ToolDownloadEvent::BatchDone { installed, errors });
    });
    rx
}

fn find_dir_containing_file(root: &Path, filename: &str, max_depth: usize) -> Option<PathBuf> {
    if root.join(filename).is_file() {
        return Some(root.to_path_buf());
    }
    if max_depth == 0 {
        return None;
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_dir_containing_file(&p, filename, max_depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("Impossible de créer '{}': {}", dst.display(), e))?;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("Impossible de lire '{}': {}", src.display(), e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if path.is_file() {
            fs::copy(&path, &target).map_err(|e| {
                format!(
                    "Erreur copie '{}' -> '{}': {}",
                    path.display(),
                    target.display(),
                    e
                )
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_backwards_compatible_without_realesrgan_field() {
        let legacy_json = r#"{
            "output_dir": "C:\\sortie",
            "open_folder_on_finish": false,
            "post_action": "DoNothing",
            "custom_ffmpeg_path": "",
            "custom_ffprobe_path": "",
            "custom_sevenzip_path": "",
            "cpu_priority": "BelowNormal",
            "thread_concurrency": 4,
            "auto_gpu_encoder": true,
            "theme_mode": "DarkZinc",
            "remember_window_size": true,
            "confirm_cancel": false,
            "favorites": []
        }"#;
        let parsed: AppSettings =
            serde_json::from_str(legacy_json).expect("legacy settings.json must parse");
        assert_eq!(parsed.custom_realesrgan_path, "");
        assert_eq!(parsed.custom_rife_path, "");
        assert_eq!(parsed.performance_mode, PerformanceMode::Auto);
        assert!(parsed.fast_jpg_temp_frames);
        assert!(parsed.auto_pause_enabled);
        assert_eq!(parsed.auto_pause_cpu_threshold, 55);
        assert_eq!(parsed.auto_pause_ram_threshold, 85);
        assert_eq!(parsed.auto_pause_gpu_threshold, 55);
        assert_eq!(parsed.auto_pause_mode, AutoPauseMode::AutoSmart);
        assert_eq!(parsed.output_dir, "C:\\sortie");
    }

    #[test]
    fn test_external_tool_metadata_and_find_dir() {
        assert_eq!(ExternalToolKind::FfmpegSuite.folder_name(), "ffmpeg");
        assert_eq!(ExternalToolKind::RealEsrgan.folder_name(), "realesrgan");
        assert_eq!(ExternalToolKind::Rife.folder_name(), "rife");
        assert!(ExternalToolKind::FfmpegSuite
            .download_url()
            .starts_with("https://"));
        assert!(ExternalToolKind::RealEsrgan
            .download_url()
            .starts_with("https://github.com/"));
        assert!(ExternalToolKind::Rife
            .download_url()
            .starts_with("https://github.com/"));

        let tmp = std::env::temp_dir().join("forge_test_find_dir_units");
        let _ = fs::remove_dir_all(&tmp);
        let nested = tmp.join("pkg").join("bin");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("dummy.exe"), b"test").unwrap();

        let found = find_dir_containing_file(&tmp, "dummy.exe", 4);
        assert_eq!(found, Some(nested));
        assert_eq!(find_dir_containing_file(&tmp, "missing.exe", 4), None);

        let _ = fs::remove_dir_all(&tmp);
    }
}
