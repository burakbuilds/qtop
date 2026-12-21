use std::fmt::Write as _;
use std::time::UNIX_EPOCH;

use unicode_width::UnicodeWidthChar;

use crate::model::{PortInfo, PortProto, ProcessDetail, ProcessInfo, Snapshot};

pub fn fmt_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.1}T", b / TB)
    } else if b >= GB {
        format!("{:.1}G", b / GB)
    } else if b >= 100.0 * MB {
        format!("{:.0}M", b / MB)
    } else if b >= MB {
        format!("{:.1}M", b / MB)
    } else if b >= KB {
        format!("{:.0}K", b / KB)
    } else {
        format!("{}B", bytes)
    }
}

pub fn fmt_bytes_gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 100.0 {
        format!("{:.0}G", gb)
    } else {
        format!("{:.1}G", gb)
    }
}

pub fn size_parts(bytes: f64) -> (String, &'static str) {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes.max(0.0) / 1024.0;
    let mut unit = 0;
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let number = if value >= 9.95 || value < 0.05 || unit == 0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    (number, UNITS[unit])
}

pub fn fmt_size(bytes: f64) -> String {
    let (number, unit) = size_parts(bytes);
    format!("{number} {unit}")
}

pub fn fmt_share(pct: f32) -> String {
    match pct {
        p if p >= 0.5 => format!("{:.0}%", p.round()),
        p if p > 0.0 => "<1%".to_string(),
        _ => "0%".to_string(),
    }
}

