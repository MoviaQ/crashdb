//! Drzewo B+: szybkie znajdowanie kluczy, nadpisywanie i skan zakresu.
//!
//! Wpisy leżą w liściach, a strony wewnętrzne prowadzą do właściwego liścia.
//! Układ wpisów na stronie opisuje moduł `node`. Liście nie wskazują na siebie
//! nawzajem: przy zapisie w nowych miejscach (decyzja 0005) zmiana jednego
//! liścia wymuszałaby przepisanie sąsiadów. Skan wraca więc do strony wyżej.
//!
//! Strony z dysku są czytane przez cache o stałej liczbie ramek. Strony w
//! pamięci się nie zmieniają. Zmiany czekają obok nich, ułożone według kluczy,
//! aż checkpoint złoży każdą zmienioną stronę raz (decyzja 0013). Złożona strona
//! trafia do cache jako brudna i może zostać zapisana na nowe miejsce jeszcze
//! przed końcem checkpointu, gdy cache ją wypchnie.
//!
//! Usunięcie to poprawka „nie ma tego klucza”, która nie trafia na dysk. Pusta
//! strona znika z drzewa, a częściowo pustych nie łączymy, więc strona
//! wewnętrzna może mieć jednego potomka (decyzja 0015). Strona główna z jednym
//! potomkiem ustępuje mu miejsca.

mod node;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet, btree_map};
use std::error::Error;
use std::fmt;
use std::iter::Peekable;
use std::num::NonZeroUsize;
use std::ops::{Bound, RangeBounds};
use std::sync::Arc;

use crate::cache::PageCache;
use crate::disk::DiskFile;
use crate::format::{Page, PageType};
use crate::store::{FIRST_PAGE_ID, StoreError, read_page, write_page};
use node::{Entry, Node, build, divide, shortest_separator};

/// Największa długość klucza w bajtach (decyzja 0009).
pub const MAX_KEY_LEN: usize = 128;

/// Największa długość wartości w bajtach (decyzja 0009).
pub const MAX_VALUE_LEN: usize = 1024;

/// Najwięcej poziomów pod stroną główną. Zdrowe drzewo ma ich kilka, bo rośnie
/// tylko przez podział strony głównej. Składanie stron jest rekurencyjne, więc
/// długi łańcuch stron z jednym potomkiem przepełniłby stos.
const MAX_DEPTH: usize = 64;

const NO_CHILDREN: &str = "strona wewnętrzna nie ma potomków";
const CYCLE: &str = "drzewo prowadzi z niej z powrotem do niej samej";

/// Błąd operacji na drzewie.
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
                "{what} ma {len} B, a limit to {max} B (za dużo o {excess} B)"
            )
        };
        match self {
            Self::KeyTooLong { len } => over_limit("klucz", *len, MAX_KEY_LEN),
            Self::ValueTooLong { len } => over_limit("wartość", *len, MAX_VALUE_LEN),
            Self::CorruptPage { page_id, reason } => {
                write!(f, "uszkodzona strona {page_id}: {reason}")
            }
            Self::MissingPage { page_id } => {
                write!(f, "drzewo prowadzi do strony {page_id}, której nie ma")
            }
            Self::PageIdsExhausted => write!(f, "skończyły się numery stron"),
        }
    }
}

impl Error for TreeError {}

/// Drzewo B+ na stronach po 4 KB.
///
/// Klucze są uporządkowane bajt po bajcie. Pusty klucz i pusta wartość są
/// dozwolone. Strony obowiązującej wersji są czytane z dysku przez cache.
#[derive(Debug)]
pub(crate) struct Tree {
    root: u64,
    /// Zmiany od ostatniego checkpointu. Mają pierwszeństwo przed stronami.
    /// `None` oznacza usunięty klucz.
    pending: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// Strony, do których prowadzi drzewo z ostatniego checkpointu.
    live: HashSet<u64>,
    cache: PageCache,
}

/// Dostęp do stron obowiązującej wersji przez cache i plik.
struct Pager<'a, F> {
    file: &'a mut F,
    cache: &'a mut PageCache,
}

