use crate::emit;
use crate::filter::FilterQuery;
use crate::view::{SortKey, ViewMode};
use std::process;

pub const MIN_INTERVAL_MS: u64 = 250;
pub const MAX_INTERVAL_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Tui,
    Dump,
    Json,
    InspectPid(u32),
    Bench { samples: usize },
    Update,
}

#[derive(Debug)]
pub struct Cli {
    pub mode: Mode,
    pub top: Option<usize>,
    pub interval_ms: u64,
    pub filter: String,
    pub view_mode: ViewMode,
    pub sort_key: SortKey,
}

impl Cli {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut args = args.into_iter().peekable();
        let mut port = None;
        let mut view = None;
        let mut sort = None;
        let mut cli = Self {
            mode: Mode::Tui,
            top: None,
            interval_ms: 1000,
            filter: String::new(),
            view_mode: ViewMode::Grouped,
            sort_key: SortKey::Cpu,
        };

        while let Some(arg) = args.next() {
            let missing = || format!("{arg} requires a value");
            let invalid = || format!("invalid value for {arg}");
            match arg.as_str() {
                "-h" | "--help" => {
                    print_help();
                    process::exit(0);
                }
                "-V" | "--version" => {
                    emit(concat!("qtop ", env!("CARGO_PKG_VERSION")));
                    process::exit(0);
                }
                "update" | "upgrade" => cli.set_mode(Mode::Update)?,
                "--dump" => cli.set_mode(Mode::Dump)?,
                "--json" => cli.set_mode(Mode::Json)?,
                "--bench" => {
                    let samples = args
                        .next_if(|s| !s.starts_with('-'))
                        .map(|s| s.parse::<usize>())
                        .transpose()
                        .map_err(|_| invalid())?
                        .unwrap_or(5)
                        .clamp(1, 60);
                    cli.set_mode(Mode::Bench { samples })?;
                }
                "--top" => {
                    cli.top = Some(
                        args.next()
                            .ok_or_else(missing)?
                            .parse()
                            .map_err(|_| invalid())?,
                    );
                }
                "--projects" => view = Some(ViewMode::Projects),
                "--agents" => view = Some(ViewMode::Agents),
                "--port" => {
                    if port.is_some() {
                        return Err("specify --port only once".into());
                    }
                    let number = args
                        .next()
                        .ok_or_else(missing)?
                        .parse::<std::num::NonZeroU16>()
                        .map_err(|_| "--port requires a number from 1 to 65535")?;
                    port = Some(number);
                }
                "--inspect" => {
                    let pid = args
                        .next()
                        .ok_or_else(missing)?
                        .parse()
                        .map_err(|_| "--inspect requires a numeric PID")?;
                    cli.set_mode(Mode::InspectPid(pid))?;
                }
                "-i" | "--interval" => {
                    cli.interval_ms = args
                        .next()
                        .ok_or_else(missing)?
                        .parse::<u64>()
                        .map_err(|_| invalid())?
                        .clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
                }
                "-f" | "--filter" => {
                    // Single-dash exclusions such as -chrome are valid queries.
                    cli.filter = args.next_if(|s| !s.starts_with("--")).ok_or_else(missing)?;
                    if let Some(error) = FilterQuery::parse(&cli.filter).error {
                        return Err(format!("filter term {error}"));
                    }
                }
                "-v" | "--view" => {
                    let value = args.next().ok_or_else(missing)?.to_ascii_lowercase();
                    view = Some(match value.as_str() {
                        "flat" => ViewMode::Flat,
                        "tree" => ViewMode::Tree,
                        "project" | "projects" => ViewMode::Projects,
                        "agent" | "agents" => ViewMode::Agents,
                        "grouped" => ViewMode::Grouped,
                        _ => return Err(invalid()),
                    });
                }
                "-s" | "--sort" => {
                    let value = args.next().ok_or_else(missing)?.to_ascii_lowercase();
                    sort = Some(match value.as_str() {
                        "cpu" => SortKey::Cpu,
                        "mem" | "ram" => SortKey::Mem,
                        "disk" | "io" => SortKey::Disk,
                        "pid" => SortKey::Pid,
                        "name" => SortKey::Name,
                        "ports" | "port" => SortKey::Ports,
                        _ => return Err(invalid()),
                    });
                }
                _ => return Err(format!("unknown argument '{arg}'")),
            }
        }

        if cli.top.is_some() {
            match cli.mode {
                Mode::Tui => cli.mode = Mode::Dump,
                Mode::Dump | Mode::Json => {}
                _ => return Err("--top requires --dump or --json".into()),
            }
        }
        if let Some(number) = port {
            if !matches!(cli.mode, Mode::Tui | Mode::Dump | Mode::Json) {
                return Err("--port requires the interactive view, --dump or --json".into());
            }
            if !cli.filter.is_empty() {
                cli.filter.push(' ');
            }
            cli.filter.push_str(&format!("port:{number}"));
            // A grouped row can include unrelated processes sharing the same executable.
            cli.view_mode = ViewMode::Flat;
            cli.sort_key = SortKey::Ports;
        }
        cli.view_mode = view.unwrap_or(cli.view_mode);
        cli.sort_key = sort.unwrap_or(cli.sort_key);
        if cli.view_mode.development() && !matches!(cli.mode, Mode::Dump | Mode::Json | Mode::Tui) {
            return Err(
                "project and agent views require the interactive view, --dump or --json".into(),
            );
        }
        Ok(cli)
    }

    fn set_mode(&mut self, mode: Mode) -> Result<(), String> {
        if self.mode != Mode::Tui && self.mode != mode {
            return Err("choose one of update, --dump, --json, --inspect or --bench".into());
        }
        self.mode = mode;
        Ok(())
    }
}

