//! Footnotes, and the references to them.
//!
//! A footnote is a [`Paragraph::Footnote`] with a label, and spans with the style
//! [`InlineStyle::Footnote`] refer to it. In an [`Editor`](crate::Editor), all footnotes
//! are at the end of the document, whatever they were in before. They have no leaves, so
//! the caret can't get there. With [`Theme::footnote_color`](crate::Theme::footnote_color)
//! set, they are shown below the text. A frontend shows and changes them with
//! the functions in here. The references are units: they are shown as [`SHOWN`], and the
//! caret steps over them.

use std::collections::{HashMap, HashSet};

use tdoc::Document;
use tdoc::inline::{InlineStyle, Span};
use tdoc::paragraph::{ChecklistItem, Paragraph};

/// The text of a reference to a footnote. Its number is shown instead if the footnotes are
/// shown, see [`Theme::footnote_color`](crate::Theme::footnote_color).
pub const SHOWN: &str = "[^]";

/// What tells footnotes apart: neither case nor the amount of whitespace matters in a
/// label.
pub fn key(label: &str) -> String {
    let words: Vec<_> = label.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

fn is_footnote(paragraph: &Paragraph) -> bool {
    matches!(paragraph, Paragraph::Footnote { .. })
}

/// Moves all footnotes to the end, in the order of the document. What contained nothing
/// else gets an empty paragraph.
pub fn gather(paragraphs: &mut Vec<Paragraph>) {
    fn take(paragraphs: &mut Vec<Paragraph>, footnotes: &mut Vec<Paragraph>) {
        let was_empty = paragraphs.is_empty();
        for mut paragraph in std::mem::take(paragraphs) {
            if is_footnote(&paragraph) {
                let index = footnotes.len();
                footnotes.push(Paragraph::new_text());
                take(paragraph.children_mut(), footnotes);
                footnotes[index] = paragraph;
                continue;
            }
            match &mut paragraph {
                Paragraph::Quote { children } | Paragraph::Alert { children, .. } => {
                    take(children, footnotes);
                }
                Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                    entries.iter_mut().for_each(|entry| take(entry, footnotes));
                }
                Paragraph::DefinitionList { items } => {
                    for item in items {
                        take(&mut item.definition, footnotes);
                    }
                }
                _ => {}
            }
            paragraphs.push(paragraph);
        }
        if paragraphs.is_empty() && !was_empty {
            paragraphs.push(Paragraph::new_text());
        }
    }

    let mut footnotes = Vec::new();
    take(paragraphs, &mut footnotes);
    paragraphs.append(&mut footnotes);
}

/// Restores the order after an edit of a document whose footnotes were at the end.
pub(crate) fn settle(paragraphs: &mut Vec<Paragraph>) {
    if !paragraphs.is_sorted_by_key(is_footnote) {
        paragraphs.sort_by_key(is_footnote);
    }
    if paragraphs.first().is_some_and(is_footnote) {
        paragraphs.insert(0, Paragraph::new_text());
    }
}

/// Removes the footnotes from the end of the document.
pub(crate) fn split_off(document: &mut Document) -> Vec<Paragraph> {
    let count = all(document).len();
    let start = document.paragraphs.len() - count;
    document.paragraphs.split_off(start)
}

/// The footnotes of a document that is being edited.
pub fn all(document: &Document) -> &[Paragraph] {
    let footnotes = document.paragraphs.iter().rev();
    let count = footnotes
        .take_while(|paragraph| is_footnote(paragraph))
        .count();
    &document.paragraphs[document.paragraphs.len() - count..]
}

/// The content of the footnote with this label.
pub fn content<'a>(document: &'a Document, label: &str) -> Option<&'a [Paragraph]> {
    let key = key(label);
    let mut footnotes = all(document).iter();
    let footnote =
        footnotes.find(|footnote| footnote.footnote_label().map(self::key) == Some(key.clone()))?;
    Some(footnote.children())
}

/// Changes the content of the footnote with this label, or adds it to the document.
/// Follow up with [`Editor::after_external_change`](crate::Editor::after_external_change).
pub fn set_content(document: &mut Document, label: &str, content: Vec<Paragraph>) {
    let key = key(label);
    let start = document.paragraphs.len() - all(document).len();
    let mut footnotes = document.paragraphs[start..].iter_mut();
    let is_same =
        |footnote: &&mut Paragraph| footnote.footnote_label().map(self::key) == Some(key.clone());
    match footnotes.find(is_same) {
        Some(footnote) => *footnote.children_mut() = content,
        None => {
            let footnote = Paragraph::new_footnote(label).with_children(content);
            document.paragraphs.push(footnote);
        }
    }
}

/// All footnotes in the order in which the text, and then other footnotes, refer to them.
/// Those that nothing refers to are last.
pub fn in_order(document: &Document) -> Vec<&Paragraph> {
    let mut rest: Vec<&Paragraph> = all(document).iter().collect();
    let text = &document.paragraphs[..document.paragraphs.len() - rest.len()];
    let mut references = references(text);
    let mut ordered: Vec<&Paragraph> = Vec::new();
    let mut index = 0;
    while let Some(key) = references.get(index).map(|label| key(label)) {
        let is_same =
            |footnote: &&Paragraph| footnote.footnote_label().map(self::key) == Some(key.clone());
        if let Some(found) = rest.iter().position(is_same) {
            let footnote = rest.remove(found);
            references.extend(self::references(footnote.children()));
            ordered.push(footnote);
        }
        index += 1;
    }
    ordered.append(&mut rest);
    ordered
}

