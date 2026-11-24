use crate::{
    config::Config,
    library::{self, Item, Report},
    preview,
};
use anyhow::{Result, ensure};
use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint as C, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph, Wrap},
};
use rusqlite::Connection;
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const MINT: Color = Color::Rgb(123, 219, 183);
const BLUE: Color = Color::Rgb(143, 181, 223);
fn accent(c: Color) -> Style {
    Style::default().fg(c).add_modifier(Modifier::BOLD)
}
fn safe(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '�' } else { c })
        .collect()
}

enum PromptKind {
    Search,
    Add(i64),
    Remove(i64),
}
struct Prompt {
    kind: PromptKind,
    text: String,
}
struct App {
    db: Connection,
    cfg: Config,
    items: Vec<Item>,
    index: usize,
    tags: Vec<String>,
    query: String,
    prompt: Option<Prompt>,
    help: bool,
    tag_scroll: Option<u16>,
    status: String,
    scan: Option<Receiver<Result<Report>>>,
    last_scan: Instant,
}
impl App {
    fn refresh(&mut self) -> Result<()> {
        let old = self.items.get(self.index).map(|i| i.id);
        self.items = library::search(&self.db, &self.query, self.cfg.sort)?;
        self.index = self
            .items
            .iter()
            .position(|i| Some(i.id) == old)
            .unwrap_or(self.index.min(self.items.len().saturating_sub(1)));
        self.load_tags()
    }
    fn load_tags(&mut self) -> Result<()> {
        self.tags = match self.items.get(self.index) {
            Some(i) => library::tags(&self.db, i.id)?,
            None => vec![],
        };
        Ok(())
    }
    fn start_scan(&mut self) {
        if self.scan.is_some() {
            return;
        }
        let cfg = self.cfg.clone();
        let (done, rx) = mpsc::channel();
        self.scan = Some(rx);
        self.status = "Scanning directories…".into();
        thread::spawn(move || {
            let result =
                library::open(&cfg.database).and_then(|mut db| library::scan(&mut db, &cfg));
            let _ = done.send(result);
        });
    }
    fn tick(&mut self) -> Result<bool> {
        if let Some(rx) = &self.scan {
            match rx.try_recv() {
                Ok(res) => {
                    self.status = match res {
                        Ok(report) => match &report.warning {
                            Some(err) => format!("{report} · {err}"),
                            None => report.to_string(),
                        },
                        Err(err) => format!("Scan failed · {err:#}"),
                    };
                    self.scan = None;
                    self.last_scan = Instant::now();
                    self.refresh()?;
                    return Ok(true);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.scan = None;
                    self.last_scan = Instant::now();
                    self.status = "Scan interrupted · press r to retry".into();
                    return Ok(true);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        } else if self.cfg.scan_interval_seconds > 0
            && self.last_scan.elapsed() >= Duration::from_secs(self.cfg.scan_interval_seconds)
        {
            self.start_scan();
            return Ok(true);
        }
        Ok(false)
    }
    fn submit(&mut self) -> Result<()> {
        let prompt = self.prompt.as_ref().unwrap();
        match prompt.kind {
            PromptKind::Search => {
                let items = library::search(&self.db, &prompt.text, self.cfg.sort)?;
                self.query = prompt.text.trim().into();
                self.items = items;
                self.index = 0;
                self.load_tags()?;
                self.status = format!("{} matching images", self.items.len());
            }
            PromptKind::Add(id) | PromptKind::Remove(id) => {
                library::edit_tags(
                    &mut self.db,
                    id,
                    &prompt.text,
                    matches!(prompt.kind, PromptKind::Add(_)),
                )?;
                self.refresh()?;
                self.status = "Tags saved".into();
            }
        }
        self.prompt = None;
        Ok(())
    }
    fn key(&mut self, key: KeyEvent, page: usize) -> Result<bool> {
        if key.code == K::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(false);
        }
        if let Some(p) = &mut self.prompt {
            match key.code {
                K::Esc => self.prompt = None,
                K::Enter => {
                    if let Err(err) = self.submit() {
                        self.status = err.to_string();
                    }
                }
                K::Backspace => {
                    p.text.pop();
                }
                K::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => p.text.clear(),
                K::Char(ch)
                    if !ch.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    p.text.push(ch)
                }
                K::Tab => {
                    let start = p
                        .text
                        .rfind(char::is_whitespace)
                        .map_or(0, |i| i + p.text[i..].chars().next().unwrap().len_utf8());
                    let term = &p.text[start..];
                    let exclude = matches!(p.kind, PromptKind::Search) && term.starts_with('-');
                    let prefix = &term[usize::from(exclude)..];
                    let found = if matches!(p.kind, PromptKind::Remove(_)) {
                        self.tags
                            .iter()
                            .find(|s| s.starts_with(&prefix.to_lowercase()))
                            .cloned()
                    } else {
                        library::completion(&self.db, prefix)?
                    };
                    if let Some(tag) = found {
                        p.text.truncate(start + usize::from(exclude));
                        p.text.push_str(&tag);
                        p.text.push(' ');
                    }
                }
                _ => {}
            }
            return Ok(true);
        }
        if self.help {
            self.help = false;
            return Ok(true);
        }
        if let Some(top) = &mut self.tag_scroll {
            match key.code {
                K::Down | K::Char('j') => {
                    *top = top
                        .saturating_add(1)
                        .min(self.tags.len().saturating_sub(1) as u16)
                }
                K::Up | K::Char('k') => *top = top.saturating_sub(1),
                _ => self.tag_scroll = None,
            }
            return Ok(true);
        }
        let last = self.items.len().saturating_sub(1);
        let old = self.index;
        let id = self.items.get(self.index).map(|i| i.id);
        match key.code {
            K::Char('q') => return Ok(false),
            K::Char('?') => self.help = true,
            K::Char('t') => self.tag_scroll = Some(0),
            K::Char('r') => self.start_scan(),
            K::Char('/') => {
                self.prompt = Some(Prompt {
                    kind: PromptKind::Search,
                    text: self.query.clone(),
                })
            }
            K::Char('a' | '+') if id.is_some() => {
                self.prompt = Some(Prompt {
                    kind: PromptKind::Add(id.unwrap()),
                    text: String::new(),
                })
            }
            K::Char('d' | '-') if id.is_some() => {
                self.prompt = Some(Prompt {
                    kind: PromptKind::Remove(id.unwrap()),
                    text: String::new(),
                })
            }
            K::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.refresh()?;
            }
            K::Down | K::Char('j') => self.index = (self.index + 1).min(last),
            K::Up | K::Char('k') => self.index = self.index.saturating_sub(1),
            K::Home | K::Char('g') => self.index = 0,
            K::End | K::Char('G') => self.index = last,
            K::PageDown => self.index = (self.index + page).min(last),
            K::PageUp => self.index = self.index.saturating_sub(page),
            _ => {}
        }
        if self.index != old {
            self.load_tags()?
        }
        Ok(true)
    }
}

