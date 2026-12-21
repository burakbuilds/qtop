mod history;
mod palette;
pub mod render;
pub mod screen;
mod theme;

use std::collections::{HashMap, HashSet};
use std::io::{self, BufWriter};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};

use crate::cli::{MAX_INTERVAL_MS, MIN_INTERVAL_MS};
use crate::filter::FilterQuery;
use crate::model::{Hardware, MemoryPressure, ProcessDetail, ProcessInfo, ProcessState, Snapshot};
use crate::platform::{PlatformBackend, ProcessAction, SampleOptions};
use crate::view::{Row, RowId, RowOptions, SortKey, ViewMode, build_rows, interface_rows};
use history::History;
use palette::Palette;
use render::{Layout, render_frame};
use screen::Screen;

/// Long enough to measure rates, short enough to go unnoticed.
const SECOND_SAMPLE: Duration = Duration::from_millis(120);

pub struct TuiConfig {
    pub interval_ms: u64,
    pub initial_filter: String,
    pub initial_mode: ViewMode,
    pub initial_sort: SortKey,
}

struct Order {
    action: ProcessAction,
    name: String,
    targets: Vec<(u32, u64)>,
}

enum SamplerCmd {
    SetInterval(u64),
    SetForcePorts(bool),
    WatchDevelopment(bool),
    SetInspectPid(Option<u32>),
    SetFrozen(bool),
    WatchHardware(bool),
    Action(Order),
    Copy(String),
    Quit,
}

enum Message {
    Input(io::Result<Event>),
    Snapshot(Box<Snapshot>, Option<Box<ProcessDetail>>),
    Hardware(Box<Hardware>),
    Detail(Option<Box<ProcessDetail>>),
    Toast(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Cpu,
    Memory,
    Disk,
    Network,
    Ports,
}

impl Tab {
    const ALL: [Self; 5] = [
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Network,
        Self::Ports,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Disk => "Disk",
            Self::Network => "Network",
            Self::Ports => "Ports",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Memory => "Mem",
            Self::Network => "Net",
            tab => tab.label(),
        }
    }

    fn sort(self) -> SortKey {
        match self {
            Self::Cpu | Self::Network => SortKey::Cpu,
            Self::Memory => SortKey::Mem,
            Self::Disk => SortKey::Disk,
            Self::Ports => SortKey::Ports,
        }
    }

    fn step(self, by: usize) -> Self {
        Self::ALL[(self as usize + by) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Quit,
    ForceQuit,
    Pause,
    Resume,
    ShowAll,
}

impl Button {
    fn label(self) -> &'static str {
        match self {
            Self::Quit => "Quit",
            Self::ForceQuit => "Force quit",
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::ShowAll => "Show all processes",
        }
    }
}

struct Confirm {
    title: String,
    lines: Vec<String>,
    yes: &'static str,
    accept: bool,
    order: Order,
    /// The details were only opened to ask this.
    close_panel: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Key(KeyCode),
    Tab(Tab),
    Sort(SortKey),
    Row(usize),
    Button(usize),
    Answer(bool),
    Command(usize),
    ClearFilter,
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        // Release builds abort on panic, so Drop would not run there.
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            report(info);
        }));
        terminal::enable_raw_mode()?;
        let guard = Self;
        let mut stdout = io::stdout();
        crossterm::execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn restore_terminal() {
    let mut stdout = io::stdout();
    let _ = io::Write::write_all(&mut stdout, b"\x1b[?2026l\x1b[?25h\x1b[0m");
    let _ = crossterm::execute!(stdout, DisableMouseCapture, LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}

pub fn run(mut backend: Box<dyn PlatformBackend>, cfg: TuiConfig) -> io::Result<()> {
    // Show the list right away. Rates need a second sample, which follows shortly.
    let mut first = backend.sample(SampleOptions::default());
    let watching_dev = cfg.initial_mode.development();
    if watching_dev {
        crate::dev::collect(&mut first);
    }

    let (cmd_tx, cmd_rx): (Sender<SamplerCmd>, Receiver<SamplerCmd>) = mpsc::channel();
    let (msg_tx, msg_rx): (Sender<Message>, Receiver<Message>) = mpsc::channel();
    let interval = cfg.interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
    let latest = first.clone();
    let input_tx = msg_tx.clone();
    let sampler_handle = thread::spawn(move || {
        sampler_loop(backend, latest, interval, watching_dev, cmd_rx, msg_tx);
    });

    let _guard = TerminalGuard::enter()?;
    thread::spawn(move || {
        loop {
            let event = event::read();
            let failed = event.is_err();
            if input_tx.send(Message::Input(event)).is_err() || failed {
                break;
            }
        }
    });
    let (tw, th) = terminal::size().unwrap_or((120, 36));
    let mut screen = Screen::new(tw, th);
    let mut stdout = BufWriter::with_capacity(32768, io::stdout());
    let mut app = App::new(first, cfg);
    app.sync_port_watch(&cmd_tx);
    let mut inspect_pid = None;
    let mut watching_hardware = false;
    let mut dirty = true;
    let mut next = None;

    'run: loop {
        while let Some(message) = next.take().or_else(|| msg_rx.try_recv().ok()) {
            match message {
                Message::Input(event) => {
                    match handle_event(&mut app, &mut screen, event?, &cmd_tx) {
                        Outcome::Exit => break 'run,
                        Outcome::Changed => dirty = true,
                        Outcome::Ignored => {}
                    }
                    break; // Clicks depend on what is on screen, so draw before the next one.
                }
                Message::Snapshot(snap, detail) => {
                    if !app.frozen {
                        app.receive(*snap);
                        app.show_detail(detail, inspect_pid);
                        dirty = true;
                    }
                }
                Message::Detail(detail) => {
                    dirty |= app.show_detail(detail, inspect_pid);
                }
                Message::Hardware(hardware) => {
                    app.hardware = *hardware;
                    dirty = true;
                }
                Message::Toast(text) => {
                    app.show_toast(text);
                    dirty = true;
                }
            }
        }

        if let Some((_, expires)) = &app.toast
            && Instant::now() >= *expires
        {
            app.toast = None;
            dirty = true;
        }

        if dirty {
            app.fit_to(screen.width(), screen.height());
            let target = app
                .rows
                .get(app.selected)
                .filter(|_| app.layout.panel.is_some())
                .and_then(|row| app.main_process(row))
                .map(|p| p.pid);
            if target != inspect_pid {
                inspect_pid = target;
                app.detail = None;
                let _ = cmd_tx.send(SamplerCmd::SetInspectPid(target));
            }
            if app.system.is_some() != watching_hardware {
                watching_hardware = !watching_hardware;
                let _ = cmd_tx.send(SamplerCmd::WatchHardware(watching_hardware));
            }
            render_frame(&mut screen, &mut app);
            screen.flush(&mut stdout)?;
            dirty = false;
        }

        next = match &app.toast {
            Some((_, expires)) => {
                let wait = expires.saturating_duration_since(Instant::now());
                msg_rx.recv_timeout(wait).ok()
            }
            None => msg_rx.recv().ok(),
        };
    }

    let _ = cmd_tx.send(SamplerCmd::Quit);
    let _ = sampler_handle.join();
    Ok(())
}

