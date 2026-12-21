use crate::analysis::{
    analyze_items, score_clip_windows, select_highlight_windows, ClipAnalysis, PhotoAnalysis,
    ScoredWindow,
};
use crate::beats::BeatGrid;
use crate::media::{natural_cmp, MediaItem};
use crate::style::{SegmentOrder, StyleConfig};
use anyhow::{bail, Result};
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
    pub music: Option<PathBuf>,
    pub beat_grid: Option<BeatGrid>,
    pub style: StyleConfig,
    pub title: Option<String>,
    pub warnings: Vec<String>,
}

pub struct PlanRequest {
    pub items: Vec<MediaItem>,
    pub style: StyleConfig,
    pub music: Option<PathBuf>,
    pub beat_grid: Option<BeatGrid>,
    pub target_duration: Option<f64>,
    pub title: Option<String>,
    pub jobs: usize,
    pub beat_snap: bool,
}

#[derive(Clone)]
enum SelectedItem {
    Photo(PhotoAnalysis),
    Clip(ScoredWindow),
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
    let (clips, mut photos) = analyze_items(&request.items, &style, request.jobs);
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

    let target = match request.target_duration {
        Some(t) => t.clamp(30.0, 900.0),
        None => style.default_duration.clamp(style.min_duration, style.max_duration),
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

    photos.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let selected_photos: Vec<SelectedItem> = photos
        .iter()
        .take(n_photos)
        .cloned()
        .map(SelectedItem::Photo)
        .collect();
    let selected_windows = select_highlight_windows(windows, style.max_highlights_per_clip, n_clips);
    let selected_clips: Vec<SelectedItem> = selected_windows
        .iter()
        .cloned()
        .map(SelectedItem::Clip)
        .collect();

    let ordered_photos = order_items(selected_photos, style.order);
    let ordered_clips = order_items(selected_clips, style.order);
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
    let total_duration = segments.iter().map(|s| s.duration).sum();
    Ok(EditPlan {
        segments,
        total_duration,
        music: request.music,
        beat_grid: grid,
        style,
        title: request.title,
        warnings,
    })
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

fn interleave(
    photos: Vec<SelectedItem>,
    clips: Vec<SelectedItem>,
) -> Vec<SelectedItem> {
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
    println!("Style     : {} ({} segments, {:.0}s)", plan.style.name, plan.segments.len(), plan.total_duration);
    if let Some(g) = &plan.beat_grid {
        println!(
            "Beat grid : {:.1} BPM, period {:.3}s, offset {:.3}s (confidence {:.2})",
            g.bpm, g.period, g.offset, g.confidence
        );
    }
    if let Some(m) = &plan.music {
        println!("Music     : {}", m.display());
    }
    if let Some(t) = &plan.title {
        println!("Title     : {t}");
    }
    println!(
        "{:<8} {:<8} {:<8} {:<7} {}",
        "TYPE", "IN", "DUR", "SCORE", "FILE"
    );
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
