use crate::Msg;
use qs_common::*;
use std::{
    fs,
    sync::mpsc::SyncSender,
    time::{Duration, Instant},
};
pub struct Updater {
    pub pending: Option<Version>,
    pub message: String,
    pub state: &'static str,
    pub checked_at: Option<String>,
    pub busy: bool,
    pub next: Instant,
    pub version: Option<Version>,
    pub previous: Option<Version>,
}
impl Updater {
    pub fn new() -> Self {
        let version = here()
            .file_name()
            .and_then(|n| parse_version(&n.to_string_lossy()).ok());
        let v = Versions::load().ok();
        let floor = match (version.as_ref(), v.as_ref().map(|x| &x.highest)) {
            (Some(cur), Some(hi)) => Some(max_precedence(cur, hi).clone()),
            (Some(cur), None) => Some(cur.clone()),
            (None, Some(hi)) => Some(hi.clone()),
            (None, None) => None,
        };
        let pending = read_json::<Version>(data().join("pending.json"))
            .ok()
            .filter(|n| {
                validate_version(n).is_ok()
                    && floor.as_ref().is_none_or(|f| is_newer(n, f))
                    && version_dir(n).is_dir()
            });
        let previous = v.and_then(|v| match version.as_ref() {
            Some(cur) if &v.active == cur => v.previous,
            Some(cur) if is_newer(cur, &v.active) => Some(v.active),
            _ => None,
        });
        let (state, message) = match &pending {
            Some(ver) => ("ready", format!("v{ver} 已就绪")),
            None => ("idle", "尚未检查".into()),
        };
        Self {
            pending,
            message,
            state,
            checked_at: None,
            busy: false,
            next: Instant::now() + Duration::from_secs(40),
            version,
            previous,
        }
    }
    pub fn check(&mut self, src: String, tx: SyncSender<Msg>) -> Res<()> {
        if self.busy {
            return Err("正在检查更新".into());
        }
        if src.is_empty() {
            return Err("请先配置由可信发布者签名的更新源".into());
        }
        self.busy = true;
        self.state = "checking";
        self.message = "正在检查签名与组件…".into();
        self.next = Instant::now() + Duration::from_secs(6 * 3600);
        std::thread::spawn(move || {
            let result = download(&src);
            let _ = tx.send(Msg::Download(result));
        });
        Ok(())
    }
    pub fn complete(&mut self, res: Res<Option<Version>>, checked_at: String) -> Res<()> {
        self.busy = false;
        self.checked_at = Some(checked_at);
        match res {
            Ok(Some(n)) => {
                self.message = format!("v{n} 已就绪");
                self.pending = Some(n);
                self.state = "ready";
                Ok(())
            }
            Ok(None) => {
                if let Some(p) = &self.pending {
                    self.message = format!("v{p} 已就绪");
                    self.state = "ready";
                } else {
                    self.message = "已是最新版本".into();
                    self.state = "up_to_date";
                }
                Ok(())
            }
            Err(e) => {
                self.state = "error";
                self.message = "更新检查失败".into();
                Err(format!("更新检查失败，{e}"))
            }
        }
    }
    pub fn ready(&self, rollback: bool) -> Res<()> {
        if self.busy {
            return Err("请等待更新检查完成".into());
        }
        let n = if rollback {
            self.previous.as_ref()
        } else {
            self.pending.as_ref()
        }
        .ok_or("没有可切换版本")?;
        if !rollback && &read_json::<Version>(data().join("pending.json"))? != n {
            return Err("更新状态已改变".into());
        }
        if &qs_feed::verify(&version_dir(n), &key()?)? != n {
            return Err("签名版本不符".into());
        }
        Ok(())
    }
}
fn download(source: &str) -> Res<Option<Version>> {
    let v = Versions::load()?;
    let key = key()?;
    let tmp = base().join("versions").join(format!(
        ".stage-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    ));
    let r = qs_feed::stage(
        source,
        &key,
        Some(&v.highest),
        &version_dir(&v.active),
        &tmp,
    )?;
    if let Some(ref ver) = r {
        let dest = version_dir(ver);
        if dest.exists() {
            if qs_feed::verify(&dest, &key).as_ref().ok() != Some(ver) {
                let _ = fs::remove_dir_all(&tmp);
                return Err("本地版本冲突".into());
            }
            for name in [
                "agents.json",
                "runtime.exe",
                "panel.exe",
                "bridge.exe",
                "manifest.json",
            ] {
                let _ = fs::remove_file(tmp.join(name));
            }
            let _ = fs::remove_dir(&tmp);
        } else if let Err(e) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_dir_all(&tmp);
            return Err(err(e));
        }
        save(&data().join("pending.json"), ver)?
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_updater() -> Updater {
        Updater {
            pending: None,
            message: "尚未检查".into(),
            state: "idle",
            checked_at: None,
            busy: true,
            next: Instant::now(),
            version: None,
            previous: None,
        }
    }

    #[test]
    fn updater_complete_transitions_states_and_preserves_ready() {
        let mut u = test_updater();
        assert!(u.complete(Ok(None), "08:00:00".into()).is_ok());
        assert_eq!(u.state, "up_to_date");
        assert_eq!(u.message, "已是最新版本");
        assert_eq!(u.checked_at.as_deref(), Some("08:00:00"));
        assert!(!u.busy);

        let v = parse_version("0.2.0+3").unwrap();
        u.busy = true;
        u.state = "checking";
        assert!(u.complete(Ok(Some(v.clone())), "08:05:00".into()).is_ok());
        assert_eq!(u.state, "ready");
        assert_eq!(u.pending.as_ref(), Some(&v));
        assert_eq!(u.message, "v0.2.0+3 已就绪");

        u.busy = true;
        u.state = "checking";
        assert!(u.complete(Ok(None), "08:10:00".into()).is_ok());
        assert_eq!(u.state, "ready");
        assert_eq!(u.message, "v0.2.0+3 已就绪");

        u.busy = true;
        u.state = "checking";
        let err = u
            .complete(Err("timeout".into()), "08:15:00".into())
            .unwrap_err();
        assert_eq!(u.state, "error");
        assert_eq!(u.message, "更新检查失败");
        assert!(err.contains("timeout"));
    }
}
