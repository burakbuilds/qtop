use super::{Hit, theme};
use crate::format::{char_width, fit, text_width};
use std::fmt::Write as _;
use std::io::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    Default,
    Ansi(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub reverse: bool,
}

impl Style {
    pub const fn new() -> Self {
        Self {
            fg: Color::Default,
            bg: Color::Default,
            bold: false,
            reverse: false,
        }
    }

    pub const fn fg(mut self, c: u8) -> Self {
        self.fg = Color::Ansi(c);
        self
    }

    pub const fn bg(mut self, c: u8) -> Self {
        self.bg = Color::Ansi(c);
        self
    }

    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    ch: char,
    /// A combining accent drawn over `ch`, as in decomposed macOS file names.
    mark: Option<char>,
    style: Style,
}

const WIDE_TAIL: char = '\0';

impl Cell {
    fn new(ch: char, style: Style) -> Self {
        Self {
            ch,
            mark: None,
            style,
        }
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::new(' ', Style::new())
    }
}

pub struct Screen {
    width: usize,
    height: usize,
    front: Vec<Cell>,
    back: Vec<Cell>,
    out_buf: String,
    force_full: bool,
    cursor: Option<(usize, usize)>,
    truecolor: bool,
    hits: Vec<(usize, usize, usize, usize, Hit)>,
}

impl Screen {
    pub fn new(width: u16, height: u16) -> Self {
        let w = width.max(1) as usize;
        let h = height.max(1) as usize;
        let len = w * h;
        Self {
            width: w,
            height: h,
            front: vec![Cell::default(); len],
            back: vec![Cell::default(); len],
            out_buf: String::with_capacity(16384),
            force_full: true,
            cursor: None,
            truecolor: matches!(
                std::env::var("COLORTERM").as_deref(),
                Ok("truecolor" | "24bit")
            ),
            hits: Vec::new(),
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        let w = width.max(1) as usize;
        let h = height.max(1) as usize;
        if w == self.width && h == self.height {
            return;
        }
        self.hits.clear();
        self.width = w;
        self.height = h;
        let len = w * h;
        self.front.clear();
        self.front.resize(len, Cell::default());
        self.back.clear();
        self.back.resize(len, Cell::default());
        self.force_full = true;
    }

    pub fn clear(&mut self) {
        let blank = Cell::default();
        self.back.fill(blank);
        self.cursor = None;
        self.hits.clear();
    }

    pub(super) fn hit(&mut self, x: usize, y: usize, w: usize, h: usize, action: Hit) {
        self.hits.push((x, y, x + w, y + h, action));
    }

    pub(super) fn action_at(&self, x: usize, y: usize) -> Option<Hit> {
        self.hits
            .iter()
            .rev()
            .find(|&&(x0, y0, x1, y1, _)| x >= x0 && x < x1 && y >= y0 && y < y1)
            .map(|hit| hit.4)
    }

    pub(super) fn shade(&mut self) {
        self.hits.clear();
        self.cursor = None;
        for cell in &mut self.back {
            cell.style = theme::text(theme::BUTTON, theme::BASE);
        }
    }

    pub fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, style: Style) {
        if x >= self.width {
            return;
        }
        for row in y..(y + h).min(self.height) {
            let i = row * self.width + x;
            self.back[i..i + w.min(self.width - x)].fill(Cell::new(' ', style));
        }
    }

    pub fn set_cursor(&mut self, x: usize, y: usize) {
        if x < self.width && y < self.height {
            self.cursor = Some((x, y));
        }
    }

    pub fn set_cell(&mut self, x: usize, y: usize, ch: char, style: Style) {
        if x < self.width && y < self.height {
            self.back[y * self.width + x] = Cell::new(ch, style);
        }
    }