impl<F: DiskFile> Pager<'_, F> {
    /// Zwraca stronę z cache albo czyta ją z dysku i wkłada do cache.
    fn load(&mut self, page_id: u64) -> Result<Arc<Page>, StoreError> {
        if let Some(page) = self.cache.get(page_id) {
            return Ok(page);
        }
        let page = read_page(self.file, page_id)?;
        let Pager { file, cache } = self;
        cache
            .put(page, false, |dirty| write_page(&mut **file, dirty))
            .map_err(StoreError::from)?;
        cache.get(page_id).ok_or(StoreError::CacheAllInUse)
    }

    /// Zwraca stronę obowiązującej wersji drzewa.
    ///
    /// Numer spoza obowiązującej wersji to brakująca strona, nawet jeśli na
    /// dysku leży pod nim stara lub nieukończona strona.
    fn load_live(&mut self, live: &HashSet<u64>, page_id: u64) -> Result<Arc<Page>, StoreError> {
        if !live.contains(&page_id) {
            return Err(TreeError::MissingPage { page_id }.into());
        }
        self.load(page_id)
    }

    /// Wkłada nową, zmienioną stronę jako brudną.
    fn put_dirty(&mut self, page: Page) -> Result<(), StoreError> {
        let Pager { file, cache } = self;
        cache
            .put(page, true, |dirty| write_page(&mut **file, dirty))
            .map_err(StoreError::from)
    }

    /// Zapisuje wszystkie brudne strony z cache.
    fn flush_dirty(&mut self) -> Result<(), StoreError> {
        let Pager { file, cache } = self;
        cache.flush_dirty(|dirty| write_page(&mut **file, dirty))
    }
}

impl Tree {
    /// Tworzy drzewo z jedną stroną główną, która zaraz zostanie zapisana na dysku.
    pub(crate) fn new(root: u64, cache_frames: NonZeroUsize) -> Self {
        Self {
            root,
            pending: BTreeMap::new(),
            live: HashSet::from([root]),
            cache: PageCache::new(cache_frames),
        }
    }

    /// Sprawdza całe drzewo z dysku i buduje jego stan w pamięci.
    ///
    /// Strony są czytane przez cache, więc drzewo może być większe niż pamięć.
    pub(crate) fn open<F: DiskFile>(
        file: &mut F,
        root: u64,
        generation: u64,
        page_count: u64,
        cache_frames: NonZeroUsize,
    ) -> Result<Self, StoreError> {
        let mut cache = PageCache::new(cache_frames);
        let live = {
            let mut pager = Pager {
                file,
                cache: &mut cache,
            };
            verify_tree(
                &mut pager,
                root,
                |page_id| {
                    if (FIRST_PAGE_ID..page_count).contains(&page_id) {
                        Ok(())
                    } else {
                        Err(StoreError::PageOutOfRange {
                            page_id,
                            page_count,
                        })
                    }
                },
                |page_id, page| {
                    if page.generation > generation {
                        Err(StoreError::PageNewerThanSuperblock {
                            page_id,
                            page: page.generation,
                            superblock: generation,
                        })
                    } else {
                        Ok(())
                    }
                },
            )?
        };
        Ok(Self {
            root,
            pending: BTreeMap::new(),
            live,
            cache,
        })
    }

    pub(crate) fn has_page(&self, page_id: u64) -> bool {
        self.live.contains(&page_id)
    }

    /// Zwraca wartość klucza albo `None`, gdy klucza nie ma.
    pub(crate) fn get<F: DiskFile>(
        &mut self,
        file: &mut F,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, StoreError> {
        if let Some(value) = self.pending.get(key) {
            return Ok(value.clone());
        }
        let Tree {
            root, live, cache, ..
        } = self;
        let live: &HashSet<u64> = live;
        let mut pager = Pager { file, cache };
        let mut page_id = *root;
        let mut path: Vec<u64> = Vec::new();
        loop {
            if path.contains(&page_id) {
                return Err(TreeError::CorruptPage {
                    page_id,
                    reason: CYCLE,
                }
                .into());
            }
            let page = pager.load_live(live, page_id)?;
            let node = Node::new(&page);
            match node.page_type() {
                PageType::Leaf => {
                    let index = node.count_while(key, Ordering::is_lt)?;
                    if index == node.len()? {
                        return Ok(None);
                    }
                    let (found, value) = node.entry(index)?;
                    return Ok((found == key).then(|| value.to_vec()));
                }
                PageType::Internal => {
                    let not_after = node.count_while(key, Ordering::is_le)?;
                    let Some(index) = not_after.checked_sub(1) else {
                        return Err(node.corrupt(NO_CHILDREN).into());
                    };
                    let child = node.child(index)?;
                    path.push(page_id);
                    page_id = child;
                }
            }
        }
    }

    /// Wstawia klucz albo nadpisuje jego wartość.
    ///
    /// Gdy zwraca błąd, drzewo pozostaje niezmienione.
    pub(crate) fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), TreeError> {
        check_key_len(key)?;
        if value.len() > MAX_VALUE_LEN {
            return Err(TreeError::ValueTooLong { len: value.len() });
        }
        let _previous = self.pending.insert(key.to_vec(), Some(value.to_vec()));
        Ok(())
    }

    /// Usuwa klucz. Gdy go nie ma, nic się nie zmienia.
    pub(crate) fn delete(&mut self, key: &[u8]) -> Result<(), TreeError> {
        check_key_len(key)?;
        let _previous = self.pending.insert(key.to_vec(), None);
        Ok(())
    }

