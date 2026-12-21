#![allow(non_camel_case_types)]

use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write as _;
use std::mem::{MaybeUninit, size_of};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::format::{
    derive_group_name, is_system_path, looks_like_version, summarize_command_argv,
};
use crate::model::{
    CoreCluster, CoreUsage, CpuMetrics, DiskMetrics, GpuMetrics, Hardware, HostInfo,
    MemoryMetrics, MemoryPressure, NetMetrics, PortInfo, PortProto, PowerMetrics,
    ProcessDetail, ProcessInfo, ProcessState, ProcessText, SampleMeta, Snapshot, ThermalState,
};
use crate::platform::{
    NetCounter, PlatformBackend, ProcessAction, SampleOptions, net_metrics, share_of_machine,
    stale_pid,
};

mod hardware;
use hardware::{IoReportSampler, detect_gpu_name, read_iokit_battery, read_iokit_disk_totals,
    read_iokit_gpu_util, read_smart_battery_system_watts};

const PROC_PIDLISTFDS: c_int = 1;
const PROC_PIDTASKALLINFO: c_int = 2;
const PROC_PIDFDSOCKETINFO: c_int = 3;
const PROC_PIDVNODEPATHINFO: c_int = 9;
const PROC_PIDUNIQIDENTIFIERINFO: c_int = 17;
const KINFO_PROC_SIZE: usize = 648;
const ZOMBIE: u32 = 5;
const PROX_FDTYPE_SOCKET: u32 = 2;
const RUSAGE_INFO_V4: c_int = 4;
const SOCKINFO_IN: i32 = 1;
const SOCKINFO_TCP: i32 = 2;
const TSI_S_LISTEN: i32 = 1;
const INI_IPV4: u8 = 0x1;
const INI_IPV6: u8 = 0x2;
const RTM_IFINFO2: u8 = 18;
const NET_RT_IFLIST2: c_int = 6;
const NETLINK_GENERIC: c_int = 0;
const IFMIB_IFDATA: c_int = 2;
const IFDATA_GENERAL: c_int = 1;
const KERN_PROCARGS2: c_int = 49;
const PROCESSOR_CPU_LOAD_INFO: c_int = 2;
const HOST_VM_INFO64: c_int = 4;
const CPU_STATE_USER: usize = 0;
const CPU_STATE_SYSTEM: usize = 1;
const CPU_STATE_IDLE: usize = 2;
const CPU_STATE_NICE: usize = 3;
const CPU_STATE_MAX: usize = 4;

type mach_port_t = u32;
type mach_msg_type_number_t = u32;
type natural_t = u32;
type kern_return_t = c_int;

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[repr(C)]
#[derive(Default)]
struct XswUsage {
    xsu_total: u64,
    xsu_avail: u64,
    xsu_used: u64,
    xsu_pagesize: u32,
    xsu_encrypted: u8,
    _pad: [u8; 3],
}

#[repr(C)]
#[derive(Default)]
struct VmStatistics64 {
    free_count: natural_t,
    active_count: natural_t,
    inactive_count: natural_t,
    wire_count: natural_t,
    zero_fill_count: u64,
    reactivations: u64,
    pageins: u64,
    pageouts: u64,
    faults: u64,
    cow_faults: u64,
    lookups: u64,
    hits: u64,
    purges: u64,
    purgeable_count: natural_t,
    speculative_count: natural_t,
    decompressions: u64,
    compressions: u64,
    swapins: u64,
    swapouts: u64,
    compressor_page_count: natural_t,
    throttled_count: natural_t,
    external_page_count: natural_t,
    internal_page_count: natural_t,
    total_uncompressed_pages_in_compressor: u64,
}

unsafe extern "C" {
    fn proc_pidinfo(
        pid: c_int,
        flavor: c_int,
        arg: u64,
        buffer: *mut c_void,
        buffersize: c_int,
    ) -> c_int;
    fn proc_pidfdinfo(
        pid: c_int,
        fd: c_int,
        flavor: c_int,
        buffer: *mut c_void,
        buffersize: c_int,
    ) -> c_int;
    fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;

    fn mach_host_self() -> mach_port_t;
    fn mach_task_self() -> mach_port_t;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> kern_return_t;
    fn host_processor_info(
        host: mach_port_t,
        flavor: c_int,
        out_processor_count: *mut natural_t,
        out_processor_info: *mut *mut c_int,
        out_processor_info_cnt: *mut mach_msg_type_number_t,
    ) -> kern_return_t;
    fn host_statistics64(
        host_priv: mach_port_t,
        flavor: c_int,
        host_info_out: *mut c_int,
        host_info_out_cnt: *mut mach_msg_type_number_t,
    ) -> kern_return_t;
    fn vm_deallocate(target_task: mach_port_t, address: usize, size: usize) -> kern_return_t;

    fn notify_register_check(name: *const c_char, out_token: *mut c_int) -> u32;
    fn notify_get_state(token: c_int, state64: *mut u64) -> u32;
    fn notify_cancel(token: c_int) -> u32;
}

struct CachedProc {
    start_id: u64,
    exec_id: u32,
    comm: [u8; 16],
    text: Arc<ProcessText>,
    ports: Vec<PortInfo>,
    owner: Option<u32>,
    threads: u32,
    /// CPU time and bytes read and written, the last time they were readable.
    usage: Option<[u64; 3]>,
    seen_at: u64,
}

/// Takes about a tenth of a second to set up, so this waits until it is needed.
struct Sensors {
    thermal_token: Option<c_int>,
    ioreport: Option<IoReportSampler>,
    gpu_name: String,
}

