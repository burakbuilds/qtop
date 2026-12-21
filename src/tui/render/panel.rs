use std::collections::BTreeMap;

use super::*;
use crate::format::{fit, fmt_duration, fmt_share, fmt_size, list_ports, truncate_ellipsis};
use crate::model::PortProto;
use crate::tui::{Button, Confirm};
use crate::view::{DEVICE, Row, RowId, node_project, process_name};

pub(super) fn draw(s: &mut Screen, app: &App, area: Area) {
    s.fill(area.x, area.y, area.w, area.h, text(INK, PANEL));
    let pad = if app.layout.wide { 3 } else { app.layout.margin };
    let x = area.x + pad;
    let w = area.w - 2 * pad;
    let Some(row) = app.rows.get(app.selected) else {
        return;
    };
    let top = area.y + usize::from(app.layout.big);
    let bottom = area.y + area.h - usize::from(app.layout.big);

    let (title, subtitle) = headings(app, row);
    s.put_str_clipped(x, top, w, &title, text(INK, PANEL).bold());
    s.put_str_clipped(x, top + 1, w, &subtitle, text(MUTED, PANEL));

    let gap = usize::from(bottom - top >= 12);
    let actions_h = match &app.confirm {
        Some(confirm) => 2 + confirm.lines.len() + gap,
        None => match app.buttons().len() {
            0 => 0,
            n => 1 + usize::from(n > 1 && app.buttons().contains(&Button::ShowAll)) * (1 + gap),
        },
    };
    let actions_y = bottom.saturating_sub(actions_h).max(top + 2);
    let mut y = top + 2 + gap;
    let end = actions_y.saturating_sub(gap);
    let room = end.saturating_sub(y);
    let facts = match app.confirm {
        Some(_) => Vec::new(),
        None if app.tab == Tab::Ports => ports(app, row, room, w - 9),
        None => facts(app, row, w - 9),
    };
    let chart_h = match room {
        _ if app.tab == Tab::Ports => 0,
        _ if room >= facts.len() + 4 => (room - facts.len() - 2).min(8),
        _ => 0,
    };
    if chart_h > 0 {
        recent(s, app, row, Area { x, y, w, h: chart_h + 1 });
        y += chart_h + 2;
    }
    for (label, value) in facts {
        if y >= end {
            break;
        }
        s.put_str(x, y, &label, text(MUTED, PANEL));
        s.put_str_clipped(x + 9, y, w - 9, &value, text(INK, PANEL));
        y += 1;
    }

    match &app.confirm {
        Some(confirm) => question(s, confirm, x, actions_y, w, gap),
        None => buttons(s, app, row, x, actions_y, w, gap),
    }
}

fn headings(app: &App, row: &Row) -> (String, String) {
    if matches!(row.id, RowId::Interface(_)) {
        return (row.name.clone(), row.devices.join(", "));
    }
    if row.system && row.pids.len() > 1 {
        let about = format!("{} processes that run your {DEVICE}", row.pids.len());
        return (row.name.clone(), about);
    }
    let mut about = match row.pids[..] {
        [pid] if matches!(row.id, RowId::Pid(_)) => format!("Process {pid}"),
        [_] => "1 process".to_owned(),
        _ => format!("{} processes", row.pids.len()),
    };
    if let Some(p) = app.main_process(row) {
        if app.is_paused(row) {
            about.push_str(" · paused");
        } else if p.start_time_secs > 0 {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let age = fmt_duration(now.saturating_sub(p.start_time_secs));
            about.push_str(&format!(" · open for {age}"));
        }
        if !p.is_mine {
            about.push_str(&format!(" · {}", p.user));
        }
    }
    (crate::format::printable(&row.name), about)
}

fn recent(s: &mut Screen, app: &App, row: &Row, area: Area) {
    let samples = app.history.row(&row.id, app.tab);
    let shown = &samples[samples.len().saturating_sub(area.w)..];
    let peak = shown.iter().copied().fold(0., f32::max);
    let rate = |v: f32| format!("{}/s", fmt_size(v as f64));
    let now = samples.last().copied().unwrap_or(0.);
    let total = app.snapshot.memory.total_bytes.max(1) as f32;
    let hot = app.needs_attention(row);
    let (label, value, top, ceiling) = match (app.tab, &row.id) {
        (_, RowId::Interface(_)) => ("Traffic", rate(now), rate(peak), peak.max(10_240.)),
        (Tab::Memory, _) => {
            let value = row.mem.map_or("–".into(), |v| fmt_size(v as f64));
            ("Memory", value, fmt_size(peak as f64), (peak * 1.25).min(total))
        }
        (Tab::Disk, _) => {
            let value = app.measured(row.disk).map_or("–".into(), |v| rate(v as f32));
            ("Disk", value, rate(peak), peak.max(10_240.))
        }
        _ => {
            let ceiling = [10., 25., 50.].into_iter().find(|c| peak <= *c);
            let value = app.measured(row.cpu).map_or("–".into(), fmt_share);
            ("CPU", value, fmt_share(peak), ceiling.unwrap_or(100.))
        }
    };
    let ink = if hot { HOT } else { ACCENT };
    s.put_str(area.x, area.y, label, text(MUTED, PANEL));
    let end = s.put_str(area.x + 9, area.y, &value, text(ink, PANEL).bold());
    let secs = (shown.len() as u64 * app.interval_ms).div_ceil(1000);
    let span = match secs {
        0..=99 => format!("last {secs}s"),
        _ => format!("last {}m", secs.div_ceil(60)),
    };
    let note = format!("peak {top} · {span}");
    if !shown.is_empty() && end + 2 + text_width(&note) <= area.x + area.w {
        s.put_right(area.x + area.w, area.y, &note, text(MUTED, PANEL));
    }
    let plot = Area {
        y: area.y + 1,
        h: area.h - 1,
        ..area
    };
    chart(s, plot, shown, ceiling, ink, PANEL);
}

