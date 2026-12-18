//! Compact online attribution. An unresolved edge survives only while both ends
//! may still be alive. A resolved edge is replaced by its immutable root PID.
use std::collections::HashMap;
#[derive(Copy, Clone)]
struct Entry {
    born: u64,
    parent: u32,
    root: Option<u32>,
}
#[derive(Default)]
pub struct Engine {
    live: HashMap<u32, Entry>,
    waiting: HashMap<u32, Vec<u32>>,
}
impl Engine {
    pub fn start(&mut self, pid: u32, born: u64, ppid: u32, root: Option<u32>) {
        if pid == 0 {
            return;
        }
        if let Some(&old) = self.live.get(&pid) {
            if old.born > born {
                return;
            }
            if old.born == born {
                if root.is_some() && old.root.is_none() {
                    self.unlink(pid, old.parent);
                    self.resolve(pid, root.unwrap());
                }
                return;
            }
            self.exit(pid, old.born);
        }
        let parent = if pid == ppid { 0 } else { ppid };
        let agent = root.or_else(|| {
            self.live
                .get(&parent)
                .filter(|p| p.born <= born)
                .and_then(|p| p.root)
        });
        self.live.insert(
            pid,
            Entry {
                born,
                parent,
                root: agent,
            },
        );
        if let Some(id) = agent {
            if self.waiting.contains_key(&pid) {
                self.resolve(pid, id)
            }
        } else if parent != 0 {
            self.waiting.entry(parent).or_default().push(pid);
        }
    }
    fn resolve(&mut self, pid: u32, agent: u32) {
        let mut stack = vec![pid];
        while let Some(p) = stack.pop() {
            let Some(item) = self.live.get_mut(&p) else {
                continue;
            };
            item.root = Some(agent);
            let born = item.born;
            if let Some(children) = self.waiting.remove(&p) {
                for c in children {
                    if self
                        .live
                        .get(&c)
                        .is_some_and(|e| e.parent == p && e.born >= born && e.root.is_none())
                    {
                        stack.push(c)
                    }
                }
            }
        }
    }
    fn unlink(&mut self, pid: u32, parent: u32) {
        if let Some(p) = self.waiting.get_mut(&parent) {
            if let Some(i) = p.iter().rposition(|c| *c == pid) {
                p.swap_remove(i);
            }
            if p.is_empty() {
                self.waiting.remove(&parent);
            }
        }
    }
    pub fn exit(&mut self, pid: u32, born: u64) {
        if !self.live.get(&pid).is_some_and(|e| e.born == born) {
            return;
        }
        if let Some(e) = self.live.remove(&pid) {
            if e.root.is_none() {
                self.unlink(pid, e.parent)
            }
            self.waiting.remove(&pid);
        }
    }
    pub fn owner(&self, pid: u32, born: u64) -> Option<u32> {
        self.live.get(&pid).filter(|v| v.born == born)?.root
    }
    pub fn len(&self) -> usize {
        self.live.len()
    }
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }
}
#[test]
fn edges_reclaimed() {
    let mut e = Engine::default();
    for i in 1..10000 {
        e.start(i, 5, i + 1, None);
        e.exit(i, 5)
    }
    assert!(e.is_empty() && e.waiting.is_empty())
}
