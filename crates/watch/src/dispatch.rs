use std::sync::mpsc::{SyncSender, TrySendError};

use crate::Event;

/// Non-blocking dispatcher from the ETW `ProcessTrace` callback thread to the caller's
/// bounded `SyncSender<Event>`.
///
/// Guarantees:
/// - Never blocks `ProcessTrace`, avoiding kernel buffer stalls and `Drop` deadlocks.
/// - On channel saturation (`TrySendError::Full`), coalesces dropped notifications into a
///   pending `Event::Lost` that is flushed before any subsequent `Start`/`Exit` event (and
///   opportunistically on buffer callbacks).
/// - On receiver disconnect (`TrySendError::Disconnected`), records disconnection so the
///   ETW consumer loop can wind down promptly.
pub(crate) struct EventDispatcher {
    tx: SyncSender<Event>,
    pending_lost: bool,
    disconnected: bool,
    last_events_lost: u32,
    last_buffers_lost: u32,
}

impl EventDispatcher {
    pub(crate) fn new(tx: SyncSender<Event>) -> Self {
        Self {
            tx,
            pending_lost: false,
            disconnected: false,
            last_events_lost: 0,
            last_buffers_lost: 0,
        }
    }

    #[inline]
    pub(crate) fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    /// Attempts to deliver a coalesced `Event::Lost` if one is pending.
    ///
    /// Returns `true` if no `Lost` remains pending (or none was pending), and `false` if the
    /// channel is still full or disconnected.
    pub(crate) fn flush_pending_lost(&mut self) -> bool {
        if self.disconnected {
            return false;
        }
        if !self.pending_lost {
            return true;
        }
        match self.tx.try_send(Event::Lost) {
            Ok(()) => {
                self.pending_lost = false;
                true
            }
            Err(TrySendError::Full(_)) => false,
            Err(TrySendError::Disconnected(_)) => {
                self.disconnected = true;
                self.pending_lost = false;
                false
            }
        }
    }

    /// Attempts to dispatch an event without blocking.
    ///
    /// Returns `true` while the receiver is still connected, or `false` once disconnected.
    pub(crate) fn send(&mut self, event: Event) -> bool {
        if self.disconnected {
            return false;
        }

        if matches!(event, Event::Lost) {
            self.pending_lost = true;
            let _ = self.flush_pending_lost();
            return !self.disconnected;
        }

        if self.pending_lost && !self.flush_pending_lost() {
            // Still full (or now disconnected). If full, this event is also dropped,
            // which remains accurately represented by `pending_lost == true`.
            return !self.disconnected;
        }

        match self.tx.try_send(event) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.pending_lost = true;
                true
            }
            Err(TrySendError::Disconnected(_)) => {
                self.disconnected = true;
                false
            }
        }
    }

    /// Processes cumulative ETW kernel loss counters reported to `BufferCallback` and
    /// opportunistically flushes any pending `Event::Lost`.
    ///
    /// Returns `true` while the receiver is still connected, or `false` once disconnected.
    pub(crate) fn on_buffer_callback(&mut self, events_lost: u32, buffers_lost: u32) -> bool {
        if self.disconnected {
            return false;
        }

        let kernel_lost =
            events_lost > self.last_events_lost || buffers_lost > self.last_buffers_lost;
        if events_lost > self.last_events_lost {
            self.last_events_lost = events_lost;
        }
        if buffers_lost > self.last_buffers_lost {
            self.last_buffers_lost = buffers_lost;
        }

        if kernel_lost {
            self.pending_lost = true;
        }

        if self.pending_lost {
            let _ = self.flush_pending_lost();
        }

        !self.disconnected
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn delivers_events_in_order_when_channel_has_space() {
        let (tx, rx) = mpsc::sync_channel(8);
        let mut disp = EventDispatcher::new(tx);

        assert!(disp.send(Event::Start { pid: 10, parent: 4 }));
        assert!(disp.send(Event::Exit { pid: 10 }));

        assert_eq!(rx.try_recv().unwrap(), Event::Start { pid: 10, parent: 4 });
        assert_eq!(rx.try_recv().unwrap(), Event::Exit { pid: 10 });
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn coalesces_overflow_and_delivers_lost_before_next_event() {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut disp = EventDispatcher::new(tx);

        // Fill capacity (2)
        assert!(disp.send(Event::Start { pid: 1, parent: 0 }));
        assert!(disp.send(Event::Start { pid: 2, parent: 0 }));

        // Overflow several events -> never blocks, marks pending_lost
        assert!(disp.send(Event::Start { pid: 3, parent: 0 }));
        assert!(disp.send(Event::Exit { pid: 3 }));
        assert!(disp.send(Event::Start { pid: 4, parent: 0 }));

        // Consumer drains the 2 initial events
        assert_eq!(rx.try_recv().unwrap(), Event::Start { pid: 1, parent: 0 });
        assert_eq!(rx.try_recv().unwrap(), Event::Start { pid: 2, parent: 0 });

        // Next event flushes a single coalesced Lost first, then delivers the new event
        assert!(disp.send(Event::Exit { pid: 2 }));
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);
        assert_eq!(rx.try_recv().unwrap(), Event::Exit { pid: 2 });
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn buffer_callback_flushes_pending_lost_and_detects_kernel_loss() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut disp = EventDispatcher::new(tx);

        assert!(disp.send(Event::Start { pid: 1, parent: 0 }));
        assert!(disp.send(Event::Start { pid: 2, parent: 0 })); // dropped -> pending_lost

        // Drain 1 slot, then buffer callback flushes pending Lost even with 0 kernel losses
        assert_eq!(rx.try_recv().unwrap(), Event::Start { pid: 1, parent: 0 });
        assert!(disp.on_buffer_callback(0, 0));
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);

        // Kernel reports buffers_lost increment -> emits Lost once
        assert!(disp.on_buffer_callback(0, 2));
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);

        // Same cumulative value does NOT re-emit Lost
        assert!(disp.on_buffer_callback(0, 2));
        assert!(rx.try_recv().is_err());

        // Higher events_lost increment -> emits Lost again
        assert!(disp.on_buffer_callback(5, 2));
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);
    }

    #[test]
    fn handles_full_channel_with_only_one_slot_on_lost_flush() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut disp = EventDispatcher::new(tx);

        assert!(disp.send(Event::Start { pid: 1, parent: 0 }));
        assert!(disp.send(Event::Start { pid: 2, parent: 0 })); // dropped -> pending_lost

        // Free 1 slot
        assert_eq!(rx.try_recv().unwrap(), Event::Start { pid: 1, parent: 0 });

        // Sending pid 3 flushes Lost into the single slot, then pid 3 overflows -> pending_lost again
        assert!(disp.send(Event::Start { pid: 3, parent: 0 }));
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);

        // Buffer callback delivers the second pending Lost because pid 3 was dropped
        assert!(disp.on_buffer_callback(0, 0));
        assert_eq!(rx.try_recv().unwrap(), Event::Lost);
    }

    #[test]
    fn marks_disconnected_when_receiver_dropped() {
        let (tx, rx) = mpsc::sync_channel(4);
        let mut disp = EventDispatcher::new(tx);
        drop(rx);

        assert!(!disp.is_disconnected());
        assert!(!disp.send(Event::Start { pid: 99, parent: 1 }));
        assert!(disp.is_disconnected());
        assert!(!disp.on_buffer_callback(1, 1));
    }
}
