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
    last_used: u64,
}

#[derive(Debug)]
pub(crate) struct PageCache {
    frames: Vec<Option<Frame>>,
    index: HashMap<u64, usize>,
    tick: u64,
    events: Events,
}

impl PageCache {
    pub(crate) fn new(capacity: NonZeroUsize, events: Events) -> Self {
        let frames = (0..capacity.get()).map(|_| None).collect();
        Self {
            frames,
            index: HashMap::new(),
            tick: 0,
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
        let tick = self.tick.saturating_add(1);
        let frame = self.frames.get_mut(slot)?.as_mut()?;
        frame.last_used = tick;
        self.tick = tick;
        Some(Arc::clone(&frame.page))
    }

    pub(crate) fn put<E>(
        &mut self,
        page: Page,
        dirty: bool,
        mut write: impl FnMut(&Page) -> Result<(), E>,
    ) -> Result<(), CacheError<E>> {
        let page_id = page.page_id;
        let tick = self.tick.saturating_add(1);
        if let Some(slot) = self.index.get(&page_id).copied()
            && let Some(frame) = self.frames.get_mut(slot).and_then(Option::as_mut)
        {
            frame.page = Arc::new(page);
            frame.dirty = dirty;
            frame.last_used = tick;
            self.tick = tick;
            return Ok(());
        }

        let slot = match self.frames.iter().position(Option::is_none) {
            Some(slot) => slot,
            None => self.evict_one(&mut write)?,
        };
        let Some(frame) = self.frames.get_mut(slot) else {
            return Err(CacheError::AllInUse);
        };
        *frame = Some(Frame {
            page: Arc::new(page),
            dirty,
            last_used: tick,
        });
        let _old = self.index.insert(page_id, slot);
        report(&self.events, "page_load", page_id);
        self.tick = tick;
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
        self.frames.get_mut(slot)?.take().map(|frame| frame.page)
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(u64) -> bool) {
        let mut dropped: Vec<u64> = self.index.keys().copied().filter(|id| !keep(*id)).collect();
        dropped.sort_unstable();
        for page_id in dropped {
            let _old = self.remove(page_id);
        }
    }

    fn evict_one<E>(
        &mut self,
        write: &mut impl FnMut(&Page) -> Result<(), E>,
    ) -> Result<usize, CacheError<E>> {
        let mut victim: Option<(usize, u64)> = None;
        for (slot, frame) in self.frames.iter().enumerate() {
            let Some(frame) = frame else {
                continue;
            };
            if Arc::strong_count(&frame.page) != 1 {
                continue;
            }
            if victim.is_none_or(|(_, last_used)| frame.last_used < last_used) {
                victim = Some((slot, frame.last_used));
            }
        }
        let (slot, _last_used) = victim.ok_or(CacheError::AllInUse)?;
        let evicted_id = match self.frames.get(slot) {
            Some(Some(frame)) => {
                if frame.dirty {
                    write(&frame.page).map_err(CacheError::Write)?;
                }
                frame.page.page_id
            }
            _ => return Err(CacheError::AllInUse),
        };
        let _old_index = self.index.remove(&evicted_id);
        report(&self.events, "page_evict", evicted_id);
        if let Some(frame) = self.frames.get_mut(slot) {
            let _old = frame.take();
        }
        Ok(slot)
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

    #[test]
    fn eviction_tie_uses_frame_order() {
        let mut cache = cache(2);
        cache.tick = u64::MAX.saturating_sub(1);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(2), false, &mut write).unwrap();
        cache.put(page(3), false, &mut write).unwrap();
        assert!(!cache.contains(1), "the first frame is evicted on a tie");
        assert!(cache.contains(2) && cache.contains(3));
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