enum Outcome {
    Exit,
    Changed,
    Ignored,
}

fn handle_event(
    app: &mut App,
    screen: &mut Screen,
    event: Event,
    cmd_tx: &Sender<SamplerCmd>,
) -> Outcome {
    let exit = match event {
        Event::Resize(w, h) => {
            screen.resize(w, h);
            false
        }
        Event::Mouse(mouse) => {
            let hit = match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    screen.action_at(mouse.column as usize, mouse.row as usize)
                }
                MouseEventKind::ScrollUp => Some(Hit::Key(KeyCode::Up)),
                MouseEventKind::ScrollDown => Some(Hit::Key(KeyCode::Down)),
                _ => None,
            };
            let Some(hit) = hit else {
                return Outcome::Ignored;
            };
            handle_hit(app, hit, cmd_tx)
        }
        Event::Key(key) if key.kind == KeyEventKind::Press => handle_key(app, key, cmd_tx),
        _ => return Outcome::Ignored,
    };
    if exit { Outcome::Exit } else { Outcome::Changed }
}

struct App {
    snapshot: Snapshot,
    hardware: Hardware,
    history: History,
    /// Start ID and averaged CPU share per PID.
    averages: HashMap<u32, (u64, f32)>,
    /// What processes that have exited still add to the averaged total.
    lingering: f32,
    layout: Layout,
    tab: Tab,
    sort: SortKey,
    sort_desc: bool,
    view_mode: ViewMode,
    scope: Option<(String, String)>,
    query: FilterQuery,
    filter_text: String,
    filter_editing: bool,
    rows: Vec<Row>,
    selected: usize,
    selected_id: Option<RowId>,
    follow_top: bool,
    scroll: usize,
    focus: Option<usize>,
    /// Details replace the list. Only matters when both do not fit.
    panel_open: bool,
    detail: Option<ProcessDetail>,
    confirm: Option<Confirm>,
    system: Option<usize>,
    show_help: bool,
    palette: Option<Palette>,
    frozen: bool,
    interval_ms: u64,
    toast: Option<(String, Instant)>,
}

impl App {
    fn new(snapshot: Snapshot, cfg: TuiConfig) -> Self {
        let tab = match cfg.initial_sort {
            SortKey::Mem => Tab::Memory,
            SortKey::Disk => Tab::Disk,
            SortKey::Ports => Tab::Ports,
            SortKey::Cpu | SortKey::Name | SortKey::Pid => Tab::Cpu,
        };
        let mut app = Self {
            snapshot: snapshot.clone(),
            hardware: Hardware::default(),
            history: History::default(),
            averages: HashMap::new(),
            lingering: 0.0,
            layout: Layout::new(80, 24, false),
            tab,
            sort: cfg.initial_sort,
            sort_desc: true,
            view_mode: cfg.initial_mode,
            scope: None,
            query: FilterQuery::parse(&cfg.initial_filter),
            filter_text: cfg.initial_filter,
            filter_editing: false,
            rows: Vec::new(),
            selected: 0,
            selected_id: None,
            follow_top: true,
            scroll: 0,
            focus: None,
            panel_open: false,
            detail: None,
            confirm: None,
            system: None,
            show_help: false,
            palette: None,
            frozen: false,
            interval_ms: cfg.interval_ms,
            toast: None,
        };
        app.receive(snapshot);
        app
    }

    fn receive(&mut self, mut snap: Snapshot) {
        if !snap.meta.first {
            self.average_cpu(&mut snap);
            self.history.push(&snap);
        }
        self.snapshot = snap;
        self.rebuild_rows();
    }

    /// Ignores details of a process that is no longer selected.
    fn show_detail(&mut self, detail: Option<Box<ProcessDetail>>, wanted: Option<u32>) -> bool {
        let current = detail.as_ref().is_none_or(|d| Some(d.pid) == wanted);
        if current {
            self.detail = detail.map(|d| *d);
        }
        current
    }

