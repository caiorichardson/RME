//! Pin-aware page replacement policies (`CLOCK` and `LRU`) for the RAM cache tier.

use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvictionPolicyKind {
    /// Second-chance circular hand (`CLOCK`), low-overhead default.
    #[default]
    Clock,
    /// Exact recency tracking (`LRU`).
    Lru,
}

/// Pin-aware cache replacement tracker over logical `u64` page IDs.
pub trait ReplacementTracker: Send {
    fn admit(&mut self, page_id: u64);
    fn touch(&mut self, page_id: u64);
    fn remove(&mut self, page_id: u64);
    fn set_pinned(&mut self, page_id: u64, pinned: bool);
    /// Picks an unpinned victim `page_id` and removes it from the tracker.
    fn evict_victim(&mut self) -> Option<u64>;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub fn create_tracker(kind: EvictionPolicyKind) -> Box<dyn ReplacementTracker> {
    match kind {
        EvictionPolicyKind::Clock => Box::new(ClockTracker::default()),
        EvictionPolicyKind::Lru => Box::new(LruTracker::default()),
    }
}

#[derive(Default)]
struct ClockSlot {
    page_id: u64,
    referenced: bool,
    pinned: bool,
}

#[derive(Default)]
pub struct ClockTracker {
    ring: Vec<ClockSlot>,
    index: HashMap<u64, usize>,
    hand: usize,
}

impl ReplacementTracker for ClockTracker {
    fn admit(&mut self, page_id: u64) {
        if let Some(&idx) = self.index.get(&page_id) {
            self.ring[idx].referenced = true;
            return;
        }
        let idx = self.ring.len();
        self.ring.push(ClockSlot {
            page_id,
            referenced: true,
            pinned: false,
        });
        self.index.insert(page_id, idx);
    }

    fn touch(&mut self, page_id: u64) {
        if let Some(&idx) = self.index.get(&page_id) {
            self.ring[idx].referenced = true;
        }
    }

    fn remove(&mut self, page_id: u64) {
        let Some(idx) = self.index.remove(&page_id) else {
            return;
        };
        let last = self.ring.len() - 1;
        if idx != last {
            let moved_id = self.ring[last].page_id;
            self.ring.swap(idx, last);
            self.index.insert(moved_id, idx);
        }
        self.ring.pop();
        if self.ring.is_empty() || self.hand >= self.ring.len() {
            self.hand = 0;
        }
    }

    fn set_pinned(&mut self, page_id: u64, pinned: bool) {
        if let Some(&idx) = self.index.get(&page_id) {
            self.ring[idx].pinned = pinned;
        }
    }

    fn evict_victim(&mut self) -> Option<u64> {
        let n = self.ring.len();
        if n == 0 {
            return None;
        }
        // At most two full sweeps: sweep 1 clears reference bits, sweep 2 selects victim.
        for _ in 0..(n * 2) {
            if self.hand >= self.ring.len() {
                self.hand = 0;
            }
            let slot = &mut self.ring[self.hand];
            if slot.pinned {
                self.hand = (self.hand + 1) % n;
                continue;
            }
            if slot.referenced {
                slot.referenced = false;
                self.hand = (self.hand + 1) % n;
            } else {
                let victim = slot.page_id;
                self.remove(victim);
                return Some(victim);
            }
        }
        None
    }

    fn len(&self) -> usize {
        self.ring.len()
    }
}

#[derive(Default)]
pub struct LruTracker {
    order: VecDeque<u64>,
    pinned: HashMap<u64, bool>,
}

impl ReplacementTracker for LruTracker {
    fn admit(&mut self, page_id: u64) {
        if self.pinned.contains_key(&page_id) {
            self.touch(page_id);
            return;
        }
        self.pinned.insert(page_id, false);
        self.order.push_back(page_id);
    }

    fn touch(&mut self, page_id: u64) {
        if !self.pinned.contains_key(&page_id) {
            return;
        }
        if let Some(pos) = self.order.iter().position(|&id| id == page_id) {
            self.order.remove(pos);
            self.order.push_back(page_id);
        }
    }

    fn remove(&mut self, page_id: u64) {
        self.pinned.remove(&page_id);
        if let Some(pos) = self.order.iter().position(|&id| id == page_id) {
            self.order.remove(pos);
        }
    }

    fn set_pinned(&mut self, page_id: u64, is_pinned: bool) {
        if let Some(entry) = self.pinned.get_mut(&page_id) {
            *entry = is_pinned;
        }
    }

    fn evict_victim(&mut self) -> Option<u64> {
        let pos = self
            .order
            .iter()
            .position(|id| !self.pinned.get(id).copied().unwrap_or(false))?;
        let victim = self.order.remove(pos)?;
        self.pinned.remove(&victim);
        Some(victim)
    }

    fn len(&self) -> usize {
        self.pinned.len()
    }
}
