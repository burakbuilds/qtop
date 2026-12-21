use std::collections::{HashMap, HashSet, VecDeque};

use super::Tab;
use crate::model::Snapshot;
use crate::view::{RowId, app_rows, interface_rows};

const SAMPLES: usize = 60;

#[derive(Default)]
pub struct History {
    disk: VecDeque<f32>,
    net: VecDeque<f32>,
    /// CPU share, memory and disk activity. Connections only use the first.
    rows: HashMap<RowId, VecDeque<[f32; 3]>>,
}

fn push<T>(samples: &mut VecDeque<T>, value: T) {
    if samples.len() == SAMPLES {
        samples.pop_front();
    }
    samples.push_back(value);
}

impl History {
    pub fn push(&mut self, snap: &Snapshot) {
        let disk = snap.disk.read_bytes_per_sec + snap.disk.write_bytes_per_sec;
        let net = snap.net.rx_bytes_per_sec + snap.net.tx_bytes_per_sec;
        push(&mut self.disk, disk as f32);
        push(&mut self.net, net as f32);

        let apps = app_rows(snap, |_| true).into_iter().map(|r| {
            let usage = (r.cpu, r.mem.unwrap_or(0), r.disk.unwrap_or(0.0));
            (r.id, [usage.0.unwrap_or(0.0), usage.1 as f32, usage.2 as f32])
        });
        let development = [
            crate::view::ViewMode::Projects,
            crate::view::ViewMode::Agents,
        ]
        .into_iter()
        .filter(|_| !snap.development.is_empty())
        .flat_map(|mode| crate::dev::rows(snap, mode, &Default::default()))
        .map(|r| {
            (
                r.id,
                [
                    r.cpu.unwrap_or(0.),
                    r.mem.unwrap_or(0) as f32,
                    r.disk.unwrap_or(0.) as f32,
                ],
            )
        });
        let processes = snap.processes.iter().map(|p| {
            let disk = p.disk_read_bps + p.disk_write_bps;
            (RowId::Pid(p.pid), [p.cpu_pct, p.mem_bytes as f32, disk as f32])
        });
        let links = interface_rows(snap)
            .into_iter()
            .map(|r| (r.id, [(r.net.0 + r.net.1) as f32, 0.0, 0.0]));

        let mut seen = HashSet::with_capacity(self.rows.len());
        for (id, usage) in apps.chain(development).chain(processes).chain(links) {
            push(self.rows.entry(id.clone()).or_default(), usage);
            seen.insert(id);
        }
        self.rows.retain(|id, _| seen.contains(id));
    }

    pub fn host(&self, tab: Tab) -> Option<Vec<f32>> {
        match tab {
            Tab::Disk => Some(self.disk.iter().copied().collect()),
            Tab::Network => Some(self.net.iter().copied().collect()),
            _ => None,
        }
    }

    pub fn row(&self, id: &RowId, tab: Tab) -> Vec<f32> {
        let column = match tab {
            Tab::Memory => 1,
            Tab::Disk => 2,
            _ => 0,
        };
        self.rows
            .get(id)
            .map(|samples| samples.iter().map(|s| s[column]).collect())
            .unwrap_or_default()
    }
}
