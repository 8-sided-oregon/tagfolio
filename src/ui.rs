use crate::{
    clipboard::{Clipboard, CopyKind},
    config::{Config, View},
    editor::Editor,
    library::{self, Filter, Item, Report},
    pictures::{Asset, Pictures, Placement},
    viewer::{self, Viewers},
    watcher::Watcher,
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
    PathSearch,
    Open(PathBuf),
    Rename(Item),
    Add(i64),
    Remove(i64),
    BulkFile,
    BulkDirectory(String),
    BulkTags(Vec<i64>),
}
struct Prompt {
    kind: PromptKind,
    edit: Editor,
}

const TILE_SIZES: [(u16, u16); 7] = [
    (10, 4),
    (14, 5),
    (18, 7),
    (24, 9),
    (32, 12),
    (42, 16),
    (56, 21),
];

struct Sizing {
    zoom: usize,
    gallery_width: u16,
    list_width: u16,
    preview_height: u16,
}
impl Default for Sizing {
    fn default() -> Self {
        Self {
            zoom: 2,
            gallery_width: 40,
            list_width: 68,
            preview_height: 100,
        }
    }
}
impl Sizing {
    fn resize_preview(&mut self, view: View, key: K) -> bool {
        let width = match view {
            View::Gallery => &mut self.gallery_width,
            View::List => &mut self.list_width,
        };
        match key {
            K::Left => *width = (*width + 5).min(85),
            K::Right => *width = width.saturating_sub(5).max(15),
            K::Up => self.preview_height = self.preview_height.saturating_sub(10).max(20),
            K::Down => self.preview_height = (self.preview_height + 10).min(100),
            _ => return false,
        }
        true
    }
}

