#[path = "engine.rs"]
mod engine;

use engine::Engine;
use std::collections::{BTreeMap, HashSet};

#[test]
fn multi_generation_ancestry_in_order() {
    let mut e = Engine::default();
    e.start(10, 100, 1, Some(10));
    e.start(20, 200, 10, None);
    e.start(30, 300, 20, None);
    e.start(40, 400, 30, None);
    e.start(50, 500, 40, None);

    for (pid, born) in [(10, 100), (20, 200), (30, 300), (40, 400), (50, 500)] {
        assert_eq!(e.owner(pid, born), Some(10));
    }
    assert_eq!(e.len(), 5);
}

#[test]
fn deep_chain_no_stack_overflow() {
    let mut e = Engine::default();
    let depth = 3_000u32;
    // Insert bottom-up so the final root triggers iterative propagation across 3000 levels.
    for i in (1..depth).rev() {
        e.start(1000 + i, 10_000 + i as u64, 1000 + i - 1, None);
    }
    assert_eq!(e.owner(1000 + depth - 1, 10_000 + (depth - 1) as u64), None);

    e.start(1000, 10_000, 1, Some(1000));
    assert_eq!(
        e.owner(1000 + depth - 1, 10_000 + (depth - 1) as u64),
        Some(1000)
    );
    assert_eq!(
        e.owner(1000 + depth / 2, 10_000 + (depth / 2) as u64),
        Some(1000)
    );
}

#[test]
fn nested_roots_in_order_and_out_of_order() {
    let mut e = Engine::default();
    // Outer root 10 -> child 15 -> nested root 20 -> child 30 -> grandchild 40
    // Deliver completely out of order.
    e.start(40, 400, 30, None);
    e.start(30, 300, 20, None);
    e.start(15, 150, 10, None);
    e.start(20, 200, 15, Some(20));
    assert_eq!(e.owner(20, 200), Some(20));
    assert_eq!(e.owner(30, 300), Some(20));
    assert_eq!(e.owner(40, 400), Some(20));
    assert_eq!(e.owner(15, 150), None);

    // Now outer root arrives: 15 gets Some(10), but nested root 20 and its subtree keep Some(20).
    e.start(10, 100, 1, Some(10));
    assert_eq!(e.owner(10, 100), Some(10));
    assert_eq!(e.owner(15, 150), Some(10));
    assert_eq!(e.owner(20, 200), Some(20));
    assert_eq!(e.owner(30, 300), Some(20));
    assert_eq!(e.owner(40, 400), Some(20));
}

#[test]
fn duplicate_start_enrichment_and_no_clobber() {
    let mut e = Engine::default();
    e.start(10, 100, 1, Some(10));
    e.start(20, 200, 10, None);
    e.start(30, 300, 20, None);
    e.start(40, 400, 30, Some(40)); // deeper nested root
    e.start(50, 500, 40, None);

    assert_eq!(e.owner(20, 200), Some(10));
    assert_eq!(e.owner(30, 300), Some(10));
    assert_eq!(e.owner(40, 400), Some(40));
    assert_eq!(e.owner(50, 500), Some(40));

    // Late classification arrives for 20 as nested root Some(20).
    e.start(20, 200, 10, Some(20));
    assert_eq!(e.owner(20, 200), Some(20));
    assert_eq!(e.owner(30, 300), Some(20));
    // Deeper nested root 40 and its child 50 must remain Some(40)!
    assert_eq!(e.owner(40, 400), Some(40));
    assert_eq!(e.owner(50, 500), Some(40));

    // Duplicate unclassified snapshot event for 20 must NOT clobber Some(20).
    e.start(20, 200, 10, None);
    assert_eq!(e.owner(20, 200), Some(20));
    assert_eq!(e.owner(30, 300), Some(20));
    assert_eq!(e.len(), 5);
}