/// The smallest number that is higher than those of all other footnotes.
pub fn next_label(document: &Document) -> String {
    let references = references(&document.paragraphs);
    let labels = all(document).iter().filter_map(Paragraph::footnote_label);
    let labels = labels.chain(references.iter().map(String::as_str));
    let highest = labels
        .filter_map(|label| label.trim().parse::<u32>().ok())
        .max();
    (u64::from(highest.unwrap_or(0)) + 1).to_string()
}

/// The label of the footnote that the span refers to, if it does.
pub(crate) fn reference(span: &Span) -> Option<&str> {
    (span.style == InlineStyle::Footnote).then_some(&span.text)
}

/// The labels in all references to footnotes, in the order of the document.
pub fn references(paragraphs: &[Paragraph]) -> Vec<String> {
    let mut labels = Vec::new();
    visit(paragraphs, &mut |span| {
        labels.extend(reference(span).map(str::to_string));
    });
    labels
}

/// The [`key`]s of all footnotes that the text does not refer to, neither directly nor
/// in another footnote it refers to.
pub fn unused(document: &Document) -> HashSet<String> {
    let footnotes = all(document);
    let mut unused: HashSet<String> = footnotes
        .iter()
        .filter_map(|footnote| footnote.footnote_label().map(key))
        .collect();
    if unused.is_empty() {
        return unused;
    }
    let text = &document.paragraphs[..document.paragraphs.len() - footnotes.len()];
    let mut references = self::references(text);
    while let Some(label) = references.pop() {
        if unused.remove(&key(&label)) {
            let content = content(document, &label).unwrap_or_default();
            references.extend(self::references(content));
        }
    }
    unused
}

/// Moves the footnotes of `fragment` to `document`, which it is going to be inserted
/// into. Those with the label of another footnote get a new one.
pub(crate) fn adopt(document: &mut Document, fragment: &mut Document) {
    gather(&mut fragment.paragraphs);
    let mut footnotes = split_off(fragment);
    for index in 0..footnotes.len() {
        let label = footnotes[index]
            .footnote_label()
            .unwrap_or_default()
            .to_string();
        match content(document, &label) {
            Some(content) if content == footnotes[index].children() => continue,
            None => {
                let content = footnotes[index].children().to_vec();
                set_content(document, &label, content);
            }
            Some(_) => {
                let mut both = document.clone();
                both.paragraphs.extend(footnotes.iter().cloned());
                let new = next_label(&both);
                let labels = HashMap::from([(key(&label), new.clone())]);
                relabel(&mut fragment.paragraphs, &labels);
                relabel(&mut footnotes, &labels);
                let content = footnotes[index].children().to_vec();
                set_content(document, &new, content);
            }
        }
    }
}

/// Gives footnotes other labels, also in the references to them. `labels` has the new ones
/// by the [`key`]s of the old ones.
pub fn relabel(paragraphs: &mut [Paragraph], labels: &HashMap<String, String>) {
    for paragraph in paragraphs.iter_mut() {
        if let Paragraph::Footnote { label, .. } = paragraph
            && let Some(new) = labels.get(&key(label))
        {
            label.clone_from(new);
        }
    }
    visit_mut(paragraphs, &mut |span| {
        if span.style == InlineStyle::Footnote
            && let Some(new) = labels.get(&key(&span.text))
        {
            span.text.clone_from(new);
        }
    });
}

macro_rules! visitor {
    ($visit:ident, $spans:ident, $items:ident, $iter:ident $(, $mut:ident)?) => {
        fn $visit(paragraphs: &$($mut)? [Paragraph], f: &mut dyn FnMut(&$($mut)? Span)) {
            for paragraph in paragraphs {
                match paragraph {
                    Paragraph::Text { content }
                    | Paragraph::Header1 { content }
                    | Paragraph::Header2 { content }
                    | Paragraph::Header3 { content }
                    | Paragraph::Header4 { content }
                    | Paragraph::Header5 { content }
                    | Paragraph::Header6 { content }
                    | Paragraph::CodeBlock { content, .. } => $spans(content, f),
                    Paragraph::Quote { children }
                    | Paragraph::Alert { children, .. }
                    | Paragraph::Footnote { children, .. } => $visit(children, f),
                    Paragraph::OrderedList { entries } | Paragraph::UnorderedList { entries } => {
                        entries.$iter().for_each(|entry| $visit(entry, f));
                    }
                    Paragraph::Checklist { items } => $items(items, f),
                    Paragraph::Table { rows } => {
                        for row in rows {
                            for cell in &$($mut)? row.cells {
                                $spans(&$($mut)? cell.content, f);
                            }
                        }
                    }
                    Paragraph::DefinitionList { items } => {
                        for item in items {
                            item.terms.$iter().for_each(|term| $spans(term, f));
                            $visit(&$($mut)? item.definition, f);
                        }
                    }
                    Paragraph::HorizontalRule => {}
                }
            }
        }

        fn $items(items: &$($mut)? [ChecklistItem], f: &mut dyn FnMut(&$($mut)? Span)) {
            for item in items {
                $spans(&$($mut)? item.content, f);
                $items(&$($mut)? item.children, f);
            }
        }

        fn $spans(spans: &$($mut)? [Span], f: &mut dyn FnMut(&$($mut)? Span)) {
            for span in spans {
                f(span);
                $spans(&$($mut)? span.children, f);
            }
        }
    };
}

visitor!(visit, visit_spans, visit_items, iter);
visitor!(visit_mut, visit_spans_mut, visit_items_mut, iter_mut, mut);