pub fn fmt_rate(bps: f64) -> String {
    if bps < 1024.0 {
        if bps < 1.0 {
            "0".to_string()
        } else {
            format!("{:.0}B/s", bps)
        }
    } else if bps < 1024.0 * 1024.0 {
        format!("{:.0}K/s", bps / 1024.0)
    } else if bps < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1}M/s", bps / (1024.0 * 1024.0))
    } else {
        format!("{:.2}G/s", bps / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn fmt_rate_compact(bps: f64) -> String {
    if bps < 1024.0 {
        "-".to_string()
    } else if bps < 1024.0 * 1024.0 {
        format!("{:.0}K", bps / 1024.0)
    } else if bps < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1}M", bps / (1024.0 * 1024.0))
    } else {
        format!("{:.1}G", bps / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn fmt_pct(pct: f32) -> String {
    if pct >= 99.95 {
        format!("{:.0}%", pct)
    } else if pct >= 0.05 {
        format!("{:.1}%", pct)
    } else {
        "0.0%".to_string()
    }
}

pub fn fmt_duration(secs: u64) -> String {
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;
    if days > 0 {
        format!("{}d {}h", days, hours)
    } else if hours > 0 {
        format!("{}h {:02}m", hours, mins)
    } else if mins > 0 {
        format!("{}m {:02}s", mins, s)
    } else {
        format!("{}s", s)
    }
}

/// Port numbers for people: `3000, 8080, 5353 udp`, or `3000 +2` when space runs out.
pub fn list_ports(ports: &[PortInfo], max_w: usize) -> String {
    let mut unique: Vec<_> = ports
        .iter()
        .map(|p| (p.proto == PortProto::Udp, p.port))
        .collect();
    unique.sort_unstable();
    unique.dedup();
    let mut list = String::new();
    let mut best = String::new();
    for (i, (udp, port)) in unique.iter().enumerate() {
        if i > 0 {
            list.push_str(", ");
        }
        let _ = write!(list, "{port}{}", if *udp { " udp" } else { "" });
        let text = match unique.len() - i - 1 {
            0 => list.clone(),
            left => format!("{list} +{left}"),
        };
        if i == 0 || text.len() <= max_w {
            best = text;
        }
    }
    truncate_ellipsis(&best, max_w)
}

pub fn fmt_ports(ports: &[PortInfo], max_shown: usize) -> String {
    if ports.is_empty() {
        return String::new();
    }
    let mut unique: Vec<(PortProto, u16)> = Vec::with_capacity(ports.len());
    for p in ports {
        let key = (p.proto, p.port);
        if !unique.contains(&key) {
            unique.push(key);
        }
    }
    let mut out = String::new();
    let count = unique.len().min(max_shown);
    for (i, &(proto, port)) in unique.iter().take(count).enumerate() {
        if i > 0 {
            out.push(',');
        }
        match proto {
            PortProto::Tcp => {
                let _ = write!(out, ":{}", port);
            }
            PortProto::Udp => {
                let _ = write!(out, "u:{}", port);
            }
        }
    }
    if unique.len() > max_shown {
        let _ = write!(out, "+{}", unique.len() - max_shown);
    }
    out
}

pub fn derive_group_name(name: &str, exe_path: &str) -> String {
    if let Some(app_name) = extract_macos_app_bundle(exe_path) {
        return app_name.to_string();
    }

    let trimmed = name.trim();
    for suffix in [
        " Helper (Renderer)",
        " Helper (GPU)",
        " Helper (Plugin)",
        " Helper (Alerts)",
        " Helper",
        " Networking",
        " WebContent",
        " Graphics and Media",
        ".exe",
        ".EXE",
    ] {
        if let Some(base) = trimmed.strip_suffix(suffix)
            && !base.is_empty() {
                return base.to_string();
            }
    }

    if trimmed.is_empty() {
        if let Some(base) = exe_path.rsplit(['/', '\\']).next()
            && !base.is_empty() {
                return base.to_string();
            }
        return "unknown".to_string();
    }

    trimmed.to_string()
}

/// Whether macOS itself, rather than something a person opened, lives here.
pub fn is_system_path(exe: &str) -> bool {
    // Parts of the system that get security updates live on a volume of their own.
    let exe = ["OS", "App"]
        .iter()
        .find_map(|part| exe.strip_prefix(&format!("/System/Volumes/Preboot/Cryptexes/{part}")))
        .unwrap_or(exe);
    [
        "/System/Library/",
        "/Library/Apple/",
        "/Library/Developer/PrivateFrameworks/",
        "/usr/libexec/",
        "/usr/sbin/",
        "/usr/lib/",
        "/sbin/",
    ]
    .iter()
    .any(|dir| exe.starts_with(dir))
        && !exe.contains("/Finder.app/")
}

fn extract_macos_app_bundle(path: &str) -> Option<&str> {
    let idx = path.find(".app/")?;
    let prefix = &path[..idx];
    let start = prefix.rfind('/').map(|i| i + 1).unwrap_or(0);
    let candidate = &prefix[start..];
    if candidate.is_empty() {
        None
    } else {
        Some(candidate)
    }
}

#[cfg(any(target_os = "macos", test))]
pub fn looks_like_version(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed.contains('.')
        && trimmed.chars().all(|c| c.is_ascii_digit() || c == '.')
}

#[allow(dead_code)]
pub fn summarize_command(name: &str, exe_path: &str, cmdline: &str) -> String {
    let tokens: Vec<String> = cmdline.split_whitespace().map(str::to_string).collect();
    summarize_command_argv(name, exe_path, &tokens)
}

pub fn summarize_command_argv(name: &str, exe_path: &str, argv: &[String]) -> String {
    if argv.is_empty() {
        return if !exe_path.is_empty() {
            exe_path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(name)
                .to_string()
        } else {
            name.to_string()
        };
    }

    let first = argv[0].as_str();
    let bin = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let rest = &argv[1..];

    if rest.is_empty() {
        if let Some(app) = extract_macos_app_bundle(first) {
            if app != bin && !bin.starts_with(app) {
                return format!("{} ({})", app, bin);
            }
            return bin.to_string();
        }
        return bin.to_string();
    }

    let is_runtime = matches!(
        bin,
        "node"
            | "bun"
            | "deno"
            | "python"
            | "python3"
            | "ruby"
            | "java"
            | "go"
            | "cargo"
            | "pnpm"
            | "npm"
            | "npx"
            | "uv"
            | "tsx"
            | "bash"
            | "zsh"
            | "sh"
    ) || bin.starts_with("python3.");

    if is_runtime {
        let mut interesting = Vec::new();
        for tok in rest {
            let t = tok.as_str();
            if t.starts_with("--inspect") || t == "-e" || t == "-c" || t == "-m" {
                interesting.push(t.to_string());
                continue;
            }
            if t.starts_with('-') {
                continue;
            }
            interesting.push(shorten_path_token(t));
            if interesting.len() >= 3 {
                break;
            }
        }
        if !interesting.is_empty() {
            return format!("{} {}", bin, interesting.join(" "));
        }
    }

    let mut clean_parts = Vec::with_capacity(4);
    clean_parts.push(bin.to_string());
    for tok in rest.iter().take(6) {
        let t = tok.as_str();
        if t.starts_with("--type=") {
            clean_parts.push(t.to_string());
        } else if !t.starts_with("--user-data-dir")
            && !t.starts_with("--field-trial")
            && !t.starts_with("--enable-features")
            && !t.starts_with("--disable-features")
            && !t.starts_with("--shared-files")
            && !t.starts_with("--seatbelt")
            && !t.starts_with("--lang=")
        {
            clean_parts.push(shorten_path_token(t));
            if clean_parts.len() >= 4 {
                break;
            }
        }
    }
    clean_parts.join(" ")
}

fn shorten_path_token(tok: &str) -> String {
    if tok.len() <= 28 || (!tok.contains('/') && !tok.contains('\\')) {
        return tok.to_string();
    }
    let parts: Vec<&str> = tok.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        parts.last().copied().unwrap_or(tok).to_string()
    }
}

pub fn truncate_ellipsis(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if text_width(s) <= max_cols {
        return s.to_string();
    }
    format!("{}…", &s[..fit(s, max_cols - 1)])
}

pub fn char_width(ch: char) -> usize {
    if ch.is_ascii() {
        1
    } else {
        ch.width().unwrap_or(1)
    }
}

pub fn text_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

pub fn fit(s: &str, cols: usize) -> usize {
    let mut used = 0;
    s.char_indices()
        .find(|&(_, ch)| {
            used += char_width(ch);
            used > cols
        })
        .map_or(s.len(), |(i, _)| i)
}

/// Make process-supplied text safe to print. Escape sequences could otherwise
/// drive the terminal, and direction overrides could disguise a name.
pub fn printable(s: &str) -> String {
    s.chars()
        .map(|ch| match ch {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .collect()
}

pub fn parse_size_bytes(input: &str) -> Option<u64> {
    let s = input.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let (num_part, mult): (&str, f64) = if let Some(n) = s.strip_suffix("tb").or_else(|| s.strip_suffix('t')) {
        (n, 1024.0 * 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (n, 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        (n, 1024.0 * 1024.0)
    } else if let Some(n) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        (n, 1024.0)
    } else if let Some(n) = s.strip_suffix('b') {
        (n, 1.0)
    } else {
        (s.as_str(), 1024.0 * 1024.0)
    };
    let val: f64 = num_part.trim().parse().ok()?;
    let bytes = val * mult;
    // Reject out-of-range values instead of silently saturating the cast.
    (0.0..u64::MAX as f64)
        .contains(&bytes)
        .then_some(bytes as u64)
}

fn json_escape(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_opt_f32(out: &mut String, v: Option<f32>) {
    match v {
        Some(x) if x.is_finite() => {
            let _ = write!(out, "{:.3}", x);
        }
        _ => out.push_str("null"),
    }
}

fn json_opt_u64(out: &mut String, v: Option<u64>) {
    match v {
        Some(x) => {
            let _ = write!(out, "{}", x);
        }
        None => out.push_str("null"),
    }
}

fn json_opt_u32(out: &mut String, v: Option<u32>) {
    match v {
        Some(x) => {
            let _ = write!(out, "{}", x);
        }
        None => out.push_str("null"),
    }
}

pub fn snapshot_to_json(snap: &Snapshot, process_limit: Option<usize>) -> String {
    let mut out = String::with_capacity(8192);
    let ts = snap
        .timestamp
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    out.push('{');
    let _ = write!(out, "\"timestamp\":{},", ts);

    out.push_str("\"host\":{");
    out.push_str("\"hostname\":");
    json_escape(&mut out, &snap.host.hostname);
    out.push_str(",\"os\":");
    json_escape(&mut out, &snap.host.os_name);
    out.push_str(",\"os_version\":");
    json_escape(&mut out, &snap.host.os_version);
    out.push_str(",\"cpu_brand\":");
    json_escape(&mut out, &snap.host.cpu_brand);
    out.push_str(",\"user\":");
    json_escape(&mut out, &snap.host.current_user);
    let _ = write!(
        out,
        ",\"uptime_secs\":{},\"logical_cores\":{},\"physical_cores\":{}}},",
        snap.host.uptime_secs, snap.host.logical_cores, snap.host.physical_cores
    );

    let _ = write!(
        out,
        "\"cpu\":{{\"total_pct\":{:.2},\"user_pct\":{:.2},\"sys_pct\":{:.2},\"idle_pct\":{:.2},\"load_avg\":[{:.2},{:.2},{:.2}],\"clusters\":[",
        snap.cpu.total_pct,
        snap.cpu.user_pct,
        snap.cpu.sys_pct,
        snap.cpu.idle_pct,
        snap.cpu.load_avg[0],
        snap.cpu.load_avg[1],
        snap.cpu.load_avg[2]
    );
    for (i, c) in snap.cpu.clusters.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        json_escape(&mut out, &c.name);
        out.push_str(",\"label\":");
        json_escape(&mut out, &c.short_label);
        let _ = write!(out, ",\"cores\":{},\"usage_pct\":{:.2}}}", c.core_count, c.usage_pct);
    }
    out.push_str("],\"cores\":[");
    for (i, c) in snap.cpu.cores.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{:.1}", c.usage_pct);
    }
    out.push_str("]},");

    let _ = write!(
        out,
        "\"memory\":{{\"total_bytes\":{},\"used_bytes\":{},\"available_bytes\":{},\"active_bytes\":{},\"wired_bytes\":{},\"cached_bytes\":{},\"compressed_bytes\":{},\"swap_total_bytes\":{},\"swap_used_bytes\":{},\"pressure\":\"{}\"}},",
        snap.memory.total_bytes,
        snap.memory.used_bytes,
        snap.memory.available_bytes,
        snap.memory.active_bytes,
        snap.memory.wired_bytes,
        snap.memory.cached_bytes,
        snap.memory.compressed_bytes,
        snap.memory.swap_total_bytes,
        snap.memory.swap_used_bytes,
        snap.memory.pressure.as_str()
    );

    let _ = write!(
        out,
        "\"disk\":{{\"read_bps\":{:.1},\"write_bps\":{:.1},\"total_read_bytes\":{},\"total_write_bytes\":{}}},",
        snap.disk.read_bytes_per_sec,
        snap.disk.write_bytes_per_sec,
        snap.disk.total_read_bytes,
        snap.disk.total_write_bytes
    );

    let _ = write!(
        out,
        "\"net\":{{\"rx_bps\":{:.1},\"tx_bps\":{:.1},\"total_rx_bytes\":{},\"total_tx_bytes\":{},\"interfaces\":[",
        snap.net.rx_bytes_per_sec,
        snap.net.tx_bytes_per_sec,
        snap.net.total_rx_bytes,
        snap.net.total_tx_bytes
    );
    for (i, iface) in snap.net.interfaces.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        json_escape(&mut out, &iface.name);
        let _ = write!(
            out,
            ",\"rx_bps\":{:.1},\"tx_bps\":{:.1},\"up\":{},\"loopback\":{}}}",
            iface.rx_bytes_per_sec, iface.tx_bytes_per_sec, iface.is_up, iface.is_loopback
        );
    }
    out.push_str("]},");

    out.push_str("\"gpu\":");
    if let Some(gpu) = &snap.hardware.gpu {
        out.push_str("{\"name\":");
        json_escape(&mut out, &gpu.name);
        let _ = write!(out, ",\"util_pct\":{:.2},\"freq_mhz\":", gpu.util_pct);
        json_opt_u32(&mut out, gpu.freq_mhz);
        out.push_str(",\"mem_used_bytes\":");
        json_opt_u64(&mut out, gpu.mem_used_bytes);
        out.push_str(",\"mem_total_bytes\":");
        json_opt_u64(&mut out, gpu.mem_total_bytes);
        out.push_str(",\"temp_c\":");
        json_opt_f32(&mut out, gpu.temp_c);
        out.push_str(",\"source\":");
        json_escape(&mut out, gpu.source);
        out.push('}');
    } else {
        out.push_str("null");
    }

    out.push_str(",\"power\":");
    if let Some(pwr) = &snap.hardware.power {
        out.push_str("{\"cpu_w\":");
        json_opt_f32(&mut out, pwr.cpu_watts);
        out.push_str(",\"gpu_w\":");
        json_opt_f32(&mut out, pwr.gpu_watts);
        out.push_str(",\"ane_w\":");
        json_opt_f32(&mut out, pwr.ane_watts);
        out.push_str(",\"dram_w\":");
        json_opt_f32(&mut out, pwr.dram_watts);
        out.push_str(",\"total_w\":");
        json_opt_f32(&mut out, pwr.total_watts);
        out.push_str(",\"source\":");
        json_escape(&mut out, pwr.source);
        out.push('}');
    } else {
        out.push_str("null");
    }

    let _ = write!(out, ",\"thermal\":\"{}\",\"battery\":", snap.hardware.thermal.as_str());
    if let Some(bat) = &snap.hardware.battery {
        let _ = write!(
            out,
            "{{\"pct\":{:.1},\"charging\":{},\"on_ac\":{}}}",
            bat.pct, bat.is_charging, bat.on_ac
        );
    } else {
        out.push_str("null");
    }

    let _ = write!(
        out,
        ",\"meta\":{{\"sample_us\":{},\"self_pid\":{},\"self_rss_bytes\":{},\"self_cpu_pct\":{:.2},\"total_processes\":{},\"total_threads\":{},\"running_processes\":{},\"port_scan_fresh\":{}}},",
        snap.meta.sample_duration_us,
        snap.meta.self_pid,
        snap.meta.self_rss_bytes,
        snap.meta.self_cpu_pct,
        snap.meta.total_processes,
        snap.meta.total_threads,
        snap.meta.running_processes,
        snap.meta.port_scan_fresh
    );

    out.push_str("\"processes\":[");
    let limit = process_limit.unwrap_or(snap.processes.len());
    for (i, p) in snap.processes.iter().take(limit).enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_proc_json(&mut out, p);
    }
    out.push_str("]}");
    out
}

fn write_proc_json(out: &mut String, p: &ProcessInfo) {
    let _ = write!(out, "{{\"pid\":{},\"ppid\":{},\"uid\":{},\"user\":", p.pid, p.ppid, p.uid);
    json_escape(out, &p.user);
    out.push_str(",\"name\":");
    json_escape(out, &p.name);
    out.push_str(",\"group\":");
    json_escape(out, &p.group);
    out.push_str(",\"cmd_summary\":");
    json_escape(out, &p.cmd_summary);
    out.push_str(",\"state\":");
    json_escape(out, p.state.as_str());
    if p.restricted {
        out.push_str(",\"restricted\":true,\"cpu_pct\":null,\"mem_bytes\":null,\"mem_is_footprint\":false,\"rss_bytes\":null,\"disk_read_bps\":null,\"disk_write_bps\":null,\"threads\":null");
    } else {
        let _ = write!(
            out,
            ",\"restricted\":false,\"cpu_pct\":{:.2},\"mem_bytes\":{},\"mem_is_footprint\":{},\"rss_bytes\":{},\"disk_read_bps\":{:.1},\"disk_write_bps\":{:.1},\"threads\":{}",
            p.cpu_pct,
            p.mem_bytes,
            p.mem_is_footprint,
            p.rss_bytes,
            p.disk_read_bps,
            p.disk_write_bps,
            p.threads
        );
    }
    out.push_str(",\"ports\":[");
    for (i, port) in p.ports.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"port\":{},\"proto\":\"{}\"}}", port.port, port.proto.as_str());
    }
    out.push_str("]}");
}