#[test]
fn duplicate_start_upgrades_unknown_ppid_zero() {
    let mut e = Engine::default();
    e.start(10, 100, 1, Some(10));
    e.start(20, 200, 0, None); // initial event missing ppid
    e.start(30, 300, 20, None);
    assert_eq!(e.owner(20, 200), None);
    assert_eq!(e.owner(30, 300), None);

    // Enriched start provides real ppid = 10.
    e.start(20, 200, 10, None);
    assert_eq!(e.owner(20, 200), Some(10));
    assert_eq!(e.owner(30, 300), Some(10));
}

#[test]
fn keep_attribution_after_parent_and_root_exit() {
    let mut e = Engine::default();
    e.start(10, 100, 1, Some(10));
    e.start(20, 200, 10, None);
    e.exit(10, 100);
    assert_eq!(e.owner(10, 100), None);
    assert_eq!(e.owner(20, 200), Some(10));

    // Child spawns grandchild after root exited.
    e.start(30, 300, 20, None);
    e.exit(20, 200);
    assert_eq!(e.owner(20, 200), None);
    assert_eq!(e.owner(30, 300), Some(10));

    // Even after heavy churn evicts both exited tombstones, grandchild keeps attribution
    // and passes it to new great-grandchild.
    for i in 0..5_000u64 {
        let pid = 10_000 + (i % 500) as u32;
        let born = 10_000 + i * 10;
        e.start(pid, born, 1, None);
        e.exit(pid, born);
    }
    assert_eq!(e.owner(30, 300), Some(10));
    e.start(40, 999_999, 30, None);
    assert_eq!(e.owner(40, 999_999), Some(10));
}

#[test]
fn parent_exits_before_child_start_arrives() {
    let mut e = Engine::default();
    // Short-lived wrapper (20) spawns (30) and exits before (30)'s start event arrives.
    e.start(10, 100, 1, Some(10));
    e.start(20, 200, 10, None);
    e.exit(20, 200);
    e.start(30, 250, 20, None);

    assert_eq!(e.owner(20, 200), None);
    assert_eq!(e.owner(30, 250), Some(10));
}

#[test]
fn exit_before_start_no_resurrection_and_still_bridges_ancestry() {
    let mut e = Engine::default();
    e.start(10, 100, 1, Some(10));
    // Exit for intermediate 20 arrives BEFORE start(20)!
    e.exit(20, 200);
    assert_eq!(e.owner(20, 200), None);

    // Live child 30 starts referencing 20.
    e.start(30, 300, 20, None);
    assert_eq!(e.owner(30, 300), None);

    // Delayed snapshot delivers start(20).
    e.start(20, 200, 10, None);
    // 20 MUST stay exited (not resurrected), while live child 30 resolves to Some(10)!
    assert_eq!(e.owner(20, 200), None);
    assert_eq!(e.owner(30, 300), Some(10));

    // Another duplicate start(20) still cannot resurrect 20.
    e.start(20, 200, 10, Some(20));
    assert_eq!(e.owner(20, 200), None);
    // But nested root enrichment on exited 20 propagates to live child 30!
    assert_eq!(e.owner(30, 300), Some(20));
}

#[test]
fn pid_reuse_unrelated_launch_and_late_exit() {
    let mut e = Engine::default();
    // Agent A on PID 100
    e.start(100, 1000, 1, Some(100));
    e.start(200, 1500, 100, None); // Child C1 of A
    assert_eq!(e.owner(200, 1500), Some(100));

    // Unrelated B reuses PID 100 at born=2000 BEFORE A's late exit arrives!
    e.start(100, 2000, 50, None);
    assert_eq!(e.owner(100, 1000), None); // A superseded
    assert_eq!(e.owner(100, 2000), None); // B is unrelated
    assert_eq!(e.owner(200, 1500), Some(100)); // C1 retains attribution

    // Child C2 of B must NOT inherit A!
    e.start(201, 2500, 100, None);
    assert_eq!(e.owner(201, 2500), None);

    // Late-arriving child C3 of A (born=1600 < 2000) still resolves to A!
    e.start(202, 1600, 100, None);
    assert_eq!(e.owner(202, 1600), Some(100));

    // Late exit of A arrives now: must be idempotent and must NOT disturb B!
    e.exit(100, 1000);
    // Start a new agent on PID 100 reused again, then send late exit of B:
    e.start(100, 3000, 1, Some(100));
    e.exit(100, 2000); // late exit of B must NOT remove (100, 3000)!
    assert_eq!(e.owner(100, 3000), Some(100));
    assert_eq!(e.owner(200, 1500), Some(100));
    assert_eq!(e.owner(202, 1600), Some(100));
    assert_eq!(e.owner(201, 2500), None);
}

