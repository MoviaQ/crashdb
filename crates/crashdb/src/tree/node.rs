use std::cmp::Ordering;
use std::num::NonZeroUsize;
use std::ops::Range;

use super::TreeError;
use crate::format::{PAGE_BODY_SIZE, Page, PageRef, PageType};

const CHILD_ID_SIZE: usize = 8;

pub(crate) type Entry<'a> = (Vec<u8>, &'a [u8]);

const LEAF_SLOT_SIZE: usize = 3;

const INTERNAL_SLOT_SIZE: usize = 2;

const MAX_ENTRIES: usize = PAGE_BODY_SIZE / LEAF_SLOT_SIZE;

fn slot_size(page_type: PageType) -> usize {
    match page_type {
        PageType::Leaf => LEAF_SLOT_SIZE,
        PageType::Internal => INTERNAL_SLOT_SIZE,
    }
}

pub(crate) struct LeafHeader<'a> {
    pub(crate) prefix: &'a [u8],
    pub(crate) slots_start: usize,
    pub(crate) len: usize,
    pub(crate) prev_end: usize,
}

pub(crate) struct LeafCellRanges {
    pub(crate) rest: Range<usize>,
    pub(crate) value: Range<usize>,
    pub(crate) end: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Node<'a> {
    page_type: PageType,
    page_id: u64,
    entry_count: u32,
    body: &'a [u8; PAGE_BODY_SIZE],
}

impl<'a> Node<'a> {
    pub(crate) fn new(page: &'a Page) -> Self {
        Self {
            page_type: page.page_type,
            page_id: page.page_id,
            entry_count: page.entry_count,
            body: &page.body,
        }
    }

    pub(crate) fn from_raw(page: PageRef<'a>) -> Self {
        Self {
            page_type: page.page_type,
            page_id: page.page_id,
            entry_count: page.entry_count,
            body: page.body,
        }
    }

    pub(crate) fn page_type(self) -> PageType {
        self.page_type
    }

    pub(crate) fn len(self) -> Result<usize, TreeError> {
        match usize::try_from(self.entry_count) {
            Ok(len) if len <= MAX_ENTRIES => Ok(len),
            _ => Err(self.corrupt("too many entries")),
        }
    }

