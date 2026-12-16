use std::collections::{BTreeSet, HashMap};
use std::ffi::CStr;
use std::fs;
use std::io::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

use crate::format::{derive_group_name, summarize_command};
use crate::model::{
    BatteryMetrics, CoreUsage, CpuMetrics, DiskMetrics, GpuMetrics, HostInfo, MemoryMetrics,
    MemoryPressure, NetMetrics, PortInfo, PortProto, PowerMetrics, ProcessDetail,
    ProcessInfo, ProcessState, SampleMeta, Snapshot, ThermalState,
};
use crate::platform::{
    NetCounter, PlatformBackend, ProcessAction, SampleOptions, net_metrics, share_of_machine,
    stale_pid,
};

struct CachedProcMeta {
    start_ticks: u64,
    exec_id: (u64, u64),
    ppid: u32,
    uid: u32,
    user: String,
    name: String,
    group: String,
    exe_path: String,
    cmdline: String,
    cmd_summary: String,
    ports: Vec<PortInfo>,
}

struct PrevProcCounters {
    start_ticks: u64,
    cpu_ticks: u64,
    disk_read: u64,
    disk_write: u64,
}

pub struct LinuxBackend {
    host_info: HostInfo,
    clk_tck: f64,
    page_size: u64,
    my_uid: u32,
    self_pid: u32,
    boot_epoch: u64,
    prev_cpu_totals: Vec<(u64, u64, u64, u64)>,
    prev_disk_totals: Option<(u64, u64)>,
    prev_net_totals: HashMap<String, (u64, u64)>,
    prev_sample_time: Option<Instant>,
    proc_meta: HashMap<u32, CachedProcMeta>,
    proc_counters: HashMap<u32, PrevProcCounters>,
    uid_cache: HashMap<u32, String>,
    tick_index: u64,
}

impl LinuxBackend {
    pub fn new() -> Self {
        let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        let my_uid = unsafe { libc::getuid() };
        let self_pid = std::process::id();

        let hostname = fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap_or_else(|_| "linux".into())
            .trim()
            .to_string();
        let os_version = read_os_release_pretty().unwrap_or_else(|| {
            fs::read_to_string("/proc/sys/kernel/osrelease")
                .unwrap_or_default()
                .trim()
                .to_string()
        });
        let (cpu_brand, logical_cores) = read_cpuinfo();
        let boot_epoch = read_btime();

        let mut uid_cache = HashMap::new();
        let current_user = lookup_uid(my_uid, &mut uid_cache);

        let host_info = HostInfo {
            hostname,
            os_name: "Linux".to_string(),
            os_version,
            cpu_brand,
            current_user,
            uptime_secs: read_uptime_secs(),
            logical_cores,
            physical_cores: logical_cores,
        };

        Self {
            host_info,
            clk_tck,
            page_size,
            my_uid,
            self_pid,
            boot_epoch,
            prev_cpu_totals: Vec::new(),
            prev_disk_totals: None,
            prev_net_totals: HashMap::new(),
            prev_sample_time: None,
            proc_meta: HashMap::new(),
            proc_counters: HashMap::new(),
            uid_cache,
            tick_index: 0,
        }
    }

