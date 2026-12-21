use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::mem::{size_of, zeroed};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetExtendedTcpTable, GetExtendedUdpTable, GetIfTable2, MIB_IF_ROW2,
    MIB_IF_TABLE2, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
    MIB_UDPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{
    GetProcessIoCounters, GetProcessTimes, GetSystemTimes, IO_COUNTERS, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};

use crate::format::{derive_group_name, summarize_command};
use crate::model::{
    BatteryMetrics, CpuMetrics, DiskMetrics, Hardware, HostInfo, MemoryMetrics, MemoryPressure,
    NetMetrics, PortInfo, PortProto, ProcessDetail, ProcessInfo, ProcessState, ProcessText,
    SampleMeta, Snapshot,
};
use crate::platform::{
    NetCounter, PlatformBackend, ProcessAction, SampleOptions, net_metrics, share_of_machine,
    stale_pid,
};

struct CachedProcMeta {
    creation_100ns: u64,
    ppid: u32,
    text: Arc<ProcessText>,
}

struct PrevProcCounters {
    creation_100ns: u64,
    cpu_100ns: u64,
    io_read: u64,
    io_write: u64,
}

pub struct WindowsBackend {
    host_info: HostInfo,
    self_pid: u32,
    prev_sys_times: Option<(u64, u64, u64)>,
    prev_net_totals: HashMap<String, (u64, u64)>,
    prev_sample_time: Option<Instant>,
    proc_meta: HashMap<u32, CachedProcMeta>,
    proc_counters: HashMap<u32, PrevProcCounters>,
    cached_ports: HashMap<u32, Vec<PortInfo>>,
    tick_index: u64,
}

impl WindowsBackend {
    pub fn new() -> Self {
        let mut sys_info: SYSTEM_INFO = unsafe { zeroed() };
        unsafe { GetSystemInfo(&mut sys_info) };
        let logical_cores = sys_info.dwNumberOfProcessors.max(1);
        let hostname = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows".into());
        let current_user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());