    /// Average CPU use over the last few samples, so that the list does not
    /// reshuffle on every short burst. An app that starts or exits changes the
    /// total at once, as far as the measured total confirms it.
    fn average_cpu(&mut self, snap: &mut Snapshot) {
        const NEWEST: f32 = 0.4;
        let blend = |old: f32, new: f32| old + (new - old) * NEWEST;
        let unlisted = |s: &Snapshot| {
            let listed: f32 = s.processes.iter().map(|p| p.cpu_pct).sum();
            s.cpu.total_pct - s.cpu.exited_pct - listed
        };
        let hidden = unlisted(snap);
        let mut started = 0.0;
        let mut exited: f32 = self.averages.values().map(|(_, share)| share).sum();
        for p in &mut snap.processes {
            match self.averages.get(&p.pid) {
                Some(&(start_id, old)) if start_id == p.start_id => {
                    exited -= old;
                    p.cpu_pct = blend(old, p.cpu_pct);
                }
                _ => started += p.cpu_pct,
            }
        }
        if !self.averages.is_empty() {
            let (old, new) = (&self.snapshot.cpu, &mut snap.cpu);
            new.exited_pct = (hidden - unlisted(&self.snapshot)).min(exited).max(0.0);
            self.lingering = blend(self.lingering + exited, new.exited_pct).max(0.0);
            let average = blend(old.total_pct, new.total_pct);
            let step = (new.total_pct - average)
                .min(started * (1.0 - NEWEST))
                .max(-self.lingering);
            self.lingering += step.min(0.0);
            new.total_pct = average + step;
            let scale = new.total_pct / average.max(f32::EPSILON);
            new.user_pct = blend(old.user_pct, new.user_pct) * scale;
            new.sys_pct = blend(old.sys_pct, new.sys_pct) * scale;
        }
        self.averages = snap
            .processes
            .iter()
            .map(|p| (p.pid, (p.start_id, p.cpu_pct)))
            .collect();
    }

    fn measured<T>(&self, rate: Option<T>) -> Option<T> {
        rate.filter(|_| !self.snapshot.meta.first)
    }

    fn fit_to(&mut self, w: usize, h: usize) {
        self.layout = Layout::new(w, h, self.panel_open);
        self.keep_visible();
    }

    fn rebuild_rows(&mut self) {
        let build = |scope: Option<&str>| {
            build_rows(
                &self.snapshot,
                &RowOptions {
                    query: &self.query,
                    mode: self.view_mode,
                    scope,
                    ports_only: self.tab == Tab::Ports,
                    sort: self.sort,
                    desc: self.sort_desc,
                },
            )
        };
        self.rows = if self.tab == Tab::Network {
            interface_rows(&self.snapshot)
        } else {
            let rows = build(self.scope.as_ref().map(|(key, _)| key.as_str()));
            if rows.is_empty() && self.scope.is_some() && self.filter_text.is_empty() {
                let rows = build(None);
                self.scope = None;
                rows
            } else {
                rows
            }
        };

        let found = self
            .selected_id
            .as_ref()
            .and_then(|id| self.rows.iter().position(|r| r.id == *id));
        let busy = self.focus.is_some() || self.panel_open || self.confirm.is_some();
        if found.is_none() && busy {
            // Never move open details, or a question, on to some other app.
            self.close_panel();
            self.confirm = None;
        }
        self.selected = match found {
            Some(index) if !self.follow_top || busy => index,
            _ if self.follow_top => 0,
            _ => self.selected.min(self.rows.len().saturating_sub(1)),
        };
        self.selected_id = self.rows.get(self.selected).map(|r| r.id.clone());
        self.keep_visible();
    }

    fn show_from_top(&mut self) {
        self.follow_top = true;
        self.selected_id = None;
        self.close_panel();
        self.rebuild_rows();
    }

    fn select(&mut self, index: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.follow_top = false;
        self.selected = index.min(self.rows.len() - 1);
        self.selected_id = Some(self.rows[self.selected].id.clone());
        self.keep_visible();
    }

