// rustc -O --edition=2024 lab/compare.rs --cfg neon -o build/neon.exe
#[cfg(neon)]
#[path = "neon/engine.rs"]
mod candidate;
#[cfg(not(neon))]
#[path = "astra/engine.rs"]
mod candidate;
use candidate::Engine;
use std::time::Instant;
fn verify() -> usize {
    let mut e = Engine::default();
    let mut errors = 0;
    macro_rules! check {
        ($name:literal,$value:expr,$expect:expr) => {
            if ($value) != ($expect) {
                errors += 1;
                println!("FAIL {}: got {:?} expected {:?}", $name, $value, $expect)
            }
        };
    }
    e.start(1, 100, 0, Some(1));
    e.start(2, 101, 1, None);
    e.start(3, 102, 2, None);
    check!("grandchild", e.owner(3, 102), Some(1));
    e.exit(2, 101);
    check!("intermediate exited", e.owner(3, 102), Some(1));
    e.exit(1, 100);
    e.start(4, 104, 3, None);
    check!("orphan still forks", e.owner(4, 104), Some(1));
    e.start(1, 105, 0, None);
    e.start(2, 106, 1, None);
    check!("reuse unrelated", e.owner(2, 106), None::<u32>);
    e.start(2, 110, 1, Some(2));
    e.exit(2, 106);
    e.start(2, 106, 1, None);
    check!("stale start & stop", e.owner(2, 110), Some(2));
    check!("wrong generation", e.owner(2, 106), None::<u32>);
    e.start(6, 114, 5, None);
    e.start(5, 113, 2, None);
    check!("late parent", e.owner(6, 114), Some(2));
    e.start(7, 117, 6, Some(7));
    e.start(8, 120, 7, None);
    check!("nested root", e.owner(8, 120), Some(7));
    e.start(8, 120, 7, None);
    check!("idempotent", e.owner(8, 120), Some(7));
    e.start(9, 122, 10, None);
    e.start(10, 123, 0, Some(10));
    check!("younger parent invalid", e.owner(9, 122), None::<u32>);
    let mut e = Engine::default();
    for p in (2..=500).rev() {
        e.start(p, 1000 + p as u64, p - 1, None)
    }
    e.start(1, 1001, 0, Some(1));
    check!("reverse snapshot", e.owner(500, 1500), Some(1));
    for p in 1..=500 {
        e.exit(p, 1000 + p as u64)
    }
    check!("retired", e.owner(500, 1500), None::<u32>);
    check!("bounded history", e.len() <= 1024, true);
    let mut e = Engine::default();
    e.start(10, 5, 0, Some(10));
    e.start(11, 7, 10, None);
    e.exit(11, 7);
    e.start(12, 8, 11, None);
    check!("child delivered after exit", e.owner(12, 8), Some(10));
    e.exit(20, 12);
    e.start(20, 12, 10, None);
    check!("exit before delayed start", e.owner(20, 12), None::<u32>);
    e.start(30, 100, 0, Some(30));
    e.start(31, 107, 30, None);
    e.start(30, 104, 0, None);
    check!(
        "late pid rollover corrects child",
        e.owner(31, 107),
        None::<u32>
    );
    errors
}
fn main() {
    let errors = verify();
    let mut e = Engine::default();
    let mut fail = 0;
    let mut durations = vec![];
    let mut count = 0;
    for round in 0..240u64 {
        let t = Instant::now();
        let base = round * 10000;
        for p in 1..=2000u32 {
            let parent = if p % 10 == 1 { 0 } else { p - 1 };
            let root = (p % 20 == 1).then_some(p);
            e.start(p, base + p as u64, parent, root);
            let expected = if (p - 1) % 20 < 10 {
                Some((p - 1) / 20 * 20 + 1)
            } else {
                None
            };
            if e.owner(p, base + p as u64) != expected {
                fail += 1
            }
            count += 1;
        }
        for p in 1..=2000 {
            e.exit(p, base + p as u64)
        }
        durations.push(t.elapsed().as_micros());
    }
    durations.sort();
    println!(
        "edge_errors={errors} wrong={fail}/{count} retained={} batch_2000_start_query_exit_median_us={} p95_us={}",
        e.len(),
        durations[120],
        durations[228]
    );
    if fail + errors > 0 {
        std::process::exit(1)
    }
}