    fn sample_cpu(&mut self) -> CpuMetrics {
        let content = fs::read_to_string("/proc/stat").unwrap_or_default();
        let mut parsed: Vec<(u64, u64, u64, u64)> = Vec::new();

        for line in content.lines() {
            if !line.starts_with("cpu") {
                continue;
            }
            let mut parts = line.split_whitespace();
            let label = parts.next().unwrap_or("");
            if label != "cpu" && !label[3..].chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let vals: Vec<u64> = parts.filter_map(|s| s.parse::<u64>().ok()).collect();
            if vals.len() < 4 {
                continue;
            }
            let user = vals[0] + vals[1];
            let sys = vals[2] + vals.get(5).copied().unwrap_or(0) + vals.get(6).copied().unwrap_or(0);
            let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
            // Guest time (columns 9 and 10) is already part of user and nice.
            let total: u64 = vals.iter().take(8).sum();
            parsed.push((user, sys, idle, total));
        }

        let mut total_pct = 0.0;
        let mut user_pct = 0.0;
        let mut sys_pct = 0.0;
        let mut idle_pct = 100.0;
        let mut cores = Vec::new();

        for (idx, &(u, s, id, tot)) in parsed.iter().enumerate() {
            let (up, sp, idp, pct) = if let Some(&(pu, ps, pid, ptot)) = self.prev_cpu_totals.get(idx) {
                let dt = tot.saturating_sub(ptot);
                if dt > 0 {
                    let du = u.saturating_sub(pu) as f64;
                    let ds = s.saturating_sub(ps) as f64;
                    let did = id.saturating_sub(pid) as f64;
                    let dtf = dt as f64;
                    let u_p = (du / dtf * 100.0) as f32;
                    let s_p = (ds / dtf * 100.0) as f32;
                    let i_p = (did / dtf * 100.0) as f32;
                    (u_p, s_p, i_p, ((dtf - did).max(0.0) / dtf * 100.0) as f32)
                } else {
                    (0.0, 0.0, 100.0, 0.0)
                }
            } else {
                (0.0, 0.0, 100.0, 0.0)
            };

            if idx == 0 {
                user_pct = up;
                sys_pct = sp;
                idle_pct = idp;
                total_pct = pct;
            } else {
                cores.push(CoreUsage {
                    index: (idx - 1) as u32,
                    usage_pct: pct,
                    user_pct: up,
                    sys_pct: sp,
                });
            }
        }
        self.prev_cpu_totals = parsed;

        let load_avg = read_loadavg();
        CpuMetrics {
            total_pct,
            user_pct,
            sys_pct,
            idle_pct,
            load_avg,
            cores,
            clusters: Vec::new(),
        }
    }

    fn sample_memory(&self) -> MemoryMetrics {
        let content = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let mut map: HashMap<&str, u64> = HashMap::new();
        for line in content.lines() {
            if let Some((k, rest)) = line.split_once(':') {
                if let Some(num) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                    map.insert(k.trim(), num.saturating_mul(1024));
                }
            }
        }
        let total = map.get("MemTotal").copied().unwrap_or(0);
        let avail = map
            .get("MemAvailable")
            .copied()
            .unwrap_or_else(|| map.get("MemFree").copied().unwrap_or(0));
        let used = total.saturating_sub(avail);
        let active = map.get("Active").copied().unwrap_or(0);
        let wired = map.get("Slab").copied().unwrap_or(0);
        let cached = map.get("Cached").copied().unwrap_or(0)
            + map.get("Buffers").copied().unwrap_or(0)
            + map.get("SReclaimable").copied().unwrap_or(0);
        let swap_total = map.get("SwapTotal").copied().unwrap_or(0);
        let swap_free = map.get("SwapFree").copied().unwrap_or(0);
        let swap_used = swap_total.saturating_sub(swap_free);

        let pressure = read_psi_memory_pressure().unwrap_or_else(|| {
            let pct = if total > 0 { used as f64 / total as f64 } else { 0.0 };
            if pct >= 0.90 {
                MemoryPressure::Critical
            } else if pct >= 0.80 {
                MemoryPressure::Warning
            } else {
                MemoryPressure::Normal
            }
        });

