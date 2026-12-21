use super::*;
use crate::format::{fmt_size, size_parts};
use crate::model::MemoryPressure;
use crate::view::DEVICE;

pub(super) fn tabs(s: &mut Screen, app: &App) {
    let w = s.width();
    let margin = app.layout.margin;
    let right = w - margin;
    let searching = app.filter_editing || !app.filter_text.is_empty();
    let mut x = margin;
    if !searching || w >= 74 {
        let pad = if w >= 64 { "  " } else { " " };
        for tab in Tab::ALL {
            let name = if w >= 64 { tab.label() } else { tab.short() };
            let style = if app.tab == tab && app.system.is_none() {
                text(DARK, ACCENT).bold()
            } else {
                text(MUTED, FIELD)
            };
            let end = s.put_str(x, 0, &format!("{pad}{name}{pad}"), style);
            s.hit(x, 0, end - x, 1, Hit::Tab(tab));
            x = end + 1;
        }
    }
    if searching {
        x += usize::from(x > margin);
        s.fill(x, 0, right - x, 1, text(INK, FIELD));
        s.hit(x, 0, right - x, 1, Hit::Key(KeyCode::Char('/')));
        s.put_str(x + 1, 0, "/", text(ACCENT, FIELD).bold());
        let room = right - x - 7;
        let ink = if app.query.error.is_some() { HOT } else { INK };
        let end = s.put_str(x + 3, 0, filter_tail(&app.filter_text, room), text(ink, FIELD));
        if app.filter_editing {
            s.set_cursor(end, 0);
        }
        s.put_right(right, 0, " × ", text(MUTED, FIELD).bold());
        s.hit(right - 3, 0, 3, 1, Hit::ClearFilter);
        return;
    }
    let label = if w >= 64 { "/ Search" } else { "/" };
    let start = right - label.len();
    s.put_str(start, 0, label, text(MUTED, BASE));
    s.hit(start, 0, label.len(), 1, Hit::Key(KeyCode::Char('/')));
    if app.frozen {
        let label = "Paused";
        if start >= x + label.len() + 3 {
            s.put_right(start - 3, 0, label, text(HOT, BASE).bold());
            s.hit(start - 9, 0, 6, 1, Hit::Key(KeyCode::Char(' ')));
        }
    }
}

struct Summary {
    number: String,
    label: String,
    note: String,
    /// Draw a bar when there is a limit, and recent activity when there is none.
    pct: Option<f32>,
    hot: bool,
}

fn describe(app: &App) -> Summary {
    let snap = &app.snapshot;
    match app.tab {
        Tab::Cpu | Tab::Disk | Tab::Network if snap.meta.first => Summary {
            number: String::new(),
            label: "Measuring…".into(),
            note: String::new(),
            pct: None,
            hot: false,
        },
        Tab::Cpu => {
            let used = snap.cpu.total_pct.round().clamp(0., 100.);
            Summary {
                number: format!("{used:.0}"),
                label: format!("% of your {DEVICE} is busy"),
                note: format!("{:.0}% free", 100. - used),
                pct: Some(used),
                hot: used >= 80.,
            }
        }
        Tab::Memory => {
            let mem = &snap.memory;
            let sizes = format!(
                "{} of {}",
                fmt_size(mem.used_bytes as f64),
                fmt_size(mem.total_bytes as f64)
            );
            let warning = match mem.pressure {
                MemoryPressure::Normal => None,
                MemoryPressure::Warning => Some("running low"),
                MemoryPressure::Critical => Some("almost out"),
            };
            Summary {
                number: format!("{:.0}", mem.used_pct()),
                label: "% of memory is in use".into(),
                note: warning.map_or(sizes.clone(), |w| format!("{sizes} · {w}")),
                pct: Some(mem.used_pct()),
                hot: warning.is_some(),
            }
        }
        Tab::Disk => {
            let disk = &snap.disk;
            let (read, write) = (disk.read_bytes_per_sec, disk.write_bytes_per_sec);
            let (number, unit) = size_parts(read + write);
            Summary {
                number,
                label: format!(" {unit}/s of disk activity"),
                note: format!("{}/s read · {}/s written", fmt_size(read), fmt_size(write)),
                pct: None,
                hot: false,
            }
        }
        Tab::Network => {
            let net = &snap.net;
            let (down, up) = (net.rx_bytes_per_sec, net.tx_bytes_per_sec);
            let (number, unit) = size_parts(down + up);
            Summary {
                number,
                label: format!(" {unit}/s of network traffic"),
                note: format!("↓ {}/s · ↑ {}/s", fmt_size(down), fmt_size(up)),
                pct: None,
                hot: false,
            }
        }
        Tab::Ports => {
            let n = app.rows.len();
            Summary {
                number: n.to_string(),
                label: match n {
                    1 => " app is open to connections".into(),
                    _ => " apps are open to connections".into(),
                },
                note: "Other programs can connect to them".into(),
                pct: None,
                hot: false,
            }
        }
    }
}