struct App {
    clipboard: Clipboard,
    viewers: Viewers,
    db: Connection,
    cfg: Config,
    items: Vec<Item>,
    index: usize,
    tags: Vec<String>,
    filter: Filter,
    prompt: Option<Prompt>,
    help: bool,
    tag_scroll: Option<u16>,
    status: String,
    scan: Option<Receiver<Result<Report>>>,
    watcher: Option<Watcher>,
    watch_error: Option<String>,
    scan_due: Option<Instant>,
    view: View,
    side: bool,
    sizing: Sizing,
}
impl App {
    fn refresh(&mut self) -> Result<()> {
        let old = self.items.get(self.index).map(|i| i.id);
        self.items = self.filter.items(&self.db, self.cfg.sort)?;
        self.restore_selection(old);
        self.load_tags()
    }
    fn restore_selection(&mut self, id: Option<i64>) {
        self.index = self
            .items
            .iter()
            .position(|i| Some(i.id) == id)
            .unwrap_or(self.index.min(self.items.len().saturating_sub(1)));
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

        thread::spawn(move || {
            let result =
                library::open(&cfg.database).and_then(|mut db| library::scan(&mut db, &cfg));
            let _ = done.send(result);
        });
    }
    fn tick(&mut self) -> Result<bool> {
        if let Some(watcher) = &mut self.watcher {
            match watcher.changed(&self.cfg, &self.db) {
                Ok(true) => {
                    self.scan_due
                        .get_or_insert_with(|| Instant::now() + Duration::from_millis(180));
                }
                Ok(false) => {}
                Err(e) => {
                    self.watch_error = Some(format!("inotify: {e:#} · R rescans"));
                    self.watcher = None;
                    return Ok(true);
                }
            }
        }
        if let Some(rx) = &self.scan {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(res) => {
                    self.status = match res {
                        Ok(report) => match &report.warning {
                            Some(err) => format!("{report} · {err}"),
                            None => report.to_string(),
                        },
                        Err(err) => format!("Scan failed · {err:#}"),
                    };
                    self.scan = None;

                    self.refresh()?;
                    return Ok(true);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.scan = None;

                    self.status = "Scan interrupted · press R to retry".into();
                    return Ok(true);
                }
            }
        } else if self.scan_due.is_some_and(|t| Instant::now() >= t) {
            self.scan_due = None;
            self.start_scan();
            return Ok(true);
        }
        Ok(false)
    }
    fn submit(&mut self) -> Result<()> {
        let prompt = self.prompt.as_ref().unwrap();
        match prompt.kind {
            PromptKind::Open(ref path) => {
                self.viewers.launch(&prompt.edit.text, path)?;
                self.status = "Launched viewer command".into();
            }
            PromptKind::Rename(ref item) => {
                let target = library::rename_file(item, &prompt.edit.text)?;
                if target != item.path {
                    let result = library::record_rename(&mut self.db, &self.cfg, item, &target);
                    self.prompt = None;
                    match result {
                        Ok(()) => {
                            self.refresh()?;
                            self.status = format!("Renamed to {}", target.display());
                        }
                        Err(e) => {
                            self.scan_due = Some(Instant::now());
                            self.status = format!(
                                "Renamed to {} · reindexing after catalog error: {e:#}",
                                target.display()
                            );
                        }
                    }
                    return Ok(());
                }
                self.status = "Filename unchanged".into();
            }
            PromptKind::Search | PromptKind::PathSearch => {
                let text = &prompt.edit.text;
                let filter = if matches!(prompt.kind, PromptKind::PathSearch) && !text.is_empty() {
                    let pattern = regex::bytes::Regex::new(text).map_err(|err| {
                        let error = err.to_string();
                        anyhow::anyhow!(
                            "Invalid regex · {}",
                            error.lines().last().unwrap_or(&error)
                        )
                    })?;
                    Filter::Path(pattern)
                } else {
                    Filter::Tags(text.trim().into())
                };
                self.items = filter.items(&self.db, self.cfg.sort)?;
                self.filter = filter;
                self.index = 0;
                self.load_tags()?;
                self.status = format!("{} matching items", self.items.len());
            }
            PromptKind::BulkFile => {
                let file = prompt.edit.text.clone();
                regex::Regex::new(&file)
                    .map_err(|e| anyhow::anyhow!("Invalid filename regex: {e}"))?;
                self.prompt = Some(Prompt {
                    kind: PromptKind::BulkDirectory(file),
                    edit: Editor::default(),
                });
                return Ok(());
            }
            PromptKind::BulkDirectory(ref file) => {
                let ids = library::regex_images(&self.db, file, &prompt.edit.text)?;
                ensure!(
                    !ids.is_empty(),
                    "No matches in the library. Edit the directory regex or cancel with C-g."
                );
                self.prompt = Some(Prompt {
                    kind: PromptKind::BulkTags(ids),
                    edit: Editor::default(),
                });
                return Ok(());
            }
            PromptKind::BulkTags(ref ids) => {
                library::edit_many(&mut self.db, ids, &prompt.edit.text, true)?;
                self.status = format!("Tagged {} matching items", ids.len());
                self.refresh()?;
            }
            PromptKind::Add(id) | PromptKind::Remove(id) => {
                library::edit_tags(
                    &mut self.db,
                    id,
                    &prompt.edit.text,
                    matches!(prompt.kind, PromptKind::Add(_)),
                )?;
                self.refresh()?;
                self.status = "Tags saved".into();
            }
        }
        self.prompt = None;
        Ok(())
    }
    fn key(&mut self, key: KeyEvent, cols: usize, page: usize) -> Result<bool> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cancel = key.code == K::Esc || (ctrl && key.code == K::Char('g'));
        if ctrl && key.code == K::Char('c') {
            return Ok(false);
        }
        if let Some(p) = &mut self.prompt {
            if cancel {
                self.prompt = None;
                self.status.clear();
            } else if key.code == K::Enter {
                if let Err(e) = self.submit() {
                    self.status = format!("{e:#}");
                }
            } else if key.code == K::Tab
                && matches!(
                    p.kind,
                    PromptKind::Search
                        | PromptKind::Add(_)
                        | PromptKind::Remove(_)
                        | PromptKind::BulkTags(_)
                )
            {
                let before = &p.edit.text[..p.edit.cursor];
                let start = before.trim_end_matches(|c: char| !c.is_whitespace()).len();
                let term = &before[start..];
                let neg =
                    usize::from(matches!(p.kind, PromptKind::Search) && term.starts_with('-'));
                let prefix = &term[neg..];
                let found = if matches!(p.kind, PromptKind::Remove(_)) {
                    self.tags
                        .iter()
                        .find(|s| s.starts_with(&prefix.to_lowercase()))
                        .cloned()
                } else {
                    library::completion(&self.db, prefix)?
                };
                if let Some(tag) = found {
                    let tail = &p.edit.text[p.edit.cursor..];
                    let end = p.edit.cursor + tail.find(char::is_whitespace).unwrap_or(tail.len());
                    p.edit
                        .text
                        .replace_range(start + neg..end, &format!("{tag} "));
                    p.edit.cursor = start + neg + tag.len() + 1;
                }
            } else {
                p.edit.edit(key);
            }
            return Ok(true);
        }
        let code = match (ctrl, alt, key.code) {
            (true, _, K::Char('n')) => K::Down,
            (true, _, K::Char('p')) => K::Up,
            (true, _, K::Char('f')) => K::Right,
            (true, _, K::Char('b')) => K::Left,
            (true, _, K::Char('v')) => K::PageDown,
            (_, true, K::Char('v')) => K::PageUp,
            (_, true, K::Char('<')) => K::Home,
            (_, true, K::Char('>')) => K::End,
            (true, _, K::Char('s')) => K::Char('/'),
            (true, _, K::Char('g')) => K::Esc,
            (true, _, _) | (_, true, _) => return Ok(true),
            (_, _, K::Char('/')) if key.modifiers.contains(KeyModifiers::SHIFT) => K::Char('?'),
            (_, _, code) => code,
        };
        if self.help {
            self.help = false;
            return Ok(true);
        }
        if let Some(top) = &mut self.tag_scroll {
            match code {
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
        if self.side && key.modifiers.is_empty() && self.sizing.resize_preview(self.view, key.code)
        {
            return Ok(true);
        }
        let old = self.index;
        let last = self.items.len().saturating_sub(1);
        let id = self.items.get(old).map(|i| i.id);
        match code {
            K::Char('q') => return Ok(false),
            K::F(1) => self.help = true,
            K::Char('s') => {
                self.cfg.sort = self.cfg.sort.next();
                library::sort_items(&mut self.items, self.cfg.sort);
                self.restore_selection(id);
                return Ok(true);
            }
            K::Char('t') => self.tag_scroll = Some(0),
            K::Char('R') => self.start_scan(),
            K::Char('r') if key.modifiers.contains(KeyModifiers::SHIFT) => self.start_scan(),
            K::Char('r') => {
                if let Some(item) = self.items.get(old) {
                    let name = item.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    self.prompt = Some(Prompt {
                        kind: PromptKind::Rename(item.clone()),
                        edit: name.to_owned().into(),
                    });
                } else {
                    self.status = "No file selected".into();
                }
            }
            K::Char('o' | 'O') => {
                if let Some(item) = self.items.get(old) {
                    match viewer::command(&item.path, item.video) {
                        Ok(line)
                            if code == K::Char('O')
                                || key.modifiers.contains(KeyModifiers::SHIFT) =>
                        {
                            self.prompt = Some(Prompt {
                                kind: PromptKind::Open(item.path.clone()),
                                edit: line.into(),
                            });
                        }
                        Ok(line) => {
                            self.status = match self.viewers.launch(&line, &item.path) {
                                Ok(()) => format!("Opened {}", item.path.display()),
                                Err(e) => format!("{e:#}"),
                            };
                        }
                        Err(e) => self.status = format!("{e:#}"),
                    }
                } else {
                    self.status = "No file selected".into();
                }
            }
            K::Char('v') => {
                self.view = if self.view == View::Gallery {
                    View::List
                } else {
                    View::Gallery
                }
            }
            K::Char('p') => self.side = !self.side,
            K::Char('y' | 'Y') => {
                self.status = match self.items.get(old) {
                    Some(item) => {
                        let kind = if code == K::Char('Y')
                            || key.modifiers.contains(KeyModifiers::SHIFT)
                        {
                            CopyKind::Path
                        } else if item.video {
                            CopyKind::VideoFrame
                        } else {
                            CopyKind::Image
                        };
                        self.clipboard.request(kind, &item.path)
                    }
                    None => "No file selected".into(),
                };
            }
            K::Char('B') => {
                self.prompt = Some(Prompt {
                    kind: PromptKind::BulkFile,
                    edit: Editor::default(),
                })
            }
            K::Char('/' | '?') => {
                let (kind, text) = if code == K::Char('?') {
                    (
                        PromptKind::PathSearch,
                        match &self.filter {
                            Filter::Path(pattern) => pattern.as_str(),
                            _ => "",
                        },
                    )
                } else {
                    (
                        PromptKind::Search,
                        match &self.filter {
                            Filter::Tags(tags) => tags.as_str(),
                            _ => "",
                        },
                    )
                };
                self.prompt = Some(Prompt {
                    kind,
                    edit: text.to_owned().into(),
                })
            }
            K::Char('+') if self.view == View::Gallery => {
                self.sizing.zoom = (self.sizing.zoom + 1).min(TILE_SIZES.len() - 1);
            }
            K::Char('-') if self.view == View::Gallery => {
                self.sizing.zoom = self.sizing.zoom.saturating_sub(1);
            }
            K::Char('a' | '+') => {
                self.prompt = id.map(|i| Prompt {
                    kind: PromptKind::Add(i),
                    edit: Editor::default(),
                })
            }
            K::Char('d' | '-') => {
                self.prompt = id.map(|i| Prompt {
                    kind: PromptKind::Remove(i),
                    edit: Editor::default(),
                })
            }
            K::Esc if !self.filter.is_empty() => {
                self.filter = Filter::Tags(String::new());
                self.refresh()?;
            }
            K::Left | K::Char('h') => self.index = old.saturating_sub(1),
            K::Right | K::Char('l') => self.index = (old + 1).min(last),
            K::Down | K::Char('j') if old / cols < last / cols => {
                self.index = (old + cols).min(last)
            }
            K::Up | K::Char('k') if old >= cols => self.index = old - cols,
            K::Home | K::Char('g') => self.index = 0,
            K::End | K::Char('G') => self.index = last,
            K::PageDown => self.index = (old + page).min(last),
            K::PageUp => self.index = old.saturating_sub(page),
            _ => {}
        }
        if self.index != old {
            self.load_tags()?;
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
    body: Rect,
    library: Rect,
    preview: Rect,
    details: Rect,
    status: Rect,
    input: Rect,
    cols: usize,
    rows: usize,
    start: usize,
    tile_size: (u16, u16),
}
impl Panes {
    fn new(area: Rect, app: &App) -> Self {
        let [header, body, details, status, input] = Layout::vertical([
            C::Length(1),
            C::Fill(1),
            C::Length(2),
            C::Length(1),
            C::Length(1),
        ])
        .areas(area);
        let [library, preview] = if app.side {
            let width_percent = match app.view {
                View::Gallery => app.sizing.gallery_width,
                View::List => app.sizing.list_width,
            };
            let min_width = 5.min(body.width / 2);
            let width =
                percentage_of(body.width, width_percent).clamp(min_width, body.width - min_width);
            let [library, mut preview] =
                Layout::horizontal([C::Fill(1), C::Length(width)]).areas(body);
            preview.height =
                percentage_of(body.height, app.sizing.preview_height).max(3.min(body.height));
            [library, preview]
        } else {
            [body, Rect::default()]
        };
        let inner = panel("").inner(library);
        let tile_size = TILE_SIZES[app.sizing.zoom];
        let (cols, rows) = if app.view == View::Gallery {
            (
                (inner.width / tile_size.0).max(1) as usize,
                (inner.height / tile_size.1).max(1) as usize,
            )
        } else {
            (1, inner.height.max(1) as usize)
        };
        let start = (app.index / (cols * rows)) * cols * rows;
        Self {
            header,
            body,
            library,
            preview,
            details,
            status,
            input,
            cols,
            rows,
            start,
            tile_size,
        }
    }
    fn tile(&self, n: usize) -> (Rect, Rect) {
        let inner = panel("").inner(self.library);
        let width = self.tile_size.0.min(inner.width);
        let height = self.tile_size.1.min(inner.height);
        let margin = (inner.width - self.cols as u16 * width) / 2;
        let (col, row) = (n % self.cols, n / self.cols);
        let tile = Rect::new(
            inner.x + margin + col as u16 * width,
            inner.y + row as u16 * height,
            width,
            height,
        );
        let inner = panel("").inner(tile);
        (tile, inner)
    }
    fn placements(&self, app: &App) -> Vec<Placement> {
        let mut places = vec![];
        if app.help || app.tag_scroll.is_some() {
            return places;
        }
        let preview = panel("").inner(self.preview);
        if let Some(item) = app.items.get(app.index)
            && !preview.is_empty()
        {
            places.push(Placement {
                asset: asset(item, false),
                rect: preview,
            });
        }
        if app.view == View::Gallery {
            for (i, item) in app
                .items
                .iter()
                .skip(self.start)
                .take(self.cols * self.rows)
                .enumerate()
            {
                let (_, rect) = self.tile(i);
                if !rect.is_empty() {
                    places.push(Placement {
                        asset: asset(item, true),
                        rect,
                    });
                }
            }
        }
        places
    }
}
fn percentage_of(total: u16, percent: u16) -> u16 {
    ((u32::from(total) * u32::from(percent) + 50) / 100) as u16
}
fn asset(item: &Item, thumbnail: bool) -> Asset {
    Asset {
        video: item.video,
        hash: item.hash,
        stamp: item.stamp.clone(),
        path: item.path.clone(),
        thumbnail,
    }
}

const HELP: &str = "h j k l         Move through files\n+ / -           Larger / smaller thumbnails\n← / →           Widen / narrow preview\n↑ / ↓           Shorten / heighten preview\nArrows          Move when preview is hidden\nC-n / C-p       Next / previous row\nC-f / C-b       Next / previous file\nC-v / M-v       Page forward / back\nM-< / M->       First / last file\nv               Gallery / filename list\ns               Sort by filename, date added, or date modified\np               Toggle full image panel\ny / Y           Copy image / absolute path\n/ or C-s        Search by tag\n?               Search filenames and directories by regex\nF1              Show controls\na / d           Add / remove tags\nB               Bulk tag by filename and directory regex\nt               Read all tags\no / O           Open file / edit launch command\nr / R           Rename file / rescan directories\nq or C-c        Quit\n\nPrompts: C-a/e start/end, C-b/f move, M-b/f word, C-k kill to end, C-u clear, Tab complete, C-g cancel. M means Alt.\n\nAny key returns to the gallery.";

fn draw(f: &mut Frame, app: &App, p: &Panes, pictures: &Pictures) {
    let filter = match &app.filter {
        Filter::Tags(tags) if tags.is_empty() => "all files".to_string(),
        Filter::Tags(tags) => safe(tags),
        Filter::Path(pattern) => format!("path regex · {}", safe(pattern.as_str())),
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" TAGFOLIO  ", accent(MINT)),
            Span::raw(format!(
                "{} files  /  {}  /  {filter}",
                app.items.len(),
                app.cfg.sort.label()
            )),
        ])),
        p.header,
    );
    if app.help {
        f.render_widget(
            Paragraph::new(HELP)
                .block(panel(" Controls "))
                .wrap(Wrap { trim: false }),
            p.body,
        );
    } else if let Some(top) = app.tag_scroll {
        f.render_widget(
            Paragraph::new(app.tags.join("\n"))
                .scroll((top, 0))
                .block(panel(" Tags · ↑/↓ scroll · Esc back ")),
            p.body,
        );
    } else {
        let title = if app.view == View::Gallery {
            " Gallery "
        } else {
            " Library "
        };
        f.render_widget(panel(title), p.library);
        let visible = app
            .items
            .iter()
            .skip(p.start)
            .take(p.cols * p.rows)
            .enumerate();
        if app.items.is_empty() {
            let msg = if app.scan.is_some() {
                "Scanning…"
            } else if app.filter.is_empty() {
                "No media files. Check your configured directories."
            } else {
                "No matches. Esc clears search."
            };
            f.render_widget(
                Paragraph::new(msg).wrap(Wrap { trim: true }),
                panel("").inner(p.library),
            );
        } else if app.view == View::Gallery {
            for (n, item) in visible {
                let (tile, inner) = p.tile(n);
                let selected = n + p.start == app.index;
                let label = if selected {
                    format!("▸ {}", safe(&item.name()))
                } else {
                    safe(&item.name())
                };
                let style = if selected {
                    accent(MINT)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                f.render_widget(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(style)
                        .title_bottom(label),
                    tile,
                );
                f.render_widget(
                    Paragraph::new(safe(pictures.message(&asset(item, true))))
                        .wrap(Wrap { trim: true }),
                    inner,
                );
            }
        } else {
            let items = visible.map(|(n, item)| {
                let entry = ListItem::new(safe(&item.name()));
                if n + p.start == app.index {
                    entry.style(Style::default().fg(Color::Black).bg(MINT))
                } else {
                    entry
                }
            });
            f.render_widget(List::new(items), panel("").inner(p.library));
        }
        if app.side {
            let msg = app
                .items
                .get(app.index)
                .map(|i| pictures.message(&asset(i, false)))
                .unwrap_or("");
            f.render_widget(
                Paragraph::new(safe(msg))
                    .block(panel(" Preview "))
                    .wrap(Wrap { trim: true }),
                p.preview,
            );
        }
    }
    if let Some(item) = app.items.get(app.index) {
        f.render_widget(
            Paragraph::new(vec![
                Line::from(safe(&item.path.to_string_lossy())),
                Line::styled(
                    if app.tags.is_empty() {
                        "No tags".into()
                    } else {
                        app.tags.join("  ")
                    },
                    Style::default().fg(MINT),
                ),
            ]),
            p.details,
        );
    }
    let warning = app
        .watch_error
        .as_ref()
        .or_else(|| app.watcher.as_ref().and_then(|w| w.warning.as_ref()));
    let status = match warning {
        Some(e) => format!("{} · {e}", app.status),
        None => app.status.clone(),
    };
    f.render_widget(
        Paragraph::new(safe(&status)).style(Style::default().fg(BLUE)),
        p.status,
    );
    if let Some(prompt) = &app.prompt {
        let label = match &prompt.kind {
            PromptKind::Open(_) => "Open command".into(),
            PromptKind::Rename(_) => "Rename file".into(),
            PromptKind::Search => "Search".into(),
            PromptKind::PathSearch => "Filename or directory regex".into(),
            PromptKind::Add(_) => "Add tags".into(),
            PromptKind::Remove(_) => "Remove tags".into(),
            PromptKind::BulkFile => "Filename regex (optional)".into(),
            PromptKind::BulkDirectory(_) => "Directory regex (optional)".into(),
            PromptKind::BulkTags(ids) => format!("Add tags to {} items", ids.len()),
        };
        let (before, after) = prompt.edit.text.split_at(prompt.edit.cursor);
        let mut line = Line::from(vec![
            Span::styled(format!("{label} › "), accent(MINT)),
            Span::raw(safe(before)),
            Span::styled("▏", accent(MINT)),
        ]);
        let offset = line
            .width()
            .saturating_sub(p.input.width as usize)
            .min(u16::MAX as usize) as u16;
        line.push_span(Span::raw(safe(after)));
        f.render_widget(Paragraph::new(line).scroll((0, offset)), p.input);
    } else {
        let zoom = if app.view == View::Gallery {
            "+/- zoom  "
        } else {
            ""
        };
        let arrows = if app.side { "resize preview" } else { "move" };
        f.render_widget(
            Paragraph::new(format!(
                "s sort  / tags  ? path regex  F1 help  {zoom}arrows {arrows}  p panel  v view  a/d tags  q quit"
            )),
            p.input,
        );
    }
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}
pub fn run(db: Connection, cfg: Config) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "open the gallery in a kitty-compatible terminal, or use the scan command"
    );
    let (watcher, watch_error) = if cfg.watching() {
        match Watcher::new(&cfg) {
            Ok(w) => (Some(w), None),
            Err(e) => (None, Some(format!("inotify: {e:#} · R rescans"))),
        }
    } else {
        (None, None)
    };
    let mut app = App {
        clipboard: Clipboard::new(),
        viewers: Viewers::default(),
        db,
        view: cfg.view,
        side: cfg.preview_panel,
        sizing: Sizing::default(),
        cfg,
        items: vec![],
        index: 0,
        tags: vec![],
        filter: Filter::Tags(String::new()),
        prompt: None,
        help: false,
        tag_scroll: None,
        status: String::new(),
        scan: None,
        watcher,
        watch_error,
        scan_due: None,
    };
    app.refresh()?;
    app.start_scan();
    terminal::enable_raw_mode()?;
    let _guard = Screen;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    term.clear()?;
    let mut pictures = Pictures::new(
        app.cfg.preview_max_pixels,
        app.cfg.thumbnail_cache_dir.clone(),
    );
    let mut dirty = true;
    let mut last_size = term.size()?;
    loop {
        dirty |= app.tick()?;
        if let Some(err) = app.viewers.poll() {
            app.status = err;
            dirty = true;
        }
        if let Some(status) = app.clipboard.status() {
            app.status = status;
            dirty = true;
        }
        dirty |= pictures.collect();
        let size = term.size()?;
        if size != last_size {
            pictures.clear(term.backend_mut())?;
            last_size = size;
            dirty = true;
        }
        if dirty {
            let panes = Panes::new(Rect::new(0, 0, size.width, size.height), &app);
            let places = panes.placements(&app);
            pictures.prepare(&places, term.backend_mut())?;
            term.draw(|f| draw(f, &app, &panes, &pictures))?;
            pictures.paint(&places, term.backend_mut())?;
            dirty = false;
        }
        if let Some(error) = pictures.write_animation(term.backend_mut())? {
            app.status = error;
            dirty = true;
        }
        let wait_ms = if pictures.loading_animation() { 5 } else { 80 };
        if event::poll(Duration::from_millis(wait_ms))? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let size = term.size()?;
                    let p = Panes::new(Rect::new(0, 0, size.width, size.height), &app);
                    if !app.key(key, p.cols, p.cols * p.rows)? {
                        break;
                    }
                    dirty = true;
                }
                Event::Resize(_, _) => {
                    pictures.clear(term.backend_mut())?;
                    dirty = true;
                }
                _ => {}
            }
        }
    }
    Ok(())
}
