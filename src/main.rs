mod ai;
mod analysis;
mod beats;
mod media;
mod plan;
mod proxy;
mod render;
mod style;
mod tui;

use anyhow::{Context, Result, bail};
use clap::{ArgAction, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "videorecap",
    version,
    about = "Beat-matched photo/video recap compiler with local analysis and optional Mistral AI direction"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// One or more photos, clips, or directories (searched recursively); mix locations freely
    inputs: Vec<PathBuf>,

    /// Soundtrack file; repeat -m to concatenate multiple tracks (beat grid uses the first track)
    #[arg(short, long, action = ArgAction::Append)]
    music: Vec<PathBuf>,

    /// Output .mp4 file, always 1920x1080 H.264 + AAC (default: ./<YYYYMMDD>-<Title>-<Style>-vN.mp4)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Style: montage | chronicle | slideshow, or a .conf file (output resolution is fixed at 1920x1080)
    #[arg(short, long, default_value = "montage")]
    style: String,

    /// Use chronological order (only valid for the montage style)
    #[arg(long)]
    chronological: bool,

    /// Target duration in seconds (default: style default, clamped to 2-5 min)
    #[arg(short, long)]
    duration: Option<f64>,

    /// Use the total soundtrack duration instead of the style duration clamp
    #[arg(long)]
    duration_music: bool,

    /// Optional title card text
    #[arg(short, long)]
    title: Option<String>,

    /// Config file with optional Mistral AI settings (see videorecap.conf.example)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Open the interactive terminal UI to select media, music and options
    #[arg(long)]
    tui: bool,

    /// Only print the edit plan, do not encode
    #[arg(long)]
    dry_run: bool,

    /// Parallel analysis/render jobs (default: min(CPU count, 4))
    #[arg(long, default_value_t = default_jobs())]
    jobs: usize,

    /// Do not snap cut points to the detected beat grid
    #[arg(long)]
    no_beat_snap: bool,

    /// Re-encode the final pass (adds cross-fades) instead of fast stream copy
    #[arg(long)]
    final_encode: bool,

    /// Keep the temporary work directory for debugging
    #[arg(long)]
    keep_work: bool,

    /// Override analysis frame rate (lower is faster on slow machines)
    #[arg(long)]
    analysis_fps: Option<u32>,

    /// x264 threads per segment job (default: CPUs/jobs, 0 = auto)
    #[arg(long)]
    encoder_threads: Option<u32>,
}

#[derive(Subcommand)]
enum Commands {
    /// Detect and print the beat grid of a music file
    Beats { music: PathBuf },
    /// List available built-in styles
    Styles,
}

fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(4)
}

fn apply_chronological(style: &mut style::StyleConfig, enabled: bool) -> Result<()> {
    if enabled {
        if style.name != "montage" {
            bail!("--chronological is only available for the montage style");
        }
        style.order = style::SegmentOrder::Chronological;
    }
    Ok(())
}

fn default_encoder_threads(jobs: usize) -> u32 {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    if jobs <= 1 {
        0
    } else {
        (cpus / jobs).max(1) as u32
    }
}

pub(crate) fn format_seconds(seconds: f64) -> String {
    if seconds >= 3600.0 {
        format!(
            "{}h {:02}m",
            seconds as u64 / 3600,
            (seconds as u64 % 3600) / 60
        )
    } else if seconds >= 60.0 {
        format!("{}m {:02}s", seconds as u64 / 60, seconds as u64 % 60)
    } else {
        format!("{seconds:.1}s")
    }
}

pub(crate) fn progress_status(
    completed: usize,
    total: usize,
    started: std::time::Instant,
) -> String {
    let elapsed = started.elapsed().as_secs_f64();
    let percent = if total == 0 {
        0.0
    } else {
        completed as f64 * 100.0 / total as f64
    };
    let eta = if completed == 0 || total <= completed {
        0.0
    } else {
        elapsed / completed as f64 * (total - completed) as f64
    };
    format!(
        "{completed}/{total} ({percent:.0}%) - elapsed {}, ETA {}",
        format_seconds(elapsed),
        format_seconds(eta)
    )
}

pub(crate) fn default_title(inputs: &[PathBuf], title: Option<&str>) -> String {
    if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
        return title.to_string();
    }
    if inputs.len() == 1
        && inputs[0].is_dir()
        && let Some(name) = inputs[0].file_name()
    {
        return name.to_string_lossy().into_owned();
    }
    "recap".to_string()
}

fn sanitize_filename_part(value: &str) -> String {
    let mut sanitized = String::new();
    let mut previous_dash = false;
    for ch in value.chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            sanitized.push(ch);
            previous_dash = false;
        } else if !previous_dash {
            sanitized.push('-');
            previous_dash = true;
        }
    }
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "recap".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn date_stamp_from_unix(seconds: i64) -> String {
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    format!("{year:04}{month:02}{day:02}")
}