    fn keep_visible(&mut self) {
        let visible = self.layout.visible_rows();
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(visible));
        self.scroll = self
            .scroll
            .clamp((self.selected + 1).saturating_sub(visible), self.selected);
    }

    fn sync_port_watch(&self, cmd_tx: &Sender<SamplerCmd>) {
        let wants = self.tab == Tab::Ports || self.query.wants_ports();
        let _ = cmd_tx.send(SamplerCmd::SetForcePorts(wants));
    }

    fn show_toast(&mut self, text: String) {
        self.toast = Some((text, Instant::now() + Duration::from_secs(4)));
    }

    fn members(&self, row: &Row) -> Vec<&ProcessInfo> {
        let pids: HashSet<u32> = row.pids.iter().copied().collect();
        self.snapshot
            .processes
            .iter()
            .filter(|p| pids.contains(&p.pid))
            .collect()
    }

    /// The members that neither belong to nor were started by another member. Quitting these lets
    /// an app close its own helpers.
    fn roots(&self, row: &Row) -> Vec<&ProcessInfo> {
        let members = self.members(row);
        let pids: HashSet<u32> = members.iter().map(|p| p.pid).collect();
        members
            .into_iter()
            .filter(|p| !pids.contains(&p.ppid) && p.owner.is_none_or(|o| !pids.contains(&o)))
            .collect()
    }

    fn main_process(&self, row: &Row) -> Option<&ProcessInfo> {
        if let RowId::Development(key) = &row.id
            && let Some(root) = self
                .snapshot
                .development
                .iter()
                .find(|g| g.key == *key)
                .and_then(|g| g.root)
        {
            return self.snapshot.processes.iter().find(|p| p.pid == root);
        }
        self.roots(row)
            .into_iter()
            .max_by_key(|p| (p.mem_bytes, std::cmp::Reverse(p.pid)))
    }

    fn is_paused(&self, row: &Row) -> bool {
        self.main_process(row)
            .is_some_and(|p| p.state == ProcessState::Stopped)
    }

    fn contains_self(&self, row: &Row) -> bool {
        let parents: HashMap<u32, u32> = self
            .snapshot
            .processes
            .iter()
            .map(|p| (p.pid, p.ppid))
            .collect();
        let mut pid = std::process::id();
        for _ in 0..64 {
            if row.pids.contains(&pid) {
                return true;
            }
            match parents.get(&pid) {
                Some(&parent) if parent != pid && parent > 1 => pid = parent,
                _ => return false,
            }
        }
        false
    }

    /// Orange means one thing: this is worth looking at.
    fn needs_attention(&self, row: &Row) -> bool {
        match self.tab {
            Tab::Memory => {
                let quarter = self.snapshot.memory.total_bytes / 4;
                self.snapshot.memory.pressure != MemoryPressure::Normal
                    && row.mem.is_some_and(|m| m > 0 && m >= quarter)
            }
            Tab::Cpu => row.cpu.is_some_and(|c| c >= 25.0),
            _ => false,
        }
    }

    fn buttons(&self) -> Vec<Button> {
        let Some(row) = self.rows.get(self.selected) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if matches!(row.id, RowId::Development(_)) {
            return vec![Button::ShowAll];
        }
        if !row.system && !row.pids.is_empty() {
            out.extend([Button::Quit, Button::ForceQuit]);
            if !cfg!(windows) {
                out.push(match self.is_paused(row) {
                    true => Button::Resume,
                    false => Button::Pause,
                });
            }
        }
        if row.pids.len() > 1 {
            out.push(Button::ShowAll);
        }
        out
    }

    fn open_panel(&mut self) {
        if !self.rows.is_empty() {
            self.follow_top = false;
            self.panel_open = !self.layout.wide;
            self.focus = (!self.buttons().is_empty()).then_some(0);
        }
    }

    fn close_panel(&mut self) {
        self.focus = None;
        self.panel_open = false;
    }

    /// Returns true when the answer is to leave qtop itself.
    fn press(&mut self, button: Button, cmd_tx: &Sender<SamplerCmd>) -> bool {
        if button != Button::ShowAll
            && self
                .rows
                .get(self.selected)
                .is_some_and(|r| matches!(r.id, RowId::Development(_)))
        {
            self.show_toast("Open the group and select one process first".into());
            return false;
        }
        match button {
            Button::Quit => return self.ask(ProcessAction::Terminate),
            Button::ForceQuit => return self.ask(ProcessAction::Kill),
            Button::Pause => return self.ask(ProcessAction::Stop),
            Button::Resume => {
                if let Some(row) = self.rows.get(self.selected) {
                    let order = self.order(row, ProcessAction::Continue);
                    let _ = cmd_tx.send(SamplerCmd::Action(order));
                }
            }
            Button::ShowAll => {
                if let Some(Row {
                    id: RowId::App(key) | RowId::Development(key),
                    name,
                    ..
                }) = self.rows.get(self.selected)
                {
                    self.scope = Some((key.clone(), name.clone()));
                    self.show_from_top();
                }
            }
        }
        false
    }

    fn order(&self, row: &Row, action: ProcessAction) -> Order {
        let targets = match action {
            ProcessAction::Terminate => self.roots(row),
            _ => self.members(row),
        };
        Order {
            action,
            name: row.name.clone(),
            targets: targets.iter().map(|p| (p.pid, p.start_id)).collect(),
        }
    }

    fn ask(&mut self, action: ProcessAction) -> bool {
        let Some(row) = self.rows.get(self.selected) else {
            return false;
        };
        if row.pids.is_empty() {
            return false;
        }
        if matches!(row.id, RowId::Development(_)) {
            self.show_toast("Open the group and select one process first".into());
            return false;
        }
        if row.system {
            let name = row.name.clone();
            self.show_toast(format!("{name} is part of the system and has to keep running"));
            return false;
        }
        let name = row.name.clone();
        let holds_self = self.contains_self(row);
        if row.pids == [std::process::id()] && action != ProcessAction::Stop {
            return true;
        }
        if holds_self && action == ProcessAction::Stop {
            self.show_toast(format!("qtop runs inside {name}, so pausing it would freeze qtop"));
            return false;
        }
        let order = self.order(row, action);
        let separate = match action {
            ProcessAction::Terminate => order.targets.len(),
            _ => self.roots(row).len(),
        };
        let (verb, yes, effect) = match action {
            ProcessAction::Kill => ("Force quit", "Force quit", "It stops at once, without saving."),
            ProcessAction::Stop => ("Pause", "Pause", "It stays frozen until you resume it."),
            _ => ("Quit", "Quit", "Unsaved work in it may be lost."),
        };
        let mut lines = vec![effect.to_owned()];
        if separate > 1 {
            lines.push(format!("This affects {separate} separate programs."));
        }
        if holds_self {
            lines.push("qtop runs inside it and closes too.".to_owned());
        }
        self.confirm = Some(Confirm {
            title: format!("{verb} {name}?"),
            accept: lines.len() == 1,
            lines,
            yes,
            order,
            close_panel: self.focus.is_none() && !self.panel_open,
        });
        self.follow_top = false;
        self.panel_open = !self.layout.wide;
        false
    }

    fn answer(&mut self, yes: bool, cmd_tx: &Sender<SamplerCmd>) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        if yes {
            let _ = cmd_tx.send(SamplerCmd::Action(confirm.order));
        }
        if yes || confirm.close_panel {
            self.close_panel();
        }
    }

    fn set_tab(&mut self, tab: Tab, cmd_tx: &Sender<SamplerCmd>) {
        self.system = None;
        self.confirm = None;
        self.tab = tab;
        self.sort = tab.sort();
        self.sort_desc = true;
        self.close_panel();
        self.rebuild_rows();
        self.sync_port_watch(cmd_tx);
    }

    fn set_filter(&mut self, text: String, cmd_tx: &Sender<SamplerCmd>) {
        self.query = FilterQuery::parse(&text);
        self.filter_text = text;
        self.show_from_top();
        self.sync_port_watch(cmd_tx);
    }
}

