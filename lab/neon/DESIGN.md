# Candidate B (`lab/neon/engine.rs`) — Design Notes

## Overview

`Engine` is a zero-dependency (`std`-only) Windows 11 process ancestry and agent-root attribution tracker designed for QuietShift's out-of-order live ETW + initial snapshot event stream.

It combines:
- **Contiguous slab allocation** (`Vec<Slot>` with 4-byte `Option<NonZeroU32>` `NodeId` handles and a free list), avoiding per-node heap allocations.
- **Intrusive doubly-linked lists** for parent-child trees, per-`ppid` pending orphan queues, and the FIFO exited-tombstone eviction queue — giving **O(1)** attach/detach/unlink even when a single parent spawns tens of thousands of short-lived children.
- **Eager owner propagation** so `owner(pid, born)` is a single **O(1)** hash lookup with zero tree traversal on the query hot path, and live descendants automatically retain attribution after parents or roots exit.
- **Per-PID temporal history** (`PidHistory::One` inline for the common 1-instance case; sorted `VecDeque<(u64, NodeId)>` on PID reuse) to disambiguate parent lookups by creation timestamp (`max born <= child.born`).
- **Bounded tombstone retention + slab compaction** (`MAX_TOMBSTONES = 1024`, `COMPACT_MIN_SLAB = 4096`) to bound both logical entry count (`len()`) and physical heap allocations across sequential and burst churn.

## Key Invariants & Edge-Case Handling

1. **Process Identity & PID Reuse (`(pid, born)`)**
   - Every process instance is uniquely keyed by `(pid, born)`.
   - Parent resolution selects the entry in `by_pid[ppid]` with the largest `born <= wait_born`.
   - Because Windows cannot assign the same PID to two simultaneously live processes, inserting any `(pid, new_born)` (via `start` or `exit`) implicitly marks older live instances `(pid, old_born < new_born)` as exited. Conversely, an out-of-order `start` with `born < existing_born` is inserted directly as an exited tombstone so it cannot leak as a zombie live process while still resolving late children born in its window.

2. **Out-of-Order Events & Reparenting**
   - **Child before parent**: Unresolved children wait in `pending[wait_ppid]`. When an ancestor arrives at index `0` of `by_pid[pid]`, it adopts all waiting children with `wait_born >= born` and iteratively propagates its `owner`.
   - **Intermediate reused parent arriving late**: If a child tentatively attached to an older PID instance `A`, and a newer instance `B` (`A.born < B.born <= child.wait_born`) arrives later via `start` or `exit`, `adopt_children` inspects predecessor `A`'s children and reparents any child with `wait_born >= B.born` from `A` to `B`, updating its entire subtree (clearing false attribution if `B` is unrelated).
   - **Exit before start**: Creates an unstarted exited tombstone (`started = false, exited = true`) in `by_pid` and `index`. If a delayed snapshot `start` arrives later, the process remains exited (`owner == None`, no resurrection), while its `ppid` and `root` are filled in and propagated to any live children.
   - **Duplicate events**: Duplicate `exit` is a no-op. Duplicate `start` upgrades `explicit_root` monotonically (`None -> Some(r)`, or `Some(r1) -> Some(r2)`) and never lets an unclassified `None` duplicate clobber an existing `Some(r)`. If `ppid` was initially `0` and a duplicate provides a non-zero `ppid`, parent linkage is upgraded.

3. **Nested Roots**
   - Any node with `explicit_root = Some(r)` sets `owner = Some(r)`, does not attach to its parent, and halts downward owner propagation from outer ancestors. Subtrees beneath a nested root inherit `Some(r)` until another nested root is encountered.

4. **Attribution After Parent Exit & Tombstone Eviction**
   - `owner` is materialized eagerly on every node. When an attributed parent exits and is eventually evicted from the tombstone window, its children keep their materialized `owner` and pass it on to future descendants.
   - If an *unresolved* exited intermediate parent (`owner == None`) is evicted while it still has live descendants, `evict_tombstone` path-compresses those children directly up to the highest remaining ancestor (or `pending[wait_ppid]`), preserving the exact `(wait_ppid, wait_born)` bound so late root arrival still resolves the live leaves without O(N²) re-parenting cascades.

5. **Shadowing Safety on Eviction**
   - When `exited_count > MAX_TOMBSTONES`, eviction checks the oldest entry in the FIFO exit list (`exit_head`), then evicts `by_pid[pid].first()` (the oldest `born` for that PID) first. This guarantees a newer non-agent tombstone is never evicted while leaving an older exited agent tombstone exposed beneath it.

6. **Cycle & Malformed-Input Safety**
   - `ppid == pid` is not linked as a parent.
   - `would_create_cycle` enforces `parent.born <= child.born` (O(1) fast path when `parent.born < child.born`; bounded ancestor walk only across equal-timestamp chains), preventing cycles on adversarial synthetic timestamps.
   - Owner propagation is strictly iterative (`Vec` workstack), avoiding stack overflow on deep chains.

## Complexity

| Operation | Complexity |
|---|---|
| `owner(pid, born)` | **O(1)** (1 hash lookup + 1 slab read) |
| `len()` | **O(1)** |
| `start(...)` | **O(1)** amortized in-order; **O(log k + subtree)** when out-of-order parent resolves/reparents a waiting subtree (`k` = concurrent retained instances of one PID) |
| `exit(...)` | **O(1)** amortized (plus O(1) per evicted tombstone; amortized O(1) compaction after large bursts) |
| Space | **O(live_processes + min(exits, MAX_TOMBSTONES))** with automatic slab & map compaction after burst churn |

## Tradeoffs & Limitations

- **Fixed tombstone window (`MAX_TOMBSTONES = 1024`)**: Bounds retained memory tightly (~100 KB for tombstones) and comfortably covers real Windows 11 snapshot + ETW merge windows. However, if a parent exits and more than `1024` *other* exits occur before that parent's child `start` event arrives (or before an exit-before-start process's duplicate `start` arrives), the tombstone will have been evicted: a late child of an evicted exited parent will receive `None`, and an extremely delayed snapshot `start` arriving >1024 exits after its `exit` could be treated as a new live process.
- **`len()` semantics**: `len()` returns total retained entries (`live + tombstones`, bounded by `live + 1024`), honestly exposing retained table footprint for churn bounding rather than hiding tombstones behind a live-only count.
- **Unobserved PID reuse**: If an agent process exits and an unrelated process reuses its PID *without* delivering either `start` or `exit` for the unrelated process, and the agent's tombstone is still within the 1024-entry window, a child of that completely unobserved process will match the older agent tombstone (`born <= child.born`). Once either `start` or `exit` for the reusing process arrives, attribution is immediately corrected.
- **Equal-timestamp PID reuse**: Windows `FILETIME` has 100 ns precision, so a reused PID always has `new_born > old_child.born`. If a coarse synthetic clock assigns the exact same `born` to both a child of `P_old` and a reused `P_new`, `max(born <= child.born)` prefers `P_new` (the more recent instance).
- **Root reclassification vs. parent fallback**: Once a process is explicitly classified with `root = Some(r)`, subsequent `root = None` duplicates preserve `Some(r)` by design (for snapshot/ETW overlap); the API has no explicit "unclassify" operation.
