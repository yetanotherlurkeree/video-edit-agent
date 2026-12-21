use crate::Cli;
use crate::media::{self, MediaKind};
use crate::style::StyleConfig;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use std::path::PathBuf;

#[derive(PartialEq)]
enum Screen {
    Input,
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

struct App {
    screen: Screen,
    input_buffer: String,
    media: Vec<MediaRow>,
    selected: usize,
    music_buffer: String,
    beat_message: String,
    style_index: usize,
    duration: f64,
    output_buffer: String,
    title_buffer: String,
    option_row: OptionRow,
    message: String,
}

impl App {
    fn new(cli: &Cli) -> Self {
        let inputs = cli
            .inputs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let style_index = StyleConfig::names()
            .iter()
            .position(|n| *n == cli.style)
            .unwrap_or(0);
        App {
            screen: Screen::Input,
            input_buffer: if inputs.is_empty() {
                ".".to_string()
            } else {
                inputs
            },
            media: Vec::new(),
            selected: 0,
            music_buffer: cli
                .music
                .as_ref()
                .map(|m| m.to_string_lossy().into_owned())
                .unwrap_or_default(),
            beat_message: String::new(),
            style_index,
            duration: cli.duration.unwrap_or_else(|| {
                StyleConfig::builtin(StyleConfig::names()[style_index])
                    .map(|s| s.default_duration)
                    .unwrap_or(150.0)
            }),
            output_buffer: cli
                .output
                .as_ref()
                .map(|o| o.to_string_lossy().into_owned())
                .unwrap_or_else(|| "recap.mp4".to_string()),
            title_buffer: cli.title.clone().unwrap_or_default(),
            option_row: OptionRow::Style,
            message: String::new(),
        }
    }

