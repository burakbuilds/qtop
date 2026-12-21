use std::ops::Deref;
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub development: Vec<crate::dev::Group>,
    pub timestamp: SystemTime,
    pub host: HostInfo,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub disk: DiskMetrics,
    pub net: NetMetrics,
    pub hardware: Hardware,
    pub processes: Vec<ProcessInfo>,
    pub meta: SampleMeta,
}

/// Slow to read and rarely shown, so it is not part of every sample.
#[derive(Debug, Clone, Default)]
pub struct Hardware {
    pub gpu: Option<GpuMetrics>,
    pub power: Option<PowerMetrics>,
    pub thermal: ThermalState,
    pub battery: Option<BatteryMetrics>,
}

#[derive(Debug, Clone, Default)]
pub struct HostInfo {
    pub hostname: String,
    pub os_name: String,
    pub os_version: String,
    pub cpu_brand: String,
    pub current_user: String,
    pub uptime_secs: u64,
    pub logical_cores: u32,
    pub physical_cores: u32,
}

#[derive(Debug, Clone, Default)]
pub struct CpuMetrics {
    pub total_pct: f32,
    pub user_pct: f32,
    pub sys_pct: f32,
    pub idle_pct: f32,
    /// Part of the total that was used by processes that have exited since.
    pub exited_pct: f32,
    pub load_avg: [f64; 3],
    pub cores: Vec<CoreUsage>,
    pub clusters: Vec<CoreCluster>,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct CoreUsage {
    pub index: u32,
    pub usage_pct: f32,
    pub user_pct: f32,
    pub sys_pct: f32,
}

#[derive(Debug, Clone)]
pub struct CoreCluster {
    pub name: String,
    pub short_label: String,
    pub core_count: u32,
    pub usage_pct: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryPressure {
    #[default]
    Normal,
    Warning,
    Critical,
}

impl MemoryPressure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warning => "warn",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub active_bytes: u64,
    pub wired_bytes: u64,
    pub cached_bytes: u64,
    pub compressed_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub pressure: MemoryPressure,
}

impl MemoryMetrics {
    pub fn used_pct(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            ((self.used_bytes as f64 / self.total_bytes as f64) * 100.0) as f32
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiskMetrics {
    pub read_bytes_per_sec: f64,
    pub write_bytes_per_sec: f64,
    pub total_read_bytes: u64,
    pub total_write_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct NetMetrics {
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
    pub interfaces: Vec<NetInterface>,
}

#[derive(Debug, Clone, Default)]
pub struct NetInterface {
    pub name: String,
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
    pub is_up: bool,
    pub is_loopback: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GpuMetrics {
    pub name: String,
    pub util_pct: f32,
    pub freq_mhz: Option<u32>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub temp_c: Option<f32>,
    pub source: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct PowerMetrics {
    pub cpu_watts: Option<f32>,
    pub gpu_watts: Option<f32>,
    pub ane_watts: Option<f32>,
    pub dram_watts: Option<f32>,
    pub total_watts: Option<f32>,
    pub source: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub enum ThermalState {
    #[default]
    Unknown,
    Nominal,
    Fair,
    Serious,
    Critical,
}

impl ThermalState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Nominal => "nominal",
            Self::Fair => "warm",
            Self::Serious => "hot",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BatteryMetrics {
    pub pct: f32,
    pub is_charging: bool,
    pub on_ac: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub enum ProcessState {
    Running,
    #[default]
    Sleeping,
    Idle,
    Stopped,
    Zombie,
    Unknown,
}

impl ProcessState {
    pub fn short(self) -> &'static str {
        match self {
            Self::Running => "RUN",
            Self::Sleeping => "SLP",
            Self::Idle => "IDL",
            Self::Stopped => "STP",
            Self::Zombie => "ZMB",
            Self::Unknown => "?",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::Idle => "idle",
            Self::Stopped => "stopped",
            Self::Zombie => "zombie",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PortProto {
    Tcp,
    Udp,
}

impl PortProto {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PortInfo {
    pub port: u16,
    pub proto: PortProto,
    pub local_addr: String,
}

#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Distinguishes this process from a later one that reuses its PID.
    pub start_id: u64,
    /// The OS withheld resource usage. CPU, memory, disk and thread values are unknown, not zero.
    pub restricted: bool,
    pub ppid: u32,
    pub uid: u32,
    pub text: Arc<ProcessText>,
    pub state: ProcessState,
    /// Share of the whole machine, from 0 to 100.
    pub cpu_pct: f32,
    pub mem_bytes: u64,
    pub mem_is_footprint: bool,
    pub rss_bytes: u64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub threads: u32,
    pub start_time_secs: u64,
    pub cpu_time_secs: f64,
    pub ports: Vec<PortInfo>,
    pub is_mine: bool,
    /// The app this OS helper works for, such as the one showing a web page.
    pub owner: Option<u32>,
}

/// Rarely changes, so all samples of a process share it.
#[derive(Debug, Clone, Default)]
pub struct ProcessText {
    pub user: String,
    pub name: String,
    pub group: String,
    pub exe_path: String,
    pub cmdline: String,
    pub cmd_summary: String,
}

impl Deref for ProcessInfo {
    type Target = ProcessText;

    fn deref(&self) -> &ProcessText {
        &self.text
    }
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct ProcessDetail {
    pub pid: u32,
    pub restricted: bool,
    pub ppid: u32,
    pub name: String,
    pub group: String,
    pub user: String,
    pub state: ProcessState,
    pub exe_path: String,
    pub cmdline: String,
    pub cwd: Option<String>,
    pub parent_chain: Vec<(u32, String)>,
    pub ports: Vec<PortInfo>,
    pub mem_footprint_bytes: u64,
    pub mem_rss_bytes: u64,
    pub disk_read_total: u64,
    pub disk_write_total: u64,
    pub open_fds: Option<u32>,
    pub threads: u32,
    pub nice: Option<i32>,
    pub cpu_pct: f32,
    pub cpu_time_secs: f64,
    pub uptime_secs: Option<u64>,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct SampleMeta {
    pub sample_duration_us: u64,
    pub self_pid: u32,
    pub self_rss_bytes: u64,
    pub self_cpu_pct: f32,
    pub total_processes: usize,
    pub total_threads: u32,
    pub running_processes: usize,
    pub port_scan_fresh: bool,
    pub tick_index: u64,
    /// Rates compare two samples, so in the first one they are all zero.
    pub first: bool,
}
