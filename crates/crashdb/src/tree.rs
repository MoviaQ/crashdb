//! Drzewo B+: szybkie znajdowanie kluczy, nadpisywanie i skan zakresu.
//!
//! Wpisy leżą w liściach, a strony wewnętrzne prowadzą do właściwego liścia.
//! Układ wpisów na stronie opisuje moduł `node`. Liście nie wskazują na siebie
//! nawzajem: przy zapisie w nowych miejscach (decyzja 0005) zmiana jednego
//! liścia wymuszałaby przepisanie sąsiadów. Skan wraca więc do strony wyżej.
//!
//! Strony są na razie tylko w pamięci. Na dysk trafią razem z checkpointem
//! (CD-006), który nada im też generację; do tego czasu wynosi ona 0.

mod node;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::ops::{Bound, RangeBounds};

use crate::format::{PAGE_BODY_SIZE, Page, PageType};
use node::{Entry, Node, build, encoded_size, shortest_separator, split_in_half};

/// Największa długość klucza w bajtach (decyzja 0009).
pub const MAX_KEY_LEN: usize = 128;

/// Największa długość wartości w bajtach (decyzja 0009).
pub const MAX_VALUE_LEN: usize = 1024;

const TOO_FEW_CHILDREN: &str = "strona wewnętrzna ma mniej niż 2 potomków";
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
#[derive(Debug, Clone)]
pub struct Tree {
    pages: HashMap<u64, Page>,
    root: u64,
    next_page_id: u64,
}

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}

impl Tree {
    /// Tworzy puste drzewo: jeden pusty liść.
    pub fn new() -> Self {
        Self {
            pages: HashMap::from([(0, Page::new(PageType::Leaf, 0, 0, 0))]),
            root: 0,
            next_page_id: 1,
        }
    }

    /// Zwraca wartość klucza albo `None`, gdy klucza nie ma.
    pub fn get(&self, key: &[u8]) -> Result<Option<&[u8]>, TreeError> {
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
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), TreeError> {
        if key.len() > MAX_KEY_LEN {
            return Err(TreeError::KeyTooLong { len: key.len() });
        }
        if value.len() > MAX_VALUE_LEN {
            return Err(TreeError::ValueTooLong { len: value.len() });
        }

        let mut changes = Changes {
            pages: Vec::new(),
            next_page_id: self.next_page_id,
        };
        let mut root = self.root;

        let (mut parents, leaf) = self.descend(key)?;
        let mut entries = leaf.node.entries()?;
        match entries.get_mut(leaf.index) {
            Some(entry) if entry.0 == key => entry.1 = value,
            _ => entries.insert(leaf.index, (key.to_vec(), value)),
        }
        let mut split = changes.write(PageType::Leaf, leaf.node.page_id(), &entries)?;

        while let Some(Split { separator, right }) = split {
            let right = right.to_le_bytes();
            let new_entry = (separator, right.as_slice());
            split = if let Some(parent) = parents.pop() {
                let mut entries = parent.node.entries()?;
                entries.insert(parent.index.saturating_add(1), new_entry);
                changes.write(PageType::Internal, parent.node.page_id(), &entries)?
            } else {
                let left = root.to_le_bytes();
                root = changes.allocate()?;
                changes.write(PageType::Internal, root, &[(Vec::new(), &left), new_entry])?
            };
        }

        self.root = root;
        self.next_page_id = changes.next_page_id;
        self.pages
            .extend(changes.pages.into_iter().map(|page| (page.page_id, page)));
        Ok(())
    }

