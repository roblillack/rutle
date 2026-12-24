//! Blocks that must not be edited, see [`Paragraph::is_locked`].

use tdoc::{ChecklistItem, InlineStyle, Paragraph, SourceFormat, Span};

/// Whether the span is what a locked block consists of.
pub(crate) fn is_locked(span: &Span) -> bool {
    span.style == InlineStyle::None
        && !span.children.is_empty()
        && span.raw_source(SourceFormat::Html).is_some()
}

fn has_lock(spans: &[Span]) -> bool {
    spans
        .iter()
        .any(|span| is_locked(span) || has_lock(&span.children))
}

/// Whether all locked blocks are still paragraphs of their own.
pub(crate) fn are_intact(paragraphs: &[Paragraph]) -> bool {
    fn has_lock_in_items(items: &[ChecklistItem]) -> bool {
        items
            .iter()
            .any(|item| has_lock(&item.content) || has_lock_in_items(&item.children))
    }
    paragraphs.iter().all(|paragraph| match paragraph {
        Paragraph::Checklist { items } => !has_lock_in_items(items),
        Paragraph::Table { rows } => !rows
            .iter()
            .flat_map(|row| &row.cells)
            .any(|cell| has_lock(&cell.content)),
        Paragraph::DefinitionList { items } => items.iter().all(|item| {
            !item.terms.iter().any(|term| has_lock(term)) && are_intact(&item.definition)
        }),
        Paragraph::HorizontalRule => true,
        leaf if leaf.is_leaf() => leaf.is_locked() || !has_lock(leaf.content()),
        container => {
            are_intact(container.children())
                && container.entries().iter().all(|entry| are_intact(entry))
        }
    })
}