        MemoryMetrics {
            total_bytes: total,
            used_bytes: used,
            available_bytes: avail,
            active_bytes: active,
            wired_bytes: wired,
            cached_bytes: cached,
            compressed_bytes: map.get("Zswap").copied().unwrap_or(0),
            swap_total_bytes: swap_total,
            swap_used_bytes: swap_used,
            pressure,
        }
    }

    fn sample_disk(&mut self, dt: f64) -> DiskMetrics {
        let content = fs::read_to_string("/proc/diskstats").unwrap_or_default();
        let mut tot_r = 0u64;
        let mut tot_w = 0u64;
        for line in content.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 10 {
                continue;
            }
            let name = parts[2];
            if !is_whole_disk(name) {
                continue;
            }
            let sec_r: u64 = parts[5].parse().unwrap_or(0);
            let sec_w: u64 = parts[9].parse().unwrap_or(0);
            tot_r = tot_r.saturating_add(sec_r.saturating_mul(512));
            tot_w = tot_w.saturating_add(sec_w.saturating_mul(512));
        }

        let (r_bps, w_bps) = if let Some((pr, pw)) = self.prev_disk_totals {
            if dt > 0.001 {
                (
                    tot_r.saturating_sub(pr) as f64 / dt,
                    tot_w.saturating_sub(pw) as f64 / dt,
                )
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        self.prev_disk_totals = Some((tot_r, tot_w));

        DiskMetrics {
            read_bytes_per_sec: r_bps,
            write_bytes_per_sec: w_bps,
            total_read_bytes: tot_r,
            total_write_bytes: tot_w,
        }
    }

    fn sample_net(&mut self, dt: f64) -> NetMetrics {
        net_metrics(read_net_counters(), &mut self.prev_net_totals, dt)
    }

    fn sample_processes(
        &mut self,
        dt: f64,
        scan_ports: bool,
    ) -> (Vec<ProcessInfo>, u32, usize, u64, f32) {
        let inode_ports = if scan_ports {
            read_listening_inodes()
        } else {
            HashMap::new()
        };

        let mut processes = Vec::new();
        let mut next_counters = HashMap::new();
        let mut seen = HashMap::new();
        let mut total_threads = 0u32;
        let mut running_count = 0usize;
        let mut self_rss = 0u64;
        let mut self_cpu = 0.0f32;

        let Ok(entries) = fs::read_dir("/proc") else {
            return (processes, 0, 0, 0, 0.0);
        };

        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid) = fname.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            seen.insert(pid, ());

            let Some(stat) = read_lossy(&format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((comm, fields)) = parse_proc_stat(&stat) else {
                continue;
            };
            if fields.len() < 22 {
                continue;
            }

            let state_char = fields[0].chars().next().unwrap_or('?');
            let ppid: u32 = fields[1].parse().unwrap_or(0);
            let utime: u64 = fields[11].parse().unwrap_or(0);
            let stime: u64 = fields[12].parse().unwrap_or(0);
            let threads: u32 = fields[17].parse().unwrap_or(1);
            let start_ticks: u64 = fields[19].parse().unwrap_or(0);
            let rss_pages: u64 = fields[21].parse().unwrap_or(0);
            let rss_bytes = rss_pages.saturating_mul(self.page_size);
            let cpu_ticks = utime.saturating_add(stime);

            total_threads = total_threads.saturating_add(threads);

            let (disk_r, disk_w) = read_proc_io(pid);

            let (cpu_pct, dr_bps, dw_bps) = if let Some(prev) = self.proc_counters.get(&pid) {
                if prev.start_ticks == start_ticks && dt > 0.001 {
                    let d_secs = cpu_ticks.saturating_sub(prev.cpu_ticks) as f64 / self.clk_tck;
                    (
                        ((d_secs / dt) * 100.0) as f32,
                        disk_r.saturating_sub(prev.disk_read) as f64 / dt,
                        disk_w.saturating_sub(prev.disk_write) as f64 / dt,
                    )
                } else {
                    (0.0, 0.0, 0.0)
                }
            } else {
                (0.0, 0.0, 0.0)
            };

            next_counters.insert(
                pid,
                PrevProcCounters {
                    start_ticks,
                    cpu_ticks,
                    disk_read: disk_r,
                    disk_write: disk_w,
                },
            );

            let state = match state_char {
                'R' => ProcessState::Running,
                'S' | 'D' => ProcessState::Sleeping,
                'I' => ProcessState::Idle,
                'T' | 't' => ProcessState::Stopped,
                'Z' => ProcessState::Zombie,
                _ => ProcessState::Unknown,
            };
            if state == ProcessState::Running {
                running_count += 1;
            }

            if pid == self.self_pid {
                self_rss = rss_bytes;
                self_cpu = cpu_pct;
            }

            // exec keeps the PID and start time but moves the program and its stack.
            let address = |i: usize| fields.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
            let exec_id = (address(23), address(25));
            let cache_hit = self.proc_meta.get(&pid).is_some_and(|m| {
                m.start_ticks == start_ticks && m.exec_id == exec_id && m.name == comm
            });

            if !cache_hit {
                // A process that replaced its program keeps its open sockets.
                let known_ports = self
                    .proc_meta
                    .remove(&pid)
                    .filter(|m| m.start_ticks == start_ticks)
                    .map(|m| m.ports)
                    .unwrap_or_default();
                let uid = read_proc_uid(pid);
                let user = lookup_uid(uid, &mut self.uid_cache);
                let exe_path = fs::read_link(format!("/proc/{}/exe", pid))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let cmdline = read_proc_cmdline(pid).unwrap_or_else(|| comm.clone());
                let group = derive_group_name(&comm, &exe_path);
                let cmd_summary = summarize_command(&comm, &exe_path, &cmdline);
                let ports = if scan_ports {
                    match_proc_ports(pid, &inode_ports)
                } else {
                    known_ports
                };
                self.proc_meta.insert(
                    pid,
                    CachedProcMeta {
                        start_ticks,
                        exec_id,
                        ppid,
                        uid,
                        user,
                        name: comm,
                        group,
                        exe_path,
                        cmdline,
                        cmd_summary,
                        ports,
                    },
                );
            } else if scan_ports {
                let ports = match_proc_ports(pid, &inode_ports);
                if let Some(m) = self.proc_meta.get_mut(&pid) {
                    m.ports = ports;
                    m.ppid = ppid;
                }
            }

            let meta = &self.proc_meta[&pid];
            let start_time_secs = self
                .boot_epoch
                .saturating_add((start_ticks as f64 / self.clk_tck) as u64);

            processes.push(ProcessInfo {
                pid,
                start_id: start_ticks,
                restricted: false,
                ppid: meta.ppid,
                uid: meta.uid,
                user: meta.user.clone(),
                name: meta.name.clone(),
                group: meta.group.clone(),
                exe_path: meta.exe_path.clone(),
                cmdline: meta.cmdline.clone(),
                cmd_summary: meta.cmd_summary.clone(),
                state,
                cpu_pct,
                mem_bytes: rss_bytes,
                mem_is_footprint: false,
                rss_bytes,
                disk_read_bps: dr_bps,
                disk_write_bps: dw_bps,
                threads,
                start_time_secs,
                cpu_time_secs: cpu_ticks as f64 / self.clk_tck,
                ports: meta.ports.clone(),
                is_mine: meta.uid == self.my_uid,
                owner: None,
            });
        }

        self.proc_meta.retain(|pid, _| seen.contains_key(pid));
        self.proc_counters = next_counters;

        (processes, total_threads, running_count, self_rss, self_cpu)
    }
}

