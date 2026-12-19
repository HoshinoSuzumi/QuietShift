//! Offscreen Slint regression checks. No desktop window, IPC or OS pointer input.
use super::*;
use slint::{
    LogicalPosition, PhysicalSize, PlatformError, Rgb8Pixel, SharedPixelBuffer,
    platform::{
        self, Platform, WindowAdapter, WindowEvent,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};

struct Offscreen(Rc<MinimalSoftwareWindow>);
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}
fn screen() -> (Rc<MinimalSoftwareWindow>, App) {
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    platform::set_platform(Box::new(Offscreen(win.clone()))).unwrap();
    let app = App::new().unwrap();
    app.show().unwrap();
    win.set_size(PhysicalSize::new(1024, 700));
    (win, app)
}
fn paint(win: &MinimalSoftwareWindow) -> SharedPixelBuffer<Rgb8Pixel> {
    platform::update_timers_and_animations();
    win.request_redraw();
    let size = win.size();
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(size.width, size.height);
    win.draw_if_needed(|r| {
        r.render(buf.make_mut_slice(), size.width as usize);
    });
    buf
}
fn pointer(win: &MinimalSoftwareWindow, x: usize, y: usize) {
    win.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(x as f32, y as f32),
    });
}
#[test]
fn stationary_hover() {
    let (win, app) = screen();
    let mut samples = [0.; 16];
    let s = json!({"agent_rows":[{"pid":1,"root":1,"name":"codex.exe","agent":"Codex","cpu":1.2}],"config":{"control":"auto"}});
    render(&app, &s, true, &mut samples);
    let mut failed = vec![];
    for (page, label, x, y) in [(0, "groups", 390, 452), (1, "rows", 430, 186)] {
        pointer(&win, 0, 0);
        app.set_page(page);
        let sample = || paint(&win).as_slice()[1024 * y + x];
        let plain = sample();
        pointer(&win, x, y);
        let hovered = sample();
        assert_ne!(plain, hovered, "{label} pointer missed row");
        render(&app, &s, false, &mut samples);
        let refreshed = sample();
        println!("{label} base={plain:?} hover={hovered:?} after refresh={refreshed:?}");
        if refreshed != hovered {
            failed.push(label);
        }
        let mut updated = s.clone();
        updated["agent_rows"][0]["cpu"] = json!(7.5);
        render(&app, &updated, false, &mut samples);
        assert_eq!(sample(), hovered, "{label} lost hover after changing CPU");
        assert_eq!(app.get_rows().row_data(0).unwrap().cpu, "7.5%");
        let extra = json!({"pid":2,"root":2,"name":"node.exe","agent":"T3 Code","cpu":2.});
        updated["agent_rows"].as_array_mut().unwrap().push(extra);
        render(&app, &updated, false, &mut samples);
        assert_eq!(sample(), hovered, "{label} lost hover after insertion");
        render(&app, &s, false, &mut samples);
        assert_eq!(sample(), hovered, "{label} lost hover after removal");
        pointer(&win, 0, 0);
        assert_eq!(sample(), plain, "{label} stuck hover");
    }
    assert!(failed.is_empty(), "hover lost after refresh: {failed:?}");
}