pub struct MacosBackend {
    host_info: HostInfo,
    page_size: u64,
    timebase_numer: u64,
    timebase_denom: u64,
    my_uid: u32,
    self_pid: u32,
    perf_clusters: Option<(String, u32, String, u32)>,
    prev_core_ticks: Vec<[u32; 4]>,
    prev_disk_totals: Option<(u64, u64)>,
    prev_net_totals: HashMap<String, (u64, u64)>,
    prev_sample_time: Option<Instant>,
    procs: HashMap<u32, CachedProc>,
    uid_cache: HashMap<u32, String>,
    sensors: Option<Sensors>,
    tick_index: u64,
    fd_buf: Vec<u8>,
}

impl Sensors {
    fn new(cpu_brand: &str) -> Self {
        let thermal_token = unsafe {
            let key = CString::new("com.apple.system.thermalpressurelevel").unwrap();
            let mut tok: c_int = 0;
            if notify_register_check(key.as_ptr(), &mut tok) == 0 {
                Some(tok)
            } else {
                None
            }
        };
        Self {
            thermal_token,
            ioreport: IoReportSampler::try_new(),
            gpu_name: detect_gpu_name().unwrap_or_else(|| cpu_brand.to_owned()),
        }
    }

    fn gpu_and_power(&mut self) -> (Option<GpuMetrics>, Option<PowerMetrics>) {
        let (ior_gpu_util, ior_power) = match self.ioreport.as_mut() {
            Some(ior) => ior.sample(),
            None => (None, None),
        };

        let gpu = if let Some(util) = ior_gpu_util {
            Some(GpuMetrics {
                name: self.gpu_name.clone(),
                util_pct: util,
                freq_mhz: None,
                mem_used_bytes: None,
                mem_total_bytes: None,
                temp_c: None,
                source: "IOReport",
            })
        } else {
            read_iokit_gpu_util(&self.gpu_name)
        };

        let sys_watts = read_smart_battery_system_watts();
        let power = match (ior_power, sys_watts) {
            (Some(mut p), Some(sw)) => {
                if p.total_watts.is_none() {
                    p.total_watts = Some(sw);
                    p.source = "SmartBattery+IOReport";
                }
                Some(p)
            }
            (Some(p), None) => Some(p),
            (None, Some(sw)) => Some(PowerMetrics {
                cpu_watts: None,
                gpu_watts: None,
                ane_watts: None,
                dram_watts: None,
                total_watts: Some(sw),
                source: "SmartBattery",
            }),
            (None, None) => None,
        };

        (gpu, power)
    }

    fn thermal(&self) -> ThermalState {
        let Some(tok) = self.thermal_token else {
            return ThermalState::Unknown;
        };
        let mut state: u64 = 0;
        let rc = unsafe { notify_get_state(tok, &mut state) };
        if rc != 0 {
            return ThermalState::Unknown;
        }
        match state {
            0 => ThermalState::Nominal,
            1 => ThermalState::Fair,
            2 => ThermalState::Serious,
            _ => ThermalState::Critical,
        }
    }
}

impl Drop for Sensors {
    fn drop(&mut self) {
        if let Some(tok) = self.thermal_token {
            unsafe { notify_cancel(tok) };
        }
    }
}

impl MacosBackend {
    pub fn new() -> Self {
        let mut tb = MachTimebaseInfo { numer: 1, denom: 1 };
        unsafe { mach_timebase_info(&mut tb) };
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        let my_uid = unsafe { libc::getuid() };
        let self_pid = std::process::id();

        let hostname = get_hostname();
        let os_version = sysctl_string("kern.osproductversion")
            .or_else(|| sysctl_string("kern.osrelease"))
            .unwrap_or_default();
        let cpu_brand = sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|| "Apple Silicon".to_string());
        let logical_cores = sysctl_u32("hw.logicalcpu").unwrap_or(1);
        let physical_cores = sysctl_u32("hw.physicalcpu").unwrap_or(logical_cores);

        let mut uid_cache = HashMap::new();
        let current_user = lookup_uid(my_uid, &mut uid_cache);

        let perf_clusters = detect_perf_clusters(logical_cores);

        let host_info = HostInfo {
            hostname,
            os_name: "macOS".to_string(),
            os_version,
            cpu_brand,
            current_user,
            uptime_secs: read_uptime_secs(),
            logical_cores,
            physical_cores,
        };

