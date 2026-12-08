use egui::{ColorImage, Context, TextureFilter, TextureHandle, TextureOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct DualFrame {
    pub orig: ColorImage,
    pub comp: ColorImage,
}

enum PreviewMetaEvent {
    NativeStill {
        orig: ColorImage,
        comp: ColorImage,
        width: usize,
        height: usize,
    },
    SliceEncoded {
        encode_secs: f32,
    },
    Error(String),
}

#[derive(Clone)]
struct UpscalePreviewParams {
    ffmpeg_bin: String,
    video_path: PathBuf,
    duration_secs: f64,
    target_w: u32,
    target_h: u32,
    preview_fps: u32,
    pre_input_args: Vec<String>,
    vf_filter: String,
    actual_encoder_args: Vec<String>,
    left_label: String,
    right_label: String,
}

pub struct VideoPlayer {
    pub is_playing: bool,
    pub is_loading: bool,
    pub is_fullscreen: bool,
    #[allow(dead_code)]
    pub is_split_mode: bool,
    pub split_position: f32, // 0.0 à 1.0 (barre de comparaison)
    pub is_dragging_split: bool,

    // Étiquettes personnalisables (Compresseur vs Upscaler)
    pub left_label: String,
    pub right_label: String,

    // Mode Loupe & Zoom pixel-à-pixel (pour l'upscaling 1080p/1440p/4K)
    pub zoom_level: f32,      // 1.0 .. 6.0
    pub pan_uv: [f32; 2],     // centre de vue normalisé [0.0..1.0, 0.0..1.0]
    pub loupe_enabled: bool,  // loupe flottante au survol de la souris
    pub loupe_zoom: f32,      // facteur de grossissement de la loupe (2.0..6.0)
    pub still_native_mode: bool, // true = afficher la frame native pleine résolution (ex. 2560x1440)
    pub native_dims: (usize, usize),
    pub last_encode_secs: Option<f32>,
    pub last_error: Option<String>,

    pub current_time_secs: f32,
    pub duration_secs: f32,
    pub start_offset_secs: f64,
    pub fps: f32,
    pub width: usize,
    pub height: usize,
    pub status: String,

    // Textures vidéo synchronisées à l'image près
    current_orig_texture: Option<TextureHandle>,
    current_comp_texture: Option<TextureHandle>,

    // Textures fixes à la résolution cible native (pour inspection pixel-à-pixel / loupe)
    native_orig_texture: Option<TextureHandle>,
    native_comp_texture: Option<TextureHandle>,

    frame_rx: Option<mpsc::Receiver<DualFrame>>,
    meta_rx: Option<mpsc::Receiver<PreviewMetaEvent>>,
    active_child: Arc<Mutex<Option<Child>>>,

    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,

    last_frame_instant: Instant,
    frame_interval: Duration,

    last_ffmpeg_bin: String,
    last_video_path: PathBuf,
    last_scale_filter: Option<String>,
    last_crop_filter: Option<String>,
    last_encoder_args: Vec<String>,
    last_compress_dims: (usize, usize),
    last_compress_labels: (String, String),
    last_upscale_params: Option<UpscalePreviewParams>,
}

impl Default for VideoPlayer {
    fn default() -> Self {
        Self {
            is_playing: false,
            is_loading: false,
            is_fullscreen: false,
            is_split_mode: true,
            split_position: 0.5,
            is_dragging_split: false,
            left_label: "ORIGINAL".to_string(),
            right_label: "COMPRESSÉ (RENDU RÉEL)".to_string(),
            zoom_level: 1.0,
            pan_uv: [0.5, 0.5],
            loupe_enabled: true,
            loupe_zoom: 3.0,
            still_native_mode: false,
            native_dims: (0, 0),
            last_encode_secs: None,
            last_error: None,
            current_time_secs: 0.0,
            duration_secs: 4.0,
            start_offset_secs: 0.0,
            fps: 24.0,
            width: 1280,
            height: 720,
            status: "Prêt".to_string(),
            current_orig_texture: None,
            current_comp_texture: None,
            native_orig_texture: None,
            native_comp_texture: None,
            frame_rx: None,
            meta_rx: None,
            active_child: Arc::new(Mutex::new(None)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            last_frame_instant: Instant::now(),
            frame_interval: Duration::from_millis(41),
            last_ffmpeg_bin: "ffmpeg".to_string(),
            last_video_path: PathBuf::new(),
            last_scale_filter: None,
            last_crop_filter: None,
            last_encoder_args: Vec::new(),
            last_compress_dims: (1280, 720),
            last_compress_labels: ("ORIGINAL".to_string(), "COMPRESSÉ (RENDU RÉEL)".to_string()),
            last_upscale_params: None,
        }
    }
}

fn native_texture_options() -> TextureOptions {
    TextureOptions {
        magnification: TextureFilter::Nearest,
        minification: TextureFilter::Linear,
        ..Default::default()
    }
}

impl VideoPlayer {
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.stop_flag = Arc::new(AtomicBool::new(true));
        self.pause_flag = Arc::new(AtomicBool::new(false));
        self.is_playing = false;
        self.is_loading = false;
        self.frame_rx = None;
        self.meta_rx = None;
    }

    pub fn close_and_clear(&mut self) {
        self.stop();
        self.current_orig_texture = None;
        self.current_comp_texture = None;
        self.native_orig_texture = None;
        self.native_comp_texture = None;
        self.native_dims = (0, 0);
        self.last_error = None;
        self.last_encode_secs = None;
    }

    pub fn toggle_pause(&mut self) {
        if self.is_playing {
            let paused = self.pause_flag.load(Ordering::SeqCst);
            self.pause_flag.store(!paused, Ordering::SeqCst);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.pause_flag.load(Ordering::SeqCst)
    }

    pub fn orig_texture(&self) -> Option<&TextureHandle> {
        self.current_orig_texture.as_ref()
    }

    pub fn comp_texture(&self) -> Option<&TextureHandle> {
        self.current_comp_texture.as_ref()
    }

    pub fn native_orig_texture(&self) -> Option<&TextureHandle> {
        self.native_orig_texture.as_ref()
    }

    pub fn native_comp_texture(&self) -> Option<&TextureHandle> {
        self.native_comp_texture.as_ref()
    }

    pub fn has_any_visual(&self) -> bool {
        self.is_playing
            || self.is_loading
            || self.current_orig_texture.is_some()
            || self.current_comp_texture.is_some()
            || self.native_orig_texture.is_some()
            || self.native_comp_texture.is_some()
            || self.last_error.is_some()
    }

    pub fn reset_zoom(&mut self) {
        self.zoom_level = 1.0;
        self.pan_uv = [0.5, 0.5];
    }

    /// Charge directement une paire d'images fixes à la résolution cible native (utile pour Real-ESRGAN).
    pub fn set_static_native_pair(
        &mut self,
        ctx: &Context,
        orig: ColorImage,
        comp: ColorImage,
        left_label: String,
        right_label: String,
        status: String,
        encode_secs: f32,
    ) {
        self.stop();
        self.native_dims = (comp.size[0], comp.size[1]);
        self.left_label = left_label;
        self.right_label = right_label;
        self.status = status;
        self.last_encode_secs = Some(encode_secs);
        self.last_error = None;
        self.still_native_mode = true;

        let opts = native_texture_options();
        if let Some(tex) = &mut self.native_orig_texture {
            tex.set(orig, opts);
        } else {
            self.native_orig_texture = Some(ctx.load_texture("player_native_orig_tex", orig, opts));
        }
        if let Some(tex) = &mut self.native_comp_texture {
            tex.set(comp, opts);
        } else {
            self.native_comp_texture = Some(ctx.load_texture("player_native_comp_tex", comp, opts));
        }
    }

    pub fn seek_relative(&mut self, delta_secs: f64) {
        let new_start = (self.start_offset_secs + delta_secs).max(0.0);
        self.start_offset_secs = new_start;

        if let Some(up) = self.last_upscale_params.clone() {
            self.play_upscale_preview(
                &up.ffmpeg_bin,
                &up.video_path,
                new_start,
                up.duration_secs,
                up.target_w,
                up.target_h,
                up.preview_fps,
                up.pre_input_args,
                up.vf_filter,
                up.actual_encoder_args,
                up.left_label,
                up.right_label,
            );
            return;
        }

        let bin = self.last_ffmpeg_bin.clone();
        let path = self.last_video_path.clone();
        let scale = self.last_scale_filter.clone();
        let crop = self.last_crop_filter.clone();
        let enc_args = self.last_encoder_args.clone();
        let d = self.duration_secs as f64;
        let (dw, dh) = self.last_compress_dims;
        let (ll, rl) = self.last_compress_labels.clone();

        self.play_synchronized_preview_with_meta(
            &bin,
            &path,
            new_start,
            d,
            dw,
            dh,
            scale.as_deref(),
            crop.as_deref(),
            enc_args,
            ll,
            rl,
        );
    }

    pub fn update(&mut self, ctx: &Context) {
        if !self.is_playing && !self.is_loading {
            return;
        }

        // 1. Toujours traiter les métadonnées (still natif, durée d'encodage, erreurs)
        if let Some(mrx) = &self.meta_rx {
            while let Ok(ev) = mrx.try_recv() {
                match ev {
                    PreviewMetaEvent::SliceEncoded { encode_secs } => {
                        self.last_encode_secs = Some(encode_secs);
                    }
                    PreviewMetaEvent::NativeStill {
                        orig,
                        comp,
                        width,
                        height,
                    } => {
                        self.native_dims = (width, height);
                        let opts = native_texture_options();
                        if let Some(tex) = &mut self.native_orig_texture {
                            tex.set(orig, opts);
                        } else {
                            self.native_orig_texture =
                                Some(ctx.load_texture("player_native_orig_tex", orig, opts));
                        }
                        if let Some(tex) = &mut self.native_comp_texture {
                            tex.set(comp, opts);
                        } else {
                            self.native_comp_texture =
                                Some(ctx.load_texture("player_native_comp_tex", comp, opts));
                        }
                    }
                    PreviewMetaEvent::Error(err) => {
                        self.is_loading = false;
                        self.is_playing = false;
                        self.last_error = Some(err.clone());
                        self.status = format!("Erreur aperçu : {}", err);
                    }
                }
            }
        }

        // 2. Cadencer les frames vidéo à exactement 24 FPS (et figer en pause)
        let now = Instant::now();
        if self.is_playing
            && !self.is_paused()
            && now.duration_since(self.last_frame_instant) >= self.frame_interval
        {
            if let Some(frx) = &self.frame_rx {
                if let Ok(dual_frame) = frx.try_recv() {
                    self.is_loading = false;
                    self.last_frame_instant = now;
                    self.current_time_secs =
                        (self.current_time_secs + self.frame_interval.as_secs_f32())
                            % self.duration_secs.max(0.1);

                    let vid_opts = native_texture_options();
                    if let Some(tex) = &mut self.current_orig_texture {
                        tex.set(dual_frame.orig, vid_opts);
                    } else {
                        self.current_orig_texture =
                            Some(ctx.load_texture("player_orig_tex", dual_frame.orig, vid_opts));
                    }

                    if let Some(tex) = &mut self.current_comp_texture {
                        tex.set(dual_frame.comp, vid_opts);
                    } else {
                        self.current_comp_texture =
                            Some(ctx.load_texture("player_comp_tex", dual_frame.comp, vid_opts));
                    }
                }
            }
        }

        if self.is_playing || self.is_loading {
            let poll_ms = if self.fps > 30.0 { 8 } else { 16 };
            ctx.request_repaint_after(Duration::from_millis(poll_ms));
        }
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub fn play_synchronized_preview(
        &mut self,
        ffmpeg_bin: &str,
        video_path: &Path,
        start_secs: f64,
        duration_secs: f64,
        scale_filter: Option<&str>,
        crop_filter: Option<&str>,
        actual_encoder_args: Vec<String>,
    ) {
        self.play_synchronized_preview_with_meta(
            ffmpeg_bin,
            video_path,
            start_secs,
            duration_secs,
            1280,
            720,
            scale_filter,
            crop_filter,
            actual_encoder_args,
            "ORIGINAL".to_string(),
            "COMPRESSÉ (RENDU RÉEL)".to_string(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn play_synchronized_preview_with_meta(
        &mut self,
        ffmpeg_bin: &str,
        video_path: &Path,
        start_secs: f64,
        duration_secs: f64,
        native_w: usize,
        native_h: usize,
        scale_filter: Option<&str>,
        crop_filter: Option<&str>,
        actual_encoder_args: Vec<String>,
        left_label: String,
        right_label: String,
    ) {
        self.stop();

        self.last_upscale_params = None;
        self.still_native_mode = false;
        self.left_label = left_label.clone();
        self.right_label = right_label.clone();
        self.last_error = None;
        self.last_encode_secs = None;

        self.last_ffmpeg_bin = ffmpeg_bin.to_string();
        self.last_video_path = video_path.to_path_buf();
        self.last_scale_filter = scale_filter.map(|s| s.to_string());
        self.last_crop_filter = crop_filter.map(|s| s.to_string());
        self.last_encoder_args = actual_encoder_args.clone();
        self.last_compress_dims = (native_w.clamp(320, 3840), native_h.clamp(180, 2160));
        self.last_compress_labels = (left_label, right_label);
        self.start_offset_secs = start_secs;

        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.pause_flag = Arc::new(AtomicBool::new(false));

        self.is_playing = true;
        self.is_loading = true;
        self.current_time_secs = 0.0;
        self.duration_secs = duration_secs as f32;
        self.status = "Génération de l'aperçu HD réel en cours...".to_string();

        let target_fps = 24.0_f32;
        self.fps = target_fps;
        self.frame_interval = Duration::from_millis((1000.0 / target_fps) as u64);

        let render_w = 1280;
        let render_h = 720;
        self.width = render_w;
        self.height = render_h;

        let still_w = self.last_compress_dims.0;
        let still_h = self.last_compress_dims.1;

        let (frame_tx, frame_rx) = mpsc::channel();
        let (meta_tx, meta_rx) = mpsc::channel();
        self.frame_rx = Some(frame_rx);
        self.meta_rx = Some(meta_rx);

        let bin = ffmpeg_bin.to_string();
        let path = video_path.to_string_lossy().to_string();
        let stop_flag = Arc::clone(&self.stop_flag);
        let pause_flag = Arc::clone(&self.pause_flag);
        let child_slot = Arc::clone(&self.active_child);

        let scale_f = scale_filter.map(|s| s.to_string());
        let crop_f = crop_filter.map(|s| s.to_string());

        thread::spawn(move || {
            let slice_id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let slice_path = std::env::temp_dir()
                .join(format!("forge_prev_{}_{}.mp4", std::process::id(), slice_id));

            let enc_start = Instant::now();

            // Étape 1 : Encodage express de la tranche avec les réglages EXACTS
            let mut slice_args = vec![
                "-y".to_string(),
                "-ss".to_string(),
                format!("{:.2}", start_secs.max(0.0)),
                "-i".to_string(),
                path.clone(),
                "-t".to_string(),
                format!("{:.2}", duration_secs.max(1.0)),
                "-an".to_string(),
            ];

            let mut vfilters = Vec::new();
            if let Some(c) = &crop_f {
                vfilters.push(c.clone());
            }
            if let Some(s) = &scale_f {
                vfilters.push(s.clone());
            }
            if !vfilters.is_empty() {
                slice_args.extend(["-vf".to_string(), vfilters.join(",")]);
            }

            if !actual_encoder_args.is_empty() {
                slice_args.extend(actual_encoder_args);
            } else {
                slice_args.extend([
                    "-c:v".to_string(),
                    "libx264".to_string(),
                    "-preset".to_string(),
                    "fast".to_string(),
                    "-crf".to_string(),
                    "23".to_string(),
                ]);
            }

            slice_args.push(slice_path.to_string_lossy().to_string());

            let mut enc_cmd = Command::new(&bin);
            enc_cmd
                .args(&slice_args)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            enc_cmd.creation_flags(CREATE_NO_WINDOW);

            if let Ok(enc_child) = enc_cmd.spawn() {
                if let Ok(mut guard) = child_slot.lock() {
                    *guard = Some(enc_child);
                }

                loop {
                    if stop_flag.load(Ordering::SeqCst) {
                        kill_active_child(&child_slot);
                        let _ = std::fs::remove_file(&slice_path);
                        return;
                    }
                    if let Ok(mut guard) = child_slot.lock() {
                        if let Some(child) = guard.as_mut() {
                            if let Ok(Some(_)) = child.try_wait() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(15));
                }
            }

            // Fallback logiciel si le codec GPU a échoué sur cette tranche
            if !slice_path.exists() {
                let mut fallback_args = vec![
                    "-y".to_string(),
                    "-ss".to_string(),
                    format!("{:.2}", start_secs.max(0.0)),
                    "-i".to_string(),
                    path.clone(),
                    "-t".to_string(),
                    format!("{:.2}", duration_secs.max(1.0)),
                    "-an".to_string(),
                ];
                if !vfilters.is_empty() {
                    fallback_args.extend(["-vf".to_string(), vfilters.join(",")]);
                }
                fallback_args.extend([
                    "-c:v".to_string(),
                    "libx264".to_string(),
                    "-preset".to_string(),
                    "fast".to_string(),
                    "-crf".to_string(),
                    "23".to_string(),
                    slice_path.to_string_lossy().to_string(),
                ]);
                let mut fb_cmd = Command::new(&bin);
                fb_cmd
                    .args(&fallback_args)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(windows)]
                fb_cmd.creation_flags(CREATE_NO_WINDOW);
                if let Ok(mut fb_child) = fb_cmd.spawn() {
                    let _ = fb_child.wait();
                }
            }

            if !slice_path.exists() {
                let _ = meta_tx.send(PreviewMetaEvent::Error(
                    "Impossible de générer l'aperçu vidéo".to_string(),
                ));
                return;
            }

            let encode_secs = enc_start.elapsed().as_secs_f32();
            let _ = meta_tx.send(PreviewMetaEvent::SliceEncoded { encode_secs });

            if let Some((orig_still, comp_still)) = extract_native_still_pair(
                &bin,
                &path,
                &slice_path,
                start_secs,
                0.0,
                still_w,
                still_h,
            ) {
                let _ = meta_tx.send(PreviewMetaEvent::NativeStill {
                    orig: orig_still,
                    comp: comp_still,
                    width: still_w,
                    height: still_h,
                });
            }

            if stop_flag.load(Ordering::SeqCst) {
                let _ = std::fs::remove_file(&slice_path);
                return;
            }

            stream_synchronized_pair(
                &bin,
                &path,
                &slice_path,
                start_secs,
                duration_secs,
                target_fps as u32,
                render_w,
                render_h,
                false,
                &stop_flag,
                &pause_flag,
                &child_slot,
                &frame_tx,
            );

            let _ = std::fs::remove_file(&slice_path);
        });
    }

    /// Lance un aperçu comparatif à partir d'une tranche déjà rendue (ex. RIFE Vulkan 60 FPS)
    /// avec lecture synchronisée jusqu'à 60 FPS + extraction de la paire native pour la Loupe 1:1.
    #[allow(clippy::too_many_arguments)]
    pub fn play_precomputed_slice_preview(
        &mut self,
        ffmpeg_bin: &str,
        orig_video_path: &Path,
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
    ) {
        self.stop();

        self.last_upscale_params = None;
        self.left_label = left_label;
        self.right_label = right_label;
        self.start_offset_secs = start_secs;
        self.last_error = None;
        self.last_encode_secs = Some(encode_secs);

        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.pause_flag = Arc::new(AtomicBool::new(false));

        self.is_playing = true;
        self.is_loading = true;
        self.current_time_secs = 0.0;
        self.duration_secs = duration_secs as f32;
        self.status = status;

        let clamped_fps = preview_fps.clamp(24, 60);
        self.fps = clamped_fps as f32;
        self.frame_interval = Duration::from_micros(1_000_000 / clamped_fps as u64);

        let (render_w, render_h) = if clamped_fps > 30 {
            (960, 540)
        } else {
            (1280, 720)
        };
        self.width = render_w;
        self.height = render_h;

        let (frame_tx, frame_rx) = mpsc::channel();
        let (meta_tx, meta_rx) = mpsc::channel();
        self.frame_rx = Some(frame_rx);
        self.meta_rx = Some(meta_rx);

        let bin = ffmpeg_bin.to_string();
        let orig_path = orig_video_path.to_string_lossy().to_string();
        let stop_flag = Arc::clone(&self.stop_flag);
        let pause_flag = Arc::clone(&self.pause_flag);
        let child_slot = Arc::clone(&self.active_child);

        thread::spawn(move || {
            let still_w = target_w.clamp(320, 3840) as usize;
            let still_h = target_h.clamp(180, 2160) as usize;

            // Frame 0 du slice == exactement frame 0 après `-ss start_secs` sur l'original (y compris avec RIFE,
            // où la frame 0 est toujours une image clé réelle et jamais une frame interpolée intermédiaire).
            if let Some((orig_still, up_still)) = extract_native_still_pair(
                &bin,
                &orig_path,
                &slice_path,
                start_secs,
                0.0,
                still_w,
                still_h,
            ) {
                let _ = meta_tx.send(PreviewMetaEvent::NativeStill {
                    orig: orig_still,
                    comp: up_still,
                    width: still_w,
                    height: still_h,
                });
            }

            if !stop_flag.load(Ordering::SeqCst) {
                stream_synchronized_pair(
                    &bin,
                    &orig_path,
                    &slice_path,
                    start_secs,
                    duration_secs,
                    clamped_fps,
                    render_w,
                    render_h,
                    true,
                    &stop_flag,
                    &pause_flag,
                    &child_slot,
                    &frame_tx,
                );
            }

            let _ = std::fs::remove_file(&slice_path);
        });
    }

    /// Lance un aperçu comparatif d'upscaling :
    /// 1) Encode un extrait de `duration_secs` à la vraie résolution cible (1080p/1440p/4K) avec le moteur GPU choisi,
    /// 2) Extrait une paire d'images fixes à la résolution cible NATIVE pour la Loupe pixel-à-pixel,
    /// 3) Diffuse les deux flux vidéo synchronisés en boucle (jusqu'à 60 FPS si Frame Generation active).
    #[allow(clippy::too_many_arguments)]
    pub fn play_upscale_preview(
        &mut self,
        ffmpeg_bin: &str,
        video_path: &Path,
        start_secs: f64,
        duration_secs: f64,
        target_w: u32,
        target_h: u32,
        preview_fps: u32,
        pre_input_args: Vec<String>,
        vf_filter: String,
        actual_encoder_args: Vec<String>,
        left_label: String,
        right_label: String,
    ) {
        self.stop();

        self.left_label = left_label.clone();
        self.right_label = right_label.clone();
        self.start_offset_secs = start_secs;
        self.last_error = None;
        self.last_encode_secs = None;

        let clamped_fps = preview_fps.clamp(24, 60);

        self.last_upscale_params = Some(UpscalePreviewParams {
            ffmpeg_bin: ffmpeg_bin.to_string(),
            video_path: video_path.to_path_buf(),
            duration_secs,
            target_w,
            target_h,
            preview_fps: clamped_fps,
            pre_input_args: pre_input_args.clone(),
            vf_filter: vf_filter.clone(),
            actual_encoder_args: actual_encoder_args.clone(),
            left_label,
            right_label,
        });

        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.pause_flag = Arc::new(AtomicBool::new(false));

        self.is_playing = true;
        self.is_loading = true;
        self.current_time_secs = 0.0;
        self.duration_secs = duration_secs as f32;
        self.status = format!(
            "Rendu de l'aperçu {}×{} @ {} FPS en cours...",
            target_w, target_h, clamped_fps
        );

        let target_fps = clamped_fps as f32;
        self.fps = target_fps;
        self.frame_interval = Duration::from_micros(1_000_000 / clamped_fps as u64);

        let (render_w, render_h) = if clamped_fps > 30 {
            (960, 540)
        } else {
            (1280, 720)
        };
        self.width = render_w;
        self.height = render_h;

        let (frame_tx, frame_rx) = mpsc::channel();
        let (meta_tx, meta_rx) = mpsc::channel();
        self.frame_rx = Some(frame_rx);
        self.meta_rx = Some(meta_rx);

        let bin = ffmpeg_bin.to_string();
        let path = video_path.to_string_lossy().to_string();
        let stop_flag = Arc::clone(&self.stop_flag);
        let pause_flag = Arc::clone(&self.pause_flag);
        let child_slot = Arc::clone(&self.active_child);

        thread::spawn(move || {
            let slice_id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let slice_path = std::env::temp_dir().join(format!(
                "forge_up_prev_{}_{}.mp4",
                std::process::id(),
                slice_id
            ));

            let enc_start = Instant::now();

            // Étape 1 : Encodage de la tranche avec le pipeline d'upscaling EXACT
            let mut slice_args = vec!["-y".to_string(), "-hide_banner".to_string(), "-v".to_string(), "error".to_string()];
            slice_args.extend(pre_input_args);
            slice_args.extend([
                "-ss".to_string(),
                format!("{:.2}", start_secs.max(0.0)),
                "-i".to_string(),
                path.clone(),
                "-t".to_string(),
                format!("{:.2}", duration_secs.max(1.0)),
                "-an".to_string(),
                "-vf".to_string(),
                vf_filter,
            ]);
            slice_args.extend(actual_encoder_args);
            slice_args.push(slice_path.to_string_lossy().to_string());

            let mut enc_cmd = Command::new(&bin);
            enc_cmd
                .args(&slice_args)
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            enc_cmd.creation_flags(CREATE_NO_WINDOW);

            let stderr_msg: String;
            let mut enc_ok = false;

            match enc_cmd.spawn() {
                Ok(mut enc_child) => {
                    let stderr_opt = enc_child.stderr.take();
                    if let Ok(mut guard) = child_slot.lock() {
                        *guard = Some(enc_child);
                    }

                    let stderr_thread = thread::spawn(move || {
                        let mut s = String::new();
                        if let Some(mut se) = stderr_opt {
                            let _ = se.read_to_string(&mut s);
                        }
                        s
                    });

                    loop {
                        if stop_flag.load(Ordering::SeqCst) {
                            kill_active_child(&child_slot);
                            let _ = stderr_thread.join();
                            let _ = std::fs::remove_file(&slice_path);
                            return;
                        }
                        if let Ok(mut guard) = child_slot.lock() {
                            if let Some(child) = guard.as_mut() {
                                if let Ok(Some(st)) = child.try_wait() {
                                    enc_ok = st.success();
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                        thread::sleep(Duration::from_millis(15));
                    }
                    stderr_msg = stderr_thread.join().unwrap_or_default();
                }
                Err(e) => {
                    stderr_msg = format!("Impossible de lancer FFmpeg: {}", e);
                }
            }

            if !enc_ok || !slice_path.exists() {
                let short_err = stderr_msg
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("Échec du filtre d'upscaling GPU")
                    .to_string();
                let _ = meta_tx.send(PreviewMetaEvent::Error(short_err));
                let _ = std::fs::remove_file(&slice_path);
                return;
            }

            let encode_secs = enc_start.elapsed().as_secs_f32();
            let _ = meta_tx.send(PreviewMetaEvent::SliceEncoded { encode_secs });

            // Étape 2 : Extraction d'une paire d'images fixes synchronisées à l'image exacte
            // (frame 0 du slice == frame 0 à start_secs sur l'original) pour la Loupe pixel-à-pixel.
            let still_w = target_w.clamp(320, 3840) as usize;
            let still_h = target_h.clamp(180, 2160) as usize;

            if let Some((orig_still, up_still)) = extract_native_still_pair(
                &bin,
                &path,
                &slice_path,
                start_secs,
                0.0,
                still_w,
                still_h,
            ) {
                let _ = meta_tx.send(PreviewMetaEvent::NativeStill {
                    orig: orig_still,
                    comp: up_still,
                    width: still_w,
                    height: still_h,
                });
            }

            if stop_flag.load(Ordering::SeqCst) {
                let _ = std::fs::remove_file(&slice_path);
                return;
            }

            // Étape 3 : Flux vidéo comparatif synchronisé en boucle
            stream_synchronized_pair(
                &bin,
                &path,
                &slice_path,
                start_secs,
                duration_secs,
                target_fps as u32,
                render_w,
                render_h,
                true,
                &stop_flag,
                &pause_flag,
                &child_slot,
                &frame_tx,
            );

            let _ = std::fs::remove_file(&slice_path);
        });
    }
}

fn kill_active_child(child_slot: &Arc<Mutex<Option<Child>>>) {
    if let Ok(mut guard) = child_slot.lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Extrait 1 frame de l'original (redimensionné en bilinéaire standard) et 1 frame de la tranche upscalée
/// à la résolution cible native complète pour inspection Loupe 1:1.
fn extract_native_still_pair(
    ffmpeg_bin: &str,
    orig_path: &str,
    upscaled_slice_path: &Path,
    orig_seek: f64,
    slice_seek: f64,
    w: usize,
    h: usize,
) -> Option<(ColorImage, ColorImage)> {
    let orig_img = extract_single_rgba_frame(
        ffmpeg_bin,
        orig_path,
        orig_seek,
        w,
        h,
        "bilinear",
    )?;
    let up_img = extract_single_rgba_frame(
        ffmpeg_bin,
        &upscaled_slice_path.to_string_lossy(),
        slice_seek,
        w,
        h,
        "lanczos",
    )?;
    Some((orig_img, up_img))
}

pub fn extract_single_rgba_frame(
    ffmpeg_bin: &str,
    video_path: &str,
    seek_secs: f64,
    w: usize,
    h: usize,
    scale_flags: &str,
) -> Option<ColorImage> {
    let vf = format!(
        "scale={w}:{h}:flags={flags}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2",
        w = w,
        h = h,
        flags = scale_flags
    );

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-hide_banner",
        "-v",
        "error",
        "-ss",
        &format!("{:.2}", seek_secs.max(0.0)),
        "-i",
        video_path,
        "-frames:v",
        "1",
        "-vf",
        &vf,
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let mut buf = vec![0u8; w * h * 4];
    let ok = stdout.read_exact(&mut buf).is_ok();
    let _ = child.wait();
    if ok {
        Some(ColorImage::from_rgba_unmultiplied([w, h], &buf))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_synchronized_pair(
    bin: &str,
    orig_path: &str,
    slice_path: &Path,
    start_secs: f64,
    duration_secs: f64,
    target_fps: u32,
    render_w: usize,
    render_h: usize,
    use_bilinear_orig: bool,
    stop_flag: &Arc<AtomicBool>,
    pause_flag: &Arc<AtomicBool>,
    child_slot: &Arc<Mutex<Option<Child>>>,
    tx: &mpsc::Sender<DualFrame>,
) {
    let orig_flags = if use_bilinear_orig {
        ":flags=bilinear"
    } else {
        ""
    };
    let play_filter = format!(
        "[0:v]fps={fps},scale={w}:{h}{orig_flags}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2[orig]; \
         [1:v]fps={fps},scale={w}:{h}:flags=lanczos:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2[comp]; \
         [orig][comp]hstack=inputs=2[out]",
        fps = target_fps,
        w = render_w,
        h = render_h,
        orig_flags = orig_flags,
    );

    let total_w = render_w * 2;
    let frame_bytes_count = total_w * render_h * 4;
    let mut buffer = vec![0u8; frame_bytes_count];
    let mut orig_buf = vec![0u8; render_w * render_h * 4];
    let mut comp_buf = vec![0u8; render_w * render_h * 4];

    while !stop_flag.load(Ordering::SeqCst) {
        let play_args = vec![
            "-ss".to_string(),
            format!("{:.2}", start_secs.max(0.0)),
            "-i".to_string(),
            orig_path.to_string(),
            "-i".to_string(),
            slice_path.to_string_lossy().to_string(),
            "-t".to_string(),
            format!("{:.2}", duration_secs.max(1.0)),
            "-filter_complex".to_string(),
            play_filter.clone(),
            "-map".to_string(),
            "[out]".to_string(),
            "-vcodec".to_string(),
            "rawvideo".to_string(),
            "-pix_fmt".to_string(),
            "rgba".to_string(),
            "-f".to_string(),
            "rawvideo".to_string(),
            "-".to_string(),
        ];

        let mut play_cmd = Command::new(bin);
        play_cmd
            .args(&play_args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        play_cmd.creation_flags(CREATE_NO_WINDOW);

        let Ok(mut play_child) = play_cmd.spawn() else {
            break;
        };

        let stdout_opt = play_child.stdout.take();
        if let Ok(mut guard) = child_slot.lock() {
            *guard = Some(play_child);
        }

        if let Some(mut stdout) = stdout_opt {
            while !stop_flag.load(Ordering::SeqCst) {
                while pause_flag.load(Ordering::SeqCst) {
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(30));
                }

                if stdout.read_exact(&mut buffer).is_err() {
                    break;
                }

                let row_stride_total = total_w * 4;
                let row_stride_half = render_w * 4;

                for y in 0..render_h {
                    let row_start = y * row_stride_total;
                    let orig_dest = y * row_stride_half;
                    orig_buf[orig_dest..orig_dest + row_stride_half]
                        .copy_from_slice(&buffer[row_start..row_start + row_stride_half]);

                    let comp_dest = y * row_stride_half;
                    let comp_src = row_start + row_stride_half;
                    comp_buf[comp_dest..comp_dest + row_stride_half]
                        .copy_from_slice(&buffer[comp_src..comp_src + row_stride_half]);
                }

                let orig_img =
                    ColorImage::from_rgba_unmultiplied([render_w, render_h], &orig_buf);
                let comp_img =
                    ColorImage::from_rgba_unmultiplied([render_w, render_h], &comp_buf);

                if tx
                    .send(DualFrame {
                        orig: orig_img,
                        comp: comp_img,
                    })
                    .is_err()
                {
                    stop_flag.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }

        kill_active_child(child_slot);
    }
}
