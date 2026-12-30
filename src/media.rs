use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

pub const PHOTO_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "tif", "tiff", "webp", "bmp", "heic", "heif",
];
pub const CLIP_EXTS: &[&str] = &[
    "mp4", "mov", "mkv", "webm", "avi", "m4v", "3gp", "3g2", "mpg", "mpeg", "mts", "m2ts", "mod",
    "ts",
];
pub const AUDIO_EXTS: &[&str] = &[
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "aiff", "aif",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MediaKind {
    Photo,
    Clip,
}

impl MediaKind {
    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Photo => "photo",
            MediaKind::Clip => "clip",
        }
    }
}

#[derive(Clone, Debug)]
pub struct MediaItem {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
}

impl MediaItem {
    pub fn is_landscape(&self) -> bool {
        self.width > self.height
    }
}

pub fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
}

pub fn kind_for_path(path: &Path) -> Option<MediaKind> {
    let ext = extension_of(path);
    if PHOTO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Photo)
    } else if CLIP_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Clip)
    } else {
        None
    }
}

pub fn is_audio_file(path: &Path) -> bool {
    AUDIO_EXTS.contains(&extension_of(path).as_str())
}

pub fn audio_duration(path: &Path) -> Result<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("running ffprobe on {}", path.display()))?;
    if !output.status.success() {
        bail!(
            "ffprobe failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<f64>()
        .with_context(|| format!("invalid audio duration for {}", path.display()))
}

pub fn music_duration(paths: &[PathBuf]) -> Result<f64> {
    if paths.is_empty() {
        bail!("no soundtrack files selected");
    }
    let mut total = 0.0;
    for path in paths {
        total += audio_duration(path)?;
    }
    Ok(total)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<()> {
    if cancel
        .map(|flag| flag.load(AtomicOrdering::Relaxed))
        .unwrap_or(false)
    {
        bail!("scan cancelled");
    }
    Ok(())
}

#[derive(Default)]
pub struct ScanProgress {
    pub directories: usize,
    pub files: usize,
    pub current: PathBuf,
}

pub fn scan_inputs(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    scan_inputs_impl(inputs, None, &mut |_| {})
}

pub fn scan_inputs_progress<F>(
    inputs: &[PathBuf],
    cancel: &AtomicBool,
    mut progress: F,
) -> Result<Vec<PathBuf>>
where
    F: FnMut(&ScanProgress),
{
    scan_inputs_impl(inputs, Some(cancel), &mut progress)
}

fn scan_inputs_impl(
    inputs: &[PathBuf],
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(&ScanProgress),
) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut state = ScanProgress::default();
    for input in inputs {
        check_cancel(cancel)?;
        if input.is_file() {
            if kind_for_path(input).is_some() {
                found.push(input.clone());
                state.files += 1;
                state.current = input.clone();
                progress(&state);
            }
        } else if input.is_dir() {
            collect_dir(input, &mut found, cancel, &mut state, progress)?;
        } else {
            bail!("not a file or directory: {}", input.display());
        }
    }
    found.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    found.dedup();
    Ok(found)
}

fn collect_dir(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    cancel: Option<&AtomicBool>,
    state: &mut ScanProgress,
    progress: &mut dyn FnMut(&ScanProgress),
) -> Result<()> {
    check_cancel(cancel)?;
    state.directories += 1;
    state.current = dir.to_path_buf();
    progress(state);
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("reading directory {}", dir.display()))?;
    for entry in entries {
        check_cancel(cancel)?;
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_dir(&path, out, cancel, state, &mut *progress)?;
        } else if file_type.is_file() && kind_for_path(&path).is_some() {
            out.push(path.clone());
            state.files += 1;
            state.current = path;
            progress(state);
        }
    }
    Ok(())
}

pub fn uniform_sample_indices(total: usize, limit: usize) -> Vec<usize> {
    if limit == 0 || total <= limit {
        return (0..total).collect();
    }
    if limit == 1 {
        return vec![total / 2];
    }
    (0..limit)
        .map(|index| index * (total - 1) / (limit - 1))
        .collect()
}