pub fn detail_to_text(d: &ProcessDetail) -> String {
    let usage = if d.restricted {
        "usage needs elevated access".to_string()
    } else {
        format!(
            "mem {} · cpu {}",
            fmt_bytes(d.mem_footprint_bytes.max(d.mem_rss_bytes)),
            fmt_pct(d.cpu_pct)
        )
    };
    let known = |n: Option<u32>| n.map_or("unknown".to_string(), |n| n.to_string());
    let ports: Vec<String> = d
        .ports
        .iter()
        .map(|p| format!("{} {}:{}", p.proto.as_str(), p.local_addr, p.port))
        .collect();
    let parents: Vec<String> = d
        .parent_chain
        .iter()
        .map(|(pid, name)| format!("{name}({pid})"))
        .collect();
    let or_none = |list: Vec<String>, sep: &str| match list.is_empty() {
        true => "none".to_string(),
        false => list.join(sep),
    };
    [
        format!("PID {} ({}) — {} · {usage}", d.pid, d.name, d.user),
        format!("  group : {}", d.group),
        format!(
            "  state : {}  threads: {}  fds: {}",
            d.state.as_str(),
            known((!d.restricted).then_some(d.threads)),
            known(d.open_fds)
        ),
        format!("  cwd   : {}", d.cwd.as_deref().unwrap_or("(unavailable)")),
        format!("  exe   : {}", d.exe_path),
        format!("  cmd   : {}", d.cmdline),
        format!("  ports : {}", or_none(ports, ", ")),
        format!("  tree  : {}", or_none(parents, " ← ")),
    ]
    .map(|line| printable(&line))
    .join("\n")
}

