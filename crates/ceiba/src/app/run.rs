//! The screen loop: sets up the terminal, draws, reads keys, and puts the terminal back on exit.

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyEventKind, KeyboardEnhancementFlags, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};

use super::dialog;
use super::settings::{Navigator, Notify};
use super::theme::{chips_fitting, cut_wide_at_left, Canvas, DIM};
use super::ui::{
    grid_rules, nav_area, nav_place, navigator, pane_body, panes_area, session_usage_area,
    tab_line, toast, usage_block, ListView, Look, SESSION_KEYS,
};
use super::{mouse, show_folder, App, Mode};
use crate::term::{render_writer, FrameSink, TerminalView};

const POLL: Duration = Duration::from_millis(30);
const STATUS_EVERY: Duration = Duration::from_millis(700);
const SCAN_EVERY: Duration = Duration::from_secs(15);
const USAGE_EVERY: Duration = Duration::from_secs(3);

fn restore() {
    render_writer::drain_global();
    let mut out = io::stdout();
    let _ = execute!(
        out,
        PopKeyboardEnhancementFlags,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
}

fn draw_pane(
    app: &App,
    index: usize,
    area: Rect,
    frame: &mut Frame<'_>,
    focused: bool,
    look: &Look,
) {
    let Some(head) = app.frame(index) else {
        return;
    };
    let body = pane_body(area, app.settings.pane);
    if let Ok(parser) = app.panes[index].pty.parser().lock() {
        let selection = app
            .selection
            .filter(|selection| selection.pane == index)
            .map(|selection| selection.ordered());
        frame.render_widget(
            TerminalView::new(parser.screen()).with_selection(selection),
            body,
        );
    }
    cut_wide_at_left(frame.buffer_mut(), area);
    head.draw(frame.buffer_mut(), area, focused, look);
}

/// Draws the whole screen.
pub fn draw(app: &App, frame: &mut Frame<'_>) {
    let area = frame.area();
    let welcome = matches!(app.dialog, Some(dialog::Dialog::Welcome(_)));
    match app.mode {
        _ if welcome => {}
        Mode::List => {
            let folder = match (&app.folder, &app.started_in) {
                (Some(folder), _) => format!("workspace {}", show_folder(Some(folder))),
                (None, Some(started)) => {
                    format!("all workspaces · started in {}", show_folder(Some(started)))
                }
                (None, None) => show_folder(None),
            };
            let note = if app.scanning && app.sessions.is_empty() {
                "reading sessions…"
            } else {
                ""
            };
            let tabs = app.tabs();
            let labels = app
                .folder
                .is_none()
                .then(|| super::ui::workspace_labels(&app.listing, app.started_in.as_deref()));
            let view = ListView {
                listing: &app.listing,
                selected: app.selected,
                marked: &app.marked,
                folder: &folder,
                note,
                usage: &app.usage,
                multi: app.multi,
                notice: app.notice.as_deref().filter(|_| app.dialog.is_none()),
                tabs: &tabs,
                look: app.look(),
                workspaces: labels.as_ref(),
            };
            frame.render_widget(&view, area);
        }
        Mode::Session => {
            let look = app.look();
            let footer = app.usage_rows(area.height);
            let shown = mouse::layout(
                area.width,
                area.height,
                footer,
                app.panes.len(),
                app.zoomed.then_some(app.current),
                &app.settings,
            );
            let hidden = app.panes.len().saturating_sub(shown.len());
            let place = nav_place(app.settings.navigator, area.width);
            let tabs = app.tabs();
            match nav_area(area, place) {
                Some(column) => {
                    navigator(
                        frame.buffer_mut(),
                        column,
                        &tabs,
                        app.current,
                        hidden,
                        &look,
                    );
                    let x = if place == Navigator::Right {
                        column.x.saturating_sub(1)
                    } else {
                        column.right()
                    };
                    let rule = Rect::new(x, area.y, 1, column.height);
                    Canvas::new(frame.buffer_mut(), rule).vline(0, 0, rule.height, DIM);
                }
                None => tab_line(frame.buffer_mut(), area, &tabs, app.current, hidden, &look),
            }
            for (index, pane_area, _) in &shown {
                draw_pane(app, *index, *pane_area, frame, *index == app.current, &look);
            }
            let focused = shown.iter().find(|(index, _, _)| *index == app.current);
            if let (Some((index, _, body)), None) = (focused, &app.dialog) {
                if let Ok(parser) = app.panes[*index].pty.parser().lock() {
                    let screen = parser.screen();
                    if !screen.hide_cursor() {
                        let (row, col) = screen.cursor_position();
                        frame.set_cursor_position((
                            body.x + col.min(body.width.saturating_sub(1)),
                            body.y + row.min(body.height.saturating_sub(1)),
                        ));
                    }
                }
            }
            let rects: Vec<Rect> = shown.iter().map(|(_, rect, _)| *rect).collect();
            for rule in grid_rules(&rects) {
                let mut canvas = Canvas::new(frame.buffer_mut(), rule);
                canvas.vline(0, 0, rule.height, DIM);
            }
            if footer > 0 {
                usage_block(
                    frame.buffer_mut(),
                    session_usage_area(area, place, footer),
                    &app.usage,
                    look.now,
                );
            }
            let panes = panes_area(area, place, footer);
            let keys = Rect::new(panes.x, area.bottom().saturating_sub(1), panes.width, 1);
            let mut canvas = Canvas::new(frame.buffer_mut(), keys);
            canvas.segs(
                1,
                0,
                &chips_fitting(&SESSION_KEYS, panes.width.saturating_sub(2) as usize),
            );
            if let Some(notice) = app.notice.as_deref().filter(|_| app.dialog.is_none()) {
                let spot = match place {
                    Navigator::Top => area,
                    _ => Rect::new(panes.x, area.bottom().saturating_sub(2), panes.width, 2),
                };
                toast(frame.buffer_mut(), spot, notice);
            }
        }
    }
    if let Some(open) = &app.dialog {
        dialog::draw(app, open, area, frame.buffer_mut());
        if let Some(notice) = &app.notice {
            toast(frame.buffer_mut(), area, notice);
        }
    }
}

/// Reads terminal events on their own thread; a blocking read never waits on a poll deadline.
fn read_events() -> std::sync::mpsc::Receiver<io::Result<Event>> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || loop {
        let next = event::read();
        let failed = next.is_err();
        if send.send(next).is_err() || failed {
            return;
        }
    });
    receive
}