#[test]
fn out_of_order_reused_parent_reparents_tentative_child() {
    let mut e = Engine::default();
    // Agent A on PID 100 starts and exits.
    e.start(100, 1000, 1, Some(100));
    e.exit(100, 1000);

    // Unrelated B (100, 2000) spawned C (200, 2500) -> G (300, 2600),
    // but C and G arrive BEFORE B!
    e.start(200, 2500, 100, None);
    e.start(300, 2600, 200, None);
    // Tentatively matched A (100, 1000) since B wasn't seen yet.
    assert_eq!(e.owner(200, 2500), Some(100));
    assert_eq!(e.owner(300, 2600), Some(100));

    // Now unrelated B (100, 2000) arrives! Must reparent C from A to B and clear C & G!
    e.start(100, 2000, 50, None);
    assert_eq!(e.owner(200, 2500), None);
    assert_eq!(e.owner(300, 2600), None);
}

#[test]
fn out_of_order_exit_of_reused_pid_clears_false_attribution() {
    let mut e = Engine::default();
    e.start(100, 1000, 1, Some(100));
    e.exit(100, 1000);

    // Child of unseen unrelated (100, 2000) tentatively matches A.
    e.start(200, 2500, 100, None);
    assert_eq!(e.owner(200, 2500), Some(100));

    // Even if only exit(100, 2000) arrives, it proves PID 100 was reused at 2000!
    e.exit(100, 2000);
    assert_eq!(e.owner(200, 2500), None);
}

#[test]
fn grandchild_reuses_exited_grandparent_pid() {
    let mut e = Engine::default();
    // (100, 1000) -> (200, 1100) -> (100, 1200)
    e.start(100, 1000, 1, Some(100));
    e.start(200, 1100, 100, None);
    e.exit(100, 1000);
    e.start(100, 1200, 200, None);

    assert_eq!(e.owner(100, 1000), None);
    assert_eq!(e.owner(200, 1100), Some(100));
    assert_eq!(e.owner(100, 1200), Some(100));

    // Out-of-order version of same PID reuse cycle!
    let mut e2 = Engine::default();
    e2.start(100, 1200, 200, None);
    e2.start(200, 1100, 100, None);
    e2.start(100, 1000, 1, Some(100));
    assert_eq!(e2.owner(100, 1000), None); // superseded by (100, 1200)
    assert_eq!(e2.owner(200, 1100), Some(100));
    assert_eq!(e2.owner(100, 1200), Some(100));
}

#[test]
fn path_compression_preserves_unresolved_chain_across_churn() {
    let mut e = Engine::default();
    // Chain: unseen root (10, 100) -> (20, 200) -> (30, 300) -> live (40, 400).
    // (20, 200) and (30, 300) exit BEFORE (10, 100) arrives, and heavy churn evicts them!
    e.start(20, 200, 10, None);
    e.start(30, 300, 20, None);
    e.start(40, 400, 30, None);
    e.exit(30, 300);
    e.exit(20, 200);

    for i in 0..3_000u64 {
        let pid = 50_000 + (i % 1000) as u32;
        let born = 10_000 + i * 10;
        e.start(pid, born, 1, None);
        e.exit(pid, born);
    }

    // Now root (10, 100) finally arrives! Path compression kept (40, 400) waiting on (10, <= 200).
    e.start(10, 100, 1, Some(10));
    assert_eq!(e.owner(40, 400), Some(10));
}