fn handle_hit(app: &mut App, hit: Hit, cmd_tx: &Sender<SamplerCmd>) -> bool {
    if app.confirm.is_some() {
        if let Hit::Answer(yes) = hit {
            app.answer(yes, cmd_tx);
        }
        return false;
    }
    let code = match hit {
        Hit::Key(code) => code,
        Hit::Command(index) => {
            if let Some(palette) = app.palette.as_mut() {
                palette.select(index);
            }
            KeyCode::Enter
        }
        Hit::Tab(tab) => {
            app.filter_editing = false;
            app.set_tab(tab, cmd_tx);
            return false;
        }
        Hit::Row(index) => {
            app.filter_editing = false;
            let open = app.selected == index && !app.follow_top;
            app.focus = None;
            app.select(index);
            if open {
                app.open_panel();
            }
            return false;
        }
        Hit::Button(index) => {
            let Some(&button) = app.buttons().get(index) else {
                return false;
            };
            app.follow_top = false;
            app.focus = Some(index);
            return app.press(button, cmd_tx);
        }
        Hit::Sort(key) => {
            app.filter_editing = false;
            app.sort_desc = key != app.sort || !app.sort_desc;
            app.sort = key;
            app.show_from_top();
            return false;
        }
        Hit::ClearFilter => {
            app.filter_editing = false;
            app.set_filter(String::new(), cmd_tx);
            return false;
        }
        Hit::Answer(_) => return false,
    };
    if matches!(code, KeyCode::Char(_)) {
        app.filter_editing = false;
    }
    handle_key(app, KeyEvent::new(code, KeyModifiers::NONE), cmd_tx)
}

fn handle_key(app: &mut App, key: KeyEvent, cmd_tx: &Sender<SamplerCmd>) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return true;
    }

    if let Some(confirm) = &mut app.confirm {
        match key.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                confirm.accept = !confirm.accept;
            }
            KeyCode::Enter => {
                let yes = confirm.accept;
                app.answer(yes, cmd_tx);
            }
            KeyCode::Char('y' | 'Y') => app.answer(true, cmd_tx),
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => app.answer(false, cmd_tx),
            _ => {}
        }
        return false;
    }

    if app.show_help {
        if matches!(
            key.code,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?' | 'q')
        ) {
            app.show_help = false;
        }
        return false;
    }

    if let Some(palette) = &mut app.palette {
        if key.code == KeyCode::Esc {
            app.palette = None;
        } else if let Some(command) = palette.handle(key) {
            app.palette = None;
            return handle_key(app, command, cmd_tx);
        }
        return false;
    }

    if app.filter_editing {
        match key.code {
            KeyCode::Esc => {
                app.filter_editing = false;
                app.set_filter(String::new(), cmd_tx);
            }
            KeyCode::Enter => app.filter_editing = false,
            KeyCode::Down | KeyCode::Up => {
                app.filter_editing = false;
                return handle_key(app, key, cmd_tx);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.set_filter(String::new(), cmd_tx);
            }
            KeyCode::Backspace => {
                let mut text = app.filter_text.clone();
                text.pop();
                app.set_filter(text, cmd_tx);
            }
            KeyCode::Char(c) => {
                let text = format!("{}{c}", app.filter_text);
                app.set_filter(text, cmd_tx);
            }
            _ => {}
        }
        return false;
    }

    if let Some(offset) = &mut app.system {
        match key.code {
            KeyCode::Esc | KeyCode::Char('m' | 'q') => app.system = None,
            KeyCode::Up | KeyCode::Char('k') => *offset = offset.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *offset = offset.saturating_add(1),
            KeyCode::Home | KeyCode::Char('g') => *offset = 0,
            KeyCode::Char(c @ '1'..='5') => {
                app.set_tab(Tab::ALL[c as usize - '1' as usize], cmd_tx);
            }
            _ => {}
        }
        return false;
    }

    if let Some(index) = app.focus {
        let buttons = app.buttons();
        let last = buttons.len().saturating_sub(1);
        match key.code {
            KeyCode::Left if index == 0 => app.close_panel(),
            KeyCode::Left | KeyCode::BackTab => app.focus = Some(index.saturating_sub(1)),
            KeyCode::Right | KeyCode::Tab => app.focus = Some((index + 1).min(last)),
            KeyCode::Down => app.focus = Some(last),
            KeyCode::Up => app.focus = Some(0),
            KeyCode::Esc => app.close_panel(),
            KeyCode::Enter => {
                if let Some(&button) = buttons.get(index) {
                    return app.press(button, cmd_tx);
                }
            }
            _ => return handle_shortcut(app, key.code, cmd_tx),
        }
        return false;
    }

    match key.code {
        KeyCode::Esc => {
            if app.panel_open {
                app.close_panel();
            } else if app.scope.take().is_some() {
                app.show_from_top();
            } else if !app.filter_text.is_empty() {
                app.set_filter(String::new(), cmd_tx);
            }
        }
        KeyCode::Left | KeyCode::BackTab => app.set_tab(app.tab.step(4), cmd_tx),
        KeyCode::Right | KeyCode::Tab => app.set_tab(app.tab.step(1), cmd_tx),
        KeyCode::Down | KeyCode::Char('j') => app.select(app.selected + 1),
        KeyCode::Up | KeyCode::Char('k') => app.select(app.selected.saturating_sub(1)),
        KeyCode::PageDown => app.select(app.selected + app.layout.visible_rows()),
        KeyCode::PageUp => {
            app.select(app.selected.saturating_sub(app.layout.visible_rows()));
        }
        KeyCode::Home | KeyCode::Char('g') => {
            app.select(0);
            app.follow_top = true;
        }
        KeyCode::End | KeyCode::Char('G') => app.select(usize::MAX),
        KeyCode::Enter
            if app
                .rows
                .get(app.selected)
                .is_some_and(|r| matches!(r.id, RowId::Development(_))) =>
        {
            return app.press(Button::ShowAll, cmd_tx);
        }
        KeyCode::Enter | KeyCode::Char('i') => app.open_panel(),
        code => return handle_shortcut(app, code, cmd_tx),
    }
    false
}

