//! Low-overhead real-time Windows 11 ETW process start/exit source (`qs-watch`).
//!
//! Subscribes to `Microsoft-Windows-Kernel-Process` (`WINEVENT_KEYWORD_PROCESS`, filtered
//! to `ProcessStart` / `ProcessStop`) using a dedicated, uniquely named real-time ETW
//! session with minimal buffering (`16 KB` buffers, `2..=8` buffers, no per-processor
//! buffer multiplication, no disk file).
//!
//! # Guarantees
//! - **Least privilege / no elevation:** Never elevates privileges, modifies system
//!   configuration, or touches any tracing session it did not create. Returns `Err(String)`
//!   on startup when denied (e.g. `ERROR_ACCESS_DENIED (5)`) so the caller can fall back
//!   to periodic process snapshots.
//! - **No sensitive fields retained:** Only numeric `pid` and `parent` IDs are extracted
//!   from ETW records; image paths, SIDs, package IDs, and command lines are never read
//!   or stored.
//! - **Non-blocking delivery:** Events are sent via `SyncSender::try_send`. If the channel
//!   fills or ETW reports dropped kernel buffers/events, a coalesced [`Event::Lost`] is
//!   delivered so the caller can reconcile with a fresh snapshot.
//! - **Reliable cleanup on drop:** Dropping [`Subscription`] signals the consumer, disables
//!   the provider, stops the dedicated ETW session, and joins the background thread.
//!
//! # Example
//! ```no_run
//! use std::sync::mpsc;
//! use qs_watch::{Event, subscribe};
//!
//! let (tx, rx) = mpsc::sync_channel(512);
//! match subscribe(tx) {
//!     Ok(_sub) => {
//!         // Take an initial process snapshot AFTER `subscribe` succeeds so no
//!         // births are missed between snapshot and stream start.
//!         for event in rx {
//!             match event {
//!                 Event::Start { pid, parent } => { /* open handle, verify identity/birth */ }
//!                 Event::Exit { pid } => { /* remove tracked process */ }
//!                 Event::Lost => { /* reconcile state with a fresh snapshot */ }
//!             }
//!         }
//!     }
//!     Err(reason) => {
//!         // Expected when unprivileged (not Admin / Performance Log Users):
//!         // fall back to snapshot polling.
//!         eprintln!("ETW unavailable ({reason}); using snapshot fallback");
//!     }
//! }
//! ```

mod dispatch;
#[cfg(windows)]
mod etw;
mod parse;

use std::sync::mpsc::SyncSender;

/// Process lifecycle notification emitted by the real-time ETW stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    /// A new process was created (`ProcessStart`).
    Start { pid: u32, parent: u32 },
    /// A process exited (`ProcessStop`).
    Exit { pid: u32 },
    /// One or more events were lost (kernel buffer loss, channel saturation, or
    /// unexpected session termination). Callers should reconcile via a fresh snapshot.
    Lost,
}

/// Active real-time ETW subscription.
///
/// Dropping this handle stops the dedicated tracing session, closes the consumer handle,
/// and joins the background consumer thread before returning.
#[derive(Debug)]
pub struct Subscription {
    #[cfg(windows)]
    _inner: etw::EtwSubscription,
    #[cfg(not(windows))]
    _private: (),
}

/// Starts a dedicated real-time ETW session for process start/exit events.
///
/// Use a bounded `SyncSender` with non-zero capacity (e.g., `256..=1024`) to absorb brief
/// spawn bursts without triggering [`Event::Lost`].
///
/// Returns `Err(String)` immediately on startup if ETW session creation or provider
/// enablement is denied or unavailable (for example, `ERROR_ACCESS_DENIED (5)` for a
/// standard user without `Performance Log Users` or Administrator rights), leaving no
/// tracing session behind so the caller can fall back to snapshots.
pub fn subscribe(tx: SyncSender<Event>) -> Result<Subscription, String> {
    #[cfg(windows)]
    {
        let inner = etw::subscribe(tx)?;
        Ok(Subscription { _inner: inner })
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
        Err("qs-watch real-time ETW process watching is only supported on Windows".to_string())
    }
}
