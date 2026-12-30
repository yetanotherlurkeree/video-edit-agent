use crate::media::{MediaItem, MediaKind};
use crate::proxy::{
    GrayProxy, decode_gray_keyframes, decode_gray_proxy, decode_gray_samples, decode_pcm_mono,
};
use crate::style::StyleConfig;
use anyhow::Result;

pub const AUDIO_SAMPLE_RATE: u32 = 8000;
const LANDSCAPE_BONUS: f64 = 0.35;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisPhase {
    QuickScan,
    FullAnalysis,
}

#[derive(Clone, Copy, Debug)]
pub struct AnalysisProgress {
    pub phase: AnalysisPhase,
    pub completed: usize,
    pub total: usize,
}

#[derive(Default, Debug)]
pub struct FrameFeatures {
    pub motion: Vec<f64>,
    pub sharpness: Vec<f64>,
    pub luma: Vec<f64>,
    pub hashes: Vec<u64>,
}

#[derive(Debug)]
pub struct ClipAnalysis {
    pub item: MediaItem,
    pub frames: FrameFeatures,
    pub fps: f64,
    pub audio_rms: Vec<f64>,
    pub audio_window: f64,
}

#[derive(Clone, Debug)]
pub struct PhotoAnalysis {
    pub item: MediaItem,
    pub sharpness: f64,
    pub normalized_sharpness: f64,
    pub luma: f64,
    pub score: f64,
    pub hash: u64,
}

#[derive(Clone, Debug)]
pub struct ScoredWindow {
    pub clip_index: usize,
    pub start: f64,
    pub duration: f64,
    pub score: f64,
    pub motion: f64,
    pub audio_energy: f64,
    pub sharpness: f64,
    pub luma: f64,
    pub hash: u64,
}

pub fn compute_frame_features(proxy: &GrayProxy) -> FrameFeatures {
    let count = proxy.frame_count();
    let mut features = FrameFeatures {
        motion: vec![0.0; count],
        sharpness: vec![0.0; count],
        luma: vec![0.0; count],
        hashes: Vec::with_capacity(count),
    };
    let w = proxy.width;
    let h = proxy.height;
    if w < 4 || h < 4 {
        return features;
    }
    for i in 0..count {
        let frame = proxy.frame(i);
        features.luma[i] = mean_luma(frame);
        features.sharpness[i] = laplacian_energy(frame, w, h);
        features.hashes.push(frame_hash(proxy, i));
        if i > 0 {
            features.motion[i] = mean_abs_diff(proxy.frame(i - 1), frame);
        }
    }
    features
}

fn frame_hash(proxy: &GrayProxy, index: usize) -> u64 {
    let frame = proxy.frame(index);
    let width = proxy.width;
    let height = proxy.height;
    if width < 9 || height < 8 {
        return 0;
    }
    let sample = |x: usize, y: usize| {
        let px = x * (width - 1) / 8;
        let py = y * (height - 1) / 7;
        frame[py * width + px]
    };
    let mut hash = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            hash = (hash << 1) | u64::from(sample(x, y) < sample(x + 1, y));
        }
    }
    hash
}

pub fn hashes_similar(a: u64, b: u64, threshold: u32) -> bool {
    threshold > 0 && (a ^ b).count_ones() <= threshold
}

fn mean_luma(frame: &[u8]) -> f64 {
    if frame.is_empty() {
        return 0.0;
    }
    let step = (frame.len() / 4096).max(1);
    let mut sum = 0u64;
    let mut n = 0u64;
    for &p in frame.iter().step_by(step) {
        sum += p as u64;
        n += 1;
    }
    if n == 0 {
        0.0
    } else {
        sum as f64 / n as f64 / 255.0
    }
}

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    let step = (a.len() / 4096).max(1);
    let mut sum = 0u64;
    let mut n = 0u64;
    for i in (0..a.len().min(b.len())).step_by(step) {
        sum += a[i].abs_diff(b[i]) as u64;
        n += 1;
    }
    if n == 0 {
        0.0
    } else {
        sum as f64 / n as f64 / 255.0
    }
}

