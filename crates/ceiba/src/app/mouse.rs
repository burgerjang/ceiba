//! Mouse on the screen: wheel and click in the list, wheel scroll and drag-to-copy in a pane, forwarding to a CLI that asks for the mouse.

use std::io::{self, Write};

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::model::Line;
use super::settings::Settings;
use super::ui::{first_line, grid, line_at, nav_place, pane_body, panes_area};
use super::{App, Mode};

const WHEEL_LINES: isize = 3;
const LIST_TOP: u16 = 3;

/// A drag selection inside one pane, in pane cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub pane: usize,
    pub start: (u16, u16),
    pub end: (u16, u16),
}

impl Selection {
    /// The selection in row-major order as `(start_row, start_col, end_row, end_col)`.
    pub fn ordered(&self) -> (u16, u16, u16, u16) {
        let (a, b) = if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        };
        (a.0, a.1, b.0, b.1)
    }
}

/// Where each shown pane is drawn: its index, its whole area and the body the CLI draws in.
pub fn pane_areas(app: &App) -> Vec<(usize, Rect, Rect)> {
    let (cols, rows) = app.size;
    layout(
        cols,
        rows,
        app.usage_rows(rows),
        app.panes.len(),
        app.zoomed.then_some(app.current),
        &app.settings,
    )
}

/// The panes a screen of `cols` by `rows` shows for `count` panes, above `footer` rows of usage: all of them in a grid, or only `zoomed`, beside or below the pane list.
pub fn layout(
    cols: u16,
    rows: u16,
    footer: u16,
    count: usize,
    zoomed: Option<usize>,
    settings: &Settings,
) -> Vec<(usize, Rect, Rect)> {
    let area = panes_area(
        Rect::new(0, 0, cols, rows),
        nav_place(settings.navigator, cols),
        footer,
    );
    let body = |rect: Rect| pane_body(rect, settings.pane);
    match zoomed {
        Some(index) if index < count => vec![(index, area, body(area))],
        _ => grid(area, count)
            .into_iter()
            .enumerate()
            .map(|(index, rect)| (index, rect, body(rect)))
            .collect(),
    }
}

/// The rows and columns the pane at `index` gets when `count` panes share the screen above `footer` rows of usage.
pub fn body_size(
    cols: u16,
    rows: u16,
    footer: u16,
    count: usize,
    index: usize,
    settings: &Settings,
) -> (u16, u16) {
    let body = layout(cols, rows, footer, count, None, settings)
        .get(index)
        .map(|(_, _, body)| *body)
        .unwrap_or_default();
    (body.height.max(3), body.width.max(10))
}

fn inside(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x && col < rect.x + rect.width && row >= rect.y && row < rect.y + rect.height
}

fn button_code(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

/// Puts `text` on the clipboard with the system helper, or with OSC 52 when there is none.
pub fn copy_to_clipboard(text: &str) {
    let helpers: [(&str, &[&str]); 3] = [
        ("pbcopy", &[]),
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
    ];
    for (program, args) in helpers {
        let child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|status| status.success()) {
                return;
            }
        }
    }
    let encoded = base64(text.as_bytes());
    let mut out = io::stdout();
    let _ = out.write_all(format!("\x1b]52;c;{encoded}\x07").as_bytes());
    let _ = out.flush();
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

impl App {
    /// Handles one mouse event; returns the text to copy when a drag selection ends.
    pub fn mouse(&mut self, event: MouseEvent) -> Option<String> {
        if self.dialog.is_some() {
            return None;
        }
        match self.mode {
            Mode::List => {
                self.list_mouse(event);
                None
            }
            Mode::Session => self.pane_mouse(event),
        }
    }

    fn list_mouse(&mut self, event: MouseEvent) {
        match event.kind {
            MouseEventKind::ScrollUp => self.step_selection(-1),
            MouseEventKind::ScrollDown => self.step_selection(1),
            MouseEventKind::Down(MouseButton::Left) if event.row >= LIST_TOP => {
                let (_, rows) = self.size;
                let usage = if self.usage.is_empty() {
                    0
                } else {
                    self.usage.len() as u16 + 1
                };
                let height = rows.saturating_sub(LIST_TOP + usage + 2) as usize;
                let lines = &self.listing.lines;
                let first = first_line(lines, self.selected, height);
                let offset = usize::from(event.row - LIST_TOP);
                if offset >= height {
                    return;
                }
                if let Some(index) = line_at(lines, first, offset)
                    .filter(|index| lines.get(*index).is_some_and(Line::selectable))
                {
                    self.selected = index;
                }
            }
            _ => {}
        }
    }