impl PlatformBackend for LinuxBackend {
    fn sample(&mut self, opts: SampleOptions) -> Snapshot {
        let t0 = Instant::now();
        let dt = self
            .prev_sample_time
            .map(|p| t0.duration_since(p).as_secs_f64())
            .unwrap_or(0.0);
        self.prev_sample_time = Some(t0);

        let scan_ports = opts.force_port_scan || self.tick_index == 0 || self.tick_index % 3 == 0;
        self.host_info.uptime_secs = read_uptime_secs();

        let cpu = self.sample_cpu();
        let memory = self.sample_memory();
        let disk = self.sample_disk(dt);
        let net = self.sample_net(dt);
        let gpu = read_sysfs_gpu();
        let power = read_sysfs_power();
        let thermal = read_sysfs_thermal();
        let battery = read_sysfs_battery();
        let (mut processes, total_threads, running_processes, self_rss_bytes, self_cpu_pct) =
            self.sample_processes(dt, scan_ports);

        let self_cpu_pct = share_of_machine(&mut processes, self_cpu_pct, self.host_info.logical_cores);
        let total_processes = processes.len();
        let tick = self.tick_index;
        self.tick_index = self.tick_index.wrapping_add(1);

        Snapshot {
            timestamp: SystemTime::now(),
            host: self.host_info.clone(),
            cpu,
            memory,
            disk,
            net,
            gpu,
            power,
            thermal,
            battery,
            processes,
            meta: SampleMeta {
                sample_duration_us: t0.elapsed().as_micros() as u64,
                self_pid: self.self_pid,
                self_rss_bytes,
                self_cpu_pct,
                total_processes,
                total_threads,
                running_processes,
                port_scan_fresh: scan_ports,
                tick_index: tick,
            },
        }
    }

