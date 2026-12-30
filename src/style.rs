use anyhow::{Context, Result, bail};
use std::path::Path;

pub const OUTPUT_WIDTH: u32 = 1920;
pub const OUTPUT_HEIGHT: u32 = 1080;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SegmentOrder {
    Score,
    Chronological,
}

#[derive(Clone, Debug)]
pub struct StyleConfig {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub photo_sec: f64,
    pub clip_sec: f64,
    pub photo_beats: u32,
    pub clip_beats: u32,
    pub min_duration: f64,
    pub max_duration: f64,
    pub default_duration: f64,
    pub photo_ratio: f64,
    pub max_highlights_per_clip: usize,
    pub window_sec: f64,
    pub window_step: f64,
    pub zoom_max: f64,
    pub title_sec: f64,
    pub x264_preset: String,
    pub x264_crf: u32,
    pub scale_flags: String,
    pub order: SegmentOrder,
    pub analysis_fps: u32,
    pub analysis_scan_limit: usize,
    pub analysis_clip_limit: usize,
    pub similarity_threshold: u32,
    pub proxy_width: u32,
    pub proxy_height: u32,
}

impl StyleConfig {
    fn base(name: &str) -> Self {
        StyleConfig {
            name: name.to_string(),
            width: 1920,
            height: 1080,
            fps: 25,
            photo_sec: 1.0,
            clip_sec: 2.5,
            photo_beats: 2,
            clip_beats: 4,
            min_duration: 120.0,
            max_duration: 300.0,
            default_duration: 150.0,
            photo_ratio: 0.5,
            max_highlights_per_clip: 2,
            window_sec: 2.0,
            window_step: 0.5,
            zoom_max: 1.12,
            title_sec: 2.5,
            x264_preset: "veryfast".to_string(),
            x264_crf: 21,
            scale_flags: "fast_bilinear".to_string(),
            order: SegmentOrder::Score,
            analysis_fps: 8,
            analysis_scan_limit: 512,
            analysis_clip_limit: 64,
            similarity_threshold: 6,
            proxy_width: 128,
            proxy_height: 96,
        }
    }

    pub fn builtin(name: &str) -> Option<Self> {
        let mut s = Self::base(name);
        match name {
            "montage" => {
                s.photo_sec = 0.7;
                s.clip_sec = 2.2;
                s.photo_beats = 2;
                s.clip_beats = 4;
                s.default_duration = 150.0;
                s.photo_ratio = 0.45;
                s.zoom_max = 1.12;
                s.order = SegmentOrder::Score;
            }
            "chronicle" => {
                s.photo_sec = 2.0;
                s.clip_sec = 4.5;
                s.photo_beats = 4;
                s.clip_beats = 8;
                s.default_duration = 240.0;
                s.photo_ratio = 0.45;
                s.zoom_max = 1.08;
                s.title_sec = 3.0;
                s.order = SegmentOrder::Chronological;
            }
            "slideshow" => {
                s.photo_sec = 3.0;
                s.clip_sec = 3.0;
                s.photo_beats = 6;
                s.clip_beats = 6;
                s.default_duration = 210.0;
                s.photo_ratio = 0.8;
                s.max_highlights_per_clip = 1;
                s.zoom_max = 1.06;
                s.title_sec = 3.0;
                s.order = SegmentOrder::Chronological;
            }
            _ => return None,
        }
        Some(s)
    }

