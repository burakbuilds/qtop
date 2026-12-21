# qtop

A system monitor for the terminal on macOS, Linux and Windows. Pick a tab, see which app is using the most, and quit it if you want to.

![The CPU tab of qtop with sample data](assets/screenshot.png)

## Install

On macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/burakbuilds/qtop/main/install.sh | sh
```

Then run `qtop`. The script installs the latest release to `~/.local/bin` or `/usr/local/bin`, and tells you what to do if that folder is not on your `PATH`. Set `QTOP_INSTALL_DIR` to choose another folder. To update later, run `qtop update` or `qtop upgrade`.

On Windows, download `qtop-windows-x64.zip` from the [releases page](https://github.com/burakbuilds/qtop/releases) and move `qtop.exe` to a folder on your `PATH`. There, `qtop update` tells you when a newer version is out.

The releases page has the macOS and Linux files too, with checksums in `SHA256SUMS`. The macOS builds are not notarized, so macOS blocks them when they are downloaded with a browser. The install script avoids that.

With a recent stable Rust toolchain you can build it yourself:

```sh
cargo install --git https://github.com/burakbuilds/qtop --locked
```

## Use

The five tabs are CPU, Memory, Disk, Network and Ports. Each one starts with the single number that matters, followed by the apps behind it, busiest first. Blue is normal. Orange means something needs your attention.

The panel on the right describes the selected app and has buttons to quit, force quit or pause it. In windows narrower than 90 columns or shorter than 20 rows, press Enter to open the panel in place of the list. Everything can be clicked, and the mouse wheel scrolls.

| Key | Action |
| --- | --- |
| ↑ / ↓ | Choose an app |
| ← / → or 1–5 | Switch tab |
| Enter | Move to the panel. ← / → choose a button and Enter presses it |
| Esc | Go back |
| Delete | Quit the app, after a confirmation |
| / | Search as you type. Enter keeps the search and Esc clears it |
| Space | Pause or resume updates |
| ? | Show all keys |
| q | Exit |

More keys for when you need them:

| Key | Action |
| --- | --- |
| K / p | Force quit / pause or resume the app |
| s / r | Sort by usage, name or PID / reverse the order |
| v | Cycle through apps, processes, tree, projects and agents |
| P / A | Toggle project view / agent monitoring |
| m | Details about this machine, including each core |
| c / y | Copy the command or PID |
| + / - | Update faster or slower |
| g / G | Follow the top row / jump to the last row |
| : | Find a command by name |

CPU figures are shares of the whole machine, so the apps add up to the number at the top. They are averaged over a few samples to keep the list steady. Charts keep up to 60 samples.

Background processes of the operating system share one row, named after the system. It cannot be quit. On macOS, helpers that the system runs for an app, such as the ones that draw web pages, count towards that app. A Node or Bun command that starts with an absolute script path under `node_modules` is named after its project folder. Choose **Show all processes** in the panel to see what an app is made of.

Quit asks the app's main process to close and lets it clean up its helpers. Force quit and pause apply to all of its processes. When a row covers several separate programs, or the terminal qtop runs in, the confirmation says so and starts on Cancel. If a process has exited and its PID was reused, qtop sends nothing.

## Projects and coding agents

```sh
qtop --projects
qtop --agents
qtop --view projects --sort mem
qtop --agents --filter codex --json
qtop --projects --port 3000 --dump
```

Use **P** or **A** in the terminal. Press the same key again to return to apps. Enter opens the selected group, Esc returns to the list. Choose a specific process before quitting or pausing it. The Network tab continues to show interfaces for the whole machine.

**Projects** groups recognized developer tools such as Node, Bun, Python, Cargo and their helpers by folder. On macOS and Linux qtop uses the nearest project marker (for example `.git`, `package.json`, `pyproject.toml` or `Cargo.toml`), falling back to the working directory when available. Two directories with the same name stay separate. Helpers inherit the nearest recognized ancestor's project unless they have a project of their own.

**Agents** groups recognizable Codex, Claude Code, Gemini CLI, OpenCode and Aider processes with their descendants. Sessions have separate root PIDs. CPU, memory, disk activity and ports describe local processes. Token usage, API cost and remote activity are outside these measurements.

Detection is heuristic. Resources of a process can appear in both views but count once within a view. Unknown launchers and processes without permission to inspect them may be missing. Windows exposes fewer details here, so detection uses visible executables and project-local paths such as `.venv` or `target`. Developer grouping runs only when requested.

Filtering selects groups with a matching member or label. Totals include the whole selected group. The drill-down keeps the current filter. JSON output uses a `projects` or `agents` array with names, folders, root PIDs, member PIDs, CPU share, memory in bytes, combined disk bytes per second and ports. Sorting and `--top` apply to groups.

## Command line

```sh
qtop --filter 'node mem>200m -chrome'
qtop --port 3000
qtop --port 3000 --json
qtop --dump --sort mem --top 10
qtop --json --sort cpu --top 5
qtop --inspect 1234
qtop --bench 5 --interval 1000
```

If a dev server says a port is busy, run `qtop --port 3000`. The Ports tab opens with a row for each matching process, so you can inspect the PID before deciding what to do. Add `--dump` or `--json` for a single snapshot. The shortcut accepts ports 1–65535 and combines with `--filter`.

Filters combine with AND. Quote expressions containing spaces or comparison operators. Try `cpu>5`, `disk>1m`, `user:alice`, `pid:42` or `state:run`. Put `-` in front of any term to exclude it, as in `-user:root` or `-cpu<1`. A term with an invalid value, such as `mem>2x`, is an error on the command line and shows no process rows until corrected in the search box. CPU thresholds are shares of the whole machine, from 0 to 100. Memory and disk filters use binary units. Disk thresholds apply to combined bytes read and written per second.

Text snapshots default to 20 processes. JSON includes all matching processes by default. Both sort before applying the limit. Host totals describe the whole system. Network totals skip tunnels and bridges when a physical interface is present, because the same traffic would be counted twice. The benchmark measures sampling without drawing the interface.

Hardware readings and access to process details vary by OS and permissions. On macOS, memory and disk usage of processes owned by other users is hidden (`null` in JSON) unless qtop runs with `sudo`. Windows currently uses executable paths for commands. Quit and force quit both force termination on Windows, where pause and resume are unavailable.

## Development

Run `cargo test --locked` for unit tests and a native sampling check. After `cargo build --release --locked`, run `python3 tests/snapshots.py` (or `python` on Windows) to check sorting, filtering and row limits on real snapshots. Bug reports and pull requests are welcome.

## License

[MIT](LICENSE)
