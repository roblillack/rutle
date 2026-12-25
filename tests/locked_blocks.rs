//! Blocks of HTML that must not be edited.

use rutle::editor::{Editor, UndoKind};
use rutle::structured_document::BlockType;
use rutle::tree_edit::ContainerKind;
use rutle::tree_path::{DocumentPosition, TreePath};
use std::io::Cursor;
use std::time::Instant;
use tdoc::{Document, Paragraph, SourceDocument, Span, html};

const LOCKED: &str = "<div contenteditable=\"false\"><h1>Rob</h1>\n<p>Two <b>words</b></p></div>";

fn open() -> (SourceDocument, Editor) {
    let source = format!("<p>One</p>\n{LOCKED}\n<p>End</p>\n");
    let original = html::parse_with_locked_blocks(Cursor::new(source)).expect("parse HTML");
    let mut editor = Editor::new();
    editor.set_document(original.document().clone());
    (original, editor)
}

fn save(original: &SourceDocument, editor: &Editor) -> String {
    let mut output = Vec::new();
    html::write_spliced(&mut output, original, editor.document()).expect("write HTML");
    String::from_utf8(output).expect("UTF-8 output")
}

fn at(paragraph: usize, offset: usize) -> DocumentPosition {
    DocumentPosition::at(TreePath::root(paragraph), offset)
}

/// Length of the text that is shown for the locked block.
const LEN: usize = "Rob\nTwo words".len();

#[test]
fn text_goes_next_to_a_locked_block() {
    for (offset, expected) in [
        (0, format!("<p>One</p>\n<p>new</p>\n{LOCKED}\n<p>End</p>\n")),
        (
            LEN,
            format!("<p>One</p>\n{LOCKED}\n<p>new</p>\n<p>End</p>\n"),
        ),
    ] {
        let (original, mut editor) = open();
        editor.set_cursor(at(1, offset));
        editor.insert_text("new").unwrap();
        assert!(!editor.revert_broken_locks());
        assert_eq!(save(&original, &editor), expected);

        let (original, mut editor) = open();
        editor.set_cursor(at(1, offset));
        let text = Paragraph::new_text().with_content(vec![Span::new_text("new")]);
        let document = Document::new().with_paragraphs(vec![text]);
        editor.insert_document(&document).unwrap();
        assert!(!editor.revert_broken_locks());
        assert_eq!(save(&original, &editor), expected);
    }
}

#[test]
fn styles_and_types_do_not_apply() {
    type Edit = fn(&mut Editor);
    let edits: [Edit; 6] = [
        |e| e.toggle_bold().unwrap(),
        |e| e.clear_formatting().unwrap(),
        |e| e.set_block_type(BlockType::Heading { level: 2 }).unwrap(),
        |e| {
            e.set_block_type(BlockType::CodeBlock { language: None })
                .unwrap()
        },
        |e| e.toggle_code_block().unwrap(),
        |e| e.wrap_selection_in_link("https://example.com").unwrap(),
    ];
    for (idx, edit) in edits.into_iter().enumerate() {
        let (original, mut editor) = open();
        editor.set_selection(at(1, 0), at(1, LEN));
        edit(&mut editor);
        assert_eq!(editor.document(), original.document(), "{idx}");
    }
    // Everything else in the selection still changes.
    let (original, mut editor) = open();
    editor.select_all();
    editor.toggle_bold().unwrap();
    assert!(!editor.revert_broken_locks());
    assert_eq!(
        save(&original, &editor),
        format!("<p><b>One</b></p>\n{LOCKED}\n<p><b>End</b></p>\n")
    );
}

#[test]
fn a_locked_block_is_deleted_as_a_whole() {
    let (original, mut editor) = open();
    editor.set_cursor(at(1, LEN));
    editor.delete_backward().unwrap();
    assert!(!editor.revert_broken_locks());
    assert!(!save(&original, &editor).contains("Rob"));
    assert!(editor.undo());
    assert_eq!(editor.document(), original.document());
}