#[test]
fn unrelated_launches_self_parent_zero_pid_and_equal_timestamp_cycles() {
    let mut e = Engine::default();
    // PID 0 self-parent (Windows Idle) and System PID 4
    e.start(0, 0, 0, None);
    e.start(4, 0, 0, None);
    e.start(500, 100, 4, None);
    assert_eq!(e.owner(0, 0), None);
    assert_eq!(e.owner(4, 0), None);
    assert_eq!(e.owner(500, 100), None);

    // Synthetic equal-timestamp cycle must not hang or panic.
    e.start(10, 100, 20, None);
    e.start(20, 100, 10, None);
    assert_eq!(e.owner(10, 100), None);
    assert_eq!(e.owner(20, 100), None);

    // Self-parent with explicit root is allowed and attributed.
    e.start(77, 777, 77, Some(77));
    assert_eq!(e.owner(77, 777), Some(77));
    e.start(78, 778, 77, None);
    assert_eq!(e.owner(78, 778), Some(77));
}

#[test]
fn shadowing_safety_when_old_pid_exits_after_new_pid() {
    let mut e = Engine::default();
    // Agent A (100, 1000) and unrelated B (100, 2000).
    // B exits BEFORE A's late exit arrives; then churn tries to evict B before A!
    e.start(100, 1000, 1, Some(100));
    e.start(100, 2000, 50, None);
    e.exit(100, 2000);
    e.exit(100, 1000);

    // Push enough exits so one of {A, B} gets evicted.
    // Shadowing safety guarantees A (older) is evicted BEFORE B (newer),
    // so a child born >= 2000 can NEVER be misattributed to A!
    for i in 0..1_024u64 {
        let pid = 20_000 + i as u32;
        e.start(pid, 5_000 + i, 1, None);
        e.exit(pid, 5_000 + i);
    }

    e.start(999, 2500, 100, None);
    assert_eq!(e.owner(999, 2500), None);
}

#[test]
fn memory_bounded_under_heavy_churn_patterns() {
    // 1. Sequential churn under a single long-lived parent.
    let mut e = Engine::default();
    e.start(1, 1, 0, Some(1));
    for i in 0..50_000u64 {
        let pid = 1000 + (i % 5_000) as u32;
        let born = 100 + i * 2;
        e.start(pid, born, 1, None);
        assert_eq!(e.owner(pid, born), Some(1));
        e.exit(pid, born);
        assert_eq!(e.owner(pid, born), None);
    }
    assert!(e.len() <= 1 + 1024, "len was {}", e.len());
    assert_eq!(e.owner(1, 1), Some(1));

    // 2. Single-PID rapid reuse without exit calls (dropped exits).
    let mut e2 = Engine::default();
    for i in 0..50_000u64 {
        e2.start(4242, 100 + i, 1, None);
    }
    assert!(e2.len() <= 1 + 1024, "len was {}", e2.len());

    // 3. Orphan exit-only churn.
    let mut e3 = Engine::default();
    for i in 0..20_000u64 {
        e3.exit(1000 + (i % 10_000) as u32, 100 + i);
    }
    assert!(e3.len() <= 1024, "len was {}", e3.len());
}

// -----------------------------------------------------------------------------
// Randomized differential / oracle tests with scrambled event streams
// -----------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.range(i + 1);
            slice.swap(i, j);
        }
    }
}

#[derive(Clone, Debug)]
struct TruthProc {
    pid: u32,
    born: u64,
    ppid: u32,
    root: Option<u32>,
    exited: bool,
    true_owner: Option<u32>,
}

#[derive(Clone, Debug)]
enum Event {
    Start(u32, u64, u32, Option<u32>),
    Exit(u32, u64),
}

