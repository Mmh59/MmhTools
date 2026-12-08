use serde::{Deserialize, Serialize};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PerformanceMode {
    Eco,
    Auto,
    Turbo,
}

impl Default for PerformanceMode {
    fn default() -> Self {
        PerformanceMode::Auto
    }
}

impl PerformanceMode {
    pub fn label(&self) -> &'static str {
        match self {
            PerformanceMode::Eco => "Éco / Silencieux (charge réduite)",
            PerformanceMode::Auto => "Auto — Calibré sur votre PC (Recommandé)",
            PerformanceMode::Turbo => "Turbo Max (vitesse maximale CPU + GPU)",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            PerformanceMode::Eco => "Éco",
            PerformanceMode::Auto => "Auto",
            PerformanceMode::Turbo => "Turbo",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Unknown,
}

impl GpuVendor {
    pub fn label(&self) -> &'static str {
        match self {
            GpuVendor::Amd => "AMD",
            GpuVendor::Nvidia => "NVIDIA",
            GpuVendor::Intel => "Intel",
            GpuVendor::Unknown => "Générique",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HardwareTier {
    Eco,
    Balanced,
    High,
    Ultra,
}

impl HardwareTier {
    pub fn label(&self) -> &'static str {
        match self {
            HardwareTier::Eco => "Léger",
            HardwareTier::Balanced => "Équilibré",
            HardwareTier::High => "Performant",
            HardwareTier::Ultra => "Ultra (Workstation / Gaming)",
        }
    }

    pub fn short_badge(&self) -> &'static str {
        match self {
            HardwareTier::Eco => "Profil Léger",
            HardwareTier::Balanced => "Profil Équilibré",
            HardwareTier::High => "Profil Performant",
            HardwareTier::Ultra => "Profil Ultra",
        }
    }
}

#[derive(Clone, Debug)]
pub struct HardwareProfile {
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub cpu_threads: usize,
    pub ram_total_gb: f32,
    pub gpu_name: String,
    pub gpu_vendor: GpuVendor,
    pub tier: HardwareTier,
    pub detected: bool,
}

impl Default for HardwareProfile {
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8);
        Self {
            cpu_name: "Détection CPU...".to_string(),
            cpu_cores: (threads / 2).max(1),
            cpu_threads: threads,
            ram_total_gb: 16.0,
            gpu_name: "Détection GPU...".to_string(),
            gpu_vendor: GpuVendor::Unknown,
            tier: HardwareTier::Balanced,
            detected: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AutoTuning {
    /// Nombre de threads CPU utilisés en parallèle pour encoder/décoder les images temporaires
    pub io_threads: usize,
    /// Pas de lot RIFE (nombre de nouvelles frames d'entrée par lot, ex. 240 sur >= 32 Go RAM)
    pub rife_batch_step: usize,
    /// Argument `-j load:proc:save` de rife-ncnn-vulkan
    pub rife_threads_arg: &'static str,
    /// Taille de lot Real-ESRGAN
    pub esrgan_batch_size: usize,
    /// Argument `-j load:proc:save` de realesrgan-ncnn-vulkan
    pub esrgan_threads_arg: &'static str,
    /// Qualité encodeur matériel ("speed", "balanced", "quality")
    pub hw_encoder_speed: &'static str,
    /// Estimation réaliste de débit RIFE 720p (images générées / seconde)
    pub est_rife_720p_fps: f32,
    /// Estimation réaliste de débit Upscaler GPU 720p→1440p (images / seconde)
    pub est_gpu_upscale_1440p_fps: f32,
    /// Estimation réaliste de débit Real-ESRGAN animevideov3 ×2 720p→1440p
    pub est_esrgan_720p_fps: f32,
}

impl HardwareProfile {
    pub fn compact_summary(&self) -> String {
        if !self.detected {
            return format!("Analyse matériel... ({} threads)", self.cpu_threads);
        }
        let short_gpu = shorten_gpu_name(&self.gpu_name);
        format!(
            "{} • {}T • {:.0} Go RAM",
            short_gpu,
            self.cpu_threads,
            self.ram_total_gb.round()
        )
    }

    pub fn compute_tuning(&self, mode: PerformanceMode) -> AutoTuning {
        let threads = self.cpu_threads.max(2);
        let ram = self.ram_total_gb;

        let (base_io, base_rife_step, base_esr_batch, base_rife_j, base_esr_j, base_hw_speed) =
            match self.tier {
                HardwareTier::Ultra => (
                    ((threads * 3) / 4).clamp(6, 12),
                    if ram >= 30.0 { 240 } else { 120 },
                    if ram >= 30.0 { 180 } else { 90 },
                    "4:4:4",
                    "4:4:4",
                    "balanced",
                ),
                HardwareTier::High => (
                    ((threads * 3) / 4).clamp(4, 10),
                    if ram >= 24.0 { 180 } else { 120 },
                    if ram >= 24.0 { 120 } else { 80 },
                    "4:4:4",
                    "2:4:2",
                    "balanced",
                ),
                HardwareTier::Balanced => (
                    (threads / 2).clamp(2, 6),
                    120,
                    60,
                    "2:2:2",
                    "2:2:2",
                    "balanced",
                ),
                HardwareTier::Eco => (2, 60, 40, "1:2:2", "1:2:2", "speed"),
            };

        let (io_threads, rife_batch_step, esrgan_batch_size, rife_threads_arg, esrgan_threads_arg, hw_encoder_speed) =
            match mode {
                PerformanceMode::Auto => (
                    base_io,
                    base_rife_step,
                    base_esr_batch,
                    base_rife_j,
                    base_esr_j,
                    base_hw_speed,
                ),
                PerformanceMode::Eco => (
                    (base_io / 2).clamp(2, 4),
                    base_rife_step.min(120),
                    base_esr_batch.min(60),
                    "2:2:2",
                    "1:2:2",
                    "balanced",
                ),
                PerformanceMode::Turbo => (
                    (threads.saturating_sub(2)).clamp(4, 14),
                    if ram >= 28.0 { 300 } else { 180 },
                    if ram >= 28.0 { 200 } else { 120 },
                    "4:6:4",
                    "4:4:4",
                    "speed",
                ),
            };

        // Débits réalistes calibrés sur mesures matérielles (rife-v4.6 720p, libplacebo 1440p, Real-ESRGAN v3 ×2)
        let (est_rife, est_up, est_esr) = match self.tier {
            HardwareTier::Ultra => (82.0, 70.0, 5.2),
            HardwareTier::High => (52.0, 48.0, 3.6),
            HardwareTier::Balanced => (26.0, 26.0, 2.0),
            HardwareTier::Eco => (11.0, 13.0, 1.0),
        };

        let speed_mult = match mode {
            PerformanceMode::Eco => 0.75,
            PerformanceMode::Auto => 1.0,
            PerformanceMode::Turbo => 1.15,
        };

        AutoTuning {
            io_threads,
            rife_batch_step,
            rife_threads_arg,
            esrgan_batch_size,
            esrgan_threads_arg,
            hw_encoder_speed,
            est_rife_720p_fps: est_rife * speed_mult,
            est_gpu_upscale_1440p_fps: est_up * speed_mult,
            est_esrgan_720p_fps: est_esr * speed_mult,
        }
    }
}

pub fn detect_hardware_profile() -> HardwareProfile {
    let mut profile = HardwareProfile::default();

    #[cfg(windows)]
    {
        let ps_script = r#"
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1;
$os = Get-CimInstance Win32_OperatingSystem | Select-Object -First 1;
$gpus = Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name;
Write-Output ("CPU_NAME=" + $cpu.Name.Trim());
Write-Output ("CPU_CORES=" + $cpu.NumberOfCores);
Write-Output ("CPU_THREADS=" + $cpu.NumberOfLogicalProcessors);
Write-Output ("RAM_KB=" + $os.TotalVisibleMemorySize);
foreach ($g in $gpus) { if ($g) { Write-Output ("GPU=" + $g.Trim()) } }
"#;
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-Command", ps_script])
            .creation_flags(CREATE_NO_WINDOW);

        if let Ok(output) = cmd.output() {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut gpu_candidates: Vec<String> = Vec::new();

            for line in text.lines() {
                let l = line.trim();
                if let Some(v) = l.strip_prefix("CPU_NAME=") {
                    if !v.is_empty() {
                        profile.cpu_name = v.to_string();
                    }
                } else if let Some(v) = l.strip_prefix("CPU_CORES=") {
                    if let Ok(n) = v.parse::<usize>() {
                        if n > 0 {
                            profile.cpu_cores = n;
                        }
                    }
                } else if let Some(v) = l.strip_prefix("CPU_THREADS=") {
                    if let Ok(n) = v.parse::<usize>() {
                        if n > 0 {
                            profile.cpu_threads = n;
                        }
                    }
                } else if let Some(v) = l.strip_prefix("RAM_KB=") {
                    if let Ok(kb) = v.parse::<f64>() {
                        profile.ram_total_gb = (kb / (1024.0 * 1024.0)) as f32;
                    }
                } else if let Some(v) = l.strip_prefix("GPU=") {
                    if !v.is_empty() {
                        gpu_candidates.push(v.to_string());
                    }
                }
            }

            // Filtrer les adaptateurs virtuels (Parsec, Microsoft Basic, Virtual Display...)
            let chosen_gpu = pick_best_gpu(&gpu_candidates);
            if let Some(g) = chosen_gpu {
                profile.gpu_vendor = classify_gpu_vendor(&g);
                profile.gpu_name = g;
            }
        }
    }

    profile.tier = classify_tier(&profile);
    profile.detected = true;
    profile
}

fn is_virtual_gpu(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("virtual")
        || low.contains("parsec")
        || low.contains("microsoft basic")
        || low.contains("remote")
        || low.contains("citrix")
        || low.contains("vmware")
}

pub fn pick_best_gpu(candidates: &[String]) -> Option<String> {
    // 1. Privilégier un GPU discret AMD Radeon RX / NVIDIA RTX / GTX / Intel Arc
    if let Some(g) = candidates.iter().find(|n| {
        !is_virtual_gpu(n) && {
            let l = n.to_lowercase();
            l.contains("rtx")
                || l.contains("gtx")
                || l.contains("radeon rx")
                || l.contains("radeon pro")
                || l.contains("intel(r) arc")
        }
    }) {
        return Some(g.clone());
    }
    // 2. Sinon premier GPU physique non virtuel
    if let Some(g) = candidates.iter().find(|n| !is_virtual_gpu(n)) {
        return Some(g.clone());
    }
    candidates.first().cloned()
}

pub fn classify_gpu_vendor(name: &str) -> GpuVendor {
    let l = name.to_lowercase();
    if l.contains("amd") || l.contains("radeon") {
        GpuVendor::Amd
    } else if l.contains("nvidia") || l.contains("geforce") || l.contains("rtx") || l.contains("gtx")
    {
        GpuVendor::Nvidia
    } else if l.contains("intel") {
        GpuVendor::Intel
    } else {
        GpuVendor::Unknown
    }
}

pub fn classify_tier(p: &HardwareProfile) -> HardwareTier {
    let low_gpu = p.gpu_name.to_lowercase();
    let is_discrete = matches!(p.gpu_vendor, GpuVendor::Amd | GpuVendor::Nvidia)
        && (low_gpu.contains("rx ")
            || low_gpu.contains("rtx")
            || low_gpu.contains("gtx")
            || low_gpu.contains("radeon pro"));

    if is_discrete && p.cpu_cores >= 8 && p.ram_total_gb >= 28.0 {
        HardwareTier::Ultra
    } else if is_discrete && p.cpu_cores >= 6 && p.ram_total_gb >= 14.0 {
        HardwareTier::High
    } else if p.cpu_cores >= 4 && p.ram_total_gb >= 7.0 {
        HardwareTier::Balanced
    } else {
        HardwareTier::Eco
    }
}

pub fn shorten_gpu_name(name: &str) -> String {
    name.replace("AMD Radeon ", "")
        .replace("NVIDIA GeForce ", "")
        .replace(" Graphics", "")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pick_best_gpu_skips_virtual_adapters() {
        let gpus = vec![
            "Parsec Virtual Display Adapter".to_string(),
            "AMD Radeon RX 9060 XT".to_string(),
        ];
        assert_eq!(pick_best_gpu(&gpus).as_deref(), Some("AMD Radeon RX 9060 XT"));
    }

    #[test]
    fn test_auto_tuning_scales_to_workstation_hardware() {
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
        let auto = hw.compute_tuning(PerformanceMode::Auto);
        assert!(auto.io_threads >= 8);
        assert_eq!(auto.rife_batch_step, 240);
        assert_eq!(auto.rife_threads_arg, "4:4:4");

        let eco = hw.compute_tuning(PerformanceMode::Eco);
        assert!(eco.io_threads <= 4);
        assert!(eco.rife_batch_step <= 120);
    }
}
