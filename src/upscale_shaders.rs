use std::fs;
use std::path::PathBuf;

const SHADER_FSR: &str = include_str!("../assets/shaders/FSR.glsl");
const SHADER_FSRCNNX_16: &str = include_str!("../assets/shaders/FSRCNNX_x2_16-0-4-1.glsl");
const SHADER_ANIME4K_CLAMP: &str = include_str!("../assets/shaders/Anime4K_Clamp_Highlights.glsl");
const SHADER_ANIME4K_RESTORE_VL: &str =
    include_str!("../assets/shaders/Anime4K_Restore_CNN_VL.glsl");
const SHADER_ANIME4K_DARKEN_HQ: &str = include_str!("../assets/shaders/Anime4K_Darken_HQ.glsl");
const SHADER_ANIME4K_THIN_HQ: &str = include_str!("../assets/shaders/Anime4K_Thin_HQ.glsl");
const SHADER_ANIME4K_UPSCALE_VL: &str =
    include_str!("../assets/shaders/Anime4K_Upscale_CNN_x2_VL.glsl");
const SHADER_ADAPTIVE_SHARPEN: &str = include_str!("../assets/shaders/adaptive-sharpen.glsl");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundledShader {
    Fsr1,
    Fsrcnnx16,
    Anime4kUpscale,
    Anime4kRestoreAndUpscale,
    AdaptiveSharpenOnly,
}

impl BundledShader {
    fn base_slug(&self) -> &'static str {
        match self {
            BundledShader::Fsr1 => "forge_FSR_v2",
            BundledShader::Fsrcnnx16 => "forge_FSRCNNX_16_v2",
            BundledShader::Anime4kUpscale => "forge_Anime4K_Up_VL_v2",
            BundledShader::Anime4kRestoreAndUpscale => "forge_Anime4K_HQ_VL_v2",
            BundledShader::AdaptiveSharpenOnly => "forge_AdaptiveSharpen_v2",
        }
    }

    fn base_content(&self) -> String {
        match self {
            BundledShader::Fsr1 => SHADER_FSR.to_string(),
            BundledShader::Fsrcnnx16 => SHADER_FSRCNNX_16.to_string(),
            BundledShader::Anime4kUpscale => {
                format!("{}\n\n{}\n", SHADER_ANIME4K_CLAMP, SHADER_ANIME4K_UPSCALE_VL)
            }
            // Pile officielle Anime4K v4 Mode A HQ : Clamp + Restore_CNN_VL + Darken_HQ + Thin_HQ + Upscale_CNN_x2_VL
            // Restaure nettement les traits flous 720p en 1440p/4K tout en gardant des couleurs 100 % fidèles !
            BundledShader::Anime4kRestoreAndUpscale => {
                format!(
                    "{}\n\n{}\n\n{}\n\n{}\n\n{}\n",
                    SHADER_ANIME4K_CLAMP,
                    SHADER_ANIME4K_RESTORE_VL,
                    SHADER_ANIME4K_DARKEN_HQ,
                    SHADER_ANIME4K_THIN_HQ,
                    SHADER_ANIME4K_UPSCALE_VL
                )
            }
            BundledShader::AdaptiveSharpenOnly => String::new(),
        }
    }

    /// Indique si ce shader bénéficie d'une pré-passe AdaptiveSharpen GPU sur `//!HOOK MAIN`
    /// (défloute à l'échelle native 720p avant l'upscaling ×2, ce qui rend la netteté nettement visible
    /// dans la Loupe sans dénaturer les couleurs !). Anime4K possède déjà sa propre restauration CNN VL + Thin/Darken.
    fn uses_pre_scale_sharpen(&self) -> bool {
        matches!(
            self,
            BundledShader::Fsrcnnx16 | BundledShader::Fsr1 | BundledShader::AdaptiveSharpenOnly
        )
    }
}

/// Retourne un dossier de cache local stable pour les shaders GLSL.
pub fn shader_cache_dir() -> PathBuf {
    std::env::temp_dir().join("forge_hub_shaders")
}

/// Construit le shader AdaptiveSharpen GPU sur `hook` (`MAIN` en pré-passe ou `OUTPUT` en post-passe).
fn build_adaptive_sharpen_glsl(hook: &str, desc: &str, curve_height: f32) -> String {
    let clamped = curve_height.clamp(0.15, 2.0);
    SHADER_ADAPTIVE_SHARPEN
        .replace("//!HOOK OUTPUT", &format!("//!HOOK {}", hook))
        .replace("//!DESC adaptive-sharpen", &format!("//!DESC {}", desc))
        .replace(
            "#define curve_height    1.0",
            &format!("#define curve_height    {:.2}", clamped),
        )
}

