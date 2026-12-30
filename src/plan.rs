use crate::ai::{self, AiCandidate, AiConfig};
use crate::analysis::{
    AnalysisPhase, ClipAnalysis, PhotoAnalysis, ScoredWindow, analyze_items, score_clip_windows,
    select_highlight_windows,
};
use crate::beats::BeatGrid;
use crate::media::{MediaItem, natural_cmp};
use crate::style::{SegmentOrder, StyleConfig};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlannedKind {
    Title,
    Photo,
    Clip,
}

impl PlannedKind {
    pub fn label(self) -> &'static str {
        match self {
            PlannedKind::Title => "title",
            PlannedKind::Photo => "photo",
            PlannedKind::Clip => "clip",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlannedSegment {
    pub kind: PlannedKind,
    pub source: Option<PathBuf>,
    pub in_point: f64,
    pub duration: f64,
    pub score: f64,
    pub zoom_in: bool,
}

#[derive(Debug)]
pub struct EditPlan {
    pub segments: Vec<PlannedSegment>,
    pub total_duration: f64,
    pub music: Vec<PathBuf>,
    pub beat_grid: Option<BeatGrid>,
    pub style: StyleConfig,
    pub title: Option<String>,
    pub ai_status: String,
    pub warnings: Vec<String>,
}

pub struct PlanRequest {
    pub items: Vec<MediaItem>,
    pub ai: AiConfig,
    pub style: StyleConfig,
    pub music: Vec<PathBuf>,
    pub beat_grid: Option<BeatGrid>,
    pub target_duration: Option<f64>,
    pub duration_music: bool,
    pub title: Option<String>,
    pub jobs: usize,
    pub beat_snap: bool,
}

#[derive(Clone)]
enum SelectedItem {
    Photo(PhotoAnalysis),
    Clip(ScoredWindow),
}

#[derive(Clone)]
struct CandidateItem {
    id: String,
    item: SelectedItem,
}

impl CandidateItem {
    fn to_ai_candidate(&self, clips: &[ClipAnalysis]) -> AiCandidate {
        match &self.item {
            SelectedItem::Photo(photo) => AiCandidate {
                id: self.id.clone(),
                kind: "photo".to_string(),
                file: media_file_name(&photo.item.path),
                start_seconds: 0.0,
                duration_seconds: 0.0,
                local_score: photo.score,
                motion: None,
                audio_energy: None,
                sharpness: Some(photo.normalized_sharpness),
                luma: Some(photo.luma),
            },
            SelectedItem::Clip(window) => AiCandidate {
                id: self.id.clone(),
                kind: "clip".to_string(),
                file: media_file_name(&clips[window.clip_index].item.path),
                start_seconds: window.start,
                duration_seconds: window.duration,
                local_score: window.score,
                motion: Some(window.motion),
                audio_energy: Some(window.audio_energy),
                sharpness: Some(window.sharpness),
                luma: Some(window.luma),
            },
        }
    }
}

fn media_file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

impl SelectedItem {
    fn sort_key(&self) -> (String, f64) {
        match self {
            SelectedItem::Photo(p) => (p.item.path.to_string_lossy().into_owned(), 0.0),
            SelectedItem::Clip(w) => (String::new(), w.start),
        }
    }

    fn score(&self) -> f64 {
        match self {
            SelectedItem::Photo(p) => p.score,
            SelectedItem::Clip(w) => w.score,
        }
    }
}

pub fn build_plan(request: PlanRequest) -> Result<EditPlan> {
    let style = request.style;
    let mut warnings = Vec::new();
    if request.items.is_empty() {
        bail!("no photos or clips found");
    }
    eprintln!(
        "analysing {} items ({} parallel jobs)...",
        request.items.len(),
        request.jobs
    );
    let mut current_phase = AnalysisPhase::QuickScan;
    let mut phase_started = std::time::Instant::now();
    let mut last_update = std::time::Instant::now();
    let (clips, mut photos) = analyze_items(&request.items, &style, request.jobs, |progress| {
        if progress.phase != current_phase {
            current_phase = progress.phase;
            phase_started = std::time::Instant::now();
            last_update = phase_started;
        }
        if progress.completed == progress.total
            || last_update.elapsed() >= std::time::Duration::from_millis(200)
        {
            let phase = match progress.phase {
                AnalysisPhase::QuickScan => "quick scan",
                AnalysisPhase::FullAnalysis => "full analysis",
            };
            eprintln!(
                "{phase} {}",
                crate::progress_status(progress.completed, progress.total, phase_started)
            );
            last_update = std::time::Instant::now();
        }
    });
    if clips.is_empty() && photos.is_empty() {
        bail!("nothing usable: all media failed analysis");
    }
    let windows = score_clip_windows(&clips, &style);

    let grid = request.beat_grid.filter(|_| request.beat_snap);
    let (photo_d, clip_d) = match &grid {
        Some(g) => (
            style.photo_beats.max(1) as f64 * g.period,
            style.clip_beats.max(1) as f64 * g.period,
        ),
        None => (style.photo_sec, style.clip_sec),
    };

    let target = if request.duration_music {
        request
            .target_duration
            .context("music duration requires a soundtrack")?
            .max(0.1)
    } else {
        match request.target_duration {
            Some(t) => t.clamp(30.0, 900.0),
            None => style
                .default_duration
                .clamp(style.min_duration, style.max_duration),
        }
    };

    let title_d = if request.title.is_some() {
        match &grid {
            Some(g) => g.quantize_duration(style.title_sec, 1, 16),
            None => style.title_sec,
        }
    } else {
        0.0
    };
    let available = (target - title_d).max(photo_d.min(clip_d));

    let ratio = style.photo_ratio.clamp(0.0, 1.0);
    let avg_d = ratio * photo_d + (1.0 - ratio) * clip_d;
    let n_total = (available / avg_d).round().max(1.0) as usize;
    let mut n_photos = ((n_total as f64 * ratio).round() as usize).min(photos.len());
    let mut n_clips = (n_total - n_photos).min(windows.len());
    if n_photos + n_clips < n_total {
        let extra_photos = (n_total - n_photos - n_clips).min(photos.len() - n_photos);
        n_photos += extra_photos;
        let extra_clips = (n_total - n_photos - n_clips).min(windows.len() - n_clips);
        n_clips += extra_clips;
    }
    if n_photos == 0 && n_clips == 0 {
        bail!("could not select any segments from the analysed media");
    }

    photos.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let photo_candidates: Vec<CandidateItem> = photos
        .iter()
        .enumerate()
        .map(|(index, photo)| CandidateItem {
            id: format!("p{index}"),
            item: SelectedItem::Photo(photo.clone()),
        })
        .collect();
    let selected_windows =
        select_highlight_windows(windows, style.max_highlights_per_clip, usize::MAX);
    let clip_candidates: Vec<CandidateItem> = selected_windows
        .iter()
        .enumerate()
        .map(|(index, window)| CandidateItem {
            id: format!("c{index}"),
            item: SelectedItem::Clip(window.clone()),
        })
        .collect();

    let ai_candidates: Vec<AiCandidate> = photo_candidates
        .iter()
        .take(request.ai.max_candidates)
        .chain(clip_candidates.iter().take(request.ai.max_candidates))
        .map(|candidate| candidate.to_ai_candidate(&clips))
        .collect();
    let ai_selection = if request.ai.enabled {
        match ai::choose_candidates(
            &request.ai,
            &ai_candidates,
            n_photos,
            n_clips,
            &style.name,
            style.order == SegmentOrder::Chronological,
        ) {
            Ok(selection) => selection,
            Err(err) => {
                warnings.push(format!("Mistral AI failed; using local selection: {err:#}"));
                None
            }
        }
    } else {
        None
    };
    let ai_ordered = ai_selection.is_some() && style.order == SegmentOrder::Score;
    let selected_photos = choose_items(
        &photo_candidates,
        n_photos,
        ai_selection
            .as_ref()
            .map(|selection| selection.photos.as_slice()),
    );
    let selected_clips = choose_items(
        &clip_candidates,
        n_clips,
        ai_selection
            .as_ref()
            .map(|selection| selection.clips.as_slice()),
    );

    let ordered_photos = if ai_ordered {
        selected_photos
    } else {
        order_items(selected_photos, style.order)
    };
    let ordered_clips = if ai_ordered {
        selected_clips
    } else {
        order_items(selected_clips, style.order)
    };
    let sequenced = interleave(ordered_photos, ordered_clips);

    let mut segments = Vec::new();
    if request.title.is_some() {
        segments.push(PlannedSegment {
            kind: PlannedKind::Title,
            source: None,
            in_point: 0.0,
            duration: title_d,
            score: 0.0,
            zoom_in: true,
        });
    }

    for item in &sequenced {
        let zoom_in = segments.len() % 2 == 0;
        match item {
            SelectedItem::Photo(p) => segments.push(PlannedSegment {
                kind: PlannedKind::Photo,
                source: Some(p.item.path.clone()),
                in_point: 0.0,
                duration: photo_d,
                score: p.score,
                zoom_in,
            }),
            SelectedItem::Clip(w) => {
                let analysis: &ClipAnalysis = &clips[w.clip_index];
                let source_d = analysis.item.duration;
                let (in_point, duration) = fit_clip_window(w, source_d, clip_d, grid.as_ref());
                if duration < 0.3 {
                    warnings.push(format!(
                        "skipping too-short highlight in {}",
                        analysis.item.path.display()
                    ));
                    continue;
                }
                segments.push(PlannedSegment {
                    kind: PlannedKind::Clip,
                    source: Some(analysis.item.path.clone()),
                    in_point,
                    duration,
                    score: w.score,
                    zoom_in,
                });
            }
        }
    }

    if segments.is_empty() {
        bail!("plan is empty after fitting segments to source durations");
    }
    if request.duration_music {
        fit_segments_to_target(&mut segments, target, &mut warnings);
    }
    let total_duration = segments.iter().map(|s| s.duration).sum();
    let ai_status = if !request.ai.enabled {
        "disabled".to_string()
    } else if ai_selection.is_some() {
        format!("Mistral {} (selection applied)", request.ai.model)
    } else {
        format!("Mistral {} (local fallback)", request.ai.model)
    };
    Ok(EditPlan {
        segments,
        total_duration,
        ai_status,
        music: request.music,
        beat_grid: grid,
        style,
        title: request.title,
        warnings,
    })
}

fn fit_segments_to_target(
    segments: &mut Vec<PlannedSegment>,
    target: f64,
    warnings: &mut Vec<String>,
) {
    let total: f64 = segments.iter().map(|segment| segment.duration).sum();
    if total > target {
        while segments.len() > 1 && segments.len() as f64 * 0.1 > target {
            segments.pop();
        }
        let total: f64 = segments.iter().map(|segment| segment.duration).sum();
        let scale = target / total;
        for segment in segments.iter_mut() {
            segment.duration *= scale;
        }
        warnings.push("segment durations scaled to match the soundtrack length".to_string());
    } else if total < target {
        let remaining = target - total;
        if segments
            .last()
            .map(|segment| segment.kind != PlannedKind::Clip)
            .unwrap_or(false)
        {
            segments.last_mut().unwrap().duration += remaining;
        } else {
            let template = segments.last().unwrap().clone();
            let mut remaining = remaining;
            while remaining > 1e-6 {
                let duration = remaining.min(template.duration);
                segments.push(PlannedSegment {
                    duration,
                    ..template.clone()
                });
                remaining -= duration;
            }
            warnings.push("last clip window repeated to match the soundtrack length".to_string());
        }
    }
}

fn choose_items(
    candidates: &[CandidateItem],
    count: usize,
    preferred_ids: Option<&[String]>,
) -> Vec<SelectedItem> {
    let mut selected = Vec::new();
    let mut used = HashSet::new();
    if let Some(ids) = preferred_ids {
        for id in ids {
            if selected.len() >= count {
                break;
            }
            if let Some(candidate) = candidates
                .iter()
                .find(|candidate| candidate.id == *id)
                .filter(|candidate| used.insert(candidate.id.clone()))
            {
                selected.push(candidate.item.clone());
            }
        }
    }
    for candidate in candidates {
        if selected.len() >= count {
            break;
        }
        if used.insert(candidate.id.clone()) {
            selected.push(candidate.item.clone());
        }
    }
    selected
}

fn fit_clip_window(
    window: &ScoredWindow,
    source_duration: f64,
    wanted: f64,
    grid: Option<&BeatGrid>,
) -> (f64, f64) {
    if source_duration <= 0.0 {
        return (window.start, wanted.min(window.duration));
    }
    let mut duration = wanted.min(source_duration);
    if let Some(g) = grid {
        duration = g.quantize_duration(duration, 1, 32).min(source_duration);
    }
    let max_in = (source_duration - duration).max(0.0);
    let in_point = window.start.min(max_in).max(0.0);
    (in_point, duration)
}

fn order_items(mut items: Vec<SelectedItem>, order: SegmentOrder) -> Vec<SelectedItem> {
    match order {
        SegmentOrder::Score => items.sort_by(|a, b| {
            b.score()
                .partial_cmp(&a.score())
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        SegmentOrder::Chronological => items.sort_by(|a, b| {
            let (path_a, start_a) = a.sort_key();
            let (path_b, start_b) = b.sort_key();
            natural_cmp(&path_a, &path_b).then_with(|| {
                start_a
                    .partial_cmp(&start_b)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        }),
    }
    items
}

fn interleave(photos: Vec<SelectedItem>, clips: Vec<SelectedItem>) -> Vec<SelectedItem> {
    let np = photos.len();
    let nc = clips.len();
    let mut result = Vec::with_capacity(np + nc);
    let (mut p, mut c) = (0usize, 0usize);
    while p < np || c < nc {
        let take_photo = if p >= np {
            false
        } else if c >= nc {
            true
        } else {
            (p as f64 / np as f64) <= (c as f64 / nc as f64)
        };
        if take_photo {
            result.push(photos[p].clone());
            p += 1;
        } else {
            result.push(clips[c].clone());
            c += 1;
        }
    }
    result
}

pub fn print_plan(plan: &EditPlan) {
    println!(
        "Style     : {} ({} segments, {:.0}s)",
        plan.style.name,
        plan.segments.len(),
        plan.total_duration
    );
    println!("AI        : {}", plan.ai_status);
    if let Some(g) = &plan.beat_grid {
        println!(
            "Beat grid : {:.1} BPM, period {:.3}s, offset {:.3}s (confidence {:.2})",
            g.bpm, g.period, g.offset, g.confidence
        );
    }
    if !plan.music.is_empty() {
        for (index, music) in plan.music.iter().enumerate() {
            println!("Music {}   : {}", index + 1, music.display());
        }
    }
    if let Some(t) = &plan.title {
        println!("Title     : {t}");
    }
    println!("{:<8} {:<8} {:<8} {:<7} FILE", "TYPE", "IN", "DUR", "SCORE");
    for segment in &plan.segments {
        let file = segment
            .source
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(title card)".to_string());
        println!(
            "{:<8} {:<8.2} {:<8.2} {:<7.2} {}",
            segment.kind.label(),
            segment.in_point,
            segment.duration,
            segment.score,
            file
        );
    }
    for warning in &plan.warnings {
        eprintln!("WARN: {warning}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(kind: PlannedKind, duration: f64) -> PlannedSegment {
        PlannedSegment {
            kind,
            source: None,
            in_point: 0.0,
            duration,
            score: 0.0,
            zoom_in: true,
        }
    }

    #[test]
    fn music_target_scales_long_plans() {
        let mut segments = vec![
            segment(PlannedKind::Photo, 2.0),
            segment(PlannedKind::Clip, 4.0),
        ];
        fit_segments_to_target(&mut segments, 3.0, &mut Vec::new());
        assert_eq!(segments[0].duration, 1.0);
        assert_eq!(segments[1].duration, 2.0);
    }

    #[test]
    fn music_target_extends_a_photo() {
        let mut segments = vec![segment(PlannedKind::Photo, 2.0)];
        fit_segments_to_target(&mut segments, 5.0, &mut Vec::new());
        assert_eq!(segments[0].duration, 5.0);
    }

    #[test]
    fn music_target_repeats_the_last_clip_window() {
        let mut segments = vec![segment(PlannedKind::Clip, 2.0)];
        fit_segments_to_target(&mut segments, 5.0, &mut Vec::new());
        assert_eq!(segments.len(), 3);
        let total: f64 = segments.iter().map(|segment| segment.duration).sum();
        assert!((total - 5.0).abs() < 1e-6);
        assert_eq!(segments.last().unwrap().duration, 1.0);
    }
}
