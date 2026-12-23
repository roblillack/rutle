//! Footnotes are at the end of the document and not shown, and no edit loses them.

use std::io::Cursor;

use rutle::{DocumentPosition, Editor, TreePath, footnotes, tree_walk};
use tdoc::{Document, Paragraph, Span, markdown};

fn parse(source: &str) -> Document {
    markdown::parse(Cursor::new(source)).unwrap()
}

fn editor(source: &str) -> Editor {
    Editor::with_tdoc(parse(source))
}

fn at(index: usize, offset: usize) -> DocumentPosition {
    DocumentPosition::at(TreePath::root(index), offset)
}

fn text(editor: &Editor) -> String {
    let mut out = Vec::new();
    markdown::write(&mut out, editor.document()).unwrap();
    String::from_utf8(out).unwrap()
}

/// What is shown of the document, one line for each leaf.
fn shown(editor: &Editor) -> Vec<String> {
    let document = editor.document();
    let paths = tree_walk::leaf_paths(document).into_iter();
    paths
        .map(|path| tree_walk::leaf_plain_text(document, &path))
        .collect()
}

#[test]
fn footnotes_are_gathered_at_the_end() {
    let editor = editor(
        "a[^1]\n\n[^1]: b\n\n> c\n>\n> [^2]: d\n\n- [^3]: e\n- f[^2][^3]\n\nTerm\n: g\n\n  [^4]: h\n",
    );
    assert_eq!(shown(&editor), ["a[^]", "c", "", "f[^][^]", "Term", "g"]);
    let labels: Vec<_> = footnotes::all(editor.document())
        .iter()
        .filter_map(Paragraph::footnote_label)
        .collect();
    assert_eq!(labels, ["1", "2", "3", "4"]);
    let unused = footnotes::unused(editor.document());
    assert_eq!(unused.into_iter().collect::<Vec<_>>(), ["4"]);
}

#[test]
fn references_are_units() {
    let mut editor = editor("a[^note]- **b[^note]**\n\n[^note]: c\n");
    editor.set_cursor(at(0, 1));
    editor.move_cursor_right();
    assert_eq!(editor.cursor(), at(0, 4));
    editor.set_cursor(at(0, 1));
    assert_eq!(editor.cursor_inline_labels(), ["Footnote"]);
    editor.set_cursor(at(0, 6));
    assert!(editor.cursor_inline_labels().is_empty());
    editor.move_cursor_right();
    assert_eq!(editor.cursor_inline_labels(), ["Bold"]);
    editor.move_cursor_right();
    assert_eq!(editor.cursor_inline_labels(), ["Bold", "Footnote"]);
    editor.move_cursor_right();
    assert_eq!(editor.cursor_inline_labels(), ["Bold"]);
    editor.set_cursor(at(0, 4));
    assert!(editor.cursor_inline_labels().is_empty());
    editor.insert_text("x").unwrap();
    assert_eq!(text(&editor), "a[^note]x- **b[^note]**\n\n[^note]: c\n");
    editor.delete_backward().unwrap();
    editor.delete_backward().unwrap();
    assert_eq!(text(&editor), "a- **b[^note]**\n\n[^note]: c\n");
    editor.set_selection(at(0, 0), at(0, 7));
    editor.toggle_italic().unwrap();
    assert!(text(&editor).contains("[^note]"), "{}", text(&editor));
}

#[test]
fn edits_at_the_end_stay_in_front_of_footnotes() {
    let source = "a[^1]\n\nb\n\n[^1]: c\n";
    let mut editor = editor(source);
    editor.set_cursor(at(1, 1));
    assert_eq!(editor.move_blocks_down(), Ok(false));
    assert_eq!(text(&editor), source);
    editor.move_blocks_up().unwrap();
    assert_eq!(text(&editor), "b\n\na[^1]\n\n[^1]: c\n");
    editor.set_cursor(at(1, 4));
    editor.insert_newline().unwrap();
    editor.insert_text("d").unwrap();
    editor.insert_horizontal_rule().unwrap();
    editor.insert_text("e").unwrap();
    assert_eq!(shown(&editor), ["b", "a[^]", "d", "", "e"]);
    assert_eq!(footnotes::all(editor.document()).len(), 1);
    editor.insert_document(&parse("f\n\n- g\n")).unwrap();
    assert_eq!(shown(&editor)[4..], ["ef", "g"]);
    assert_eq!(footnotes::all(editor.document()).len(), 1);
}

#[test]
fn there_is_always_a_place_for_text() {
    let mut editor = editor("[^1]: a\n");
    assert_eq!(shown(&editor), [""]);
    editor.insert_text("b").unwrap();
    assert_eq!(text(&editor), "b\n\n[^1]: a\n");

    let mut editor = self::editor("---\n\n[^1]: a\n");
    editor.delete_backward().unwrap();
    assert_eq!(shown(&editor), [""]);
    editor.insert_text("b").unwrap();
    assert_eq!(text(&editor), "b\n\n[^1]: a\n");

    let mut editor = self::editor("a\n\n- b\n\n[^1]: c\n");
    editor.select_all();
    editor.delete_selection().unwrap();
    assert_eq!(footnotes::all(editor.document()).len(), 1);
    editor.insert_text("d").unwrap();
    assert_eq!(text(&editor), "d\n\n[^1]: c\n");
}

#[test]
fn copies_take_their_footnotes_along() {
    let mut editor = editor("a[^1] b[^2]\n\n[^1]: c[^3]\n[^2]: d\n[^3]: e\n");
    editor.set_selection(at(0, 0), at(0, 4));
    let copy = editor.get_selection_document().unwrap();
    let mut other = Editor::with_tdoc(copy.clone());
    assert_eq!(text(&other), "a[^1]\n\n[^1]: c[^3]\n\n[^3]: e\n");

    // The same footnotes are only there once.
    let before = footnotes::all(editor.document()).to_vec();
    editor.set_cursor(at(0, 0));
    editor.insert_document(&copy).unwrap();
    assert_eq!(footnotes::all(editor.document()), before);

    // Other ones with the same label get another one.
    let mut other_document = parse("x[^1] y[^3]\n\n[^1]: z[^1]\n[^3]: e\n");
    other.set_cursor(at(0, 4));
    other.adopt_footnotes(&mut other_document);
    assert_eq!(footnotes::all(&other_document), []);
    other.insert_document(&other_document).unwrap();
    assert_eq!(
        text(&other),
        "a[^1]x[^4] y[^3]\n\n[^1]: c[^3]\n\n[^3]: e\n\n[^4]: z[^4]\n"
    );
}

#[test]
fn footnotes_can_be_added_and_changed() {
    let mut editor = editor("a[^X]\n\n[^x]: b\n\n[^7]: c\n");
    let paragraph = |text: &str| Paragraph::new_text().with_content(vec![Span::new_text(text)]);
    assert_eq!(footnotes::next_label(editor.document()), "8");
    assert_eq!(
        footnotes::content(editor.document(), "X"),
        Some(&[paragraph("b")][..])
    );
    let document = editor.document_mut();
    footnotes::set_content(document, "X", vec![paragraph("d")]);
    footnotes::set_content(document, "8", vec![paragraph("e")]);
    editor.after_external_change();
    assert_eq!(text(&editor), "a[^X]\n\n[^x]: d\n\n[^7]: c\n\n[^8]: e\n");
    assert!(editor.undo());
    assert_eq!(text(&editor), "a[^X]\n\n[^x]: b\n\n[^7]: c\n");
}