    pub(crate) fn leaf_scan_header(self, start_index: usize) -> Result<LeafHeader<'a>, TreeError> {
        let len = self.len()?;
        let (prefix, slots) = self
            .split_prefix()
            .ok_or_else(|| self.corrupt("shared prefix extends past the page"))?;
        let slots_start = 1_usize.saturating_add(prefix.len());
        let prev_end = if start_index >= len {
            0
        } else if let Some(previous) = start_index.checked_sub(1) {
            read_leaf_slot(slots, previous)
                .ok_or_else(|| self.corrupt("entry extends past the page"))?
                .0
        } else {
            slots_start
                .checked_add(
                    len.checked_mul(LEAF_SLOT_SIZE)
                        .ok_or_else(|| self.corrupt("entry extends past the page"))?,
                )
                .ok_or_else(|| self.corrupt("entry extends past the page"))?
        };
        Ok(LeafHeader {
            prefix,
            slots_start,
            len,
            prev_end,
        })
    }

    pub(crate) fn cmp_key(self, index: usize, target: &[u8]) -> Result<Ordering, TreeError> {
        if self.has_unstored_key(index) {
            return Ok([].as_slice().cmp(target));
        }
        let prefix = self.prefix()?;
        let (rest, _) = self.cell(index)?;
        Ok(cmp_prefixed(prefix, rest, target))
    }

    pub(crate) fn value_if_key_eq(
        self,
        index: usize,
        target: &[u8],
    ) -> Result<Option<&'a [u8]>, TreeError> {
        let (rest, data) = self.cell(index)?;
        let matches = if self.has_unstored_key(index) {
            target.is_empty()
        } else {
            target
                .strip_prefix(self.prefix()?)
                .is_some_and(|tail| tail == rest)
        };
        Ok(matches.then_some(data))
    }

    pub(crate) fn entry(self, index: usize) -> Result<Entry<'a>, TreeError> {
        let (rest, data) = self.cell(index)?;
        let key = if self.has_unstored_key(index) {
            rest.to_vec()
        } else {
            [self.prefix()?, rest].concat()
        };
        Ok((key, data))
    }

    pub(crate) fn entries(self) -> Result<Vec<Entry<'a>>, TreeError> {
        (0..self.len()?).map(|index| self.entry(index)).collect()
    }

    pub(crate) fn child(self, index: usize) -> Result<u64, TreeError> {
        let (_, data) = self.cell(index)?;
        match data.as_array() {
            Some(id) => Ok(u64::from_le_bytes(*id)),
            None => Err(self.corrupt("child number does not have 8 bytes")),
        }
    }

    pub(crate) fn count_while(
        self,
        key: &[u8],
        matches: impl Fn(Ordering) -> bool,
    ) -> Result<usize, TreeError> {
        let len = self.len()?;
        let mut unknown = 0..len;
        if len > 0 && self.has_unstored_key(0) {
            let first: &[u8] = &[];
            if !matches(first.cmp(key)) {
                return Ok(0);
            }
            unknown = 1..len;
        }
        let prefix = self.prefix()?;
        let Some(wanted) = key.strip_prefix(prefix) else {
            let all = matches(prefix.cmp(key));
            return Ok(if all { len } else { unknown.start });
        };
        while let Some(middle) = unknown.clone().nth(unknown.len() / 2) {
            if matches(self.cell(middle)?.0.cmp(wanted)) {
                unknown.start = middle.saturating_add(1);
            } else {
                unknown.end = middle;
            }
        }
        Ok(unknown.start)
    }

    pub(crate) fn matches_rebuilt(self, rebuilt: &Page) -> bool {
        self.page_id == rebuilt.page_id && *self.body == *rebuilt.body
    }

    pub(crate) fn page_id(self) -> u64 {
        self.page_id
    }

    pub(crate) fn corrupt(self, reason: &'static str) -> TreeError {
        TreeError::CorruptPage {
            page_id: self.page_id,
            reason,
        }
    }

    fn has_unstored_key(self, index: usize) -> bool {
        self.page_type() == PageType::Internal && index == 0
    }

    fn prefix(self) -> Result<&'a [u8], TreeError> {
        match self.split_prefix() {
            Some((prefix, _)) => Ok(prefix),
            None => Err(self.corrupt("shared prefix extends past the page")),
        }
    }

    fn cell(self, index: usize) -> Result<(&'a [u8], &'a [u8]), TreeError> {
        self.read_cell(index)
            .ok_or_else(|| self.corrupt("entry extends past the page"))
    }

    fn split_prefix(self) -> Option<(&'a [u8], &'a [u8])> {
        let (len, rest) = self.body.split_first()?;
        rest.split_at_checked(usize::from(*len))
    }

    fn read_cell(self, index: usize) -> Option<(&'a [u8], &'a [u8])> {
        let slot_size = slot_size(self.page_type());
        let (_, slots) = self.split_prefix()?;
        let slot = |index: usize| {
            let (end, rest_len) = slots
                .get(index.checked_mul(slot_size)?..)?
                .split_first_chunk()?;
            Some((usize::from(u16::from_le_bytes(*end)), rest_len))
        };
        let start = if let Some(previous) = index.checked_sub(1) {
            slot(previous)?.0
        } else {
            let slots_start = PAGE_BODY_SIZE.checked_sub(slots.len())?;
            slots_start.checked_add(self.len().ok()?.checked_mul(slot_size)?)?
        };
        let (end, rest_len) = slot(index)?;
        let cell = self.body.get(start..end)?;
        let rest_len = match self.page_type() {
            PageType::Leaf => usize::from(*rest_len.first()?),
            PageType::Internal => cell.len().checked_sub(CHILD_ID_SIZE)?,
        };
        cell.split_at_checked(rest_len)
    }
}

pub(crate) fn cmp_prefixed(prefix: &[u8], rest: &[u8], other: &[u8]) -> Ordering {
    let prefix_len = prefix.len();
    match other.split_at_checked(prefix_len) {
        Some((other_head, other_tail)) => prefix.cmp(other_head).then_with(|| rest.cmp(other_tail)),
        None => prefix.cmp(other),
    }
}

pub(crate) fn read_leaf_cell_ranges(
    body: &[u8; PAGE_BODY_SIZE],
    slots_start: usize,
    index: usize,
    prev_end: usize,
) -> Option<LeafCellRanges> {
    let slots = body.get(slots_start..)?;
    let (end, rest_len) = read_leaf_slot(slots, index)?;
    let _cell = body.get(prev_end..end)?;
    let rest_end = prev_end.checked_add(rest_len)?;
    if rest_end > end {
        return None;
    }
    Some(LeafCellRanges {
        rest: prev_end..rest_end,
        value: rest_end..end,
        end,
    })
}

