//! Runs of sibling blocks, and what can be done with them as a whole.
//!
//! A [`TreePath`] leads to a leaf, so on its own it can't tell a quote from the only
//! paragraph in it, or a list item from its text. A [`BlockRange`] can: it names one or more
//! neighbors at a certain level of the tree. [`BlockRange::parent`] and
//! [`BlockRange::child`] walk up and down that tree.

use tdoc::{ChecklistItem, Document, Paragraph};

use crate::tree_edit::{
    self, ContainerKind, NodeMut, NodeRef, container_child_path, container_splice,
    cross_out_quote_run, new_list, node_at, node_at_mut, parent_path, rotate_run,
};
use crate::tree_path::{PathSegment, TreePath};
use crate::tree_walk;

/// One or more neighboring blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockRange {
    /// Paragraphs, which can be containers, from the one at `first` up to the one with the
    /// index `last` in the same place: the document, a quote, a list item, or a definition.
    Paragraphs { first: TreePath, last: usize },
    /// Entire items of the list or checklist at `list`, or of the checklist item there.
    Items {
        list: TreePath,
        first: usize,
        last: usize,
    },
}

/// The index of a paragraph in the place it is in. `None` for checklist items and terms.
fn paragraph_index(segment: &PathSegment) -> Option<usize> {
    match segment {
        PathSegment::Paragraph(i) | PathSegment::QuoteChild(i) => Some(*i),
        PathSegment::ListEntry { para, .. } | PathSegment::DefinitionPara { para, .. } => {
            Some(*para)
        }
        PathSegment::ChecklistItem(_) | PathSegment::DefinitionTerm { .. } => None,
    }
}

/// The index of the item that a segment leads to.
fn item_index(segment: &PathSegment) -> Option<usize> {
    match segment {
        PathSegment::ListEntry { entry, .. } => Some(*entry),
        PathSegment::ChecklistItem(item) => Some(*item),
        _ => None,
    }
}

/// The paragraphs next to the one at `path`, including itself.
fn siblings<'a>(doc: &'a Document, path: &TreePath) -> Option<&'a [Paragraph]> {
    let last = path.last()?;
    if let PathSegment::Paragraph(_) = last {
        return Some(&doc.paragraphs);
    }
    match (node_at(doc, &parent_path(path))?, last) {
        (
            NodeRef::Para(Paragraph::Quote { children } | Paragraph::Alert { children, .. }),
            PathSegment::QuoteChild(_),
        ) => Some(children),
        (
            NodeRef::Para(
                Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries },
            ),
            PathSegment::ListEntry { entry, .. },
        ) => entries.get(*entry).map(Vec::as_slice),
        (
            NodeRef::Para(Paragraph::DefinitionList { items }),
            PathSegment::DefinitionPara { item, .. },
        ) => items.get(*item).map(|item| item.definition.as_slice()),
        _ => None,
    }
}

/// The paragraphs next to the one at `path`, and its index.
pub(crate) fn siblings_mut<'a>(
    doc: &'a mut Document,
    path: &TreePath,
) -> Option<(&'a mut Vec<Paragraph>, usize)> {
    let last = path.last()?;
    let index = paragraph_index(last)?;
    if let PathSegment::Paragraph(_) = last {
        return Some((&mut doc.paragraphs, index));
    }
    match (node_at_mut(doc, &parent_path(path))?, last) {
        (
            NodeMut::Para(Paragraph::Quote { children } | Paragraph::Alert { children, .. }),
            PathSegment::QuoteChild(_),
        ) => Some((children, index)),
        (
            NodeMut::Para(
                Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries },
            ),
            PathSegment::ListEntry { entry, .. },
        ) => entries.get_mut(*entry).map(|entry| (entry, index)),
        (
            NodeMut::Para(Paragraph::DefinitionList { items }),
            PathSegment::DefinitionPara { item, .. },
        ) => items
            .get_mut(*item)
            .map(|item| (&mut item.definition, index)),
        _ => None,
    }
}

/// The number of items in the list, checklist, or checklist item at `list`.
fn item_count(doc: &Document, list: &TreePath) -> Option<usize> {
    match node_at(doc, list)? {
        NodeRef::Para(
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries },
        ) => Some(entries.len()),
        NodeRef::Para(Paragraph::Checklist { items }) => Some(items.len()),
        NodeRef::Check(item) => Some(item.children.len()),
        _ => None,
    }
}

/// The path of an item of the list at `list`, which is the one of its first paragraph.
fn item_path(doc: &Document, list: &TreePath, index: usize) -> Option<TreePath> {
    let segment = match node_at(doc, list)? {
        NodeRef::Para(Paragraph::OrderedList { .. } | Paragraph::UnorderedList { .. }) => {
            PathSegment::ListEntry {
                entry: index,
                para: 0,
            }
        }
        NodeRef::Para(Paragraph::Checklist { .. }) | NodeRef::Check(_) => {
            PathSegment::ChecklistItem(index)
        }
        _ => return None,
    };
    Some(list.child(segment))
}

impl BlockRange {
    /// The paragraph, or container, at `path`.
    pub fn paragraph(path: TreePath) -> Option<Self> {
        let last = paragraph_index(path.last()?)?;
        Some(BlockRange::Paragraphs { first: path, last })
    }

    /// The smallest block that the leaf at `path` is in. The only paragraph of a list item is
    /// the same as the item. A term is a part of its definition list.
    pub fn innermost(doc: &Document, path: &TreePath) -> Option<Self> {
        match path.last()? {
            PathSegment::ChecklistItem(_) => Self::item(path),
            PathSegment::DefinitionTerm { .. } => Self::paragraph(parent_path(path)),
            _ => Self::paragraph(path.clone())?.normalized(doc),
        }
    }

    /// The block that is meant if nothing but the cursor says which one. Like when moving or
    /// indenting it, the first paragraph of a list item stands for the entire item.
    pub fn at_cursor(doc: &Document, path: &TreePath) -> Option<Self> {
        match path.last()? {
            PathSegment::ListEntry { para: 0, .. } => Self::item(path),
            _ => Self::innermost(doc, path),
        }
    }

