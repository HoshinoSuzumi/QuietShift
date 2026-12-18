//! Synthetic worker tree for black-box scheduling tests. No real app is involved.
use std::{
    env,
    io::{self, BufRead},
    process::Command,
    thread,
    time::Duration,
};
fn main() {
    let args: Vec<_> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("load") => {
            let t = std::time::Instant::now();
            while t.elapsed().as_secs() < 12 {
                std::hint::spin_loop();
            }
            thread::sleep(Duration::from_secs(10))
        }
        Some("worker") => thread::sleep(Duration::from_secs(100)),
        Some("mcp") => {
            let _ = Command::new(&args[2]).arg("--mcp").status();
        }
        Some("launch") => {
            let mut w = Command::new(&args[2])
                .arg(args.get(3).map_or("worker", String::as_str))
                .spawn()
                .unwrap();
            println!("{}", w.id());
            let _ = io::stdin().lock().lines().next();
            let _ = w.kill();
            let _ = w.wait();
        }
        _ => {}
    }
}