fn content_bounds(frame: &[u8], width: usize, height: usize) -> (usize, usize, usize, usize) {
    let mut left = 0;
    while left < width && (0..height).all(|y| frame[y * width + left] == 0) {
        left += 1;
    }
    let mut right = width;
    while right > left && (0..height).all(|y| frame[y * width + right - 1] == 0) {
        right -= 1;
    }
    let mut top = 0;
    while top < height && (left..right).all(|x| frame[top * width + x] == 0) {
        top += 1;
    }
    let mut bottom = height;
    while bottom > top && (left..right).all(|x| frame[(bottom - 1) * width + x] == 0) {
        bottom -= 1;
    }
    if left >= right || top >= bottom {
        (0, 0, 0, 0)
    } else {
        (left, top, right, bottom)
    }
}

fn laplacian_energy(frame: &[u8], w: usize, h: usize) -> f64 {
    let (left, top, right, bottom) = content_bounds(frame, w, h);
    if right - left < 3 || bottom - top < 3 {
        return 0.0;
    }
    let mut sum = 0f64;
    let mut n = 0u64;
    let x_step = ((right - left) / 64).max(1);
    let y_step = ((bottom - top) / 64).max(1);
    let mut y = top + 1;
    while y + 1 < bottom {
        let mut x = left + 1;
        while x + 1 < right {
            let idx = y * w + x;
            let center = frame[idx] as f64;
            let lap = 4.0 * center
                - frame[idx - 1] as f64
                - frame[idx + 1] as f64
                - frame[idx - w] as f64
                - frame[idx + w] as f64;
            sum += lap * lap;
            n += 1;
            x += x_step;
        }
        y += y_step;
    }
    if n == 0 { 0.0 } else { sum / n as f64 }
}

pub fn compute_audio_energy(pcm: &[f32], sample_rate: u32, window: f64) -> Vec<f64> {
    let win = ((sample_rate as f64 * window) as usize).max(1);
    if pcm.is_empty() {
        return Vec::new();
    }
    let mut energy = Vec::new();
    for chunk in pcm.chunks(win) {
        if chunk.is_empty() {
            continue;
        }
        let sum: f64 = chunk.iter().map(|&s| (s as f64) * (s as f64)).sum();
        energy.push((sum / chunk.len() as f64).sqrt());
    }
    energy
}

pub fn analyze_clip(item: &MediaItem, style: &StyleConfig) -> Result<ClipAnalysis> {
    let proxy = decode_gray_proxy(
        &item.path,
        Some(style.analysis_fps),
        style.proxy_width,
        style.proxy_height,
        &style.scale_flags,
    )?;
    let frames = compute_frame_features(&proxy);
    let pcm = decode_pcm_mono(&item.path, AUDIO_SAMPLE_RATE).unwrap_or_default();
    let audio_window = 0.25f64;
    let audio_rms = compute_audio_energy(&pcm, AUDIO_SAMPLE_RATE, audio_window);
    Ok(ClipAnalysis {
        item: item.clone(),
        frames,
        fps: proxy.fps,
        audio_rms,
        audio_window,
    })
}

pub fn analyze_photo(item: &MediaItem, style: &StyleConfig) -> Result<PhotoAnalysis> {
    let proxy = decode_gray_proxy(
        &item.path,
        None,
        style.proxy_width,
        style.proxy_height,
        &style.scale_flags,
    )?;
    let features = compute_frame_features(&proxy);
    let sharpness = features.sharpness.first().copied().unwrap_or(0.0);
    let luma = features.luma.first().copied().unwrap_or(0.0);
    let hash = features.hashes.first().copied().unwrap_or(0);
    Ok(PhotoAnalysis {
        item: item.clone(),
        sharpness,
        normalized_sharpness: 0.0,
        luma,
        score: 0.0,
        hash,
    })
}

fn quick_clip_score(item: &MediaItem, style: &StyleConfig) -> Result<f64> {
    let duration = item.duration.max(0.1);
    let timestamps = [0.2, 0.8].map(|fraction| fraction * duration);
    let proxy = decode_gray_samples(&item.path, &timestamps, 64, 48, &style.scale_flags)
        .or_else(|_| decode_gray_keyframes(&item.path, 8, 64, 48, &style.scale_flags))?;
    let features = compute_frame_features(&proxy);
    let count = proxy.frame_count();
    let motion = slice_average(&features.motion, 0, count);
    let motion_peak = features.motion.iter().copied().fold(0.0, f64::max);
    let sharpness = slice_average(&features.sharpness, 0, count);
    let luma = slice_average(&features.luma, 0, count);
    Ok(motion + 0.6 * motion_peak + 0.4 * sharpness
        - exposure_penalty(luma)
        - motion_penalty(motion, motion_peak))
}