    /// The fewest neighbors that the leaves at `start` and `end` are both in.
    pub fn covering(doc: &Document, start: &TreePath, end: &TreePath) -> Option<Self> {
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        if start == end {
            return Self::innermost(doc, start);
        }
        let (a, b) = (start.segments(), end.segments());
        let shared = a.iter().zip(b).take_while(|(a, b)| a == b).count();
        let (Some(from), Some(to)) = (a.get(shared), b.get(shared)) else {
            // A checklist item, and one of those below it.
            return Self::item(start);
        };
        let container = TreePath(a[..shared].to_vec());
        let is_same_place = match (from, to) {
            (PathSegment::ListEntry { entry: a, .. }, PathSegment::ListEntry { entry: b, .. }) => {
                a == b
            }
            (
                PathSegment::DefinitionPara { item: a, .. },
                PathSegment::DefinitionPara { item: b, .. },
            ) => a == b,
            (PathSegment::DefinitionTerm { .. }, _) | (_, PathSegment::DefinitionTerm { .. }) => {
                false
            }
            _ => true,
        };
        if is_same_place && let Some(last) = paragraph_index(to) {
            return BlockRange::Paragraphs {
                first: container.child(from.clone()),
                last,
            }
            .normalized(doc);
        }
        match (item_index(from), item_index(to)) {
            (Some(first), Some(last)) => Some(BlockRange::Items {
                list: container,
                first,
                last,
            }),
            _ => Self::paragraph(container),
        }
    }

    /// The item that the last segment of `path` leads to.
    fn item(path: &TreePath) -> Option<Self> {
        let index = item_index(path.last()?)?;
        Some(BlockRange::Items {
            list: parent_path(path),
            first: index,
            last: index,
        })
    }

    /// All there is in a list item is the same as the item.
    fn normalized(self, doc: &Document) -> Option<Self> {
        if let BlockRange::Paragraphs { first, last } = &self
            && let Some(PathSegment::ListEntry { para: 0, .. }) = first.last()
            && siblings(doc, first)?.len() == last + 1
        {
            return Self::item(first);
        }
        Some(self)
    }

    /// The indices of the first and the last block.
    pub fn indices(&self) -> (usize, usize) {
        match self {
            BlockRange::Paragraphs { first, last } => {
                let first = first.last().and_then(paragraph_index);
                (first.unwrap_or(*last), *last)
            }
            BlockRange::Items { first, last, .. } => (*first, *last),
        }
    }

    /// The number of blocks.
    pub fn count(&self) -> usize {
        let (first, last) = self.indices();
        (last + 1).saturating_sub(first)
    }

    /// The path of the paragraph or container, if this is a single one.
    pub fn single_paragraph(&self) -> Option<&TreePath> {
        match self {
            BlockRange::Paragraphs { first, .. } if self.count() == 1 => Some(first),
            _ => None,
        }
    }

    /// Whether the leaf at `path` is in one of the blocks.
    pub fn contains(&self, path: &TreePath) -> bool {
        let (first, last) = self.indices();
        match self {
            BlockRange::Paragraphs { first: start, .. } => {
                let Some((own, parents)) = start.segments().split_last() else {
                    return false;
                };
                let Some(segment) = path.segments().get(parents.len()) else {
                    return false;
                };
                path.segments().starts_with(parents)
                    && paragraph_index(segment).is_some_and(|index| (first..=last).contains(&index))
                    && match (own, segment) {
                        (
                            PathSegment::ListEntry { entry: a, .. },
                            PathSegment::ListEntry { entry: b, .. },
                        ) => a == b,
                        (
                            PathSegment::DefinitionPara { item: a, .. },
                            PathSegment::DefinitionPara { item: b, .. },
                        ) => a == b,
                        _ => true,
                    }
            }
            BlockRange::Items { list, .. } => {
                path.segments().starts_with(list.segments())
                    && path
                        .segments()
                        .get(list.len())
                        .and_then(item_index)
                        .is_some_and(|index| (first..=last).contains(&index))
            }
        }
    }

    /// Whether all of the blocks exist.
    pub fn exists(&self, doc: &Document) -> bool {
        let (first, last) = self.indices();
        let count = match self {
            BlockRange::Paragraphs { first, .. } => siblings(doc, first).map(<[_]>::len),
            BlockRange::Items { list, .. } => item_count(doc, list),
        };
        first <= last && count.is_some_and(|count| last < count)
    }

    /// The block that these are in, or `None` if that is the document.
    pub fn parent(&self) -> Option<Self> {
        match self {
            BlockRange::Paragraphs { first, .. } => match first.last()? {
                PathSegment::Paragraph(_) => None,
                PathSegment::ListEntry { .. } => Self::item(first),
                _ => Self::paragraph(parent_path(first)),
            },
            BlockRange::Items { list, .. } => match list.last()? {
                PathSegment::ChecklistItem(_) => Self::item(list),
                _ => Self::paragraph(list.clone()),
            },
        }
    }

    /// The block in this one, or among these, that the leaf at `path` is in.
    pub fn child(&self, doc: &Document, path: &TreePath) -> Option<Self> {
        let mut child = None;
        let mut block = Self::innermost(doc, path);
        while let Some(current) = block {
            if current == *self {
                return child;
            }
            if self.count() > 1 && current.is_next_to(self) {
                return Some(current);
            }
            block = current.parent();
            child = Some(current);
        }
        None
    }

    fn is_next_to(&self, other: &Self) -> bool {
        match (self, other) {
            (BlockRange::Items { list: a, .. }, BlockRange::Items { list: b, .. }) => a == b,
            (BlockRange::Paragraphs { first: a, .. }, BlockRange::Paragraphs { .. }) => {
                other.with_index(paragraph_index_of(a)).as_ref() == Some(a)
            }
            _ => false,
        }
    }

    /// The path of the paragraph with this index in the same place.
    fn with_index(&self, index: usize) -> Option<TreePath> {
        let BlockRange::Paragraphs { first, .. } = self else {
            return None;
        };
        Some(container_child_path(first, index))
    }

