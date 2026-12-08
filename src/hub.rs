use crate::hardware::HardwareProfile;
use crate::settings::AppSettings;
use crate::theme::{card_frame, status_tag, Palette};
use crate::ui_ext::AnimatedButton;
use egui::{Color32, CursorIcon, RichText, Stroke};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Category {
    All,
    Favorites,
    Video,
    Images,
    System,
    FilesWeb,
}

impl Category {
    pub fn label(&self) -> &'static str {
        match self {
            Category::All => "Tous",
            Category::Favorites => "Favoris",
            Category::Video => "Vidéo & Audio",
            Category::Images => "Images & IA",
            Category::System => "Système & Réseau",
            Category::FilesWeb => "Fichiers & Outils",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModuleId {
    VideoCompressor,
    VideoUpscaler,
    VideoConverter,
    FrameExtractor,
    ImageToVideo,
    ImageConverter,
    BgRemover,
    ShapeDetector,
    EmojiKitchen,
    ElementExtractor,
    FileArchiver,
    WifiAnalyzer,
    SystemInfo,
    DiskHealth,
    WebDownloader,
}

impl ModuleId {
    pub fn as_str(&self) -> &'static str {
        match self {
            ModuleId::VideoCompressor => "video_compressor",
            ModuleId::VideoUpscaler => "video_upscaler",
            ModuleId::VideoConverter => "video_converter",
            ModuleId::FrameExtractor => "frame_extractor",
            ModuleId::ImageToVideo => "image_to_video",
            ModuleId::ImageConverter => "image_converter",
            ModuleId::BgRemover => "bg_remover",
            ModuleId::ShapeDetector => "shape_detector",
            ModuleId::EmojiKitchen => "emoji_kitchen",
            ModuleId::ElementExtractor => "element_extractor",
            ModuleId::FileArchiver => "file_archiver",
            ModuleId::WifiAnalyzer => "wifi_analyzer",
            ModuleId::SystemInfo => "system_info",
            ModuleId::DiskHealth => "disk_health",
            ModuleId::WebDownloader => "web_downloader",
        }
    }
}

pub struct ModuleDef {
    pub id: ModuleId,
    pub icon: &'static str,
    pub title: &'static str,
    pub category: Category,
    pub description: &'static str,
    pub highlights: &'static [&'static str],
    pub is_ready: bool,
}

