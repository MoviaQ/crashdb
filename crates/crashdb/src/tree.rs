mod node;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, btree_map};
use std::error::Error;
use std::fmt;
use std::iter::Peekable;
use std::num::NonZeroUsize;
use std::ops::{Bound, Range, RangeBounds};
use std::sync::Arc;

#[cfg(feature = "test-breakage")]
use crate::breakage::{self, Breakage};
use crate::cache::PageCache;
use crate::disk::DiskFile;
use crate::events::Events;
use crate::format::{PAGE_BODY_SIZE, PAGE_HEADER_SIZE, PAGE_SIZE, Page, PageType};
use crate::store::{FIRST_PAGE_ID, StoreError, page_offset, read_page, write_page};
use node::{Entry, Node, build, cmp_prefixed, divide, read_leaf_cell_ranges, shortest_separator};

pub const MAX_KEY_LEN: usize = 128;

pub const MAX_VALUE_LEN: usize = 1024;

const MAX_DEPTH: usize = 64;

const MAX_PATH_LEN: usize = MAX_DEPTH.saturating_add(1);

const NO_CHILDREN: &str = "internal page has no children";
const MANY_PATHS: &str = "more than one path leads to it";
const OUTSIDE_RANGE: &str = "key outside the range given by the higher page";
const TOO_DEEP: &str = "the tree is too deep";
const NOT_VISITED: &str = "a page below it was read before it was checked";
const CYCLE: &str = "the tree leads from it back to itself";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeError {
    KeyTooLong { len: usize },
    ValueTooLong { len: usize },
    CorruptPage { page_id: u64, reason: &'static str },
    MissingPage { page_id: u64 },
    PageIdsExhausted,
}

impl fmt::Display for TreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut over_limit = |what: &str, len: usize, max: usize| {
            let excess = len.saturating_sub(max);
            write!(
                f,
                "{what} has {len} B, the limit is {max} B ({excess} B too many)"
            )
        };
        match self {
            Self::KeyTooLong { len } => over_limit("key", *len, MAX_KEY_LEN),
            Self::ValueTooLong { len } => over_limit("value", *len, MAX_VALUE_LEN),
            Self::CorruptPage { page_id, reason } => {
                write!(f, "corrupt page {page_id}: {reason}")
            }
            Self::MissingPage { page_id } => {
                write!(f, "the tree leads to page {page_id}, which does not exist")
            }
            Self::PageIdsExhausted => write!(f, "page numbers are exhausted"),
        }
    }
}

impl Error for TreeError {}

const DIFFERENT_DEPTHS: &str = "leaves are at different depths";

#[derive(Debug)]
enum Mode {
    Unwalked { page_count: u64 },
    Walked { ids: HashSet<u64> },
}

#[derive(Debug)]
struct Pages {
    generation: u64,
    mode: Mode,
    places: HashMap<u64, Option<Place>>,
    internal: HashMap<u64, Subtree>,
    leaf_depth: Option<usize>,
}

impl Pages {
    fn unwalked(generation: u64, page_count: u64) -> Self {
        Self {
            generation,
            mode: Mode::Unwalked { page_count },
            places: HashMap::new(),
            internal: HashMap::new(),
            leaf_depth: None,
        }
    }

    fn walked(generation: u64, ids: HashSet<u64>) -> Self {
        Self {
            generation,
            mode: Mode::Walked { ids },
            places: HashMap::new(),
            internal: HashMap::new(),
            leaf_depth: None,
        }
    }

    #[cfg(test)]
    fn walked_ids(&mut self) -> Option<&mut HashSet<u64>> {
        match &mut self.mode {
            Mode::Walked { ids } => Some(ids),
            Mode::Unwalked { .. } => None,
        }
    }

    fn contains(&self, page_id: u64) -> bool {
        match &self.mode {
            Mode::Unwalked { page_count } => (FIRST_PAGE_ID..*page_count).contains(&page_id),
            Mode::Walked { ids } => ids.contains(&page_id),
        }
    }

    fn check_id(&self, page_id: u64) -> Result<(), StoreError> {
        if self.contains(page_id) {
            return Ok(());
        }
        Err(match &self.mode {
            Mode::Unwalked { page_count } => StoreError::PageOutOfRange {
                page_id,
                page_count: *page_count,
            },
            Mode::Walked { .. } => TreeError::MissingPage { page_id }.into(),
        })
    }

    fn check_generation(&self, page: &Page) -> Result<(), StoreError> {
        self.check_generation_values(page.page_id, page.generation)
    }

    fn check_generation_values(&self, page_id: u64, page_gen: u64) -> Result<(), StoreError> {
        check_generation_values(page_id, page_gen, self.generation)
    }

    fn root(&self, page_id: u64) -> Option<(Option<Place>, Subtree)> {
        (!self.places.contains_key(&page_id)).then(|| (None, Subtree::whole(page_id)))
    }

    fn child(
        &self,
        parent: Node<'_>,
        index: usize,
    ) -> Result<Option<(Option<Place>, Subtree)>, TreeError> {
        let page_id = parent.child(index)?;
        let place = Some(Place {
            parent: parent.page_id(),
            index,
        });
        match self.places.get(&page_id) {
            Some(known) if *known == place => return Ok(None),
            Some(_) => {
                return Err(TreeError::CorruptPage {
                    page_id,
                    reason: MANY_PATHS,
                });
            }
            None => {}
        }
        let Some(subtree) = self.internal.get(&parent.page_id()) else {
            return Err(parent.corrupt(NOT_VISITED));
        };
        Ok(Some((place, subtree.child(parent, index)?)))
    }

    fn add(
        &mut self,
        page: &Page,
        place: Option<Place>,
        subtree: Subtree,
    ) -> Result<(), StoreError> {
        self.add_node(Node::new(page), place, subtree)
    }

    fn add_node(
        &mut self,
        node: Node<'_>,
        place: Option<Place>,
        subtree: Subtree,
    ) -> Result<(), StoreError> {
        check_node(node, &node.entries()?, &subtree)?;
        if node.page_type() == PageType::Leaf {
            match self.leaf_depth {
                Some(depth) if depth != subtree.depth => {
                    return Err(node.corrupt(DIFFERENT_DEPTHS).into());
                }
                Some(_) => {}
                None => self.leaf_depth = Some(subtree.depth),
            }
        }
        let _new = self.places.insert(node.page_id(), place);
        if node.page_type() == PageType::Internal {
            let _new = self.internal.insert(node.page_id(), subtree);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    parent: u64,
    index: usize,
}

fn check_generation(page: &Page, generation: u64) -> Result<(), StoreError> {
    check_generation_values(page.page_id, page.generation, generation)
}

fn check_generation_values(
    page_id: u64,
    page_generation: u64,
    generation: u64,
) -> Result<(), StoreError> {
    if page_generation > generation {
        return Err(StoreError::PageNewerThanSuperblock {
            page_id,
            page: page_generation,
            superblock: generation,
        });
    }
    Ok(())
}

pub(crate) fn page_keys(page: &Page) -> Result<Vec<Vec<u8>>, TreeError> {
    let entries = Node::new(page).entries()?;
    Ok(entries.into_iter().map(|(key, _value)| key).collect())
}

#[derive(Debug)]
pub(crate) struct Tree {
    events: Events,
    root: u64,
    pending: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    live: Pages,
    cache: PageCache,
}

struct Pager<'a, F> {
    events: &'a Events,
    file: &'a mut F,
    cache: &'a mut PageCache,
}

impl<F: DiskFile> Pager<'_, F> {
    fn load(&mut self, page_id: u64) -> Result<Arc<Page>, StoreError> {
        if let Some(page) = self.cache.get(page_id) {
            return Ok(page);
        }
        let page = read_page(self.file, page_id)?;
        let Pager {
            file,
            cache,
            events,
        } = self;
        cache
            .put(page, false, |dirty| write_page(&mut **file, dirty, events))
            .map_err(StoreError::from)?;
        cache.get(page_id).ok_or(StoreError::CacheAllInUse)
    }

    fn load_live(&mut self, live: &Pages, page_id: u64) -> Result<Arc<Page>, StoreError> {
        live.check_id(page_id)?;
        let page = self.load(page_id)?;
        live.check_generation(&page)?;
        Ok(page)
    }

    fn load_root(&mut self, live: &mut Pages, page_id: u64) -> Result<Arc<Page>, StoreError> {
        let first_visit = live.root(page_id);
        self.load_visited(live, page_id, first_visit)
    }

    fn load_child(
        &mut self,
        live: &mut Pages,
        parent: Arc<Page>,
        index: usize,
    ) -> Result<Arc<Page>, StoreError> {
        let node = Node::new(&parent);
        let page_id = node.child(index)?;
        let first_visit = live.child(node, index)?;
        drop(parent);
        self.load_visited(live, page_id, first_visit)
    }

    fn load_visited(
        &mut self,
        live: &mut Pages,
        page_id: u64,
        first_visit: Option<(Option<Place>, Subtree)>,
    ) -> Result<Arc<Page>, StoreError> {
        let page = self.load_live(live, page_id)?;
        if let Some((place, subtree)) = first_visit {
            live.add(&page, place, subtree)?;
        }
        Ok(page)
    }

    fn put_dirty(&mut self, page: Page) -> Result<(), StoreError> {
        let Pager {
            file,
            cache,
            events,
        } = self;
        cache
            .put(page, true, |dirty| write_page(&mut **file, dirty, events))
            .map_err(StoreError::from)
    }

    fn flush_dirty(&mut self) -> Result<(), StoreError> {
        let Pager {
            file,
            cache,
            events,
        } = self;
        cache.flush_dirty(|dirty| write_page(&mut **file, dirty, events))
    }
}

impl Tree {
    pub(crate) fn new(
        root: u64,
        generation: u64,
        cache_frames: NonZeroUsize,
        events: Events,
    ) -> Self {
        Self {
            events: events.clone(),
            root,
            pending: BTreeMap::new(),
            live: Pages::walked(generation, HashSet::from([root])),
            cache: PageCache::new(cache_frames, events),
        }
    }

    pub(crate) fn open(
        root: u64,
        generation: u64,
        page_count: u64,
        cache_frames: NonZeroUsize,
        events: Events,
    ) -> Self {
        Self {
            events: events.clone(),
            root,
            pending: BTreeMap::new(),
            live: Pages::unwalked(generation, page_count),
            cache: PageCache::new(cache_frames, events),
        }
    }