fn utc_date_stamp() -> String {
    let seconds = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(err) => -(err.duration().as_secs() as i64),
    };
    date_stamp_from_unix(seconds)
}

fn next_output_version(directory: &std::path::Path, prefix: &str) -> u32 {
    let mut highest = 0;
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(version) = name
                .strip_prefix(prefix)
                .and_then(|name| name.strip_suffix(".mp4"))
                .and_then(|version| version.parse::<u32>().ok())
            {
                highest = highest.max(version);
            }
        }
    }
    highest + 1
}

pub(crate) fn versioned_output_path(
    directory: &std::path::Path,
    title: &str,
    style: &str,
) -> PathBuf {
    let title = sanitize_filename_part(title);
    let style = std::path::Path::new(style)
        .file_stem()
        .map(|style| style.to_string_lossy().into_owned())
        .unwrap_or_else(|| style.to_string());
    let style = sanitize_filename_part(&style);
    let prefix = format!("{}-{title}-{style}-v", utc_date_stamp());
    let version = next_output_version(directory, &prefix);
    directory.join(format!("{prefix}{version}.mp4"))
}

fn default_output(inputs: &[PathBuf], title: Option<&str>, style: &str) -> PathBuf {
    versioned_output_path(
        std::path::Path::new("."),
        &default_title(inputs, title),
        style,
    )
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Some(Commands::Beats { music }) => {
            let grid = beats::detect_beats_in_file(music)
                .with_context(|| format!("analysing {}", music.display()))?;
            match grid {
                Some(g) => {
                    println!("BPM        : {:.1}", g.bpm);
                    println!("Period     : {:.4}s", g.period);
                    println!("First beat : {:.4}s", g.offset);
                    println!("Confidence : {:.2}", g.confidence);
                    let times: Vec<String> = g
                        .beat_times(30.0)
                        .iter()
                        .map(|t| format!("{t:.2}"))
                        .collect();
                    println!("Beats (first 30s): {}", times.join(" "));
                }
                None => println!("no clear beat detected"),
            }
            return Ok(());
        }
        Some(Commands::Styles) => {
            for name in style::StyleConfig::names() {
                let s = style::StyleConfig::builtin(name).unwrap();
                println!(
                    "{:<10} default {:>5.0}s  range {:.0}-{:.0}s  photo {:.1}s/clip {:.1}s  ratio {:.2}  order {:?}",
                    name,
                    s.default_duration,
                    s.min_duration,
                    s.max_duration,
                    s.photo_sec,
                    s.clip_sec,
                    s.photo_ratio,
                    s.order
                );
            }
            return Ok(());
        }
        None => {}
    }

    if cli.tui {
        match tui::run(cli)? {
            Some(cli) => run(cli),
            None => Ok(()),
        }
    } else {
        run(cli)
    }
}

