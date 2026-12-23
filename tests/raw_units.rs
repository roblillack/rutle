//! Markup without an equivalent in `tdoc` is edited as a whole, and never changed.

use rutle::editor::Editor;
use rutle::structured_document::BlockType;
use rutle::tree_path::{DocumentPosition, PathSegment, TreePath};
use std::io::Cursor;

fn open(markdown: &str) -> Editor {
    let document = tdoc::markdown::parse(Cursor::new(markdown)).expect("parse Markdown");
    let mut editor = Editor::with_tdoc(document);
    editor.set_style_boundary_stops(false);
    editor
}

fn save(editor: &Editor) -> String {
    let mut output = Vec::new();
    tdoc::markdown::write(&mut output, editor.document()).expect("write Markdown");
    String::from_utf8(output).expect("UTF-8 output")
}

fn at(paragraph: usize, offset: usize) -> DocumentPosition {
    DocumentPosition::at(TreePath::root(paragraph), offset)
}

/// All offsets the caret stops at when moving through the first paragraph.
fn stops(editor: &mut Editor, step: fn(&mut Editor)) -> Vec<usize> {
    let mut stops = vec![editor.cursor().offset];
    loop {
        step(editor);
        if stops.last() == Some(&editor.cursor().offset) {
            return stops;
        }
        stops.push(editor.cursor().offset);
    }
}

#[test]
fn caret_steps_over_units() {
    // Shown as "a <kbd>b</kbd>"
    let mut editor = open("a <kbd>b</kbd>\n");
    editor.set_cursor(at(0, 0));
    assert_eq!(
        stops(&mut editor, Editor::move_cursor_right),
        [0, 1, 2, 7, 8, 14]
    );
    assert_eq!(
        stops(&mut editor, Editor::move_cursor_left),
        [14, 8, 7, 2, 1, 0]
    );
    // A click in the middle of it.
    editor.set_cursor(at(0, 4));
    assert_eq!(editor.cursor().offset, 2);
    editor.select_word_at(at(0, 4));
    assert_eq!(editor.get_selection_text(), "<kbd>");
}

#[test]
fn typing_never_changes_units() {
    let source = "See ![two words](a.png \"Title\")![b](c)<!-- d --> [^1]\n\n[^1]: e\n";
    let text_len = open(source).cursor_text_len();
    for offset in 0..=text_len {
        for bias in [false, true] {
            let mut editor = open(source);
            editor.set_style_boundary_stops(bias);
            editor.set_cursor(at(0, offset));
            if bias {
                editor.move_cursor_right();
            }
            editor.insert_text("X").unwrap();
            let saved = save(&editor);
            assert_eq!(saved.replacen('X', "", 1), source, "{offset}: {saved}");
            // Undone by deleting it again.
            editor.delete_backward().unwrap();
            assert_eq!(save(&editor), source);
        }
    }
}

#[test]
fn every_split_and_join_keeps_units() {
    let source = "a **b <kbd>** ![c d](e \"f\")\n";
    for offset in 0..=open(source).cursor_text_len() {
        let mut editor = open(source);
        editor.set_cursor(at(0, offset));
        editor.insert_newline().unwrap();
        let split = save(&editor);
        assert!(
            split.contains("<kbd>") && split.contains("![c d](e \"f\")"),
            "{split}"
        );
        editor.delete_backward().unwrap();
        assert_eq!(save(&editor), source, "{offset}");
    }
}

#[test]
fn units_are_deleted_as_a_whole() {
    let source = "a![b c](d)e<br>\n";
    let mut editor = open(source);
    editor.set_cursor(at(0, 4));
    editor.delete_backward().unwrap();
    assert_eq!(save(&editor), "ae<br>\n");
    editor.delete_forward().unwrap();
    editor.delete_forward().unwrap();
    assert_eq!(save(&editor), "a\n");

    let mut editor = open(source);
    editor.set_cursor(at(0, 1));
    editor.delete_word_forward().unwrap();
    assert_eq!(save(&editor), "ae<br>\n");

    // A selection that ends inside of a unit.
    let mut editor = open(source);
    editor.set_selection(at(0, 0), at(0, 2));
    editor.delete_selection().unwrap();
    assert_eq!(save(&editor), "e<br>\n");
}

