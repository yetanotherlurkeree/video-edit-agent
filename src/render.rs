use crate::plan::{EditPlan, PlannedKind, PlannedSegment};
use crate::style::{OUTPUT_HEIGHT, OUTPUT_WIDTH, StyleConfig};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub struct RenderOptions {
    pub jobs: usize,
    pub final_encode: bool,
    pub keep_work: bool,
    pub encoder_threads: u32,
}

struct WorkDir {
    path: PathBuf,
    keep: bool,
}

impl WorkDir {
    fn new(keep: bool) -> Result<Self> {
        let unique = format!(
            "videorecap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(path.join("segments"))?;
        Ok(WorkDir { path, keep })
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.path);
        } else {
            eprintln!("work directory kept: {}", self.path.display());
        }
    }
}

fn run_ffmpeg(args: &[String]) -> Result<()> {
    let output = Command::new("ffmpeg")
        .args(args)
        .output()
        .context("starting ffmpeg (is it installed?)")?;
    if !output.status.success() {
        bail!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn base_args() -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ]
}

pub(crate) fn validate_output_file(out: &Path) -> Result<()> {
    let is_mp4 = out
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.eq_ignore_ascii_case("mp4"))
        .unwrap_or(false);
    if !is_mp4 {
        bail!("output must be an .mp4 file: {}", out.display());
    }
    Ok(())
}

pub fn validate_output_destination(out: &Path) -> Result<()> {
    validate_output_file(out)?;
    if out.exists() {
        if !out.is_file() {
            bail!("output exists but is not a file: {}", out.display());
        }
        std::fs::OpenOptions::new()
            .write(true)
            .open(out)
            .with_context(|| format!("output file is not writable: {}", out.display()))?;
        return Ok(());
    }
    let parent = out
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let existing = parent
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .unwrap_or(Path::new("."));
    if !existing.is_dir() {
        bail!("output parent is not a directory: {}", parent.display());
    }
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let probe = existing.join(format!(
        ".videorecap-write-test-{}-{unique}.tmp",
        std::process::id()
    ));
    let mut created = false;
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .with_context(|| format!("output destination is not writable: {}", out.display()))?;
        created = true;
        file.write_all(b"ok")
            .with_context(|| format!("output destination is not writable: {}", out.display()))?;
        Ok(())
    })();
    if created {
        let _ = std::fs::remove_file(&probe);
    }
    result
}

fn verify_output(out: &Path) -> Result<()> {
    let probe = crate::media::probe_media(out)
        .with_context(|| format!("verifying output {}", out.display()))?;
    if probe.width != OUTPUT_WIDTH || probe.height != OUTPUT_HEIGHT {
        bail!(
            "encoded output is {}x{}, expected {}x{}",
            probe.width,
            probe.height,
            OUTPUT_WIDTH,
            OUTPUT_HEIGHT
        );
    }
    Ok(())
}

