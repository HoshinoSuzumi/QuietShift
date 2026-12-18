//! Lazy SMTC playback query for videos playing in a browser or media window.
//! Never read titles, URLs or metadata. Do not block the scheduler on a WinRT broker.
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering::*},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Sessions,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackState,
};
use windows_sys::Win32::System::Com::{CO_MTA_USAGE_COOKIE, CoIncrementMTAUsage};

fn ensure_mta() -> bool {
    static MTA: OnceLock<bool> = OnceLock::new();
    *MTA.get_or_init(|| {
        let mut cookie: CO_MTA_USAGE_COOKIE = std::ptr::null_mut();
        // Pin the process MTA for its lifetime so windows-core's global FactoryCache
        // never retains a dangling activation factory pointer after RoUninitialize.
        unsafe { CoIncrementMTAUsage(&mut cookie) >= 0 }
    })
}

fn query_smtc_playing() -> bool {
    if !ensure_mta() {
        return false;
    }
    Sessions::RequestAsync()
        .and_then(|a| a.join())
        .and_then(|m| m.GetCurrentSession())
        .and_then(|s| s.GetPlaybackInfo())
        .and_then(|p| p.PlaybackStatus())
        .is_ok_and(|s| s == PlaybackState::Playing)
}

#[derive(Default)]
pub struct Playback {
    last: Option<Instant>,
    trigger: Option<SyncSender<()>>,
    playing: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Playback {
    fn ensure_worker(&mut self) -> &SyncSender<()> {
        if self.trigger.is_none() {
            let (tx, rx) = mpsc::sync_channel::<()>(1);
            let result = self.playing.clone();
            let handle = thread::spawn(move || {
                while rx.recv().is_ok() {
                    result.store(query_smtc_playing(), Release);
                }
            });
            self.trigger = Some(tx);
            self.worker = Some(handle);
        }
        self.trigger.as_ref().unwrap()
    }

    pub fn playing(&mut self) -> bool {
        if self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(15))
        {
            self.last = Some(Instant::now());
            let _ = self.ensure_worker().try_send(());
        }
        self.playing.load(Acquire)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        drop(self.trigger.take());
        if let Some(handle) = self.worker.take()
            && handle.is_finished()
        {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_queries_across_threads_preserve_mta() {
        assert!(ensure_mta());
        for _ in 0..6 {
            let _playing = thread::spawn(query_smtc_playing)
                .join()
                .expect("SMTC query thread must not crash");
        }
    }

    #[test]
    fn playback_lazy_worker_drops_cleanly() {
        let mut pb = Playback::default();
        let _ = pb.playing();
        thread::sleep(Duration::from_millis(80));
        let _ = pb.playing();
    }
}
