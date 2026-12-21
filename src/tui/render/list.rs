use super::*;
use crate::format::{fmt_share, fmt_size, list_ports, truncate_ellipsis};
use crate::view::{Row, RowId, SortKey, ViewMode};

const UNKNOWN: &str = "–";

pub(super) fn draw(s: &mut Screen, app: &App, area: Area) {
    let left = area.x + 1;
    let right = area.x + area.w - 1;
    let inner = right - left;
    let single = app.scope.is_some() || matches!(app.view_mode, ViewMode::Tree | ViewMode::Flat);

    let (title, value_w, second) = match app.tab {
        Tab::Cpu => ("CPU", 6, "Memory"),
        Tab::Memory => ("Memory", 9, "CPU"),
        Tab::Disk => ("Disk", 11, "CPU"),
        Tab::Network => ("Down", 12, "Up"),
        Tab::Ports => ("Ports", inner / 2, ""),
    };
    let network = app.tab == Tab::Network;
    let second = if single && !network { "PID" } else { second };
    let second_w = match app.tab {
        Tab::Network => 12,
        Tab::Ports => 0,
        _ if area.w >= 58 => 10,
        _ => 0,
    };
    let value_right = right - second_w;
    let free = value_right - value_w - left;
    let (name_w, bar_w) = match app.tab {
        Tab::Network | Tab::Ports => (free - 1, 0),
        _ if free >= 30 => {
            let name = if single { free * 3 / 5 } else { (free / 2).clamp(18, 30) };
            (name, free - name - 2)
        }
        _ => (free - 1, 0),
    };

    let y = area.y;
    let heading = |on: bool| text(if on { INK } else { MUTED }, BASE);
    let by_name = app.sort == SortKey::Name;
    let metric = !matches!(app.sort, SortKey::Name | SortKey::Pid);
    if let Some((_, name)) = app.scope.as_ref().filter(|_| !network) {
        let back = format!("‹ {}", crate::format::printable(name));
        s.put_str_clipped(left, y, name_w, &back, text(ACCENT, BASE).bold());
        s.hit(left, y, name_w, 1, Hit::Key(KeyCode::Esc));
    } else {
        let label = match app.view_mode {
            _ if network => "Connection",
            ViewMode::Grouped => "App",
            ViewMode::Projects => "Project",
            ViewMode::Agents => "Agent session",
            _ => "Process",
        };
        let style = heading(by_name);
        s.put_str(left, y, label, if by_name { style.bold() } else { style });
        if !network {
            s.hit(left, y, name_w, 1, Hit::Sort(SortKey::Name));
        }
    }
    let style = heading(metric);
    s.put_right(value_right, y, title, if metric { style.bold() } else { style });
    if !network {
        s.hit(value_right - value_w, y, value_w, 1, Hit::Sort(app.tab.sort()));
    }
    if second_w > 0 {
        s.put_right(right, y, second, heading(false));
    }

    if app.rows.is_empty() {
        let message = match app.tab {
            _ if app.query.error.is_some() => "Fix the search or press Esc to clear it".to_owned(),
            _ if !app.filter_text.is_empty() => format!("Nothing matches {}", app.filter_text),
            Tab::Ports => "No app is open to connections".to_owned(),
            _ if app.view_mode == ViewMode::Projects => "No active projects detected".into(),
            _ if app.view_mode == ViewMode::Agents => "No coding agents detected".into(),
            _ => "Nothing to show".to_owned(),
        };
        s.put_str_clipped(left, y + 2, inner, &message, text(MUTED, BASE));
        return;
    }

    let visible = area.h - 1;
    let busiest = app.rows.iter().filter_map(|r| r.disk).fold(1048576., f64::max);
    for (i, row) in app.rows.iter().enumerate().skip(app.scroll).take(visible) {
        let y = y + 1 + i - app.scroll;
        let selected = i == app.selected;
        let bg = match selected {
            true if app.focus.is_none() && app.confirm.is_none() => FOCUS,
            true => FIELD,
            false => BASE,
        };
        s.fill(area.x, y, area.w, 1, text(INK, bg));
        s.hit(area.x, y, area.w, 1, Hit::Row(i));
        let hot = app.needs_attention(row);
        let mut ink = text(if hot { HOT } else { INK }, bg);
        if selected {
            ink = ink.bold();
        }
        let quiet = text(if selected { INK } else { MUTED }, bg);

        if matches!(row.id, RowId::Interface(_)) {
            let end = s.put_str(left, y, &truncate_ellipsis(&row.name, name_w), ink);
            if let [device] = &row.devices[..]
                && end + 1 + text_width(device) < left + name_w
            {
                s.put_str(end + 1, y, device, quiet);
            }
            for (edge, rate) in [(value_right, row.net.0), (right, row.net.1)] {
                let style = if rate < 1024. { quiet } else { text(INK, bg) };
                s.put_right(edge, y, &format!("{}/s", fmt_size(rate)), style);
            }
            continue;
        }

        let name = format!("{}{}", row.prefix, crate::format::printable(&row.name));
        s.put_str_clipped(left, y, name_w, &name, ink);
        let (value, pct) = reading(app, row, busiest, value_w);
        if bar_w > 0 && let Some(pct) = pct {
            let fg = if hot { HOT } else { ACCENT };
            bar(s, (left + name_w + 1, y), bar_w, pct, fg, bg, false);
        }
        let style = match app.tab {
            Tab::Ports => text(ACCENT, bg),
            _ if hot => ink.bold(),
            _ if pct.is_none_or(|p| p < 0.5) => quiet,
            _ => text(INK, bg),
        };
        s.put_right(value_right, y, &truncate_ellipsis(&value, value_w), style);
        if second_w > 0 {
            let value = match (second, &row.pids[..]) {
                ("PID", [pid]) => pid.to_string(),
                ("Memory", _) => size(row.mem.map(|v| v as f64)),
                _ => app.measured(row.cpu).map_or(UNKNOWN.into(), fmt_share),
            };
            s.put_right(right, y, &value, quiet);
        }
    }
    let below = app.rows.len().saturating_sub(app.scroll + visible);
    if app.layout.big && below > 0 {
        s.put_right(right, area.y + area.h, &format!("↓ {below} more"), text(MUTED, BASE));
    }
}

fn size(bytes: Option<f64>) -> String {
    bytes.map_or(UNKNOWN.into(), fmt_size)
}

fn reading(app: &App, row: &Row, busiest: f64, value_w: usize) -> (String, Option<f32>) {
    match app.tab {
        Tab::Memory => {
            let total = app.snapshot.memory.total_bytes.max(1) as f64;
            let share = row.mem.map(|v| (v as f64 / total * 100.) as f32);
            (size(row.mem.map(|v| v as f64)), share)
        }
        Tab::Disk => {
            let disk = app.measured(row.disk);
            let rate = disk.map_or(UNKNOWN.into(), |v| format!("{}/s", fmt_size(v)));
            (rate, disk.map(|v| (v / busiest * 100.) as f32))
        }
        Tab::Ports => (list_ports(&row.ports, value_w), None),
        _ => {
            let cpu = app.measured(row.cpu);
            (cpu.map_or(UNKNOWN.into(), fmt_share), cpu)
        }
    }
}