fn fixture() -> Value {
    let events = [
        ("12-18 08:30:30","12-18 08:30","电源","临时加速","允许处理器睿频"),
        ("08:30:25","08:30:25","电源","开启挂机节能","停用睿频，保持在线"),
        ("08:29:45","08:29:45","Agent","批准加速申请","有效期 120 秒"),
        ("08:29:30","08:29:30","场景","离开挂机","已空闲 10 分钟"),
        ("08:29:14","08:29:14","优先级","恢复正常","node.exe   PID 22712"),
        ("08:29:14","08:29:14","场景","日常使用","正在使用桌面"),
        ("08:28:55","08:28:55","优先级","调低一级","node.exe   PID 22712"),
        ("08:28:55","08:28:55","场景","游戏优先","正在运行 starrail"),
        ("08:28:41","08:28:41","优先级","恢复正常","rustc.exe   PID 30286"),
        ("08:28:41","08:28:41","场景","日常使用","正在使用桌面"),
        ("08:28:24","08:28:24","场景","专注工作","手动选择"),
        ("08:28:06","08:28:06","电源","恢复原计划","使用原有电源设置"),
        ("08:28:05","08:28:05","异常","操作失败","更新检查失败，无法连接到发布源。请检查本地目录是否可用，或确认更新地址和网络连接后重试。"),
        ("08:27:56","08:27:56","系统","调度核心已启动","普通监听"),
    ].map(|(time,short_time,kind,title,detail)|json!({"time":time,"short_time":short_time,"kind":kind,"title":title,"detail":detail}));
    let mut processes = vec![];
    for (group, name, workers, load) in [
        ("Antigravity", "antigravity.exe", 1, 1.8),
        ("Claude Code", "claude.exe", 1, 3.8),
        ("Codex", "codex.exe", 2, 11.2),
        ("T3 Code", "t3 code (beta).exe", 1, 0.2),
    ] {
        let root = 2516 + processes.len() * 117;
        for i in 0..5 {
            let eligible = i > 0 && i <= workers;
            let name = if i == 0 {
                name
            } else if eligible {
                "node.exe"
            } else {
                "conhost.exe"
            };
            processes.push(json!({"pid":root+i,"born":1,"root":root,"name":name,"agent":group,
                "parent":if i==0 {1482} else {root},"role":if i==0 {"控制器"} else if eligible {"计算任务"} else {"辅助进程"},
                "eligible":eligible,"depth":i32::from(i>0),"cpu":if i==1 {load} else {0.0},"mb":if i==0 {186} else {37}}));
        }
    }
    let mut s = json!({"version":"0.1.0+4","mode":"away","label":"离开挂机","reason":"已空闲 10 分钟，Agent 正在计算","power":"Burst",
        "config":{"control":"auto","idle_minutes":10,"theme":"light","eco":true,"screen":true,"burst":true,"mcp":true,
                  "games":["starrail.exe"],"work":["blender.exe"],"protected":["backup.exe"]},
        "agents":4,"games":19,"cpu":21.4,"agent_cpu":17.0,"private_kb":4800,"uptime":4260,"eco_seconds":2580,"burst_seconds":180,"leases":1,
        "update":"已是最新版本","update_state":"up_to_date","update_checked":"08:30:00","previous":"0.1.0-rc.1+3"});
    s["events"] = json!(events);
    s["agent_rows"] = json!(processes);
    let today_range = json!({
        "days": 1,
        "eco_seconds": 2580,
        "burst_seconds": 180,
        "cpu_avg_w": 22.8,
        "gpu_avg_w": 17.5,
        "avg_w": 40.3,
        "cpu_peak_w": 68.4,
        "gpu_peak_w": 112.0,
        "peak_w": 174.5,
        "cpu_wh": 26.980,
        "gpu_wh": 20.708,
        "total_wh": 47.688,
        "sample_seconds": 4260,
        "by_level": {
            "original": { "seconds": 1500, "avg_w": 51.0, "cpu_avg_w": 32.0, "gpu_avg_w": 19.0, "wh": 21.250, "cpu_wh": 13.333, "gpu_wh": 7.917 },
            "eco": { "seconds": 2580, "avg_w": 29.5, "cpu_avg_w": 13.0, "gpu_avg_w": 16.5, "wh": 21.142, "cpu_wh": 9.317, "gpu_wh": 11.825 },
            "burst": { "seconds": 180, "avg_w": 105.9, "cpu_avg_w": 86.6, "gpu_avg_w": 19.3, "wh": 5.296, "cpu_wh": 4.330, "gpu_wh": 0.966 }
        },
        "by_mode": {
            "daily": { "seconds": 1200, "avg_w": 48.0, "cpu_avg_w": 29.5, "gpu_avg_w": 18.5, "wh": 16.000, "cpu_wh": 9.833, "gpu_wh": 6.167 },
            "away": { "seconds": 2760, "avg_w": 34.5, "cpu_avg_w": 17.8, "gpu_avg_w": 16.7, "wh": 26.438, "cpu_wh": 13.647, "gpu_wh": 12.791 },
            "work": { "seconds": 180, "avg_w": 52.0, "cpu_avg_w": 34.0, "gpu_avg_w": 18.0, "wh": 2.600, "cpu_wh": 1.700, "gpu_wh": 0.900 },
            "game": { "seconds": 120, "avg_w": 79.5, "cpu_avg_w": 54.0, "gpu_avg_w": 25.5, "wh": 2.650, "cpu_wh": 1.800, "gpu_wh": 0.850 }
        }
    });
    let week_range = json!({
        "days": 5,
        "eco_seconds": 93600,
        "burst_seconds": 3600,
        "cpu_avg_w": 20.4,
        "gpu_avg_w": 16.2,
        "avg_w": 36.6,
        "cpu_peak_w": 82.0,
        "gpu_peak_w": 145.0,
        "peak_w": 210.0,
        "cpu_wh": 180.0,
        "gpu_wh": 140.0,
        "total_wh": 320.0,
        "sample_seconds": 120000,
        "by_level": {
            "original": { "seconds": 22800, "avg_w": 49.0, "cpu_avg_w": 30.0, "gpu_avg_w": 19.0, "wh": 120.0, "cpu_wh": 70.0, "gpu_wh": 50.0 },
            "eco": { "seconds": 93600, "avg_w": 25.0, "cpu_avg_w": 11.0, "gpu_avg_w": 14.0, "wh": 160.0, "cpu_wh": 80.0, "gpu_wh": 80.0 },
            "burst": { "seconds": 3600, "avg_w": 95.0, "cpu_avg_w": 75.0, "gpu_avg_w": 20.0, "wh": 40.0, "cpu_wh": 30.0, "gpu_wh": 10.0 }
        },
        "by_mode": {
            "daily": { "seconds": 18000, "avg_w": 46.0, "cpu_avg_w": 28.0, "gpu_avg_w": 18.0, "wh": 100.0, "cpu_wh": 60.0, "gpu_wh": 40.0 },
            "away": { "seconds": 97200, "avg_w": 28.0, "cpu_avg_w": 13.0, "gpu_avg_w": 15.0, "wh": 190.0, "cpu_wh": 100.0, "gpu_wh": 90.0 },
            "work": { "seconds": 2400, "avg_w": 50.0, "cpu_avg_w": 32.0, "gpu_avg_w": 18.0, "wh": 15.0, "cpu_wh": 10.0, "gpu_wh": 5.0 },
            "game": { "seconds": 2400, "avg_w": 85.0, "cpu_avg_w": 55.0, "gpu_avg_w": 30.0, "wh": 15.0, "cpu_wh": 10.0, "gpu_wh": 5.0 }
        }
    });
    let month_range = json!({
        "days": 18,
        "eco_seconds": 345600,
        "burst_seconds": 10800,
        "cpu_avg_w": 19.5,
        "gpu_avg_w": 15.5,
        "avg_w": 35.0,
        "cpu_peak_w": 90.0,
        "gpu_peak_w": 160.0,
        "peak_w": 240.0,
        "cpu_wh": 700.0,
        "gpu_wh": 550.0,
        "total_wh": 1250.0,
        "sample_seconds": 450000,
        "by_level": {
            "original": { "seconds": 93600, "avg_w": 47.0, "cpu_avg_w": 29.0, "gpu_avg_w": 18.0, "wh": 500.0, "cpu_wh": 300.0, "gpu_wh": 200.0 },
            "eco": { "seconds": 345600, "avg_w": 24.0, "cpu_avg_w": 10.5, "gpu_avg_w": 13.5, "wh": 620.0, "cpu_wh": 320.0, "gpu_wh": 300.0 },
            "burst": { "seconds": 10800, "avg_w": 92.0, "cpu_avg_w": 72.0, "gpu_avg_w": 20.0, "wh": 130.0, "cpu_wh": 80.0, "gpu_wh": 50.0 }
        },
        "by_mode": {
            "daily": { "seconds": 70000, "avg_w": 44.0, "cpu_avg_w": 27.0, "gpu_avg_w": 17.0, "wh": 400.0, "cpu_wh": 220.0, "gpu_wh": 180.0 },
            "away": { "seconds": 356400, "avg_w": 26.0, "cpu_avg_w": 12.0, "gpu_avg_w": 14.0, "wh": 700.0, "cpu_wh": 380.0, "gpu_wh": 320.0 },
            "work": { "seconds": 12000, "avg_w": 48.0, "cpu_avg_w": 30.0, "gpu_avg_w": 18.0, "wh": 70.0, "cpu_wh": 50.0, "gpu_wh": 20.0 },
            "game": { "seconds": 11600, "avg_w": 82.0, "cpu_avg_w": 52.0, "gpu_avg_w": 30.0, "wh": 80.0, "cpu_wh": 50.0, "gpu_wh": 30.0 }
        }
    });
    s["power_stats"] = json!({
        "available": true,
        "cpu_w": 34.2,
        "gpu_w": 18.0,
        "total_w": 52.2,
        "cpu_avg_w": 22.8,
        "gpu_avg_w": 17.5,
        "avg_w": 40.3,
        "cpu_peak_w": 68.4,
        "gpu_peak_w": 112.0,
        "peak_w": 174.5,
        "cpu_wh": 26.980,
        "gpu_wh": 20.708,
        "total_wh": 47.688,
        "sample_seconds": 4260,
        "cpu_source": "Windows EMI",
        "gpu_source": "NVIDIA NVML",
        "gpu_name": "NVIDIA GeForce RTX 3060",
        "by_level": today_range["by_level"],
        "by_mode": today_range["by_mode"],
        "recent_w": [28.4, 29.1, 30.2, 41.5, 58.0, 62.3, 55.1, 48.9, 44.0, 46.2, 51.4, 53.8, 50.1, 49.0, 51.8, 52.2],
        "retention_days": 30,
        "ranges": {
            "today": today_range,
            "7d": week_range,
            "30d": month_range,
        }
    });
    s
}

