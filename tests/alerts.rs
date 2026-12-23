//! Alerts have a kind, which isn't a part of the text.

use rutle::editor::UndoKind;
use rutle::structured_document::BlockType;
use rutle::tree_path::{DocumentPosition, TreePath};
use rutle::{Editor, tree_walk};
use std::io::Cursor;
use std::time::Instant;
use tdoc::AlertKind;

fn open(source: &str) -> Editor {
    Editor::with_tdoc(tdoc::markdown::parse(Cursor::new(source)).unwrap())
}

fn save(editor: &mut Editor) -> String {
    editor.commit_undo_step(UndoKind::Other, Instant::now());
    let mut out = Vec::new();
    tdoc::markdown::write(&mut out, editor.document()).unwrap();
    String::from_utf8(out).unwrap()
}

fn put_cursor(editor: &mut Editor, text: &str) {
    let paths = tree_walk::leaf_paths(editor.document());
    let mut paths = paths.into_iter();
    let path = paths
        .find(|path| tree_walk::leaf_plain_text(editor.document(), path) == text)
        .unwrap_or_else(|| panic!("no {text:?}"));
    editor.set_cursor(DocumentPosition::at(path, 0));
}

#[test]
fn the_caret_moves_into_an_alert() {
    let mut editor = open("a\n\n> [!NOTE]\n> b\n");
    editor.set_cursor(DocumentPosition::at(TreePath::root(0), 1));
    editor.move_cursor_right();
    assert_eq!(editor.cursor().offset, 0);
    editor.insert_text("x").unwrap();
    editor.move_cursor_left();
    editor.move_cursor_left();
    editor.insert_text("y").unwrap();
    assert_eq!(save(&mut editor), "ay\n\n> [!NOTE]\n> xb\n");
}

#[test]
fn alerts_with_a_single_paragraph_are_like_quotes() {
    let source = "> [!NOTE]\n> text\n";
    assert_eq!(
        open(source).cursor_block_breadcrumb(),
        [BlockType::Alert {
            kind: AlertKind::Note
        }]
    );
    for (block_type, expected) in [
        (BlockType::Paragraph, "text\n"),
        (BlockType::Heading { level: 2 }, "## text\n"),
        (BlockType::BlockQuote, "> text\n"),
        (
            BlockType::Alert {
                kind: AlertKind::Tip,
            },
            "> [!TIP]\n> text\n",
        ),
    ] {
        let mut editor = open(source);
        editor.set_block_type(block_type).unwrap();
        assert_eq!(save(&mut editor), expected);
    }
}

#[test]
fn edits_keep_the_kind_of_an_alert() {
    type Edit = fn(&mut Editor);
    let backspace: Edit = |editor| drop(editor.delete_backward());
    let unquote: Edit = |editor| drop(editor.toggle_quote());
    let up: Edit = |editor| drop(editor.move_blocks_up());
    let unnest: Edit = |editor| drop(editor.outdent_list_item());
    for (source, at, edit, expected) in [
        ("a\n\n> [!NOTE]\n> b\n", "b", backspace, "ab\n"),
        (
            "a\n\n> [!NOTE]\n> b\n>\n> c\n",
            "b",
            backspace,
            "ab\n\n> [!NOTE]\n> c\n",
        ),
        ("> [!NOTE]\n> b\n>\n> c\n", "c", unquote, "> b\n> \n> c\n"),
        ("> [!NOTE]\n> b\n>\n> c\n", "b", up, "b\n\n> [!NOTE]\n> c\n"),
        (
            "> [!NOTE]\n> b\n>\n> c\n",
            "c",
            up,
            "> [!NOTE]\n> c\n> \n> b\n",
        ),
        ("> [!NOTE]\n> b\n", "b", unnest, "b\n"),
    ] {
        let mut editor = open(source);
        put_cursor(&mut editor, at);
        edit(&mut editor);
        let saved = save(&mut editor);
        assert_eq!(saved, expected, "{source:?}");
    }
}

#[test]
fn moving_down_into_an_alert_joins_it() {
    let mut editor = open("a\n\n> [!NOTE]\n> b\n");
    put_cursor(&mut editor, "a");
    editor.move_blocks_down().unwrap();
    assert_eq!(
        save(&mut editor),
        "> a\n> \n> b\n".replacen("> ", "> [!NOTE]\n> ", 1)
    );
}

#[test]
fn enter_leaves_an_alert() {
    let mut editor = open("> [!NOTE]\n> b\n");
    put_cursor(&mut editor, "b");
    editor.move_cursor_right();
    editor.insert_newline().unwrap();
    editor.insert_newline().unwrap();
    editor.insert_text("c").unwrap();
    assert_eq!(save(&mut editor), "> [!NOTE]\n> b\n\nc\n");

    let mut editor = open("> [!NOTE]\n");
    editor.insert_newline().unwrap();
    editor.insert_text("c").unwrap();
    assert_eq!(save(&mut editor), "c\n");
}

#[test]
fn deleting_a_selection_removes_the_alert() {
    let mut editor = open("a\n\n> [!NOTE]\n> b\n\nc\n");
    let last = TreePath::root(2);
    editor.set_selection(
        DocumentPosition::at(TreePath::root(0), 1),
        DocumentPosition::at(last, 0),
    );
    editor.delete_selection().unwrap();
    assert_eq!(save(&mut editor), "ac\n");
}

#[test]
fn both_parts_of_a_split_alert_have_its_kind() {
    let mut editor = open("> [!TIP]\n> a\n>\n> b\n>\n> c\n");
    put_cursor(&mut editor, "b");
    editor.outdent_list_item().unwrap();
    assert_eq!(save(&mut editor), "> [!TIP]\n> a\n\nb\n\n> [!TIP]\n> c\n");
}

#[test]
fn there_is_a_place_for_the_caret_in_an_empty_alert() {
    let mut editor = open("a\n\n- > [!NOTE]\n\n> [!TIP]\n");
    for text in ["x", "y"] {
        let paths = tree_walk::leaf_paths(editor.document());
        let empty = paths
            .into_iter()
            .find(|path| tree_walk::leaf_plain_text(editor.document(), path).is_empty());
        editor.set_cursor(DocumentPosition::at(empty.unwrap(), 0));
        editor.insert_text(text).unwrap();
    }
    assert_eq!(
        save(&mut editor),
        "a\n\n- > [!NOTE]\n  > x\n\n> [!TIP]\n> y\n"
    );
}

#[test]
fn everything_can_become_an_alert() {
    for (source, at, expected) in [
        ("a\n", "a", "> [!TIP]\n> a\n"),
        ("# a\n", "a", "> [!TIP]\n> # a\n"),
        ("> - a\n> - b\n", "b", "> [!TIP]\n> - a\n> - b\n"),
        ("> [!NOTE]\n> > a\n", "a", "> [!NOTE]\n> > [!TIP]\n> > a\n"),
        ("- a\n- b\n", "b", "> [!TIP]\n> - a\n> - b\n"),
    ] {
        let mut editor = open(source);
        put_cursor(&mut editor, at);
        editor.set_alert(Some(AlertKind::Tip)).unwrap();
        assert_eq!(editor.cursor_alert(), Some(&AlertKind::Tip));
        assert_eq!(save(&mut editor), expected, "{source:?}");
    }
}