    /// Where `mouse` sends `event` in the state of now, for the key trace: a dialog, the list, the child of a pane, or the scrollback of a pane.
    pub fn mouse_route(&self, event: MouseEvent) -> String {
        if self.dialog.is_some() {
            return "dropped: a dialog is open".to_string();
        }
        if self.mode == Mode::List {
            return "list".to_string();
        }
        let areas = pane_areas(self);
        let Some(&(index, _, body)) = areas
            .iter()
            .find(|(_, area, _)| inside(*area, event.column, event.row))
        else {
            return "dropped: on no pane".to_string();
        };
        let wanted = self.panes[index].pty.mouse_wanted();
        let shift = event.modifiers.contains(KeyModifiers::SHIFT);
        let in_body = inside(body, event.column, event.row);
        let to = if wanted && !shift && in_body {
            "child"
        } else {
            "scrollback"
        };
        format!("pane {index} {to} (child wants mouse: {wanted}, shift: {shift}, in body: {in_body}, body: {body:?})")
    }

    fn pane_mouse(&mut self, event: MouseEvent) -> Option<String> {
        let areas = pane_areas(self);
        let &(index, _, body) = areas
            .iter()
            .find(|(_, area, _)| inside(*area, event.column, event.row))?;
        let col = event
            .column
            .saturating_sub(body.x)
            .min(body.width.saturating_sub(1));
        let row = event
            .row
            .saturating_sub(body.y)
            .min(body.height.saturating_sub(1));
        let in_body = inside(body, event.column, event.row);
        let shift = event.modifiers.contains(KeyModifiers::SHIFT);
        let pane = &mut self.panes[index];
        if pane.pty.mouse_wanted() && !shift && in_body {
            let code = match event.kind {
                MouseEventKind::ScrollUp => Some((64, false, false)),
                MouseEventKind::ScrollDown => Some((65, false, false)),
                MouseEventKind::Down(button) => Some((button_code(button), false, false)),
                MouseEventKind::Up(button) => Some((button_code(button), true, false)),
                MouseEventKind::Drag(button) => Some((button_code(button), false, true)),
                _ => None,
            };
            if let Some((code, release, motion)) = code {
                pane.pty
                    .forward_mouse(code, release, motion, col + 1, row + 1);
            }
            if matches!(event.kind, MouseEventKind::Down(_)) {
                self.current = index;
            }
            return None;
        }
        match event.kind {
            MouseEventKind::ScrollUp => {
                pane.pty.scroll_by(WHEEL_LINES);
            }
            MouseEventKind::ScrollDown => {
                pane.pty.scroll_by(-WHEEL_LINES);
            }
            MouseEventKind::Down(MouseButton::Left) if in_body => {
                self.current = index;
                self.selection = Some(Selection {
                    pane: index,
                    start: (row, col),
                    end: (row, col),
                });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(selection) = self
                    .selection
                    .as_mut()
                    .filter(|selection| selection.pane == index)
                {
                    selection.end = (row, col);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let selection = self.selection.take()?;
                if selection.start == selection.end {
                    return None;
                }
                let (sr, sc, er, ec) = selection.ordered();
                let text = self
                    .panes
                    .get(selection.pane)?
                    .pty
                    .parser()
                    .lock()
                    .ok()?
                    .screen()
                    .contents_between(sr, sc, er, ec + 1);
                let text = text.trim_end().to_string();
                if !text.is_empty() {
                    self.notice = Some(format!("Copied {} characters.", text.chars().count()));
                    return Some(text);
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_reads_in_row_major_order() {
        let forward = Selection {
            pane: 0,
            start: (1, 4),
            end: (3, 2),
        };
        assert_eq!(forward.ordered(), (1, 4, 3, 2));
        let backward = Selection {
            pane: 0,
            start: (3, 2),
            end: (1, 4),
        };
        assert_eq!(backward.ordered(), (1, 4, 3, 2));
    }

    #[test]
    fn the_pane_body_matches_the_drawn_layout() {
        use crate::app::settings::{Navigator, PaneStyle};
        let top = Settings {
            navigator: Navigator::Top,
            pane: PaneStyle::N2,
            ..Settings::default()
        };
        assert_eq!(body_size(140, 30, 0, 1, 0, &top), (22, 140));
        assert_eq!(body_size(140, 30, 0, 2, 0, &top), (22, 70));
        assert_eq!(body_size(140, 30, 0, 2, 1, &top), (22, 69));
        let shown = layout(140, 30, 0, 3, Some(1), &top);
        assert_eq!(shown.len(), 1);
        assert_eq!((shown[0].0, shown[0].2.width), (1, 140));
        let side = Settings::default();
        assert_eq!(body_size(140, 30, 0, 1, 0, &side), (25, 109));
        let left = Settings {
            navigator: Navigator::Left,
            ..Settings::default()
        };
        let shown = layout(140, 30, 0, 2, None, &left);
        assert_eq!(shown[0].1.x, 29);
        assert_eq!(shown[0].2.x, 31, "the R3 rail takes two columns");
        assert_eq!(
            body_size(90, 30, 0, 1, 0, &left),
            (22, 88),
            "a narrow screen keeps the top line"
        );
        assert_eq!(
            body_size(140, 30, 3, 1, 0, &top),
            (19, 140),
            "the usage block takes its rows from the panes"
        );
        assert_eq!(base64(b"hello"), "aGVsbG8=");
    }
}
