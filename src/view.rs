use std::collections::{BTreeSet, HashMap, HashSet};

use crate::filter::FilterQuery;
use crate::format::is_system_path;
use crate::model::{PortInfo, ProcessInfo, Snapshot};

pub const DEVICE: &str = if cfg!(target_os = "macos") {
    "Mac"
} else {
    "computer"
};

const SYSTEM_NAME: &str = if cfg!(target_os = "macos") {
    "macOS"
} else if cfg!(windows) {
    "Windows"
} else {
    "Linux"
};
const SYSTEM_KEY: &str = "system:";
const VIRTUAL_MACHINES: &str = "Virtual machines";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Grouped,
    Flat,
    Tree,
    Projects,
    Agents,
}

impl ViewMode {
    pub fn development(self) -> bool {
        matches!(self, Self::Projects | Self::Agents)
    }

    pub fn next(self) -> Self {
        match self {
            Self::Grouped => Self::Flat,
            Self::Flat => Self::Tree,
            Self::Tree => Self::Projects,
            Self::Projects => Self::Agents,
            Self::Agents => Self::Grouped,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Cpu,
    Mem,
    Disk,
    Pid,
    Name,
    Ports,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowId {
    App(String),
    Development(String),
    Pid(u32),
    Interface(String),
}

/// A reading of None means the OS does not let us see it.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: RowId,
    pub name: String,
    pub prefix: String,
    pub pids: Vec<u32>,
    /// Part of the operating system, so it cannot be quit from here.
    pub system: bool,
    pub cpu: Option<f32>,
    pub mem: Option<u64>,
    pub disk: Option<f64>,
    pub net: (f64, f64),
    /// Device names, such as `en0`, behind a connection.
    pub devices: Vec<String>,
    pub ports: Vec<PortInfo>,
}

pub struct RowOptions<'a> {
    pub query: &'a FilterQuery,
    pub mode: ViewMode,
    pub scope: Option<&'a str>,
    pub ports_only: bool,
    pub sort: SortKey,
    pub desc: bool,
}

pub fn build_rows(snap: &Snapshot, opts: &RowOptions) -> Vec<Row> {
    let matches = |p: &ProcessInfo| opts.query.matches(p);
    let mut rows = if opts.mode.development()
        && let Some(scope) = opts.scope
    {
        let Some(group) = snap.development.iter().find(|g| g.key == scope) else {
            return Vec::new();
        };
        snap.processes
            .iter()
            .filter(|p| {
                group.pids.binary_search(&p.pid).is_ok() && opts.query.matches_group(p, &group.name)
            })
            .map(|p| process_row(p, String::new()))
            .collect()
    } else if let Some(scope) = opts.scope {
        snap.processes
            .iter()
            .filter(|p| app_key(p) == scope && matches(p))
            .map(|p| process_row(p, String::new()))
            .collect()
    } else {
        match opts.mode {
            // An app is shown whole when any of its processes match, so that
            // quitting it always means what the row says.
            ViewMode::Projects | ViewMode::Agents => crate::dev::rows(snap, opts.mode, opts.query),
            ViewMode::Grouped => app_rows(snap, matches),
            ViewMode::Flat => snap
                .processes
                .iter()
                .filter(|p| matches(p))
                .map(|p| process_row(p, String::new()))
                .collect(),
            ViewMode::Tree => {
                // Build branches from visible nodes so hidden parents leave no dangling lines.
                let shown = snap
                    .processes
                    .iter()
                    .filter(|p| (!opts.ports_only || !p.ports.is_empty()) && matches(p))
                    .collect();
                return build_tree(shown, opts.sort, opts.desc);
            }
        }
    };
    rows.retain(|r| !opts.ports_only || !r.ports.is_empty());
    rows.sort_by(|a, b| compare_rows(a, b, opts.sort, opts.desc));
    rows
}

fn compare_rows(a: &Row, b: &Row, sort: SortKey, desc: bool) -> std::cmp::Ordering {
    let cpu = |r: &Row| r.cpu.unwrap_or(-1.0);
    let mem = |r: &Row| r.mem.map_or(-1.0, |v| v as f64);
    let ord = match sort {
        SortKey::Cpu => cpu(a).total_cmp(&cpu(b)).then(mem(a).total_cmp(&mem(b))),
        SortKey::Mem => mem(a).total_cmp(&mem(b)),
        SortKey::Disk => a.disk.unwrap_or(-1.0).total_cmp(&b.disk.unwrap_or(-1.0)),
        SortKey::Ports => a.ports.len().cmp(&b.ports.len()),
        SortKey::Name => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
        SortKey::Pid => a.pids.first().cmp(&b.pids.first()),
    };
    (if desc { ord.reverse() } else { ord })
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.pids.first().cmp(&b.pids.first()))
}