    /// Zwraca wpisy z zakresu w kolejności kluczy: kopię klucza i wartość.
    ///
    /// Gdy początek zakresu leży za końcem, wynik jest pusty.
    pub fn scan<'a>(&'a self, range: impl RangeBounds<&'a [u8]>) -> Result<Scan<'a>, TreeError> {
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
            end: range.end_bound().cloned(),
        })
    }

    /// Sprawdza budowę całego drzewa i zgłasza pierwszą znalezioną wadę.
    ///
    /// Sprawdza układ każdej strony, limity rozmiaru, kolejność i zakresy kluczy,
    /// równą głębokość liści oraz to, że do każdej strony prowadzi dokładnie
    /// jedna droga.
    pub fn check(&self) -> Result<(), TreeError> {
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
                return Err(node.corrupt(TOO_FEW_CHILDREN));
            };
            parents.push(Step { node, index });
            node = self.next_node(&parents, node.child(index)?)?;
        }
        let index = node.count_while(key, Ordering::is_lt)?;
        Ok((parents, Step { node, index }))
    }
}

/// Miejsce na ścieżce od strony głównej do liścia.
struct Step<'a> {
    node: Node<'a>,
    index: usize,
}

/// Skutek podziału: nowa prawa strona i dolna granica jej kluczy.
struct Split {
    separator: Vec<u8>,
    right: u64,
}

/// Strony przygotowane przez jedną zmianę, jeszcze nie włączone do drzewa.
struct Changes {
    pages: Vec<Page>,
    next_page_id: u64,
}

impl Changes {
    fn allocate(&mut self) -> Result<u64, TreeError> {
        let page_id = self.next_page_id;
        self.next_page_id = page_id.checked_add(1).ok_or(TreeError::PageIdsExhausted)?;
        Ok(page_id)
    }

    /// Zapisuje wpisy na stronie, a gdy się nie mieszczą, dzieli je na dwie.
    fn write(
        &mut self,
        page_type: PageType,
        page_id: u64,
        entries: &[Entry<'_>],
    ) -> Result<Option<Split>, TreeError> {
        if encoded_size(page_type, entries) <= PAGE_BODY_SIZE {
            self.pages.push(build(page_type, page_id, entries)?);
            return Ok(None);
        }
        let Some((left @ [.., (before, _)], right @ [(after, _), ..])) =
            split_in_half(page_type, entries)
        else {
            return Err(TreeError::CorruptPage {
                page_id,
                reason: "wpisu nie da się zmieścić na żadnej stronie",
            });
        };
        let separator = match page_type {
            PageType::Leaf => shortest_separator(before, after),
            PageType::Internal => after.clone(),
        };
        let right_id = self.allocate()?;
        self.pages.push(build(page_type, page_id, left)?);
        self.pages.push(build(page_type, right_id, right)?);
        Ok(Some(Split {
            separator,
            right: right_id,
        }))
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
            [_, rest @ ..] if !rest.is_empty() => rest,
            _ => return Err(node.corrupt(TOO_FEW_CHILDREN)),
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
    end: Bound<&'a [u8]>,
}

impl<'a> Scan<'a> {
    fn advance(&mut self) -> Result<Option<Entry<'a>>, TreeError> {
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
            let entry = node.entry(index)?;
            let in_range = match self.end {
                Bound::Included(end) => entry.0.as_slice() <= end,
                Bound::Excluded(end) => entry.0.as_slice() < end,
                Bound::Unbounded => true,
            };
            return Ok(in_range.then_some(entry));
        }
        Ok(None)
    }
}