        Self {
            host_info,
            page_size,
            timebase_numer: tb.numer as u64,
            timebase_denom: tb.denom.max(1) as u64,
            my_uid,
            self_pid,
            perf_clusters,
            prev_core_ticks: Vec::new(),
            prev_disk_totals: None,
            prev_net_totals: HashMap::new(),
            prev_sample_time: None,
            procs: HashMap::new(),
            uid_cache,
            sensors: None,
            tick_index: 0,
            fd_buf: vec![0u8; 8 * 512],
        }
    }

    fn ticks_to_ns(&self, ticks: u64) -> u64 {
        ((ticks as u128 * self.timebase_numer as u128) / self.timebase_denom as u128) as u64
    }

    fn sample_cpu(&mut self) -> CpuMetrics {
        let mut cpu_count: natural_t = 0;
        let mut info_ptr: *mut c_int = null_mut();
        let mut info_cnt: mach_msg_type_number_t = 0;

        let kr = unsafe {
            host_processor_info(
                mach_host_self(),
                PROCESSOR_CPU_LOAD_INFO,
                &mut cpu_count,
                &mut info_ptr,
                &mut info_cnt,
            )
        };

        let mut cores = Vec::new();
        let mut tot_user: u64 = 0;
        let mut tot_sys: u64 = 0;
        let mut tot_idle: u64 = 0;
        let mut tot_nice: u64 = 0;

        if kr == 0 && !info_ptr.is_null() {
            let n = cpu_count as usize;
            let slice = unsafe { std::slice::from_raw_parts(info_ptr as *const u32, info_cnt as usize) };
            let mut curr_ticks = Vec::with_capacity(n);

            for i in 0..n {
                let base = i * CPU_STATE_MAX;
                if base + CPU_STATE_MAX > slice.len() {
                    break;
                }
                let t = [
                    slice[base + CPU_STATE_USER],
                    slice[base + CPU_STATE_SYSTEM],
                    slice[base + CPU_STATE_IDLE],
                    slice[base + CPU_STATE_NICE],
                ];
                curr_ticks.push(t);

                if let Some(prev) = self.prev_core_ticks.get(i) {
                    let du = t[0].wrapping_sub(prev[0]) as u64;
                    let ds = t[1].wrapping_sub(prev[1]) as u64;
                    let di = t[2].wrapping_sub(prev[2]) as u64;
                    let dn = t[3].wrapping_sub(prev[3]) as u64;
                    let sum = du + ds + di + dn;
                    let (u_pct, s_pct, pct) = if sum > 0 {
                        (
                            ((du + dn) as f64 / sum as f64 * 100.0) as f32,
                            (ds as f64 / sum as f64 * 100.0) as f32,
                            ((du + ds + dn) as f64 / sum as f64 * 100.0) as f32,
                        )
                    } else {
                        (0.0, 0.0, 0.0)
                    };
                    tot_user += du;
                    tot_sys += ds;
                    tot_idle += di;
                    tot_nice += dn;
                    cores.push(CoreUsage {
                        index: i as u32,
                        usage_pct: pct,
                        user_pct: u_pct,
                        sys_pct: s_pct,
                    });
                } else {
                    cores.push(CoreUsage {
                        index: i as u32,
                        usage_pct: 0.0,
                        user_pct: 0.0,
                        sys_pct: 0.0,
                    });
                }
            }

            self.prev_core_ticks = curr_ticks;
            let bytes = (info_cnt as usize) * size_of::<c_int>();
            unsafe { vm_deallocate(mach_task_self(), info_ptr as usize, bytes) };
        }

        let sum = tot_user + tot_sys + tot_idle + tot_nice;
        let (user_pct, sys_pct, idle_pct, total_pct) = if sum > 0 {
            let u = ((tot_user + tot_nice) as f64 / sum as f64 * 100.0) as f32;
            let s = (tot_sys as f64 / sum as f64 * 100.0) as f32;
            let id = (tot_idle as f64 / sum as f64 * 100.0) as f32;
            (u, s, id, (u + s).min(100.0))
        } else {
            (0.0, 0.0, 100.0, 0.0)
        };

        let mut clusters = Vec::new();
        if let Some((ref p_name, p_cnt, ref e_name, e_cnt)) = self.perf_clusters {
            let e_n = e_cnt as usize;
            let p_n = p_cnt as usize;
            if cores.len() == e_n + p_n {
                let e_avg = cores[..e_n].iter().map(|c| c.usage_pct).sum::<f32>() / e_n.max(1) as f32;
                let p_avg = cores[e_n..].iter().map(|c| c.usage_pct).sum::<f32>() / p_n.max(1) as f32;
                clusters.push(CoreCluster {
                    name: p_name.clone(),
                    short_label: "P".to_string(),
                    core_count: p_cnt,
                    usage_pct: p_avg,
                });
                clusters.push(CoreCluster {
                    name: e_name.clone(),
                    short_label: "E".to_string(),
                    core_count: e_cnt,
                    usage_pct: e_avg,
                });
            }
        }

        let mut load = [0.0f64; 3];
        unsafe { libc::getloadavg(load.as_mut_ptr(), 3) };

        CpuMetrics {
            total_pct,
            user_pct,
            sys_pct,
            idle_pct,
            exited_pct: 0.0,
            load_avg: load,
            cores,
            clusters,
        }
    }

    fn sample_memory(&self) -> MemoryMetrics {
        let total_bytes = sysctl_u64("hw.memsize").unwrap_or(0);
        let mut vm = VmStatistics64::default();
        let mut cnt = (size_of::<VmStatistics64>() / size_of::<natural_t>()) as mach_msg_type_number_t;
        let kr = unsafe {
            host_statistics64(
                mach_host_self(),
                HOST_VM_INFO64,
                (&mut vm as *mut VmStatistics64).cast(),
                &mut cnt,
            )
        };

        let (used_bytes, active_bytes, wired_bytes, cached_bytes, compressed_bytes) = if kr == 0 {
            let ps = self.page_size;
            let app_pages = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64);
            let wired = (vm.wire_count as u64).saturating_mul(ps);
            let compressed = (vm.compressor_page_count as u64).saturating_mul(ps);
            let cached = ((vm.external_page_count as u64) + (vm.purgeable_count as u64)).saturating_mul(ps);
            let active = (vm.active_count as u64).saturating_mul(ps);
            let used = app_pages.saturating_mul(ps).saturating_add(wired).saturating_add(compressed);
            (used.min(total_bytes), active, wired, cached, compressed)
        } else {
            (0, 0, 0, 0, 0)
        };

        let swap = read_swap_usage();
        let pressure = match sysctl_u32("kern.memorystatus_vm_pressure_level").unwrap_or(1) {
            4.. => MemoryPressure::Critical,
            2..=3 => MemoryPressure::Warning,
            _ => MemoryPressure::Normal,
        };

        MemoryMetrics {
            total_bytes,
            used_bytes,
            available_bytes: total_bytes.saturating_sub(used_bytes),
            active_bytes,
            wired_bytes,
            cached_bytes,
            compressed_bytes,
            swap_total_bytes: swap.xsu_total,
            swap_used_bytes: swap.xsu_used,
            pressure,
        }
    }

    fn sample_disk(&mut self, dt: f64) -> DiskMetrics {
        let (total_r, total_w) = read_iokit_disk_totals();
        let (r_bps, w_bps) = if let Some((pr, pw)) = self.prev_disk_totals {
            if dt > 0.001 {
                (
                    total_r.saturating_sub(pr) as f64 / dt,
                    total_w.saturating_sub(pw) as f64 / dt,
                )
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        self.prev_disk_totals = Some((total_r, total_w));

        DiskMetrics {
            read_bytes_per_sec: r_bps,
            write_bytes_per_sec: w_bps,
            total_read_bytes: total_r,
            total_write_bytes: total_w,
        }
    }

    fn sample_net(&mut self, dt: f64) -> NetMetrics {
        net_metrics(read_net_interfaces(), &mut self.prev_net_totals, dt)
    }

    /// `full` also refreshes what rarely changes: ports, thread counts and programs
    /// replaced by another one of the same name.
    fn sample_processes(&mut self, dt: f64, full: bool) -> (Vec<ProcessInfo>, u32, usize, u64, f32) {
        let listed = read_kern_procs();
        let mut processes = Vec::with_capacity(listed.len() / KINFO_PROC_SIZE);
        let mut total_threads: u32 = 0;
        let mut running_count: usize = 0;
        let mut self_rss: u64 = 0;
        let mut self_cpu: f32 = 0.0;
        let mut usage = [0u8; 296];

        for record in listed.as_chunks::<KINFO_PROC_SIZE>().0 {
            let (pid, proc) = KernProc::parse(record);
            let pid_raw = pid as c_int;
            if pid_raw <= 0 {
                continue;
            }
            let start_id = start_id(proc.start_secs, proc.start_micros);

            // Without elevated access, macOS only describes our own live processes in
            // full. Everything else still has an identity, just no resource usage.
            let readable = proc.status != ZOMBIE && (self.my_uid == 0 || proc.uid == self.my_uid);
            let restricted = !(readable
                && unsafe {
                    proc_pid_rusage(pid_raw, RUSAGE_INFO_V4, usage.as_mut_ptr().cast()) == 0
                });
            if restricted {
                usage.fill(0);
            }
            // rusage_info_v4: user @ 16, system @ 24, resident @ 64, footprint @ 72,
            // disk read @ 144, disk written @ 152 (all u64)
            let field = |at| read_u64_le(&usage, at);
            let cpu_ns = self.ticks_to_ns(field(16).saturating_add(field(24)));
            let (rss_bytes, footprint) = (field(64), field(72));
            let (disk_read, disk_write) = (field(144), field(152));
            let mem_bytes = if footprint > 0 { footprint } else { rss_bytes };

            let known = self.procs.remove(&pid).filter(|p| p.start_id == start_id);
            let (cpu_pct, disk_read_bps, disk_write_bps) = match known.as_ref().and_then(|p| p.usage) {
                Some([cpu, read, written]) if dt > 0.001 && !restricted => (
                    (cpu_ns.saturating_sub(cpu) as f64 / (dt * 1e9) * 100.0) as f32,
                    disk_read.saturating_sub(read) as f64 / dt,
                    disk_write.saturating_sub(written) as f64 / dt,
                ),
                _ => (0.0, 0.0, 0.0),
            };

            let state = match proc.status {
                1 => ProcessState::Idle,
                // macOS marks nearly every live process runnable, so CPU use decides.
                2 if restricted => ProcessState::Unknown,
                2 if cpu_pct >= 0.5 => ProcessState::Running,
                2 | 3 => ProcessState::Sleeping,
                4 => ProcessState::Stopped,
                ZOMBIE => ProcessState::Zombie,
                _ => ProcessState::Unknown,
            };
            if state == ProcessState::Running {
                running_count += 1;
            }
            if pid == self.self_pid {
                self_rss = mem_bytes;
                self_cpu = cpu_pct;
            }

            let exec_id = match &known {
                Some(p) if !full && p.comm == proc.comm => p.exec_id,
                _ => read_exec_id(pid_raw),
            };
            let (mut cached, fresh) = match known {
                Some(p) if p.exec_id == exec_id => (p, false),
                old => {
                    let mut new = self.describe(pid_raw, &proc);
                    // A process that replaced its program keeps its open sockets.
                    new.ports = old.map(|p| p.ports).unwrap_or_default();
                    (new, true)
                }
            };
            if (full || fresh) && !restricted {
                cached.threads = read_task_info(pid_raw).map_or(0, |info| read_u32_le(&info, 136 + 84));
            }
            if full && !restricted {
                cached.ports = scan_proc_ports(pid_raw, &mut self.fd_buf);
            }
            cached.exec_id = exec_id;
            cached.comm = proc.comm;
            cached.usage = (!restricted).then_some([cpu_ns, disk_read, disk_write]);
            cached.seen_at = self.tick_index;
            total_threads = total_threads.saturating_add(cached.threads);

            processes.push(ProcessInfo {
                pid,
                start_id,
                restricted,
                ppid: proc.ppid,
                uid: proc.uid,
                text: cached.text.clone(),
                state,
                cpu_pct,
                mem_bytes,
                mem_is_footprint: footprint > 0,
                rss_bytes,
                disk_read_bps,
                disk_write_bps,
                threads: cached.threads,
                start_time_secs: proc.start_secs,
                cpu_time_secs: cpu_ns as f64 / 1e9,
                ports: cached.ports.clone(),
                is_mine: proc.uid == self.my_uid,
                owner: cached.owner,
            });
            self.procs.insert(pid, cached);
        }
        self.procs.retain(|_, p| p.seen_at == self.tick_index);

        (processes, total_threads, running_count, self_rss, self_cpu)
    }

    fn describe(&mut self, pid: c_int, proc: &KernProc) -> CachedProc {
        let exe_path = read_proc_pidpath(pid);
        let argv = read_proc_argv(pid).unwrap_or_default();
        let last = |path: &str| path.rsplit('/').next().unwrap_or_default().trim().to_owned();
        // proc_bsdinfo has a longer name @ 64 ([u8; 32]), but not for other users' processes.
        let long_name = read_task_info(pid).map(|info| read_cstr_slice(&info[64..96]));
        let mut name = [long_name.unwrap_or_default(), read_cstr_slice(&proc.comm), last(&exe_path)]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or_else(|| "unknown".to_owned());
        if looks_like_version(&name)
            && let Some(base) = argv.first().map(|a| last(a))
            && !base.is_empty()
            && !looks_like_version(&base)
        {
            name = base;
        }
        let cmdline = if argv.is_empty() { exe_path.clone() } else { argv.join(" ") };
        let group = derive_group_name(&name, &exe_path);
        let launched = proc.ppid == 1 && proc.uid == self.my_uid;
        let (owner, group) = launched
            .then(|| read_owner(pid, &exe_path, &group))
            .flatten()
            .map_or((None, group), |(pid, app)| (Some(pid), app));
        CachedProc {
            start_id: start_id(proc.start_secs, proc.start_micros),
            exec_id: 0,
            comm: proc.comm,
            text: Arc::new(ProcessText {
                user: lookup_uid(proc.uid, &mut self.uid_cache),
                cmd_summary: summarize_command_argv(&name, &exe_path, &argv),
                name,
                group,
                exe_path,
                cmdline,
            }),
            ports: Vec::new(),
            owner,
            threads: 0,
            usage: None,
            seen_at: 0,
        }
    }
}

impl PlatformBackend for MacosBackend {
    fn sample(&mut self, opts: SampleOptions) -> Snapshot {
        let t0 = Instant::now();
        let dt = self
            .prev_sample_time
            .map(|p| t0.duration_since(p).as_secs_f64())
            .unwrap_or(0.0);
        self.prev_sample_time = Some(t0);

        let scan_ports = opts.force_port_scan || self.tick_index == 0 || self.tick_index.is_multiple_of(4);

        self.host_info.uptime_secs = read_uptime_secs();
        let cpu = self.sample_cpu();
        let memory = self.sample_memory();
        let disk = self.sample_disk(dt);
        let net = self.sample_net(dt);
        let (mut processes, total_threads, running_processes, self_rss_bytes, self_cpu_pct) =
            self.sample_processes(dt, scan_ports);

        let self_cpu_pct = share_of_machine(&mut processes, self_cpu_pct, self.host_info.logical_cores);
        let total_processes = processes.len();
        let sample_duration_us = t0.elapsed().as_micros() as u64;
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
                sample_duration_us,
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
        let cpu_brand = &self.host_info.cpu_brand;
        let sensors = self.sensors.get_or_insert_with(|| Sensors::new(cpu_brand));
        let (gpu, power) = sensors.gpu_and_power();
        Hardware {
            gpu,
            power,
            thermal: sensors.thermal(),
            battery: read_iokit_battery(),
        }
    }

    fn inspect(&mut self, pid: u32, snap: &Snapshot) -> Option<ProcessDetail> {
        let p = snap.processes.iter().find(|p| p.pid == pid)?;
        let pid_raw = pid as c_int;

        let cwd = read_proc_cwd(pid_raw);
        let ports = scan_proc_ports(pid_raw, &mut self.fd_buf);
        let open_fds = list_fds(pid_raw, &mut self.fd_buf).map(|n| n as u32);

        let mut rusage_buf = [0u8; 296];
        let (disk_r, disk_w, fp) = unsafe {
            if proc_pid_rusage(pid_raw, RUSAGE_INFO_V4, rusage_buf.as_mut_ptr().cast()) == 0 {
                (
                    read_u64_le(&rusage_buf, 144),
                    read_u64_le(&rusage_buf, 152),
                    read_u64_le(&rusage_buf, 72),
                )
            } else {
                (0, 0, p.mem_bytes)
            }
        };

        let nice = unsafe {
            *libc::__error() = 0;
            let prio = libc::getpriority(libc::PRIO_PROCESS, pid);
            if *libc::__error() == 0 { Some(prio) } else { None }
        };

        let mut parent_chain = Vec::new();
        let mut cur_ppid = p.ppid;
        for _ in 0..8 {
            if cur_ppid == 0 {
                break;
            }
            if let Some(parent) = snap.processes.iter().find(|x| x.pid == cur_ppid) {
                parent_chain.push((parent.pid, parent.name.clone()));
                if parent.ppid == cur_ppid {
                    break;
                }
                cur_ppid = parent.ppid;
            } else {
                parent_chain.push((cur_ppid, "?".to_string()));
                break;
            }
        }

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let uptime_secs = (p.start_time_secs > 0 && now_secs >= p.start_time_secs)
            .then(|| now_secs - p.start_time_secs);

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
            mem_footprint_bytes: if fp > 0 { fp } else { p.mem_bytes },
            mem_rss_bytes: p.rss_bytes,
            disk_read_total: disk_r,
            disk_write_total: disk_w,
            open_fds,
            threads: p.threads,
            nice,
            cpu_pct: p.cpu_pct,
            cpu_time_secs: p.cpu_time_secs,
            uptime_secs,
        })
    }

    fn act(&mut self, pid: u32, start_id: u64, action: ProcessAction) -> Result<String, String> {
        if read_start_id(pid) != Some(start_id) {
            return Err(stale_pid(pid));
        }
        let rc = unsafe {
            match action {
                ProcessAction::Terminate => libc::kill(pid as c_int, libc::SIGTERM),
                ProcessAction::Kill => libc::kill(pid as c_int, libc::SIGKILL),
                ProcessAction::Stop => libc::kill(pid as c_int, libc::SIGSTOP),
                ProcessAction::Continue => libc::kill(pid as c_int, libc::SIGCONT),
                ProcessAction::Renice(val) => libc::setpriority(libc::PRIO_PROCESS, pid, val),
            }
        };
        if rc == 0 {
            let label = match action {
                ProcessAction::Terminate => format!("Sent SIGTERM to PID {}", pid),
                ProcessAction::Kill => format!("Sent SIGKILL to PID {}", pid),
                ProcessAction::Stop => format!("Paused PID {} (SIGSTOP)", pid),
                ProcessAction::Continue => format!("Resumed PID {} (SIGCONT)", pid),
                ProcessAction::Renice(v) => format!("Set nice={} for PID {}", v, pid),
            };
            Ok(label)
        } else {
            let err = std::io::Error::last_os_error();
            Err(format!("Action failed for PID {}: {}", pid, err))
        }
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), String> {
        let mut child = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("pbcopy failed: {}", e))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| format!("pbcopy write failed: {}", e))?;
        }
        let status = child.wait().map_err(|e| format!("pbcopy wait failed: {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err("pbcopy exited with error".to_string())
        }
    }
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn read_i32_le(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn read_cstr_slice(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

fn get_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc == 0 {
        let s = read_cstr_slice(&buf);
        s.strip_suffix(".local").unwrap_or(&s).to_string()
    } else {
        "mac".to_string()
    }
}

fn sysctl_string(name: &str) -> Option<String> {
    let cname = CString::new(name).ok()?;
    let mut size: usize = 0;
    let rc = unsafe { libc::sysctlbyname(cname.as_ptr(), null_mut(), &mut size, null_mut(), 0) };
    if rc != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctlbyname(cname.as_ptr(), buf.as_mut_ptr().cast(), &mut size, null_mut(), 0)
    };
    if rc != 0 {
        return None;
    }
    Some(read_cstr_slice(&buf[..size]))
}

