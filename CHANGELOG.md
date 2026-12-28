# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
While pre-1.0, the minor version is bumped for breaking changes.

<!-- next-header -->

## [Unreleased] - ReleaseDate

## [0.9.0] - 2026-12-28

### Changed

- **Breaking:** the `tdoc` dependency is now `0.15`.

## [0.8.0] - 2026-12-25

### Added

- Locked blocks, as `tdoc::html::parse_with_locked_blocks()` reads them, can only be
  selected, moved and deleted as a whole. Styles, links and block types don't apply to
  them, and `Editor::revert_broken_locks()` takes back all other edits that would change
  one.

### Changed

- **Breaking:** the `tdoc` dependency is now `0.14`.

### Fixed

- Pasting next to a block of raw markup starts a new paragraph, as typing does.

## [0.7.0] - 2026-12-23

### Added

- Headings of level 4 to 6, and the language of code blocks: it is reported in
  `BlockType::CodeBlock`, survives editing, and is shown in the upper fence.
  `Editor::code_language()` and `Editor::set_code_language()` read and change
  it. (#21)
- Markup that `tdoc` has no equivalent for survives editing. Images, HTML tags,
  comments, footnote references and blocks of HTML in Markdown documents are *raw
  units* now: the caret steps over them, and they can be selected, styled and
  deleted, but only as a whole. Typing next to a block of HTML starts a new
  paragraph. Images are drawn in the color of links, everything else in
  `Theme::raw_color`. (#19)
- `Renderer::position_content_y(&pos)`: the content-space y and height of the
  visual line holding a position, without moving the cursor there — the
  counterpart of `xy_to_position`, for keeping the place shown in view as the
  width changes. (#18)
- `Renderer::invalidate_measurements()` has the text measured again at the
  next layout, for a frontend whose `RenderContext` measures in other fonts at
  the same sizes. (#16)
- `Editor::set_cursor_with_affinity(pos, affinity)`: put the caret on a certain side of
  a style boundary. (#24)
- `Renderer::set_search_matches(matches, current)` highlights matches that a frontend
  has found itself. These can be in tables, too. (#26)
- Alerts (`> [!NOTE]` in Markdown): `BlockType::Alert`, `Editor::set_alert()`, and
  `Editor::cursor_alert()`. Both parts of a split alert keep its kind.
  `Theme::alert_colors` gives alerts a bar with a color for each kind, and a title that is
  not part of the text. (#29)
- Footnotes: `Paragraph::Footnote` is kept at the end of the document, out of reach of the
  caret, and references to footnotes are units like raw markup, shown as `[^]`. With
  `Theme::footnote_color` set, the footnotes are shown below the text, and references are
  their superscript numbers. The `footnotes` module reads and changes them. Copied text takes its footnotes along, and
  `Editor::adopt_footnotes()` does so for a frontend that inserts text on its own. (#29)
- `tree_edit::para_at()` returns the paragraph at a path. (#29)
- The cells of tables are aligned left, centered, or right, as specified in Markdown
  documents. (#30)
- `Renderer::cursor_mut()` moves the cursor and changes the selection without discarding
  the layout, as `Renderer::editor_mut()` does. (#31)
- `tree_walk::leaf_at()` returns the leaf at a path without walking the entire document.
  (#31)
- Blocks can be selected as a whole, which tells a quote from the only paragraph in it.
  `Editor::select_parent_block()`, `select_child_block()`, and `select_sibling_block()` walk
  the tree, and `selected_blocks()` returns the `BlockRange` that is selected. Moving,
  indenting, outdenting, copying, and deleting are about these blocks then, as is
  `set_alert()`. (#32)
- `Editor::nest()` puts the blocks at the cursor or in the selection into a new container right
  where they are, unlike `wrap_selection()`, which takes whole top-level blocks. `can_nest()`
  tells if that is possible without losing anything. (#32)
- `Editor::convert_selected_container()`, `dissolve_selected_container()`, and
  `can_outdent()`, which is about all of the selection. (#32)
- `Editor::move_paragraph_up()`, `move_paragraph_down()`, and the same with `_extend`. (#32)

### Changed

- Moving the cursor and drawing are much faster in long documents. (#31)
- **Breaking:** `TableCell` gained the field `alignment`. (#30)
- **Breaking:** `Theme` gained the fields `alert_colors` and `footnote_color`, and
  `BlockType` the variant `Alert`. (#29)
- Tables behave like a paragraph with a single character: Delete removes the table the
  caret is on, and Backspace the one right above. Backspace on a table deletes the last
  character above it, or the paragraph there if it is empty. The caret is drawn at the
  top left corner of a table instead of in its first cell. (#28)
- **Breaking:** `Theme` gained the field `table_spacing`, the space below a table. It used
  to always be 10, which is a lot of rows in a terminal. (#28)
- All search matches are highlighted. It used to be only the first one in every piece
  of text with the same formatting. (#26)
- **Breaking:** `SearchMatch` gained the field `cell`. (#26)
- The two caret positions at the edge of a link make a difference for more than the
  look of the caret: text that is typed or pasted goes to the side the caret is on. It
  always used to end up outside, so there was no way to get text next to an image that
  is in a link. The caret only is inside when it was stepped there, or after deleting
  a part of the link, so moving to the end of a line and typing still doesn't extend
  the link there. The same goes for the positions next to the tags of reveal codes.
  Without support for affinity, text still goes outside. (#24)
- `Editor::cursor_inline_labels()` tells which side of a link's tag the caret is on when
  reveal codes are shown. (#24)
- Text that is pasted into the middle of a link no longer splits it. (#24)
- **Breaking:** `Theme` gained the fields `header_level_4` to `header_level_6`,
  and `ParaKind::CodeBlock` the field `language`. (#21)
- **Breaking:** the `tdoc` dependency is now `0.13`. (#19)
- **Breaking:** `TextRun` gained the field `raw`, and `Theme` the field
  `raw_color`. (#19)
- **Breaking:** images in Markdown documents are no longer links in the editor.
  (#19)
- A layout cuts the runs it places out of their text rather than copying each
  word into a string of its own, so laying a long document out again for a new
  width allocates nothing per word: a third faster again on resize. (#17)
- The words of a block are measured once and kept across layouts: a layout for
  a new width only places them again, so a long document relayouts about a
  third faster again as its window is resized. They are measured again when
  the document, the theme or (see above) the fonts change. (#16)
- A layout for a new width or theme reuses the last layout's projection of the
  document into leaves and blocks while the document is unchanged, so a long
  document relayouts about 30% faster as its window is resized. (#15)

### Fixed

- Outdenting an item of a nested list keeps the text in order if there is something below that
  list or the item around it. An item of a checklist in a list that is itself nested is no
  longer lost. (#32)
- Indenting next to a checklist no longer flattens tables, headings, and other blocks that
  checklist items can't hold. (#32)
- List items that start with a quote have a marker, and the bars of quotes in list items
  are always where the text of the item starts. They used to be in the wrong place next to
  wide markers and nested lists. `LeafInfo::quote_markers` has these markers. (#29)
- A table that is the first thing in a list item is drawn next to the marker of the item,
  instead of only the marker, and `tree_walk::leaf_block_type` reports it as a table.
  Other tables in list items are aligned with the text of the item. (#28)
- Deleting a selection that starts at a table or horizontal rule removes that, and no
  longer the rest of the paragraph the selection ends in. (#28)
- Lines only wrap at whitespace. They used to wrap where the style changes or a link ends,
  too, so the comma after a link could end up at the start of the next line. Only words
  that are too long for a line are still broken there. (#25)
- Where such a word is broken, the caret at the break is drawn at the start of the next
  line, in front of the text it is in front of, and not at the end of the line above. Up,
  Down, Home and End, and the line and column reported for the caret agree with that, also
  with reveal codes shown. (#25)
- Down gets past an image or other raw unit that takes several lines. (#25)

## [0.6.1] - 2026-09-05

### Fixed

- Double-clicking a word containing a non-ASCII letter ("unterstützen", "café")
  no longer panics: `Editor::select_word_at`'s forward scan advanced the byte
  offset by the *first* character's UTF-8 length instead of the current one, so
  it stepped into the middle of a multi-byte character. Clicking the first
  character of a word now also selects the whole word instead of just that
  character. (#14)

## [0.6.0] - 2026-09-04

### Changed

- **Breaking:** the `tdoc` dependency is now `0.12` and the two block kinds it
  introduces are supported. `BlockType` gained `HorizontalRule` and
  `DefinitionTerm { depth }`, `PathSegment` gained `DefinitionTerm` and
  `DefinitionPara`, `Theme` gained `horizontal_rule_color`,
  `horizontal_rule_thickness`, `horizontal_rule_spacing`,
  `horizontal_rule_as_text`, `definition_indent`, `definition_term_spacing` and
  `definition_term`, and `tree_walk::LeafInfo` gained `definition_depth`.
  Frontends need new match arms for the variants and, when constructing `Theme`
  or `LeafInfo` literally, the new fields. (#12)
  - **Horizontal rules** are non-editable leaves like tables: the caret can rest
    on one, Backspace and Delete remove it, and `set_block_type` to a rule is a
    no-op. `Editor::insert_horizontal_rule()` inserts one after the caret's
    top-level block, splitting a paragraph around it when the caret is inside
    its text. A rule is drawn as a line across the content column, or as
    `tdoc`'s `───── • ─────` text ornament when `horizontal_rule_as_text` is
    set.
  - **Definition lists** are fully editable: terms and definition paragraphs are
    ordinary leaves. Enter moves through the list one half at a time (at the end
    of a term it opens the definition, in a definition it starts the next item)
    and leaves the list from an empty term or definition. Tab and Shift-Tab move
    a line between the two halves, or pull a list typed below the definition
    list into its last definition and back out; `insert_continuation` adds
    another paragraph to the same definition.
    `set_block_type(BlockType::DefinitionTerm { .. })` wraps the selected
    paragraphs into a definition list, one term each, or dissolves one back into
    paragraphs; any other block type lifts the term or definition out of the
    list before applying. Terms render in the `definition_term` font (bold by
    default) and definitions indent by `definition_indent`.
- `Editor::outdent` is the new Shift-Tab entry point, replacing direct calls to
  `outdent_list_item`, which it still routes list items to. (#12)
- Reveal-codes tags are now drawn as WordPerfect-style code boxes instead of the
  bracket text `[Bold>` / `<Bold]`. `RenderContext::draw_reveal_tag` has a
  default implementation built from the fill/line primitives, so a pixel backend
  gets the boxes for free and can override it for an antialiased shape. Tags are
  laid out wider than their label and rest on the block's text baseline. New
  theme fields `reveal_tag_border` and `reveal_tag_text`; **a character-cell
  backend must set `reveal_tag_text = true`** to keep the text tags.
  `reveal_tag_bg` lightened to `0xDDDDD5FF`. (#11)
- `tree_edit::paragraphs_into_list` is now `paragraphs_into_lists` and returns
  `Vec<Paragraph>`, since a run holding a table converts into more than one
  node. (#13)

### Fixed

- A list item whose first visual line is empty (e.g. its content starts with a
  hard break) now lays out all of its lines instead of a single empty bullet.
  (#13)
- Converting a range into a list or quote no longer drops the content of the
  quotes and tables it covers: a quote's paragraphs become items of their own,
  a table stays where it is and splits the list, and quoting a range keeps
  nested blocks verbatim. Delisting keeps a container inside a list entry intact
  as well. (#13)
- `toggle_quote`, `Editor::wrap_selection` and the definition-list toggle no
  longer do nothing when the selection ends inside a list, quote or definition
  list (e.g. after Select All on a document ending in a list). They act on the
  top-level blocks the selection covers and keep the caret on its line. (#12)
- `toggle_quote` now toggles the whole selected range, like the list toggles: an
  all-quote selection unquotes every block, a mixed range becomes one quote, and
  the result stays selected. Toggling off also works from a caret inside a list
  or definition within the quote, which used to wrap it in a second quote. (#12)
- The list toggles no longer do nothing when the caret is below the top level:
  in a quote the list is built inside that quote; on a definition list's term or
  definition the leaf is lifted out of the list first, as `set_block_type` does.
  (#12)
- Wrapping a multi-paragraph selection in one checklist item
  (`Editor::wrap_selection`) keeps a space between the paragraphs' text instead
  of running them together. (#12)
- Tab and Shift-Tab over a selection that covers an item and its subitems move
  the subtree as a whole instead of flattening it. (#12)
- Removing a checklist item no longer deletes its subitems, and merging one list
  item into another (Backspace or Delete at an item boundary) keeps the merged
  item's subitems and continuation paragraphs with the text they belong to.
  (#12)
- Enter inside a list item keeps the item's subitems and continuation paragraphs
  with their text: at the start of an item they follow the text into the new
  item; at the end of the item's text the new item is an empty sibling and the
  body stays above it. (#12)

## [0.5.0] - 2026-07-08

### Changed

- The default theme's `paragraph_spacing` is now `12` (was `5`). At the default
  17px line height the old value left a paragraph break barely distinguishable
  from a hard line break; `12` opens a clear gap between paragraphs. (#8)
- A heading's bottom margin is now `heading_bottom_margin` alone (default raised
  `10` → `15`) instead of `paragraph_spacing + heading_bottom_margin`.
  `layout_inline_block` no longer folds `paragraph_spacing` into its result — each
  block adds its own trailing gap at the call site — so raising the paragraph gap
  no longer inflates the space below headings. The net gap below a heading is
  unchanged from before the `paragraph_spacing` bump (was `5 + 10`, now `15`).
  Paragraph and block-quote trailing spacing are unchanged. (#8)

### Fixed

- Toggling a list kind (`toggle_list` / `toggle_ordered_list` / `toggle_checklist`)
  over a selection that spans several top-level paragraphs now produces the same
  result regardless of where the cursor sits in the selection or how the block
  kinds are mixed. Previously the outcome depended on the selection's direction:
  with the cursor in an existing list the whole thing was toggled *off*, and with
  the cursor in a plain paragraph the command silently did nothing when the other
  end of the selection reached into a list. The range now folds into a single list
  of the requested kind (plain paragraphs become items, other-kind lists are
  remapped, an adjacent same-kind list is absorbed), or, when the whole range is
  already that kind, delists back to plain paragraphs. (#9)
- A leaf block-type change (`set_block_type` to Paragraph / Heading / Code) over a
  selection spanning more than one block now converts *every* selected block, not
  just the one the cursor sits in. Previously, when the cursor was inside a
  collapsed single-line container (a list item, checklist item, or one-line quote)
  the change applied only to that block and ignored the rest of the selection —
  so, e.g., selecting three bullet items and pressing Heading 1 changed only one.
  Each selected block is now lifted out of its list/quote container and converted
  exactly as a single-block change would be, and a partial selection of a list's
  items splits the list around the converted ones. (#9)
- A list now leaves proper trailing space before the following block instead of
  the tight inter-item `list_item_spacing`. Previously a list hugged the next
  paragraph even though it sat well clear of the preceding one; where a list
  ends and non-list content resumes, the list is now separated by
  `paragraph_spacing`, matching the gap that precedes it. Spacing *between* list
  items is unchanged. Only affects the additive spacing model (the GUI); the
  classic cell-backend model, which zeroes these fields, is untouched. (#8)
- A continuation paragraph inside a list item now renders with correct vertical
  spacing. The break *between* an item's paragraphs now uses the full
  `paragraph_spacing`, so a multi-paragraph item reads as paragraphs rather than
  hugging like a wrapped line; and the gap *after* the item's last continuation
  paragraph, before the next item, is now the tight `list_item_spacing` instead
  of an extra paragraph gap. Previously the two gaps were swapped — the paragraph
  break was cramped while a stray paragraph-sized gap opened before the next
  item. Both the item's marker line and its continuation paragraphs now derive
  their trailing gap from the same list-aware rule. (#10)

## [0.4.1] - 2026-07-07

### Fixed

- Pasting a multi-paragraph fragment into a list item or quote child (any
  non-top-level cursor) via `insert_document` now preserves inline styling.
  Previously only a single-paragraph fragment was spliced run-by-run; a
  multi-paragraph fragment fell back to inserting the document's raw Markdown as
  literal text, so links and emphasis were lost (e.g. `[label](url)` showed up
  verbatim). Each fragment paragraph is now inserted run-by-run and separated by
  a structural break, so pasting N copied list items yields N styled sibling
  items rather than one block of escaped Markdown. (#7)

## [0.4.0] - 2026-07-07

### Changed

- Alt-Up/Down block moves (`move_blocks_up` / `move_blocks_down`) now cross
  container boundaries instead of stopping at a list's edge. Reordering *within*
  a list is unchanged, but a list/checklist item at the list's edge now leaves
  the list — carried as a same-kind single-item list that keeps its
  bullet/number/checkbox — and in one step moves past the block beyond the list
  (a heading, paragraph, …), then keeps hopping and merges into the next
  same-kind list it reaches — merging directly in when it lands beside one, so
  two adjacent same-kind lists never coexist (ordered lists stay continuously
  numbered) and each press advances the item by one visual line. A plain text
  paragraph that meets a list/quote is drawn into it, and a quote child at the
  quote's edge is lifted out. So an item can now be reordered across a whole note
  (e.g. moved from one checklist to another past an intervening heading) rather
  than only within its own list.
  Moves are a no-op only at the document's edge; sublist items nested inside a
  list item keep reordering within their sublist (Shift-Tab is still the way out
  of a nested sublist). `tree_edit::move_sibling` is superseded for this path by
  the new `tree_edit::move_block`. (#5)
- Alt-Up/Down now also moves a **multi-block selection** as a group: when the
  selection spans several sibling blocks (top-level paragraphs, list items,
  checklist items, or quote children) they reorder together and, at their
  container's edge, cross out of it together the same way a single block does —
  a run of list items leaves the list as a same-kind list and merges into the
  next one it reaches (checkboxes/numbering preserved), and a run of quote
  children is lifted out. The moved run stays selected. New `tree_edit`
  entry points: `move_block_range`, `rotate_children`, `container_child_count_at`.
  (#6)

### Fixed

- Converting a plain paragraph into a list item now merges it into an adjacent
  same-kind list instead of leaving a second, separate list beside it. Turning a
  fresh paragraph above (or below) an existing checklist into a checklist item —
  a common way to prepend a new entry — previously produced two adjacent
  checklists rather than one. The merge-with-neighbour step lived only in
  `set_block_type`, so the direct `toggle_list` / `toggle_ordered_list` /
  `toggle_checklist` entry points (used by menus and shortcuts) skipped it; it now
  lives in `toggle_list_kind` itself, so every caller folds into the neighbouring
  list, ordered lists renumber correctly, and only a list of the *same* kind is
  ever merged in. (#4)

## [0.3.2] - 2026-07-07

### Fixed

- Rebuilding a tdoc span tree from the flat inline model no longer fragments an
  outer style that fully contains a shorter differently-styled span (e.g.
  `**bold and <u>nderlined</u>**`, or `**~~struck~~ and bold**`). `inline_to_spans`
  previously nested styles in a *fixed* layer order, so an outer bold split into
  two sibling spans around an inner underline/strike (`**bold and <u>nderlined</u>**`
  → `**bold and **<u>**nderlined**</u>`), which tdoc serialized to a delimiter run
  that no longer parsed as emphasis — editing and saving such text corrupted it. It
  now factors out the style that spans the longest run first (ties broken by the
  canonical layer order), so the outer style wraps the inner one regardless of their
  source order and the round-trip stays stable. (#3)

## [0.3.1] - 2026-07-06

### Fixed

- Rebuilding a tdoc span tree from the flat inline model no longer emits two
  adjacent same-style spans when consecutive runs share an outer style (e.g.
  `~~**durch**gestrichen~~`, where only the first run is also bold). Previously
  each run was nested independently, producing sibling `Strike{…}` spans that
  tdoc serialized to a colliding delimiter run (`~~…~~~~…~~`, `****`) which no
  longer parsed as emphasis — so editing and saving such text corrupted it.
  `inline_to_spans` now factors shared styles (outermost first) into a single
  wrapping span, so the round-trip stays stable. As a side effect, a run that
  combines `code` with another style now nests correctly instead of dropping the
  other style. (#2)

## [0.3.0] - 2026-07-05

### Added

- **Caret affinity at inline-style boundaries.** At a style boundary (e.g. the
  seam between plain `Hello ` and bold `World!`) a single byte offset now denotes
  two navigable caret positions, distinguished by an `Affinity` (`Left`/`Right`):
  Left/Right arrow keys pause for the extra stop, `Editor::insert_text` inserts
  into the run on the affinity side (so typing there either joins the style or
  stays outside it), and the drawn caret leans toward that side (how the lean is
  drawn is up to the backend — see `RenderContext::draw_caret`). Active whenever
  reveal codes is *off* (reveal codes keeps its existing tag-by-tag stepping); the
  default `Left` affinity preserves the previous left-biased behavior. Toggleable via
  `Editor::set_style_boundary_stops` (on by default); when off, Left/Right step a
  plain grapheme, insertion is left-biased, and the caret is a plain bar. New
  public API: `Affinity`, `Editor::cursor_affinity`,
  `Editor::cursor_at_style_boundary`, `Editor::style_boundary_stops`,
  `Editor::set_style_boundary_stops`. (#1)
- **`RenderContext::draw_caret`** — backends now render the caret themselves, so
  the *design* of the affinity lean is backend-specific. The default is a plain
  bar plus short horizontal head and foot ticks (filled rects) pointing toward the
  lean; a backend can override it to draw something richer. Accompanied by the
  `CaretLean` enum (`None`/`Left`/`Right`). (#1)
- **`RenderContext::supports_caret_affinity`** (default `true`) — the capability
  gate for the affinity feature. A character-cell backend can't render a sub-cell
  lean (and usually drives the terminal's own caret), so it overrides this to
  `false`; the renderer syncs it onto the editor each layout pass and the two
  affinity stops collapse into the classic single caret — no extra navigation
  stop, no lean, left-biased insertion — regardless of `style_boundary_stops`.
  `Editor::set_affinity_supported` is the underlying knob (hosts don't normally
  call it directly). The monospace layout-snapshot suite now stands in for a cell
  backend and asserts affinity stays inert there. (#1)

## [0.2.1] - 2026-07-02

### Changed

- `Editor::move_blocks_up` / `move_blocks_down` now reorder the block at the
  cursor's *current* nesting level rather than only top-level paragraphs: list
  items (the whole entry, carrying its continuation paragraphs and sublists),
  checklist items, and quote children are all resorted among their siblings, and
  a nested sub-item stays within its sublist. No-op at a container's first/last
  boundary. Signatures are unchanged. Backed by a new `tree_edit::move_sibling`.

## [0.2.0] - 2026-07-02

A general "block model" for containers (quotes and lists), plus list-rendering
fixes. Additive to the public API.

### Added

- Pseudo-leaf / breadcrumb queries in `tree_walk`: `effective_block_type` (the
  effective block type at a path — a container holding a single text paragraph
  collapses to a leaf of the container's kind), `block_breadcrumb` (the
  outermost-to-innermost block-type chain), `container_block_at`, and
  `cursor_in_collapsed_container`. `Editor` exposes `cursor_effective_block_type`
  and `cursor_block_breadcrumb`.
- Container operations in `tree_edit`: `ContainerKind`, `convert_container`
  (quote ↔ list ↔ checklist, in place, at any depth), `dissolve_container` (lift
  a container's children up one level), `merge_adjacent_lists`, `delist_item`
  (lift a list item out into its enclosing container), `convert_list_item_range`
  (carve a contiguous run of items out of a list into a new list of another kind,
  splitting the original into up to three siblings), `split_leaf_continuation`
  (split a list item into a continuation paragraph within the same item), and
  `split_list_entry` (peel a list item's continuation paragraph off into a new
  item of the same list).
  `convert_container` / `dissolve_container` / `delist_item` also handle containers
  nested inside a list item, not just at the top level or in a quote.
- `Editor` block-model methods: `wrap_selection(ContainerKind)` (wrap the
  selection in a new container, preserving inner types), `indent` /
  `insert_continuation`, the "select parent" helpers `cursor_depth`,
  `container_block_at_depth`, `convert_container_at_depth`,
  `dissolve_container_at_depth`, `container_dissolvable_at_depth`, and the menu
  gating helpers `cursor_can_unnest`, `cursor_can_indent`,
  `cursor_can_nest_into_preceding`.
- `Theme::list_indent`: minimum horizontal indent per list nesting level, so a
  cell backend (whose fonts report `font_size == 0`) can still indent nested
  list items. Defaults to `0`, preserving the GUI's one-em-per-level metric.

### Changed

- `set_block_type` / `toggle_quote` now operate on the **pseudo-leaf**: converting
  to a quote (or list) flattens the block instead of nesting it (a heading becomes
  a plain quote), and a single-text container behaves like a leaf so block-type
  changes round-trip. Converting a list *item* to a quote/leaf affects only that
  item (splitting the list); converting between list kinds applies to the whole
  list for a plain cursor, but a selection spanning **several items of one list**
  carves just those items out into a new list of the target kind (splitting the
  original around them). Converting to a list merges with adjacent same-kind lists.
- `outdent_list_item` (`[` / Shift-Tab) also lifts a quote child out of its quote,
  and lifts an item of a checklist nested inside an ordered/unordered list entry
  back out to the outer list's level as a checklist (keeping its checkbox) — the
  inverse of nesting a checklist under a bullet item, instead of delisting it into
  a plain text paragraph. It further lifts a list item whose list sits **directly
  in a quote** out of that quote *keeping its bullet* (splitting the quote around
  it, via the new `exit_quote_list_item`) — the inverse of Tab nesting a list item
  into a preceding quote. Contexts that mean "stop being a list item" (Enter on an
  empty item, toggling a list off) instead use the new
  `outdent_list_item_delisting`, which drops such an item into the quote as a plain
  paragraph. And `indent` nests the selected paragraph(s) into an
  adjacent container — appended to a container immediately before them, or prepended
  to one immediately after — each paragraph becoming a new list item / checklist item
  / quote child. This works both at the document top level and among a quote's
  children (a plain paragraph inside a quote nests into a list that is also inside
  that quote), not just at the top level. (`nest_into_preceding_container` →
  `nest_selection_into_adjacent`; `cursor_can_nest_into_preceding` →
  `can_nest_selection_into_adjacent`; new `tree_edit::add_paragraphs_to_container`,
  `has_adjacent_container`, and `nest_paragraphs_into_adjacent`.)
- `indent_list_item` merges the indented item into whatever ordered/unordered
  sublist already ends the previous item, regardless of kind (a bullet indented
  under an item ending in a numbered sublist joins that numbered sublist, and vice
  versa), instead of starting a second sublist beside it. New
  `indent_list_item_or_merge` additionally lets the *first* item of a top-level
  list that follows another list indent straight into that preceding list (merging
  under its last item), which the editor's `indent` now uses. This also covers a
  *checklist* following an ordered/unordered list: its first item nests under the
  preceding list's last item as a checklist sublist (checkboxes preserved),
  reusing a trailing checklist so a whole selected run collects into one sublist
  rather than staircasing. And when a list's first item follows a **quote** instead
  of another list, `indent_list_item_or_merge` now nests that item *into* the quote
  while keeping it a list item — as an entry of a list child of the quote (joining a
  trailing list there, else a new list of the same kind) — pruning the outer list if
  it empties, so a bullet item directly below a quote can be pulled into the quote
  with Tab and stay a bullet.

### Fixed

- `insert_newline` (Enter) in an empty paragraph now promotes it one structural
  level per press instead of dissolving its enclosing list item. An empty
  *continuation* paragraph in a multi-paragraph list item splits off into a new
  item (via the new `split_list_entry`) rather than lifting the item's other
  paragraphs out with it; a genuinely empty item still exits its list; and an
  empty quote child now exits the quote as well (previously Enter there created
  another empty quote child). So repeated Enter walks an empty leaf out one
  container at a time.
- Nested list items now indent per level in a cell backend (the renderer used the
  font `font_size` as the per-level step, which cell backends force to `0`, so
  nesting collapsed flat). See `Theme::list_indent`.
- Content inside a list (continuation paragraphs, code blocks) aligns with the
  item's text rather than a fixed bullet width, and ordered-list number padding is
  computed across the whole list — fixing misaligned continuations and
  inconsistent padding in numbered lists with two-digit numbers.

## [0.1.0] - 2026-07-01

Initial release — the rendering-agnostic editing and layout core carved out of
the [Piki](https://github.com/roblillack/piki) editor so it can be shared
across multiple tools.

### Added

- `Editor`: the editing engine. Owns the authoritative `tdoc::Document` tree
  plus cursor/selection state and performs every mutation — typing, styling,
  structural edits, and undo/redo.
- `Renderer`: a two-phase layout/paint engine. Layout turns the document plus
  font metrics into positioned lines, runs, and table grids; paint walks the
  layout and emits drawing primitives. Owns the view state a host needs —
  viewport/scroll, cursor blink, link hover, search, and hit-testing.
- `RenderContext`: the backend trait a frontend implements to supply real text
  metrics and drawing primitives, keeping the engine independent of any UI
  toolkit.
- insta-based SVG snapshot tests run under both proportional and monospace
  metric regimes, plus layout/edit performance benchmarks.

<!-- next-url -->
[Unreleased]: https://github.com/roblillack/rutle/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/roblillack/rutle/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/roblillack/rutle/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/roblillack/rutle/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/roblillack/rutle/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/roblillack/rutle/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/roblillack/rutle/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/roblillack/rutle/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/roblillack/rutle/compare/v0.3.2...v0.4.0
[0.3.2]: https://github.com/roblillack/rutle/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/roblillack/rutle/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/roblillack/rutle/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/roblillack/rutle/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/roblillack/rutle/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/roblillack/rutle/releases/tag/v0.1.0