    pub fn put_str(&mut self, x: usize, y: usize, s: &str, style: Style) -> usize {
        if y >= self.height || x >= self.width {
            return x;
        }
        let row = &mut self.back[y * self.width..(y + 1) * self.width];
        let mut cx = x;
        for ch in s.chars() {
            let cols = char_width(ch);
            if cols == 0 {
                // Joiners, variation selectors and direction controls change how
                // neighbouring text is laid out, so they are left out.
                let layout = matches!(ch, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}');
                if !layout && cx > x {
                    let tail = row[cx - 1].ch == WIDE_TAIL;
                    row[cx - 1 - usize::from(tail)].mark.get_or_insert(ch);
                }
                continue;
            }
            if cx + cols > row.len() {
                break;
            }
            row[cx] = Cell::new(if ch.is_control() { ' ' } else { ch }, style);
            if cols == 2 {
                row[cx + 1] = Cell::new(WIDE_TAIL, style);
            }
            cx += cols;
        }
        cx
    }

    pub fn put_str_clipped(&mut self, x: usize, y: usize, max_w: usize, s: &str, style: Style) {
        if y >= self.height || x >= self.width || max_w == 0 {
            return;
        }
        let limit = max_w.min(self.width - x);
        if text_width(s) <= limit {
            self.put_str(x, y, s, style);
            return;
        }
        let end = self.put_str(x, y, &s[..fit(s, limit - 1)], style);
        self.set_cell(end, y, '…', style);
    }

    pub fn put_right(&mut self, right_edge: usize, y: usize, s: &str, style: Style) {
        let x = right_edge.saturating_sub(text_width(s));
        self.put_str(x, y, s, style);
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        let line = |row: &[Cell]| row.iter().map(|c| c.ch).filter(|c| *c != WIDE_TAIL).collect();
        let lines: Vec<String> = self.back.chunks(self.width).map(line).collect();
        lines.join("\n")
    }

    /// Blank double-width characters that a later draw has half covered.
    fn repair_wide_cells(&mut self) {
        for row in self.back.chunks_mut(self.width) {
            let mut x = 0;
            while x < row.len() {
                let wide = char_width(row[x].ch) == 2;
                if wide && row.get(x + 1).is_some_and(|next| next.ch == WIDE_TAIL) {
                    x += 2;
                    continue;
                }
                if wide || row[x].ch == WIDE_TAIL {
                    row[x] = Cell::new(' ', row[x].style);
                }
                x += 1;
            }
        }
    }

    pub fn flush(&mut self, stdout: &mut impl Write) -> io::Result<()> {
        self.repair_wide_cells();
        self.out_buf.clear();
        // Synchronized update start (DEC mode 2026) prevents tearing/flicker
        self.out_buf.push_str("\x1b[?2026h\x1b[?25l");

        if self.force_full {
            self.out_buf.push_str("\x1b[0m\x1b[2J");
        }

        let mut cur_style = None;
        let mut last_x: Option<usize> = None;
        let mut last_y: Option<usize> = None;

        for y in 0..self.height {
            let row_off = y * self.width;
            for x in 0..self.width {
                let idx = row_off + x;
                let cell = self.back[idx];
                if !self.force_full && self.front[idx] == cell {
                    continue;
                }
                self.front[idx] = cell;
                if cell.ch == WIDE_TAIL {
                    continue; // Drawn together with the character before it.
                }

                let contiguous = last_y == Some(y) && last_x == Some(x);
                if !contiguous {
                    let _ = write!(self.out_buf, "\x1b[{};{}H", y + 1, x + 1);
                }
                if cur_style != Some(cell.style) {
                    write_sgr(&mut self.out_buf, cur_style, cell.style, self.truecolor);
                    cur_style = Some(cell.style);
                }
                self.out_buf.push(cell.ch);
                self.out_buf.extend(cell.mark);
                last_x = Some(x + char_width(cell.ch));
                last_y = Some(y);
            }
        }

        self.force_full = false;
        self.out_buf.push_str("\x1b[0m");

        if let Some((cx, cy)) = self.cursor {
            let _ = write!(self.out_buf, "\x1b[{};{}H\x1b[?25h", cy + 1, cx + 1);
        }

        self.out_buf.push_str("\x1b[?2026l");
        stdout.write_all(self.out_buf.as_bytes())?;
        stdout.flush()
    }
}