pub fn presample_clip_paths(paths: &[PathBuf], limit: usize) -> Vec<PathBuf> {
    let clip_count = paths
        .iter()
        .filter(|path| kind_for_path(path) == Some(MediaKind::Clip))
        .count();
    if limit == 0 || clip_count <= limit {
        return paths.to_vec();
    }
    let mut selected = vec![false; paths.len()];
    let samples = uniform_sample_indices(clip_count, limit);
    let mut clip_index = 0;
    for (index, path) in paths.iter().enumerate() {
        match kind_for_path(path) {
            Some(MediaKind::Photo) => selected[index] = true,
            Some(MediaKind::Clip) => {
                if samples.binary_search(&clip_index).is_ok() {
                    selected[index] = true;
                }
                clip_index += 1;
            }
            None => selected[index] = true,
        }
    }
    paths
        .iter()
        .zip(selected)
        .filter(|(_, selected)| *selected)
        .map(|(path, _)| path.clone())
        .collect()
}

fn display_dimensions(stream: &Value, width: u32, height: u32) -> (u32, u32) {
    let side_data_rotation = stream["side_data_list"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|side_data| {
            side_data["rotation"]
                .as_i64()
                .or_else(|| side_data["rotation"].as_f64().map(|value| value as i64))
        });
    let tag_rotation = stream["tags"]["rotate"]
        .as_str()
        .and_then(|value| value.parse::<i64>().ok())
        .or_else(|| stream["tags"]["rotate"].as_i64());
    let rotation = side_data_rotation.or(tag_rotation).unwrap_or(0);
    if matches!(rotation.rem_euclid(360), 90 | 270) {
        (height, width)
    } else {
        (width, height)
    }
}

pub fn probe_media(path: &Path) -> Result<MediaItem> {
    let kind = kind_for_path(path)
        .with_context(|| format!("unsupported media type: {}", path.display()))?;
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("running ffprobe on {}", path.display()))?;
    if !output.status.success() {
        bail!(
            "ffprobe failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let json: Value = serde_json::from_slice(&output.stdout)?;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut stream_duration = None;
    if let Some(streams) = json["streams"].as_array() {
        for stream in streams {
            if stream["codec_type"] == "video" && width == 0 {
                width = stream["width"].as_u64().unwrap_or(0) as u32;
                height = stream["height"].as_u64().unwrap_or(0) as u32;
                (width, height) = display_dimensions(stream, width, height);
                stream_duration = stream["duration"]
                    .as_str()
                    .and_then(|d| d.parse::<f64>().ok());
            }
        }
    }
    let duration = json["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse::<f64>().ok())
        .or(stream_duration)
        .unwrap_or(0.0);
    Ok(MediaItem {
        path: path.to_path_buf(),
        kind,
        duration: if kind == MediaKind::Photo {
            0.0
        } else {
            duration
        },
        width,
        height,
    })
}

pub fn probe_all_with_progress<F>(paths: &[PathBuf], jobs: usize, mut progress: F) -> Vec<MediaItem>
where
    F: FnMut(usize, usize),
{
    match probe_all_impl(paths, jobs, None, &mut progress) {
        Ok(items) => items,
        Err(_) => unreachable!("an uncancellable probe cannot be cancelled"),
    }
}

pub fn probe_all_progress<F>(
    paths: &[PathBuf],
    jobs: usize,
    cancel: &AtomicBool,
    mut progress: F,
) -> Result<Vec<MediaItem>>
where
    F: FnMut(usize, usize),
{
    probe_all_impl(paths, jobs, Some(cancel), &mut progress)
}

fn probe_all_impl(
    paths: &[PathBuf],
    jobs: usize,
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Vec<MediaItem>> {
    check_cancel(cancel)?;
    let mut items = Vec::new();
    let mut completed = 0;
    for chunk in paths.chunks(jobs.max(1)) {
        check_cancel(cancel)?;
        let results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|p| scope.spawn(move || probe_media(p)))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (path, result) in chunk.iter().zip(results) {
            check_cancel(cancel)?;
            match result {
                Ok(item) => items.push(item),
                Err(err) => eprintln!("WARN: skipping {}: {err:#}", path.display()),
            }
            completed += 1;
            progress(completed, paths.len());
        }
    }
    Ok(items)
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut a_chars = a.chars().peekable();
    let mut b_chars = b.chars().peekable();
    loop {
        match (a_chars.peek().copied(), b_chars.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let na = take_number(&mut a_chars);
                    let nb = take_number(&mut b_chars);
                    let cmp = na.len().cmp(&nb.len()).then_with(|| na.cmp(&nb));
                    if cmp != Ordering::Equal {
                        return cmp;
                    }
                } else {
                    let ca = ca.to_ascii_lowercase();
                    let cb = cb.to_ascii_lowercase();
                    if ca != cb {
                        return ca.cmp(&cb);
                    }
                    a_chars.next();
                    b_chars.next();
                }
            }
        }
    }
}

