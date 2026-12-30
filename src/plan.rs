use crate::ai::{self, AiCandidate, AiConfig};
use crate::analysis::{
    AnalysisPhase, ClipAnalysis, PhotoAnalysis, ScoredWindow, analyze_items, hashes_similar,
    score_clip_windows, select_highlight_windows,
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
    pub reserve_clips: Vec<PlannedSegment>,
    pub total_duration: f64,
    pub music: Vec<PathBuf>,
    pub beat_grid: Option<BeatGrid>,
    pub style: StyleConfig,
    pub title: Option<String>,
    pub ai_status: String,
    pub warnings: Vec<String>,
}

impl EditPlan {
    pub fn recalculate_duration(&mut self) {
        self.total_duration = self.segments.iter().map(|segment| segment.duration).sum();
    }

    pub fn sort_chronological(&mut self) {
        self.segments.sort_by(|a, b| match (a.kind, b.kind) {
            (PlannedKind::Title, PlannedKind::Title) => std::cmp::Ordering::Equal,
            (PlannedKind::Title, _) => std::cmp::Ordering::Less,
            (_, PlannedKind::Title) => std::cmp::Ordering::Greater,
            _ => {
                let path_a = a
                    .source
                    .as_ref()
                    .map(|path| path.to_string_lossy())
                    .unwrap_or_default();
                let path_b = b
                    .source
                    .as_ref()
                    .map(|path| path.to_string_lossy())
                    .unwrap_or_default();
                natural_cmp(&path_a, &path_b).then_with(|| {
                    a.in_point
                        .partial_cmp(&b.in_point)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            }
        });
    }

    pub fn validate_unique_clips(&self) -> Result<()> {
        let mut planned = HashSet::new();
        for segment in &self.segments {
            if segment.kind != PlannedKind::Clip {
                continue;
            }
            let source = segment
                .source
                .as_ref()
                .context("clip segment has no source")?;
            if !planned.insert(source) {
                bail!("duplicate clip source in plan: {}", source.display());
            }
        }
        let mut reserve = HashSet::new();
        for segment in &self.reserve_clips {
            if segment.kind != PlannedKind::Clip {
                bail!("reserve bank contains a non-clip segment");
            }
            let source = segment
                .source
                .as_ref()
                .context("reserve clip has no source")?;
            if planned.contains(source) {
                bail!(
                    "reserve clip is already present in the plan: {}",
                    source.display()
                );
            }
            if !reserve.insert(source) {
                bail!(
                    "duplicate clip source in reserve bank: {}",
                    source.display()
                );
            }
        }
        Ok(())
    }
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
                landscape: Some(photo.item.is_landscape()),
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
                landscape: None,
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
    fn sort_key(&self, clips: &[ClipAnalysis]) -> (String, f64) {
        match self {
            SelectedItem::Photo(p) => (p.item.path.to_string_lossy().into_owned(), 0.0),
            SelectedItem::Clip(w) => (
                clips[w.clip_index].item.path.to_string_lossy().into_owned(),
                w.start,
            ),
        }
    }

    fn score(&self) -> f64 {
        match self {
            SelectedItem::Photo(p) => p.score,
            SelectedItem::Clip(w) => w.score,
        }
    }

    fn hash(&self) -> u64 {
        match self {
            SelectedItem::Photo(photo) => photo.hash,
            SelectedItem::Clip(window) => window.hash,
        }
    }

    fn is_clip(&self) -> bool {
        matches!(self, SelectedItem::Clip(_))
    }
}

pub fn build_plan(request: PlanRequest) -> Result<EditPlan> {
    let style = request.style;
    let mut warnings = Vec::new();
    if style.max_highlights_per_clip != 1 {
        warnings.push(
            "multiple highlights per source clip are disabled; each clip is used at most once"
                .to_string(),
        );
    }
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
    let photo_candidates = deduplicate_candidates(
        photos
            .iter()
            .enumerate()
            .map(|(index, photo)| CandidateItem {
                id: format!("p{index}"),
                item: SelectedItem::Photo(photo.clone()),
            })
            .collect(),
        style.similarity_threshold,
    );
    let selected_windows =
        select_highlight_windows(windows, 1, usize::MAX, style.similarity_threshold);
    let clip_candidates = deduplicate_clip_sources(
        deduplicate_candidates(
            selected_windows
                .iter()
                .enumerate()
                .map(|(index, window)| CandidateItem {
                    id: format!("c{index}"),
                    item: SelectedItem::Clip(window.clone()),
                })
                .collect(),
            style.similarity_threshold,
        ),
        &clips,
    );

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

    let sequenced = sequence_items(
        selected_photos,
        selected_clips,
        style.order,
        ai_ordered,
        &clips,
    );
    let sequenced = deduplicate_selected(sequenced, style.similarity_threshold);
    let sequenced = avoid_clip_photo_clip(sequenced);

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
                if let Some(segment) = build_clip_segment(w, &clips, clip_d, grid.as_ref(), zoom_in)
                {
                    segments.push(segment);
                } else {
                    warnings.push(format!(
                        "skipping too-short highlight in {}",
                        clips[w.clip_index].item.path.display()
                    ));
                }
            }
        }
    }

    if segments.is_empty() {
        bail!("plan is empty after fitting segments to source durations");
    }
    if request.duration_music {
        fit_segments_to_target(&mut segments, target, &mut warnings);
    }
    let planned_clip_sources: HashSet<PathBuf> = segments
        .iter()
        .filter(|segment| segment.kind == PlannedKind::Clip)
        .filter_map(|segment| segment.source.clone())
        .collect();
    let reserve_clips: Vec<PlannedSegment> = clip_candidates
        .iter()
        .filter_map(|candidate| {
            let SelectedItem::Clip(window) = &candidate.item else {
                return None;
            };
            let source = &clips[window.clip_index].item.path;
            if planned_clip_sources.contains(source) {
                return None;
            }
            build_clip_segment(window, &clips, clip_d, grid.as_ref(), false)
        })
        .collect();
    let total_duration = segments.iter().map(|s| s.duration).sum();
    if total_duration < target {
        warnings.push(format!(
            "not enough unique media to reach the target duration of {target:.1}s; ending early"
        ));
    }
    let ai_status = if !request.ai.enabled {
        "disabled".to_string()
    } else if ai_selection.is_some() {
        format!("Mistral {} (selection applied)", request.ai.model)
    } else {
        format!("Mistral {} (local fallback)", request.ai.model)
    };
    let plan = EditPlan {
        segments,
        reserve_clips,
        total_duration,
        ai_status,
        music: request.music,
        beat_grid: grid,
        style,
        title: request.title,
        warnings,
    };
    plan.validate_unique_clips()?;
    Ok(plan)
}

