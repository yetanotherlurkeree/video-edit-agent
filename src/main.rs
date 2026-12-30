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
use clap::{Parser, Subcommand};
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

    /// Soundtrack file; beats are detected and cuts snap to the beat
    #[arg(short, long)]
    music: Option<PathBuf>,

    /// Output .mp4 file, always 1920x1080 H.264 + AAC (default: ./<name>-recap.mp4 for one directory, else ./recap.mp4)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Style: montage | chronicle | slideshow, or a .conf file (output resolution is fixed at 1920x1080)
    #[arg(short, long, default_value = "montage")]
    style: String,

    /// Target duration in seconds (default: style default, clamped to 2-5 min)
    #[arg(short, long)]
    duration: Option<f64>,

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

fn default_output(inputs: &[PathBuf]) -> PathBuf {
    if inputs.len() == 1 && inputs[0].is_dir() {
        let dir = &inputs[0];
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "recap".to_string());
        return PathBuf::from(format!("{name}-recap.mp4"));
    }
    PathBuf::from("recap.mp4")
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
    if let Some(fps) = cli.analysis_fps {
        style_config.analysis_fps = fps;
    }
    let output = cli
        .output
        .clone()
        .unwrap_or_else(|| default_output(&cli.inputs));
    if cli.dry_run {
        render::validate_output_file(&output)?;
    } else {
        render::validate_output_destination(&output)?;
    }

    let paths = media::scan_inputs(&cli.inputs)?;
    if paths.is_empty() {
        bail!("no photos or clips found in the given inputs");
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
    if let Some(m) = music.as_ref().filter(|m| !m.is_file()) {
        bail!("music file not found: {}", m.display());
    }
    let beat_grid = match music.as_ref() {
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

    let edit_plan = plan::build_plan(plan::PlanRequest {
        items,
        ai: ai_config,
        style: style_config,
        music,
        beat_grid,
        target_duration: cli.duration,
        title: cli.title.clone(),
        jobs: cli.jobs,
        beat_snap: !cli.no_beat_snap,
    })?;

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
        let name = input.file_name().unwrap().to_string_lossy();
        let output = default_output(std::slice::from_ref(&input));
        assert_eq!(output, PathBuf::from(format!("{name}-recap.mp4")));
        assert!(output.is_relative());
        assert!(!output.starts_with(&input));
    }

    #[test]
    fn multiple_inputs_use_recap_in_current_working_directory() {
        let input = std::env::temp_dir();
        assert_eq!(
            default_output(&[input.clone(), input]),
            PathBuf::from("recap.mp4")
        );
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
