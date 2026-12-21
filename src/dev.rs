//! Optional, local attribution for developer workloads. Never search arbitrary
//! command arguments for a product name: prompts and filenames can mention it.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::filter::FilterQuery;
use crate::model::{ProcessInfo, Snapshot};
use crate::view::{Row, RowId, ViewMode, node_project};

#[derive(Clone, Debug)]
pub struct Group {
    pub key: String,
    pub name: String,
    pub folder: Option<String>,
    pub root: Option<u32>,
    pub pids: Vec<u32>,
}

fn executable(s: &str) -> String {
    let base = s
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_owned()
}

fn tool(p: &ProcessInfo) -> String {
    let exe = executable(&p.exe_path);
    if exe.is_empty() {
        executable(&p.name)
    } else {
        exe
    }
}

fn agent(p: &ProcessInfo, exe: &str) -> Option<&'static str> {
    let mut parts = p.cmdline.split_whitespace();
    let argv0 = parts.next().unwrap_or_default();
    let script = parts.next().unwrap_or_default().replace('\\', "/");
    let target = match exe {
        "node" | "bun" | "nodejs" => {
            if script.ends_with("/@anthropic-ai/claude-code/cli.js") {
                "claude"
            } else if script.ends_with("/@openai/codex/bin/codex.js") {
                "codex"
            } else if script.ends_with("/@google/gemini-cli/dist/index.js") {
                "gemini"
            } else if script.ends_with("/.bin/claude") {
                "claude"
            } else if script.ends_with("/.bin/codex") {
                "codex"
            } else {
                return None;
            }
        }
        _ if p.exe_path.contains("/.local/share/claude/versions/")
            && executable(argv0) == "claude" =>
        {
            "claude"
        }
        _ => exe,
    };
    // Electron's desktop processes are not CLI sessions.
    if p.exe_path.contains(".app/Contents/MacOS/") || (target == "codex" && script == "app-server")
    {
        return None;
    }
    match target {
        "claude" => Some("Claude Code"),
        "codex" => Some("Codex"),
        "gemini" => Some("Gemini CLI"),
        "opencode" => Some("OpenCode"),
        "aider" => Some("Aider"),
        _ => None,
    }
}