fn handle_shortcut(app: &mut App, code: KeyCode, cmd_tx: &Sender<SamplerCmd>) -> bool {
    match code {
        KeyCode::Char('q') => return true,
        KeyCode::Char('?') => app.show_help = true,
        KeyCode::Char(':') => app.palette = Some(Palette::default()),
        KeyCode::Char('m') => {
            app.close_panel();
            app.system = Some(0);
        }
        KeyCode::Char('/') => {
            app.close_panel();
            app.filter_editing = true;
        }
        KeyCode::Char(c @ '1'..='5') => {
            app.set_tab(Tab::ALL[c as usize - '1' as usize], cmd_tx);
        }
        KeyCode::Delete | KeyCode::Backspace | KeyCode::Char('t') => {
            return app.ask(ProcessAction::Terminate);
        }
        KeyCode::Char('K') => return app.ask(ProcessAction::Kill),
        KeyCode::Char('p') => {
            let paused = app
                .rows
                .get(app.selected)
                .is_some_and(|row| app.is_paused(row));
            return app.press(if paused { Button::Resume } else { Button::Pause }, cmd_tx);
        }
        KeyCode::Char(key @ ('v' | 'P' | 'A')) => {
            let previous = app.view_mode;
            app.view_mode = match key {
                'P' => ViewMode::Projects,
                'A' => ViewMode::Agents,
                _ => previous.next(),
            };
            if app.view_mode == previous {
                app.view_mode = ViewMode::Grouped;
            }
            if previous.development() != app.view_mode.development() {
                if app.frozen && app.view_mode.development() {
                    crate::dev::collect(&mut app.snapshot);
                }
                let _ = cmd_tx.send(SamplerCmd::WatchDevelopment(app.view_mode.development()));
            }
            if app.tab == Tab::Network && app.view_mode.development() {
                app.set_tab(Tab::Cpu, cmd_tx);
            }
            app.scope = None;
            app.show_from_top();
        }
        KeyCode::Char('s') => {
            app.sort = match app.sort {
                SortKey::Name => SortKey::Pid,
                SortKey::Pid => app.tab.sort(),
                _ => SortKey::Name,
            };
            app.sort_desc = true;
            app.show_from_top();
        }
        KeyCode::Char('r') => {
            app.sort_desc = !app.sort_desc;
            app.show_from_top();
        }
        KeyCode::Char(' ') => {
            app.frozen = !app.frozen;
            let _ = cmd_tx.send(SamplerCmd::SetFrozen(app.frozen));
        }
        KeyCode::Char('+' | '=' | '-') => {
            app.interval_ms = match code {
                KeyCode::Char('-') => app.interval_ms + 250,
                _ => app.interval_ms.saturating_sub(250),
            }
            .clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
            let _ = cmd_tx.send(SamplerCmd::SetInterval(app.interval_ms));
            let seconds = app.interval_ms as f64 / 1000.0;
            app.show_toast(format!("Updating every {seconds} s"));
        }
        KeyCode::Char('c' | 'y') => {
            let process = app
                .rows
                .get(app.selected)
                .and_then(|row| app.main_process(row));
            if let Some(p) = process {
                let text = match code {
                    KeyCode::Char('y') => p.pid.to_string(),
                    _ if p.cmdline.is_empty() => p.exe_path.clone(),
                    _ => p.cmdline.clone(),
                };
                let _ = cmd_tx.send(SamplerCmd::Copy(text));
            }
        }
        _ => {}
    }
    false
}

fn carry_out(backend: &mut dyn PlatformBackend, order: Order) -> String {
    let mut done = 0;
    let mut problem = None;
    for (pid, start_id) in order.targets {
        match backend.act(pid, start_id, order.action) {
            Ok(_) => done += 1,
            // Helpers often close by themselves once the app is gone.
            Err(err) => {
                problem.get_or_insert(err);
            }
        }
    }
    let name = order.name;
    match (done, problem) {
        (0, Some(err)) => format!("{name}: {err}"),
        _ => match order.action {
            ProcessAction::Terminate => format!("Asked {name} to quit"),
            ProcessAction::Kill => format!("Force quit {name}"),
            ProcessAction::Stop => format!("Paused {name}"),
            ProcessAction::Continue => format!("Resumed {name}"),
            ProcessAction::Renice(_) => format!("Changed the priority of {name}"),
        },
    }
}