    pub(crate) fn walk<F: DiskFile>(&mut self, file: &F) -> Result<(), StoreError> {
        if let Mode::Unwalked { .. } = &self.live.mode {
            let generation = self.live.generation;
            let live = verify_tree(self.root, file, &self.live, generation)?;
            self.live.mode = Mode::Walked { ids: live };
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn has_page(&self, page_id: u64) -> bool {
        self.live.contains(page_id)
    }

    pub(crate) fn get<F: DiskFile>(
        &mut self,
        file: &mut F,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, StoreError> {
        if let Some(value) = self.pending.get(key) {
            return Ok(value.clone());
        }
        let Tree {
            events,
            root,
            live,
            cache,
            ..
        } = self;
        let mut pager = Pager {
            events,
            file,
            cache,
        };
        let mut page = pager.load_root(live, *root)?;
        let mut path = [*root; MAX_PATH_LEN];
        let mut path_len = 1_usize;
        loop {
            let node = Node::new(&page);
            match node.page_type() {
                PageType::Leaf => {
                    let index = node.count_while(key, Ordering::is_lt)?;
                    if index == node.len()? {
                        return Ok(None);
                    }
                    return Ok(node.value_if_key_eq(index, key)?.map(<[u8]>::to_vec));
                }
                PageType::Internal => {
                    let not_after = node.count_while(key, Ordering::is_le)?;
                    let Some(index) = not_after.checked_sub(1) else {
                        return Err(node.corrupt(NO_CHILDREN).into());
                    };
                    let child = node.child(index)?;
                    if path
                        .get(..path_len)
                        .is_some_and(|seen| seen.contains(&child))
                    {
                        return Err(TreeError::CorruptPage {
                            page_id: child,
                            reason: CYCLE,
                        }
                        .into());
                    }
                    page = pager.load_child(live, page, index)?;
                    let Some(slot) = path.get_mut(path_len) else {
                        return Err(TreeError::CorruptPage {
                            page_id: child,
                            reason: TOO_DEEP,
                        }
                        .into());
                    };
                    *slot = child;
                    path_len = path_len.saturating_add(1);
                }
            }
        }
    }

    pub(crate) fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), TreeError> {
        check_key_len(key)?;
        if value.len() > MAX_VALUE_LEN {
            return Err(TreeError::ValueTooLong { len: value.len() });
        }
        let _previous = self.pending.insert(key.to_vec(), Some(value.to_vec()));
        Ok(())
    }

    pub(crate) fn insert_owned(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<(), TreeError> {
        check_key_len(&key)?;
        if value.len() > MAX_VALUE_LEN {
            return Err(TreeError::ValueTooLong { len: value.len() });
        }
        let _previous = self.pending.insert(key, Some(value));
        Ok(())
    }

    pub(crate) fn delete(&mut self, key: &[u8]) -> Result<(), TreeError> {
        check_key_len(key)?;
        let _previous = self.pending.insert(key.to_vec(), None);
        Ok(())
    }

    pub(crate) fn delete_owned(&mut self, key: Vec<u8>) -> Result<(), TreeError> {
        check_key_len(&key)?;
        let _previous = self.pending.insert(key, None);
        Ok(())
    }

    pub(crate) fn scan<'a, F: DiskFile>(
        &'a mut self,
        file: &'a mut F,
        range: impl RangeBounds<&'a [u8]>,
    ) -> Result<Scan<'a, F>, StoreError> {
        let start = range.start_bound().cloned();
        let key = match start {
            Bound::Included(key) | Bound::Excluded(key) => key,
            Bound::Unbounded => &[],
        };
        let end = range.end_bound().cloned();
        let Tree {
            root,
            pending,
            live,
            cache,
            events,
        } = &mut *self;
        let mut pager = Pager {
            events,
            file,
            cache,
        };
        let mut path: Vec<PathStep> = Vec::new();
        let mut page_id = *root;
        let mut page = pager.load_root(live, page_id)?;
        let first_leaf;
        let leaf_index;
        loop {
            let node = Node::new(&page);
            if node.page_type() == PageType::Internal {
                let not_after = node.count_while(key, Ordering::is_le)?;
                let Some(index) = not_after.checked_sub(1) else {
                    return Err(node.corrupt(NO_CHILDREN).into());
                };
                let child = node.child(index)?;
                path.push(PathStep { page_id, index });
                if path.iter().any(|step| step.page_id == child) {
                    return Err(TreeError::CorruptPage {
                        page_id: child,
                        reason: CYCLE,
                    }
                    .into());
                }
                page = pager.load_child(live, page, index)?;
                page_id = child;
            } else {
                leaf_index = match start {
                    Bound::Excluded(_) => node.count_while(key, Ordering::is_le)?,
                    Bound::Included(_) | Bound::Unbounded => {
                        node.count_while(key, Ordering::is_lt)?
                    }
                };
                first_leaf = page;
                break;
            }
        }
        for step in &mut path {
            step.index = step.index.saturating_add(1);
        }
        let mut key_buf = Vec::with_capacity(MAX_KEY_LEN);
        let active_leaf = activate_cached_leaf(first_leaf, leaf_index, &mut key_buf)?;
        let pending = pending
            .range::<[u8], _>((start, Bound::Unbounded))
            .peekable();
        Ok(Scan {
            pager,
            live,
            path,
            active_leaf,
            batch: ReadBatch::default(),
            key_buf,
            pending,
            end,
            done: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn rebuild<F: DiskFile>(
        &mut self,
        file: &mut F,
        generation: u64,
        free_ids: impl Iterator<Item = u64>,
    ) -> Result<Rebuilt, StoreError> {
        if self.pending.is_empty() {
            return Ok(Rebuilt {
                root: self.root,
                generation,
                added: Vec::new(),
                replaced: HashSet::new(),
            });
        }
        let Tree {
            root,
            pending,
            live,
            cache,
            events,
        } = self;
        let pager = Pager {
            events,
            file,
            cache,
        };
        rebuild_parts(pager, root, pending, live, generation, free_ids, None)
    }

    pub(crate) fn rebuild_in_range<F: DiskFile>(
        &mut self,
        file: &mut F,
        generation: u64,
        old_page_count: u64,
        drop_range: Option<(&[u8], &[u8])>,
    ) -> Result<Rebuilt, StoreError> {
        let drop_range = drop_range.filter(|&(start, end)| start < end);
        if self.pending.is_empty() && drop_range.is_none() {
            return Ok(Rebuilt {
                root: self.root,
                generation,
                added: Vec::new(),
                replaced: HashSet::new(),
            });
        }
        let Tree {
            root,
            pending,
            live,
            cache,
            events,
        } = self;
        let live: &Pages = live;
        let free_ids = (FIRST_PAGE_ID..old_page_count)
            .filter(move |id| !live.contains(*id))
            .chain(old_page_count..u64::MAX);
        let pager = Pager {
            events,
            file,
            cache,
        };
        rebuild_parts(pager, root, pending, live, generation, free_ids, drop_range)
    }

    pub(crate) fn flush_pages<F: DiskFile>(&mut self, file: &mut F) -> Result<(), StoreError> {
        let mut pager = Pager {
            events: &self.events,
            file,
            cache: &mut self.cache,
        };
        pager.flush_dirty()
    }

    pub(crate) fn install(&mut self, rebuilt: Rebuilt) {
        let mut replaced: Vec<u64> = rebuilt.replaced.iter().copied().collect();
        replaced.sort_unstable();
        for page_id in replaced {
            let _old = self.cache.remove(page_id);
        }
        let Pages {
            generation,
            mode,
            places,
            internal,
            leaf_depth,
        } = &mut self.live;
        if let Mode::Walked { ids } = mode {
            for page_id in &rebuilt.replaced {
                let _removed = ids.remove(page_id);
            }
            ids.extend(rebuilt.added);
        }
        places.clear();
        internal.clear();
        *leaf_depth = None;
        *generation = rebuilt.generation;
        self.root = rebuilt.root;
        self.pending.clear();
    }

    pub(crate) fn discard_uncommitted(&mut self) {
        let live = &self.live;
        self.cache.retain(|id| live.contains(id));
    }

    pub(crate) fn check<F: DiskFile>(
        &mut self,
        file: &mut F,
        generation: u64,
    ) -> Result<(), StoreError> {
        let Mode::Walked { ids } = &self.live.mode else {
            return self.walk(file);
        };
        let seen = verify_tree(self.root, file, &self.live, generation)?;
        if let Some(page_id) = ids.iter().copied().find(|id| !seen.contains(id)) {
            return Err(TreeError::CorruptPage {
                page_id,
                reason: "no path leads to it",
            }
            .into());
        }
        self.live.generation = generation;
        Ok(())
    }
}

fn verify_tree<F: DiskFile>(
    root: u64,
    file: &F,
    live: &Pages,
    generation: u64,
) -> Result<HashSet<u64>, StoreError> {
    let mut seen = HashSet::new();
    let mut leaf_depth = None;
    let mut to_visit = vec![Subtree::whole(root)];
    while let Some(subtree) = to_visit.pop() {
        live.check_id(subtree.page_id)?;
        let page = read_page(file, subtree.page_id)?;
        check_generation(&page, generation)?;
        let node = Node::new(&page);
        if !seen.insert(subtree.page_id) {
            return Err(node.corrupt(MANY_PATHS).into());
        }
        let entries = node.entries()?;
        check_node(node, &entries, &subtree)?;
        match node.page_type() {
            PageType::Leaf => {
                if *leaf_depth.get_or_insert(subtree.depth) != subtree.depth {
                    return Err(node.corrupt(DIFFERENT_DEPTHS).into());
                }
            }
            PageType::Internal => {
                for index in 0..entries.len() {
                    to_visit.push(subtree.child(node, index)?);
                }
            }
        }
    }
    Ok(seen)
}

fn check_key_len(key: &[u8]) -> Result<(), TreeError> {
    if key.len() > MAX_KEY_LEN {
        return Err(TreeError::KeyTooLong { len: key.len() });
    }
    Ok(())
}

struct PathStep {
    page_id: u64,
    index: usize,
}

type Change<'t> = (&'t [u8], Option<&'t [u8]>);

#[cfg(test)]
type OwnedEntry = (Vec<u8>, Vec<u8>);

type Child = (Vec<u8>, [u8; 8]);

enum OldPage {
    Leaf(Vec<(Vec<u8>, Vec<u8>)>),
    Internal(Vec<(Vec<u8>, u64)>),
}

fn as_entries(children: &[Child]) -> Vec<Entry<'_>> {
    children
        .iter()
        .map(|(key, id)| (key.clone(), id.as_slice()))
        .collect()
}

fn entries_from_owned(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<Entry<'_>> {
    entries
        .iter()
        .map(|(key, value)| (key.clone(), value.as_slice()))
        .collect()
}

pub(crate) struct Rebuilt {
    pub(crate) root: u64,
    pub(crate) generation: u64,
    pub(crate) added: Vec<u64>,
    pub(crate) replaced: HashSet<u64>,
}

type DropRange<'a> = (&'a [u8], &'a [u8]);

#[derive(Clone, Copy)]
struct SubtreeBounds<'a> {
    lower: &'a [u8],
    upper: Option<&'a [u8]>,
    drop: Option<DropRange<'a>>,
}

impl<'a> SubtreeBounds<'a> {
    fn whole(drop: Option<DropRange<'a>>) -> Self {
        Self {
            lower: &[],
            upper: None,
            drop,
        }
    }

    fn is_dropped(self) -> bool {
        self.drop.is_some_and(|(drop_start, drop_end)| {
            drop_start <= self.lower && self.upper.is_some_and(|u| u <= drop_end)
        })
    }

    fn child(self, lower: &'a [u8], upper: Option<&'a [u8]>) -> Self {
        let drop = self
            .drop
            .filter(|&(start, end)| lower < end && upper.is_none_or(|u| start < u));
        Self { lower, upper, drop }
    }

    fn drops_key(self, key: &[u8]) -> bool {
        self.drop
            .is_some_and(|(start, end)| key >= start && key < end)
    }
}

fn rebuild_parts<F: DiskFile, I: Iterator<Item = u64>>(
    pager: Pager<'_, F>,
    root: &mut u64,
    pending: &mut BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    live: &Pages,
    generation: u64,
    free_ids: I,
    drop_range: Option<DropRange<'_>>,
) -> Result<Rebuilt, StoreError> {
    let old_root = *root;
    let changes: Vec<Change<'_>> = pending
        .iter()
        .map(|(key, value)| (key.as_slice(), value.as_deref()))
        .collect();
    let mut rebuild = Rebuild {
        pager,
        live,
        generation,
        free_ids,
        #[cfg(feature = "test-breakage")]
        reuse: Vec::new(),
        added: Vec::new(),
        replaced: HashSet::new(),
    };
    match rebuild.build(old_root, &changes, drop_range) {
        Ok(new_root) => Ok(Rebuilt {
            root: new_root,
            generation: rebuild.generation,
            added: std::mem::take(&mut rebuild.added),
            replaced: std::mem::take(&mut rebuild.replaced),
        }),
        Err(err) => {
            let Rebuild { pager, live, .. } = rebuild;
            pager.cache.retain(|id| live.contains(id));
            Err(err)
        }
    }
}

struct Rebuild<'a, 'b, F, I> {
    pager: Pager<'a, F>,
    live: &'b Pages,
    generation: u64,
    free_ids: I,
    #[cfg(feature = "test-breakage")]
    reuse: Vec<u64>,
    added: Vec<u64>,
    replaced: HashSet<u64>,
}

impl<F: DiskFile, I: Iterator<Item = u64>> Rebuild<'_, '_, F, I> {
    fn build(
        &mut self,
        old_root: u64,
        changes: &[Change<'_>],
        drop_range: Option<DropRange<'_>>,
    ) -> Result<u64, StoreError> {
        let mut top = self.subtree(old_root, changes, SubtreeBounds::whole(drop_range))?;
        while top.len() > 1 {
            let parts = self.write(PageType::Internal, old_root, &as_entries(&top), top.len())?;
            if parts.len() >= top.len() {
                return Err(TreeError::CorruptPage {
                    page_id: old_root,
                    reason: "the page split does not finish",
                }
                .into());
            }
            top = parts;
        }
        match top.first() {
            Some((_, id)) => self.drop_single_child_roots(u64::from_le_bytes(*id)),
            None => self.add_page(PageType::Leaf, &[]),
        }
    }

    fn drop_subtree(&mut self, page_id: u64) -> Result<(), StoreError> {
        let mut stack = vec![page_id];
        while let Some(id) = stack.pop() {
            let page = self.pager.load_live(self.live, id)?;
            let node = Node::new(&page);
            if !self.replaced.insert(id) {
                return Err(node.corrupt(CYCLE).into());
            }
            #[cfg(feature = "test-breakage")]
            if breakage::armed(Breakage::EarlyOldPageReuse) {
                self.reuse.push(id);
            }
            if node.page_type() == PageType::Internal {
                for index in 0..node.len()? {
                    stack.push(node.child(index)?);
                }
            }
        }
        Ok(())
    }

    fn subtree(
        &mut self,
        page_id: u64,
        changes: &[Change<'_>],
        bounds: SubtreeBounds<'_>,
    ) -> Result<Vec<Child>, StoreError> {
        if bounds.is_dropped() {
            self.drop_subtree(page_id)?;
            return Ok(Vec::new());
        }
        let old = {
            let page = self.pager.load_live(self.live, page_id)?;
            let node = Node::new(&page);
            let is_new = self.replaced.insert(page_id);
            if !is_new {
                return Err(node.corrupt(CYCLE).into());
            }
            #[cfg(feature = "test-breakage")]
            if breakage::armed(Breakage::EarlyOldPageReuse) {
                self.reuse.push(page_id);
            }
            match node.page_type() {
                PageType::Leaf => OldPage::Leaf(
                    node.entries()?
                        .into_iter()
                        .map(|(key, value)| (key, value.to_vec()))
                        .collect(),
                ),
                PageType::Internal => {
                    let len = node.len()?;
                    let children = (0..len)
                        .map(|index| Ok((node.entry(index)?.0, node.child(index)?)))
                        .collect::<Result<Vec<_>, TreeError>>()?;
                    OldPage::Internal(children)
                }
            }
        };

        match old {
            OldPage::Leaf(old_entries) => self.rebuild_leaf(page_id, old_entries, changes, bounds),
            OldPage::Internal(children) => {
                self.rebuild_internal(page_id, &children, changes, bounds)
            }
        }
    }

    fn rebuild_leaf(
        &mut self,
        page_id: u64,
        old_entries: Vec<(Vec<u8>, Vec<u8>)>,
        changes: &[Change<'_>],
        bounds: SubtreeBounds<'_>,
    ) -> Result<Vec<Child>, StoreError> {
        let is_append = match (bounds.drop, old_entries.last(), changes.first()) {
            (None, Some((last, _)), Some((first, _))) => last.as_slice() < *first,
            (None, _, _) => true,
            (Some(_), _, _) => false,
        };
        let appended = if is_append {
            changes.iter().filter(|(_, value)| value.is_some()).count()
        } else {
            0
        };
        let mut merged: BTreeMap<Vec<u8>, Vec<u8>> = old_entries
            .into_iter()
            .filter(|(key, _)| !bounds.drops_key(key))
            .collect();
        for &(key, value) in changes {
            if bounds.drops_key(key) {
                continue;
            }
            let _previous = match value {
                Some(value) => merged.insert(key.to_vec(), value.to_vec()),
                None => merged.remove(key),
            };
        }
        let entries: Vec<(Vec<u8>, Vec<u8>)> = merged.into_iter().collect();
        self.write(
            PageType::Leaf,
            page_id,
            &entries_from_owned(&entries),
            appended,
        )
    }

    fn rebuild_internal(
        &mut self,
        page_id: u64,
        children: &[(Vec<u8>, u64)],
        changes: &[Change<'_>],
        bounds: SubtreeBounds<'_>,
    ) -> Result<Vec<Child>, StoreError> {
        if children.is_empty() {
            return Err(TreeError::CorruptPage {
                page_id,
                reason: NO_CHILDREN,
            }
            .into());
        }
        let mut rebuilt: Vec<Child> = Vec::new();
        let mut appended = 0;
        let mut grew = false;
        let mut rest = changes;
        let uppers = children
            .iter()
            .skip(1)
            .map(|(key, _)| Some(key.as_slice()))
            .chain([None]);
        for (index, ((key, child), upper)) in children.iter().zip(uppers).enumerate() {
            let mine;
            (mine, rest) = rest.split_at(match upper {
                Some(upper) => rest.partition_point(|(key, _)| *key < upper),
                None => rest.len(),
            });
            let child_lower = if index == 0 {
                bounds.lower
            } else {
                key.as_slice()
            };
            let child_bounds = bounds.child(child_lower, upper.or(bounds.upper));
            if mine.is_empty() && child_bounds.drop.is_none() {
                rebuilt.push((key.clone(), child.to_le_bytes()));
            } else {
                let mut parts = self.subtree(*child, mine, child_bounds)?;
                if let Some((lower, _)) = parts.first_mut() {
                    lower.clone_from(key);
                }
                if upper.is_none() && !grew {
                    appended = parts.len().saturating_sub(1);
                }
                grew |= parts.len() > 1;
                rebuilt.extend(parts);
            }
        }
        self.write(PageType::Internal, page_id, &as_entries(&rebuilt), appended)
    }

    fn write(
        &mut self,
        page_type: PageType,
        old_page_id: u64,
        entries: &[Entry<'_>],
        appended: usize,
    ) -> Result<Vec<Child>, StoreError> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let Some(parts) = divide(page_type, entries, appended) else {
            return Err(TreeError::CorruptPage {
                page_id: old_page_id,
                reason: "an entry does not fit on any page",
            }
            .into());
        };
        let mut written = Vec::new();
        let mut last_key: Option<Vec<u8>> = None;
        for part in parts {
            let lower = match (last_key.as_deref(), part.first()) {
                (Some(before), Some((after, _))) => match page_type {
                    PageType::Leaf => shortest_separator(before, after),
                    PageType::Internal => after.clone(),
                },
                _ => Vec::new(),
            };
            last_key = part.last().map(|(key, _)| key.clone());
            let page_id = self.add_page(page_type, part)?;
            written.push((lower, page_id.to_le_bytes()));
        }
        Ok(written)
    }

    fn add_page(&mut self, page_type: PageType, entries: &[Entry<'_>]) -> Result<u64, StoreError> {
        #[cfg(feature = "test-breakage")]
        let page_id = match self.reuse.pop() {
            Some(page_id) => page_id,
            None => self.free_ids.next().ok_or(TreeError::PageIdsExhausted)?,
        };
        #[cfg(not(feature = "test-breakage"))]
        let page_id = self.free_ids.next().ok_or(TreeError::PageIdsExhausted)?;
        let mut page = build(page_type, page_id, entries)?;
        page.generation = self.generation;
        self.pager.put_dirty(page)?;
        self.added.push(page_id);
        Ok(page_id)
    }

    fn drop_single_child_roots(&mut self, mut root: u64) -> Result<u64, StoreError> {
        loop {
            let is_new = self.added.contains(&root);
            let child = {
                let page = if is_new {
                    self.pager.load(root)?
                } else {
                    self.pager.load_live(self.live, root)?
                };
                let node = Node::new(&page);
                if node.page_type() == PageType::Leaf || node.len()? != 1 {
                    return Ok(root);
                }
                node.child(0)?
            };
            if is_new {
                if let Some(index) = self.added.iter().position(|id| *id == root) {
                    let _removed = self.added.remove(index);
                }
                let _old = self.pager.cache.remove(root);
            } else if !self.replaced.insert(root) {
                return Err(TreeError::CorruptPage {
                    page_id: root,
                    reason: CYCLE,
                }
                .into());
            }
            root = child;
        }
    }
}

#[derive(Debug)]
struct Subtree {
    page_id: u64,
    depth: usize,
    lower: Vec<u8>,
    upper: Option<Vec<u8>>,
}

impl Subtree {
    fn whole(root: u64) -> Self {
        Self {
            page_id: root,
            depth: 0,
            lower: Vec::new(),
            upper: None,
        }
    }

    fn child(&self, node: Node<'_>, index: usize) -> Result<Self, TreeError> {
        let next = index.saturating_add(1);
        Ok(Self {
            page_id: node.child(index)?,
            depth: self.depth.saturating_add(1),
            lower: if index == 0 {
                self.lower.clone()
            } else {
                node.entry(index)?.0
            },
            upper: if next < node.len()? {
                Some(node.entry(next)?.0)
            } else {
                self.upper.clone()
            },
        })
    }
}

fn check_node(node: Node<'_>, entries: &[Entry<'_>], subtree: &Subtree) -> Result<(), TreeError> {
    if subtree.depth > MAX_DEPTH {
        return Err(node.corrupt(TOO_DEEP));
    }
    if !node.matches_rebuilt(&build(node.page_type(), subtree.page_id, entries)?) {
        return Err(node.corrupt("the page layout does not match the entries"));
    }
    if entries.iter().any(|(key, _)| key.len() > MAX_KEY_LEN) {
        return Err(node.corrupt("key exceeds the limit"));
    }
    let bounded = match node.page_type() {
        PageType::Leaf => {
            if entries.is_empty() && subtree.depth > 0 {
                return Err(node.corrupt("empty leaf"));
            }
            if entries.iter().any(|(_, value)| value.len() > MAX_VALUE_LEN) {
                return Err(node.corrupt("value exceeds the limit"));
            }
            entries
        }
        PageType::Internal => match entries {
            [_, rest @ ..] => rest,
            [] => return Err(node.corrupt(NO_CHILDREN)),
        },
    };
    let in_range = |key: &Vec<u8>| {
        let above_lower = match node.page_type() {
            PageType::Leaf => *key >= subtree.lower,
            PageType::Internal => *key > subtree.lower,
        };
        above_lower && subtree.upper.as_ref().is_none_or(|upper| key < upper)
    };
    if !bounded.iter().all(|(key, _)| in_range(key)) {
        return Err(node.corrupt(OUTSIDE_RANGE));
    }
    Ok(())
}

const READAHEAD_PAGES: usize = 64;

enum LeafSource {
    Cached(Arc<Page>),
    Batch { offset: usize },
}

struct ActiveLeaf {
    source: LeafSource,
    page_id: u64,
    prefix_len: usize,
    slots_start: usize,
    len: usize,
    index: usize,
    prev_end: usize,
}

#[derive(Default)]
struct ReadBatch {
    buf: Vec<u8>,
    first_page_id: u64,
    page_count: usize,
}

impl ReadBatch {
    fn offset_of(&self, page_id: u64) -> Option<usize> {
        let delta = page_id.checked_sub(self.first_page_id)?;
        let index = usize::try_from(delta).ok()?;
        if index < self.page_count {
            index.checked_mul(PAGE_SIZE)
        } else {
            None
        }
    }

    fn page_bytes(&self, offset: usize) -> Option<&[u8]> {
        self.buf.get(offset..offset.checked_add(PAGE_SIZE)?)
    }

    fn page_body(&self, offset: usize) -> Option<&[u8; PAGE_BODY_SIZE]> {
        let start = offset.checked_add(PAGE_HEADER_SIZE)?;
        let end = start.checked_add(PAGE_BODY_SIZE)?;
        self.buf.get(start..end)?.try_into().ok()
    }
}

fn activate_cached_leaf(
    page: Arc<Page>,
    start_index: usize,
    key_buf: &mut Vec<u8>,
) -> Result<Option<ActiveLeaf>, StoreError> {
    let page_id = page.page_id;
    let (prefix_len, slots_start, len, prev_end) = {
        let node = Node::new(&page);
        let header = node.leaf_scan_header(start_index)?;
        if start_index >= header.len {
            return Ok(None);
        }
        key_buf.clear();
        key_buf.extend_from_slice(header.prefix);
        (
            header.prefix.len(),
            header.slots_start,
            header.len,
            header.prev_end,
        )
    };
    Ok(Some(ActiveLeaf {
        source: LeafSource::Cached(page),
        page_id,
        prefix_len,
        slots_start,
        len,
        index: start_index,
        prev_end,
    }))
}

fn activate_batch_leaf(
    node: Node<'_>,
    page_id: u64,
    offset: usize,
    key_buf: &mut Vec<u8>,
) -> Result<Option<ActiveLeaf>, StoreError> {
    let header = node.leaf_scan_header(0)?;
    if header.len == 0 {
        return Ok(None);
    }
    key_buf.clear();
    key_buf.extend_from_slice(header.prefix);
    Ok(Some(ActiveLeaf {
        source: LeafSource::Batch { offset },
        page_id,
        prefix_len: header.prefix.len(),
        slots_start: header.slots_start,
        len: header.len,
        index: 0,
        prev_end: header.prev_end,
    }))
}

fn within_end(ordering: Ordering, end: Bound<&[u8]>) -> bool {
    match end {
        Bound::Included(_) => ordering != Ordering::Greater,
        Bound::Excluded(_) => ordering == Ordering::Less,
        Bound::Unbounded => true,
    }
}

fn key_within_end(key: &[u8], end: Bound<&[u8]>) -> bool {
    match end {
        Bound::Included(bound) | Bound::Excluded(bound) => within_end(key.cmp(bound), end),
        Bound::Unbounded => true,
    }
}

enum NextItem<'a> {
    Done,
    Pending(&'a [u8], &'a [u8]),
    Leaf(Range<usize>),
}

fn leaf_body<'b>(leaf: &'b ActiveLeaf, batch: &'b ReadBatch) -> Option<&'b [u8; PAGE_BODY_SIZE]> {
    match &leaf.source {
        LeafSource::Cached(page) => Some(&page.body),
        LeafSource::Batch { offset } => batch.page_body(*offset),
    }
}

pub struct Scan<'a, F: DiskFile> {
    pager: Pager<'a, F>,
    live: &'a mut Pages,
    path: Vec<PathStep>,
    active_leaf: Option<ActiveLeaf>,
    batch: ReadBatch,
    key_buf: Vec<u8>,
    pending: Peekable<btree_map::Range<'a, Vec<u8>, Option<Vec<u8>>>>,
    end: Bound<&'a [u8]>,
    done: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanEntry<'a> {
    pub key: &'a [u8],
    pub value: &'a [u8],
}

impl<'a, F: DiskFile> Scan<'a, F> {
    pub fn next_entry(&mut self) -> Option<Result<ScanEntry<'_>, StoreError>> {
        if self.done {
            return None;
        }
        match self.advance_next() {
            Ok(NextItem::Done) => {
                self.done = true;
                None
            }
            Ok(NextItem::Pending(key, value)) => Some(Ok(ScanEntry { key, value })),
            Ok(NextItem::Leaf(value_range)) => {
                let body = self
                    .active_leaf
                    .as_ref()
                    .and_then(|leaf| leaf_body(leaf, &self.batch));
                if let Some(value) = body.and_then(|body| body.get(value_range)) {
                    Some(Ok(ScanEntry {
                        key: self.key_buf.as_slice(),
                        value,
                    }))
                } else {
                    self.done = true;
                    let page_id = self.active_leaf.as_ref().map_or(0, |leaf| leaf.page_id);
                    Some(Err(TreeError::CorruptPage {
                        page_id,
                        reason: "entry extends past the page",
                    }
                    .into()))
                }
            }
            Err(err) => {
                self.done = true;
                Some(Err(err))
            }
        }
    }

    fn advance_next(&mut self) -> Result<NextItem<'a>, StoreError> {
        loop {
            if self
                .active_leaf
                .as_ref()
                .is_none_or(|leaf| leaf.index >= leaf.len)
            {
                let _loaded = self.load_next_leaf()?;
            }

            if let Some(&(pending_key, _)) = self.pending.peek() {
                let cmp = if let Some(leaf) = &self.active_leaf {
                    let body = match &leaf.source {
                        LeafSource::Cached(page) => &page.body,
                        LeafSource::Batch { offset } => {
                            self.batch
                                .page_body(*offset)
                                .ok_or(TreeError::CorruptPage {
                                    page_id: leaf.page_id,
                                    reason: "entry extends past the page",
                                })?
                        }
                    };
                    let cell =
                        read_leaf_cell_ranges(body, leaf.slots_start, leaf.index, leaf.prev_end)
                            .ok_or(TreeError::CorruptPage {
                                page_id: leaf.page_id,
                                reason: "entry extends past the page",
                            })?;
                    let prefix =
                        self.key_buf
                            .get(..leaf.prefix_len)
                            .ok_or(TreeError::CorruptPage {
                                page_id: leaf.page_id,
                                reason: "shared prefix extends past the page",
                            })?;
                    let rest = body.get(cell.rest.clone()).ok_or(TreeError::CorruptPage {
                        page_id: leaf.page_id,
                        reason: "entry extends past the page",
                    })?;
                    let ordering = cmp_prefixed(prefix, rest, pending_key.as_slice());
                    Some((ordering, cell.rest, cell.value, cell.end))
                } else {
                    None
                };

                match cmp {
                    Some((Ordering::Less, rest_range, value_range, end)) => {
                        return self.consume_leaf_entry(rest_range, value_range, end);
                    }
                    Some((Ordering::Equal, _, _, end)) => {
                        if let Some(leaf) = &mut self.active_leaf {
                            leaf.prev_end = end;
                            leaf.index = leaf.index.saturating_add(1);
                        }
                        if let Some((key, Some(value))) = self.pending.next() {
                            if !key_within_end(key.as_slice(), self.end) {
                                return Ok(NextItem::Done);
                            }
                            if matches!(self.end, Bound::Included(bound) if key.as_slice() == bound)
                            {
                                self.done = true;
                            }
                            return Ok(NextItem::Pending(key.as_slice(), value.as_slice()));
                        }
                    }
                    Some((Ordering::Greater, _, _, _)) | None => {
                        if let Some((key, Some(value))) = self.pending.next() {
                            if !key_within_end(key.as_slice(), self.end) {
                                return Ok(NextItem::Done);
                            }
                            if matches!(self.end, Bound::Included(bound) if key.as_slice() == bound)
                            {
                                self.done = true;
                            }
                            return Ok(NextItem::Pending(key.as_slice(), value.as_slice()));
                        }
                    }
                }
            } else {
                let Some(leaf) = &self.active_leaf else {
                    return Ok(NextItem::Done);
                };
                let body = match &leaf.source {
                    LeafSource::Cached(page) => &page.body,
                    LeafSource::Batch { offset } => {
                        self.batch
                            .page_body(*offset)
                            .ok_or(TreeError::CorruptPage {
                                page_id: leaf.page_id,
                                reason: "entry extends past the page",
                            })?
                    }
                };
                let cell = read_leaf_cell_ranges(body, leaf.slots_start, leaf.index, leaf.prev_end)
                    .ok_or(TreeError::CorruptPage {
                        page_id: leaf.page_id,
                        reason: "entry extends past the page",
                    })?;
                return self.consume_leaf_entry(cell.rest, cell.value, cell.end);
            }
        }
    }

    fn consume_leaf_entry(
        &mut self,
        rest_range: Range<usize>,
        value_range: Range<usize>,
        end: usize,
    ) -> Result<NextItem<'a>, StoreError> {
        let Some(leaf) = &mut self.active_leaf else {
            return Ok(NextItem::Done);
        };
        let body = match &leaf.source {
            LeafSource::Cached(page) => &page.body,
            LeafSource::Batch { offset } => {
                self.batch
                    .page_body(*offset)
                    .ok_or(TreeError::CorruptPage {
                        page_id: leaf.page_id,
                        reason: "entry extends past the page",
                    })?
            }
        };
        let rest = body.get(rest_range).ok_or(TreeError::CorruptPage {
            page_id: leaf.page_id,
            reason: "entry extends past the page",
        })?;
        let prefix = self
            .key_buf
            .get(..leaf.prefix_len)
            .ok_or(TreeError::CorruptPage {
                page_id: leaf.page_id,
                reason: "shared prefix extends past the page",
            })?;
        let ordering = match self.end {
            Bound::Included(bound) | Bound::Excluded(bound) => {
                let ordering = cmp_prefixed(prefix, rest, bound);
                if !within_end(ordering, self.end) {
                    return Ok(NextItem::Done);
                }
                Some(ordering)
            }
            Bound::Unbounded => None,
        };
        self.key_buf.truncate(leaf.prefix_len);
        self.key_buf.extend_from_slice(rest);
        leaf.prev_end = end;
        leaf.index = leaf.index.saturating_add(1);
        if matches!(self.end, Bound::Included(_)) && ordering == Some(Ordering::Equal) {
            self.done = true;
        }
        Ok(NextItem::Leaf(value_range))
    }

    fn load_next_leaf(&mut self) -> Result<bool, StoreError> {
        self.active_leaf = None;
        loop {
            let Some(step) = self.path.last() else {
                return Ok(false);
            };
            let parent_id = step.page_id;
            let index = step.index;
            let parent_page = self.pager.load_live(self.live, parent_id)?;
            let parent_node = Node::new(&parent_page);
            let parent_len = parent_node.len()?;
            if index == parent_len {
                drop(parent_page);
                let _finished = self.path.pop();
                continue;
            }
            if let Bound::Included(bound) | Bound::Excluded(bound) = self.end
                && !within_end(parent_node.cmp_key(index, bound)?, self.end)
            {
                drop(parent_page);
                self.path.clear();
                return Ok(false);
            }
            if let Some(step) = self.path.last_mut() {
                step.index = index.saturating_add(1);
            }
            let child_id = parent_node.child(index)?;
            if self.path.iter().any(|step| step.page_id == child_id) {
                return Err(TreeError::CorruptPage {
                    page_id: child_id,
                    reason: CYCLE,
                }
                .into());
            }
            let first_visit = self.live.child(parent_node, index)?;
            self.live.check_id(child_id)?;

            if let Some(offset) = self.batch.offset_of(child_id) {
                drop(parent_page);
                if self.activate_from_batch(child_id, offset, first_visit)? {
                    return Ok(true);
                }
                continue;
            }

            if let Some(page) = self.pager.cache.get(child_id) {
                drop(parent_page);
                self.live.check_generation(&page)?;
                if let Some((place, subtree)) = first_visit {
                    self.live.add(&page, place, subtree)?;
                }
                if page.page_type == PageType::Internal {
                    self.path.push(PathStep {
                        page_id: child_id,
                        index: 0,
                    });
                    continue;
                }
                self.active_leaf = activate_cached_leaf(page, 0, &mut self.key_buf)?;
                if self.active_leaf.is_some() {
                    return Ok(true);
                }
                continue;
            }

            let run = self.plan_readahead(parent_node, parent_len, index, child_id);
            drop(parent_page);
            self.fill_batch(child_id, run)?;
            if self.activate_from_batch(child_id, 0, first_visit)? {
                return Ok(true);
            }
        }
    }

    fn plan_readahead(
        &self,
        parent_node: Node<'_>,
        parent_len: usize,
        start_index: usize,
        first_child: u64,
    ) -> usize {
        let mut run = 1_usize;
        while run < READAHEAD_PAGES {
            let next_index = start_index.saturating_add(run);
            if next_index >= parent_len {
                break;
            }
            if let Bound::Included(bound) | Bound::Excluded(bound) = self.end
                && !parent_node
                    .cmp_key(next_index, bound)
                    .is_ok_and(|ord| within_end(ord, self.end))
            {
                break;
            }
            let Some(expected_id) = first_child.checked_add(u64::try_from(run).unwrap_or(u64::MAX))
            else {
                break;
            };
            let Ok(next_child) = parent_node.child(next_index) else {
                break;
            };
            if next_child != expected_id
                || !self.live.contains(next_child)
                || self.pager.cache.contains(next_child)
            {
                break;
            }
            run = run.saturating_add(1);
        }
        run
    }

    fn fill_batch(&mut self, first_page_id: u64, run: usize) -> Result<(), StoreError> {
        let bytes_needed = run
            .checked_mul(PAGE_SIZE)
            .ok_or(TreeError::PageIdsExhausted)?;
        self.batch
            .buf
            .resize(self.batch.buf.len().max(bytes_needed), 0);
        let start_offset = page_offset(first_page_id)?;
        if let Some(slice) = self.batch.buf.get_mut(..bytes_needed)
            && self.pager.file.read_exact_at(start_offset, slice).is_ok()
        {
            self.batch.first_page_id = first_page_id;
            self.batch.page_count = run;
            return Ok(());
        }
        self.batch.page_count = 0;
        let single = self
            .batch
            .buf
            .get_mut(..PAGE_SIZE)
            .ok_or(TreeError::PageIdsExhausted)?;
        self.pager.file.read_exact_at(start_offset, single)?;
        self.batch.first_page_id = first_page_id;
        self.batch.page_count = 1;
        Ok(())
    }

    fn activate_from_batch(
        &mut self,
        page_id: u64,
        offset: usize,
        first_visit: Option<(Option<Place>, Subtree)>,
    ) -> Result<bool, StoreError> {
        let bytes = self
            .batch
            .page_bytes(offset)
            .ok_or(TreeError::CorruptPage {
                page_id,
                reason: "entry extends past the page",
            })?;
        let raw =
            Page::decode_ref(bytes).map_err(|cause| StoreError::DamagedPage { page_id, cause })?;
        if raw.page_id != page_id {
            return Err(StoreError::WrongPage {
                page_id,
                found: raw.page_id,
            });
        }
        self.live
            .check_generation_values(raw.page_id, raw.generation)?;
        let node = Node::from_raw(raw);
        if let Some((place, subtree)) = first_visit {
            self.live.add_node(node, place, subtree)?;
        }
        if raw.page_type == PageType::Internal {
            self.path.push(PathStep { page_id, index: 0 });
            return Ok(false);
        }
        self.active_leaf = activate_batch_leaf(node, page_id, offset, &mut self.key_buf)?;
        Ok(self.active_leaf.is_some())
    }
}

impl<F: DiskFile> Iterator for Scan<'_, F> {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_entry()
            .map(|entry| entry.map(|entry| (entry.key.to_vec(), entry.value.to_vec())))
    }
}