        let host_info = HostInfo {
            hostname,
            os_name: "Windows".to_string(),
            os_version: String::new(),
            cpu_brand: std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "CPU".into()),
            current_user,
            uptime_secs: unsafe { GetTickCount64() / 1000 },
            logical_cores,
            physical_cores: logical_cores,
        };

        Self {
            host_info,
            self_pid: std::process::id(),
            prev_sys_times: None,
            prev_net_totals: HashMap::new(),
            prev_sample_time: None,
            proc_meta: HashMap::new(),
            proc_counters: HashMap::new(),
            cached_ports: HashMap::new(),
            tick_index: 0,
        }
    }

    fn sample_cpu(&mut self) -> CpuMetrics {
        let mut idle: FILETIME = unsafe { zeroed() };
        let mut kernel: FILETIME = unsafe { zeroed() };
        let mut user: FILETIME = unsafe { zeroed() };
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0 };
        if !ok {
            return CpuMetrics::default();
        }
        let id = ft_to_u64(idle);
        let kn = ft_to_u64(kernel);
        let us = ft_to_u64(user);

        let (total_pct, user_pct, sys_pct, idle_pct) =
            if let Some((pid, pkn, pus)) = self.prev_sys_times {
                let did = id.saturating_sub(pid) as f64;
                let dkn = kn.saturating_sub(pkn) as f64;
                let dus = us.saturating_sub(pus) as f64;
                let total = dkn + dus;
                if total > 0.0 {
                    let sys = (dkn - did).max(0.0);
                    let u_p = (dus / total * 100.0) as f32;
                    let s_p = (sys / total * 100.0) as f32;
                    let i_p = (did / total * 100.0) as f32;
                    ((u_p + s_p).min(100.0), u_p, s_p, i_p)
                } else {
                    (0.0, 0.0, 0.0, 100.0)
                }
            } else {
                (0.0, 0.0, 0.0, 100.0)
            };

        self.prev_sys_times = Some((id, kn, us));
        CpuMetrics {
            total_pct,
            user_pct,
            sys_pct,
            idle_pct,
            exited_pct: 0.0,
            load_avg: [0.0; 3],
            cores: Vec::new(),
            clusters: Vec::new(),
        }
    }

    fn sample_memory(&self) -> MemoryMetrics {
        let mut ms: MEMORYSTATUSEX = unsafe { zeroed() };
        ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut ms) == 0 } {
            return MemoryMetrics::default();
        }
        let total = ms.ullTotalPhys;
        let avail = ms.ullAvailPhys;
        let used = total.saturating_sub(avail);
        let swap_total = ms.ullTotalPageFile.saturating_sub(total);
        let swap_avail = ms.ullAvailPageFile.saturating_sub(avail);
        let swap_used = swap_total.saturating_sub(swap_avail);
        let pressure = if ms.dwMemoryLoad >= 90 {
            MemoryPressure::Critical
        } else if ms.dwMemoryLoad >= 80 {
            MemoryPressure::Warning
        } else {
            MemoryPressure::Normal
        };

        MemoryMetrics {
            total_bytes: total,
            used_bytes: used,
            available_bytes: avail,
            active_bytes: used,
            wired_bytes: 0,
            cached_bytes: 0,
            compressed_bytes: 0,
            swap_total_bytes: swap_total,
            swap_used_bytes: swap_used,
            pressure,
        }
    }

    fn sample_net(&mut self, dt: f64) -> NetMetrics {
        let mut table: *mut MIB_IF_TABLE2 = null_mut();
        if unsafe { GetIfTable2(&mut table) } != 0 || table.is_null() {
            return NetMetrics::default();
        }
        let mut counters = Vec::new();
        unsafe {
            let count = (*table).NumEntries as usize;
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr() as *const MIB_IF_ROW2, count);
            for row in rows {
                // Bit 0 marks hardware. Bit 1 marks filter drivers, which repeat
                // the counters of the adapter they are attached to.
                let flags = row.InterfaceAndOperStatusFlags._bitfield;
                if flags & 2 != 0 {
                    continue;
                }
                counters.push(NetCounter {
                    name: utf16_slice_to_string(&row.Alias),
                    rx: row.InOctets,
                    tx: row.OutOctets,
                    is_up: row.OperStatus == 1,
                    is_loopback: row.Type == 24,
                    is_physical: flags & 1 != 0,
                });
            }
            FreeMibTable(table.cast());
        }
        net_metrics(counters, &mut self.prev_net_totals, dt)
    }

    fn sample_processes(
        &mut self,
        dt: f64,
        scan_ports: bool,
    ) -> (Vec<ProcessInfo>, DiskMetrics, u32, usize, u64, f32) {
        if scan_ports {
            self.cached_ports = read_windows_ports();
        }

        let snap_handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap_handle == INVALID_HANDLE_VALUE || snap_handle.is_null() {
            return (Vec::new(), DiskMetrics::default(), 0, 0, 0, 0.0);
        }

        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        let mut processes = Vec::new();
        let mut next_counters = HashMap::new();
        let mut seen = HashMap::new();
        let mut total_threads = 0u32;
        let mut running_count = 0usize;
        let mut self_rss = 0u64;
        let mut self_cpu = 0.0f32;
        let mut agg_r_bps = 0.0f64;
        let mut agg_w_bps = 0.0f64;
        let mut agg_r_tot = 0u64;
        let mut agg_w_tot = 0u64;

        unsafe {
            let mut ok = Process32FirstW(snap_handle, &mut entry) != 0;
            while ok {
                let pid = entry.th32ProcessID;
                let ppid = entry.th32ParentProcessID;
                let threads = entry.cntThreads;
                total_threads = total_threads.saturating_add(threads);
                seen.insert(pid, ());

                let raw_name = utf16_slice_to_string(&entry.szExeFile);
                let mut creation_100ns = 0u64;
                let mut cpu_100ns = 0u64;
                let mut mem_bytes = 0u64;
                let mut rss_bytes = 0u64;
                let mut io_r = 0u64;
                let mut io_w = 0u64;
                let mut exe_path_opt = None;
                let mut restricted = true;

                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !handle.is_null() {
                    let mut ct: FILETIME = zeroed();
                    let mut et: FILETIME = zeroed();
                    let mut kt: FILETIME = zeroed();
                    let mut ut: FILETIME = zeroed();
                    if GetProcessTimes(handle, &mut ct, &mut et, &mut kt, &mut ut) != 0 {
                        creation_100ns = ft_to_u64(ct);
                        cpu_100ns = ft_to_u64(kt).saturating_add(ft_to_u64(ut));
                        restricted = false;
                    }

                    let mut pmc: PROCESS_MEMORY_COUNTERS = zeroed();
                    pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                    if K32GetProcessMemoryInfo(handle, &mut pmc, pmc.cb) != 0 {
                        rss_bytes = pmc.WorkingSetSize as u64;
                        mem_bytes = pmc.WorkingSetSize as u64;
                    }

                    let mut ioc: IO_COUNTERS = zeroed();
                    if GetProcessIoCounters(handle, &mut ioc) != 0 {
                        io_r = ioc.ReadTransferCount;
                        io_w = ioc.WriteTransferCount;
                        agg_r_tot = agg_r_tot.saturating_add(io_r);
                        agg_w_tot = agg_w_tot.saturating_add(io_w);
                    }

                    let need_meta = self
                        .proc_meta
                        .get(&pid)
                        .map(|m| m.creation_100ns != creation_100ns)
                        .unwrap_or(true);
                    if need_meta {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) != 0 {
                            exe_path_opt = Some(String::from_utf16_lossy(&buf[..len as usize]));
                        }
                    }

                    CloseHandle(handle);
                }

                let (cpu_pct, dr_bps, dw_bps) = if let Some(prev) = self.proc_counters.get(&pid) {
                    if prev.creation_100ns == creation_100ns && dt > 0.001 {
                        let d_secs = cpu_100ns.saturating_sub(prev.cpu_100ns) as f64 / 1e7;
                        let dr = io_r.saturating_sub(prev.io_read) as f64 / dt;
                        let dw = io_w.saturating_sub(prev.io_write) as f64 / dt;
                        agg_r_bps += dr;
                        agg_w_bps += dw;
                        (((d_secs / dt) * 100.0) as f32, dr, dw)
                    } else {
                        (0.0, 0.0, 0.0)
                    }
                } else {
                    (0.0, 0.0, 0.0)
                };

                next_counters.insert(
                    pid,
                    PrevProcCounters {
                        creation_100ns,
                        cpu_100ns,
                        io_read: io_r,
                        io_write: io_w,
                    },
                );

                let state = if cpu_pct >= 0.5 {
                    running_count += 1;
                    ProcessState::Running
                } else {
                    ProcessState::Sleeping
                };

                if pid == self.self_pid {
                    self_rss = mem_bytes;
                    self_cpu = cpu_pct;
                }

                let cache_hit = self
                    .proc_meta
                    .get(&pid)
                    .map(|m| m.creation_100ns == creation_100ns)
                    .unwrap_or(false);
                if !cache_hit {
                    let exe_path = exe_path_opt.unwrap_or_default();
                    let group = derive_group_name(&raw_name, &exe_path);
                    let cmd_summary = summarize_command(&raw_name, &exe_path, &exe_path);
                    self.proc_meta.insert(
                        pid,
                        CachedProcMeta {
                            creation_100ns,
                            ppid,
                            text: Arc::new(ProcessText {
                                user: self.host_info.current_user.clone(),
                                name: raw_name,
                                group,
                                cmdline: exe_path.clone(),
                                exe_path,
                                cmd_summary,
                            }),
                        },
                    );
                }

                let meta = &self.proc_meta[&pid];
                let ports = self.cached_ports.get(&pid).cloned().unwrap_or_default();

                processes.push(ProcessInfo {
                    pid,
                    start_id: creation_100ns,
                    restricted,
                    ppid: meta.ppid,
                    uid: 0,
                    text: meta.text.clone(),
                    state,
                    cpu_pct,
                    mem_bytes,
                    mem_is_footprint: false,
                    rss_bytes,
                    disk_read_bps: dr_bps,
                    disk_write_bps: dw_bps,
                    threads,
                    start_time_secs: 0,
                    cpu_time_secs: cpu_100ns as f64 / 1e7,
                    ports,
                    is_mine: !meta.text.exe_path.is_empty(),
                    owner: None,
                });

                ok = Process32NextW(snap_handle, &mut entry) != 0;
            }
            CloseHandle(snap_handle);
        }

        self.proc_meta.retain(|pid, _| seen.contains_key(pid));
        self.proc_counters = next_counters;

        let disk = DiskMetrics {
            read_bytes_per_sec: agg_r_bps,
            write_bytes_per_sec: agg_w_bps,
            total_read_bytes: agg_r_tot,
            total_write_bytes: agg_w_tot,
        };

        (processes, disk, total_threads, running_count, self_rss, self_cpu)
    }
}