fn sysctl_u32(name: &str) -> Option<u32> {
    let cname = CString::new(name).ok()?;
    let mut val: u32 = 0;
    let mut size = size_of::<u32>();
    let rc = unsafe {
        libc::sysctlbyname(cname.as_ptr(), (&mut val as *mut u32).cast(), &mut size, null_mut(), 0)
    };
    if rc == 0 { Some(val) } else { None }
}

fn sysctl_u64(name: &str) -> Option<u64> {
    let cname = CString::new(name).ok()?;
    let mut val: u64 = 0;
    let mut size = size_of::<u64>();
    let rc = unsafe {
        libc::sysctlbyname(cname.as_ptr(), (&mut val as *mut u64).cast(), &mut size, null_mut(), 0)
    };
    if rc == 0 { Some(val) } else { None }
}

fn detect_perf_clusters(logical_cores: u32) -> Option<(String, u32, String, u32)> {
    let n0 = sysctl_u32("hw.perflevel0.logicalcpu")?;
    let n1 = sysctl_u32("hw.perflevel1.logicalcpu")?;
    if n0 == 0 || n1 == 0 || n0 + n1 != logical_cores {
        return None;
    }
    let name0 = sysctl_string("hw.perflevel0.name").unwrap_or_else(|| "Performance".to_string());
    let name1 = sysctl_string("hw.perflevel1.name").unwrap_or_else(|| "Efficiency".to_string());
    Some((name0, n0, name1, n1))
}