fn ports(app: &App, row: &Row, room: usize, w: usize) -> Vec<(String, String)> {
    let mut found: BTreeMap<(bool, u16), (&str, bool)> = BTreeMap::new();
    for p in app.members(row) {
        for port in &p.ports {
            let local = port.local_addr.starts_with("127.") || port.local_addr == "::1";
            let key = (port.proto == PortProto::Udp, port.port);
            let entry = found.entry(key).or_insert((process_name(p), true));
            entry.1 &= local;
        }
    }
    let mut out: Vec<_> = found
        .into_iter()
        .map(|((udp, port), (name, local))| {
            let reach = match local {
                true => format!("only this {DEVICE}"),
                false => "open to network".to_owned(),
            };
            let about = format!(" · {reach}{}", if udp { " · udp" } else { "" });
            let name = truncate_ellipsis(name, w.saturating_sub(text_width(&about)).max(6));
            (port.to_string(), name + &about)
        })
        .collect();
    if out.len() > room {
        let left = out.len() - room.saturating_sub(1);
        out.truncate(room.saturating_sub(1));
        out.push((String::new(), format!("and {left} more")));
    }
    out
}

fn facts(app: &App, row: &Row, w: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut add = |label: &str, value: String| out.push((label.to_owned(), value));
    if matches!(row.id, RowId::Interface(_)) {
        add("Down", format!("{}/s", fmt_size(row.net.0)));
        add("Up", format!("{}/s", fmt_size(row.net.1)));
        return out;
    }
    if let RowId::Development(key) = &row.id
        && let Some(g) = app.snapshot.development.iter().find(|g| g.key == *key)
    {
        if let Some(dir) = &g.folder {
            add("Project", short_home(&crate::format::printable(dir)));
        }
        if let Some(pid) = g.root {
            add("Root PID", pid.to_string());
        }
    }
    let hidden = || match cfg!(windows) {
        _ if app.snapshot.meta.first => "–".to_owned(),
        true => "needs administrator rights".to_owned(),
        false => "needs sudo to see".to_owned(),
    };
    if !matches!(app.tab, Tab::Cpu | Tab::Ports) {
        add("CPU", app.measured(row.cpu).map_or_else(hidden, fmt_share));
    }
    if app.tab != Tab::Memory {
        let size = row.mem.map(|v| fmt_size(v as f64));
        add("Memory", size.unwrap_or_else(hidden));
    }
    if app.tab != Tab::Disk {
        let rate = app.measured(row.disk).map(|v| match v {
            v if v < 1024. => "quiet".to_owned(),
            v => format!("{}/s", fmt_size(v)),
        });
        add("Disk", rate.unwrap_or_else(hidden));
    }
    if !row.ports.is_empty() {
        add("Ports", list_ports(&row.ports, w));
    }
    if matches!(row.id, RowId::Development(_)) {
        let pids = row.pids.iter().map(u32::to_string).collect::<Vec<_>>();
        add("PIDs", truncate_ellipsis(&pids.join(", "), w));
        return out;
    }
    if row.system && row.pids.len() > 1 {
        return out;
    }
    if let Some(p) = app.main_process(row) {
        let detail = app.detail.as_ref().filter(|d| d.pid == p.pid);
        let folder = node_project(p)
            .map(str::to_owned)
            .or_else(|| bundle_folder(&p.exe_path))
            .or_else(|| detail.and_then(|d| d.cwd.clone()));
        if let Some(folder) = folder.filter(|f| f != "/") {
            add("Folder", short_home(&folder));
        }
        let command = if p.cmdline.is_empty() { &p.exe_path } else { &p.cmdline };
        if !command.is_empty() {
            add("Command", short_home(command));
        }
    }
    out
}

fn bundle_folder(exe: &str) -> Option<String> {
    let bundle = &exe[..exe.find(".app/")?];
    Some(bundle[..bundle.rfind('/')?].to_owned())
}

fn short_home(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if home.len() > 1 => path.replace(&format!("{home}/"), "~/"),
        _ => path.to_owned(),
    }
}

fn buttons(s: &mut Screen, app: &App, row: &Row, x: usize, y: usize, w: usize, gap: usize) {
    let mut next = x;
    for (i, &item) in app.buttons().iter().enumerate() {
        let focused = app.focus == Some(i);
        if item != Button::ShowAll {
            next = button(s, next, y, item.label(), focused, Hit::Button(i)) + 2;
            continue;
        }
        let y = if i == 0 { y } else { y + 1 + gap };
        let style = if focused {
            text(DARK, ACCENT).bold()
        } else {
            text(INK, PANEL)
        };
        let label = if row.pids.len() == 1 {
            "Show process".into()
        } else {
            format!("Show all {} processes", row.pids.len())
        };
        if focused {
            s.fill(x, y, w, 1, style);
        }
        s.put_str_clipped(x + usize::from(focused), y, w - 3, &label, style);
        s.put_right(x + w - usize::from(focused), y, "›", style);
        s.hit(x, y, w, 1, Hit::Button(i));
    }
}

fn question(s: &mut Screen, confirm: &Confirm, x: usize, mut y: usize, w: usize, gap: usize) {
    s.put_str_clipped(x, y, w, &confirm.title, text(INK, PANEL).bold());
    for line in &confirm.lines {
        y += 1;
        let line = &line[..fit(line, w)];
        s.put_str(x, y, line, text(MUTED, PANEL));
    }
    y += 1 + gap;
    let end = button(s, x, y, confirm.yes, confirm.accept, Hit::Answer(true));
    button(s, end + 2, y, "Cancel", !confirm.accept, Hit::Answer(false));
}
