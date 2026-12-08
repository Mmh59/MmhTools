#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hardware;
mod hub;
mod image_mixer;
mod resource_guard;
mod resume;
mod settings;
mod settings_view;
mod theme;
mod ui_ext;
mod upscale_shaders;
mod video_common;
mod video_compressor;
mod video_player;
mod video_upscaler;

use egui::{Color32, Margin, RichText, Rounding, Stroke, WidgetText};
use hardware::{detect_hardware_profile, HardwareProfile};
use hub::{HubAction, HubState, ModuleId};
use image_mixer::ImageMixerState;
use resource_guard::{AutoPauseDirective, AutoPauseStatus, ResourceGuard};
use settings::AppSettings;
use settings_view::SettingsView;
use std::sync::{mpsc, Arc};
use std::thread;
use theme::{apply_theme, Palette};
use ui_ext::AnimatedButton;
use video_compressor::VideoCompressorState;
use video_upscaler::VideoUpscalerState;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivePage {
    Hub,
    VideoCompressor,
    VideoUpscaler,
    ImageMixer,
    Settings,
}

struct ForgeApp {
    page: ActivePage,
    hub: HubState,
    video_compressor: VideoCompressorState,
    video_upscaler: VideoUpscalerState,
    image_mixer: ImageMixerState,
    settings: AppSettings,
    settings_view: SettingsView,
    hardware: HardwareProfile,
    hardware_rx: Option<mpsc::Receiver<HardwareProfile>>,
    resource_guard: ResourceGuard,
    theme_initialized: bool,
}

impl Default for ForgeApp {
    fn default() -> Self {
        let settings = AppSettings::load();
        let resource_guard = ResourceGuard::new(&settings);
        let gate = Arc::clone(&resource_guard.gate);

        let mut video_compressor = VideoCompressorState::default();
        video_compressor.set_auto_pause_gate(Arc::clone(&gate));

        let mut video_upscaler = VideoUpscalerState::default();
        video_upscaler.set_auto_pause_gate(Arc::clone(&gate));

        let mut image_mixer = ImageMixerState::default();
        image_mixer.set_auto_pause_gate(gate);

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = resume::cleanup_stale_forge_temp_dirs(3600, false);
            let profile = detect_hardware_profile();
            let _ = tx.send(profile);
        });

        Self {
            page: ActivePage::Hub,
            hub: HubState::default(),
            video_compressor,
            video_upscaler,
            image_mixer,
            settings,
            settings_view: SettingsView::default(),
            hardware: HardwareProfile::default(),
            hardware_rx: Some(rx),
            resource_guard,
            theme_initialized: false,
        }
    }
}

impl ForgeApp {
    fn apply_auto_pause_directive(&mut self, directive: AutoPauseDirective) {
        match directive {
            AutoPauseDirective::StopCheckpointForRam => {
                if self.video_upscaler.is_running {
                    self.video_upscaler.trigger_auto_checkpoint_pause();
                    self.resource_guard.auto_paused_upscaler = true;
                }
                if self.video_compressor.is_running {
                    self.video_compressor.trigger_auto_checkpoint_pause();
                    self.resource_guard.auto_paused_compressor = true;
                }
            }
            AutoPauseDirective::ResumeCheckpoints => {
                if self.resource_guard.auto_paused_upscaler {
                    self.video_upscaler
                        .resume_from_auto_pause(&self.settings, &self.hardware);
                }
                if self.resource_guard.auto_paused_compressor {
                    self.video_compressor.resume_from_auto_pause(&self.settings);
                }
                self.resource_guard.clear_checkpoint_resume_flags();
            }
            AutoPauseDirective::SuspendModules
            | AutoPauseDirective::ResumeSuspended
            | AutoPauseDirective::None => {}
        }
    }