fn normalized(values: &[f64]) -> Vec<f64> {
    if values.is_empty() {
        return Vec::new();
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p95_index = ((sorted.len() as f64 * 0.95) as usize).min(sorted.len() - 1);
    let p95 = sorted[p95_index];
    let max = sorted[sorted.len() - 1];
    let scale = p95.max(max * 0.5).max(1e-9);
    values.iter().map(|v| (v / scale).min(1.5)).collect()
}

fn exposure_penalty(luma: f64) -> f64 {
    if luma < 0.04 {
        (0.04 - luma) * 8.0
    } else if luma > 0.96 {
        (luma - 0.96) * 8.0
    } else {
        0.0
    }
}

pub fn score_photo(photo: &mut PhotoAnalysis, all_sharpness: &[f64]) {
    let scale = {
        let mut sorted = all_sharpness.to_vec();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if sorted.is_empty() {
            1.0
        } else {
            sorted[sorted.len() - 1].max(1e-9)
        }
    };
    let sharp = (photo.sharpness / scale).min(1.5);
    photo.normalized_sharpness = sharp;
    let landscape_bonus = if photo.item.is_landscape() {
        LANDSCAPE_BONUS
    } else {
        0.0
    };
    photo.score = sharp - exposure_penalty(photo.luma) + landscape_bonus;
}

fn slice_average(values: &[f64], from: usize, to: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let lo = from.min(values.len());
    let hi = to.min(values.len()).max(lo);
    if hi <= lo {
        return 0.0;
    }
    values[lo..hi].iter().sum::<f64>() / (hi - lo) as f64
}

fn motion_penalty(average: f64, peak: f64) -> f64 {
    let static_penalty = if average < 0.001 { 1.5 } else { 0.0 };
    let hard_motion = ((average - 0.08).max(0.0) * 6.0 + (peak - 0.30).max(0.0) * 3.0).min(4.0);
    static_penalty + hard_motion
}

pub fn score_clip_windows(analyses: &[ClipAnalysis], style: &StyleConfig) -> Vec<ScoredWindow> {
    let mut windows = Vec::new();
    for (clip_index, analysis) in analyses.iter().enumerate() {
        let motion = normalized(&analysis.frames.motion);
        let sharp = normalized(&analysis.frames.sharpness);
        let audio = normalized(&analysis.audio_rms);
        let frame_count = analysis.frames.luma.len();
        if frame_count == 0 {
            continue;
        }
        let duration = analysis
            .item
            .duration
            .max(frame_count as f64 / analysis.fps);
        let mut start = 0.0;
        while start + style.window_sec <= duration + 1e-6 {
            let end = (start + style.window_sec).min(duration);
            let f0 = (start * analysis.fps) as usize;
            let f1 = ((end * analysis.fps) as usize).min(frame_count);
            if f1 <= f0 {
                break;
            }
            let avg = |values: &[f64]| slice_average(values, f0, f1);
            let a0 = (start / analysis.audio_window) as usize;
            let a1 = (end / analysis.audio_window) as usize;
            let audio_avg = if audio.is_empty() || a1 <= a0 {
                0.0
            } else {
                let lo = a0.min(audio.len());
                let hi = a1.min(audio.len()).max(lo);
                if hi > lo {
                    audio[lo..hi].iter().sum::<f64>() / (hi - lo) as f64
                } else {
                    0.0
                }
            };
            let luma_avg = avg(&analysis.frames.luma);
            let motion_avg = avg(&motion);
            let motion_peak = motion[f0..f1].iter().copied().fold(0.0, f64::max);
            let sharp_avg = avg(&sharp);
            let raw_motion_avg = avg(&analysis.frames.motion);
            let raw_motion_peak = analysis.frames.motion[f0..f1]
                .iter()
                .copied()
                .fold(0.0, f64::max);
            if raw_motion_avg < 0.0002 || raw_motion_peak > 0.65 {
                start += style.window_step;
                continue;
            }
            let edge_frames = ((f1 - f0) / 10).max(1);
            let edge_motion = (slice_average(&analysis.frames.motion, f0, f0 + edge_frames)
                + slice_average(&analysis.frames.motion, f1 - edge_frames, f1))
                / 2.0;
            let penalty = motion_penalty(raw_motion_avg, raw_motion_peak)
                + (edge_motion - 0.06).max(0.0) * 2.0;
            let hash = analysis
                .frames
                .hashes
                .get((f0 + f1) / 2)
                .copied()
                .unwrap_or(0);
            let score = 0.8 * motion_avg + 0.3 * motion_peak + 1.0 * audio_avg + 0.5 * sharp_avg
                - exposure_penalty(luma_avg)
                - penalty;
            windows.push(ScoredWindow {
                clip_index,
                start,
                duration: end - start,
                score,
                motion: motion_avg,
                audio_energy: audio_avg,
                sharpness: sharp_avg,
                luma: luma_avg,
                hash,
            });
            start += style.window_step;
        }
    }
    windows
}

pub fn select_highlight_windows(
    mut windows: Vec<ScoredWindow>,
    max_per_clip: usize,
    limit: usize,
    similarity_threshold: u32,
) -> Vec<ScoredWindow> {
    windows.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut per_clip = std::collections::HashMap::<usize, usize>::new();
    let mut chosen: Vec<ScoredWindow> = Vec::new();
    'outer: for window in windows {
        if chosen.len() >= limit {
            break;
        }
        let used = per_clip.get(&window.clip_index).copied().unwrap_or(0);
        if used >= max_per_clip {
            continue;
        }
        for other in chosen.iter().filter(|o| o.clip_index == window.clip_index) {
            if (other.start - window.start).abs() < other.duration {
                continue 'outer;
            }
        }
        if chosen
            .iter()
            .any(|other| hashes_similar(window.hash, other.hash, similarity_threshold))
        {
            continue;
        }
        *per_clip.entry(window.clip_index).or_insert(0) += 1;
        chosen.push(window);
    }
    chosen
}

