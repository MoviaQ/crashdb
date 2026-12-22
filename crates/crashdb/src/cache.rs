//! Cache stron o stałej liczbie ramek.
//!
//! Ramka trzyma stronę i informację, czy jest brudna. Strona w użyciu (ktoś
//! trzyma [`Arc`] zwrócony przez [`PageCache::get`]) nie jest wypychana.
//! Wypychanie brudnej strony najpierw ją zapisuje; gdy zapis się nie uda,
//! ramka zostaje w cache, żeby zmiany nie zginęły.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::format::Page;

/// Błąd operacji na cache stron.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CacheError<E> {
    /// Wszystkie ramki są w użyciu, więc nie ma czego wypchnąć.
    AllInUse,
    /// Zapis wypychanej brudnej strony się nie udał.
    Write(E),
}

#[derive(Debug)]
struct Frame {
    page: Arc<Page>,
    dirty: bool,
    last_used: u64,
}

/// Cache stron o stałej liczbie ramek i polityce LRU (najdawniej użyta wypada).
#[derive(Debug)]
pub(crate) struct PageCache {
    frames: Vec<Option<Frame>>,
    index: HashMap<u64, usize>,
    tick: u64,
}

impl PageCache {
    /// Tworzy pusty cache z podaną liczbą ramek.
    pub(crate) fn new(capacity: NonZeroUsize) -> Self {
        let frames = (0..capacity.get()).map(|_| None).collect();
        Self {
            frames,
            index: HashMap::new(),
            tick: 0,
        }
    }

    /// Liczba stron obecnie trzymanych w cache.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    /// Czy strona o podanym numerze jest w cache.
    #[cfg(test)]
    pub(crate) fn contains(&self, page_id: u64) -> bool {
        self.index.contains_key(&page_id)
    }

    /// Zwraca stronę i oznacza ją jako używaną teraz.
    ///
    /// Dopóki ktoś trzyma zwrócony [`Arc`], ramka nie zostanie wypchnięta.
    pub(crate) fn get(&mut self, page_id: u64) -> Option<Arc<Page>> {
        let slot = *self.index.get(&page_id)?;
        let tick = self.tick.saturating_add(1);
        let frame = self.frames.get_mut(slot)?.as_mut()?;
        frame.last_used = tick;
        self.tick = tick;
        Some(Arc::clone(&frame.page))
    }

    /// Wkłada stronę do cache, zastępując poprzednią o tym samym numerze.
    ///
    /// Gdy brakuje wolnej ramki, wypycha najdawniej używaną stronę, której
    /// nikt nie trzyma. Brudną stronę najpierw zapisuje przez `write`; błąd
    /// zapisu zostawia ją w cache i wraca do wywołującego.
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
        self.tick = tick;
        Ok(())
    }

    /// Zapisuje wszystkie brudne strony przez `write` i oznacza je jako czyste.
    ///
    /// Po błędzie zapisu strona, której się nie udało zapisać, zostaje brudna.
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

    /// Usuwa stronę z cache, nie zapisując jej. Zwraca ją, jeśli była w cache.
    pub(crate) fn remove(&mut self, page_id: u64) -> Option<Arc<Page>> {
        let slot = self.index.remove(&page_id)?;
        self.frames.get_mut(slot)?.take().map(|frame| frame.page)
    }

    /// Zostawia w cache tylko strony, dla których `keep` zwraca `true`.
    pub(crate) fn retain(&mut self, keep: impl Fn(u64) -> bool) {
        let Self { frames, index, .. } = self;
        index.retain(|page_id, slot| {
            if keep(*page_id) {
                return true;
            }
            if let Some(frame) = frames.get_mut(*slot) {
                let _old = frame.take();
            }
            false
        });
    }

    /// Wypycha najdawniej używaną stronę, której nikt nie trzyma.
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
        if let Some(frame) = self.frames.get_mut(slot) {
            let _old = frame.take();
        }
        Ok(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::PageType;

    fn cache(capacity: usize) -> PageCache {
        PageCache::new(NonZeroUsize::new(capacity).unwrap())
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
        // Po wyczerpaniu licznika czasu wszystkie ramki mają ten sam znacznik.
        cache.tick = u64::MAX.saturating_sub(1);
        let mut write = |_: &Page| Ok::<(), ()>(());
        cache.put(page(1), false, &mut write).unwrap();
        cache.put(page(2), false, &mut write).unwrap();
        cache.put(page(3), false, &mut write).unwrap();
        assert!(!cache.contains(1), "przy remisie wypada pierwsza ramka");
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
        assert!(cache.contains(1), "strona w użyciu została wypchnięta");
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
        let mut write = |_: &Page| Err::<(), &'static str>("dysk pełny");
        assert_eq!(
            cache.put(page(2), false, &mut write),
            Err(CacheError::Write("dysk pełny"))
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

        // Po udanym flushu strona jest czysta, więc wypchnięcie jej nic nie zapisuje.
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
        assert_eq!(written, [1], "zastąpiona strona zachowała brudny stan");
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