    fn inspect(&mut self, pid: u32, snap: &Snapshot) -> Option<ProcessDetail> {
        let p = snap.processes.iter().find(|p| p.pid == pid)?;
        let cwd = fs::read_link(format!("/proc/{}/cwd", pid))
            .ok()
            .map(|x| x.to_string_lossy().into_owned());
        let open_fds = fs::read_dir(format!("/proc/{}/fd", pid))
            .ok()
            .map(|d| d.count() as u32);
        let (disk_r, disk_w) = read_proc_io(pid);
        let inodes = read_listening_inodes();
        let ports = match_proc_ports(pid, &inodes);

        let mut parent_chain = Vec::new();
        let mut cur = p.ppid;
        for _ in 0..8 {
            if cur == 0 {
                break;
            }
            if let Some(par) = snap.processes.iter().find(|x| x.pid == cur) {
                parent_chain.push((par.pid, par.name.clone()));
                if par.ppid == cur {
                    break;
                }
                cur = par.ppid;
            } else {
                break;
            }
        }

        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let uptime_secs = (p.start_time_secs > 0 && now >= p.start_time_secs)
            .then(|| now - p.start_time_secs);

        Some(ProcessDetail {
            pid: p.pid,
            restricted: p.restricted,
            ppid: p.ppid,
            name: p.name.clone(),
            group: p.group.clone(),
            user: p.user.clone(),
            state: p.state,
            exe_path: p.exe_path.clone(),
            cmdline: p.cmdline.clone(),
            cwd,
            parent_chain,
            ports,
            mem_footprint_bytes: p.mem_bytes,
            mem_rss_bytes: p.rss_bytes,
            disk_read_total: disk_r,
            disk_write_total: disk_w,
            open_fds,
            threads: p.threads,
            nice: None,
            cpu_pct: p.cpu_pct,
            cpu_time_secs: p.cpu_time_secs,
            uptime_secs,
        })
    }

    fn act(&mut self, pid: u32, start_id: u64, action: ProcessAction) -> Result<String, String> {
        if read_start_ticks(pid) != Some(start_id) {
            return Err(stale_pid(pid));
        }
        let rc = unsafe {
            match action {
                ProcessAction::Terminate => libc::kill(pid as libc::pid_t, libc::SIGTERM),
                ProcessAction::Kill => libc::kill(pid as libc::pid_t, libc::SIGKILL),
                ProcessAction::Stop => libc::kill(pid as libc::pid_t, libc::SIGSTOP),
                ProcessAction::Continue => libc::kill(pid as libc::pid_t, libc::SIGCONT),
                ProcessAction::Renice(v) => libc::setpriority(libc::PRIO_PROCESS, pid, v),
            }
        };
        if rc == 0 {
            Ok(format!("Applied {:?} to PID {}", action, pid))
        } else {
            Err(format!(
                "Action failed for PID {}: {}",
                pid,
                std::io::Error::last_os_error()
            ))
        }
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), String> {
        for (cmd, args) in [
            ("wl-copy", &[][..]),
            ("xclip", &["-selection", "clipboard"][..]),
            ("xsel", &["--clipboard", "--input"][..]),
        ] {
            if let Ok(mut child) = Command::new(cmd).args(args).stdin(Stdio::piped()).spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                if child.wait().map(|s| s.success()).unwrap_or(false) {
                    return Ok(());
                }
            }
        }
        Err("No clipboard tool found (wl-copy/xclip/xsel)".to_string())
    }
}

fn read_os_release_pretty() -> Option<String> {
    let text = fs::read_to_string("/etc/os-release").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

fn read_cpuinfo() -> (String, u32) {
    let text = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let mut model = String::new();
    let mut cores = 0u32;
    for line in text.lines() {
        if line.starts_with("processor") {
            cores += 1;
        } else if model.is_empty() && (line.starts_with("model name") || line.starts_with("Model")) {
            if let Some((_, v)) = line.split_once(':') {
                model = v.trim().to_string();
            }
        }
    }
    if model.is_empty() {
        model = "CPU".to_string();
    }
    (model, cores.max(1))
}

fn read_btime() -> u64 {
    let text = fs::read_to_string("/proc/stat").unwrap_or_default();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            if let Ok(v) = rest.trim().parse::<u64>() {
                return v;
            }
        }
    }
    0
}

fn read_uptime_secs() -> u64 {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as u64)
        .unwrap_or(0)
}

fn read_loadavg() -> [f64; 3] {
    let text = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let vals: Vec<f64> = text
        .split_whitespace()
        .take(3)
        .filter_map(|s| s.parse().ok())
        .collect();
    [
        vals.first().copied().unwrap_or(0.0),
        vals.get(1).copied().unwrap_or(0.0),
        vals.get(2).copied().unwrap_or(0.0),
    ]
}