    /// The block before or after these.
    pub fn sibling(&self, doc: &Document, forward: bool) -> Option<Self> {
        let (first, last) = self.indices();
        let index = if forward {
            last + 1
        } else {
            first.checked_sub(1)?
        };
        match self {
            BlockRange::Paragraphs { first, .. } => {
                let paragraph = siblings(doc, first)?.get(index)?;
                // Footnotes are out of reach.
                if paragraph.footnote_label().is_some() {
                    return None;
                }
                Self::paragraph(self.with_index(index)?)
            }
            BlockRange::Items { list, .. } => {
                (index < item_count(doc, list)?).then(|| BlockRange::Items {
                    list: list.clone(),
                    first: index,
                    last: index,
                })
            }
        }
    }

    /// The first and the last leaf.
    pub fn leaves(&self, doc: &Document) -> Option<(TreePath, TreePath)> {
        let mut leaves = tree_walk::leaf_paths(doc)
            .into_iter()
            .filter(|path| self.contains(path));
        let first = leaves.next()?;
        let last = leaves.next_back().unwrap_or_else(|| first.clone());
        Some((first, last))
    }

    /// Copies of the blocks. Items are in a list of their own.
    pub fn to_paragraphs(&self, doc: &Document) -> Option<Vec<Paragraph>> {
        if !self.exists(doc) {
            return None;
        }
        let (first, last) = self.indices();
        match self {
            BlockRange::Paragraphs { first: path, .. } => {
                Some(siblings(doc, path)?[first..=last].to_vec())
            }
            BlockRange::Items { list, .. } => {
                let copy = match node_at(doc, list)? {
                    NodeRef::Para(Paragraph::OrderedList { entries }) => {
                        new_list(true, entries[first..=last].to_vec())
                    }
                    NodeRef::Para(Paragraph::UnorderedList { entries }) => {
                        new_list(false, entries[first..=last].to_vec())
                    }
                    NodeRef::Para(Paragraph::Checklist { items }) => Paragraph::new_checklist()
                        .with_checklist_items(items[first..=last].to_vec()),
                    NodeRef::Check(item) => Paragraph::new_checklist()
                        .with_checklist_items(item.children[first..=last].to_vec()),
                    _ => return None,
                };
                Some(vec![copy])
            }
        }
    }
}

fn paragraph_index_of(path: &TreePath) -> usize {
    path.last().and_then(paragraph_index).unwrap_or(0)
}

// ---- Nesting ----------------------------------------------------------------------

/// Whether the blocks can be put into a new container of this kind. Checklist items hold
/// nothing but text and other checklist items, so everything else would be lost in there.
pub fn can_nest(doc: &Document, range: &BlockRange, kind: ContainerKind) -> bool {
    if !range.exists(doc) {
        return false;
    }
    match range {
        BlockRange::Paragraphs { first, last } => {
            kind != ContainerKind::Checklist
                || siblings(doc, first).is_some_and(|paragraphs| {
                    paragraphs[range.indices().0..=*last]
                        .iter()
                        .all(|paragraph| matches!(paragraph, Paragraph::Text { .. }))
                })
        }
        BlockRange::Items { list, .. } => {
            kind != ContainerKind::Checklist && matches!(node_at(doc, list), Some(NodeRef::Para(_)))
        }
    }
}

/// Put the blocks into a new container, right where they are. A new list has a single item
/// that holds all of them, but a checklist has one for each. Items stay items, so the list
/// they are in is split around them. Returns where the blocks are now. The leaves stay in
/// the same order.
pub fn nest(doc: &mut Document, range: &BlockRange, kind: ContainerKind) -> Option<BlockRange> {
    if !can_nest(doc, range, kind) {
        return None;
    }
    let (first, last) = range.indices();
    let (path, blocks) = match range {
        BlockRange::Paragraphs { first: path, .. } => {
            let (siblings, _) = siblings_mut(doc, path)?;
            let blocks: Vec<Paragraph> = siblings.drain(first..=last).collect();
            siblings.insert(first, Paragraph::new_text());
            (path.clone(), blocks)
        }
        BlockRange::Items { list, .. } => {
            let (path, items) = isolate_items(doc, list, first, last)?;
            (path, vec![items])
        }
    };
    let count = blocks.len();
    let (container, segment) = match kind {
        ContainerKind::Quote => (
            Paragraph::new_quote().with_children(blocks),
            PathSegment::QuoteChild(0),
        ),
        ContainerKind::Ordered | ContainerKind::Unordered => (
            new_list(kind == ContainerKind::Ordered, vec![blocks]),
            PathSegment::ListEntry { entry: 0, para: 0 },
        ),
        ContainerKind::Checklist => {
            let items = blocks
                .into_iter()
                .map(|text| ChecklistItem::new(false).with_content(text.content().to_vec()))
                .collect();
            let checklist = Paragraph::new_checklist().with_checklist_items(items);
            *siblings_mut(doc, &path)?.0.get_mut(first)? = checklist;
            return Some(BlockRange::Items {
                list: path,
                first: 0,
                last: count - 1,
            });
        }
    };
    let index = paragraph_index_of(&path);
    *siblings_mut(doc, &path)?.0.get_mut(index)? = container;
    let content = path.child(segment);
    match range {
        BlockRange::Paragraphs { .. } => BlockRange::Paragraphs {
            first: content,
            last: count - 1,
        }
        .normalized(doc),
        BlockRange::Items { .. } => Some(BlockRange::Items {
            list: content,
            first: 0,
            last: last - first,
        }),
    }
}

