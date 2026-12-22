//! Drzewo B+: szybkie znajdowanie kluczy, nadpisywanie i skan zakresu.
//!
//! Wpisy leżą w liściach, a strony wewnętrzne prowadzą do właściwego liścia.
//! Układ wpisów na stronie opisuje moduł `node`. Liście nie wskazują na siebie
//! nawzajem: przy zapisie w nowych miejscach (decyzja 0005) zmiana jednego
//! liścia wymuszałaby przepisanie sąsiadów. Skan wraca więc do strony wyżej.
//!
//! Strony w pamięci się nie zmieniają. Zmiany czekają obok nich, ułożone według
//! kluczy, aż checkpoint złoży każdą zmienioną stronę raz (decyzja 0013). Strony
//! czyta z dysku i zapisuje na nim moduł [`store`](crate::store).
//!
//! Usunięcie to poprawka „nie ma tego klucza”, która nie trafia na dysk. Pusta
//! strona znika z drzewa, a częściowo pustych nie łączymy, więc strona
//! wewnętrzna może mieć jednego potomka (decyzja 0015). Strona główna z jednym
//! potomkiem ustępuje mu miejsca.

mod node;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, btree_map};
use std::error::Error;
use std::fmt;
use std::iter::Peekable;
use std::ops::{Bound, RangeBounds};

use crate::format::{Page, PageType};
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
/// dozwolone.
#[derive(Debug)]
pub(crate) struct Tree {
    /// Strony tak, jak zostawił je ostatni checkpoint.
    pages: HashMap<u64, Page>,
    root: u64,
    /// Zmiany od ostatniego checkpointu. Mają pierwszeństwo przed stronami.
    /// `None` oznacza usunięty klucz.
    pending: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
}

impl Tree {
    /// Składa drzewo ze stron. Ich budowę sprawdza [`Self::check`].
    pub(crate) fn from_pages(root: u64, pages: impl IntoIterator<Item = Page>) -> Self {
        Self {
            pages: pages.into_iter().map(|page| (page.page_id, page)).collect(),
            root,
            pending: BTreeMap::new(),
        }
    }

    /// Numery stron, do których prowadzi strona `page`.
    pub(crate) fn children(page: &Page) -> Result<Vec<u64>, TreeError> {
        let node = Node::new(page);
        match node.page_type() {
            PageType::Leaf => Ok(Vec::new()),
            PageType::Internal => (0..node.len()?).map(|index| node.child(index)).collect(),
        }
    }

    pub(crate) fn has_page(&self, page_id: u64) -> bool {
        self.pages.contains_key(&page_id)
    }

