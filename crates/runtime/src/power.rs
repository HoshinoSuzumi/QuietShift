//! AC-only, private temporary power plans. Never write to a user's existing plan.
use qs_common::{Res, data, err, read_json, save, wide};
use serde::{Deserialize, Serialize};
use std::{fs, ptr::*};
use windows_sys::{
    Win32::{
        Foundation::LocalFree,
        System::{Power::*, SystemServices::*},
    },
    core::GUID,
};
fn ok(code: u32) -> Res<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(err(std::io::Error::from_raw_os_error(code as _)))
    }
}
fn id(g: GUID) -> u128 {
    ((g.data1 as u128) << 96)
        | ((g.data2 as u128) << 80)
        | ((g.data3 as u128) << 64)
        | u64::from_be_bytes(g.data4) as u128
}
fn active() -> Res<u128> {
    unsafe {
        let mut p = null_mut();
        ok(PowerGetActiveScheme(null_mut(), &mut p))?;
        let a = id(*p);
        LocalFree(p.cast());
        Ok(a)
    }
}
fn use_plan(v: u128) -> Res<()> {
    ok(unsafe { PowerSetActiveScheme(null_mut(), &GUID::from_u128(v)) })?;
    if active()? != v {
        return Err("电源策略未被系统接受".into());
    }
    Ok(())
}
fn delete(v: u128) -> Res<()> {
    let r = unsafe { PowerDeleteScheme(null_mut(), &GUID::from_u128(v)) };
    if r == 2 || r == 1168 {
        return Ok(());
    }
    ok(r)
}
// The journal lives beside the portable app. Never delete unrelated schemes,
// including when an installation directory was copied from another PC.
fn delete_owned(v: u128, expected: &str) -> Res<()> {
    let mut name = [0u16; 128];
    let mut size = std::mem::size_of_val(&name) as u32;
    let rc = unsafe {
        PowerReadFriendlyName(
            null_mut(),
            &GUID::from_u128(v),
            null(),
            null(),
            name.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc == 2 || rc == 1168 {
        return Ok(());
    }
    ok(rc)?;
    let length = name.iter().position(|v| *v == 0).unwrap_or(name.len());
    // After an interrupted R1 session only accept the exact old and new names.
    let actual = String::from_utf16_lossy(&name[..length]);
    if actual != expected && actual != expected.replacen(' ', " \u{b7} ", 1) {
        return Ok(());
    }
    delete(v)
}
fn make(boost: bool, screen: bool) -> Res<u128> {
    let scheme = unsafe {
        let mut p = null_mut();
        ok(PowerDuplicateScheme(
            null_mut(),
            &GUID_TYPICAL_POWER_SAVINGS,
            &mut p,
        ))?;
        let g = *p;
        LocalFree(p.cast());
        g
    };
    let setup = || -> Res<()> {
        let name = wide(if boost {
            "QuietShift 按需计算"
        } else {
            "QuietShift 离开节能"
        });
        ok(unsafe {
            PowerWriteFriendlyName(
                null_mut(),
                &scheme,
                null(),
                null(),
                name.as_ptr().cast(),
                (2 * name.len()) as u32,
            )
        })?;
        let set = |group: &GUID, setting: &GUID, value: u32| -> Res<()> {
            unsafe {
                ok(PowerWriteACValueIndex(
                    null_mut(),
                    &scheme,
                    group,
                    setting,
                    value,
                ))?;
                let mut actual = 0;
                ok(PowerReadACValueIndex(
                    null_mut(),
                    &scheme,
                    group,
                    setting,
                    &mut actual,
                ))?;
                if actual != value {
                    return Err("电源设置校验失败".into());
                }
                Ok(())
            }
        };
        let cpu = &GUID_PROCESSOR_SETTINGS_SUBGROUP;
        set(cpu, &GUID_PROCESSOR_THROTTLE_MINIMUM, 5)?;
        set(cpu, &GUID_PROCESSOR_THROTTLE_MAXIMUM, 100)?;
        let _ = set(
            cpu,
            &GUID_PROCESSOR_PERF_ENERGY_PERFORMANCE_PREFERENCE,
            if boost { 40 } else { 85 },
        );
        set(
            cpu,
            &GUID_PROCESSOR_PERF_BOOST_MODE,
            if boost { 2 } else { 0 },
        )?;
        set(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT, 0)?;
        set(&GUID_SLEEP_SUBGROUP, &GUID_HIBERNATE_TIMEOUT, 0)?;
        set(
            &GUID_VIDEO_SUBGROUP,
            &GUID_VIDEO_POWERDOWN_TIMEOUT,
            if screen { 300 } else { 0 },
        )?;
        let _ = set(
            &GUID_PCIEXPRESS_SETTINGS_SUBGROUP,
            &GUID_PCIEXPRESS_ASPM_POLICY,
            1,
        );
        Ok(())
    };
    if let Err(e) = setup() {
        let _ = delete(id(scheme));
        return Err(e);
    }
    Ok(id(scheme))
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq, Default)]
pub enum Level {
    #[default]
    Original,
    Eco,
    Burst,
}
#[derive(Serialize, Deserialize)]
struct Record {
    original: u128,
    eco: u128,
    burst: u128,
    screen: bool,
}
impl Record {
    fn create(screen: bool) -> Res<Self> {
        let original = active()?;
        let eco = make(false, screen)?;
        let burst = match make(true, screen) {
            Ok(n) => n,
            Err(e) => {
                let _ = delete(eco);
                return Err(e);
            }
        };
        let r = Self {
            original,
            eco,
            burst,
            screen,
        };
        if let Err(e) = save(&data().join("power.json"), &r) {
            let _ = delete(eco);
            let _ = delete(burst);
            return Err(e);
        }
        Ok(r)
    }
    fn restore(&self) -> Res<()> {
        let now = active()?;
        if (now == self.eco || now == self.burst)
            && let Err(e) = use_plan(self.original)
        {
            if self.original == id(GUID_TYPICAL_POWER_SAVINGS) {
                return Err(e);
            }
            use_plan(id(GUID_TYPICAL_POWER_SAVINGS))?
        }
        delete_owned(self.eco, "QuietShift 离开节能")?;
        delete_owned(self.burst, "QuietShift 按需计算")?;
        fs::remove_file(data().join("power.json")).map_err(err)
    }
}
#[derive(Default)]
pub struct Power {
    record: Option<Record>,
    pub level: Level,
    overridden: bool,
}
impl Power {
    pub fn recover() -> Res<()> {
        let path = data().join("power.json");
        if path.exists() {
            read_json::<Record>(path)?.restore()?
        }
        Ok(())
    }
    pub fn needs_restore(&self) -> bool {
        self.record.is_some() || self.overridden
    }
    pub fn apply(&mut self, target: Level, screen: bool) -> Res<()> {
        if target == Level::Original {
            self.overridden = false
        }
        if self.overridden {
            return Ok(());
        }
        if let Some(r) = &self.record {
            let now = active()?;
            let expected = match self.level {
                Level::Original => r.original,
                Level::Eco => r.eco,
                Level::Burst => r.burst,
            };
            if now != expected && now != r.eco && now != r.burst {
                self.overridden = target != Level::Original
            }
            if target == Level::Original || self.overridden || r.screen != screen {
                r.restore()?;
                self.record = None;
                self.level = Level::Original;
            }
            if self.overridden {
                return Err("检测到外部切换，已让出电源控制".into());
            }
        }
        if target == Level::Original {
            return Ok(());
        }
        if self.record.is_none() {
            Self::recover()?;
            self.record = Some(Record::create(screen)?)
        }
        if self.level != target {
            let r = self.record.as_ref().unwrap();
            use_plan(if target == Level::Eco { r.eco } else { r.burst })?;
            self.level = target;
        }
        Ok(())
    }
}
impl Drop for Power {
    fn drop(&mut self) {
        let _ = self.apply(Level::Original, false);
    }
}
pub fn keep_awake(on: bool) -> Res<()> {
    if unsafe { SetThreadExecutionState(ES_CONTINUOUS | if on { ES_SYSTEM_REQUIRED } else { 0 }) }
        == 0
    {
        return Err(qs_common::last());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guid_roundtrip() {
        let g = 0x381b4222_f694_41f0_9685_ff5bb260df2e;
        assert_eq!(id(GUID::from_u128(g)), g);
    }
    #[test]
    #[ignore = "Creates, reads back and removes two inactive test schemes"]
    fn inactive_power_plans() {
        let before = active().unwrap();
        for b in [false, true] {
            let s = make(b, true).unwrap();
            assert_ne!(before, s);
            delete(s).unwrap();
        }
        assert_eq!(before, active().unwrap());
    }
}