fn read_uptime_secs() -> u64 {
    let mut tv = MaybeUninit::<libc::timeval>::uninit();
    let mut size = size_of::<libc::timeval>();
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            tv.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
            0,
        )
    };
    if rc != 0 {
        return 0;
    }
    let tv = unsafe { tv.assume_init() };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(tv.tv_sec.max(0) as u64)
}

fn read_swap_usage() -> XswUsage {
    let Ok(cname) = CString::new("vm.swapusage") else {
        return XswUsage::default();
    };
    let mut swap = XswUsage::default();
    let mut size = size_of::<XswUsage>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            (&mut swap as *mut XswUsage).cast(),
            &mut size,
            null_mut(),
            0,
        )
    };
    if rc == 0 { swap } else { XswUsage::default() }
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

fn read_proc_pidpath(pid: c_int) -> String {
    let mut buf = [0u8; 4096];
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n > 0 {
        String::from_utf8_lossy(&buf[..n as usize]).into_owned()
    } else {
        String::new()
    }
}

/// The app that a helper started by launchd works for, the way Activity Monitor
/// sees it. Web pages and crash reporters run in such helpers, for example.
fn read_owner(pid: c_int, exe: &str, group: &str) -> Option<(u32, String)> {
    type Responsible = unsafe extern "C" fn(c_int) -> c_int;
    static LOOKUP: OnceLock<Option<Responsible>> = OnceLock::new();
    let system = is_system_path(exe);
    if !(if system { exe.contains("/XPCServices/") } else { exe.contains(".app/") }) {
        return None;
    }
    // Not in the public headers, so do without it where it is missing.
    let lookup = (*LOOKUP.get_or_init(|| unsafe {
        let name = c"responsibility_get_pid_responsible_for_pid";
        let found = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        (!found.is_null()).then(|| std::mem::transmute::<*mut c_void, Responsible>(found))
    }))?;
    let owner = unsafe { lookup(pid) };
    if owner <= 1 || owner == pid {
        return None;
    }
    let path = read_proc_pidpath(owner);
    if path.is_empty() || is_system_path(&path) {
        return None;
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    let app = derive_group_name(name, &path);
    // An app started from a terminal is an app of its own, not a helper of the terminal.
    (system || exe.contains("/Frameworks/") || app == group).then_some((owner as u32, app))
}

fn read_proc_argv(pid: c_int) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, KERN_PROCARGS2, pid];
    let mut size: usize = 8192;
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            null_mut(),
            0,
        )
    };
    if rc != 0 || size < 8 {
        return None;
    }
    let argc = i32::from_ne_bytes(buf[0..4].try_into().ok()?);
    if argc <= 0 || argc > 512 {
        return None;
    }

    let data = &buf[..size];
    let mut pos = 4usize;
    while pos < data.len() && data[pos] != 0 {
        pos += 1;
    }
    while pos < data.len() && data[pos] == 0 {
        pos += 1;
    }

    let mut args = Vec::with_capacity(argc.min(16) as usize);
    let mut remaining = argc;
    while pos < data.len() && remaining > 0 {
        let start = pos;
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        if pos > start {
            args.push(String::from_utf8_lossy(&data[start..pos]).into_owned());
        }
        remaining -= 1;
        pos += 1;
    }
    if args.is_empty() { None } else { Some(args) }
}