/// Écrit le shader demandé dans le cache local avec affinage GPU fidèle aux couleurs :
/// - Vidéos / Jeux (FSRCNNX-16, FSR 1.0, EWA) : double-échelle GPU (`MAIN` pré-upscale + `OUTPUT` post-upscale)
///   pour déflouter le flou 720p à sa vraie échelle spatiale puis affiner les bords 1440p/4K.
/// - Animés (Anime4K HQ VL + Thin + Darken) : post-passe douce optionnelle uniquement.
pub fn ensure_shader_with_sharpen(
    shader: BundledShader,
    gpu_sharpen_strength: Option<f32>,
) -> Result<PathBuf, String> {
    let dir = shader_cache_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Impossible de créer le dossier de shaders: {}", e))?;

    let sharp_q = gpu_sharpen_strength
        .filter(|&s| s > 0.05)
        .map(|s| (s.clamp(0.10, 1.50) * 20.0).round() as u32);

    let filename = match sharp_q {
        Some(q) => format!("{}_s{}.glsl", shader.base_slug(), q),
        None => format!("{}.glsl", shader.base_slug()),
    };

    let path = dir.join(&filename);
    let base = shader.base_content();
    let mut parts: Vec<String> = Vec::new();

    if let Some(q) = sharp_q {
        let strength = q as f32 / 20.0; // 0.10 .. 1.50
        if shader.uses_pre_scale_sharpen() {
            // Pré-passe à la résolution native (ex. 720p) : détruit le flou de compression sans toucher aux couleurs
            let pre_h = (strength * 0.95).clamp(0.18, 1.05);
            parts.push(build_adaptive_sharpen_glsl(
                "MAIN",
                "adaptive-sharpen-pre",
                pre_h,
            ));
        }
        if !base.is_empty() {
            parts.push(base);
        }
        // Post-passe sur OUTPUT (plus douce pour Anime4K HQ qui a déjà Restore VL + Thin + Darken)
        let post_scale = match shader {
            BundledShader::Anime4kRestoreAndUpscale => 0.70,
            BundledShader::Anime4kUpscale => 0.95,
            BundledShader::Fsr1 => 0.75, // FSR 1.0 intègre déjà RCAS
            _ => 1.05,
        };
        let post_h = (strength * post_scale).clamp(0.18, 1.35);
        parts.push(build_adaptive_sharpen_glsl(
            "OUTPUT",
            "adaptive-sharpen-post",
            post_h,
        ));
    } else if !base.is_empty() {
        parts.push(base);
    }

    let content = parts.join("\n\n") + "\n";

    let needs_write = match fs::metadata(&path) {
        Ok(meta) => meta.len() != content.len() as u64,
        Err(_) => true,
    };

    if needs_write {
        fs::write(&path, content.as_bytes())
            .map_err(|e| format!("Impossible d'écrire le shader {}: {}", filename, e))?;
    }

    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ensure_all_bundled_shaders() {
        for shader in [
            BundledShader::Fsr1,
            BundledShader::Fsrcnnx16,
            BundledShader::Anime4kUpscale,
            BundledShader::Anime4kRestoreAndUpscale,
        ] {
            let p = ensure_shader_with_sharpen(shader, Some(0.65))
                .expect("shader with GPU adaptive-sharpen should materialize");
            assert!(p.is_file());
            let txt = fs::read_to_string(&p).expect("readable shader");
            assert!(txt.contains("//!HOOK"));
            assert!(txt.contains("adaptive-sharpen-post"));
            if shader.uses_pre_scale_sharpen() {
                assert!(txt.contains("adaptive-sharpen-pre"));
            }
            if shader == BundledShader::Anime4kRestoreAndUpscale {
                assert!(txt.contains("Anime4K-v4.0-Restore-CNN-(VL)"));
                assert!(txt.contains("Anime4K-v3.2-Thin-(HQ)"));
                assert!(txt.contains("Anime4K-v3.2-Darken-DoG-(HQ)"));
                assert!(txt.contains("Anime4K-v3.2-Upscale-CNN-x2-(VL)"));
            }
        }
    }
}