    fn render_auto_pause_banner(&mut self, ui: &mut egui::Ui) {
        let mut clicked_resume = false;
        let mut clicked_settings = false;

        match &self.resource_guard.status {
            AutoPauseStatus::OverloadPending {
                reason,
                secs_remaining,
            } => {
                let any_running = self.video_compressor.is_running
                    || self.video_upscaler.is_running
                    || self.image_mixer.gen_is_running;
                if !any_running {
                    return;
                }
                egui::Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(245, 178, 64, 24))
                    .stroke(Stroke::new(1.0_f32, Palette::WARNING))
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "⚡ Charge externe élevée ({}) — pause automatique dans {}s",
                                    reason, secs_remaining
                                ))
                                .size(12.0)
                                .strong()
                                .color(Palette::WARNING),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if AnimatedButton::subtle("⚙ Options").show(ui).clicked() {
                                        clicked_settings = true;
                                    }
                                    if AnimatedButton::subtle("Ignorer").show(ui).clicked() {
                                        clicked_resume = true;
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(8.0);
            }
            AutoPauseStatus::PausedSuspended {
                reason,
                resume_countdown_secs,
            } => {
                egui::Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(245, 178, 64, 28))
                    .stroke(Stroke::new(1.2_f32, Palette::WARNING))
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let tail = if let Some(s) = resume_countdown_secs {
                                format!("reprise auto dans {}s", s)
                            } else {
                                "en attente de libération des ressources".to_string()
                            };
                            ui.label(
                                RichText::new(format!(
                                    "⏸ Pause auto active ({}) • {}",
                                    reason, tail
                                ))
                                .size(12.0)
                                .strong()
                                .color(Palette::WARNING),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if AnimatedButton::subtle("⚙ Options").show(ui).clicked() {
                                        clicked_settings = true;
                                    }
                                    if AnimatedButton::primary("▶ Reprendre maintenant")
                                        .show(ui)
                                        .clicked()
                                    {
                                        clicked_resume = true;
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(8.0);
            }
            AutoPauseStatus::PausedCheckpoint {
                reason,
                resume_countdown_secs,
            } => {
                egui::Frame::none()
                    .fill(Palette::DANGER_SOFT)
                    .stroke(Stroke::new(1.2_f32, Palette::DANGER))
                    .rounding(Rounding::same(6.0))
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let tail = if let Some(s) = resume_countdown_secs {
                                format!("reprise auto dans {}s", s)
                            } else {
                                "segments sauvegardés sur disque • attente de RAM libre"
                                    .to_string()
                            };
                            ui.label(
                                RichText::new(format!(
                                    "🛡 Pause auto RAM ({}) • {}",
                                    reason, tail
                                ))
                                .size(12.0)
                                .strong()
                                .color(Palette::DANGER),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if AnimatedButton::subtle("⚙ Options").show(ui).clicked() {
                                        clicked_settings = true;
                                    }
                                    if AnimatedButton::primary("▶ Reprendre maintenant")
                                        .show(ui)
                                        .clicked()
                                    {
                                        clicked_resume = true;
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(8.0);
            }
            AutoPauseStatus::Normal | AutoPauseStatus::Snoozed { .. } => {}
        }

        if clicked_resume {
            let dir = self.resource_guard.manual_resume_override();
            self.apply_auto_pause_directive(dir);
        }
        if clicked_settings {
            self.settings_view.invalidate_cache_stats();
            self.page = ActivePage::Settings;
        }
    }
}

impl eframe::App for ForgeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_initialized {
            apply_theme(ctx, self.settings.theme_mode);
            self.theme_initialized = true;
        }

        if let Some(rx) = &self.hardware_rx {
            if let Ok(hw) = rx.try_recv() {
                self.hardware = hw;
                self.hardware_rx = None;
            }
        }

        self.video_compressor.poll_events(ctx, &self.settings);
        self.video_upscaler.poll_events(ctx, &self.settings);
        self.image_mixer.poll_background_events(ctx);