#[test]
fn randomized_out_of_order_differential_oracle() {
    // 200 independent deterministic random scenarios with heavy PID reuse, nested roots,
    // unrelated processes, exits, duplicates, equal parent/child timestamps, and arbitrary
    // event permutations (within tombstone window).
    for seed in 1..=200u64 {
        let mut rng = Rng(seed.wrapping_mul(0x517cc1b727220a95));
        let pid_pool = 12 + rng.range(25); // Small pool forces heavy PID reuse!
        let n_procs = 40 + rng.range(120);

        let mut procs: Vec<TruthProc> = Vec::with_capacity(n_procs);
        // Active PID -> index in `procs` (BTreeMap for 100% deterministic test generation)
        let mut live_by_pid: BTreeMap<u32, usize> = BTreeMap::new();
        let mut time: u64 = 1000;

        for _ in 0..n_procs {
            // Randomly exit some live processes first so PIDs can be reused.
            let live_pids: Vec<u32> = live_by_pid.keys().copied().collect();
            let mut did_exit = false;
            if !live_pids.is_empty() && rng.range(100) < 40 {
                let victim_pid = live_pids[rng.range(live_pids.len())];
                let idx = live_by_pid.remove(&victim_pid).unwrap();
                procs[idx].exited = true;
                did_exit = true;
            }

            // Pick a PID not currently live (if already live, exit it first).
            let pid = 100 + rng.range(pid_pool) as u32;
            if let Some(idx) = live_by_pid.remove(&pid) {
                procs[idx].exited = true;
                did_exit = true;
            }

            // Occasionally keep timestamp equal between a live parent and child,
            // but advance time whenever an exit occurred so a reused PID always has
            // strictly greater `born` than any child spawned by the previous holder.
            if did_exit || rng.range(10) > 0 {
                time += 1 + rng.range(5) as u64;
            }
            let born = time;

            // Choose a live parent (if any) or unrelated unknown ppid (1 or 9999).
            let live_list: Vec<usize> = live_by_pid.values().copied().collect();
            let (ppid, parent_owner) = if !live_list.is_empty() && rng.range(100) < 75 {
                let p_idx = live_list[rng.range(live_list.len())];
                // Ensure born >= parent.born (guaranteed by monotonic time) and pid != ppid.
                if procs[p_idx].pid != pid {
                    (procs[p_idx].pid, procs[p_idx].true_owner)
                } else {
                    (1, None)
                }
            } else {
                (1, None)
            };

            // Randomly classify as agent root (including nested roots!).
            let root = if rng.range(100) < 20 { Some(pid) } else { None };
            let true_owner = root.or(parent_owner);

            let idx = procs.len();
            procs.push(TruthProc {
                pid,
                born,
                ppid,
                root,
                exited: false,
                true_owner,
            });
            live_by_pid.insert(pid, idx);
        }

        // Exit ~30% more processes at the end.
        for p in &mut procs {
            if !p.exited && rng.range(100) < 30 {
                p.exited = true;
            }
        }

        // Build event stream with duplicates (including unclassified duplicate of roots).
        let mut events: Vec<Event> = Vec::new();
        for p in &procs {
            events.push(Event::Start(p.pid, p.born, p.ppid, p.root));
            if rng.range(100) < 25 {
                // Duplicate start (possibly with root=None simulating snapshot overlap).
                let dup_root = if rng.range(2) == 0 { p.root } else { None };
                events.push(Event::Start(p.pid, p.born, p.ppid, dup_root));
            }
            if p.exited {
                events.push(Event::Exit(p.pid, p.born));
                if rng.range(100) < 20 {
                    events.push(Event::Exit(p.pid, p.born));
                }
            }
        }

        // Completely scramble all events (tests child-before-parent, exit-before-start,
        // late exits, out-of-order PID reuse, duplicate enrichments all at once!).
        rng.shuffle(&mut events);

        let mut e = Engine::default();
        for ev in &events {
            match *ev {
                Event::Start(pid, born, ppid, root) => e.start(pid, born, ppid, root),
                Event::Exit(pid, born) => e.exit(pid, born),
            }
            e.check_invariants();
        }

        // Verify every single process matches the exact ground-truth oracle!
        let mut checked = HashSet::new();
        for p in &procs {
            assert!(checked.insert((p.pid, p.born)));
            let expected = if p.exited { None } else { p.true_owner };
            let actual = e.owner(p.pid, p.born);
            assert_eq!(
                actual, expected,
                "seed={seed} mismatch for proc ({}, born={}, ppid={}, root={:?}, exited={})",
                p.pid, p.born, p.ppid, p.root, p.exited
            );
        }
    }
}

