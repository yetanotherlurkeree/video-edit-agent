use crate::Cli;
use crate::media::{self, MediaKind};
use crate::plan::{EditPlan, PlannedKind, PlannedSegment};
use crate::style::{SegmentOrder, StyleConfig};
use anyhow::{Context, Result, bail};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[derive(PartialEq)]
enum Screen {
    Input,
    Browser,
    Scanning,
    Media,
    Music,
    Options,
}

#[derive(PartialEq, Clone, Copy)]
enum OptionRow {
    Style,
    Duration,
    Output,
    Title,
    Render,
}

struct MediaRow {
    path: PathBuf,
    kind: MediaKind,
    duration: f64,
    width: u32,
    height: u32,
    included: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum BrowserMode {
    Input,
    Output,
    Music,
}

struct BrowserEntry {
    path: PathBuf,
    label: String,
    is_dir: bool,
}

struct BrowserState {
    current_dir: PathBuf,
    entries: Vec<BrowserEntry>,
    selected: usize,
    mode: BrowserMode,
}

struct ScanJob {
    cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<ScanMessage>,
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        self.cancel.store(true, AtomicOrdering::Relaxed);
    }
}

enum ScanMessage {
    Status(String),
    Finished(Result<Vec<crate::media::MediaItem>>),
}

const PREVIEW_WIDTH: usize = 40;
const PREVIEW_HEIGHT: usize = 20;
const VIDEO_THUMB_WIDTH: usize = 16;
const VIDEO_THUMB_HEIGHT: usize = 10;
const VIDEO_PREVIEW_FRACTIONS: [f64; 6] = [0.08, 0.24, 0.40, 0.56, 0.72, 0.88];

enum PreviewImage {
    Photo { rgb: Vec<u8> },
    Video { frames: Vec<PreviewFrame> },
}

struct PreviewFrame {
    rgb: Vec<u8>,
    label: String,
}

struct PendingPreview {
    id: u64,
    path: PathBuf,
    kind: MediaKind,
    duration: f64,
    requested: std::time::Instant,
}

struct PreviewJob {
    id: u64,
    cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<PreviewMessage>,
}

impl Drop for PreviewJob {
    fn drop(&mut self) {
        self.cancel.store(true, AtomicOrdering::Relaxed);
    }
}

enum PreviewMessage {
    Ready {
        id: u64,
        result: Result<PreviewImage>,
    },
}

struct App {
    screen: Screen,
    input_buffer: String,
    browser: Option<BrowserState>,
    scan_job: Option<ScanJob>,
    media: Vec<MediaRow>,
    selected: usize,
    preview_job: Option<PreviewJob>,
    pending_preview: Option<PendingPreview>,
    preview: Option<PreviewImage>,
    preview_status: String,
    preview_request_id: u64,
    music_buffer: String,
    music_paths: Vec<PathBuf>,
    music_selected: usize,
    music_duration: f64,
    duration_music: bool,
    chronological: bool,
    beat_message: String,
    style_index: usize,
    duration: f64,
    output_buffer: String,
    output_auto: bool,
    default_title: String,
    title_buffer: String,
    option_row: OptionRow,
    message: String,
}

impl BrowserState {
    fn open(dir: PathBuf, mode: BrowserMode) -> Result<Self> {
        let current_dir = std::fs::canonicalize(&dir).unwrap_or(dir);
        let mut state = BrowserState {
            current_dir,
            entries: Vec::new(),
            selected: 0,
            mode,
        };
        state.reload()?;
        Ok(state)
    }

    fn reload(&mut self) -> Result<()> {
        let mut entries = Vec::new();
        if let Some(parent) = self.current_dir.parent() {
            entries.push(BrowserEntry {
                path: parent.to_path_buf(),
                label: "..".to_string(),
                is_dir: true,
            });
        }
        let mut directories = Vec::new();
        let mut files = Vec::new();
        let read_dir = std::fs::read_dir(&self.current_dir)
            .with_context(|| format!("reading directory {}", self.current_dir.display()))?;
        for entry in read_dir {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                directories.push(BrowserEntry {
                    path,
                    label: format!("{name}/"),
                    is_dir: true,
                });
            } else if file_type.is_file() {
                let label = match self.mode {
                    BrowserMode::Input => media::kind_for_path(&path).map(|kind| kind.label()),
                    BrowserMode::Music => media::is_audio_file(&path).then_some("music"),
                    BrowserMode::Output => None,
                };
                if let Some(label) = label {
                    files.push(BrowserEntry {
                        path,
                        label: format!("[{label}] {name}"),
                        is_dir: false,
                    });
                }
            }
        }
        directories.sort_by(|a, b| media::natural_cmp(&a.label, &b.label));
        files.sort_by(|a, b| media::natural_cmp(&a.label, &b.label));
        entries.extend(directories);
        entries.extend(files);
        self.entries = entries;
        self.selected = 0;
        Ok(())
    }
}

