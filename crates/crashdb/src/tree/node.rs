//! Układ wpisów w treści strony drzewa.
//!
//! Liść i strona wewnętrzna mają ten sam układ. Pozycje są liczone od początku
//! treści strony (`PAGE_BODY_SIZE` = 4060 B), liczby są w kolejności
//! little-endian, a `n` to `entry_count` z nagłówka strony:
//!
//! - `0..2n`: dla każdego wpisu pozycja jego komórki (`u16`)
//! - od `2n`: komórki jedna za drugą, w kolejności kluczy
//! - reszta: zera
//!
//! Komórka to długość klucza (`u16`), długość danych (`u16`), klucz i dane.
//! Klucze na stronie rosną ściśle, w porządku bajtów.
//!
//! - W liściu dane to wartość.
//! - Na stronie wewnętrznej dane to numer strony potomka (`u64`), a klucz to
//!   dolna granica kluczy w tym potomku. Pierwszy klucz jest zawsze pusty, bo
//!   dolną granicę pierwszego potomka zna już strona wyżej.

use super::TreeError;
use crate::format::{PAGE_BODY_SIZE, Page, PageType};

/// Rozmiar pozycji komórki na początku strony.
const SLOT_SIZE: usize = 2;

/// Koszt wpisu poza kluczem i danymi: pozycja komórki i dwie długości.
const ENTRY_OVERHEAD: usize = SLOT_SIZE + 4;

/// Klucz i dane wpisu.
pub(crate) type Entry<'a> = (&'a [u8], &'a [u8]);

/// Odczyt wpisów ze strony. Zepsuta strona daje błąd, nigdy nie wywraca programu.
#[derive(Clone, Copy)]
pub(crate) struct Node<'a> {
    page: &'a Page,
}

impl<'a> Node<'a> {
    pub(crate) fn new(page: &'a Page) -> Self {
        Self { page }
    }

    pub(crate) fn page_id(self) -> u64 {
        self.page.page_id
    }

    pub(crate) fn page_type(self) -> PageType {
        self.page.page_type
    }

    pub(crate) fn len(self) -> Result<usize, TreeError> {
        match usize::try_from(self.page.entry_count) {
            Ok(len) if len <= PAGE_BODY_SIZE / ENTRY_OVERHEAD => Ok(len),
            _ => Err(self.corrupt("za dużo wpisów")),
        }
    }

    pub(crate) fn entry(self, index: usize) -> Result<Entry<'a>, TreeError> {
        self.read_entry(index)
            .ok_or_else(|| self.corrupt("wpis wykracza poza stronę"))
    }

    pub(crate) fn entries(self) -> Result<Vec<Entry<'a>>, TreeError> {
        (0..self.len()?).map(|index| self.entry(index)).collect()
    }

    /// Numer strony potomka na stronie wewnętrznej.
    pub(crate) fn child(self, index: usize) -> Result<u64, TreeError> {
        let (_, data) = self.entry(index)?;
        match data.as_array() {
            Some(id) => Ok(u64::from_le_bytes(*id)),
            None => Err(self.corrupt("numer potomka nie ma 8 bajtów")),
        }
    }

    /// Liczba początkowych wpisów, których klucz spełnia warunek (wyszukiwanie
    /// binarne; warunek musi być prawdziwy dla pewnego początku i tylko dla niego).
    pub(crate) fn count_while(self, matches: impl Fn(&[u8]) -> bool) -> Result<usize, TreeError> {
        let mut unknown = 0..self.len()?;
        while !unknown.is_empty() {
            let middle = usize::midpoint(unknown.start, unknown.end);
            if matches(self.entry(middle)?.0) {
                unknown.start = middle.saturating_add(1);
            } else {
                unknown.end = middle;
            }
        }
        Ok(unknown.start)
    }

    /// Porównuje strony poza generacją, która nie zależy od wpisów.
    pub(crate) fn has_same_content(self, other: &Page) -> bool {
        self.page.page_type == other.page_type
            && self.page.page_id == other.page_id
            && self.page.entry_count == other.entry_count
            && self.page.body == other.body
    }

    pub(crate) fn corrupt(self, reason: &'static str) -> TreeError {
        TreeError::CorruptPage {
            page_id: self.page.page_id,
            reason,
        }
    }

    fn read_entry(self, index: usize) -> Option<Entry<'a>> {
        let slot = self.page.body.get(index.checked_mul(SLOT_SIZE)?..)?;
        let (cell_offset, _) = split_u16(slot)?;
        let cell = self.page.body.get(cell_offset..)?;
        let (key_len, cell) = split_u16(cell)?;
        let (data_len, cell) = split_u16(cell)?;
        let (key, cell) = cell.split_at_checked(key_len)?;
        Some((key, cell.get(..data_len)?))
    }
}