#[test]
fn randomized_rolling_churn_with_evictions_and_invariants() {
    // Exercises tombstone eviction (> 1024 exits), shadowing safety, path compression,
    // and slab compaction under locally scrambled event streams with heavy PID reuse.
    let mut rng = Rng(0xfeed_face_cafe_beef);
    let pid_pool = 60usize;
    let total_procs = 3_500usize;

    let mut procs: Vec<TruthProc> = Vec::with_capacity(total_procs);
    let mut live_by_pid: BTreeMap<u32, usize> = BTreeMap::new();
    let mut time: u64 = 10_000;
    let mut stream: Vec<Event> = Vec::with_capacity(total_procs * 2);

    for _ in 0..total_procs {
        let live_pids: Vec<u32> = live_by_pid.keys().copied().collect();
        let mut did_exit = false;
        if live_pids.len() > 25 {
            let victim_pid = live_pids[rng.range(live_pids.len())];
            let idx = live_by_pid.remove(&victim_pid).unwrap();
            procs[idx].exited = true;
            stream.push(Event::Exit(procs[idx].pid, procs[idx].born));
            did_exit = true;
        }

        let pid = 200 + rng.range(pid_pool) as u32;
        if let Some(idx) = live_by_pid.remove(&pid) {
            procs[idx].exited = true;
            stream.push(Event::Exit(procs[idx].pid, procs[idx].born));
            did_exit = true;
        }

        if did_exit || rng.range(8) > 0 {
            time += 1 + rng.range(4) as u64;
        }
        let born = time;

        let live_list: Vec<usize> = live_by_pid.values().copied().collect();
        let (ppid, parent_owner) = if !live_list.is_empty() && rng.range(100) < 80 {
            let p_idx = live_list[rng.range(live_list.len())];
            (procs[p_idx].pid, procs[p_idx].true_owner)
        } else {
            (1, None)
        };

        let root = if rng.range(100) < 15 { Some(pid) } else { None };
        let true_owner = root.or(parent_owner);

        let idx = procs.len();
        procs.push(TruthProc {
            pid,
            born,
            ppid,
            root,
            exited: false,
            true_owner,
        });
        live_by_pid.insert(pid, idx);
        stream.push(Event::Start(pid, born, ppid, root));
        if rng.range(100) < 15 {
            stream.push(Event::Start(pid, born, ppid, None));
        }
    }

    // Locally scramble the event stream in sliding windows of 48 events
    // (simulates realistic ETW + snapshot out-of-order jitter over long churn).
    let win = 48;
    let mut i = 0;
    while i < stream.len() {
        let end = (i + win).min(stream.len());
        rng.shuffle(&mut stream[i..end]);
        i += win / 2;
    }

    let mut e = Engine::default();
    for (step, ev) in stream.iter().enumerate() {
        match *ev {
            Event::Start(pid, born, ppid, root) => e.start(pid, born, ppid, root),
            Event::Exit(pid, born) => e.exit(pid, born),
        }
        if step % 64 == 0 {
            e.check_invariants();
        }
    }
    e.check_invariants();

    assert!(e.len() <= live_by_pid.len() + 1024);
    for p in &procs {
        let expected = if p.exited { None } else { p.true_owner };
        assert_eq!(
            e.owner(p.pid, p.born),
            expected,
            "rolling churn mismatch for ({}, born={}, ppid={}, root={:?}, exited={})",
            p.pid,
            p.born,
            p.ppid,
            p.root,
            p.exited
        );
    }
}

