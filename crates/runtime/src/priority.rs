use crate::{book::Id, system};
use qs_common::*;
use std::{collections::HashSet, fs};
use windows_sys::Win32::System::Threading::*;
#[derive(Default)]
pub struct Priority {
    pub managed: HashSet<Id>,
    manual: HashSet<Id>,
}
fn current(id: Id) -> Option<u32> {
    let h = system::checked(id.0, id.1, false)?;
    Some(unsafe { GetPriorityClass(h.0) })
}
fn change(id: Id, from: u32, to: u32) -> Res<bool> {
    let Some(h) = system::checked(id.0, id.1, true) else {
        return if current(id).is_some() {
            Err("无权限调整此进程".into())
        } else {
            Ok(false)
        };
    };
    unsafe {
        if GetPriorityClass(h.0) != from {
            return Ok(false);
        }
        if SetPriorityClass(h.0, to) == 0 {
            return Err(last());
        }
    }
    Ok(true)
}
impl Priority {
    fn path() -> std::path::PathBuf {
        data().join("managed.json")
    }
    fn write(&self) -> Res<()> {
        if self.managed.is_empty() {
            if Self::path().exists() {
                fs::remove_file(Self::path()).map_err(err)?
            }
            Ok(())
        } else {
            save(&Self::path(), &self.managed)
        }
    }
    pub fn recover() -> Res<Self> {
        let mut p = Self::default();
        if Self::path().exists() {
            p.managed = match read_json(Self::path()) {
                Ok(ids) => ids,
                Err(e) => {
                    fs::rename(Self::path(), data().join("managed.damaged")).map_err(err)?;
                    let _ = atomic(
                        &data().join("notice.txt"),
                        format!("恢复记录不可读，已隔离，{e}").as_bytes(),
                    );
                    return Ok(p);
                }
            };
            if let Err(e) = p.apply(&HashSet::new()) {
                let _ = atomic(&data().join("notice.txt"), e.as_bytes());
            }
        }
        Ok(p)
    }
    pub fn apply(&mut self, want: &HashSet<Id>) -> Res<Vec<(Id, bool)>> {
        let mut events = vec![];
        let mut failed = None;
        let mut dirty = false;
        self.manual.retain(|id| want.contains(id));
        for id in self.managed.clone() {
            let prio = current(id);
            if prio != Some(BELOW_NORMAL_PRIORITY_CLASS) {
                if prio.is_some() {
                    self.manual.insert(id);
                }
                self.managed.remove(&id);
                dirty = true;
                continue;
            }
            if !want.contains(&id) {
                match change(id, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS) {
                    Ok(ok) => {
                        self.managed.remove(&id);
                        dirty = true;
                        if ok {
                            events.push((id, false))
                        }
                    }
                    Err(e) => failed = Some(e),
                }
            }
        }
        let new: Vec<_> = want
            .difference(&self.managed)
            .copied()
            .filter(|id| !self.manual.contains(id) && current(*id) == Some(NORMAL_PRIORITY_CLASS))
            .collect();
        if !new.is_empty() {
            self.managed.extend(new.iter());
            if let Err(e) = self.write() {
                for id in new {
                    self.managed.remove(&id);
                }
                return Err(e);
            }
            dirty = false;
        }
        for id in new {
            match change(id, NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS) {
                Ok(true) => events.push((id, true)),
                other => {
                    if let Err(e) = other {
                        failed = Some(e)
                    }
                    self.managed.remove(&id);
                    self.manual.insert(id);
                    dirty = true
                }
            }
        }
        if dirty {
            self.write()?
        }
        if let Some(e) = failed {
            Err(e)
        } else {
            Ok(events)
        }
    }
}
impl Drop for Priority {
    fn drop(&mut self) {
        let _ = self.apply(&HashSet::new());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_owned_child() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        let mut p = Command::new("ping.exe")
            .args(["-n", "8", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS)
            .spawn()
            .unwrap();
        let id = (
            p.id(),
            system::times(system::opened(p.id(), false).unwrap().0)
                .unwrap()
                .0,
        );
        assert!(
            !change(
                (id.0, id.1 + 1),
                NORMAL_PRIORITY_CLASS,
                BELOW_NORMAL_PRIORITY_CLASS
            )
            .unwrap_or(false)
        );
        assert!(change(id, NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS).unwrap());
        assert_eq!(current(id), Some(BELOW_NORMAL_PRIORITY_CLASS));
        assert!(change(id, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS).unwrap());
        assert_eq!(current(id), Some(NORMAL_PRIORITY_CLASS));
        let _ = p.kill();
        let _ = p.wait();
    }
}