/// Runs the screen until the user quits; the open panes end with it.
pub fn run(mut app: App) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture
    )?;
    let _ = execute!(
        stdout,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        default_hook(info);
    }));
    let mut terminal = Terminal::new(CrosstermBackend::new(FrameSink::spawn(stdout)))?;
    let result = run_loop(&mut terminal, &mut app);
    for pane in &mut app.panes {
        pane.pty.kill();
    }
    let retired = super::windows::retire(&app.home);
    restore();
    result.and(retired)
}

/// Tells the user about `alert` through the terminal: its bell, or a notification of the terminal program.
fn call_user(out: &mut impl io::Write, how: Notify, alert: &str) -> io::Result<()> {
    let text: String = alert.chars().filter(|c| !c.is_control()).collect();
    match how {
        Notify::Bell => out.write_all(b"\x07")?,
        Notify::System => out.write_all(format!("\x1b]9;Ceiba · {text}\x07").as_bytes())?,
        Notify::Off => {}
    }
    out.flush()
}

fn run_loop(terminal: &mut Terminal<CrosstermBackend<FrameSink>>, app: &mut App) -> io::Result<()> {
    let size = terminal.size()?;
    app.resize(size.width, size.height);
    let (mut last_status, mut last_scan, mut last_usage) =
        (Instant::now(), Instant::now(), Instant::now());
    let mut dirty = true;
    let mut drawn_motion = app.motion_key();
    let events = read_events();
    let mut updates = ceiba_agents::updates::Checker::start().ok();
    let trace = std::env::var_os("CEIBA_KEY_TRACE")
        .filter(|path| !path.is_empty())
        .and_then(|path| ceiba_core::private::open_private(std::path::Path::new(&path), true).ok());
    while !app.quit {
        dirty |= app.track();
        for alert in app.take_alerts() {
            call_user(terminal.backend_mut(), app.settings.notify, &alert)?;
        }
        let motion = app.motion_key();
        if motion != drawn_motion {
            dirty = true;
        }
        if dirty {
            terminal.draw(|frame| draw(app, frame))?;
            dirty = false;
            drawn_motion = motion;
        }
        let mut resized = None;
        let mut wait = POLL;
        while let Ok(next) = events.recv_timeout(wait) {
            wait = Duration::ZERO;
            match next? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if let Some(file) = &trace {
                        let line = format!("{:?} {:?} {:?}\n", key.code, key.modifiers, key.kind);
                        let _ = std::io::Write::write_all(&mut &*file, line.as_bytes());
                    }
                    app.key(key);
                    if let Some(text) = app.copied.take() {
                        render_writer::drain_global();
                        super::mouse::copy_to_clipboard(&text);
                    }
                }
                Event::Paste(text) => app.paste(&text),
                Event::Mouse(event) => {
                    if let Some(file) = trace
                        .as_ref()
                        .filter(|_| event.kind != MouseEventKind::Moved)
                    {
                        let line = format!(
                            "mouse {:?} {},{} {:?} -> {}\n",
                            event.kind,
                            event.column,
                            event.row,
                            event.modifiers,
                            app.mouse_route(event)
                        );
                        let _ = std::io::Write::write_all(&mut &*file, line.as_bytes());
                    }
                    if let Some(text) = app.mouse(event) {
                        render_writer::drain_global();
                        super::mouse::copy_to_clipboard(&text);
                    }
                }
                Event::Resize(cols, rows) => resized = Some((cols, rows)),
                _ => {}
            }
            dirty = true;
        }
        if let Some((cols, rows)) = resized {
            app.resize(cols, rows);
        }
        for pane in &mut app.panes {
            if let Some(bytes) = pane.pty.pending_key_due() {
                pane.pty.send(&bytes);
            }
            if pane.pty.take_dirty() {
                dirty = true;
            }
        }
        if let Some(results) = updates.as_mut().and_then(|checker| checker.poll()) {
            updates = None;
            let notes: Vec<String> = results
                .iter()
                .filter_map(ceiba_agents::updates::notice)
                .collect();
            if !notes.is_empty() {
                app.notice_later(notes.join(" · "));
            }
        }
        dirty |= app.show_later_notice();
        if app.poll_scan() {
            dirty = true;
        }
        dirty |= app.poll_pulls();
        dirty |= app.poll_folders();
        if last_status.elapsed() >= STATUS_EVERY {
            last_status = Instant::now();
            dirty |= app.refresh_status() | app.reap();
        }
        if last_scan.elapsed() >= SCAN_EVERY {
            last_scan = Instant::now();
            app.rescan();
            dirty = true;
        }
        if last_usage.elapsed() >= USAGE_EVERY {
            last_usage = Instant::now();
            app.read_usage();
            dirty = true;
        }
    }
    Ok(())
}