pub fn render_plan(plan: &EditPlan, out: &Path, options: &RenderOptions) -> Result<()> {
    plan.validate_unique_clips()?;
    let style = &plan.style;
    style.validate_output()?;
    validate_output_destination(out)?;
    let work = WorkDir::new(options.keep_work)?;
    let total = plan.segments.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let segments = &plan.segments;
    let work_path = work.path.clone();
    let started = std::time::Instant::now();

    eprintln!(
        "rendering {total} segments with {} job(s)...",
        options.jobs.max(1)
    );
    std::thread::scope(|scope| {
        for _ in 0..options.jobs.max(1) {
            let errors = Arc::clone(&errors);
            let work_path = work_path.clone();
            let next = &next;
            let done = &done;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    if index >= total {
                        break;
                    }
                    let segment = &segments[index];
                    let seg_path = work_path.join("segments").join(format!("{index:04}.mp4"));
                    let result = render_segment(
                        segment,
                        &seg_path,
                        style,
                        plan.title.as_deref(),
                        options.encoder_threads,
                    );
                    if let Err(err) = result {
                        errors
                            .lock()
                            .unwrap()
                            .push(format!("{}: {err:#}", segment_source_label(segment)));
                    }
                    let finished = done.fetch_add(1, Ordering::SeqCst) + 1;
                    eprintln!(
                        "  [{}] {}",
                        crate::progress_status(finished, total, started),
                        segment_source_label(segment)
                    );
                }
            });
        }
    });

    let errors = errors.lock().unwrap();
    for err in errors.iter() {
        eprintln!("WARN: segment failed: {err}");
    }
    let failed = errors.len();
    drop(errors);

    let mut list = String::new();
    let mut kept = 0usize;
    for index in 0..total {
        let seg_path = work.path.join("segments").join(format!("{index:04}.mp4"));
        if seg_path.is_file() {
            list.push_str(&format!("file '{}'\n", seg_path.display()));
            kept += 1;
        }
    }
    if kept == 0 {
        bail!("nothing encoded (all segments failed)");
    }
    if failed > 0 {
        eprintln!("WARN: {failed} segment(s) failed and were left out");
    }
    let list_path = work.path.join("list.txt");
    std::fs::write(&list_path, &list)?;

    let actual_total: f64 = plan
        .segments
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            work.path
                .join("segments")
                .join(format!("{i:04}.mp4"))
                .is_file()
        })
        .map(|(_, s)| s.duration)
        .sum();

    if let Some(parent) = out.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    if options.final_encode {
        eprintln!("encoding final video (single re-encode pass with fades)...");
        finish_reencode(plan, &list_path, out, actual_total)?;
    } else {
        eprintln!("assembling final video (stream copy, no re-encode)...");
        let audio_path = work.path.join("soundtrack.m4a");
        prepare_audio(plan, actual_total, &audio_path)?;
        let mut args = base_args();
        args.extend([
            "-f".into(),
            "concat".into(),
            "-safe".into(),
            "0".into(),
            "-i".into(),
            list_path.to_string_lossy().into_owned(),
            "-i".into(),
            audio_path.to_string_lossy().into_owned(),
            "-map".into(),
            "0:v".into(),
            "-map".into(),
            "1:a".into(),
            "-c".into(),
            "copy".into(),
            "-movflags".into(),
            "+faststart".into(),
            "-shortest".into(),
            "-f".into(),
            "mp4".into(),
            out.to_string_lossy().into_owned(),
        ]);
        run_ffmpeg(&args)?;
    }
    verify_output(out)?;
    eprintln!("done: {}", out.display());
    Ok(())
}

fn segment_source_label(segment: &PlannedSegment) -> String {
    match &segment.source {
        Some(p) => p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.display().to_string()),
        None => "(title card)".to_string(),
    }
}

fn render_segment(
    segment: &PlannedSegment,
    out: &Path,
    style: &StyleConfig,
    title: Option<&str>,
    encoder_threads: u32,
) -> Result<()> {
    match segment.kind {
        PlannedKind::Title => render_title_segment(
            title.unwrap_or(""),
            out,
            segment.duration,
            style,
            encoder_threads,
        ),
        PlannedKind::Photo => render_photo_segment(segment, out, style, encoder_threads),
        PlannedKind::Clip => render_clip_segment(segment, out, style, encoder_threads),
    }
}