pub(crate) fn compare_procs(
    a: &ProcessInfo,
    b: &ProcessInfo,
    sort_key: SortKey,
    desc: bool,
) -> std::cmp::Ordering {
    let ord = match sort_key {
        SortKey::Cpu => a
            .cpu_pct
            .total_cmp(&b.cpu_pct)
            .then_with(|| a.mem_bytes.cmp(&b.mem_bytes))
            .then_with(|| b.pid.cmp(&a.pid)),
        SortKey::Mem => a
            .mem_bytes
            .cmp(&b.mem_bytes)
            .then_with(|| a.cpu_pct.total_cmp(&b.cpu_pct))
            .then_with(|| b.pid.cmp(&a.pid)),
        SortKey::Disk => (a.disk_read_bps + a.disk_write_bps)
            .total_cmp(&(b.disk_read_bps + b.disk_write_bps))
            .then_with(|| a.cpu_pct.total_cmp(&b.cpu_pct)),
        SortKey::Pid => a.pid.cmp(&b.pid),
        SortKey::Name => b
            .name
            .to_ascii_lowercase()
            .cmp(&a.name.to_ascii_lowercase())
            .then_with(|| a.pid.cmp(&b.pid)),
        SortKey::Ports => a
            .ports
            .len()
            .cmp(&b.ports.len())
            .then_with(|| {
                let pa = a.ports.first().map(|p| p.port).unwrap_or(u16::MAX);
                let pb = b.ports.first().map(|p| p.port).unwrap_or(u16::MAX);
                pb.cmp(&pa)
            })
            .then_with(|| a.cpu_pct.total_cmp(&b.cpu_pct)),
    };
    (if desc { ord.reverse() } else { ord }).then_with(|| a.pid.cmp(&b.pid))
}

// Only use a local package script as evidence of a project. Do not merge
// identically named folders in different workspaces or read every PID's cwd.
pub fn node_project(p: &ProcessInfo) -> Option<&str> {
    if !matches!(p.name.as_str(), "node" | "bun") || !p.group.eq_ignore_ascii_case(&p.name) {
        return None;
    }
    let script = p.cmdline.split_whitespace().nth(1)?;
    let (root, entry) = script.split_once("/node_modules/")?;
    if !root.starts_with('/')
        || entry.is_empty()
        || root.ends_with("/lib")
        || root.contains("/.npm/")
    {
        return None;
    }
    Some(root)
}

fn is_system(p: &ProcessInfo) -> bool {
    if !p.is_mine && (p.restricted || p.uid < if cfg!(target_os = "macos") { 500 } else { 1000 }) {
        return true;
    }
    cfg!(target_os = "macos")
        && is_system_path(&p.exe_path)
        // These work for an app, even when we could not find out which one.
        && p.owner.is_none()
        && !p.exe_path.contains("/WebKit.framework/")
}

pub fn app_key(p: &ProcessInfo) -> String {
    if is_system(p) {
        SYSTEM_KEY.to_string()
    } else if let Some(path) = node_project(p) {
        format!("project:{path}")
    } else {
        p.group.to_lowercase()
    }
}