    fn scan(&mut self) {
        self.message.clear();
        let inputs: Vec<PathBuf> = self
            .input_buffer
            .split_whitespace()
            .map(PathBuf::from)
            .collect();
        match media::scan_inputs(&inputs) {
            Ok(paths) if paths.is_empty() => {
                self.message = "no photos or clips found".to_string();
            }
            Ok(paths) => {
                let items = media::probe_all(&paths, 4);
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
                if self.media.is_empty() {
                    self.message = "no readable media found".to_string();
                } else {
                    self.screen = Screen::Media;
                }
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn detect_beats(&mut self) {
        let path = self.music_buffer.trim();
        if path.is_empty() {
            self.beat_message = "no music selected (silent recap)".to_string();
            return;
        }
        match crate::beats::detect_beats_in_file(std::path::Path::new(path)) {
            Ok(Some(g)) => {
                self.beat_message = format!(
                    "{:.1} BPM, period {:.3}s, offset {:.3}s, confidence {:.2}",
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

pub fn run(cli: Cli) -> Result<Option<Cli>> {
    let mut terminal = ratatui::init();
    let result = app_loop(&mut terminal, &cli);
    ratatui::restore();
    result
}

fn app_loop(terminal: &mut ratatui::DefaultTerminal, cli: &Cli) -> Result<Option<Cli>> {
    let mut app = App::new(cli);
    loop {
        terminal.draw(|frame| draw(frame, &app))?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        match app.screen {
            Screen::Input => {
                if handle_input_screen(&mut app, key)? {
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
    music: Option<PathBuf>,
    style: String,
    duration: f64,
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
            title: self.title,
            tui: false,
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
        KeyCode::Enter => app.scan(),
        _ => {
            handle_text_key(key, &mut app.input_buffer);
        }
    }
    Ok(false)
}

fn handle_media_screen(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return true,
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected = app.selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if app.selected + 1 < app.media.len() {
                app.selected += 1;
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
    match key.code {
        KeyCode::Char('q') => return true,
        KeyCode::Esc => app.screen = Screen::Media,
        KeyCode::Enter => app.screen = Screen::Options,
        KeyCode::Char('b') => app.detect_beats(),
        _ => {
            handle_text_key(key, &mut app.music_buffer);
        }
    }
    false
}

fn handle_options_screen(app: &mut App, key: KeyEvent) -> Option<Finished> {
    match key.code {
        KeyCode::Char('q') => {
            app.message = "__quit__".to_string();
            return None;
        }
        KeyCode::Esc => app.screen = Screen::Music,
        KeyCode::Up | KeyCode::Char('k') => {
            app.option_row = match app.option_row {
                OptionRow::Style => OptionRow::Render,
                OptionRow::Duration => OptionRow::Style,
                OptionRow::Output => OptionRow::Duration,
                OptionRow::Title => OptionRow::Output,
                OptionRow::Render => OptionRow::Title,
            };
        }
        KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
            app.option_row = match app.option_row {
                OptionRow::Style => OptionRow::Duration,
                OptionRow::Duration => OptionRow::Output,
                OptionRow::Output => OptionRow::Title,
                OptionRow::Title => OptionRow::Render,
                OptionRow::Render => OptionRow::Style,
            };
        }
        KeyCode::Left | KeyCode::Char('h') => match app.option_row {
            OptionRow::Style => {
                app.style_index = app.style_index.checked_sub(1).unwrap_or(2);
                app.duration = StyleConfig::builtin(StyleConfig::names()[app.style_index])
                    .map(|s| s.default_duration)
                    .unwrap_or(app.duration);
            }
            OptionRow::Duration => app.duration = (app.duration - 15.0).max(30.0),
            _ => {}
        },
        KeyCode::Right | KeyCode::Char('l') => match app.option_row {
            OptionRow::Style => {
                app.style_index = (app.style_index + 1) % 3;
                app.duration = StyleConfig::builtin(StyleConfig::names()[app.style_index])
                    .map(|s| s.default_duration)
                    .unwrap_or(app.duration);
            }
            OptionRow::Duration => app.duration = (app.duration + 15.0).min(900.0),
            _ => {}
        },
        KeyCode::Enter => {
            if app.option_row == OptionRow::Render {
                let inputs = app.included_inputs();
                if inputs.is_empty() {
                    app.message = "select at least one file".to_string();
                    return None;
                }
                let music = match app.music_buffer.trim() {
                    "" => None,
                    path => Some(PathBuf::from(path)),
                };
                let title = match app.title_buffer.trim() {
                    "" => None,
                    title => Some(title.to_string()),
                };
                return Some(Finished {
                    inputs,
                    music,
                    style: StyleConfig::names()[app.style_index].to_string(),
                    duration: app.duration,
                    output: PathBuf::from(app.output_buffer.trim()),
                    title,
                });
            }
        }
        KeyCode::Char('r') => {
            app.option_row = OptionRow::Render;
        }
        _ => match app.option_row {
            OptionRow::Output => {
                handle_text_key(key, &mut app.output_buffer);
            }
            OptionRow::Title => {
                handle_text_key(key, &mut app.title_buffer);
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
        Screen::Media => draw_media(frame, app, chunks[0]),
        Screen::Music => draw_music(frame, app, chunks[0]),
        Screen::Options => draw_options(frame, app, chunks[0]),
    }
    let hint = match app.screen {
        Screen::Input => "type one or more files/directories, Enter = scan, Esc = quit",
        Screen::Media => "up/down = move, space = include/exclude, a = all, Enter = next, q = quit",
        Screen::Music => {
            "type music path (empty = silent), b = detect beats, Enter = next, Esc = back"
        }
        Screen::Options => {
            "up/down = row, left/right = adjust, type = edit text, Enter on Render = build, q = quit"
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

fn draw_media(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let items: Vec<ListItem> = app
        .media
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mark = if row.included { "[x]" } else { "[ ]" };
            let name = row.path.to_string_lossy();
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
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Media ({} files)", app.media.len())),
    );
    frame.render_widget(list, area);
}

fn draw_music(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let text = vec![
        Line::from("Soundtrack (cuts snap to detected beats)."),
        Line::from(""),
        Line::from(vec![
            Span::styled("Music: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(&app.music_buffer),
        ]),
        Line::from(""),
        Line::from(app.beat_message.clone()),
    ];
    frame.render_widget(
        Paragraph::new(text).block(Block::default().borders(Borders::ALL).title("Music")),
        area,
    );
}

fn draw_options(frame: &mut ratatui::Frame, app: &App, area: ratatui::layout::Rect) {
    let rows = [
        (
            OptionRow::Style,
            format!("Style    : {}", StyleConfig::names()[app.style_index]),
        ),
        (
            OptionRow::Duration,
            format!("Duration : {:.0}s", app.duration),
        ),
        (
            OptionRow::Output,
            format!("Output   : {}", app.output_buffer),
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