/// Split the list at `list` around these items. Returns the path and a copy of the new list
/// that has only them.
fn isolate_items(
    doc: &mut Document,
    list: &TreePath,
    first: usize,
    last: usize,
) -> Option<(TreePath, Paragraph)> {
    fn split<T>(items: &mut Vec<T>, first: usize, last: usize) -> [Vec<T>; 3] {
        let after = items.split_off(last + 1);
        let run = items.split_off(first);
        [std::mem::take(items), run, after]
    }
    let parts = match node_at_mut(doc, list)? {
        NodeMut::Para(Paragraph::OrderedList { entries }) => {
            split(entries, first, last).map(|part| new_list(true, part))
        }
        NodeMut::Para(Paragraph::UnorderedList { entries }) => {
            split(entries, first, last).map(|part| new_list(false, part))
        }
        NodeMut::Para(Paragraph::Checklist { items }) => split(items, first, last)
            .map(|part| Paragraph::new_checklist().with_checklist_items(part)),
        _ => return None,
    };
    let copy = parts[1].clone();
    let parts = parts.into_iter().filter(|part| match part {
        Paragraph::Checklist { items } => !items.is_empty(),
        part => !part.entries().is_empty(),
    });
    let base = container_splice(doc, list, parts.collect())?;
    let index = base + usize::from(first > 0);
    Some((container_child_path(list, index), copy))
}

/// Whether the blocks can leave the container they are in.
pub fn can_unnest(doc: &Document, range: &BlockRange) -> bool {
    range.exists(doc)
        && match range {
            BlockRange::Paragraphs { first, .. } => matches!(
                first.last(),
                Some(PathSegment::QuoteChild(_) | PathSegment::ListEntry { .. })
            ),
            BlockRange::Items { .. } => true,
        }
}

/// Take the blocks out of the container they are in, which is split around them. Items that
/// are not in another list or a quote become paragraphs. Returns whether that worked. The
/// leaves stay in the same order.
pub fn unnest(doc: &mut Document, range: &BlockRange) -> bool {
    if !can_unnest(doc, range) {
        return false;
    }
    // Some items may have left already if there is no place for another one.
    let before = doc.clone();
    let is_done = try_unnest(doc, range).is_some();
    if !is_done {
        *doc = before;
    }
    is_done
}

fn try_unnest(doc: &mut Document, range: &BlockRange) -> Option<()> {
    let (first, last) = range.indices();
    match range {
        BlockRange::Paragraphs { first: path, .. } => match path.last()? {
            PathSegment::QuoteChild(_) => {
                let quote = parent_path(path);
                cross_out_quote_run(doc, &quote, first, last, range.count(), true)?;
                Some(())
            }
            PathSegment::ListEntry { entry, .. } => {
                // The items of a nested list go to the one around it.
                if first == last
                    && let Some(count) = item_count(doc, path)
                {
                    return try_unnest(
                        doc,
                        &BlockRange::Items {
                            list: path.clone(),
                            first: 0,
                            last: count.checked_sub(1)?,
                        },
                    );
                }
                if first == 0 {
                    return try_unnest(doc, &BlockRange::item(path)?);
                }
                unnest_from_item(doc, &parent_path(path), *entry, first, last)
            }
            _ => None,
        },
        BlockRange::Items { list, .. } => {
            if let Some(PathSegment::QuoteChild(_)) = list.last() {
                let (list, _) = isolate_items(doc, list, first, last)?;
                return try_unnest(doc, &BlockRange::paragraph(list)?);
            }
            // The last one goes first, or else it would be put below those before it.
            for index in (first..=last).rev() {
                let path = item_path(doc, list, index)?;
                tree_edit::outdent_list_item(doc, &path)?;
            }
            Some(())
        }
    }
}

/// Put paragraphs that are not at the start of a list item below it. What follows them in
/// the item starts another one.
fn unnest_from_item(
    doc: &mut Document,
    list: &TreePath,
    entry: usize,
    first: usize,
    last: usize,
) -> Option<()> {
    let NodeMut::Para(node) = node_at_mut(doc, list)? else {
        return None;
    };
    let is_ordered = matches!(node, Paragraph::OrderedList { .. });
    let (Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries }) = node else {
        return None;
    };
    let mut after = entries.split_off(entry + 1);
    let mut before = std::mem::take(entries);
    let item = before.last_mut()?;
    let rest = item.split_off(last + 1);
    let run = item.split_off(first);
    if !rest.is_empty() {
        after.insert(0, rest);
    }
    let mut replacement = vec![new_list(is_ordered, before)];
    replacement.extend(run);
    if !after.is_empty() {
        replacement.push(new_list(is_ordered, after));
    }
    container_splice(doc, list, replacement)?;
    Some(())
}

// ---- Moving and deleting ----------------------------------------------------------

/// Move the blocks one step up or down, past their neighbor or out of the container. Returns
/// where they are now, or `None` if there is no way to go. There must be no footnotes.
pub fn move_range(doc: &mut Document, range: &BlockRange, up: bool) -> Option<BlockRange> {
    let (first, last) = range.indices();
    let container = match range {
        BlockRange::Paragraphs { first: path, .. } => match path.last()? {
            PathSegment::Paragraph(_) | PathSegment::QuoteChild(_) => parent_path(path),
            _ => {
                if !rotate_run(siblings_mut(doc, path)?.0, first, last, up) {
                    return None;
                }
                let first = if up { first - 1 } else { first + 1 };
                return Some(BlockRange::Paragraphs {
                    first: range.with_index(first)?,
                    last: if up { last - 1 } else { last + 1 },
                });
            }
        },
        BlockRange::Items { list, .. } => list.clone(),
    };
    let (container, first, last) = tree_edit::move_block_range(doc, &container, first, last, up)?;
    if container.is_empty() {
        return Some(BlockRange::Paragraphs {
            first: TreePath::root(first),
            last,
        });
    }
    match node_at(doc, &container)? {
        NodeRef::Para(Paragraph::Quote { .. } | Paragraph::Alert { .. }) => {
            Some(BlockRange::Paragraphs {
                first: container.child(PathSegment::QuoteChild(first)),
                last,
            })
        }
        _ => Some(BlockRange::Items {
            list: container,
            first,
            last,
        }),
    }
}