impl<'a> Iterator for Scan<'a> {
    type Item = Result<(Vec<u8>, &'a [u8]), TreeError>;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = self.advance();
        if !matches!(entry, Ok(Some(_))) {
            self.path.clear();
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
        let pages: HashMap<_, _> = pages.into_iter().map(|page| (page.page_id, page)).collect();
        Tree {
            root: 0,
            next_page_id: 100,
            pages,
        }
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
        assert_eq!(defect(internal(0, &[(b"", 1)])), (0, TOO_FEW_CHILDREN));
        let no_children = tree([internal(0, &[])]);
        let too_few = TreeError::CorruptPage {
            page_id: 0,
            reason: TOO_FEW_CHILDREN,
        };
        assert_eq!(no_children.get(b"a").unwrap_err(), too_few);
        assert_eq!(no_children.check().unwrap_err(), too_few);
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
            assert_eq!(tree.insert(b"z", b"").unwrap_err(), cycle);
            assert_eq!(tree.scan(&b"z"[..]..).err(), Some(cycle.clone()));

            // Poza cyklem drzewo nadal działa.
            assert_eq!(tree.get(b"m").unwrap(), Some(&b"2"[..]));
            let entries: Vec<_> = tree.scan(..).unwrap().take(4).collect();
            assert_eq!(
                entries,
                [
                    Ok((b"a".to_vec(), &b"1"[..])),
                    Ok((b"m".to_vec(), &b"2"[..])),
                    Err(cycle)
                ]
            );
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
        page.body[PAGE_BODY_SIZE - 1] = 1;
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
        let mut tree = Tree::new();
        // 1 B długości, 100 B wspólnego początku i 34 wpisy po 3 + 4 + 109 B
        // to 4045 B; z powtarzanym początkiem zmieściłoby się 18 wpisów.
        for i in 1000..1034 {
            let key = format!("{}{i}", "p".repeat(100));
            tree.insert(key.as_bytes(), &[7; 109]).unwrap();
        }
        assert_eq!(tree.pages.len(), 1);
        tree.check().unwrap();
    }

    #[test]
    fn leaf_split_passes_a_short_separator_up() {
        let mut tree = Tree::new();
        for key in ["a/dlugi klucz", "b/dlugi klucz", "c/dlugi", "d/dlugi"] {
            tree.insert(key.as_bytes(), &[0; MAX_VALUE_LEN]).unwrap();
        }
        let root = tree.node(tree.root).unwrap().entries().unwrap();
        let keys: Vec<_> = root.into_iter().map(|(key, _)| key).collect();
        assert_eq!(keys, [b"".to_vec(), b"c".to_vec()]);
        tree.check().unwrap();
    }

    #[test]
    fn page_splits_only_when_it_overflows() {
        let mut tree = Tree::new();
        // Poza wartościami: 1 B długości wspólnego początku i po 4 B na wpis
        // (1 B klucza, 3 B opisu), czyli 17 B; do pełnej strony brakuje 3 B.
        for key in 0..4 {
            tree.insert(&[key], &[0; PAGE_BODY_SIZE / 4 - 5]).unwrap();
        }
        assert_eq!(tree.pages.len(), 1);
        tree.insert(&[0], &[0; PAGE_BODY_SIZE / 4 - 2]).unwrap();
        assert_eq!(tree.pages.len(), 1);
        tree.insert(&[0], &[0; PAGE_BODY_SIZE / 4 - 1]).unwrap();
        assert_eq!(tree.pages.len(), 3);
        tree.check().unwrap();
    }

    #[test]
    fn entry_larger_than_a_page_is_refused() {
        let mut changes = Changes {
            pages: Vec::new(),
            next_page_id: 1,
        };
        let result = changes.write(PageType::Leaf, 0, &owned(&[(b"a", &[0; PAGE_BODY_SIZE])]));
        assert_eq!(
            result.err(),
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
    fn failed_insert_leaves_the_tree_unchanged() {
        let mut tree = Tree::new();
        tree.next_page_id = u64::MAX;
        let mut inserted = Vec::new();
        let error = loop {
            let key = [u8::try_from(inserted.len()).unwrap()];
            match tree.insert(&key, &[0; MAX_VALUE_LEN]) {
                Ok(()) => inserted.push(key),
                Err(error) => break error,
            }
        };
        assert_eq!(error, TreeError::PageIdsExhausted);
        tree.check().unwrap();
        let keys: Vec<_> = tree
            .scan(..)
            .unwrap()
            .take(inserted.len() + 1)
            .map(|entry| entry.unwrap().0)
            .collect();
        assert_eq!(keys, inserted);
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
