use std::sync::mpsc;
use std::time::{Duration, Instant};

use qs_watch::{Event, Subscription, subscribe};

#[test]
fn public_api_signature_and_traits() {
    fn assert_send<T: Send>() {}
    fn assert_debug<T: std::fmt::Debug>() {}
    fn assert_event_traits<T: Copy + Clone + Eq + std::fmt::Debug>() {}

    assert_send::<Subscription>();
    assert_debug::<Subscription>();
    assert_event_traits::<Event>();

    let _fn_ptr: fn(mpsc::SyncSender<Event>) -> Result<Subscription, String> = subscribe;

    let start = Event::Start {
        pid: 123,
        parent: 4,
    };
    let exit = Event::Exit { pid: 123 };
    let lost = Event::Lost;
    assert_ne!(start, exit);
    assert_ne!(exit, lost);
}

#[test]
fn subscribe_live_or_clean_access_denied() {
    let (tx, rx) = mpsc::sync_channel(512);
    match subscribe(tx) {
        Err(err) => {
            // Standard non-elevated Windows users without Performance Log Users rights
            // should receive a clear startup error so the caller can fall back to snapshots.
            assert!(!err.is_empty(), "error string must be informative");
            eprintln!("qs-watch live ETW skipped (expected when unprivileged): {err}");
        }
        Ok(sub) => {
            // When authorized, verify real-time process start & exit delivery and clean Drop.
            let my_pid = std::process::id();
            let mut child = std::process::Command::new("cmd.exe")
                .args(["/C", "exit", "0"])
                .spawn()
                .expect("spawn short-lived cmd.exe child");
            let child_pid = child.id();
            let status = child.wait().expect("wait for child");
            assert!(status.success());

            let deadline = Instant::now() + Duration::from_secs(5);
            let mut saw_start = false;
            let mut saw_exit = false;

            while Instant::now() < deadline && !(saw_start && saw_exit) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(remaining) {
                    Ok(Event::Start { pid, parent }) if pid == child_pid => {
                        assert_eq!(parent, my_pid);
                        saw_start = true;
                    }
                    Ok(Event::Exit { pid }) if pid == child_pid => {
                        saw_exit = true;
                    }
                    Ok(_) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        panic!(
                            "ETW channel disconnected unexpectedly while Subscription was alive"
                        );
                    }
                }
            }

            assert!(saw_start, "expected Event::Start for child pid {child_pid}");
            assert!(saw_exit, "expected Event::Exit for child pid {child_pid}");

            // Verify Drop stops the ETW session and joins cleanly without hanging.
            let drop_start = Instant::now();
            drop(sub);
            assert!(
                drop_start.elapsed() < Duration::from_secs(5),
                "Subscription::drop took too long"
            );

            // After drop, the background thread has exited and dropped its SyncSender.
            loop {
                match rx.try_recv() {
                    Ok(_) => continue,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {
                        panic!("sender should be disconnected after Subscription::drop");
                    }
                }
            }
        }
    }
}

#[test]
fn drop_does_not_deadlock_if_receiver_is_dropped_first() {
    let (tx, rx) = mpsc::sync_channel(1);
    if let Ok(sub) = subscribe(tx) {
        drop(rx);
        let drop_start = Instant::now();
        drop(sub);
        assert!(
            drop_start.elapsed() < Duration::from_secs(5),
            "Subscription::drop stalled after receiver disconnect"
        );
    }
}