        if self.resource_guard.auto_paused_upscaler
            && !self.video_upscaler.is_running
            && !self.video_upscaler.has_resumable_items()
        {
            self.resource_guard.auto_paused_upscaler = false;
        }
        if self.resource_guard.auto_paused_compressor
            && !self.video_compressor.is_running
            && !self.video_compressor.has_resumable_items()
        {
            self.resource_guard.auto_paused_compressor = false;
        }
        if !self.resource_guard.auto_paused_upscaler
            && !self.resource_guard.auto_paused_compressor
            && matches!(
                self.resource_guard.status,
                AutoPauseStatus::PausedCheckpoint { .. }
            )
        {
            self.resource_guard.clear_checkpoint_resume_flags();
        }

        let any_running = self.video_compressor.is_running
            || self.video_upscaler.is_running
            || self.image_mixer.gen_is_running;
        let directive = self.resource_guard.tick(
            &self.settings,
            any_running,
            self.page == ActivePage::Settings,
        );
        self.apply_auto_pause_directive(directive);

        if any_running
            || self.resource_guard.is_auto_paused()
            || matches!(
                self.resource_guard.status,
                AutoPauseStatus::OverloadPending { .. }
            )
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        } else if self.page == ActivePage::Settings && self.settings.auto_pause_enabled {
            ctx.request_repaint_after(std::time::Duration::from_millis(900));
        }

        let colors = theme::ThemeColors::for_mode(self.settings.theme_mode);

        // Barre latérale gauche modernisée
        egui::SidePanel::left("clean_sidebar")
            .exact_width(224.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(colors.bg_sidebar)
                    .stroke(Stroke::new(1.0_f32, colors.border))
                    .inner_margin(Margin::same(12.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("⚡ Forge Hub")
                            .size(16.0)
                            .strong()
                            .color(Palette::TEXT_PRIMARY),
                    );
                });
                ui.label(
                    RichText::new("Suite média native Rust")
                        .size(11.0)
                        .color(Palette::TEXT_MUTED),
                );

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);

                // Navigation principale avec badges de rendu en direct
                if sidebar_item(ui, "⊞  Accueil", self.page == ActivePage::Hub, None) {
                    self.page = ActivePage::Hub;
                }

                let up_badge = if self.video_upscaler.is_running {
                    Some(format!(
                        "{:.0}%",
                        self.video_upscaler.overall_progress() * 100.0
                    ))
                } else if self.video_upscaler.has_resumable_items() {
                    Some("⏸".to_string())
                } else {
                    None
                };
                if sidebar_item(
                    ui,
                    "✨  Amélioration vidéo",
                    self.page == ActivePage::VideoUpscaler,
                    up_badge.as_deref(),
                ) {
                    self.page = ActivePage::VideoUpscaler;
                }

                let comp_badge = if self.video_compressor.is_running {
                    Some(format!(
                        "{:.0}%",
                        self.video_compressor.overall_progress() * 100.0
                    ))
                } else if self.video_compressor.has_resumable_items() {
                    Some("⏸".to_string())
                } else {
                    None
                };
                if sidebar_item(
                    ui,
                    "🗜  Réduction vidéo",
                    self.page == ActivePage::VideoCompressor,
                    comp_badge.as_deref(),
                ) {
                    self.page = ActivePage::VideoCompressor;
                }

                if sidebar_item(
                    ui,
                    "🎨  Mixeur d'images",
                    self.page == ActivePage::ImageMixer,
                    None,
                ) {
                    self.page = ActivePage::ImageMixer;
                }

                // Section basse : Paramètres, Dossier sortie & Carte Matériel Auto
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    if sidebar_item(
                        ui,
                        "⚙  Paramètres",
                        self.page == ActivePage::Settings,
                        None,
                    ) {
                        self.settings_view.invalidate_cache_stats();
                        self.page = ActivePage::Settings;
                    }

                    ui.add_space(4.0);

                    if AnimatedButton::subtle("📂 Dossier sortie")
                        .min_size(egui::vec2(ui.available_width(), 26.0))
                        .show(ui)
                        .clicked()
                    {
                        let dir = std::path::PathBuf::from(&self.settings.output_dir);
                        let _ = std::fs::create_dir_all(&dir);
                        #[cfg(windows)]
                        {
                            let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                        }
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Carte Matériel en direct
                    let hw_card = egui::Frame::none()
                        .fill(Palette::BG_SURFACE)
                        .stroke(Stroke::new(1.0_f32, Palette::BORDER))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::symmetric(9.0, 7.0))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (dot_col, badge_suffix) =
                                    if self.resource_guard.is_auto_paused() {
                                        (Palette::WARNING, " • ⏸ Auto")
                                    } else {
                                        (Palette::SUCCESS, "")
                                    };
                                ui.label(RichText::new("●").size(10.0).color(dot_col));
                                ui.label(
                                    RichText::new(format!(
                                        "{} ({}){}",
                                        self.hardware.tier.short_badge(),
                                        self.settings.performance_mode.short_label(),
                                        badge_suffix
                                    ))
                                    .size(11.0)
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                                );
                            });
                            ui.label(
                                RichText::new(self.hardware.compact_summary())
                                    .size(10.5)
                                    .color(Palette::TEXT_MUTED),
                            );
                            if self.settings.auto_pause_enabled
                                && self.resource_guard.snapshot.sampled_once
                            {
                                let snap = &self.resource_guard.snapshot;
                                ui.label(
                                    RichText::new(format!(
                                        "Ext: CPU {:.0}% • RAM {:.0}%{}",
                                        snap.external_cpu_pct,
                                        snap.total_ram_pct,
                                        if snap.gpu_supported {
                                            format!(" • GPU {:.0}%", snap.external_gpu_pct)
                                        } else {
                                            String::new()
                                        }
                                    ))
                                    .size(10.0)
                                    .color(if self.resource_guard.is_auto_paused() {
                                        Palette::WARNING
                                    } else {
                                        Palette::TEXT_MUTED
                                    }),
                                );
                            }
                        });
                    if hw_card
                        .response
                        .interact(egui::Sense::click())
                        .clicked()
                    {
                        self.settings_view.invalidate_cache_stats();
                        self.page = ActivePage::Settings;
                    }
                });
            });

        // Contenu central
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(Palette::BG_BASE)
                    .inner_margin(Margin::same(18.0)),
            )
            .show(ctx, |ui| {
                self.render_auto_pause_banner(ui);
                match self.page {
                    ActivePage::Hub => match self.hub.show(
                        ui,
                        &mut self.settings,
                        &self.hardware,
                        (
                            self.video_upscaler.resumable_count(),
                            self.video_compressor.resumable_count(),
                        ),
                    ) {
                        HubAction::OpenModule(ModuleId::VideoCompressor) => {
                            self.page = ActivePage::VideoCompressor;
                        }
                        HubAction::OpenModule(ModuleId::VideoUpscaler) => {
                            self.page = ActivePage::VideoUpscaler;
                        }
                        HubAction::OpenModule(ModuleId::EmojiKitchen) => {
                            self.page = ActivePage::ImageMixer;
                        }
                        HubAction::OpenSettings => {
                            self.settings_view.invalidate_cache_stats();
                            self.page = ActivePage::Settings;
                        }
                        _ => {}
                    },
                    ActivePage::VideoCompressor => {
                        self.video_compressor
                            .show(ui, &self.settings, &self.hardware);
                    }
                    ActivePage::VideoUpscaler => {
                        self.video_upscaler
                            .show(ui, &self.settings, &self.hardware);
                    }
                    ActivePage::ImageMixer => {
                        self.image_mixer.show(ui, &self.settings);
                    }
                    ActivePage::Settings => {
                        let old_ffmpeg = self.settings.resolve_ffmpeg();
                        let old_esrgan = self.settings.resolve_realesrgan();
                        let old_rife = self.settings.resolve_rife();
                        let old_output_dir = self.settings.output_dir.clone();
                        let is_busy = self.video_upscaler.is_running
                            || self.video_compressor.is_running
                            || self.image_mixer.gen_is_running;
                        let outcome = self.settings_view.show(
                            ui,
                            &mut self.settings,
                            &self.hardware,
                            &self.resource_guard.snapshot,
                            is_busy,
                        );
                        if outcome.theme_changed {
                            apply_theme(ctx, self.settings.theme_mode);
                        }
                        if outcome.checkpoints_changed || self.settings.output_dir != old_output_dir
                        {
                            let out_dir = std::path::PathBuf::from(&self.settings.output_dir);
                            self.video_upscaler.refresh_checkpoints(&out_dir);
                            self.video_compressor.refresh_checkpoints(&out_dir);
                        }
                        let ffmpeg_changed = self.settings.resolve_ffmpeg() != old_ffmpeg;
                        let esrgan_changed = self.settings.resolve_realesrgan() != old_esrgan;
                        let rife_changed = self.settings.resolve_rife() != old_rife;
                        if ffmpeg_changed {
                            self.video_compressor
                                .refresh_encoders(&self.settings.resolve_ffmpeg());
                        }
                        if ffmpeg_changed || esrgan_changed || rife_changed {
                            self.video_upscaler.refresh_capabilities(&self.settings);
                        }
                    }
                }
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.resource_guard.shutdown();
        self.video_upscaler.shutdown_for_exit(&self.settings);
        self.video_compressor.shutdown_for_exit(&self.settings);
    }
}

