mod header;
mod list;
mod panel;
mod system;

use crossterm::event::KeyCode;

use super::screen::Screen;
use super::theme::*;
use super::{App, Hit, Tab};
use crate::format::{char_width, text_width};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// Where everything goes. Wide windows show the list and the details side by
/// side. In smaller ones the details take the place of the list.
#[derive(Clone, Copy, Debug)]
pub(super) struct Layout {
    pub wide: bool,
    pub big: bool,
    pub margin: usize,
    pub summary: Option<Area>,
    pub list: Option<Area>,
    pub panel: Option<Area>,
}

impl Layout {
    pub fn new(w: usize, h: usize, panel_open: bool) -> Self {
        let margin = if w >= 100 { 2 } else { 1 };
        let big = h >= 20;
        let wide = big && w >= 90;
        let top = if big { 2 } else { 1 };
        let bottom = if big { 2 } else { 1 };
        let body = h.saturating_sub(top + bottom);
        let panel_w = if wide { (w * 9 / 20).clamp(44, 60) } else { w };
        let list_w = if wide {
            w - 2 * margin - panel_w - 3
        } else {
            w - 2 * margin
        };
        let panel = (wide || panel_open).then_some(Area {
            x: if wide { w - margin - panel_w } else { 0 },
            y: top,
            w: panel_w,
            h: body,
        });
        let summary_h = if big { 4 } else { 1 };
        let shown = wide || !panel_open;
        Self {
            wide,
            big,
            margin,
            summary: shown.then_some(Area {
                x: margin,
                y: top,
                w: list_w,
                h: summary_h,
            }),
            list: shown.then_some(Area {
                x: margin,
                y: top + summary_h,
                w: list_w,
                h: body.saturating_sub(summary_h),
            }),
            panel,
        }
    }

    pub fn visible_rows(&self) -> usize {
        self.list.map_or(1, |a| a.h.saturating_sub(1).max(1))
    }
}

pub(super) fn render_frame(screen: &mut Screen, app: &mut App) {
    screen.clear();
    let (w, h) = (screen.width(), screen.height());
    if w < 40 || h < 9 {
        screen.put_str(0, 0, "qtop needs 40 × 9", text(MUTED, BASE));
        return;
    }
    let layout = app.layout;
    header::tabs(screen, app);
    if let Some(offset) = app.system {
        app.system = Some(system::draw(screen, app, offset));
    } else {
        if let Some(area) = layout.summary {
            header::summary(screen, app, area);
        }
        if let Some(area) = layout.list {
            list::draw(screen, app, area);
        }
        if let Some(area) = layout.panel {
            panel::draw(screen, app, area);
        }
    }
    footer(screen, app, h - 1);
    if app.show_help {
        screen.shade();
        help(screen);
    }
    if let Some(palette) = &app.palette {
        screen.shade();
        palette.draw(screen);
    }
}

fn bar(s: &mut Screen, (x, y): (usize, usize), w: usize, pct: f32, fg: u8, bg: u8, track: bool) {
    let halves = (pct.clamp(0., 100.) / 100. * (2 * w) as f32).round() as usize;
    for i in 0..w {
        let (ch, ink) = match halves.saturating_sub(2 * i) {
            0 if track => ('━', TRACK),
            0 => break,
            1 => ('╸', fg),
            _ => ('━', fg),
        };
        s.set_cell(x + i, y, ch, text(ink, bg));
    }
}

fn chart(s: &mut Screen, area: Area, samples: &[f32], ceiling: f32, fg: u8, bg: u8) {
    const LEVELS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    for i in 0..area.w {
        s.set_cell(area.x + i, area.y + area.h - 1, '▁', text(TRACK, bg));
    }
    for (i, v) in samples.iter().rev().take(area.w).enumerate() {
        let full = (v / ceiling.max(f32::MIN_POSITIVE)).clamp(0., 1.);
        let units = ((full * (8 * area.h) as f32).round() as usize).max(1);
        for j in 0..area.h {
            let level = units.saturating_sub(8 * j).min(8);
            if level > 0 {
                let (x, y) = (area.x + area.w - 1 - i, area.y + area.h - 1 - j);
                s.set_cell(x, y, LEVELS[level], text(fg, bg));
            }
        }
    }
}

fn button(s: &mut Screen, x: usize, y: usize, label: &str, focused: bool, hit: Hit) -> usize {
    let style = if focused {
        text(DARK, ACCENT)
    } else {
        text(INK, BUTTON)
    };
    let end = s.put_str(x, y, &format!("  {label}  "), style.bold());
    s.hit(x, y, end - x, 1, hit);
    end
}

pub(super) fn filter_tail(text: &str, width: usize) -> &str {
    let mut used = 0;
    let start = text.char_indices().rev().find(|&(_, ch)| {
        used += char_width(ch);
        used > width
    });
    &text[start.map_or(0, |(i, ch)| i + ch.len_utf8())..]
}