impl PlatformBackend for WindowsBackend {
    fn sample(&mut self, opts: SampleOptions) -> Snapshot {
        let t0 = Instant::now();
        let dt = self
            .prev_sample_time
            .map(|p| t0.duration_since(p).as_secs_f64())
            .unwrap_or(0.0);
        self.prev_sample_time = Some(t0);
        self.host_info.uptime_secs = unsafe { GetTickCount64() / 1000 };

        let scan_ports = opts.force_port_scan || self.tick_index == 0 || self.tick_index % 3 == 0;

        let cpu = self.sample_cpu();
        let memory = self.sample_memory();
        let net = self.sample_net(dt);
        let (mut processes, disk, total_threads, running_processes, self_rss_bytes, self_cpu_pct) =
            self.sample_processes(dt, scan_ports);

        let self_cpu_pct = share_of_machine(&mut processes, self_cpu_pct, self.host_info.logical_cores);
        let total_processes = processes.len();
        let tick = self.tick_index;
        self.tick_index = self.tick_index.wrapping_add(1);

        Snapshot {
            development: Vec::new(),
            timestamp: SystemTime::now(),
            host: self.host_info.clone(),
            cpu,
            memory,
            disk,
            net,
            hardware: Hardware::default(),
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
                first: tick == 0,
            },
        }
    }

    fn hardware(&mut self) -> Hardware {
        Hardware {
            battery: read_windows_battery(),
            ..Hardware::default()
        }
    }

    fn inspect(&mut self, pid: u32, snap: &Snapshot) -> Option<ProcessDetail> {
        let p = snap.processes.iter().find(|p| p.pid == pid)?;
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
            cwd: None,
            parent_chain,
            ports: p.ports.clone(),
            mem_footprint_bytes: p.mem_bytes,
            mem_rss_bytes: p.rss_bytes,
            disk_read_total: 0,
            disk_write_total: 0,
            open_fds: None,
            threads: p.threads,
            nice: None,
            cpu_pct: p.cpu_pct,
            cpu_time_secs: p.cpu_time_secs,
            uptime_secs: None,
        })
    }

    fn act(&mut self, pid: u32, start_id: u64, action: ProcessAction) -> Result<String, String> {
        match action {
            ProcessAction::Terminate | ProcessAction::Kill => unsafe {
                let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
                let handle = OpenProcess(access, 0, pid);
                if handle.is_null() {
                    return Err(format!("Cannot open PID {} for termination", pid));
                }
                // The open handle pins the process, so it cannot be swapped after this check.
                let [mut created, mut exited, mut kernel, mut user]: [FILETIME; 4] = zeroed();
                let read =
                    GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
                if read == 0 || ft_to_u64(created) != start_id {
                    CloseHandle(handle);
                    return Err(stale_pid(pid));
                }
                let ok = TerminateProcess(handle, 1) != 0;
                CloseHandle(handle);
                if ok {
                    Ok(format!("Terminated PID {}", pid))
                } else {
                    Err(format!("TerminateProcess failed for PID {}", pid))
                }
            },
            _ => Err(format!("{:?} is not supported on Windows", action)),
        }
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), String> {
        let mut child = Command::new("clip")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("clip failed: {}", e))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| format!("clip write failed: {}", e))?;
        }
        let status = child.wait().map_err(|e| format!("clip wait failed: {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err("clip exited with error".to_string())
        }
    }
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn utf16_slice_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn read_windows_battery() -> Option<BatteryMetrics> {
    let mut sps: SYSTEM_POWER_STATUS = unsafe { zeroed() };
    if unsafe { GetSystemPowerStatus(&mut sps) == 0 } {
        return None;
    }
    if sps.BatteryLifePercent > 100 || (sps.BatteryFlag & 128) != 0 {
        return None;
    }
    Some(BatteryMetrics {
        pct: sps.BatteryLifePercent as f32,
        is_charging: (sps.BatteryFlag & 8) != 0,
        on_ac: sps.ACLineStatus == 1,
    })
}