    pub fn load(spec: &str) -> Result<Self> {
        if let Some(s) = Self::builtin(spec) {
            return Ok(s);
        }
        let path = Path::new(spec);
        if path.is_file() {
            return Self::from_conf_file(path);
        }
        let mut search_dirs = vec![Path::new("styles").to_path_buf()];
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|parent| parent.to_path_buf()))
        {
            search_dirs.push(dir.join("styles"));
            search_dirs.push(dir.join("../share/videorecap/styles"));
        }
        for dir in search_dirs {
            let candidate = dir.join(format!("{spec}.conf"));
            if candidate.is_file() {
                return Self::from_conf_file(&candidate);
            }
        }
        bail!("unknown style '{spec}' (expected montage|chronicle|slideshow or a .conf file)")
    }

    pub fn names() -> [&'static str; 3] {
        ["montage", "chronicle", "slideshow"]
    }

    pub fn from_conf_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading style file {}", path.display()))?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom")
            .to_string();
        let mut s = Self::base(&name);
        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .with_context(|| format!("{}:{lineno}: expected KEY=VALUE", path.display()))?;
            let key = key.trim();
            let value = value.trim();
            s.set_key(key, value)
                .with_context(|| format!("{}:{lineno}: bad value for {key}", path.display()))?;
        }
        s.validate_output()?;
        Ok(s)
    }

    pub fn validate_output(&self) -> Result<()> {
        if self.width != OUTPUT_WIDTH || self.height != OUTPUT_HEIGHT {
            bail!(
                "output must always be {}x{}; style '{}' uses {}x{}",
                OUTPUT_WIDTH,
                OUTPUT_HEIGHT,
                self.name,
                self.width,
                self.height
            );
        }
        Ok(())
    }

    fn set_key(&mut self, key: &str, value: &str) -> Result<()> {
        macro_rules! num {
            ($field:ident, $t:ty) => {{
                self.$field = value.parse::<$t>()?;
            }};
        }
        match key {
            "W" | "WIDTH" => num!(width, u32),
            "H" | "HEIGHT" => num!(height, u32),
            "FPS" => num!(fps, u32),
            "PHOTO_SEC" => num!(photo_sec, f64),
            "CLIP_SEC" => num!(clip_sec, f64),
            "PHOTO_BEATS" => num!(photo_beats, u32),
            "CLIP_BEATS" => num!(clip_beats, u32),
            "MIN_DURATION" => num!(min_duration, f64),
            "MAX_DURATION" => num!(max_duration, f64),
            "DEFAULT_DURATION" => num!(default_duration, f64),
            "PHOTO_RATIO" => num!(photo_ratio, f64),
            "MAX_HIGHLIGHTS_PER_CLIP" => num!(max_highlights_per_clip, usize),
            "WINDOW_SEC" => num!(window_sec, f64),
            "WINDOW_STEP" => num!(window_step, f64),
            "ZOOM_MAX" => num!(zoom_max, f64),
            "TITLE_SEC" => num!(title_sec, f64),
            "X264_PRESET" => self.x264_preset = value.to_string(),
            "X264_CRF" => num!(x264_crf, u32),
            "SCALE_FLAGS" => {
                self.scale_flags = match value {
                    "fast_bilinear" | "bilinear" | "bicubic" | "lanczos" => value.to_string(),
                    _ => bail!("SCALE_FLAGS must be fast_bilinear, bilinear, bicubic or lanczos"),
                };
            }
            "ORDER" => {
                self.order = match value.to_lowercase().as_str() {
                    "score" => SegmentOrder::Score,
                    "chronological" | "chronologic" => SegmentOrder::Chronological,
                    other => bail!("unknown ORDER '{other}' (score|chronological)"),
                }
            }
            "ANALYSIS_FPS" => num!(analysis_fps, u32),
            "ANALYSIS_SCAN_LIMIT" => num!(analysis_scan_limit, usize),
            "ANALYSIS_CLIP_LIMIT" => num!(analysis_clip_limit, usize),
            "SIMILARITY_THRESHOLD" => num!(similarity_threshold, u32),
            "PROXY_WIDTH" => num!(proxy_width, u32),
            "PROXY_HEIGHT" => num!(proxy_height, u32),
            // Accepted for compatibility with the bash style files; unused here.
            "PHOTO_MAX" | "CLIP_MAX" | "HIGHLIGHTS" | "TITLE_CARD" | "FADE_IN" | "FADE_OUT"
            | "FINAL_CRF" => {}
            other => bail!("unknown style key '{other}'"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_resolution_is_fixed_to_1080p() {
        let mut style = StyleConfig::base("test");
        assert!(style.validate_output().is_ok());
        style.width = 1280;
        style.height = 720;
        assert!(style.validate_output().is_err());
    }

    #[test]
    fn scale_flags_are_validated() {
        let mut style = StyleConfig::base("test");
        style.set_key("SCALE_FLAGS", "bicubic").unwrap();
        assert_eq!(style.scale_flags, "bicubic");
        assert!(style.set_key("SCALE_FLAGS", "invalid").is_err());
    }

    #[test]
    fn montage_prefers_clips_and_similarity_filter_is_configurable() {
        let montage = StyleConfig::builtin("montage").unwrap();
        assert_eq!(montage.photo_ratio, 0.45);
        assert_eq!(montage.similarity_threshold, 6);

        let mut style = StyleConfig::base("test");
        style.set_key("SIMILARITY_THRESHOLD", "0").unwrap();
        assert_eq!(style.similarity_threshold, 0);
    }

    #[test]
    fn builtin_styles_produce_1080p() {
        for name in StyleConfig::names() {
            assert!(
                StyleConfig::builtin(name)
                    .unwrap()
                    .validate_output()
                    .is_ok()
            );
        }
    }
}