fn encode_args(style: &StyleConfig, encoder_threads: u32) -> Vec<String> {
    let mut args = vec![
        "-an".into(),
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        style.x264_preset.clone(),
        "-crf".into(),
        style.x264_crf.to_string(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-video_track_timescale".into(),
        "12800".into(),
    ];
    if encoder_threads > 0 {
        args.push("-threads".into());
        args.push(encoder_threads.to_string());
    }
    args
}

fn render_photo_segment(
    segment: &PlannedSegment,
    out: &Path,
    style: &StyleConfig,
    encoder_threads: u32,
) -> Result<()> {
    let src = segment.source.as_ref().unwrap();
    let frames = (segment.duration * style.fps as f64).max(1.0) as u32;
    let zstep = (style.zoom_max - 1.0) / frames as f64;
    let zoom_expr = if segment.zoom_in {
        format!("min(zoom+{zstep:.8},{:.4})", style.zoom_max)
    } else {
        format!(
            "if(eq(on,1),{:.4},max(zoom-{zstep:.8},1.0))",
            style.zoom_max
        )
    };
    let filter = format!(
        "scale={}*2:{}*2:force_original_aspect_ratio=increase:flags={},crop={}*2:{}*2,zoompan=z='{zoom_expr}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d=1:s={}x{}:fps={},format=yuv420p",
        style.width,
        style.height,
        style.scale_flags,
        style.width,
        style.height,
        style.width,
        style.height,
        style.fps
    );
    let mut args = base_args();
    args.extend([
        "-loop".into(),
        "1".into(),
        "-i".into(),
        src.to_string_lossy().into_owned(),
        "-t".into(),
        format!("{:.3}", segment.duration),
        "-filter_complex".into(),
        filter,
    ]);
    args.extend(encode_args(style, encoder_threads));
    args.push(out.to_string_lossy().into_owned());
    run_ffmpeg(&args)
}

fn render_clip_segment(
    segment: &PlannedSegment,
    out: &Path,
    style: &StyleConfig,
    encoder_threads: u32,
) -> Result<()> {
    let src = segment.source.as_ref().unwrap();
    let filter = format!(
        "fps={},scale={}:{}:force_original_aspect_ratio=decrease:flags={},pad={}:{}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,format=yuv420p",
        style.fps, style.width, style.height, style.scale_flags, style.width, style.height
    );
    let mut args = base_args();
    args.extend([
        "-ss".into(),
        format!("{:.3}", segment.in_point),
        "-t".into(),
        format!("{:.3}", segment.duration),
        "-i".into(),
        src.to_string_lossy().into_owned(),
        "-vf".into(),
        filter,
    ]);
    args.extend(encode_args(style, encoder_threads));
    args.push(out.to_string_lossy().into_owned());
    run_ffmpeg(&args)
}

pub fn find_font() -> Option<PathBuf> {
    if let Ok(output) = Command::new("fc-match")
        .args(["-f", "%{file}", "sans:bold"])
        .output()
    {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !path.is_empty() && Path::new(&path).is_file() {
            return Some(PathBuf::from(path));
        }
    }
    for candidate in [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
        "/run/current-system/sw/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/nix/var/nix/profiles/system/sw/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ] {
        if Path::new(candidate).is_file() {
            return Some(PathBuf::from(candidate));
        }
    }
    None
}

fn render_title_segment(
    title: &str,
    out: &Path,
    duration: f64,
    style: &StyleConfig,
    encoder_threads: u32,
) -> Result<()> {
    let font = find_font().context("no font found for title card")?;
    let safe = title
        .replace('\\', "\\\\")
        .replace('\'', "’")
        .replace(':', "\\:")
        .replace('%', "\\%");
    let fade_out = (duration - 0.6).max(0.0);
    let size = style.height / 12;
    let filter = format!(
        "drawtext=fontfile={}:text='{}':fontcolor=white:fontsize={}:x=(w-text_w)/2:y=(h-text_h)/2,fade=t=in:d=0.5,fade=t=out:st={fade_out:.2}:d=0.6,format=yuv420p",
        font.display(),
        safe,
        size
    );
    let mut args = base_args();
    args.extend([
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!(
            "color=c=0x0e0e14:s={}x{}:r={}:d={:.3}",
            style.width, style.height, style.fps, duration
        ),
        "-vf".into(),
        filter,
    ]);
    args.extend(encode_args(style, encoder_threads));
    args.push(out.to_string_lossy().into_owned());
    run_ffmpeg(&args)
}

fn music_input_args(plan: &EditPlan, playlist: &Path) -> Result<Vec<String>> {
    let offset = plan.beat_grid.as_ref().map(|g| g.offset).unwrap_or(0.0);
    if plan.music.len() == 1 {
        return Ok(vec![
            "-stream_loop".into(),
            "-1".into(),
            "-ss".into(),
            format!("{offset:.3}"),
            "-i".into(),
            plan.music[0].to_string_lossy().into_owned(),
        ]);
    }
    let mut content = "ffconcat version 1.0\n".to_string();
    for path in &plan.music {
        let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let escaped = absolute
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('\'', "'\\''");
        content.push_str(&format!("file '{escaped}'\n"));
    }
    std::fs::write(playlist, content)
        .with_context(|| format!("writing soundtrack playlist {}", playlist.display()))?;
    Ok(vec![
        "-stream_loop".into(),
        "-1".into(),
        "-ss".into(),
        format!("{offset:.3}"),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        playlist.to_string_lossy().into_owned(),
    ])
}

fn prepare_audio(plan: &EditPlan, total: f64, out: &Path) -> Result<()> {
    let mut args = base_args();
    if !plan.music.is_empty() {
        let fade_out = (total - 2.5).max(0.0);
        args.extend(music_input_args(plan, &out.with_extension("ffconcat"))?);
        args.extend([
            "-t".into(),
            format!("{total:.3}"),
            "-af".into(),
            format!(
                "aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=0.9,afade=t=in:d=1.5,afade=t=out:st={fade_out:.2}:d=2.5"
            ),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "192k".into(),
        ]);
    } else {
        args.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "anullsrc=r=48000:cl=stereo".into(),
            "-t".into(),
            format!("{total:.3}"),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "128k".into(),
        ]);
    }
    args.push(out.to_string_lossy().into_owned());
    run_ffmpeg(&args)
}