fn read_windows_ports() -> HashMap<u32, Vec<PortInfo>> {
    let mut sets: HashMap<u32, BTreeSet<PortInfo>> = HashMap::new();

    // TCP IPv4 listeners
    unsafe {
        let mut size = 0u32;
        GetExtendedTcpTable(null_mut(), &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
        if size > 0 {
            let mut buf = vec![0u8; size as usize];
            if GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            ) == 0
            {
                let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(
                    table.table.as_ptr() as *const MIB_TCPROW_OWNER_PID,
                    table.dwNumEntries as usize,
                );
                for r in rows {
                    let port = u16::from_be((r.dwLocalPort & 0xffff) as u16);
                    if port > 0 {
                        sets.entry(r.dwOwningPid).or_default().insert(PortInfo {
                            port,
                            proto: PortProto::Tcp,
                            local_addr: Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes()).to_string(),
                        });
                    }
                }
            }
        }
    }

    // TCP IPv6 listeners
    unsafe {
        let mut size = 0u32;
        GetExtendedTcpTable(null_mut(), &mut size, 0, AF_INET6 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
        if size > 0 {
            let mut buf = vec![0u8; size as usize];
            if GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET6 as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            ) == 0
            {
                let table = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(
                    table.table.as_ptr() as *const MIB_TCP6ROW_OWNER_PID,
                    table.dwNumEntries as usize,
                );
                for r in rows {
                    let port = u16::from_be((r.dwLocalPort & 0xffff) as u16);
                    if port > 0 {
                        sets.entry(r.dwOwningPid).or_default().insert(PortInfo {
                            port,
                            proto: PortProto::Tcp,
                            local_addr: Ipv6Addr::from(r.ucLocalAddr).to_string(),
                        });
                    }
                }
            }
        }
    }

    // UDP IPv4
    unsafe {
        let mut size = 0u32;
        GetExtendedUdpTable(null_mut(), &mut size, 0, AF_INET as u32, UDP_TABLE_OWNER_PID, 0);
        if size > 0 {
            let mut buf = vec![0u8; size as usize];
            if GetExtendedUdpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET as u32,
                UDP_TABLE_OWNER_PID,
                0,
            ) == 0
            {
                let table = &*(buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(
                    table.table.as_ptr() as *const MIB_UDPROW_OWNER_PID,
                    table.dwNumEntries as usize,
                );
                for r in rows {
                    let port = u16::from_be((r.dwLocalPort & 0xffff) as u16);
                    if port > 0 {
                        sets.entry(r.dwOwningPid).or_default().insert(PortInfo {
                            port,
                            proto: PortProto::Udp,
                            local_addr: Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes()).to_string(),
                        });
                    }
                }
            }
        }
    }

    // UDP IPv6
    unsafe {
        let mut size = 0u32;
        GetExtendedUdpTable(null_mut(), &mut size, 0, AF_INET6 as u32, UDP_TABLE_OWNER_PID, 0);
        if size > 0 {
            let mut buf = vec![0u8; size as usize];
            if GetExtendedUdpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET6 as u32,
                UDP_TABLE_OWNER_PID,
                0,
            ) == 0
            {
                let table = &*(buf.as_ptr() as *const MIB_UDP6TABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(
                    table.table.as_ptr() as *const MIB_UDP6ROW_OWNER_PID,
                    table.dwNumEntries as usize,
                );
                for r in rows {
                    let port = u16::from_be((r.dwLocalPort & 0xffff) as u16);
                    if port > 0 {
                        sets.entry(r.dwOwningPid).or_default().insert(PortInfo {
                            port,
                            proto: PortProto::Udp,
                            local_addr: Ipv6Addr::from(r.ucLocalAddr).to_string(),
                        });
                    }
                }
            }
        }
    }

    sets.into_iter()
        .map(|(pid, set)| (pid, set.into_iter().collect()))
        .collect()
}