pub fn app_rows(snap: &Snapshot, matches: impl Fn(&ProcessInfo) -> bool) -> Vec<Row> {
    let mut apps: HashMap<String, Vec<&ProcessInfo>> = HashMap::new();
    for p in &snap.processes {
        apps.entry(app_key(p)).or_default().push(p);
    }

    let mut rows = Vec::with_capacity(apps.len());
    let mut others_cpu = 0.0;
    for (key, mut members) in apps {
        members.sort_by(|a, b| compare_procs(a, b, SortKey::Cpu, true));
        let first = members[0];
        let known: Vec<_> = members.iter().filter(|p| !p.restricted).collect();
        let system = key == SYSTEM_KEY;
        let name = if system {
            SYSTEM_NAME.to_string()
        } else {
            node_project(first)
                .and_then(|path| path.rsplit('/').next())
                .unwrap_or(&first.group)
                .to_string()
        };
        // A partial sum would pass for the whole, so hide it when much is missing.
        let visible = !known.is_empty() && (!system || known.len() == members.len());
        let ports: BTreeSet<_> = members.iter().flat_map(|p| &p.ports).cloned().collect();
        let cpu = known.iter().map(|p| p.cpu_pct).sum::<f32>();
        if !system {
            others_cpu += cpu;
        }
        let shown = members.iter().any(|p| matches(p));
        rows.push((
            shown,
            Row {
                id: RowId::App(key),
                name,
                prefix: String::new(),
                pids: members.iter().map(|p| p.pid).collect(),
                system,
                cpu: (system || visible).then_some(cpu),
                mem: visible.then(|| known.iter().map(|p| p.mem_bytes).sum()),
                disk: visible.then(|| {
                    known
                        .iter()
                        .map(|p| p.disk_read_bps + p.disk_write_bps)
                        .sum()
                }),
                net: (0.0, 0.0),
                devices: Vec::new(),
                ports: ports.into_iter().collect(),
            },
        ));
    }
    // Whatever no app accounts for was used by the system. This also covers
    // system processes whose usage we are not allowed to read.
    for (_, row) in &mut rows {
        if row.system && row.mem.is_none() {
            let seen = row.cpu.unwrap_or(0.0);
            let used = snap.cpu.total_pct - snap.cpu.exited_pct;
            row.cpu = Some((used - others_cpu).max(seen));
        }
    }
    rows.into_iter()
        .filter_map(|(shown, row)| shown.then_some(row))
        .collect()
}

pub fn process_name(p: &ProcessInfo) -> &str {
    let runtime = matches!(
        p.name.as_str(),
        "node" | "bun" | "deno" | "python" | "python3" | "ruby" | "java" | "npm" | "pnpm" | "cargo"
    ) || p.name.starts_with("python3.");
    if runtime && !p.cmd_summary.is_empty() {
        &p.cmd_summary
    } else {
        &p.name
    }
}

fn process_row(p: &ProcessInfo, prefix: String) -> Row {
    Row {
        id: RowId::Pid(p.pid),
        name: process_name(p).to_owned(),
        prefix,
        pids: vec![p.pid],
        system: is_system(p),
        cpu: (!p.restricted).then_some(p.cpu_pct),
        mem: (!p.restricted).then_some(p.mem_bytes),
        disk: (!p.restricted).then_some(p.disk_read_bps + p.disk_write_bps),
        net: (0.0, 0.0),
        devices: Vec::new(),
        ports: p.ports.clone(),
    }
}

