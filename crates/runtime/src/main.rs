#![windows_subsystem = "windows"]
mod book;
mod desktop;
#[path = "../../../lab/neon/engine.rs"]
mod engine;
mod enhanced;
mod journal;
mod media;
mod policy;
mod power;
mod priority;
mod stats;
mod system;
mod telemetry;
mod update;
use book::{Book, Id};
use policy::*;
use power::{Level, Power};
use priority::Priority;
use qs_common::*;
use qs_watch::Event;
use serde_json::{Value, json};
use stats::StatsLedger;
use std::{
    collections::{HashMap, HashSet},
    fs,
    sync::mpsc::{self, Sender, SyncSender},
    thread,
    time::{Duration, Instant},
};
use telemetry::Telemetry;
use update::Updater;
const PERSIST_INTERVAL: Duration = Duration::from_secs(60);
const BUILTIN_FEED: &str = "https://github.com/HoshinoSuzumi/QuietShift/releases/latest/download";
fn discovered_feed() -> Option<String> {
    if let Some(folder) = base().parent() {
        let channel = folder.join("channel");
        if channel.join("latest.json").is_file() {
            return Some(channel.to_string_lossy().into_owned());
        }
    }
    if let Ok(feed_url) = fs::read_to_string(base().join("default-feed.txt")) {
        let trimmed = feed_url.trim();
        if trimmed.starts_with("https://") && trimmed.len() <= 2000 {
            return Some(trimmed.to_owned());
        }
    }
    None
}
enum Msg {
    Error(String),
    Focus,
    Locked(bool),
    Tray(i32),
    Rpc(u32, Value, Sender<Res<Value>>),
    Download(Res<Option<Version>>),
    Process(Event),
}
struct Lease {
    root: u32,
    until: Instant,
}
struct Core {
    config: Config,
    policy: Policy,
    book: Book,
    priority: Priority,
    power: Power,
    plan: HashSet<Id>,
    history: journal::Journal,
    error: String,
    locked: bool,
    leases: HashMap<Id, Lease>,
    pause: Option<(Instant, Control)>,
    update: Updater,
    tx: SyncSender<Msg>,
    exit: Option<i32>,
    etw: bool,
    elevating: Option<Instant>,
    enhanced: Option<Instant>,
    last_scan: Instant,
    awake: bool,
    backoff: Option<Instant>,
    last_ui: Option<Instant>,
    since: Instant,
    stats: StatsLedger,
    last_account: Instant,
    last_persist: Instant,
    telemetry: Telemetry,
}
impl Core {
    fn new(tx: SyncSender<Msg>, etw: bool) -> Res<Self> {
        let file = data().join("settings.json");
        let config = if file.exists() {
            match read_json::<Config>(&file).and_then(|c| {
                c.validate()?;
                Ok(c)
            }) {
                Ok(c) => c,
                Err(e) => {
                    fs::rename(
                        &file,
                        data().join(format!("settings-{}.damaged", std::process::id())),
                    )
                    .map_err(err)?;
                    let _ = atomic(
                        &data().join("notice.txt"),
                        format!("配置不可读，已保留备份并切回观察，{e}").as_bytes(),
                    );
                    Config::default()
                }
            }
        } else {
            let mut cfg = Config::default();
            if let Some(feed) = discovered_feed() {
                cfg.feed = feed;
            }
            cfg
        };
        let now = Instant::now();
        let (now_ts, today, _) = system::local_stamp();
        let (history, history_notice) =
            journal::Journal::load(&data().join("history.json"), now_ts);
        let (stats, stats_notice) = StatsLedger::load(&data().join("stats.json"), &today);
        let mut update = Updater::new();
        update.checked_at = stats.last_update_check_display(&today);
        let mut c = Self {
            config,
            policy: Default::default(),
            book: Book::new()?,
            priority: Priority::recover()?,
            power: Default::default(),
            plan: Default::default(),
            history,
            error: String::new(),
            locked: system::locked().unwrap_or(false),
            leases: Default::default(),
            pause: None,
            update,
            tx,
            exit: None,
            etw,
            elevating: None,
            enhanced: None,
            last_scan: now,
            awake: false,
            backoff: None,
            last_ui: None,
            since: now,
            stats,
            last_account: now,
            last_persist: now,
            telemetry: Telemetry::new(),
        };
        if let Some(msg) = history_notice {
            c.history.record("系统", "历史记录已重置", &msg);
        }
        if let Some(msg) = stats_notice {
            c.history.record("系统", "统计数据已重置", &msg);
        }
        c.history.record(
            "系统",
            "调度核心已启动",
            if etw { "增强监听" } else { "普通监听" },
        );
        let notice = data().join("notice.txt");
        if let Ok(s) = fs::read_to_string(&notice) {
            c.fail(s);
            let _ = fs::remove_file(notice);
        }
        c.book.scan(&c.config)?;
        c.tick(false);
        Ok(c)
    }
    fn effective_feed(&self, manual: bool) -> String {
        let configured = self.config.feed.trim();
        if !configured.is_empty() {
            return configured.to_owned();
        }
        if let Some(feed) = discovered_feed() {
            return feed;
        }
        if manual {
            BUILTIN_FEED.to_owned()
        } else {
            String::new()
        }
    }
    fn flush_persisted(&mut self, force: bool) {
        if !force && self.last_persist.elapsed() < PERSIST_INTERVAL {
            return;
        }
        let (now_ts, today, _) = system::local_stamp();
        self.history.prune(now_ts);
        self.stats.prune(&today);
        let _ = self.history.save(&data().join("history.json"));
        let _ = self.stats.save(&data().join("stats.json"));
        self.last_persist = Instant::now();
    }
    fn fail(&mut self, e: String) {
        self.history.record("异常", "操作失败", &e);
        self.error = e;
    }
    fn live_events(&self) -> bool {
        self.etw || self.enhanced.is_some_and(|t| t.elapsed().as_secs() < 9)
    }
    fn tick(&mut self, scan: bool) {
        let now = Instant::now();
        let today = system::local_date();
        let dt_ms = now.duration_since(self.last_account).as_millis() as u64;
        self.stats.record_level_ms(&today, self.power.level, dt_ms);
        self.last_account = now;
        self.telemetry.sample(
            now,
            &today,
            self.power.level,
            self.policy.mode,
            &mut self.stats,
        );
        if self.enhanced.is_some_and(|t| t.elapsed().as_secs() > 9) {
            self.enhanced = None;
            self.history
                .record("系统", "恢复普通监听", "增强监听已断开")
        }
        if let Some((until, control)) = self.pause
            && until <= now
        {
            self.config.control = control;
            self.pause = None;
            self.history.record("调度", "暂停结束", "恢复原设置")
        }
        if scan {
            if let Err(e) = self.book.scan(&self.config) {
                self.fail(e)
            }
            self.last_scan = now
        } else {
            self.book.identify()
        }
        let (game, work, media) = self.book.foreground();
        let before = self.policy.mode;
        self.leases.retain(|&(pid, born), l| {
            l.until > now
                && self
                    .book
                    .entries
                    .get(&pid)
                    .is_some_and(|e| e.row.born == born && e.root == Some(l.root))
        });
        let enabled = self.config.control == Control::Auto;
        if !enabled || !self.config.mcp || game.is_some() || work.is_some() {
            self.leases.clear()
        }
        self.policy.decide(
            now,
            &self.config,
            Signals {
                game,
                work,
                media,
                locked: self.locked,
                idle: system::idle_secs(),
                demand: self.book.demand,
                cpu: self.book.cpu,
                lease: !self.leases.is_empty(),
            },
        );
        if !self.policy.permit(&self.config) {
            self.leases.clear()
        }
        if self.policy.mode != before {
            self.history
                .record("场景", self.policy.mode.label(), &self.policy.reason)
        }
        desktop::wake_on_activity(
            enabled
                && self.config.force.is_none()
                && self.policy.mode == Mode::Away
                && !self.locked,
        );
        if self.awake != enabled {
            match power::keep_awake(enabled) {
                Ok(()) => self.awake = enabled,
                Err(e) => self.fail(e),
            }
        }
        let level = if enabled && system::ac() {
            self.policy.proposed
        } else {
            Level::Original
        };
        let old = self.power.level;
        if (scan || old != level || level == Level::Original && self.power.needs_restore())
            && (level != Level::Original || self.power.needs_restore())
            && (self.backoff.is_none_or(|t| now >= t) || level == Level::Original)
        {
            if let Err(e) = self.power.apply(level, self.config.screen) {
                self.fail(format!("电源计划切换失败，{e}"));
                self.backoff = Some(now + Duration::from_secs(60))
            }
            if self.power.level != old {
                let summary = self.telemetry.summary_text();
                let (title, detail) = match self.power.level {
                    Level::Original => (
                        "恢复原计划",
                        if old == Level::Eco
                            && let Some(avg) = self.telemetry.eco_avg_w(&self.stats, &today)
                        {
                            format!("使用原有电源设置 · 节能均耗 {avg:.1}W")
                        } else if let Some(s) = &summary {
                            format!("使用原有电源设置 · 当前 {s}")
                        } else {
                            "使用原有电源设置".into()
                        },
                    ),
                    Level::Eco => (
                        "开启挂机节能",
                        match &summary {
                            Some(s) => format!("停用睿频，保持在线 · 切换时 {s}"),
                            None => "停用睿频，保持在线".into(),
                        },
                    ),
                    Level::Burst => (
                        "临时加速",
                        match &summary {
                            Some(s) => format!("允许处理器睿频 · 当前 {s}"),
                            None => "允许处理器睿频".into(),
                        },
                    ),
                };
                self.history.record("电源", title, &detail)
            }
        }
        let mut preview = self.config.clone();
        if preview.control == Control::Observe {
            preview.control = Control::Auto
        }
        self.plan = self
            .book
            .entries
            .values()
            .filter(|e| {
                self.book.eligible(e)
                    && self.policy.lower(
                        &preview,
                        self.leases.values().any(|l| Some(l.root) == e.root),
                    )
            })
            .map(|e| e.id())
            .collect();
        let empty = HashSet::new();
        let wanted = if enabled { &self.plan } else { &empty };
        if !wanted.is_empty() || !self.priority.managed.is_empty() {
            match self.priority.apply(wanted) {
                Ok(changes) => {
                    for ((pid, _), lowered) in changes {
                        let name = self
                            .book
                            .entries
                            .get(&pid)
                            .map_or("", |e| e.row.name.as_str());
                        self.history.record(
                            "优先级",
                            if lowered {
                                "调低一级"
                            } else {
                                "恢复正常"
                            },
                            &format!("{name}   PID {pid}"),
                        )
                    }
                }
                Err(e) => self.fail(format!("调整优先级失败，{e}")),
            }
        }
        desktop::set_status(
            self.config.control,
            self.policy.mode,
            self.power.level,
            self.priority.managed.len(),
            self.telemetry.tray_line().as_deref(),
        );
        if now >= self.update.next && !self.update.busy && self.update.pending.is_none() {
            let feed = self.effective_feed(false);
            if !feed.is_empty() {
                let _ = self.update.check(feed, self.tx.clone());
            }
        }
        if self.config.auto_update
            && self.config.control != Control::Pause
            && self.config.force.is_none()
            && system::idle_secs() >= self.config.idle_minutes * 60
            && self.update.pending.is_some()
            && self.policy.mode == Mode::Away
            && self.leases.is_empty()
            && self.book.demand < 1.
            && self.since.elapsed().as_secs() > 60
            && self.last_ui.is_none_or(|t| t.elapsed().as_secs() > 60)
        {
            match self.update.ready(false) {
                Ok(()) => self.exit = Some(22),
                Err(e) => {
                    self.update.pending = None;
                    self.fail(e)
                }
            }
        }
        self.flush_persisted(false);
    }
    fn status(&self, panel: bool) -> Value {
        let today = system::local_date();
        let agg_today = self.stats.aggregate(&today, 1);
        let rows = self.book.rows(&self.priority.managed, &self.plan);
        let agents: HashSet<_> = self.book.roots.values().map(|r| r.name.as_str()).collect();
        let update_checked = self
            .stats
            .last_update_check_display(&today)
            .or_else(|| self.update.checked_at.clone());
        let mut status = json!({"config":self.config,"pid":std::process::id(),"version":self.update.version,"previous":self.update.previous,"mode":self.policy.mode,"label":self.policy.mode.label(),"reason":self.policy.reason,"power":self.power.level,"power_stats":self.telemetry.snapshot(&self.stats,&today),"potential":self.policy.proposed,"online":self.awake,"cpu":self.book.cpu,"agent_cpu":self.book.agent_cpu,"agents":agents.len(),"agent_rows":rows,"tracked":self.book.entries.len(),"retained":self.book.graph.len(),"empty":self.book.graph.is_empty(),"games":self.book.lib.len(),"managed":self.priority.managed.len(),"planned":self.plan.len(),"leases":self.leases.len(),"error":self.error,"etw":self.live_events(),"private_kb":system::memory(),"update":self.update.message,"update_state":self.update.state,"update_checked":update_checked,"pending":self.update.pending,"updating":self.update.busy,"uptime":self.since.elapsed().as_secs(),"eco_seconds":agg_today.level_ms[1]/1000,"burst_seconds":agg_today.level_ms[2]/1000,"pause_seconds":self.pause.map(|(t,_)|t.saturating_duration_since(Instant::now()).as_secs()),"history_total":self.history.len(),"history_rev":self.history.rev(),"history_retention_days":journal::RETENTION_DAYS});
        if panel {
            status["events"] = json!(self.history.preview_views(&today));
        } else {
            status["history"] = json!(self.history.preview_lines(&today));
        }
        status
    }
    fn set(&mut self, patch: &Value) -> Res<()> {
        let mut new = serde_json::to_value(&self.config).map_err(err)?;
        let map = patch.as_object().ok_or("设置格式有误")?;
        for (k, v) in map {
            new[k] = v.clone()
        }
        let mut cfg: Config = serde_json::from_value(new).map_err(err)?;
        cfg.validate()?;
        let rescan = cfg.agents != self.config.agents
            || cfg.protected != self.config.protected
            || cfg.games != self.config.games
            || cfg.work != self.config.work;
        let old = self.config.clone();
        if let Some((_, control)) = self.pause
            && !map.contains_key("control")
        {
            cfg.control = control
        }
        if cfg.autostart != old.autostart {
            desktop::autostart(cfg.autostart)?
        }
        if let Err(e) = save(&data().join("settings.json"), &cfg) {
            if cfg.autostart != old.autostart {
                let _ = desktop::autostart(old.autostart);
            }
            return Err(e);
        }
        if map.contains_key("control") {
            self.pause = None
        } else if self.pause.is_some() {
            cfg.control = Control::Pause
        }
        if cfg.feed != old.feed {
            self.update.next = Instant::now() + Duration::from_secs(60)
        }
        self.config = cfg;
        self.backoff = None;
        if rescan {
            self.leases.clear();
            self.book.refresh(&self.config)?
        }
        if old.control != self.config.control {
            let (title, detail) = match self.config.control {
                Control::Auto => ("智能调度", "按场景自动调整"),
                Control::Observe => ("仅观察", "还原电源计划和优先级"),
                Control::Pause => ("暂停调度", "还原电源计划和优先级"),
            };
            self.history.record("调度", title, detail)
        }
        self.tick(true);
        Ok(())
    }
    fn mcp(&mut self, pid: u32, op: &str, q: &Value) -> Res<Value> {
        self.tick(true);
        let who = self.book.owner(pid);
        let id = self
            .book
            .entries
            .get(&pid)
            .map(|p| p.id())
            .ok_or("调用进程已经结束")?;
        let permitted = who.is_some() && self.policy.permit(&self.config);
        if op == "lease" {
            let secs = q["seconds"]
                .as_u64()
                .filter(|s| (30..=900).contains(s))
                .ok_or("申请时长须为 30 到 900 秒")?;
            if permitted && !self.leases.contains_key(&id) {
                let root = who.unwrap();
                self.leases.insert(
                    id,
                    Lease {
                        root,
                        until: Instant::now() + Duration::from_secs(secs),
                    },
                );
                self.history
                    .record("Agent", "批准加速申请", &format!("有效期 {secs} 秒"));
                self.tick(false);
            }
        }
        if op == "release" && self.leases.remove(&id).is_some() {
            self.history
                .record("Agent", "释放临时性能", "Agent 主动结束申请");
            self.tick(false);
        }
        let active = self.leases.get(&id);
        let why = if who.is_none() {
            "无法可靠识别调用方"
        } else if !permitted {
            "场景或当前设置不允许"
        } else if active.is_some() {
            "已授权"
        } else {
            "可申请"
        };
        Ok(
            json!({"mode":self.policy.mode,"control":self.config.control,"game_active":self.policy.mode==Mode::Game,"recognized":who.is_some(),"permitted":permitted,"granted":active.is_some(),"remaining_seconds":active.map_or(0,|l|l.until.saturating_duration_since(Instant::now()).as_secs()+1),"reason":why,"power":self.power.level,"power_w":self.telemetry.brief_json()}),
        )
    }
    fn process(&mut self, e: Event) {
        match e {
            Event::Start { pid, parent } => self.book.event(pid, parent, &self.config),
            Event::Exit { pid } => {
                if self.book.entries.get(&pid).is_some_and(|e| {
                    system::checked(pid, e.row.born, false).is_none()
                        && std::io::Error::last_os_error().raw_os_error() != Some(5)
                }) {
                    self.book.remove_at(
                        pid,
                        Some(system::now_filetime().saturating_add(book::EXIT_GRACE_100NS)),
                    )
                }
            }
            Event::Lost => {
                self.history.record("系统", "重新核对进程", "监听事件中断");
                self.tick(true);
            }
        }
    }
    fn request(&mut self, pid: u32, q: Value) -> Res<Value> {
        let op = q["op"].as_str().ok_or("无效操作")?;
        let path = image(pid).ok_or("客户端已离开")?;
        if component(&path, "bridge.exe").is_some() {
            if matches!(op, "lease" | "lease_status" | "release") {
                return self.mcp(pid, op, &q);
            }
            return Err("此接口仅用于申请临时性能".into());
        }
        if same_path(&path, &here().join("runtime.exe")) && matches!(op, "events" | "event_error") {
            self.elevating = None;
            if op == "event_error" {
                self.fail("增强监听不可用，保持普通模式".into())
            } else {
                let mut lost = false;
                let items: Vec<[u32; 3]> =
                    serde_json::from_value(q["events"].clone()).map_err(err)?;
                for [code, pid, parent] in items.iter().copied() {
                    if code == 0 {
                        lost = true;
                        continue;
                    }
                    self.process(match code {
                        1 => Event::Start { pid, parent },
                        2 => Event::Exit { pid },
                        _ => Event::Lost,
                    })
                }
                if self.enhanced.is_none() {
                    self.history
                        .record("系统", "已启用增强监听", "实时接收进程事件")
                }
                self.enhanced = Some(Instant::now());
                if !items.is_empty() {
                    self.tick(lost)
                }
            }
            return Ok(json!({"parent":std::process::id()}));
        }
        let panel = same_path(&path, &here().join("panel.exe"));
        if !panel
            && !same_path(&path, &base().join("qs.exe"))
            && !same_path(&path, &base().join("QuietShift.exe"))
        {
            return Err("客户端版本已更新，请重新打开".into());
        }
        match op {
            "ping" => return Ok(json!({"version":self.update.version,"pid":std::process::id()})),
            "open" => desktop::panel()?,
            "status" => {
                if panel {
                    self.last_ui = Some(Instant::now())
                }
                return Ok(self.status(panel));
            }
            "power" => return Ok(self.telemetry.snapshot(&self.stats, &system::local_date())),
            "reset_power" => {
                self.telemetry.reset(&mut self.stats);
                self.history
                    .record("电源", "重置功耗统计", "已清空本地能耗与时长统计");
                self.flush_persisted(true);
            }
            "history" => {
                let offset = q["offset"].as_u64().unwrap_or(0) as usize;
                let default_limit = if panel { 400 } else { 80 };
                let limit = q["limit"].as_u64().unwrap_or(default_limit) as usize;
                let query = q["query"].as_str().unwrap_or("");
                return Ok(self.history.query_page(
                    &system::local_date(),
                    query,
                    offset,
                    limit,
                    !panel,
                ));
            }
            "set" => self.set(&q["patch"])?,
            "pause15" => self.tray(5)?,
            "quit" => self.exit = Some(0),
            "dismiss" => self.error.clear(),
            "protect" if panel => {
                let pid = q["pid"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or("进程 ID 无效")?;
                let born = q["born"].as_u64().ok_or("缺少创建时间")?;
                let path = system::path(pid, born)
                    .ok_or("进程已退出，请重新选择")?
                    .to_string_lossy()
                    .to_string();
                let mut list = self.config.protected.clone();
                if !list.contains(&path) {
                    list.push(path);
                    self.set(&json!({"protected":list}))?;
                }
            }
            "enhance" if panel && !self.live_events() => {
                if self.elevating.is_some_and(|t| t.elapsed().as_secs() < 90) {
                    return Err("请完成已有的授权请求".into());
                }
                self.elevating = Some(Instant::now());
                desktop::elevate(self.tx.clone())
            }
            "check" => self
                .update
                .check(self.effective_feed(true), self.tx.clone())?,
            "apply" | "rollback" => {
                self.update.ready(op == "rollback")?;
                self.exit = Some(if op == "apply" { 20 } else { 21 })
            }
            _ => return Err("不支持此操作".into()),
        }
        Ok(json!({"ok":true}))
    }
    fn tray(&mut self, i: i32) -> Res<()> {
        match i {
            1 => desktop::panel()?,
            3 => self.set(&json!({"control":"auto"}))?,
            4 => self.set(&json!({"control":"observe"}))?,
            5 => {
                self.pause = Some((
                    Instant::now() + Duration::from_secs(900),
                    self.pause.map_or(self.config.control, |v| v.1),
                ));
                self.config.control = Control::Pause;
                self.history.record("调度", "暂停调度", "15 分钟后恢复");
                self.tick(false)
            }
            7 => self.set(&json!({"force":null}))?,
            8 => self.set(&json!({"force":"away"}))?,
            9 => self.set(&json!({"force":"game"}))?,
            11 => self.exit = Some(0),
            _ => (),
        }
        Ok(())
    }
    fn run(&mut self, rx: mpsc::Receiver<Msg>) -> i32 {
        while self.exit.is_none() {
            let panel = self.last_ui.is_some_and(|t| t.elapsed().as_secs() < 4);
            let fast = panel
                || self.policy.mode == Mode::Game
                || self.policy.mode == Mode::Work
                || self.book.demand > 3.;
            let period = Duration::from_secs(if panel {
                1
            } else if fast {
                2
            } else if self.live_events() {
                10
            } else if self.policy.mode == Mode::Away {
                6
            } else {
                4
            });
            let due = self.last_scan + period;
            let mut wake = due;
            if let Some((t, _)) = self.pause {
                wake = wake.min(t)
            }
            for lease in self.leases.values() {
                wake = wake.min(lease.until)
            }
            if let Some(t) = self.policy.deadline() {
                wake = wake.min(t)
            }
            let wait = wake.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(Msg::Rpc(p, q, reply)) => {
                    let _ = reply.send(self.request(p, q));
                }
                Ok(Msg::Download(res)) => {
                    let (ts, date, clock) = system::local_stamp();
                    match self.update.complete(res, clock.clone()) {
                        Ok(()) => self
                            .history
                            .record("更新", "检查更新", &self.update.message),
                        Err(e) => self.fail(e),
                    }
                    self.stats.set_last_update_check(stats::CheckStamp {
                        ts,
                        date,
                        time: clock,
                    });
                    self.flush_persisted(true);
                }
                Ok(Msg::Locked(v)) => {
                    self.locked = v;
                    self.tick(true)
                }
                Ok(Msg::Focus) => self.tick(self.last_scan.elapsed().as_millis() > 350),
                Ok(Msg::Process(e)) => {
                    self.process(e);
                    self.tick(false)
                }
                Ok(Msg::Tray(i)) => {
                    if let Err(e) = self.tray(i) {
                        self.fail(e)
                    }
                }
                Ok(Msg::Error(s)) => {
                    self.elevating = None;
                    self.fail(s)
                }
                Err(_) => self.tick(Instant::now() >= due),
            }
            if Instant::now() >= due && self.last_scan < due {
                self.tick(true)
            }
        }
        if let Err(e) = self.priority.apply(&HashSet::new()) {
            self.fail(e)
        }
        if let Err(e) = self.power.apply(Level::Original, false) {
            self.fail(e)
        }
        let _ = power::keep_awake(false);
        self.flush_persisted(true);
        self.exit.unwrap_or(0)
    }
}
fn run() -> Res<i32> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--events") {
        enhanced::send_to(args.get(2).and_then(|s| s.parse().ok()).ok_or("参数错误")?)?;
        return Ok(0);
    }
    let _only = single("runtime")?;
    fs::create_dir_all(data()).map_err(err)?;
    if let Err(e) = Power::recover() {
        let _ = atomic(
            &data().join("notice.txt"),
            format!("电源恢复需要检查，{e}").as_bytes(),
        );
    }
    if args.get(1).is_some_and(|a| a == "--recover") {
        Priority::recover()?;
        return Ok(0);
    }
    desktop::set_host_tray(args.iter().any(|a| a == "--host-tray"));
    let (tx, rx) = mpsc::sync_channel::<Msg>(2048);
    let (emitter, events) = mpsc::sync_channel(1024);
    let watch = qs_watch::subscribe(emitter).ok();
    if watch.is_some() {
        let tx = tx.clone();
        thread::spawn(move || {
            for e in events {
                if tx.send(Msg::Process(e)).is_err() {
                    break;
                }
            }
        });
    }
    let mut core = Core::new(tx.clone(), watch.is_some())?;
    let pipe = Listener::new()?;
    let send = tx.clone();
    thread::spawn(move || {
        pipe.serve(move |pid, req| {
            let (r, s) = mpsc::channel();
            send.try_send(Msg::Rpc(pid, req, r)).map_err(err)?;
            s.recv_timeout(Duration::from_secs(4)).map_err(err)?
        })
    });
    let tray = thread::spawn(move || desktop::run(tx));
    let exit = core.run(rx);
    desktop::close();
    drop(watch);
    thread::sleep(Duration::from_millis(70));
    if tray.is_finished() {
        let _ = tray.join();
    }
    Ok(exit)
}
fn main() {
    let result = run();
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            if !std::env::args().any(|a| a == "--events") {
                let _ = atomic(&data().join("last-error.txt"), e.as_bytes());
            }
            std::process::exit(2)
        }
    }
}