#[cfg(test)]
mod tests {
    use super::node::build_unchecked;
    use super::node::tests::owned;
    use super::*;
    use crate::disk::{Disk, DiskFile};
    use crate::sim::{SimDisk, SimFile};

    fn leaf(page_id: u64, entries: &[(&[u8], &[u8])]) -> Page {
        build(PageType::Leaf, page_id, &owned(entries)).unwrap()
    }

    fn malformed_leaf(page_id: u64, entries: &[(&[u8], &[u8])]) -> Page {
        build_unchecked(PageType::Leaf, page_id, &owned(entries)).unwrap()
    }

    fn internal(page_id: u64, children: &[(&[u8], u64)]) -> Page {
        let ids: Vec<_> = children.iter().map(|(_, id)| id.to_le_bytes()).collect();
        let entries: Vec<Entry<'_>> = children
            .iter()
            .zip(&ids)
            .map(|((key, _), id)| (key.to_vec(), id.as_slice()))
            .collect();
        build(PageType::Internal, page_id, &entries).unwrap()
    }

    fn cache_frames(count: usize) -> NonZeroUsize {
        NonZeroUsize::new(count).unwrap()
    }

    struct Fixture {
        file: SimFile,
        tree: Tree,
    }

    impl Fixture {
        fn from_pages(root: u64, pages: impl IntoIterator<Item = Page>) -> Self {
            Self::with_cache(root, pages, 4096)
        }

