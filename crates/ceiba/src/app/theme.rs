//! The colors of the prototype and the small parts every screen draws with: a canvas, key chips, bars, radios and the dialog panel.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

pub const DIM: Color = Color::Rgb(0x6f, 0x7a, 0x90);
pub const BRIGHT: Color = Color::Rgb(0xf3, 0xf6, 0xfb);
pub const GREEN: Color = Color::Rgb(0x8f, 0xd3, 0xa0);
pub const YELLOW: Color = Color::Rgb(0xf1, 0xcb, 0x76);
pub const RED: Color = Color::Rgb(0xf3, 0x91, 0x91);
pub const BLUE: Color = Color::Rgb(0x8f, 0xb4, 0xff);
pub const PURPLE: Color = Color::Rgb(0xd0, 0xb7, 0xef);
pub const CYAN: Color = Color::Rgb(0x7d, 0xd3, 0xe8);
pub const ORANGE: Color = Color::Rgb(0xf5, 0xb3, 0x8a);
pub const TRACK: Color = Color::Rgb(0x39, 0x41, 0x4f);
pub const SELECTED: Color = Color::Rgb(0x2b, 0x3b, 0x5c);
pub const PANEL: Color = Color::Rgb(0x21, 0x27, 0x36);
pub const TOP: Color = Color::Rgb(0x10, 0x13, 0x1a);
pub const CHIP_FG: Color = Color::Rgb(0xe6, 0xec, 0xf7);
pub const CHIP_BG: Color = Color::Rgb(0x2f, 0x38, 0x49);
pub const DARK: Color = Color::Rgb(0x10, 0x20, 0x1a);
pub const MATCH_FG: Color = Color::Rgb(0x1a, 0x1d, 0x24);
/// The dark text on a yellow `needs you` mark.
pub const INK: Color = Color::Rgb(0x17, 0x1a, 0x21);
/// The background of the title chip of a pane that is idle.
pub const CHIP_IDLE: Color = Color::Rgb(0x3a, 0x42, 0x52);
/// The faint background of a working pane in the N1 style.
pub const TINT_GREEN: Color = Color::Rgb(0x18, 0x26, 0x1f);
/// The faint background of a pane that waits for the user in the N1 style.
pub const TINT_YELLOW: Color = Color::Rgb(0x27, 0x23, 0x17);

/// Plain text in `color`.
pub fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

/// Bright bold text, the prototype's `b`.
pub fn strong() -> Style {
    Style::default().fg(BRIGHT).add_modifier(Modifier::BOLD)
}

/// The text of the terminal's own color.
pub fn plain() -> Style {
    Style::default()
}

/// The version of this build, shown next to the logo.
pub const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// The color of a usage bar at `percent`: green under 60, yellow under 85, red above.
pub fn bar_color(percent: f64) -> Color {
    if percent < 60.0 {
        GREEN
    } else if percent < 85.0 {
        YELLOW
    } else {
        RED
    }
}

/// One piece of a line: its text and its style.
pub type Seg = (String, Style);

/// A piece of text in a style.
pub fn seg(text: impl Into<String>, style: Style) -> Seg {
    (text.into(), style)
}

/// A usage bar of `width` cells for `percent` and the color of its percent.
pub fn bar(width: usize, percent: f64) -> (Vec<Seg>, Color) {
    let percent = percent.clamp(0.0, 100.0);
    #[expect(clippy::cast_sign_loss, reason = "percent is clamped to 0..=100 above")]
    let on = ((width as f64) * percent / 100.0).round() as usize;
    let color = bar_color(percent);
    (
        vec![
            seg("━".repeat(on), fg(color)),
            seg("━".repeat(width - on), fg(TRACK)),
        ],
        color,
    )
}

/// A radio choice: `(•) label` when on, `( ) label` when off, followed by three spaces.
pub fn radio(label: &str, on: bool) -> Vec<Seg> {
    vec![
        seg(
            if on { "(•) " } else { "( ) " },
            fg(if on { BLUE } else { DIM }),
        ),
        seg(label, if on { strong() } else { plain() }),
        seg("   ", plain()),
    ]
}