pub fn analyze_items<F>(
    items: &[MediaItem],
    style: &StyleConfig,
    jobs: usize,
    mut progress: F,
) -> (Vec<ClipAnalysis>, Vec<PhotoAnalysis>)
where
    F: FnMut(AnalysisProgress),
{
    let mut clip_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == MediaKind::Clip && item.duration >= 0.5)
        .map(|(index, _)| index)
        .collect();
    if style.analysis_scan_limit > 0 && clip_indices.len() > style.analysis_scan_limit {
        let limit = style.analysis_scan_limit;
        let source = clip_indices.clone();
        clip_indices = crate::media::uniform_sample_indices(source.len(), limit)
            .into_iter()
            .map(|position| source[position])
            .collect();
    }
    let mut scan_indexed: Vec<(usize, &MediaItem)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == MediaKind::Photo)
        .collect();
    scan_indexed.extend(clip_indices.iter().map(|index| (*index, &items[*index])));
    scan_indexed.sort_by_key(|(index, _)| *index);
    if scan_indexed.len() < items.len() {
        eprintln!(
            "quick scan sampling {}/{} items",
            scan_indexed.len(),
            items.len()
        );
    }
    let mut quick_clips = Vec::new();
    let mut photos = Vec::new();
    let mut completed = 0;
    for chunk in scan_indexed.chunks(jobs.max(1)) {
        let results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|(_, item)| {
                    scope.spawn(move || match item.kind {
                        MediaKind::Clip => quick_clip_score(item, style).map(QuickResult::Clip),
                        MediaKind::Photo => analyze_photo(item, style).map(QuickResult::Photo),
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for ((index, item), result) in chunk.iter().zip(results) {
            match result {
                Ok(QuickResult::Clip(score)) => quick_clips.push((*index, score)),
                Ok(QuickResult::Photo(photo)) => photos.push(photo),
                Err(err) => eprintln!(
                    "WARN: quick scan failed for {}: {err:#}",
                    item.path.display()
                ),
            }
            completed += 1;
            progress(AnalysisProgress {
                phase: AnalysisPhase::QuickScan,
                completed,
                total: scan_indexed.len(),
            });
        }
    }

    let clip_total = quick_clips.len();
    quick_clips.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| items[a.0].path.cmp(&items[b.0].path))
    });
    let limit = if style.analysis_clip_limit == 0 {
        clip_total
    } else {
        style.analysis_clip_limit.min(clip_total)
    };
    let mut selected: Vec<usize> = quick_clips
        .into_iter()
        .take(limit)
        .map(|(index, _)| index)
        .collect();
    selected.sort_unstable();
    eprintln!("selected {limit}/{clip_total} clips for full analysis");
    let selected_items: Vec<&MediaItem> = selected.iter().map(|index| &items[*index]).collect();

    let mut clips = Vec::new();
    let mut completed = 0;
    for chunk in selected_items.chunks(jobs.max(1)) {
        let results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|item| scope.spawn(move || analyze_clip(item, style)))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (item, result) in chunk.iter().zip(results) {
            match result {
                Ok(analysis) => clips.push(analysis),
                Err(err) => eprintln!("WARN: analysis failed for {}: {err:#}", item.path.display()),
            }
            completed += 1;
            progress(AnalysisProgress {
                phase: AnalysisPhase::FullAnalysis,
                completed,
                total: selected_items.len(),
            });
        }
    }
    clips.sort_by(|a, b| a.item.path.cmp(&b.item.path));
    photos.sort_by(|a, b| a.item.path.cmp(&b.item.path));
    let sharpness: Vec<f64> = photos.iter().map(|p| p.sharpness).collect();
    for photo in photos.iter_mut() {
        score_photo(photo, &sharpness);
    }
    (clips, photos)
}

