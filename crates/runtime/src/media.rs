//! Lazy SMTC playback query for videos playing in a browser or media window.
//! Never read titles, URLs or metadata. Do not block the scheduler on a WinRT broker.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::*},
};
use std::time::{Duration, Instant};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Sessions,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackState,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
#[derive(Default)]
pub struct Playback {
    last: Option<Instant>,
    worker: Arc<AtomicBool>,
    playing: Arc<AtomicBool>,
}
impl Playback {
    pub fn playing(&mut self) -> bool {
        if self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(15))
            && !self.worker.swap(true, AcqRel)
        {
            self.last = Some(Instant::now());
            let worker = self.worker.clone();
            let result = self.playing.clone();
            std::thread::spawn(move || {
                let mut active = false;
                if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok() {
                    active = Sessions::RequestAsync()
                        .and_then(|a| a.join())
                        .and_then(|m| m.GetCurrentSession())
                        .and_then(|s| s.GetPlaybackInfo())
                        .and_then(|p| p.PlaybackStatus())
                        .is_ok_and(|s| s == PlaybackState::Playing);
                    unsafe { RoUninitialize() };
                }
                result.store(active, Release);
                worker.store(false, Release);
            });
        }
        self.playing.load(Acquire)
    }
}