#[test]
fn edits_that_would_break_a_lock_are_taken_back() {
    let (original, mut editor) = open();
    editor.set_cursor(at(0, 3));
    editor.insert_text("!").unwrap();
    editor.commit_undo_step(UndoKind::Typing, Instant::now());
    editor.set_cursor(at(1, 0));
    editor.toggle_checklist().unwrap();
    assert!(editor.revert_broken_locks());
    assert!(!editor.revert_broken_locks());
    // What was there before stays.
    assert_eq!(
        save(&original, &editor),
        format!("<p>One!</p>\n{LOCKED}\n<p>End</p>\n")
    );
}

/// How many paragraphs are locked, wherever they are.
fn count_locked(paragraphs: &[Paragraph]) -> usize {
    let count = |paragraph: &Paragraph| {
        let entries = paragraph.entries().iter();
        let definitions = paragraph.definition_items().iter();
        usize::from(paragraph.is_locked())
            + count_locked(paragraph.children())
            + entries.map(|entry| count_locked(entry)).sum::<usize>()
            + definitions
                .map(|item| count_locked(&item.definition))
                .sum::<usize>()
    };
    paragraphs.iter().map(count).sum()
}

/// Whatever is done to the document, the lock is still there as it was, or not at all.
#[test]
fn no_edit_changes_a_locked_block() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % limit as u64) as usize
    };
    let mut saved_with_lock = 0;
    for _ in 0..50 {
        let (original, mut editor) = open();
        for _ in 0..12 {
            let count = editor.document().paragraphs.len();
            let mut position = || at(random(count), random(20));
            let (a, b) = (position(), position());
            editor.set_cursor(a.clone());
            if random(2) == 0 {
                editor.set_selection(a, b);
            }
            let _ = match random(22) {
                0 | 1 => editor.insert_text("x"),
                2 => editor.insert_newline(),
                3 => editor.delete_backward(),
                4 => editor.delete_forward(),
                5 => editor.delete_word_backward(),
                6 => editor.toggle_bold(),
                7 => editor.toggle_list(),
                8 => editor.toggle_checklist(),
                9 => editor.toggle_quote(),
                10 => editor.set_block_type(BlockType::Heading { level: 1 }),
                11 => editor.set_block_type(BlockType::DefinitionTerm { depth: 0 }),
                12 => editor.wrap_selection_in_link("u"),
                13 => editor.insert_link_at_cursor("u", "t"),
                14 => editor.insert_hard_break(),
                15 => editor.insert_horizontal_rule(),
                16 => editor.move_blocks_up().map(|_| ()),
                17 => editor.move_blocks_down().map(|_| ()),
                18 => editor.wrap_selection(ContainerKind::Ordered),
                19 => editor.insert_continuation(),
                20 => editor.indent(),
                _ => match editor.get_selection_document() {
                    Some(copy) => {
                        editor.set_cursor(at(random(count), random(9)));
                        editor.insert_document(&copy)
                    }
                    None => editor.outdent(),
                },
            };
            editor.revert_broken_locks();
            editor.commit_undo_step(UndoKind::Other, Instant::now());
            // It is never a part of another paragraph.
            let count = format!("{:?}", editor.document())
                .matches("raw: Some")
                .count();
            assert_eq!(count, count_locked(&editor.document().paragraphs));
            let saved = save(&original, &editor);
            assert_eq!(
                saved.matches("contenteditable").count(),
                saved.matches(LOCKED).count(),
                "{saved}"
            );
            saved_with_lock += usize::from(saved.contains(LOCKED));
            // It is still locked for the next one to open the file.
            let read = html::parse_with_locked_blocks(Cursor::new(&saved)).unwrap();
            let count = format!("{:?}", read.document())
                .matches("raw: Some")
                .count();
            assert_eq!(count, saved.matches(LOCKED).count(), "{saved}");
        }
    }
    assert!(saved_with_lock > 50, "{saved_with_lock}");
}