/// The key hints of a line: each key in a chip, each label dim after it, `gap` spaces between.
pub fn chips(items: &[(&str, &str)], gap: usize) -> Vec<Seg> {
    let mut out = Vec::new();
    for (key, label) in items {
        out.push(seg(
            format!(" {key} "),
            Style::default().fg(CHIP_FG).bg(CHIP_BG),
        ));
        out.push(seg(format!(" {label}{}", " ".repeat(gap)), fg(DIM)));
    }
    out
}

/// The key hints that fit in `width` cells, keeping the last item (the help key) when some are left out.
pub fn chips_fitting(items: &[(&str, &str)], width: usize) -> Vec<Seg> {
    let cells = |items: &[(&str, &str)]| -> usize {
        items
            .iter()
            .map(|(key, label)| key.width() + label.width() + 6)
            .sum()
    };
    if cells(items) <= width || items.len() < 2 {
        return chips(items, 3);
    }
    let (last, rest) = items.split_last().expect("two or more items");
    let mut kept: Vec<(&str, &str)> = Vec::new();
    for item in rest {
        let mut next = kept.clone();
        next.push(*item);
        next.push(*last);
        if cells(&next) > width {
            break;
        }
        kept.push(*item);
    }
    kept.push(*last);
    chips(&kept, 3)
}

/// The cells `segs` take on the screen.
pub fn width_of(segs: &[Seg]) -> usize {
    segs.iter().map(|(text, _)| text.width()).sum()
}

/// Draws into one rectangle of the buffer with coordinates relative to its corner; text past the right edge is cut.
pub struct Canvas<'a> {
    pub buf: &'a mut Buffer,
    pub area: Rect,
    /// The background every piece gets unless it sets its own.
    pub bg: Option<Color>,
}

impl<'a> Canvas<'a> {
    /// A canvas over `area` of `buf`.
    pub fn new(buf: &'a mut Buffer, area: Rect) -> Self {
        let area = area.intersection(buf.area);
        Canvas {
            buf,
            area,
            bg: None,
        }
    }

    /// Puts `text` at `(x, y)` and returns the column after it.
    pub fn put(&mut self, x: u16, y: u16, text: &str, style: Style) -> u16 {
        if y >= self.area.height || x >= self.area.width {
            return x + text.width() as u16;
        }
        let style = match (self.bg, style.bg) {
            (Some(bg), None) => style.bg(bg),
            _ => style,
        };
        let room = (self.area.width - x) as usize;
        let (end, _) = self
            .buf
            .set_stringn(self.area.x + x, self.area.y + y, text, room, style);
        let drawn = end - (self.area.x + x);
        let wanted = text.width() as u16;
        x + wanted.max(drawn)
    }

    /// Puts the pieces one after another from `(x, y)` and returns the column after the last.
    pub fn segs(&mut self, x: u16, y: u16, segs: &[Seg]) -> u16 {
        let mut at = x;
        for (text, style) in segs {
            at = self.put(at, y, text, *style);
        }
        at
    }

    /// Puts the pieces so that they end at column `end`.
    pub fn right(&mut self, end: u16, y: u16, segs: &[Seg]) -> u16 {
        let start = end.saturating_sub(width_of(segs) as u16);
        self.segs(start, y, segs);
        start
    }

    /// Paints the background of a block of cells and blanks their text.
    pub fn fill(&mut self, x: u16, y: u16, w: u16, h: u16, bg: Color) {
        for yy in y..(y + h).min(self.area.height) {
            for xx in x..(x + w).min(self.area.width) {
                let cell = &mut self.buf[(self.area.x + xx, self.area.y + yy)];
                cell.set_symbol(" ");
                cell.set_style(Style::reset().bg(bg));
            }
        }
    }

