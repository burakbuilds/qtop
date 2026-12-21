use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::Hit;
use super::render::filter_tail;
use super::screen::Screen;
use super::theme::*;

const COMMANDS: &[(&str, char)] = &[
    ("Search", '/'),
    ("Details about this machine", 'm'),
    ("Cycle views (apps, processes, tree…)", 'v'),
    ("Project view", 'P'),
    ("Agent monitoring", 'A'),
    ("Sort by usage, name or PID", 's'),
    ("Reverse the order", 'r'),
    ("Pause or resume updates", ' '),
    ("Update faster", '+'),
    ("Update slower", '-'),
    ("Copy the command", 'c'),
    ("Copy the PID", 'y'),
    ("Keyboard help", '?'),
    ("Exit", 'q'),
];

#[derive(Default)]
pub(super) struct Palette {
    query: String,
    index: usize,
}

impl Palette {
    fn matches(&self) -> Vec<(&'static str, char)> {
        let needle = self.query.to_lowercase();
        COMMANDS
            .iter()
            .copied()
            .filter(|(label, _)| label.to_lowercase().contains(&needle))
            .collect()
    }

    pub fn handle(&mut self, key: KeyEvent) -> Option<KeyEvent> {
        match key.code {
            KeyCode::Enter => {
                let (_, ch) = *self.matches().get(self.index)?;
                return Some(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            KeyCode::Down => {
                self.index = (self.index + 1).min(self.matches().len().saturating_sub(1))
            }
            KeyCode::Up => self.index = self.index.saturating_sub(1),
            KeyCode::Backspace => {
                self.query.pop();
                self.index = 0;
            }
            KeyCode::Char(c) => {
                self.query.push(c);
                self.index = 0;
            }
            _ => {}
        }
        None
    }

    pub fn select(&mut self, index: usize) {
        self.index = index;
    }

    pub fn draw(&self, s: &mut Screen) {
        let w = (s.width() - 2).min(56);
        let h = (s.height() - 2).min(COMMANDS.len() + 4);
        let x = (s.width() - w) / 2;
        let y = (s.height() - h) / 2;
        s.fill(x, y, w, h, text(INK, FIELD));
        s.put_str(x + 2, y + 1, ":", text(ACCENT, FIELD).bold());
        let end = s.put_str(
            x + 4,
            y + 1,
            filter_tail(&self.query, w - 16),
            text(INK, FIELD).bold(),
        );
        s.set_cursor(end, y + 1);
        s.put_right(x + w - 2, y + 1, "esc Close", text(MUTED, FIELD));
        s.hit(x + w - 11, y + 1, 9, 1, Hit::Key(KeyCode::Esc));
        let matches = self.matches();
        let visible = h - 4;
        let start = (self.index + 1).saturating_sub(visible);
        if matches.is_empty() {
            s.put_str(x + 4, y + 3, "No such command", text(MUTED, FIELD));
        }
        for (i, (label, ch)) in matches.iter().enumerate().skip(start).take(visible) {
            let row = y + i - start + 3;
            let active = i == self.index;
            let style = if active {
                text(DARK, ACCENT).bold()
            } else {
                text(INK, FIELD)
            };
            s.fill(x, row, w, 1, style);
            s.put_str_clipped(x + 4, row, w - 14, label, style);
            let name = match ch {
                ' ' => "space".to_owned(),
                ch => ch.to_string(),
            };
            s.put_right(x + w - 2, row, &name, style);
            s.hit(x, row, w, 1, Hit::Command(i));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn palette_filters_and_uses_existing_shortcuts() {
        let mut p = Palette::default();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (query, expected) in [("project", 'P'), ("agent", 'A')] {
            let mut menu = Palette::default();
            for ch in query.chars() {
                menu.handle(key(KeyCode::Char(ch)));
            }
            assert_eq!(
                menu.handle(key(KeyCode::Enter)).unwrap().code,
                KeyCode::Char(expected)
            );
        }
        for ch in "tree".chars() {
            p.handle(key(KeyCode::Char(ch)));
        }
        assert_eq!(
            p.handle(key(KeyCode::Enter)).unwrap().code,
            KeyCode::Char('v')
        );
        p.handle(key(KeyCode::Char('x')));
        assert!(p.handle(key(KeyCode::Enter)).is_none());
    }
}