fn run(cli: Cli) -> Result<()> {
    let ai_config = match &cli.config {
        Some(path) => ai::AiConfig::from_file(path)?,
        None => ai::AiConfig::default(),
    };
    if cli.inputs.is_empty() {
        bail!("no inputs given (pass files/directories, or use --tui)");
    }
    let mut style_config = style::StyleConfig::load(&cli.style)?;
    apply_chronological(&mut style_config, cli.chronological)?;
    if let Some(fps) = cli.analysis_fps {
        style_config.analysis_fps = fps;
    }
    let output = cli
        .output
        .clone()
        .unwrap_or_else(|| default_output(&cli.inputs, cli.title.as_deref(), &cli.style));
    if cli.dry_run {
        render::validate_output_file(&output)?;
    } else {
        render::validate_output_destination(&output)?;
    }

    let paths = media::scan_inputs(&cli.inputs)?;
    if paths.is_empty() {
        bail!("no photos or clips found in the given inputs");
    }
    let path_total = paths.len();
    let paths = media::presample_clip_paths(&paths, style_config.analysis_scan_limit);
    if paths.len() < path_total {
        eprintln!(
            "uniform clip sample {}/{} paths before probing",
            paths.len(),
            path_total
        );
    }
    eprintln!("probing {} media files...", paths.len());
    let started = std::time::Instant::now();
    let mut last_update = std::time::Instant::now();
    let items = media::probe_all_with_progress(&paths, cli.jobs, |completed, total| {
        if completed == total || last_update.elapsed() >= std::time::Duration::from_millis(200) {
            eprintln!(
                "probing {}",
                crate::progress_status(completed, total, started)
            );
            last_update = std::time::Instant::now();
        }
    });
    if items.is_empty() {
        bail!("no readable media (ffprobe failed on everything)");
    }

    let music = cli.music.clone();
    if let Some(m) = music.iter().find(|m| !m.is_file()) {
        bail!("music file not found: {}", m.display());
    }
    let beat_grid = match music.first() {
        Some(music_path) if !cli.no_beat_snap => {
            let grid = beats::detect_beats_in_file(music_path)?;
            match &grid {
                Some(g) => eprintln!(
                    "detected {:.1} BPM (period {:.3}s, offset {:.3}s, confidence {:.2})",
                    g.bpm, g.period, g.offset, g.confidence
                ),
                None => eprintln!("no clear beat detected; using fixed segment durations"),
            }
            grid
        }
        _ => None,
    };

    let soundtrack_duration = if music.is_empty() {
        0.0
    } else {
        media::music_duration(&music)?
    };
    let target_duration = if cli.duration_music {
        if music.is_empty() {
            bail!("--duration-music requires at least one soundtrack file");
        }
        Some(cli.duration.unwrap_or(soundtrack_duration))
    } else {
        cli.duration
    };

    let edit_plan = plan::build_plan(plan::PlanRequest {
        items,
        ai: ai_config,
        style: style_config,
        music,
        beat_grid,
        target_duration,
        duration_music: cli.duration_music,
        title: cli.title.clone(),
        jobs: cli.jobs,
        beat_snap: !cli.no_beat_snap,
    })?;
    let edit_plan = if cli.tui && !cli.dry_run {
        match tui::review_plan(edit_plan)? {
            Some(plan) => plan,
            None => {
                eprintln!("render cancelled during fragment review");
                return Ok(());
            }
        }
    } else {
        edit_plan
    };

    plan::print_plan(&edit_plan);
    if cli.dry_run {
        eprintln!("dry run, nothing encoded");
        return Ok(());
    }

    render::render_plan(
        &edit_plan,
        &output,
        &render::RenderOptions {
            jobs: cli.jobs,
            final_encode: cli.final_encode,
            keep_work: cli.keep_work,
            encoder_threads: cli
                .encoder_threads
                .unwrap_or_else(|| default_encoder_threads(cli.jobs)),
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_directory_output_uses_current_working_directory() {
        let input = std::env::temp_dir();
        let output = default_output(std::slice::from_ref(&input), None, "montage");
        let filename = output.file_name().unwrap().to_string_lossy();
        assert!(filename.starts_with(&utc_date_stamp()));
        assert!(filename.contains("-montage-v"));
        assert!(output.is_relative());
        assert!(!output.starts_with(&input));
    }

    #[test]
    fn multiple_inputs_use_recap_in_current_working_directory() {
        let input = std::env::temp_dir();
        let output = default_output(&[input.clone(), input], None, "montage");
        let filename = output.file_name().unwrap().to_string_lossy();
        assert!(filename.starts_with(&utc_date_stamp()));
        assert!(filename.contains("recap-montage-v"));
    }

    #[test]
    fn output_versions_increment_and_titles_are_sanitized() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "videorecap-version-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let first = versioned_output_path(&root, "My Trip/2026", "montage");
        assert!(
            first
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-My-Trip-2026-montage-v1.mp4")
        );
        std::fs::write(&first, b"one").unwrap();
        let second = versioned_output_path(&root, "My Trip/2026", "montage");
        assert!(
            second
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-v2.mp4")
        );
        std::fs::write(&second, b"two").unwrap();
        let third = versioned_output_path(&root, "My Trip/2026", "montage");
        assert!(
            third
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-v3.mp4")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn utc_date_stamp_handles_known_dates() {
        assert_eq!(date_stamp_from_unix(0), "19700101");
        assert_eq!(date_stamp_from_unix(946_684_800), "20000101");
    }

    #[test]
    fn chronological_option_is_limited_to_montage() {
        let mut montage = style::StyleConfig::builtin("montage").unwrap();
        apply_chronological(&mut montage, true).unwrap();
        assert_eq!(montage.order, style::SegmentOrder::Chronological);

        let mut chronicle = style::StyleConfig::builtin("chronicle").unwrap();
        let error = apply_chronological(&mut chronicle, true).unwrap_err();
        assert_eq!(
            error.to_string(),
            "--chronological is only available for the montage style"
        );
        apply_chronological(&mut chronicle, false).unwrap();
        assert_eq!(chronicle.order, style::SegmentOrder::Chronological);
    }

    #[test]
    fn progress_status_contains_percentage_and_eta() {
        let started = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let status = progress_status(1, 4, started);
        assert!(status.contains("1/4 (25%)"));
        assert!(status.contains("ETA"));
        assert_eq!(format_seconds(65.0), "1m 05s");
    }
}