impl App {
    fn new(cli: &Cli) -> Self {
        let inputs = cli
            .inputs
            .iter()
            .map(|p| format_input_path(p))
            .collect::<Vec<_>>()
            .join(" ");
        let style_index = StyleConfig::names()
            .iter()
            .position(|n| *n == cli.style)
            .unwrap_or(0);
        let default_title = crate::default_title(&cli.inputs, cli.title.as_deref());
        let output_buffer = cli
            .output
            .as_ref()
            .map(|o| o.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                crate::versioned_output_path(Path::new("."), &default_title, &cli.style)
                    .to_string_lossy()
                    .into_owned()
            });
        let music_duration = if cli.music.is_empty() {
            0.0
        } else {
            media::music_duration(&cli.music).unwrap_or(0.0)
        };
        App {
            screen: Screen::Input,
            input_buffer: if inputs.is_empty() {
                ".".to_string()
            } else {
                inputs
            },
            media: Vec::new(),
            browser: None,
            scan_job: None,
            selected: 0,
            preview_job: None,
            pending_preview: None,
            preview: None,
            preview_status: "select media for a preview".to_string(),
            preview_request_id: 0,
            music_buffer: String::new(),
            music_paths: cli.music.clone(),
            music_selected: 0,
            music_duration,
            duration_music: cli.duration_music,
            chronological: cli.chronological,
            beat_message: String::new(),
            style_index,
            duration: cli.duration.unwrap_or_else(|| {
                StyleConfig::builtin(StyleConfig::names()[style_index])
                    .map(|s| s.default_duration)
                    .unwrap_or(150.0)
            }),
            output_buffer,
            output_auto: cli.output.is_none(),
            default_title,
            title_buffer: cli.title.clone().unwrap_or_default(),
            option_row: OptionRow::Style,
            message: String::new(),
        }
    }

    fn start_scan(&mut self) {
        self.message.clear();
        let inputs = match parse_input_paths(&self.input_buffer) {
            Ok(inputs) => inputs,
            Err(err) => {
                self.message = format!("{err:#}");
                return;
            }
        };
        if inputs.is_empty() {
            self.message = "enter or browse for at least one path".to_string();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        self.scan_job = Some(ScanJob { cancel, receiver });
        self.screen = Screen::Scanning;
        self.message = "scanning directories...".to_string();
        let scan_limit = StyleConfig::builtin(StyleConfig::names()[self.style_index])
            .map(|style| style.analysis_scan_limit)
            .unwrap_or(512);
        let started = std::time::Instant::now();
        std::thread::spawn(move || {
            let result = (|| {
                let scan_sender = sender.clone();
                let mut last_scan_update = std::time::Instant::now();
                let paths = media::scan_inputs_progress(&inputs, &worker_cancel, |progress| {
                    if last_scan_update.elapsed() >= Duration::from_millis(100) {
                        let _ = scan_sender.send(ScanMessage::Status(format!(
                            "scanning: {} directories, {} files found - elapsed {} - {}",
                            progress.directories,
                            progress.files,
                            crate::format_seconds(started.elapsed().as_secs_f64()),
                            progress.current.display()
                        )));
                        last_scan_update = std::time::Instant::now();
                    }
                })?;
                let path_total = paths.len();
                let paths = media::presample_clip_paths(&paths, scan_limit);
                if paths.len() < path_total {
                    let _ = sender.send(ScanMessage::Status(format!(
                        "uniform clip sample {}/{} paths before probing",
                        paths.len(),
                        path_total
                    )));
                }
                let _ = sender.send(ScanMessage::Status(format!(
                    "probing {} media files...",
                    paths.len()
                )));
                let probe_sender = sender.clone();
                let mut last_probe_update = std::time::Instant::now();
                media::probe_all_progress(&paths, 4, &worker_cancel, |completed, total| {
                    if completed == total
                        || last_probe_update.elapsed() >= Duration::from_millis(100)
                    {
                        let _ = probe_sender.send(ScanMessage::Status(format!(
                            "probing {}",
                            crate::progress_status(completed, total, started)
                        )));
                        last_probe_update = std::time::Instant::now();
                    }
                })
            })();
            let _ = sender.send(ScanMessage::Finished(result));
        });
    }

    fn poll_scan(&mut self) {
        let Some(job) = self.scan_job.as_ref() else {
            return;
        };
        let (message, cancelled) = match job.receiver.try_recv() {
            Ok(message) => (message, job.cancel.load(AtomicOrdering::Relaxed)),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.scan_job = None;
                self.screen = Screen::Input;
                self.message = "scan worker stopped unexpectedly".to_string();
                return;
            }
        };
        match message {
            ScanMessage::Status(status) => self.message = status,
            ScanMessage::Finished(result) => {
                self.scan_job = None;
                self.screen = Screen::Input;
                if cancelled {
                    self.message = "scan stopped".to_string();
                    return;
                }
                match result {
                    Ok(items) if items.is_empty() => {
                        self.message = "no readable media found".to_string();
                    }
                    Ok(items) => {
                        self.media = items
                            .into_iter()
                            .map(|item| MediaRow {
                                path: item.path,
                                kind: item.kind,
                                duration: item.duration,
                                width: item.width,
                                height: item.height,
                                included: true,
                            })
                            .collect();
                        self.selected = 0;
                        self.message.clear();
                        self.screen = Screen::Media;
                        self.queue_preview();
                    }
                    Err(err) => self.message = format!("{err:#}"),
                }
            }
        }
    }

    fn stop_scan(&mut self) {
        if let Some(job) = &self.scan_job {
            job.cancel.store(true, AtomicOrdering::Relaxed);
            self.message = "stopping scan...".to_string();
        }
    }

    fn queue_preview(&mut self) {
        self.preview_request_id += 1;
        let id = self.preview_request_id;
        self.preview_job = None;
        self.preview = None;
        if let Some(row) = self.media.get(self.selected) {
            self.pending_preview = Some(PendingPreview {
                id,
                path: row.path.clone(),
                kind: row.kind,
                duration: row.duration,
                requested: std::time::Instant::now(),
            });
            self.preview_status = "loading preview...".to_string();
        } else {
            self.pending_preview = None;
            self.preview_status = "no media selected".to_string();
        }
    }

    fn start_preview(&mut self, pending: PendingPreview) {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        let id = pending.id;
        self.preview_job = Some(PreviewJob {
            id,
            cancel,
            receiver,
        });
        std::thread::spawn(move || {
            let result = generate_preview(
                &pending.path,
                pending.kind,
                pending.duration,
                &worker_cancel,
            );
            let _ = sender.send(PreviewMessage::Ready { id, result });
        });
    }

    fn poll_preview(&mut self) {
        let should_start = self
            .pending_preview
            .as_ref()
            .map(|pending| pending.requested.elapsed() >= Duration::from_millis(150))
            .unwrap_or(false);
        if should_start {
            let pending = self.pending_preview.take().unwrap();
            self.start_preview(pending);
        }
        let Some(job) = self.preview_job.as_ref() else {
            return;
        };
        let message = match job.receiver.try_recv() {
            Ok(message) => message,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.preview_job = None;
                self.preview_status = "preview worker stopped unexpectedly".to_string();
                return;
            }
        };
        let PreviewMessage::Ready { id, result } = message;
        if job.id != id || id != self.preview_request_id {
            return;
        }
        self.preview_job = None;
        match result {
            Ok(image) => {
                self.preview = Some(image);
                self.preview_status = "preview ready".to_string();
            }
            Err(err) => {
                self.preview = None;
                self.preview_status = format!("preview failed: {err:#}");
            }
        }
    }

    fn detect_beats(&mut self) {
        let Some(path) = self.music_paths.first() else {
            self.beat_message = "no music selected (silent recap)".to_string();
            return;
        };
        match crate::beats::detect_beats_in_file(path) {
            Ok(Some(g)) => {
                self.beat_message = format!(
                    "first track: {:.1} BPM, period {:.3}s, offset {:.3}s, confidence {:.2}",
                    g.bpm, g.period, g.offset, g.confidence
                );
            }
            Ok(None) => self.beat_message = "no clear beat detected".to_string(),
            Err(err) => self.beat_message = format!("{err:#}"),
        }
    }

    fn included_inputs(&self) -> Vec<PathBuf> {
        self.media
            .iter()
            .filter(|m| m.included)
            .map(|m| m.path.clone())
            .collect()
    }
}