pub(super) fn read_proc_cwd(pid: c_int) -> Option<String> {
    let mut buf = [0u8; 2352];
    let n = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDVNODEPATHINFO,
            0,
            buf.as_mut_ptr().cast(),
            buf.len() as c_int,
        )
    };
    if n != buf.len() as c_int {
        return None;
    }
    let s = read_cstr_slice(&buf[152..152 + 1024]);
    if s.is_empty() { None } else { Some(s) }
}

/// Read a process's descriptor table into `buf` and return the number of entries.
/// Asking only for the size is not enough, because the kernel adds spare slots to it.
fn list_fds(pid: c_int, buf: &mut Vec<u8>) -> Option<usize> {
    loop {
        let filled = unsafe {
            *libc::__error() = 0;
            proc_pidinfo(pid, PROC_PIDLISTFDS, 0, buf.as_mut_ptr().cast(), buf.len() as c_int)
        };
        if filled <= 0 {
            return (unsafe { *libc::__error() } == 0).then_some(0);
        }
        if (filled as usize) < buf.len() {
            return Some(filled as usize / 8);
        }
        buf.resize(buf.len() * 2, 0);
    }
}

/// Changes whenever a process replaces its program with exec, while its PID and
/// start time stay the same. Zero when the kernel does not provide it.
fn read_exec_id(pid: c_int) -> u32 {
    // proc_uniqidentifierinfo: uuid @ 0 ([u8;16]), uniqueid @ 16, puniqueid @ 24, idversion @ 32 (i32)
    let mut buf = [0u8; 56];
    let n = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDUNIQIDENTIFIERINFO,
            0,
            buf.as_mut_ptr().cast(),
            buf.len() as c_int,
        )
    };
    if n == buf.len() as c_int { read_u32_le(&buf, 32) } else { 0 }
}

