mod cli;
mod dev;
mod filter;
mod format;
mod model;
mod platform;
mod tui;
mod update;
mod view;

use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::process;
use std::thread;
use std::time::Duration;

use crate::cli::{Cli, Mode};
use crate::filter::FilterQuery;
use crate::format::{detail_to_text, snapshot_to_dump_text, snapshot_to_json};
use crate::platform::{SampleOptions, create_backend};
use crate::tui::TuiConfig;
use crate::view::compare_procs;

/// Print a line. A reader that stops early, such as `head`, is a normal way to finish.
fn emit(text: impl Display) {
    if let Err(err) = writeln!(io::stdout(), "{text}") {
        if err.kind() == io::ErrorKind::BrokenPipe {
            process::exit(0);
        }
        eprintln!("qtop: {err}");
        process::exit(1);
    }
}

fn main() {
    let cli = Cli::parse(std::env::args().skip(1)).unwrap_or_else(|err| {
        eprintln!("qtop: {err} (try --help)");
        process::exit(2);
    });
    let mut backend = create_backend();

    match cli.mode {
        Mode::Update => {
            if let Err(err) = update::run() {
                eprintln!("qtop: {err}");
                process::exit(1);
            }
        }
        Mode::Tui => {
            if !io::stdout().is_terminal() {
                eprintln!("qtop: the interactive view needs a terminal (try --dump or --json)");
                process::exit(1);
            }
            let cfg = TuiConfig {
                interval_ms: cli.interval_ms,
                initial_filter: cli.filter,
                initial_mode: cli.view_mode,
                initial_sort: cli.sort_key,
            };
            if let Err(e) = tui::run(backend, cfg) {
                eprintln!("qtop: cannot open the interactive view: {e} (try --dump or --json)");
                process::exit(1);
            }
        }
        Mode::Dump | Mode::Json => {
            backend.hardware();
            backend.sample(SampleOptions::default());
            thread::sleep(Duration::from_millis(350));
            let mut snap = backend.sample(SampleOptions {
                force_port_scan: true,
            });
            snap.hardware = backend.hardware();
            let query = FilterQuery::parse(&cli.filter);
            if cli.view_mode.development() {
                dev::collect(&mut snap);
                let rows = view::build_rows(
                    &snap,
                    &view::RowOptions {
                        query: &query,
                        mode: cli.view_mode,
                        scope: None,
                        ports_only: false,
                        sort: cli.sort_key,
                        desc: true,
                    },
                );
                let json = cli.mode == Mode::Json;
                let limit = cli.top.unwrap_or(if json { usize::MAX } else { 20 });
                emit(format::development_output(
                    &snap,
                    &rows[..rows.len().min(limit)],
                    cli.view_mode,
                    json,
                ));
                return;
            }
            snap.processes.retain(|p| query.matches(p));
            snap.processes
                .sort_by(|a, b| compare_procs(a, b, cli.sort_key, true));
            if cli.mode == Mode::Json {
                emit(snapshot_to_json(&snap, cli.top));
            } else {
                emit(snapshot_to_dump_text(&snap, cli.top.unwrap_or(20)).trim_end());
            }
        }
        Mode::InspectPid(pid) => {
            let _ = backend.sample(SampleOptions {
                force_port_scan: false,
            });
            thread::sleep(Duration::from_millis(200));
            let snap = backend.sample(SampleOptions {
                force_port_scan: false,
            });
            match backend.inspect(pid, &snap) {
                Some(d) => emit(detail_to_text(&d)),
                None => {
                    eprintln!("qtop: PID {} not found", pid);
                    process::exit(1);
                }
            }
        }
        Mode::Bench { samples } => {
            let _ = backend.sample(SampleOptions {
                force_port_scan: false,
            });
            for i in 1..=samples {
                thread::sleep(Duration::from_millis(cli.interval_ms));
                let snap = backend.sample(SampleOptions {
                    force_port_scan: false,
                });
                emit(format!(
                    "tick {:>2} | sample {:>6.2}ms | ports_fresh={:<5} | self_cpu {:>4.2}% | self_mem {:>6} | procs {}",
                    i,
                    snap.meta.sample_duration_us as f64 / 1000.0,
                    snap.meta.port_scan_fresh,
                    snap.meta.self_cpu_pct,
                    format::fmt_bytes(snap.meta.self_rss_bytes),
                    snap.meta.total_processes
                ));
            }
        }
    }
}