/// Network connections. Virtual ones of the same kind share a row, because the
/// OS keeps several of them around even when none is in use.
pub fn interface_rows(snap: &Snapshot) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    // Traffic of a virtual machine shows up on its own device and on the bridge
    // that device is plugged into, so count those two apart.
    let mut plugged = (0.0, 0.0);
    for i in &snap.net.interfaces {
        if !i.is_up || i.is_loopback {
            continue;
        }
        let (name, shared) = describe_interface(&i.name);
        let id = RowId::Interface(if shared { name } else { &i.name }.to_owned());
        let mut net = (i.rx_bytes_per_sec, i.tx_bytes_per_sec);
        if i.name.starts_with("vmenet") || i.name.starts_with("veth") {
            plugged = (plugged.0 + net.0, plugged.1 + net.1);
            net = (0.0, 0.0);
        }
        if let Some(row) = rows.iter_mut().find(|r| r.id == id) {
            row.net = (row.net.0 + net.0, row.net.1 + net.1);
            row.devices.push(i.name.clone());
            continue;
        }
        rows.push(Row {
            id,
            name: name.to_owned(),
            prefix: String::new(),
            pids: Vec::new(),
            system: false,
            cpu: None,
            mem: None,
            disk: None,
            net,
            devices: vec![i.name.clone()],
            ports: Vec::new(),
        });
    }
    if let Some(row) = rows.iter_mut().find(|r| r.name == VIRTUAL_MACHINES) {
        row.net = (row.net.0.max(plugged.0), row.net.1.max(plugged.1));
    }
    rows
}

/// A plain description of a connection such as `en0` or `utun3`, and whether
/// all connections of that kind belong together.
fn describe_interface(name: &str) -> (&'static str, bool) {
    let is = |prefixes: &[&str]| prefixes.iter().any(|p| name.starts_with(p));
    if is(&["utun", "tun", "tap", "wg", "ppp", "ipsec"]) {
        ("VPN or tunnel", true)
    } else if is(&["awdl", "llw"]) {
        ("AirDrop and AirPlay", true)
    } else if is(&["bridge", "vmenet", "vmnet", "docker", "veth", "br-", "virbr"]) {
        (VIRTUAL_MACHINES, true)
    } else if is(&["wl", "Wi-Fi"]) {
        ("Wi-Fi", false)
    } else if is(&["eth", "enp", "eno", "ens", "Ethernet"]) {
        ("Ethernet", false)
    } else if name.starts_with("en") {
        ("Wi-Fi or Ethernet", false)
    } else {
        ("Network", false)
    }
}