fn read_leaf_slot(slots: &[u8], index: usize) -> Option<(usize, usize)> {
    let pos = index.checked_mul(LEAF_SLOT_SIZE)?;
    let [end_lo, end_hi, rest_len] = *slots
        .get(pos..pos.checked_add(LEAF_SLOT_SIZE)?)?
        .as_array()?;
    Some((
        usize::from(u16::from_le_bytes([end_lo, end_hi])),
        usize::from(rest_len),
    ))
}

fn common_prefix<'k>(a: &'k [u8], b: &[u8]) -> &'k [u8] {
    let len = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    a.split_at(len).0
}

pub(crate) fn shortest_separator(left: &[u8], right: &[u8]) -> Vec<u8> {
    let len = common_prefix(left, right).len().saturating_add(1);
    right.iter().take(len).copied().collect()
}

fn shared_prefix<'e>(entries: &'e [Entry<'_>]) -> &'e [u8] {
    match entries {
        [] => &[],
        [(only, _)] => only,
        [(first, _), .., (last, _)] => common_prefix(first, last),
    }
}

struct Layout<'e, 'a> {
    unstored: &'e [Entry<'a>],
    stored: &'e [Entry<'a>],
    prefix: &'e [u8],
    cells_start: usize,
}

impl<'e, 'a> Layout<'e, 'a> {
    fn new(page_type: PageType, entries: &'e [Entry<'a>]) -> Self {
        let (unstored, stored) = entries.split_at(match page_type {
            PageType::Leaf => 0,
            PageType::Internal => entries.len().min(1),
        });
        let prefix = shared_prefix(stored);
        let slots = entries.len().saturating_mul(slot_size(page_type));
        Self {
            unstored,
            stored,
            prefix,
            cells_start: [1, prefix.len(), slots].into_iter().sum(),
        }
    }

    fn cells(&self) -> impl Iterator<Item = Option<(&'e [u8], &'a [u8])>> {
        let prefix = self.prefix;
        let unstored = self.unstored.iter().map(|(_, data)| Some((&[][..], *data)));
        let stored = self
            .stored
            .iter()
            .map(move |(key, data)| Some((key.strip_prefix(prefix)?, *data)));
        unstored.chain(stored)
    }
}