    /// Zwraca wpisy z zakresu w kolejności kluczy: kopię klucza i wartość.
    ///
    /// Gdy początek zakresu leży za końcem, wynik jest pusty.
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
        } = &mut *self;
        let live: &HashSet<u64> = live;
        let mut pager = Pager { file, cache };
        let mut path: Vec<PathStep> = Vec::new();
        let mut page_id = *root;
        let leaf_index;
        loop {
            if path.iter().any(|step| step.page_id == page_id) {
                return Err(TreeError::CorruptPage {
                    page_id,
                    reason: CYCLE,
                }
                .into());
            }
            let page = pager.load_live(live, page_id)?;
            let node = Node::new(&page);
            if node.page_type() == PageType::Internal {
                let not_after = node.count_while(key, Ordering::is_le)?;
                let Some(index) = not_after.checked_sub(1) else {
                    return Err(node.corrupt(NO_CHILDREN).into());
                };
                let child = node.child(index)?;
                path.push(PathStep { page_id, index });
                page_id = child;
            } else {
                leaf_index = match start {
                    Bound::Excluded(_) => node.count_while(key, Ordering::is_le)?,
                    Bound::Included(_) | Bound::Unbounded => {
                        node.count_while(key, Ordering::is_lt)?
                    }
                };
                break;
            }
        }
        // Bieżący potomek jest już wybrany, więc następny w kolejności to ten za nim.
        for step in &mut path {
            step.index = step.index.saturating_add(1);
        }
        path.push(PathStep {
            page_id,
            index: leaf_index,
        });
        let pending = pending
            .range::<[u8], _>((start, Bound::Unbounded))
            .peekable();
        Ok(Scan {
            pager,
            live,
            path,
            page_entry: None,
            pending,
            end,
            done: false,
        })
    }

    /// Składa od nowa strony, których dotyczą czekające zmiany.
    ///
    /// Nowe strony dostają kolejne numery z `free_ids`, są wkładane do cache
    /// jako brudne i mogą zostać zapisane na dysk przy wypychaniu. Drzewo zmieni
    /// się dopiero w [`Self::install`], więc błąd niczego nie psuje.
    pub(crate) fn rebuild<'a, F: DiskFile>(
        &'a mut self,
        file: &'a mut F,
        generation: u64,
        free_ids: impl Iterator<Item = u64>,
    ) -> Result<Rebuilt, StoreError> {
        if self.pending.is_empty() {
            return Ok(Rebuilt {
                root: self.root,
                added: Vec::new(),
                replaced: HashSet::new(),
            });
        }
        let Tree {
            root,
            pending,
            live,
            cache,
        } = self;
        let old_root = *root;
        let changes: Vec<Change<'_>> = pending
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_deref()))
            .collect();
        let mut rebuild = Rebuild {
            pager: Pager { file, cache },
            live,
            generation,
            free_ids,
            added: Vec::new(),
            replaced: HashSet::new(),
        };
        match rebuild.build(old_root, &changes) {
            Ok(root) => Ok(Rebuilt {
                root,
                added: std::mem::take(&mut rebuild.added),
                replaced: std::mem::take(&mut rebuild.replaced),
            }),
            Err(err) => {
                let Rebuild { pager, live, .. } = rebuild;
                pager.cache.retain(|id| live.contains(&id));
                Err(err)
            }
        }
    }

    /// Zapisuje brudne strony z cache, żeby można było zrobić `sync` i superblock.
    pub(crate) fn flush_pages<F: DiskFile>(&mut self, file: &mut F) -> Result<(), StoreError> {
        let mut pager = Pager {
            file,
            cache: &mut self.cache,
        };
        pager.flush_dirty()
    }

    /// Włącza złożone strony do drzewa po udanym superblocku.
    pub(crate) fn install(&mut self, rebuilt: Rebuilt) {
        for page_id in rebuilt.replaced {
            let _removed = self.live.remove(&page_id);
            let _old = self.cache.remove(page_id);
        }
        for page_id in rebuilt.added {
            let _new = self.live.insert(page_id);
        }
        self.root = rebuilt.root;
        self.pending.clear();
    }

    /// Usuwa z cache strony, które nie należą do obowiązującej wersji drzewa.
    ///
    /// Nieudany checkpoint zostawia po sobie nowe strony tylko w cache. Wolno
    /// je porzucić bez zapisu, bo superblock nadal wskazuje starą wersję.
    pub(crate) fn discard_uncommitted(&mut self) {
        let live = &self.live;
        self.cache.retain(|id| live.contains(&id));
    }

    /// Sprawdza budowę wszystkich stron obowiązującej wersji drzewa.
    pub(crate) fn check<F: DiskFile>(&mut self, file: &mut F) -> Result<(), StoreError> {
        let Tree {
            root, live, cache, ..
        } = self;
        let live: &HashSet<u64> = live;
        let seen = {
            let mut pager = Pager { file, cache };
            verify_tree(
                &mut pager,
                *root,
                |page_id| {
                    if live.contains(&page_id) {
                        Ok(())
                    } else {
                        Err(TreeError::MissingPage { page_id }.into())
                    }
                },
                |_, _| Ok(()),
            )?
        };
        if let Some(page_id) = live.iter().copied().find(|id| !seen.contains(id)) {
            return Err(TreeError::CorruptPage {
                page_id,
                reason: "nie prowadzi do niej żadna droga",
            }
            .into());
        }
        Ok(())
    }
}