#[test]
fn exit_at_blocks_stale_pid_reuse_after_death_while_keeping_real_children() {
    let mut e = Engine::default();
    // Simulate T3 Code root (36756) -> helper child (49900) exiting with dead_at=1050.
    e.start(36756, 900, 1, Some(36756));
    e.start(49900, 1000, 36756, None);
    e.exit_at(49900, 1000, 1050);
    e.check_invariants();

    // Real child started before dead_at still resolves to 36756.
    e.start(50001, 1040, 49900, None);
    assert_eq!(e.owner(50001, 1040), Some(36756));
    e.check_invariants();

    // Unrelated process (e.g. MoNotificationUx 50048) spawned hours later after PID 49900
    // was reused by a foreign/short-lived process must NOT inherit 36756!
    e.start(50048, 5000, 49900, None);
    assert_eq!(e.owner(50048, 5000), None);
    e.check_invariants();

    // Tightening dead_at also remains valid and keeps children born <= dead_at.
    e.exit_at(49900, 1000, 1045);
    assert_eq!(e.owner(50001, 1040), Some(36756));
    assert_eq!(e.owner(50048, 5000), None);
    e.check_invariants();
}

#[test]
fn out_of_order_exit_at_detaches_tentative_stale_child_and_adopts_on_new_parent() {
    let mut e = Engine::default();
    e.start(100, 900, 1, Some(100));
    e.start(200, 1000, 100, None);
    // Child born at 3000 tentatively matches (200, 1000) before exit_at(200, 1000, 1500) arrives.
    e.start(300, 3000, 200, None);
    e.start(301, 3010, 300, None);
    assert_eq!(e.owner(300, 3000), Some(100));
    assert_eq!(e.owner(301, 3010), Some(100));

    // Late exit_at proves (200, 1000) was already dead at 1500 -> detach 300 and clear subtree.
    e.exit_at(200, 1000, 1500);
    assert_eq!(e.owner(300, 3000), None);
    assert_eq!(e.owner(301, 3010), None);
    e.check_invariants();

    // Now the real new parent (200, 2500) arrives at idx > 0 and must adopt 300 from pending!
    e.start(200, 2500, 1, Some(200));
    assert_eq!(e.owner(300, 3000), Some(200));
    assert_eq!(e.owner(301, 3010), Some(200));
    e.check_invariants();

    // An out-of-order older intermediate parent (200, 2000) with idx=1 must NOT steal 300 from (200, 2500)
    // and must NOT adopt pending child born after next_born (2500).
    e.start(400, 2600, 200, None); // matches (200, 2500)
    e.exit_at(200, 2000, 2400);
    assert_eq!(e.owner(300, 3000), Some(200));
    assert_eq!(e.owner(400, 2600), Some(200));
    e.check_invariants();
}

#[test]
fn observe_unrelated_shadows_colliding_pid_without_bloating_unseen_pids() {
    let mut e = Engine::default();
    // Unseen PIDs must not be inserted or retained.
    e.observe_unrelated(9001, 1000);
    e.observe_unrelated(9002, 2000);
    assert!(e.is_empty());

    // Tracked Agent root (100, 1000) exits within grace window [1000, 3000].
    e.start(100, 1000, 1, Some(100));
    e.exit_at(100, 1000, 3000);
    assert_eq!(e.len(), 1);

    // Foreign session reuses PID 100 at born=1500 (inside the grace window!).
    e.observe_unrelated(100, 1500);
    assert_eq!(e.len(), 2);
    assert_eq!(e.owner(100, 1500), None);
    e.check_invariants();

    // Child born at 1600 (<= 3000 grace window, but >= foreign 1500) must NOT inherit Agent 100!
    e.start(200, 1600, 100, None);
    assert_eq!(e.owner(200, 1600), None);
    e.check_invariants();

    // Real earlier child born at 1200 (< foreign 1500) still resolves to Agent 100.
    e.start(201, 1200, 100, None);
    assert_eq!(e.owner(201, 1200), Some(100));
    e.check_invariants();

    // Later reuse of PID 100 by a new Agent in our session works normally.
    e.start(100, 2000, 1, Some(100));
    e.start(202, 2100, 100, None);
    assert_eq!(e.owner(100, 2000), Some(100));
    assert_eq!(e.owner(202, 2100), Some(100));
    e.check_invariants();
}