fn build_clip_segment(
    window: &ScoredWindow,
    clips: &[ClipAnalysis],
    wanted: f64,
    grid: Option<&BeatGrid>,
    zoom_in: bool,
) -> Option<PlannedSegment> {
    let analysis = &clips[window.clip_index];
    let (in_point, duration) = fit_clip_window(window, analysis.item.duration, wanted, grid);
    (duration >= 0.3).then(|| PlannedSegment {
        kind: PlannedKind::Clip,
        source: Some(analysis.item.path.clone()),
        in_point,
        duration,
        score: window.score,
        zoom_in,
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

fn deduplicate_candidates(candidates: Vec<CandidateItem>, threshold: u32) -> Vec<CandidateItem> {
    let mut accepted: Vec<CandidateItem> = Vec::new();
    for candidate in candidates {
        if accepted
            .iter()
            .any(|other| hashes_similar(candidate.item.hash(), other.item.hash(), threshold))
        {
            continue;
        }
        accepted.push(candidate);
    }
    accepted
}

fn deduplicate_clip_sources(
    candidates: Vec<CandidateItem>,
    clips: &[ClipAnalysis],
) -> Vec<CandidateItem> {
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|candidate| match &candidate.item {
            SelectedItem::Clip(window) => seen.insert(clips[window.clip_index].item.path.clone()),
            SelectedItem::Photo(_) => true,
        })
        .collect()
}

fn deduplicate_selected(items: Vec<SelectedItem>, threshold: u32) -> Vec<SelectedItem> {
    let mut accepted: Vec<SelectedItem> = Vec::new();
    for item in items {
        if accepted
            .iter()
            .any(|other| hashes_similar(item.hash(), other.hash(), threshold))
        {
            continue;
        }
        accepted.push(item);
    }
    accepted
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

fn sequence_items(
    photos: Vec<SelectedItem>,
    clips: Vec<SelectedItem>,
    order: SegmentOrder,
    ai_ordered: bool,
    analyses: &[ClipAnalysis],
) -> Vec<SelectedItem> {
    if !ai_ordered && order == SegmentOrder::Chronological {
        let mut items = photos;
        items.extend(clips);
        return order_items(items, order, analyses);
    }
    let ordered_photos = if ai_ordered {
        photos
    } else {
        order_items(photos, order, analyses)
    };
    let ordered_clips = if ai_ordered {
        clips
    } else {
        order_items(clips, order, analyses)
    };
    interleave(ordered_photos, ordered_clips)
}

fn order_items(
    mut items: Vec<SelectedItem>,
    order: SegmentOrder,
    analyses: &[ClipAnalysis],
) -> Vec<SelectedItem> {
    match order {
        SegmentOrder::Score => items.sort_by(|a, b| {
            b.score()
                .partial_cmp(&a.score())
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        SegmentOrder::Chronological => items.sort_by(|a, b| {
            let (path_a, start_a) = a.sort_key(analyses);
            let (path_b, start_b) = b.sort_key(analyses);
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

fn avoid_clip_photo_clip(items: Vec<SelectedItem>) -> Vec<SelectedItem> {
    let mut result: Vec<SelectedItem> = Vec::with_capacity(items.len());
    for item in items {
        let clip_photo_clip = item.is_clip()
            && result.len() >= 2
            && result[result.len() - 2].is_clip()
            && !result[result.len() - 1].is_clip();
        if clip_photo_clip {
            result.pop();
        }
        result.push(item);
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
    println!(
        "Reserve   : {} unique unused clips",
        plan.reserve_clips.len()
    );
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
    use crate::media::MediaKind;

    fn media_item(path: &str, kind: MediaKind) -> MediaItem {
        MediaItem {
            path: PathBuf::from(path),
            kind,
            duration: if kind == MediaKind::Clip { 6.0 } else { 0.0 },
            width: 1920,
            height: 1080,
        }
    }

    fn photo_item(path: &str, hash: u64, score: f64) -> SelectedItem {
        SelectedItem::Photo(PhotoAnalysis {
            item: media_item(path, MediaKind::Photo),
            sharpness: 0.5,
            normalized_sharpness: 0.5,
            luma: 0.5,
            score,
            hash,
        })
    }

    fn clip_item(clip_index: usize, start: f64, hash: u64, score: f64) -> SelectedItem {
        SelectedItem::Clip(ScoredWindow {
            clip_index,
            start,
            duration: 2.0,
            score,
            motion: 0.02,
            audio_energy: 0.0,
            sharpness: 0.5,
            luma: 0.5,
            hash,
        })
    }

    fn clip_analysis(path: &str) -> ClipAnalysis {
        ClipAnalysis {
            item: media_item(path, MediaKind::Clip),
            frames: Default::default(),
            fps: 1.0,
            audio_rms: Vec::new(),
            audio_window: 0.25,
        }
    }

    fn item_path(item: &SelectedItem, analyses: &[ClipAnalysis]) -> String {
        match item {
            SelectedItem::Photo(photo) => photo.item.path.to_string_lossy().into_owned(),
            SelectedItem::Clip(window) => analyses[window.clip_index]
                .item
                .path
                .to_string_lossy()
                .into_owned(),
        }
    }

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
    fn ai_candidates_include_orientation_for_photos_only() {
        let analyses = vec![clip_analysis("clip.mp4")];
        let landscape = CandidateItem {
            id: "p1".to_string(),
            item: photo_item("landscape.jpg", 1, 1.0),
        }
        .to_ai_candidate(&analyses);
        assert_eq!(landscape.landscape, Some(true));

        let mut portrait_item = photo_item("portrait.jpg", 100, 1.0);
        let SelectedItem::Photo(photo) = &mut portrait_item else {
            unreachable!()
        };
        photo.item.width = 1080;
        photo.item.height = 1920;
        let portrait = CandidateItem {
            id: "p2".to_string(),
            item: portrait_item,
        }
        .to_ai_candidate(&analyses);
        assert_eq!(portrait.landscape, Some(false));

        let clip = CandidateItem {
            id: "c1".to_string(),
            item: clip_item(0, 0.0, 200, 1.0),
        }
        .to_ai_candidate(&analyses);
        assert_eq!(clip.landscape, None);
    }

    #[test]
    fn deduplication_spans_photos_and_clips_and_can_be_disabled() {
        let items = vec![
            photo_item("001.jpg", 0b1010, 1.0),
            clip_item(0, 0.0, 0b1011, 2.0),
            photo_item("002.jpg", u64::MAX, 3.0),
        ];
        let selected = deduplicate_selected(items.clone(), 1);
        assert_eq!(selected.len(), 2);
        assert!(!selected[0].is_clip());
        assert!(!selected[1].is_clip());
        assert_eq!(deduplicate_selected(items, 0).len(), 3);
    }

    #[test]
    fn clip_photo_clip_pattern_drops_only_the_middle_photo() {
        let items = vec![
            clip_item(0, 0.0, 1, 1.0),
            photo_item("001.jpg", 100, 1.0),
            clip_item(1, 2.0, 200, 1.0),
            photo_item("003.jpg", 300, 1.0),
        ];
        let selected = avoid_clip_photo_clip(items);
        assert_eq!(selected.len(), 3);
        assert!(selected[0].is_clip());
        assert!(selected[1].is_clip());
        assert!(!selected[2].is_clip());
        let SelectedItem::Clip(first) = &selected[0] else {
            unreachable!()
        };
        let SelectedItem::Clip(second) = &selected[1] else {
            unreachable!()
        };
        assert_eq!((first.start, second.start), (0.0, 2.0));
        assert!(
            !selected.windows(3).any(|window| {
                window[0].is_clip() && !window[1].is_clip() && window[2].is_clip()
            })
        );
    }

    #[test]
    fn chronological_sequence_sorts_photos_and_clips_together() {
        let analyses = vec![clip_analysis("002.mp4"), clip_analysis("001.mp4")];
        let photos = vec![
            photo_item("003.jpg", 1, 1.0),
            photo_item("000.jpg", 100, 1.0),
        ];
        let clips = vec![clip_item(0, 1.0, 200, 1.0), clip_item(1, 0.0, 300, 1.0)];
        let selected = sequence_items(photos, clips, SegmentOrder::Chronological, false, &analyses);
        let paths: Vec<String> = selected
            .iter()
            .map(|item| item_path(item, &analyses))
            .collect();
        assert_eq!(paths, ["000.jpg", "001.mp4", "002.mp4", "003.jpg"]);
    }

    #[test]
    fn clip_candidates_are_limited_to_one_window_per_source() {
        let analyses = vec![clip_analysis("001.mp4"), clip_analysis("002.mp4")];
        let candidates = vec![
            CandidateItem {
                id: "c0".to_string(),
                item: clip_item(0, 0.0, 1, 3.0),
            },
            CandidateItem {
                id: "c1".to_string(),
                item: clip_item(0, 2.0, 100, 2.0),
            },
            CandidateItem {
                id: "c2".to_string(),
                item: clip_item(1, 0.0, 200, 1.0),
            },
        ];
        let selected = deduplicate_clip_sources(candidates, &analyses);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].id, "c0");
        assert_eq!(selected[1].id, "c2");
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
    fn music_target_does_not_extend_a_short_photo_plan() {
        let mut segments = vec![segment(PlannedKind::Photo, 2.0)];
        fit_segments_to_target(&mut segments, 5.0, &mut Vec::new());
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].duration, 2.0);
    }

    #[test]
    fn music_target_does_not_repeat_the_last_clip_window() {
        let mut segments = vec![segment(PlannedKind::Clip, 2.0)];
        fit_segments_to_target(&mut segments, 5.0, &mut Vec::new());
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].duration, 2.0);
        let total: f64 = segments.iter().map(|segment| segment.duration).sum();
        assert_eq!(total, 2.0);
    }
}