/// Sprawdza całe drzewo, czytając strony przez `pager`.
///
/// `before_load` może odrzucić numer strony, zanim spróbujemy ją przeczytać
/// (np. numer spoza pliku), a `after_load` sprawdza odczytaną stronę (np. jej
/// generację). Zwraca numery wszystkich stron, do których prowadzi drzewo.
fn verify_tree<F: DiskFile>(
    pager: &mut Pager<'_, F>,
    root: u64,
    mut before_load: impl FnMut(u64) -> Result<(), StoreError>,
    mut after_load: impl FnMut(u64, &Page) -> Result<(), StoreError>,
) -> Result<HashSet<u64>, StoreError> {
    let mut seen = HashSet::new();
    let mut leaf_depth = None;
    let mut to_visit = vec![Subtree {
        page_id: root,
        depth: 0,
        lower: Vec::new(),
        upper: None,
    }];
    while let Some(subtree) = to_visit.pop() {
        before_load(subtree.page_id)?;
        let page = pager.load(subtree.page_id)?;
        after_load(subtree.page_id, &page)?;
        let node = Node::new(&page);
        if !seen.insert(subtree.page_id) {
            return Err(node
                .corrupt("prowadzi do niej więcej niż jedna droga")
                .into());
        }
        if subtree.depth > MAX_DEPTH {
            return Err(node.corrupt("drzewo jest za głębokie").into());
        }
        let entries = node.entries()?;
        check_node(node, &entries, &subtree)?;
        match node.page_type() {
            PageType::Leaf => {
                if *leaf_depth.get_or_insert(subtree.depth) != subtree.depth {
                    return Err(node.corrupt("liście są na różnych głębokościach").into());
                }
            }
            PageType::Internal => {
                let uppers = entries.iter().skip(1).map(|(key, _)| Some(key.clone()));
                let uppers = uppers.chain([subtree.upper.clone()]);
                for (index, ((key, _), upper)) in entries.iter().zip(uppers).enumerate() {
                    to_visit.push(Subtree {
                        page_id: node.child(index)?,
                        depth: subtree.depth.saturating_add(1),
                        lower: if index == 0 { &subtree.lower } else { key }.clone(),
                        upper,
                    });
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

/// Czekająca zmiana: klucz i nowa wartość albo `None` po usunięciu.
type Change<'t> = (&'t [u8], Option<&'t [u8]>);

/// Wpis oddany przez skan: klucz i wartość są kopiami.
type OwnedEntry = (Vec<u8>, Vec<u8>);

/// Dolna granica kluczy potomka i jego numer.
type Child = (Vec<u8>, [u8; 8]);

/// Wpisy odczytane ze starej strony, już bez pożyczania jej z cache.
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

/// Wynik składania stron, jeszcze nie włączony do drzewa.
pub(crate) struct Rebuilt {
    pub(crate) root: u64,
    /// Nowe numery stron zapisane w cache (część mogła już trafić na dysk).
    pub(crate) added: Vec<u64>,
    /// Strony obowiązującej wersji, które nowe drzewo zastępuje.
    pub(crate) replaced: HashSet<u64>,
}

/// Składanie zmienionych stron, od liści w górę.
struct Rebuild<'a, F, I> {
    pager: Pager<'a, F>,
    live: &'a HashSet<u64>,
    generation: u64,
    free_ids: I,
    added: Vec<u64>,
    replaced: HashSet<u64>,
}

impl<F: DiskFile, I: Iterator<Item = u64>> Rebuild<'_, F, I> {
    /// Składa całe nowe drzewo z podanych zmian. Zwraca nowy numer strony głównej.
    fn build(&mut self, old_root: u64, changes: &[Change<'_>]) -> Result<u64, StoreError> {
        let mut top = self.subtree(old_root, changes)?;
        // Strona główna się podzieliła, więc nad częściami staje nowa.
        while top.len() > 1 {
            let parts = self.write(PageType::Internal, old_root, &as_entries(&top), top.len())?;
            if parts.len() >= top.len() {
                return Err(TreeError::CorruptPage {
                    page_id: old_root,
                    reason: "podział strony się nie kończy",
                }
                .into());
            }
            top = parts;
        }
        match top.first() {
            Some((_, id)) => self.drop_single_child_roots(u64::from_le_bytes(*id)),
            // Znikły wszystkie klucze. Stroną główną zostaje pusty liść.
            None => self.add_page(PageType::Leaf, &[]),
        }
    }

    /// Składa stronę z jej zmianami. Zwraca strony, które ją zastępują, a gdy
    /// nic na niej nie zostaje, żadnej.
    ///
    /// Pierwsza ma pustą dolną granicę, bo prawdziwą zna strona wyżej.
    fn subtree(&mut self, page_id: u64, changes: &[Change<'_>]) -> Result<Vec<Child>, StoreError> {
        let old = {
            let page = self.pager.load_live(self.live, page_id)?;
            let node = Node::new(&page);
            if !self.replaced.insert(page_id) {
                return Err(node.corrupt(CYCLE).into());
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
            OldPage::Leaf(old_entries) => {
                let is_append = match (old_entries.last(), changes.first()) {
                    (Some((last, _)), Some((first, _))) => last.as_slice() < *first,
                    _ => true,
                };
                let appended = if is_append {
                    changes.iter().filter(|(_, value)| value.is_some()).count()
                } else {
                    0
                };
                let mut merged: BTreeMap<Vec<u8>, Vec<u8>> = old_entries.into_iter().collect();
                for &(key, value) in changes {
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
            OldPage::Internal(children) => {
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
                for ((key, child), upper) in children.iter().zip(uppers) {
                    let mine;
                    (mine, rest) = rest.split_at(match upper {
                        Some(upper) => rest.partition_point(|(key, _)| *key < upper),
                        None => rest.len(),
                    });
                    if mine.is_empty() {
                        rebuilt.push((key.clone(), child.to_le_bytes()));
                    } else {
                        let mut parts = self.subtree(*child, mine)?;
                        if let Some((lower, _)) = parts.first_mut() {
                            lower.clone_from(key);
                        }
                        // Nowe strony na końcu liczą się jako dopisane, gdy
                        // wcześniej żadna nie doszła.
                        if upper.is_none() && !grew {
                            appended = parts.len().saturating_sub(1);
                        }
                        grew |= parts.len() > 1;
                        rebuilt.extend(parts);
                    }
                }
                self.write(PageType::Internal, page_id, &as_entries(&rebuilt), appended)
            }
        }
    }

    /// Zapisuje wpisy na tylu nowych stronach, ile trzeba.
    ///
    /// `old_page_id` służy tylko do opisania błędu, a `appended` do wyboru podziału.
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
                reason: "wpisu nie da się zmieścić na żadnej stronie",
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

    /// Buduje nową stronę, wkłada ją do cache jako brudną i zwraca jej numer.
    fn add_page(&mut self, page_type: PageType, entries: &[Entry<'_>]) -> Result<u64, StoreError> {
        let page_id = self.free_ids.next().ok_or(TreeError::PageIdsExhausted)?;
        let mut page = build(page_type, page_id, entries)?;
        page.generation = self.generation;
        self.pager.put_dirty(page)?;
        self.added.push(page_id);
        Ok(page_id)
    }

    /// Usuwa z góry drzewa strony wewnętrzne z jednym potomkiem i zwraca nową
    /// stronę główną. Liście pozostają przy tym na równej głębokości.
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

/// Poddrzewo do sprawdzenia: klucze muszą być w zakresie `lower..upper`.
struct Subtree {
    page_id: u64,
    depth: usize,
    lower: Vec<u8>,
    upper: Option<Vec<u8>>,
}

fn check_node(node: Node<'_>, entries: &[Entry<'_>], subtree: &Subtree) -> Result<(), TreeError> {
    if !entries.is_sorted_by(|(a, _), (b, _)| a < b) {
        return Err(node.corrupt("klucze nie rosną"));
    }
    // Układ strony wynika jednoznacznie z wpisów, więc wystarczy zbudować ją
    // drugi raz. To wykrywa też zły numer strony i śmieci poza wpisami.
    if !node.matches_rebuilt(&build(node.page_type(), subtree.page_id, entries)?) {
        return Err(node.corrupt("układ strony nie zgadza się z wpisami"));
    }
    if entries.iter().any(|(key, _)| key.len() > MAX_KEY_LEN) {
        return Err(node.corrupt("klucz przekracza limit"));
    }
    let bounded = match node.page_type() {
        PageType::Leaf => {
            if entries.is_empty() && subtree.depth > 0 {
                return Err(node.corrupt("pusty liść"));
            }
            if entries.iter().any(|(_, value)| value.len() > MAX_VALUE_LEN) {
                return Err(node.corrupt("wartość przekracza limit"));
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
        return Err(node.corrupt("klucz poza zakresem podanym przez stronę wyżej"));
    }
    Ok(())
}

/// Wpisy z zakresu w kolejności kluczy. Po błędzie skan się kończy.
pub struct Scan<'a, F: DiskFile> {
    pager: Pager<'a, F>,
    live: &'a HashSet<u64>,
    /// Od strony głównej do bieżącej; indeks wskazuje następny wpis.
    path: Vec<PathStep>,
    /// Wpis odczytany ze strony, który czeka na mniejsze klucze ze zmian.
    page_entry: Option<OwnedEntry>,
    pending: Peekable<btree_map::Range<'a, Vec<u8>, Option<Vec<u8>>>>,
    end: Bound<&'a [u8]>,
    done: bool,
}

impl<F: DiskFile> Scan<'_, F> {
    /// Następny wpis z obu źródeł. Przy tym samym kluczu wygrywa zmiana, a
    /// usunięte klucze są pomijane.
    fn advance(&mut self) -> Result<Option<OwnedEntry>, StoreError> {
        let entry = loop {
            if self.page_entry.is_none() {
                self.page_entry = self.next_from_pages()?;
            }
            let page_key = self.page_entry.as_ref().map(|(key, _)| key.as_slice());
            let change = self
                .pending
                .next_if(|(key, _)| page_key.is_none_or(|page_key| key.as_slice() <= page_key));
            let Some((key, value)) = change else {
                break self.page_entry.take();
            };
            if page_key == Some(key.as_slice()) {
                self.page_entry = None;
            }
            if let Some(value) = value {
                break Some((key.clone(), value.clone()));
            }
        };
        Ok(entry.filter(|(key, _)| match self.end {
            Bound::Included(end) => key.as_slice() <= end,
            Bound::Excluded(end) => key.as_slice() < end,
            Bound::Unbounded => true,
        }))
    }

    fn next_from_pages(&mut self) -> Result<Option<OwnedEntry>, StoreError> {
        loop {
            let Some(step) = self.path.last() else {
                return Ok(None);
            };
            let page_id = step.page_id;
            let index = step.index;
            let live = self.live;
            let page = self.pager.load_live(live, page_id)?;
            let node = Node::new(&page);
            if index == node.len()? {
                let _finished = self.path.pop();
                continue;
            }
            if let Some(step) = self.path.last_mut() {
                step.index = index.saturating_add(1);
            }
            if node.page_type() == PageType::Internal {
                let child = node.child(index)?;
                if self.path.iter().any(|step| step.page_id == child) {
                    return Err(TreeError::CorruptPage {
                        page_id: child,
                        reason: CYCLE,
                    }
                    .into());
                }
                self.path.push(PathStep {
                    page_id: child,
                    index: 0,
                });
                continue;
            }
            let (key, value) = node.entry(index)?;
            return Ok(Some((key, value.to_vec())));
        }
    }
}

impl<F: DiskFile> Iterator for Scan<'_, F> {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let entry = self.advance();
        if !matches!(entry, Ok(Some(_))) {
            self.done = true;
        }
        entry.transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::node::tests::owned;
    use super::*;
    use crate::disk::{Disk, DiskFile};
    use crate::sim::{SimDisk, SimFile};

    fn leaf(page_id: u64, entries: &[(&[u8], &[u8])]) -> Page {
        build(PageType::Leaf, page_id, &owned(entries)).unwrap()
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

    /// Drzewo w pamięci testu z plikiem na udawanym dysku.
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
                    root,
                    pending: BTreeMap::new(),
                    live,
                    cache: PageCache::new(cache_frames(frames)),
                },
            }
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
            let Self { file, tree } = self;
            tree.check(file)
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
                .tree
                .live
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
            let _new = self.tree.live.insert(page.page_id);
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
            let mut ids: Vec<_> = self.tree.live.iter().copied().collect();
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
            Err(other) => panic!("inny błąd: {other}"),
            Ok(_) => panic!("operacja się udała"),
        }
    }

    fn scan_tree_err(result: Option<StoreError>) -> TreeError {
        match result {
            Some(StoreError::Tree(err)) => err,
            Some(other) => panic!("inny błąd: {other}"),
            None => panic!("skan się udał"),
        }
    }

    /// Podmienia jedną ze stron poprawnego drzewa i zwraca wykrytą wadę.
    fn defect(page: &Page) -> (u64, &'static str) {
        let mut fixture = Fixture::two_leaves();
        fixture.check().unwrap();
        fixture.write_page(page);
        match tree_err(fixture.check()) {
            TreeError::CorruptPage { page_id, reason } => (page_id, reason),
            other => panic!("inny błąd: {other}"),
        }
    }

    #[test]
    fn check_detects_wrong_keys() {
        assert_eq!(
            defect(&leaf(1, &[(b"b", b""), (b"a", b"")])),
            (1, "klucze nie rosną")
        );
        assert_eq!(
            defect(&leaf(1, &[(b"a", b""), (b"a", b"")])),
            (1, "klucze nie rosną")
        );
        let out_of_range = "klucz poza zakresem podanym przez stronę wyżej";
        assert_eq!(defect(&leaf(1, &[(b"m", b"")])), (1, out_of_range));
        assert_eq!(defect(&leaf(2, &[(b"l", b"")])), (2, out_of_range));
    }

    #[test]
    fn check_detects_exceeded_limits() {
        let long_key = [b'a'; MAX_KEY_LEN + 1];
        assert_eq!(
            defect(&leaf(1, &[(&long_key, b"")])),
            (1, "klucz przekracza limit")
        );
        let long_value = [0; MAX_VALUE_LEN + 1];
        assert_eq!(
            defect(&leaf(1, &[(b"a", &long_value)])),
            (1, "wartość przekracza limit")
        );
    }

    #[test]
    fn check_detects_wrong_structure() {
        assert_eq!(defect(&leaf(2, &[])), (2, "pusty liść"));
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
            "klucz poza zakresem podanym przez stronę wyżej"
        );
        assert_eq!(
            defect(&leaf(3, &[(b"x", b"")])),
            (3, "nie prowadzi do niej żadna droga")
        );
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
                reason: "prowadzi do niej więcej niż jedna droga"
            }
        );
    }

    #[test]
    fn operations_report_a_cycle_instead_of_hanging() {
        // Strona 2 prowadzi do siebie (najkrótszy cykl) albo z powrotem do 0.
        for target in [2, 0] {
            let mut fixture = Fixture::from_pages(
                0,
                [
                    internal(0, &[(b"", 1), (b"m", 2)]),
                    leaf(1, &[(b"a", b"1")]),
                    internal(2, &[(b"", 3), (b"t", target)]),
                    leaf(3, &[(b"m", b"2")]),
                ],
            );
            let cycle = TreeError::CorruptPage {
                page_id: target,
                reason: CYCLE,
            };
            assert_eq!(tree_err(fixture.get(b"z")), cycle);
            assert_eq!(scan_tree_err(fixture.scan_from(b"z").err()), cycle.clone());

            // Poza cyklem drzewo nadal działa.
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
                other => panic!("inny wynik: {other:?}"),
            }

            fixture.insert(b"z", b"").unwrap();
            assert_eq!(tree_err(fixture.rebuild(1, 10..)), cycle);
        }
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
            panic!("inny błąd");
        };
        assert_eq!(reason, "liście są na różnych głębokościach");
    }

    #[test]
    fn check_detects_damaged_page_content() {
        let wrong_layout = "układ strony nie zgadza się z wpisami";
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
        let _removed = fixture.tree.live.remove(&2);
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
            other => panic!("inny wynik: {other:?}"),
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
        let _removed = fixture.tree.live.remove(&2);
        let _cached = fixture.tree.cache.remove(2);
        let entries = fixture.scan_take(4);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].as_ref().unwrap(), &(b"a".to_vec(), b"".to_vec()));
        match &entries[1] {
            Err(StoreError::Tree(TreeError::MissingPage { page_id: 2 })) => {}
            other => panic!("inny wynik: {other:?}"),
        }
    }

    #[test]
    fn common_key_prefix_is_stored_once_per_page() {
        let mut fixture = Fixture::empty();
        // 1 B długości, 100 B wspólnego początku i 34 wpisy po 3 + 4 + 109 B
        // to 4045 B; z powtarzanym początkiem zmieściłoby się 18 wpisów.
        for i in 1000..1034 {
            let key = format!("{}{i}", "p".repeat(100));
            fixture.insert(key.as_bytes(), &[7; 109]).unwrap();
        }
        fixture.fold();
        assert_eq!(fixture.tree.live.len(), 1);
        fixture.check().unwrap();
    }

    #[test]
    fn leaf_split_passes_a_short_separator_up() {
        let mut fixture = Fixture::empty();
        fixture
            .insert(b"a/dlugi klucz", &[0; MAX_VALUE_LEN])
            .unwrap();
        fixture.fold();
        for key in ["b/dlugi klucz", "c/dlugi", "d/dlugi"] {
            fixture.insert(key.as_bytes(), &[0; MAX_VALUE_LEN]).unwrap();
        }
        // Mały klucz na początku sprawia, że to nie jest samo dopisywanie.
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
        // Poza wartościami: 1 B długości wspólnego początku i po 4 B na wpis
        // (1 B klucza, 3 B opisu), czyli 17 B; do pełnej strony brakuje 3 B.
        for key in 0..4 {
            fixture.insert(&[key], &[0; PAGE / 4 - 5]).unwrap();
        }
        fixture.fold();
        assert_eq!(fixture.tree.live.len(), 1);
        fixture.insert(&[0], &[0; PAGE / 4 - 2]).unwrap();
        fixture.fold();
        assert_eq!(fixture.tree.live.len(), 1);
        fixture.insert(&[0], &[0; PAGE / 4 - 1]).unwrap();
        fixture.fold();
        assert_eq!(fixture.tree.live.len(), 3);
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

        fixture.insert(b"m", b"nowa").unwrap();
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

        // Do podmiany stron drzewo się nie zmienia.
        assert!(fixture.tree.has_page(0) && fixture.tree.has_page(2));
        assert!(!fixture.tree.has_page(10));
        fixture.tree.flush_pages(&mut fixture.file).unwrap();
        fixture.tree.install(rebuilt);
        fixture.check().unwrap();
        assert!(fixture.tree.has_page(1) && !fixture.tree.has_page(0) && !fixture.tree.has_page(2));
        assert!(fixture.tree.pending.is_empty());
        assert_eq!(fixture.get(b"m").unwrap(), Some(b"nowa".to_vec()));
    }

    /// Dopisuje po kolei partiami i zwraca liczbę liści.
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
        // Wpis zajmuje najwyżej 59 B, więc 5 tys. wpisów to najwyżej 74 strony.
        assert!(leaves_after_appending(1_000, 5) <= 78);
        // Partia na 9 stron podzielona na pół zajęłaby 16.
        assert!(leaves_after_appending(600, 5) <= 48);
        // Małe partie dzielą strony na pół; pełnych byłoby najwyżej 15.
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
        // Zapełnianie do końca dałoby 4 wpisy i 1.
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
        // Na liściu mieszczą się 4 wpisy, a na stronie wewnętrznej ok. 290 potomków.
        for i in 0..400_u16 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fixture.fold();
        for i in 400..1_400_u16 {
            fixture.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        // Ten klucz dzieli pierwszy liść, więc zmiany nie są tylko na końcu.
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
        // Jak w historii: pierwszy liść się zmienia, ale się nie dzieli.
        fixture.delete(&0_u16.to_be_bytes()).unwrap();
        fixture.fold();
        let root = fixture.tree.root;
        let first = fixture.child(root, 0);
        let len = fixture.node_len(first);
        // Podział na pół dałby około 175 potomków, zapełnianie do końca ok. 290.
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
                reason: "wpisu nie da się zmieścić na żadnej stronie"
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
                reason: "klucz poza zakresem podanym przez stronę wyżej"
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
                reason: "klucz poza zakresem podanym przez stronę wyżej"
            }
        );
    }

    #[test]
    fn failed_rebuild_leaves_the_tree_unchanged() {
        let mut fixture = Fixture::empty();
        for key in 0..9 {
            fixture.insert(&[key], &[0; MAX_VALUE_LEN]).unwrap();
        }
        // Potrzebne są 4 strony: 3 liście i nowa strona główna.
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
        assert_eq!(fixture.tree.live.len(), 3);
        assert!(!fixture.tree.has_page(1));
        delete_and_fold(&mut fixture, &[b"t"]);
        // Zostaje sam liść, który nie był przepisywany.
        assert_eq!((fixture.tree.root, fixture.tree.live.len()), (2, 1));
        delete_and_fold(&mut fixture, &[b"m"]);
        assert_eq!(fixture.tree.live.len(), 1);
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
        assert_eq!(fixture.tree.live.len(), 6);
        assert_eq!(fixture.get(b"c").unwrap(), Some(b"".to_vec()));
        // Klucz mniejszy od dawnego drogowskazu trafia do jedynego liścia.
        fixture.insert(b"a", b"2").unwrap();
        fixture.fold();
        assert_eq!(fixture.get(b"a").unwrap(), Some(b"2".to_vec()));
        // Po zniknięciu całego poddrzewa strona główna też znika.
        delete_and_fold(&mut fixture, &[b"m", b"t"]);
        assert_eq!(fixture.tree.live.len(), 1);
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
                reason: "drzewo jest za głębokie"
            }
        );
    }

    #[test]
    fn errors_explain_the_problem() {
        let corrupt = TreeError::CorruptPage {
            page_id: 5,
            reason: "pusty liść",
        };
        assert_eq!(corrupt.to_string(), "uszkodzona strona 5: pusty liść");
        assert_eq!(
            TreeError::MissingPage { page_id: 6 }.to_string(),
            "drzewo prowadzi do strony 6, której nie ma"
        );
        assert_eq!(
            TreeError::PageIdsExhausted.to_string(),
            "skończyły się numery stron"
        );
    }
}
