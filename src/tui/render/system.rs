use super::*;
use crate::format::{fmt_duration, fmt_share, fmt_size};
use crate::model::ThermalState;

pub(super) fn draw(s: &mut Screen, app: &App, offset: usize) -> usize {
    let snap = &app.snapshot;
    let (host, mem, cpu) = (&snap.host, &snap.memory, &snap.cpu);
    let size = |v: u64| fmt_size(v as f64);
    let rate = |v: f64| format!("{}/s", fmt_size(v));
    let mut lines = vec![
        ("Name", host.hostname.clone()),
        ("System", format!("{} {}", host.os_name, host.os_version)),
        ("Processor", format!("{} · {} cores", host.cpu_brand, host.logical_cores)),
        ("Running for", fmt_duration(host.uptime_secs)),
        ("Processes", format!("{} · {} busy", snap.meta.total_processes, snap.meta.running_processes)),
        ("", String::new()),
        (
            "CPU",
            format!(
                "{} · apps {} · system {}",
                fmt_share(cpu.total_pct),
                fmt_share(cpu.user_pct),
                fmt_share(cpu.sys_pct)
            ),
        ),
    ];
    for c in &cpu.clusters {
        lines.push(("", format!("{} {} cores · {}", c.core_count, c.name, fmt_share(c.usage_pct))));
    }
    let cols = ((s.width() - 18) / 14).clamp(1, 8);
    let cores_at = lines.len();
    let core_lines = cpu.cores.len().div_ceil(cols);
    lines.resize(cores_at + core_lines, ("", String::new()));
    if !cfg!(windows) {
        let [a, b, c] = cpu.load_avg;
        lines.push(("Load", format!("{a:.1}  {b:.1}  {c:.1} over 1, 5 and 15 min")));
    }
    lines.extend([
        ("", String::new()),
        ("Memory", format!("{} of {} · {} free", size(mem.used_bytes), size(mem.total_bytes), size(mem.available_bytes))),
        ("", format!("{} cached · {} compressed", size(mem.cached_bytes), size(mem.compressed_bytes))),
        ("Swap", format!("{} of {}", size(mem.swap_used_bytes), size(mem.swap_total_bytes))),
        ("Pressure", mem.pressure.as_str().to_owned()),
        ("", String::new()),
        ("Disk", format!("{} read · {} written", rate(snap.disk.read_bytes_per_sec), rate(snap.disk.write_bytes_per_sec))),
        ("Network", format!("↓ {} · ↑ {}", rate(snap.net.rx_bytes_per_sec), rate(snap.net.tx_bytes_per_sec))),
    ]);
    if let Some(g) = &app.hardware.gpu {
        lines.push(("Graphics", format!("{} · {}", fmt_share(g.util_pct), g.name)));
    }
    if let Some(p) = &app.hardware.power {
        let parts: Vec<String> = [
            ("total", p.total_watts),
            ("CPU", p.cpu_watts),
            ("graphics", p.gpu_watts),
            ("neural", p.ane_watts),
            ("memory", p.dram_watts),
        ]
        .iter()
        .filter_map(|(label, v)| v.map(|v| format!("{v:.1} W {label}")))
        .collect();
        if !parts.is_empty() {
            lines.push(("Power", parts.join(" · ")));
        }
    }
    if app.hardware.thermal != ThermalState::Unknown {
        lines.push(("Heat", app.hardware.thermal.as_str().to_owned()));
    }
    if let Some(b) = &app.hardware.battery {
        let state = match b {
            b if b.is_charging => "charging",
            b if b.on_ac => "plugged in",
            _ => "on battery",
        };
        lines.push(("Battery", format!("{:.0}% · {state}", b.pct)));
    }
    let own = snap.meta.self_rss_bytes;
    lines.push(("qtop", format!("{} CPU · {}", fmt_share(snap.meta.self_cpu_pct), size(own))));

    let margin = app.layout.margin;
    let top = if app.layout.big { 2 } else { 1 };
    let visible = s.height() - top - if app.layout.big { 2 } else { 1 };
    let offset = offset.min(lines.len().saturating_sub(visible));
    let x = margin + 14;
    let w = s.width() - margin - x;
    for (i, (label, value)) in lines.iter().enumerate().skip(offset).take(visible) {
        let y = top + i - offset;
        s.put_str(margin, y, label, text(MUTED, BASE));
        s.put_str_clipped(x, y, w, value, text(INK, BASE));
        if (cores_at..cores_at + core_lines).contains(&i) {
            let first = (i - cores_at) * cols;
            for (j, core) in cpu.cores.iter().skip(first).take(cols).enumerate() {
                let ink = if core.usage_pct >= 90. { HOT } else { ACCENT };
                bar(s, (x + j * 14, y), 7, core.usage_pct, ink, BASE, true);
                let share = fmt_share(core.usage_pct);
                s.put_right(x + j * 14 + 12, y, &share, text(MUTED, BASE));
            }
        }
    }
    let below = lines.len() - (offset + visible).min(lines.len());
    if below > 0 && app.layout.big {
        let y = top + visible;
        s.put_right(s.width() - margin, y, &format!("↓ {below} more"), text(MUTED, BASE));
    }
    offset
}