fn read_psi_memory_pressure() -> Option<MemoryPressure> {
    let text = fs::read_to_string("/proc/pressure/memory").ok()?;
    for line in text.lines() {
        if line.starts_with("some ") {
            for tok in line.split_whitespace() {
                if let Some(v) = tok.strip_prefix("avg10=") {
                    let avg: f64 = v.parse().ok()?;
                    return Some(if avg >= 25.0 {
                        MemoryPressure::Critical
                    } else if avg >= 5.0 {
                        MemoryPressure::Warning
                    } else {
                        MemoryPressure::Normal
                    });
                }
            }
        }
    }
    None
}

fn is_whole_disk(name: &str) -> bool {
    if name.starts_with("sd") || name.starts_with("vd") || name.starts_with("hd") {
        return name.chars().last().map(|c| c.is_ascii_alphabetic()).unwrap_or(false);
    }
    if name.starts_with("nvme") || name.starts_with("mmcblk") {
        return !name.contains('p') || name.ends_with("n1");
    }
    false
}

/// Process names are raw bytes, often cut in the middle of a character.
fn read_lossy(path: &str) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_start_ticks(pid: u32) -> Option<u64> {
    let stat = read_lossy(&format!("/proc/{pid}/stat"))?;
    parse_proc_stat(&stat)?.1.get(19)?.parse().ok()
}

fn read_net_counters() -> Vec<NetCounter> {
    let content = fs::read_to_string("/proc/net/dev").unwrap_or_default();
    content
        .lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let name = name.trim().to_string();
            let nums: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|s| s.parse().ok())
                .collect();
            Some(NetCounter {
                rx: *nums.first()?,
                tx: *nums.get(8)?,
                is_up: true,
                is_loopback: name == "lo",
                // Only hardware has a device link. Bridges, veth pairs and tunnels do not.
                is_physical: Path::new("/sys/class/net").join(&name).join("device").exists(),
                name,
            })
        })
        .collect()
}

fn parse_proc_stat(stat: &str) -> Option<(String, Vec<&str>)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat[open + 1..close].to_string();
    let rest = stat.get(close + 2..)?;
    Some((comm, rest.split_whitespace().collect()))
}

