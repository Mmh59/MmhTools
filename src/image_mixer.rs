use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Instant;

use egui::{Color32, Pos2, Rect, RichText, Stroke, Vec2};
use image::{Rgba, RgbaImage};

use crate::resource_guard::AutoPauseGate;
use crate::settings::AppSettings;
use crate::theme::{card_frame, status_tag, Palette};
use crate::ui_ext::AnimatedButton;

// ---------------------------------------------------------------------------
// Catalogue officiel d'emojis pour Emoji Kitchen
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmojiDef {
    pub char: &'static str,
    pub name: &'static str,
    pub code: &'static str,
    pub category: &'static str,
}

pub const EMOJI_CATALOG: &[EmojiDef] = &[
    // Smileys & Émotions
    EmojiDef { char: "😀", name: "Sourire", code: "u1f600", category: "Smileys" },
    EmojiDef { char: "😂", name: "Rire aux larmes", code: "u1f602", category: "Smileys" },
    EmojiDef { char: "🥰", name: "Amour", code: "u1f970", category: "Smileys" },
    EmojiDef { char: "😍", name: "Yeux coeurs", code: "u1f60d", category: "Smileys" },
    EmojiDef { char: "😎", name: "Lunettes soleil", code: "u1f60e", category: "Smileys" },
    EmojiDef { char: "🥳", name: "Fête", code: "u1f973", category: "Smileys" },
    EmojiDef { char: "🥺", name: "Suppliant", code: "u1f97a", category: "Smileys" },
    EmojiDef { char: "😭", name: "Pleurs", code: "u1f62d", category: "Smileys" },
    EmojiDef { char: "😱", name: "Effroi", code: "u1f631", category: "Smileys" },
    EmojiDef { char: "😡", name: "Colère", code: "u1f621", category: "Smileys" },
    EmojiDef { char: "🤯", name: "Explosif", code: "u1f92f", category: "Smileys" },
    EmojiDef { char: "🤢", name: "Nausée", code: "u1f922", category: "Smileys" },
    EmojiDef { char: "🤡", name: "Clown", code: "u1f921", category: "Smileys" },
    EmojiDef { char: "🤠", name: "Cowboy", code: "u1f920", category: "Smileys" },
    EmojiDef { char: "👻", name: "Fantôme", code: "u1f47b", category: "Smileys" },
    EmojiDef { char: "💀", name: "Crâne", code: "u1f480", category: "Smileys" },
    EmojiDef { char: "💩", name: "Caca", code: "u1f4a9", category: "Smileys" },
    EmojiDef { char: "👽", name: "Alien", code: "u1f47d", category: "Smileys" },
    EmojiDef { char: "🤖", name: "Robot", code: "u1f916", category: "Smileys" },
    // Animaux & Nature
    EmojiDef { char: "🐱", name: "Chat", code: "u1f431", category: "Animaux" },
    EmojiDef { char: "🐶", name: "Chien", code: "u1f436", category: "Animaux" },
    EmojiDef { char: "🐵", name: "Singe", code: "u1f435", category: "Animaux" },
    EmojiDef { char: "🦊", name: "Renard", code: "u1f98a", category: "Animaux" },
    EmojiDef { char: "🐻", name: "Ours", code: "u1f43b", category: "Animaux" },
    EmojiDef { char: "🐼", name: "Panda", code: "u1f43c", category: "Animaux" },
    EmojiDef { char: "🦁", name: "Lion", code: "u1f981", category: "Animaux" },
    EmojiDef { char: "🐸", name: "Grenouille", code: "u1f438", category: "Animaux" },
    EmojiDef { char: "🐰", name: "Lapin", code: "u1f430", category: "Animaux" },
    EmojiDef { char: "🦄", name: "Licorne", code: "u1f984", category: "Animaux" },
    EmojiDef { char: "🦉", name: "Chouette", code: "u1f989", category: "Animaux" },
    EmojiDef { char: "🦋", name: "Papillon", code: "u1f98b", category: "Animaux" },
    // Nourriture & Boissons
    EmojiDef { char: "🥑", name: "Avocat", code: "u1f951", category: "Nourriture" },
    EmojiDef { char: "🍕", name: "Pizza", code: "u1f355", category: "Nourriture" },
    EmojiDef { char: "🍔", name: "Burger", code: "u1f354", category: "Nourriture" },
    EmojiDef { char: "🍟", name: "Frites", code: "u1f35f", category: "Nourriture" },
    EmojiDef { char: "🍩", name: "Donut", code: "u1f369", category: "Nourriture" },
    EmojiDef { char: "🍦", name: "Glace", code: "u1f366", category: "Nourriture" },
    EmojiDef { char: "🍓", name: "Fraise", code: "u1f353", category: "Nourriture" },
    EmojiDef { char: "🌮", name: "Taco", code: "u1f32e", category: "Nourriture" },
    EmojiDef { char: "🍪", name: "Cookie", code: "u1f36a", category: "Nourriture" },
    EmojiDef { char: "☕", name: "Café chaud", code: "u2615", category: "Nourriture" },
    // Objets, Magie & Symboles
    EmojiDef { char: "🔥", name: "Flamme", code: "u1f525", category: "Objets" },
    EmojiDef { char: "✨", name: "Étincelles", code: "u2728", category: "Objets" },
    EmojiDef { char: "💖", name: "Coeur", code: "u1f496", category: "Objets" },
    EmojiDef { char: "⭐", name: "Étoile", code: "u2b50", category: "Objets" },
    EmojiDef { char: "🚀", name: "Fusée", code: "u1f680", category: "Objets" },
    EmojiDef { char: "💎", name: "Diamant", code: "u1f48e", category: "Objets" },
    EmojiDef { char: "👑", name: "Couronne", code: "u1f451", category: "Objets" },
    EmojiDef { char: "🌈", name: "Arc-en-ciel", code: "u1f308", category: "Objets" },
    EmojiDef { char: "⚡", name: "Éclair", code: "u26a1", category: "Objets" },
    EmojiDef { char: "💣", name: "Bombe", code: "u1f4a3", category: "Objets" },
    EmojiDef { char: "🎃", name: "Citrouille", code: "u1f383", category: "Objets" },
    EmojiDef { char: "🍄", name: "Champignon", code: "u1f344", category: "Objets" },
    EmojiDef { char: "🎈", name: "Ballon", code: "u1f388", category: "Objets" },
];

pub const GSTATIC_DATES: &[&str] = &[
    "20201001", "20210521", "20210831", "20211115",
    "20220110", "20220228", "20220506", "20220815",
    "20221101", "20230126", "20230301", "20230803",
    "20231113", "20240206", "20240520",
];

// ---------------------------------------------------------------------------
// Modes de fusion et réglages
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlendMode {
    Overlay,           // Superposition B sur A avec contrôles géométriques
    SplitVertical,     // Séparation verticale réglable avec slider
    SplitHorizontal,   // Séparation horizontale réglable avec slider
    DiptychHorizontal, // Diptyque côte-à-côte
    DiptychVertical,   // Diptyque haut / bas
    MaskSilhouette,    // Silhouette / Alpha de A masquant B
    AlphaBlend,        // Mélange / Crossfade
    Multiply,          // Produit
    Screen,            // Écran / Éclaircir
    OverlayMode,       // Incrustation Photoshop
    Difference,        // Différence
    Add,               // Addition
    Darken,            // Obscurcir
    Lighten,           // Éclaircir
}

impl BlendMode {
    pub fn label(&self) -> &'static str {
        match self {
            BlendMode::Overlay => "Superposition / Accessoire (B sur A)",
            BlendMode::SplitVertical => "Split Vertical réglable",
            BlendMode::SplitHorizontal => "Split Horizontal réglable",
            BlendMode::DiptychHorizontal => "Diptyque Horizontal (Côte-à-côte)",
            BlendMode::DiptychVertical => "Diptyque Vertical (Haut / Bas)",
            BlendMode::MaskSilhouette => "Masque de Forme (Forme A + Texture B)",
            BlendMode::AlphaBlend => "Mélange Alpha / Fondu progressif",
            BlendMode::Multiply => "Produit (Multiply)",
            BlendMode::Screen => "Écran (Screen)",
            BlendMode::OverlayMode => "Incrustation (Overlay)",
            BlendMode::Difference => "Différence (Difference)",
            BlendMode::Add => "Addition (Linear Dodge)",
            BlendMode::Darken => "Obscurcir (Darken)",
            BlendMode::Lighten => "Éclaircir (Lighten)",
        }
    }

    pub fn all() -> &'static [BlendMode] {
        &[
            BlendMode::Overlay,
            BlendMode::SplitVertical,
            BlendMode::SplitHorizontal,
            BlendMode::DiptychHorizontal,
            BlendMode::DiptychVertical,
            BlendMode::MaskSilhouette,
            BlendMode::AlphaBlend,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::OverlayMode,
            BlendMode::Difference,
            BlendMode::Add,
            BlendMode::Darken,
            BlendMode::Lighten,
        ]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExportFormat {
    Png,
    Jpeg,
    Webp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputResolution {
    MatchA,
    Square512,
    Square1024,
    Fhd1080p,
}

impl OutputResolution {
    pub fn label(&self) -> &'static str {
        match self {
            OutputResolution::MatchA => "Dimensions Image A (Original)",
            OutputResolution::Square512 => "Carré Sticker (512 × 512)",
            OutputResolution::Square1024 => "Carré Haute Réf (1024 × 1024)",
            OutputResolution::Fhd1080p => "Paysage 1080p (1920 × 1080)",
        }
    }
}

// ---------------------------------------------------------------------------
// Structure pour une image chargée
// ---------------------------------------------------------------------------
#[allow(dead_code)]
pub struct LoadedImage {
    pub name: String,
    pub path: Option<PathBuf>,
    pub dimensions: (u32, u32),
    pub image: RgbaImage,
    pub texture: Option<egui::TextureHandle>,
}

impl LoadedImage {
    pub fn from_image(name: String, path: Option<PathBuf>, img: RgbaImage) -> Self {
        let (w, h) = (img.width(), img.height());
        Self {
            name,
            path,
            dimensions: (w, h),
            image: img,
            texture: None,
        }
    }

    pub fn get_texture(&mut self, ctx: &egui::Context, id_str: &str) -> egui::TextureId {
        if self.texture.is_none() {
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [self.image.width() as usize, self.image.height() as usize],
                self.image.as_raw(),
            );
            let handle = ctx.load_texture(
                id_str,
                color_image,
                egui::TextureOptions::LINEAR,
            );
            self.texture = Some(handle);
        }
        self.texture.as_ref().unwrap().id()
    }
}

// ---------------------------------------------------------------------------
// Résultat de la recherche Emoji Kitchen & Fusion Générative IA
// ---------------------------------------------------------------------------
#[allow(dead_code)]
enum FetchKitchenResult {
    Success {
        e1: EmojiDef,
        e2: EmojiDef,
        image: RgbaImage,
        is_official: bool,
    },
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GenEngine {
    FrequencyMorph,     // Fusion Neurale Fréquentielle (Embarqué, instantané, 0 Mo à télécharger)
    StableDiffusionCpp, // Stable Diffusion Vulkan autonome local (GPU AMD Radeon)
    LocalWebUiApi,      // API WebUI / Automatic1111 / ComfyUI (localhost)
}

impl GenEngine {
    pub fn label(&self) -> &'static str {
        match self {
            GenEngine::FrequencyMorph => "⚡ Fusion Neurale Fréquentielle (Embarqué, 0 Mo)",
            GenEngine::StableDiffusionCpp => "🚀 Stable Diffusion Vulkan (GPU AMD Local)",
            GenEngine::LocalWebUiApi => "🌐 API WebUI / ComfyUI locale (localhost)",
        }
    }
}

enum GenResult {
    Success {
        image: RgbaImage,
        time_ms: f32,
        info: String,
    },
    Error(String),
}

// ---------------------------------------------------------------------------
// État principal du module ImageMixerState
// ---------------------------------------------------------------------------
pub struct ImageMixerState {
    // Navigation onglets
    pub active_tab: usize, // 0 = Studio Local, 1 = Fusion Générative IA, 2 = Emoji Kitchen

    // Studio : images A et B
    pub image_a: Option<LoadedImage>,
    pub image_b: Option<LoadedImage>,