fn developer(exe: &str) -> bool {
    matches!(
        exe,
        "node"
            | "nodejs"
            | "bun"
            | "deno"
            | "npm"
            | "npx"
            | "pnpm"
            | "yarn"
            | "python"
            | "python3"
            | "uv"
            | "uvicorn"
            | "gunicorn"
            | "ruby"
            | "rails"
            | "cargo"
            | "rustc"
            | "go"
            | "java"
            | "gradle"
            | "php"
            | "swift"
            | "swiftc"
            | "dotnet"
            | "vite"
            | "next"
            | "tsx"
            | "zig"
            | "elixir"
            | "mix"
    ) || exe
        .strip_prefix("python3.")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn project_root(dir: &str) -> Option<String> {
    let dir = Path::new(dir);
    if !dir.is_absolute() || dir.parent().is_none() {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // Bound the walk. Do not crawl a directory or read file contents.
    for base in dir.ancestors().take(12) {
        if base.parent().is_none() || home.as_deref() == Some(base) {
            break;
        }
        if [
            ".git",
            "package.json",
            "pyproject.toml",
            "Cargo.toml",
            "go.mod",
            "deno.json",
            "Gemfile",
            "Package.swift",
            "pom.xml",
            "composer.json",
            "build.gradle",
        ]
        .iter()
        .any(|file| base.join(file).exists())
        {
            return Some(base.to_string_lossy().into_owned());
        }
    }
    if home.as_deref() == Some(dir) || dir.starts_with("/System") || dir.starts_with("/usr") {
        return None;
    }
    Some(dir.to_string_lossy().into_owned())
}

fn label(dir: &str) -> &str {
    dir.rsplit(['/', '\\']).next().unwrap_or(dir)
}

pub fn collect(snap: &mut Snapshot) {
    let mut roots = HashMap::<String, Option<String>>::new();
    snap.development = discover(&snap.processes, |p| {
        let cwd = node_project(p)
            .map(str::to_owned)
            .or_else(|| crate::platform::working_directory(p.pid))
            .or_else(|| {
                // Windows supplies image paths but no working directory.
                let path = Path::new(&p.exe_path);
                path.ancestors()
                    .find(|dir| {
                        matches!(
                            dir.file_name().and_then(|s| s.to_str()),
                            Some(".venv" | "node_modules" | "target")
                        )
                    })
                    .and_then(|dir| dir.parent())
                    .map(|dir| dir.to_string_lossy().into_owned())
            })?;
        roots
            .entry(cwd.clone())
            .or_insert_with(|| {
                // Resolve symlinks and macOS aliases before using a path as group identity.
                let path = std::fs::canonicalize(&cwd).unwrap_or_else(|_| PathBuf::from(&cwd));
                project_root(&path.to_string_lossy())
            })
            .clone()
    });
}

fn discover(
    procs: &[ProcessInfo],
    mut folder: impl FnMut(&ProcessInfo) -> Option<String>,
) -> Vec<Group> {
    let mut parents = HashMap::new();
    let mut agents = HashMap::new();
    let mut dirs = HashMap::new();
    for p in procs.iter().filter(|p| p.is_mine && !p.restricted) {
        parents.insert(p.pid, p.ppid);
        let exe = tool(p);
        let kind = agent(p, &exe);
        if let Some(name) = kind {
            agents.insert(
                p.pid,
                (
                    name,
                    p.start_id,
                    matches!(exe.as_str(), "node" | "nodejs" | "bun"),
                ),
            );
        }
        if (kind.is_some() || developer(&exe))
            && let Some(dir) = folder(p)
        {
            dirs.insert(p.pid, dir);
        }
    }
    let mut groups = HashMap::new();
    for &pid in parents.keys() {
        let mut id = pid;
        let mut project = None;
        let mut session = None;
        // A launcher and its native CLI child form one session. A different
        // nested agent gets its own row. Each PID counts once per view.
        for _ in 0..64 {
            if project.is_none() {
                project = dirs.get(&id);
            }
            if let Some(&(name, start, launcher)) = agents.get(&id)
                && session.is_none_or(|(child, kind, _)| {
                    launcher
                        && kind == name
                        && parents.get(&child) == Some(&id)
                        && agents.get(&child).is_some_and(|&(_, _, wrapped)| !wrapped)
                })
            {
                session = Some((id, name, start));
            }
            let Some(&next) = parents.get(&id) else { break };
            if next == 0 || next == id {
                break;
            }
            id = next;
        }
        if let Some(path) = project {
            let key = format!("project:{path}");
            groups
                .entry(key.clone())
                .or_insert_with(|| Group {
                    key,
                    name: label(path).to_owned(),
                    folder: Some(path.clone()),
                    root: None,
                    pids: vec![],
                })
                .pids
                .push(pid);
        }
        if let Some((root, name, start)) = session {
            let key = format!("agent:{root}:{start}");
            groups
                .entry(key.clone())
                .or_insert_with(|| {
                    let folder = dirs.get(&root).cloned();
                    let suffix = folder
                        .as_deref()
                        .map_or(String::new(), |d| format!(" · {}", label(d)));
                    Group {
                        key,
                        name: format!("{name} #{root}{suffix}"),
                        folder,
                        root: Some(root),
                        pids: vec![],
                    }
                })
                .pids
                .push(pid);
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    let mut duplicates = HashSet::new();
    let mut seen = HashSet::new();
    for group in &groups {
        if group.root.is_none() && !seen.insert(group.name.clone()) {
            duplicates.insert(group.name.clone());
        }
    }
    for group in &mut groups {
        group.pids.sort_unstable();
        if group.root.is_none() && duplicates.contains(&group.name) {
            group.name = group.folder.clone().unwrap_or_default();
        }
    }
    groups
}

pub fn rows(snap: &Snapshot, mode: ViewMode, query: &FilterQuery) -> Vec<Row> {
    let by_pid: HashMap<_, _> = snap.processes.iter().map(|p| (p.pid, p)).collect();
    snap.development
        .iter()
        .filter(|g| g.root.is_some() == (mode == ViewMode::Agents))
        .filter_map(|g| {
            let members: Vec<_> = g
                .pids
                .iter()
                .filter_map(|id| by_pid.get(id).copied())
                .collect();
            if !members.iter().any(|p| query.matches_group(p, &g.name)) {
                return None;
            }
            let ports: BTreeSet<_> = members
                .iter()
                .flat_map(|p| p.ports.iter().cloned())
                .collect();
            Some(Row {
                id: RowId::Development(g.key.clone()),
                name: g.name.clone(),
                prefix: String::new(),
                pids: g.pids.clone(),
                system: false,
                cpu: Some(members.iter().map(|p| p.cpu_pct).sum()),
                mem: Some(members.iter().map(|p| p.mem_bytes).sum()),
                disk: Some(
                    members
                        .iter()
                        .map(|p| p.disk_read_bps + p.disk_write_bps)
                        .sum(),
                ),
                ports: ports.into_iter().collect(),
                devices: vec![],
                net: (0., 0.),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{mk, snapshot};

    #[test]
    fn projects_group_helpers_separate_same_names_and_match_labels() {
        let mut node = mk(10, 1, "node", 3., 50);
        node.disk_read_bps = 12.;
        let mut python = mk(11, 1, "python3.12", 5., 20);
        python.disk_write_bps = 10.;
        let helper = mk(12, 11, "worker", 2., 10);
        let other = mk(13, 1, "bun", 1., 40);
        let mut foreign = mk(14, 10, "node", 15., 100);
        foreign.is_mine = false;
        let mut snap = snapshot(vec![node, python, helper, other, foreign], 26.);
        snap.development = discover(&snap.processes, |p| {
            Some(if p.pid == 13 { "/b/demo" } else { "/a/demo" }.into())
        });
        let projects = rows(&snap, ViewMode::Projects, &FilterQuery::parse("/a/demo"));
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].pids, vec![10, 11, 12]);
        assert_eq!(projects[0].cpu, Some(10.));
        assert_eq!(projects[0].mem, Some(80));
        assert_eq!(projects[0].disk, Some(22.));
        assert_eq!(
            rows(&snap, ViewMode::Projects, &FilterQuery::parse("-/a/demo")).len(),
            1
        );
        assert_eq!(
            rows(&snap, ViewMode::Projects, &FilterQuery::parse("pid:12"))[0].mem,
            Some(80)
        );
    }

    #[test]
    fn agent_launchers_and_helpers_count_once_per_session() {
        let mut launcher = mk(10, 1, "node", 1., 10);
        launcher.cmdline = "node /usr/lib/node_modules/@openai/codex/bin/codex.js".into();
        let mut unrelated = mk(15, 1, "python", 1., 5);
        unrelated.cmdline = "python notes.py claude codex".into();
        let mut snap = snapshot(
            vec![
                launcher,
                mk(11, 10, "codex", 2., 15),
                mk(12, 11, "sh", 0., 1),
                mk(13, 12, "claude", 2., 2),
                mk(14, 13, "worker", 1., 4),
                unrelated,
                mk(16, 1, "codex", 1., 6),
            ],
            7.,
        );
        snap.development = discover(&snap.processes, |_| Some("/work/example".into()));
        let sessions = rows(&snap, ViewMode::Agents, &FilterQuery::default());
        assert_eq!(sessions.len(), 3);
        let find = |pid| sessions.iter().find(|r| r.pids.contains(&pid)).unwrap();
        assert_eq!(find(11).pids, vec![10, 11, 12]);
        assert_eq!(find(13).pids, vec![13, 14]);
        assert_eq!(find(16).pids, vec![16]);
        assert!(find(11).name.contains("Codex #10"));
        assert_eq!(
            rows(&snap, ViewMode::Agents, &FilterQuery::parse("claude"))[0].mem,
            Some(6)
        );
    }

    #[test]
    fn nested_sessions_of_the_same_tool_remain_independent() {
        let procs = vec![
            mk(10, 1, "codex", 1., 1),
            mk(11, 10, "sh", 2., 1),
            mk(12, 11, "codex", 3., 1),
            mk(13, 12, "codex", 2., 1),
        ];
        let groups = discover(&procs, |_| None);
        assert_eq!(groups.len(), 3);
        for (root, pids) in [(10, vec![10, 11]), (12, vec![12]), (13, vec![13])] {
            assert_eq!(
                groups.iter().find(|g| g.root == Some(root)).unwrap().pids,
                pids
            );
        }
    }

    #[test]
    fn only_known_programs_and_launchers_are_classified() {
        for (name, cmd, expected) in [
            (
                "node",
                "node /bin/@anthropic-ai/claude-code/cli.js",
                Some("Claude Code"),
            ),
            (
                "node",
                "node /usr/@google/gemini-cli/dist/index.js",
                Some("Gemini CLI"),
            ),
            ("opencode.exe", "opencode", Some("OpenCode")),
            ("aider", "aider", Some("Aider")),
            ("node", "node /tmp/codex.js", None),
            ("codex", "codex app-server", None),
            ("not-codex", "not-codex", None),
        ] {
            let mut p = mk(1, 0, name, 0., 0);
            p.cmdline = cmd.into();
            assert_eq!(agent(&p, &tool(&p)), expected);
        }
    }
}
