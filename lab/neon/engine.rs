use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;

/// Maximum number of exited process tombstones retained at any time.
///
/// Tombstones serve three purposes:
/// 1. Out-of-order `exit` arriving before `start` (prevents zombie resurrection).
/// 2. Parent exiting before a child's `start` arrives (preserves ancestry lookup).
/// 3. PID-reuse shadowing (prevents an unrelated newer process from inheriting an
///    older exited agent process's identity).
const MAX_TOMBSTONES: usize = 1024;

/// Minimum slab length before compaction is considered after burst churn.
const COMPACT_MIN_SLAB: usize = 4096;

const FLAG_STARTED: u8 = 1 << 0;
const FLAG_EXITED: u8 = 1 << 1;
const FLAG_IN_PENDING: u8 = 1 << 2;
const FLAG_IN_EXIT_LIST: u8 = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ProcKey {
    pid: u32,
    born: u64,
}

/// 1-based slab index; `Option<NodeId>` is 4 bytes and defaults to `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NodeId(NonZeroU32);

impl NodeId {
    #[inline]
    fn from_index(idx: usize) -> Self {
        let val = u32::try_from(idx + 1).expect("slab index overflow");
        // Safety: idx + 1 >= 1
        Self(NonZeroU32::new(val).expect("non-zero slab index"))
    }

    #[inline]
    fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// Compact per-PID history sorted ascending by `born`.
/// Avoids heap allocation for the common single-instance-per-PID case.
enum PidHistory {
    One(u64, NodeId),
    Many(VecDeque<(u64, NodeId)>),
}

impl PidHistory {
    #[inline]
    fn len(&self) -> usize {
        match self {
            PidHistory::One(_, _) => 1,
            PidHistory::Many(deq) => deq.len(),
        }
    }