fn panel(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(title, accent(BLUE)))
}

struct Panes {
    header: Rect,
    list: Rect,
    preview: Rect,
    details: Rect,
    status: Rect,
    input: Rect,
}
fn panes(area: Rect) -> Panes {
    let [header, body, status, input] =
        Layout::vertical([C::Length(1), C::Min(1), C::Length(1), C::Length(1)]).areas(area);
    let [list, right] = Layout::horizontal([C::Percentage(32), C::Fill(1)]).areas(body);
    let [preview, details] = Layout::vertical([C::Fill(1), C::Length(5)]).areas(right);
    Panes {
        header,
        list,
        preview,
        details,
        status,
        input,
    }
}

fn draw(f: &mut Frame, app: &App, preview_message: &str) {
    let p = panes(f.area());
    let filter = if app.query.is_empty() {
        "all images"
    } else {
        &app.query
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" TAGFOLIO  ", accent(MINT)),
            Span::raw(format!("{} images  /  {}", app.items.len(), safe(filter))),
        ])),
        p.header,
    );
    let rows = p.list.height.saturating_sub(2) as usize;
    let start = app
        .index
        .saturating_sub(rows / 2)
        .min(app.items.len().saturating_sub(rows));
    let items = app
        .items
        .iter()
        .skip(start)
        .take(rows)
        .enumerate()
        .map(|(n, i)| {
            let selected = start + n == app.index;
            let label = format!("{} {}", if selected { "▸" } else { " " }, safe(&i.name()));
            let item = ListItem::new(label);
            if selected {
                item.style(Style::default().fg(Color::Black).bg(MINT))
            } else {
                item
            }
        });
    f.render_widget(List::new(items).block(panel(" Library ")), p.list);
    if app.help {
        f.render_widget(Paragraph::new("↑/↓ or j/k   Move\nPgUp/PgDn    Move one page\ng / G        First / last\n/            Search tags\nEsc          Clear search\na / d        Add / remove tags\nt            Read all tags\nTab          Complete a tag in a prompt\nCtrl-U       Clear prompt\nr            Scan now\nq            Quit\n\nSearch: sky -night artist:aya\nFind untagged: is:untagged\n\nAny key returns to the gallery.")
            .block(panel(" Controls ")).wrap(Wrap{trim:false}),p.preview);
    } else if let Some(top) = app.tag_scroll {
        f.render_widget(
            Paragraph::new(app.tags.join("\n"))
                .scroll((top, 0))
                .block(panel(" Tags · ↑/↓ scroll · Esc back ")),
            p.preview,
        );
    } else {
        let text = if app.items.is_empty() {
            if app.scan.is_some() {
                "Scanning…"
            } else if app.query.is_empty() {
                "No images. Check the directories in your config, then press r."
            } else {
                "No matches. Press Esc to clear the search."
            }
        } else {
            preview_message
        };
        f.render_widget(
            Paragraph::new(safe(text))
                .block(panel(" Preview "))
                .wrap(Wrap { trim: false }),
            p.preview,
        );
    }
    let path = app
        .items
        .get(app.index)
        .map(|i| safe(&i.path.to_string_lossy()))
        .unwrap_or_default();
    let tags = if app.tags.is_empty() {
        "No tags".into()
    } else {
        app.tags.join("  ")
    };
    f.render_widget(
        Paragraph::new(vec![
            Line::from(path),
            Line::styled(tags, Style::default().fg(MINT)),
        ])
        .block(panel(" Details "))
        .wrap(Wrap { trim: false }),
        p.details,
    );
    f.render_widget(
        Paragraph::new(safe(&app.status)).style(Style::default().fg(BLUE)),
        p.status,
    );
    if let Some(prompt) = &app.prompt {
        let label = match prompt.kind {
            PromptKind::Search => "Search",
            PromptKind::Add(_) => "Add tags",
            PromptKind::Remove(_) => "Remove tags",
        };
        let mut input = ratatui::text::Line::from(vec![
            Span::styled(format!("{label} › "), accent(MINT)),
            Span::raw(prompt.text.as_str()),
            Span::styled("▏", accent(MINT)),
        ]);
        let offset = input
            .width()
            .saturating_sub(p.input.width as usize)
            .min(u16::MAX as usize) as u16;
        input = input.left_aligned();
        f.render_widget(Paragraph::new(input).scroll((0, offset)), p.input);
    } else {
        f.render_widget(
            Paragraph::new("↑↓ browse  / search  a add  d remove  t tags  r scan  ? help  q quit"),
            p.input,
        );
    }
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = preview::clear(&mut out);
        let _ = execute!(out, Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

pub fn run(db: Connection, cfg: Config) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "open the gallery in a kitty-compatible terminal, or use the scan command"
    );
    let mut app = App {
        db,
        cfg,
        items: vec![],
        index: 0,
        tags: vec![],
        query: String::new(),
        prompt: None,
        help: false,
        tag_scroll: None,
        status: String::new(),
        scan: None,
        last_scan: Instant::now(),
    };
    app.refresh()?;
    app.start_scan();
    terminal::enable_raw_mode()?;
    let _guard = Screen;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    term.clear()?;
    let (jobs, replies) = preview::worker(app.cfg.preview_max_pixels);
    let mut version = 0;
    let mut target: Option<(i64, PathBuf)> = None;
    let mut ready = None;
    let mut message = String::new();
    let mut drawn = None;
    let mut dirty = true;
    loop {
        dirty |= app.tick()?;
        let selected = app.items.get(app.index).map(|i| (i.id, i.path.clone()));
        if selected != target {
            target = selected;
            version += 1;
            ready = None;
            message = "Loading…".into();
            if let Some((_, path)) = &target {
                jobs.send((version, path.clone()))?;
            }
            dirty = true;
        }
        for (serial, result) in replies.try_iter() {
            if serial != version {
                continue;
            }
            match result {
                Ok(img) => {
                    ready = Some(img);
                    message.clear();
                }
                Err(e) => message = format!("Preview unavailable · {e:#}"),
            }
            dirty = true;
        }
        if dirty {
            let size = term.size()?;
            let area = Rect::new(0, 0, size.width, size.height);
            let box_area = panes(area).preview;
            let inner = panel("").inner(box_area);
            let place = ready
                .as_ref()
                .filter(|_| !app.help && app.tag_scroll.is_none() && !inner.is_empty())
                .map(|_| (version, inner));
            if place != drawn && drawn.is_some() {
                preview::clear(term.backend_mut())?;
            }
            term.draw(|f| draw(f, &app, &message))?;
            if place != drawn
                && let (Some((_, rect)), Some(img)) = (place, &ready)
            {
                let cell = terminal::window_size()
                    .ok()
                    .filter(|w| w.width > 0 && w.height > 0 && w.columns > 0 && w.rows > 0)
                    .map(|w| {
                        (
                            w.width as f64 / w.columns as f64,
                            w.height as f64 / w.rows as f64,
                        )
                    })
                    .unwrap_or((8., 16.));
                img.show(term.backend_mut(), rect, cell)?;
            }
            drawn = place;
            dirty = false;
        }
        if event::poll(Duration::from_millis(80))? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let size = term.size()?;
                    if !app.key(key, size.height.saturating_sub(5).max(1) as usize)? {
                        break;
                    }
                    dirty = true;
                }
                Event::Resize(_, _) => {
                    preview::clear(term.backend_mut())?;
                    drawn = None;
                    dirty = true;
                }
                _ => {}
            }
        }
    }
    Ok(())
}
