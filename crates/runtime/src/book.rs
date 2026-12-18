use crate::{
    engine::Engine,
    policy::Config,
    system::{self, Sample},
};
use qs_common::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Instant,
};
#[derive(Deserialize)]
pub struct Catalog {
    schema: u32,
    roots: HashMap<String, String>,
    apps: HashMap<String, String>,
    entrypoints: HashMap<String, String>,
    workers: HashSet<String>,
    production: HashSet<String>,
    games: HashSet<String>,
}
impl Catalog {
    pub fn load() -> Res<Self> {
        let file = here().join("agents.json");
        let r: Self = if file.exists() {
            read_json(file)?
        } else {
            serde_json::from_str(include_str!("../../../assets/agents.json")).map_err(err)?
        };
        if r.schema != 1 || r.roots.is_empty() {
            return Err("不支持的识别规则版本".into());
        }
        Ok(r)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Controller,
    App,
    Worker,
    Helper,
    Protected,
}
impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Self::Controller => "控制器",
            Self::App => "界面",
            Self::Worker => "计算任务",
            Self::Helper => "辅助进程",
            Self::Protected => "已保护",
        }
    }
}
#[derive(Clone)]
pub struct Root {
    pub name: String,
    pub trusted: bool,
    pub pid: u32,
    pub born: u64,
}
pub type Id = (u32, u64);
pub struct Entry {
    pub row: Sample,
    pub role: Role,
    pub cpu: f32,
    pub root: Option<u32>,
    pub game: Option<String>,
    pub work: bool,
    checked_game: bool,
    pub path: Option<PathBuf>,
    pub protected: bool,
}
impl Entry {
    pub fn id(&self) -> Id {
        (self.row.pid, self.row.born)
    }
}
pub struct Book {
    media: crate::media::Playback,
    pub entries: HashMap<u32, Entry>,
    pub roots: HashMap<u32, Root>,
    pub graph: Engine,
    pub lib: qs_games::Library,
    rules: Catalog,
    seq: u32,
    scanner: system::Scanner,
    pub cpu: f32,
    pub agent_cpu: f32,
    pub demand: f32,
    last: Option<(u64, u64, Instant)>,
    sid: u32,
    pub fg: u32,
    pub active_game: Option<(Id, String, Instant)>,
}
fn hard_protect(name: &str) -> bool {
    matches!(
        name,
        "mihomo.exe"
            | "mihomo-windows-amd64.exe"
            | "clash-verge.exe"
            | "clash party.exe"
            | "proxifier.exe"
            | "thunder.exe"
            | "downloadsdkserver.exe"
            | "explorer.exe"
            | "svchost.exe"
            | "runtime.exe"
            | "panel.exe"
            | "bridge.exe"
            | "quietshift.exe"
            | "qs.exe"
            | "gameviewer.exe"
            | "mstsc.exe"
            | "dwm.exe"
            | "winlogon.exe"
            | "csrss.exe"
            | "lsass.exe"
    ) || name.starts_with("mihomo-")
}
fn matches(list: &[String], name: &str, path: &Option<PathBuf>) -> bool {
    list.iter().any(|s| {
        name.eq_ignore_ascii_case(s)
            || path
                .as_ref()
                .is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(s))
    })
}
fn cli_entry(raw: &str) -> String {
    let line = raw.trim();
    let tail = if let Some(q) = line.strip_prefix('"') {
        q.split_once('"').map_or("", |(_, r)| r)
    } else {
        line.split_once(char::is_whitespace).map_or("", |(_, r)| r)
    }
    .trim();
    let mut tail = tail;
    for _ in 0..12 {
        if !tail.starts_with('-')
            || tail.starts_with("-m ")
            || tail.starts_with("-e ")
            || tail.starts_with("-c ")
        {
            break;
        }
        tail = tail
            .split_once(char::is_whitespace)
            .map_or("", |(_, s)| s)
            .trim_start();
    }
    let arg = if let Some(q) = tail.strip_prefix('"') {
        q.split('"').next().unwrap_or_default()
    } else {
        tail.split_whitespace().next().unwrap_or_default()
    };
    arg.replace('\\', "/").to_lowercase()
}
fn classify_command(catalog: &Catalog, name: &str, raw: &str) -> (Option<String>, bool) {
    let entry = cli_entry(raw);
    if name == "node.exe" || name == "bun.exe" {
        for (k, v) in &catalog.entrypoints {
            if entry.contains(k)
                && [".js", ".mjs", ".cjs"]
                    .iter()
                    .any(|ext| entry.ends_with(ext))
            {
                return (Some(v.clone()), false);
            }
        }
    }
    let job = [
        "/vitest.mjs",
        "/jest.js",
        "/tsc",
        "/tsc.js",
        "/webpack.js",
        "/eslint.js",
        "/vite.js",
        "/next/dist/bin/next",
        "/playwright/cli.js",
    ]
    .iter()
    .any(|e| entry.ends_with(e));
    let raw = raw.to_ascii_lowercase();
    let python_test = matches!(name, "python.exe" | "python3.exe" | "py.exe")
        && entry == "-m"
        && [" -m pytest", " -m unittest", " -m compileall", " -m build"]
            .iter()
            .any(|a| raw.contains(a));
    (None, job || python_test)
}
impl Book {
    pub fn new() -> Res<Self> {
        Ok(Self {
            entries: Default::default(),
            roots: Default::default(),
            graph: Default::default(),
            lib: qs_games::Library::discover(),
            rules: Catalog::load()?,
            media: Default::default(),
            seq: 0,
            scanner: Default::default(),
            cpu: 0.,
            agent_cpu: 0.,
            demand: 0.,
            last: None,
            sid: session(std::process::id()).ok_or_else(last)?,
            fg: 0,
            active_game: None,
        })
    }
    pub fn refresh(&mut self, c: &Config) -> Res<()> {
        self.graph = Engine::default();
        self.entries.clear();
        self.roots.clear();
        self.active_game = None;
        self.scan(c)
    }
    pub fn remove(&mut self, pid: u32) {
        if let Some(e) = self.entries.remove(&pid) {
            self.graph.exit(pid, e.row.born)
        }
    }
    pub fn event(&mut self, pid: u32, parent: u32, c: &Config) {
        if session(pid) == Some(self.sid)
            && let Some(row) = system::sample(pid, parent)
        {
            self.insert(row, c, 0.)
        }
    }
    fn insert(&mut self, row: Sample, c: &Config, period: f32) {
        let pid = row.pid;
        if let Some(e) = self.entries.get_mut(&pid)
            && e.row.born == row.born
        {
            if period > 0. {
                e.cpu = (row.ticks.saturating_sub(e.row.ticks) as f32 / period).min(100.);
                e.row = row
            }
            return;
        }
        self.remove(pid);
        let name = &row.name;
        let path = system::path(pid, row.born);
        let protected = hard_protect(name) || matches(&c.protected, name, &path);
        let mut role = Role::Helper;
        let mut agent = None;
        if !protected {
            if matches(&c.agents, name, &path) {
                agent = Some(name.trim_end_matches(".exe").into());
                role = Role::Controller
            } else if let Some(a) = self.rules.roots.get(name) {
                agent = Some(a.clone());
                role = Role::Controller
            } else if let Some(a) = self.rules.apps.get(name) {
                role = Role::App;
                let dsh_controller = name == "deepseek harness.exe"
                    && system::command(pid, row.born).is_some_and(|cmd| {
                        let entry = cli_entry(&cmd);
                        entry.contains("/dsh/") && entry.ends_with("/index.js")
                    });
                if dsh_controller {
                    role = Role::Controller;
                    agent = Some(a.clone());
                } else if !self
                    .entries
                    .get(&row.parent)
                    .is_some_and(|p| p.row.name == *name)
                {
                    agent = Some(a.clone())
                }
            } else if name == "language_server_windows_x64.exe"
                && path
                    .as_ref()
                    .is_some_and(|p| p.to_string_lossy().to_lowercase().contains("antigravity"))
            {
                role = Role::Controller;
                agent = Some("Antigravity".into())
            } else if self.rules.workers.contains(name) {
                role = Role::Worker
            } else if matches!(
                name.as_str(),
                "node.exe" | "bun.exe" | "python.exe" | "py.exe" | "python3.exe"
            ) && let Some(line) = system::command(pid, row.born)
            {
                let (a, job) = classify_command(&self.rules, name, &line);
                if a.is_some() {
                    role = Role::Controller;
                    agent = a
                } else if job {
                    role = Role::Worker
                }
            }
        } else {
            role = Role::Protected
        }
        let root = agent.map(|name| {
            self.seq += 1;
            self.roots.insert(
                self.seq,
                Root {
                    name,
                    trusted: role == Role::Controller,
                    pid,
                    born: row.born,
                },
            );
            self.seq
        });
        self.graph.start(pid, row.born, row.parent, root);
        let game = if matches(&c.games, name, &path) || self.rules.games.contains(name) {
            Some(name.trim_end_matches(".exe").into())
        } else {
            None
        };
        let work = matches(&c.work, name, &path) || self.rules.production.contains(name);
        self.entries.insert(
            pid,
            Entry {
                cpu: if period > 0. {
                    (row.ticks as f32 / period).min(100.)
                } else {
                    0.
                },
                row,
                role,
                root,
                game,
                work,
                checked_game: false,
                path,
                protected,
            },
        );
    }
    pub fn scan(&mut self, c: &Config) -> Res<()> {
        let mut rows = self.scanner.snapshot(self.sid)?;
        let (idle, total) = system::cpu_ticks();
        let now = Instant::now();
        let mut period = 0.;
        if let Some((i, t, last)) = self.last {
            let dt = total.saturating_sub(t);
            if dt > 0 && now.duration_since(last).as_millis() > 180 {
                self.cpu =
                    (100. * (1. - idle.saturating_sub(i) as f32 / dt as f32)).clamp(0., 100.);
                period = dt as f32 / 100.;
            } else {
                period = -1.;
            }
        }
        if period >= 0. {
            self.last = Some((idle, total, now))
        }
        let live: HashSet<u32> = rows.iter().map(|s| s.pid).collect();
        let gone: Vec<_> = self
            .entries
            .keys()
            .filter(|p| !live.contains(*p))
            .copied()
            .collect();
        for p in gone {
            self.remove(p)
        }
        rows.sort_unstable_by_key(|s| s.born);
        for s in rows {
            self.insert(s, c, period)
        }
        self.identify();
        Ok(())
    }
    pub fn identify(&mut self) {
        let mut live = HashSet::new();
        self.agent_cpu = 0.;
        self.demand = 0.;
        for e in self.entries.values_mut() {
            e.root = self.graph.owner(e.row.pid, e.row.born);
            if let Some(a) = e.root {
                live.insert(a);
                if !e.protected {
                    self.agent_cpu += e.cpu;
                    if self.roots.get(&a).is_some_and(|r| r.trusted)
                        && matches!(e.role, Role::Worker | Role::Helper | Role::Controller)
                    {
                        self.demand += e.cpu
                    }
                }
            }
        }
        self.roots.retain(|id, _| live.contains(id));
    }
    pub fn foreground(&mut self) -> (Option<String>, Option<String>, bool) {
        self.fg = system::fg();
        let mut work = None;
        let mut media = false;
        let now = Instant::now();
        if let Some(e) = self.entries.get_mut(&self.fg) {
            if e.game.is_none()
                && !e.checked_game
                && let Some(p) = &e.path
            {
                e.checked_game = true;
                e.game = self.lib.identify(p)
            }
            if let Some(n) = &e.game {
                self.active_game = Some((e.id(), n.clone(), now))
            }
            if e.work {
                work = Some(e.row.name.clone())
            }
            media = matches!(
                e.row.name.as_str(),
                "chrome.exe"
                    | "msedge.exe"
                    | "firefox.exe"
                    | "vlc.exe"
                    | "mpv.exe"
                    | "potplayermini64.exe"
                    | "brave.exe"
                    | "bilibili.exe"
                    | "powerpnt.exe"
            ) && (system::fullscreen() || self.media.playing());
        }
        if self.active_game.is_none()
            && let Some((_, e)) = self.entries.iter().find(|(_, e)| e.game.is_some())
        {
            self.active_game = Some((e.id(), e.game.clone().unwrap(), now));
        }
        if let Some(((pid, b), _, ts)) = self.active_game.as_mut() {
            if self.entries.get(pid).is_some_and(|e| e.row.born == *b) {
                *ts = now
            } else if ts.elapsed().as_secs() >= 4 {
                self.active_game = None
            }
        }
        (
            self.active_game.as_ref().map(|(_, s, _)| s.clone()),
            work,
            media,
        )
    }
    pub fn owner(&self, p: u32) -> Option<u32> {
        let e = self.entries.get(&p)?;
        let id = e.root?;
        let root = self.roots.get(&id)?;
        if !root.trusted
            || !self
                .entries
                .get(&root.pid)
                .is_some_and(|r| r.row.born == root.born)
        {
            return None;
        }
        Some(id)
    }
    pub fn eligible(&self, e: &Entry) -> bool {
        !e.protected
            && e.role == Role::Worker
            && self.fg != e.row.pid
            && e.game.is_none()
            && e.root
                .and_then(|id| self.roots.get(&id))
                .is_some_and(|r| r.trusted)
    }
    pub fn rows(&self, changed: &HashSet<Id>, planned: &HashSet<Id>) -> Vec<Value> {
        let mut rows: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.root.is_some() && !hard_protect(&e.row.name))
            .collect();
        // Depth-first ordering keeps siblings adjacent even when workers interleave.
        rows.sort_by_key(|e| (e.root, e.row.born));
        let mut children = HashMap::<u32, Vec<&Entry>>::new();
        let mut roots = Vec::new();
        for e in &rows {
            if self.entries.get(&e.row.parent).is_some_and(|p| {
                p.root == e.root
                    && p.row.born <= e.row.born
                    && !hard_protect(&p.row.name)
                    && p.row.pid != e.row.pid
            }) {
                children.entry(e.row.parent).or_default().push(*e)
            } else {
                roots.push(*e)
            }
        }
        let mut sorted = Vec::with_capacity(rows.len());
        let mut seen = HashSet::new();
        let mut stack = roots.into_iter().rev().collect::<Vec<_>>();
        while let Some(e) = stack.pop() {
            if !seen.insert(e.row.pid) {
                continue;
            }
            sorted.push(e);
            if let Some(items) = children.get(&e.row.pid) {
                stack.extend(items.iter().rev().copied());
            }
        }
        sorted.extend(rows.into_iter().filter(|e| !seen.contains(&e.row.pid)));
        sorted
            .into_iter()
            .take(600)
            .filter_map(|e| {
                let root = self.roots.get(&e.root?)?;
                let mut p = e;
                let mut level = 0;
                while let Some(parent) = self.entries.get(&p.row.parent) {
                    if parent.root != e.root || level >= 12 || p.row.pid == root.pid {
                        break;
                    }
                    level += 1;
                    p = parent;
                }
                let role = if !root.trusted && e.role == Role::Worker {
                    "来源待确认"
                } else {
                    e.role.label()
                };
                Some(json!({
                    "name":e.row.name, "pid":e.row.pid, "born":e.row.born,
                    "parent":e.row.parent, "root":root.pid, "agent":root.name,
                    "role":role, "depth":level, "cpu":e.cpu, "mb":e.row.mem/1048576,
                    "managed":changed.contains(&e.id()), "proposed":planned.contains(&e.id()),
                    "trusted":root.trusted,"eligible":self.eligible(e)
                }))
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classifier() {
        let c = Catalog::load().unwrap();
        assert_eq!(classify_command(&c,"node.exe",r#""C:\Program Files\node.exe" "C:\x y\node_modules\@anthropic-ai\claude-code\cli.js""#).0.as_deref(),Some("Claude Code"));
        assert_eq!(
            classify_command(
                &c,
                "node.exe",
                "node app.js --message /@openai/codex/bin.js"
            )
            .0,
            None
        );
        assert!(classify_command(&c, "python.exe", "python -m pytest").1);
        assert!(!classify_command(&c, "python.exe", "python main.py").1);
        assert!(hard_protect("mihomo.exe"));
        assert!(classify_command(&c, "python.exe", "python -u -m pytest").1);
        assert!(
            classify_command(
                &c,
                "node.exe",
                "node --stack-size=4000 C:/@openai/codex/index.mjs"
            )
            .0
            .is_some()
        );
    }
}