impl App {
    fn open_browser(&mut self) {
        let start = parse_input_paths(&self.input_buffer)
            .ok()
            .and_then(|inputs| inputs.first().cloned())
            .map(|path| {
                if path.is_dir() {
                    path
                } else if path.is_file() {
                    path.parent().unwrap_or(Path::new(".")).to_path_buf()
                } else {
                    path
                }
            })
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        match BrowserState::open(start, BrowserMode::Input) {
            Ok(browser) => {
                self.browser = Some(browser);
                self.screen = Screen::Browser;
                self.message.clear();
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn open_output_browser(&mut self) {
        let configured = PathBuf::from(self.output_buffer.trim());
        let start = if configured.is_dir() {
            configured.clone()
        } else {
            configured
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_path_buf()
        };
        let start = if start.is_dir() {
            start
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        match BrowserState::open(start, BrowserMode::Output) {
            Ok(browser) => {
                self.browser = Some(browser);
                self.screen = Screen::Browser;
                self.message.clear();
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn add_output_directory(&mut self, directory: PathBuf) {
        let output = if self.output_auto {
            crate::versioned_output_path(
                &directory,
                &self.automatic_title(),
                StyleConfig::names()[self.style_index],
            )
        } else {
            let configured = PathBuf::from(self.output_buffer.trim());
            let filename = configured
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| name.to_lowercase().ends_with(".mp4"))
                .unwrap_or_else(|| "recap.mp4".to_string());
            directory.join(filename)
        };
        self.output_buffer = output.to_string_lossy().into_owned();
        self.message = format!("output selected: {}", output.display());
        self.browser = None;
        self.screen = Screen::Options;
    }

    fn automatic_title(&self) -> String {
        if self.title_buffer.trim().is_empty() {
            self.default_title.clone()
        } else {
            self.title_buffer.trim().to_string()
        }
    }

    fn refresh_auto_output(&mut self) {
        if !self.output_auto {
            return;
        }
        let parent = PathBuf::from(self.output_buffer.trim())
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        self.output_buffer = crate::versioned_output_path(
            &parent,
            &self.automatic_title(),
            StyleConfig::names()[self.style_index],
        )
        .to_string_lossy()
        .into_owned();
    }

    fn open_music_browser(&mut self) {
        let start = self
            .music_paths
            .first()
            .and_then(|path| path.parent())
            .filter(|parent| parent.is_dir())
            .map(|parent| parent.to_path_buf())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        match BrowserState::open(start, BrowserMode::Music) {
            Ok(browser) => {
                self.browser = Some(browser);
                self.screen = Screen::Browser;
                self.message.clear();
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn add_music_path(&mut self, path: PathBuf) {
        if !path.is_file() || !media::is_audio_file(&path) {
            self.message = format!("not a supported audio file: {}", path.display());
            return;
        }
        if let Err(err) = media::audio_duration(&path) {
            self.message = format!("cannot read audio {}: {err:#}", path.display());
            return;
        }
        if !self.music_paths.contains(&path) {
            self.music_paths.push(path.clone());
        }
        self.refresh_music_duration();
        self.message = format!("added music: {}", path.display());
        self.browser = None;
        self.screen = Screen::Music;
    }

    fn add_typed_music(&mut self) {
        match parse_input_paths(&self.music_buffer) {
            Ok(paths) if paths.is_empty() => self.screen = Screen::Options,
            Ok(paths) => {
                self.music_buffer.clear();
                for path in paths {
                    self.add_music_path(path);
                }
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn refresh_music_duration(&mut self) {
        if self.music_paths.is_empty() {
            self.music_duration = 0.0;
            self.duration_music = false;
            return;
        }
        match media::music_duration(&self.music_paths) {
            Ok(duration) => {
                self.music_duration = duration;
                if self.duration_music {
                    self.duration = duration;
                }
            }
            Err(err) => self.message = format!("music duration failed: {err:#}"),
        }
    }

    fn remove_music_selected(&mut self) {
        if self.music_paths.is_empty() {
            return;
        }
        self.music_paths
            .remove(self.music_selected.min(self.music_paths.len() - 1));
        self.music_selected = self.music_selected.saturating_sub(1);
        self.refresh_music_duration();
    }

    fn toggle_duration_music(&mut self) {
        if self.duration_music {
            self.duration_music = false;
        } else if self.music_duration > 0.0 {
            self.duration_music = true;
            self.duration = self.music_duration;
        } else {
            self.message = "add music before using music length".to_string();
        }
    }

    fn toggle_chronological(&mut self) {
        if self.style_index != 0 {
            self.message = "chronological order is only available for montage".to_string();
            return;
        }
        self.chronological = !self.chronological;
    }

    fn close_browser(&mut self) {
        self.screen = match self.browser.as_ref().map(|browser| browser.mode) {
            Some(BrowserMode::Output) => Screen::Options,
            Some(BrowserMode::Music) => Screen::Music,
            _ => Screen::Input,
        };
        self.browser = None;
    }

    fn browser_move(&mut self, down: bool) {
        let Some(browser) = &mut self.browser else {
            return;
        };
        if browser.entries.is_empty() {
            return;
        }
        if down {
            browser.selected = (browser.selected + 1).min(browser.entries.len() - 1);
        } else {
            browser.selected = browser.selected.saturating_sub(1);
        }
    }

    fn browser_activate(&mut self) {
        let Some(browser) = &self.browser else {
            return;
        };
        let Some(entry) = browser.entries.get(browser.selected) else {
            return;
        };
        let path = entry.path.clone();
        let is_dir = entry.is_dir;
        let mode = browser.mode;
        if is_dir {
            match BrowserState::open(path, mode) {
                Ok(next) => self.browser = Some(next),
                Err(err) => self.message = format!("{err:#}"),
            }
        } else {
            match mode {
                BrowserMode::Input => self.add_input_path(path),
                BrowserMode::Music => self.add_music_path(path),
                BrowserMode::Output => {}
            }
        }
    }

    fn browser_add_current(&mut self) {
        if let Some(browser) = &self.browser {
            let path = browser.current_dir.clone();
            match browser.mode {
                BrowserMode::Input => self.add_input_path(path),
                BrowserMode::Output => self.add_output_directory(path),
                BrowserMode::Music => {}
            }
        }
    }

    fn add_input_path(&mut self, path: PathBuf) {
        let formatted = format_input_path(&path);
        if !self.input_buffer.trim().is_empty() {
            self.input_buffer.push(' ');
        }
        self.input_buffer.push_str(&formatted);
        self.message = format!("added {}", path.display());
        self.browser = None;
        self.screen = Screen::Input;
    }
}

fn generate_preview(
    path: &Path,
    kind: MediaKind,
    duration: f64,
    cancel: &AtomicBool,
) -> Result<PreviewImage> {
    match kind {
        MediaKind::Photo => generate_photo_preview(path, cancel),
        MediaKind::Clip => generate_video_preview(path, duration, cancel),
    }
}

fn generate_photo_preview(path: &Path, cancel: &AtomicBool) -> Result<PreviewImage> {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-an", "-frames:v", "1", "-vf"])
        .arg(format!(
            "scale={PREVIEW_WIDTH}:{PREVIEW_HEIGHT}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={PREVIEW_WIDTH}:{PREVIEW_HEIGHT}:(ow-iw)/2:(oh-ih)/2:black,format=rgb24"
        ))
        .args(["-f", "rawvideo", "-"]);
    let rgb = run_preview_command(
        &mut command,
        path,
        cancel,
        PREVIEW_WIDTH * PREVIEW_HEIGHT * 3,
    )?;
    Ok(PreviewImage::Photo { rgb })
}

fn generate_video_preview(path: &Path, duration: f64, cancel: &AtomicBool) -> Result<PreviewImage> {
    let timestamps = VIDEO_PREVIEW_FRACTIONS.map(|fraction| fraction * duration.max(0.1));
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error"]);
    for timestamp in timestamps {
        command
            .arg("-ss")
            .arg(format!("{timestamp:.3}"))
            .arg("-i")
            .arg(path);
    }
    command.arg("-an");
    let mut filters = Vec::new();
    for index in 0..timestamps.len() {
        filters.push(format!(
            "[{index}:v]trim=end_frame=1,scale={VIDEO_THUMB_WIDTH}:{VIDEO_THUMB_HEIGHT}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={VIDEO_THUMB_WIDTH}:{VIDEO_THUMB_HEIGHT}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,format=rgb24[v{index}]"
        ));
    }
    let inputs = (0..timestamps.len())
        .map(|index| format!("[v{index}]"))
        .collect::<String>();
    filters.push(format!(
        "{inputs}concat=n={}:v=1:a=0,format=rgb24",
        timestamps.len()
    ));
    command
        .args(["-filter_complex"])
        .arg(filters.join(";"))
        .args([
            "-frames:v",
            &timestamps.len().to_string(),
            "-vsync",
            "0",
            "-f",
            "rawvideo",
            "-",
        ]);
    let frame_bytes = VIDEO_THUMB_WIDTH * VIDEO_THUMB_HEIGHT * 3;
    let bytes = run_preview_command(&mut command, path, cancel, frame_bytes * timestamps.len())?;
    let frames = bytes
        .chunks(frame_bytes)
        .zip(timestamps)
        .map(|(rgb, timestamp)| PreviewFrame {
            rgb: rgb.to_vec(),
            label: format!("{timestamp:.1}s"),
        })
        .collect();
    Ok(PreviewImage::Video { frames })
}

fn run_preview_command(
    command: &mut Command,
    path: &Path,
    cancel: &AtomicBool,
    expected: usize,
) -> Result<Vec<u8>> {
    if cancel.load(AtomicOrdering::Relaxed) {
        bail!("preview cancelled");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("starting preview for {}", path.display()))?;
    let status = loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("preview cancelled");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .context("reading preview pixels")?;
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .context("reading preview errors")?;
    if !status.success() {
        bail!(
            "ffmpeg preview failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    if stdout.len() != expected {
        bail!(
            "preview returned {} bytes, expected {expected}",
            stdout.len()
        );
    }
    Ok(stdout)
}

pub fn run(cli: Cli) -> Result<Option<Cli>> {
    let mut terminal = ratatui::init();
    let result = app_loop(&mut terminal, &cli);
    ratatui::restore();
    result
}

fn app_loop(terminal: &mut ratatui::DefaultTerminal, cli: &Cli) -> Result<Option<Cli>> {
    let mut app = App::new(cli);
    loop {
        app.poll_scan();
        app.poll_preview();
        terminal.draw(|frame| draw(frame, &app))?;
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        match app.screen {
            Screen::Input => {
                if handle_input_screen(&mut app, key)? {
                    return Ok(None);
                }
            }
            Screen::Browser => handle_browser_screen(&mut app, key),
            Screen::Scanning => {
                if handle_scanning_screen(&mut app, key) {
                    return Ok(None);
                }
            }
            Screen::Media => {
                if handle_media_screen(&mut app, key) {
                    return Ok(None);
                }
            }
            Screen::Music => {
                if handle_music_screen(&mut app, key) {
                    return Ok(None);
                }
            }
            Screen::Options => {
                if let Some(finished) = handle_options_screen(&mut app, key) {
                    return Ok(Some(finished.build_cli(cli)));
                }
                if app.message == "__quit__" {
                    return Ok(None);
                }
            }
        }
    }
}

struct Finished {
    inputs: Vec<PathBuf>,
    music: Vec<PathBuf>,
    style: String,
    duration: f64,
    duration_music: bool,
    chronological: bool,
    output: PathBuf,
    title: Option<String>,
}

impl Finished {
    fn build_cli(self, cli: &Cli) -> Cli {
        Cli {
            command: None,
            inputs: self.inputs,
            music: self.music,
            output: Some(self.output),
            style: self.style,
            duration: Some(self.duration),
            duration_music: self.duration_music,
            chronological: self.chronological,
            title: self.title,
            tui: true,
            config: cli.config.clone(),
            dry_run: cli.dry_run,
            jobs: cli.jobs,
            no_beat_snap: cli.no_beat_snap,
            final_encode: cli.final_encode,
            keep_work: cli.keep_work,
            analysis_fps: cli.analysis_fps,
            encoder_threads: cli.encoder_threads,
        }
    }
}

pub fn review_plan(plan: EditPlan) -> Result<Option<EditPlan>> {
    let mut terminal = ratatui::init();
    let result = review_loop(&mut terminal, plan);
    ratatui::restore();
    result
}

struct ReviewApp {
    plan: EditPlan,
    selected: usize,
    message: String,
}

impl ReviewApp {
    fn new(plan: EditPlan) -> Result<Self> {
        plan.validate_unique_clips()?;
        Ok(Self {
            plan,
            selected: 0,
            message: String::new(),
        })
    }

    fn take_reserve(&mut self, duration: f64) -> Option<PlannedSegment> {
        while !self.plan.reserve_clips.is_empty() {
            let mut candidate = self.plan.reserve_clips.remove(0);
            let duplicate = self.plan.segments.iter().any(|segment| {
                segment.kind == PlannedKind::Clip && segment.source == candidate.source
            });
            candidate.duration = duration.min(candidate.duration);
            if !duplicate && candidate.duration >= 0.3 {
                return Some(candidate);
            }
        }
        None
    }

    fn delete_selected(&mut self) -> Result<()> {
        let Some(removed) = self.plan.segments.get(self.selected).cloned() else {
            return Ok(());
        };
        if removed.kind == PlannedKind::Title {
            self.message = "the title card cannot be replaced".to_string();
            return Ok(());
        }
        let removed_name = review_segment_name(&removed);
        self.plan.segments.remove(self.selected);
        if let Some(replacement) = self.take_reserve(removed.duration) {
            let replacement_name = review_segment_name(&replacement);
            let source = replacement.source.clone();
            let in_point = replacement.in_point;
            let index = self.selected.min(self.plan.segments.len());
            self.plan.segments.insert(index, replacement);
            if self.plan.style.order == SegmentOrder::Chronological {
                self.plan.sort_chronological();
                self.selected = self
                    .plan
                    .segments
                    .iter()
                    .position(|segment| segment.source == source && segment.in_point == in_point)
                    .unwrap_or(index);
            }
            self.message = format!("replaced {removed_name} with reserve {replacement_name}");
        } else {
            self.plan.warnings.push(format!(
                "removed {removed_name}; no unique reserve clip available"
            ));
            self.message = format!("removed {removed_name}; reserve bank is empty");
            self.selected = self
                .selected
                .min(self.plan.segments.len().saturating_sub(1));
        }
        self.plan.recalculate_duration();
        self.plan.validate_unique_clips()?;
        Ok(())
    }
}

enum ReviewAction {
    Continue,
    Render,
    Cancel,
}

fn handle_review_screen(app: &mut ReviewApp, key: KeyEvent) -> ReviewAction {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected = app.selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if app.selected + 1 < app.plan.segments.len() {
                app.selected += 1;
            }
        }
        KeyCode::Delete => {
            if let Err(err) = app.delete_selected() {
                app.message = format!("review failed: {err:#}");
            }
        }
        KeyCode::Enter => {
            if app
                .plan
                .segments
                .iter()
                .any(|segment| segment.kind != PlannedKind::Title)
            {
                return ReviewAction::Render;
            }
            app.message = "at least one photo or clip is required".to_string();
        }
        KeyCode::Esc | KeyCode::Char('q') => return ReviewAction::Cancel,
        _ => {}
    }
    ReviewAction::Continue
}

fn review_loop(
    terminal: &mut ratatui::DefaultTerminal,
    plan: EditPlan,
) -> Result<Option<EditPlan>> {
    let mut app = ReviewApp::new(plan)?;
    loop {
        terminal.draw(|frame| draw_review(frame, &app))?;
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        match handle_review_screen(&mut app, key) {
            ReviewAction::Continue => {}
            ReviewAction::Render => {
                app.plan.validate_unique_clips()?;
                return Ok(Some(app.plan));
            }
            ReviewAction::Cancel => return Ok(None),
        }
    }
}

fn review_segment_name(segment: &PlannedSegment) -> String {
    segment
        .source
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "title card".to_string())
}

fn draw_review(frame: &mut ratatui::Frame, app: &ReviewApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(3)])
        .split(frame.area());
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
        .split(chunks[0]);
    let items: Vec<ListItem> = app
        .plan
        .segments
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            let content = format!(
                "{:>3} {:<5} in {:>6.2}s  {:>6.2}s  {}",
                index + 1,
                segment.kind.label(),
                segment.in_point,
                segment.duration,
                review_segment_name(segment)
            );
            ListItem::new(content)
        })
        .collect();
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(format!(
        "Review fragments ({}, total {:.1}s)",
        app.plan.segments.len(),
        app.plan.total_duration
    )));
    let mut state = ratatui::widgets::ListState::default();
    state.select((!app.plan.segments.is_empty()).then_some(app.selected));
    frame.render_stateful_widget(list, columns[0], &mut state);

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(7), Constraint::Min(3)])
        .split(columns[1]);
    let selected = app.plan.segments.get(app.selected);
    let details = selected
        .map(|segment| {
            vec![
                Line::from(review_segment_name(segment)),
                Line::from(
                    segment
                        .source
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "title card".to_string()),
                ),
                Line::from(format!(
                    "{} | in {:.2}s | duration {:.2}s",
                    segment.kind.label(),
                    segment.in_point,
                    segment.duration
                )),
                Line::from(format!("score {:.2}", segment.score)),
            ]
        })
        .unwrap_or_else(|| vec![Line::from("no fragment selected")]);
    frame.render_widget(
        Paragraph::new(details).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Selected fragment"),
        ),
        right[0],
    );
    let reserve: Vec<ListItem> = if app.plan.reserve_clips.is_empty() {
        vec![ListItem::new("no reserve clips available")]
    } else {
        app.plan
            .reserve_clips
            .iter()
            .map(|segment| {
                ListItem::new(format!(
                    "{}  in {:.2}s  {:.2}s",
                    review_segment_name(segment),
                    segment.in_point,
                    segment.duration
                ))
            })
            .collect()
    };
    frame.render_widget(
        List::new(reserve).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Reserve clips ({})", app.plan.reserve_clips.len())),
        ),
        right[1],
    );
    let hint = "up/down = select, Delete = remove + refill, Enter = render, q/Esc = cancel";
    let message = if app.message.is_empty() {
        hint.to_string()
    } else {
        format!("{} | {hint}", app.message)
    };
    frame.render_widget(
        Paragraph::new(message).block(Block::default().borders(Borders::ALL)),
        chunks[1],
    );
}