fn build_tree(procs: Vec<&ProcessInfo>, sort_key: SortKey, sort_desc: bool) -> Vec<Row> {
    let by_pid: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
    let mut children: HashMap<u32, Vec<&ProcessInfo>> = HashMap::new();
    let mut roots: Vec<&ProcessInfo> = Vec::new();

    for p in &procs {
        if p.ppid != 0 && p.ppid != p.pid && by_pid.contains(&p.ppid) {
            children.entry(p.ppid).or_default().push(*p);
        } else {
            roots.push(*p);
        }
    }

    roots.sort_by(|a, b| compare_procs(a, b, sort_key, sort_desc));
    for list in children.values_mut() {
        list.sort_by(|a, b| compare_procs(a, b, sort_key, sort_desc));
    }

    fn walk(
        p: &ProcessInfo,
        prefix: &str,
        child_prefix: &str,
        children: &HashMap<u32, Vec<&ProcessInfo>>,
        visited: &mut HashSet<u32>,
        rows: &mut Vec<Row>,
    ) {
        if !visited.insert(p.pid) {
            return;
        }
        rows.push(process_row(p, prefix.to_string()));
        let kids = children.get(&p.pid).map_or(&[][..], Vec::as_slice);
        for (idx, kid) in kids.iter().enumerate() {
            let (branch, rest) = if idx + 1 == kids.len() {
                ("└─ ", "   ")
            } else {
                ("├─ ", "│  ")
            };
            walk(
                kid,
                &format!("{child_prefix}{branch}"),
                &format!("{child_prefix}{rest}"),
                children,
                visited,
                rows,
            );
        }
    }

    let mut rows = Vec::with_capacity(procs.len());
    let mut visited = HashSet::with_capacity(procs.len());
    for r in roots {
        walk(r, "", "", &children, &mut visited, &mut rows);
    }
    rows
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::model::{CpuMetrics, NetInterface, ProcessState, ProcessText};
    use std::ops::DerefMut;
    use std::sync::Arc;

    impl DerefMut for ProcessInfo {
        fn deref_mut(&mut self) -> &mut ProcessText {
            Arc::make_mut(&mut self.text)
        }
    }

    pub fn mk(pid: u32, ppid: u32, group: &str, cpu: f32, mem: u64) -> ProcessInfo {
        ProcessInfo {
            pid,
            start_id: pid as u64,
            restricted: false,
            ppid,
            uid: 501,
            text: Arc::new(ProcessText {
                user: "alice".into(),
                name: group.into(),
                group: group.into(),
                exe_path: String::new(),
                cmdline: group.into(),
                cmd_summary: group.into(),
            }),
            state: ProcessState::Sleeping,
            cpu_pct: cpu,
            mem_bytes: mem,
            mem_is_footprint: true,
            rss_bytes: mem,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            threads: 1,
            start_time_secs: 0,
            cpu_time_secs: 0.0,
            ports: Vec::new(),
            is_mine: true,
            owner: None,
        }
    }

    pub fn snapshot(processes: Vec<ProcessInfo>, total_pct: f32) -> Snapshot {
        Snapshot {
            development: Vec::new(),
            timestamp: std::time::SystemTime::now(),
            host: Default::default(),
            cpu: CpuMetrics {
                total_pct,
                ..Default::default()
            },
            memory: Default::default(),
            disk: Default::default(),
            net: Default::default(),
            hardware: Default::default(),
            processes,
            meta: Default::default(),
        }
    }

    fn rows(snap: &Snapshot, query: &str, mode: ViewMode, scope: Option<&str>) -> Vec<Row> {
        build_rows(
            snap,
            &RowOptions {
                query: &FilterQuery::parse(query),
                mode,
                scope,
                ports_only: false,
                sort: SortKey::Cpu,
                desc: true,
            },
        )
    }

    #[test]
    fn ports_tree_draws_branches_only_between_visible_processes() {
        let mut server = mk(11, 10, "server", 2.0, 100);
        server.ports.push(PortInfo {
            port: 3000,
            proto: crate::model::PortProto::Tcp,
            local_addr: "127.0.0.1".into(),
        });
        let mut child = server.clone();
        child.pid = 12;
        child.ppid = 11;
        child.ports[0].port = 3001;
        let snap = snapshot(vec![mk(10, 1, "shell", 0.0, 50), server, child], 4.0);
        let rows = build_rows(
            &snap,
            &RowOptions {
                query: &FilterQuery::default(),
                mode: ViewMode::Tree,
                scope: None,
                ports_only: true,
                sort: SortKey::Ports,
                desc: true,
            },
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].prefix, "");
        assert_eq!(rows[1].prefix, "└─ ");
    }

    #[test]
    fn apps_add_up_their_processes_and_open_into_them() {
        let mut helper = mk(11, 10, "Chrome", 5.0, 300);
        helper.name = "Chrome Helper".into();
        let snap = snapshot(
            vec![mk(10, 1, "Chrome", 10.0, 500), helper, mk(20, 1, "Notes", 2.0, 100)],
            17.0,
        );
        let apps = rows(&snap, "", ViewMode::Grouped, None);
        assert_eq!(apps.len(), 2);
        assert_eq!((apps[0].cpu, apps[0].mem), (Some(15.0), Some(800)));
        assert_eq!(apps[0].pids, [10, 11]);
        let found = rows(&snap, "helper", ViewMode::Grouped, None);
        assert_eq!((found.len(), found[0].pids.len()), (1, 2));
        assert_eq!(rows(&snap, "", ViewMode::Grouped, Some("chrome")).len(), 2);
    }

    #[test]
    fn hidden_system_usage_is_what_the_apps_leave_over() {
        let mut system = mk(1, 0, "launchd", 0.0, 0);
        (system.restricted, system.is_mine, system.uid) = (true, false, 0);
        let mut hidden = mk(2, 1, "WindowServer", 0.0, 0);
        (hidden.restricted, hidden.is_mine, hidden.uid) = (true, false, 88);
        let snap = snapshot(vec![system, hidden, mk(3, 1, "Notes", 4.0, 100)], 24.0);
        let apps = rows(&snap, "", ViewMode::Grouped, None);
        assert_eq!(apps.len(), 2);
        assert!(apps[0].system && apps[0].name == SYSTEM_NAME);
        assert_eq!((apps[0].cpu, apps[0].mem), (Some(20.0), None));
        let total: f32 = apps.iter().filter_map(|a| a.cpu).sum();
        assert_eq!(total, 24.0);
    }

    #[test]
    fn helpers_started_by_the_os_count_towards_their_app() {
        let mut page = mk(11, 1, "Notes", 5.0, 300);
        page.exe_path = "/System/Library/Frameworks/WebKit.framework/XPCServices/page".into();
        page.owner = Some(10);
        let apps = rows(&snapshot(vec![mk(10, 1, "Notes", 1.0, 100), page], 6.0), "", ViewMode::Grouped, None);
        assert_eq!((apps.len(), apps[0].system, apps[0].cpu), (1, false, Some(6.0)));
    }

    #[test]
    fn virtual_connections_of_one_kind_share_a_row() {
        let mut snap = snapshot(Vec::new(), 0.0);
        let link = |name: &str, rx| NetInterface {
            name: name.into(),
            rx_bytes_per_sec: rx,
            is_up: true,
            ..Default::default()
        };
        snap.net.interfaces = [
            ("en0", 9.0),
            ("en5", 1.0),
            ("utun0", 2.0),
            ("utun1", 3.0),
            ("vmenet0", 7.0),
            ("bridge100", 6.0),
        ]
        .map(|(name, rx)| link(name, rx))
        .into();
        let links = interface_rows(&snap);
        let rates: Vec<_> = links.iter().map(|r| (r.devices.len(), r.net.0)).collect();
        assert_eq!(rates, [(1, 9.0), (1, 1.0), (2, 5.0), (2, 7.0)]);
    }

    #[test]
    fn ties_keep_the_same_order_between_samples() {
        let snap = snapshot(vec![mk(9, 1, "Zeta", 0.0, 9), mk(3, 1, "Alpha", 0.0, 9)], 0.0);
        for _ in 0..8 {
            assert_eq!(rows(&snap, "", ViewMode::Grouped, None)[0].name, "Alpha");
        }
    }

    #[test]
    fn project_groups_use_the_complete_path() {
        let mut a = mk(1, 0, "node", 3., 100);
        let mut b = mk(2, 0, "node", 2., 100);
        let mut c = mk(3, 0, "node", 1., 100);
        a.cmdline = "node /src/A/app/node_modules/.bin/vite".into();
        b.cmdline = "node /src/A/app/node_modules/next/dist/bin/next".into();
        c.cmdline = "node /src/B/app/node_modules/.bin/vite".into();
        let mut global = c.clone();
        global.cmdline = "node /usr/local/lib/node_modules/npm/bin/npm-cli.js".into();
        assert_eq!(node_project(&global), None);
        let apps = rows(&snapshot(vec![a, b, c], 6.0), "", ViewMode::Grouped, None);
        assert_eq!(apps.len(), 2);
        assert_eq!((apps[0].name.as_str(), apps[0].pids.len()), ("app", 2));
        assert_eq!(apps[0].id, RowId::App("project:/src/A/app".into()));
        assert_eq!(apps[1].name, "app");
    }

    #[test]
    fn tree_lists_children_under_their_parent() {
        let snap = snapshot(
            vec![
                mk(1, 0, "launchd", 0.5, 10),
                mk(100, 1, "zsh", 0.1, 20),
                mk(101, 100, "qtop", 1.0, 30),
            ],
            2.0,
        );
        let tree = rows(&snap, "", ViewMode::Tree, None);
        let pids: Vec<u32> = tree.iter().map(|r| r.pids[0]).collect();
        assert_eq!(pids, [1, 100, 101]);
        assert_eq!(tree[2].prefix, "   └─ ");
    }
}