enum QuickResult {
    Clip(f64),
    Photo(PhotoAnalysis),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaKind;
    use std::path::PathBuf;

    fn window(clip_index: usize, start: f64, hash: u64, score: f64) -> ScoredWindow {
        ScoredWindow {
            clip_index,
            start,
            duration: 2.0,
            score,
            motion: 0.02,
            audio_energy: 0.0,
            sharpness: 0.5,
            luma: 0.5,
            hash,
        }
    }

    fn clip_with_motion(motion: Vec<f64>) -> ClipAnalysis {
        let count = motion.len();
        ClipAnalysis {
            item: MediaItem {
                path: PathBuf::from("clip.mp4"),
                kind: MediaKind::Clip,
                duration: count as f64,
                width: 1920,
                height: 1080,
            },
            frames: FrameFeatures {
                motion,
                sharpness: vec![0.2; count],
                luma: vec![0.5; count],
                hashes: vec![0; count],
            },
            fps: 1.0,
            audio_rms: Vec::new(),
            audio_window: 0.25,
        }
    }

    fn photo_with_size(width: u32, height: u32, sharpness: f64) -> PhotoAnalysis {
        PhotoAnalysis {
            item: MediaItem {
                path: PathBuf::from(format!("{width}x{height}.jpg")),
                kind: MediaKind::Photo,
                duration: 0.0,
                width,
                height,
            },
            sharpness,
            normalized_sharpness: 0.0,
            luma: 0.5,
            score: 0.0,
            hash: 0,
        }
    }

    #[test]
    fn sharpness_ignores_black_padding() {
        let width = 72;
        let height = 96;
        let content: Vec<u8> = (0..width * height)
            .map(|index| (1 + (index * 37) % 255) as u8)
            .collect();
        let padded_width = 96;
        let padded_height = 128;
        let mut padded = vec![0; padded_width * padded_height];
        for y in 0..height {
            for x in 0..width {
                padded[(y + 16) * padded_width + x + 12] = content[y * width + x];
            }
        }
        assert_eq!(
            laplacian_energy(&padded, padded_width, padded_height),
            laplacian_energy(&content, width, height)
        );
    }

