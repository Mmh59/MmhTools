use crate::hardware::{HardwareProfile, PerformanceMode};
use crate::resource_guard::{
    evaluate_current_load_summary, AutoPauseMode, SystemResourceSnapshot,
};
use crate::resume::{cleanup_stale_forge_temp_dirs, measure_forge_cache_usage, CacheStats};
use crate::settings::{
    spawn_tools_installer, AppSettings, CpuPriority, ExternalToolKind, PostAction, ThemeMode,
    ToolDownloadEvent,
};
use crate::theme::{card_frame, status_tag, Palette};
use crate::ui_ext::AnimatedButton;
use crate::video_common::format_bytes;
use egui::RichText;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

pub struct SettingsShowOutcome {
    pub theme_changed: bool,
    pub checkpoints_changed: bool,
}

#[derive(Default)]
pub struct SettingsView {
    pub status_message: Option<String>,
    cached_stats: Option<(String, CacheStats)>,
    download_rx: Option<mpsc::Receiver<ToolDownloadEvent>>,
    download_active: bool,
    download_status: Option<String>,
    download_error: Option<String>,
}

impl SettingsView {
    pub fn invalidate_cache_stats(&mut self) {
        self.cached_stats = None;
    }

    fn start_tools_install(&mut self, tools: Vec<ExternalToolKind>) {
        if self.download_active || tools.is_empty() {
            return;
        }
        self.download_active = true;
        self.download_error = None;
        self.download_status = Some(format!(
            "Préparation du téléchargement ({})...",
            tools
                .iter()
                .map(|t| t.label())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        self.download_rx = Some(spawn_tools_installer(tools));
    }

    fn poll_downloads(&mut self, ctx: &egui::Context, settings: &mut AppSettings) {
        let mut disconnect = false;
        if let Some(rx) = &self.download_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    ToolDownloadEvent::Progress(message) => {
                        self.download_status = Some(message);
                    }
                    ToolDownloadEvent::Finished { tool, result } => match result {
                        Ok(_) => {
                            match tool {
                                ExternalToolKind::FfmpegSuite => {
                                    settings.custom_ffmpeg_path.clear();
                                    settings.custom_ffprobe_path.clear();
                                }
                                ExternalToolKind::RealEsrgan => {
                                    settings.custom_realesrgan_path.clear();
                                }
                                ExternalToolKind::Rife => {
                                    settings.custom_rife_path.clear();
                                }
                            }
                            let _ = settings.save();
                            self.status_message = Some(format!("{} installé", tool.label()));
                        }
                        Err(err) => {
                            self.download_error = Some(err);
                        }
                    },
                    ToolDownloadEvent::BatchDone { installed, errors } => {
                        self.download_active = false;
                        disconnect = true;
                        if errors.is_empty() && installed > 0 {
                            self.download_status =
                                Some(format!("{} outil(s) installé(s) dans tools/", installed));
                        } else if !errors.is_empty() {
                            self.download_status = None;
                            self.download_error = Some(errors.join(" | "));
                        }
                    }
                }
            }
        }
        if disconnect {
            self.download_rx = None;
        }
        if self.download_active {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut AppSettings,
        hw: &HardwareProfile,
        res_snap: &SystemResourceSnapshot,
        is_busy: bool,
    ) -> SettingsShowOutcome {
        self.poll_downloads(ui.ctx(), settings);
        let mut theme_changed = false;
        let mut checkpoints_changed = false;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Paramètres")
                    .size(20.0)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(msg) = &self.status_message {
                    status_tag(ui, msg, Palette::SUCCESS, Palette::SUCCESS_SOFT);
                }
            });
        });

        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 0. Bannière Matériel détecté & Calibrage Automatique
                let tuning = hw.compute_tuning(settings.performance_mode);
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Matériel détecté & calibrage automatique")
                                        .size(14.0)
                                        .strong()
                                        .color(Palette::TEXT_PRIMARY),
                                );
                                status_tag(
                                    ui,
                                    hw.tier.label(),
                                    Palette::SUCCESS,
                                    Palette::SUCCESS_SOFT,
                                );
                            });
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "GPU : {} ({})  •  CPU : {} ({}C / {}T)  •  RAM : {:.0} Go",
                                    hw.gpu_name,
                                    hw.gpu_vendor.label(),
                                    hw.cpu_name,
                                    hw.cpu_cores,
                                    hw.cpu_threads,
                                    hw.ram_total_gb.round()
                                ))
                                .size(12.0)
                                .color(Palette::TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "Réglages auto actifs : {} threads I/O parallèles • lots RIFE {} img (-j {}) • lots Real-ESRGAN {} img • encodeur {}",
                                    tuning.io_threads,
                                    tuning.rife_batch_step,
                                    tuning.rife_threads_arg,
                                    tuning.esrgan_batch_size,
                                    tuning.hw_encoder_speed
                                ))
                                .size(11.0)
                                .color(Palette::ACCENT),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if AnimatedButton::primary("⚙ Recalibrer auto")
                                .min_size(egui::vec2(160.0, 32.0))
                                .show(ui)
                                .clicked()
                            {
                                let msg = settings.apply_recommended_hardware_profile(hw);
                                self.status_message = Some(msg);
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // 1. Dossiers & Enregistrement
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("Dossier de sortie & comportement")
                            .size(14.0)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Emplacement :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.output_dir)
                                .desired_width(ui.available_width() - 110.0),
                        );
                        if AnimatedButton::new("Parcourir...").show(ui).clicked() {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                settings.output_dir = dir.to_string_lossy().to_string();
                                let _ = settings.save();
                                self.status_message = Some("Dossier mis à jour".into());
                            }
                        }
                    });

                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Action en fin de compression :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        egui::ComboBox::from_id_salt("post_action_combo")
                            .selected_text(settings.post_action.label())
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for act in [
                                    PostAction::DoNothing,
                                    PostAction::OpenFolder,
                                    PostAction::PlaySound,
                                    PostAction::SleepPc,
                                ] {
                                    if ui
                                        .selectable_value(&mut settings.post_action, act, act.label())
                                        .clicked()
                                    {
                                        let _ = settings.save();
                                    }
                                }
                            });
                    });
                });

                ui.add_space(10.0);

                // 2. Binaires externes (FFmpeg / FFprobe / 7-Zip / Real-ESRGAN / RIFE)
                let ffmpeg_ok = settings.is_ffmpeg_available();
                let ffprobe_ok = settings.is_ffprobe_available();
                let esrgan_ok = settings.resolve_realesrgan().is_some();
                let rife_ok = settings.resolve_rife().is_some();
                let missing_tools = settings.missing_tools();
                let tools_locked = self.download_active || is_busy;

                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(
                                "Binaires système (FFmpeg, FFprobe, 7-Zip, Real-ESRGAN, RIFE)",
                            )
                            .size(14.0)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !missing_tools.is_empty() {
                                ui.add_enabled_ui(!tools_locked, |ui| {
                                    if AnimatedButton::primary("⬇ Installer les manquants")
                                        .show(ui)
                                        .clicked()
                                    {
                                        self.start_tools_install(missing_tools.clone());
                                    }
                                });
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Laissez vide pour utiliser les binaires du dossier tools/ ou du PATH système, ou installez-les automatiquement ci-dessous.")
                            .size(11.5)
                            .color(Palette::TEXT_MUTED),
                    );
                    ui.add_space(8.0);

                    // FFmpeg
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("FFmpeg :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.custom_ffmpeg_path)
                                .hint_text("Automatique (tools/ffmpeg/ ou PATH)")
                                .desired_width((ui.available_width() - 210.0).max(120.0)),
                        );
                        if AnimatedButton::new("Choisir...").show(ui).clicked() {
                            if let Some(f) = rfd::FileDialog::new()
                                .add_filter("FFmpeg", &["exe", ""])
                                .pick_file()
                            {
                                settings.custom_ffmpeg_path = f.to_string_lossy().to_string();
                                let _ = settings.save();
                            }
                        }
                        ui.add_enabled_ui(!tools_locked, |ui| {
                            let lbl = if ffmpeg_ok && ffprobe_ok {
                                "↻ Réinstaller"
                            } else {
                                "⬇ Installer"
                            };
                            if AnimatedButton::subtle(lbl).show(ui).clicked() {
                                self.start_tools_install(vec![ExternalToolKind::FfmpegSuite]);
                            }
                        });
                    });

                    ui.add_space(6.0);

                    // FFprobe
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("FFprobe :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.custom_ffprobe_path)
                                .hint_text("Automatique (tools/ffmpeg/ ou PATH)")
                                .desired_width((ui.available_width() - 110.0).max(120.0)),
                        );
                        if AnimatedButton::new("Choisir...").show(ui).clicked() {
                            if let Some(f) = rfd::FileDialog::new()
                                .add_filter("FFprobe", &["exe", ""])
                                .pick_file()
                            {
                                settings.custom_ffprobe_path = f.to_string_lossy().to_string();
                                let _ = settings.save();
                            }
                        }
                    });

                    ui.add_space(6.0);

                    // 7-Zip
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("7-Zip (7z) :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.custom_sevenzip_path)
                                .hint_text("Automatique (Program Files / PATH)")
                                .desired_width((ui.available_width() - 110.0).max(120.0)),
                        );
                        if AnimatedButton::new("Choisir...").show(ui).clicked() {
                            if let Some(f) = rfd::FileDialog::new()
                                .add_filter("7-Zip", &["exe", ""])
                                .pick_file()
                            {
                                settings.custom_sevenzip_path = f.to_string_lossy().to_string();
                                let _ = settings.save();
                            }
                        }
                    });

                    ui.add_space(6.0);

                    // Real-ESRGAN Vulkan (Optionnel)
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Real-ESRGAN :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.custom_realesrgan_path)
                                .hint_text("Optionnel (tools/realesrgan/ ou PATH)")
                                .desired_width((ui.available_width() - 210.0).max(120.0)),
                        );
                        if AnimatedButton::new("Choisir...").show(ui).clicked() {
                            if let Some(f) = rfd::FileDialog::new()
                                .add_filter("Real-ESRGAN Vulkan", &["exe", ""])
                                .pick_file()
                            {
                                settings.custom_realesrgan_path = f.to_string_lossy().to_string();
                                let _ = settings.save();
                                self.status_message =
                                    Some("Chemin Real-ESRGAN mis à jour".into());
                            }
                        }
                        ui.add_enabled_ui(!tools_locked, |ui| {
                            let lbl = if esrgan_ok {
                                "↻ Réinstaller"
                            } else {
                                "⬇ Installer"
                            };
                            if AnimatedButton::subtle(lbl).show(ui).clicked() {
                                self.start_tools_install(vec![ExternalToolKind::RealEsrgan]);
                            }
                        });
                    });

                    ui.add_space(6.0);

                    // RIFE Vulkan (Frame Generation)
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("RIFE Vulkan :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.custom_rife_path)
                                .hint_text("Automatique (tools/rife/ ou PATH)")
                                .desired_width((ui.available_width() - 210.0).max(120.0)),
                        );
                        if AnimatedButton::new("Choisir...").show(ui).clicked() {
                            if let Some(f) = rfd::FileDialog::new()
                                .add_filter("RIFE Vulkan", &["exe", ""])
                                .pick_file()
                            {
                                settings.custom_rife_path = f.to_string_lossy().to_string();
                                let _ = settings.save();
                                self.status_message = Some("Chemin RIFE mis à jour".into());
                            }
                        }
                        ui.add_enabled_ui(!tools_locked, |ui| {
                            let lbl = if rife_ok {
                                "↻ Réinstaller"
                            } else {
                                "⬇ Installer"
                            };
                            if AnimatedButton::subtle(lbl).show(ui).clicked() {
                                self.start_tools_install(vec![ExternalToolKind::Rife]);
                            }
                        });
                    });

                    if self.download_active
                        || self.download_status.is_some()
                        || self.download_error.is_some()
                    {
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.download_active {
                                ui.spinner();
                            }
                            if let Some(msg) = &self.download_status {
                                ui.label(RichText::new(msg).size(11.5).color(Palette::ACCENT));
                            }
                            if let Some(err) = &self.download_error {
                                ui.label(RichText::new(err).size(11.5).color(Palette::DANGER));
                            }
                        });
                    }

                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if ffmpeg_ok {
                            status_tag(ui, "FFmpeg détecté", Palette::SUCCESS, Palette::SUCCESS_SOFT);
                        } else {
                            status_tag(ui, "FFmpeg manquant", Palette::DANGER, Palette::DANGER_SOFT);
                        }

                        if ffprobe_ok {
                            status_tag(ui, "FFprobe détecté", Palette::SUCCESS, Palette::SUCCESS_SOFT);
                        } else {
                            status_tag(ui, "FFprobe manquant", Palette::DANGER, Palette::DANGER_SOFT);
                        }

                        if rife_ok {
                            status_tag(
                                ui,
                                "RIFE Vulkan détecté",
                                Palette::SUCCESS,
                                Palette::SUCCESS_SOFT,
                            );
                        } else {
                            status_tag(
                                ui,
                                "RIFE (Optionnel)",
                                Palette::TEXT_MUTED,
                                Palette::BG_ELEVATED,
                            );
                        }

                        if esrgan_ok {
                            status_tag(
                                ui,
                                "Real-ESRGAN détecté",
                                Palette::SUCCESS,
                                Palette::SUCCESS_SOFT,
                            );
                        } else {
                            status_tag(
                                ui,
                                "Real-ESRGAN (Optionnel)",
                                Palette::TEXT_MUTED,
                                Palette::BG_ELEVATED,
                            );
                        }
                    });
                });

                ui.add_space(10.0);

                // 3. Performance & Anti-Lag (Priorité CPU & Encodage)
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("Performances & Ressources CPU")
                            .size(14.0)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                    );
                    ui.add_space(8.0);

                    egui::Grid::new("perf_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("Priorité processus :")
                                    .size(12.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            egui::ComboBox::from_id_salt("cpu_priority_combo")
                                .selected_text(settings.cpu_priority.label())
                                .width(220.0)
                                .show_ui(ui, |ui| {
                                    for prio in [CpuPriority::BelowNormal, CpuPriority::Normal] {
                                        if ui
                                            .selectable_value(&mut settings.cpu_priority, prio, prio.label())
                                            .clicked()
                                        {
                                            let _ = settings.save();
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label(
                                RichText::new("Threads simultanés :")
                                    .size(12.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            ui.horizontal(|ui| {
                                if ui
                                    .add(egui::Slider::new(&mut settings.thread_concurrency, 1..=8))
                                    .changed()
                                {
                                    let _ = settings.save();
                                }
                                ui.label(
                                    RichText::new("(fichiers traités en parallèle)")
                                        .size(11.5)
                                        .color(Palette::TEXT_MUTED),
                                );
                            });
                            ui.end_row();

                            ui.label(
                                RichText::new("Profil de vitesse :")
                                    .size(12.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            egui::ComboBox::from_id_salt("perf_mode_combo")
                                .selected_text(settings.performance_mode.label())
                                .width(280.0)
                                .show_ui(ui, |ui| {
                                    for pm in [
                                        PerformanceMode::Eco,
                                        PerformanceMode::Auto,
                                        PerformanceMode::Turbo,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut settings.performance_mode,
                                                pm,
                                                pm.label(),
                                            )
                                            .clicked()
                                        {
                                            let _ = settings.save();
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label(
                                RichText::new("Pipeline IA rapide :")
                                    .size(12.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            if ui
                                .checkbox(
                                    &mut settings.fast_jpg_temp_frames,
                                    "Utiliser JPEG q=95 pour le tampon RIFE/Real-ESRGAN (4 à 6× plus rapide, recommandé)",
                                )
                                .changed()
                            {
                                let _ = settings.save();
                            }
                            ui.end_row();

                            ui.label(
                                RichText::new("Accélération GPU auto :")
                                    .size(12.5)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            if ui
                                .checkbox(
                                    &mut settings.auto_gpu_encoder,
                                    "Prioriser NVENC / AMF / QSV si disponible",
                                )
                                .changed()
                            {
                                let _ = settings.save();
                            }
                            ui.end_row();
                        });
                });

                ui.add_space(10.0);

                // 3b. Pause automatique sur charge externe (CPU / RAM / GPU)
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("🛡 Pause automatique selon la charge d'autres processus")
                                .size(14.0)
                                .strong()
                                .color(Palette::TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if settings.auto_pause_enabled {
                                if let Some(overload) = evaluate_current_load_summary(res_snap, settings) {
                                    status_tag(
                                        ui,
                                        &format!("⚠ Seuil dépassé : {}", overload),
                                        Palette::WARNING,
                                        egui::Color32::from_rgb(56, 44, 24),
                                    );
                                } else if res_snap.sampled_once {
                                    status_tag(
                                        ui,
                                        "✓ Surveillance active",
                                        Palette::SUCCESS,
                                        Palette::SUCCESS_SOFT,
                                    );
                                }
                            } else {
                                status_tag(
                                    ui,
                                    "Désactivée",
                                    Palette::TEXT_MUTED,
                                    Palette::BG_ELEVATED,
                                );
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Met automatiquement en pause les modules actifs (vidéo / IA) lorsqu'un autre programme ou jeu consomme trop de CPU, RAM ou GPU, puis reprend dès que les ressources se libèrent.",
                        )
                        .size(11.5)
                        .color(Palette::TEXT_MUTED),
                    );
                    ui.add_space(6.0);

                    // Bandeau télémétrie en direct
                    if res_snap.sampled_once {
                        egui::Frame::none()
                            .fill(Palette::BG_INPUT)
                            .stroke(egui::Stroke::new(1.0_f32, Palette::BORDER))
                            .rounding(egui::Rounding::same(5.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                            .show(ui, |ui| {
                                let gpu_txt = if res_snap.gpu_supported {
                                    format!(
                                        "{:.0}% (Forge {:.0}%)",
                                        res_snap.external_gpu_pct, res_snap.forge_gpu_pct
                                    )
                                } else {
                                    "Indisponible".to_string()
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "En direct (autres processus) — CPU : {:.0}% (Forge {:.0}%)  •  RAM système : {:.0}% ({:.1}/{:.0} Go • externes {:.1} Go)  •  GPU externe : {}",
                                        res_snap.external_cpu_pct,
                                        res_snap.forge_cpu_pct,
                                        res_snap.total_ram_pct,
                                        res_snap.ram_used_gb,
                                        res_snap.ram_total_gb,
                                        res_snap.external_ram_gb,
                                        gpu_txt,
                                    ))
                                    .size(11.0)
                                    .color(Palette::TEXT_SECONDARY),
                                );

                                let mut top_parts: Vec<String> = Vec::new();
                                for p in res_snap.top_cpu_consumers.iter().take(2) {
                                    if p.cpu_pct >= 2.0 || p.gpu_pct >= 2.0 || p.ram_mb >= 512 {
                                        top_parts.push(format!(
                                            "{} (CPU {:.0}% • {:.1} Go{})",
                                            p.name,
                                            p.cpu_pct,
                                            p.ram_mb as f32 / 1024.0,
                                            if p.gpu_pct >= 1.5 {
                                                format!(" • GPU {:.0}%", p.gpu_pct)
                                            } else {
                                                String::new()
                                            }
                                        ));
                                    }
                                }
                                if !top_parts.is_empty() {
                                    ui.label(
                                        RichText::new(format!(
                                            "Principaux processus externes : {}",
                                            top_parts.join("  |  ")
                                        ))
                                        .size(10.5)
                                        .color(Palette::TEXT_MUTED),
                                    );
                                }
                            });
                        ui.add_space(6.0);
                    }

                    if ui
                        .checkbox(
                            &mut settings.auto_pause_enabled,
                            "Activer la pause automatique globale des modules",
                        )
                        .changed()
                    {
                        let _ = settings.save();
                    }

                    ui.add_enabled_ui(settings.auto_pause_enabled, |ui| {
                        ui.add_space(6.0);
                        egui::Grid::new("auto_pause_grid")
                            .num_columns(2)
                            .spacing([16.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("Comportement :")
                                        .size(12.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                egui::ComboBox::from_id_salt("auto_pause_mode_combo")
                                    .selected_text(settings.auto_pause_mode.label())
                                    .width(360.0)
                                    .show_ui(ui, |ui| {
                                        for m in [
                                            AutoPauseMode::AutoSmart,
                                            AutoPauseMode::SuspendImmediate,
                                            AutoPauseMode::CheckpointReleaseRam,
                                        ] {
                                            if ui
                                                .selectable_value(
                                                    &mut settings.auto_pause_mode,
                                                    m,
                                                    m.label(),
                                                )
                                                .clicked()
                                            {
                                                let _ = settings.save();
                                            }
                                        }
                                    });
                                ui.end_row();

                                if ui
                                    .checkbox(&mut settings.auto_pause_cpu_enabled, "Seuil CPU externe :")
                                    .changed()
                                {
                                    let _ = settings.save();
                                }
                                ui.add_enabled_ui(settings.auto_pause_cpu_enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::Slider::new(
                                                    &mut settings.auto_pause_cpu_threshold,
                                                    15..=95,
                                                )
                                                .suffix(" %"),
                                            )
                                            .changed()
                                        {
                                            let _ = settings.save();
                                        }
                                        ui.label(
                                            RichText::new("(hors Forge Hub)")
                                                .size(11.0)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                    });
                                });
                                ui.end_row();

                                if ui
                                    .checkbox(&mut settings.auto_pause_ram_enabled, "Seuil RAM système :")
                                    .changed()
                                {
                                    let _ = settings.save();
                                }
                                ui.add_enabled_ui(settings.auto_pause_ram_enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::Slider::new(
                                                    &mut settings.auto_pause_ram_threshold,
                                                    50..=98,
                                                )
                                                .suffix(" %"),
                                            )
                                            .changed()
                                        {
                                            let _ = settings.save();
                                        }
                                        ui.label(
                                            RichText::new("(mémoire totale occupée)")
                                                .size(11.0)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                    });
                                });
                                ui.end_row();

                                if ui
                                    .checkbox(&mut settings.auto_pause_gpu_enabled, "Seuil GPU externe :")
                                    .changed()
                                {
                                    let _ = settings.save();
                                }
                                ui.add_enabled_ui(settings.auto_pause_gpu_enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::Slider::new(
                                                    &mut settings.auto_pause_gpu_threshold,
                                                    15..=95,
                                                )
                                                .suffix(" %"),
                                            )
                                            .changed()
                                        {
                                            let _ = settings.save();
                                        }
                                        let gpu_note = if res_snap.gpu_supported {
                                            "(moteurs 3D/Compute/Encode hors Forge)"
                                        } else {
                                            "(compteur GPU Windows non détecté)"
                                        };
                                        ui.label(
                                            RichText::new(gpu_note)
                                                .size(11.0)
                                                .color(Palette::TEXT_MUTED),
                                        );
                                    });
                                });
                                ui.end_row();

                                ui.label(
                                    RichText::new("Délai avant pause :")
                                        .size(12.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Slider::new(
                                                &mut settings.auto_pause_trigger_secs,
                                                1..=15,
                                            )
                                            .suffix(" s"),
                                        )
                                        .changed()
                                    {
                                        let _ = settings.save();
                                    }
                                    ui.label(
                                        RichText::new("(surcharge continue requise)")
                                            .size(11.0)
                                            .color(Palette::TEXT_MUTED),
                                    );
                                });
                                ui.end_row();

                                ui.label(
                                    RichText::new("Délai avant reprise :")
                                        .size(12.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Slider::new(
                                                &mut settings.auto_pause_resume_delay_secs,
                                                2..=30,
                                            )
                                            .suffix(" s"),
                                        )
                                        .changed()
                                    {
                                        let _ = settings.save();
                                    }
                                    ui.label(
                                        RichText::new("(calme continu avant reprise auto)")
                                            .size(11.0)
                                            .color(Palette::TEXT_MUTED),
                                    );
                                });
                                ui.end_row();

                                ui.label(
                                    RichText::new("Processus ignorés :")
                                        .size(12.5)
                                        .color(Palette::TEXT_SECONDARY),
                                );
                                if ui
                                    .add(
                                        egui::TextEdit::singleline(
                                            &mut settings.auto_pause_excluded_processes,
                                        )
                                        .hint_text("Optionnel : ex. obs64.exe, discord.exe")
                                        .desired_width(320.0),
                                    )
                                    .changed()
                                {
                                    let _ = settings.save();
                                }
                                ui.end_row();
                            });
                    });
                });

                ui.add_space(10.0);

                // 4. Apparence & Ergonomie
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("Apparence & Ergonomie")
                            .size(14.0)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Variante de thème :")
                                .size(12.5)
                                .color(Palette::TEXT_SECONDARY),
                        );
                        egui::ComboBox::from_id_salt("theme_variant_combo")
                            .selected_text(settings.theme_mode.label())
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for mode in [
                                    ThemeMode::DarkZinc,
                                    ThemeMode::DarkSlate,
                                    ThemeMode::DarkTrueBlack,
                                ] {
                                    if ui
                                        .selectable_value(&mut settings.theme_mode, mode, mode.label())
                                        .clicked()
                                    {
                                        let _ = settings.save();
                                        theme_changed = true;
                                    }
                                }
                            });
                    });

                    ui.add_space(6.0);

                    if ui
                        .checkbox(
                            &mut settings.confirm_cancel,
                            "Demander confirmation avant d'interrompre un encodage",
                        )
                        .changed()
                    {
                        let _ = settings.save();
                    }
                });

                ui.add_space(12.0);

                // Carte Cache & Sauvegardes de reprise
                let need_refresh = match &self.cached_stats {
                    Some((dir, _)) => dir != &settings.output_dir,
                    None => true,
                };
                if need_refresh {
                    let out_dir = Path::new(&settings.output_dir);
                    self.cached_stats =
                        Some((settings.output_dir.clone(), measure_forge_cache_usage(out_dir)));
                }
                let stats = self
                    .cached_stats
                    .as_ref()
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default();

                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Cache temporaire & Sauvegardes de reprise")
                                .size(14.0)
                                .strong()
                                .color(Palette::TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if AnimatedButton::subtle("↻ Actualiser").show(ui).clicked() {
                                self.cached_stats = None;
                            }
                        });
                    });
                    ui.add_space(6.0);

                    ui.label(
                        RichText::new(format!(
                            "• Fichiers temporaires (%TEMP%\\forge_*) : {} ({} élément(s))",
                            format_bytes(stats.temp_bytes),
                            stats.temp_entries
                        ))
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                    );
                    ui.label(
                        RichText::new(format!(
                            "• Segments de reprise (.forge_resume) : {} ({} rendu(s))",
                            format_bytes(stats.resume_bytes),
                            stats.resume_jobs
                        ))
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add_space(8.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(!is_busy && stats.temp_entries > 0, |ui| {
                            if AnimatedButton::new("🧹 Nettoyer les fichiers temp")
                                .show(ui)
                                .clicked()
                            {
                                let (removed, freed) = cleanup_stale_forge_temp_dirs(60, true);
                                self.cached_stats = None;
                                self.status_message = Some(format!(
                                    "{} élément(s) temp supprimé(s) ({})",
                                    removed,
                                    format_bytes(freed)
                                ));
                            }
                        });

                        ui.add_enabled_ui(!is_busy && stats.resume_jobs > 0, |ui| {
                            if AnimatedButton::new("🗑 Supprimer les reprises")
                                .text_color(Palette::DANGER, Palette::DANGER)
                                .show(ui)
                                .clicked()
                            {
                                let resume_dir = Path::new(&settings.output_dir).join(".forge_resume");
                                let _ = std::fs::remove_dir_all(&resume_dir);
                                self.cached_stats = None;
                                checkpoints_changed = true;
                                self.status_message =
                                    Some("Sauvegardes de reprise supprimées".into());
                            }
                        });

                        if is_busy {
                            ui.label(
                                RichText::new("Nettoyage verrouillé pendant un rendu actif")
                                    .size(11.0)
                                    .color(Palette::WARNING),
                            );
                        }
                    });
                });

                ui.add_space(14.0);

                // Boutons d'action Enregistrer / Réinitialiser
                ui.horizontal(|ui| {
                    if AnimatedButton::new("Réinitialiser par défaut")
                        .show(ui)
                        .clicked()
                    {
                        *settings = AppSettings::default();
                        let _ = settings.save();
                        theme_changed = true;
                        self.cached_stats = None;
                        self.status_message = Some("Paramètres réinitialisés".into());
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if AnimatedButton::primary("Enregistrer")
                            .min_size(egui::vec2(110.0, 30.0))
                            .show(ui)
                            .clicked()
                        {
                            if let Err(e) = settings.save() {
                                self.status_message = Some(format!("Erreur: {}", e));
                            } else {
                                self.status_message = Some("Paramètres enregistrés".into());
                            }
                        }
                    });
                });
            });

        SettingsShowOutcome {
            theme_changed,
            checkpoints_changed,
        }
    }
}