    // Paramètres géométriques & position
    pub blend_mode: BlendMode,
    pub scale_pct: f32,       // 20% .. 300%
    pub pos_x: f32,           // -500 .. +500 px
    pub pos_y: f32,           // -500 .. +500 px
    pub rotation: f32,        // -180° .. +180°
    pub opacity: f32,         // 0.0 .. 1.0
    pub split_pos: f32,       // 0.05 .. 0.95
    pub show_split_line: bool,
    pub diptych_gap: u32,

    // Ajustements chromatiques
    pub brightness: f32,      // -1.0 .. +1.0
    pub contrast: f32,        // -1.0 .. +1.0
    pub saturation: f32,      // 0.0 .. 2.0
    pub grayscale: bool,
    pub invert: bool,

    // Résolution et format d'export
    pub output_res: OutputResolution,
    pub export_format: ExportFormat,

    // Résultat fusion
    pub result_image: Option<RgbaImage>,
    pub result_texture: Option<egui::TextureHandle>,
    pub needs_recompute: bool,
    pub last_render_time_ms: f32,
    pub status_banner: Option<(String, bool)>, // (message, is_error)

    // Fusion Générative IA
    pub gen_image_a: Option<LoadedImage>,
    pub gen_image_b: Option<LoadedImage>,
    pub gen_engine: GenEngine,
    pub gen_prompt: String,
    pub gen_neg_prompt: String,
    pub gen_balance: f32,   // 0.0 .. 1.0 (Balance A vs B)
    pub gen_denoising: f32, // 0.1 .. 1.0 (Force créative / métamorphose)
    pub gen_steps: u32,
    pub gen_seed: i64,
    pub gen_api_url: String,
    pub gen_is_running: bool,
    pub gen_status_text: String,
    pub gen_result_image: Option<RgbaImage>,
    pub gen_result_texture: Option<egui::TextureHandle>,
    pub gen_time_ms: f32,
    gen_rx: Option<Receiver<GenResult>>,
    auto_pause_gate: Arc<AutoPauseGate>,

    // Emoji Kitchen
    pub kitchen_e1: EmojiDef,
    pub kitchen_e2: EmojiDef,
    pub kitchen_filter: String,
    pub kitchen_category_filter: String,
    pub kitchen_result_image: Option<RgbaImage>,
    pub kitchen_result_texture: Option<egui::TextureHandle>,
    pub kitchen_is_official: bool,
    pub kitchen_is_fetching: bool,
    pub kitchen_status_text: String,
    kitchen_rx: Option<Receiver<FetchKitchenResult>>,
}

impl Default for ImageMixerState {
    fn default() -> Self {
        Self {
            active_tab: 0,
            image_a: None,
            image_b: None,
            blend_mode: BlendMode::Overlay,
            scale_pct: 100.0,
            pos_x: 0.0,
            pos_y: 0.0,
            rotation: 0.0,
            opacity: 1.0,
            split_pos: 0.50,
            show_split_line: true,
            diptych_gap: 6,

            brightness: 0.0,
            contrast: 0.0,
            saturation: 1.0,
            grayscale: false,
            invert: false,

            output_res: OutputResolution::Square512,
            export_format: ExportFormat::Png,

            result_image: None,
            result_texture: None,
            needs_recompute: false,
            last_render_time_ms: 0.0,
            status_banner: None,

            gen_image_a: None,
            gen_image_b: None,
            gen_engine: GenEngine::FrequencyMorph,
            gen_prompt: "fusion artistique détaillée, éclairage cinématique, rendu haute résolution".to_string(),
            gen_neg_prompt: "flou, déformé, mauvaise anatomie, basse qualité, artefacts".to_string(),
            gen_balance: 0.50,
            gen_denoising: 0.60,
            gen_steps: 12,
            gen_seed: -1,
            gen_api_url: "http://127.0.0.1:7860".to_string(),
            gen_is_running: false,
            gen_status_text: "Prêt. Choisissez deux images ou importez celles du Studio puis lancez la synthèse.".to_string(),
            gen_result_image: None,
            gen_result_texture: None,
            gen_time_ms: 0.0,
            gen_rx: None,
            auto_pause_gate: Arc::new(AutoPauseGate::new()),

            kitchen_e1: EMOJI_CATALOG[0],  // 😀
            kitchen_e2: EMOJI_CATALOG[19], // 🐱
            kitchen_filter: String::new(),
            kitchen_category_filter: "Tous".to_string(),
            kitchen_result_image: None,
            kitchen_result_texture: None,
            kitchen_is_official: false,
            kitchen_is_fetching: false,
            kitchen_status_text: "Choisissez 2 emojis ou cliquez sur Aléatoire pour tester un mashup.".to_string(),
            kitchen_rx: None,
        }
    }
}

impl ImageMixerState {
    pub fn set_auto_pause_gate(&mut self, gate: Arc<AutoPauseGate>) {
        self.auto_pause_gate = gate;
    }

    pub fn reset_transforms(&mut self) {
        self.scale_pct = 100.0;
        self.pos_x = 0.0;
        self.pos_y = 0.0;
        self.rotation = 0.0;
        self.opacity = 1.0;
        self.split_pos = 0.50;
        self.diptych_gap = 6;
        self.brightness = 0.0;
        self.contrast = 0.0;
        self.saturation = 1.0;
        self.grayscale = false;
        self.invert = false;
        self.needs_recompute = true;
    }

    pub fn swap_images(&mut self) {
        std::mem::swap(&mut self.image_a, &mut self.image_b);
        self.needs_recompute = true;
    }

    pub fn load_file_a(&mut self, path: PathBuf) {
        if let Ok(img) = image::open(&path) {
            let rgba = img.to_rgba8();
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            self.image_a = Some(LoadedImage::from_image(name, Some(path), rgba));
            self.needs_recompute = true;
            self.status_banner = None;
        } else {
            self.status_banner = Some(("Format d'image non reconnu ou illisible".into(), true));
        }
    }

    pub fn load_file_b(&mut self, path: PathBuf) {
        if let Ok(img) = image::open(&path) {
            let rgba = img.to_rgba8();
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            self.image_b = Some(LoadedImage::from_image(name, Some(path), rgba));
            self.needs_recompute = true;
            self.status_banner = None;
        } else {
            self.status_banner = Some(("Format d'image non reconnu ou illisible".into(), true));
        }
    }

    // Lance la recherche asynchrone du mashup Emoji Kitchen via curl.exe
    pub fn start_kitchen_fetch(&mut self) {
        if self.kitchen_is_fetching {
            return;
        }
        self.kitchen_is_fetching = true;
        self.kitchen_status_text = format!(
            "Recherche du mashup {} + {} sur les serveurs Google...",
            self.kitchen_e1.char, self.kitchen_e2.char
        );

        let (tx, rx) = channel();
        self.kitchen_rx = Some(rx);

        let e1 = self.kitchen_e1;
        let e2 = self.kitchen_e2;

        std::thread::spawn(move || {
            let res = Self::fetch_google_mashup_worker(e1, e2);
            let _ = tx.send(res);
        });
    }

    fn fetch_google_mashup_worker(e1: EmojiDef, e2: EmojiDef) -> FetchKitchenResult {
        let c1 = e1.code;
        let c2 = e2.code;
        let combos = [
            (c1, format!("{}_{}", c1, c2)),
            (c2, format!("{}_{}", c2, c1)),
        ];

        // Tentative sur les dates officielles Google
        for date in GSTATIC_DATES {
            for (folder, fname) in &combos {
                let url = format!(
                    "https://www.gstatic.com/android/keyboard/emojikitchen/{}/{}/{}.png",
                    date, folder, fname
                );

                // Exécute curl.exe pour vérifier si l'image existe
                let check_status = std::process::Command::new("curl.exe")
                    .args(["-s", "-f", "-I", "-m", "2", &url])
                    .output();

                if let Ok(out) = check_status {
                    if out.status.success() {
                        // Télécharge en mémoire avec curl.exe
                        let get_img = std::process::Command::new("curl.exe")
                            .args(["-s", "-f", "-m", "5", &url])
                            .output();

                        if let Ok(dl) = get_img {
                            if dl.status.success() && !dl.stdout.is_empty() {
                                if let Ok(parsed) = image::load_from_memory(&dl.stdout) {
                                    return FetchKitchenResult::Success {
                                        e1,
                                        e2,
                                        image: parsed.to_rgba8(),
                                        is_official: true,
                                    };
                                }
                            }
                        }
                    }
                }
            }
        }

        // Si aucun sticker officiel n'est disponible sur le CDN Google, génère un badge composite stylisé
        let fallback = Self::generate_fallback_mashup(e1, e2);
        FetchKitchenResult::Success {
            e1,
            e2,
            image: fallback,
            is_official: false,
        }
    }

