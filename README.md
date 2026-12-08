# Forge Hub

Hub d'utilitaires multimédia et système natif développé en **Rust** (`eframe` / `egui`), conçu pour être rapide, modulaire et léger, avec accélération matérielle GPU et gestion intelligente des ressources système.

## Fonctionnalités disponibles

### 🗜 Réduction vidéo
- Compression vidéo par **taille cible (Mo)** (ex. Discord, WhatsApp, personnalisé) ou par **qualité constante (CRF)**.
- Encodage **double passe** et comparateur HD.
- Accélération matérielle GPU (**AMD AMF**, **NVIDIA NVENC**, **Intel QSV**) et encodage CPU (**x264**, **x265**, **SVT-AV1**).
- Options audio (conservation, bitrate, normalisation, downmix stéréo) et suppression des métadonnées.

### ✨ Amélioration vidéo
- **Upscaling vidéo** (ex. 720p → 1440p / 4K) via shaders GLSL (`assets/shaders/` : FSRCNNX, Anime4K, FSR, Adaptive Sharpen) ou modèles IA (**Real-ESRGAN** via Vulkan).
- **Frame Generation / Interpolation** (ex. 30 → 60 / 120 FPS) via **RIFE** (`rife-ncnn-vulkan`).
- Aperçu avec **loupe 1:1**.

### 🎨 Mixeur d'images
- Fusion et composition créative d'illustrations, autocollants et textures en local.
- Export en **PNG** ou **WebP**.

### ⚙️ Gestion matérielle & Système
- **Détection matérielle automatique** (CPU, RAM, GPU AMD/NVIDIA/Intel) et profils de performance (**Éco**, **Auto**, **Turbo**).
- **Resource Guard (Auto-Pause)** : surveillance de la charge CPU, RAM et GPU avec mise en pause automatique et libération mémoire en cas de saturation.
- **Sauvegarde de session** et reprise après interruption.
- **Personnalisation** : thèmes sombres (*Zinc*, *Slate*, *OLED Noir profond*) et actions post-traitement (ouvrir le dossier de sortie, signal sonore, mise en veille du PC).

## Modules prévus (en cours de développement)

- **Vidéo & Audio** : Convertisseur vidéo, Extraction de frames, Images vers vidéo.
- **Images & IA** : Convertisseur d'images, Détourage automatique, Détection de contours, Séparation d'éléments.
- **Fichiers & Outils** : Compression de fichiers (7z/Zip/Tar), Téléchargement média.
- **Système & Réseau** : Analyseur Wi-Fi, Informations système, État des disques (S.M.A.R.T.).

## Prérequis

1. **Rust & Cargo** (édition 2021) — [rustup.rs](https://rustup.rs/)
2. **FFmpeg & FFprobe** : installés dans le `PATH` système (ou renseignés dans les paramètres de l'application).
3. **Outils IA optionnels** (à placer dans `tools/` ou à configurer dans les paramètres) :
   - `tools/realesrgan/realesrgan-ncnn-vulkan.exe` (avec son dossier `models/`) pour l'upscaling Real-ESRGAN.
   - `tools/rife/rife-ncnn-vulkan.exe` (avec ses dossiers de modèles, ex. `rife-v4.6/`, `rife-anime/`) pour l'interpolation de frames RIFE.

## Compilation et lancement

```powershell
# Compiler en mode release (optimisé)
cargo build --release

# Lancer directement l'application
cargo run --release
```

L'exécutable compilé se trouve dans `target\release\forge-hub.exe`.

## Structure du projet

```text
.
├── assets/
│   └── shaders/        # Shaders GLSL pour l'upscaling (FSR, FSRCNNX, Anime4K, etc.)
├── src/                # Code source Rust de Forge Hub
│   ├── main.rs         # Point d'entrée et boucle principale eframe/egui
│   ├── hub.rs          # Catalogue des modules et page d'accueil
│   ├── video_compressor.rs
│   ├── video_upscaler.rs
│   ├── image_mixer.rs
│   ├── hardware.rs     # Détection matériel et calibration auto
│   ├── resource_guard.rs
│   └── settings.rs     # Chargement/sauvegarde de settings.json
├── tools/              # Binaires externes (Real-ESRGAN, RIFE) - non suivis par Git
├── sortie/             # Dossier de sortie par défaut - non suivi par Git
├── Cargo.toml
└── Cargo.lock
```