fn handle_text_key(key: KeyEvent, buffer: &mut String) -> bool {
    match key.code {
        KeyCode::Char(c) => {
            buffer.push(c);
            true
        }
        KeyCode::Backspace => {
            buffer.pop();
            true
        }
        _ => false,
    }
}

fn handle_input_screen(app: &mut App, key: KeyEvent) -> Result<bool> {
    match key.code {
        KeyCode::Esc => return Ok(true),
        KeyCode::Enter => app.start_scan(),
        KeyCode::F(2) => app.open_browser(),
        _ => {
            handle_text_key(key, &mut app.input_buffer);
        }
    }
    Ok(false)
}

fn handle_browser_screen(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => app.close_browser(),
        KeyCode::Up | KeyCode::Char('k') => app.browser_move(false),
        KeyCode::Down | KeyCode::Char('j') => app.browser_move(true),
        KeyCode::Enter => app.browser_activate(),
        KeyCode::Char('a') => app.browser_add_current(),
        _ => {}
    }
}

fn handle_scanning_screen(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('q') => return true,
        KeyCode::Esc | KeyCode::Char('s') => app.stop_scan(),
        _ => {}
    }
    false
}

fn handle_media_screen(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return true,
        KeyCode::Up | KeyCode::Char('k') => {
            let previous = app.selected;
            app.selected = app.selected.saturating_sub(1);
            if app.selected != previous {
                app.queue_preview();
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let previous = app.selected;
            if app.selected + 1 < app.media.len() {
                app.selected += 1;
            }
            if app.selected != previous {
                app.queue_preview();
            }
        }
        KeyCode::Char(' ') => {
            if let Some(row) = app.media.get_mut(app.selected) {
                row.included = !row.included;
            }
        }
        KeyCode::Char('a') => {
            let all = app.media.iter().all(|m| m.included);
            for row in app.media.iter_mut() {
                row.included = !all;
            }
        }
        KeyCode::Enter => {
            if app.included_inputs().is_empty() {
                app.message = "select at least one file".to_string();
            } else {
                app.screen = Screen::Music;
            }
        }
        _ => {}
    }
    false
}