    fn generate_fallback_mashup(_e1: EmojiDef, _e2: EmojiDef) -> RgbaImage {
        let size = 512;
        let mut img = RgbaImage::new(size, size);
        let center = size as f32 / 2.0;
        let radius = (size as f32 / 2.0) - 20.0;

        // Trace un disque dégradé chaleureux
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - center;
                let dy = y as f32 - center;
                let dist = (dx * dx + dy * dy).sqrt();

                if dist <= radius {
                    let factor = (dist / radius).clamp(0.0, 1.0);
                    // Dégradé jaune-doré / orange doux Emoji
                    let r = (255.0 * (1.0 - factor * 0.15)) as u8;
                    let g = (214.0 * (1.0 - factor * 0.35)) as u8;
                    let b = (90.0 * (1.0 - factor * 0.50)) as u8;
                    img.put_pixel(x, y, Rgba([r, g, b, 255]));
                } else if dist <= radius + 4.0 {
                    // Bordure douce
                    img.put_pixel(x, y, Rgba([220, 150, 20, 240]));
                }
            }
        }
        img
    }

    pub fn poll_background_events(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.kitchen_rx {
            if let Ok(res) = rx.try_recv() {
                self.kitchen_is_fetching = false;
                match res {
                    FetchKitchenResult::Success { e1, e2, image, is_official } => {
                        self.kitchen_is_official = is_official;
                        if is_official {
                            self.kitchen_status_text = format!(
                                "Sticker officiel Google trouvé pour {} + {} ! (PNG HD Transparent)",
                                e1.char, e2.char
                            );
                        } else {
                            self.kitchen_status_text = format!(
                                "Combinaison {} + {} non cataloguée chez Google : Mashup généré localement !",
                                e1.char, e2.char
                            );
                        }
                        // Charge la texture egui
                        let color_image = egui::ColorImage::from_rgba_unmultiplied(
                            [image.width() as usize, image.height() as usize],
                            image.as_raw(),
                        );
                        self.kitchen_result_texture = Some(ctx.load_texture(
                            "kitchen_result_tex",
                            color_image,
                            egui::TextureOptions::LINEAR,
                        ));
                        self.kitchen_result_image = Some(image);
                    }
                    FetchKitchenResult::Error(err) => {
                        self.kitchen_status_text = format!("Erreur lors de la récupération : {}", err);
                    }
                }
                self.kitchen_rx = None;
            }
        }

        if let Some(rx) = &self.gen_rx {
            if let Ok(res) = rx.try_recv() {
                self.gen_is_running = false;
                match res {
                    GenResult::Success { image, time_ms, info } => {
                        self.gen_time_ms = time_ms;
                        self.gen_status_text = info;
                        let color_image = egui::ColorImage::from_rgba_unmultiplied(
                            [image.width() as usize, image.height() as usize],
                            image.as_raw(),
                        );
                        self.gen_result_texture = Some(ctx.load_texture(
                            "gen_result_tex",
                            color_image,
                            egui::TextureOptions::LINEAR,
                        ));
                        self.gen_result_image = Some(image);
                    }
                    GenResult::Error(err) => {
                        self.gen_status_text = format!("Erreur IA : {}", err);
                    }
                }
                self.gen_rx = None;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Moteur de rendu de fusion haute performance en mémoire
    // -----------------------------------------------------------------------
    pub fn compute_fusion(&mut self, ctx: &egui::Context) {
        let (Some(img_a), Some(img_b)) = (&self.image_a, &self.image_b) else {
            if let Some(img_a) = &self.image_a {
                // Image A seule en prévisualisation
                let color_image = egui::ColorImage::from_rgba_unmultiplied(
                    [img_a.image.width() as usize, img_a.image.height() as usize],
                    img_a.image.as_raw(),
                );
                self.result_texture = Some(ctx.load_texture("mixer_preview", color_image, egui::TextureOptions::LINEAR));
                self.result_image = Some(img_a.image.clone());
            }
            self.needs_recompute = false;
            return;
        };

        let start = Instant::now();

        // Calcul des dimensions de la toile cible
        let (out_w, out_h) = match self.output_res {
            OutputResolution::MatchA => (img_a.image.width(), img_a.image.height()),
            OutputResolution::Square512 => (512, 512),
            OutputResolution::Square1024 => (1024, 1024),
            OutputResolution::Fhd1080p => (1920, 1080),
        };

        let out_w = out_w.max(64);
        let out_h = out_h.max(64);

        // Redimensionne proprement A et B à la toile de référence
        let base_a = image::imageops::resize(&img_a.image, out_w, out_h, image::imageops::FilterType::Triangle);
        let base_b = image::imageops::resize(&img_b.image, out_w, out_h, image::imageops::FilterType::Triangle);

        let mut output = match self.blend_mode {
            BlendMode::Overlay => {
                let mut comp = base_a.clone();
                // Échelle B
                let b_scale = (self.scale_pct / 100.0).max(0.1);
                let bw = ((out_w as f32 * b_scale) as u32).max(10);
                let bh = ((out_h as f32 * b_scale) as u32).max(10);
                let scaled_b = image::imageops::resize(&img_b.image, bw, bh, image::imageops::FilterType::Triangle);

                let center_x = (out_w as i32 - bw as i32) / 2 + self.pos_x as i32;
                let center_y = (out_h as i32 - bh as i32) / 2 + self.pos_y as i32;

                let rad = self.rotation.to_radians();
                let cos_r = rad.cos();
                let sin_r = rad.sin();

                // Rotation autour du centre de l'overlay B
                let half_bw = bw as f32 / 2.0;
                let half_bh = bh as f32 / 2.0;

                // Composite avec canal alpha et opacité
                for y in 0..out_h {
                    for x in 0..out_w {
                        let rel_x = x as f32 - (center_x as f32 + half_bw);
                        let rel_y = y as f32 - (center_y as f32 + half_bh);

                        // Rotation inverse
                        let src_x = cos_r * rel_x + sin_r * rel_y + half_bw;
                        let src_y = -sin_r * rel_x + cos_r * rel_y + half_bh;

                        if src_x >= 0.0 && src_x < bw as f32 && src_y >= 0.0 && src_y < bh as f32 {
                            let p_b = scaled_b.get_pixel(src_x as u32, src_y as u32);
                            let alpha_b = (p_b[3] as f32 / 255.0) * self.opacity;

                            if alpha_b > 0.001 {
                                let p_a = comp.get_pixel(x, y);
                                let alpha_a = p_a[3] as f32 / 255.0;

                                let out_alpha = alpha_b + alpha_a * (1.0 - alpha_b);
                                if out_alpha > 0.001 {
                                    let blend_ch = |cb: u8, ca: u8| -> u8 {
                                        let c = (cb as f32 * alpha_b + ca as f32 * alpha_a * (1.0 - alpha_b)) / out_alpha;
                                        c.clamp(0.0, 255.0) as u8
                                    };
                                    let r = blend_ch(p_b[0], p_a[0]);
                                    let g = blend_ch(p_b[1], p_a[1]);
                                    let b = blend_ch(p_b[2], p_a[2]);
                                    let a = (out_alpha * 255.0).clamp(0.0, 255.0) as u8;
                                    comp.put_pixel(x, y, Rgba([r, g, b, a]));
                                }
                            }
                        }
                    }
                }
                comp
            }

            BlendMode::SplitVertical => {
                let mut comp = RgbaImage::new(out_w, out_h);
                let split_x = (out_w as f32 * self.split_pos.clamp(0.05, 0.95)) as u32;

                for y in 0..out_h {
                    for x in 0..out_w {
                        if self.show_split_line && (x == split_x || x == split_x.saturating_sub(1)) {
                            // Ligne de coupe stylisée bleue
                            comp.put_pixel(x, y, Rgba([79, 142, 247, 255]));
                        } else if x < split_x {
                            comp.put_pixel(x, y, *base_a.get_pixel(x, y));
                        } else {
                            comp.put_pixel(x, y, *base_b.get_pixel(x, y));
                        }
                    }
                }
                comp
            }

            BlendMode::SplitHorizontal => {
                let mut comp = RgbaImage::new(out_w, out_h);
                let split_y = (out_h as f32 * self.split_pos.clamp(0.05, 0.95)) as u32;

                for y in 0..out_h {
                    for x in 0..out_w {
                        if self.show_split_line && (y == split_y || y == split_y.saturating_sub(1)) {
                            comp.put_pixel(x, y, Rgba([79, 142, 247, 255]));
                        } else if y < split_y {
                            comp.put_pixel(x, y, *base_a.get_pixel(x, y));
                        } else {
                            comp.put_pixel(x, y, *base_b.get_pixel(x, y));
                        }
                    }
                }
                comp
            }

            BlendMode::DiptychHorizontal => {
                let gap = self.diptych_gap;
                let half_w = (out_w.saturating_sub(gap)) / 2;
                let mut comp = RgbaImage::new(out_w, out_h);
                let resized_a = image::imageops::resize(&img_a.image, half_w, out_h, image::imageops::FilterType::Triangle);
                let resized_b = image::imageops::resize(&img_b.image, half_w, out_h, image::imageops::FilterType::Triangle);

                // Coller A à gauche
                for y in 0..out_h {
                    for x in 0..half_w {
                        comp.put_pixel(x, y, *resized_a.get_pixel(x, y));
                    }
                    // Bordure centrale
                    for g in 0..gap {
                        comp.put_pixel(half_w + g, y, Rgba([30, 32, 40, 255]));
                    }
                    // Coller B à droite
                    for x in 0..half_w {
                        comp.put_pixel(half_w + gap + x, y, *resized_b.get_pixel(x, y));
                    }
                }
                comp
            }

            BlendMode::DiptychVertical => {
                let gap = self.diptych_gap;
                let half_h = (out_h.saturating_sub(gap)) / 2;
                let mut comp = RgbaImage::new(out_w, out_h);
                let resized_a = image::imageops::resize(&img_a.image, out_w, half_h, image::imageops::FilterType::Triangle);
                let resized_b = image::imageops::resize(&img_b.image, out_w, half_h, image::imageops::FilterType::Triangle);

                for x in 0..out_w {
                    for y in 0..half_h {
                        comp.put_pixel(x, y, *resized_a.get_pixel(x, y));
                    }
                    for g in 0..gap {
                        comp.put_pixel(x, half_h + g, Rgba([30, 32, 40, 255]));
                    }
                    for y in 0..half_h {
                        comp.put_pixel(x, half_h + gap + y, *resized_b.get_pixel(x, y));
                    }
                }
                comp
            }

            BlendMode::MaskSilhouette => {
                let mut comp = RgbaImage::new(out_w, out_h);
                for y in 0..out_h {
                    for x in 0..out_w {
                        let pa = base_a.get_pixel(x, y);
                        let pb = base_b.get_pixel(x, y);
                        // Masque alpha de A appliqué aux couleurs de B
                        let alpha = ((pa[3] as f32 / 255.0) * (self.opacity)) * 255.0;
                        comp.put_pixel(x, y, Rgba([pb[0], pb[1], pb[2], alpha.clamp(0.0, 255.0) as u8]));
                    }
                }
                comp
            }

            BlendMode::AlphaBlend => {
                let mut comp = RgbaImage::new(out_w, out_h);
                let t = self.opacity.clamp(0.0, 1.0);
                for y in 0..out_h {
                    for x in 0..out_w {
                        let pa = base_a.get_pixel(x, y);
                        let pb = base_b.get_pixel(x, y);
                        let r = (pa[0] as f32 * (1.0 - t) + pb[0] as f32 * t) as u8;
                        let g = (pa[1] as f32 * (1.0 - t) + pb[1] as f32 * t) as u8;
                        let b = (pa[2] as f32 * (1.0 - t) + pb[2] as f32 * t) as u8;
                        let a = (pa[3] as f32 * (1.0 - t) + pb[3] as f32 * t) as u8;
                        comp.put_pixel(x, y, Rgba([r, g, b, a]));
                    }
                }
                comp
            }

            // Modes de fusion mathématiques / Photoshop
            BlendMode::Multiply
            | BlendMode::Screen
            | BlendMode::OverlayMode
            | BlendMode::Difference
            | BlendMode::Add
            | BlendMode::Darken
            | BlendMode::Lighten => {
                let mut comp = RgbaImage::new(out_w, out_h);
                let mode = self.blend_mode;
                let opac = self.opacity.clamp(0.0, 1.0);

                for y in 0..out_h {
                    for x in 0..out_w {
                        let pa = base_a.get_pixel(x, y);
                        let pb = base_b.get_pixel(x, y);

                        let ca = [pa[0] as f32 / 255.0, pa[1] as f32 / 255.0, pa[2] as f32 / 255.0];
                        let cb = [pb[0] as f32 / 255.0, pb[1] as f32 / 255.0, pb[2] as f32 / 255.0];

                        let blended = [0, 1, 2].map(|i| {
                            let val = match mode {
                                BlendMode::Multiply => ca[i] * cb[i],
                                BlendMode::Screen => 1.0 - (1.0 - ca[i]) * (1.0 - cb[i]),
                                BlendMode::OverlayMode => {
                                    if ca[i] < 0.5 {
                                        2.0 * ca[i] * cb[i]
                                    } else {
                                        1.0 - 2.0 * (1.0 - ca[i]) * (1.0 - cb[i])
                                    }
                                }
                                BlendMode::Difference => (ca[i] - cb[i]).abs(),
                                BlendMode::Add => (ca[i] + cb[i]).min(1.0),
                                BlendMode::Darken => ca[i].min(cb[i]),
                                BlendMode::Lighten => ca[i].max(cb[i]),
                                _ => ca[i],
                            };
                            // Interpolation avec l'opacité
                            let final_ch = ca[i] * (1.0 - opac) + val * opac;
                            (final_ch.clamp(0.0, 1.0) * 255.0) as u8
                        });

                        let alpha = (pa[3] as f32 * (1.0 - opac) + pb[3] as f32 * opac) as u8;
                        comp.put_pixel(x, y, Rgba([blended[0], blended[1], blended[2], alpha]));
                    }
                }
                comp
            }
        };

        // Applique les ajustements chromatiques (Luminosité, Contraste, Saturation, Niveaux de gris, Inversion)
        if self.brightness != 0.0
            || self.contrast != 0.0
            || self.saturation != 1.0
            || self.grayscale
            || self.invert
        {
            Self::apply_color_adjustments(
                &mut output,
                self.brightness,
                self.contrast,
                self.saturation,
                self.grayscale,
                self.invert,
            );
        }

        self.last_render_time_ms = start.elapsed().as_secs_f32() * 1000.0;

        // Mise à jour de la texture egui pour l'affichage en direct
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [output.width() as usize, output.height() as usize],
            output.as_raw(),
        );
        self.result_texture = Some(ctx.load_texture("mixer_preview", color_image, egui::TextureOptions::LINEAR));
        self.result_image = Some(output);
        self.needs_recompute = false;
    }

    fn apply_color_adjustments(
        img: &mut RgbaImage,
        brightness: f32,
        contrast: f32,
        saturation: f32,
        grayscale: bool,
        invert: bool,
    ) {
        let contrast_factor = if contrast >= 0.0 {
            1.0 + contrast * 2.0
        } else {
            1.0 + contrast
        };

        for p in img.pixels_mut() {
            let mut r = p[0] as f32;
            let mut g = p[1] as f32;
            let mut b = p[2] as f32;

            // Luminosité
            if brightness != 0.0 {
                let b_add = brightness * 128.0;
                r += b_add;
                g += b_add;
                b += b_add;
            }

            // Contraste
            if contrast != 0.0 {
                r = (r - 128.0) * contrast_factor + 128.0;
                g = (g - 128.0) * contrast_factor + 128.0;
                b = (b - 128.0) * contrast_factor + 128.0;
            }

            // Inversion
            if invert {
                r = 255.0 - r;
                g = 255.0 - g;
                b = 255.0 - b;
            }

            // Niveaux de gris ou Saturation
            if grayscale {
                let gray = 0.299 * r + 0.587 * g + 0.114 * b;
                r = gray;
                g = gray;
                b = gray;
            } else if saturation != 1.0 {
                let gray = 0.299 * r + 0.587 * g + 0.114 * b;
                r = gray + (r - gray) * saturation;
                g = gray + (g - gray) * saturation;
                b = gray + (b - gray) * saturation;
            }

            p[0] = r.clamp(0.0, 255.0) as u8;
            p[1] = g.clamp(0.0, 255.0) as u8;
            p[2] = b.clamp(0.0, 255.0) as u8;
        }
    }

    // -----------------------------------------------------------------------
    // Enregistrement sur disque
    // -----------------------------------------------------------------------
    pub fn save_custom_result(&mut self, settings: &AppSettings) {
        let Some(res) = &self.result_image else {
            self.status_banner = Some(("Aucun résultat à sauvegarder.".into(), true));
            return;
        };

        let dir = PathBuf::from(&settings.output_dir);
        let _ = std::fs::create_dir_all(&dir);

        let ts = chrono_or_time_str();
        let ext = match self.export_format {
            ExportFormat::Png => "png",
            ExportFormat::Jpeg => "jpg",
            ExportFormat::Webp => "webp",
        };
        let fname = format!("mixeur_image_{}.{}", ts, ext);
        let out_path = dir.join(&fname);

        let save_res = match self.export_format {
            ExportFormat::Png => res.save_with_format(&out_path, image::ImageFormat::Png),
            ExportFormat::Jpeg => {
                // Conversion RGBA -> RGB pour le JPEG
                let rgb = image::DynamicImage::ImageRgba8(res.clone()).into_rgb8();
                rgb.save_with_format(&out_path, image::ImageFormat::Jpeg)
            }
            ExportFormat::Webp => res.save_with_format(&out_path, image::ImageFormat::WebP),
        };

        if save_res.is_ok() {
            self.status_banner = Some((
                format!("Image enregistrée avec succès : {}", fname),
                false,
            ));
        } else {
            self.status_banner = Some((
                format!("Échec de l'enregistrement dans {:?}", out_path),
                true,
            ));
        }
    }

    pub fn save_kitchen_result(&mut self, settings: &AppSettings) {
        let Some(res) = &self.kitchen_result_image else {
            self.kitchen_status_text = "Aucun sticker à enregistrer.".into();
            return;
        };

        let dir = PathBuf::from(&settings.output_dir);
        let _ = std::fs::create_dir_all(&dir);

        let ts = chrono_or_time_str();
        let fname = format!(
            "emoji_kitchen_{}_{}_{}.png",
            self.kitchen_e1.code, self.kitchen_e2.code, ts
        );
        let out_path = dir.join(&fname);

        if res.save_with_format(&out_path, image::ImageFormat::Png).is_ok() {
            self.kitchen_status_text = format!("Sticker HD enregistré : {}", fname);
        } else {
            self.kitchen_status_text = format!("Erreur lors de la sauvegarde : {:?}", out_path);
        }
    }

    // Copie l'image fusionnée dans le presse-papier Windows via PowerShell
    pub fn copy_result_to_clipboard(&mut self) {
        let Some(res) = &self.result_image else { return };
        let temp_path = std::env::temp_dir().join("forge_clipboard_temp.png");
        if res.save_with_format(&temp_path, image::ImageFormat::Png).is_ok() {
            #[cfg(windows)]
            {
                let cmd = format!(
                    "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::SetImage([System.Drawing.Image]::FromFile('{}'))",
                    temp_path.display()
                );
                let _ = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", &cmd])
                    .output();
                self.status_banner = Some(("Image copiée dans le presse-papier !".into(), false));
            }
        }
    }

    // Transférer le sticker Emoji Kitchen dans le Studio de Fusion
    pub fn transfer_kitchen_to_studio(&mut self, as_slot_a: bool) {
        let Some(img) = self.kitchen_result_image.clone() else { return };
        let name = format!("Kitchen_{}_{}", self.kitchen_e1.name, self.kitchen_e2.name);
        let loaded = LoadedImage::from_image(name, None, img);

        if as_slot_a {
            self.image_a = Some(loaded);
        } else {
            self.image_b = Some(loaded);
        }
        self.active_tab = 0; // Basculer sur le studio
        self.needs_recompute = true;
        self.status_banner = Some(("Sticker transféré dans le Studio de Fusion !".into(), false));
    }

    // -----------------------------------------------------------------------
    // Fonctions d'aide Fusion Générative IA
    // -----------------------------------------------------------------------
    pub fn copy_studio_to_gen(&mut self) {
        if let Some(a) = &self.image_a {
            self.gen_image_a = Some(LoadedImage::from_image(a.name.clone(), a.path.clone(), a.image.clone()));
        }
        if let Some(b) = &self.image_b {
            self.gen_image_b = Some(LoadedImage::from_image(b.name.clone(), b.path.clone(), b.image.clone()));
        }
        self.gen_status_text = "Images du Studio importées avec succès pour la Fusion IA.".to_string();
    }

    pub fn load_gen_file_a(&mut self, path: PathBuf) {
        if let Ok(img) = image::open(&path) {
            let rgba = img.to_rgba8();
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            self.gen_image_a = Some(LoadedImage::from_image(name, Some(path), rgba));
        }
    }

    pub fn load_gen_file_b(&mut self, path: PathBuf) {
        if let Ok(img) = image::open(&path) {
            let rgba = img.to_rgba8();
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            self.gen_image_b = Some(LoadedImage::from_image(name, Some(path), rgba));
        }
    }

    pub fn transfer_gen_to_studio(&mut self, as_slot_a: bool) {
        let Some(img) = self.gen_result_image.clone() else { return };
        let name = format!("Fusion_IA_{}", chrono_or_time_str());
        let loaded = LoadedImage::from_image(name, None, img);

        if as_slot_a {
            self.image_a = Some(loaded);
        } else {
            self.image_b = Some(loaded);
        }
        self.active_tab = 0; // Basculer sur le studio local
        self.needs_recompute = true;
        self.status_banner = Some(("Image générée transférée dans le Studio de Fusion !".into(), false));
    }

    pub fn save_gen_result(&mut self, settings: &AppSettings) {
        let Some(res) = &self.gen_result_image else {
            self.gen_status_text = "Aucune image générée à sauvegarder.".into();
            return;
        };

        let dir = PathBuf::from(&settings.output_dir);
        let _ = std::fs::create_dir_all(&dir);

        let ts = chrono_or_time_str();
        let fname = format!("fusion_ia_{}.png", ts);
        let out_path = dir.join(&fname);

        if res.save_with_format(&out_path, image::ImageFormat::Png).is_ok() {
            self.gen_status_text = format!("Image IA enregistrée : {}", fname);
        } else {
            self.gen_status_text = format!("Erreur lors de la sauvegarde : {:?}", out_path);
        }
    }

    pub fn copy_gen_to_clipboard(&mut self) {
        let Some(res) = &self.gen_result_image else { return };
        let temp_path = std::env::temp_dir().join("forge_clipboard_gen.png");
        if res.save_with_format(&temp_path, image::ImageFormat::Png).is_ok() {
            #[cfg(windows)]
            {
                let cmd = format!(
                    "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Clipboard]::SetImage([System.Drawing.Image]::FromFile('{}'))",
                    temp_path.display()
                );
                let _ = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", &cmd])
                    .output();
                self.gen_status_text = "Image copiée dans le presse-papier !".to_string();
            }
        }
    }

    pub fn start_generative_fusion(&mut self) {
        if self.gen_is_running {
            return;
        }

        // Si l'utilisateur n'a pas encore chargé d'image dans l'onglet IA, utiliser celles du Studio
        if self.gen_image_a.is_none() {
            if let Some(a) = &self.image_a {
                self.gen_image_a = Some(LoadedImage::from_image(a.name.clone(), a.path.clone(), a.image.clone()));
            }
        }
        if self.gen_image_b.is_none() {
            if let Some(b) = &self.image_b {
                self.gen_image_b = Some(LoadedImage::from_image(b.name.clone(), b.path.clone(), b.image.clone()));
            }
        }

        let (Some(img_a), Some(img_b)) = (&self.gen_image_a, &self.gen_image_b) else {
            self.gen_status_text = "Chargez l'Image A et l'Image B avant de lancer la synthèse.".to_string();
            return;
        };

        self.gen_is_running = true;
        self.gen_status_text = "Synthèse et fusion générative en cours...".to_string();

        let (tx, rx) = channel();
        self.gen_rx = Some(rx);

        let a_clone = img_a.image.clone();
        let b_clone = img_b.image.clone();
        let engine = self.gen_engine;
        let balance = self.gen_balance;
        let denoising = self.gen_denoising;
        let prompt = self.gen_prompt.clone();
        let neg_prompt = self.gen_neg_prompt.clone();
        let steps = self.gen_steps;
        let seed = if self.gen_seed < 0 {
            use std::time::SystemTime;
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(42)
        } else {
            self.gen_seed
        };
        let api_url = self.gen_api_url.clone();
        let pause_gate = Arc::clone(&self.auto_pause_gate);

        std::thread::spawn(move || {
            let never = AtomicBool::new(false);
            pause_gate.wait_if_paused(&never, &never);
            let start = Instant::now();
            match engine {
                GenEngine::FrequencyMorph => {
                    let res = compute_frequency_morph(&a_clone, &b_clone, balance, denoising);
                    let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                    let _ = tx.send(GenResult::Success {
                        image: res,
                        time_ms: elapsed,
                        info: format!("Fusion neurale fréquentielle réussie en {:.1} ms !", elapsed),
                    });
                }
                GenEngine::LocalWebUiApi => {
                    let res = call_webui_img2img(&a_clone, &b_clone, balance, denoising, &prompt, &neg_prompt, steps, seed, &api_url);
                    let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                    match res {
                        Ok(img) => {
                            let _ = tx.send(GenResult::Success {
                                image: img,
                                time_ms: elapsed,
                                info: format!("Diffusion WebUI réussie en {:.1} s !", elapsed / 1000.0),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(GenResult::Error(err));
                        }
                    }
                }
                GenEngine::StableDiffusionCpp => {
                    let res = call_sd_cpp_vulkan(
                        &a_clone,
                        &b_clone,
                        balance,
                        denoising,
                        &prompt,
                        &neg_prompt,
                        steps,
                        seed,
                        &pause_gate,
                    );
                    let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                    match res {
                        Ok(img) => {
                            let _ = tx.send(GenResult::Success {
                                image: img,
                                time_ms: elapsed,
                                info: format!("Diffusion Vulkan GPU réussie en {:.1} s !", elapsed / 1000.0),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(GenResult::Error(err));
                        }
                    }
                }
            }
        });
    }

    // -----------------------------------------------------------------------
    // Interface Graphique Principale (egui)
    // -----------------------------------------------------------------------
    pub fn show(&mut self, ui: &mut egui::Ui, settings: &AppSettings) {
        self.poll_background_events(ui.ctx());

        // Gestion du glisser-déposer de fichiers d'images (Drag & Drop)
        let dropped_files = ui.ctx().input(|i| i.raw.dropped_files.clone());
        if !dropped_files.is_empty() {
            for (idx, f) in dropped_files.iter().enumerate() {
                if let Some(path) = &f.path {
                    if idx == 0 {
                        self.load_file_a(path.clone());
                    } else if idx == 1 {
                        self.load_file_b(path.clone());
                    }
                }
            }
        }

        // Si nécessaire, recalcule le rendu
        if self.needs_recompute {
            self.compute_fusion(ui.ctx());
        }

        ui.vertical(|ui| {
            // En-tête
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Mixeur d'Images & Emoji Kitchen")
                        .size(19.0)
                        .strong()
                        .color(Palette::TEXT_PRIMARY),
                );

                status_tag(ui, "Triple Studio IA", Palette::ACCENT, Palette::ACCENT_SOFT);

                if self.last_render_time_ms > 0.0 {
                    ui.label(
                        RichText::new(format!("{:.1} ms", self.last_render_time_ms))
                            .size(11.0)
                            .color(Palette::TEXT_MUTED),
                    );
                }
            });

            ui.add_space(2.0);
            ui.label(
                RichText::new("Combinez vos images et stickers PNG avec précision, synthétisez de nouveaux concepts via l'IA générative locale, ou explorez l'Emoji Kitchen de Google.")
                    .size(12.0)
                    .color(Palette::TEXT_SECONDARY),
            );

            ui.add_space(10.0);

            // Onglets de navigation : Studio Local vs Fusion Générative IA vs Emoji Kitchen
            ui.horizontal(|ui| {
                if tab_button(ui, "🎨 Fusion & Studio Local", self.active_tab == 0) {
                    self.active_tab = 0;
                }
                ui.add_space(4.0);
                if tab_button(ui, "🧬 Fusion Générative IA", self.active_tab == 1) {
                    self.active_tab = 1;
                }
                ui.add_space(4.0);
                if tab_button(ui, "✨ Google Emoji Kitchen", self.active_tab == 2) {
                    self.active_tab = 2;
                    // Déclenche la recherche initiale si aucun résultat
                    if self.kitchen_result_image.is_none() && !self.kitchen_is_fetching {
                        self.start_kitchen_fetch();
                    }
                }
            });

            ui.add_space(8.0);

            // Affichage de l'onglet actif
            if self.active_tab == 0 {
                self.show_studio_tab(ui, settings);
            } else if self.active_tab == 1 {
                self.show_generative_tab(ui, settings);
            } else {
                self.show_kitchen_tab(ui, settings);
            }
        });
    }

    // -----------------------------------------------------------------------
    // Onglet 1 : Studio de Fusion Local
    // -----------------------------------------------------------------------
    fn show_studio_tab(&mut self, ui: &mut egui::Ui, settings: &AppSettings) {
        // Bannière de statut / alertes
        if let Some((msg, is_err)) = &self.status_banner {
            let color = if *is_err { Palette::DANGER } else { Palette::SUCCESS };
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(if *is_err { "⚠" } else { "✔" }).color(color).strong());
                    ui.label(RichText::new(msg).size(12.0).color(color));
                });
            });
            ui.add_space(6.0);
        }

        // Grille à 2 colonnes : Gauche (Images + Visualiseur HD) / Droite (Contrôles & Export)
        let total_w = ui.available_width();
        let left_w = (total_w * 0.55).max(380.0);
        let right_w = (total_w - left_w - 16.0).max(300.0);

        ui.horizontal_top(|ui| {
            // COLONNE GAUCHE
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                // Boîte de sélection Image A et B avec bouton Intervertir
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Images d'entrée").strong().size(12.0));
                        let space = ui.available_width() - 135.0;
                        if space > 0.0 {
                            ui.add_space(space);
                        }
                        if AnimatedButton::subtle("⇄ Intervertir A et B")
                            .min_size(Vec2::new(130.0, 24.0))
                            .show(ui)
                            .clicked()
                        {
                            self.swap_images();
                        }
                    });

                    ui.add_space(8.0);

                    let half_w = (ui.available_width() - 12.0) * 0.5;
                    ui.horizontal_top(|ui| {
                        // Image A
                        ui.allocate_ui_with_layout(
                            Vec2::new(half_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(RichText::new("Image A (Base)").size(11.0).strong().color(Palette::ACCENT));
                                ui.add_space(2.0);
                                if let Some(img_a) = &mut self.image_a {
                                    let tex_id = img_a.get_texture(ui.ctx(), "thumb_a");
                                    ui.horizontal(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 36.0), egui::Sense::hover());
                                        let painter = ui.painter_at(rect);
                                        painter.rect_filled(rect, 4.0, Palette::BG_INPUT);
                                        painter.image(tex_id, rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(&img_a.name).size(11.0).color(Palette::TEXT_PRIMARY));
                                            ui.label(
                                                RichText::new(format!("{} × {} px", img_a.dimensions.0, img_a.dimensions.1))
                                                    .size(10.0)
                                                    .color(Palette::TEXT_MUTED),
                                            );
                                        });
                                    });
                                } else {
                                    ui.label(RichText::new("Glissez image A ici").size(10.5).italics().color(Palette::TEXT_MUTED));
                                }

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if AnimatedButton::primary("Choisir A")
                                        .min_size(Vec2::new(70.0, 24.0))
                                        .show(ui)
                                        .clicked()
                                    {
                                        if let Some(path) = rfd::FileDialog::new()
                                            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"])
                                            .pick_file()
                                        {
                                            self.load_file_a(path);
                                        }
                                    }

                                    if self.image_a.is_some() {
                                        if AnimatedButton::subtle("✕")
                                            .min_size(Vec2::new(24.0, 24.0))
                                            .show(ui)
                                            .clicked()
                                        {
                                            self.image_a = None;
                                            self.needs_recompute = true;
                                        }
                                    }
                                });
                            },
                        );

                        ui.add_space(12.0);

                        // Image B
                        ui.allocate_ui_with_layout(
                            Vec2::new(half_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(RichText::new("Image B (Superposition)").size(11.0).strong().color(Palette::ACCENT));
                                ui.add_space(2.0);
                                if let Some(img_b) = &mut self.image_b {
                                    let tex_id = img_b.get_texture(ui.ctx(), "thumb_b");
                                    ui.horizontal(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 36.0), egui::Sense::hover());
                                        let painter = ui.painter_at(rect);
                                        painter.rect_filled(rect, 4.0, Palette::BG_INPUT);
                                        painter.image(tex_id, rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(&img_b.name).size(11.0).color(Palette::TEXT_PRIMARY));
                                            ui.label(
                                                RichText::new(format!("{} × {} px", img_b.dimensions.0, img_b.dimensions.1))
                                                    .size(10.0)
                                                    .color(Palette::TEXT_MUTED),
                                            );
                                        });
                                    });
                                } else {
                                    ui.label(RichText::new("Glissez image B ici").size(10.5).italics().color(Palette::TEXT_MUTED));
                                }

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if AnimatedButton::primary("Choisir B")
                                        .min_size(Vec2::new(70.0, 24.0))
                                        .show(ui)
                                        .clicked()
                                    {
                                        if let Some(path) = rfd::FileDialog::new()
                                            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"])
                                            .pick_file()
                                        {
                                            self.load_file_b(path);
                                        }
                                    }

                                    if self.image_b.is_some() {
                                        if AnimatedButton::subtle("✕")
                                            .min_size(Vec2::new(24.0, 24.0))
                                            .show(ui)
                                            .clicked()
                                        {
                                            self.image_b = None;
                                            self.needs_recompute = true;
                                        }
                                    }
                                });
                            },
                        );
                    });
                });

                ui.add_space(8.0);

                // Cadre de Prévisualisation du Rendu en direct
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Aperçu de la Fusion en Direct").strong().size(12.0).color(Palette::TEXT_PRIMARY));
                        if let Some(res) = &self.result_image {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{} × {} px", res.width(), res.height()))
                                        .size(10.0)
                                        .color(Palette::TEXT_MUTED),
                                );
                            });
                        }
                    });

                    ui.add_space(6.0);

                    // Zone d'affichage avec damier de transparence
                    let avail_w = ui.available_width();
                    let preview_h = 360.0;
                    let (rect, _response) = ui.allocate_exact_size(Vec2::new(avail_w, preview_h), egui::Sense::hover());

                    let painter = ui.painter_at(rect);
                    // Fond sombre
                    painter.rect_filled(rect, 8.0, Palette::BG_INPUT);

                    // Damier de transparence subtil
                    let grid_sz = 14.0;
                    let mut gy = rect.min.y;
                    let mut row = 0;
                    while gy < rect.max.y {
                        let mut gx = rect.min.x;
                        let mut col = 0;
                        while gx < rect.max.x {
                            let is_check = (row + col) % 2 == 1;
                            let c = if is_check {
                                Color32::from_rgb(28, 30, 36)
                            } else {
                                Color32::from_rgb(22, 24, 28)
                            };
                            let crect = Rect::from_min_size(Pos2::new(gx, gy), Vec2::new(grid_sz, grid_sz)).intersect(rect);
                            painter.rect_filled(crect, 0.0, c);
                            gx += grid_sz;
                            col += 1;
                        }
                        gy += grid_sz;
                        row += 1;
                    }

                    if let Some(tex) = &self.result_texture {
                        // Fit dans la zone rect
                        let tex_sz = tex.size_vec2();
                        let aspect = tex_sz.x / tex_sz.y.max(1.0);
                        let area_aspect = avail_w / preview_h;

                        let img_sz = if aspect > area_aspect {
                            Vec2::new(avail_w - 20.0, (avail_w - 20.0) / aspect)
                        } else {
                            Vec2::new((preview_h - 20.0) * aspect, preview_h - 20.0)
                        };

                        let pos = rect.center() - img_sz * 0.5;
                        let img_rect = Rect::from_min_size(pos, img_sz);
                        painter.image(tex.id(), img_rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                    } else {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "Chargez l'Image A et l'Image B pour voir le résultat ici",
                            egui::FontId::proportional(13.0),
                            Palette::TEXT_MUTED,
                        );
                    }
                });
            });

            ui.add_space(8.0);

            // COLONNE DROITE : Paramètres de fusion, ajustements et Export
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // 1. Mode de fusion
                    card_frame().show(ui, |ui| {
                        ui.label(RichText::new("Mode de Fusion").strong().size(12.0));
                        ui.add_space(4.0);

                        let mut mode_changed = false;
                        egui::ComboBox::from_id_salt("blend_mode_select")
                            .width(ui.available_width() - 8.0)
                            .selected_text(self.blend_mode.label())
                            .show_ui(ui, |ui| {
                                for mode in BlendMode::all() {
                                    if ui.selectable_value(&mut self.blend_mode, *mode, mode.label()).clicked() {
                                        mode_changed = true;
                                    }
                                }
                            });

                        if mode_changed {
                            self.needs_recompute = true;
                        }

                        ui.add_space(6.0);

                        // Réglages spécifiques selon le mode
                        match self.blend_mode {
                            BlendMode::SplitVertical | BlendMode::SplitHorizontal => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Position de coupe").size(11.0));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{:.0}%", self.split_pos * 100.0)).size(11.0));
                                    });
                                });
                                if ui.add(egui::Slider::new(&mut self.split_pos, 0.05..=0.95).show_value(false)).changed() {
                                    self.needs_recompute = true;
                                }

                                if ui.checkbox(&mut self.show_split_line, "Afficher la ligne de séparation").changed() {
                                    self.needs_recompute = true;
                                }
                            }

                            BlendMode::DiptychHorizontal | BlendMode::DiptychVertical => {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Bordure / Espacement").size(11.0));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{} px", self.diptych_gap)).size(11.0));
                                    });
                                });
                                if ui.add(egui::Slider::new(&mut self.diptych_gap, 0..=40).show_value(false)).changed() {
                                    self.needs_recompute = true;
                                }
                            }

                            BlendMode::Overlay => {
                                // Zoom / Échelle
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Échelle B").size(11.0));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{:.0}%", self.scale_pct)).size(11.0));
                                    });
                                });
                                if ui.add(egui::Slider::new(&mut self.scale_pct, 20.0..=300.0).show_value(false)).changed() {
                                    self.needs_recompute = true;
                                }

                                // Décalage X
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Position X").size(11.0));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{:+} px", self.pos_x as i32)).size(11.0));
                                    });
                                });
                                if ui.add(egui::Slider::new(&mut self.pos_x, -400.0..=400.0).show_value(false)).changed() {
                                    self.needs_recompute = true;
                                }

                                // Décalage Y
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Position Y").size(11.0));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{:+} px", self.pos_y as i32)).size(11.0));
                                    });
                                });
                                if ui.add(egui::Slider::new(&mut self.pos_y, -400.0..=400.0).show_value(false)).changed() {
                                    self.needs_recompute = true;
                                }

                                // Rotation
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Rotation").size(11.0));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(RichText::new(format!("{:.0}°", self.rotation)).size(11.0));
                                    });
                                });
                                if ui.add(egui::Slider::new(&mut self.rotation, -180.0..=180.0).show_value(false)).changed() {
                                    self.needs_recompute = true;
                                }
                            }

                            _ => {}
                        }

                        // Opacité globale (valable pour tous les modes)
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Opacité / Balance").size(11.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format!("{:.0}%", self.opacity * 100.0)).size(11.0));
                            });
                        });
                        if ui.add(egui::Slider::new(&mut self.opacity, 0.0..=1.0).show_value(false)).changed() {
                            self.needs_recompute = true;
                        }

                        ui.add_space(4.0);
                        if AnimatedButton::subtle("↺ Réinitialiser géométrie")
                            .min_size(Vec2::new(ui.available_width(), 22.0))
                            .show(ui)
                            .clicked()
                        {
                            self.reset_transforms();
                        }
                    });

                    ui.add_space(6.0);

                    // 2. Ajustements d'Image (Luminosité, Contraste, Saturation)
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Ajustements Chromatiques").strong().size(12.0));
                        ui.add_space(4.0);

                        // Luminosité
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Luminosité").size(11.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format!("{:+0.0}%", self.brightness * 100.0)).size(10.0));
                            });
                        });
                        if ui.add(egui::Slider::new(&mut self.brightness, -1.0..=1.0).show_value(false)).changed() {
                            self.needs_recompute = true;
                        }

                        // Contraste
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Contraste").size(11.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format!("{:+0.0}%", self.contrast * 100.0)).size(10.0));
                            });
                        });
                        if ui.add(egui::Slider::new(&mut self.contrast, -1.0..=1.0).show_value(false)).changed() {
                            self.needs_recompute = true;
                        }

                        // Saturation
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Saturation").size(11.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format!("{:.0}%", self.saturation * 100.0)).size(10.0));
                            });
                        });
                        if ui.add(egui::Slider::new(&mut self.saturation, 0.0..=2.0).show_value(false)).changed() {
                            self.needs_recompute = true;
                        }

                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut self.grayscale, "Niveaux de gris").changed() {
                                self.needs_recompute = true;
                            }
                            if ui.checkbox(&mut self.invert, "Négatif (Inverser)").changed() {
                                self.needs_recompute = true;
                            }
                        });
                    });

                    ui.add_space(6.0);

                    // 3. Format & Export
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Résolution & Export").strong().size(12.0));
                        ui.add_space(4.0);

                        // Résolution de sortie
                        egui::ComboBox::from_id_salt("res_select")
                            .width(ui.available_width() - 8.0)
                            .selected_text(self.output_res.label())
                            .show_ui(ui, |ui| {
                                if ui.selectable_value(&mut self.output_res, OutputResolution::MatchA, OutputResolution::MatchA.label()).clicked() {
                                    self.needs_recompute = true;
                                }
                                if ui.selectable_value(&mut self.output_res, OutputResolution::Square512, OutputResolution::Square512.label()).clicked() {
                                    self.needs_recompute = true;
                                }
                                if ui.selectable_value(&mut self.output_res, OutputResolution::Square1024, OutputResolution::Square1024.label()).clicked() {
                                    self.needs_recompute = true;
                                }
                                if ui.selectable_value(&mut self.output_res, OutputResolution::Fhd1080p, OutputResolution::Fhd1080p.label()).clicked() {
                                    self.needs_recompute = true;
                                }
                            });

                        ui.add_space(4.0);

                        // Choix du format
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut self.export_format, ExportFormat::Png, "PNG (HD Alpha)");
                            ui.selectable_value(&mut self.export_format, ExportFormat::Jpeg, "JPEG");
                            ui.selectable_value(&mut self.export_format, ExportFormat::Webp, "WebP");
                        });

                        ui.add_space(8.0);

                        // Boutons d'action
                        let has_result = self.result_image.is_some();

                        if has_result {
                            if AnimatedButton::primary("💾 Enregistrer l'Image")
                                .min_size(Vec2::new(ui.available_width(), 32.0))
                                .show(ui)
                                .clicked()
                            {
                                self.save_custom_result(settings);
                            }

                            ui.add_space(4.0);

                            ui.horizontal(|ui| {
                                if AnimatedButton::subtle("📋 Copier")
                                    .min_size(Vec2::new((ui.available_width() - 4.0) * 0.5, 26.0))
                                    .show(ui)
                                    .clicked()
                                {
                                    self.copy_result_to_clipboard();
                                }

                                if AnimatedButton::subtle("📂 Ouvrir dossier")
                                    .min_size(Vec2::new(ui.available_width(), 26.0))
                                    .show(ui)
                                    .clicked()
                                {
                                    let dir = PathBuf::from(&settings.output_dir);
                                    let _ = std::fs::create_dir_all(&dir);
                                    #[cfg(windows)]
                                    {
                                        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                                    }
                                }
                            });
                        } else {
                            ui.label(RichText::new("Chargez 2 images pour activer l'export.").size(11.0).italics().color(Palette::TEXT_MUTED));
                        }
                    });
                });
            });
        });
    }

    // -----------------------------------------------------------------------
    // Onglet 2 : Fusion Générative IA
    // -----------------------------------------------------------------------
    fn show_generative_tab(&mut self, ui: &mut egui::Ui, settings: &AppSettings) {
        let total_w = ui.available_width();
        let left_w = (total_w * 0.55).max(380.0);
        let right_w = (total_w - left_w - 16.0).max(300.0);

        ui.horizontal_top(|ui| {
            // COLONNE GAUCHE : Sélecteur d'images + Aperçu du Rendu IA
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                // Cartouche Images d'entrée
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Images d'entrée pour la Fusion IA").strong().size(12.0));
                        let space = ui.available_width() - 150.0;
                        if space > 0.0 {
                            ui.add_space(space);
                        }
                        if AnimatedButton::subtle("📥 Copier depuis le Studio")
                            .min_size(Vec2::new(145.0, 24.0))
                            .show(ui)
                            .clicked()
                        {
                            self.copy_studio_to_gen();
                        }
                    });

                    ui.add_space(8.0);

                    let half_w = (ui.available_width() - 12.0) * 0.5;
                    ui.horizontal_top(|ui| {
                        // Image A
                        ui.allocate_ui_with_layout(
                            Vec2::new(half_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(RichText::new("Image A (Sujet)").size(11.0).strong().color(Palette::ACCENT));
                                ui.add_space(2.0);
                                if let Some(img_a) = &mut self.gen_image_a {
                                    let tex_id = img_a.get_texture(ui.ctx(), "gen_thumb_a");
                                    ui.horizontal(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 36.0), egui::Sense::hover());
                                        let painter = ui.painter_at(rect);
                                        painter.rect_filled(rect, 4.0, Palette::BG_INPUT);
                                        painter.image(tex_id, rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(&img_a.name).size(11.0).color(Palette::TEXT_PRIMARY));
                                            ui.label(
                                                RichText::new(format!("{} × {} px", img_a.dimensions.0, img_a.dimensions.1))
                                                    .size(10.0)
                                                    .color(Palette::TEXT_MUTED),
                                            );
                                        });
                                    });
                                } else {
                                    ui.label(RichText::new("Glissez image A ici").size(10.5).italics().color(Palette::TEXT_MUTED));
                                }

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if AnimatedButton::primary("Choisir A")
                                        .min_size(Vec2::new(70.0, 24.0))
                                        .show(ui)
                                        .clicked()
                                    {
                                        if let Some(path) = rfd::FileDialog::new()
                                            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"])
                                            .pick_file()
                                        {
                                            self.load_gen_file_a(path);
                                        }
                                    }
                                    if self.gen_image_a.is_some() {
                                        if AnimatedButton::subtle("✕")
                                            .min_size(Vec2::new(24.0, 24.0))
                                            .show(ui)
                                            .clicked()
                                        {
                                            self.gen_image_a = None;
                                        }
                                    }
                                });
                            },
                        );

                        ui.add_space(12.0);

                        // Image B
                        ui.allocate_ui_with_layout(
                            Vec2::new(half_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(RichText::new("Image B (Matière / Concept)").size(11.0).strong().color(Palette::ACCENT));
                                ui.add_space(2.0);
                                if let Some(img_b) = &mut self.gen_image_b {
                                    let tex_id = img_b.get_texture(ui.ctx(), "gen_thumb_b");
                                    ui.horizontal(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 36.0), egui::Sense::hover());
                                        let painter = ui.painter_at(rect);
                                        painter.rect_filled(rect, 4.0, Palette::BG_INPUT);
                                        painter.image(tex_id, rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(&img_b.name).size(11.0).color(Palette::TEXT_PRIMARY));
                                            ui.label(
                                                RichText::new(format!("{} × {} px", img_b.dimensions.0, img_b.dimensions.1))
                                                    .size(10.0)
                                                    .color(Palette::TEXT_MUTED),
                                            );
                                        });
                                    });
                                } else {
                                    ui.label(RichText::new("Glissez image B ici").size(10.5).italics().color(Palette::TEXT_MUTED));
                                }

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if AnimatedButton::primary("Choisir B")
                                        .min_size(Vec2::new(70.0, 24.0))
                                        .show(ui)
                                        .clicked()
                                    {
                                        if let Some(path) = rfd::FileDialog::new()
                                            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"])
                                            .pick_file()
                                        {
                                            self.load_gen_file_b(path);
                                        }
                                    }
                                    if self.gen_image_b.is_some() {
                                        if AnimatedButton::subtle("✕")
                                            .min_size(Vec2::new(24.0, 24.0))
                                            .show(ui)
                                            .clicked()
                                        {
                                            self.gen_image_b = None;
                                        }
                                    }
                                });
                            },
                        );
                    });
                });

                ui.add_space(8.0);

                // Cadre de Résultat IA Génératif
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Résultat de la Fusion IA").strong().size(12.0).color(Palette::TEXT_PRIMARY));
                        if self.gen_time_ms > 0.0 {
                            let time_txt = format!("{:.1} ms", self.gen_time_ms);
                            let space = ui.available_width() - 70.0;
                            if space > 0.0 {
                                ui.add_space(space);
                            }
                            ui.label(RichText::new(time_txt).size(10.0).color(Palette::TEXT_MUTED));
                        }
                    });

                    ui.add_space(6.0);

                    // Zone d'aperçu carrée avec damier de transparence
                    let avail_w = ui.available_width();
                    let preview_h = 360.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, preview_h), egui::Sense::hover());

                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, 8.0, Palette::BG_INPUT);

                    // Damier de transparence
                    let grid_sz = 14.0;
                    let mut gy = rect.min.y;
                    let mut row = 0;
                    while gy < rect.max.y {
                        let mut gx = rect.min.x;
                        let mut col = 0;
                        while gx < rect.max.x {
                            let is_check = (row + col) % 2 == 1;
                            let c = if is_check {
                                Color32::from_rgb(28, 30, 36)
                            } else {
                                Color32::from_rgb(22, 24, 28)
                            };
                            let crect = Rect::from_min_size(Pos2::new(gx, gy), Vec2::new(grid_sz, grid_sz)).intersect(rect);
                            painter.rect_filled(crect, 0.0, c);
                            gx += grid_sz;
                            col += 1;
                        }
                        gy += grid_sz;
                        row += 1;
                    }

                    if self.gen_is_running {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "✨ Synthèse générative en cours sur votre GPU...",
                            egui::FontId::proportional(13.0),
                            Palette::WARNING,
                        );
                    } else if let Some(tex) = &self.gen_result_texture {
                        let pad = 12.0;
                        let inner_rect = rect.shrink(pad);
                        painter.image(tex.id(), inner_rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                    } else {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "Sélectionnez vos images et cliquez sur 'Lancer la Fusion IA'",
                            egui::FontId::proportional(12.0),
                            Palette::TEXT_MUTED,
                        );
                    }

                    ui.add_space(8.0);

                    // Actions sous l'image générée
                    if self.gen_result_image.is_some() && !self.gen_is_running {
                        ui.horizontal(|ui| {
                            if AnimatedButton::primary("💾 Enregistrer (PNG HD)")
                                .min_size(Vec2::new((ui.available_width() - 8.0) / 3.0, 28.0))
                                .show(ui)
                                .clicked()
                            {
                                self.save_gen_result(settings);
                            }

                            if AnimatedButton::subtle("📋 Copier")
                                .min_size(Vec2::new((ui.available_width() - 4.0) / 2.0, 28.0))
                                .show(ui)
                                .clicked()
                            {
                                self.copy_gen_to_clipboard();
                            }

                            if AnimatedButton::subtle("🎨 Vers le Studio")
                                .min_size(Vec2::new(ui.available_width(), 28.0))
                                .show(ui)
                                .clicked()
                            {
                                self.transfer_gen_to_studio(true);
                            }
                        });
                    }
                });
            });

            ui.add_space(8.0);

            // COLONNE DROITE : Paramètres de Fusion Générative IA
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    card_frame().show(ui, |ui| {
                        ui.label(RichText::new("Paramètres de Synthèse IA").strong().size(13.0));
                        ui.add_space(6.0);

                        // Statut IA
                        ui.label(
                            RichText::new(&self.gen_status_text)
                                .size(11.0)
                                .color(if self.gen_is_running { Palette::WARNING } else { Palette::TEXT_SECONDARY }),
                        );

                        ui.add_space(8.0);

                        // Moteur IA
                        ui.label(RichText::new("Moteur d'Exécution").size(11.0).strong());
                        egui::ComboBox::from_id_salt("gen_engine_combo")
                            .width(ui.available_width() - 8.0)
                            .selected_text(self.gen_engine.label())
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.gen_engine, GenEngine::FrequencyMorph, GenEngine::FrequencyMorph.label());
                                ui.selectable_value(&mut self.gen_engine, GenEngine::StableDiffusionCpp, GenEngine::StableDiffusionCpp.label());
                                ui.selectable_value(&mut self.gen_engine, GenEngine::LocalWebUiApi, GenEngine::LocalWebUiApi.label());
                            });

                        // Configuration spécifique si API locale
                        if self.gen_engine == GenEngine::LocalWebUiApi {
                            ui.add_space(4.0);
                            ui.label(RichText::new("URL de l'API locale").size(10.0).color(Palette::TEXT_MUTED));
                            ui.add(egui::TextEdit::singleline(&mut self.gen_api_url).desired_width(ui.available_width()));
                            if AnimatedButton::subtle("⚡ Tester connexion API")
                                .min_size(Vec2::new(ui.available_width(), 22.0))
                                .show(ui)
                                .clicked()
                            {
                                let url = self.gen_api_url.clone();
                                let out = std::process::Command::new("curl.exe")
                                    .args(["-s", "-m", "1", &format!("{}/sdapi/v1/options", url)])
                                    .output();
                                if let Ok(o) = out {
                                    if o.status.success() {
                                        self.gen_status_text = "✔ Connecté avec succès à WebUI API !".to_string();
                                    } else {
                                        self.gen_status_text = "⚠ Serveur injoignable sur cette URL.".to_string();
                                    }
                                }
                            }
                        }

                        ui.add_space(10.0);

                        // Balance A ⇄ B
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Balance de Fusion").size(11.0).strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let pct_a = ((1.0 - self.gen_balance) * 100.0) as i32;
                                let pct_b = (self.gen_balance * 100.0) as i32;
                                ui.label(RichText::new(format!("{}% A | {}% B", pct_a, pct_b)).size(10.0).color(Palette::ACCENT));
                            });
                        });
                        ui.add(egui::Slider::new(&mut self.gen_balance, 0.0..=1.0).show_value(false));

                        ui.add_space(8.0);

                        // Force Créative (Denoising)
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Force Créative (Denoising)").size(11.0).strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format!("{:.0}%", self.gen_denoising * 100.0)).size(10.0));
                            });
                        });
                        ui.add(egui::Slider::new(&mut self.gen_denoising, 0.10..=0.95).show_value(false));
                        let desc = if self.gen_denoising < 0.35 {
                            "Subtil : conserve fidèlement les formes originales"
                        } else if self.gen_denoising < 0.65 {
                            "Équilibré : fusion organique naturelle"
                        } else {
                            "Créatif : métamorphose et réinvention conceptuelle"
                        };
                        ui.label(RichText::new(desc).size(10.0).italics().color(Palette::TEXT_MUTED));

                        ui.add_space(10.0);

                        // Prompt de guidage
                        ui.label(RichText::new("Vision / Prompt de guidage").size(11.0).strong());
                        ui.add(
                            egui::TextEdit::multiline(&mut self.gen_prompt)
                                .hint_text("Décrivez l'aspect souhaité de l'hybride...")
                                .desired_rows(2)
                                .desired_width(ui.available_width()),
                        );

                        ui.add_space(6.0);

                        // Prompt négatif
                        ui.label(RichText::new("Prompt négatif").size(10.0).color(Palette::TEXT_MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.gen_neg_prompt)
                                .hint_text("Éléments à éliminer...")
                                .desired_width(ui.available_width()),
                        );

                        ui.add_space(8.0);

                        // Pas & Seed
                        ui.columns(2, |cols| {
                            cols[0].vertical(|ui| {
                                ui.label(RichText::new("Pas (Steps)").size(10.0));
                                ui.add(egui::Slider::new(&mut self.gen_steps, 4..=30).show_value(true));
                            });
                            cols[1].vertical(|ui| {
                                ui.label(RichText::new("Graine (Seed)").size(10.0));
                                ui.horizontal(|ui| {
                                    if self.gen_seed < 0 {
                                        ui.label(RichText::new("Aléatoire").size(10.0).color(Palette::ACCENT));
                                    } else {
                                        ui.add(egui::DragValue::new(&mut self.gen_seed).speed(1.0));
                                    }
                                    if ui.button("🎲").clicked() {
                                        self.gen_seed = -1;
                                    }
                                });
                            });
                        });

                        ui.add_space(14.0);

                        // Bouton d'action principal
                        let btn_text = if self.gen_is_running {
                            "⏳ Synthèse en cours..."
                        } else {
                            "✨ Lancer la Fusion Générative IA"
                        };

                        if AnimatedButton::primary(btn_text)
                            .min_size(Vec2::new(ui.available_width(), 36.0))
                            .show(ui)
                            .clicked()
                            && !self.gen_is_running
                        {
                            self.start_generative_fusion();
                        }
                    });
                });
            });
        });
    }

    // -----------------------------------------------------------------------
    // Onglet 3 : Google Emoji Kitchen Explorer
    // -----------------------------------------------------------------------
    fn show_kitchen_tab(&mut self, ui: &mut egui::Ui, settings: &AppSettings) {
        let total_w = ui.available_width();
        let left_w = (total_w * 0.58).max(400.0);
        let right_w = (total_w - left_w - 16.0).max(280.0);

        ui.horizontal_top(|ui| {
            // COLONNE GAUCHE : Palette & Sélection des 2 Emojis
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Sélectionnez 2 Emojis").strong().size(13.0));
                        let space = ui.available_width() - 150.0;
                        if space > 0.0 {
                            ui.add_space(space);
                        }
                        if AnimatedButton::primary("🎲 Surprise Aléatoire !")
                            .min_size(Vec2::new(145.0, 26.0))
                            .show(ui)
                            .clicked()
                        {
                            use std::time::SystemTime;
                            let seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(42);
                            let idx1 = (seed % EMOJI_CATALOG.len() as u128) as usize;
                            let idx2 = ((seed / 1000) % EMOJI_CATALOG.len() as u128) as usize;
                            self.kitchen_e1 = EMOJI_CATALOG[idx1];
                            self.kitchen_e2 = EMOJI_CATALOG[idx2];
                            self.start_kitchen_fetch();
                        }
                    });

                    ui.add_space(8.0);

                    // Résumé du mashup sélectionné
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} {}", self.kitchen_e1.char, self.kitchen_e1.name))
                                .size(14.0)
                                .strong()
                                .color(Palette::ACCENT),
                        );
                        ui.label(RichText::new("➕").size(14.0).color(Palette::TEXT_MUTED));
                        ui.label(
                            RichText::new(format!("{} {}", self.kitchen_e2.char, self.kitchen_e2.name))
                                .size(14.0)
                                .strong()
                                .color(Palette::ACCENT),
                        );
                    });

                    ui.add_space(6.0);

                    // Recherche et Filtres de catégories
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.kitchen_filter)
                                .hint_text("🔍 Filtrer...")
                                .desired_width(120.0),
                        );

                        ui.add_space(4.0);

                        for cat in &["Tous", "Smileys", "Animaux", "Nourriture", "Objets"] {
                            let is_sel = self.kitchen_category_filter == *cat;
                            if ui.selectable_label(is_sel, *cat).clicked() {
                                self.kitchen_category_filter = cat.to_string();
                            }
                        }
                    });

                    ui.add_space(8.0);

                    // Grilles de sélection (Slot 1 et Slot 2)
                    let half_w = (ui.available_width() - 12.0) * 0.5;
                    ui.horizontal_top(|ui| {
                        // Slot 1
                        ui.allocate_ui_with_layout(
                            Vec2::new(half_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(RichText::new("1️⃣ Emoji de Base").size(11.0).strong());
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical().id_salt("scroll_e1").max_height(280.0).show(ui, |ui| {
                                    self.render_emoji_grid(ui, 1);
                                });
                            },
                        );

                        ui.add_space(12.0);

                        // Slot 2
                        ui.allocate_ui_with_layout(
                            Vec2::new(half_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(RichText::new("2️⃣ Emoji à Fusionner").size(11.0).strong());
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical().id_salt("scroll_e2").max_height(280.0).show(ui, |ui| {
                                    self.render_emoji_grid(ui, 2);
                                });
                            },
                        );
                    });
                });
            });

            ui.add_space(8.0);

            // COLONNE DROITE : Prévisualisation & Actions
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Sticker Mashup").strong().size(13.0));
                    ui.add_space(4.0);

                    // Affichage du statut
                    ui.label(
                        RichText::new(&self.kitchen_status_text)
                            .size(11.0)
                            .color(if self.kitchen_is_fetching { Palette::WARNING } else { Palette::TEXT_SECONDARY }),
                    );

                    ui.add_space(8.0);

                    // Zone de prévisualisation carrée
                    let box_w = ui.available_width();
                    let box_h = box_w.min(260.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(box_w, box_h), egui::Sense::hover());

                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, 8.0, Palette::BG_INPUT);

                    // Damier de transparence
                    let grid_sz = 12.0;
                    let mut gy = rect.min.y;
                    let mut row = 0;
                    while gy < rect.max.y {
                        let mut gx = rect.min.x;
                        let mut col = 0;
                        while gx < rect.max.x {
                            let is_check = (row + col) % 2 == 1;
                            let c = if is_check {
                                Color32::from_rgb(28, 30, 36)
                            } else {
                                Color32::from_rgb(22, 24, 28)
                            };
                            let crect = Rect::from_min_size(Pos2::new(gx, gy), Vec2::new(grid_sz, grid_sz)).intersect(rect);
                            painter.rect_filled(crect, 0.0, c);
                            gx += grid_sz;
                            col += 1;
                        }
                        gy += grid_sz;
                        row += 1;
                    }

                    if self.kitchen_is_fetching {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "⏳ Téléchargement du sticker...",
                            egui::FontId::proportional(12.0),
                            Palette::WARNING,
                        );
                    } else if let Some(tex) = &self.kitchen_result_texture {
                        let pad = 12.0;
                        let inner_rect = rect.shrink(pad);
                        painter.image(tex.id(), inner_rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), Color32::WHITE);
                    } else {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "Aucun sticker chargé",
                            egui::FontId::proportional(12.0),
                            Palette::TEXT_MUTED,
                        );
                    }

                    ui.add_space(10.0);

                    // Actions d'enregistrement et de transfert
                    let has_img = self.kitchen_result_image.is_some();
                    if has_img && !self.kitchen_is_fetching {
                        if AnimatedButton::primary("💾 Enregistrer le Sticker (PNG HD)")
                            .min_size(Vec2::new(ui.available_width(), 32.0))
                            .show(ui)
                            .clicked()
                        {
                            self.save_kitchen_result(settings);
                        }

                        ui.add_space(6.0);

                        ui.horizontal(|ui| {
                            if AnimatedButton::subtle("Envoyer en Image A")
                                .min_size(Vec2::new((ui.available_width() - 4.0) * 0.5, 26.0))
                                .show(ui)
                                .clicked()
                            {
                                self.transfer_kitchen_to_studio(true);
                            }

                            if AnimatedButton::subtle("Envoyer en Image B")
                                .min_size(Vec2::new(ui.available_width(), 26.0))
                                .show(ui)
                                .clicked()
                            {
                                self.transfer_kitchen_to_studio(false);
                            }
                        });

                        ui.add_space(4.0);

                        if AnimatedButton::subtle("📂 Ouvrir dossier de sortie")
                            .min_size(Vec2::new(ui.available_width(), 24.0))
                            .show(ui)
                            .clicked()
                        {
                            let dir = PathBuf::from(&settings.output_dir);
                            let _ = std::fs::create_dir_all(&dir);
                            #[cfg(windows)]
                            {
                                let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                            }
                        }
                    }
                });
            });
        });
    }

    fn render_emoji_grid(&mut self, ui: &mut egui::Ui, slot: usize) {
        let filter = self.kitchen_filter.trim().to_lowercase();
        let cat = &self.kitchen_category_filter;

        let matching: Vec<&EmojiDef> = EMOJI_CATALOG
            .iter()
            .filter(|e| {
                if cat != "Tous" && e.category != *cat {
                    return false;
                }
                if !filter.is_empty() && !e.name.to_lowercase().contains(&filter) && !e.char.contains(&filter) {
                    return false;
                }
                true
            })
            .collect();

        let btn_w = 58.0;
        let btn_h = 50.0;
        let avail = ui.available_width();
        let cols = ((avail / (btn_w + 4.0)) as usize).max(2);

        for chunk in matching.chunks(cols) {
            ui.horizontal(|ui| {
                for emoji in chunk {
                    let is_active = if slot == 1 {
                        self.kitchen_e1.code == emoji.code
                    } else {
                        self.kitchen_e2.code == emoji.code
                    };

                    let (rect, response) = ui.allocate_exact_size(Vec2::new(btn_w, btn_h), egui::Sense::click());
                    let painter = ui.painter_at(rect);

                    let bg = if is_active {
                        Palette::ACCENT_SOFT
                    } else if response.hovered() {
                        Palette::BG_ELEVATED
                    } else {
                        Palette::BG_INPUT
                    };

                    let border_c = if is_active {
                        Palette::ACCENT
                    } else if response.hovered() {
                        Palette::BORDER_HOVER
                    } else {
                        Palette::BORDER
                    };

                    painter.rect(rect, 6.0, bg, Stroke::new(1.0_f32, border_c));

                    // Caractère Emoji centré en haut
                    painter.text(
                        Pos2::new(rect.center().x, rect.min.y + 16.0),
                        egui::Align2::CENTER_CENTER,
                        emoji.char,
                        egui::FontId::proportional(20.0),
                        Color32::WHITE,
                    );

                    // Nom court centré en bas
                    let short_name = if emoji.name.chars().count() > 8 {
                        let end_idx = emoji.name.char_indices().nth(7).map(|(i, _)| i).unwrap_or(emoji.name.len());
                        &emoji.name[..end_idx]
                    } else {
                        emoji.name
                    };

                    painter.text(
                        Pos2::new(rect.center().x, rect.max.y - 10.0),
                        egui::Align2::CENTER_CENTER,
                        short_name,
                        egui::FontId::proportional(9.5),
                        Palette::TEXT_SECONDARY,
                    );

                    if response.clicked() {
                        if slot == 1 {
                            self.kitchen_e1 = **emoji;
                        } else {
                            self.kitchen_e2 = **emoji;
                        }
                        self.start_kitchen_fetch();
                    }
                }
            });
            ui.add_space(3.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------
fn tab_button(ui: &mut egui::Ui, text: &str, active: bool) -> bool {
    let font_color = if active { Palette::ACCENT } else { Palette::TEXT_MUTED };
    let bg_color = if active { Palette::ACCENT_SOFT } else { Color32::TRANSPARENT };

    let btn = egui::Button::new(RichText::new(text).size(12.0).strong().color(font_color))
        .fill(bg_color)
        .stroke(if active { Stroke::new(1.0_f32, Palette::ACCENT) } else { Stroke::NONE })
        .rounding(6.0);

    ui.add(btn).clicked()
}

fn chrono_or_time_str() -> String {
    use std::time::SystemTime;
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    format!("{}", now.as_secs())
}

// ---------------------------------------------------------------------------
// Algorithmes de Synthèse & Moteurs IA
// ---------------------------------------------------------------------------
fn fast_box_blur(src: &RgbaImage, radius: u32) -> RgbaImage {
    let (w, h) = (src.width(), src.height());
    let mut temp = RgbaImage::new(w, h);
    let r = radius as i32;

    // Passe 1 : Flou horizontal
    for y in 0..h {
        for x in 0..w {
            let mut r_acc = 0u32;
            let mut g_acc = 0u32;
            let mut b_acc = 0u32;
            let mut count = 0u32;

            for dx in -r..=r {
                let nx = (x as i32 + dx).clamp(0, w as i32 - 1) as u32;
                let p = src.get_pixel(nx, y);
                r_acc += p[0] as u32;
                g_acc += p[1] as u32;
                b_acc += p[2] as u32;
                count += 1;
            }

            temp.put_pixel(
                x,
                y,
                Rgba([(r_acc / count) as u8, (g_acc / count) as u8, (b_acc / count) as u8, 255]),
            );
        }
    }

    // Passe 2 : Flou vertical
    let mut out = RgbaImage::new(w, h);
    for x in 0..w {
        for y in 0..h {
            let mut r_acc = 0u32;
            let mut g_acc = 0u32;
            let mut b_acc = 0u32;
            let mut count = 0u32;

            for dy in -r..=r {
                let ny = (y as i32 + dy).clamp(0, h as i32 - 1) as u32;
                let p = temp.get_pixel(x, ny);
                r_acc += p[0] as u32;
                g_acc += p[1] as u32;
                b_acc += p[2] as u32;
                count += 1;
            }

            out.put_pixel(
                x,
                y,
                Rgba([(r_acc / count) as u8, (g_acc / count) as u8, (b_acc / count) as u8, 255]),
            );
        }
    }
    out
}

fn compute_frequency_morph(
    img_a: &RgbaImage,
    img_b: &RgbaImage,
    balance: f32,
    denoising: f32,
) -> RgbaImage {
    let size = 512;
    let base_a = image::imageops::resize(img_a, size, size, image::imageops::FilterType::Triangle);
    let base_b = image::imageops::resize(img_b, size, size, image::imageops::FilterType::Triangle);

    let low_a = fast_box_blur(&base_a, 8);
    let low_b = fast_box_blur(&base_b, 8);

    let mut out = RgbaImage::new(size, size);
    let t_bal = balance.clamp(0.0, 1.0);
    let t_den = denoising.clamp(0.1, 1.0);

    for y in 0..size {
        for x in 0..size {
            let pa = base_a.get_pixel(x, y);
            let pb = base_b.get_pixel(x, y);
            let la = low_a.get_pixel(x, y);
            let lb = low_b.get_pixel(x, y);

            // Hautes fréquences (détails fins & micro-textures)
            let high_a = [
                pa[0] as f32 - la[0] as f32,
                pa[1] as f32 - la[1] as f32,
                pa[2] as f32 - la[2] as f32,
            ];
            let high_b = [
                pb[0] as f32 - lb[0] as f32,
                pb[1] as f32 - lb[1] as f32,
                pb[2] as f32 - lb[2] as f32,
            ];

            let mut out_ch = [0u8; 3];
            for c in 0..3 {
                // Morphologie basse fréquence (formes et volumes)
                let low_blend = (la[c] as f32) * (1.0 - t_bal) + (lb[c] as f32) * t_bal;

                // Transfert de texture haute fréquence
                // Si t_den est élevé, la texture de B infuse et remplace celle de A
                let texture_blend = high_a[c] * (1.0 - t_den * 0.75) + high_b[c] * (t_den * 0.85);

                let val = low_blend + texture_blend;
                out_ch[c] = val.clamp(0.0, 255.0) as u8;
            }

            let alpha = (pa[3] as f32 * (1.0 - t_bal) + pb[3] as f32 * t_bal) as u8;
            out.put_pixel(x, y, Rgba([out_ch[0], out_ch[1], out_ch[2], alpha]));
        }
    }
    out
}

fn call_webui_img2img(
    img_a: &RgbaImage,
    img_b: &RgbaImage,
    balance: f32,
    denoising: f32,
    prompt: &str,
    neg_prompt: &str,
    steps: u32,
    seed: i64,
    api_url: &str,
) -> Result<RgbaImage, String> {
    let base = compute_frequency_morph(img_a, img_b, balance, 0.4);
    let temp_input = std::env::temp_dir().join("forge_sd_init.png");
    base.save_with_format(&temp_input, image::ImageFormat::Png)
        .map_err(|e| format!("Erreur sauvegarde image temporaire : {}", e))?;

    let ps_b64 = format!(
        "[Convert]::ToBase64String([IO.File]::ReadAllBytes('{}'))",
        temp_input.display()
    );
    let b64_out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &ps_b64])
        .output()
        .map_err(|e| format!("Erreur encodage base64 : {}", e))?;

    let b64_str = String::from_utf8_lossy(&b64_out.stdout).trim().to_string();
    if b64_str.is_empty() {
        return Err("Échec de l'encodage de l'image de départ en base64.".into());
    }

    let payload = serde_json::json!({
        "init_images": [format!("data:image/png;base64,{}", b64_str)],
        "prompt": prompt,
        "negative_prompt": neg_prompt,
        "denoising_strength": denoising,
        "steps": steps,
        "seed": seed,
        "width": 512,
        "height": 512
    });

    let temp_json = std::env::temp_dir().join("forge_sd_payload.json");
    std::fs::write(&temp_json, payload.to_string())
        .map_err(|e| format!("Erreur écriture payload JSON : {}", e))?;

    let endpoint = format!("{}/sdapi/v1/img2img", api_url.trim_end_matches('/'));
    let curl_res = std::process::Command::new("curl.exe")
        .args([
            "-s",
            "-X", "POST",
            "-H", "Content-Type: application/json",
            "-d", &format!("@{}", temp_json.display()),
            "-m", "120",
            &endpoint,
        ])
        .output()
        .map_err(|e| format!("Erreur exécution curl : {}", e))?;

    if !curl_res.status.success() || curl_res.stdout.is_empty() {
        return Err(format!("Serveur WebUI injoignable sur {}. Vérifiez que WebUI est lancé avec l'option --api.", endpoint));
    }

    let parsed: serde_json::Value = serde_json::from_slice(&curl_res.stdout)
        .map_err(|e| format!("Erreur décodage JSON serveur : {}", e))?;

    if let Some(images) = parsed.get("images").and_then(|i| i.as_array()) {
        if let Some(first) = images.first().and_then(|s| s.as_str()) {
            let clean_b64 = first.split(',').last().unwrap_or(first);
            let ps_decode = format!(
                "[IO.File]::WriteAllBytes('{}', [Convert]::FromBase64String('{}'))",
                temp_input.display(), clean_b64
            );
            let _ = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &ps_decode])
                .output();

            if let Ok(loaded) = image::open(&temp_input) {
                return Ok(loaded.to_rgba8());
            }
        }
    }

    Err("Réponse inattendue de l'API WebUI (aucune image retournée).".into())
}