fn keys_are_increasing(entries: &[Entry<'_>]) -> bool {
    entries.windows(2).all(|pair| match pair {
        [before, after] => before.0 < after.0,
        _ => true,
    })
}

pub(crate) fn encoded_size(page_type: PageType, entries: &[Entry<'_>]) -> usize {
    if !keys_are_increasing(entries) {
        return usize::MAX;
    }
    let layout = Layout::new(page_type, entries);
    let mut size = layout.cells_start;
    for cell in layout.cells() {
        let Some((rest, data)) = cell else {
            return usize::MAX;
        };
        size = size.saturating_add(rest.len()).saturating_add(data.len());
    }
    size
}

pub(crate) fn build(
    page_type: PageType,
    page_id: u64,
    entries: &[Entry<'_>],
) -> Result<Page, TreeError> {
    if !keys_are_increasing(entries) {
        return Err(TreeError::CorruptPage {
            page_id,
            reason: "keys are not increasing",
        });
    }
    build_unvalidated(page_type, page_id, entries)
}

fn build_unvalidated(
    page_type: PageType,
    page_id: u64,
    entries: &[Entry<'_>],
) -> Result<Page, TreeError> {
    let mut page = Page::new(page_type, page_id, 0, 0);
    match write_entries(&mut page, entries) {
        Some(()) => Ok(page),
        None => Err(TreeError::CorruptPage {
            page_id,
            reason: "entries do not fit on the page",
        }),
    }
}

#[cfg(test)]
pub(crate) fn build_unchecked(
    page_type: PageType,
    page_id: u64,
    entries: &[Entry<'_>],
) -> Result<Page, TreeError> {
    build_unvalidated(page_type, page_id, entries)
}

fn write_entries(page: &mut Page, entries: &[Entry<'_>]) -> Option<()> {
    page.entry_count = u32::try_from(entries.len()).ok()?;
    let layout = Layout::new(page.page_type, entries);
    let mut content = vec![u8::try_from(layout.prefix.len()).ok()?];
    content.extend(layout.prefix);

    let mut cells: Vec<u8> = Vec::new();
    for cell in layout.cells() {
        let (rest, data) = cell?;
        cells.extend(rest);
        cells.extend(data);
        let end = layout.cells_start.checked_add(cells.len())?;
        content.extend(u16::try_from(end).ok()?.to_le_bytes());
        if page.page_type == PageType::Leaf {
            content.push(u8::try_from(rest.len()).ok()?);
        }
    }
    content.extend(cells);
    page.body
        .get_mut(..content.len())?
        .copy_from_slice(&content);
    Some(())
}

fn min_entries(page_type: PageType) -> NonZeroUsize {
    match page_type {
        PageType::Leaf => NonZeroUsize::MIN,
        PageType::Internal => NonZeroUsize::MIN.saturating_add(1),
    }
}

fn fits(page_type: PageType, entries: &[Entry<'_>]) -> bool {
    encoded_size(page_type, entries) <= PAGE_BODY_SIZE
}

pub(crate) fn divide<'e, 'a>(
    page_type: PageType,
    entries: &'e [Entry<'a>],
    appended: usize,
) -> Option<Vec<&'e [Entry<'a>]>> {
    if fits(page_type, entries) {
        return Some(vec![entries]);
    }
    let (_, new) = entries.split_at_checked(entries.len().checked_sub(appended)?)?;
    if encoded_size(page_type, new) >= PAGE_BODY_SIZE / 2 {
        return fill(page_type, entries);
    }
    let mut parts = Vec::new();
    let mut to_split = vec![entries];
    while let Some(part) = to_split.pop() {
        if fits(page_type, part) {
            parts.push(part);
        } else {
            let (left, right) = split_in_half(page_type, part)?;
            to_split.extend([right, left]);
        }
    }
    Some(parts)
}

fn fill<'e, 'a>(page_type: PageType, mut entries: &'e [Entry<'a>]) -> Option<Vec<&'e [Entry<'a>]>> {
    let min_len = min_entries(page_type).get();
    let mut parts = Vec::new();
    while !entries.is_empty() {
        let longest = entries.len().min(MAX_ENTRIES);
        let too_many = first_where(1..longest.saturating_add(1), |len| {
            !entries.get(..len).is_some_and(|part| fits(page_type, part))
        });
        let mut len = too_many.checked_sub(1)?;
        let rest = entries.len().checked_sub(len)?;
        if rest > 0 {
            len = len.checked_sub(min_len.saturating_sub(rest))?;
        }
        if (0..min_len).contains(&len) {
            return None;
        }
        let (part, rest) = entries.split_at_checked(len)?;
        parts.push(part);
        entries = rest;
    }
    Some(parts)
}

fn first_where(mut unknown: Range<usize>, matches: impl Fn(usize) -> bool) -> usize {
    while let Some(middle) = unknown.clone().nth(unknown.len() / 2) {
        if matches(middle) {
            unknown.end = middle;
        } else {
            unknown.start = middle.saturating_add(1);
        }
    }
    unknown.start
}

fn split_in_half<'e, 'a>(
    page_type: PageType,
    entries: &'e [Entry<'a>],
) -> Option<(&'e [Entry<'a>], &'e [Entry<'a>])> {
    let min_len = min_entries(page_type).get();
    let last = entries
        .len()
        .checked_sub(min_len)
        .filter(|last| *last >= min_len)?;
    let sizes = |left_len: usize| {
        let (left, right) = entries.split_at(left_len.min(entries.len()));
        (
            encoded_size(page_type, left),
            encoded_size(page_type, right),
        )
    };
    let balanced = first_where(min_len..last, |left_len| {
        let (left, right) = sizes(left_len);
        left >= right
    });
    let before = balanced.saturating_sub(1).max(min_len);
    let best = [before, balanced].into_iter().min_by_key(|left_len| {
        let (left, right) = sizes(*left_len);
        left.max(right)
    })?;
    entries.split_at_checked(best)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::{MAX_KEY_LEN, MAX_VALUE_LEN};
    use super::*;

    const CHILD: &[u8] = b"12345678";

    pub(crate) fn owned<'a>(entries: &[(&[u8], &'a [u8])]) -> Vec<Entry<'a>> {
        entries
            .iter()
            .map(|(key, data)| (key.to_vec(), *data))
            .collect()
    }

    fn corrupt(page_id: u64, reason: &'static str) -> TreeError {
        TreeError::CorruptPage { page_id, reason }
    }

    fn assert_layout(page_type: PageType, entries: &[Entry<'_>], expected: &[u8]) {
        let page = build(page_type, 7, entries).unwrap();
        assert_eq!(page.page_id, 7);
        assert_eq!(usize::try_from(page.entry_count).unwrap(), entries.len());
        assert_eq!(page.body[..expected.len()], *expected);
        assert!(page.body[expected.len()..].iter().all(|&byte| byte == 0));
        assert_eq!(encoded_size(page_type, entries), expected.len());
        assert_eq!(Node::new(&page).entries().unwrap(), entries);
    }

    #[test]
    fn leaf_layout_matches_the_documentation() {
        assert_layout(
            PageType::Leaf,
            &owned(&[(b"client/1", b"69"), (b"client/2", b"120")]),
            b"\x07client/\x11\x00\x01\x15\x00\x011692120",
        );
        assert_layout(
            PageType::Leaf,
            &owned(&[(b"ab", b"x"), (b"abc", b""), (b"abde", b"yz")]),
            b"\x02ab\x0d\x00\x00\x0e\x00\x01\x12\x00\x02xcdeyz",
        );
        assert_layout(PageType::Leaf, &owned(&[(b"ab", b"x")]), b"\x02ab\x07\0\0x");
        assert_layout(PageType::Leaf, &[], b"\0");
    }

    #[test]
    fn internal_layout_matches_the_documentation() {
        assert_layout(
            PageType::Internal,
            &owned(&[(b"", CHILD), (b"ka", b"abcdefgh"), (b"kbc", b"ABCDEFGH")]),
            b"\x01k\x10\x00\x19\x00\x23\x0012345678aabcdefghbcABCDEFGH",
        );
        let named = build(PageType::Internal, 1, &owned(&[(b"x", CHILD)])).unwrap();
        let unnamed = build(PageType::Internal, 1, &owned(&[(b"", CHILD)])).unwrap();
        assert_eq!(named, unnamed);
    }

    #[test]
    fn three_largest_entries_fit_and_four_do_not() {
        let keys: Vec<_> = (0..4).map(|i| [i; MAX_KEY_LEN]).collect();
        let entries: Vec<Entry<'_>> = keys
            .iter()
            .map(|key| (key.to_vec(), &[2; MAX_VALUE_LEN][..]))
            .collect();
        assert!(encoded_size(PageType::Leaf, &entries[..3]) <= PAGE_BODY_SIZE);
        let page = build(PageType::Leaf, 1, &entries[..3]).unwrap();
        assert_eq!(Node::new(&page).entries().unwrap(), entries[..3]);
        assert_eq!(
            build(PageType::Leaf, 1, &entries).unwrap_err(),
            corrupt(1, "entries do not fit on the page")
        );
    }

    #[test]
    fn keys_out_of_order_are_not_written() {
        let without_shared_prefix = owned(&[(b"ab", b""), (b"x", b""), (b"ac", b"")]);
        let with_shared_prefix = owned(&[(b"ab", b""), (b"ac", b""), (b"aa", b"")]);
        let duplicated = owned(&[(b"ab", b""), (b"ab", b"")]);
        for entries in [&without_shared_prefix, &with_shared_prefix, &duplicated] {
            assert_eq!(
                build(PageType::Leaf, 1, entries).unwrap_err(),
                corrupt(1, "keys are not increasing")
            );
            assert_eq!(encoded_size(PageType::Leaf, entries), usize::MAX);
        }
    }

    #[test]
    fn page_can_be_filled_to_the_last_byte() {
        let data = [9; PAGE_BODY_SIZE - 4];
        let entries = owned(&[(b"", &data)]);
        assert_eq!(encoded_size(PageType::Leaf, &entries), PAGE_BODY_SIZE);
        let page = build(PageType::Leaf, 1, &entries).unwrap();
        assert_eq!(Node::new(&page).entries().unwrap(), entries);
    }

    #[test]
    fn page_can_hold_the_highest_number_of_entries() {
        let entries = vec![(Vec::new(), &b""[..]); MAX_ENTRIES];
        let page = build_unchecked(PageType::Leaf, 1, &entries).unwrap();
        assert_eq!(Node::new(&page).entries().unwrap(), entries);
    }

    #[test]
    fn counting_compares_whole_keys() {
        let keys: [&[u8]; 3] = [b"cat", b"cat/a", b"cat/b"];
        let wanted: [&[u8]; 9] = [
            b"", b"a", b"ca", b"cat", b"cat/", b"cat/a", b"cat/aa", b"cat/b", b"z",
        ];
        for page_type in [PageType::Leaf, PageType::Internal] {
            let skipped = usize::from(page_type == PageType::Internal);
            let mut entries = owned(&[(b"", CHILD)]);
            entries.truncate(skipped);
            entries.extend(owned(&keys.map(|key| (key, CHILD))));
            let page = build(page_type, 1, &entries).unwrap();
            for wanted in wanted {
                let count = |matches: fn(Ordering) -> bool| {
                    let stored = keys.iter().filter(|key| matches((**key).cmp(wanted)));
                    let first: &[u8] = &[];
                    let first_matches = skipped == 1 && matches(first.cmp(wanted));
                    let counted = Node::new(&page).count_while(wanted, matches).unwrap();
                    assert_eq!(
                        counted,
                        stored.count() + usize::from(first_matches),
                        "{wanted:?}"
                    );
                };
                count(Ordering::is_lt);
                count(Ordering::is_le);
            }
        }
        let entries = owned(&[(b"", CHILD), (b"b", CHILD)]);
        let page = build(PageType::Internal, 1, &entries).unwrap();
        assert_eq!(
            Node::new(&page).count_while(b"", Ordering::is_lt).unwrap(),
            0
        );
        assert_eq!(
            Node::new(&page).count_while(b"", Ordering::is_le).unwrap(),
            1
        );
        let empty = Page::new(PageType::Internal, 1, 0, 0);
        let counted = Node::new(&empty).count_while(b"a", Ordering::is_le);
        assert_eq!(counted.unwrap(), 0);
    }

    #[test]
    fn separator_is_the_shortest_that_works() {
        for (left, right, expected) in [
            (&b"cat"[..], &b"dog"[..], &b"d"[..]),
            (b"client/1", b"client/2/price", b"client/2"),
            (b"cat", b"cater", b"cate"),
            (b"", b"abc", b"a"),
        ] {
            assert_eq!(shortest_separator(left, right), expected);
        }
    }

    #[test]
    fn split_balances_bytes_not_entries() {
        let lens = |entries: &[Entry<'_>]| {
            let (left, right) = split_in_half(PageType::Leaf, entries).unwrap();
            (left.len(), right.len())
        };
        let big = [0; 1000];
        let entries = owned(&[(b"a", &big), (b"b", b""), (b"c", b""), (b"d", b"")]);
        assert_eq!(lens(&entries), (1, 3));
        let even = owned(&[(b"a", b"1"), (b"b", b"1"), (b"c", b"1"), (b"d", b"1")]);
        assert_eq!(lens(&even), (2, 2));
    }

    #[test]
    fn split_finds_the_same_place_as_trying_every_one() {
        let data = [0; 700];
        let mut state = 0x0006_0000_0000_0001_u64;
        let mut next = |limit: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % limit).unwrap()
        };
        for round in 0..500 {
            let page_type = [PageType::Leaf, PageType::Internal][round % 2];
            let min_len = min_entries(page_type).get();
            let mut entries: Vec<Entry<'_>> = (0..min_len * 2 + next(20))
                .map(|index| {
                    let mut key = vec![b'k'; next(3) * 40];
                    key.push(u8::try_from(next(256)).unwrap());
                    key.extend(u16::try_from(index).unwrap().to_be_bytes());
                    (key, &data[..next(700)])
                })
                .collect();
            entries.sort();
            let expected = (min_len..=entries.len() - min_len)
                .map(|len| entries.split_at(len))
                .min_by_key(|(left, right)| {
                    encoded_size(page_type, left).max(encoded_size(page_type, right))
                });
            assert_eq!(split_in_half(page_type, &entries), expected);
        }
    }

    fn part_lens(page_type: PageType, entries: &[Entry<'_>], appended: usize) -> Vec<usize> {
        let parts = divide(page_type, entries, appended).unwrap();
        assert_eq!(parts.concat(), entries);
        assert!(parts.iter().all(|part| fits(page_type, part)));
        parts.iter().map(|part| part.len()).collect()
    }

    #[test]
    fn appended_entries_fill_pages_to_the_end() {
        let keys: Vec<_> = (0..10).map(|i| vec![i]).collect();
        let entries: Vec<Entry<'_>> = keys.iter().map(|k| (k.clone(), &[0; 1001][..])).collect();
        assert_eq!(part_lens(PageType::Leaf, &entries, 10), [4, 4, 2]);
        assert_eq!(part_lens(PageType::Leaf, &entries, 3), [4, 4, 2]);
        assert_eq!(part_lens(PageType::Leaf, &entries, 2), [2, 3, 2, 3]);
        assert_eq!(part_lens(PageType::Leaf, &entries, 0), [2, 3, 2, 3]);
        assert_eq!(part_lens(PageType::Leaf, &entries[..4], 0), [4]);
    }

    #[test]
    fn appending_exactly_half_a_page_fills_pages() {
        let half = PAGE_BODY_SIZE / 2;
        for (value_len, expected) in [(half - 5, [7, 1]), (half - 6, [5, 3])] {
            let value = vec![0; value_len];
            let small = [0; 505];
            let mut entries: Vec<Entry<'_>> = (0..7).map(|i| (vec![i], &small[..])).collect();
            entries.push((vec![7], &value));
            assert_eq!(part_lens(PageType::Leaf, &entries, 1), expected);
        }
    }

    #[test]
    fn filling_never_leaves_an_internal_page_with_one_child() {
        let keys: Vec<_> = (0..200_u8).map(|i| vec![i; MAX_KEY_LEN]).collect();
        let entries: Vec<Entry<'_>> = keys.iter().map(|key| (key.clone(), CHILD)).collect();
        assert_eq!(part_lens(PageType::Internal, &entries[..60], 60), [30, 30]);
        assert_eq!(
            part_lens(PageType::Internal, &entries[..61], 61),
            [30, 29, 2]
        );
        assert_eq!(
            part_lens(PageType::Internal, &entries[..62], 62),
            [30, 30, 2]
        );
    }

    #[test]
    fn entry_larger_than_a_page_cannot_be_divided() {
        let huge = [0; PAGE_BODY_SIZE];
        let entries = owned(&[(b"a", b""), (b"b", &huge)]);
        assert_eq!(divide(PageType::Leaf, &entries, 0), None);
        assert_eq!(divide(PageType::Leaf, &entries, 2), None);
    }

    #[test]
    fn split_leaves_enough_entries_on_both_pages() {
        let entries = owned(&[(b"", CHILD), (b"a", CHILD), (b"b", CHILD), (b"c", CHILD)]);
        for (page_type, min_len) in [(PageType::Leaf, 1), (PageType::Internal, 2)] {
            let smallest = &entries[..min_len * 2];
            let (left, right) = split_in_half(page_type, smallest).unwrap();
            assert_eq!((left.len(), right.len()), (min_len, min_len));
            for len in 0..min_len * 2 {
                assert_eq!(split_in_half(page_type, &entries[..len]), None);
            }
        }
    }

    fn assert_splits(page_type: PageType, full: &[Entry<'_>], new: Entry<'_>) {
        assert!(encoded_size(page_type, full) <= PAGE_BODY_SIZE);
        let mut entries = full.to_vec();
        entries.push(new);
        entries.sort();
        assert!(encoded_size(page_type, &entries) > PAGE_BODY_SIZE);
        let (left, right) = split_in_half(page_type, &entries).unwrap();
        assert_eq!([left, right].concat(), entries);
        for part in [left, right] {
            let page = build(page_type, 1, part).unwrap();
            assert_eq!(Node::new(&page).len().unwrap(), part.len());
        }
    }

    #[test]
    fn both_halves_fit_for_the_largest_overflow() {
        let value = [2; MAX_VALUE_LEN];
        for largest_count in 0..=3_u8 {
            for small_size in [0, 20, 100, 700] {
                let mut full: Vec<Entry<'_>> = (0..largest_count)
                    .map(|i| (vec![i * 60 + 50; MAX_KEY_LEN], &value[..]))
                    .collect();
                for i in 0..=u8::MAX {
                    full.push((vec![i, 0], &value[..small_size]));
                    if encoded_size(PageType::Leaf, &full) > PAGE_BODY_SIZE {
                        drop(full.pop());
                        break;
                    }
                }
                full.sort();
                if encoded_size(PageType::Leaf, &full) + MAX_VALUE_LEN <= PAGE_BODY_SIZE {
                    continue;
                }
                for first in 0..=u8::MAX {
                    let mut key = vec![first; MAX_KEY_LEN];
                    key[1] = 1;
                    assert_splits(PageType::Leaf, &full, (key, &value));
                }
            }
        }
    }

    #[test]
    fn key_outside_the_common_prefix_still_fits_after_a_split() {
        let value = [2; MAX_VALUE_LEN];
        for page_type in [PageType::Leaf, PageType::Internal] {
            let mut full = match page_type {
                PageType::Leaf => Vec::new(),
                PageType::Internal => owned(&[(b"", CHILD)]),
            };
            for i in 100_000..101_000 {
                let key = format!("{}{i}", "m".repeat(MAX_KEY_LEN - 6));
                full.push((key.into_bytes(), CHILD));
                if encoded_size(page_type, &full) > PAGE_BODY_SIZE {
                    drop(full.pop());
                    break;
                }
            }
            let data = match page_type {
                PageType::Leaf => &value[..],
                PageType::Internal => CHILD,
            };
            for key in [&b"a"[..], b"z", &[b'a'; MAX_KEY_LEN], &[b'z'; MAX_KEY_LEN]] {
                assert_splits(page_type, &full, (key.to_vec(), data));
            }
        }
    }

    #[test]
    fn corrupt_pages_are_reported() {
        let outside = corrupt(3, "entry extends past the page");
        let mut page = Page::new(PageType::Leaf, 3, 1, 0);
        page.body[1..3].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(Node::new(&page).entry(0).unwrap_err(), outside);

        page.body[1..4].copy_from_slice(&[3, 0, 0]);
        assert_eq!(Node::new(&page).entry(0).unwrap_err(), outside);
        page.body[1..4].copy_from_slice(&[5, 0, 2]);
        assert_eq!(Node::new(&page).entry(0).unwrap_err(), outside);

        page.entry_count = u32::MAX;
        assert_eq!(
            Node::new(&page).len().unwrap_err(),
            corrupt(3, "too many entries")
        );

        let page = build(PageType::Internal, 4, &owned(&[(b"", b"1234567")])).unwrap();
        assert_eq!(
            Node::new(&page).child(0).unwrap_err(),
            corrupt(4, "entry extends past the page")
        );
        let page = build(PageType::Leaf, 5, &owned(&[(b"", b"1234567")])).unwrap();
        assert_eq!(
            Node::new(&page).child(0).unwrap_err(),
            corrupt(5, "child number does not have 8 bytes")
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
        for round in 0..2000 {
            let page_type = if round % 2 == 0 {
                PageType::Leaf
            } else {
                PageType::Internal
            };
            let mut page = Page::new(page_type, 1, u32::from(next()[0]), 0);
            page.body.fill_with(|| next()[0] & next()[0] & next()[0]);
            let node = Node::new(&page);
            for index in 0..node.len().unwrap() {
                readable += usize::from(node.entry(index).is_ok());
                readable += usize::from(node.child(index).is_ok());
            }
            readable += usize::from(node.count_while(&next(), Ordering::is_le).is_ok());
        }
        assert!(readable > 0, "no random entry could be read");
    }

    #[test]
    fn cmp_prefixed_matches_full_key_order() {
        let cases: &[(&[u8], &[u8], &[u8])] = &[
            (b"key/", b"01", b"key/01"),
            (b"key/", b"01", b"key/02"),
            (b"key/", b"02", b"key/01"),
            (b"key/", b"01", b"key"),
            (b"key/", b"01", b"ke"),
            (b"key/", b"01", b"kez"),
            (b"key/", b"", b"key/"),
            (b"", b"abc", b"abc"),
            (b"", b"abc", b"abd"),
        ];
        for &(prefix, rest, other) in cases {
            let full = [prefix, rest].concat();
            assert_eq!(
                cmp_prefixed(prefix, rest, other),
                full.as_slice().cmp(other)
            );
        }
    }

    #[test]
    fn value_if_key_eq_matches_prefixed_and_unstored_keys_and_reports_corruption() {
        let leaf = build(
            PageType::Leaf,
            7,
            &owned(&[(b"client/1", b"69"), (b"client/20", b"120")]),
        )
        .unwrap();
        let node = Node::new(&leaf);
        assert_eq!(
            node.value_if_key_eq(0, b"client/1").unwrap(),
            Some(&b"69"[..])
        );
        assert_eq!(
            node.value_if_key_eq(1, b"client/20").unwrap(),
            Some(&b"120"[..])
        );
        assert_eq!(node.value_if_key_eq(0, b"client/2").unwrap(), None);
        assert_eq!(node.value_if_key_eq(0, b"other/1").unwrap(), None);
        assert_eq!(node.value_if_key_eq(0, b"clien").unwrap(), None);
        assert_eq!(node.value_if_key_eq(0, b"").unwrap(), None);

        let internal = build(
            PageType::Internal,
            8,
            &owned(&[(b"", CHILD), (b"ka", CHILD), (b"kbc", b"ABCDEFGH")]),
        )
        .unwrap();
        let node = Node::new(&internal);
        assert_eq!(node.value_if_key_eq(0, b"").unwrap(), Some(CHILD));
        assert_eq!(node.value_if_key_eq(0, b"x").unwrap(), None);
        assert_eq!(node.value_if_key_eq(1, b"ka").unwrap(), Some(CHILD));
        assert_eq!(
            node.value_if_key_eq(2, b"kbc").unwrap(),
            Some(&b"ABCDEFGH"[..])
        );
        assert_eq!(node.value_if_key_eq(2, b"kbd").unwrap(), None);

        let mut bad = Page::new(PageType::Leaf, 9, 1, 0);
        bad.body[0] = u8::MAX;
        assert_eq!(
            Node::new(&bad).value_if_key_eq(0, b"a").unwrap_err(),
            corrupt(9, "entry extends past the page")
        );
    }
}