    #[inline]
    fn first(&self) -> (u64, NodeId) {
        match self {
            PidHistory::One(b, id) => (*b, *id),
            PidHistory::Many(deq) => deq[0],
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> (u64, NodeId) {
        match self {
            PidHistory::One(b, id) => {
                debug_assert_eq!(idx, 0);
                (*b, *id)
            }
            PidHistory::Many(deq) => deq[idx],
        }
    }

    /// Finds the entry with the largest `born <= target_born`.
    fn find_le(&self, target_born: u64) -> Option<NodeId> {
        match self {
            PidHistory::One(b, id) => {
                if *b <= target_born {
                    Some(*id)
                } else {
                    None
                }
            }
            PidHistory::Many(deq) => match deq.binary_search_by_key(&target_born, |&(b, _)| b) {
                Ok(i) => Some(deq[i].1),
                Err(0) => None,
                Err(i) => Some(deq[i - 1].1),
            },
        }
    }

    /// Inserts `(born, id)` in sorted ascending order of `born`.
    /// Returns the insertion index.
    fn insert(&mut self, born: u64, id: NodeId) -> usize {
        match self {
            PidHistory::One(b0, id0) => {
                let mut deq = VecDeque::with_capacity(4);
                if born < *b0 {
                    deq.push_back((born, id));
                    deq.push_back((*b0, *id0));
                    *self = PidHistory::Many(deq);
                    0
                } else {
                    deq.push_back((*b0, *id0));
                    deq.push_back((born, id));
                    *self = PidHistory::Many(deq);
                    1
                }
            }
            PidHistory::Many(deq) => {
                // Fast path: strictly newer born (normal monotonic PID reuse).
                if let Some(&(last_b, _)) = deq.back()
                    && born > last_b
                {
                    let idx = deq.len();
                    deq.push_back((born, id));
                    return idx;
                }
                let idx = match deq.binary_search_by_key(&born, |&(b, _)| b) {
                    Ok(i) | Err(i) => i,
                };
                deq.insert(idx, (born, id));
                idx
            }
        }
    }

    /// Removes the oldest entry (index 0). Returns `true` if history is now empty.
    fn pop_oldest(&mut self) -> bool {
        match self {
            PidHistory::One(_, _) => true,
            PidHistory::Many(deq) => {
                deq.pop_front();
                if deq.len() == 1 {
                    let (b, id) = deq[0];
                    *self = PidHistory::One(b, id);
                }
                false
            }
        }
    }
}

struct ProcNode {
    key: ProcKey,
    ppid: u32,
    wait_ppid: u32,
    wait_born: u64,
    dead_at: Option<u64>,
    explicit_root: Option<u32>,
    owner: Option<u32>,
    // Intrusive tree links
    parent: Option<NodeId>,
    first_child: Option<NodeId>,
    prev_sibling: Option<NodeId>,
    next_sibling: Option<NodeId>,
    // Intrusive FIFO exit tombstone list
    exit_prev: Option<NodeId>,
    exit_next: Option<NodeId>,
    // Intrusive pending-children list (per wait_ppid)
    pend_prev: Option<NodeId>,
    pend_next: Option<NodeId>,
    flags: u8,
}

impl ProcNode {
    #[inline]
    fn is_started(&self) -> bool {
        (self.flags & FLAG_STARTED) != 0
    }

    #[inline]
    fn is_exited(&self) -> bool {
        (self.flags & FLAG_EXITED) != 0
    }

    #[inline]
    fn in_pending(&self) -> bool {
        (self.flags & FLAG_IN_PENDING) != 0
    }

    #[inline]
    fn in_exit_list(&self) -> bool {
        (self.flags & FLAG_IN_EXIT_LIST) != 0
    }

    #[inline]
    fn set_flag(&mut self, flag: u8, val: bool) {
        if val {
            self.flags |= flag;
        } else {
            self.flags &= !flag;
        }
    }
}

enum Slot {
    Occupied(ProcNode),
    Vacant { next_free: Option<NodeId> },
}

/// Process ancestry and agent-root attribution engine for Windows 11 QuietShift.
///
/// Tracks live processes and a bounded window of recent-exit tombstones using a
/// contiguous slab with intrusive doubly-linked lists for O(1) child attach/detach,
/// O(1) owner queries, and bounded memory under churn.
#[derive(Default)]
pub struct Engine {
    nodes: Vec<Slot>,
    free_head: Option<NodeId>,
    index: HashMap<ProcKey, NodeId>,
    by_pid: HashMap<u32, PidHistory>,
    pending: HashMap<u32, NodeId>,
    exit_head: Option<NodeId>,
    exit_tail: Option<NodeId>,
    live_count: usize,
    exited_count: usize,
}

impl Engine {
    /// Records a process start (from live events or an initial snapshot).
    ///
    /// Handles out-of-order delivery, duplicate starts (including root enrichment),
    /// child-before-parent, nested roots, and PID reuse.
    pub fn start(&mut self, pid: u32, born: u64, ppid: u32, root: Option<u32>) {
        let key = ProcKey { pid, born };

        if let Some(&id) = self.index.get(&key) {
            self.handle_existing_start(id, pid, born, ppid, root);
            return;
        }

        let has_wait = root.is_none() && ppid != pid;
        let node = ProcNode {
            key,
            ppid,
            wait_ppid: ppid,
            wait_born: born,
            dead_at: None,
            explicit_root: root,
            owner: root,
            parent: None,
            first_child: None,
            prev_sibling: None,
            next_sibling: None,
            exit_prev: None,
            exit_next: None,
            pend_prev: None,
            pend_next: None,
            flags: FLAG_STARTED,
        };

        let id = self.alloc_node(node);
        self.index.insert(key, id);

        let (idx, has_newer) = self.insert_by_pid(pid, born, id);
        if has_newer {
            // A process with a newer creation time already reused this PID, so this
            // out-of-order older instance is already dead. Retain it as an exited
            // tombstone so any late children born in its window still resolve.
            self.node_mut(id).set_flag(FLAG_EXITED, true);
            self.exited_count += 1;
            self.push_exit_list(id);
        } else {
            self.live_count += 1;
            // Any older live instances of this PID must have exited before reuse.
            self.retire_older_pid_instances(pid, idx);
        }

        if has_wait {
            self.link_to_parent_or_pending(id);
        }

        self.adopt_children(id, pid, born, idx);
        self.maybe_evict_tombstones();
    }

    /// Records a process exit.
    ///
    /// Handles late exits for reused PIDs, duplicate exits, and out-of-order exits
    /// arriving before `start`. Preserves attribution for live descendants.
    pub fn exit(&mut self, pid: u32, born: u64) {
        self.exit_inner(pid, born, None);
    }

    /// Records a process exit with an upper-bound exit timestamp (`dead_at`, same domain
    /// as `born`), preventing later PID reuse from matching this tombstone.
    pub fn exit_at(&mut self, pid: u32, born: u64, dead_at: u64) {
        self.exit_inner(pid, born, Some(dead_at.max(born)));
    }

    /// Inserts an immediately exited unrelated barrier when another session reuses a
    /// PID that this engine already tracks, shadowing stale tombstones without retaining
    /// unseen foreign processes.
    pub fn observe_unrelated(&mut self, pid: u32, born: u64) {
        if !self.by_pid.contains_key(&pid) || self.index.contains_key(&ProcKey { pid, born }) {
            return;
        }
        self.start(pid, born, 0, None);
        self.exit(pid, born);
    }

    fn exit_inner(&mut self, pid: u32, born: u64, dead_at: Option<u64>) {
        let key = ProcKey { pid, born };

        if let Some(&id) = self.index.get(&key) {
            let mut changed = false;
            if !self.node(id).is_exited() {
                self.mark_exited(id);
                changed = true;
            }
            if let Some(dead) = dead_at
                && self.node(id).dead_at.is_none_or(|old| dead < old)
            {
                self.node_mut(id).dead_at = Some(dead);
                self.detach_children_born_after(id, dead);
                changed = true;
            }
            if changed {
                self.maybe_evict_tombstones();
            }
            return;
        }

        // Out-of-order exit arriving before start (or for a pre-snapshot process).
        let node = ProcNode {
            key,
            ppid: 0,
            wait_ppid: 0,
            wait_born: born,
            dead_at,
            explicit_root: None,
            owner: None,
            parent: None,
            first_child: None,
            prev_sibling: None,
            next_sibling: None,
            exit_prev: None,
            exit_next: None,
            pend_prev: None,
            pend_next: None,
            flags: FLAG_EXITED,
        };

        let id = self.alloc_node(node);
        self.index.insert(key, id);

        let (idx, _has_newer) = self.insert_by_pid(pid, born, id);
        self.exited_count += 1;
        self.push_exit_list(id);
        self.retire_older_pid_instances(pid, idx);

        // Steal any tentatively misattributed children from an older PID instance.
        self.adopt_children(id, pid, born, idx);
        self.maybe_evict_tombstones();
    }

    /// Returns the attributed agent root PID for a currently live process `(pid, born)`.
    ///
    /// Returns `None` if the process is unknown, unrelated, or has exited.
    #[inline]
    pub fn owner(&self, pid: u32, born: u64) -> Option<u32> {
        let &id = self.index.get(&ProcKey { pid, born })?;
        let node = self.node(id);
        if node.is_exited() { None } else { node.owner }
    }

    /// Returns the total number of process records currently retained by the engine
    /// (live processes plus bounded recent-exit tombstones).
    #[inline]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Returns `true` if no process records are currently retained.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    #[inline]
    fn node(&self, id: NodeId) -> &ProcNode {
        match &self.nodes[id.index()] {
            Slot::Occupied(n) => n,
            Slot::Vacant { .. } => unreachable!("dangling NodeId"),
        }
    }

    #[inline]
    fn node_mut(&mut self, id: NodeId) -> &mut ProcNode {
        match &mut self.nodes[id.index()] {
            Slot::Occupied(n) => n,
            Slot::Vacant { .. } => unreachable!("dangling NodeId"),
        }
    }

    fn alloc_node(&mut self, node: ProcNode) -> NodeId {
        if let Some(id) = self.free_head {
            let next_free = match self.nodes[id.index()] {
                Slot::Vacant { next_free } => next_free,
                Slot::Occupied(_) => unreachable!("occupied slot on free list"),
            };
            self.free_head = next_free;
            self.nodes[id.index()] = Slot::Occupied(node);
            id
        } else {
            let idx = self.nodes.len();
            self.nodes.push(Slot::Occupied(node));
            NodeId::from_index(idx)
        }
    }

    fn free_node(&mut self, id: NodeId) {
        let next_free = self.free_head;
        self.nodes[id.index()] = Slot::Vacant { next_free };
        self.free_head = Some(id);
    }

    fn handle_existing_start(
        &mut self,
        id: NodeId,
        pid: u32,
        born: u64,
        ppid: u32,
        root: Option<u32>,
    ) {
        let was_started = self.node(id).is_started();

        if !was_started {
            // Completing an exit-before-start tombstone. Keep it exited!
            let has_wait = root.is_none() && ppid != pid;
            {
                let n = self.node_mut(id);
                n.set_flag(FLAG_STARTED, true);
                n.ppid = ppid;
                n.wait_ppid = ppid;
                n.wait_born = born;
                n.explicit_root = root;
            }

            let old_owner = self.node(id).owner;
            if let Some(r) = root {
                self.node_mut(id).owner = Some(r);
            } else if has_wait {
                self.link_to_parent_or_pending(id);
            }

            if self.node(id).owner != old_owner {
                self.propagate_from(id);
            }
            return;
        }

        // Duplicate start for an already-started process.
        if let Some(r) = root {
            let need_update = self.node(id).explicit_root != Some(r);
            if need_update {
                self.detach_from_parent(id);
                self.remove_from_pending(id);
                let old_owner = self.node(id).owner;
                {
                    let n = self.node_mut(id);
                    n.explicit_root = Some(r);
                    n.owner = Some(r);
                }
                if old_owner != Some(r) {
                    self.propagate_from(id);
                }
            }
        } else {
            // Duplicate unclassified start: never clobber an explicit root.
            // Only upgrade if existing ppid was 0 and a real ppid arrived.
            let can_upgrade_ppid = {
                let n = self.node(id);
                n.explicit_root.is_none() && n.ppid == 0 && ppid != 0 && ppid != pid
            };
            if can_upgrade_ppid {
                self.detach_from_parent(id);
                self.remove_from_pending(id);
                let old_owner = self.node(id).owner;
                {
                    let n = self.node_mut(id);
                    n.ppid = ppid;
                    n.wait_ppid = ppid;
                    n.wait_born = born;
                    n.owner = None;
                }
                self.link_to_parent_or_pending(id);
                if self.node(id).owner != old_owner {
                    self.propagate_from(id);
                }
            }
        }
    }

    /// Inserts `(born, id)` into `by_pid[pid]`. Returns `(inserted_idx, has_newer_entry)`.
    fn insert_by_pid(&mut self, pid: u32, born: u64, id: NodeId) -> (usize, bool) {
        match self.by_pid.get_mut(&pid) {
            Some(hist) => {
                let idx = hist.insert(born, id);
                let has_newer = idx + 1 < hist.len();
                (idx, has_newer)
            }
            None => {
                self.by_pid.insert(pid, PidHistory::One(born, id));
                (0, false)
            }
        }
    }

    /// Marks any live entries in `by_pid[pid]` older than index `new_idx` as exited.
    fn retire_older_pid_instances(&mut self, pid: u32, new_idx: usize) {
        if new_idx == 0 {
            return;
        }
        // Scan backwards from new_idx - 1; stop once we hit an already-exited entry
        // (all older ones were already retired when that entry arrived).
        let mut to_retire = Vec::new();
        if let Some(hist) = self.by_pid.get(&pid) {
            for i in (0..new_idx).rev() {
                let (_, old_id) = hist.get(i);
                if self.node(old_id).is_exited() {
                    break;
                }
                to_retire.push(old_id);
            }
        }
        // Retire oldest first to keep exit order tidy.
        for old_id in to_retire.into_iter().rev() {
            self.mark_exited(old_id);
        }
    }

    fn mark_exited(&mut self, id: NodeId) {
        debug_assert!(!self.node(id).is_exited());
        self.node_mut(id).set_flag(FLAG_EXITED, true);
        self.live_count -= 1;
        self.exited_count += 1;
        self.push_exit_list(id);
    }

    fn link_to_parent_or_pending(&mut self, id: NodeId) {
        let (wait_ppid, wait_born) = {
            let n = self.node(id);
            (n.wait_ppid, n.wait_born)
        };

        let parent_id = self
            .by_pid
            .get(&wait_ppid)
            .and_then(|hist| hist.find_le(wait_born))
            .filter(|&p_id| self.node(p_id).dead_at.is_none_or(|dead| wait_born <= dead));

        if let Some(p_id) = parent_id {
            if !self.would_create_cycle(id, p_id) {
                self.attach_child(p_id, id);
                if self.node(id).explicit_root.is_none() {
                    let p_owner = self.node(p_id).owner;
                    self.node_mut(id).owner = p_owner;
                }
            }
        } else {
            self.add_to_pending(id, wait_ppid);
        }
    }

    fn detach_children_born_after(&mut self, parent_id: NodeId, dead: u64) {
        let mut cur = self.node(parent_id).first_child;
        while let Some(c_id) = cur {
            let next = self.node(c_id).next_sibling;
            let (c_wait_ppid, c_wait_born, is_root, has_owner) = {
                let c = self.node(c_id);
                (
                    c.wait_ppid,
                    c.wait_born,
                    c.explicit_root.is_some(),
                    c.owner.is_some(),
                )
            };
            if c_wait_born > dead {
                self.detach_from_parent(c_id);
                self.add_to_pending(c_id, c_wait_ppid);
                if !is_root && has_owner {
                    self.node_mut(c_id).owner = None;
                    self.propagate_from(c_id);
                }
            }
            cur = next;
        }
    }

    /// Adopts children that belong to newly inserted `(pid, born)` at sorted index `idx`.
    fn adopt_children(&mut self, new_id: NodeId, pid: u32, born: u64, idx: usize) {
        let new_owner = self.node(new_id).owner;
        let new_dead = self.node(new_id).dead_at;
        let next_born = {
            let hist = &self.by_pid[&pid];
            if idx + 1 < hist.len() {
                Some(hist.get(idx + 1).0)
            } else {
                None
            }
        };

        let mut cur = self.pending.get(&pid).copied();
        while let Some(c_id) = cur {
            let next = self.node(c_id).pend_next;
            let c_wait_born = self.node(c_id).wait_born;
            if c_wait_born >= born
                && next_born.is_none_or(|nb| c_wait_born < nb)
                && new_dead.is_none_or(|d| c_wait_born <= d)
                && !self.would_create_cycle(c_id, new_id)
            {
                self.remove_from_pending(c_id);
                self.attach_child(new_id, c_id);
                if self.node(c_id).explicit_root.is_none() {
                    let old_owner = self.node(c_id).owner;
                    if old_owner != new_owner {
                        self.node_mut(c_id).owner = new_owner;
                        self.propagate_from(c_id);
                    }
                }
            }
            cur = next;
        }

        if idx > 0 {
            // Immediate predecessor in `by_pid[pid]` may hold children with `wait_born >= born`.
            let prev_id = self.by_pid[&pid].get(idx - 1).1;
            let mut cur = self.node(prev_id).first_child;
            while let Some(c_id) = cur {
                let next = self.node(c_id).next_sibling;
                let (c_wait_ppid, c_wait_born) = {
                    let c = self.node(c_id);
                    (c.wait_ppid, c.wait_born)
                };
                if c_wait_ppid == pid && c_wait_born >= born {
                    if next_born.is_none_or(|nb| c_wait_born < nb)
                        && new_dead.is_none_or(|d| c_wait_born <= d)
                        && !self.would_create_cycle(c_id, new_id)
                    {
                        self.detach_from_parent(c_id);
                        self.attach_child(new_id, c_id);
                        if self.node(c_id).explicit_root.is_none() {
                            let old_owner = self.node(c_id).owner;
                            if old_owner != new_owner {
                                self.node_mut(c_id).owner = new_owner;
                                self.propagate_from(c_id);
                            }
                        }
                    } else {
                        self.detach_from_parent(c_id);
                        self.add_to_pending(c_id, pid);
                        if self.node(c_id).explicit_root.is_none()
                            && self.node(c_id).owner.is_some()
                        {
                            self.node_mut(c_id).owner = None;
                            self.propagate_from(c_id);
                        }
                    }
                }
                cur = next;
            }
        }
    }

    fn would_create_cycle(&self, child: NodeId, parent: NodeId) -> bool {
        if child == parent {
            return true;
        }
        let child_born = self.node(child).key.born;
        if self.node(parent).key.born < child_born {
            return false;
        }
        let mut cur = Some(parent);
        while let Some(c) = cur {
            if c == child {
                return true;
            }
            let n = self.node(c);
            if n.key.born < child_born {
                return false;
            }
            cur = n.parent;
        }
        false
    }

    fn attach_child(&mut self, parent: NodeId, child: NodeId) {
        debug_assert!(self.node(child).parent.is_none());
        debug_assert!(self.node(child).prev_sibling.is_none());
        debug_assert!(self.node(child).next_sibling.is_none());

        let old_first = self.node(parent).first_child;
        {
            let c = self.node_mut(child);
            c.parent = Some(parent);
            c.prev_sibling = None;
            c.next_sibling = old_first;
        }
        if let Some(first) = old_first {
            self.node_mut(first).prev_sibling = Some(child);
        }
        self.node_mut(parent).first_child = Some(child);
    }

    fn detach_from_parent(&mut self, child: NodeId) {
        let Some(parent) = self.node(child).parent else {
            return;
        };
        let (prev, next) = {
            let c = self.node_mut(child);
            c.parent = None;
            (c.prev_sibling.take(), c.next_sibling.take())
        };
        if let Some(p) = prev {
            self.node_mut(p).next_sibling = next;
        } else {
            self.node_mut(parent).first_child = next;
        }
        if let Some(n) = next {
            self.node_mut(n).prev_sibling = prev;
        }
    }

    fn add_to_pending(&mut self, id: NodeId, wait_ppid: u32) {
        debug_assert!(!self.node(id).in_pending());
        let old_head = self.pending.get(&wait_ppid).copied();
        {
            let n = self.node_mut(id);
            n.pend_prev = None;
            n.pend_next = old_head;
            n.set_flag(FLAG_IN_PENDING, true);
        }
        if let Some(head) = old_head {
            self.node_mut(head).pend_prev = Some(id);
        }
        self.pending.insert(wait_ppid, id);
    }

    fn remove_from_pending(&mut self, id: NodeId) {
        if !self.node(id).in_pending() {
            return;
        }
        let (wait_ppid, prev, next) = {
            let n = self.node_mut(id);
            n.set_flag(FLAG_IN_PENDING, false);
            (n.wait_ppid, n.pend_prev.take(), n.pend_next.take())
        };
        if let Some(p) = prev {
            self.node_mut(p).pend_next = next;
        } else if let Some(n) = next {
            self.pending.insert(wait_ppid, n);
        } else {
            self.pending.remove(&wait_ppid);
        }
        if let Some(n) = next {
            self.node_mut(n).pend_prev = prev;
        }
    }

    fn push_exit_list(&mut self, id: NodeId) {
        debug_assert!(!self.node(id).in_exit_list());
        let old_tail = self.exit_tail;
        {
            let n = self.node_mut(id);
            n.exit_prev = old_tail;
            n.exit_next = None;
            n.set_flag(FLAG_IN_EXIT_LIST, true);
        }
        if let Some(tail) = old_tail {
            self.node_mut(tail).exit_next = Some(id);
        } else {
            self.exit_head = Some(id);
        }
        self.exit_tail = Some(id);
    }

    fn remove_from_exit_list(&mut self, id: NodeId) {
        if !self.node(id).in_exit_list() {
            return;
        }
        let (prev, next) = {
            let n = self.node_mut(id);
            n.set_flag(FLAG_IN_EXIT_LIST, false);
            (n.exit_prev.take(), n.exit_next.take())
        };
        if let Some(p) = prev {
            self.node_mut(p).exit_next = next;
        } else {
            self.exit_head = next;
        }
        if let Some(n) = next {
            self.node_mut(n).exit_prev = prev;
        } else {
            self.exit_tail = prev;
        }
    }

    /// Iteratively propagates `start`'s owner to all descendants, stopping at nested
    /// explicit roots or already-consistent subtrees.
    fn propagate_from(&mut self, start: NodeId) {
        let start_owner = self.node(start).owner;
        let mut stack: Vec<(NodeId, Option<u32>)> = Vec::new();
        let mut child = self.node(start).first_child;
        while let Some(c) = child {
            stack.push((c, start_owner));
            child = self.node(c).next_sibling;
        }

        while let Some((id, parent_owner)) = stack.pop() {
            let n = self.node_mut(id);
            if n.explicit_root.is_some() || n.owner == parent_owner {
                continue;
            }
            n.owner = parent_owner;
            let mut c = n.first_child;
            while let Some(cid) = c {
                stack.push((cid, parent_owner));
                c = self.node(cid).next_sibling;
            }
        }
    }

    fn maybe_evict_tombstones(&mut self) {
        while self.exited_count > MAX_TOMBSTONES {
            let Some(head) = self.exit_head else {
                break;
            };
            // Shadowing Safety: never evict a newer PID instance while an older
            // (necessarily exited) instance of the same PID still exists.
            let pid = self.node(head).key.pid;
            let evict_id = self.by_pid[&pid].first().1;
            debug_assert!(self.node(evict_id).is_exited());
            self.evict_tombstone(evict_id);
        }

        let total = self.live_count + self.exited_count;
        if self.nodes.len() > COMPACT_MIN_SLAB && total * 4 < self.nodes.len() {
            self.compact();
        }
    }

    fn evict_tombstone(&mut self, id: NodeId) {
        // Determine path-compression target for unresolved children before detaching `id`.
        enum CompressTarget {
            None,
            AttachTo {
                top: NodeId,
                wait_ppid: u32,
                wait_born: u64,
            },
            Pending {
                wait_ppid: u32,
                wait_born: u64,
            },
        }

        let compress = {
            let n = self.node(id);
            if n.owner.is_some() || !n.is_started() {
                CompressTarget::None
            } else if n.parent.is_some() {
                // Walk all the way up to the highest existing ancestor so repeated
                // bottom-up evictions never move the same children more than once.
                let mut child_of_top = id;
                let mut top = n.parent.unwrap();
                while let Some(gp) = self.node(top).parent {
                    child_of_top = top;
                    top = gp;
                }
                let cot = self.node(child_of_top);
                CompressTarget::AttachTo {
                    top,
                    wait_ppid: cot.wait_ppid,
                    wait_born: cot.wait_born,
                }
            } else if n.in_pending() {
                CompressTarget::Pending {
                    wait_ppid: n.wait_ppid,
                    wait_born: n.wait_born,
                }
            } else {
                CompressTarget::None
            }
        };

        // Detach all children of `id`, applying path compression where needed.
        while let Some(c_id) = self.node(id).first_child {
            self.detach_from_parent(c_id);
            let need_compress = {
                let c = self.node(c_id);
                c.explicit_root.is_none() && (!c.is_exited() || c.first_child.is_some())
            };
            if !need_compress {
                continue;
            }
            match compress {
                CompressTarget::None => {}
                CompressTarget::AttachTo {
                    top,
                    wait_ppid,
                    wait_born,
                } => {
                    if !self.would_create_cycle(c_id, top) {
                        {
                            let c = self.node_mut(c_id);
                            c.wait_ppid = wait_ppid;
                            c.wait_born = wait_born;
                        }
                        self.attach_child(top, c_id);
                    }
                }
                CompressTarget::Pending {
                    wait_ppid,
                    wait_born,
                } => {
                    {
                        let c = self.node_mut(c_id);
                        c.wait_ppid = wait_ppid;
                        c.wait_born = wait_born;
                    }
                    self.add_to_pending(c_id, wait_ppid);
                }
            }
        }

        // Unlink `id` from parent, pending list, exit list, by_pid, and index.
        self.detach_from_parent(id);
        self.remove_from_pending(id);
        self.remove_from_exit_list(id);

        let key = self.node(id).key;
        self.index.remove(&key);

        let remove_pid_entry = self
            .by_pid
            .get_mut(&key.pid)
            .map(|h| h.pop_oldest())
            .unwrap_or(false);
        if remove_pid_entry {
            self.by_pid.remove(&key.pid);
        }

        self.exited_count -= 1;
        self.free_node(id);
    }

    /// Reclaims slab and hash-table memory after a large burst of simultaneous live
    /// processes exits. Amortized O(1) per removal.
    fn compact(&mut self) {
        let old_len = self.nodes.len();
        let total = self.live_count + self.exited_count;
        let mut remap: Vec<Option<NodeId>> = vec![None; old_len];
        let mut new_nodes: Vec<Slot> = Vec::with_capacity(total);

        for (old_idx, slot) in self.nodes.drain(..).enumerate() {
            if let Slot::Occupied(node) = slot {
                let new_id = NodeId::from_index(new_nodes.len());
                remap[old_idx] = Some(new_id);
                new_nodes.push(Slot::Occupied(node));
            }
        }

        let map_opt = |opt: Option<NodeId>| -> Option<NodeId> {
            opt.map(|old| remap[old.index()].expect("valid remapped NodeId"))
        };

        for slot in &mut new_nodes {
            if let Slot::Occupied(n) = slot {
                n.parent = map_opt(n.parent);
                n.first_child = map_opt(n.first_child);
                n.prev_sibling = map_opt(n.prev_sibling);
                n.next_sibling = map_opt(n.next_sibling);
                n.exit_prev = map_opt(n.exit_prev);
                n.exit_next = map_opt(n.exit_next);
                n.pend_prev = map_opt(n.pend_prev);
                n.pend_next = map_opt(n.pend_next);
            }
        }

        self.exit_head = map_opt(self.exit_head);
        self.exit_tail = map_opt(self.exit_tail);

        for id in self.index.values_mut() {
            *id = remap[id.index()].expect("valid index NodeId");
        }
        self.index.shrink_to_fit();

        for hist in self.by_pid.values_mut() {
            match hist {
                PidHistory::One(_, id) => {
                    *id = remap[id.index()].expect("valid by_pid NodeId");
                }
                PidHistory::Many(deq) => {
                    for (_, id) in deq.iter_mut() {
                        *id = remap[id.index()].expect("valid by_pid NodeId");
                    }
                    deq.shrink_to_fit();
                }
            }
        }
        self.by_pid.shrink_to_fit();

        for head in self.pending.values_mut() {
            *head = remap[head.index()].expect("valid pending NodeId");
        }
        self.pending.shrink_to_fit();

        self.nodes = new_nodes;
        self.free_head = None;
    }

    #[cfg(test)]
    pub(crate) fn check_invariants(&self) {
        assert_eq!(self.index.len(), self.live_count + self.exited_count);
        assert!(self.exited_count <= MAX_TOMBSTONES);

        // 1. Verify occupied slots match index.
        let mut occupied = 0usize;
        let mut live = 0usize;
        let mut exited = 0usize;
        for (i, slot) in self.nodes.iter().enumerate() {
            if let Slot::Occupied(n) = slot {
                occupied += 1;
                let id = NodeId::from_index(i);
                assert_eq!(self.index.get(&n.key), Some(&id));
                if n.is_exited() {
                    exited += 1;
                    assert!(n.in_exit_list());
                } else {
                    live += 1;
                    assert!(!n.in_exit_list());
                }
                if let Some(d) = n.dead_at {
                    assert!(n.is_exited());
                    assert!(d >= n.key.born);
                }
                if let Some(r) = n.explicit_root {
                    assert_eq!(n.owner, Some(r));
                    assert!(n.parent.is_none());
                    assert!(!n.in_pending());
                }
                if let Some(p) = n.parent {
                    assert!(!n.in_pending());
                    if n.explicit_root.is_none() {
                        assert_eq!(n.owner, self.node(p).owner);
                    }
                    assert!(self.node(p).key.born <= n.wait_born);
                    assert!(self.node(p).dead_at.is_none_or(|d| n.wait_born <= d));
                    assert!(n.wait_born <= n.key.born);
                }
            }
        }
        assert_eq!(occupied, self.index.len());
        assert_eq!(live, self.live_count);
        assert_eq!(exited, self.exited_count);

        // 2. Verify exit doubly-linked list.
        let mut seen_exit = 0usize;
        let mut prev = None;
        let mut cur = self.exit_head;
        while let Some(id) = cur {
            seen_exit += 1;
            let n = self.node(id);
            assert!(n.is_exited() && n.in_exit_list());
            assert_eq!(n.exit_prev, prev);
            prev = Some(id);
            cur = n.exit_next;
        }
        assert_eq!(prev, self.exit_tail);
        assert_eq!(seen_exit, self.exited_count);

        // 3. Verify by_pid sorted strictly ascending and total count matches index.
        let mut by_pid_total = 0usize;
        for (&pid, hist) in &self.by_pid {
            let len = hist.len();
            assert!(len > 0);
            by_pid_total += len;
            for i in 0..len {
                let (b, id) = hist.get(i);
                assert_eq!(self.node(id).key, ProcKey { pid, born: b });
                if i + 1 < len {
                    let (b_next, _) = hist.get(i + 1);
                    assert!(b < b_next);
                    // Older entry on same PID must be exited.
                    assert!(self.node(id).is_exited());
                }
            }
        }
        assert_eq!(by_pid_total, self.index.len());

        // 4. Verify pending doubly-linked lists.
        let mut pending_total = 0usize;
        for (&w_ppid, &head) in &self.pending {
            let mut prev = None;
            let mut cur = Some(head);
            while let Some(id) = cur {
                pending_total += 1;
                let n = self.node(id);
                assert!(n.in_pending());
                assert!(n.parent.is_none());
                assert_eq!(n.wait_ppid, w_ppid);
                assert_eq!(n.pend_prev, prev);
                prev = Some(id);
                cur = n.pend_next;
            }
        }
        let pending_flag_count = self
            .nodes
            .iter()
            .filter(|s| matches!(s, Slot::Occupied(n) if n.in_pending()))
            .count();
        assert_eq!(pending_total, pending_flag_count);

        // 5. Verify parent <-> children symmetry and no cycles.
        for (&_, &id) in &self.index {
            let mut prev = None;
            let mut cur = self.node(id).first_child;
            while let Some(cid) = cur {
                let c = self.node(cid);
                assert_eq!(c.parent, Some(id));
                assert_eq!(c.prev_sibling, prev);
                prev = Some(cid);
                cur = c.next_sibling;
            }
            // Cycle check by walking parents bounded by index.len().
            let mut steps = 0usize;
            let mut anc = self.node(id).parent;
            while let Some(a) = anc {
                steps += 1;
                assert!(
                    steps <= self.index.len(),
                    "cycle detected in parent pointers"
                );
                anc = self.node(a).parent;
            }
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn default_empty_and_basic_lifecycle() {
        let mut e = Engine::default();
        assert_eq!(e.len(), 0);
        assert!(e.is_empty());
        assert_eq!(e.owner(10, 100), None);

        e.start(10, 100, 1, Some(10));
        assert_eq!(e.len(), 1);
        assert_eq!(e.owner(10, 100), Some(10));
        e.check_invariants();

        e.exit(10, 100);
        assert_eq!(e.owner(10, 100), None);
        e.check_invariants();
    }

    #[test]
    fn burst_churn_triggers_compaction_and_bounds_slab() {
        let mut e = Engine::default();
        let burst = 8_000u32;
        for i in 0..burst {
            e.start(1000 + i, 10_000 + i as u64, 1, Some(1000 + i));
        }
        assert_eq!(e.len(), burst as usize);
        for i in 0..burst {
            e.exit(1000 + i, 10_000 + i as u64);
        }
        assert!(e.len() <= MAX_TOMBSTONES);
        assert!(e.nodes.len() <= COMPACT_MIN_SLAB);
        e.check_invariants();
    }
}