    /// Paints the background of a block of cells and keeps their text.
    pub fn tint(&mut self, x: u16, y: u16, w: u16, h: u16, bg: Color) {
        for yy in y..(y + h).min(self.area.height) {
            for xx in x..(x + w).min(self.area.width) {
                self.buf[(self.area.x + xx, self.area.y + yy)].set_bg(bg);
            }
        }
    }

    /// A horizontal rule of `w` cells.
    pub fn hline(&mut self, x: u16, y: u16, w: u16, color: Color) {
        self.put(x, y, &"─".repeat(w as usize), fg(color));
    }

    /// A vertical rule of `h` cells.
    pub fn vline(&mut self, x: u16, y: u16, h: u16, color: Color) {
        for yy in y..y + h {
            self.put(x, yy, "│", fg(color));
        }
    }

    /// A rounded box with an optional title on its top edge; the inside is filled with `bg`.
    pub fn boxed(&mut self, spot: Rect, color: Color, title: &str, bg: Color) {
        let Rect {
            x,
            y,
            width: w,
            height: h,
        } = spot;
        self.fill(x, y, w, h, bg);
        let line = "─".repeat(w.saturating_sub(2) as usize);
        let edge = Style::default().fg(color).bg(bg);
        self.put(x, y, &format!("╭{line}╮"), edge);
        for yy in y + 1..y + h.saturating_sub(1) {
            self.put(x, yy, "│", edge);
            self.put(x + w - 1, yy, "│", edge);
        }
        self.put(x, y + h - 1, &format!("╰{line}╯"), edge);
        if !title.is_empty() {
            self.put(x + 2, y, &format!(" {title} "), strong().bg(bg));
        }
    }
}

/// Blanks a wide letter that starts just left of `area`, so its second half does not cover the left edge of what is drawn there.
pub fn cut_wide_at_left(buf: &mut Buffer, area: Rect) {
    if area.x == 0 {
        return;
    }
    for y in area.y..area.bottom().min(buf.area.bottom()) {
        let cell = &mut buf[(area.x - 1, y)];
        if cell.symbol().width() > 1 {
            cell.set_symbol(" ");
        }
    }
}

/// The dialog panel of `w` by `h` in the middle of `area`, as the prototype places it; returns its rectangle.
pub fn panel(buf: &mut Buffer, area: Rect, w: u16, h: u16, title: &str) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    let spot = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    cut_wide_at_left(buf, spot);
    let mut canvas = Canvas::new(buf, spot);
    canvas.boxed(Rect::new(0, 0, w, h), BLUE, title, PANEL);
    spot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    #[test]
    fn a_dialog_edge_is_not_covered_by_a_wide_letter_left_of_it() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 5));
        buf.set_string(0, 2, "가나다라마바", Style::default());
        let area = buf.area;
        let spot = panel(&mut buf, area, 10, 5, "T");
        assert_eq!(spot, Rect::new(5, 0, 10, 5));
        let line = row(&buf, 2);
        assert!(line.contains('│'), "{line}");
        assert_eq!(buf[(4, 2)].symbol(), " ");
    }

    #[test]
    fn chips_that_do_not_fit_keep_the_help_key() {
        let items = [
            ("enter", "open"),
            ("n", "new"),
            ("/", "find"),
            ("?", "keys"),
        ];
        let all: String = chips_fitting(&items, 200)
            .iter()
            .map(|(t, _)| t.clone())
            .collect();
        assert!(all.contains(" enter ") && all.contains(" ? "), "{all}");
        let few: String = chips_fitting(&items, 30)
            .iter()
            .map(|(t, _)| t.clone())
            .collect();
        assert!(
            few.contains(" enter ") && few.contains(" ? ") && !few.contains(" / "),
            "{few}"
        );
    }

    #[test]
    fn a_bar_fills_by_percent_and_colors_by_level() {
        let (segs, color) = bar(10, 62.0);
        assert_eq!(segs[0].0.chars().count(), 6);
        assert_eq!(segs[1].0.chars().count(), 4);
        assert_eq!(color, YELLOW);
        assert_eq!(bar(10, 8.0).1, GREEN);
        assert_eq!(bar(10, 90.0).1, RED);
    }
}