/// Colors take up most of the output, so this leaves out those that `old` already set.
fn write_sgr(out: &mut String, old: Option<Style>, style: Style, truecolor: bool) {
    let old = old.filter(|o| (style.bold || !o.bold) && (style.reverse || !o.reverse));
    out.push_str("\x1b[");
    if old.is_none() {
        out.push_str("0;");
    }
    if style.bold && !old.is_some_and(|o| o.bold) {
        out.push_str("1;");
    }
    if style.reverse && !old.is_some_and(|o| o.reverse) {
        out.push_str("7;");
    }
    for (channel, was, color, default) in [
        (38, old.map(|o| o.fg), style.fg, theme::INK),
        (48, old.map(|o| o.bg), style.bg, theme::BASE),
    ] {
        if was == Some(color) {
            continue;
        }
        let c = match color {
            Color::Ansi(n) => n,
            Color::Default => default,
        };
        if truecolor && let Some(rgb) = theme::rgb(c) {
            let (r, g, b) = (rgb >> 16, (rgb >> 8) & 255, rgb & 255);
            let _ = write!(out, "{channel};2;{r};{g};{b};");
        } else {
            let _ = write!(out, "{channel};5;{c};");
        }
    }
    out.pop();
    out.push('m');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_only_target_visible_controls() {
        let mut screen = Screen::new(40, 9);
        screen.hit(1, 4, 38, 1, Hit::Row(1));
        screen.hit(2, 4, 2, 1, Hit::Button(1));
        assert_eq!(screen.action_at(2, 4), Some(Hit::Button(1)));
        assert_eq!(screen.action_at(4, 4), Some(Hit::Row(1)));
        assert_eq!(screen.action_at(39, 4), None);
        assert_eq!(screen.action_at(4, 5), None);
        screen.shade();
        assert_eq!(screen.action_at(2, 4), None);
        screen.hit(1, 4, 10, 1, Hit::Command(1));
        screen.resize(90, 20);
        assert_eq!(screen.action_at(2, 4), None);
        screen.hit(1, 4, 10, 1, Hit::Command(0));
        screen.clear();
        assert_eq!(screen.action_at(2, 4), None);
    }

    fn flushed(screen: &mut Screen) -> String {
        let mut output = Vec::new();
        screen.flush(&mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn wide_characters_and_accents_keep_columns_aligned() {
        let mut screen = Screen::new(8, 3);
        assert_eq!(screen.put_str(0, 0, "日本x", Style::new()), 5);
        assert_eq!(screen.put_str(0, 1, "s\u{327}i\u{200d}y", Style::new()), 3);
        screen.put_str_clipped(0, 2, 4, "日本語", Style::new());
        let text = flushed(&mut screen);
        assert!(text.contains("日本x   "), "{text:?}");
        assert!(text.contains("s\u{327}iy"), "{text:?}");
        assert!(text.contains("日… "), "{text:?}");
        assert_eq!(screen.put_str(7, 0, "日", Style::new()), 7);
        screen.set_cell(1, 0, '│', Style::new());
        let text = flushed(&mut screen);
        assert!(text.contains(" │") && !text.contains('日'), "{text:?}");
    }

    #[test]
    fn only_changed_parts_of_a_style_are_sent() {
        let mut screen = Screen::new(4, 1);
        screen.truecolor = false;
        let style = |fg| Style::new().fg(fg).bg(9);
        screen.put_str(0, 0, "a", style(1));
        screen.put_str(1, 0, "b", style(2));
        screen.put_str(2, 0, "c", style(2).bold());
        screen.put_str(3, 0, "d", style(2));
        let text = flushed(&mut screen);
        let expected = "\x1b[0;38;5;1;48;5;9ma\x1b[38;5;2mb\x1b[1mc\x1b[0;38;5;2;48;5;9md";
        assert!(text.contains(expected), "{text:?}");
    }

    #[test]
    fn control_characters_never_move_the_cursor_in_process_text() {
        let mut screen = Screen::new(12, 2);
        screen.put_str(0, 0, "a\nb\tc", Style::new());
        screen.put_str_clipped(0, 1, 5, "d\re\tfgh", Style::new());
        let mut output = Vec::new();
        screen.flush(&mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("a b c"));
        assert!(text.contains("d e …"));
    }
}