pub fn all_modules() -> Vec<ModuleDef> {
    vec![
        ModuleDef {
            id: ModuleId::VideoUpscaler,
            icon: "✨",
            title: "Amélioration vidéo",
            category: Category::Video,
            description: "Upscaling 720p→1440p/4K (FSRCNNX-16, AMD VSR, FSR, Real-ESRGAN) et Frame Generation 30→60/120 FPS (RIFE).",
            highlights: &["GPU Vulkan/AMF", "RIFE 60/120 FPS", "Loupe 1:1"],
            is_ready: true,
        },
        ModuleDef {
            id: ModuleId::VideoCompressor,
            icon: "🗜",
            title: "Réduction vidéo",
            category: Category::Video,
            description: "Réduit précisément le poids des vidéos par taille cible (Mo) ou qualité CRF avec comparateur HD.",
            highlights: &["Discord / WhatsApp", "Double passe", "GPU AMF/NVENC"],
            is_ready: true,
        },
        ModuleDef {
            id: ModuleId::EmojiKitchen,
            icon: "🎨",
            title: "Mixeur d'images",
            category: Category::Images,
            description: "Fusion et composition créative d'illustrations, autocollants et textures en local.",
            highlights: &["Composition", "Export PNG/WebP"],
            is_ready: true,
        },
        ModuleDef {
            id: ModuleId::VideoConverter,
            icon: "🔁",
            title: "Convertisseur vidéo",
            category: Category::Video,
            description: "Conversion MP4, MKV, WebM, MOV, GIF et extraction audio.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::FrameExtractor,
            icon: "🎞",
            title: "Extraction de frames",
            category: Category::Video,
            description: "Découpe une vidéo en séquences d'images (PNG, JPG, WebP).",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::ImageToVideo,
            icon: "🎬",
            title: "Images vers vidéo",
            category: Category::Video,
            description: "Assemble une suite d'images en vidéo fluide ou diaporama.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::ImageConverter,
            icon: "🖼",
            title: "Convertisseur d'images",
            category: Category::Images,
            description: "Conversion et redimensionnement par lot (PNG, JPG, WebP, ICO).",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::BgRemover,
            icon: "✂",
            title: "Détourage automatique",
            category: Category::Images,
            description: "Suppression du fond d'une image en local.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::ShapeDetector,
            icon: "📐",
            title: "Détection de contours",
            category: Category::Images,
            description: "Extraction de silhouettes, formes géométriques et traits.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::ElementExtractor,
            icon: "🧩",
            title: "Séparation d'éléments",
            category: Category::Images,
            description: "Isole des zones ou couleurs pour exporter des calques.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::FileArchiver,
            icon: "📦",
            title: "Compression de fichiers",
            category: Category::FilesWeb,
            description: "Archivage et extraction de dossiers (7z, Zip, Tar).",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::WebDownloader,
            icon: "⬇",
            title: "Téléchargement média",
            category: Category::FilesWeb,
            description: "Récupération de contenus multimédia en ligne.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::WifiAnalyzer,
            icon: "📶",
            title: "Analyseur Wi-Fi",
            category: Category::System,
            description: "État de la connexion, qualité du signal et latence.",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::SystemInfo,
            icon: "💻",
            title: "Informations système",
            category: Category::System,
            description: "Aperçu sobre de la configuration matérielle (CPU, RAM, GPU).",
            highlights: &[],
            is_ready: false,
        },
        ModuleDef {
            id: ModuleId::DiskHealth,
            icon: "💾",
            title: "État des disques",
            category: Category::System,
            description: "Informations S.M.A.R.T. et test de vitesse de lecture/écriture.",
            highlights: &[],
            is_ready: false,
        },
    ]
}

pub enum HubAction {
    None,
    OpenModule(ModuleId),
    OpenSettings,
}

pub struct HubState {
    pub search: String,
    pub selected_category: Category,
    modules: Vec<ModuleDef>,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            search: String::new(),
            selected_category: Category::All,
            modules: all_modules(),
        }
    }
}