fn print_help() {
    emit(format!(
        "qtop {} — a simple system monitor for the terminal

USAGE:
  qtop [OPTIONS]
  qtop update            Install the latest release (or: qtop upgrade)

OPTIONS:
  --dump                 Print a single human-readable snapshot of all metrics and exit
  --json                 Print full snapshot as JSON and exit
  --top <N>              Limit rows in --dump / --json (default: 20 / all). Alone implies --dump
  --bench [N]            Time N samples (1..60, default: 5)
  --port <N>             Show processes using port N (defaults to the flat Ports view)
  --inspect <PID>        Inspect a single process (cwd, ports, cmd, parent chain) and exit
  -i, --interval <MS>    Refresh interval in milliseconds (250..10000, default: 1000)
  -f, --filter <QUERY>   Process filter (e.g. 'node cpu>5 mem>200m port:3000 -chrome')
  -v, --view <MODE>      grouped | flat | tree | projects | agents
  --projects             Group development processes by project folder
  --agents               Show coding agent sessions and their children
  -s, --sort <COL>       Sort processes by cpu | mem | disk | ports | name | pid
  -V, --version          Print version
  -h, --help             Print this help",
        env!("CARGO_PKG_VERSION")
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> Result<Cli, String> {
        Cli::parse(args.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn row_limit_is_independent_of_argument_order() {
        for (flag, mode) in [("--json", Mode::Json), ("--dump", Mode::Dump)] {
            for args in [format!("--top 3 {flag}"), format!("{flag} --top 3")] {
                let cli = parse(&args).unwrap();
                assert_eq!((cli.mode, cli.top), (mode, Some(3)));
            }
        }
        assert_eq!(parse("--top 0").unwrap().mode, Mode::Dump);
        assert_eq!(parse("--json").unwrap().top, None);
    }

    #[test]
    fn port_shortcut_composes_with_filters_and_explicit_preferences() {
        let cli = parse("--port 3000").unwrap();
        assert_eq!(cli.mode, Mode::Tui);
        assert_eq!(cli.view_mode, ViewMode::Flat);
        assert_eq!(cli.sort_key, SortKey::Ports);
        assert_eq!(cli.filter, "port:3000");
        for args in [
            "--port 8080 -f node --view tree --sort pid --json",
            "--sort pid --json --view tree -f node --port 8080",
        ] {
            let cli = parse(args).unwrap();
            assert_eq!(cli.mode, Mode::Json);
            assert_eq!(cli.view_mode, ViewMode::Tree);
            assert_eq!(cli.sort_key, SortKey::Pid);
            assert_eq!(cli.filter, "node port:8080");
        }
        assert_eq!(parse("--top 5 --port 65535").unwrap().mode, Mode::Dump);
    }

    #[test]
    fn developer_views_work_with_cli_output_and_port_selection() {
        assert_eq!(
            parse("--agents --json").unwrap().view_mode,
            ViewMode::Agents
        );
        assert_eq!(
            parse("--view projects --port 8080").unwrap().view_mode,
            ViewMode::Projects
        );
        assert_eq!(
            parse("--projects --dump").unwrap().view_mode,
            ViewMode::Projects
        );
        assert_eq!(parse("-v agents").unwrap().view_mode, ViewMode::Agents);
        assert!(parse("--agents --inspect 15").is_err());
        assert!(parse("--projects --bench").is_err());
    }

    #[test]
    fn optional_bench_count_preserves_next_flag() {
        let cli = parse("--bench -i 500").unwrap();
        assert_eq!(cli.mode, Mode::Bench { samples: 5 });
        assert_eq!(cli.interval_ms, 500);
    }

    #[test]
    fn invalid_values_and_conflicting_modes_fail() {
        for args in [
            "--top",
            "--top foo",
            "--port",
            "--port 0",
            "--port 65536",
            "--port xyz",
            "--port 1 --port 2",
            "--port 1 --inspect 42",
            "--bench --port 42",
            "update --port 42",
            "--view typo",
            "--sort size",
            "-i xx",
            "--filter --dump",
            "--filter mem>2x",
            "--inspect abc",
            "--bench nope",
            "--json --dump",
            "--inspect 1 --top 2",
            "update --json",
            "updat",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
        assert_eq!(parse("-f -chrome").unwrap().filter, "-chrome");
    }

    #[test]
    fn update_and_upgrade_are_the_same() {
        assert_eq!(parse("update").unwrap().mode, Mode::Update);
        assert_eq!(parse("upgrade").unwrap().mode, Mode::Update);
        assert_eq!(parse("--filter update").unwrap().mode, Mode::Tui);
    }
}