fn handle_music_screen(app: &mut App, key: KeyEvent) -> bool {
    if let KeyCode::Char(c) = key.code {
        if c == 'q' && key.modifiers.contains(KeyModifiers::CONTROL) {
            return true;
        }
        handle_text_key(key, &mut app.music_buffer);
        return false;
    }
    match key.code {
        KeyCode::Esc => app.screen = Screen::Media,
        KeyCode::Enter => app.add_typed_music(),
        KeyCode::F(2) => app.open_music_browser(),
        KeyCode::F(4) => app.detect_beats(),
        KeyCode::Delete => app.remove_music_selected(),
        KeyCode::Up => {
            app.music_selected = app.music_selected.saturating_sub(1);
        }
        KeyCode::Down => {
            if !app.music_paths.is_empty() {
                app.music_selected = (app.music_selected + 1).min(app.music_paths.len() - 1);
            }
        }
        _ => {
            handle_text_key(key, &mut app.music_buffer);
        }
    }
    false
}

fn handle_options_screen(app: &mut App, key: KeyEvent) -> Option<Finished> {
    if matches!(app.option_row, OptionRow::Title | OptionRow::Output)
        && matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace)
    {
        match app.option_row {
            OptionRow::Output => {
                if handle_text_key(key, &mut app.output_buffer) {
                    app.output_auto = false;
                }
            }
            OptionRow::Title => {
                if handle_text_key(key, &mut app.title_buffer) && app.output_auto {
                    app.refresh_auto_output();
                }
            }
            _ => unreachable!(),
        }
        return None;
    }
    match key.code {
        KeyCode::Char('q')
            if app.option_row != OptionRow::Title && app.option_row != OptionRow::Output =>
        {
            app.message = "__quit__".to_string();
            return None;
        }
        KeyCode::Esc => app.screen = Screen::Music,
        KeyCode::Up => {
            app.option_row = match app.option_row {
                OptionRow::Style => OptionRow::Render,
                OptionRow::Duration => OptionRow::Style,
                OptionRow::Output => OptionRow::Duration,
                OptionRow::Title => OptionRow::Output,
                OptionRow::Render => OptionRow::Title,
            };
        }
        KeyCode::Down | KeyCode::Tab => {
            app.option_row = match app.option_row {
                OptionRow::Style => OptionRow::Duration,
                OptionRow::Duration => OptionRow::Output,
                OptionRow::Output => OptionRow::Title,
                OptionRow::Title => OptionRow::Render,
                OptionRow::Render => OptionRow::Style,
            };
        }
        KeyCode::Left => match app.option_row {
            OptionRow::Style => {
                app.style_index = app.style_index.checked_sub(1).unwrap_or(2);
                app.chronological = false;
                if !app.duration_music {
                    app.duration = StyleConfig::builtin(StyleConfig::names()[app.style_index])
                        .map(|s| s.default_duration)
                        .unwrap_or(app.duration);
                }
                app.refresh_auto_output();
            }
            OptionRow::Duration => {
                app.duration_music = false;
                app.duration = (app.duration - 15.0).max(30.0);
            }
            _ => {}
        },
        KeyCode::Right => match app.option_row {
            OptionRow::Style => {
                app.style_index = (app.style_index + 1) % 3;
                app.chronological = false;
                if !app.duration_music {
                    app.duration = StyleConfig::builtin(StyleConfig::names()[app.style_index])
                        .map(|s| s.default_duration)
                        .unwrap_or(app.duration);
                }
                app.refresh_auto_output();
            }
            OptionRow::Duration => {
                app.duration_music = false;
                app.duration = (app.duration + 15.0).min(900.0);
            }
            _ => {}
        },
        KeyCode::F(2) => {
            if app.option_row == OptionRow::Output {
                app.open_output_browser();
            }
        }
        KeyCode::Enter => {
            if app.option_row == OptionRow::Style {
                app.toggle_chronological();
                return None;
            }
            if app.option_row == OptionRow::Duration {
                app.toggle_duration_music();
                return None;
            }
            if app.option_row == OptionRow::Render {
                if app.output_auto {
                    app.refresh_auto_output();
                }
                let inputs = app.included_inputs();
                if inputs.is_empty() {
                    app.message = "select at least one file".to_string();
                    return None;
                }
                let output = PathBuf::from(app.output_buffer.trim());
                if let Err(err) = crate::render::validate_output_destination(&output) {
                    app.message = format!("output check failed: {err:#}");
                    return None;
                }
                if app.duration_music && app.music_duration <= 0.0 {
                    app.message = "music length requires at least one readable track".to_string();
                    return None;
                }
                app.message = format!("output writable: {}", output.display());
                let music = app.music_paths.clone();
                let title = match app.title_buffer.trim() {
                    "" => None,
                    title => Some(title.to_string()),
                };
                return Some(Finished {
                    inputs,
                    music,
                    style: StyleConfig::names()[app.style_index].to_string(),
                    duration: if app.duration_music {
                        app.music_duration
                    } else {
                        app.duration
                    },
                    duration_music: app.duration_music,
                    chronological: app.chronological,
                    output,
                    title,
                });
            }
        }
        KeyCode::Char('r')
            if app.option_row != OptionRow::Title && app.option_row != OptionRow::Output =>
        {
            app.option_row = OptionRow::Render;
        }
        _ => match app.option_row {
            OptionRow::Output => {
                if handle_text_key(key, &mut app.output_buffer) {
                    app.output_auto = false;
                }
            }
            OptionRow::Title => {
                if handle_text_key(key, &mut app.title_buffer) && app.output_auto {
                    app.refresh_auto_output();
                }
            }
            _ => {}
        },
    }
    None
}

