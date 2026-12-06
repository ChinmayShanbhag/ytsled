use std::{
    io::{self, IsTerminal},
    path::Path,
    time::Duration,
};

use anyhow::{Result, ensure};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    widgets::{Block, List, ListItem, ListState, Paragraph, Tabs, Wrap},
};
use rusqlite::Connection;
use tokio_util::sync::CancellationToken;

use crate::{db::Archive, library, search};

const TABS: [&str; 3] = ["Channels", "Videos & Transcripts", "Failed/Skipped Queue"];

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = ratatui::try_restore();
    }
}

struct Item {
    label: String,
    video: Option<String>,
    channel: Option<String>,
    retry_url: Option<String>,
    search_hit: Option<(String, String)>,
}

struct App {
    tab: usize,
    selected: usize,
    query: String,
    editing: bool,
    channel: Option<String>,
    items: Vec<Item>,
    preview: String,
}

pub(crate) fn run(database: &Path, shutdown: &CancellationToken) -> Result<Option<String>> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "tui requires an interactive terminal"
    );
    let db = Archive::read(database)?;
    let _restore = Restore;
    let mut terminal = ratatui::try_init()?;
    let mut app = App {
        tab: 0,
        selected: 0,
        query: String::new(),
        editing: false,
        channel: None,
        items: Vec::new(),
        preview: String::new(),
    };
    app.refresh(&db)?;
    while !shutdown.is_cancelled() {
        terminal.draw(|frame| {
            let [tabs, list, preview, footer] = Layout::vertical([
                Constraint::Length(3),
                Constraint::Percentage(45),
                Constraint::Min(3),
                Constraint::Length(2),
            ])
            .areas(frame.area());
            frame.render_widget(
                Tabs::new(TABS)
                    .select(app.tab)
                    .block(Block::bordered().title(" ytsled "))
                    .highlight_style(
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                tabs,
            );
            let rows = app
                .items
                .iter()
                .map(|item| ListItem::new(item.label.as_str()));
            let mut selection =
                ListState::default().with_selected((!app.items.is_empty()).then_some(app.selected));
            frame.render_stateful_widget(
                List::new(rows)
                    .block(Block::bordered())
                    .highlight_symbol("› ")
                    .highlight_style(Style::default().fg(Color::Cyan)),
                list,
                &mut selection,
            );
            frame.render_widget(
                Paragraph::new(app.preview.as_str())
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" Transcript ")),
                preview,
            );
            let help = if app.editing {
                format!("Search /{}  Enter apply  Esc exit", app.query)
            } else {
                format!(
                    "Tab views  ↑/↓ or j/k move  / search  r retry failed  q quit\n{}",
                    app.channel
                        .as_deref()
                        .map_or_else(String::new, |name| format!("Channel: {name}"))
                )
            };
            frame.render_widget(Paragraph::new(help), footer);
        })?;
        if !event::poll(Duration::from_millis(150))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(None);
        }
        if app.editing {
            match key.code {
                KeyCode::Enter | KeyCode::Esc => app.editing = false,
                KeyCode::Backspace => {
                    app.query.pop();
                }
                KeyCode::Char(character) => app.query.push(character),
                _ => continue,
            }
            app.selected = 0;
            app.refresh(&db)?;
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
            KeyCode::Tab | KeyCode::BackTab => {
                app.tab = (app.tab + if key.code == KeyCode::BackTab { 2 } else { 1 }) % TABS.len();
                app.selected = 0;
                app.refresh(&db)?;
            }
            KeyCode::Char('/') => {
                app.tab = 1;
                app.selected = 0;
                app.editing = true;
                app.refresh(&db)?;
            }
            KeyCode::Enter if app.tab == 0 => {
                app.channel = app
                    .items
                    .get(app.selected)
                    .and_then(|item| item.channel.clone());
                app.tab = 1;
                app.selected = 0;
                app.refresh(&db)?;
            }
            KeyCode::Char('r') if app.tab == 2 => {
                if let Some(url) = app
                    .items
                    .get(app.selected)
                    .and_then(|item| item.retry_url.clone())
                {
                    return Ok(Some(url));
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                app.selected = (app.selected + 1).min(app.items.len().saturating_sub(1));
                app.update_preview(&db)?;
            }
            KeyCode::Char('k') | KeyCode::Up => {
                app.selected = app.selected.saturating_sub(1);
                app.update_preview(&db)?;
            }
            _ => {}
        }
    }
    Ok(None)
}

impl App {
    fn refresh(&mut self, db: &Connection) -> Result<()> {
        self.items = if self.tab == 0 {
            let mut rows = vec![Item {
                label: "All channels".into(),
                video: None,
                channel: None,
                retry_url: None,
                search_hit: None,
            }];
            rows.extend(library::channels(db)?.into_iter().map(|channel| Item {
                label: format!("{} · {}", channel.name, channel.videos),
                video: None,
                channel: Some(channel.name),
                retry_url: None,
                search_hit: None,
            }));
            rows
        } else if self.tab == 1 && !self.query.trim().is_empty() {
            search::lexical(db, &self.query, self.channel.as_deref(), None, 100)?
                .into_iter()
                .map(|hit| Item {
                    label: format!(
                        "{}  {} [{}]  {}",
                        hit.timestamp, hit.title, hit.language, hit.snippet
                    ),
                    video: Some(hit.video_id),
                    channel: None,
                    retry_url: None,
                    search_hit: Some((hit.language, hit.url)),
                })
                .collect()
        } else {
            library::entries(db, None, false)?
                .into_iter()
                .filter(|entry| {
                    if self.tab == 2 {
                        matches!(entry.status.as_str(), "failed" | "skipped")
                    } else {
                        self.channel.as_deref().is_none_or(|name| {
                            entry.channel.as_deref().unwrap_or("Unknown") == name
                        })
                    }
                })
                .map(|entry| Item {
                    label: format!("[{}] {}", entry.status, entry.title),
                    video: Some(entry.id),
                    channel: entry.channel,
                    retry_url: (entry.status == "failed").then_some(entry.url).flatten(),
                    search_hit: None,
                })
                .collect()
        };
        self.update_preview(db)
    }

    fn update_preview(&mut self, db: &Connection) -> Result<()> {
        self.preview.clear();
        let Some(item) = self.items.get(self.selected) else {
            return Ok(());
        };
        let Some(id) = item.video.as_deref() else {
            return Ok(());
        };
        let language = item
            .search_hit
            .as_ref()
            .map(|(language, _)| language.as_str());
        if let Some(transcript) = library::transcript(db, id, language)? {
            use std::fmt::Write;
            if let Some((_, url)) = &item.search_hit
                && !url.is_empty()
            {
                writeln!(self.preview, "{url}\n")?;
            }
            for segment in transcript.segments.iter().take(24) {
                writeln!(
                    self.preview,
                    "{}  {}{}",
                    search::timestamp(segment.start),
                    segment
                        .chapter_title
                        .as_deref()
                        .map_or_else(String::new, |chapter| format!("{chapter} · ")),
                    segment.text
                )?;
            }
        } else {
            self.preview = "No indexed captions for this video.".into();
        }
        Ok(())
    }
}