fn call_sd_cpp_vulkan(
    img_a: &RgbaImage,
    img_b: &RgbaImage,
    balance: f32,
    denoising: f32,
    prompt: &str,
    neg_prompt: &str,
    steps: u32,
    seed: i64,
    pause_gate: &Arc<AutoPauseGate>,
) -> Result<RgbaImage, String> {
    let sd_exe = std::path::Path::new("tools/sd.exe");
    if !sd_exe.exists() {
        return Err("Moteur sd.exe (Vulkan GPU AMD) non détecté dans 'tools/sd.exe'. Utilisez le mode 'Fusion Neurale Fréquentielle' immédiat ou lancez votre WebUI local.".into());
    }

    let base = compute_frequency_morph(img_a, img_b, balance, 0.4);
    let temp_input = std::env::temp_dir().join("forge_sdcpp_init.png");
    let temp_output = std::env::temp_dir().join("forge_sdcpp_out.png");

    base.save_with_format(&temp_input, image::ImageFormat::Png)
        .map_err(|e| format!("Erreur enregistrement image temporaire : {}", e))?;

    let strength_str = format!("{:.2}", denoising);
    let steps_str = format!("{}", steps);
    let seed_str = format!("{}", seed);

    let never = AtomicBool::new(false);
    pause_gate.wait_if_paused(&never, &never);

    let mut cmd = std::process::Command::new("tools/sd.exe");
    cmd.args([
        "-M", "img2img",
        "-i", &temp_input.to_string_lossy(),
        "-o", &temp_output.to_string_lossy(),
        "-p", prompt,
        "-n", neg_prompt,
        "--strength", &strength_str,
        "--steps", &steps_str,
        "-s", &seed_str,
    ])
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::piped());

    let child = cmd
        .spawn()
        .map_err(|e| format!("Erreur lancement sd.exe : {}", e))?;
    let pid = child.id();
    pause_gate.register_child_pid(pid);
    let res = child
        .wait_with_output()
        .map_err(|e| format!("Erreur exécution sd.exe : {}", e));
    pause_gate.unregister_child_pid(pid);
    let res = res?;
    if !res.status.success() {
        let err_txt = String::from_utf8_lossy(&res.stderr);
        return Err(format!("Échec exécution sd.exe : {}", err_txt));
    }

    if temp_output.exists() {
        if let Ok(loaded) = image::open(&temp_output) {
            return Ok(loaded.to_rgba8());
        }
    }

    Err("Le processus sd.exe n'a pas produit de fichier de sortie valide.".into())
}