fn draw(frame: &mut ratatui::Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(3)])
        .split(frame.area());
    match app.screen {
        Screen::Input => draw_input(frame, app, chunks[0]),
        Screen::Browser => draw_browser(frame, app, chunks[0]),
        Screen::Scanning => draw_scanning(frame, app, chunks[0]),
        Screen::Media => draw_media(frame, app, chunks[0]),
        Screen::Music => draw_music(frame, app, chunks[0]),
        Screen::Options => draw_options(frame, app, chunks[0]),
    }
    let hint = match app.screen {
        Screen::Input => "type paths or F2 = browse, Enter = scan, Esc = quit",
        Screen::Browser => match app.browser.as_ref().map(|browser| browser.mode) {
            Some(BrowserMode::Output) => {
                "up/down = move, Enter = open folder, a = use folder, Esc = back"
            }
            Some(BrowserMode::Music) => "up/down = move, Enter = open folder/add music, Esc = back",
            _ => "up/down = move, Enter = open/add file, a = add folder, Esc = back",
        },
        Screen::Scanning => "Esc/s = stop scan, q = quit",
        Screen::Media => {
            "up/down = move + preview, space = include/exclude, a = all, Enter = next, q = quit"
        }
        Screen::Music => {
            "Enter = add/next, F2 = browse, F4 = beats, Delete = remove, Ctrl+Q = quit"
        }
        Screen::Options => {
            "up/down = row, F2 Output = browse, Enter Style = chronological / Duration = music / Render = build, q = quit"
        }
    };
    let message = if app.message.is_empty() {
        hint.to_string()
    } else {
        format!("{} | {}", app.message, hint)
    };
    let footer = Paragraph::new(message).block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, chunks[1]);
}

fn draw_input(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let text = vec![
        Line::from("Select media to compile into a recap."),
        Line::from(""),
        Line::from(vec![
            Span::styled("Paths: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(&app.input_buffer),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(text).block(Block::default().borders(Borders::ALL).title("videorecap")),
        area,
    );
}

fn draw_browser(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let Some(browser) = &app.browser else {
        return;
    };
    let items: Vec<ListItem> = browser
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let style = if index == browser.selected {
                Style::default().bg(Color::DarkGray)
            } else {
                Style::default()
            };
            ListItem::new(entry.label.clone()).style(style)
        })
        .collect();
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(format!(
        "Browse {} {}",
        if browser.mode == BrowserMode::Output {
            "output"
        } else if browser.mode == BrowserMode::Music {
            "music"
        } else {
            "input"
        },
        browser.current_dir.display()
    )));
    let mut state = ratatui::widgets::ListState::default();
    state.select(Some(browser.selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_scanning(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let text = vec![
        Line::from("Scanning media in a background worker."),
        Line::from(""),
        Line::from(app.message.clone()),
    ];
    frame.render_widget(
        Paragraph::new(text).block(Block::default().borders(Borders::ALL).title("Scanning")),
        area,
    );
}

fn draw_media(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);
    let items: Vec<ListItem> = app
        .media
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mark = if row.included { "[x]" } else { "[ ]" };
            let name = row
                .path
                .file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| row.path.to_string_lossy());
            let content = format!(
                "{mark} {:<5} {:>7.1}s {:>9} {name}",
                row.kind.label(),
                row.duration,
                format!("{}x{}", row.width, row.height),
            );
            let style = if i == app.selected {
                Style::default().bg(Color::DarkGray)
            } else {
                Style::default()
            };
            ListItem::new(content).style(style)
        })
        .collect();
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(format!(
        "Media ({} files, {}/{})",
        app.media.len(),
        app.selected + 1,
        app.media.len()
    )));
    let mut state = ratatui::widgets::ListState::default();
    state.select((!app.media.is_empty()).then_some(app.selected));
    frame.render_stateful_widget(list, columns[0], &mut state);
    draw_media_preview(frame, app, columns[1]);
}

