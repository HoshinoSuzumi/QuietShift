# `qs-watch`

Low-overhead real-time Windows 11 process start/exit event source backed by ETW (`Microsoft-Windows-Kernel-Process`).

## Public API

```rust
pub enum Event {
    Start { pid: u32, parent: u32 },
    Exit { pid: u32 },
    Lost,
}

pub struct Subscription { /* stops session & joins consumer thread on Drop */ }

pub fn subscribe(tx: std::sync::mpsc::SyncSender<Event>) -> Result<Subscription, String>;
```

## Usage Pattern

1. Create a bounded channel with enough capacity for brief spawn bursts (e.g., `std::sync::mpsc::sync_channel(512)`).
2. Call `qs_watch::subscribe(tx)`.
   - On `Err(msg)` (for example `ERROR_ACCESS_DENIED (5)` for a standard user not in `Administrators` or `Performance Log Users`), fall back to periodic process snapshots. `qs-watch` never elevates privileges or alters system configuration.
   - On `Ok(sub)`, take your initial process snapshot **after** `subscribe` returns so no process births are missed between the snapshot and stream activation.
3. For each `Event`:
   - `Event::Start { pid, parent }`: open a target handle and confirm identity/birth time separately (PIDs can be reused before delivery).
   - `Event::Exit { pid }`: remove or verify exit of the tracked PID.
   - `Event::Lost`: kernel buffers or the bounded channel overflowed (or the session ended externally); reconcile state with a fresh snapshot.
4. Keep `sub` alive for as long as events are needed. Dropping `sub` disables the provider, stops the dedicated ETW session, closes the consumer handle, and joins the consumer thread.

## Design Notes

- **Dedicated session:** Each subscription starts a uniquely named real-time session (`qs-watch-<pid>-<seq>-<rand>`) with a unique session GUID and never touches sessions owned by other processes.
- **Minimal overhead:** Configured with `EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING`, `16 KB` buffers, `2..=8` buffers (32–128 KB total, no disk log file), `1 s` flush timer, `WINEVENT_KEYWORD_PROCESS` (`0x10`), and kernel-side Event ID filtering for Event IDs `1` (`ProcessStart`) and `2` (`ProcessStop`).
- **Privacy:** `EnableProperty = 0`; only the numeric `ProcessID` and `ParentProcessID` fields are read from event payloads. Image paths, SIDs, package IDs, and command lines are never read or retained.
- **Non-blocking delivery:** Callbacks use `SyncSender::try_send`; channel saturation coalesces into a single pending `Event::Lost` delivered before subsequent events so `ProcessTrace` never stalls or deadlocks `Drop`.
