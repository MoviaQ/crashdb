# 0015: An internal page may have one child

Date: 2026-12-22 · Status: accepted

## Context

Deletion (CD-007) removes empty leaves from the tree. An internal page may then
be left with one child, and until now the tree check treated such a page as
corrupt. `docs/PROJEKT.md`, section 7, also says that we do not merge partially
filled pages.

## Considered

- **A. Allow one child.** Nothing is merged, and leaves stay at the same depth.
- **B. Move the only child to a neighbouring page.** Format unchanged, but more
  code in the checkpoint and page merging.

## Decision

Variant A, chosen by Maciej.

- An internal page has at least one child.
- A split still gives each part at least two (decision 0013).
- A root page with one child gives way to it in the same checkpoint.
- When all keys vanish, the root page is an empty leaf.
- The tree check rejects more than 64 levels below the root page. Without a
  minimum of two children, a crafted file could have a chain of thousands of pages
  and overflow the stack.

## Cost and limits

- A program from before this decision will reject a file with such a page as
  corrupt. The format version number does not change, because the database is not
  released yet.
- After random deletion, pages with one child may remain that lengthen the path to
  a leaf until their subtree empties.