fn read_proc_uid(pid: u32) -> u32 {
    let Some(text) = read_lossy(&format!("/proc/{pid}/status")) else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn read_proc_cmdline(pid: u32) -> Option<String> {
    let bytes = fs::read(format!("/proc/{}/cmdline", pid)).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let parts: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn read_proc_io(pid: u32) -> (u64, u64) {
    let Ok(text) = fs::read_to_string(format!("/proc/{}/io", pid)) else {
        return (0, 0);
    };
    let mut r = 0u64;
    let mut w = 0u64;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("read_bytes:") {
            r = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("write_bytes:") {
            w = v.trim().parse().unwrap_or(0);
        }
    }
    (r, w)
}

fn read_listening_inodes() -> HashMap<u64, PortInfo> {
    let mut map = HashMap::new();
    for (path, proto, is_v6) in [
        ("/proc/net/tcp", PortProto::Tcp, false),
        ("/proc/net/tcp6", PortProto::Tcp, true),
        ("/proc/net/udp", PortProto::Udp, false),
        ("/proc/net/udp6", PortProto::Udp, true),
    ] {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            let st = cols[3];
            let wanted = match proto {
                PortProto::Tcp => st == "0A",
                PortProto::Udp => st == "07",
            };
            if !wanted {
                continue;
            }
            let Some((addr_hex, port_hex)) = cols[1].split_once(':') else {
                continue;
            };
            let Ok(port) = u16::from_str_radix(port_hex, 16) else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let Ok(inode) = cols[9].parse::<u64>() else {
                continue;
            };
            let local_addr = decode_proc_net_addr(addr_hex, is_v6);
            map.insert(inode, PortInfo { port, proto, local_addr });
        }
    }
    map
}

fn decode_proc_net_addr(hex: &str, is_v6: bool) -> String {
    if !is_v6 && hex.len() == 8 {
        if let Ok(v) = u32::from_str_radix(hex, 16) {
            return Ipv4Addr::from(v.to_le_bytes()).to_string();
        }
    } else if is_v6 && hex.len() == 32 {
        let mut bytes = [0u8; 16];
        for i in 0..4 {
            if let Ok(word) = u32::from_str_radix(&hex[i * 8..(i + 1) * 8], 16) {
                bytes[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        return Ipv6Addr::from(bytes).to_string();
    }
    "*".to_string()
}

fn match_proc_ports(pid: u32, inodes: &HashMap<u64, PortInfo>) -> Vec<PortInfo> {
    if inodes.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(format!("/proc/{}/fd", pid)) else {
        return Vec::new();
    };
    let mut set = BTreeSet::new();
    for entry in entries.flatten() {
        if let Ok(target) = fs::read_link(entry.path()) {
            if let Some(s) = target.to_str() {
                if let Some(inner) = s.strip_prefix("socket:[").and_then(|x| x.strip_suffix(']')) {
                    if let Ok(inode) = inner.parse::<u64>() {
                        if let Some(info) = inodes.get(&inode) {
                            set.insert(info.clone());
                        }
                    }
                }
            }
        }
    }
    set.into_iter().collect()
}

fn read_sysfs_gpu() -> Option<GpuMetrics> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.starts_with("card") || s.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let busy = dev.join("gpu_busy_percent");
        if let Ok(val) = fs::read_to_string(busy) {
            if let Ok(pct) = val.trim().parse::<f32>() {
                return Some(GpuMetrics {
                    name: s.to_string(),
                    util_pct: pct.clamp(0.0, 100.0),
                    freq_mhz: None,
                    mem_used_bytes: fs::read_to_string(dev.join("mem_info_vram_used"))
                        .ok()
                        .and_then(|v| v.trim().parse().ok()),
                    mem_total_bytes: fs::read_to_string(dev.join("mem_info_vram_total"))
                        .ok()
                        .and_then(|v| v.trim().parse().ok()),
                    temp_c: None,
                    source: "sysfs-drm",
                });
            }
        }
    }
    None
}

fn read_sysfs_power() -> Option<PowerMetrics> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    for entry in entries.flatten() {
        let p = entry.path().join("power1_average");
        if let Ok(val) = fs::read_to_string(p) {
            if let Ok(uw) = val.trim().parse::<f64>() {
                return Some(PowerMetrics {
                    cpu_watts: None,
                    gpu_watts: None,
                    ane_watts: None,
                    dram_watts: None,
                    total_watts: Some((uw / 1e6) as f32),
                    source: "hwmon",
                });
            }
        }
    }
    None
}

fn read_sysfs_thermal() -> ThermalState {
    let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
        return ThermalState::Unknown;
    };
    let mut max_mc = 0i64;
    for entry in entries.flatten() {
        let p = entry.path().join("temp");
        if let Ok(val) = fs::read_to_string(p) {
            if let Ok(mc) = val.trim().parse::<i64>() {
                max_mc = max_mc.max(mc);
            }
        }
    }
    if max_mc <= 0 {
        ThermalState::Unknown
    } else if max_mc >= 95_000 {
        ThermalState::Critical
    } else if max_mc >= 85_000 {
        ThermalState::Serious
    } else if max_mc >= 72_000 {
        ThermalState::Fair
    } else {
        ThermalState::Nominal
    }
}

fn read_sysfs_battery() -> Option<BatteryMetrics> {
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
        if kind.trim() != "Battery" {
            continue;
        }
        let cap: f32 = fs::read_to_string(path.join("capacity"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let status = fs::read_to_string(path.join("status")).unwrap_or_default();
        let st = status.trim();
        let is_charging = st == "Charging";
        let on_ac = is_charging || st == "Full" || st == "Not charging";
        return Some(BatteryMetrics {
            pct: cap.clamp(0.0, 100.0),
            is_charging,
            on_ac,
        });
    }
    None
}

fn lookup_uid(uid: u32, cache: &mut HashMap<u32, String>) -> String {
    if let Some(name) = cache.get(&uid) {
        return name.clone();
    }
    let name = unsafe {
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
        } else {
            uid.to_string()
        }
    };
    cache.insert(uid, name.clone());
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cut_inside_a_character_are_kept() {
        let original = fs::read("/proc/self/comm").unwrap();
        fs::write("/proc/self/comm", b"caf\xc3").unwrap();
        let snap = LinuxBackend::new().sample(SampleOptions::default());
        fs::write("/proc/self/comm", original).unwrap();
        let me = snap.processes.iter().find(|p| p.pid == std::process::id());
        assert_eq!(me.unwrap().name, "caf\u{fffd}");
    }
}
