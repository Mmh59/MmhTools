use crate::settings::AppSettings;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AutoPauseMode {
    AutoSmart,
    SuspendImmediate,
    CheckpointReleaseRam,
}

impl Default for AutoPauseMode {
    fn default() -> Self {
        AutoPauseMode::AutoSmart
    }
}

impl AutoPauseMode {
    pub fn label(&self) -> &'static str {
        match self {
            AutoPauseMode::AutoSmart => {
                "Intelligent : Suspendre CPU/GPU, libérer RAM si saturée (Recommandé)"
            }
            AutoPauseMode::SuspendImmediate => {
                "Suspension instantanée (0 perte • CPU & GPU à 0%)"
            }
            AutoPauseMode::CheckpointReleaseRam => {
                "Arrêt sur segment (libère RAM & VRAM + reprise auto)"
            }
        }
    }

    #[allow(dead_code)]
    pub fn short_label(&self) -> &'static str {
        match self {
            AutoPauseMode::AutoSmart => "Intelligent",
            AutoPauseMode::SuspendImmediate => "Suspension 0%",
            AutoPauseMode::CheckpointReleaseRam => "Libération RAM",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExternalProcessInfo {
    pub name: String,
    pub cpu_pct: f32,
    pub ram_mb: u64,
    pub gpu_pct: f32,
    pub instance_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SystemResourceSnapshot {
    pub sampled_once: bool,
    pub total_cpu_pct: f32,
    pub forge_cpu_pct: f32,
    pub external_cpu_pct: f32,

    pub total_ram_pct: f32,
    pub ram_total_gb: f32,
    pub ram_used_gb: f32,
    pub forge_ram_gb: f32,
    pub external_ram_gb: f32,
    pub external_ram_pct: f32,

    pub gpu_supported: bool,
    pub forge_gpu_pct: f32,
    pub external_gpu_pct: f32,

    pub top_cpu_consumers: Vec<ExternalProcessInfo>,
    pub top_ram_consumers: Vec<ExternalProcessInfo>,
    pub top_gpu_consumers: Vec<ExternalProcessInfo>,
    pub forge_descendant_pids: Vec<u32>,
}

/// Barrière partagée entre l'application globale et les workers (vidéo / IA)
/// permettant la mise en pause instantanée sans perte et le suivi des PID enfants.
#[derive(Debug)]
pub struct AutoPauseGate {
    state: Mutex<GateInner>,
    cv: Condvar,
    paused_atomic: AtomicBool,
}

#[derive(Debug, Default)]
struct GateInner {
    is_auto_paused: bool,
    suspended_pids: HashSet<u32>,
    registered_pids: HashSet<u32>,
    pause_started_at: Option<Instant>,
    accumulated_pause: Duration,
}

impl Default for AutoPauseGate {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoPauseGate {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(GateInner::default()),
            cv: Condvar::new(),
            paused_atomic: AtomicBool::new(false),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_atomic.load(Ordering::Acquire)
    }

    pub fn register_child_pid(&self, pid: u32) {
        if pid == 0 || pid == std::process::id() {
            return;
        }
        let Ok(mut inner) = self.state.lock() else {
            return;
        };
        inner.registered_pids.insert(pid);
        if inner.is_auto_paused && !inner.suspended_pids.contains(&pid) {
            if suspend_process_pid(pid) {
                inner.suspended_pids.insert(pid);
            }
        }
    }

    pub fn unregister_child_pid(&self, pid: u32) {
        if let Ok(mut inner) = self.state.lock() {
            inner.registered_pids.remove(&pid);
            inner.suspended_pids.remove(&pid);
        }
    }

    pub fn registered_pids_snapshot(&self) -> Vec<u32> {
        self.state
            .lock()
            .map(|g| g.registered_pids.iter().copied().collect())
            .unwrap_or_default()
    }

    pub fn set_auto_paused(&self, paused: bool, forge_descendants: &[u32]) {
        let Ok(mut inner) = self.state.lock() else {
            return;
        };

        if paused {
            if !inner.is_auto_paused {
                inner.is_auto_paused = true;
                inner.pause_started_at = Some(Instant::now());
                self.paused_atomic.store(true, Ordering::Release);
            }
            let self_pid = std::process::id();
            let all_targets: Vec<u32> = forge_descendants
                .iter()
                .copied()
                .chain(inner.registered_pids.iter().copied())
                .filter(|&p| p != 0 && p != self_pid)
                .collect();
            for pid in all_targets {
                if !inner.suspended_pids.contains(&pid) && suspend_process_pid(pid) {
                    inner.suspended_pids.insert(pid);
                }
            }
        } else if inner.is_auto_paused {
            inner.is_auto_paused = false;
            if let Some(started) = inner.pause_started_at.take() {
                inner.accumulated_pause += started.elapsed();
            }
            self.paused_atomic.store(false, Ordering::Release);
            let mut to_resume: Vec<u32> = inner.suspended_pids.drain().collect();
            for &pid in forge_descendants {
                if pid != 0 && pid != std::process::id() && !to_resume.contains(&pid) {
                    to_resume.push(pid);
                }
            }
            for pid in to_resume {
                resume_process_pid(pid);
            }
            self.cv.notify_all();
        }
    }

    /// Réveille immédiatement les threads bloqués et reprend tout processus suspendu
    /// avant une annulation manuelle, coupure nette ou fermeture de l'app.
    pub fn wake_and_resume_all(&self) {
        let Ok(mut inner) = self.state.lock() else {
            return;
        };
        if let Some(started) = inner.pause_started_at.take() {
            inner.accumulated_pause += started.elapsed();
        }
        inner.is_auto_paused = false;
        self.paused_atomic.store(false, Ordering::Release);
        let pids: Vec<u32> = inner.suspended_pids.drain().collect();
        for pid in pids {
            resume_process_pid(pid);
        }
        let reg: Vec<u32> = inner.registered_pids.iter().copied().collect();
        for pid in reg {
            resume_process_pid(pid);
        }
        self.cv.notify_all();
    }

    pub fn wait_if_paused(&self, cancel_flag: &AtomicBool, force_stop_flag: &AtomicBool) {
        if !self.is_paused() {
            return;
        }
        let Ok(mut inner) = self.state.lock() else {
            return;
        };
        while inner.is_auto_paused
            && !cancel_flag.load(Ordering::SeqCst)
            && !force_stop_flag.load(Ordering::SeqCst)
        {
            let (guard, _) = self
                .cv
                .wait_timeout(inner, Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
        }
    }

    /// Retourne la durée totale cumulée en pause auto (permet de soustraire les temps morts des ETA).
    pub fn total_paused_duration(&self) -> Duration {
        let Ok(inner) = self.state.lock() else {
            return Duration::ZERO;
        };
        let active_extra = inner
            .pause_started_at
            .map(|t| t.elapsed())
            .unwrap_or(Duration::ZERO);
        inner.accumulated_pause + active_extra
    }

    /// Temps actif réel écoulé depuis `start` compte tenu d'une capture initiale `paused_at_start`.
    pub fn active_elapsed(&self, start: Instant, paused_at_start: Duration) -> Duration {
        let wall = start.elapsed();
        let paused_delta = self.total_paused_duration().saturating_sub(paused_at_start);
        wall.saturating_sub(paused_delta)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoPauseStatus {
    Normal,
    OverloadPending {
        reason: String,
        secs_remaining: u32,
    },
    PausedSuspended {
        reason: String,
        resume_countdown_secs: Option<u32>,
    },
    PausedCheckpoint {
        reason: String,
        resume_countdown_secs: Option<u32>,
    },
    Snoozed {
        reason: String,
    },
}

impl Default for AutoPauseStatus {
    fn default() -> Self {
        AutoPauseStatus::Normal
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoPauseDirective {
    None,
    SuspendModules,
    ResumeSuspended,
    StopCheckpointForRam,
    ResumeCheckpoints,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OverloadKind {
    Cpu,
    Gpu,
    Ram,
}

#[derive(Clone, Debug)]
struct TriggerEvaluation {
    triggered: bool,
    below_hysteresis: bool,
    kind: OverloadKind,
    reason: String,
}

#[derive(Clone, Debug)]
struct MonitorControl {
    fast_poll: bool,
    excluded_csv: String,
}

pub struct ResourceGuard {
    pub gate: Arc<AutoPauseGate>,
    pub snapshot: SystemResourceSnapshot,
    pub status: AutoPauseStatus,
    pub auto_paused_upscaler: bool,
    pub auto_paused_compressor: bool,

    latest_rx: Arc<Mutex<SystemResourceSnapshot>>,
    control: Arc<Mutex<MonitorControl>>,
    stop_flag: Arc<AtomicBool>,

    overload_since: Option<Instant>,
    calm_since: Option<Instant>,
    snoozed_until_clear: bool,
    last_reason: String,
}

impl ResourceGuard {
    pub fn new(settings: &AppSettings) -> Self {
        let gate = Arc::new(AutoPauseGate::new());
        let latest_rx = Arc::new(Mutex::new(SystemResourceSnapshot::default()));
        let control = Arc::new(Mutex::new(MonitorControl {
            fast_poll: false,
            excluded_csv: settings.auto_pause_excluded_processes.clone(),
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let bg_gate = Arc::clone(&gate);
        let bg_latest = Arc::clone(&latest_rx);
        let bg_ctrl = Arc::clone(&control);
        let bg_stop = Arc::clone(&stop_flag);

        thread::spawn(move || {
            monitor_loop(bg_gate, bg_latest, bg_ctrl, bg_stop);
        });

        Self {
            gate,
            snapshot: SystemResourceSnapshot::default(),
            status: AutoPauseStatus::Normal,
            auto_paused_upscaler: false,
            auto_paused_compressor: false,
            latest_rx,
            control,
            stop_flag,
            overload_since: None,
            calm_since: None,
            snoozed_until_clear: false,
            last_reason: String::new(),
        }
    }

    pub fn is_auto_paused(&self) -> bool {
        matches!(
            self.status,
            AutoPauseStatus::PausedSuspended { .. } | AutoPauseStatus::PausedCheckpoint { .. }
        )
    }

    #[allow(dead_code)]
    pub fn update_excluded_processes(&self, excluded_csv: &str) {
        if let Ok(mut ctrl) = self.control.lock() {
            if ctrl.excluded_csv != excluded_csv {
                ctrl.excluded_csv = excluded_csv.to_string();
            }
        }
    }

    /// Force la reprise manuelle et ignore l'épisode de surcharge courant jusqu'à ce que les ressources redescendent.
    pub fn manual_resume_override(&mut self) -> AutoPauseDirective {
        self.overload_since = None;
        self.calm_since = None;
        self.snoozed_until_clear = true;
        match &self.status {
            AutoPauseStatus::PausedSuspended { reason, .. } => {
                self.status = AutoPauseStatus::Snoozed {
                    reason: reason.clone(),
                };
                self.gate
                    .set_auto_paused(false, &self.snapshot.forge_descendant_pids);
                AutoPauseDirective::ResumeSuspended
            }
            AutoPauseStatus::PausedCheckpoint { reason, .. } => {
                self.status = AutoPauseStatus::Snoozed {
                    reason: reason.clone(),
                };
                self.gate
                    .set_auto_paused(false, &self.snapshot.forge_descendant_pids);
                AutoPauseDirective::ResumeCheckpoints
            }
            AutoPauseStatus::OverloadPending { reason, .. } => {
                self.status = AutoPauseStatus::Snoozed {
                    reason: reason.clone(),
                };
                AutoPauseDirective::None
            }
            _ => AutoPauseDirective::None,
        }
    }

    pub fn clear_checkpoint_resume_flags(&mut self) {
        self.auto_paused_upscaler = false;
        self.auto_paused_compressor = false;
        if matches!(self.status, AutoPauseStatus::PausedCheckpoint { .. }) {
            self.status = AutoPauseStatus::Normal;
        }
    }

    pub fn tick(
        &mut self,
        settings: &AppSettings,
        any_module_running: bool,
        on_settings_page: bool,
    ) -> AutoPauseDirective {
        if let Ok(mut ctrl) = self.control.lock() {
            ctrl.fast_poll = any_module_running || on_settings_page || self.is_auto_paused();
            if ctrl.excluded_csv != settings.auto_pause_excluded_processes {
                ctrl.excluded_csv = settings.auto_pause_excluded_processes.clone();
            }
        }

        if let Ok(snap) = self.latest_rx.lock() {
            self.snapshot = snap.clone();
        }

        // Maintenir la suspension sur d'éventuels nouveaux descendants si déjà en pause suspendue
        if matches!(self.status, AutoPauseStatus::PausedSuspended { .. }) {
            self.gate
                .set_auto_paused(true, &self.snapshot.forge_descendant_pids);
        }

        let has_paused_jobs = self.auto_paused_upscaler || self.auto_paused_compressor;
        if !settings.auto_pause_enabled {
            self.overload_since = None;
            self.calm_since = None;
            self.snoozed_until_clear = false;
            return match self.status {
                AutoPauseStatus::PausedSuspended { .. } => {
                    self.status = AutoPauseStatus::Normal;
                    self.gate
                        .set_auto_paused(false, &self.snapshot.forge_descendant_pids);
                    AutoPauseDirective::ResumeSuspended
                }
                AutoPauseStatus::PausedCheckpoint { .. } => {
                    self.status = AutoPauseStatus::Normal;
                    AutoPauseDirective::ResumeCheckpoints
                }
                _ => {
                    self.status = AutoPauseStatus::Normal;
                    AutoPauseDirective::None
                }
            };
        }

        if !any_module_running && !has_paused_jobs {
            self.overload_since = None;
            self.calm_since = None;
            self.snoozed_until_clear = false;
            if self.gate.is_paused() {
                self.gate
                    .set_auto_paused(false, &self.snapshot.forge_descendant_pids);
            }
            self.status = AutoPauseStatus::Normal;
            return AutoPauseDirective::None;
        }

        if !self.snapshot.sampled_once {
            return AutoPauseDirective::None;
        }

        let eval = evaluate_thresholds(&self.snapshot, settings);

        if self.snoozed_until_clear {
            if eval.below_hysteresis {
                self.snoozed_until_clear = false;
                self.status = AutoPauseStatus::Normal;
            } else {
                self.status = AutoPauseStatus::Snoozed {
                    reason: if eval.reason.is_empty() {
                        self.last_reason.clone()
                    } else {
                        eval.reason
                    },
                };
            }
            return AutoPauseDirective::None;
        }

        let trigger_dur = Duration::from_secs(settings.auto_pause_trigger_secs.clamp(1, 30) as u64);
        let resume_dur =
            Duration::from_secs(settings.auto_pause_resume_delay_secs.clamp(2, 60) as u64);

        match self.status.clone() {
            AutoPauseStatus::Normal | AutoPauseStatus::OverloadPending { .. } => {
                if eval.triggered {
                    self.calm_since = None;
                    self.last_reason = eval.reason.clone();
                    let since = *self.overload_since.get_or_insert_with(Instant::now);
                    let elapsed = since.elapsed();
                    if elapsed >= trigger_dur {
                        self.overload_since = None;
                        let use_checkpoint = match settings.auto_pause_mode {
                            AutoPauseMode::SuspendImmediate => false,
                            AutoPauseMode::CheckpointReleaseRam => true,
                            AutoPauseMode::AutoSmart => eval.kind == OverloadKind::Ram,
                        };
                        if use_checkpoint {
                            self.status = AutoPauseStatus::PausedCheckpoint {
                                reason: eval.reason,
                                resume_countdown_secs: None,
                            };
                            return AutoPauseDirective::StopCheckpointForRam;
                        } else {
                            self.status = AutoPauseStatus::PausedSuspended {
                                reason: eval.reason,
                                resume_countdown_secs: None,
                            };
                            self.gate
                                .set_auto_paused(true, &self.snapshot.forge_descendant_pids);
                            return AutoPauseDirective::SuspendModules;
                        }
                    } else {
                        let rem = trigger_dur.saturating_sub(elapsed).as_secs().max(1) as u32;
                        self.status = AutoPauseStatus::OverloadPending {
                            reason: eval.reason,
                            secs_remaining: rem,
                        };
                    }
                } else {
                    self.overload_since = None;
                    self.status = AutoPauseStatus::Normal;
                }
            }
            AutoPauseStatus::PausedSuspended { reason, .. } => {
                if eval.below_hysteresis {
                    let calm = *self.calm_since.get_or_insert_with(Instant::now);
                    let elapsed = calm.elapsed();
                    if elapsed >= resume_dur {
                        self.calm_since = None;
                        self.status = AutoPauseStatus::Normal;
                        self.gate
                            .set_auto_paused(false, &self.snapshot.forge_descendant_pids);
                        return AutoPauseDirective::ResumeSuspended;
                    } else {
                        let rem = resume_dur.saturating_sub(elapsed).as_secs().max(1) as u32;
                        self.status = AutoPauseStatus::PausedSuspended {
                            reason,
                            resume_countdown_secs: Some(rem),
                        };
                    }
                } else {
                    self.calm_since = None;
                    let active_reason = if eval.reason.is_empty() {
                        reason
                    } else {
                        eval.reason
                    };
                    self.status = AutoPauseStatus::PausedSuspended {
                        reason: active_reason,
                        resume_countdown_secs: None,
                    };
                }
            }
            AutoPauseStatus::PausedCheckpoint { reason, .. } => {
                if eval.below_hysteresis {
                    let calm = *self.calm_since.get_or_insert_with(Instant::now);
                    let elapsed = calm.elapsed();
                    if elapsed >= resume_dur {
                        self.calm_since = None;
                        self.status = AutoPauseStatus::Normal;
                        self.gate
                            .set_auto_paused(false, &self.snapshot.forge_descendant_pids);
                        return AutoPauseDirective::ResumeCheckpoints;
                    } else {
                        let rem = resume_dur.saturating_sub(elapsed).as_secs().max(1) as u32;
                        self.status = AutoPauseStatus::PausedCheckpoint {
                            reason,
                            resume_countdown_secs: Some(rem),
                        };
                    }
                } else {
                    self.calm_since = None;
                    let active_reason = if eval.reason.is_empty() {
                        reason
                    } else {
                        eval.reason
                    };
                    self.status = AutoPauseStatus::PausedCheckpoint {
                        reason: active_reason,
                        resume_countdown_secs: None,
                    };
                }
            }
            AutoPauseStatus::Snoozed { .. } => {}
        }

        AutoPauseDirective::None
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.gate.wake_and_resume_all();
    }
}

impl Drop for ResourceGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn evaluate_current_load_summary(
    snap: &SystemResourceSnapshot,
    settings: &AppSettings,
) -> Option<String> {
    let eval = evaluate_thresholds(snap, settings);
    if eval.triggered {
        Some(eval.reason)
    } else {
        None
    }
}

fn evaluate_thresholds(snap: &SystemResourceSnapshot, settings: &AppSettings) -> TriggerEvaluation {
    let cpu_th = settings.auto_pause_cpu_threshold.clamp(10, 99) as f32;
    let ram_th = settings.auto_pause_ram_threshold.clamp(40, 99) as f32;
    let gpu_th = settings.auto_pause_gpu_threshold.clamp(10, 99) as f32;

    let hyst = 10.0_f32;
    let cpu_release = (cpu_th - hyst).max(5.0);
    let ram_release = (ram_th - 6.0).max(30.0);
    let gpu_release = (gpu_th - hyst).max(5.0);

    // Exiger qu'au moins un autre processus utilise >= 5% de RAM pour déclencher la condition RAM
    // afin d'éviter qu'un gros job Forge ne se mette en pause seul quand le reste du PC est vide.
    let ram_triggered =
        settings.auto_pause_ram_enabled && snap.total_ram_pct >= ram_th && snap.external_ram_pct >= 5.0;
    let gpu_triggered =
        settings.auto_pause_gpu_enabled && snap.gpu_supported && snap.external_gpu_pct >= gpu_th;
    let cpu_triggered = settings.auto_pause_cpu_enabled && snap.external_cpu_pct >= cpu_th;

    let cpu_calm = !settings.auto_pause_cpu_enabled || snap.external_cpu_pct <= cpu_release;
    let gpu_calm = !settings.auto_pause_gpu_enabled
        || !snap.gpu_supported
        || snap.external_gpu_pct <= gpu_release;
    let ram_calm = !settings.auto_pause_ram_enabled
        || snap.total_ram_pct <= ram_release
        || snap.external_ram_pct < 4.0;
    let below_hysteresis = cpu_calm && gpu_calm && ram_calm;

    let (triggered, kind, reason) = if ram_triggered {
        let top = format_top_ram(&snap.top_ram_consumers);
        (
            true,
            OverloadKind::Ram,
            format!(
                "RAM système {:.0}% (autres processus : {:.1} Go{})",
                snap.total_ram_pct, snap.external_ram_gb, top
            ),
        )
    } else if gpu_triggered {
        let top = format_top_gpu(&snap.top_gpu_consumers);
        (
            true,
            OverloadKind::Gpu,
            format!("GPU externe {:.0}%{}", snap.external_gpu_pct, top),
        )
    } else if cpu_triggered {
        let top = format_top_cpu(&snap.top_cpu_consumers);
        (
            true,
            OverloadKind::Cpu,
            format!("CPU externe {:.0}%{}", snap.external_cpu_pct, top),
        )
    } else {
        (false, OverloadKind::Cpu, String::new())
    };

    TriggerEvaluation {
        triggered,
        below_hysteresis,
        kind,
        reason,
    }
}

fn format_top_cpu(list: &[ExternalProcessInfo]) -> String {
    let items: Vec<String> = list
        .iter()
        .filter(|p| p.cpu_pct >= 1.5)
        .take(2)
        .map(|p| format!("{} {:.0}%", p.name, p.cpu_pct))
        .collect();
    if items.is_empty() {
        String::new()
    } else {
        format!(" ({})", items.join(", "))
    }
}

fn format_top_gpu(list: &[ExternalProcessInfo]) -> String {
    let items: Vec<String> = list
        .iter()
        .filter(|p| p.gpu_pct >= 1.5)
        .take(2)
        .map(|p| format!("{} {:.0}%", p.name, p.gpu_pct))
        .collect();
    if items.is_empty() {
        String::new()
    } else {
        format!(" ({})", items.join(", "))
    }
}

fn format_top_ram(list: &[ExternalProcessInfo]) -> String {
    let items: Vec<String> = list
        .iter()
        .filter(|p| p.ram_mb >= 128)
        .take(2)
        .map(|p| format!("{} {:.1} Go", p.name, p.ram_mb as f32 / 1024.0))
        .collect();
    if items.is_empty() {
        String::new()
    } else {
        format!(" — {}", items.join(", "))
    }
}

pub fn parse_excluded_process_set(csv: &str) -> HashSet<String> {
    csv.split([',', ';', '\n'])
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_process_excluded(exe_name: &str, excluded: &HashSet<String>) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let low = exe_name.to_lowercase();
    if excluded.contains(&low) {
        return true;
    }
    if let Some(stem) = low.strip_suffix(".exe") {
        if excluded.contains(stem) {
            return true;
        }
    }
    false
}

pub fn parse_pdh_gpu_instance_name(name: &str) -> Option<(u32, String, bool)> {
    let rest = name.strip_prefix("pid_")?;
    let (pid_str, after_pid) = rest.split_once('_')?;
    let pid = pid_str.parse::<u32>().ok()?;

    // Format typique : luid_0x00000000_0x0000F955_phys_0_eng_0_engtype_3D
    let (luid_eng_key, engtype) = if let Some((prefix, et)) = after_pid.split_once("_engtype_") {
        (prefix.to_string(), et.to_lowercase())
    } else {
        (after_pid.to_string(), String::new())
    };
    let is_timer = engtype.contains("timer");
    Some((pid, luid_eng_key, is_timer))
}

#[cfg(windows)]
fn monitor_loop(
    gate: Arc<AutoPauseGate>,
    latest_rx: Arc<Mutex<SystemResourceSnapshot>>,
    control: Arc<Mutex<MonitorControl>>,
    stop_flag: Arc<AtomicBool>,
) {
    let mut prev_sys: Option<(u64, u64, u64)> = None;
    let mut prev_procs: HashMap<(u32, u64), u64> = HashMap::new();
    let mut pdh = PdhGpuSampler::init();

    while !stop_flag.load(Ordering::SeqCst) {
        let (fast_poll, excluded_csv) = control
            .lock()
            .map(|c| (c.fast_poll, c.excluded_csv.clone()))
            .unwrap_or((false, String::new()));

        let excluded = parse_excluded_process_set(&excluded_csv);
        let snap = collect_windows_snapshot(
            &gate,
            &excluded,
            &mut prev_sys,
            &mut prev_procs,
            pdh.as_mut(),
        );
        if let Ok(mut slot) = latest_rx.lock() {
            *slot = snap;
        }

        let sleep_ms = if fast_poll { 1000 } else { 2200 };
        let mut waited = 0u64;
        while waited < sleep_ms && !stop_flag.load(Ordering::SeqCst) {
            let chunk = 200.min(sleep_ms - waited);
            thread::sleep(Duration::from_millis(chunk));
            waited += chunk;
            let now_fast = control.lock().map(|c| c.fast_poll).unwrap_or(false);
            if !fast_poll && now_fast {
                break;
            }
        }
    }
}

#[cfg(not(windows))]
fn monitor_loop(
    _gate: Arc<AutoPauseGate>,
    _latest_rx: Arc<Mutex<SystemResourceSnapshot>>,
    _control: Arc<Mutex<MonitorControl>>,
    _stop_flag: Arc<AtomicBool>,
) {
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    pub const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    pub const INVALID_HANDLE_VALUE: isize = -1;
    pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    pub const PROCESS_SUSPEND_RESUME: u32 = 0x0800;
    pub const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    pub const PDH_MORE_DATA: u32 = 0x8000_07D2;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct FileTime {
        pub dw_low_date_time: u32,
        pub dw_high_date_time: u32,
    }

    impl FileTime {
        pub fn to_u64(self) -> u64 {
            ((self.dw_high_date_time as u64) << 32) | (self.dw_low_date_time as u64)
        }
    }

    #[repr(C)]
    pub struct ProcessEntry32W {
        pub dw_size: u32,
        pub cnt_usage: u32,
        pub th32_process_id: u32,
        pub th32_default_heap_id: usize,
        pub th32_module_id: u32,
        pub cnt_threads: u32,
        pub th32_parent_process_id: u32,
        pub pc_pri_class_base: i32,
        pub dw_flags: u32,
        pub sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct MemoryStatusEx {
        pub dw_length: u32,
        pub dw_memory_load: u32,
        pub ull_total_phys: u64,
        pub ull_avail_phys: u64,
        pub ull_total_page_file: u64,
        pub ull_avail_page_file: u64,
        pub ull_total_virtual: u64,
        pub ull_avail_virtual: u64,
        pub ull_avail_extended_virtual: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct ProcessMemoryCounters {
        pub cb: u32,
        pub page_fault_count: u32,
        pub peak_working_set_size: usize,
        pub working_set_size: usize,
        pub quota_peak_paged_pool_usage: usize,
        pub quota_paged_pool_usage: usize,
        pub quota_peak_non_paged_pool_usage: usize,
        pub quota_non_paged_pool_usage: usize,
        pub pagefile_usage: usize,
        pub peak_pagefile_usage: usize,
    }

    #[repr(C)]
    pub struct PdhFmtCounterValueItemW {
        pub sz_name: *const u16,
        pub c_status: u32,
        pub double_value: f64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        pub fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        pub fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        pub fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32)
            -> isize;
        pub fn CloseHandle(h_object: isize) -> i32;
        pub fn GetSystemTimes(
            lp_idle_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        pub fn GetProcessTimes(
            h_process: isize,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        pub fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        pub fn K32GetProcessMemoryInfo(
            process: isize,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
        pub fn LoadLibraryA(lp_lib_file_name: *const u8) -> isize;
        pub fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *const c_void;
    }

    type NtProcessFn = unsafe extern "system" fn(isize) -> i32;
    struct NtProcessOps {
        suspend: Option<NtProcessFn>,
        resume: Option<NtProcessFn>,
    }

    fn nt_ops() -> &'static NtProcessOps {
        static OPS: OnceLock<NtProcessOps> = OnceLock::new();
        OPS.get_or_init(|| unsafe {
            let h = LoadLibraryA(b"ntdll.dll\0".as_ptr());
            if h == 0 {
                return NtProcessOps {
                    suspend: None,
                    resume: None,
                };
            }
            let sp = GetProcAddress(h, b"NtSuspendProcess\0".as_ptr());
            let rp = GetProcAddress(h, b"NtResumeProcess\0".as_ptr());
            NtProcessOps {
                suspend: if sp.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*const c_void, NtProcessFn>(sp))
                },
                resume: if rp.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*const c_void, NtProcessFn>(rp))
                },
            }
        })
    }

    pub fn suspend_pid_impl(pid: u32) -> bool {
        let Some(f) = nt_ops().suspend else {
            return false;
        };
        unsafe {
            let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
            if h == 0 {
                return false;
            }
            let st = f(h);
            CloseHandle(h);
            st >= 0
        }
    }

    pub fn resume_pid_impl(pid: u32) -> bool {
        let Some(f) = nt_ops().resume else {
            return false;
        };
        unsafe {
            let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
            if h == 0 {
                return false;
            }
            let st = f(h);
            CloseHandle(h);
            st >= 0
        }
    }
}

#[cfg(windows)]
fn suspend_process_pid(pid: u32) -> bool {
    win32::suspend_pid_impl(pid)
}

#[cfg(not(windows))]
fn suspend_process_pid(_pid: u32) -> bool {
    false
}

#[cfg(windows)]
fn resume_process_pid(pid: u32) -> bool {
    win32::resume_pid_impl(pid)
}

#[cfg(not(windows))]
fn resume_process_pid(_pid: u32) -> bool {
    false
}

#[cfg(windows)]
struct PdhGpuSampler {
    query: isize,
    counter: isize,
    buf: Vec<u8>,
    collect_fn: unsafe extern "system" fn(isize) -> u32,
    get_array_fn: unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32,
    close_fn: unsafe extern "system" fn(isize) -> u32,
}

#[cfg(windows)]
impl PdhGpuSampler {
    fn init() -> Option<Self> {
        use std::ffi::c_void;
        use win32::{GetProcAddress, LoadLibraryA};

        type OpenQueryWFn = unsafe extern "system" fn(*const u16, usize, *mut isize) -> u32;
        type AddEnglishCounterWFn =
            unsafe extern "system" fn(isize, *const u16, usize, *mut isize) -> u32;
        type CollectFn = unsafe extern "system" fn(isize) -> u32;
        type GetArrayWFn =
            unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut u8) -> u32;
        type CloseFn = unsafe extern "system" fn(isize) -> u32;

        unsafe {
            let h = LoadLibraryA(b"pdh.dll\0".as_ptr());
            if h == 0 {
                return None;
            }
            let p_open = GetProcAddress(h, b"PdhOpenQueryW\0".as_ptr());
            let p_add = GetProcAddress(h, b"PdhAddEnglishCounterW\0".as_ptr());
            let p_collect = GetProcAddress(h, b"PdhCollectQueryData\0".as_ptr());
            let p_arr = GetProcAddress(h, b"PdhGetFormattedCounterArrayW\0".as_ptr());
            let p_close = GetProcAddress(h, b"PdhCloseQuery\0".as_ptr());
            if p_open.is_null()
                || p_add.is_null()
                || p_collect.is_null()
                || p_arr.is_null()
                || p_close.is_null()
            {
                return None;
            }

            let open_fn = std::mem::transmute::<*const c_void, OpenQueryWFn>(p_open);
            let add_fn = std::mem::transmute::<*const c_void, AddEnglishCounterWFn>(p_add);
            let collect_fn = std::mem::transmute::<*const c_void, CollectFn>(p_collect);
            let get_array_fn = std::mem::transmute::<*const c_void, GetArrayWFn>(p_arr);
            let close_fn = std::mem::transmute::<*const c_void, CloseFn>(p_close);

            let mut query: isize = 0;
            if open_fn(std::ptr::null(), 0, &mut query) != 0 || query == 0 {
                return None;
            }

            let path_w: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage\0"
                .encode_utf16()
                .collect();
            let mut counter: isize = 0;
            if add_fn(query, path_w.as_ptr(), 0, &mut counter) != 0 || counter == 0 {
                close_fn(query);
                return None;
            }

            // Collecte initiale pour amorcer les deltas PDH
            let _ = collect_fn(query);

            Some(Self {
                query,
                counter,
                buf: Vec::with_capacity(64 * 1024),
                collect_fn,
                get_array_fn,
                close_fn,
            })
        }
    }

    /// Retourne `(pid -> gpu_pct, engine_key -> external_sum, engine_key -> forge_sum)`.
    fn sample(
        &mut self,
        forge_pids: &HashSet<u32>,
        proc_names: &HashMap<u32, String>,
        excluded: &HashSet<String>,
    ) -> Option<(f32, f32, HashMap<u32, f32>)> {
        unsafe {
            if (self.collect_fn)(self.query) != 0 {
                return None;
            }
            let mut buf_size: u32 = 0;
            let mut item_count: u32 = 0;
            let st1 = (self.get_array_fn)(
                self.counter,
                win32::PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                std::ptr::null_mut(),
            );
            if st1 != win32::PDH_MORE_DATA && st1 != 0 {
                return None;
            }
            if buf_size == 0 || item_count == 0 {
                return Some((0.0, 0.0, HashMap::new()));
            }
            if self.buf.len() < buf_size as usize {
                self.buf.resize(buf_size as usize, 0);
            }
            let st2 = (self.get_array_fn)(
                self.counter,
                win32::PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                self.buf.as_mut_ptr(),
            );
            if st2 != 0 {
                return None;
            }

            let items = std::slice::from_raw_parts(
                self.buf.as_ptr() as *const win32::PdhFmtCounterValueItemW,
                item_count as usize,
            );

            let mut ext_engine_sums: HashMap<String, f64> = HashMap::new();
            let mut forge_engine_sums: HashMap<String, f64> = HashMap::new();
            let mut pid_engine_max: HashMap<u32, f32> = HashMap::new();

            for item in items {
                if item.c_status != 0 && item.c_status != 1 {
                    continue;
                }
                if !item.double_value.is_finite() || item.double_value <= 0.05 {
                    continue;
                }
                if item.sz_name.is_null() {
                    continue;
                }
                let mut len = 0usize;
                while *item.sz_name.add(len) != 0 && len < 512 {
                    len += 1;
                }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.sz_name, len));
                let Some((pid, eng_key, is_timer)) = parse_pdh_gpu_instance_name(&name) else {
                    continue;
                };
                if pid == 0 || is_timer {
                    continue;
                }
                let val = item.double_value.clamp(0.0, 100.0);
                if forge_pids.contains(&pid) {
                    *forge_engine_sums.entry(eng_key).or_insert(0.0) += val;
                } else {
                    if let Some(exe) = proc_names.get(&pid) {
                        if is_process_excluded(exe, excluded) {
                            continue;
                        }
                    }
                    *ext_engine_sums.entry(eng_key).or_insert(0.0) += val;
                    let entry = pid_engine_max.entry(pid).or_insert(0.0);
                    if val as f32 > *entry {
                        *entry = val as f32;
                    }
                }
            }

            let ext_gpu = ext_engine_sums
                .values()
                .copied()
                .fold(0.0_f64, f64::max)
                .clamp(0.0, 100.0) as f32;
            let forge_gpu = forge_engine_sums
                .values()
                .copied()
                .fold(0.0_f64, f64::max)
                .clamp(0.0, 100.0) as f32;

            Some((ext_gpu, forge_gpu, pid_engine_max))
        }
    }
}

#[cfg(windows)]
impl Drop for PdhGpuSampler {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe {
                (self.close_fn)(self.query);
            }
            self.query = 0;
        }
    }
}

#[cfg(windows)]
fn collect_windows_snapshot(
    gate: &AutoPauseGate,
    excluded: &HashSet<String>,
    prev_sys: &mut Option<(u64, u64, u64)>,
    prev_procs: &mut HashMap<(u32, u64), u64>,
    pdh: Option<&mut PdhGpuSampler>,
) -> SystemResourceSnapshot {
    use win32::*;

    let mut snap = SystemResourceSnapshot::default();

    // 1. RAM système globale
    let mut mem = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        ..Default::default()
    };
    let mut ram_total_bytes: u64 = 0;
    let mut ram_used_bytes: u64 = 0;
    unsafe {
        if GlobalMemoryStatusEx(&mut mem) != 0 && mem.ull_total_phys > 0 {
            ram_total_bytes = mem.ull_total_phys;
            ram_used_bytes = mem.ull_total_phys.saturating_sub(mem.ull_avail_phys);
            snap.total_ram_pct =
                ((ram_used_bytes as f64 / ram_total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32;
            snap.ram_total_gb = (ram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
            snap.ram_used_gb = (ram_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
        }
    }

    // 2. CPU système global
    let mut ft_idle = FileTime::default();
    let mut ft_kernel = FileTime::default();
    let mut ft_user = FileTime::default();
    let mut sys_total_delta: u64 = 0;
    let has_sys_cpu = unsafe { GetSystemTimes(&mut ft_idle, &mut ft_kernel, &mut ft_user) != 0 };
    if has_sys_cpu {
        let idle = ft_idle.to_u64();
        let kernel = ft_kernel.to_u64();
        let user = ft_user.to_u64();
        if let Some((p_idle, p_kernel, p_user)) = *prev_sys {
            let d_idle = idle.saturating_sub(p_idle);
            let d_kernel = kernel.saturating_sub(p_kernel);
            let d_user = user.saturating_sub(p_user);
            sys_total_delta = d_kernel.saturating_add(d_user);
            if sys_total_delta > 0 {
                let d_active = d_kernel.saturating_sub(d_idle).saturating_add(d_user);
                snap.total_cpu_pct =
                    ((d_active as f64 / sys_total_delta as f64) * 100.0).clamp(0.0, 100.0) as f32;
            }
        }
        *prev_sys = Some((idle, kernel, user));
    }

    // 3. Arbre des processus
    let mut proc_list: Vec<(u32, u32, String)> = Vec::new();
    let mut proc_names: HashMap<u32, String> = HashMap::new();
    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();

    unsafe {
        let h_snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h_snap != INVALID_HANDLE_VALUE {
            let mut entry = ProcessEntry32W {
                dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
                cnt_usage: 0,
                th32_process_id: 0,
                th32_default_heap_id: 0,
                th32_module_id: 0,
                cnt_threads: 0,
                th32_parent_process_id: 0,
                pc_pri_class_base: 0,
                dw_flags: 0,
                sz_exe_file: [0; 260],
            };
            if Process32FirstW(h_snap, &mut entry) != 0 {
                loop {
                    let pid = entry.th32_process_id;
                    let ppid = entry.th32_parent_process_id;
                    let len = entry
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.sz_exe_file.len());
                    let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]);
                    if pid != 0 {
                        proc_names.insert(pid, name.clone());
                        children_by_ppid.entry(ppid).or_default().push(pid);
                        proc_list.push((pid, ppid, name));
                    }
                    if Process32NextW(h_snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(h_snap);
        }
    }

    // Construire l'ensemble complet des PID appartenant à Forge Hub (self + descendants + PIDs enregistrés)
    let self_pid = std::process::id();
    let mut forge_pids: HashSet<u32> = HashSet::new();
    let mut stack = vec![self_pid];
    for reg_pid in gate.registered_pids_snapshot() {
        stack.push(reg_pid);
    }
    while let Some(cur) = stack.pop() {
        if forge_pids.insert(cur) {
            if let Some(kids) = children_by_ppid.get(&cur) {
                for &k in kids {
                    if !forge_pids.contains(&k) {
                        stack.push(k);
                    }
                }
            }
        }
    }
    snap.forge_descendant_pids = forge_pids
        .iter()
        .copied()
        .filter(|&p| p != self_pid && p != 0)
        .collect();

    // 4. Échantillonnage GPU par PID (PDH)
    let gpu_pid_map: HashMap<u32, f32> = if let Some(sampler) = pdh {
        if let Some((ext_gpu, forge_gpu, map)) = sampler.sample(&forge_pids, &proc_names, excluded) {
            snap.gpu_supported = true;
            snap.external_gpu_pct = ext_gpu;
            snap.forge_gpu_pct = forge_gpu;
            map
        } else {
            HashMap::new()
        }
    } else {
        HashMap::new()
    };

    // 5. Mesure CPU & RAM par processus (et agrégation par nom d'exécutable)
    let mut new_prev_procs: HashMap<(u32, u64), u64> = HashMap::with_capacity(proc_list.len());
    let mut forge_cpu_pct = 0.0_f64;
    let mut excluded_cpu_pct = 0.0_f64;
    let mut forge_ram_bytes = 0_u64;
    let mut excluded_ram_bytes = 0_u64;
    let mut agg_ext: HashMap<String, ExternalProcessInfo> = HashMap::new();

    for (pid, _ppid, name) in proc_list {
        let is_forge = forge_pids.contains(&pid);
        let is_excl = !is_forge && is_process_excluded(&name, excluded);

        let mut proc_cpu = 0.0_f64;
        let mut proc_ws = 0_u64;

        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h != 0 {
                let mut ct = FileTime::default();
                let mut et = FileTime::default();
                let mut kt = FileTime::default();
                let mut ut = FileTime::default();
                if GetProcessTimes(h, &mut ct, &mut et, &mut kt, &mut ut) != 0 {
                    let key = (pid, ct.to_u64());
                    let total_t = kt.to_u64().saturating_add(ut.to_u64());
                    if sys_total_delta > 0 {
                        if let Some(&prev_t) = prev_procs.get(&key) {
                            let d = total_t.saturating_sub(prev_t);
                            proc_cpu = (d as f64 / sys_total_delta as f64 * 100.0).clamp(0.0, 100.0);
                        }
                    }
                    new_prev_procs.insert(key, total_t);
                }

                let mut pmc = ProcessMemoryCounters {
                    cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
                    ..Default::default()
                };
                if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0 {
                    proc_ws = pmc.working_set_size as u64;
                }
                CloseHandle(h);
            }
        }

        if is_forge {
            forge_cpu_pct += proc_cpu;
            forge_ram_bytes = forge_ram_bytes.saturating_add(proc_ws);
        } else if is_excl {
            excluded_cpu_pct += proc_cpu;
            excluded_ram_bytes = excluded_ram_bytes.saturating_add(proc_ws);
        } else {
            let low = name.to_lowercase();
            let entry = agg_ext.entry(low).or_insert_with(|| ExternalProcessInfo {
                name: name.clone(),
                cpu_pct: 0.0,
                ram_mb: 0,
                gpu_pct: 0.0,
                instance_count: 0,
            });
            entry.cpu_pct += proc_cpu as f32;
            entry.ram_mb = entry.ram_mb.saturating_add(proc_ws / (1024 * 1024));
            if let Some(&g) = gpu_pid_map.get(&pid) {
                entry.gpu_pct = (entry.gpu_pct + g).min(100.0);
            }
            entry.instance_count += 1;
        }
    }

    *prev_procs = new_prev_procs;

    snap.forge_cpu_pct = forge_cpu_pct.clamp(0.0, 100.0) as f32;
    snap.external_cpu_pct = (snap.total_cpu_pct as f64 - forge_cpu_pct - excluded_cpu_pct)
        .clamp(0.0, 100.0) as f32;

    snap.forge_ram_gb = (forge_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
    let ext_ram_bytes = ram_used_bytes
        .saturating_sub(forge_ram_bytes)
        .saturating_sub(excluded_ram_bytes);
    snap.external_ram_gb = (ext_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
    if ram_total_bytes > 0 {
        snap.external_ram_pct =
            ((ext_ram_bytes as f64 / ram_total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32;
    }

    let all_ext: Vec<ExternalProcessInfo> = agg_ext.into_values().collect();
    let mut by_cpu = all_ext.clone();
    by_cpu.sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct));
    by_cpu.truncate(3);
    snap.top_cpu_consumers = by_cpu;

    let mut by_ram = all_ext.clone();
    by_ram.sort_by(|a, b| b.ram_mb.cmp(&a.ram_mb));
    by_ram.truncate(3);
    snap.top_ram_consumers = by_ram;

    let mut by_gpu = all_ext;
    by_gpu.sort_by(|a, b| b.gpu_pct.total_cmp(&a.gpu_pct));
    by_gpu.truncate(3);
    snap.top_gpu_consumers = by_gpu;

    snap.sampled_once = sys_total_delta > 0;
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pdh_gpu_instance_name() {
        let s = "pid_24896_luid_0x00000000_0x0000f955_phys_0_eng_7_engtype_video codec engine";
        let (pid, key, is_timer) = parse_pdh_gpu_instance_name(s).unwrap();
        assert_eq!(pid, 24896);
        assert_eq!(key, "luid_0x00000000_0x0000f955_phys_0_eng_7");
        assert!(!is_timer);

        let t = "pid_10808_luid_0x00000000_0x0000F955_phys_0_eng_4_engtype_Timer 0";
        let (pid2, _, is_timer2) = parse_pdh_gpu_instance_name(t).unwrap();
        assert_eq!(pid2, 10808);
        assert!(is_timer2);
    }

    #[test]
    fn test_evaluate_thresholds_with_hysteresis() {
        let mut settings = AppSettings::default();
        settings.auto_pause_enabled = true;
        settings.auto_pause_cpu_enabled = true;
        settings.auto_pause_cpu_threshold = 60;
        settings.auto_pause_ram_enabled = true;
        settings.auto_pause_ram_threshold = 85;
        settings.auto_pause_gpu_enabled = true;
        settings.auto_pause_gpu_threshold = 60;

        // Forge utilise 90% CPU et 80% GPU, mais les autres processus sont à 8% -> NE DOIT PAS PAUSER !
        let forge_only = SystemResourceSnapshot {
            sampled_once: true,
            total_cpu_pct: 98.0,
            forge_cpu_pct: 90.0,
            external_cpu_pct: 8.0,
            total_ram_pct: 55.0,
            external_ram_pct: 35.0,
            gpu_supported: true,
            forge_gpu_pct: 80.0,
            external_gpu_pct: 4.0,
            ..Default::default()
        };
        let ev1 = evaluate_thresholds(&forge_only, &settings);
        assert!(!ev1.triggered);
        assert!(ev1.below_hysteresis);

        // Un jeu externe prend 72% GPU -> DOIT DÉCLENCHER
        let ext_game = SystemResourceSnapshot {
            sampled_once: true,
            external_cpu_pct: 35.0,
            total_ram_pct: 60.0,
            external_ram_pct: 40.0,
            gpu_supported: true,
            external_gpu_pct: 72.0,
            top_gpu_consumers: vec![ExternalProcessInfo {
                name: "game.exe".into(),
                cpu_pct: 30.0,
                ram_mb: 4096,
                gpu_pct: 72.0,
                instance_count: 1,
            }],
            ..Default::default()
        };
        let ev2 = evaluate_thresholds(&ext_game, &settings);
        assert!(ev2.triggered);
        assert_eq!(ev2.kind, OverloadKind::Gpu);
        assert!(ev2.reason.contains("game.exe"));
        assert!(!ev2.below_hysteresis);

        // Zone d'hystérésis (GPU externe à 55%, seuil 60%, relâchement 50%) : ne déclenche pas mais pas encore calme
        let mid = SystemResourceSnapshot {
            external_gpu_pct: 55.0,
            ..ext_game
        };
        let ev3 = evaluate_thresholds(&mid, &settings);
        assert!(!ev3.triggered);
        assert!(!ev3.below_hysteresis);
    }

    #[test]
    fn test_excluded_process_matching() {
        let excl = parse_excluded_process_set("obs64.exe, discord");
        assert!(is_process_excluded("OBS64.EXE", &excl));
        assert!(is_process_excluded("Discord.exe", &excl));
        assert!(!is_process_excluded("blender.exe", &excl));
    }
}