fn sidebar_item(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    live_badge: Option<&str>,
) -> bool {
    let padding = egui::vec2(10.0, 7.0);
    let wrap_width = ui.available_width();
    let text = WidgetText::from(label).into_galley(ui, None, wrap_width, egui::TextStyle::Button);
    let size = egui::vec2(ui.available_width(), text.size().y + padding.y * 2.0);

    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());

    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let hover_anim =
        ui.ctx()
            .animate_bool_with_time(response.id, response.hovered() && !active, 0.12);

    let idle_bg = if active {
        Palette::BG_ELEVATED
    } else {
        Color32::TRANSPARENT
    };
    let bg = ui_ext::lerp_color(idle_bg, Palette::BG_ELEVATED, hover_anim);

    let idle_fg = if active {
        Palette::TEXT_PRIMARY
    } else {
        Palette::TEXT_SECONDARY
    };
    let fg = ui_ext::lerp_color(idle_fg, Palette::TEXT_PRIMARY, hover_anim);

    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect(rect, Rounding::same(5.0), bg, Stroke::NONE);
        if active {
            let accent_bar = egui::Rect::from_min_max(
                egui::pos2(rect.min.x + 1.0, rect.min.y + 5.0),
                egui::pos2(rect.min.x + 4.0, rect.max.y - 5.0),
            );
            ui.painter()
                .rect_filled(accent_bar, Rounding::same(2.0), Palette::ACCENT);
        }
        let text_pos = ui
            .layout()
            .align_size_within_rect(text.size(), rect.shrink2(padding))
            .min;
        ui.painter().galley(text_pos, text, fg);

        if let Some(badge) = live_badge {
            let badge_rect = egui::Rect::from_min_max(
                egui::pos2(rect.max.x - 42.0, rect.min.y + 6.0),
                egui::pos2(rect.max.x - 6.0, rect.max.y - 6.0),
            );
            ui.painter()
                .rect_filled(badge_rect, Rounding::same(4.0), Palette::ACCENT_SOFT);
            ui.painter().text(
                badge_rect.center(),
                egui::Align2::CENTER_CENTER,
                badge,
                egui::FontId::proportional(10.0),
                Palette::ACCENT,
            );
        }
    }

    response.clicked()
}

fn main() {
    let _ = std::fs::write("log_run.txt", "main started\n");
    std::panic::set_hook(Box::new(|info| {
        let _ = std::fs::write("panic.txt", format!("{:#?}", info));
    }));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Forge Hub")
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([840.0, 560.0]),
        ..Default::default()
    };

    let res = eframe::run_native(
        "Forge Hub",
        options,
        Box::new(|_cc| {
            let _ = std::fs::write("log_app.txt", "app created\n");
            Ok(Box::new(ForgeApp::default()))
        }),
    );
    let _ = std::fs::write("log_exit.txt", format!("{:?}", res));
}