/// Remove the blocks, and each container that has nothing left in it.
pub fn delete(doc: &mut Document, range: &BlockRange) -> bool {
    if !range.exists(doc) {
        return false;
    }
    let (first, last) = range.indices();
    match range {
        BlockRange::Paragraphs { .. } => {
            for index in (first..=last).rev() {
                if let Some(path) = range.with_index(index) {
                    tree_edit::remove_node_at(doc, &path);
                }
            }
        }
        BlockRange::Items { list, .. } => {
            match node_at_mut(doc, list) {
                Some(NodeMut::Para(
                    Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries },
                )) => {
                    entries.drain(first..=last);
                }
                Some(NodeMut::Para(Paragraph::Checklist { items })) => {
                    items.drain(first..=last);
                }
                Some(NodeMut::Check(item)) => {
                    item.children.drain(first..=last);
                    return true;
                }
                _ => return false,
            }
            if item_count(doc, list) == Some(0) {
                tree_edit::remove_node_at(doc, list);
            }
        }
    }
    true
}

// ---- Converting containers --------------------------------------------------------

/// Whether the container at `path` can be turned into one of another kind without losing
/// anything but the kind itself: checklist items hold only text and other items.
pub fn can_convert(doc: &Document, path: &TreePath, kind: ContainerKind) -> bool {
    fn is_checklist_item(entry: &[Paragraph]) -> bool {
        let Some((Paragraph::Text { .. }, rest)) = entry.split_first() else {
            return false;
        };
        rest.iter().all(|paragraph| match paragraph {
            Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                entries.iter().all(|entry| is_checklist_item(entry))
            }
            Paragraph::Checklist { .. } => true,
            _ => false,
        })
    }
    let Some(NodeRef::Para(container)) = node_at(doc, path) else {
        return false;
    };
    if tree_edit::container_kind_of(container) == Some(kind) {
        return false;
    }
    let is_checklist = kind == ContainerKind::Checklist;
    match container {
        Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
            !is_checklist
                || children
                    .iter()
                    .all(|child| matches!(child, Paragraph::Text { .. }))
        }
        Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
            !is_checklist || entries.iter().all(|entry| is_checklist_item(entry))
        }
        Paragraph::Checklist { .. } => true,
        _ => false,
    }
}

