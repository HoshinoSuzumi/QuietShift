use crate::power::Level;
use qs_common::Res;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Daily,
    Away,
    Work,
    Game,
}
impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Daily => "日常使用",
            Self::Away => "离开挂机",
            Self::Work => "专注工作",
            Self::Game => "游戏优先",
        }
    }
}
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Auto,
    #[default]
    Observe,
    Pause,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub control: Control,
    pub force: Option<Mode>,
    pub idle_minutes: u32,
    pub eco: bool,
    pub screen: bool,
    pub mcp: bool,
    pub burst: bool,
    pub games: Vec<String>,
    pub protected: Vec<String>,
    pub agents: Vec<String>,
    pub work: Vec<String>,
    pub feed: String,
    pub auto_update: bool,
    pub autostart: bool,
    pub theme: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            control: Control::Observe,
            force: None,
            idle_minutes: 10,
            eco: true,
            screen: true,
            mcp: true,
            burst: true,
            games: vec![],
            protected: vec![],
            agents: vec![],
            work: vec![],
            feed: String::new(),
            auto_update: false,
            autostart: false,
            theme: "dark".into(),
        }
    }
}
impl Config {
    pub fn validate(&self) -> Res<()> {
        if !(1..=180).contains(&self.idle_minutes) {
            return Err("挂机延迟范围为 1 到 180 分钟".into());
        }
        if self.feed.len() > 2000
            || !(self.feed.is_empty()
                || self.feed.starts_with("https://")
                || std::path::Path::new(&self.feed).is_absolute())
        {
            return Err("请使用 HTTPS 地址或本地绝对路径".into());
        }
        for list in [&self.games, &self.protected, &self.agents, &self.work] {
            if list.len() > 100
                || list.iter().any(|s| {
                    s.len() > 512
                        || !s.to_lowercase().ends_with(".exe")
                        || s.contains(['*', '?', '\0', '\n'])
                })
            {
                return Err("规则请输入完整的 .exe 路径或进程名，每组最多 100 条".into());
            }
        }
        Ok(())
    }
}
#[derive(Default)]
pub struct Signals {
    pub game: Option<String>,
    pub work: Option<String>,
    pub media: bool,
    pub locked: bool,
    pub idle: u32,
    pub demand: f32,
    pub lease: bool,
    pub cpu: f32,
}
#[derive(Default)]
pub struct Policy {
    pub mode: Mode,
    pub proposed: Level,
    pub reason: String,
    pub pressure: bool,
    until: Option<Instant>,
    limit: Option<Instant>,
    cool: Option<Instant>,
}
impl Policy {
    pub fn decide(&mut self, now: Instant, c: &Config, s: Signals) {
        let (m, why) = if let Some(title) = s.game {
            (Mode::Game, format!("正在运行 {title}"))
        } else if let Some(m) = c.force {
            (m, "手动选择".into())
        } else if s.locked {
            (Mode::Away, "Windows 已锁定".into())
        } else if let Some(title) = s.work {
            (Mode::Work, format!("正在使用 {title}"))
        } else if s.media {
            (Mode::Daily, "正在播放视频或全屏展示".into())
        } else if s.idle >= c.idle_minutes * 60 {
            (Mode::Away, format!("已空闲 {} 分钟", s.idle / 60))
        } else {
            (Mode::Daily, "正在使用桌面".into())
        };
        self.reason = why;
        self.mode = m;
        self.pressure = if self.pressure {
            s.cpu > 60.
        } else {
            s.cpu > 80.
        };
        if m != Mode::Away || !c.eco {
            self.proposed = Level::Original;
            self.until = None;
            self.limit = None;
            self.cool = None;
            return;
        }
        if self.limit.is_some_and(|t| t <= now) {
            self.until = None;
            self.limit = None;
            self.cool = Some(now + Duration::from_secs(60));
        }
        static THRESHOLD: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
        let threshold = *THRESHOLD.get_or_init(|| {
            4.0f32.min(75. / std::thread::available_parallelism().map_or(1, usize::from) as f32)
        });
        if c.burst && s.demand >= threshold && self.cool.is_none_or(|t| t <= now) {
            let cap = *self.limit.get_or_insert(now + Duration::from_secs(180));
            self.until = Some((now + Duration::from_secs(20)).min(cap));
        }
        if self.until.is_some_and(|t| t <= now) {
            self.until = None;
            self.limit = None
        }
        self.proposed = if s.lease || (c.burst && self.until.is_some()) {
            self.reason += if s.lease {
                "，Agent 已申请加速"
            } else {
                "，Agent 正在计算"
            };
            Level::Burst
        } else {
            Level::Eco
        };
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.until
    }
    pub fn permit(&self, c: &Config) -> bool {
        c.control == Control::Auto && c.mcp && matches!(self.mode, Mode::Away | Mode::Daily)
    }
    pub fn lower(&self, c: &Config, leased: bool) -> bool {
        c.control == Control::Auto
            && match self.mode {
                Mode::Game | Mode::Work => true,
                Mode::Daily => self.pressure && !leased,
                Mode::Away => false,
            }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unattended_cycle() {
        let mut p = Policy::default();
        let mut c = Config {
            control: Control::Auto,
            ..Default::default()
        };
        let t = Instant::now();
        let idle = |d| Signals {
            idle: 900,
            demand: d,
            ..Default::default()
        };
        p.decide(t, &c, idle(0.0));
        assert_eq!(p.proposed, Level::Eco);
        p.decide(t, &c, idle(6.0));
        assert_eq!(p.proposed, Level::Burst);
        p.decide(t + Duration::from_secs(19), &c, idle(0.0));
        assert_eq!(p.proposed, Level::Burst);
        p.decide(t + Duration::from_secs(21), &c, idle(0.0));
        assert_eq!(p.proposed, Level::Eco);
        p.decide(
            t,
            &c,
            Signals {
                game: Some("example".into()),
                lease: true,
                ..idle(8.0)
            },
        );
        assert!(!p.permit(&c));
        assert!(p.lower(&c, true));
        assert_eq!(p.proposed, Level::Original);
        c.control = Control::Observe;
        assert!(!p.lower(&c, false));
    }
    #[test]
    fn game_overrides_away_even_with_a_lease() {
        let mut policy = Policy::default();
        let cfg = Config {
            control: Control::Auto,
            force: Some(Mode::Away),
            ..Default::default()
        };
        policy.decide(
            Instant::now(),
            &cfg,
            Signals {
                game: Some("Game".into()),
                locked: true,
                lease: true,
                ..Default::default()
            },
        );
        assert_eq!(policy.mode, Mode::Game);
        assert_eq!(policy.proposed, Level::Original);
        assert!(!policy.permit(&cfg));
    }
    #[test]
    fn bounded() {
        let mut p = Policy::default();
        let c = Config::default();
        let t = Instant::now();
        for i in 0..=245 {
            p.decide(
                t + Duration::from_secs(i),
                &c,
                Signals {
                    idle: 700,
                    demand: 55.,
                    ..Default::default()
                },
            );
            assert_eq!(
                p.proposed,
                if (180..240).contains(&i) {
                    Level::Eco
                } else {
                    Level::Burst
                }
            );
        }
    }
    #[test]
    fn hysteresis() {
        let mut p = Policy::default();
        let c = Config {
            control: Control::Auto,
            ..Default::default()
        };
        for (cpu, need) in [(70., false), (85., true), (72., true), (45., false)] {
            p.decide(
                Instant::now(),
                &c,
                Signals {
                    cpu,
                    ..Default::default()
                },
            );
            assert_eq!(p.lower(&c, false), need);
            assert!(!p.lower(&c, true))
        }
    }
}