    #[test]
    fn landscape_bonus_prefers_landscape_without_excluding_portrait() {
        let sharpness = [0.5];
        let mut landscape = photo_with_size(1920, 1080, 0.5);
        let mut portrait = photo_with_size(1080, 1920, 0.5);
        let mut square = photo_with_size(1080, 1080, 0.5);
        score_photo(&mut landscape, &sharpness);
        score_photo(&mut portrait, &sharpness);
        score_photo(&mut square, &sharpness);
        assert!((landscape.score - 1.35).abs() < 1e-9);
        assert_eq!(portrait.score, 1.0);
        assert_eq!(square.score, 1.0);

        let sharpness = [0.6];
        let mut portrait = photo_with_size(1080, 1920, 0.6);
        let mut landscape = photo_with_size(1920, 1080, 0.5);
        score_photo(&mut portrait, &sharpness);
        score_photo(&mut landscape, &sharpness);
        assert!(landscape.score > portrait.score);

        let sharpness = [1.0];
        let mut sharp_portrait = photo_with_size(1080, 1920, 1.0);
        let mut softer_landscape = photo_with_size(1920, 1080, 0.5);
        score_photo(&mut sharp_portrait, &sharpness);
        score_photo(&mut softer_landscape, &sharpness);
        assert!(sharp_portrait.score > softer_landscape.score);
    }

    #[test]
    fn perceptual_hashes_distinguish_similar_and_different_images() {
        let increasing: Vec<u8> = (0..72).map(|index| (index % 9) as u8 * 20).collect();
        let proxy = GrayProxy {
            width: 9,
            height: 8,
            fps: 1.0,
            frames: increasing.clone(),
        };
        let hash = frame_hash(&proxy, 0);
        assert_eq!(hash, u64::MAX);
        assert_eq!(frame_hash(&proxy, 0), hash);
        assert!(hashes_similar(hash, hash, 6));
        assert!(!hashes_similar(hash, hash, 0));

        let mut near = increasing;
        near[7 * 9 + 8] = 0;
        let near_proxy = GrayProxy {
            frames: near,
            ..proxy
        };
        let near_hash = frame_hash(&near_proxy, 0);
        assert_eq!((hash ^ near_hash).count_ones(), 1);
        assert!(hashes_similar(hash, near_hash, 1));
        assert!(!hashes_similar(hash, near_hash, 0));

        let decreasing: Vec<u8> = (0..72).map(|index| (8 - index % 9) as u8 * 20).collect();
        let different_proxy = GrayProxy {
            frames: decreasing,
            ..near_proxy
        };
        assert!(!hashes_similar(hash, frame_hash(&different_proxy, 0), 6));
    }

    #[test]
    fn motion_penalties_reject_static_and_excessive_movement() {
        assert_eq!(motion_penalty(0.0, 0.0), 1.5);
        assert_eq!(motion_penalty(0.01, 0.1), 0.0);
        let hard = motion_penalty(0.2, 0.8);
        assert!((hard - 2.22).abs() < 1e-9);
    }

    #[test]
    fn window_scoring_skips_static_and_extreme_clips_and_prefers_calm_cuts() {
        let mut style = StyleConfig::builtin("montage").unwrap();
        style.window_sec = 2.0;
        style.window_step = 2.0;
        assert!(score_clip_windows(&[clip_with_motion(vec![0.0; 4])], &style).is_empty());
        assert!(score_clip_windows(&[clip_with_motion(vec![1.0; 4])], &style).is_empty());

        let windows = score_clip_windows(
            &[clip_with_motion(vec![0.0, 0.01, 0.01, 0.01, 0.01, 0.5])],
            &style,
        );
        assert_eq!(windows.len(), 3);
        let best = windows
            .iter()
            .max_by(|a, b| a.score.partial_cmp(&b.score).unwrap())
            .unwrap();
        assert_eq!(best.start, 2.0);
        assert!(
            windows
                .iter()
                .find(|window| window.start == 4.0)
                .unwrap()
                .score
                < best.score
        );
    }

    #[test]
    fn similar_windows_are_not_both_selected_unless_filtering_is_disabled() {
        let windows = vec![
            window(0, 0.0, 0b1010, 3.0),
            window(1, 0.0, 0b1011, 2.0),
            window(2, 0.0, u64::MAX, 1.0),
        ];
        let selected = select_highlight_windows(windows.clone(), 1, 10, 1);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].clip_index, 0);
        assert_eq!(selected[1].clip_index, 2);
        assert_eq!(select_highlight_windows(windows, 1, 10, 0).len(), 3);
    }
}