pub fn snapshot_to_dump_text(snap: &Snapshot, top_n: usize) -> String {
    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "qtop dump · {} ({} {}) · {} · up {} · sample {:.2}ms · self {} ({})",
        snap.host.hostname,
        snap.host.os_name,
        snap.host.os_version,
        snap.host.cpu_brand,
        fmt_duration(snap.host.uptime_secs),
        snap.meta.sample_duration_us as f64 / 1000.0,
        fmt_bytes(snap.meta.self_rss_bytes),
        fmt_pct(snap.meta.self_cpu_pct)
    );

    let mut cluster_str = String::new();
    for c in &snap.cpu.clusters {
        let _ = write!(cluster_str, " {}:{}", c.short_label, fmt_pct(c.usage_pct));
    }
    let _ = writeln!(
        out,
        "CPU  : {:>5} (usr {:>4} sys {:>4}){} · load {:.2} {:.2} {:.2} · {} procs ({} run, {} thr)",
        fmt_pct(snap.cpu.total_pct),
        fmt_pct(snap.cpu.user_pct),
        fmt_pct(snap.cpu.sys_pct),
        cluster_str,
        snap.cpu.load_avg[0],
        snap.cpu.load_avg[1],
        snap.cpu.load_avg[2],
        snap.meta.total_processes,
        snap.meta.running_processes,
        snap.meta.total_threads
    );

    let _ = writeln!(
        out,
        "MEM  : {} / {} ({}) · active {} · wired {} · cached {} · cmprs {} · swap {}/{} · pressure: {}",
        fmt_bytes_gb(snap.memory.used_bytes),
        fmt_bytes_gb(snap.memory.total_bytes),
        fmt_pct(snap.memory.used_pct()),
        fmt_bytes(snap.memory.active_bytes),
        fmt_bytes(snap.memory.wired_bytes),
        fmt_bytes(snap.memory.cached_bytes),
        fmt_bytes(snap.memory.compressed_bytes),
        fmt_bytes(snap.memory.swap_used_bytes),
        fmt_bytes(snap.memory.swap_total_bytes),
        snap.memory.pressure.as_str()
    );

    let _ = writeln!(
        out,
        "IO   : disk R {} W {} · net ↓ {} ↑ {}",
        fmt_rate(snap.disk.read_bytes_per_sec),
        fmt_rate(snap.disk.write_bytes_per_sec),
        fmt_rate(snap.net.rx_bytes_per_sec),
        fmt_rate(snap.net.tx_bytes_per_sec)
    );

    if let Some(gpu) = &snap.hardware.gpu {
        let _ = write!(out, "GPU  : {} ({}) [{}]", fmt_pct(gpu.util_pct), gpu.name, gpu.source);
        if let Some(f) = gpu.freq_mhz {
            let _ = write!(out, " {}MHz", f);
        }
        if let Some(t) = gpu.temp_c {
            let _ = write!(out, " {:.1}°C", t);
        }
        out.push('\n');
    } else {
        out.push_str("GPU  : unavailable\n");
    }

    if let Some(pwr) = &snap.hardware.power {
        let _ = write!(out, "PWR  :");
        if let Some(w) = pwr.total_watts {
            let _ = write!(out, " total {:.2}W", w);
        }
        if let Some(w) = pwr.cpu_watts {
            let _ = write!(out, " · cpu {:.2}W", w);
        }
        if let Some(w) = pwr.gpu_watts {
            let _ = write!(out, " · gpu {:.2}W", w);
        }
        if let Some(w) = pwr.ane_watts {
            let _ = write!(out, " · ane {:.2}W", w);
        }
        if let Some(w) = pwr.dram_watts {
            let _ = write!(out, " · dram {:.2}W", w);
        }
        let _ = writeln!(out, " · thermal: {} [{}]", snap.hardware.thermal.as_str(), pwr.source);
    } else {
        let _ = writeln!(out, "PWR  : unavailable · thermal: {}", snap.hardware.thermal.as_str());
    }

    if let Some(bat) = &snap.hardware.battery {
        let _ = writeln!(
            out,
            "BAT  : {:.0}% ({})",
            bat.pct,
            if bat.is_charging {
                "charging"
            } else if bat.on_ac {
                "AC"
            } else {
                "battery"
            }
        );
    }

    let port_procs = snap.processes.iter().filter(|p| !p.ports.is_empty()).count();
    let _ = writeln!(out, "PORTS: {} listening processes", port_procs);

    out.push_str("\n  PID  GROUP                  CPU%     MEM   DISK     PORTS           CMD\n");
    for p in snap.processes.iter().take(top_n) {
        let [cpu, mem, disk] = if p.restricted {
            ["–", "–", "–"].map(String::from)
        } else {
            [
                fmt_pct(p.cpu_pct),
                fmt_bytes(p.mem_bytes),
                fmt_rate_compact(p.disk_read_bps + p.disk_write_bps),
            ]
        };
        let group = truncate_ellipsis(&printable(&p.group), 20);
        let _ = writeln!(
            out,
            "{:>5}  {}{} {:>6} {:>7} {:>6}  {:<14}  {}",
            p.pid,
            group,
            " ".repeat(20 - text_width(&group)),
            cpu,
            mem,
            disk,
            truncate_ellipsis(&fmt_ports(&p.ports, 3), 14),
            truncate_ellipsis(&printable(&p.cmd_summary), 48)
        );
    }

    out
}