    /// Zwraca wartość klucza albo `None`, gdy klucza nie ma.
    pub(crate) fn get(&self, key: &[u8]) -> Result<Option<&[u8]>, TreeError> {
        if let Some(value) = self.pending.get(key) {
            return Ok(value.as_deref());
        }
        let (_, leaf) = self.descend(key)?;
        if leaf.index == leaf.node.len()? {
            return Ok(None);
        }
        let (found, value) = leaf.node.entry(leaf.index)?;
        Ok((found == key).then_some(value))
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

    /// Składa od nowa strony, których dotyczą czekające zmiany.
    ///
    /// Nowe strony dostają kolejne numery z `free_ids`. Drzewo zmieni się dopiero
    /// w [`Self::install`], więc błąd niczego nie psuje.
    pub(crate) fn rebuild(
        &self,
        generation: u64,
        free_ids: impl Iterator<Item = u64>,
    ) -> Result<Rebuilt, TreeError> {
        if self.pending.is_empty() {
            return Ok(Rebuilt {
                root: self.root,
                pages: Vec::new(),
                replaced: HashSet::new(),
            });
        }
        let changes: Vec<Change<'_>> = self
            .pending
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_deref()))
            .collect();
        let mut rebuild = Rebuild {
            tree: self,
            generation,
            free_ids,
            pages: Vec::new(),
            replaced: HashSet::new(),
        };
        let mut top = rebuild.subtree(self.root, &changes)?;
        // Strona główna się podzieliła, więc nad częściami staje nowa.
        while top.len() > 1 {
            let parts =
                rebuild.write(PageType::Internal, self.root, &as_entries(&top), top.len())?;
            if parts.len() >= top.len() {
                return Err(self
                    .node(self.root)?
                    .corrupt("podział strony się nie kończy"));
            }
            top = parts;
        }
        let root = match top.first() {
            Some((_, id)) => rebuild.drop_single_child_roots(u64::from_le_bytes(*id))?,
            // Znikły wszystkie klucze. Stroną główną zostaje pusty liść.
            None => rebuild.add_page(PageType::Leaf, &[])?,
        };
        Ok(Rebuilt {
            root,
            pages: rebuild.pages,
            replaced: rebuild.replaced,
        })
    }

    /// Podmienia strony na złożone przez [`Self::rebuild`] z obecnych zmian.
    pub(crate) fn install(&mut self, rebuilt: Rebuilt) {
        for page_id in rebuilt.replaced {
            let _old = self.pages.remove(&page_id);
        }
        self.pages
            .extend(rebuilt.pages.into_iter().map(|page| (page.page_id, page)));
        self.root = rebuilt.root;
        self.pending.clear();
    }

    /// Zwraca wpisy z zakresu w kolejności kluczy: kopię klucza i wartość.
    ///
    /// Gdy początek zakresu leży za końcem, wynik jest pusty.
    pub(crate) fn scan<'a>(
        &'a self,
        range: impl RangeBounds<&'a [u8]>,
    ) -> Result<Scan<'a>, TreeError> {
        let start = range.start_bound().cloned();
        let key = match start {
            Bound::Included(key) | Bound::Excluded(key) => key,
            Bound::Unbounded => &[],
        };
        let (mut path, mut leaf) = self.descend(key)?;
        if matches!(start, Bound::Excluded(_)) {
            leaf.index = leaf.node.count_while(key, Ordering::is_le)?;
        }
        // Do bieżącego potomka już zeszliśmy, więc następny jest za nim.
        for step in &mut path {
            step.index = step.index.saturating_add(1);
        }
        path.push(leaf);
        Ok(Scan {
            tree: self,
            path,
            page_entry: None,
            pending: self
                .pending
                .range::<[u8], _>((start, Bound::Unbounded))
                .peekable(),
            end: range.end_bound().cloned(),
            done: false,
        })
    }

    /// Sprawdza budowę wszystkich stron drzewa i zgłasza pierwszą znalezioną wadę.
    ///
    /// Sprawdza układ każdej strony, limity rozmiaru, kolejność i zakresy kluczy,
    /// równą głębokość liści oraz to, że do każdej strony prowadzi dokładnie
    /// jedna droga.
    pub(crate) fn check(&self) -> Result<(), TreeError> {
        let mut seen = HashSet::new();
        let mut leaf_depth = None;
        let mut to_visit = vec![Subtree {
            page_id: self.root,
            depth: 0,
            lower: Vec::new(),
            upper: None,
        }];
        while let Some(subtree) = to_visit.pop() {
            let node = self.node(subtree.page_id)?;
            if !seen.insert(subtree.page_id) {
                return Err(node.corrupt("prowadzi do niej więcej niż jedna droga"));
            }
            if subtree.depth > MAX_DEPTH {
                return Err(node.corrupt("drzewo jest za głębokie"));
            }
            let entries = node.entries()?;
            check_node(node, &entries, &subtree)?;
            match node.page_type() {
                PageType::Leaf => {
                    if *leaf_depth.get_or_insert(subtree.depth) != subtree.depth {
                        return Err(node.corrupt("liście są na różnych głębokościach"));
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
        let unreachable = self.pages.keys().filter(|id| !seen.contains(id)).min();
        match unreachable {
            Some(&page_id) => Err(self
                .node(page_id)?
                .corrupt("nie prowadzi do niej żadna droga")),
            None => Ok(()),
        }
    }

    fn node(&self, page_id: u64) -> Result<Node<'_>, TreeError> {
        match self.pages.get(&page_id) {
            Some(page) => Ok(Node::new(page)),
            None => Err(TreeError::MissingPage { page_id }),
        }
    }

    /// Strona, do której prowadzi ostatni krok ścieżki `path`.
    ///
    /// Zgłasza cykl, bo w uszkodzonym drzewie zejście mogłoby się nie skończyć.
    fn next_node(&self, path: &[Step<'_>], page_id: u64) -> Result<Node<'_>, TreeError> {
        let node = self.node(page_id)?;
        if path
            .iter()
            .any(|step| step.node.page_id() == node.page_id())
        {
            return Err(node.corrupt(CYCLE));
        }
        Ok(node)
    }

    /// Schodzi do liścia, w którym klucz jest albo powinien być.
    ///
    /// Zwraca mijane strony wewnętrzne z indeksem wybranego potomka oraz liść
    /// z indeksem pierwszego klucza nie mniejszego od szukanego.
    fn descend(&self, key: &[u8]) -> Result<(Vec<Step<'_>>, Step<'_>), TreeError> {
        let mut parents = Vec::new();
        let mut node = self.node(self.root)?;
        while node.page_type() == PageType::Internal {
            let not_after = node.count_while(key, Ordering::is_le)?;
            let Some(index) = not_after.checked_sub(1) else {
                return Err(node.corrupt(NO_CHILDREN));
            };
            parents.push(Step { node, index });
            node = self.next_node(&parents, node.child(index)?)?;
        }
        let index = node.count_while(key, Ordering::is_lt)?;
        Ok((parents, Step { node, index }))
    }
}

fn check_key_len(key: &[u8]) -> Result<(), TreeError> {
    if key.len() > MAX_KEY_LEN {
        return Err(TreeError::KeyTooLong { len: key.len() });
    }
    Ok(())
}

/// Miejsce na ścieżce od strony głównej do liścia.
struct Step<'a> {
    node: Node<'a>,
    index: usize,
}

/// Czekająca zmiana: klucz i nowa wartość albo `None` po usunięciu.
type Change<'t> = (&'t [u8], Option<&'t [u8]>);

/// Dolna granica kluczy potomka i jego numer.
type Child = (Vec<u8>, [u8; 8]);

fn as_entries(children: &[Child]) -> Vec<Entry<'_>> {
    children
        .iter()
        .map(|(key, id)| (key.clone(), id.as_slice()))
        .collect()
}

/// Wynik składania stron, jeszcze nie włączony do drzewa.
pub(crate) struct Rebuilt {
    pub(crate) root: u64,
    pub(crate) pages: Vec<Page>,
    /// Strony, które nowe drzewo zastępuje.
    replaced: HashSet<u64>,
}

/// Składanie zmienionych stron, od liści w górę.
struct Rebuild<'t, I> {
    tree: &'t Tree,
    generation: u64,
    free_ids: I,
    pages: Vec<Page>,
    replaced: HashSet<u64>,
}

impl<'t, I: Iterator<Item = u64>> Rebuild<'t, I> {
    /// Składa stronę z jej zmianami. Zwraca strony, które ją zastępują, a gdy
    /// nic na niej nie zostaje, żadnej.
    ///
    /// Pierwsza ma pustą dolną granicę, bo prawdziwą zna strona wyżej.
    fn subtree(&mut self, page_id: u64, changes: &[Change<'t>]) -> Result<Vec<Child>, TreeError> {
        let node = self.tree.node(page_id)?;
        if !self.replaced.insert(page_id) {
            return Err(node.corrupt(CYCLE));
        }
        let old = node.entries()?;
        if node.page_type() == PageType::Leaf {
            let is_append = match (old.last(), changes.first()) {
                (Some((last, _)), Some((first, _))) => last.as_slice() < *first,
                _ => true,
            };
            let appended = if is_append {
                changes.iter().filter(|(_, value)| value.is_some()).count()
            } else {
                0
            };
            let mut merged: BTreeMap<_, _> = old.into_iter().collect();
            for &(key, value) in changes {
                let _previous = match value {
                    Some(value) => merged.insert(key.to_vec(), value),
                    None => merged.remove(key),
                };
            }
            let entries: Vec<_> = merged.into_iter().collect();
            return self.write(PageType::Leaf, page_id, &entries, appended);
        }

        if old.is_empty() {
            return Err(node.corrupt(NO_CHILDREN));
        }
        let mut children: Vec<Child> = Vec::new();
        let mut appended = 0;
        let mut grew = false;
        let mut rest = changes;
        let uppers = old.iter().skip(1).map(|(key, _)| Some(key.as_slice()));
        for (index, ((key, _), upper)) in old.iter().zip(uppers.chain([None])).enumerate() {
            let mine;
            (mine, rest) = rest.split_at(match upper {
                Some(upper) => rest.partition_point(|(key, _)| *key < upper),
                None => rest.len(),
            });
            let child = node.child(index)?;
            if mine.is_empty() {
                children.push((key.clone(), child.to_le_bytes()));
            } else {
                let mut parts = self.subtree(child, mine)?;
                if let Some((lower, _)) = parts.first_mut() {
                    lower.clone_from(key);
                }
                // Nowe strony na końcu liczą się jako dopisane, gdy wcześniej żadna
                // nie doszła.
                if upper.is_none() && !grew {
                    appended = parts.len().saturating_sub(1);
                }
                grew |= parts.len() > 1;
                children.extend(parts);
            }
        }
        self.write(
            PageType::Internal,
            page_id,
            &as_entries(&children),
            appended,
        )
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
    ) -> Result<Vec<Child>, TreeError> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let Some(parts) = divide(page_type, entries, appended) else {
            return Err(TreeError::CorruptPage {
                page_id: old_page_id,
                reason: "wpisu nie da się zmieścić na żadnej stronie",
            });
        };
        let mut written = Vec::new();
        let mut last_key: Option<&Vec<u8>> = None;
        for part in parts {
            let lower = match (last_key, part.first()) {
                (Some(before), Some((after, _))) => match page_type {
                    PageType::Leaf => shortest_separator(before, after),
                    PageType::Internal => after.clone(),
                },
                _ => Vec::new(),
            };
            last_key = part.last().map(|(key, _)| key);
            let page_id = self.add_page(page_type, part)?;
            written.push((lower, page_id.to_le_bytes()));
        }
        Ok(written)
    }

    /// Buduje nową stronę i zwraca jej numer.
    fn add_page(&mut self, page_type: PageType, entries: &[Entry<'_>]) -> Result<u64, TreeError> {
        let page_id = self.free_ids.next().ok_or(TreeError::PageIdsExhausted)?;
        let mut page = build(page_type, page_id, entries)?;
        page.generation = self.generation;
        self.pages.push(page);
        Ok(page_id)
    }

    /// Usuwa z góry drzewa strony wewnętrzne z jednym potomkiem i zwraca nową
    /// stronę główną. Liście pozostają przy tym na równej głębokości.
    fn drop_single_child_roots(&mut self, mut root: u64) -> Result<u64, TreeError> {
        loop {
            let new_at = self.pages.iter().position(|page| page.page_id == root);
            let node = match new_at.and_then(|at| self.pages.get(at)) {
                Some(page) => Node::new(page),
                None => self.tree.node(root)?,
            };
            if node.page_type() == PageType::Leaf || node.len()? != 1 {
                return Ok(root);
            }
            let child = node.child(0)?;
            if let Some(at) = new_at {
                let _dropped = self.pages.remove(at);
            } else if !self.replaced.insert(root) {
                return Err(node.corrupt(CYCLE));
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
pub struct Scan<'a> {
    tree: &'a Tree,
    /// Od strony głównej do bieżącej; indeks wskazuje następny wpis.
    path: Vec<Step<'a>>,
    /// Wpis odczytany ze strony, który czeka na mniejsze klucze ze zmian.
    page_entry: Option<Entry<'a>>,
    pending: Peekable<btree_map::Range<'a, Vec<u8>, Option<Vec<u8>>>>,
    end: Bound<&'a [u8]>,
    done: bool,
}

impl<'a> Scan<'a> {
    /// Następny wpis z obu źródeł. Przy tym samym kluczu wygrywa zmiana, a
    /// usunięte klucze są pomijane.
    fn advance(&mut self) -> Result<Option<Entry<'a>>, TreeError> {
        let entry = loop {
            if self.page_entry.is_none() {
                self.page_entry = self.next_from_pages()?;
            }
            let page_key = self.page_entry.as_ref().map(|(key, _)| key);
            let change = self
                .pending
                .next_if(|(key, _)| page_key.is_none_or(|page_key| *key <= page_key));
            let Some((key, value)) = change else {
                break self.page_entry.take();
            };
            if page_key == Some(key) {
                self.page_entry = None;
            }
            if let Some(value) = value {
                break Some((key.clone(), value.as_slice()));
            }
        };
        Ok(entry.filter(|(key, _)| match self.end {
            Bound::Included(end) => key.as_slice() <= end,
            Bound::Excluded(end) => key.as_slice() < end,
            Bound::Unbounded => true,
        }))
    }

    fn next_from_pages(&mut self) -> Result<Option<Entry<'a>>, TreeError> {
        while let Some(step) = self.path.last_mut() {
            let Step { node, index } = *step;
            if index == node.len()? {
                let _finished = self.path.pop();
                continue;
            }
            step.index = index.saturating_add(1);
            if node.page_type() == PageType::Internal {
                let node = self.tree.next_node(&self.path, node.child(index)?)?;
                self.path.push(Step { node, index: 0 });
                continue;
            }
            return node.entry(index).map(Some);
        }
        Ok(None)
    }
}

impl<'a> Iterator for Scan<'a> {
    type Item = Result<(Vec<u8>, &'a [u8]), TreeError>;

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

    /// Drzewo ze stroną główną 0.
    fn tree(pages: impl IntoIterator<Item = Page>) -> Tree {
        Tree::from_pages(0, pages)
    }

    fn empty_tree() -> Tree {
        tree([leaf(0, &[])])
    }

    /// Składa czekające zmiany w pamięci, bez dysku.
    fn fold(tree: &mut Tree) {
        let first_free = tree.pages.keys().max().unwrap().saturating_add(1);
        let rebuilt = tree.rebuild(1, first_free..).unwrap();
        tree.install(rebuilt);
        tree.check().unwrap();
    }

    fn two_leaves() -> [Page; 3] {
        [
            internal(0, &[(b"", 1), (b"m", 2)]),
            leaf(1, &[(b"a", b"1"), (b"b", b"2")]),
            leaf(2, &[(b"m", b"3")]),
        ]
    }

    /// Podmienia jedną ze stron poprawnego drzewa i zwraca wykrytą wadę.
    fn defect(page: Page) -> (u64, &'static str) {
        let mut tree = tree(two_leaves());
        tree.check().unwrap();
        tree.pages.extend([(page.page_id, page)]);
        match tree.check().unwrap_err() {
            TreeError::CorruptPage { page_id, reason } => (page_id, reason),
            other => panic!("inny błąd: {other}"),
        }
    }

    #[test]
    fn check_detects_wrong_keys() {
        assert_eq!(
            defect(leaf(1, &[(b"b", b""), (b"a", b"")])),
            (1, "klucze nie rosną")
        );
        assert_eq!(
            defect(leaf(1, &[(b"a", b""), (b"a", b"")])),
            (1, "klucze nie rosną")
        );
        let out_of_range = "klucz poza zakresem podanym przez stronę wyżej";
        assert_eq!(defect(leaf(1, &[(b"m", b"")])), (1, out_of_range));
        assert_eq!(defect(leaf(2, &[(b"l", b"")])), (2, out_of_range));
    }

    #[test]
    fn check_detects_exceeded_limits() {
        let long_key = [b'a'; MAX_KEY_LEN + 1];
        assert_eq!(
            defect(leaf(1, &[(&long_key, b"")])),
            (1, "klucz przekracza limit")
        );
        let long_value = [0; MAX_VALUE_LEN + 1];
        assert_eq!(
            defect(leaf(1, &[(b"a", &long_value)])),
            (1, "wartość przekracza limit")
        );
    }

    #[test]
    fn check_detects_wrong_structure() {
        assert_eq!(defect(leaf(2, &[])), (2, "pusty liść"));
        let no_children = tree([internal(0, &[])]);
        let too_few = TreeError::CorruptPage {
            page_id: 0,
            reason: NO_CHILDREN,
        };
        assert_eq!(no_children.get(b"a").unwrap_err(), too_few);
        assert_eq!(no_children.check().unwrap_err(), too_few);
        let mut no_children = no_children;
        no_children.insert(b"a", b"").unwrap();
        assert_eq!(no_children.rebuild(1, 10..).err(), Some(too_few));
        assert_eq!(
            defect(internal(0, &[(b"", 1), (b"m", 1)])).1,
            "klucz poza zakresem podanym przez stronę wyżej"
        );
        assert_eq!(
            defect(leaf(3, &[(b"x", b"")])),
            (3, "nie prowadzi do niej żadna droga")
        );
    }

    #[test]
    fn check_detects_a_cycle() {
        let tree = tree([internal(0, &[(b"", 1), (b"m", 0)]), leaf(1, &[(b"a", b"")])]);
        assert_eq!(
            tree.check().unwrap_err(),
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
            let mut tree = tree([
                internal(0, &[(b"", 1), (b"m", 2)]),
                leaf(1, &[(b"a", b"1")]),
                internal(2, &[(b"", 3), (b"t", target)]),
                leaf(3, &[(b"m", b"2")]),
            ]);
            let cycle = TreeError::CorruptPage {
                page_id: target,
                reason: CYCLE,
            };
            assert_eq!(tree.get(b"z").unwrap_err(), cycle);
            assert_eq!(tree.scan(&b"z"[..]..).err(), Some(cycle.clone()));

            // Poza cyklem drzewo nadal działa.
            assert_eq!(tree.get(b"m").unwrap(), Some(&b"2"[..]));
            let entries: Vec<_> = tree.scan(..).unwrap().take(4).collect();
            assert_eq!(
                entries,
                [
                    Ok((b"a".to_vec(), &b"1"[..])),
                    Ok((b"m".to_vec(), &b"2"[..])),
                    Err(cycle.clone())
                ]
            );

            tree.insert(b"z", b"").unwrap();
            assert_eq!(tree.rebuild(1, 10..).err(), Some(cycle));
        }
    }

    #[test]
    fn check_detects_leaves_at_different_depths() {
        let tree = tree([
            internal(0, &[(b"", 1), (b"m", 2)]),
            leaf(1, &[(b"a", b"")]),
            internal(2, &[(b"", 3), (b"t", 4)]),
            leaf(3, &[(b"m", b"")]),
            leaf(4, &[(b"t", b"")]),
        ]);
        let TreeError::CorruptPage { reason, .. } = tree.check().unwrap_err() else {
            panic!("inny błąd");
        };
        assert_eq!(reason, "liście są na różnych głębokościach");
    }

    #[test]
    fn check_detects_damaged_page_content() {
        let wrong_layout = "układ strony nie zgadza się z wpisami";
        let mut page = leaf(1, &[(b"a", b"")]);
        *page.body.last_mut().unwrap() = 1;
        assert_eq!(defect(page), (1, wrong_layout));

        let mut tree = tree(two_leaves());
        tree.pages.extend([(1, leaf(7, &[(b"a", b"")]))]);
        assert_eq!(
            tree.check().unwrap_err(),
            TreeError::CorruptPage {
                page_id: 7,
                reason: wrong_layout
            }
        );
    }

    #[test]
    fn missing_page_is_reported_and_ends_the_scan() {
        let mut tree = tree(two_leaves());
        assert!(tree.pages.remove(&2).is_some());
        let missing = TreeError::MissingPage { page_id: 2 };
        assert_eq!(tree.check().unwrap_err(), missing);
        assert_eq!(tree.get(b"z").unwrap_err(), missing);

        let mut scan = tree.scan(..).unwrap();
        assert_eq!(scan.next(), Some(Ok((b"a".to_vec(), &b"1"[..]))));
        assert_eq!(scan.next(), Some(Ok((b"b".to_vec(), &b"2"[..]))));
        assert_eq!(scan.next(), Some(Err(missing)));
        assert_eq!(scan.next(), None);
    }

    #[test]
    fn scan_does_not_skip_over_a_missing_page() {
        let mut tree = tree([
            internal(0, &[(b"", 1), (b"m", 2), (b"t", 3)]),
            leaf(1, &[(b"a", b"")]),
            leaf(2, &[(b"m", b"")]),
            leaf(3, &[(b"t", b"")]),
        ]);
        assert!(tree.pages.remove(&2).is_some());
        let mut scan = tree.scan(..).unwrap();
        assert_eq!(scan.next(), Some(Ok((b"a".to_vec(), &b""[..]))));
        assert_eq!(
            scan.next(),
            Some(Err(TreeError::MissingPage { page_id: 2 }))
        );
        assert_eq!(scan.next(), None);
    }

    #[test]
    fn common_key_prefix_is_stored_once_per_page() {
        let mut tree = empty_tree();
        // 1 B długości, 100 B wspólnego początku i 34 wpisy po 3 + 4 + 109 B
        // to 4045 B; z powtarzanym początkiem zmieściłoby się 18 wpisów.
        for i in 1000..1034 {
            let key = format!("{}{i}", "p".repeat(100));
            tree.insert(key.as_bytes(), &[7; 109]).unwrap();
        }
        fold(&mut tree);
        assert_eq!(tree.pages.len(), 1);
        tree.check().unwrap();
    }

    #[test]
    fn leaf_split_passes_a_short_separator_up() {
        let mut tree = empty_tree();
        tree.insert(b"a/dlugi klucz", &[0; MAX_VALUE_LEN]).unwrap();
        fold(&mut tree);
        for key in ["b/dlugi klucz", "c/dlugi", "d/dlugi"] {
            tree.insert(key.as_bytes(), &[0; MAX_VALUE_LEN]).unwrap();
        }
        // Mały klucz na początku sprawia, że to nie jest samo dopisywanie.
        tree.insert(b"a", b"").unwrap();
        fold(&mut tree);
        let root = tree.node(tree.root).unwrap().entries().unwrap();
        let keys: Vec<_> = root.into_iter().map(|(key, _)| key).collect();
        assert_eq!(keys, [b"".to_vec(), b"c".to_vec()]);
    }

    #[test]
    fn page_splits_only_when_it_overflows() {
        const PAGE: usize = crate::format::PAGE_BODY_SIZE;
        let mut tree = empty_tree();
        // Poza wartościami: 1 B długości wspólnego początku i po 4 B na wpis
        // (1 B klucza, 3 B opisu), czyli 17 B; do pełnej strony brakuje 3 B.
        for key in 0..4 {
            tree.insert(&[key], &[0; PAGE / 4 - 5]).unwrap();
        }
        fold(&mut tree);
        assert_eq!(tree.pages.len(), 1);
        tree.insert(&[0], &[0; PAGE / 4 - 2]).unwrap();
        fold(&mut tree);
        assert_eq!(tree.pages.len(), 1);
        tree.insert(&[0], &[0; PAGE / 4 - 1]).unwrap();
        fold(&mut tree);
        assert_eq!(tree.pages.len(), 3);
    }

    #[test]
    fn rebuild_replaces_only_pages_on_the_changed_path() {
        let mut tree = tree(two_leaves());
        let nothing = tree.rebuild(1, 10..).unwrap();
        assert_eq!((nothing.root, nothing.pages.len()), (0, 0));

        tree.insert(b"m", b"nowa").unwrap();
        let rebuilt = tree.rebuild(7, 10..).unwrap();
        assert_eq!(rebuilt.replaced, HashSet::from([0, 2]));
        assert_eq!(rebuilt.root, 11);
        let written: Vec<_> = rebuilt
            .pages
            .iter()
            .map(|page| (page.page_id, page.generation))
            .collect();
        assert_eq!(written, [(10, 7), (11, 7)]);

        // Do podmiany stron drzewo się nie zmienia.
        assert!(tree.has_page(0) && tree.has_page(2) && !tree.has_page(10));
        tree.install(rebuilt);
        tree.check().unwrap();
        assert!(tree.has_page(1) && !tree.has_page(0) && !tree.has_page(2));
        assert!(tree.pending.is_empty());
        assert_eq!(tree.get(b"m").unwrap(), Some(&b"nowa"[..]));
    }

    /// Dopisuje po kolei partiami i zwraca liczbę liści.
    fn leaves_after_appending(batch: usize, batches: usize) -> usize {
        let mut tree = empty_tree();
        let keys: Vec<_> = (0..batch.saturating_mul(batches))
            .map(|i| format!("{i:06}"))
            .collect();
        for part in keys.chunks(batch) {
            for key in part {
                tree.insert(key.as_bytes(), &[7; 50]).unwrap();
            }
            fold(&mut tree);
        }
        let is_leaf = |page: &&Page| page.page_type == PageType::Leaf;
        tree.pages.values().filter(is_leaf).count()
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
        let mut tree = tree([leaf(0, &[(b"a", b"")])]);
        for key in [b"a", b"b", b"c", b"d", b"e"] {
            tree.insert(key, &[7; 900]).unwrap();
        }
        fold(&mut tree);
        let root = tree.node(tree.root).unwrap();
        let sizes: Vec<_> = (0..root.len().unwrap())
            .map(|index| tree.node(root.child(index).unwrap()).unwrap())
            .map(|node| node.len().unwrap())
            .collect();
        // Zapełnianie do końca dałoby 4 wpisy i 1.
        assert!(sizes.iter().all(|len| *len >= 2), "{sizes:?}");
    }

    #[test]
    fn appending_also_fills_internal_pages() {
        let mut tree = empty_tree();
        for i in 0..12_000_u32 {
            tree.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
            if i % 6_000 == 5_999 {
                fold(&mut tree);
            }
        }
        let internal: Vec<_> = tree
            .pages
            .values()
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
        let mut tree = empty_tree();
        // Na liściu mieszczą się 4 wpisy, a na stronie wewnętrznej ok. 290 potomków.
        for i in 0..400_u16 {
            tree.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fold(&mut tree);
        for i in 400..1_400_u16 {
            tree.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        // Ten klucz dzieli pierwszy liść, więc zmiany nie są tylko na końcu.
        tree.insert(b"\0\0\0", &[7; 900]).unwrap();
        fold(&mut tree);
        let root = tree.node(tree.root).unwrap();
        let sizes: Vec<_> = (0..root.len().unwrap())
            .map(|index| tree.node(root.child(index).unwrap()).unwrap())
            .map(|node| node.len().unwrap())
            .collect();
        assert_eq!(sizes.len(), 2);
        assert!(sizes.iter().all(|len| *len > 100), "{sizes:?}");
    }

    #[test]
    fn a_change_that_adds_no_page_still_lets_appending_fill_pages() {
        let mut tree = empty_tree();
        for i in 0..400_u16 {
            tree.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        fold(&mut tree);
        for i in 400..1_400_u16 {
            tree.insert(&i.to_be_bytes(), &[7; 900]).unwrap();
        }
        // Jak w historii: pierwszy liść się zmienia, ale się nie dzieli.
        tree.delete(&0_u16.to_be_bytes()).unwrap();
        fold(&mut tree);
        let root = tree.node(tree.root).unwrap();
        let first = tree.node(root.child(0).unwrap()).unwrap();
        // Podział na pół dałby około 175 potomków, zapełnianie do końca ok. 290.
        assert!(first.len().unwrap() > 250, "{}", first.len().unwrap());
    }

    #[test]
    fn entry_larger_than_a_page_is_refused() {
        let mut tree = empty_tree();
        tree.pending.extend([(b"a".to_vec(), Some(vec![0; 5000]))]);
        assert_eq!(
            tree.rebuild(1, 1..).err(),
            Some(TreeError::CorruptPage {
                page_id: 0,
                reason: "wpisu nie da się zmieścić na żadnej stronie"
            })
        );
    }

    #[test]
    fn check_reports_an_internal_separator_equal_to_the_lower_bound() {
        let tree = tree([
            internal(0, &[(b"", 1), (b"m", 2)]),
            leaf(1, &[(b"a", b"")]),
            internal(2, &[(b"", 3), (b"m", 4)]),
            leaf(3, &[]),
            leaf(4, &[(b"m", b"")]),
        ]);
        assert_eq!(
            tree.check().unwrap_err(),
            TreeError::CorruptPage {
                page_id: 2,
                reason: "klucz poza zakresem podanym przez stronę wyżej"
            }
        );
    }

    #[test]
    fn check_passes_lower_bound_to_the_first_child() {
        let tree = tree([
            internal(0, &[(b"", 1), (b"m", 2)]),
            internal(1, &[(b"", 3), (b"c", 4)]),
            internal(2, &[(b"", 5), (b"t", 6)]),
            leaf(3, &[(b"a", b"")]),
            leaf(4, &[(b"c", b"")]),
            leaf(5, &[(b"l", b"")]),
            leaf(6, &[(b"t", b"")]),
        ]);
        assert_eq!(
            tree.check().unwrap_err(),
            TreeError::CorruptPage {
                page_id: 5,
                reason: "klucz poza zakresem podanym przez stronę wyżej"
            }
        );
    }

    #[test]
    fn failed_rebuild_leaves_the_tree_unchanged() {
        let mut tree = empty_tree();
        for key in 0..9 {
            tree.insert(&[key], &[0; MAX_VALUE_LEN]).unwrap();
        }
        // Potrzebne są 4 strony: 3 liście i nowa strona główna.
        assert_eq!(
            tree.rebuild(1, 1..4).err(),
            Some(TreeError::PageIdsExhausted)
        );
        tree.check().unwrap();
        assert_eq!(tree.scan(..).unwrap().take(10).count(), 9);
        assert_eq!(tree.rebuild(1, 1..5).unwrap().pages.len(), 4);
    }

    fn delete_and_fold(tree: &mut Tree, keys: &[&[u8]]) {
        for key in keys {
            tree.delete(key).unwrap();
        }
        fold(tree);
    }

    #[test]
    fn empty_leaf_leaves_the_tree_and_a_single_child_root_is_dropped() {
        let mut tree = tree([
            internal(0, &[(b"", 1), (b"m", 2), (b"t", 3)]),
            leaf(1, &[(b"a", b"")]),
            leaf(2, &[(b"m", b"")]),
            leaf(3, &[(b"t", b"")]),
        ]);
        delete_and_fold(&mut tree, &[b"a"]);
        assert_eq!(tree.pages.len(), 3);
        assert!(!tree.has_page(1));
        delete_and_fold(&mut tree, &[b"t"]);
        // Zostaje sam liść, który nie był przepisywany.
        assert_eq!((tree.root, tree.pages.len()), (2, 1));
        delete_and_fold(&mut tree, &[b"m"]);
        assert_eq!(tree.pages.len(), 1);
        assert_eq!(tree.node(tree.root).unwrap().len().unwrap(), 0);
    }

    #[test]
    fn internal_page_may_keep_a_single_child() {
        let mut tree = tree([
            internal(0, &[(b"", 1), (b"m", 2)]),
            internal(1, &[(b"", 3), (b"c", 4)]),
            internal(2, &[(b"", 5), (b"t", 6)]),
            leaf(3, &[(b"a", b"")]),
            leaf(4, &[(b"c", b"")]),
            leaf(5, &[(b"m", b"")]),
            leaf(6, &[(b"t", b"")]),
        ]);
        delete_and_fold(&mut tree, &[b"a"]);
        assert_eq!(tree.pages.len(), 6);
        assert_eq!(tree.get(b"c").unwrap(), Some(&b""[..]));
        // Klucz mniejszy od dawnego drogowskazu trafia do jedynego liścia.
        tree.insert(b"a", b"2").unwrap();
        fold(&mut tree);
        assert_eq!(tree.get(b"a").unwrap(), Some(&b"2"[..]));
        // Po zniknięciu całego poddrzewa strona główna też znika.
        delete_and_fold(&mut tree, &[b"m", b"t"]);
        assert_eq!(tree.pages.len(), 1);
    }

    /// Łańcuch stron z jednym potomkiem zakończony liściem na głębokości `depth`.
    fn chain(depth: u64) -> Tree {
        let inner = (0..depth).map(|id| internal(id, &[(b"", id.saturating_add(1))]));
        tree(inner.chain([leaf(depth, &[(b"a", b"")])]))
    }

    #[test]
    fn check_limits_the_depth_of_the_tree() {
        let limit = u64::try_from(MAX_DEPTH).unwrap();
        let mut deepest = chain(limit);
        deepest.check().unwrap();
        deepest.delete(b"a").unwrap();
        fold(&mut deepest);
        assert_eq!(
            chain(limit.saturating_add(1)).check(),
            Err(TreeError::CorruptPage {
                page_id: limit.saturating_add(1),
                reason: "drzewo jest za głębokie"
            })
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