fn start_id(secs: u64, micros: u64) -> u64 {
    secs.wrapping_mul(1_000_000).wrapping_add(micros)
}

/// What the kernel reports about every process, including other users' and zombies.
struct KernProc {
    status: u32,
    ppid: u32,
    uid: u32,
    start_secs: u64,
    start_micros: u64,
    comm: [u8; 16],
}

impl KernProc {
    /// `entry` is a kinfo_proc: starttime @ 0 (timeval), stat @ 36 (i8), pid @ 40 (i32),
    /// comm @ 243 ([u8;17]), cr_uid @ 420 (u32), ppid @ 560 (i32)
    fn parse(entry: &[u8]) -> (u32, Self) {
        let this = Self {
            status: entry[36] as u32,
            ppid: read_u32_le(entry, 560),
            uid: read_u32_le(entry, 420),
            start_secs: read_u64_le(entry, 0),
            start_micros: read_u32_le(entry, 8) as u64,
            comm: entry[243..259].try_into().unwrap(),
        };
        (read_u32_le(entry, 40), this)
    }
}

fn sysctl_bytes(mib: &mut [c_int]) -> Option<Vec<u8>> {
    let len = mib.len() as u32;
    let mut size = 0usize;
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), len, null_mut(), &mut size, null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    size += size / 8; // Leave room for entries added between the two calls.
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctl(mib.as_mut_ptr(), len, buf.as_mut_ptr().cast(), &mut size, null_mut(), 0)
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

/// An array of kinfo_proc, one for each process on the system.
fn read_kern_procs() -> Vec<u8> {
    sysctl_bytes(&mut [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL]).unwrap_or_default()
}

/// proc_taskallinfo: proc_bsdinfo @ 0, then proc_taskinfo @ 136 with threadnum @ 84 (i32)
fn read_task_info(pid: c_int) -> Option<[u8; 232]> {
    let mut buf = [0u8; 232];
    let size = buf.len() as c_int;
    let n = unsafe { proc_pidinfo(pid, PROC_PIDTASKALLINFO, 0, buf.as_mut_ptr().cast(), size) };
    (n == size).then_some(buf)
}

fn read_start_id(pid: u32) -> Option<u64> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid as c_int];
    let buf = sysctl_bytes(&mut mib)?;
    let (found, p) = KernProc::parse(buf.get(..KINFO_PROC_SIZE)?);
    (found == pid).then(|| start_id(p.start_secs, p.start_micros))
}

