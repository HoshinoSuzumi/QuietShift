#![windows_subsystem = "windows"]
use qs_common::*;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};
use std::{
    cell::RefCell,
    process::Command,
    ptr::*,
    rc::Rc,
    sync::mpsc::{self, Sender},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*},
    UI::{
        Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow, Shell::ShellExecuteW,
        WindowsAndMessaging::*,
    },
};
const REPO_URL: &str = "https://github.com/HoshinoSuzumi/QuietShift";
slint::include_modules!();
#[cfg(test)]
mod ui_tests;
fn clip(s: &str) -> Res<()> {
    unsafe {
        let text = wide(s);
        let size = text.len() * 2;
        let block = GlobalAlloc(GMEM_MOVEABLE, size);
        if block.is_null() {
            return Err(last());
        }
        let dst = GlobalLock(block);
        if dst.is_null() {
            GlobalFree(block);
            return Err(last());
        }
        copy_nonoverlapping(text.as_ptr(), dst.cast(), text.len());
        GlobalUnlock(block);
        if OpenClipboard(GetActiveWindow()) == 0 {
            GlobalFree(block);
            return Err(last());
        }
        let ok = EmptyClipboard() != 0 && !SetClipboardData(13, block).is_null();
        CloseClipboard();
        if !ok {
            GlobalFree(block);
            return Err("剪贴板不可用".into());
        }
        Ok(())
    }
}
fn pick() -> Option<String> {
    unsafe {
        let mut buf = vec![0u16; 8192];
        let filter = wide("应用程序 (*.exe)\0*.exe\0\0");
        let mut info = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as _,
            hwndOwner: GetActiveWindow(),
            lpstrFilter: filter.as_ptr(),
            lpstrFile: buf.as_mut_ptr(),
            nMaxFile: buf.len() as _,
            Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
            ..Default::default()
        };
        if GetOpenFileNameW(&mut info) == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(
            &buf[..buf.iter().position(|c| *c == 0)?],
        ))
    }
}
fn txt(v: &Value) -> SharedString {
    v.as_str().unwrap_or_default().into()
}
fn on(v: &Value) -> bool {
    v.as_bool().unwrap_or(false)
}
fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}
fn pct(v: &Value) -> SharedString {
    format!("{:.1}%", v.as_f64().unwrap_or(0.)).into()
}
fn watts(v: &Value) -> String {
    match v.as_f64() {
        Some(w) if w.is_finite() => format!("{w:.1} W"),
        _ => "--".into(),
    }
}
fn energy(wh: f64) -> String {
    if !wh.is_finite() || wh <= 0.0 {
        "0.00 Wh".into()
    } else if wh < 10.0 {
        format!("{wh:.2} Wh")
    } else if wh < 1000.0 {
        format!("{wh:.1} Wh")
    } else {
        format!("{:.2} kWh", wh / 1000.0)
    }
}
fn sensor_summary(ps: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(cpu) = ps["cpu_source"].as_str().filter(|s| !s.is_empty()) {
        parts.push(format!("CPU: {cpu}"));
    }
    if let Some(gpu) = ps["gpu_source"].as_str().filter(|s| !s.is_empty()) {
        if let Some(name) = ps["gpu_name"].as_str().filter(|s| !s.is_empty()) {
            parts.push(format!("GPU: {name} ({gpu})"));
        } else {
            parts.push(format!("GPU: {gpu}"));
        }
    }
    if parts.is_empty() {
        "未检测到功耗传感器".into()
    } else {
        parts.join(" · ")
    }
}
fn domain_summary(
    ps: &Value,
    avg_key: &str,
    peak_key: &str,
    empty_msg: &str,
    present: bool,
) -> String {
    if !present {
        return empty_msg.into();
    }
    let avg = ps[avg_key]
        .as_f64()
        .map_or("--".into(), |w| format!("{w:.1}W"));
    let peak = ps[peak_key]
        .as_f64()
        .map_or("--".into(), |w| format!("{w:.1}W"));
    format!("均值 {avg} · 峰值 {peak}")
}
fn bucket_row(label: &str, tone: &str, b: &Value) -> PowerBucketRow {
    let secs = n(&b["seconds"]);
    let dur = if secs > 0 {
        duration(secs)
    } else {
        "暂无".into()
    };
    let detail = match (b["cpu_avg_w"].as_f64(), b["gpu_avg_w"].as_f64()) {
        (Some(c), Some(g)) => format!("CPU {c:.1}W · GPU {g:.1}W"),
        (Some(c), None) => format!("CPU {c:.1}W"),
        (None, Some(g)) => format!("GPU {g:.1}W"),
        (None, None) => "暂无采样数据".into(),
    };
    let wh = if secs > 0 {
        energy(b["wh"].as_f64().unwrap_or(0.0))
    } else {
        "--".into()
    };
    PowerBucketRow {
        label: label.into(),
        duration: dur.into(),
        avg: watts(&b["avg_w"]).into(),
        detail: detail.into(),
        energy: wh.into(),
        tone: tone.into(),
    }
}
fn eco_comparison(ps: &Value, available: bool) -> String {
    let eco = &ps["by_level"]["eco"];
    let orig = &ps["by_level"]["original"];
    match (eco["avg_w"].as_f64(), orig["avg_w"].as_f64()) {
        (Some(eco_w), Some(orig_w)) if n(&eco["seconds"]) > 0 && n(&orig["seconds"]) > 0 => {
            let diff = orig_w - eco_w;
            if diff >= 0.5 {
                match (eco["cpu_avg_w"].as_f64(), orig["cpu_avg_w"].as_f64()) {
                    (Some(ec), Some(oc)) if oc - ec >= 0.1 => format!(
                        "对比原计划：离开节能平均低 {diff:.1} W（CPU 低 {:.1} W）",
                        oc - ec
                    ),
                    _ => format!("对比原计划：离开节能平均低 {diff:.1} W"),
                }
            } else if diff <= -0.5 {
                format!(
                    "对比原计划：离开节能期间平均高 {:.1} W（受当前后台负载影响）",
                    -diff
                )
            } else {
                "对比原计划：当前采样阶段整体功耗接近".into()
            }
        }
        (Some(eco_w), None) if n(&eco["seconds"]) > 0 => {
            format!("离开节能期间平均功耗 {eco_w:.1} W")
        }
        _ if available => "同时存在原计划与节能采样后将自动对比均耗差异".into(),
        _ => String::new(),
    }
}
fn duration(s: u64) -> String {
    if s < 60 {
        format!("{s} 秒")
    } else if s < 3600 {
        format!("{} 分钟", s / 60)
    } else if s < 86_400 {
        format!("{} 小时 {} 分", s / 3600, s % 3600 / 60)
    } else {
        let days = s / 86_400;
        let hours = s % 86_400 / 3600;
        if hours == 0 {
            format!("{days} 天")
        } else {
            format!("{days} 天 {hours} 时")
        }
    }
}
fn parse_log_rows(arr: &Value) -> Vec<LogRow> {
    arr.as_array()
        .into_iter()
        .flatten()
        .map(|row| LogRow {
            time: txt(&row["time"]),
            short_time: txt(&row["short_time"]),
            kind: txt(&row["kind"]),
            title: txt(&row["title"]),
            detail: txt(&row["detail"]),
        })
        .collect()
}
fn version(v: &Value) -> SharedString {
    match v.as_str() {
        Some(s) if !s.is_empty() => format!("v{s}").into(),
        _ => "".into(),
    }
}
// Keep the same model and row delegates across samples. Replacing the model
// destroys the TouchArea under a stationary pointer, even with identical data.
fn sync_rows<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    next: Vec<T>,
    bind: impl FnOnce(ModelRc<T>),
) {
    let Some(model) = current.as_any().downcast_ref::<VecModel<T>>() else {
        bind(Rc::new(VecModel::from(next)).into());
        return;
    };
    let old = model.row_count();
    let new = next.len();
    let mut next = next.into_iter();
    for (index, value) in next.by_ref().take(old).enumerate() {
        if model.row_data(index).as_ref() != Some(&value) {
            model.set_row_data(index, value);
        }
    }
    if new > old {
        model.extend(next);
    } else {
        for index in (new..old).rev() {
            model.remove(index);
        }
    }
}
fn update_list(app: &App, s: &Value) {
    let mut rows = Vec::with_capacity(s["agent_rows"].as_array().map_or(0, Vec::len));
    let compact = app.get_compact();
    let only_workers = app.get_only_workers();
    let f = app.get_filter().to_lowercase();
    for r in s["agent_rows"].as_array().into_iter().flatten() {
        let eligible = on(&r["eligible"]);
        if compact && r["pid"] != r["root"] {
            continue;
        }
        if only_workers && !eligible {
            continue;
        }
        let name = txt(&r["name"]);
        let group = txt(&r["agent"]);
        let pid = r["pid"].to_string();
        if !f.is_empty() && !format!("{name} {group} {pid}").to_lowercase().contains(&f) {
            continue;
        }
        let changed = on(&r["managed"]);
        let planned = on(&r["proposed"]);
        let status = if changed {
            "低于正常"
        } else if planned {
            "预计降低"
        } else if eligible {
            "正常"
        } else {
            "保持原样"
        };
        rows.push(Row {
            name,
            group,
            pid: pid.into(),
            cpu: pct(&r["cpu"]),
            mem: format!("{} MB", n(&r["mb"])).into(),
            role: txt(&r["role"]),
            status: status.into(),
            marked: changed || planned,
            depth: n(&r["depth"]) as i32,
            parent: r["parent"].to_string().into(),
            born: r["born"].to_string().into(),
            can_adjust: eligible,
        });
    }
    if !app.get_selection().is_empty()
        && !rows
            .iter()
            .any(|r| r.pid == app.get_selection() && r.born == app.get_selected_born())
    {
        app.set_selection("".into());
        app.set_selected_born("".into());
    }
    sync_rows(app.get_rows(), rows, |model| app.set_rows(model));
}
fn filter_activity(app: &App) {
    let query = app.get_query().trim().to_lowercase();
    let results = app
        .get_activity()
        .iter()
        .filter(|row| {
            query.is_empty()
                || [&row.time, &row.kind, &row.title, &row.detail]
                    .iter()
                    .any(|field| field.to_lowercase().contains(&query))
        })
        .collect();
    sync_rows(app.get_matches(), results, |model| app.set_matches(model));
}
fn render_stats(app: &App, s: &Value) {
    let c = &s["config"];
    let observe = c["control"] == "observe";
    let automatic = c["control"] == "auto";
    let ps = &s["power_stats"];
    let power_available = on(&ps["available"]);
    let range = app.get_stats_range();
    let range_key = match range.as_str() {
        "7d" => "7d",
        "30d" => "30d",
        _ => "today",
    };
    let active = if ps["ranges"][range_key].is_object() {
        &ps["ranges"][range_key]
    } else {
        ps
    };
    let eco_secs = active["eco_seconds"]
        .as_u64()
        .unwrap_or_else(|| n(&s["eco_seconds"]));
    let burst_secs = active["burst_seconds"]
        .as_u64()
        .unwrap_or_else(|| n(&s["burst_seconds"]));
    let eco_avg = active["by_level"]["eco"]["avg_w"].as_f64();
    let burst_avg = active["by_level"]["burst"]["avg_w"].as_f64();
    let total_wh = active["total_wh"].as_f64().unwrap_or(0.0);
    app.set_automatic(if observe {
        "仅预览，不改动系统设置".into()
    } else if automatic {
        format!(
            "节能 {}{}",
            duration(eco_secs),
            eco_avg.map_or(String::new(), |w| format!(" ({w:.1}W)"))
        )
        .into()
    } else if s["pause_seconds"].is_number() {
        format!("{}后恢复调度", duration(n(&s["pause_seconds"]))).into()
    } else {
        "调度已暂停".into()
    });
    app.set_boost_time(
        format!(
            "加速 {}{}",
            duration(burst_secs),
            burst_avg.map_or(String::new(), |w| format!(" ({w:.1}W)"))
        )
        .into(),
    );
    app.set_energy_brief(
        if power_available && total_wh > 0.0 {
            format!("能耗 {}", energy(total_wh))
        } else {
            String::new()
        }
        .into(),
    );
    app.set_power_cpu_summary(
        domain_summary(
            active,
            "cpu_avg_w",
            "cpu_peak_w",
            "不支持或未启用",
            ps["cpu_source"].is_string(),
        )
        .into(),
    );
    app.set_power_gpu_summary(
        domain_summary(
            active,
            "gpu_avg_w",
            "gpu_peak_w",
            "未检测到 NVIDIA 显卡",
            ps["gpu_source"].is_string(),
        )
        .into(),
    );
    app.set_power_total_summary(
        if !power_available {
            "未检测到功耗传感器".into()
        } else {
            let avg = active["avg_w"]
                .as_f64()
                .map_or("--".into(), |w| format!("{w:.1}W"));
            format!("均耗 {avg} · 累计 {}", energy(total_wh))
        }
        .into(),
    );
    app.set_power_eco_note(eco_comparison(active, power_available).into());
    let level_rows = [
        ("original", "原计划", "normal"),
        ("eco", "离开节能", "eco"),
        ("burst", "临时加速", "burst"),
    ]
    .into_iter()
    .map(|(k, label, tone)| bucket_row(label, tone, &active["by_level"][k]))
    .collect();
    sync_rows(app.get_power_level_rows(), level_rows, |model| {
        app.set_power_level_rows(model)
    });
    let mode_rows = [
        ("daily", "日常使用"),
        ("away", "离开挂机"),
        ("work", "专注工作"),
        ("game", "游戏优先"),
    ]
    .into_iter()
    .map(|(k, label)| bucket_row(label, "normal", &active["by_mode"][k]))
    .collect();
    sync_rows(app.get_power_mode_rows(), mode_rows, |model| {
        app.set_power_mode_rows(model)
    });
}
fn render(app: &App, s: &Value, first: bool, history: &mut [f32]) {
    let c = &s["config"];
    let observe = c["control"] == "observe";
    app.set_online(true);
    app.set_control(txt(&c["control"]));
    app.set_power(txt(&s["power"]));
    app.set_label(txt(&s["label"]));
    app.set_reason(txt(&s["reason"]));
    app.set_strategy(
        match s["power"].as_str() {
            Some("Eco") => "离开节能",
            Some("Burst") => "临时加速",
            _ => "沿用系统计划",
        }
        .into(),
    );
    app.set_version(version(&s["version"]));
    app.set_ram(format!("{:.1} MiB", n(&s["private_kb"]) as f64 / 1024.).into());
    let mut groups = std::collections::BTreeMap::<&str, (usize, usize, f64)>::new();
    for r in s["agent_rows"].as_array().into_iter().flatten() {
        let g = groups
            .entry(r["agent"].as_str().unwrap_or_default())
            .or_default();
        g.0 += 1;
        g.1 += on(&r["eligible"]) as usize;
        g.2 += r["cpu"].as_f64().unwrap_or_default();
    }
    let list = groups
        .into_iter()
        .map(|(name, (count, workers, cpu))| Group {
            label: name.into(),
            count: format!("{count} 进程").into(),
            workers: format!("{workers} 任务").into(),
            cpu: format!("{cpu:.1}%").into(),
        })
        .collect::<Vec<_>>();
    sync_rows(app.get_groups(), list, |model| app.set_groups(model));
    app.set_agent_count(format!("{}", n(&s["agents"])).into());
    app.set_total(
        format!(
            "{} 个关联进程",
            s["agent_rows"].as_array().map_or(0, Vec::len)
        )
        .into(),
    );
    app.set_cpu(pct(&s["cpu"]));
    app.set_agent_cpu(pct(&s["agent_cpu"]));
    app.set_games(format!("自动发现 {} 款游戏", s["games"]).into());
    let ps = &s["power_stats"];
    let power_available = on(&ps["available"]);
    app.set_power_available(power_available);
    app.set_power_label("实时功耗".into());
    app.set_power_total(if power_available {
        watts(&ps["total_w"]).into()
    } else {
        "--".into()
    });
    app.set_power_hint(
        if !power_available {
            "未检测到传感器".into()
        } else {
            match (ps["cpu_w"].as_f64(), ps["gpu_w"].as_f64()) {
                (Some(c), Some(g)) => format!("CPU {c:.1} · GPU {g:.1}"),
                (Some(c), None) => format!("CPU 封装 {c:.1} W"),
                (None, Some(g)) => format!("GPU {g:.1} W"),
                (None, None) => "正在采样…".into(),
            }
        }
        .into(),
    );
    app.set_power_cpu_now(watts(&ps["cpu_w"]).into());
    app.set_power_gpu_now(watts(&ps["gpu_w"]).into());
    app.set_power_sensors(sensor_summary(ps).into());
    let recent: Vec<f32> = ps["recent_w"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_f64())
        .map(|w| w.max(0.0) as f32)
        .collect();
    let tail = if recent.len() > 16 {
        &recent[recent.len() - 16..]
    } else {
        &recent[..]
    };
    let scale = tail.iter().copied().fold(30.0f32, f32::max);
    let mut bars = [0.0f32; 16];
    let offset = bars.len().saturating_sub(tail.len());
    for (dst, &val) in bars[offset..].iter_mut().zip(tail.iter()) {
        *dst = (val / scale).clamp(0.0, 1.0);
    }
    sync_rows(app.get_power_samples(), bars.to_vec(), |model| {
        app.set_power_samples(model)
    });
    render_stats(app, s);
    app.set_grants(format!("有效申请 {}", n(&s["leases"])).into());
    app.set_changed(
        n(if observe {
            &s["planned"]
        } else {
            &s["managed"]
        })
        .to_string()
        .into(),
    );
    let workers = s["agent_rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| on(&r["eligible"]))
        .count();
    app.set_summary(format!("可调度任务 {workers} 个").into());
    app.set_listener(
        if on(&s["etw"]) {
            "增强监听"
        } else {
            "普通监听"
        }
        .into(),
    );
    let uptime = duration(n(&s["uptime"]));
    app.set_runtime(format!("已运行 {uptime}").into());
    app.set_uptime(uptime.into());
    let pending = version(&s["pending"]);
    let busy = on(&s["updating"]);
    let update_msg = txt(&s["update"]);
    let update_state = s["update_state"].as_str().unwrap_or_else(|| {
        if busy {
            "checking"
        } else if !pending.is_empty() {
            "ready"
        } else if update_msg.contains("失败") {
            "error"
        } else if update_msg.contains("最新") {
            "up_to_date"
        } else {
            "idle"
        }
    });
    app.set_pending(pending);
    app.set_previous(version(&s["previous"]));
    app.set_update_state(update_state.into());
    app.set_update_checked(txt(&s["update_checked"]));
    app.set_busy(busy);
    app.set_problem(txt(&s["error"]));
    app.set_force(c["force"].as_str().unwrap_or("smart").into());
    app.set_delay(n(&c["idle_minutes"]) as i32);
    app.set_eco(on(&c["eco"]));
    app.set_screen(on(&c["screen"]));
    app.set_boost(on(&c["burst"]));
    app.set_mcp(on(&c["mcp"]));
    app.set_etw(on(&s["etw"]));
    app.set_startup(on(&c["autostart"]));
    app.set_unattended(on(&c["auto_update"]));
    if !cfg!(feature = "qa") || first {
        app.set_light(c["theme"] == "light");
    }
    let events = parse_log_rows(&s["events"]);
    let total_events = s["history_total"].as_u64().unwrap_or(events.len() as u64);
    sync_rows(app.get_recent_activity(), events.clone(), |model| {
        app.set_recent_activity(model)
    });
    if total_events <= events.len() as u64 {
        sync_rows(app.get_activity(), events, |model| app.set_activity(model));
        filter_activity(app);
    }
    update_list(app, s);
    let mut rules = vec![];
    for (kind, category) in [
        ("games", "游戏"),
        ("work", "工作"),
        ("agents", "Agent"),
        ("protected", "保护"),
    ] {
        for entry in c[kind].as_array().into_iter().flatten() {
            rules.push(Rule {
                category: category.into(),
                entry: txt(entry),
                kind: kind.into(),
            })
        }
    }
    sync_rows(app.get_rules(), rules, |model| app.set_rules(model));
    history.rotate_left(1);
    *history.last_mut().unwrap() =
        (s["agent_cpu"].as_f64().unwrap_or(0.) as f32 / 100.).clamp(0., 1.);
    sync_rows(app.get_samples(), history.to_vec(), |model| {
        app.set_samples(model)
    });
}
fn send(tx: &Sender<Value>, k: &str, v: Value) {
    let _ = tx.send(json!({"op":"set","patch":{(k):v}}));
}
fn toast(app: &App, s: &str) {
    app.set_toast(s.into());
    let weak = app.as_weak();
    let old = s.to_string();
    Timer::single_shot(Duration::from_secs(3), move || {
        if let Some(ui) = weak.upgrade()
            && ui.get_toast() == old.as_str()
        {
            ui.set_toast("".into())
        }
    });
}
fn action(app: &App, tx: &Sender<Value>, s: &Value, key: &str, value: &str) -> Res<()> {
    match key {
        "copy-json" | "copy-toml" => {
            let exe = base().join("qs.exe");
            let data = if key == "copy-json" {
                serde_json::to_string_pretty(
                    &json!({"mcpServers":{"quietshift":{"command":exe,"args":["--mcp"]}}}),
                )
                .map_err(err)?
            } else {
                format!(
                    "[mcp_servers.quietshift]\ncommand = {}\nargs = [\"--mcp\"]",
                    json!(exe)
                )
            };
            clip(&data)?;
            toast(app, "配置已复制")
        }
        "github" => {
            let rc = unsafe {
                ShellExecuteW(
                    GetActiveWindow(),
                    wide("open").as_ptr(),
                    wide(REPO_URL).as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                )
            };
            if rc as usize <= 32 {
                return Err("无法打开浏览器".into());
            }
        }
        "notices" => {
            let notices = base().join("THIRD-PARTY-NOTICES.txt");
            if !notices.is_file() {
                return Err("未找到第三方许可文件".into());
            }
            Command::new("notepad.exe")
                .arg(notices)
                .spawn()
                .map_err(err)?;
        }
        "skills" => {
            Command::new("explorer.exe")
                .arg(base().join("skills"))
                .spawn()
                .map_err(err)?;
        }
        "browse" => {
            if let Some(path) = pick() {
                app.set_draft(path.into())
            }
        }
        "protect" => {
            let pid = value.parse::<u32>().map_err(err)?;
            let born = app
                .get_selected_born()
                .parse::<u64>()
                .map_err(|_| "请重新选择进程")?;
            let r = s["agent_rows"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["pid"] == pid && r["born"] == born)
                .ok_or("该进程已退出")?;
            tx.send(json!({"op":"protect","pid":pid,"born":r["born"]}))
                .map_err(err)?;
        }
        "add" => {
            let kind = app.get_rule_type().to_string();
            let item = value.trim().trim_matches('"').to_owned();
            let mut v = s["config"][&kind].as_array().cloned().unwrap_or_default();
            if v.contains(&json!(item)) {
                return Err("规则已存在".into());
            }
            v.push(json!(item));
            send(tx, &kind, Value::Array(v));
        }
        k if k.starts_with("remove-") => {
            let k = &k[7..];
            let mut v = s["config"][k].as_array().cloned().unwrap_or_default();
            v.retain(|e| e != value);
            send(tx, k, Value::Array(v));
        }
        "check" => {
            tx.send(json!({"op":"check"})).map_err(err)?;
        }
        "reset-power" => {
            tx.send(json!({"op":"reset_power"})).map_err(err)?;
        }
        _ => {
            let _ = tx.send(json!({"op":key}));
        }
    }
    Ok(())
}
fn start() -> Res<()> {
    let _lock = match single("panel") {
        Ok(l) => l,
        Err(_) => {
            unsafe {
                let h = FindWindowW(null(), wide("QuietShift").as_ptr());
                if !h.is_null() {
                    ShowWindow(h, SW_RESTORE);
                    SetForegroundWindow(h);
                }
            }
            return Ok(());
        }
    };
    let app = App::new().map_err(err)?;
    let (tx, rx) = mpsc::channel::<Value>();
    let latest = Rc::new(RefCell::new(Value::Null));
    let (out, input) = mpsc::channel();
    let weak = app.as_weak();
    thread::spawn(move || {
        let publish = |reply| {
            out.send(reply).is_ok() && weak.upgrade_in_event_loop(|ui| ui.invoke_receive()).is_ok()
        };
        loop {
            let result = rpc(json!({"op":"status"}));
            if !publish((None, result)) {
                break;
            }
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(v) => {
                    let result = if v["op"] == "__fetch_history" {
                        let mut combined = Vec::new();
                        let mut offset = 0usize;
                        let mut rev = v["rev"].as_u64().unwrap_or(0);
                        loop {
                            match rpc(json!({"op":"history","offset":offset,"limit":400})) {
                                Ok(page) => {
                                    rev = page["rev"].as_u64().unwrap_or(rev);
                                    let items =
                                        page["events"].as_array().cloned().unwrap_or_default();
                                    let got = items.len();
                                    combined.extend(items);
                                    offset += got;
                                    if got == 0 || !on(&page["has_more"]) || combined.len() >= 2000
                                    {
                                        break Ok(json!({"rev":rev,"events":combined}));
                                    }
                                }
                                Err(e) => break Err(e),
                            }
                        }
                    } else {
                        rpc(v.clone())
                    };
                    if !publish((Some(v), result)) {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
    });
    let loaded_history_rev = Rc::new(std::cell::Cell::new(0u64));
    let fetching_history_rev = Rc::new(std::cell::Cell::new(0u64));
    let maybe_fetch_history = {
        let tx = tx.clone();
        let cache = latest.clone();
        let loaded = loaded_history_rev.clone();
        let fetching = fetching_history_rev.clone();
        move |app: &App| {
            if app.get_page() != 5 {
                return;
            }
            let s = cache.borrow();
            let total = s["history_total"].as_u64().unwrap_or(0);
            let preview_len = s["events"].as_array().map_or(0, Vec::len) as u64;
            let rev = s["history_rev"].as_u64().unwrap_or(0);
            if total > preview_len && rev > 0 && rev != loaded.get() && rev != fetching.get() {
                fetching.set(rev);
                let _ = tx.send(json!({"op":"__fetch_history","rev":rev}));
            }
        }
    };
    let weak = app.as_weak();
    let cache = latest.clone();
    app.on_filter_changed(move || {
        if let Some(ui) = weak.upgrade() {
            update_list(&ui, &cache.borrow());
        }
    });
    let weak = app.as_weak();
    app.on_query_changed(move || {
        if let Some(ui) = weak.upgrade() {
            filter_activity(&ui);
        }
    });
    let weak = app.as_weak();
    let cache = latest.clone();
    app.on_range_changed(move || {
        if let Some(ui) = weak.upgrade() {
            let s = cache.borrow();
            if !s.is_null() {
                render_stats(&ui, &s);
            }
        }
    });
    let weak = app.as_weak();
    let trigger_fetch = maybe_fetch_history.clone();
    app.on_history_opened(move || {
        if let Some(ui) = weak.upgrade() {
            trigger_fetch(&ui);
        }
    });
    let weak = app.as_weak();
    let cache = latest.clone();
    let history = RefCell::new([0.0; 16]);
    let missed = std::cell::Cell::new(0);
    let loaded_rev = loaded_history_rev.clone();
    let fetching_rev = fetching_history_rev.clone();
    app.on_receive(move || {
        let Some(app) = weak.upgrade() else { return };
        while let Ok((cmd, result)) = input.try_recv() {
            match (cmd, result) {
                (None, Ok(status)) => {
                    missed.set(0);
                    render(
                        &app,
                        &status,
                        cache.borrow().is_null(),
                        &mut *history.borrow_mut(),
                    );
                    *cache.borrow_mut() = status;
                    maybe_fetch_history(&app);
                }
                (None, Err(e)) => {
                    app.set_online(false);
                    app.set_problem(e.into());
                    missed.set(missed.get() + 1);
                    if missed.get() > 2 {
                        let _ = slint::quit_event_loop();
                    }
                }
                (Some(v), Err(e)) => {
                    if v["op"] == "__fetch_history" {
                        fetching_rev.set(0);
                    }
                    toast(&app, &e);
                }
                (Some(v), Ok(payload)) => match v["op"].as_str() {
                    Some("__fetch_history") => {
                        fetching_rev.set(0);
                        let rev = payload["rev"]
                            .as_u64()
                            .unwrap_or_else(|| v["rev"].as_u64().unwrap_or(0));
                        loaded_rev.set(rev);
                        let rows = parse_log_rows(&payload["events"]);
                        sync_rows(app.get_activity(), rows, |model| app.set_activity(model));
                        filter_activity(&app);
                    }
                    Some("apply" | "rollback") => {
                        let _ = slint::quit_event_loop();
                    }
                    Some("protect") => toast(&app, "程序已加入保护列表"),
                    Some("reset_power") => toast(&app, "功耗统计已重置"),
                    Some("set") => {
                        if v["patch"]
                            .as_object()
                            .is_some_and(|p| p.values().any(|v| v.is_array()))
                        {
                            app.set_draft("".into())
                        }
                        toast(&app, "设置已保存")
                    }
                    _ => {}
                },
            }
        }
    });
    let weak = app.as_weak();
    let tx2 = tx.clone();
    app.on_action(move |k, v| {
        if let Some(app) = weak.upgrade()
            && let Err(e) = action(&app, &tx2, &latest.borrow(), &k, &v)
        {
            toast(&app, &e)
        }
    });
    app.on_change(move |k, v| {
        let val = match k.as_str() {
            "force" if v == "smart" => Value::Null,
            "idle_minutes" => json!(v.parse::<u32>().unwrap_or(10)),
            "control" | "force" | "theme" => json!(v.as_str()),
            _ => json!(v == "true"),
        };
        send(&tx, &k, val);
    });
    #[cfg(feature = "qa")]
    if let Some(dir) = std::env::var_os("QS_CAPTURE") {
        capture(&app, dir.into());
    }
    app.run().map_err(err)
}
#[cfg(feature = "qa")]
fn capture(app: &App, dir: std::path::PathBuf) {
    let weak = app.as_weak();
    let mut i = 0;
    let timer = Rc::new(Timer::default());
    let keep = timer.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(450),
        move || {
            let app = weak.upgrade().unwrap();
            if !app.get_online() {
                return;
            }
            let pixels = app.window().take_snapshot().unwrap();
            let p = dir.join(format!("ui{i}.png"));
            let mut enc = png::Encoder::new(
                std::fs::File::create(p).unwrap(),
                pixels.width(),
                pixels.height(),
            );
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()
                .unwrap()
                .write_image_data(pixels.as_bytes())
                .unwrap();
            i += 1;
            if i >= 9 {
                keep.stop();
                slint::quit_event_loop().unwrap();
            } else {
                app.set_page(i.min(3));
                if i > 3 && i < 6 {
                    app.set_tab(i - 3)
                }
                if i == 7 {
                    app.set_page(3);
                    app.set_tab(3);
                }
                if i == 8 {
                    app.set_page(5);
                }
                if i == 6 {
                    app.on_change(|_, _| {});
                    app.set_light(true);
                    app.set_page(0);
                }
            }
        },
    );
}
fn main() {
    if let Err(e) = start() {
        let _ = atomic(&data().join("panel-error.txt"), e.as_bytes());
        std::process::exit(1)
    }
}