impl HubState {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut AppSettings,
        hw: &HardwareProfile,
        resumable_counts: (usize, usize),
    ) -> HubAction {
        let mut action = HubAction::None;

        // Entête
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Accueil • Forge Hub")
                    .size(20.0)
                    .strong()
                    .color(Palette::TEXT_PRIMARY),
            );
            let ready_cnt = self.modules.iter().filter(|m| m.is_ready).count();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                status_tag(
                    ui,
                    &format!("{} outils actifs", ready_cnt),
                    Palette::SUCCESS,
                    Palette::SUCCESS_SOFT,
                );
            });
        });

        ui.add_space(8.0);

        // Bannière Matériel Auto-Calibré
        let tuning = hw.compute_tuning(settings.performance_mode);
        card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("⚡ Calibrage matériel automatique")
                                .size(13.5)
                                .strong()
                                .color(Palette::TEXT_PRIMARY),
                        );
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
                    });
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!(
                            "{}  •  {} ({}C/{}T)  •  {:.0} Go RAM  →  Pipeline parallèle {}T, lots {} img",
                            hw.gpu_name,
                            hw.cpu_name,
                            hw.cpu_cores,
                            hw.cpu_threads,
                            hw.ram_total_gb.round(),
                            tuning.io_threads,
                            tuning.rife_batch_step
                        ))
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if AnimatedButton::subtle("⚙ Ajuster performances")
                        .show(ui)
                        .clicked()
                    {
                        action = HubAction::OpenSettings;
                    }
                });
            });
        });

        ui.add_space(8.0);

        if resumable_counts.0 > 0 || resumable_counts.1 > 0 {
            card_frame()
                .stroke(Stroke::new(1.0_f32, Palette::WARNING))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("⏸ Rendus interrompus prêts à reprendre")
                                    .size(13.0)
                                    .strong()
                                    .color(Palette::WARNING),
                            );
                            ui.label(
                                RichText::new(
                                    "Des segments déjà encodés ont été sauvegardés : reprenez sans tout recommencer.",
                                )
                                .size(11.5)
                                .color(Palette::TEXT_SECONDARY),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if resumable_counts.1 > 0
                                && AnimatedButton::primary(format!(
                                    "🗜 Réduction ({})",
                                    resumable_counts.1
                                ))
                                .show(ui)
                                .clicked()
                            {
                                action = HubAction::OpenModule(ModuleId::VideoCompressor);
                            }
                            if resumable_counts.0 > 0
                                && AnimatedButton::primary(format!(
                                    "✨ Amélioration ({})",
                                    resumable_counts.0
                                ))
                                .show(ui)
                                .clicked()
                            {
                                action = HubAction::OpenModule(ModuleId::VideoUpscaler);
                            }
                        });
                    });
                });
            ui.add_space(8.0);
        }

        // Barre de recherche & catégories
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(210.0)
                    .hint_text("Rechercher un outil..."),
            );

            ui.add_space(4.0);

            let categories = [
                Category::All,
                Category::Favorites,
                Category::Video,
                Category::Images,
                Category::FilesWeb,
                Category::System,
            ];

            for cat in categories {
                let selected = self.selected_category == cat;
                let idle_bg = if selected {
                    Palette::BG_ELEVATED
                } else {
                    Color32::TRANSPARENT
                };
                let idle_text = if selected {
                    Palette::TEXT_PRIMARY
                } else {
                    Palette::TEXT_SECONDARY
                };
                let label = match cat {
                    Category::Favorites => format!("★ Favoris ({})", settings.favorites.len()),
                    _ => cat.label().to_string(),
                };

                let btn = AnimatedButton::new(label)
                    .bg(idle_bg, Palette::BG_ELEVATED)
                    .text_color(idle_text, Palette::TEXT_PRIMARY)
                    .stroke(if selected {
                        Stroke::new(1.0_f32, Palette::ACCENT)
                    } else {
                        Stroke::NONE
                    })
                    .show(ui);

                if btn.clicked() {
                    self.selected_category = cat;
                }
            }
        });

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);

        // Filtrage
        let query = self.search.trim().to_lowercase();
        let filtered: Vec<&ModuleDef> = self
            .modules
            .iter()
            .filter(|m| {
                let matches_cat = match self.selected_category {
                    Category::All => true,
                    Category::Favorites => settings.is_favorite(m.id.as_str()),
                    cat => m.category == cat,
                };
                matches_cat
                    && (query.is_empty()
                        || m.title.to_lowercase().contains(&query)
                        || m.description.to_lowercase().contains(&query))
            })
            .collect();

        let ready_modules: Vec<&ModuleDef> =
            filtered.iter().copied().filter(|m| m.is_ready).collect();
        let upcoming_modules: Vec<&ModuleDef> =
            filtered.iter().copied().filter(|m| !m.is_ready).collect();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let avail_w = ui.available_width();
                let cols = if avail_w >= 820.0 {
                    3
                } else if avail_w >= 520.0 {
                    2
                } else {
                    1
                };
                let spacing = 10.0;
                let card_w = (avail_w - spacing * (cols as f32 - 1.0)) / cols as f32;

                if !ready_modules.is_empty() {
                    ui.label(
                        RichText::new("Outils disponibles")
                            .size(13.0)
                            .strong()
                            .color(Palette::TEXT_SECONDARY),
                    );
                    ui.add_space(6.0);

                    for chunk in ready_modules.chunks(cols) {
                        ui.horizontal_top(|ui| {
                            for (idx, module) in chunk.iter().enumerate() {
                                if idx > 0 {
                                    ui.add_space(spacing);
                                }
                                ui.allocate_ui_with_layout(
                                    egui::vec2(card_w, 138.0),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        let has_resume = match module.id {
                                            ModuleId::VideoUpscaler => resumable_counts.0 > 0,
                                            ModuleId::VideoCompressor => resumable_counts.1 > 0,
                                            _ => false,
                                        };
                                        if Self::render_module_card(
                                            ui, module, card_w, settings, has_resume,
                                        ) {
                                            action = HubAction::OpenModule(module.id);
                                        }
                                    },
                                );
                            }
                        });
                        ui.add_space(spacing);
                    }
                }

                if !upcoming_modules.is_empty() {
                    ui.add_space(8.0);
                    let default_open = ready_modules.is_empty() || !query.is_empty();
                    egui::CollapsingHeader::new(
                        RichText::new(format!(
                            "Feuille de route — Outils à venir ({})",
                            upcoming_modules.len()
                        ))
                        .size(12.5)
                        .color(Palette::TEXT_MUTED),
                    )
                    .default_open(default_open)
                    .show(ui, |ui| {
                        ui.add_space(6.0);
                        for chunk in upcoming_modules.chunks(cols) {
                            ui.horizontal_top(|ui| {
                                for (idx, module) in chunk.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(spacing);
                                    }
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(card_w, 96.0),
                                        egui::Layout::top_down(egui::Align::Min),
                                        |ui| {
                                            let _ = Self::render_module_card(
                                                ui, module, card_w, settings, false,
                                            );
                                        },
                                    );
                                }
                            });
                            ui.add_space(spacing);
                        }
                    });
                }

                if filtered.is_empty() {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        let msg = if self.selected_category == Category::Favorites {
                            "Aucun module en favori. Cliquez sur ★ pour en ajouter."
                        } else {
                            "Aucun module trouvé."
                        };
                        ui.label(RichText::new(msg).size(13.0).color(Palette::TEXT_MUTED));
                    });
                }
            });

        action
    }

    fn render_module_card(
        ui: &mut egui::Ui,
        module: &ModuleDef,
        width: f32,
        settings: &mut AppSettings,
        has_resume: bool,
    ) -> bool {
        let mut clicked = false;
        let is_fav = settings.is_favorite(module.id.as_str());
        let min_h = if module.is_ready { 110.0 } else { 72.0 };

        card_frame().show(ui, |ui| {
            ui.set_min_size(egui::vec2(width - 28.0, min_h));
            ui.set_max_size(egui::vec2(width - 28.0, min_h + 10.0));

            ui.horizontal(|ui| {
                let star_text = if is_fav { "★" } else { "☆" };
                let star_color = if is_fav {
                    Color32::from_rgb(250, 204, 21)
                } else {
                    Palette::TEXT_MUTED
                };

                let star_btn = ui.add(
                    egui::Button::new(RichText::new(star_text).size(14.5).color(star_color))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE),
                );
                if star_btn.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if star_btn.clicked() {
                    settings.toggle_favorite(module.id.as_str());
                }

                ui.label(
                    RichText::new(format!("{} {}", module.icon, module.title))
                        .size(14.0)
                        .strong()
                        .color(if module.is_ready {
                            Palette::TEXT_PRIMARY
                        } else {
                            Palette::TEXT_SECONDARY
                        }),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if module.is_ready {
                        status_tag(ui, "Prêt", Palette::SUCCESS, Palette::SUCCESS_SOFT);
                        if has_resume {
                            status_tag(
                                ui,
                                "⏸ Reprise",
                                Palette::WARNING,
                                Color32::from_rgb(52, 42, 16),
                            );
                        }
                    } else {
                        status_tag(ui, "Bientôt", Palette::TEXT_MUTED, Palette::BG_ELEVATED);
                    }
                });
            });

            ui.add_space(4.0);

            ui.label(
                RichText::new(module.description)
                    .size(11.5)
                    .color(Palette::TEXT_SECONDARY),
            );

            if module.is_ready {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    for tag in module.highlights {
                        status_tag(ui, tag, Palette::TEXT_SECONDARY, Palette::BG_ELEVATED);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if AnimatedButton::primary("Ouvrir")
                            .min_size(egui::vec2(72.0, 24.0))
                            .show(ui)
                            .clicked()
                        {
                            clicked = true;
                        }
                    });
                });
            }
        });

        clicked
    }
}
