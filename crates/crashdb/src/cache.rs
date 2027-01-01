use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::events::{Event, Events};
use crate::format::Page;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CacheError<E> {
    AllInUse,
    Write(E),
}

#[derive(Debug)]
struct Frame {
    page: Arc<Page>,
    dirty: bool,
    prev: Option<usize>,
    next: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct PageCache {
    frames: Vec<Option<Frame>>,
    free: Vec<usize>,
    index: HashMap<u64, usize>,
    lru_head: Option<usize>,
    lru_tail: Option<usize>,
    events: Events,
}

impl PageCache {
    pub(crate) fn new(capacity: NonZeroUsize, events: Events) -> Self {
        let cap = capacity.get();
        let frames = (0..cap).map(|_| None).collect();
        let free = (0..cap).rev().collect();
        Self {
            frames,
            free,
            index: HashMap::with_capacity(cap),
            lru_head: None,
            lru_tail: None,
            events,
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    pub(crate) fn contains(&self, page_id: u64) -> bool {
        self.index.contains_key(&page_id)
    }

    pub(crate) fn get(&mut self, page_id: u64) -> Option<Arc<Page>> {
        let slot = *self.index.get(&page_id)?;
        let page = Arc::clone(&self.frames.get(slot)?.as_ref()?.page);
        self.move_to_tail(slot);
        Some(page)
    }

    pub(crate) fn put<E>(
        &mut self,
        page: Page,
        dirty: bool,
        mut write: impl FnMut(&Page) -> Result<(), E>,
    ) -> Result<(), CacheError<E>> {
        let page_id = page.page_id;
        if let Some(slot) = self.index.get(&page_id).copied()
            && let Some(frame) = self.frames.get_mut(slot).and_then(Option::as_mut)
        {
            frame.page = Arc::new(page);
            frame.dirty = dirty;
            self.move_to_tail(slot);
            return Ok(());
        }

        let slot = match self.free.pop() {
            Some(slot) => slot,
            None => self.evict_one(&mut write)?,
        };
        let Some(frame) = self.frames.get_mut(slot) else {
            return Err(CacheError::AllInUse);
        };
        *frame = Some(Frame {
            page: Arc::new(page),
            dirty,
            prev: None,
            next: None,
        });
        let _old = self.index.insert(page_id, slot);
        report(&self.events, "page_load", page_id);
        self.push_tail(slot);
        Ok(())
    }

    pub(crate) fn flush_dirty<E>(
        &mut self,
        mut write: impl FnMut(&Page) -> Result<(), E>,
    ) -> Result<(), E> {
        for frame in self.frames.iter_mut().flatten() {
            if frame.dirty {
                write(&frame.page)?;
                frame.dirty = false;
            }
        }
        Ok(())
    }

    pub(crate) fn remove(&mut self, page_id: u64) -> Option<Arc<Page>> {
        let slot = self.index.remove(&page_id)?;
        report(&self.events, "page_evict", page_id);
        self.unlink(slot);
        let page = self.frames.get_mut(slot)?.take().map(|frame| frame.page);
        self.free.push(slot);
        page
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(u64) -> bool) {
        let mut current = self.lru_head;
        while let Some(slot) = current {
            let (page_id, next) = match self.frames.get(slot).and_then(Option::as_ref) {
                Some(frame) => (frame.page.page_id, frame.next),
                None => break,
            };
            if !keep(page_id) {
                report(&self.events, "page_evict", page_id);
                self.unlink(slot);
                let _old_index = self.index.remove(&page_id);
                if let Some(frame) = self.frames.get_mut(slot) {
                    let _old = frame.take();
                }
                self.free.push(slot);
            }
            current = next;
        }
    }

    fn unlink(&mut self, slot: usize) {
        let Some((prev, next)) = self
            .frames
            .get_mut(slot)
            .and_then(Option::as_mut)
            .map(|frame| (frame.prev.take(), frame.next.take()))
        else {
            return;
        };
        match prev {
            Some(prev_slot) => {
                if let Some(Some(prev_frame)) = self.frames.get_mut(prev_slot) {
                    prev_frame.next = next;
                }
            }
            None => self.lru_head = next,
        }
        match next {
            Some(next_slot) => {
                if let Some(Some(next_frame)) = self.frames.get_mut(next_slot) {
                    next_frame.prev = prev;
                }
            }
            None => self.lru_tail = prev,
        }
    }

    fn push_tail(&mut self, slot: usize) {
        let tail = self.lru_tail;
        let Some(Some(frame)) = self.frames.get_mut(slot) else {
            return;
        };
        frame.prev = tail;
        frame.next = None;
        match tail {
            Some(tail_slot) => {
                if let Some(Some(tail_frame)) = self.frames.get_mut(tail_slot) {
                    tail_frame.next = Some(slot);
                }
            }
            None => self.lru_head = Some(slot),
        }
        self.lru_tail = Some(slot);
    }

    fn move_to_tail(&mut self, slot: usize) {
        if self.lru_tail == Some(slot) {
            return;
        }
        self.unlink(slot);
        self.push_tail(slot);
    }

    fn evict_one<E>(
        &mut self,
        write: &mut impl FnMut(&Page) -> Result<(), E>,
    ) -> Result<usize, CacheError<E>> {
        let mut current = self.lru_head;
        let victim = loop {
            let Some(slot) = current else {
                return Err(CacheError::AllInUse);
            };
            let Some(frame) = self.frames.get(slot).and_then(Option::as_ref) else {
                return Err(CacheError::AllInUse);
            };
            if Arc::strong_count(&frame.page) == 1 {
                break slot;
            }
            current = frame.next;
        };
        let evicted_id = match self.frames.get(victim).and_then(Option::as_ref) {
            Some(frame) => {
                if frame.dirty {
                    write(&frame.page).map_err(CacheError::Write)?;
                }
                frame.page.page_id
            }
            None => return Err(CacheError::AllInUse),
        };
        self.unlink(victim);
        let _old_index = self.index.remove(&evicted_id);
        report(&self.events, "page_evict", evicted_id);
        if let Some(frame) = self.frames.get_mut(victim) {
            let _old = frame.take();
        }
        Ok(victim)
    }
}

fn report(events: &Events, name: &str, page_id: u64) {
    events.emit(|| Event::new(name).number("page", page_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::PageType;

    fn cache(capacity: usize) -> PageCache {
        PageCache::new(NonZeroUsize::new(capacity).unwrap(), Events::default())
    }

    fn page(page_id: u64) -> Page {
        Page::new(PageType::Leaf, page_id, 0, 1)
    }

    #[test]
    fn put_and_get_keep_page_in_cache() {
        let mut cache = cache(2);
        assert_eq!(cache.len(), 0);
        assert!(!cache.contains(4));
        cache
            .put(page(4), false, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(4));
        assert_eq!(cache.get(4).unwrap().page_id, 4);
        assert_eq!(cache.get(9), None);
    }

    #[test]
    fn evicts_least_recently_used_unused_page() {
        let mut cache = cache(2);
        let mut writes = 0_u32;
        let mut write = |_: &Page| {
            writes = writes.saturating_add(1);
            Ok::<(), ()>(())
        };
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(2), false, &mut write).unwrap();
        let _used = cache.get(1).unwrap();
        cache.put(page(3), false, &mut write).unwrap();
        assert!(cache.contains(1));
        assert!(!cache.contains(2));
        assert!(cache.contains(3));
        assert_eq!(writes, 0);
    }

    fn assert_lru_invariants(cache: &PageCache, expected_lru_to_mru: &[u64]) {
        assert_eq!(cache.len(), expected_lru_to_mru.len());
        assert_eq!(
            cache.free.len().saturating_add(cache.len()),
            cache.frames.len()
        );
        for &slot in &cache.free {
            assert!(cache.frames[slot].is_none());
        }
        let mut forward = Vec::new();
        let mut current = cache.lru_head;
        let mut prev_seen = None;
        while let Some(slot) = current {
            let frame = cache.frames[slot].as_ref().unwrap();
            assert_eq!(frame.prev, prev_seen);
            forward.push(frame.page.page_id);
            prev_seen = Some(slot);
            current = frame.next;
        }
        assert_eq!(prev_seen, cache.lru_tail);
        assert_eq!(forward, expected_lru_to_mru);

        let mut backward = Vec::new();
        let mut current = cache.lru_tail;
        let mut next_seen = None;
        while let Some(slot) = current {
            let frame = cache.frames[slot].as_ref().unwrap();
            assert_eq!(frame.next, next_seen);
            backward.push(frame.page.page_id);
            next_seen = Some(slot);
            current = frame.prev;
        }
        assert_eq!(next_seen, cache.lru_head);
        backward.reverse();
        assert_eq!(backward, expected_lru_to_mru);
    }

    #[test]
    fn evicts_in_insertion_order_without_tick_ties() {
        let mut cache = cache(2);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[1]);
        cache.put(page(2), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[1, 2]);
        cache.put(page(3), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[2, 3]);
    }

    #[test]
    fn pinned_head_is_skipped_without_corrupting_lru_order() {
        let mut cache = cache(3);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(2), false, &mut write).unwrap();
        cache.put(page(3), false, &mut write).unwrap();
        let held_head = cache.get(1).unwrap();
        drop(cache.get(2).unwrap());
        drop(cache.get(3).unwrap());
        assert_lru_invariants(&cache, &[1, 2, 3]);

        cache.put(page(4), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[1, 3, 4]);

        let held_middle = cache.get(3).unwrap();
        drop(cache.get(4).unwrap());
        drop(held_head);
        let held_head = cache.get(1).unwrap();
        drop(cache.get(3).unwrap());
        drop(cache.get(4).unwrap());
        assert_lru_invariants(&cache, &[1, 3, 4]);

        cache.put(page(5), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[1, 3, 5]);

        drop(held_head);
        drop(held_middle);
        cache.put(page(6), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[3, 5, 6]);
    }

    #[test]
    fn dirty_pinned_head_is_not_written_until_unpinned() {
        let mut cache = cache(2);
        let mut written = Vec::new();
        cache
            .put(page(1), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        cache
            .put(page(2), false, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        let held = cache.get(1).unwrap();
        drop(cache.get(2).unwrap());
        assert_lru_invariants(&cache, &[1, 2]);

        cache
            .put(page(3), false, |p: &Page| {
                written.push(p.page_id);
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(written, Vec::<u64>::new());
        assert_lru_invariants(&cache, &[1, 3]);

        drop(held);
        let err = cache.put(page(4), false, |_: &Page| Err("disk full"));
        assert_eq!(err, Err(CacheError::Write("disk full")));
        assert_lru_invariants(&cache, &[1, 3]);

        cache
            .put(page(4), false, |p: &Page| {
                written.push(p.page_id);
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(written, [1]);
        assert_lru_invariants(&cache, &[3, 4]);
    }

    #[test]
    fn replace_remove_and_retain_preserve_lru_and_free_slots() {
        let mut cache = cache(3);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(2), false, &mut write).unwrap();
        cache.put(page(3), false, &mut write).unwrap();
        cache.put(page(1), true, &mut write).unwrap();
        assert_lru_invariants(&cache, &[2, 3, 1]);

        assert_eq!(cache.remove(2).map(|p| p.page_id), Some(2));
        assert_lru_invariants(&cache, &[3, 1]);
        cache.put(page(4), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[3, 1, 4]);

        cache.retain(|id| id == 1);
        assert_lru_invariants(&cache, &[1]);
        cache.put(page(5), false, &mut write).unwrap();
        cache.put(page(6), false, &mut write).unwrap();
        assert_lru_invariants(&cache, &[1, 5, 6]);
        assert_eq!(cache.remove(6).map(|p| p.page_id), Some(6));
        assert_lru_invariants(&cache, &[1, 5]);
        assert_eq!(cache.remove(1).map(|p| p.page_id), Some(1));
        assert_lru_invariants(&cache, &[5]);
        assert_eq!(cache.remove(5).map(|p| p.page_id), Some(5));
        assert_lru_invariants(&cache, &[]);
    }

    #[test]
    fn page_in_use_is_not_evicted() {
        let mut cache = cache(2);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(2), false, &mut write).unwrap();
        let held = cache.get(1).unwrap();
        cache.put(page(3), false, &mut write).unwrap();
        assert!(cache.contains(1), "a page in use was evicted");
        assert!(!cache.contains(2));
        assert_eq!(held.page_id, 1);

        let held_two = cache.get(3).unwrap();
        assert_eq!(
            cache.put(page(4), false, &mut write),
            Err(CacheError::AllInUse)
        );
        assert!(cache.contains(1) && cache.contains(3));
        assert_eq!((held.page_id, held_two.page_id), (1, 3));
    }

    #[test]
    fn dirty_page_is_written_before_eviction() {
        let mut cache = cache(1);
        let mut written = Vec::new();
        cache
            .put(page(1), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        let mut write = |p: &Page| {
            written.push(p.page_id);
            Ok::<(), ()>(())
        };
        cache.put(page(2), false, &mut write).unwrap();
        assert_eq!(written, [1]);
        assert!(!cache.contains(1));
        assert!(cache.contains(2));
    }

    #[test]
    fn failed_write_keeps_dirty_page_in_cache() {
        let mut cache = cache(1);
        cache
            .put(page(1), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        let mut write = |_: &Page| Err::<(), &'static str>("disk full");
        assert_eq!(
            cache.put(page(2), false, &mut write),
            Err(CacheError::Write("disk full"))
        );
        assert!(cache.contains(1));
        assert!(!cache.contains(2));
        assert_eq!(cache.len(), 1);

        let mut written = Vec::new();
        let mut write = |p: &Page| {
            written.push(p.page_id);
            Ok::<(), ()>(())
        };
        cache.put(page(2), false, &mut write).unwrap();
        assert_eq!(written, [1]);
    }

    #[test]
    fn flush_writes_only_dirty_pages_and_clears_their_flag() {
        let mut cache = cache(3);
        let mut writes = Vec::new();
        cache
            .put(page(1), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        cache
            .put(page(2), false, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        cache
            .put(page(3), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        cache
            .flush_dirty(|p: &Page| {
                writes.push(p.page_id);
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(writes, [1, 3]);
        writes.clear();
        cache
            .flush_dirty(|p: &Page| {
                writes.push(p.page_id);
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(writes.len(), 0);

        let mut evicted = Vec::new();
        let mut write = |p: &Page| {
            evicted.push(p.page_id);
            Ok::<(), ()>(())
        };
        let _one = cache.get(1).unwrap();
        let _two = cache.get(2).unwrap();
        cache.put(page(4), false, &mut write).unwrap();
        assert_eq!(evicted.len(), 0);
    }

    #[test]
    fn failed_flush_leaves_current_page_dirty() {
        let mut cache = cache(2);
        cache
            .put(page(1), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        cache
            .put(page(2), true, |_: &Page| Ok::<(), ()>(()))
            .unwrap();
        let mut attempts = Vec::new();
        let result = cache.flush_dirty(|p: &Page| {
            attempts.push(p.page_id);
            if p.page_id == 2 {
                Err("awaria")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("awaria"));
        assert_eq!(attempts, [1, 2]);
        let mut writes = Vec::new();
        cache
            .flush_dirty(|p: &Page| {
                writes.push(p.page_id);
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(writes, [2]);
    }

    #[test]
    fn replacing_same_page_does_not_evict_another() {
        let mut cache = cache(1);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(1), true, &mut write).unwrap();
        assert_eq!(cache.get(1).unwrap().page_id, 1);
        assert_eq!(cache.len(), 1);
        let mut written = Vec::new();
        cache
            .put(page(2), false, |p: &Page| {
                written.push(p.page_id);
                Ok::<(), ()>(())
            })
            .unwrap();
        assert_eq!(written, [1], "the replaced page kept its dirty state");
    }

    #[test]
    fn remove_and_retain_drop_pages_without_writing() {
        let mut cache = cache(3);
        let mut write = |_: &Page| Ok::<(), ()>(());
        for id in [1, 2, 3] {
            cache.put(page(id), true, &mut write).unwrap();
        }
        assert_eq!(cache.remove(2).map(|p| p.page_id), Some(2));
        assert!(!cache.contains(2));
        assert_eq!(cache.remove(2), None);
        cache.retain(|id| id == 3);
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(3));
    }
}