/// Whether [`tree_edit::dissolve_container`] works for the paragraph at `path`.
pub fn can_dissolve(doc: &Document, path: &TreePath) -> bool {
    matches!(
        node_at(doc, path),
        Some(NodeRef::Para(
            Paragraph::Quote { .. }
                | Paragraph::Alert { .. }
                | Paragraph::OrderedList { .. }
                | Paragraph::UnorderedList { .. }
                | Paragraph::Checklist { .. }
                | Paragraph::DefinitionList { .. }
        ))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Editor;
    use crate::markdown_converter::{document_to_markdown, markdown_to_document};
    use crate::tree_path::DocumentPosition;

    const KINDS: [ContainerKind; 4] = [
        ContainerKind::Quote,
        ContainerKind::Ordered,
        ContainerKind::Unordered,
        ContainerKind::Checklist,
    ];

    /// An editor with the cursor at the start of the leaf with this text.
    fn editor(markdown: &str, text: &str) -> Editor {
        let mut editor = Editor::new();
        editor.set_document(markdown_to_document(markdown));
        editor.set_cursor(DocumentPosition::at(leaf(&editor, text), 0));
        editor
    }

    fn leaf(editor: &Editor, text: &str) -> TreePath {
        let doc = editor.document();
        tree_walk::leaf_paths(doc)
            .into_iter()
            .find(|path| tree_walk::leaf_plain_text(doc, path) == text)
            .unwrap_or_else(|| panic!("no {text}"))
    }

    fn md(editor: &Editor) -> String {
        let markdown = document_to_markdown(editor.document());
        let lines: Vec<&str> = markdown.lines().map(str::trim_end).collect();
        lines.join("\n").trim_end().to_string()
    }

    fn texts(editor: &Editor) -> Vec<String> {
        let doc = editor.document();
        let paths = tree_walk::leaf_paths(doc);
        let texts = paths.iter().map(|p| tree_walk::leaf_plain_text(doc, p));
        texts.collect()
    }

    fn select_up(editor: &mut Editor, times: usize) {
        for _ in 0..times {
            assert!(editor.select_parent_block());
        }
    }

    #[test]
    fn selecting_walks_up_and_down_the_tree() {
        let mut editor = editor("> - a\n> - b\n>\n>   more\n>\n> tail\n\nend", "b");
        let mut ranges = Vec::new();
        while editor.select_parent_block() {
            ranges.push(editor.selected_blocks().unwrap());
        }
        // Text, item, list, and quote.
        assert_eq!(ranges.len(), 4, "{ranges:?}");
        assert_eq!(editor.get_selection_text(), "a\n\nb\n\nmore\n\ntail");
        assert_eq!(editor.cursor().path, leaf(&editor, "b"), "it stays there");
        ranges.pop();
        while let Some(range) = ranges.pop() {
            assert!(editor.select_child_block());
            assert_eq!(editor.selected_blocks(), Some(range));
        }
        assert!(editor.select_child_block());
        assert_eq!(editor.selection(), None);
        assert!(!editor.select_child_block());
    }

    #[test]
    fn a_quote_is_not_the_same_as_its_only_paragraph() {
        let mut editor = editor("> a", "a");
        select_up(&mut editor, 1);
        assert_eq!(editor.selected_container(), None);
        select_up(&mut editor, 1);
        assert_eq!(editor.selected_container(), Some(TreePath::root(0)));
        assert_eq!(editor.get_selection_text(), "a");
        assert!(!editor.select_parent_block());
    }

    #[test]
    fn moving_the_cursor_or_selecting_text_ends_it() {
        let mut editor = editor("> a\n>\n> b", "a");
        select_up(&mut editor, 2);
        editor.move_cursor_right();
        assert_eq!(editor.selected_blocks(), None);
        select_up(&mut editor, 2);
        editor.extend_selection_to(DocumentPosition::at(leaf(&editor, "a"), 1));
        assert_eq!(editor.selected_blocks(), None);
    }

    #[test]
    fn selecting_around_selected_text() {
        let mut editor = editor("- a\n- b\n- c\n- d", "b");
        editor.extend_selection_to(DocumentPosition::at(leaf(&editor, "c"), 1));
        select_up(&mut editor, 1);
        assert_eq!(editor.selected_blocks().unwrap().indices(), (1, 2));
        select_up(&mut editor, 1);
        assert_eq!(editor.selected_container(), Some(TreePath::root(0)));
        // Down again to the item with the cursor.
        assert!(editor.select_child_block());
        assert_eq!(editor.selected_blocks().unwrap().indices(), (2, 2));
    }

    #[test]
    fn siblings_are_in_the_same_container() {
        let mut editor = editor("x\n\n> a\n>\n> - b\n> - c\n\ny", "a");
        select_up(&mut editor, 1);
        assert!(!editor.select_sibling_block(false));
        assert!(editor.select_sibling_block(true));
        assert_eq!(editor.get_selection_text(), "b\n\nc");
        assert!(!editor.select_sibling_block(true));
        select_up(&mut editor, 1);
        assert!(editor.select_sibling_block(true));
        assert_eq!(editor.get_selection_text(), "y");
        assert_eq!(editor.cursor().path, leaf(&editor, "y"));
    }

    #[test]
    fn moving_by_paragraph() {
        let mut editor = editor("one\n\n- two\n- three", "one");
        editor.move_paragraph_down();
        editor.move_paragraph_down();
        assert_eq!(editor.cursor().path, leaf(&editor, "three"));
        editor.move_paragraph_down();
        assert_eq!(editor.cursor().offset, 5, "the end of the last one");
        editor.move_paragraph_up();
        assert_eq!(editor.cursor().offset, 0, "the start of the same one");
        assert_eq!(editor.cursor().path, leaf(&editor, "three"));
        editor.move_paragraph_up_extend();
        assert_eq!(editor.get_selection_text(), "two");
        editor.move_paragraph_up();
        editor.move_paragraph_up();
        assert_eq!(editor.cursor(), DocumentPosition::start());
    }

    #[test]
    fn nesting_only_what_is_meant() {
        let cases = [
            ("- a\n- b\n- c", "b", "- a\n\n> - b\n\n- c"),
            (
                "- a\n- b\n\n  more\n- c",
                "more",
                "- a\n- b\n\n  > more\n- c",
            ),
            ("> a\n>\n> b", "b", "> a\n>\n> > b"),
            ("a\n\n## b", "b", "a\n\n> ## b"),
            ("- [ ] a\n- [x] b", "b", "- [ ] a\n\n> - [x] b"),
        ];
        for (before, text, after) in cases {
            let mut editor = editor(before, text);
            let before = md(&editor);
            assert!(editor.nest(ContainerKind::Quote));
            assert_eq!(md(&editor), after);
            assert_eq!(editor.cursor().path, leaf(&editor, text));
            assert_eq!(editor.selection(), None);
            editor.undo();
            assert_eq!(md(&editor), before);
        }
    }

    #[test]
    fn nesting_selected_text_takes_the_blocks_it_is_in() {
        let mut editor = editor("- a\n- b\n- c\n- d", "b");
        editor.extend_selection_to(DocumentPosition::at(leaf(&editor, "c"), 1));
        assert!(editor.nest(ContainerKind::Quote));
        assert_eq!(md(&editor), "- a\n\n> - b\n> - c\n\n- d");
        assert_eq!(editor.get_selection_text(), "b\n\nc");
    }

    #[test]
    fn nothing_is_lost_in_a_checklist() {
        for (markdown, text) in [
            ("# a", "a"),
            ("```\na\n```", "a"),
            ("- [x] a\n- [ ] b", "a"),
            ("- a", "a"),
            ("a\n\n> b", "b"),
        ] {
            let mut editor = editor(markdown, text);
            if text == "b" {
                select_up(&mut editor, 2);
            }
            assert!(!editor.can_nest(ContainerKind::Checklist), "{markdown}");
            assert!(!editor.nest(ContainerKind::Checklist), "{markdown}");
        }
        let table = markdown_to_document("| a |\n|---|\n| b |");
        let range = BlockRange::paragraph(TreePath::root(0)).unwrap();
        assert!(!can_nest(&table, &range, ContainerKind::Checklist));
        assert!(can_nest(&table, &range, ContainerKind::Quote));

        let mut editor = editor("a\n\nb", "a");
        editor.select_all();
        assert!(editor.nest(ContainerKind::Checklist));
        assert_eq!(md(&editor), "- [ ] a\n- [ ] b");
    }

    #[test]
    fn unnesting_the_selected_blocks() {
        let cases = [
            // The quote in the item, not the paragraph.
            ("- a\n\n  > b\n- c", "b", 2, "- a\n\n> b\n\n- c"),
            ("> a\n>\n> - b\n> - c", "b", 2, "> a\n\n- b\n- c"),
            ("- a\n  - b\n  - c\n- d", "b", 2, "- a\n- b\n- c\n- d"),
            ("> - a\n> - b\n> - c", "b", 1, "> - a\n\n- b\n\n> - c"),
            ("- a\n- b", "a", 1, "a\n\n- b"),
        ];
        for (before, text, levels, after) in cases {
            let mut editor = editor(before, text);
            select_up(&mut editor, levels);
            assert!(editor.can_outdent());
            let selected = editor.get_selection_text();
            editor.outdent().unwrap();
            assert_eq!(md(&editor), md(&self::editor(after, text)), "{before}");
            assert_eq!(editor.get_selection_text(), selected);
            assert!(editor.selected_blocks().is_some());
        }
        let mut editor = editor("> a", "a");
        select_up(&mut editor, 2);
        assert!(!editor.can_outdent(), "the quote is in no container");
    }

    #[test]
    fn unnesting_undoes_nesting() {
        for (markdown, text) in [
            ("- a\n- b\n- c", "b"),
            ("a\n\nb", "b"),
            ("> a\n>\n> b", "a"),
        ] {
            for kind in KINDS {
                let mut editor = editor(markdown, text);
                select_up(&mut editor, 1);
                if !editor.nest(kind) {
                    continue;
                }
                editor.outdent().unwrap();
                let texts = texts(&editor);
                assert_eq!(texts, self::texts(&self::editor(markdown, text)));
                let depth = leaf(&editor, text).len();
                let before = self::editor(markdown, text);
                assert_eq!(depth, leaf(&before, text).len(), "{markdown} {kind:?}");
            }
        }
    }

    #[test]
    fn items_of_a_nested_list_stay_above_what_follows() {
        let cases = [
            ("- a\n  - b\n  - c\n\n  d\n- e", "b"),
            ("- a\n  - [x] b\n- c", "b"),
            ("- a\n  - [x] b\n\n  c\n- d", "b"),
            ("- a\n  1. b\n     - [x] c\n     - [ ] d\n  2. e", "c"),
        ];
        for (markdown, text) in cases {
            let mut editor = editor(markdown, text);
            let before = texts(&editor);
            let old = editor.cursor().path.len();
            editor.outdent().unwrap();
            assert_eq!(texts(&editor), before, "{markdown}");
            assert_eq!(editor.cursor().path, leaf(&editor, text), "{markdown}");
            assert!(editor.cursor().path.len() < old, "{markdown}");
        }
    }

    #[test]
    fn text_across_containers_can_not_leave_them() {
        let mut editor = editor("> a\n\n> b", "a");
        assert!(editor.can_outdent());
        editor.extend_selection_to(DocumentPosition::at(leaf(&editor, "b"), 1));
        assert!(!editor.can_outdent());
    }

    #[test]
    fn converting_and_dissolving_the_selected_container() {
        let mut editor = editor("> a\n>\n> b", "b");
        select_up(&mut editor, 2);
        assert!(!editor.can_convert_selected_container(ContainerKind::Quote));
        assert!(editor.convert_selected_container(ContainerKind::Unordered));
        assert_eq!(md(&editor), "- a\n- b");
        assert!(editor.selected_container().is_some());
        assert!(editor.convert_selected_container(ContainerKind::Checklist));
        assert_eq!(md(&editor), "- [ ] a\n- [ ] b");
        assert!(editor.dissolve_selected_container());
        assert_eq!(md(&editor), "a\n\nb");
        assert_eq!(editor.cursor().path, leaf(&editor, "b"));
        assert_eq!(editor.selected_blocks().unwrap().count(), 2);
    }

    #[test]
    fn a_converted_list_joins_the_one_next_to_it() {
        let mut editor = editor("- a\n\n> b\n\n- c", "b");
        select_up(&mut editor, 2);
        assert!(editor.convert_selected_container(ContainerKind::Unordered));
        assert_eq!(editor.document().paragraphs.len(), 1);
        assert_eq!(editor.get_selection_text(), "b");
        assert_eq!(editor.selected_blocks().unwrap().indices(), (1, 1));
    }

    #[test]
    fn converting_to_a_checklist_keeps_everything() {
        for markdown in [
            "> # a",
            "> - a",
            "> a\n>\n> ```\n> b\n> ```",
            "- a\n\n  > b",
        ] {
            let mut editor = editor(markdown, "a");
            while editor.select_parent_block() {}
            assert!(!editor.convert_selected_container(ContainerKind::Checklist));
        }
        let mut editor = editor("- a\n  - b", "a");
        while editor.select_parent_block() {}
        assert!(editor.convert_selected_container(ContainerKind::Checklist));
        assert_eq!(texts(&editor), ["a", "b"]);
    }

    #[test]
    fn alerts_are_about_the_selected_blocks() {
        let note = || tdoc::AlertKind::from_name("Note");
        // The outer quote, not the one the cursor is in.
        let mut editor = editor("> > a\n>\n> b", "a");
        select_up(&mut editor, 3);
        editor.set_alert(note()).unwrap();
        assert_eq!(md(&editor), "> [!NOTE]\n> > a\n>\n> b");
        assert!(editor.cursor_alert().is_some());
        editor.set_alert(None).unwrap();
        assert_eq!(md(&editor), "> > a\n>\n> b");

        let mut editor = self::editor("- a\n- b", "a");
        select_up(&mut editor, 2);
        editor.set_alert(note()).unwrap();
        assert_eq!(md(&editor), "> [!NOTE]\n> - a\n> - b");
        let mut editor = self::editor("- a\n- b", "a");
        select_up(&mut editor, 1);
        editor.set_alert(note()).unwrap();
        assert_eq!(md(&editor), "> [!NOTE]\n> - a\n\n- b");
    }

    #[test]
    fn moving_the_selected_blocks() {
        let mut editor = editor("x\n\n> a\n>\n> b\n\ny", "b");
        select_up(&mut editor, 2);
        assert!(editor.move_blocks_up().unwrap());
        assert_eq!(md(&editor), "> a\n>\n> b\n\nx\n\ny");
        assert_eq!(editor.selected_container(), Some(TreePath::root(0)));
        assert_eq!(editor.cursor().path, leaf(&editor, "b"));
        assert!(!editor.move_blocks_up().unwrap());
        assert!(editor.move_blocks_down().unwrap());
        assert!(editor.move_blocks_down().unwrap());
        assert_eq!(md(&editor), "x\n\ny\n\n> a\n>\n> b");
        assert_eq!(editor.get_selection_text(), "a\n\nb");
    }

    #[test]
    fn moving_a_paragraph_within_an_item() {
        let mut editor = editor("- a\n\n  b\n\n  c", "c");
        select_up(&mut editor, 1);
        assert!(editor.move_blocks_up().unwrap());
        assert_eq!(texts(&editor), ["a", "c", "b"]);
        assert_eq!(editor.get_selection_text(), "c");
        assert_eq!(editor.cursor().path, leaf(&editor, "c"));
    }

    #[test]
    fn the_selected_blocks_stay_above_the_footnotes() {
        let mut editor = editor("> a[^1]\n\nb\n\n[^1]: note", "b");
        select_up(&mut editor, 1);
        assert!(!editor.select_sibling_block(true));
        assert!(!editor.move_blocks_down().unwrap());
        assert!(editor.select_sibling_block(false));
        select_up(&mut editor, 0);
        let copy = editor.get_selection_document().unwrap();
        assert!(matches!(copy.paragraphs[0], Paragraph::Quote { .. }));
        assert_eq!(copy.paragraphs.len(), 2, "the footnote comes along");
    }

    #[test]
    fn copying_and_deleting_the_selected_blocks() {
        let mut editor = editor("x\n\n> a\n>\n> b\n\ny", "a");
        select_up(&mut editor, 2);
        let copy = editor.get_selection_document().unwrap();
        assert_eq!(document_to_markdown(&copy).trim_end(), "> a\n> \n> b");
        editor.delete_backward().unwrap();
        assert_eq!(md(&editor), "x\n\ny");
        assert_eq!(editor.cursor().path, leaf(&editor, "y"));

        let mut editor = self::editor("- a\n- b\n  - c\n- d", "b");
        select_up(&mut editor, 2);
        let copy = editor.get_selection_document().unwrap();
        assert!(matches!(
            copy.paragraphs[..],
            [Paragraph::UnorderedList { .. }]
        ));
        editor.delete_forward().unwrap();
        assert_eq!(texts(&editor), ["a", "d"]);
    }

    #[test]
    fn deleting_everything_leaves_a_paragraph() {
        for markdown in ["> - a", "- [ ] a", "a"] {
            let mut editor = editor(markdown, "a");
            select_up(&mut editor, 1);
            editor.delete_backward().unwrap();
            assert_eq!(texts(&editor), [""], "{markdown}");
            editor.insert_text("new").unwrap();
            assert_eq!(texts(&editor), ["new"], "{markdown}");
        }
    }

    /// Nothing in the tree is empty that shouldn't be.
    fn assert_sound(paragraphs: &[Paragraph], context: &str) {
        assert!(!paragraphs.is_empty(), "{context}");
        for paragraph in paragraphs {
            match paragraph {
                Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
                    assert_sound(children, context)
                }
                Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                    assert!(!entries.is_empty(), "{context}");
                    entries.iter().for_each(|e| assert_sound(e, context));
                }
                Paragraph::Checklist { items } => assert!(!items.is_empty(), "{context}"),
                _ => {}
            }
        }
    }

    #[test]
    fn every_block_survives_every_action() {
        type Action = (&'static str, fn(&mut Editor) -> bool);
        let actions: [Action; 14] = [
            ("quote", |e| e.nest(ContainerKind::Quote)),
            ("ordered", |e| e.nest(ContainerKind::Ordered)),
            ("unordered", |e| e.nest(ContainerKind::Unordered)),
            ("checklist", |e| e.nest(ContainerKind::Checklist)),
            ("to quote", |e| {
                e.convert_selected_container(ContainerKind::Quote)
            }),
            ("to ordered", |e| {
                e.convert_selected_container(ContainerKind::Ordered)
            }),
            ("to unordered", |e| {
                e.convert_selected_container(ContainerKind::Unordered)
            }),
            ("to checklist", |e| {
                e.convert_selected_container(ContainerKind::Checklist)
            }),
            ("dissolve", Editor::dissolve_selected_container),
            ("unnest", |e| {
                let can = e.can_outdent();
                e.outdent().unwrap();
                can
            }),
            ("up", |e| e.move_blocks_up().unwrap()),
            ("down", |e| e.move_blocks_down().unwrap()),
            ("indent", |e| {
                let before = e.document().clone();
                e.indent().unwrap();
                *e.document() != before
            }),
            ("delete", Editor::delete_selected_blocks),
        ];
        let documents = [
            "a\n\n> b\n>\n> - c\n>   - d\n>   - e\n>\n>   f\n> - g\n>\n> h\n\n- i\n- j\n\nk",
            "- a\n\n  > b\n  >\n  > c\n\n  d\n- e\n  1. f\n  2. g\n     - h\n- i",
            "- [ ] a\n  - [x] b\n  - [ ] c\n- [x] d\n\n> - [ ] e\n> - [ ] f",
            "Term\n: a\n\n  - b\n  - c\n\n  > d\n\n- e\n  - [ ] f\n  - [x] g\n\n  h",
            "> [!NOTE]\n> a\n>\n> > b\n> >\n> > # c\n\n| t |\n|---|\n| u |\n\n---\n\nd[^1]\n\n[^1]: n",
        ];
        for document in documents {
            let mut fresh = Editor::new();
            fresh.set_document(markdown_to_document(document));
            let all = texts(&fresh);
            for path in tree_walk::leaf_paths(fresh.document()) {
                for levels in 0.. {
                    fresh.set_cursor(DocumentPosition::at(path.clone(), 0));
                    if !(0..levels).all(|_| fresh.select_parent_block()) {
                        break;
                    }
                    let range = fresh.selected_blocks();
                    for (name, action) in &actions {
                        let context = format!("{name} {range:?} of {path:?} in\n{document}");
                        let mut editor = Editor::new();
                        editor.set_document(markdown_to_document(document));
                        editor.set_cursor(DocumentPosition::at(path.clone(), 0));
                        (0..levels).for_each(|_| assert!(editor.select_parent_block()));
                        let before = editor.document().clone();
                        let selected = editor.get_selection_text();
                        let changed = action(&mut editor);
                        assert_eq!(changed, *editor.document() != before, "{context}");
                        assert_sound(&editor.document().paragraphs, &context);
                        let leaves = tree_walk::leaf_paths(editor.document());
                        assert!(leaves.contains(&editor.cursor().path), "{context}");
                        let (mut old, mut new) = (all.clone(), texts(&editor));
                        if *name == "delete" {
                            if changed {
                                assert!(new.len() < old.len(), "{context}");
                            }
                        } else {
                            let doc = editor.document();
                            let text = tree_walk::leaf_plain_text(doc, &editor.cursor().path);
                            let own = tree_walk::leaf_plain_text(&before, &path);
                            assert_eq!(text, own, "{context}");
                            if !matches!(*name, "up" | "down") {
                                assert_eq!(old, new, "{context}");
                            }
                            old.sort();
                            new.sort();
                            assert_eq!(old, new, "{context}");
                            if levels > 0 {
                                // What is below a nested list goes with its last item.
                                let text = editor.get_selection_text();
                                assert!(text.starts_with(&selected), "{context}");
                                assert!(editor.selected_blocks().is_some(), "{context}");
                            }
                        }
                        editor.undo();
                        assert_eq!(*editor.document(), before, "{context}");
                    }
                }
            }
        }
    }
}