fn footer(s: &mut Screen, app: &App, y: usize) {
    use KeyCode::{Char, Delete, Down, Enter, Esc, Right, Tab as TabKey, Up};
    let margin = app.layout.margin;
    let width = s.width() - 2 * margin;
    if let Some((message, _)) = &app.toast {
        s.put_str_clipped(margin, y, width, message, text(ACCENT, BASE).bold());
        return;
    }
    if let Some(error) = &app.query.error {
        s.put_str_clipped(margin, y, width, error, text(HOT, BASE));
        return;
    }
    let keys: &[(KeyCode, &str, &str)] = if app.confirm.is_some() {
        &[(Right, "←→", "Move"), (Enter, "enter", "Press"), (Esc, "esc", "Cancel")]
    } else if app.filter_editing {
        &[(Enter, "enter", "Done"), (Esc, "esc", "Clear")]
    } else if app.system.is_some() {
        &[(Down, "↑↓", "Scroll"), (Esc, "esc", "Back")]
    } else if app.focus.is_some() {
        &[(TabKey, "←→", "Move"), (Enter, "enter", "Press"), (Esc, "esc", "Back")]
    } else if app.panel_open {
        &[(Esc, "esc", "Back"), (Char('q'), "q", "Exit")]
    } else if app.tab == Tab::Network {
        &[
            (Down, "↑↓", "Choose"),
            (Right, "←→", "Switch tab"),
            (Char('?'), "?", "Help"),
            (Char('q'), "q", "Exit"),
        ]
    } else if app.view_mode.development() && app.scope.is_none() {
        &[
            (Enter, "enter", "Open group"),
            (Char('P'), "P", "Projects"),
            (Char('A'), "A", "Agents"),
            (Char('v'), "v", "View"),
            (Char('q'), "q", "Exit"),
        ]
    } else if app.scope.is_some() {
        &[
            (Up, "↑↓", "Choose"),
            (Enter, "enter", "Open"),
            (Esc, "esc", "Back"),
            (Delete, "del", "Quit"),
        ]
    } else {
        &[
            (Down, "↑↓", "Choose"),
            (Right, "←→", "Switch tab"),
            (Enter, "enter", "Open"),
            (Delete, "del", "Quit app"),
            (Char('?'), "?", "Help"),
            (Char('q'), "q", "Exit"),
        ]
    };
    let mut x = margin;
    for &(key, name, label) in keys {
        let len = text_width(name) + 1 + text_width(label);
        if x + len > margin + width {
            break;
        }
        s.hit(x, y, len, 1, Hit::Key(key));
        let end = s.put_str(x, y, name, text(INK, BASE).bold());
        x = s.put_str(end + 1, y, label, text(MUTED, BASE)) + 3;
    }
}

fn help(s: &mut Screen) {
    const LINES: &[(&str, &str)] = &[
        ("↑ ↓", "Choose an app"),
        ("← →  1-5", "Switch tab"),
        ("enter", "Open the app, then press its buttons"),
        ("esc", "Go back"),
        ("del", "Quit the app"),
        ("/", "Search by name, port:3000 or cpu>5"),
        ("space", "Pause updates"),
        ("", ""),
        ("s  r", "Sort by name or PID, reverse the order"),
        ("v", "Cycle through all five views"),
        ("P  A", "Projects / coding agent sessions"),
        ("K  p", "Force quit, pause or resume the app"),
        ("c  y", "Copy the command or the PID"),
        ("m", "Details about this machine"),
        ("+  -", "Update faster or slower"),
        (":", "Find a command"),
        ("q", "Exit"),
    ];
    let (w, h) = (s.width(), s.height());
    let box_w = 56.min(w - 2);
    let box_h = (LINES.len() + 4).min(h);
    let (x, y) = ((w - box_w) / 2, (h - box_h) / 2);
    s.fill(x, y, box_w, box_h, text(INK, FIELD));
    s.hit(0, 0, w, h, Hit::Key(KeyCode::Esc));
    s.put_str(x + 3, y + 1, "Keyboard", text(INK, FIELD).bold());
    s.put_right(x + box_w - 3, y + 1, "esc Close", text(MUTED, FIELD));
    for (i, (key, what)) in LINES.iter().enumerate().take(box_h.saturating_sub(4)) {
        s.put_str(x + 3, y + 3 + i, key, text(ACCENT, FIELD).bold());
        s.put_str_clipped(x + 14, y + 3 + i, box_w - 16, what, text(INK, FIELD));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_shows_the_latest_input_at_character_boundaries() {
        assert_eq!(filter_tail("crème", 5), "crème");
        assert_eq!(filter_tail("tête", 3), "ête");
        assert_eq!(filter_tail("abc", 0), "");
    }

    #[test]
    fn areas_stay_inside_the_window_and_apart() {
        for w in 40..=220 {
            for h in 9..=70 {
                for open in [false, true] {
                    let l = Layout::new(w, h, open);
                    assert!(l.list.is_some() || l.panel.is_some());
                    for a in [l.summary, l.list, l.panel].into_iter().flatten() {
                        assert!(a.x + a.w <= w && a.y >= 1 && a.y + a.h < h, "{w}x{h} {a:?}");
                    }
                    if let (Some(list), Some(panel)) = (l.list, l.panel) {
                        assert!(list.x + list.w < panel.x && list.w >= 38);
                    }
                    assert!(l.visible_rows() >= 4 || l.list.is_none());
                }
            }
        }
    }
}