#[cfg(feature = "qa")]
fn snapshot(win: &MinimalSoftwareWindow, name: &str) {
    let Some(dir) = std::env::var_os("QS_UI_DIR") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let data = paint(win);
    let path = std::path::PathBuf::from(dir).join(format!("{name}.png"));
    let mut enc = png::Encoder::new(
        std::fs::File::create(path).unwrap(),
        data.width(),
        data.height(),
    );
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .unwrap()
        .write_image_data(data.as_bytes())
        .unwrap();
}

#[test]
fn views_and_filters() {
    let (win, app) = screen();
    let mut s = fixture();
    let mut samples = [
        0.06, 0.08, 0.1, 0.18, 0.21, 0.23, 0.26, 0.09, 0.06, 0.1, 0.15, 0.24, 0.32, 0.42, 0.28,
        0.19,
    ];
    render(&app, &s, true, &mut samples);
    assert_eq!(app.get_version(), "v0.1.0+4");
    assert_eq!(app.get_previous(), "v0.1.0-rc.1+3");
    assert_eq!(app.get_pending(), "");
    assert_eq!(app.get_update_state(), "up_to_date");
    assert_eq!(app.get_update_checked(), "08:30:00");
    assert!(app.get_power_available());
    assert_eq!(app.get_power_total(), "52.2 W");
    assert_eq!(app.get_power_hint(), "CPU 34.2 · GPU 18.0");
    assert_eq!(app.get_energy_brief(), "能耗 47.7 Wh");
    assert_eq!(app.get_power_level_rows().row_count(), 3);
    assert_eq!(app.get_power_mode_rows().row_count(), 4);
    assert!(app.get_power_eco_note().contains("21.5 W"));
    assert!(app.get_power_eco_note().contains("19.0 W"));

    // Multi-range switching updates aggregates while keeping live wattage unchanged.
    app.set_stats_range("7d".into());
    render_stats(&app, &s);
    assert_eq!(app.get_power_total(), "52.2 W");
    assert_eq!(app.get_energy_brief(), "能耗 320.0 Wh");
    assert!(app.get_automatic().contains("1 天 2 时"));
    assert!(app.get_boost_time().contains("1 小时 0 分"));
    assert!(app.get_power_eco_note().contains("24.0 W"));
    assert_eq!(
        app.get_power_level_rows().row_data(1).unwrap().duration,
        "1 天 2 时"
    );

    app.set_stats_range("30d".into());
    render_stats(&app, &s);
    assert_eq!(app.get_power_total(), "52.2 W");
    assert_eq!(app.get_energy_brief(), "能耗 1.25 kWh");
    assert!(app.get_automatic().contains("4 天"));
    assert!(app.get_power_eco_note().contains("23.0 W"));

    app.set_stats_range("today".into());
    render_stats(&app, &s);
    assert_eq!(app.get_energy_brief(), "能耗 47.7 Wh");

    // Cross-day short_time is preserved on recent_activity and full time on activity/matches.
    assert_eq!(
        app.get_recent_activity().row_data(0).unwrap().short_time,
        "12-18 08:30"
    );
    assert_eq!(
        app.get_activity().row_data(0).unwrap().time,
        "12-18 08:30:30"
    );
    app.set_query("12-18".into());
    filter_activity(&app);
    assert_eq!(app.get_matches().row_count(), 1);
    app.set_query("".into());
    filter_activity(&app);

    s["pending"] = json!("0.1.1+5");
    s["update_state"] = json!("ready");
    render(&app, &s, false, &mut samples);
    assert_eq!(app.get_pending(), "v0.1.1+5");
    assert_eq!(app.get_update_state(), "ready");
    app.set_page(3);
    app.set_tab(2);
    assert_eq!(paint(&win).width(), 1024);
    s.as_object_mut().unwrap().remove("pending");
    s["update_state"] = json!("up_to_date");
    render(&app, &s, false, &mut samples);
    assert_eq!(app.get_pending(), "");
    assert_eq!(app.get_update_state(), "up_to_date");
    for (w, h, light) in [(1024, 700, true), (1024, 700, false), (945, 670, true)] {
        win.set_size(PhysicalSize::new(w, h));
        app.set_light(light);
        for (page, tab, _label) in [
            (0, 0, "overview"),
            (1, 0, "process"),
            (2, 0, "rules"),
            (3, 0, "settings"),
            (3, 1, "mcp"),
            (3, 2, "update"),
            (3, 3, "about"),
            (5, 0, "history"),
            (6, 0, "power"),
        ] {
            app.set_page(page);
            app.set_tab(tab);
            let image = paint(&win);
            assert_eq!(image.width(), w);
            #[cfg(feature = "qa")]
            snapshot(
                &win,
                &format!("{}-{w}-{_label}", if light { "light" } else { "dark" }),
            );
        }
    }
    app.set_query("22712".into());
    filter_activity(&app);
    assert_eq!(app.get_matches().row_count(), 2);
    app.set_query("RuStC".into());
    filter_activity(&app);
    assert_eq!(app.get_matches().row_count(), 1);
    app.set_query("不存在".into());
    filter_activity(&app);
    assert_eq!(app.get_matches().row_count(), 0);
    app.set_query("".into());
    app.set_filter("Codex".into());
    update_list(&app, &s);
    assert_eq!(app.get_rows().row_count(), 5);
    app.set_only_workers(true);
    update_list(&app, &s);
    assert_eq!(app.get_rows().row_count(), 2);
    app.set_only_workers(false);
    app.set_filter("".into());
    app.set_selection("2516".into());
    app.set_selected_born("1".into());
    render(&app, &s, false, &mut samples);
    assert_eq!(app.get_selection(), "2516");
    s["agent_rows"][0]["born"] = json!(2);
    render(&app, &s, false, &mut samples);
    assert!(
        app.get_selection().is_empty(),
        "PID reused by a different process"
    );
    let mut no_sensor = fixture();
    no_sensor["power_stats"] = json!({"available": false});
    render(&app, &no_sensor, false, &mut samples);
    assert!(!app.get_power_available());
    assert_eq!(app.get_power_total(), "--");
    assert_eq!(app.get_power_hint(), "未检测到传感器");
    assert_eq!(app.get_energy_brief(), "");
    assert_eq!(app.get_power_sensors(), "未检测到功耗传感器");
}
fn click(win: &MinimalSoftwareWindow, x: usize, y: usize) {
    pointer(win, x, y);
    let button = platform::PointerEventButton::Left;
    let position = LogicalPosition::new(x as f32, y as f32);
    win.dispatch_event(WindowEvent::PointerPressed { position, button });
    win.dispatch_event(WindowEvent::PointerReleased { position, button });
    paint(win);
}