pub(super) fn summary(s: &mut Screen, app: &App, area: Area) {
    let info = describe(app);
    let ink = if info.hot { HOT } else { ACCENT };
    if area.h < 3 {
        let title = format!("{}{}", info.number, info.label);
        s.put_str_clipped(area.x, area.y, area.w, &title, text(ink, BASE).bold());
        let end = area.x + text_width(&title) + 2;
        if let Some(pct) = info.pct
            && end + 8 <= area.x + area.w
        {
            bar(
                s,
                (end, area.y),
                area.x + area.w - end,
                pct,
                ink,
                BASE,
                true,
            );
        }
        return;
    }
    let x = digits(s, area.x, area.y, &info.number, ink);
    let w = area.w - (x - area.x);
    s.put_str_clipped(x, area.y, w, &info.label, text(INK, BASE).bold());
    match (info.pct, app.history.host(app.tab)) {
        (Some(pct), _) => bar(s, (x, area.y + 1), w, pct, ink, BASE, true),
        (None, Some(samples)) => {
            let ceiling = samples.iter().copied().fold(1024., f32::max);
            let line = Area { x: x + 1, y: area.y + 1, w: w - 1, h: 1 };
            chart(s, line, &samples, ceiling, ink, BASE);
        }
        _ => {}
    }
    let pad = usize::from(info.pct.is_none());
    s.put_str_clipped(x + pad, area.y + 2, w - pad, &info.note, text(MUTED, BASE));
}

fn digits(s: &mut Screen, mut x: usize, y: usize, number: &str, ink: u8) -> usize {
    for ch in number.chars() {
        // Five rows of pixels, each a few bits wide, leftmost bit highest.
        let (cols, rows): (usize, [u8; 5]) = match ch {
            '0' => (3, [7, 5, 5, 5, 7]),
            '1' => (3, [6, 2, 2, 2, 7]),
            '2' => (3, [7, 1, 7, 4, 7]),
            '3' => (3, [7, 1, 7, 1, 7]),
            '4' => (3, [5, 5, 7, 1, 1]),
            '5' => (3, [7, 4, 7, 1, 7]),
            '6' => (3, [7, 4, 7, 5, 7]),
            '7' => (3, [7, 1, 1, 1, 1]),
            '8' => (3, [7, 5, 7, 5, 7]),
            '9' => (3, [7, 5, 7, 1, 7]),
            _ => (1, [0, 0, 0, 0, 1]),
        };
        for line in 0..3 {
            for col in 0..cols {
                let on = |row: usize| rows.get(row).is_some_and(|r| r >> (cols - 1 - col) & 1 == 1);
                let ch = match (on(2 * line), on(2 * line + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    _ => continue,
                };
                s.set_cell(x + col, y + line, ch, text(ink, BASE));
            }
        }
        x += cols + 1;
    }
    x
}