fn take_number(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut digits = String::new();
    while let Some(c) = chars.peek().copied() {
        if !c.is_ascii_digit() {
            break;
        }
        digits.push(c);
        chars.next();
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_and_deduplicates_multiple_media_directories() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "videorecap-scan-test-{}-{unique}",
            std::process::id()
        ));
        let photos = root.join("photos");
        let videos = root.join("videos");
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::create_dir_all(&videos).unwrap();
        std::fs::write(photos.join("photo.jpg"), b"photo").unwrap();
        std::fs::write(photos.join("ignored.txt"), b"ignored").unwrap();
        std::fs::write(videos.join("clip.mp4"), b"clip").unwrap();

        let cancel = AtomicBool::new(false);
        let mut directories = 0;
        let mut files = 0;
        let found = scan_inputs_progress(
            &[photos.clone(), videos.clone(), photos],
            &cancel,
            |progress| {
                directories = progress.directories;
                files = progress.files;
            },
        )
        .unwrap();

        assert_eq!(found.len(), 2);
        assert_eq!(directories, 3);
        assert_eq!(files, 3);
        assert!(found.iter().any(|path| path.ends_with("photos/photo.jpg")));
        assert!(found.iter().any(|path| path.ends_with("videos/clip.mp4")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_scan_and_probe_stop_before_work() {
        let cancel = AtomicBool::new(true);
        assert!(scan_inputs_progress(&[PathBuf::from(".")], &cancel, |_| {}).is_err());
        assert!(probe_all_progress(&[], 1, &cancel, |_, _| {}).is_err());
    }

    #[test]
    fn display_dimensions_account_for_quarter_turn_rotation() {
        let side_data = serde_json::json!({"side_data_list": [{"rotation": -90}]});
        assert_eq!(display_dimensions(&side_data, 1920, 1080), (1080, 1920));

        let tag = serde_json::json!({"tags": {"rotate": "270"}});
        assert_eq!(display_dimensions(&tag, 1920, 1080), (1080, 1920));

        let upside_down = serde_json::json!({"side_data_list": [{"rotation": 180}]});
        assert_eq!(display_dimensions(&upside_down, 1920, 1080), (1920, 1080));
        assert_eq!(
            display_dimensions(&serde_json::json!({}), 1080, 1920),
            (1080, 1920)
        );
    }

    #[test]
    fn presampling_is_uniform_and_keeps_all_photos() {
        assert_eq!(uniform_sample_indices(10, 3), [0, 4, 9]);
        assert_eq!(uniform_sample_indices(10, 1), [5]);
        let mut paths: Vec<PathBuf> = (0..10)
            .map(|index| PathBuf::from(format!("clip-{index:02}.mp4")))
            .collect();
        paths.push(PathBuf::from("photo-0.jpg"));
        paths.push(PathBuf::from("photo-1.jpg"));
        let sampled = presample_clip_paths(&paths, 3);
        let names: Vec<String> = sampled
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "clip-00.mp4",
                "clip-04.mp4",
                "clip-09.mp4",
                "photo-0.jpg",
                "photo-1.jpg"
            ]
        );
    }
}