fn finish_reencode(plan: &EditPlan, list: &Path, out: &Path, total: f64) -> Result<()> {
    let style = &plan.style;
    let fade_out = (total - 1.0).max(0.0);
    let audio_fade_out = (total - 2.5).max(0.0);
    let mut args = base_args();
    args.extend([
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        list.to_string_lossy().into_owned(),
    ]);
    let filter;
    if !plan.music.is_empty() {
        args.extend(music_input_args(plan, &list.with_extension("ffconcat"))?);
        filter = format!(
            "[0:v]fade=t=in:d=0.5,fade=t=out:st={fade_out:.2}:d=1.0,format=yuv420p[v];[1:a]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=0.9,afade=t=in:d=1.5,afade=t=out:st={audio_fade_out:.2}:d=2.5[a]"
        );
        args.extend([
            "-filter_complex".into(),
            filter,
            "-map".into(),
            "[v]".into(),
            "-map".into(),
            "[a]".into(),
        ]);
    } else {
        args.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "anullsrc=r=48000:cl=stereo".into(),
        ]);
        filter =
            format!("[0:v]fade=t=in:d=0.5,fade=t=out:st={fade_out:.2}:d=1.0,format=yuv420p[v]");
        args.extend([
            "-filter_complex".into(),
            filter,
            "-map".into(),
            "[v]".into(),
            "-map".into(),
            "1:a".into(),
        ]);
    }
    args.extend([
        "-t".into(),
        format!("{total:.3}"),
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "medium".into(),
        "-crf".into(),
        "19".into(),
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "192k".into(),
        "-movflags".into(),
        "+faststart".into(),
        "-f".into(),
        "mp4".into(),
        out.to_string_lossy().into_owned(),
    ]);
    let _ = style;
    run_ffmpeg(&args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_file_must_have_mp4_extension() {
        assert!(validate_output_file(Path::new("recap.mp4")).is_ok());
        assert!(validate_output_file(Path::new("recap.MP4")).is_ok());
        assert!(validate_output_file(Path::new("recap.mkv")).is_err());
        assert!(validate_output_file(Path::new("recap")).is_err());
    }

    #[test]
    fn output_destination_probe_cleans_up_and_preserves_existing_files() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "videorecap-output-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let nested = root.join("nested/recap.mp4");
        validate_output_destination(&nested).unwrap();
        assert!(!nested.parent().unwrap().exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);

        let existing = root.join("existing.mp4");
        std::fs::write(&existing, b"original").unwrap();
        validate_output_destination(&existing).unwrap();
        assert_eq!(std::fs::read(&existing).unwrap(), b"original");
        std::fs::remove_dir_all(root).unwrap();
    }
}
