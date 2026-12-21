use std::collections::HashMap;

use crate::model::{Hardware, NetInterface, NetMetrics, ProcessDetail, ProcessInfo, Snapshot};

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ProcessAction {
    Terminate,
    Kill,
    Stop,
    Continue,
    Renice(i32),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SampleOptions {
    pub force_port_scan: bool,
}

pub trait PlatformBackend: Send {
    fn sample(&mut self, opts: SampleOptions) -> Snapshot;
    /// Power use is an average since the previous call.
    fn hardware(&mut self) -> Hardware;
    fn inspect(&mut self, pid: u32, snap: &Snapshot) -> Option<ProcessDetail>;
    /// Refuses to act unless `pid` still belongs to the process identified by `start_id`.
    fn act(&mut self, pid: u32, start_id: u64, action: ProcessAction) -> Result<String, String>;
    fn copy_to_clipboard(&self, text: &str) -> Result<(), String>;
}

pub fn working_directory(pid: u32) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::read_proc_cwd(pid as libc::c_int)
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(target_os = "windows")]
    {
        let _ = pid;
        None
    }
}

fn stale_pid(pid: u32) -> String {
    format!("PID {pid} has exited or been reused. Nothing was sent.")
}

/// Backends measure processes against one core. Convert that to a share of the
/// whole machine, so that processes add up to the total. Returns `own` converted.
fn share_of_machine(processes: &mut [ProcessInfo], own: f32, cores: u32) -> f32 {
    let cores = cores.max(1) as f32;
    for p in processes {
        p.cpu_pct /= cores;
    }
    own / cores
}

struct NetCounter {
    name: String,
    rx: u64,
    tx: u64,
    is_up: bool,
    is_loopback: bool,
    /// False for tunnels, bridges and similar interfaces. Their traffic also
    /// passes through a physical interface, so adding both counts it twice.
    is_physical: bool,
}

fn net_metrics(
    counters: Vec<NetCounter>,
    prev: &mut HashMap<String, (u64, u64)>,
    dt: f64,
) -> NetMetrics {
    // Containers may only have virtual interfaces. Count those instead of reporting zero.
    let has_physical = counters
        .iter()
        .any(|c| c.is_up && c.is_physical && !c.is_loopback);
    let mut out = NetMetrics::default();
    let mut next = HashMap::with_capacity(counters.len());
    for c in counters {
        let (rx_bps, tx_bps) = match prev.get(&c.name) {
            Some(&(rx, tx)) if dt > 0.001 => (
                c.rx.saturating_sub(rx) as f64 / dt,
                c.tx.saturating_sub(tx) as f64 / dt,
            ),
            _ => (0.0, 0.0),
        };
        next.insert(c.name.clone(), (c.rx, c.tx));
        if !c.is_up {
            continue;
        }
        if !c.is_loopback && (c.is_physical || !has_physical) {
            out.rx_bytes_per_sec += rx_bps;
            out.tx_bytes_per_sec += tx_bps;
            out.total_rx_bytes = out.total_rx_bytes.saturating_add(c.rx);
            out.total_tx_bytes = out.total_tx_bytes.saturating_add(c.tx);
        }
        if c.rx > 0 || c.tx > 0 {
            out.interfaces.push(NetInterface {
                name: c.name,
                rx_bytes_per_sec: rx_bps,
                tx_bytes_per_sec: tx_bps,
                is_up: true,
                is_loopback: c.is_loopback,
            });
        }
    }
    *prev = next;
    out.interfaces.sort_by(|a, b| {
        (b.rx_bytes_per_sec + b.tx_bytes_per_sec)
            .total_cmp(&(a.rx_bytes_per_sec + a.tx_bytes_per_sec))
    });
    out
}

pub fn create_backend() -> Box<dyn PlatformBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacosBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxBackend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsBackend::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_backend_samples_and_inspects_own_process() {
        let mut backend = create_backend();
        let first = backend.sample(SampleOptions::default());
        let snap = backend.sample(SampleOptions {
            force_port_scan: true,
        });
        assert!(snap.memory.total_bytes > 0);
        assert!(snap.host.logical_cores >= 1);
        assert_eq!(snap.meta.tick_index, first.meta.tick_index + 1);
        assert_eq!(snap.meta.total_processes, snap.processes.len());
        assert!(snap.meta.port_scan_fresh);
        let pid = std::process::id();
        assert_eq!(backend.inspect(pid, &snap).unwrap().pid, pid);
    }

    #[test]
    fn tunnels_are_listed_but_not_added_to_the_total() {
        let counter = |name: &str, rx, is_physical| NetCounter {
            name: name.into(),
            rx,
            tx: 0,
            is_up: true,
            is_loopback: name == "lo0",
            is_physical,
        };
        let mut prev = HashMap::new();
        let sample = |extra: u64| {
            vec![
                counter("en0", 1000 + extra, true),
                counter("utun0", 900 + extra, false),
                counter("lo0", 5000, false),
            ]
        };
        net_metrics(sample(0), &mut prev, 1.0);
        let net = net_metrics(sample(400), &mut prev, 2.0);
        assert_eq!((net.total_rx_bytes, net.rx_bytes_per_sec), (1400, 200.0));
        assert_eq!(net.interfaces.len(), 3);
        let only_virtual = net_metrics(vec![counter("eth0", 70, false)], &mut prev, 1.0);
        assert_eq!(only_virtual.total_rx_bytes, 70);
    }

    #[cfg(unix)]
    fn sample_pid(backend: &mut dyn PlatformBackend, pid: u32) -> crate::model::ProcessInfo {
        let snap = backend.sample(SampleOptions::default());
        snap.processes.into_iter().find(|p| p.pid == pid).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn actions_refuse_a_reused_pid() {
        let mut backend = create_backend();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let start_id = sample_pid(&mut *backend, child.id()).start_id;
        let stale = backend.act(child.id(), start_id + 1, ProcessAction::Kill);
        assert!(stale.unwrap_err().contains("reused"));
        assert!(child.try_wait().unwrap().is_none());
        backend.act(child.id(), start_id, ProcessAction::Kill).unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(backend.act(child.id(), start_id, ProcessAction::Kill).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn exec_refreshes_the_cached_command() {
        let mut backend = create_backend();
        let mut child = std::process::Command::new("sh")
            .args(["-c", "read _; exec sleep 30"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let before = sample_pid(&mut *backend, child.id());
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let after = sample_pid(&mut *backend, child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(before.cmdline.contains("exec sleep"));
        assert!(after.cmdline.ends_with("sleep 30"), "{}", after.cmdline);
        assert_eq!(before.start_id, after.start_id);
    }

    #[cfg(unix)]
    #[test]
    fn other_users_processes_are_listed() {
        let mut backend = create_backend();
        assert!(!sample_pid(&mut *backend, 1).name.is_empty());
    }
}