#[test]
fn units_can_be_styled_and_linked() {
    let mut editor = open("a ![b c](d)\n");
    editor.select_all();
    editor.toggle_bold().unwrap();
    assert_eq!(save(&editor), "**a ![b c](d)**\n");
    assert_eq!(editor.cursor_inline_labels(), ["Bold"]);
    editor.wrap_selection_in_link("e").unwrap();
    assert_eq!(save(&editor), "[**a ![b c](d)**](e)\n");

    let source = "[![Badge](b.svg)](https://example.com)\n";
    let mut editor = open(source);
    editor.set_cursor(at(0, 0));
    editor.insert_text("A ").unwrap();
    assert_eq!(save(&editor), format!("A {source}"));
}

#[test]
fn selections_are_copied_with_their_units() {
    let mut editor = open("a ![b](c) <br>\n");
    editor.select_all();
    let copy = editor.get_selection_document().unwrap();
    let mut editor = open("x\n");
    editor.set_cursor(at(0, 1));
    editor.insert_document(&copy).unwrap();
    assert!(
        save(&editor).ends_with("a ![b](c) <br>\n"),
        "{}",
        save(&editor)
    );
}

#[test]
fn nothing_joins_a_block_of_html() {
    let html = "<table>\n<tr><td>x</td></tr>\n</table>";
    let source = format!("a\n\n{html}\n\nb\n");
    let len = html.len();

    let mut editor = open(&source);
    editor.set_cursor(at(1, len / 2));
    assert_eq!(editor.cursor(), at(1, 0));
    editor.insert_text("new").unwrap();
    assert_eq!(save(&editor), format!("a\n\nnew\n\n{html}\n\nb\n"));

    let mut editor = open(&source);
    editor.set_cursor(at(1, len));
    editor.insert_text("new").unwrap();
    editor.insert_text("er").unwrap();
    assert_eq!(save(&editor), format!("a\n\n{html}\n\nnewer\n\nb\n"));

    let mut editor = open(&source);
    editor.set_cursor(at(2, 0));
    editor.delete_backward().unwrap();
    assert_eq!(editor.cursor(), at(1, len));
    editor.delete_forward().unwrap();
    assert_eq!(save(&editor), source);
    editor.delete_backward().unwrap();
    assert_eq!(save(&editor), "a\n\n\n\nb\n");

    // In a list, the text stays in the same item.
    let mut editor = open("- <div>\n  </div>\n- b\n");
    let item = TreePath::root(0).child(PathSegment::ListEntry { entry: 0, para: 0 });
    editor.set_cursor(DocumentPosition::at(item, 12));
    editor.insert_text("new").unwrap();
    assert_eq!(save(&editor), "- <div>\n  </div>\n  \n  new\n- b\n");
    assert!(matches!(editor.current_block_type(), BlockType::Paragraph));
}

trait TextLen {
    fn cursor_text_len(self) -> usize;
}

impl TextLen for Editor {
    fn cursor_text_len(mut self) -> usize {
        self.move_cursor_to_line_end();
        self.cursor().offset
    }
}

#[test]
fn the_label_of_a_linked_unit_depends_on_the_side_of_the_link() {
    let labels = |has_stops, reveal_codes, count| {
        let mut editor = open("[![b](i)](u)\n");
        editor.set_style_boundary_stops(has_stops);
        editor.set_reveal_codes(reveal_codes);
        let mut labels = Vec::new();
        for _ in 0..count {
            labels.push(editor.cursor_inline_labels().join(" "));
            editor.move_cursor_right();
        }
        labels
    };
    let expected = ["", "Link Image", "Link", ""];
    assert_eq!(labels(true, false, 4), expected);
    assert_eq!(labels(false, true, 4), expected);
    assert_eq!(labels(false, false, 2), ["Link Image", "Link"]);
}