fn scan_proc_ports(pid: c_int, fd_buf: &mut Vec<u8>) -> Vec<PortInfo> {
    let count = list_fds(pid, fd_buf).unwrap_or(0);
    let mut ports = BTreeSet::new();
    let mut sbuf = [0u8; 792];

    for i in 0..count {
        let base = i * 8;
        let fd = read_i32_le(fd_buf, base);
        let fdtype = read_u32_le(fd_buf, base + 4);
        if fdtype != PROX_FDTYPE_SOCKET {
            continue;
        }
        let n = unsafe {
            proc_pidfdinfo(
                pid,
                fd,
                PROC_PIDFDSOCKETINFO,
                sbuf.as_mut_ptr().cast(),
                sbuf.len() as c_int,
            )
        };
        if n != sbuf.len() as c_int {
            continue;
        }

        // Verified offsets from Darwin SDK headers:
        // soi_protocol @ 180, soi_family @ 184, soi_kind @ 256
        // insi_fport @ 264, insi_lport @ 268, insi_vflag @ 288, laddr6 @ 312, laddr4 @ 324
        // tcpsi_state @ 344
        let family = read_i32_le(&sbuf, 184);
        if family != libc::AF_INET && family != libc::AF_INET6 {
            continue;
        }
        let kind = read_i32_le(&sbuf, 256);
        let proto = read_i32_le(&sbuf, 180);
        let lport_raw = read_i32_le(&sbuf, 268);
        let port = u16::from_be((lport_raw & 0xffff) as u16);
        if port == 0 {
            continue;
        }

        let matched_proto = if kind == SOCKINFO_TCP {
            let tcp_state = read_i32_le(&sbuf, 344);
            (tcp_state == TSI_S_LISTEN).then_some(PortProto::Tcp)
        } else if kind == SOCKINFO_IN && proto == libc::IPPROTO_UDP {
            let fport = read_i32_le(&sbuf, 264);
            (fport == 0).then_some(PortProto::Udp)
        } else {
            None
        };

        let Some(port_proto) = matched_proto else {
            continue;
        };

        let vflag = sbuf[288];
        let local_addr = if (vflag & INI_IPV4) != 0 {
            Ipv4Addr::new(sbuf[324], sbuf[325], sbuf[326], sbuf[327]).to_string()
        } else if (vflag & INI_IPV6) != 0 {
            let octets: [u8; 16] = sbuf[312..328].try_into().unwrap();
            Ipv6Addr::from(octets).to_string()
        } else {
            "*".to_string()
        };

        ports.insert(PortInfo {
            port,
            proto: port_proto,
            local_addr,
        });
    }

    ports.into_iter().collect()
}

fn read_net_interfaces() -> Vec<NetCounter> {
    let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, NET_RT_IFLIST2, 0];
    let Some(buf) = sysctl_bytes(&mut mib) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= buf.len() {
        let msglen = read_u16_le(&buf, pos) as usize;
        if msglen == 0 || pos + msglen > buf.len() {
            break;
        }
        let msg = &buf[pos..pos + msglen];
        pos += msglen;
        if msg[3] != RTM_IFINFO2 || msg.len() < 160 {
            continue;
        }
        let flags = read_i32_le(msg, 8);
        let index = read_u16_le(msg, 12);
        let name = msg
            .get(165)
            .and_then(|&len| msg.get(168..168 + len as usize))
            .filter(|name| !name.is_empty())
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .unwrap_or_else(|| format!("if{index}"));
        // This list cuts byte counters to 32 bits, so they restart every 4 GiB.
        let (rx, tx) = read_interface_bytes(index)
            .unwrap_or_else(|| (read_u64_le(msg, 96), read_u64_le(msg, 104)));
        out.push(NetCounter {
            is_physical: !is_virtual_interface(&name),
            name,
            rx,
            tx,
            is_up: (flags & libc::IFF_UP) != 0,
            is_loopback: (flags & libc::IFF_LOOPBACK) != 0,
        });
    }
    out
}

/// Received and sent bytes with the full 64-bit range.
fn read_interface_bytes(index: u16) -> Option<(u64, u64)> {
    let mut mib = [
        libc::CTL_NET,
        libc::PF_LINK,
        NETLINK_GENERIC,
        IFMIB_IFDATA,
        index as c_int,
        IFDATA_GENERAL,
    ];
    // ifmibdata: ifi_ibytes @ 116 (u64), ifi_obytes @ 124 (u64)
    let buf = sysctl_bytes(&mut mib).filter(|buf| buf.len() >= 132)?;
    Some((read_u64_le(&buf, 116), read_u64_le(&buf, 124)))
}

fn is_virtual_interface(name: &str) -> bool {
    [
        "utun", "ipsec", "ppp", "gif", "stf", "bridge", "vmenet", "vmnet", "feth", "tap", "tun",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn descriptor_count_matches_the_table() {
        let mut command = Command::new("/bin/sleep");
        command
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Whatever runs the tests may have left descriptors open for its children.
        unsafe {
            command.pre_exec(|| {
                for fd in 3..1024 {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id() as c_int;
        let mut count = list_fds(pid, &mut vec![0; 8]);
        // A busy machine may need a moment before the new process can be read.
        for _ in 0..100 {
            if count == Some(3) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            count = list_fds(pid, &mut vec![0; 8]);
        }
        let exited = child.try_wait();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(count, Some(3), "exited: {exited:?}");
        assert_eq!(list_fds(1, &mut vec![0; 4096]).is_some(), unsafe { libc::getuid() } == 0);
    }

    #[test]
    fn interface_counters_are_not_cut_to_32_bits() {
        for c in read_net_interfaces() {
            let index = unsafe { libc::if_nametoindex(CString::new(c.name).unwrap().as_ptr()) };
            let (rx, _) = read_interface_bytes(index as u16).unwrap();
            assert!(rx >= c.rx);
        }
        assert!(is_virtual_interface("utun3") && !is_virtual_interface("en0"));
    }
}