#[test]
fn navigation_and_live_history() {
    let (win, app) = screen();
    let mut samples = [0.; 16];
    let mut s = fixture();
    render(&app, &s, true, &mut samples);
    paint(&win);

    // Check both the overview and full table. New entries must not reset hover.
    for (page, x, y) in [(0, 860, 445), (5, 319, 197)] {
        assert_eq!(app.get_page(), page);
        pointer(&win, 0, 0);
        let sample = || paint(&win).as_slice()[y * 1024 + x];
        let normal = sample();
        pointer(&win, x, y);
        let hover = sample();
        assert_ne!(hover, normal, "history hitbox on page {page}");
        if page == 0 {
            let frame = paint(&win);
            let height = (420..480)
                .filter(|row| frame.as_slice()[row * 1024 + x] == hover)
                .count();
            assert_eq!(height, 34, "overview history row height");
        }
        let events = s["events"].as_array_mut().unwrap();
        events.insert(0,json!({"time":"08:31:25","kind":"电源","title":"恢复原计划","detail":"使用原有电源设置"}));
        render(&app, &s, false, &mut samples);
        assert_eq!(sample(), hover, "history lost hover on page {page}");
        if page == 0 {
            click(&win, 960, 392);
        }
    }
    app.set_query("22712".into());
    filter_activity(&app);
    paint(&win);
    click(&win, 966, 106);
    assert!(app.get_query().is_empty());
    filter_activity(&app);
    let before = paint(&win);
    win.dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(510., 250.),
        delta_x: 0.,
        delta_y: -380.,
    });
    pointer(&win, 0, 0);
    let scrolled = paint(&win);
    let timestamps = |img: &SharedPixelBuffer<Rgb8Pixel>| {
        (184..615)
            .flat_map(|y| {
                img.as_slice()[1024 * y + 235..1024 * y + 300]
                    .iter()
                    .copied()
            })
            .collect::<Vec<_>>()
    };
    assert_ne!(
        timestamps(&before),
        timestamps(&scrolled),
        "history scroll did not move"
    );
    render(&app, &s, false, &mut samples);
    assert_eq!(
        timestamps(&paint(&win)),
        timestamps(&scrolled),
        "refresh lost scroll position"
    );
    #[cfg(feature = "qa")]
    snapshot(&win, "history-wrapped");
    click(&win, 257, 107);
    assert_eq!(app.get_page(), 0);
    click(&win, 600, 392);
    assert_eq!(app.get_page(), 1);
    click(&win, 76, 254);
    assert_eq!(app.get_page(), 3);
    click(&win, 510, 91);
    assert_eq!(app.get_tab(), 3);
    click(&win, 558, 336);
    assert_eq!(app.get_tab(), 2);
    app.set_page(0);
    paint(&win);
    click(&win, 700, 295);
    assert_eq!(app.get_page(), 6);
    click(&win, 250, 93);
    assert_eq!(app.get_page(), 0);
}
#[test]
fn scaled_scrolled_process_list() {
    let (win, app) = screen();
    let mut samples = [0.; 16];
    let mut s = fixture();
    s["agent_rows"] = Value::Array(
        (0..600)
            .map(|id| {
                json!({
                    "pid": 1000 + id, "root": 1000, "name": "node.exe", "agent":"Codex",
                    "cpu":0.0, "eligible":true, "depth":1, "parent":1000, "born":id+1
                })
            })
            .collect(),
    );
    render(&app, &s, true, &mut samples);
    for scale_factor in [1.25, 1.5] {
        app.set_page(0);
        win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        win.set_size(PhysicalSize::new(
            (1024. * scale_factor) as u32,
            (700. * scale_factor) as u32,
        ));
        app.set_page(1);
        pointer(&win, 0, 0);
        paint(&win);
        win.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(425., 350.),
            delta_x: 0.,
            delta_y: -4500.,
        });
        pointer(&win, 0, 0);
        let sample = || {
            let frame = paint(&win);
            let x = (425. * scale_factor) as usize;
            let y = (370. * scale_factor) as usize;
            frame.as_slice()[frame.width() as usize * y + x]
        };
        let plain = sample();
        pointer(&win, 425, 370);
        let hover = sample();
        assert_ne!(plain, hover, "hover at scale {scale_factor}");
        for frame in 1..=12 {
            for worker in s["agent_rows"].as_array_mut().unwrap() {
                worker["cpu"] = json!(f64::from(frame) / 10.);
            }
            render(&app, &s, false, &mut samples);
            assert_eq!(
                sample(),
                hover,
                "lost highlight after scroll at scale {scale_factor}"
            );
        }
        click(&win, 425, 370);
        assert!(
            app.get_selection().parse::<i32>().unwrap() > 1010,
            "list scrolled back to the top"
        );
        app.set_selection("".into());
    }
}