pub fn development_output(
    snap: &Snapshot,
    rows: &[crate::view::Row],
    mode: crate::view::ViewMode,
    json: bool,
) -> String {
    let kind = if mode == crate::view::ViewMode::Agents {
        "agents"
    } else {
        "projects"
    };
    let mut out = String::new();
    if json {
        let _ = write!(out, "{{\"{kind}\":[");
    } else {
        let _ = write!(
            out,
            "   CPU    MEMORY       DISK/S    PROCS   {} / PIDS",
            kind.to_uppercase()
        );
    }
    for (i, row) in rows.iter().enumerate() {
        let crate::view::RowId::Development(key) = &row.id else {
            unreachable!()
        };
        let group = snap.development.iter().find(|g| g.key == *key).unwrap();
        if json {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            json_escape(&mut out, &row.name);
            out.push_str(",\"folder\":");
            if let Some(folder) = &group.folder {
                json_escape(&mut out, folder);
            } else {
                out.push_str("null");
            }
            out.push_str(",\"root_pid\":");
            json_opt_u32(&mut out, group.root);
            out.push_str(",\"cpu_pct\":");
            json_opt_f32(&mut out, row.cpu);
            out.push_str(",\"mem_bytes\":");
            json_opt_u64(&mut out, row.mem);
            let _ = write!(
                out,
                ",\"disk_bps\":{:.1},\"pids\":{:?},\"ports\":[",
                row.disk.unwrap_or_default(),
                row.pids
            );
            for (i, port) in row.ports.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    "{{\"port\":{},\"proto\":\"{}\"}}",
                    port.port,
                    port.proto.as_str()
                );
            }
            out.push_str("]}");
        } else {
            let _ = write!(
                out,
                "\n{:>6}  {:>8}  {:>11}  {:>7}   {}  {:?}",
                fmt_pct(row.cpu.unwrap_or_default()),
                fmt_bytes(row.mem.unwrap_or_default()),
                fmt_rate_compact(row.disk.unwrap_or_default()),
                row.pids.len(),
                printable(&row.name),
                row.pids
            );
        }
    }
    if json {
        out.push_str("]}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_size_bytes() {
        assert_eq!(parse_size_bytes("500m"), Some(500 * 1024 * 1024));
        assert_eq!(parse_size_bytes("1.5G"), Some((1.5 * 1024.0 * 1024.0 * 1024.0) as u64));
        assert_eq!(parse_size_bytes("256kb"), Some(256 * 1024));
        assert_eq!(parse_size_bytes("100"), Some(100 * 1024 * 1024));
        assert_eq!(parse_size_bytes(""), None);
    }

    #[test]
    fn sizes_and_shares_read_naturally() {
        let mb = 1024.0 * 1024.0;
        for (bytes, text) in [
            (0.0, "0 KB"),
            (700.0, "1 KB"),
            (410.0 * mb, "410 MB"),
            (1023.0 * mb, "1.0 GB"),
            (3.94 * 1024.0 * mb, "3.9 GB"),
            (11.7 * 1024.0 * mb, "12 GB"),
        ] {
            assert_eq!(fmt_size(bytes), text);
        }
        assert_eq!([0.0, 0.2, 0.5, 61.7].map(fmt_share), ["0%", "<1%", "1%", "62%"]);
    }

    #[test]
    fn test_derive_group_name() {
        assert_eq!(
            derive_group_name(
                "Google Chrome Helper (Renderer)",
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper"
            ),
            "Google Chrome"
        );
        assert_eq!(derive_group_name("Cursor Helper (GPU)", ""), "Cursor");
        assert_eq!(derive_group_name("node", "/opt/homebrew/bin/node"), "node");
    }

    #[test]
    fn test_summarize_command() {
        let s = summarize_command(
            "node",
            "/opt/homebrew/bin/node",
            "/opt/homebrew/bin/node /Users/alice/Code/myapp/node_modules/.bin/next dev -p 3000",
        );
        assert!(s.contains("node"));
        assert!(s.contains("next"));
        assert!(s.contains("dev"));

        let chrome = summarize_command_argv(
            "Google Chrome Helper (Renderer)",
            "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper",
            &[
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper".to_string(),
                "--type=renderer".to_string(),
                "--lang=en-US".to_string(),
            ],
        );
        assert_eq!(chrome, "Google Chrome Helper --type=renderer");
    }

    #[test]
    fn text_is_measured_in_terminal_columns() {
        assert_eq!(truncate_ellipsis("日本語", 6), "日本語");
        assert_eq!(truncate_ellipsis("日本語", 5), "日本…");
        assert_eq!(truncate_ellipsis("日本語", 4), "日…");
        assert_eq!(truncate_ellipsis("s\u{327}ifre", 5), "s\u{327}ifre");
        assert_eq!(truncate_ellipsis("abc", 1), "…");
        assert_eq!(text_width("▸ ● – … ·"), 9);
    }

    #[test]
    fn printed_text_cannot_carry_terminal_controls() {
        assert_eq!(printable("a\x1b[31m\u{9b}b\nc\u{202e}d"), "a [31m b c d");
        let mut json = String::new();
        json_escape(&mut json, "\x1b\u{9b}\x7fé");
        assert_eq!(json, r#""\u001b\u009b\u007fé""#);
    }

    #[test]
    fn port_lists_stay_whole_and_count_what_is_left_out() {
        let port = |port, proto| PortInfo { port, proto, local_addr: "::".into() };
        let ports = [
            port(5353, PortProto::Udp),
            port(3000, PortProto::Tcp),
            port(3000, PortProto::Tcp),
            port(8080, PortProto::Tcp),
        ];
        assert_eq!(list_ports(&ports, 40), "3000, 8080, 5353 udp");
        assert_eq!(list_ports(&ports, 13), "3000, 8080 +1");
        assert_eq!(list_ports(&ports, 12), "3000 +2");
        assert_eq!(list_ports(&ports, 2), "3…");
        assert_eq!(list_ports(&[], 20), "");
    }

    #[test]
    fn system_paths_do_not_include_apps() {
        assert!(is_system_path("/usr/libexec/rapportd"));
        assert!(is_system_path("/System/Volumes/Preboot/Cryptexes/App/usr/libexec/helper"));
        for app in [
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari",
            "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder",
            "/Applications/Notes.app/Contents/MacOS/Notes",
            "",
        ] {
            assert!(!is_system_path(app), "{app}");
        }
    }

    #[test]
    fn test_fmt_ports_dedup() {
        let ports = vec![
            PortInfo { port: 5000, proto: PortProto::Tcp, local_addr: "0.0.0.0".into() },
            PortInfo { port: 5000, proto: PortProto::Tcp, local_addr: "::".into() },
            PortInfo { port: 5353, proto: PortProto::Udp, local_addr: "0.0.0.0".into() },
        ];
        assert_eq!(fmt_ports(&ports, 4), ":5000,u:5353");
        assert!(looks_like_version("2.1.346"));
        assert!(!looks_like_version("claude"));
    }
}