fn draw_media_preview(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let Some(row) = app.media.get(app.selected) else {
        frame.render_widget(
            Paragraph::new("no media selected").block(Block::default().borders(Borders::ALL)),
            area,
        );
        return;
    };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(7), Constraint::Min(3)])
        .split(area);
    let filename = row
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| row.path.display().to_string());
    let metadata = vec![
        Line::from(filename),
        Line::from(row.path.display().to_string()),
        Line::from(format!(
            "{} | {}x{} | {:.1}s",
            row.kind.label(),
            row.width,
            row.height,
            row.duration
        )),
        Line::from(if row.included { "included" } else { "excluded" }),
        Line::from(app.preview_status.clone()),
    ];
    frame.render_widget(
        Paragraph::new(metadata).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Selected media"),
        ),
        rows[0],
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .title(if row.kind == MediaKind::Clip {
            "Video frames (6)"
        } else {
            "Photo preview"
        });
    let inner = block.inner(rows[1]);
    frame.render_widget(block, rows[1]);
    let Some(preview) = &app.preview else {
        frame.render_widget(Paragraph::new("no preview available"), inner);
        return;
    };
    match preview {
        PreviewImage::Photo { rgb } => render_photo_preview(frame, inner, rgb),
        PreviewImage::Video { frames } => render_video_preview(frame, inner, frames),
    }
}

fn render_photo_preview(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, rgb: &[u8]) {
    let width = (area.width as usize).min(PREVIEW_WIDTH);
    let height = (area.height as usize).min(PREVIEW_HEIGHT / 2);
    let lines: Vec<Line> = (0..height)
        .map(|y| {
            let spans = (0..width)
                .map(|x| {
                    let top = ((y * 2) * PREVIEW_WIDTH + x) * 3;
                    let bottom = ((y * 2 + 1) * PREVIEW_WIDTH + x) * 3;
                    Span::styled(
                        "▀",
                        Style::default()
                            .fg(preview_color(rgb, top))
                            .bg(preview_color(rgb, bottom)),
                    )
                })
                .collect::<Vec<_>>();
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_video_preview(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    frames: &[PreviewFrame],
) {
    let mut lines = Vec::new();
    for row in 0..2 {
        let mut labels = Vec::new();
        for column in 0..3 {
            if let Some(frame) = frames.get(row * 3 + column) {
                labels.push(Span::raw(format!(
                    "{:<width$}",
                    frame.label,
                    width = VIDEO_THUMB_WIDTH
                )));
            } else {
                labels.push(Span::raw(" ".repeat(VIDEO_THUMB_WIDTH)));
            }
            if column < 2 {
                labels.push(Span::raw("  "));
            }
        }
        lines.push(Line::from(labels));
        for y in 0..VIDEO_THUMB_HEIGHT / 2 {
            let mut spans = Vec::new();
            for column in 0..3 {
                if let Some(frame) = frames.get(row * 3 + column) {
                    for x in 0..VIDEO_THUMB_WIDTH {
                        let top = ((y * 2) * VIDEO_THUMB_WIDTH + x) * 3;
                        let bottom = ((y * 2 + 1) * VIDEO_THUMB_WIDTH + x) * 3;
                        spans.push(Span::styled(
                            "▀",
                            Style::default()
                                .fg(preview_color(&frame.rgb, top))
                                .bg(preview_color(&frame.rgb, bottom)),
                        ));
                    }
                } else {
                    spans.push(Span::raw(" ".repeat(VIDEO_THUMB_WIDTH)));
                }
                if column < 2 {
                    spans.push(Span::raw("  "));
                }
            }
            lines.push(Line::from(spans));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn preview_color(rgb: &[u8], index: usize) -> Color {
    Color::Rgb(rgb[index], rgb[index + 1], rgb[index + 2])
}

fn draw_music(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(5), Constraint::Min(3)])
        .split(area);
    let text = vec![
        Line::from("Enter = add typed paths / next when empty"),
        Line::from(vec![
            Span::styled("Music: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(&app.music_buffer),
        ]),
        Line::from(app.beat_message.clone()),
    ];
    frame.render_widget(
        Paragraph::new(text).block(Block::default().borders(Borders::ALL).title("Music input")),
        rows[0],
    );
    let items: Vec<ListItem> = app
        .music_paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| path.to_string_lossy());
            let style = if index == app.music_selected {
                Style::default().bg(Color::DarkGray)
            } else {
                Style::default()
            };
            ListItem::new(format!("{} {name}", index + 1)).style(style)
        })
        .collect();
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(format!(
        "Soundtrack ({} tracks, total {:.1}s)",
        app.music_paths.len(),
        app.music_duration
    )));
    let mut state = ratatui::widgets::ListState::default();
    state.select((!app.music_paths.is_empty()).then_some(app.music_selected));
    frame.render_stateful_widget(list, rows[1], &mut state);
}

fn draw_options(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let rows = [
        (
            OptionRow::Style,
            format!(
                "Style    : {}{}",
                StyleConfig::names()[app.style_index],
                if app.chronological && app.style_index == 0 {
                    " (chronological)"
                } else {
                    ""
                }
            ),
        ),
        (
            OptionRow::Duration,
            if app.duration_music {
                format!("Duration : music ({:.1}s)", app.music_duration)
            } else {
                format!("Duration : {:.0}s (Enter = music)", app.duration)
            },
        ),
        (
            OptionRow::Output,
            format!(
                "Output   : {}{}",
                app.output_buffer,
                if app.output_auto { " (auto)" } else { "" }
            ),
        ),
        (OptionRow::Title, format!("Title    : {}", app.title_buffer)),
        (OptionRow::Render, "[ Render recap ]".to_string()),
    ];
    let items: Vec<ListItem> = rows
        .iter()
        .map(|(row, text)| {
            let style = if *row == app.option_row {
                Style::default().bg(Color::DarkGray)
            } else {
                Style::default()
            };
            ListItem::new(text.clone()).style(style)
        })
        .collect();
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title("Options"));
    frame.render_widget(list, area);
}

fn parse_input_paths(input: &str) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut token_started = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                token_started = true;
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                token_started = true;
                match ch {
                    '"' => quote = None,
                    '\\' => {
                        if let Some(&next) = chars.peek() {
                            if next == '"' || next == '\\' || next.is_whitespace() {
                                current.push(chars.next().unwrap());
                            } else {
                                current.push('\\');
                            }
                        } else {
                            current.push('\\');
                        }
                    }
                    _ => current.push(ch),
                }
            }
            _ => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    token_started = true;
                }
                '\\' => {
                    token_started = true;
                    if let Some(&next) = chars.peek() {
                        if next.is_whitespace() || next == '\'' || next == '"' || next == '\\' {
                            current.push(chars.next().unwrap());
                        } else {
                            current.push('\\');
                        }
                    } else {
                        current.push('\\');
                    }
                }
                c if c.is_whitespace() => {
                    if token_started && !current.is_empty() {
                        paths.push(PathBuf::from(std::mem::take(&mut current)));
                    }
                    current.clear();
                    token_started = false;
                }
                _ => {
                    current.push(ch);
                    token_started = true;
                }
            },
        }
    }
    if let Some(delimiter) = quote {
        bail!("unclosed {delimiter} quote in input paths");
    }
    if token_started && !current.is_empty() {
        paths.push(PathBuf::from(current));
    }
    Ok(paths)
}