fn split_u16(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let (number, rest) = bytes.split_first_chunk()?;
    Some((usize::from(u16::from_le_bytes(*number)), rest))
}

/// Miejsce, które wpisy zajmą w treści strony.
pub(crate) fn encoded_size(entries: &[Entry<'_>]) -> usize {
    entries.iter().map(entry_size).sum()
}

fn entry_size((key, data): &Entry<'_>) -> usize {
    [ENTRY_OVERHEAD, key.len(), data.len()].iter().sum()
}

/// Buduje stronę z wpisów podanych w kolejności kluczy.
pub(crate) fn build(
    page_type: PageType,
    page_id: u64,
    entries: &[Entry<'_>],
) -> Result<Page, TreeError> {
    let mut page = Page::new(page_type, page_id, 0, 0);
    match write_entries(&mut page, entries) {
        Some(()) => Ok(page),
        None => Err(TreeError::CorruptPage {
            page_id,
            reason: "wpisy nie mieszczą się na stronie",
        }),
    }
}

fn write_entries(page: &mut Page, entries: &[Entry<'_>]) -> Option<()> {
    page.entry_count = u32::try_from(entries.len()).ok()?;
    let mut offset = entries.len().checked_mul(SLOT_SIZE)?;
    let (slots, mut free) = page.body.split_at_mut_checked(offset)?;
    for (slot, (key, data)) in slots.as_chunks_mut::<SLOT_SIZE>().0.iter_mut().zip(entries) {
        *slot = u16::try_from(offset).ok()?.to_le_bytes();
        let key_len = u16::try_from(key.len()).ok()?.to_le_bytes();
        let data_len = u16::try_from(data.len()).ok()?.to_le_bytes();
        for part in [&key_len, &data_len, *key, *data] {
            let (target, rest) = free.split_at_mut_checked(part.len())?;
            target.copy_from_slice(part);
            free = rest;
            offset = offset.checked_add(part.len())?;
        }
    }
    Some(())
}

/// Dzieli wpisy przepełnionej strony na dwie części o zbliżonym rozmiarze.
///
/// Liczą się bajty, nie wpisy, bo wpisy bardzo różnią się rozmiarem. Przepełniona
/// strona ma najwyżej jeden wpis za dużo, a lewa część przekracza połowę o mniej
/// niż jeden wpis, więc przy limitach z decyzji 0009 obie części się mieszczą.
pub(crate) fn split_in_half<'e, 'a>(
    entries: &'e [Entry<'a>],
) -> (&'e [Entry<'a>], &'e [Entry<'a>]) {
    let half = encoded_size(entries) / 2;
    let mut left_size = 0_usize;
    let left_len = entries
        .iter()
        .take_while(|entry| {
            let below_half = left_size < half;
            left_size = left_size.saturating_add(entry_size(entry));
            below_half
        })
        .count();
    entries.split_at_checked(left_len).unwrap_or((entries, &[]))
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_KEY_LEN, MAX_VALUE_LEN};
    use super::*;

    fn corrupt(page_id: u64, reason: &'static str) -> TreeError {
        TreeError::CorruptPage { page_id, reason }
    }

    #[test]
    fn layout_matches_the_documentation() {
        let page = build(PageType::Leaf, 7, &[(b"a", b"xyz"), (b"bc", b"")]).unwrap();
        assert_eq!((page.page_id, page.entry_count), (7, 2));
        let expected = [
            4, 0, 12, 0, // pozycje komórek
            1, 0, 3, 0, b'a', b'x', b'y', b'z', //
            2, 0, 0, 0, b'b', b'c',
        ];
        assert_eq!(page.body[..expected.len()], expected);
        assert!(page.body[expected.len()..].iter().all(|&byte| byte == 0));
        assert_eq!(
            Node::new(&page).entries().unwrap(),
            [(&b"a"[..], &b"xyz"[..]), (b"bc", b"")]
        );
    }

    #[test]
    fn three_largest_entries_fit_and_four_do_not() {
        let (key, value) = ([1; MAX_KEY_LEN], [2; MAX_VALUE_LEN]);
        let entries = [(&key[..], &value[..]); 4];
        assert!(encoded_size(&entries[..3]) <= PAGE_BODY_SIZE);
        let page = build(PageType::Leaf, 1, &entries[..3]).unwrap();
        assert_eq!(Node::new(&page).entries().unwrap(), entries[..3]);
        assert_eq!(
            build(PageType::Leaf, 1, &entries).unwrap_err(),
            corrupt(1, "wpisy nie mieszczą się na stronie")
        );
    }

    #[test]
    fn page_can_be_filled_to_the_last_byte() {
        let data = [9; PAGE_BODY_SIZE - ENTRY_OVERHEAD];
        let entries = [(&b""[..], &data[..])];
        assert_eq!(encoded_size(&entries), PAGE_BODY_SIZE);
        let page = build(PageType::Leaf, 1, &entries).unwrap();
        assert_eq!(Node::new(&page).entries().unwrap(), entries);
    }

    #[test]
    fn page_can_hold_the_highest_number_of_entries() {
        let entries = vec![(&b""[..], &b""[..]); PAGE_BODY_SIZE / ENTRY_OVERHEAD];
        let page = build(PageType::Leaf, 1, &entries).unwrap();
        assert_eq!(Node::new(&page).entries().unwrap(), entries);
    }

    #[test]
    fn split_balances_bytes_not_entries() {
        let big = [0; 1000];
        let entries = [(&b"a"[..], &big[..]), (b"b", b""), (b"c", b""), (b"d", b"")];
        let (left, right) = split_in_half(&entries);
        assert_eq!((left.len(), right.len()), (1, 3));

        let even = [(&b"a"[..], &b"1"[..]); 4];
        let (left, right) = split_in_half(&even);
        assert_eq!((left.len(), right.len()), (2, 2));
    }

    #[test]
    fn both_halves_fit_for_the_largest_overflow() {
        let (key, value) = ([1; MAX_KEY_LEN], [2; MAX_VALUE_LEN]);
        let largest = (&key[..], &value[..]);
        for largest_count in 0..=3 {
            for small_size in [0, 20, 100, 700] {
                let mut full = vec![largest; largest_count];
                let small = (&b"k"[..], &value[..small_size]);
                while encoded_size(&full) + entry_size(&small) <= PAGE_BODY_SIZE {
                    full.push(small);
                }
                for position in 0..=full.len() {
                    let mut entries = full.clone();
                    entries.insert(position, largest);
                    let (left, right) = split_in_half(&entries);
                    assert_eq!([left, right].concat(), entries);
                    assert!(!left.is_empty() && !right.is_empty());
                    assert!(encoded_size(left) <= PAGE_BODY_SIZE);
                    assert!(encoded_size(right) <= PAGE_BODY_SIZE);
                }
            }
        }
    }

    #[test]
    fn corrupt_pages_are_reported() {
        let mut page = Page::new(PageType::Leaf, 3, 1, 0);
        page.body[..2].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            Node::new(&page).entry(0).unwrap_err(),
            corrupt(3, "wpis wykracza poza stronę")
        );

        page.entry_count = u32::MAX;
        assert_eq!(
            Node::new(&page).len().unwrap_err(),
            corrupt(3, "za dużo wpisów")
        );

        let page = build(PageType::Internal, 4, &[(b"", b"1234567")]).unwrap();
        assert_eq!(
            Node::new(&page).child(0).unwrap_err(),
            corrupt(4, "numer potomka nie ma 8 bajtów")
        );
    }

    #[test]
    fn random_page_content_never_panics() {
        let mut state = 0x0005_F022_0000_0001_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        };
        let mut readable = 0;
        for _ in 0..500 {
            let count = u32::from(next()[0]);
            let mut page = Page::new(PageType::Internal, 1, count, 0);
            page.body.fill_with(|| next()[0] & next()[0] & next()[0]);
            let node = Node::new(&page);
            for index in 0..node.len().unwrap() {
                readable += usize::from(node.entry(index).is_ok());
                readable += usize::from(node.child(index).is_ok());
            }
        }
        assert!(readable > 0, "żaden losowy wpis nie dał się odczytać");
    }
}