        fn with_cache(root: u64, pages: impl IntoIterator<Item = Page>, frames: usize) -> Self {
            let disk = SimDisk::new(1);
            let mut file = disk.create("data.db").unwrap();
            let mut live = HashSet::new();
            for page in pages {
                file.write_at(
                    crate::store::page_offset(page.page_id).unwrap(),
                    &page.encode(),
                )
                .unwrap();
                let _new = live.insert(page.page_id);
            }
            Self {
                file,
                tree: Tree {
                    events: Events::default(),
                    root,
                    pending: BTreeMap::new(),
                    live: Pages::walked(u64::MAX, live),
                    cache: PageCache::new(cache_frames(frames), Events::default()),
                },
            }
        }

        fn live(&mut self) -> &mut HashSet<u64> {
            self.tree
                .live
                .walked_ids()
                .expect("the tree was not walked")
        }

        fn empty() -> Self {
            Self::from_pages(0, [leaf(0, &[])])
        }

        fn two_leaves() -> Self {
            Self::from_pages(
                0,
                [
                    internal(0, &[(b"", 1), (b"m", 2)]),
                    leaf(1, &[(b"a", b"1"), (b"b", b"2")]),
                    leaf(2, &[(b"m", b"3")]),
                ],
            )
        }

        fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), TreeError> {
            self.tree.insert(key, value)
        }

        fn delete(&mut self, key: &[u8]) -> Result<(), TreeError> {
            self.tree.delete(key)
        }

        fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
            let Self { file, tree } = self;
            tree.get(file, key)
        }

        fn check(&mut self) -> Result<(), StoreError> {
            self.check_with_generation(u64::MAX)
        }

        fn check_with_generation(&mut self, generation: u64) -> Result<(), StoreError> {
            let Self { file, tree } = self;
            tree.check(file, generation)
        }

        fn rebuild(
            &mut self,
            generation: u64,
            free_ids: impl Iterator<Item = u64>,
        ) -> Result<Rebuilt, StoreError> {
            let Self { file, tree } = self;
            tree.rebuild(file, generation, free_ids)
        }

        fn fold(&mut self) {
            let first_free = self
                .live()
                .iter()
                .copied()
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            let rebuilt = self.rebuild(1, first_free..).unwrap();
            self.tree.flush_pages(&mut self.file).unwrap();
            self.tree.install(rebuilt);
            self.check().unwrap();
        }

        fn write_page(&mut self, page: &Page) {
            self.file
                .write_at(
                    crate::store::page_offset(page.page_id).unwrap(),
                    &page.encode(),
                )
                .unwrap();
            let _old = self.tree.cache.remove(page.page_id);
            let _new = self.live().insert(page.page_id);
        }

        fn overwrite_at(&mut self, place: u64, page: &Page) {
            self.file
                .write_at(crate::store::page_offset(place).unwrap(), &page.encode())
                .unwrap();
            let _old = self.tree.cache.remove(place);
        }

        fn read_page(&mut self, page_id: u64) -> Page {
            let mut bytes = [0u8; crate::format::PAGE_SIZE];
            self.file
                .read_exact_at(crate::store::page_offset(page_id).unwrap(), &mut bytes)
                .unwrap();
            Page::decode(&bytes).unwrap()
        }

        fn entries(&mut self, page_id: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
            let page = self.read_page(page_id);
            Node::new(&page)
                .entries()
                .unwrap()
                .into_iter()
                .map(|(key, value)| (key, value.to_vec()))
                .collect()
        }

        fn child(&mut self, page_id: u64, index: usize) -> u64 {
            let page = self.read_page(page_id);
            Node::new(&page).child(index).unwrap()
        }

        fn node_len(&mut self, page_id: u64) -> usize {
            let page = self.read_page(page_id);
            Node::new(&page).len().unwrap()
        }

        fn all_pages(&mut self) -> Vec<Page> {
            let mut ids: Vec<_> = self.live().iter().copied().collect();
            ids.sort_unstable();
            ids.into_iter().map(|id| self.read_page(id)).collect()
        }

        fn scan_from(&mut self, start: &[u8]) -> Result<Vec<OwnedEntry>, StoreError> {
            let key = start.to_vec();
            let Self { file, tree } = self;
            tree.scan(file, key.as_slice()..)?.take(4096).collect()
        }

        fn scan_all(&mut self) -> Result<Vec<OwnedEntry>, StoreError> {
            let Self { file, tree } = self;
            tree.scan(file, ..)?.take(4096).collect()
        }

        fn scan_take(&mut self, limit: usize) -> Vec<Result<OwnedEntry, StoreError>> {
            let Self { file, tree } = self;
            tree.scan(file, ..).unwrap().take(limit).collect()
        }
    }

    fn tree_err<T>(result: Result<T, StoreError>) -> TreeError {
        match result {
            Err(StoreError::Tree(err)) => err,
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("the operation succeeded"),
        }
    }

    fn scan_tree_err(result: Option<StoreError>) -> TreeError {
        match result {
            Some(StoreError::Tree(err)) => err,
            Some(other) => panic!("unexpected error: {other}"),
            None => panic!("the scan succeeded"),
        }
    }

    fn defect(page: &Page) -> (u64, &'static str) {
        let mut fixture = Fixture::two_leaves();
        fixture.check().unwrap();
        fixture.write_page(page);
        match tree_err(fixture.check()) {
            TreeError::CorruptPage { page_id, reason } => (page_id, reason),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn check_detects_wrong_keys() {
        assert_eq!(
            defect(&malformed_leaf(1, &[(b"b", b""), (b"a", b"")])),
            (1, "keys are not increasing")
        );
        assert_eq!(
            defect(&malformed_leaf(1, &[(b"a", b""), (b"a", b"")])),
            (1, "keys are not increasing")
        );
        let out_of_range = "key outside the range given by the higher page";
        assert_eq!(defect(&leaf(1, &[(b"m", b"")])), (1, out_of_range));
        assert_eq!(defect(&leaf(2, &[(b"l", b"")])), (2, out_of_range));
    }

    #[test]
    fn check_detects_exceeded_limits() {
        let long_key = [b'a'; MAX_KEY_LEN + 1];
        assert_eq!(
            defect(&leaf(1, &[(&long_key, b"")])),
            (1, "key exceeds the limit")
        );
        let long_value = [0; MAX_VALUE_LEN + 1];
        assert_eq!(
            defect(&leaf(1, &[(b"a", &long_value)])),
            (1, "value exceeds the limit")
        );
    }

    #[test]
    fn check_detects_wrong_structure() {
        assert_eq!(defect(&leaf(2, &[])), (2, "empty leaf"));
        let mut no_children = Fixture::from_pages(0, [internal(0, &[])]);
        let too_few = TreeError::CorruptPage {
            page_id: 0,
            reason: NO_CHILDREN,
        };
        assert_eq!(tree_err(no_children.get(b"a")), too_few);
        assert_eq!(tree_err(no_children.check()), too_few);
        no_children.insert(b"a", b"").unwrap();
        assert_eq!(tree_err(no_children.rebuild(1, 10..)), too_few);
        assert_eq!(
            defect(&internal(0, &[(b"", 1), (b"m", 1)])).1,
            "key outside the range given by the higher page"
        );
        assert_eq!(defect(&leaf(3, &[(b"x", b"")])), (3, "no path leads to it"));
    }

    #[test]
    fn check_detects_a_cycle() {
        let mut fixture = Fixture::from_pages(
            0,
            [internal(0, &[(b"", 1), (b"m", 0)]), leaf(1, &[(b"a", b"")])],
        );
        assert_eq!(
            tree_err(fixture.check()),
            TreeError::CorruptPage {
                page_id: 0,
                reason: "more than one path leads to it"
            }
        );
    }

    #[test]
    fn operations_report_a_cycle_instead_of_hanging() {
        for target in [2, 0] {
            let mut fixture = Fixture::from_pages(
                0,
                [
                    internal(0, &[(b"", 1), (b"m", 2)]),
                    internal(1, &[(b"", 3)]),
                    leaf(3, &[(b"a", b"1")]),
                    internal(2, &[(b"", 4), (b"t", target)]),
                    leaf(4, &[(b"m", b"2")]),
                ],
            );
            let cycle = TreeError::CorruptPage {
                page_id: target,
                reason: CYCLE,
            };
            assert_eq!(tree_err(fixture.get(b"z")), cycle);
            assert_eq!(scan_tree_err(fixture.scan_from(b"z").err()), cycle.clone());

            assert_eq!(fixture.get(b"m").unwrap(), Some(b"2".to_vec()));
            let entries = fixture.scan_take(4);
            assert_eq!(entries.len(), 3);
            assert_eq!(
                entries[0].as_ref().unwrap(),
                &(b"a".to_vec(), b"1".to_vec())
            );
            assert_eq!(
                entries[1].as_ref().unwrap(),
                &(b"m".to_vec(), b"2".to_vec())
            );
            match &entries[2] {
                Err(StoreError::Tree(err)) => assert_eq!(*err, cycle),
                other => panic!("unexpected result: {other:?}"),
            }

            fixture.insert(b"z", b"").unwrap();
            assert_eq!(tree_err(fixture.rebuild(1, 10..)), cycle);
        }
    }

    #[test]
    fn get_reports_malformed_leaf_page() {
        let mut bad_leaf = Page::new(PageType::Leaf, 0, 1, 1);
        bad_leaf.body[1..4].copy_from_slice(&[5, 0, 2]);
        let mut fixture = Fixture::from_pages(0, [bad_leaf]);
        assert_eq!(
            tree_err(fixture.get(b"a")),
            TreeError::CorruptPage {
                page_id: 0,
                reason: "entry extends past the page",
            }
        );

        let mut bad_prefix = Page::new(PageType::Leaf, 0, 1, 1);
        bad_prefix.body[0] = u8::MAX;
        let mut fixture = Fixture::from_pages(0, [bad_prefix]);
        assert_eq!(
            tree_err(fixture.get(b"a")),
            TreeError::CorruptPage {
                page_id: 0,
                reason: "entry extends past the page",
            }
        );
    }

    fn unwalked(root: u64, pages: impl IntoIterator<Item = Page>) -> Fixture {
        let mut fixture = Fixture::from_pages(root, pages);
        fixture.tree = Tree::open(root, 1, 10, cache_frames(16), Events::default());
        fixture
    }

    #[test]
    fn a_page_reached_in_two_ways_is_reported_before_the_walk() {
        let shared = || {
            unwalked(
                2,
                [
                    internal(2, &[(b"", 3), (b"m", 3)]),
                    leaf(3, &[(b"a", b"1")]),
                ],
            )
        };
        let expected = TreeError::CorruptPage {
            page_id: 3,
            reason: MANY_PATHS,
        };
        let mut fixture = shared();
        let entries = fixture.scan_take(3);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].as_ref().unwrap(),
            &(b"a".to_vec(), b"1".to_vec())
        );
        assert!(matches!(&entries[1], Err(StoreError::Tree(err)) if *err == expected));

        let mut fixture = shared();
        for _repeated in 0..2 {
            assert_eq!(fixture.get(b"a").unwrap(), Some(b"1".to_vec()));
            assert_eq!(tree_err(fixture.get(b"z")), expected);
        }
    }

    #[test]
    fn a_page_that_does_not_fit_its_place_is_reported_before_the_walk() {
        let long = [b'n'; MAX_KEY_LEN + 1];
        for (wrong, reason) in [
            (leaf(4, &[(b"a", b"")]), OUTSIDE_RANGE),
            (leaf(4, &[(b"z", b"")]), OUTSIDE_RANGE),
            (leaf(4, &[]), "empty leaf"),
            (leaf(4, &[(&long, b"")]), "key exceeds the limit"),
            (internal(4, &[(b"", 5), (b"t", 6)]), OUTSIDE_RANGE),
        ] {
            let mut fixture = unwalked(
                2,
                [
                    internal(2, &[(b"", 3), (b"t", 7)]),
                    internal(3, &[(b"", 5), (b"m", 4)]),
                    internal(7, &[(b"", 6)]),
                    leaf(5, &[(b"b", b"1")]),
                    leaf(6, &[(b"t", b"2")]),
                    wrong,
                ],
            );
            let expected = TreeError::CorruptPage { page_id: 4, reason };
            assert_eq!(tree_err(fixture.get(b"n")), expected);
            assert_eq!(scan_tree_err(fixture.scan_from(b"n").err()), expected);
            assert_eq!(fixture.get(b"b").unwrap(), Some(b"1".to_vec()));
            assert_eq!(fixture.get(b"t").unwrap(), Some(b"2".to_vec()));
            let entries = fixture.scan_take(3);
            assert_eq!(entries.len(), 2);
            assert!(matches!(&entries[1], Err(StoreError::Tree(err)) if *err == expected));
        }
    }

    #[test]
    fn a_page_newer_than_the_superblock_is_reported_before_the_walk() {
        let mut newer = leaf(2, &[(b"a", b"1")]);
        newer.generation = 2;
        let mut fixture = unwalked(2, [newer]);
        let is_expected = |err: Option<StoreError>| {
            matches!(
                err,
                Some(StoreError::PageNewerThanSuperblock {
                    page_id: 2,
                    page: 2,
                    superblock: 1
                })
            )
        };
        assert!(is_expected(fixture.get(b"a").err()));
        assert!(is_expected(fixture.scan_from(b"a").err()));
    }

    #[test]
    fn a_tree_that_is_too_deep_is_reported_before_the_walk() {
        let last = u64::try_from(MAX_DEPTH).unwrap() + 3;
        let chain = (2..last).map(|page_id| internal(page_id, &[(b"", page_id + 1)]));
        let mut fixture = Fixture::from_pages(2, chain.chain([leaf(last, &[(b"a", b"")])]));
        fixture.tree = Tree::open(2, 1, last + 1, cache_frames(16), Events::default());
        assert_eq!(
            tree_err(fixture.get(b"a")),
            TreeError::CorruptPage {
                page_id: last,
                reason: TOO_DEEP
            }
        );
    }

    #[test]
    fn check_detects_leaves_at_different_depths() {
        let mut fixture = Fixture::from_pages(
            0,
            [
                internal(0, &[(b"", 1), (b"m", 2)]),
                leaf(1, &[(b"a", b"")]),
                internal(2, &[(b"", 3), (b"t", 4)]),
                leaf(3, &[(b"m", b"")]),
                leaf(4, &[(b"t", b"")]),
            ],
        );
        let TreeError::CorruptPage { reason, .. } = tree_err(fixture.check()) else {
            panic!("unexpected error");
        };
        assert_eq!(reason, "leaves are at different depths");
    }

    #[test]
    fn check_detects_damage_to_a_cached_page() {
        let mut fixture = Fixture::two_leaves();
        assert_eq!(fixture.get(b"a").unwrap(), Some(b"1".to_vec()));
        let wrong = leaf(9, &[(b"a", b"1")]);
        fixture
            .file
            .write_at(crate::store::page_offset(1).unwrap(), &wrong.encode())
            .unwrap();
        assert!(matches!(
            fixture.check(),
            Err(StoreError::WrongPage {
                page_id: 1,
                found: 9
            })
        ));
        let mut fixture = Fixture::two_leaves();
        assert_eq!(fixture.get(b"a").unwrap(), Some(b"1".to_vec()));
        let mut bytes = [0u8; crate::format::PAGE_SIZE];
        fixture
            .file
            .read_exact_at(crate::store::page_offset(1).unwrap(), &mut bytes)
            .unwrap();
        bytes[crate::format::PAGE_SIZE - 1] ^= 0xFF;
        fixture
            .file
            .write_at(crate::store::page_offset(1).unwrap(), &bytes)
            .unwrap();
        assert!(matches!(
            fixture.check(),
            Err(StoreError::DamagedPage { page_id: 1, .. })
        ));
    }

    #[test]
    fn check_detects_a_page_newer_than_the_superblock() {
        let mut fixture = Fixture::two_leaves();
        assert_eq!(fixture.get(b"a").unwrap(), Some(b"1".to_vec()));
        let mut newer = leaf(1, &[(b"a", b"1"), (b"b", b"2")]);
        newer.generation = 1;
        fixture
            .file
            .write_at(crate::store::page_offset(1).unwrap(), &newer.encode())
            .unwrap();
        assert!(matches!(
            fixture.check_with_generation(0),
            Err(StoreError::PageNewerThanSuperblock {
                page_id: 1,
                page: 1,
                superblock: 0
            })
        ));
        fixture.check_with_generation(1).unwrap();
    }

    #[test]
    fn rebuild_in_range_skips_the_slot_range_without_changes() {
        let mut fixture = Fixture::two_leaves();
        let nothing = fixture
            .tree
            .rebuild_in_range(&mut fixture.file, 1, u64::MAX, None)
            .unwrap();
        assert_eq!((nothing.root, nothing.added.len()), (0, 0));

        let empty_drop = fixture
            .tree
            .rebuild_in_range(&mut fixture.file, 1, u64::MAX, Some((b"m", b"m")))
            .unwrap();
        assert_eq!((empty_drop.root, empty_drop.added.len()), (0, 0));

        let inverted_drop = fixture
            .tree
            .rebuild_in_range(&mut fixture.file, 1, u64::MAX, Some((b"z", b"a")))
            .unwrap();
        assert_eq!((inverted_drop.root, inverted_drop.added.len()), (0, 0));

        fixture.insert(b"m", b"new").unwrap();
        let rebuilt = fixture
            .tree
            .rebuild_in_range(&mut fixture.file, 1, 5, None)
            .unwrap();
        assert_eq!(rebuilt.root, 4);
        assert_eq!(rebuilt.added, [3, 4]);
        assert_eq!(rebuilt.replaced, HashSet::from([0, 2]));
    }

    fn fresh_tree_on_disk() -> (SimDisk, SimFile, Tree) {
        let disk = SimDisk::new(1);
        let mut file = disk.create("data.db").unwrap();
        let root = Page::new(PageType::Leaf, FIRST_PAGE_ID, 0, 1);
        write_page(&mut file, &root, &Events::default()).unwrap();
        let tree = Tree::new(
            FIRST_PAGE_ID,
            1,
            NonZeroUsize::new(16).unwrap(),
            Events::default(),
        );
        (disk, file, tree)
    }

    #[test]
    fn rebuild_drop_range_handles_internal_subtrees_and_boundaries() {
        let (_disk, mut file, mut tree) = fresh_tree_on_disk();
        let mut model = BTreeMap::new();
        let big = vec![b'x'; 800];
        for i in 0..80_u32 {
            let key = format!("k{i:03}").into_bytes();
            tree.insert(&key, &big).unwrap();
            let _old = model.insert(key, big.clone());
        }
        let rebuilt = tree.rebuild_in_range(&mut file, 2, 100, None).unwrap();
        tree.flush_pages(&mut file).unwrap();
        tree.install(rebuilt);
        tree.check(&mut file, 2).unwrap();

        let root_page = read_page(&file, tree.root).unwrap();
        let root_node = Node::new(&root_page);
        let untouched_last_child = root_node.child(root_node.len().unwrap() - 1).unwrap();

        let drop_start = b"k005";
        let drop_end = b"k065";
        tree.insert(b"k003", b"kept-before").unwrap();
        let _old = model.insert(b"k003".to_vec(), b"kept-before".to_vec());
        tree.insert(b"k010", b"dropped-pending").unwrap();
        tree.insert(b"k065", b"kept-at-end").unwrap();
        let _old = model.insert(b"k065".to_vec(), b"kept-at-end".to_vec());

        let rebuilt = tree
            .rebuild_in_range(&mut file, 3, 200, Some((drop_start, drop_end)))
            .unwrap();
        assert!(rebuilt.replaced.len() > 10);
        assert!(!rebuilt.replaced.contains(&untouched_last_child));
        tree.flush_pages(&mut file).unwrap();
        tree.install(rebuilt);
        tree.check(&mut file, 3).unwrap();

        model.retain(|k, _| !(k.as_slice() >= drop_start && k.as_slice() < drop_end));
        let actual: BTreeMap<Vec<u8>, Vec<u8>> = tree
            .scan(&mut file, ..)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(actual, model);
    }

    #[test]
    fn rebuild_drop_range_drops_first_child_preserving_siblings() {
        let (_disk, mut file, mut tree) = fresh_tree_on_disk();
        let mut model = BTreeMap::new();
        let big = vec![b'y'; 1000];
        let pad = "p".repeat(104);
        let key_for = |i: u32| {
            let group = i / 6;
            let first = char::from(b'a' + u8::try_from(group / 26).unwrap());
            let second = char::from(b'a' + u8::try_from(group % 26).unwrap());
            format!("{first}{second}-{pad}-{}", i % 6).into_bytes()
        };
        for i in 0..540_u32 {
            let key = key_for(i);
            tree.insert(&key, &big).unwrap();
            let _old = model.insert(key, big.clone());
        }
        let rebuilt = tree.rebuild_in_range(&mut file, 2, 1000, None).unwrap();
        tree.flush_pages(&mut file).unwrap();
        file.sync().unwrap();
        tree.install(rebuilt);
        tree.check(&mut file, 2).unwrap();

        let root_page = read_page(&file, tree.root).unwrap();
        let root_node = Node::new(&root_page);
        assert_eq!(root_node.page_type(), PageType::Internal);
        assert!(root_node.len().unwrap() >= 3);
        let first_child = read_page(&file, root_node.child(0).unwrap()).unwrap();
        assert_eq!(first_child.page_type, PageType::Internal);
        let last_child = root_node.child(root_node.len().unwrap() - 1).unwrap();

        let drop_start = key_for(0);
        let drop_end = key_for(360);
        let rebuilt = tree
            .rebuild_in_range(&mut file, 3, 1000, Some((&drop_start, &drop_end)))
            .unwrap();
        assert!(rebuilt.replaced.contains(&first_child.page_id));
        assert!(!rebuilt.replaced.contains(&last_child));
        tree.flush_pages(&mut file).unwrap();
        tree.install(rebuilt);
        tree.check(&mut file, 3).unwrap();

        model.retain(|k, _| {
            !(k.as_slice() >= drop_start.as_slice() && k.as_slice() < drop_end.as_slice())
        });
        let actual: BTreeMap<Vec<u8>, Vec<u8>> = tree
            .scan(&mut file, ..)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(actual, model);
    }

    #[test]
    fn subtree_bounds_classifies_overlap_and_containment() {
        let range = (b"m".as_slice(), b"t".as_slice());
        let whole = SubtreeBounds::whole(Some(range));
        assert!(!whole.is_dropped());

        assert!(whole.child(b"a", Some(b"m")).drop.is_none());
        assert!(whole.child(b"t", Some(b"z")).drop.is_none());
        assert!(whole.child(b"t", None).drop.is_none());

        let exact = whole.child(b"m", Some(b"t"));
        assert_eq!(exact.drop, Some(range));
        assert!(exact.is_dropped());

        let partial_left = whole.child(b"a", Some(b"n"));
        assert_eq!(partial_left.drop, Some(range));
        assert!(!partial_left.is_dropped());

        let partial_right = whole.child(b"s", Some(b"z"));
        assert_eq!(partial_right.drop, Some(range));
        assert!(!partial_right.is_dropped());

        let unbounded = whole.child(b"m", None);
        assert_eq!(unbounded.drop, Some(range));
        assert!(!unbounded.is_dropped());
    }

    #[test]
    fn rebuild_drop_range_detects_corrupt_dropped_leaf() {
        let (disk, mut file, mut tree) = fresh_tree_on_disk();
        let big = vec![b'z'; 800];
        for i in 0..40_u32 {
            let key = format!("c{i:03}").into_bytes();
            tree.insert(&key, &big).unwrap();
        }
        let rebuilt = tree.rebuild_in_range(&mut file, 2, 500, None).unwrap();
        tree.flush_pages(&mut file).unwrap();
        file.sync().unwrap();
        tree.install(rebuilt);

        let root_page = read_page(&file, tree.root).unwrap();
        let node = Node::new(&root_page);
        let middle_child = node.child(node.len().unwrap() / 2).unwrap();
        let _old = tree.cache.remove(middle_child);
        disk.corrupt(
            "data.db",
            page_offset(middle_child).unwrap()..page_offset(middle_child).unwrap() + 1,
        )
        .unwrap();

        assert!(matches!(
            tree.rebuild_in_range(&mut file, 3, 500, Some((b"c000", b"c999"))),
            Err(StoreError::DamagedPage { page_id, .. }) if page_id == middle_child
        ));
    }

    #[test]
    fn check_detects_damaged_page_content() {
        let wrong_layout = "the page layout does not match the entries";
        let mut page = leaf(1, &[(b"a", b"")]);
        *page.body.last_mut().unwrap() = 1;
        assert_eq!(defect(&page), (1, wrong_layout));

        let mut fixture = Fixture::two_leaves();
        fixture.overwrite_at(1, &leaf(7, &[(b"a", b"")]));
        assert!(matches!(
            fixture.check(),
            Err(StoreError::WrongPage {
                page_id: 1,
                found: 7
            })
        ));
    }

    #[test]
    fn missing_page_is_reported_and_ends_the_scan() {
        let mut fixture = Fixture::two_leaves();
        let _removed = fixture.live().remove(&2);
        let _cached = fixture.tree.cache.remove(2);
        let missing = TreeError::MissingPage { page_id: 2 };
        assert_eq!(tree_err(fixture.check()), missing);
        assert_eq!(tree_err(fixture.get(b"z")), missing);

        let entries = fixture.scan_take(4);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0].as_ref().unwrap(),
            &(b"a".to_vec(), b"1".to_vec())
        );
        assert_eq!(
            entries[1].as_ref().unwrap(),
            &(b"b".to_vec(), b"2".to_vec())
        );
        match &entries[2] {
            Err(StoreError::Tree(err)) => assert_eq!(*err, missing),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn scan_does_not_skip_over_a_missing_page() {
        let mut fixture = Fixture::from_pages(
            0,
            [
                internal(0, &[(b"", 1), (b"m", 2), (b"t", 3)]),
                leaf(1, &[(b"a", b"")]),
                leaf(2, &[(b"m", b"")]),
                leaf(3, &[(b"t", b"")]),
            ],
        );
        let _removed = fixture.live().remove(&2);
        let _cached = fixture.tree.cache.remove(2);
        let entries = fixture.scan_take(4);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].as_ref().unwrap(), &(b"a".to_vec(), b"".to_vec()));
        match &entries[1] {
            Err(StoreError::Tree(TreeError::MissingPage { page_id: 2 })) => {}
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn common_key_prefix_is_stored_once_per_page() {
        let mut fixture = Fixture::empty();
        for i in 1000..1034 {
            let key = format!("{}{i}", "p".repeat(100));
            fixture.insert(key.as_bytes(), &[7; 109]).unwrap();
        }
        fixture.fold();
        assert_eq!(fixture.live().len(), 1);
        fixture.check().unwrap();
    }

    #[test]
    fn leaf_split_passes_a_short_separator_up() {
        let mut fixture = Fixture::empty();
        fixture.insert(b"a/long key", &[0; MAX_VALUE_LEN]).unwrap();
        fixture.fold();
        for key in ["b/long key", "c/long", "d/long"] {
            fixture.insert(key.as_bytes(), &[0; MAX_VALUE_LEN]).unwrap();
        }
        fixture.insert(b"a", b"").unwrap();
        fixture.fold();
        let root = fixture.tree.root;
        let keys: Vec<_> = fixture
            .entries(root)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        assert_eq!(keys, [b"".to_vec(), b"c".to_vec()]);
    }

    #[test]
    fn page_splits_only_when_it_overflows() {
        const PAGE: usize = crate::format::PAGE_BODY_SIZE;
        let mut fixture = Fixture::empty();
        for key in 0..4 {
            fixture.insert(&[key], &[0; PAGE / 4 - 5]).unwrap();
        }
        fixture.fold();
        assert_eq!(fixture.live().len(), 1);
        fixture.insert(&[0], &[0; PAGE / 4 - 2]).unwrap();
        fixture.fold();
        assert_eq!(fixture.live().len(), 1);
        fixture.insert(&[0], &[0; PAGE / 4 - 1]).unwrap();
        fixture.fold();
        assert_eq!(fixture.live().len(), 3);
    }

    #[test]
    fn discard_uncommitted_leaves_only_live_pages_in_cache() {
        let mut fixture = Fixture::empty();
        fixture.check().unwrap();
        for i in 0..20_u8 {
            fixture.insert(&[i], &[7; 900]).unwrap();
        }
        let rebuilt = fixture.rebuild(1, 10..100).unwrap();
        assert!(rebuilt.added.len() > 1);
        assert!(
            rebuilt
                .added
                .iter()
                .all(|id| fixture.tree.cache.contains(*id))
        );
        fixture.tree.discard_uncommitted();
        assert!(fixture.tree.cache.contains(0));
        assert!(
            rebuilt
                .added
                .iter()
                .all(|id| !fixture.tree.cache.contains(*id))
        );
    }

    #[test]
    fn rebuild_replaces_only_pages_on_the_changed_path() {
        let mut fixture = Fixture::two_leaves();
        let nothing = fixture.rebuild(1, 10..).unwrap();
        assert_eq!((nothing.root, nothing.added.len()), (0, 0));

        fixture.insert(b"m", b"new").unwrap();
        let rebuilt = fixture.rebuild(7, 10..).unwrap();
        assert_eq!(rebuilt.replaced, HashSet::from([0, 2]));
        assert_eq!(rebuilt.root, 11);
        let written: Vec<_> = rebuilt
            .added
            .iter()
            .map(|id| {
                let page = fixture.tree.cache.get(*id).unwrap();
                (page.page_id, page.generation)
            })
            .collect();
        assert_eq!(written, [(10, 7), (11, 7)]);

        assert!(fixture.tree.has_page(0) && fixture.tree.has_page(2));
        assert!(!fixture.tree.has_page(10));
        fixture.tree.flush_pages(&mut fixture.file).unwrap();
        fixture.tree.install(rebuilt);
        fixture.check().unwrap();
        assert!(fixture.tree.has_page(1) && !fixture.tree.has_page(0) && !fixture.tree.has_page(2));
        assert!(fixture.tree.pending.is_empty());
        assert_eq!(fixture.get(b"m").unwrap(), Some(b"new".to_vec()));
    }

    fn leaves_after_appending(batch: usize, batches: usize) -> usize {
        let mut fixture = Fixture::empty();
        let keys: Vec<_> = (0..batch.saturating_mul(batches))
            .map(|i| format!("{i:06}"))
            .collect();
        for part in keys.chunks(batch) {
            for key in part {
                fixture.insert(key.as_bytes(), &[7; 50]).unwrap();
            }
            fixture.fold();
        }
        fixture
            .all_pages()
            .iter()
            .filter(|page| page.page_type == PageType::Leaf)
            .count()
    }

    #[test]
    fn appending_large_batches_leaves_full_pages() {
        assert!(leaves_after_appending(1_000, 5) <= 78);
        assert!(leaves_after_appending(600, 5) <= 48);
        assert!(leaves_after_appending(5, 200) > 22);
    }

    #[test]
    fn overwriting_the_last_key_is_not_appending() {
        let mut fixture = Fixture::from_pages(0, [leaf(0, &[(b"a", b"")])]);
        for key in [b"a", b"b", b"c", b"d", b"e"] {
            fixture.insert(key, &[7; 900]).unwrap();
        }
        fixture.fold();
        let root = fixture.tree.root;
        let root_len = fixture.node_len(root);
        let children: Vec<_> = (0..root_len)
            .map(|index| fixture.child(root, index))
            .collect();
        let sizes: Vec<_> = children.iter().map(|id| fixture.node_len(*id)).collect();
        assert!(sizes.iter().all(|len| *len >= 2), "{sizes:?}");
    }

    #[test]
    fn appending_also_fills_internal_pages() {
        let mut fixture = Fixture::empty();
        for i in 0..12_000_u32 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
            if i % 6_000 == 5_999 {
                fixture.fold();
            }
        }
        let internal: Vec<_> = fixture
            .all_pages()
            .iter()
            .filter(|page| page.page_type == PageType::Internal)
            .map(|page| page.entry_count)
            .collect();
        let children: u32 = internal.iter().sum();
        let fullest = internal.iter().max().unwrap();
        let needed = children.div_ceil(*fullest);
        assert!(
            u32::try_from(internal.len()).unwrap() <= needed + 2,
            "{internal:?}"
        );
    }

    #[test]
    fn pages_are_not_filled_when_other_changes_come_along() {
        let mut fixture = Fixture::empty();
        for i in 0..400_u16 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fixture.fold();
        for i in 400..1_400_u16 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fixture.insert(b"\0\0\0", &[7; 900]).unwrap();
        fixture.fold();
        let root = fixture.tree.root;
        let root_len = fixture.node_len(root);
        let children: Vec<_> = (0..root_len)
            .map(|index| fixture.child(root, index))
            .collect();
        let sizes: Vec<_> = children.iter().map(|id| fixture.node_len(*id)).collect();
        assert_eq!(sizes.len(), 2);
        assert!(sizes.iter().all(|len| *len > 100), "{sizes:?}");
    }

    #[test]
    fn a_change_that_adds_no_page_still_lets_appending_fill_pages() {
        let mut fixture = Fixture::empty();
        for i in 0..400_u16 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fixture.fold();
        for i in 400..1_400_u16 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fixture.delete(&0_u16.to_be_bytes()).unwrap();
        fixture.fold();
        let root = fixture.tree.root;
        let first = fixture.child(root, 0);
        let len = fixture.node_len(first);
        assert!(len > 250, "{len}");
    }

    #[test]
    fn entry_larger_than_a_page_is_refused() {
        let mut fixture = Fixture::empty();
        fixture
            .tree
            .pending
            .extend([(b"a".to_vec(), Some(vec![0; 5000]))]);
        assert_eq!(
            tree_err(fixture.rebuild(1, 1..)),
            TreeError::CorruptPage {
                page_id: 0,
                reason: "an entry does not fit on any page"
            }
        );
    }

    #[test]
    fn check_reports_an_internal_separator_equal_to_the_lower_bound() {
        let mut fixture = Fixture::from_pages(
            0,
            [
                internal(0, &[(b"", 1), (b"m", 2)]),
                leaf(1, &[(b"a", b"")]),
                internal(2, &[(b"", 3), (b"m", 4)]),
                leaf(3, &[]),
                leaf(4, &[(b"m", b"")]),
            ],
        );
        assert_eq!(
            tree_err(fixture.check()),
            TreeError::CorruptPage {
                page_id: 2,
                reason: "key outside the range given by the higher page"
            }
        );
    }

    #[test]
    fn check_passes_lower_bound_to_the_first_child() {
        let mut fixture = Fixture::from_pages(
            0,
            [
                internal(0, &[(b"", 1), (b"m", 2)]),
                internal(1, &[(b"", 3), (b"c", 4)]),
                internal(2, &[(b"", 5), (b"t", 6)]),
                leaf(3, &[(b"a", b"")]),
                leaf(4, &[(b"c", b"")]),
                leaf(5, &[(b"l", b"")]),
                leaf(6, &[(b"t", b"")]),
            ],
        );
        assert_eq!(
            tree_err(fixture.check()),
            TreeError::CorruptPage {
                page_id: 5,
                reason: "key outside the range given by the higher page"
            }
        );
    }

    #[test]
    fn failed_rebuild_leaves_the_tree_unchanged() {
        let mut fixture = Fixture::empty();
        for key in 0..9 {
            fixture.insert(&[key], &[0; MAX_VALUE_LEN]).unwrap();
        }
        assert_eq!(
            tree_err(fixture.rebuild(1, 1..4)),
            TreeError::PageIdsExhausted
        );
        fixture.check().unwrap();
        assert_eq!(fixture.scan_all().unwrap().len(), 9);
        assert_eq!(fixture.rebuild(1, 1..5).unwrap().added.len(), 4);
    }

    fn delete_and_fold(fixture: &mut Fixture, keys: &[&[u8]]) {
        for key in keys {
            fixture.delete(key).unwrap();
        }
        fixture.fold();
    }

    #[test]
    fn empty_leaf_leaves_the_tree_and_a_single_child_root_is_dropped() {
        let mut fixture = Fixture::from_pages(
            0,
            [
                internal(0, &[(b"", 1), (b"m", 2), (b"t", 3)]),
                leaf(1, &[(b"a", b"")]),
                leaf(2, &[(b"m", b"")]),
                leaf(3, &[(b"t", b"")]),
            ],
        );
        delete_and_fold(&mut fixture, &[b"a"]);
        assert_eq!(fixture.live().len(), 3);
        assert!(!fixture.tree.has_page(1));
        delete_and_fold(&mut fixture, &[b"t"]);
        assert_eq!((fixture.tree.root, fixture.live().len()), (2, 1));
        delete_and_fold(&mut fixture, &[b"m"]);
        assert_eq!(fixture.live().len(), 1);
        let root = fixture.tree.root;
        assert_eq!(fixture.node_len(root), 0);
    }

    #[test]
    fn internal_page_may_keep_a_single_child() {
        let mut fixture = Fixture::from_pages(
            0,
            [
                internal(0, &[(b"", 1), (b"m", 2)]),
                internal(1, &[(b"", 3), (b"c", 4)]),
                internal(2, &[(b"", 5), (b"t", 6)]),
                leaf(3, &[(b"a", b"")]),
                leaf(4, &[(b"c", b"")]),
                leaf(5, &[(b"m", b"")]),
                leaf(6, &[(b"t", b"")]),
            ],
        );
        delete_and_fold(&mut fixture, &[b"a"]);
        assert_eq!(fixture.live().len(), 6);
        assert_eq!(fixture.get(b"c").unwrap(), Some(b"".to_vec()));
        fixture.insert(b"a", b"2").unwrap();
        fixture.fold();
        assert_eq!(fixture.get(b"a").unwrap(), Some(b"2".to_vec()));
        delete_and_fold(&mut fixture, &[b"m", b"t"]);
        assert_eq!(fixture.live().len(), 1);
    }

    fn chain(depth: u64) -> Fixture {
        let inner = (0..depth).map(|id| {
            let key = b"";
            internal(id, &[(key, id.saturating_add(1))])
        });
        Fixture::from_pages(0, inner.chain([leaf(depth, &[(b"a", b"")])]))
    }

    #[test]
    fn check_limits_the_depth_of_the_tree() {
        let limit = u64::try_from(MAX_DEPTH).unwrap();
        let mut deepest = chain(limit);
        deepest.check().unwrap();
        deepest.delete(b"a").unwrap();
        deepest.fold();
        assert_eq!(
            tree_err(chain(limit.saturating_add(1)).check()),
            TreeError::CorruptPage {
                page_id: limit.saturating_add(1),
                reason: "the tree is too deep"
            }
        );
    }

    #[test]
    fn errors_explain_the_problem() {
        let corrupt = TreeError::CorruptPage {
            page_id: 5,
            reason: "empty leaf",
        };
        assert_eq!(corrupt.to_string(), "corrupt page 5: empty leaf");
        assert_eq!(
            TreeError::MissingPage { page_id: 6 }.to_string(),
            "the tree leads to page 6, which does not exist"
        );
        assert_eq!(
            TreeError::PageIdsExhausted.to_string(),
            "page numbers are exhausted"
        );
    }

    struct CountingFile {
        inner: SimFile,
        reads: std::cell::Cell<usize>,
        max_read_len: std::cell::Cell<usize>,
        fail_after_offset: Option<u64>,
    }

    impl CountingFile {
        fn new(inner: SimFile) -> Self {
            Self {
                inner,
                reads: std::cell::Cell::new(0),
                max_read_len: std::cell::Cell::new(0),
                fail_after_offset: None,
            }
        }
    }

    impl DiskFile for CountingFile {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads.set(self.reads.get().saturating_add(1));
            self.max_read_len
                .set(self.max_read_len.get().max(buf.len()));
            if let Some(limit) = self.fail_after_offset
                && offset.saturating_add(u64::try_from(buf.len()).unwrap_or(u64::MAX)) > limit
            {
                return Err(std::io::Error::other("injected read failure"));
            }
            self.inner.read_at(offset, buf)
        }

        fn write_at(&mut self, offset: u64, buf: &[u8]) -> std::io::Result<()> {
            self.inner.write_at(offset, buf)
        }

        fn sync(&mut self) -> std::io::Result<()> {
            self.inner.sync()
        }

        fn sync_soon(&mut self) -> std::io::Result<()> {
            self.inner.sync_soon()
        }

        fn check_sync(&self) -> std::io::Result<()> {
            self.inner.check_sync()
        }

        fn set_len(&mut self, len: u64) -> std::io::Result<()> {
            self.inner.set_len(len)
        }

        fn len(&self) -> std::io::Result<u64> {
            self.inner.len()
        }

        fn try_lock(&mut self) -> std::io::Result<bool> {
            self.inner.try_lock()
        }
    }

    fn collect_next_entry<F: DiskFile>(
        scan: &mut Scan<'_, F>,
    ) -> Result<Vec<OwnedEntry>, StoreError> {
        let mut out = Vec::new();
        while let Some(item) = scan.next_entry() {
            let entry = item?;
            out.push((entry.key.to_vec(), entry.value.to_vec()));
        }
        assert!(scan.next_entry().is_none());
        Ok(out)
    }

    #[test]
    fn scan_readahead_batches_contiguous_leaves_and_respects_bounds_and_cache() {
        let leaf_count = 70_u64;
        let mut children = Vec::new();
        let mut pages = Vec::new();
        let mut expected = Vec::new();
        for i in 0..leaf_count {
            let page_id = i.saturating_add(1);
            let k1 = format!("k/{i:03}/a").into_bytes();
            let k2 = format!("k/{i:03}/b").into_bytes();
            let sep = if i == 0 { Vec::new() } else { k1.clone() };
            children.push((sep, page_id));
            pages.push(leaf(page_id, &[(&k1, b"v1"), (&k2, b"v2")]));
            expected.push((k1, b"v1".to_vec()));
            expected.push((k2, b"v2".to_vec()));
        }
        let child_refs: Vec<(&[u8], u64)> = children
            .iter()
            .map(|(sep, id)| (sep.as_slice(), *id))
            .collect();
        let mut all_pages = vec![internal(0, &child_refs)];
        all_pages.extend(pages);

        let fixture = Fixture::with_cache(0, all_pages, 4);
        let mut file = CountingFile::new(fixture.file);
        let mut tree = fixture.tree;

        let got = collect_next_entry(&mut tree.scan(&mut file, ..).unwrap()).unwrap();
        assert_eq!(got, expected);
        assert!(
            file.reads.get() < 15,
            "expected batched reads, got {} reads",
            file.reads.get()
        );
        assert!(file.max_read_len.get() >= PAGE_SIZE * 2);
        assert!(file.max_read_len.get() <= READAHEAD_PAGES * PAGE_SIZE);

        file.reads.set(0);
        file.max_read_len.set(0);
        let bounded = collect_next_entry(
            &mut tree
                .scan(&mut file, b"k/001/a".as_slice()..=b"k/002/b".as_slice())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bounded.len(), 4);
        assert!(
            file.max_read_len.get() <= PAGE_SIZE,
            "bounded scan should not over-read past end"
        );

        let excluded = collect_next_entry(
            &mut tree
                .scan(&mut file, b"k/001/a".as_slice()..b"k/002/a".as_slice())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(excluded.len(), 2);

        assert_eq!(
            tree.get(&mut file, b"k/002/a").unwrap(),
            Some(b"v1".to_vec())
        );
        file.max_read_len.set(0);
        let cached_scan = collect_next_entry(
            &mut tree
                .scan(&mut file, b"k/001/a".as_slice()..b"k/003/a".as_slice())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cached_scan.len(), 4);
        assert_eq!(
            file.max_read_len.get(),
            0,
            "bounded scan should not read the leaf outside the end"
        );
    }

    #[test]
    fn scan_readahead_stops_at_non_contiguous_or_non_live_child() {
        let fixture = Fixture::with_cache(
            0,
            [
                internal(0, &[(b"", 1), (b"b", 2), (b"c", 5)]),
                leaf(1, &[(b"a", b"1")]),
                leaf(2, &[(b"b", b"2")]),
                leaf(5, &[(b"c", b"5")]),
            ],
            4,
        );
        let mut file = CountingFile::new(fixture.file);
        let mut tree = fixture.tree;
        let got = collect_next_entry(&mut tree.scan(&mut file, ..).unwrap()).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(file.max_read_len.get(), PAGE_SIZE);

        let fixture = Fixture::with_cache(
            0,
            [
                internal(0, &[(b"", 1), (b"b", 2), (b"c", 3)]),
                leaf(1, &[(b"a", b"1")]),
                leaf(2, &[(b"b", b"2")]),
                leaf(3, &[(b"c", b"3")]),
            ],
            4,
        );
        let mut file = CountingFile::new(fixture.file);
        let mut tree = fixture.tree;
        if let Mode::Walked { ids } = &mut tree.live.mode {
            assert!(ids.remove(&3));
        }
        file.max_read_len.set(0);
        let mut scan = tree.scan(&mut file, ..).unwrap();
        assert_eq!(scan.next_entry().unwrap().unwrap().key, b"a");
        assert_eq!(scan.next_entry().unwrap().unwrap().key, b"b");
        assert!(matches!(
            scan.next_entry(),
            Some(Err(StoreError::Tree(TreeError::MissingPage { page_id: 3 })))
        ));
        drop(scan);
        assert_eq!(file.max_read_len.get(), PAGE_SIZE);
    }

    #[test]
    fn scan_readahead_falls_back_to_single_page_on_batch_io_error() {
        let mut fixture = Fixture::with_cache(
            0,
            [
                internal(0, &[(b"", 1), (b"b", 2), (b"c", 3)]),
                leaf(1, &[(b"a", b"1")]),
                leaf(2, &[(b"b", b"2")]),
                leaf(3, &[(b"c", b"3")]),
            ],
            4,
        );
        let mut file = CountingFile::new(fixture.file);
        file.fail_after_offset = Some(crate::store::page_offset(3).unwrap());
        let mut scan = fixture.tree.scan(&mut file, ..).unwrap();
        assert_eq!(
            scan.next_entry().unwrap().unwrap(),
            ScanEntry {
                key: b"a",
                value: b"1"
            }
        );
        assert_eq!(
            scan.next_entry().unwrap().unwrap(),
            ScanEntry {
                key: b"b",
                value: b"2"
            }
        );
        assert!(matches!(scan.next_entry(), Some(Err(StoreError::Io(_)))));
    }

    #[test]
    fn scan_next_entry_merges_pending_and_works_with_one_cache_frame() {
        let mut fixture = Fixture::with_cache(
            0,
            [
                internal(0, &[(b"", 1), (b"d", 2), (b"g", 3)]),
                leaf(1, &[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]),
                leaf(2, &[(b"d", b"4"), (b"e", b"5")]),
                leaf(3, &[(b"g", b"7"), (b"h", b"8")]),
            ],
            1,
        );
        fixture.insert(b"b", b"22").unwrap();
        fixture.delete(b"d").unwrap();
        fixture.insert(b"f", b"6").unwrap();
        fixture.delete(b"h").unwrap();
        fixture.insert(b"z", b"9").unwrap();

        let via_ref =
            collect_next_entry(&mut fixture.tree.scan(&mut fixture.file, ..).unwrap()).unwrap();
        let via_iter: Vec<_> = fixture
            .tree
            .scan(&mut fixture.file, ..)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(via_ref, via_iter);
        assert_eq!(
            via_ref,
            vec![
                (b"a".to_vec(), b"1".to_vec()),
                (b"b".to_vec(), b"22".to_vec()),
                (b"c".to_vec(), b"3".to_vec()),
                (b"e".to_vec(), b"5".to_vec()),
                (b"f".to_vec(), b"6".to_vec()),
                (b"g".to_vec(), b"7".to_vec()),
                (b"z".to_vec(), b"9".to_vec()),
            ]
        );

        let bounded = collect_next_entry(
            &mut fixture
                .tree
                .scan(
                    &mut fixture.file,
                    (
                        Bound::Excluded(b"a".as_slice()),
                        Bound::Included(b"f".as_slice()),
                    ),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            bounded,
            vec![
                (b"b".to_vec(), b"22".to_vec()),
                (b"c".to_vec(), b"3".to_vec()),
                (b"e".to_vec(), b"5".to_vec()),
                (b"f".to_vec(), b"6".to_vec()),
            ]
        );

        let excluded_pending = collect_next_entry(
            &mut fixture
                .tree
                .scan(
                    &mut fixture.file,
                    (
                        Bound::Included(b"a".as_slice()),
                        Bound::Excluded(b"f".as_slice()),
                    ),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            excluded_pending,
            vec![
                (b"a".to_vec(), b"1".to_vec()),
                (b"b".to_vec(), b"22".to_vec()),
                (b"c".to_vec(), b"3".to_vec()),
                (b"e".to_vec(), b"5".to_vec()),
            ]
        );

        let excluded_override = collect_next_entry(
            &mut fixture
                .tree
                .scan(
                    &mut fixture.file,
                    (
                        Bound::Included(b"a".as_slice()),
                        Bound::Excluded(b"b".as_slice()),
                    ),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(excluded_override, vec![(b"a".to_vec(), b"1".to_vec())]);
    }

    fn fixture_with_page(bytes: &[u8; PAGE_SIZE]) -> Fixture {
        let mut fixture = Fixture::with_cache(
            0,
            [
                internal(0, &[(b"", 1), (b"b", 2)]),
                leaf(1, &[(b"a", b"1")]),
                leaf(2, &[(b"b", b"2")]),
            ],
            4,
        );
        fixture
            .file
            .write_at(crate::store::page_offset(2).unwrap(), bytes)
            .unwrap();
        fixture
    }

    #[test]
    fn scan_detects_wrong_page_id_and_corrupt_leaf_in_batch() {
        let mut bad_id = leaf(99, &[(b"b", b"2")]);
        bad_id.page_id = 99;
        let mut fixture = fixture_with_page(&bad_id.encode());
        let err = collect_next_entry(&mut fixture.tree.scan(&mut fixture.file, ..).unwrap());
        assert!(matches!(
            err,
            Err(StoreError::WrongPage {
                page_id: 2,
                found: 99
            })
        ));

        let mut bad_checksum = leaf(2, &[(b"b", b"2")]).encode();
        bad_checksum[PAGE_SIZE - 1] ^= 0x01;
        let mut fixture = fixture_with_page(&bad_checksum);
        let err = collect_next_entry(&mut fixture.tree.scan(&mut fixture.file, ..).unwrap());
        assert!(matches!(
            err,
            Err(StoreError::DamagedPage {
                page_id: 2,
                cause: crate::format::FormatError::ChecksumMismatch { .. }
            })
        ));

        let mut bad_body = leaf(2, &[(b"b", b"2")]).encode();
        bad_body[crate::format::PAGE_HEADER_SIZE + 2] ^= 0x01;
        let mut fixture = fixture_with_page(&bad_body);
        let err = collect_next_entry(&mut fixture.tree.scan(&mut fixture.file, ..).unwrap());
        assert!(matches!(
            err,
            Err(StoreError::DamagedPage {
                page_id: 2,
                cause: crate::format::FormatError::ChecksumMismatch { .. }
            })
        ));

        let mut bad_reserved = leaf(2, &[(b"b", b"2")]).encode();
        bad_reserved[6] = 1;
        let checksum = crate::checksum::crc32c(&bad_reserved[..PAGE_SIZE - 4]);
        bad_reserved[PAGE_SIZE - 4..].copy_from_slice(&checksum.to_le_bytes());
        let mut fixture = fixture_with_page(&bad_reserved);
        let err = collect_next_entry(&mut fixture.tree.scan(&mut fixture.file, ..).unwrap());
        assert!(matches!(
            err,
            Err(StoreError::DamagedPage {
                page_id: 2,
                cause: crate::format::FormatError::NonZeroReserved {
                    kind: "page",
                    offset: 6
                }
            })
        ));

        let mut fixture = Fixture::with_cache(
            0,
            [
                internal(0, &[(b"", 1), (b"b", 2), (b"c", 3)]),
                leaf(1, &[(b"a", b"1")]),
                leaf(2, &[(b"b", b"2")]),
                leaf(3, &[(b"c", b"3")]),
            ],
            4,
        );
        fixture
            .file
            .write_at(crate::store::page_offset(2).unwrap(), &bad_body)
            .unwrap();
        let mut fallback = CountingFile::new(fixture.file);
        fallback.fail_after_offset = Some(crate::store::page_offset(3).unwrap());
        let mut scan = fixture.tree.scan(&mut fallback, ..).unwrap();
        assert_eq!(scan.next_entry().unwrap().unwrap().key, b"a");
        assert!(matches!(
            scan.next_entry(),
            Some(Err(StoreError::DamagedPage {
                page_id: 2,
                cause: crate::format::FormatError::ChecksumMismatch { .. }
            }))
        ));
    }

    #[test]
    fn walked_reads_still_check_generation_and_layout() {
        let pages = || {
            [
                internal(2, &[(b"", 3), (b"m", 4)]),
                leaf(3, &[(b"a", b"1")]),
                leaf(4, &[(b"m", b"2")]),
            ]
        };
        let mut fixture = unwalked(2, pages());
        fixture.tree.walk(&fixture.file).unwrap();
        let mut newer = leaf(4, &[(b"m", b"2")]);
        newer.generation = 2;
        fixture.overwrite_at(4, &newer);
        assert!(matches!(
            fixture.get(b"m"),
            Err(StoreError::PageNewerThanSuperblock {
                page_id: 4,
                page: 2,
                superblock: 1
            })
        ));
        let mut fixture = unwalked(2, pages());
        fixture.tree.walk(&fixture.file).unwrap();
        fixture.overwrite_at(4, &newer);
        assert!(matches!(
            fixture.scan_from(b"m").err(),
            Some(StoreError::PageNewerThanSuperblock {
                page_id: 4,
                page: 2,
                superblock: 1
            })
        ));
        let mut fixture = unwalked(2, pages());
        fixture.tree.walk(&fixture.file).unwrap();
        fixture.overwrite_at(4, &leaf(4, &[(b"l", b"x")]));
        let expected = TreeError::CorruptPage {
            page_id: 4,
            reason: OUTSIDE_RANGE,
        };
        assert_eq!(tree_err(fixture.get(b"m")), expected);
        let mut fixture = unwalked(2, pages());
        fixture.tree.walk(&fixture.file).unwrap();
        fixture.overwrite_at(4, &leaf(4, &[(b"l", b"x")]));
        assert_eq!(scan_tree_err(fixture.scan_from(b"m").err()), expected);
    }

    #[test]
    fn fast_start_rejects_leaves_at_different_depths() {
        let pages = || {
            [
                internal(2, &[(b"", 3), (b"m", 4)]),
                leaf(3, &[(b"a", b"1")]),
                internal(4, &[(b"", 5)]),
                leaf(5, &[(b"m", b"2")]),
            ]
        };
        let expected = TreeError::CorruptPage {
            page_id: 5,
            reason: "leaves are at different depths",
        };
        let mut fixture = unwalked(2, pages());
        assert_eq!(fixture.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(tree_err(fixture.get(b"m")), expected);
        let mut fixture = unwalked(2, pages());
        let entries = fixture.scan_take(3);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].as_ref().unwrap(),
            &(b"a".to_vec(), b"1".to_vec())
        );
        match &entries[1] {
            Err(StoreError::Tree(err)) => assert_eq!(*err, expected),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn bounded_scan_stops_before_a_leaf_outside_end() {
        let pages = || {
            [
                internal(0, &[(b"", 1), (b"m", 2)]),
                leaf(1, &[(b"a", b"1")]),
                leaf(2, &[(b"m", b"2")]),
            ]
        };
        let ranges = [
            (
                Bound::Included(b"a".as_slice()),
                Bound::Included(b"a".as_slice()),
            ),
            (
                Bound::Included(b"a".as_slice()),
                Bound::Included(b"b".as_slice()),
            ),
            (
                Bound::Included(b"a".as_slice()),
                Bound::Excluded(b"b".as_slice()),
            ),
        ];
        for range in ranges {
            let mut fixture = Fixture::from_pages(0, pages());
            let _removed = fixture.live().remove(&2);
            let _cached = fixture.tree.cache.remove(2);
            let Fixture { file, tree } = &mut fixture;
            let got = collect_next_entry(&mut tree.scan(file, range).unwrap()).unwrap();
            assert_eq!(got, vec![(b"a".to_vec(), b"1".to_vec())]);
        }
        let mut fixture = Fixture::from_pages(0, pages());
        fixture
            .file
            .write_at(
                crate::store::page_offset(2).unwrap(),
                &[0u8; crate::format::PAGE_SIZE],
            )
            .unwrap();
        let _cached = fixture.tree.cache.remove(2);
        let Fixture { file, tree } = &mut fixture;
        let got =
            collect_next_entry(&mut tree.scan(file, b"a".as_slice()..=b"a".as_slice()).unwrap())
                .unwrap();
        assert_eq!(got, vec![(b"a".to_vec(), b"1".to_vec())]);
    }
}