fn format_input_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    if !value.is_empty()
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '\'' || ch == '"' || ch == '\\')
    {
        return value.into_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_paths_support_multiple_and_quoted_paths() {
        let paths =
            parse_input_paths("/media/photos '/media/my videos' \"/media/other clips\"").unwrap();
        assert_eq!(
            paths,
            [
                PathBuf::from("/media/photos"),
                PathBuf::from("/media/my videos"),
                PathBuf::from("/media/other clips"),
            ]
        );
    }

    #[test]
    fn formatted_paths_roundtrip() {
        let paths = vec![
            PathBuf::from("/media/my photos"),
            PathBuf::from("/media/it's here"),
            PathBuf::from("/media/a\\b"),
        ];
        let input = paths
            .iter()
            .map(|path| format_input_path(path))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(parse_input_paths(&input).unwrap(), paths);
    }

    #[test]
    fn unclosed_quotes_are_rejected() {
        assert!(parse_input_paths("'/media/unfinished").is_err());
    }

    fn test_cli() -> Cli {
        Cli {
            command: None,
            inputs: Vec::new(),
            music: Vec::new(),
            output: None,
            style: "montage".to_string(),
            duration: None,
            duration_music: false,
            chronological: false,
            title: None,
            config: None,
            tui: true,
            dry_run: true,
            jobs: 1,
            no_beat_snap: false,
            final_encode: false,
            keep_work: false,
            analysis_fps: None,
            encoder_threads: None,
        }
    }

    fn review_segment(
        kind: PlannedKind,
        path: &str,
        in_point: f64,
        duration: f64,
    ) -> PlannedSegment {
        PlannedSegment {
            kind,
            source: Some(PathBuf::from(path)),
            in_point,
            duration,
            score: 1.0,
            zoom_in: false,
        }
    }

    fn test_edit_plan(
        segments: Vec<PlannedSegment>,
        reserve_clips: Vec<PlannedSegment>,
        order: SegmentOrder,
    ) -> EditPlan {
        let mut style = StyleConfig::builtin("montage").unwrap();
        style.order = order;
        let total_duration = segments.iter().map(|segment| segment.duration).sum();
        EditPlan {
            segments,
            reserve_clips,
            total_duration,
            music: Vec::new(),
            beat_grid: None,
            style,
            title: None,
            ai_status: "test".to_string(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn text_options_accept_all_characters_without_triggering_shortcuts() {
        let text = "rqhjklQ RJK é'!?";
        for row in [OptionRow::Title, OptionRow::Output] {
            let mut app = App::new(&test_cli());
            app.option_row = row;
            app.output_auto = false;
            app.title_buffer.clear();
            app.output_buffer.clear();
            for ch in text.chars() {
                assert!(
                    handle_options_screen(&mut app, KeyEvent::from(KeyCode::Char(ch))).is_none()
                );
            }
            match row {
                OptionRow::Title => assert_eq!(app.title_buffer, text),
                OptionRow::Output => assert_eq!(app.output_buffer, text),
                _ => unreachable!(),
            }
            assert!(app.option_row == row);
            assert!(app.message != "__quit__");
        }
    }

    #[test]
    fn chronological_toggle_is_limited_to_montage_and_resets_on_style_change() {
        let mut app = App::new(&test_cli());
        app.option_row = OptionRow::Style;
        handle_options_screen(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(app.chronological);

        handle_options_screen(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(app.style_index, 1);
        assert!(!app.chronological);

        app.toggle_chronological();
        assert!(!app.chronological);
        assert_eq!(
            app.message,
            "chronological order is only available for montage"
        );
    }

    #[test]
    fn review_delete_refills_photo_with_unique_reserve_clip() {
        let plan = test_edit_plan(
            vec![
                review_segment(PlannedKind::Photo, "001.jpg", 0.0, 1.0),
                review_segment(PlannedKind::Clip, "002.mp4", 0.0, 2.0),
            ],
            vec![review_segment(PlannedKind::Clip, "003.mp4", 1.0, 2.5)],
            SegmentOrder::Score,
        );
        let mut app = ReviewApp::new(plan).unwrap();
        app.delete_selected().unwrap();
        assert_eq!(app.plan.segments.len(), 2);
        assert_eq!(app.plan.segments[0].kind, PlannedKind::Clip);
        assert_eq!(app.plan.segments[0].source, Some(PathBuf::from("003.mp4")));
        assert_eq!(app.plan.segments[0].duration, 1.0);
        assert!(app.plan.reserve_clips.is_empty());
        assert_eq!(app.plan.total_duration, 3.0);
        app.plan.validate_unique_clips().unwrap();
    }

    #[test]
    fn review_delete_clip_uses_reserve_without_repeating_sources() {
        let plan = test_edit_plan(
            vec![
                review_segment(PlannedKind::Clip, "001.mp4", 0.0, 2.0),
                review_segment(PlannedKind::Clip, "002.mp4", 0.0, 2.0),
            ],
            vec![review_segment(PlannedKind::Clip, "003.mp4", 0.0, 2.5)],
            SegmentOrder::Score,
        );
        let mut app = ReviewApp::new(plan).unwrap();
        app.delete_selected().unwrap();
        let sources: Vec<PathBuf> = app
            .plan
            .segments
            .iter()
            .map(|segment| segment.source.clone().unwrap())
            .collect();
        assert_eq!(
            sources,
            [PathBuf::from("003.mp4"), PathBuf::from("002.mp4")]
        );
        app.plan.validate_unique_clips().unwrap();
    }

    #[test]
    fn review_delete_without_reserve_leaves_plan_shorter() {
        let plan = test_edit_plan(
            vec![review_segment(PlannedKind::Photo, "001.jpg", 0.0, 1.0)],
            Vec::new(),
            SegmentOrder::Score,
        );
        let mut app = ReviewApp::new(plan).unwrap();
        app.delete_selected().unwrap();
        assert!(app.plan.segments.is_empty());
        assert_eq!(app.plan.total_duration, 0.0);
        assert_eq!(app.plan.warnings.len(), 1);
        assert!(matches!(
            handle_review_screen(&mut app, KeyEvent::from(KeyCode::Enter)),
            ReviewAction::Continue
        ));
    }

    #[test]
    fn review_refill_restores_chronological_order() {
        let plan = test_edit_plan(
            vec![
                review_segment(PlannedKind::Clip, "002.mp4", 0.0, 2.0),
                review_segment(PlannedKind::Photo, "003.jpg", 0.0, 1.0),
            ],
            vec![review_segment(PlannedKind::Clip, "001.mp4", 0.0, 4.0)],
            SegmentOrder::Chronological,
        );
        let mut app = ReviewApp::new(plan).unwrap();
        app.selected = 1;
        app.delete_selected().unwrap();
        let sources: Vec<PathBuf> = app
            .plan
            .segments
            .iter()
            .map(|segment| segment.source.clone().unwrap())
            .collect();
        assert_eq!(
            sources,
            [PathBuf::from("001.mp4"), PathBuf::from("002.mp4")]
        );
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn review_rejects_duplicate_clip_sources() {
        let plan = test_edit_plan(
            vec![
                review_segment(PlannedKind::Clip, "001.mp4", 0.0, 2.0),
                review_segment(PlannedKind::Clip, "001.mp4", 3.0, 2.0),
            ],
            Vec::new(),
            SegmentOrder::Score,
        );
        assert!(ReviewApp::new(plan).is_err());
    }

    #[test]
    fn shortcuts_still_work_outside_text_options() {
        let mut app = App::new(&test_cli());
        app.option_row = OptionRow::Style;
        handle_options_screen(&mut app, KeyEvent::from(KeyCode::Char('r')));
        assert!(app.option_row == OptionRow::Render);
    }
}