fn sampler_loop(
    mut backend: Box<dyn PlatformBackend>,
    mut latest_snap: Snapshot,
    initial_interval_ms: u64,
    mut watching_dev: bool,
    cmd_rx: Receiver<SamplerCmd>,
    msg_tx: Sender<Message>,
) {
    let mut interval = Duration::from_millis(initial_interval_ms);
    let mut force_ports = false;
    let mut inspect_pid: Option<u32> = None;
    let mut frozen = false;
    let mut watching_hardware = false;
    let mut next_tick = Instant::now() + SECOND_SAMPLE;

    loop {
        let now = Instant::now();
        let wait = next_tick.saturating_duration_since(now);
        match cmd_rx.recv_timeout(wait) {
            Ok(cmd) => match cmd {
                SamplerCmd::Quit => break,
                SamplerCmd::SetInterval(ms) => {
                    interval = Duration::from_millis(ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS));
                    next_tick = Instant::now() + interval;
                }
                SamplerCmd::WatchDevelopment(on) => {
                    watching_dev = on;
                    if on && !frozen {
                        next_tick = Instant::now();
                    }
                }
                SamplerCmd::SetForcePorts(v) => {
                    force_ports = v;
                }
                SamplerCmd::SetFrozen(v) => {
                    frozen = v;
                    if !frozen {
                        next_tick = Instant::now();
                    }
                }
                SamplerCmd::WatchHardware(on) => {
                    watching_hardware = on;
                    if on {
                        let _ = msg_tx.send(Message::Hardware(Box::new(backend.hardware())));
                    }
                }
                SamplerCmd::SetInspectPid(pid) => {
                    inspect_pid = pid;
                    let detail = pid
                        .and_then(|p| backend.inspect(p, &latest_snap))
                        .map(Box::new);
                    let _ = msg_tx.send(Message::Detail(detail));
                }
                SamplerCmd::Action(order) => {
                    let _ = msg_tx.send(Message::Toast(carry_out(&mut *backend, order)));
                    next_tick = Instant::now();
                }
                SamplerCmd::Copy(text) => {
                    let msg = match backend.copy_to_clipboard(&text) {
                        Ok(()) => "Copied to clipboard".to_string(),
                        Err(e) => e,
                    };
                    let _ = msg_tx.send(Message::Toast(msg));
                }
            },
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if Instant::now() >= next_tick {
            next_tick = Instant::now() + interval;
            if frozen {
                continue;
            }
            let mut snap = backend.sample(SampleOptions {
                force_port_scan: force_ports,
            });
            if watching_dev {
                crate::dev::collect(&mut snap);
            }
            if watching_hardware {
                let _ = msg_tx.send(Message::Hardware(Box::new(backend.hardware())));
            }
            let detail = inspect_pid
                .and_then(|pid| backend.inspect(pid, &snap))
                .map(Box::new);
            latest_snap = snap.clone();
            if msg_tx.send(Message::Snapshot(Box::new(snap), detail)).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CoreUsage, NetInterface, PortInfo, PortProto};
    use crate::view::tests::{mk, snapshot};

    const GB: u64 = 1 << 30;

    fn app(filter: &str) -> App {
        let mut system = mk(1, 0, "launchd", 0.0, 0);
        (system.restricted, system.is_mine, system.uid) = (true, false, 0);
        let mut server = mk(30, 1, "postgres", 2.0, GB);
        server.ports.push(PortInfo {
            port: 5432,
            proto: PortProto::Tcp,
            local_addr: "127.0.0.1".into(),
        });
        let mut processes = vec![
            system,
            mk(10, 1, "Browser", 30.0, 3 * GB),
            mk(11, 10, "Browser", 5.0, GB),
            mk(20, 1, "日本語のとても長い名前のアプリケーション", 1.0, GB),
            server,
            mk(31, 1, "zsh", 0.0, 100),
            mk(32, 1, "zsh", 0.0, 100),
        ];
        processes.extend((100..160).map(|pid| mk(pid, 1, &format!("tool-{pid}"), 0.1, 5000)));
        let mut snap = snapshot(processes, 60.0);
        snap.memory.total_bytes = 16 * GB;
        snap.memory.used_bytes = 12 * GB;
        snap.cpu.cores = vec![CoreUsage::default(); 12];
        snap.net.interfaces = ["en0", "utun4"]
            .map(|name| NetInterface {
                name: name.into(),
                rx_bytes_per_sec: 2e6,
                tx_bytes_per_sec: 3e4,
                is_up: true,
                is_loopback: false,
            })
            .into();
        App::new(
            snap,
            TuiConfig {
                interval_ms: 1000,
                initial_filter: filter.into(),
                initial_mode: ViewMode::Grouped,
                initial_sort: SortKey::Cpu,
            },
        )
    }

    struct Session {
        app: App,
        screen: Screen,
        tx: Sender<SamplerCmd>,
        rx: Receiver<SamplerCmd>,
    }

    impl Session {
        fn new(w: u16, h: u16, filter: &str) -> Self {
            let (tx, rx) = mpsc::channel();
            let mut this = Self {
                app: app(filter),
                screen: Screen::new(w, h),
                tx,
                rx,
            };
            this.draw();
            this
        }

        fn draw(&mut self) -> String {
            self.app.fit_to(self.screen.width(), self.screen.height());
            render_frame(&mut self.screen, &mut self.app);
            self.screen.text()
        }

        fn key(&mut self, code: KeyCode) -> bool {
            let exit = handle_key(&mut self.app, KeyEvent::new(code, KeyModifiers::NONE), &self.tx);
            self.draw();
            exit
        }

        fn keys(&mut self, text: &str) {
            for ch in text.chars() {
                self.key(KeyCode::Char(ch));
            }
        }

        fn orders(&self) -> Vec<(ProcessAction, Vec<u32>)> {
            self.rx
                .try_iter()
                .filter_map(|cmd| match cmd {
                    SamplerCmd::Action(o) => {
                        Some((o.action, o.targets.iter().map(|t| t.0).collect()))
                    }
                    _ => None,
                })
                .collect()
        }

        fn selected(&self) -> &str {
            &self.app.rows[self.app.selected].name
        }
    }

    #[test]
    fn malformed_search_never_targets_the_unfiltered_top_row() {
        let mut s = Session::new(120, 30, "");
        s.keys("/port:70000");
        s.key(KeyCode::Enter);
        assert!(s.app.rows.is_empty());
        assert!(s.draw().contains("Fix the search"));
        s.key(KeyCode::Delete);
        s.keys("Kp");
        assert!(s.app.confirm.is_none() && s.orders().is_empty());
        s.key(KeyCode::Esc);
        assert!(!s.app.rows.is_empty());
        s.keys("/port:5432");
        s.key(KeyCode::Enter);
        assert_eq!(s.selected(), "postgres");
    }

    #[test]
    fn developer_groups_open_without_sending_process_actions() {
        for (width, height) in [(40, 9), (80, 18), (140, 38)] {
            let mut s = Session::new(width, height, "");
            for (key, root) in [('P', None), ('A', Some(30))] {
                s.app.snapshot.development = vec![crate::dev::Group {
                    key: "test".into(),
                    name: "demo".into(),
                    folder: Some("/demo".into()),
                    root,
                    pids: vec![30],
                }];
                s.key(KeyCode::Char(key));
                assert_eq!(s.selected(), "demo");
                assert_eq!(s.app.buttons(), vec![Button::ShowAll]);
                s.key(KeyCode::Delete);
                s.keys("Kp");
                assert!(s.orders().is_empty() && s.app.confirm.is_none());
                s.key(KeyCode::Enter);
                assert_eq!(s.selected(), "postgres");
                s.key(KeyCode::Esc);
                assert_eq!(s.selected(), "demo");
                s.key(KeyCode::Char(key));
                assert_eq!(s.app.view_mode, ViewMode::Grouped);
            }
        }
    }

    #[test]
    fn every_screen_draws_at_every_size() {
        use KeyCode::{Char, Delete, Down, Enter, Esc, Right};
        let steps = [
            Enter, Right, Right, Right, Enter, Down, Enter, Esc, Esc, Delete, Right, Esc, Char('2'),
            Enter, Esc, Char('3'), Char('4'), Enter, Esc, Char('5'), Enter, Esc, Char('1'), Char('v'),
            Char('v'), Char('v'), Char('m'), Down, Esc, Char('?'), Esc, Char(':'), Down, Esc, Char('/'),
            Char('z'), Char('s'), Delete, Enter, Enter, Esc, Esc, Char('/'), Char('é'), Char('日'), Esc,
        ];
        for w in (40..=130).step_by(3).chain([200]) {
            for h in [9, 10, 12, 15, 19, 20, 24, 31, 60] {
                let mut s = Session::new(w, h, "");
                for code in steps {
                    s.key(code);
                }
            }
        }
    }

    #[test]
    fn quitting_asks_first_and_targets_the_app_itself() {
        let mut s = Session::new(120, 30, "browser");
        assert_eq!(s.selected(), "Browser");
        s.key(KeyCode::Backspace);
        assert!(s.draw().contains("Quit Browser?"));
        assert!(s.orders().is_empty());
        s.key(KeyCode::Esc);
        assert!(s.orders().is_empty() && s.app.confirm.is_none());
        s.key(KeyCode::Backspace);
        s.key(KeyCode::Enter);
        assert_eq!(s.orders(), [(ProcessAction::Terminate, vec![10])]);
        s.keys("K");
        s.key(KeyCode::Enter);
        assert_eq!(s.orders(), [(ProcessAction::Kill, vec![10, 11])]);
    }

    #[test]
    fn several_separate_programs_need_a_deliberate_yes() {
        let mut s = Session::new(80, 24, "zsh");
        s.key(KeyCode::Delete);
        assert!(s.draw().contains("2 separate programs"));
        s.key(KeyCode::Enter);
        assert!(s.orders().is_empty(), "Cancel is the default here");
        s.key(KeyCode::Delete);
        s.key(KeyCode::Left);
        s.key(KeyCode::Enter);
        assert_eq!(s.orders(), [(ProcessAction::Terminate, vec![31, 32])]);
    }

    #[test]
    fn the_system_cannot_be_quit() {
        let mut s = Session::new(120, 30, "launchd");
        assert!(s.app.rows[0].system);
        for key in [KeyCode::Delete, KeyCode::Char('K'), KeyCode::Char('p')] {
            s.key(key);
            assert!(s.app.confirm.is_none());
        }
        assert_eq!(s.app.buttons(), []);
        assert!(s.orders().is_empty());
    }

    #[test]
    fn a_question_never_moves_to_another_app() {
        let mut s = Session::new(120, 30, "");
        s.key(KeyCode::Char('g'));
        while s.selected() != "Browser" {
            s.key(KeyCode::Down);
        }
        s.key(KeyCode::Delete);
        let mut next = s.app.snapshot.clone();
        next.processes.retain(|p| p.group != "Browser");
        s.app.receive(next);
        assert!(s.app.confirm.is_none());
        s.key(KeyCode::Enter);
        assert!(s.orders().is_empty());
    }

    #[test]
    fn the_processes_of_an_app_open_and_close() {
        let mut s = Session::new(80, 24, "browser");
        s.key(KeyCode::Enter);
        assert!(s.draw().contains("Show all 2 processes"));
        s.key(KeyCode::Down);
        s.key(KeyCode::Enter);
        assert!(s.draw().contains("‹ Browser"));
        assert_eq!(s.app.rows.len(), 2);
        s.key(KeyCode::Esc);
        assert_eq!(s.app.rows.len(), 1);
    }

    #[test]
    fn rates_wait_for_the_second_sample() {
        let mut snap = app("").snapshot;
        snap.meta.first = true;
        let cfg = TuiConfig {
            interval_ms: 1000,
            initial_filter: String::new(),
            initial_mode: ViewMode::Grouped,
            initial_sort: SortKey::Cpu,
        };
        let mut s = Session::new(120, 30, "");
        s.app = App::new(snap.clone(), cfg);
        let text = s.draw();
        assert!(text.contains("Measuring") && text.contains("Browser"), "{text}");
        assert!(!text.contains("30%"), "{text}");

        snap.meta.first = false;
        s.app.receive(snap);
        assert!((s.app.snapshot.cpu.total_pct - 60.0).abs() < 0.01);
        assert!(s.draw().contains("35%"));
    }

    #[test]
    fn averaging_keeps_apps_adding_up_to_the_total() {
        let mut app = app("");
        let mut next = app.snapshot.clone();
        next.cpu.total_pct = 80.0;
        next.processes[1].cpu_pct = 50.0;
        app.receive(next);
        let sum: f32 = app.rows.iter().filter_map(|r| r.cpu).sum();
        assert!((sum - app.snapshot.cpu.total_pct).abs() < 0.01, "{sum}");
        assert!((app.snapshot.cpu.total_pct - 68.0).abs() < 0.01);
    }

    #[test]
    fn the_system_is_not_blamed_for_apps_that_start_or_exit() {
        let mut app = app("");
        let system = |app: &App| app.rows.iter().find(|r| r.system).unwrap().cpu.unwrap();
        let (before, all) = (system(&app), app.snapshot.clone());
        let mut without = all.clone();
        let browser: f32 = all.processes.iter().filter(|p| p.group == "Browser").map(|p| p.cpu_pct).sum();
        without.processes.retain(|p| p.group != "Browser");
        assert!(browser > 20.0);

        // The browser was still busy for most of its last interval.
        without.cpu.total_pct = all.cpu.total_pct - browser * 0.2;
        app.receive(without.clone());
        assert!((system(&app) - before).abs() < 0.01, "{}", system(&app));
        without.cpu.total_pct = all.cpu.total_pct - browser;
        app.receive(without.clone());
        assert!((system(&app) - before).abs() < 0.01, "{}", system(&app));
        assert!((app.snapshot.cpu.total_pct - without.cpu.total_pct).abs() < 0.01);

        app.receive(all.clone());
        assert!((system(&app) - before).abs() < 0.01, "{}", system(&app));
        assert!((app.snapshot.cpu.total_pct - all.cpu.total_pct).abs() < 0.01);
    }
}
