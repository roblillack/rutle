// Renderer — rutle's layout + paint layer (layers 2 & 3).
//
// Lays a `tdoc::Document` out against a backend-agnostic `RenderContext` (the
// layout phase, `layout_*`) and paints the result (`draw_*`). Also owns the
// view state a host needs: viewport/scroll, cursor blink, link hover, search,
// and hit-testing. Completely decoupled from markdown syntax.

use super::editor::*;
use super::footnotes;
use super::reveal::{RevealReconciler, RevealStyle, item_reveal_styles, reveal_styles};
use super::structured_document::*;
use super::tree_edit;
use super::tree_path::{DocumentPosition, PathSegment, TreePath};
use super::tree_walk::{self, LeafInfo};
use crate::render_context::CaretLean;
use crate::render_context::FontStyle;
use crate::render_context::FontType;
use crate::render_context::RenderContext;
use crate::render_context::{RevealTag, RevealTagKind};
use crate::theme::{FontSettings, Theme};
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use tdoc::{AlertKind, Alignment, Paragraph};
use unicode_segmentation::UnicodeSegmentation;

/// A search match in the document
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Block index where the match starts
    pub block_index: usize,
    /// Character offset within the block where match starts
    pub start_offset: usize,
    /// Character offset within the block where match ends (exclusive)
    pub end_offset: usize,
    /// Row and column of the table cell the match is in, if the block is a table.
    /// The offsets are within the text of the cell then.
    pub cell: Option<(usize, usize)>,
}

/// Layout information for a rendered line
#[derive(Debug, Clone)]
pub struct LayoutLine {
    /// Y position of the line's baseline
    y: i32,
    /// Height of the line
    height: i32,
    /// Default x position for the cursor when the line has no text runs
    base_x: i32,
    /// Block index this line belongs to
    block_index: usize,
    /// Character offset range within the block [start, end)
    char_start: usize,
    char_end: usize,
    /// Preferred visual end offset for cursor placement
    visual_char_end: usize,
    /// Visual elements on this line
    runs: Vec<VisualRun>,
}

impl LayoutLine {
    /// How many reveal tags the line has at `offset`.
    fn reveal_tags_at(&self, offset: usize) -> usize {
        self.runs
            .iter()
            .filter(|run| run.reveal_tag.is_some() && run.char_range.0 == offset)
            .count()
    }
}

impl LayoutLine {}

/// Geometry for drawing a table's grid lines and header fills. Computed during
/// layout and consumed by `draw`. Coordinates are in layout space (relative to
/// the widget's content origin, before scroll translation).
#[derive(Debug, Clone)]
struct TableLayout {
    /// Document block index of the table.
    block_index: usize,
    /// X of each vertical grid line, left to right (length = columns + 1).
    col_x: Vec<i32>,
    /// Y of each horizontal grid line, top to bottom (length = rows + 1).
    row_y: Vec<i32>,
}

/// Geometry for painting a horizontal rule. A rule has no runs to draw from, so
/// layout records its span here and `draw` paints it. Coordinates are in layout
/// space (relative to the widget's content origin, before scroll translation).
#[derive(Debug, Clone)]
struct RuleLayout {
    /// Left edge of the rule (the enclosing block's content column).
    x: i32,
    /// Width of the rule's content column.
    width: i32,
    /// Top of the row the rule was given.
    y: i32,
    /// Height of that row; the rule is centered within it.
    height: i32,
}

/// An alert around a leaf.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AlertBar {
    /// Which of the quotes around the leaf it is, starting with the outermost one.
    level: usize,
    /// The length of its path.
    depth: usize,
    color: u32,
}

/// How far a leaf and what is around it are indented, relative to the content.
#[derive(Debug)]
struct Indentation {
    /// Where the innermost quote or alert around the leaf starts, without its lists.
    start_x: i32,
    /// Where the marker of the innermost list goes, if there is one inside that quote.
    label_x: i32,
    /// Where the text of the leaf starts.
    interior_x: i32,
    /// The bars of the quotes around it, outermost first.
    bars: Vec<i32>,
    /// Where the markers in [`LeafInfo::quote_markers`] go, and the bar next to each.
    quote_markers: Vec<(i32, usize)>,
}

/// The marker of a list item that starts with a quote. It isn't a part of the first line
/// of the quote, which can be below the title of an alert.
#[derive(Clone, Debug, PartialEq)]
struct QuoteMarker {
    block_index: usize,
    /// Which of the bars it is in front of, starting with the outermost one.
    level: usize,
    x: i32,
    text: String,
}

/// The title above the first leaf of an alert. It is not part of the text, so the caret
/// can't get there. Relative to the content.
#[derive(Clone, Debug, PartialEq)]
struct AlertTitle {
    block_index: usize,
    /// See [`AlertBar::level`].
    level: usize,
    x: i32,
    y: i32,
    text: String,
}

/// The footnotes below the text, relative to the content. As they are drawn by a renderer
/// of their own, neither the caret nor the mouse can get there.
struct FootnoteArea {
    /// The line between the text and the footnotes.
    separator_y: i32,
    y: i32,
    renderer: Box<Renderer>,
}

/// Finalize the current visual line: record its char range and wrap flag, then
/// move it into `lines`. Shared by the wrapping engine and `push_token_wrapped`.
fn push_line(
    lines: &mut Vec<Vec<VisualRun>>,
    ranges: &mut Vec<(usize, usize)>,
    wraps: &mut Vec<bool>,
    current_line: &mut Vec<VisualRun>,
    default_offset: usize,
    wrapped: bool,
) {
    let (start, end) = if let Some(first) = current_line.first() {
        let last_end = current_line
            .last()
            .map(|r| r.char_range.1)
            .unwrap_or(first.char_range.1);
        (first.char_range.0, last_end)
    } else {
        (default_offset, default_offset)
    };
    ranges.push((start, end));
    wraps.push(wrapped);
    lines.push(std::mem::take(current_line));
}

/// Wrap to the next line if something `fit_width` wide, about to be placed at
/// `char_offset`, doesn't fit on the current one.
///
/// Lines only break at whitespace. Where there is none in front of what is about
/// to be placed, as between a link and the comma after it, the word it continues
/// moves to the next line with it: everything since the last whitespace. Only a
/// word that is too long for a line of its own is broken there.
#[allow(clippy::too_many_arguments)]
fn wrap_to_fit(
    lines: &mut Vec<Vec<VisualRun>>,
    line_ranges: &mut Vec<(usize, usize)>,
    line_wraps: &mut Vec<bool>,
    current_line: &mut Vec<VisualRun>,
    current_x: &mut i32,
    current_y: &mut i32,
    start_x: i32,
    width: i32,
    line_height: i32,
    char_offset: usize,
    fit_width: i32,
) {
    if *current_x + fit_width <= start_x + width || *current_x <= start_x {
        return;
    }
    // Reveal tags are no text, so whether the line can break next to one is up to
    // the text in front of it.
    let is_text = |run: &VisualRun| run.char_range.0 < run.char_range.1;
    let mut word_start = current_line.len();
    while let Some(last) = current_line[..word_start].iter().rposition(is_text) {
        if current_line[last].text.ends_with(char::is_whitespace) {
            break;
        }
        word_start = last;
    }
    let mut word = Vec::new();
    if current_line[..word_start].iter().any(is_text)
        && let Some(first) = current_line.get(word_start)
        && *current_x - first.x + fit_width <= width
    {
        word = current_line.split_off(word_start);
    }
    push_line(
        lines,
        line_ranges,
        line_wraps,
        current_line,
        char_offset,
        true,
    );
    let shift = word.first().map_or(*current_x, |run| run.x) - start_x;
    for run in &mut word {
        run.x -= shift;
    }
    *current_x -= shift;
    *current_y += line_height;
    *current_line = word;
}

/// Build a [`VisualRun`] for content text with the given resolved style.
fn run_from_style(
    text: RunText,
    x: i32,
    width: i32,
    char_range: (usize, usize),
    inline_index: usize,
    block_idx: usize,
    style: ResolvedRunStyle,
) -> VisualRun {
    VisualRun {
        text,
        x,
        width,
        font_type: style.font_type,
        font_style: style.font_style,
        font_size: style.font_size,
        font_color: style.font_color,
        background_color: style.background_color,
        underline: style.underline,
        strikethrough: style.strikethrough,
        block_index: block_idx,
        char_range,
        table_cell: None,
        inline_index: Some(inline_index),
        replaced: false,
        checklist: None,
        reveal_tag: None,
    }
}

/// Place a single token (a word or a whole link) onto the current line, wrapping
/// to the next line when it doesn't fit. Its widths come measured, by
/// [`measure_token`].
///
/// When `break_long_words` is set and the token is wider than a full line, it is
/// split greedily at character boundaries so it can never bleed past the
/// available width — needed for narrow table cells. With the flag off, behavior
/// is identical to the original word wrapper (wrap once, then place whole).
#[allow(clippy::too_many_arguments)]
fn push_token_wrapped(
    ctx: &mut dyn RenderContext,
    lines: &mut Vec<Vec<VisualRun>>,
    line_ranges: &mut Vec<(usize, usize)>,
    line_wraps: &mut Vec<bool>,
    current_line: &mut Vec<VisualRun>,
    current_x: &mut i32,
    current_y: &mut i32,
    start_x: i32,
    width: i32,
    line_height: i32,
    break_long_words: bool,
    source: &Arc<str>,
    range: std::ops::Range<usize>,
    (token_width, fit_width): (i32, i32),
    char_base: usize,
    inline_index: usize,
    block_idx: usize,
    style: ResolvedRunStyle,
) {
    let (font, fstyle, size) = (style.font_type, style.font_style, style.font_size);
    let offset = range.start;
    let text = &source[range];
    // The part of the token from byte `from` to `to`, as the text of a run.
    let cut = |from: usize, to: usize| RunText::slice(source, offset + from..offset + to);

    let must_break = break_long_words && width > 0 && token_width > width;
    if !must_break {
        // Wrap to the next line if it doesn't fit and we're not already at the
        // line start, then place the whole token.
        wrap_to_fit(
            lines,
            line_ranges,
            line_wraps,
            current_line,
            current_x,
            current_y,
            start_x,
            width,
            line_height,
            char_base,
            fit_width,
        );
        current_line.push(run_from_style(
            cut(0, text.len()),
            *current_x,
            token_width,
            (char_base, char_base + text.len()),
            inline_index,
            block_idx,
            style,
        ));
        *current_x += token_width;
        return;
    }

    // The token is wider than a full line: break it greedily, character by
    // character, so it can never overflow into the neighbouring column.
    let indices: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let char_count = indices.len();
    let byte_end_of = |k: usize| {
        if k + 1 < char_count {
            indices[k + 1]
        } else {
            text.len()
        }
    };

    let mut seg_start = 0usize;
    let mut k = 0usize;
    while k < char_count {
        // Grow the chunk while it still fits from the current x.
        let mut fit_end = seg_start;
        let mut fit_k = k;
        while fit_k < char_count {
            let cand_end = byte_end_of(fit_k);
            let w = ctx.text_width(&text[seg_start..cand_end], font, fstyle, size) as i32;
            if *current_x + w > start_x + width {
                break;
            }
            fit_end = cand_end;
            fit_k += 1;
        }

        if fit_end > seg_start {
            let chunk = &text[seg_start..fit_end];
            let w = ctx.text_width(chunk, font, fstyle, size) as i32;
            current_line.push(run_from_style(
                cut(seg_start, fit_end),
                *current_x,
                w,
                (char_base + seg_start, char_base + fit_end),
                inline_index,
                block_idx,
                style,
            ));
            *current_x += w;
            seg_start = fit_end;
            k = fit_k;
        } else if *current_x == start_x {
            // Not even one character fits on a fresh line (column narrower than a
            // glyph). Force one through to guarantee forward progress.
            let cand_end = byte_end_of(k);
            let chunk = &text[seg_start..cand_end];
            let w = ctx.text_width(chunk, font, fstyle, size) as i32;
            current_line.push(run_from_style(
                cut(seg_start, cand_end),
                *current_x,
                w,
                (char_base + seg_start, char_base + cand_end),
                inline_index,
                block_idx,
                style,
            ));
            *current_x += w;
            seg_start = cand_end;
            k += 1;
        }

        // More to place: wrap to the next line.
        if seg_start < text.len() {
            push_line(
                lines,
                line_ranges,
                line_wraps,
                current_line,
                char_base + seg_start,
                true,
            );
            *current_x = start_x;
            *current_y += line_height;
        }
    }
}

/// The widths of `text`, a token, in `style`: whole, and the width that decides
/// whether it fits on a line.
///
/// A token carries its trailing whitespace. When `defer_trailing_space` is set,
/// that space must not push the wrap decision: a word whose glyphs fit belongs on
/// this line even when its trailing space would spill past the edge (the space
/// is then invisible at the line end). Testing the trimmed width mirrors classic
/// Pure, which held the inter-word space pending and dropped it at the break. Off
/// by default so pixel backends keep wrapping on the full token width.
fn measure_token(
    ctx: &mut dyn RenderContext,
    text: &str,
    style: &ResolvedRunStyle,
    defer_trailing_space: bool,
) -> (i32, i32) {
    let (font, fstyle, size) = (style.font_type, style.font_style, style.font_size);
    let width = ctx.text_width(text, font, fstyle, size) as i32;
    if !defer_trailing_space {
        return (width, width);
    }
    let trimmed = text.trim_end_matches(|c: char| c.is_whitespace());
    if trimmed.len() == text.len() {
        (width, width)
    } else {
        (width, ctx.text_width(trimmed, font, fstyle, size) as i32)
    }
}

/// A word of a text run, with the whitespace after it, and its widths (see
/// [`measure_token`]).
#[derive(Clone, Copy, Debug)]
struct MeasuredToken {
    /// Byte range within the run's text.
    start: u32,
    end: u32,
    widths: (i32, i32),
}

/// A text run split into words and measured. No width of the layout changes
/// any of it, so a run is measured once and laid out at any width from this.
#[derive(Clone, Copy, Debug)]
struct MeasuredText<'a> {
    /// The run's text, which the runs laid out of it are cut from.
    source: &'a Arc<str>,
    /// The whitespace the run starts with: where it ends, and its width.
    leading: Option<(usize, i32)>,
    tokens: &'a [MeasuredToken],
}

/// Split `text` into words, each with the whitespace after it but a newline,
/// and measure them in `style`: the words onto `tokens`, and the whitespace
/// the run starts with returned.
fn measure_styled_text(
    ctx: &mut dyn RenderContext,
    text: &str,
    style: &ResolvedRunStyle,
    defer_trailing_space: bool,
    tokens: &mut Vec<MeasuredToken>,
) -> Option<(usize, i32)> {
    let space_end = text
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map_or(text.len(), |(i, _)| i);
    let leading = (space_end > 0).then(|| {
        let space_width = ctx.text_width(
            &text[..space_end],
            style.font_type,
            style.font_style,
            style.font_size,
        ) as i32;
        (space_end, space_width)
    });

    let mut word_start = 0;
    let mut in_word = false;
    for (i, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        let is_whitespace = ch.is_whitespace();
        if in_word && (is_whitespace || i == text.len()) {
            // End of word: it takes the whitespace after it along, up to a newline.
            let word_end = text[i..]
                .char_indices()
                .find(|&(_, c)| !c.is_whitespace() || c == '\n')
                .map_or(text.len(), |(j, _)| i + j);
            tokens.push(MeasuredToken {
                start: word_start as u32,
                end: word_end as u32,
                widths: measure_token(
                    ctx,
                    &text[word_start..word_end],
                    style,
                    defer_trailing_space,
                ),
            });
            in_word = false;
        } else if !in_word && !is_whitespace {
            word_start = i;
            in_word = true;
        }
    }
    leading
}

/// A text run of a block measured, with what it was measured as: found again
/// by where the run starts in its leaf, how long it is and the font it is set
/// in.
#[derive(Clone, Debug)]
struct MeasuredRun {
    char_base: usize,
    len: usize,
    font: (FontType, FontStyle, u8),
    defer_trailing_space: bool,
    /// Measured as one token, not split into words: a link set flat.
    whole: bool,
    /// The run's text, shared by the runs a layout cuts from it.
    source: Arc<str>,
    leading: Option<(usize, i32)>,
    /// Its words, in [`BlockMeasures::tokens`].
    tokens: std::ops::Range<usize>,
}

/// The text runs of a block, measured — kept across layouts (see
/// `Renderer::measured_runs`). Cleared rather than dropped when the document
/// changes, so measuring it again reuses the room.
#[derive(Clone, Debug, Default)]
struct BlockMeasures {
    runs: Vec<MeasuredRun>,
    tokens: Vec<MeasuredToken>,
}

impl BlockMeasures {
    fn clear(&mut self) {
        self.runs.clear();
        self.tokens.clear();
    }
}

/// Where a layout of a block's content finds its text runs measured: the
/// block's kept measures, and where the next run looked up likely is in them —
/// a layout looks the runs up in the order it measured them. Without kept
/// measures, each run is measured on its own.
struct RunCache<'c> {
    block: Option<&'c mut BlockMeasures>,
    next: usize,
    scratch: BlockMeasures,
}

impl RunCache<'_> {
    /// `text`, the run starting at `char_base` in its leaf, measured in `style`:
    /// as measured before, or now.
    fn measured(
        &mut self,
        ctx: &mut dyn RenderContext,
        text: &str,
        char_base: usize,
        style: &ResolvedRunStyle,
        defer_trailing_space: bool,
    ) -> MeasuredText<'_> {
        self.find_or_measure(ctx, text, char_base, style, defer_trailing_space, false)
    }

    /// `text`, the run starting at `char_base` in its leaf, measured as one
    /// token (see [`measure_token`]): as measured before, or now.
    fn measured_token(
        &mut self,
        ctx: &mut dyn RenderContext,
        text: &str,
        char_base: usize,
        style: &ResolvedRunStyle,
        defer_trailing_space: bool,
    ) -> MeasuredText<'_> {
        self.find_or_measure(ctx, text, char_base, style, defer_trailing_space, true)
    }

    fn find_or_measure(
        &mut self,
        ctx: &mut dyn RenderContext,
        text: &str,
        char_base: usize,
        style: &ResolvedRunStyle,
        defer_trailing_space: bool,
        whole: bool,
    ) -> MeasuredText<'_> {
        let font = (style.font_type, style.font_style, style.font_size);
        let block = match self.block.as_deref_mut() {
            Some(block) => block,
            None => {
                self.scratch.clear();
                &mut self.scratch
            }
        };
        let matches = |run: &MeasuredRun| {
            run.char_base == char_base
                && run.len == text.len()
                && run.font == font
                && run.defer_trailing_space == defer_trailing_space
                && run.whole == whole
        };
        let found = if block.runs.get(self.next).is_some_and(matches) {
            Some(self.next)
        } else {
            block.runs.iter().position(matches)
        };
        let index = found.unwrap_or_else(|| {
            let start = block.tokens.len();
            let leading = if whole {
                block.tokens.push(MeasuredToken {
                    start: 0,
                    end: text.len() as u32,
                    widths: measure_token(ctx, text, style, defer_trailing_space),
                });
                None
            } else {
                measure_styled_text(ctx, text, style, defer_trailing_space, &mut block.tokens)
            };
            block.runs.push(MeasuredRun {
                char_base,
                len: text.len(),
                font,
                defer_trailing_space,
                whole,
                source: Arc::from(text),
                leading,
                tokens: start..block.tokens.len(),
            });
            block.runs.len() - 1
        });
        self.next = index + 1;
        let run = &block.runs[index];
        MeasuredText {
            source: &run.source,
            leading: run.leading,
            tokens: &block.tokens[run.tokens.clone()],
        }
    }
}

/// Word-wrap one styled text run, `measured` already, onto the running line(s):
/// emit any leading whitespace as its own run, then place each word (with its
/// trailing whitespace) via [`push_token_wrapped`]. Shared by the plain-text path
/// and the per-span link path so links keep each span's own weight/slant while
/// the wrapping stays identical. `char_base` is the byte offset of `text` within
/// the leaf; `inline_index` is the owning inline element's index in the block.
#[allow(clippy::too_many_arguments)]
fn layout_styled_text(
    ctx: &mut dyn RenderContext,
    lines: &mut Vec<Vec<VisualRun>>,
    line_ranges: &mut Vec<(usize, usize)>,
    line_wraps: &mut Vec<bool>,
    current_line: &mut Vec<VisualRun>,
    current_x: &mut i32,
    current_y: &mut i32,
    start_x: i32,
    width: i32,
    line_height: i32,
    break_long_words: bool,
    measured: MeasuredText<'_>,
    char_base: usize,
    inline_index: usize,
    block_idx: usize,
    style: ResolvedRunStyle,
) {
    if let Some((space_end, space_width)) = measured.leading {
        current_line.push(VisualRun {
            text: RunText::slice(measured.source, 0..space_end),
            x: *current_x,
            width: space_width,
            font_type: style.font_type,
            font_style: style.font_style,
            font_size: style.font_size,
            font_color: style.font_color,
            background_color: style.background_color,
            underline: style.underline,
            strikethrough: style.strikethrough,
            block_index: block_idx,
            char_range: (char_base, char_base + space_end),
            table_cell: None,
            inline_index: Some(inline_index),
            replaced: false,
            checklist: None,
            reveal_tag: None,
        });
        *current_x += space_width;
    }
    for token in measured.tokens {
        let (start, end) = (token.start as usize, token.end as usize);
        push_token_wrapped(
            ctx,
            lines,
            line_ranges,
            line_wraps,
            current_line,
            current_x,
            current_y,
            start_x,
            width,
            line_height,
            break_long_words,
            measured.source,
            start..end,
            token.widths,
            char_base + start,
            inline_index,
            block_idx,
            style,
        );
    }
}

/// Horizontal padding between a drawn reveal tag's label and the box around it,
/// and the width of the box's pointed end — both scaled off the tag's font size
/// so the shape keeps its proportions. Shared by layout (which sizes the run)
/// and paint (which insets the label), so the two always agree.
fn reveal_tag_metrics(font_size: u8) -> (i32, i32) {
    let pad = (font_size as i32 * 3 / 10).max(3);
    let point = (font_size as i32 * 4 / 10).max(4);
    (pad, point)
}

/// Vertical placement of a drawn reveal tag on its line, as `(box top, box
/// height)`. The label rests on the line's text baseline — `baseline` pixels
/// below `line_top`, which is the *block's* font size, not the tag's — so a tag
/// in a heading sits on the words it marks instead of floating at the top of the
/// taller line. The box wraps the label from just above its ascent to just below
/// its descent, capped to the line so tags on consecutive lines stay separate.
fn reveal_tag_box(
    line_top: i32,
    line_height: i32,
    baseline: i32,
    font_size: i32,
    descent: i32,
) -> (i32, i32) {
    let height = (font_size + descent - 1).min(line_height - 1);
    (line_top + baseline - font_size + 1, height)
}

/// Place a reveal-codes tag onto the current line as a zero-document-width,
/// cursor-skipped run, wrapping to the next line if it doesn't fit. The tag
/// occupies visual space — so following text wraps and the caret lands past it —
/// but spans no document text: its `char_range` is the empty
/// `(char_offset, char_offset)` and it carries no `inline_index`, which is
/// exactly the shape the cursor/column logic skips.
///
/// `shape` is `None` for a text tag (`label` already carries the `[Bold>`
/// brackets) and `Some(kind)` for a drawn one (`label` is the bare name, the run
/// is widened by the box's padding and point, and the run remembers `baseline` —
/// the block's font size — so paint can sit the box on the text's baseline).
#[allow(clippy::too_many_arguments)]
fn push_reveal_tag(
    ctx: &mut dyn RenderContext,
    lines: &mut Vec<Vec<VisualRun>>,
    line_ranges: &mut Vec<(usize, usize)>,
    line_wraps: &mut Vec<bool>,
    current_line: &mut Vec<VisualRun>,
    current_x: &mut i32,
    current_y: &mut i32,
    start_x: i32,
    width: i32,
    line_height: i32,
    label: &str,
    shape: Option<RevealTagKind>,
    baseline: i32,
    char_offset: usize,
    block_idx: usize,
    style: ResolvedRunStyle,
) {
    let mut tag_width =
        ctx.text_width(label, style.font_type, style.font_style, style.font_size) as i32;
    if shape.is_some() {
        let (pad, point) = reveal_tag_metrics(style.font_size);
        tag_width += 2 * pad + point;
    }
    wrap_to_fit(
        lines,
        line_ranges,
        line_wraps,
        current_line,
        current_x,
        current_y,
        start_x,
        width,
        line_height,
        char_offset,
        tag_width,
    );
    current_line.push(VisualRun {
        text: label.into(),
        x: *current_x,
        width: tag_width,
        font_type: style.font_type,
        font_style: style.font_style,
        font_size: style.font_size,
        font_color: style.font_color,
        background_color: style.background_color,
        underline: style.underline,
        strikethrough: style.strikethrough,
        block_index: block_idx,
        char_range: (char_offset, char_offset),
        table_cell: None,
        inline_index: None,
        replaced: false,
        checklist: None,
        reveal_tag: Some(match shape {
            Some(kind) => RevealTagRun::Shape { kind, baseline },
            None => RevealTagRun::Text,
        }),
    });
    *current_x += tag_width;
}

/// Emit the reveal tags at one boundary: end tags (innermost first) then start
/// tags (outermost first), all at `char_offset`, resting on the block's
/// `baseline`. `text_tags` picks the classic bracketed text form (`<Bold]` /
/// `[Bold>`) over the drawn tag shapes.
#[allow(clippy::too_many_arguments)]
fn emit_reveal_tags(
    ctx: &mut dyn RenderContext,
    lines: &mut Vec<Vec<VisualRun>>,
    line_ranges: &mut Vec<(usize, usize)>,
    line_wraps: &mut Vec<bool>,
    current_line: &mut Vec<VisualRun>,
    current_x: &mut i32,
    current_y: &mut i32,
    start_x: i32,
    width: i32,
    line_height: i32,
    char_offset: usize,
    block_idx: usize,
    style: ResolvedRunStyle,
    baseline: i32,
    text_tags: bool,
    closes: &[RevealStyle],
    opens: &[RevealStyle],
) {
    let tags = closes
        .iter()
        .map(|s| (s, RevealTagKind::Close))
        .chain(opens.iter().map(|s| (s, RevealTagKind::Open)));
    for (s, kind) in tags {
        let (label, shape) = if text_tags {
            let bracketed = match kind {
                RevealTagKind::Close => format!("<{}]", s.label()),
                RevealTagKind::Open => format!("[{}>", s.label()),
            };
            (bracketed, None)
        } else {
            (s.label().to_string(), Some(kind))
        };
        push_reveal_tag(
            ctx,
            lines,
            line_ranges,
            line_wraps,
            current_line,
            current_x,
            current_y,
            start_x,
            width,
            line_height,
            &label,
            shape,
            baseline,
            char_offset,
            block_idx,
            style,
        );
    }
}

/// Return a copy of inline content with every text run forced to bold. Used for
/// table header cells, which the renderer draws in bold like the tdoc CLI.
fn bolden_inline(content: &[InlineContent]) -> Vec<InlineContent> {
    content
        .iter()
        .map(|item| match item {
            InlineContent::Text(run) => {
                let mut style = run.style;
                style.bold = true;
                InlineContent::Text(TextRun {
                    style,
                    ..run.clone()
                })
            }
            InlineContent::Link { link, content } => InlineContent::Link {
                link: link.clone(),
                content: bolden_inline(content),
            },
            InlineContent::HardBreak => InlineContent::HardBreak,
        })
        .collect()
}

/// Result of [`Renderer::content_line_metrics`]: the data a cell
/// backend needs to report a classic-Pure "content line" number in its status
/// bar without baking layout internals into the app.
pub struct ContentLineMetrics {
    /// Total laid-out content rows (block spacing and decorations excluded).
    pub total_lines: usize,
    /// Zero-based index of the cursor's layout line among all layout lines.
    pub cursor_line_ordinal: Option<usize>,
    /// Index into `Document.paragraphs` of the top-level block holding the cursor.
    pub cursor_root_paragraph: Option<usize>,
}

/// Classic-Pure (top, bottom) block margins, in line-height units, used when
/// `Theme::classic_block_spacing` is on. Only headings and horizontal rules carry
/// margins; every other block relies on the base inter-block gap.
fn classic_margins(block_type: &BlockType) -> (i32, i32) {
    match block_type {
        BlockType::Heading { level: 1 } => (3, 3),
        BlockType::Heading { level: 2 } => (3, 2),
        BlockType::Heading { .. } => (2, 1),
        // Two blank rows either side, matching `tdoc`'s terminal formatter.
        BlockType::HorizontalRule => (2, 2),
        _ => (0, 0),
    }
}

struct InlineContentLayout {
    lines: Vec<Vec<VisualRun>>,
    line_ranges: Vec<(usize, usize)>,
    line_wraps: Vec<bool>,
    y_after: i32,
}

/// How a reveal-codes tag run is painted: as the classic bracketed text
/// (`[Bold>`, for backends that can only place glyphs) or as a drawn box with a
/// pointed end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RevealTagRun {
    Text,
    Shape {
        kind: RevealTagKind,
        /// Distance from the line's top to the baseline the tag rests on (the
        /// block's font size) — see [`reveal_tag_box`].
        baseline: i32,
    },
}

/// Checklist marker rendering metadata
#[derive(Debug, Clone)]
struct ChecklistVisual {
    /// Whether the checklist item is checked
    checked: bool,
    /// Size of the checkbox square in pixels
    box_size: i32,
}

/// The text of a [`VisualRun`]: a slice of the text it was cut from, which
/// all the runs cut from one text share. A layout places a run for every word,
/// and copying each word into a string of its own — and freeing them all at the
/// next layout — was most of the work of laying a long document out again.
#[derive(Clone)]
struct RunText {
    source: Arc<str>,
    start: u32,
    end: u32,
}

impl RunText {
    /// The `range` of `source`.
    fn slice(source: &Arc<str>, range: std::ops::Range<usize>) -> Self {
        debug_assert!(source.is_char_boundary(range.start) && source.is_char_boundary(range.end));
        RunText {
            source: Arc::clone(source),
            start: range.start as u32,
            end: range.end as u32,
        }
    }
}

impl std::ops::Deref for RunText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.source[self.start as usize..self.end as usize]
    }
}

impl From<String> for RunText {
    fn from(text: String) -> Self {
        let source: Arc<str> = text.into();
        let end = source.len();
        RunText::slice(&source, 0..end)
    }
}

impl From<&str> for RunText {
    fn from(text: &str) -> Self {
        RunText::slice(&Arc::from(text), 0..text.len())
    }
}

impl fmt::Debug for RunText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Move the runs of a left-aligned line, so that it is aligned in the space up to
/// `right`. Spaces at the end of the line don't count.
fn align_line(
    ctx: &mut dyn RenderContext,
    line: &mut [VisualRun],
    right: i32,
    alignment: Option<Alignment>,
) {
    if matches!(alignment, None | Some(Alignment::Left)) {
        return;
    }
    let Some(last) = line.iter().rfind(|run| !run.text.trim_end().is_empty()) else {
        return;
    };
    let text = last.text.trim_end();
    let width = if text.len() == last.text.len() {
        last.width
    } else {
        ctx.text_width(text, last.font_type, last.font_style, last.font_size) as i32
    };
    // A word can be wider than the column.
    let free = (right - last.x - width).max(0);
    let offset = match alignment {
        Some(Alignment::Center) => free / 2,
        _ => free,
    };
    for run in line {
        run.x += offset;
    }
}

/// A visual run of text with styling
#[derive(Debug, Clone)]
struct VisualRun {
    /// Display text
    text: RunText,
    /// X position
    x: i32,
    /// Width of the text
    width: i32,
    /// Block index this belongs to
    block_index: usize,
    /// Character range within block
    char_range: (usize, usize),
    /// Row and column of the table cell this is in. The range is within it then.
    table_cell: Option<(usize, usize)>,
    /// Inline content index (for link detection)
    inline_index: Option<usize>,
    /// Whether the text is shown instead of the one in the block, which can have another
    /// length. Offsets can only be mapped to the start or the end then.
    replaced: bool,
    /// Checklist rendering info (if this run is a checklist marker)
    checklist: Option<ChecklistVisual>,
    /// Set for a reveal-codes tag run: a zero-document-width decoration the
    /// caret can still step onto (see `cursor_reveal_stop`), painted either as
    /// the classic bracketed text or as a drawn tag box.
    reveal_tag: Option<RevealTagRun>,

    font_type: FontType,
    font_style: FontStyle,
    font_size: u8,
    font_color: u32,
    background_color: Option<u32>,
    underline: bool,
    strikethrough: bool,
    // Highlight not necessary, as we'll have a non-None background_color for that
}

impl VisualRun {
    /// The part of the text that shows the `range` of the block's text, relative to the
    /// start of the run.
    fn shown(&self, range: Range<usize>) -> Range<usize> {
        let len = self.text.len();
        if self.replaced {
            return if range.is_empty() { 0..0 } else { 0..len };
        }
        range.start.min(len)..range.end.min(len)
    }
}

const SUPERSCRIPTS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];

fn superscript(number: usize) -> String {
    let digits = number.to_string();
    let digits = digits.bytes().map(|digit| digit - b'0');
    digits.map(|digit| SUPERSCRIPTS[digit as usize]).collect()
}

#[derive(Clone, Copy)]
struct ResolvedRunStyle {
    font_type: FontType,
    font_style: FontStyle,
    font_size: u8,
    font_color: u32,
    background_color: Option<u32>,
    underline: bool,
    strikethrough: bool,
    // Highlight not necessary, as we'll have a non-None background_color for that
}

/// Lays out and paints a [`tdoc::Document`], and owns the interaction/view
/// state (viewport, scroll, cursor, hover, search) a host frontend drives.
pub struct Renderer {
    // Position and size
    x: i32,
    y: i32,
    w: i32,
    h: i32,

    // Editor (contains document and cursor)
    editor: Editor,

    // Layout cache
    layout_lines: Vec<LayoutLine>,
    // Grid geometry for table blocks, parallel to layout_lines (cell text lives
    // in layout_lines; borders/header fills are drawn from this).
    table_layouts: Vec<TableLayout>,
    // Geometry for horizontal-rule blocks. A rule has no runs, so its layout line
    // is empty (it exists only to make the rule a cursor stop) and the rule itself
    // is painted from this.
    rule_layouts: Vec<RuleLayout>,
    // The leaves of the current layout frame, in document order. `block_index` on
    // layout lines/runs is an index into this (a transient projection of the
    // authoritative tdoc tree, rebuilt every layout — not a parallel document model).
    layout_leaves: Vec<LeafInfo>,
    // The renderable block for each leaf, parallel to `layout_leaves`.
    layout_blocks: Vec<Block>,
    // The x-position (relative to `self.x`) of each enclosing quote bar for every
    // leaf, outermost→innermost; empty for leaves outside a quote. Parallel to
    // `layout_leaves`. Precomputed at layout time because a bar's column depends on
    // the leaf's interleaved list nesting (see `indentation`).
    layout_leaf_bars: Vec<Vec<i32>>,
    // The alerts around each leaf, outer ones first. They have a bar in `layout_leaf_bars`.
    layout_leaf_alerts: Vec<Vec<AlertBar>>,
    alert_titles: Vec<AlertTitle>,
    quote_markers: Vec<QuoteMarker>,
    // The footnotes below the text, if they are shown.
    footnotes: Option<FootnoteArea>,
    // Their numbers there by key, which are what references to them look like.
    footnote_numbers: HashMap<String, usize>,
    // Whether this shows the footnotes of another renderer.
    is_footnotes: bool,
    // The edit revision `layout_leaves`/`layout_blocks` were projected at. The
    // projection depends on the document alone, so a layout for another width
    // or theme reuses it as long as the document hasn't been handed out for
    // editing since — for a long document, a good part of a layout.
    projected_revision: Option<u64>,
    // The text runs of each block, parallel to `layout_blocks`, split into words
    // and measured. A word is as wide at any width, so a layout for another width
    // — a window being resized — only places the words again. Dropped along with
    // the projection, and with the theme (`set_theme`) or the fonts
    // (`invalidate_measurements`), whose sizes they were measured in.
    measured_runs: Vec<BlockMeasures>,
    measurements_valid: bool,
    layout_valid: bool,
    // Monotonic counter bumped every time mutable access to the editor is handed
    // out (i.e. on every potential document mutation). Consumers key derived,
    // document-wide caches (word counts, outlines, …) off this so they only
    // recompute after an actual edit — not on every cursor move or redraw.
    edit_revision: u64,

    // Scrolling
    scroll_offset: i32,

    // Cursor display
    cursor_visible: bool,
    // Cursor blink state
    blink_on: bool,
    blink_period_ms: u64,
    // Most recent elapsed-ms value seen by `tick`; used as the time base when
    // re-anchoring the blink cycle on cursor movement.
    last_tick_ms: u64,
    // Elapsed-ms value at which the current blink cycle started (its "on" phase).
    blink_anchor_ms: u64,

    // Link hover state: the leaf path + inline index of the hovered link.
    hovered_link: Option<(TreePath, usize)>,

    // Sticky horizontal position for vertical navigation across proportional fonts
    cursor_preferred_line_offset: Option<usize>,

    // Search state
    search_term: String,
    search_matches: Vec<SearchMatch>,
    search_current_index: Option<usize>,

    // Theme
    theme: Theme,
}

/// Moves the cursor and changes the selection of an [`Editor`], but can't change its
/// document. Everything else about the editor can be read. See [`Renderer::cursor_mut`].
pub struct CursorMut<'a>(&'a mut Editor);

impl std::ops::Deref for CursorMut<'_> {
    type Target = Editor;

    fn deref(&self) -> &Editor {
        self.0
    }
}

impl CursorMut<'_> {
    /// See [`Editor::move_cursor_left`].
    pub fn move_cursor_left(&mut self) {
        self.0.move_cursor_left();
    }

    /// See [`Editor::move_cursor_right`].
    pub fn move_cursor_right(&mut self) {
        self.0.move_cursor_right();
    }

    /// See [`Editor::move_word_left`].
    pub fn move_word_left(&mut self) {
        self.0.move_word_left();
    }

    /// See [`Editor::move_word_right`].
    pub fn move_word_right(&mut self) {
        self.0.move_word_right();
    }

    /// See [`Editor::move_cursor_left_extend`].
    pub fn move_cursor_left_extend(&mut self) {
        self.0.move_cursor_left_extend();
    }

    /// See [`Editor::move_cursor_right_extend`].
    pub fn move_cursor_right_extend(&mut self) {
        self.0.move_cursor_right_extend();
    }

    /// See [`Editor::move_word_left_extend`].
    pub fn move_word_left_extend(&mut self) {
        self.0.move_word_left_extend();
    }

    /// See [`Editor::move_word_right_extend`].
    pub fn move_word_right_extend(&mut self) {
        self.0.move_word_right_extend();
    }

    /// See [`Editor::move_paragraph_up`].
    pub fn move_paragraph_up(&mut self) {
        self.0.move_paragraph_up();
    }

    /// See [`Editor::move_paragraph_down`].
    pub fn move_paragraph_down(&mut self) {
        self.0.move_paragraph_down();
    }

    /// See [`Editor::move_paragraph_up_extend`].
    pub fn move_paragraph_up_extend(&mut self) {
        self.0.move_paragraph_up_extend();
    }

    /// See [`Editor::move_paragraph_down_extend`].
    pub fn move_paragraph_down_extend(&mut self) {
        self.0.move_paragraph_down_extend();
    }

    /// See [`Editor::select_parent_block`].
    pub fn select_parent_block(&mut self) -> bool {
        self.0.select_parent_block()
    }

    /// See [`Editor::select_child_block`].
    pub fn select_child_block(&mut self) -> bool {
        self.0.select_child_block()
    }

    /// See [`Editor::select_sibling_block`].
    pub fn select_sibling_block(&mut self, forward: bool) -> bool {
        self.0.select_sibling_block(forward)
    }

    /// See [`Editor::clear_selection`].
    pub fn clear_selection(&mut self) {
        self.0.clear_selection();
    }

    /// See [`Editor::select_all`].
    pub fn select_all(&mut self) {
        self.0.select_all();
    }

    /// See [`Editor::set_cursor`].
    pub fn set_cursor(&mut self, pos: DocumentPosition) {
        self.0.set_cursor(pos);
    }

    /// See [`Editor::extend_selection_to`].
    pub fn extend_selection_to(&mut self, pos: DocumentPosition) {
        self.0.extend_selection_to(pos);
    }

    /// See [`Editor::select_word_at`].
    pub fn select_word_at(&mut self, pos: DocumentPosition) {
        self.0.select_word_at(pos);
    }

    /// See [`Editor::select_line_at`].
    pub fn select_line_at(&mut self, pos: DocumentPosition) {
        self.0.select_line_at(pos);
    }

    /// See [`Editor::set_cursor_with_affinity`].
    pub fn set_cursor_with_affinity(&mut self, pos: DocumentPosition, affinity: Affinity) {
        self.0.set_cursor_with_affinity(pos, affinity);
    }

    /// See [`Editor::set_selection`].
    pub fn set_selection(&mut self, start: DocumentPosition, end: DocumentPosition) {
        self.0.set_selection(start, end);
    }
}

impl Renderer {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Renderer {
            x,
            y,
            w,
            h,
            editor: Editor::new(),
            layout_lines: Vec::new(),
            table_layouts: Vec::new(),
            rule_layouts: Vec::new(),
            layout_leaves: Vec::new(),
            layout_blocks: Vec::new(),
            projected_revision: None,
            measured_runs: Vec::new(),
            measurements_valid: false,
            layout_leaf_bars: Vec::new(),
            layout_leaf_alerts: Vec::new(),
            alert_titles: Vec::new(),
            footnotes: None,
            footnote_numbers: HashMap::new(),
            is_footnotes: false,
            quote_markers: Vec::new(),
            layout_valid: false,
            edit_revision: 0,
            scroll_offset: 0,
            cursor_visible: true,
            blink_on: true,
            blink_period_ms: 1000, // 1s full period (500ms on/off)
            last_tick_ms: 0,
            blink_anchor_ms: 0,
            hovered_link: None,
            cursor_preferred_line_offset: None,
            search_term: String::new(),
            search_matches: Vec::new(),
            search_current_index: None,
            theme: Theme::default(),
        }
    }

    /// Get the editor
    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    /// Read-only access to the active theme.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Replace the active theme (colors, font settings, and layout metrics such
    /// as `line_height` and padding). Frontends with a different coordinate
    /// system — e.g. a terminal that measures in character cells rather than
    /// pixels — install a theme with cell-appropriate metrics here. Invalidates
    /// the cached layout.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.invalidate_measurements();
    }

    /// Measure the text again at the next layout. A layout for another width
    /// keeps what the text measured at the last one, since the width of a word
    /// doesn't change with it — but it does with the fonts: a frontend whose
    /// [`RenderContext`] measures in other fonts than before, at the same sizes,
    /// calls this. A new theme ([`set_theme`](Self::set_theme)) or document
    /// measures again anyway.
    pub fn invalidate_measurements(&mut self) {
        self.measurements_valid = false;
        self.layout_valid = false;
    }

    /// Get mutable editor. Invalidates the cached layout and bumps the edit
    /// revision, since the caller may mutate the document through the returned
    /// reference.
    pub fn editor_mut(&mut self) -> &mut Editor {
        self.layout_valid = false;
        self.edit_revision += 1;
        &mut self.editor
    }

    /// Move the cursor or change the selection. Unlike [`editor_mut`](Self::editor_mut),
    /// this keeps the layout, which doesn't depend on either, so it is much faster in
    /// long documents.
    pub fn cursor_mut(&mut self) -> CursorMut<'_> {
        CursorMut(&mut self.editor)
    }

    /// A monotonic counter that increments on every [`editor_mut`](Self::editor_mut)
    /// call (every potential document mutation). Cheap to read; use it to guard
    /// expensive document-wide derived state so it is recomputed only after an
    /// edit rather than on every cursor move or frame.
    pub fn edit_revision(&self) -> u64 {
        self.edit_revision
    }

    /// Whether reveal-codes mode is active (inline-style tags shown inline).
    pub fn reveal_codes(&self) -> bool {
        self.editor.reveal_codes()
    }

    /// Enable/disable reveal-codes mode and invalidate the cached layout.
    pub fn set_reveal_codes(&mut self, enabled: bool) {
        self.editor.set_reveal_codes(enabled);
        self.layout_valid = false;
    }

    /// Set scroll offset
    pub fn set_scroll(&mut self, offset: i32) {
        self.scroll_offset = offset.max(0);
    }

    /// Get scroll offset
    pub fn scroll_offset(&self) -> i32 {
        self.scroll_offset
    }

    /// Ensure the cursor's line is visible by adjusting scroll offset
    /// Minimally scrolls to bring the cursor line within the viewport with small margins
    pub fn ensure_cursor_visible(&mut self, ctx: &mut dyn RenderContext) {
        // Ensure layout is up to date
        self.layout(ctx);

        // Get cursor visual position (content coords)
        if let Some((_cx, cy, ch)) = self.get_cursor_visual_position(ctx) {
            let viewport_top = self.scroll_offset;
            let viewport_bottom = self.scroll_offset + self.h;

            // Provide a small comfort margin around the cursor line
            let margin_top = self.theme.cursor_scroll_margin;
            let margin_bottom = self.theme.cursor_scroll_margin;

            let mut new_scroll = self.scroll_offset;

            // If above viewport (with margin), scroll up. The caret can't get to the title
            // of an alert, so that has to be visible as well.
            let line = self.current_line_index_for_cursor();
            let title = line.and_then(|line| self.top_of_titles(line, 0));
            let top = title.map_or(cy, |title| title.min(cy));
            if top < viewport_top + margin_top {
                new_scroll = (top - margin_top).max(0);
            }

            // If below viewport (with margin), scroll down
            if cy + ch > viewport_bottom - margin_bottom {
                new_scroll = (cy + ch + margin_bottom - self.h).max(0);
            }

            // Clamp to content height
            let max_scroll = (self.content_height() - self.h).max(0);

            // There is no other way to get to the footnotes with the keyboard, so show as
            // many as fit in half of the viewport below the last line.
            if self.footnotes.is_some() && line.is_some_and(|l| l + 1 == self.layout_lines.len()) {
                new_scroll = new_scroll.max(max_scroll.min(cy - self.h / 2));
            }
            if new_scroll > max_scroll {
                new_scroll = max_scroll;
            }

            self.scroll_offset = new_scroll;
        }
    }

    /// Get content height
    pub fn content_height(&self) -> i32 {
        if let Some(footnotes) = &self.footnotes {
            let height = footnotes.renderer.content_height();
            return footnotes.y + height + self.theme.padding_vertical;
        }
        if let Some(last_line) = self.layout_lines.last() {
            last_line.y + last_line.height + self.theme.padding_vertical
        } else {
            0
        }
    }

    /// Resize the widget.
    ///
    /// Only the width affects layout (it drives wrapping); `x`/`y` merely
    /// translate the drawing origin and `h` only bounds the viewport. The
    /// layout cache is therefore invalidated solely when the width changes —
    /// callers that re-issue the same geometry every frame (the editor redraw
    /// loop does) keep their cached layout and pay nothing.
    pub fn resize(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if self.w != w {
            self.layout_valid = false;
        }
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
    }

    /// Set horizontal padding (for write room mode). Idempotent: re-setting the
    /// current padding is a no-op and preserves the cached layout, so the redraw
    /// loop can call this unconditionally without forcing a re-layout.
    pub fn set_horizontal_padding(&mut self, padding: i32) {
        if self.theme.padding_horizontal == padding {
            return;
        }
        self.theme.padding_horizontal = padding;
        self.layout_valid = false;
    }

    /// Get current horizontal padding
    pub fn horizontal_padding(&self) -> i32 {
        self.theme.padding_horizontal
    }

    pub fn x(&self) -> i32 {
        self.x
    }
    pub fn y(&self) -> i32 {
        self.y
    }
    pub fn w(&self) -> i32 {
        self.w
    }
    pub fn h(&self) -> i32 {
        self.h
    }

    /// Perform layout
    fn layout(&mut self, ctx: &mut dyn RenderContext) {
        // Keep the editor's affinity capability in step with the backend: a cell
        // backend can't render the lean, so it reports
        // `supports_caret_affinity() == false` and the engine collapses the two
        // affinity stops into one (no extra navigation stop, no lean, left-biased
        // insertion). Runs before the layout-memoization early return — and `draw`
        // calls `layout` every frame — so navigation always sees the current
        // backend's capability. Idempotent and cheap.
        self.editor
            .set_affinity_supported(ctx.supports_caret_affinity());

        if self.layout_valid {
            return;
        }

        self.layout_lines.clear();
        self.table_layouts.clear();
        self.rule_layouts.clear();
        self.alert_titles.clear();
        self.quote_markers.clear();

        let content_width =
            self.w - 2 * self.theme.padding_horizontal - self.theme.wrap_width_reduction;
        let mut current_y = self.theme.padding_vertical;

        // Project the authoritative tdoc tree into a flat list of leaves (in document
        // order) and a parallel list of renderable blocks. `block_index` on layout lines
        // is an index into these vecs. Kept from the last layout while the document is
        // unchanged (see `projected_revision`).
        let reprojected = self.projected_revision != Some(self.edit_revision);
        let (leaves, blocks) = if !reprojected {
            (
                std::mem::take(&mut self.layout_leaves),
                std::mem::take(&mut self.layout_blocks),
            )
        } else {
            let tdoc = self.editor.document();
            let leaves = tree_walk::enumerate_leaves(tdoc);
            let blocks: Vec<Block> = leaves
                .iter()
                .map(|info| Block {
                    block_type: tree_walk::leaf_block_type(tdoc, info),
                    content: tree_walk::leaf_inline(tdoc, &info.path),
                })
                .collect();
            (leaves, blocks)
        };

        if reprojected || !self.measurements_valid {
            self.measured_runs.truncate(blocks.len());
            self.measured_runs.iter_mut().for_each(BlockMeasures::clear);
            self.measured_runs
                .resize_with(blocks.len(), BlockMeasures::default);
            self.measurements_valid = true;
        }

        // The renderer of the footnotes itself is given these.
        if self.theme.footnote_color.is_some() {
            let footnotes = footnotes::in_order(self.editor.document());
            let labels = footnotes.into_iter().filter_map(Paragraph::footnote_label);
            self.footnote_numbers.clear();
            for (label, number) in labels.zip(1..) {
                // References are to the first footnote with their label.
                let numbers = &mut self.footnote_numbers;
                numbers.entry(footnotes::key(label)).or_insert(number);
            }
        } else if !self.is_footnotes {
            self.footnote_numbers.clear();
        }

        // Precompute the quote-bar columns for every leaf; `draw()` only reads them.
        let mut leaf_bars = Vec::with_capacity(blocks.len());
        for block_idx in 0..blocks.len() {
            let indentation = self.indentation(&leaves, block_idx, ctx);
            leaf_bars.push(indentation.bars);
            let markers = leaves[block_idx].quote_markers.iter();
            for ((_, marker), (x, level)) in markers.zip(indentation.quote_markers) {
                self.quote_markers.push(QuoteMarker {
                    block_index: block_idx,
                    level,
                    x,
                    text: match marker.ordinal {
                        Some(number) => format!("{number}. "),
                        None => "• ".to_string(),
                    },
                });
            }
        }
        let leaf_alerts: Vec<Vec<AlertBar>> =
            leaves.iter().map(|info| self.alerts_around(info)).collect();
        let mut prev_bottom = 0;
        for block_idx in 0..blocks.len() {
            let mut first_title = true;
            for alert in &leaf_alerts[block_idx] {
                let path = &leaves[block_idx].path.segments()[..alert.depth];
                if block_idx > 0 && leaves[block_idx - 1].path.segments().starts_with(path) {
                    continue;
                }
                // Titles are spaced like paragraphs.
                if self.theme.classic_block_spacing && (block_idx > 0 || !first_title) {
                    current_y += self.theme.line_height.max(prev_bottom);
                }
                (first_title, prev_bottom) = (false, 0);
                let quote = tree_edit::para_at(self.editor.document(), &TreePath(path.to_vec()));
                let kind = quote.and_then(Paragraph::alert);
                self.alert_titles.push(AlertTitle {
                    block_index: block_idx,
                    level: alert.level,
                    x: leaf_bars[block_idx][alert.level] - self.theme.quote_bar_offset
                        + self.theme.quote_indent,
                    y: current_y,
                    text: kind.map_or_else(String::new, |kind| {
                        kind.title_in(self.editor.document().metadata.as_ref())
                    }),
                });
                current_y += self.theme.line_height;
                if !self.theme.classic_block_spacing {
                    current_y += self.theme.paragraph_spacing;
                }
            }
            if self.theme.classic_block_spacing {
                // Classic Pure spacing: the gap before a block is the max of the
                // base inter-block gap, the previous block's bottom margin and
                // this block's top margin (margins collapse, they don't add).
                let lh = self.theme.line_height;
                let (top, bottom) = classic_margins(&blocks[block_idx].block_type);
                let is_first = block_idx == 0 && first_title;
                let base_gap = if is_first { 0 } else { lh };
                current_y += base_gap.max(prev_bottom).max(top * lh);
                prev_bottom = bottom * lh;
            }
            current_y = self.layout_block(
                &blocks[block_idx],
                &blocks,
                &leaves,
                block_idx,
                current_y,
                content_width,
                ctx,
            );
        }

        self.layout_leaves = leaves;
        self.layout_blocks = blocks;
        self.projected_revision = Some(self.edit_revision);
        self.layout_leaf_bars = leaf_bars;
        self.layout_leaf_alerts = leaf_alerts;
        self.layout_footnotes(current_y.max(self.bottom_of_text()), ctx);
        self.layout_valid = true;
    }

    /// Where the text ends, including what is drawn below its last line.
    fn bottom_of_text(&self) -> i32 {
        let last = self.layout_lines.last();
        last.map_or(0, |line| self.bottom_of_block(line))
    }

    fn layout_footnotes(&mut self, bottom_of_text: i32, ctx: &mut dyn RenderContext) {
        self.footnotes = None;
        let Some(color) = self.theme.footnote_color else {
            return;
        };
        let entries: Vec<Vec<Paragraph>> = footnotes::in_order(self.editor.document())
            .into_iter()
            .map(|footnote| match footnote.children() {
                [] => vec![Paragraph::new_text()],
                children => children.to_vec(),
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        let list = Paragraph::new_ordered_list().with_entries(entries);
        let mut theme = self.theme.clone();
        theme.footnote_color = None;
        theme.padding_vertical = 0;
        theme.plain_text.font_color = color;
        theme.quote_text.font_color = color;
        let mut renderer = Renderer::new(self.x, self.y, self.w, self.h);
        renderer.set_theme(theme);
        renderer.set_cursor_visible(false);
        renderer.is_footnotes = true;
        renderer.footnote_numbers = self.footnote_numbers.clone();
        let editor = renderer.editor_mut();
        editor.set_document(tdoc::Document::new().with_paragraphs(vec![list]));
        renderer.layout(ctx);
        let separator_y = bottom_of_text + self.theme.line_height;
        self.footnotes = Some(FootnoteArea {
            separator_y,
            y: separator_y + self.theme.line_height,
            renderer: Box::new(renderer),
        });
    }

    fn draw_footnotes(&mut self, ctx: &mut dyn RenderContext) {
        let Some(footnotes) = &mut self.footnotes else {
            return;
        };
        let f = footnotes.renderer.theme.plain_text;
        let line_height = self.theme.line_height;
        let top = footnotes.separator_y - self.scroll_offset;
        if top + line_height > 0 && top < self.h {
            const LINE: &str = "──────────";
            let x = self.x + self.theme.padding_horizontal;
            ctx.set_color(f.font_color);
            if self.theme.horizontal_rule_as_text {
                ctx.set_font(f.font_type, FontStyle::Regular, f.font_size);
                ctx.draw_text(LINE, x, self.y + top + f.font_size as i32);
            } else {
                let width = (self.w - 2 * self.theme.padding_horizontal).max(0) / 4;
                let thickness = self.theme.horizontal_rule_thickness.max(1);
                let y = self.y + top + (line_height - thickness).max(0) / 2;
                ctx.draw_rect_filled(x, y, width, thickness);
            }
        }
        let renderer = &mut footnotes.renderer;
        renderer.resize(self.x, self.y, self.w, self.h);
        renderer.scroll_offset = self.scroll_offset - footnotes.y;
        renderer.draw_content(ctx);
    }

    /// The alerts around a leaf, outermost first. Empty if they look like quotes.
    fn alerts_around(&self, info: &LeafInfo) -> Vec<AlertBar> {
        let Some(colors) = self.theme.alert_colors else {
            return Vec::new();
        };
        if info.quote_depth == 0 {
            return Vec::new();
        }
        let segments = info.path.segments();
        let quotes = (0..segments.len())
            .filter(|&depth| matches!(segments[depth], PathSegment::QuoteChild(_)));
        quotes
            .enumerate()
            .filter_map(|(level, depth)| {
                let path = TreePath(segments[..depth].to_vec());
                let quote = tree_edit::para_at(self.editor.document(), &path)?;
                let color = match quote.alert()? {
                    AlertKind::Note | AlertKind::Other(_) => colors[0],
                    AlertKind::Tip => colors[1],
                    AlertKind::Important => colors[2],
                    AlertKind::Warning => colors[3],
                    AlertKind::Caution => colors[4],
                };
                Some(AlertBar {
                    level,
                    depth,
                    color,
                })
            })
            .collect()
    }

    /// Where the titles above a visual line start, if it is the first one of an alert.
    /// `level` skips the titles that are outside of the quote with this level.
    fn top_of_titles(&self, line_index: usize, level: usize) -> Option<i32> {
        let block_index = self.layout_lines[line_index].block_index;
        if line_index > 0 && self.layout_lines[line_index - 1].block_index == block_index {
            return None;
        }
        let mut titles = self.alert_titles.iter();
        titles
            .find(|title| title.block_index == block_index && title.level >= level)
            .map(|title| title.y)
    }

    /// The alert whose bar a leaf has at `level`, and its path.
    fn alert_at_level(&self, block_index: usize, level: usize) -> Option<(u32, &[PathSegment])> {
        let mut alerts = self.layout_leaf_alerts.get(block_index)?.iter();
        let alert = alerts.find(|alert| alert.level == level)?;
        let path = self.layout_leaves[block_index].path.segments();
        Some((alert.color, &path[..alert.depth]))
    }

    /// Where a block with this last line ends, including the lines that are drawn below.
    fn bottom_of_block(&self, line: &LayoutLine) -> i32 {
        let bottom = line.y + line.height;
        match &self.layout_blocks[line.block_index].block_type {
            BlockType::CodeBlock { .. } if self.theme.code_block_fence => {
                bottom + self.theme.code_block_padding
            }
            BlockType::Heading { level: 2 | 3 } if self.theme.heading_underline => {
                bottom + self.theme.line_height
            }
            BlockType::Table { .. } => {
                let mut tables = self.table_layouts.iter();
                tables
                    .find(|table| table.block_index == line.block_index)
                    .and_then(|table| table.row_y.last())
                    .map_or(bottom, |border| border + 1)
            }
            _ => bottom,
        }
    }

    /// The tree path of the leaf at frame index `idx` (empty path if out of range).
    fn path_for_index(&self, idx: usize) -> TreePath {
        self.layout_leaves
            .get(idx)
            .map(|info| info.path.clone())
            .unwrap_or_default()
    }

    /// The frame index of the leaf at `path`, if present in the current layout frame.
    fn index_for_path(&self, path: &TreePath) -> Option<usize> {
        self.layout_leaves
            .binary_search_by(|info| info.path.cmp(path))
            .ok()
    }

    /// Build a position from a frame leaf index and a byte offset.
    fn pos_at_index(&self, idx: usize, offset: usize) -> DocumentPosition {
        DocumentPosition::at(self.path_for_index(idx), offset)
    }

    /// Compute a precise character offset within a given line for a desired x position using font metrics.
    pub fn precise_offset_in_line(
        &self,
        line: &LayoutLine,
        x: i32,
        ctx: &mut dyn RenderContext,
    ) -> usize {
        let mut offset = line.char_start;
        for run in &line.runs {
            let run_end_x = run.x + run.width;
            if x < run.x {
                // Before this run: cursor snaps to beginning of this run
                return offset;
            }
            if x >= run.x && x < run_end_x {
                if run.replaced {
                    let is_first_half = x - run.x < (run.width + 1) / 2;
                    let (start, end) = run.char_range;
                    return if is_first_half { start } else { end };
                }
                // Within this run: walk characters and measure
                let (font, fstyle, size) = (run.font_type, run.font_style, run.font_size);
                let mut last_offset = run.char_range.0;
                // Iterate char boundaries in the run's text
                for (i, _) in run
                    .text
                    .char_indices()
                    .chain(std::iter::once((run.text.len(), ' ')))
                {
                    let w = ctx.text_width(&run.text[..i], font, fstyle, size) as i32;
                    if run.x + w > x {
                        return last_offset;
                    }
                    last_offset = run.char_range.0 + i;
                }
                return run.char_range.1;
            }
            // After this run: advance offset
            offset = run.char_range.1;
        }
        offset
    }

    /// Find the index of the visual line containing the current cursor. If no exact match,
    /// returns the nearest line within the same block, otherwise None.
    fn is_last_visual_line_in_block(&self, line_index: usize) -> bool {
        if line_index >= self.layout_lines.len() {
            return true;
        }
        let block_idx = self.layout_lines[line_index].block_index;
        self.layout_lines
            .get(line_index + 1)
            .is_none_or(|line| line.block_index != block_idx)
    }

    fn offset_belongs_to_line(&self, line_index: usize, offset: usize) -> bool {
        if line_index >= self.layout_lines.len() {
            return false;
        }
        let line = &self.layout_lines[line_index];
        if line.char_start == line.char_end {
            return offset == line.char_start && !self.continues_below(line_index, offset);
        }
        if offset < line.char_start {
            return false;
        }
        if offset < line.char_end {
            return true;
        }
        if offset == line.char_end && line.visual_char_end == line.char_end {
            return !self.continues_below(line_index, offset);
        }
        self.is_last_visual_line_in_block(line_index) && offset == line.char_end
    }

    /// Whether a later visual line of the same block starts with the text at
    /// `offset`. A word that is too long for a line can wrap without whitespace at
    /// the break, where a link in it ends, say. The end of the one line and the
    /// start of the other are the same offset then, and it belongs to the line
    /// whose text it is in front of.
    fn continues_below(&self, line_index: usize, offset: usize) -> bool {
        let block_index = self.layout_lines[line_index].block_index;
        self.layout_lines[line_index + 1..]
            .iter()
            .take_while(|line| line.block_index == block_index && line.char_start <= offset)
            .any(|line| line.char_start == offset && line.char_end > offset)
    }

    /// The last offset the caret can have on a visual line: its end or, where the
    /// line wraps and its end belongs to the next one, in front of its last
    /// character.
    fn last_caret_offset(&self, line_index: usize) -> usize {
        let line = &self.layout_lines[line_index];
        if line.char_start == line.char_end
            || self.offset_belongs_to_line(line_index, line.char_end)
        {
            return line.char_end;
        }
        line.runs
            .iter()
            .rev()
            .find(|run| run.char_range.0 < run.char_range.1)
            .and_then(|run| {
                if run.replaced {
                    return Some(run.char_range.0);
                }
                let (last, _) = run.text.grapheme_indices(true).next_back()?;
                Some(run.char_range.0 + last)
            })
            .unwrap_or(line.char_start)
    }

    /// How many of the reveal tags at `offset` are on visual lines of the block
    /// above `line_index`.
    fn reveal_tags_above(&self, line_index: usize, offset: usize) -> usize {
        let block_index = self.layout_lines[line_index].block_index;
        self.layout_lines[..line_index]
            .iter()
            .rev()
            .take_while(|line| line.block_index == block_index && line.char_end >= offset)
            .map(|line| line.reveal_tags_at(offset))
            .sum()
    }

    /// Put the cursor at `pos`, on the visual line `line_index`: past the reveal
    /// tags at that offset which are on the lines above.
    fn set_cursor_on_line(&mut self, line_index: usize, pos: DocumentPosition, extend: bool) {
        let tags_above = self.reveal_tags_above(line_index, pos.offset);
        if extend {
            self.editor.extend_selection_to(pos);
        } else {
            self.editor.set_cursor(pos);
        }
        if tags_above > 0 {
            self.editor.set_cursor_reveal_stop(tags_above);
        }
    }

    /// The visual lines of a block, with their indices.
    fn lines_of_block(&self, block: usize) -> impl Iterator<Item = (usize, &LayoutLine)> {
        let first = self.layout_lines.partition_point(|l| l.block_index < block);
        self.layout_lines[first..]
            .iter()
            .enumerate()
            .take_while(move |(_, l)| l.block_index == block)
            .map(move |(i, l)| (first + i, l))
    }

    /// Get the character offset within the visual line for a given position.
    fn visual_line_offset(&self, pos: DocumentPosition) -> Option<usize> {
        let target = self.index_for_path(&pos.path)?;
        for (i, line) in self.lines_of_block(target) {
            if self.offset_belongs_to_line(i, pos.offset) {
                return Some(pos.offset - line.char_start);
            }
        }
        None
    }

    fn compute_visual_char_end(&self, runs: &[VisualRun], char_end: usize, wrapped: bool) -> usize {
        if !wrapped {
            return char_end;
        }

        for run in runs.iter().rev() {
            if run.char_range.0 == run.char_range.1 {
                continue;
            }

            if run.text.is_empty() {
                continue;
            }

            let trimmed = run.text.trim_end_matches(|c: char| c.is_whitespace());
            if trimmed.len() == run.text.len() {
                return run.char_range.1;
            }

            if trimmed.is_empty() {
                continue;
            }

            let delta = run.text.len() - trimmed.len();
            return run.char_range.1.saturating_sub(delta);
        }

        char_end
    }

    fn current_line_index_for_cursor(&self) -> Option<usize> {
        let cursor = self.editor.cursor();
        let index = self.line_index_for_pos(&cursor.path, cursor.offset)?;
        if !self.reveal_codes() {
            return Some(index);
        }
        // In front of a reveal tag that is on a line above, the caret is there.
        let stop = self.editor.cursor_reveal_stop();
        let block_index = self.layout_lines[index].block_index;
        let mut line_index = index;
        while line_index > 0
            && self.layout_lines[line_index - 1].block_index == block_index
            && self.reveal_tags_above(line_index, cursor.offset) > stop
        {
            line_index -= 1;
        }
        Some(line_index)
    }

    /// The index of the visual line that owns `(path, offset)`. Prefers the line
    /// whose char range contains the offset; falls back to the closest line in
    /// the same block by char-range proximity, otherwise `None`.
    fn line_index_for_pos(&self, path: &TreePath, offset: usize) -> Option<usize> {
        let cidx = self.index_for_path(path)?;
        // First, look for a line in the same block whose char range contains the offset
        for (i, _) in self.lines_of_block(cidx) {
            if self.offset_belongs_to_line(i, offset) {
                return Some(i);
            }
        }
        // Fallback: closest line in the same block by char range proximity
        let mut candidate: Option<(usize, usize)> = None; // (index, distance)
        for (i, line) in self.lines_of_block(cidx) {
            let dist = if offset < line.char_start {
                line.char_start - offset
            } else {
                offset.saturating_sub(line.char_end)
            };
            candidate = match candidate {
                Some((_, best_dist)) if best_dist <= dist => candidate,
                _ => Some((i, dist)),
            };
        }
        candidate.map(|(i, _)| i)
    }

    pub fn record_preferred_pos(&mut self, pos: DocumentPosition) {
        self.cursor_preferred_line_offset = self.visual_line_offset(pos);
    }

    fn get_preferred_pos_for_line(&self, line_index: usize) -> DocumentPosition {
        let line = &self.layout_lines[line_index];
        let preferred_offset = self
            .cursor_preferred_line_offset
            .unwrap_or(self.visual_line_offset(self.editor.cursor()).unwrap_or(0));

        let line_end = line.visual_char_end.min(self.last_caret_offset(line_index));
        let line_visual_len = line_end.saturating_sub(line.char_start);
        let effective_offset = preferred_offset.min(line_visual_len);

        self.pos_at_index(line.block_index, line.char_start + effective_offset)
    }

    /// Whether the leaf at frame index `block_index` is a (read-only) table.
    fn block_is_table(&self, block_index: usize) -> bool {
        matches!(
            self.layout_blocks.get(block_index).map(|b| &b.block_type),
            Some(BlockType::Table { .. })
        )
    }

    /// Resolve the cursor position for a vertical move that landed on
    /// `target_idx`. A table is a single stop, so landing on any of its lines
    /// places the cursor at the table's start; other blocks honor the preferred
    /// (sticky) column.
    fn vertical_target_pos(&self, target_idx: usize) -> DocumentPosition {
        let line = &self.layout_lines[target_idx];
        if self.block_is_table(line.block_index) {
            self.pos_at_index(line.block_index, 0)
        } else {
            // Inside of a raw unit there is no place for the caret. It would end up
            // in front of the unit, which can be on another line if the unit wraps.
            let pos = self.get_preferred_pos_for_line(target_idx);
            tree_walk::clamp_position(self.editor.document(), &pos)
        }
    }

    /// Move cursor one visual line up, using wrapped lines when applicable.
    /// When `extend` is true, extends the selection (Shift+Up behavior).
    pub fn move_cursor_visual_up(&mut self, extend: bool, ctx: &mut dyn RenderContext) {
        // Ensure layout is current for measurement
        self.layout(ctx);
        if self.layout_lines.is_empty() {
            if extend {
                self.editor.move_cursor_up_extend();
            } else {
                self.editor.move_cursor_up();
            }
            return;
        }

        let cur_idx = match self.current_line_index_for_cursor() {
            Some(i) => i,
            None => {
                if extend {
                    self.editor.move_cursor_up_extend();
                } else {
                    self.editor.move_cursor_up();
                }
                return;
            }
        };
        if cur_idx == 0 {
            // Already at the first line
            return;
        }

        // Treat a table as a single stop: skip up over all of its lines to the
        // line directly above it.
        let cur_block = self.layout_lines[cur_idx].block_index;
        let mut target_idx = if self.block_is_table(cur_block) {
            let mut first = cur_idx;
            while first > 0 && self.layout_lines[first - 1].block_index == cur_block {
                first -= 1;
            }
            if first == 0 {
                return; // table is the first block; nothing above
            }
            first - 1
        } else {
            cur_idx - 1
        };

        // Skip lines of nothing but reveal tags, whose sole offset is the start of
        // the current line (see `move_cursor_visual_down`).
        let new_pos = loop {
            let candidate = self.vertical_target_pos(target_idx);
            if self.line_index_for_pos(&candidate.path, candidate.offset) != Some(cur_idx) {
                break candidate;
            }
            if target_idx == 0 {
                return;
            }
            target_idx -= 1;
        };
        self.set_cursor_on_line(target_idx, new_pos, extend);
    }

    /// Move cursor one visual line down, using wrapped lines when applicable.
    /// When `extend` is true, extends the selection (Shift+Down behavior).
    pub fn move_cursor_visual_down(&mut self, extend: bool, ctx: &mut dyn RenderContext) {
        self.layout(ctx);
        if self.layout_lines.is_empty() {
            if extend {
                self.editor.move_cursor_down_extend();
            } else {
                self.editor.move_cursor_down();
            }
            return;
        }

        let cur_idx = match self.current_line_index_for_cursor() {
            Some(i) => i,
            None => {
                if extend {
                    self.editor.move_cursor_down_extend();
                } else {
                    self.editor.move_cursor_down();
                }
                return;
            }
        };

        let len = self.layout_lines.len();
        // Treat a table as a single stop: skip down over all of its lines to the
        // first line below it.
        let cur_block = self.layout_lines[cur_idx].block_index;
        let mut target_idx = if self.block_is_table(cur_block) {
            let mut t = cur_idx + 1;
            while t < len && self.layout_lines[t].block_index == cur_block {
                t += 1;
            }
            t
        } else {
            cur_idx + 1
        };

        // Skip "phantom" target lines whose resolved caret position maps back to
        // the current line. In reveal-codes mode a block's trailing inline tags
        // (e.g. a closing `<Bold]`) can wrap onto a line of their own; that line
        // has zero document width, so its sole offset is shared with the end of
        // the previous content line. Landing on it would leave the caret visually
        // put — and, because the offset always resolves back to the content line,
        // would trap Down forever (see the ARCHITECTURE.md reveal-mode stall).
        let new_pos = loop {
            if target_idx >= len {
                // Only phantom (or no) lines remain below: already at the bottom.
                return;
            }
            let candidate = self.vertical_target_pos(target_idx);
            if self.line_index_for_pos(&candidate.path, candidate.offset) != Some(cur_idx) {
                break candidate;
            }
            target_idx += 1;
        };
        self.set_cursor_on_line(target_idx, new_pos, extend);
    }

    /// Move cursor to the beginning of the current visual line.
    pub fn move_cursor_visual_line_start(&mut self, extend: bool, ctx: &mut dyn RenderContext) {
        self.layout(ctx);
        if self.layout_lines.is_empty() {
            if extend {
                self.editor.move_cursor_to_line_start_extend();
            } else {
                self.editor.move_cursor_to_line_start();
            }
            return;
        }

        let cursor_block = self.index_for_path(&self.editor.cursor().path);
        let line_idx = match self.current_line_index_for_cursor() {
            Some(idx) => idx,
            None => {
                if extend {
                    self.editor.move_cursor_to_line_start_extend();
                } else {
                    self.editor.move_cursor_to_line_start();
                }
                return;
            }
        };
        let line = &self.layout_lines[line_idx];
        if Some(line.block_index) != cursor_block {
            if extend {
                self.editor.move_cursor_to_line_start_extend();
            } else {
                self.editor.move_cursor_to_line_start();
            }
            return;
        }

        let new_pos = self.pos_at_index(line.block_index, line.char_start);
        self.set_cursor_on_line(line_idx, new_pos.clone(), extend);
        self.record_preferred_pos(new_pos);
    }

    /// Move cursor to the end of the current visual line.
    pub fn move_cursor_visual_line_end_precise(
        &mut self,
        extend: bool,
        ctx: &mut dyn RenderContext,
    ) {
        self.layout(ctx);
        if self.layout_lines.is_empty() {
            if extend {
                self.editor.move_cursor_to_line_end_extend();
            } else {
                self.editor.move_cursor_to_line_end();
            }
            return;
        }

        let cursor_block = self.index_for_path(&self.editor.cursor().path);
        let line_idx = match self.current_line_index_for_cursor() {
            Some(idx) => idx,
            None => {
                if extend {
                    self.editor.move_cursor_to_line_end_extend();
                } else {
                    self.editor.move_cursor_to_line_end();
                }
                return;
            }
        };
        let line = &self.layout_lines[line_idx];
        if Some(line.block_index) != cursor_block {
            if extend {
                self.editor.move_cursor_to_line_end_extend();
            } else {
                self.editor.move_cursor_to_line_end();
            }
            return;
        }

        let target_offset = self.last_caret_offset(line_idx);
        let new_pos = self.pos_at_index(line.block_index, target_offset);
        if extend {
            self.editor.extend_selection_to(new_pos.clone());
        } else {
            // Land behind any reveal tags at the line end (e.g. a closing `<Bold]`).
            self.editor.set_cursor_after_reveal_tags(new_pos.clone());
        }
        self.record_preferred_pos(new_pos);
    }

    /// The largest displayed number in the ordered list that is `level` lists deep and has an
    /// item starting at `idx`.
    /// Walks siblings at the same list level, skipping continuation paragraphs and nested
    /// content (which would otherwise break a naive contiguous-block run) and stopping at
    /// the list's boundary (a shallower level or a different list at the same level).
    fn ordered_run_max_number(
        &self,
        leaves: &[tree_walk::LeafInfo],
        idx: usize,
        level: usize,
    ) -> u64 {
        let number = |marker: &tree_walk::ListMarker| marker.ordinal.unwrap_or(1);
        let mut max_num = leaves[idx].marker_at(level).map_or(1, number);
        let visit = |j: usize, max_num: &mut u64| -> bool {
            let lj = leaves[j].list_levels;
            if lj < level {
                return false; // left this list level → stop
            }
            match leaves[j].marker_at(level) {
                Some(marker) if marker.ordered => {
                    *max_num = (*max_num).max(number(marker));
                    true
                }
                Some(_) => false, // a different list at this level → stop
                None => true,     // continuation or nested content → skip
            }
        };
        for j in (idx + 1)..leaves.len() {
            if !visit(j, &mut max_num) {
                break;
            }
        }
        for j in (0..idx).rev() {
            if !visit(j, &mut max_num) {
                break;
            }
        }
        max_num
    }

    /// The marker "slot" width for the list item that starts at `idx`, `level` lists deep (a bullet, the widest `N. ` in an
    /// ordered list, or a checkbox), used to align both the marker and the item's content.
    fn list_marker_pad_width(
        &self,
        leaves: &[tree_walk::LeafInfo],
        idx: usize,
        level: usize,
        ctx: &mut dyn RenderContext,
    ) -> i32 {
        let pf = self.theme.plain_text;
        match leaves[idx].marker_at(level) {
            Some(marker) if marker.checkbox.is_some() => {
                if self.theme.checkbox_text {
                    ctx.text_width("[ ] ", pf.font_type, pf.font_style, pf.font_size) as i32
                } else {
                    let mut box_size = (pf.font_size as i32).saturating_sub(4).max(8);
                    if box_size > self.theme.line_height {
                        box_size = self.theme.line_height;
                    }
                    let mut space =
                        ctx.text_width(" ", pf.font_type, pf.font_style, pf.font_size) as i32;
                    if space < 4 {
                        space = 4;
                    }
                    box_size + space
                }
            }
            Some(marker) if marker.ordered => {
                let max_num = self.ordered_run_max_number(leaves, idx, level);
                ctx.text_width(
                    &format!("{}. ", max_num),
                    pf.font_type,
                    pf.font_style,
                    pf.font_size,
                ) as i32
            }
            _ => ctx.text_width("• ", pf.font_type, pf.font_style, pf.font_size) as i32,
        }
    }

    /// The marker width of the list item, `level` lists deep, that governs the content at
    /// `block_idx` (the item
    /// whose text this continuation paragraph / nested content should align under). Falls
    /// back to a bullet width if no governing item is found.
    fn governing_marker_pad_width(
        &self,
        leaves: &[tree_walk::LeafInfo],
        block_idx: usize,
        level: usize,
        ctx: &mut dyn RenderContext,
    ) -> i32 {
        for j in (0..=block_idx).rev() {
            if leaves[j].list_levels < level {
                break;
            }
            if leaves[j].marker_at(level).is_some() {
                return self.list_marker_pad_width(leaves, j, level, ctx);
            }
        }
        let pf = self.theme.plain_text;
        ctx.text_width("• ", pf.font_type, pf.font_style, pf.font_size) as i32
    }

    /// Where the leaf at `block_idx`, the bars of the quotes around it, and the markers in
    /// front of those go.
    ///
    /// The flat `quote_depth`/`list_levels` counts drop the *order* in which quotes and
    /// lists nest, but the tree path preserves it. A quote inside of a list item is as far
    /// to the right as the text of that item, whose indentation depends on the marker, and a
    /// list inside of a quote starts anew.
    ///
    /// One base em plus a step per nesting level comes in front of each marker. The step is
    /// at least `list_indent`, so a cell backend (font_size == 0) still indents nested
    /// levels while the GUI keeps its one-em-per-level pixel metrics.
    fn indentation(
        &self,
        leaves: &[tree_walk::LeafInfo],
        block_idx: usize,
        ctx: &mut dyn RenderContext,
    ) -> Indentation {
        let info = &leaves[block_idx];
        let font = self.theme.plain_text.font_size as i32;
        let step = font.max(self.theme.list_indent);
        let mut x = self.theme.padding_horizontal;
        // How many lists there are around the current level, and since the last quote.
        let (mut level, mut lists) = (0, 0);
        let mut bars = Vec::with_capacity(info.quote_depth);
        let mut quote_markers = Vec::new();
        for seg in info.path.segments() {
            match seg {
                PathSegment::QuoteChild(_) => {
                    if lists > 0 {
                        x += font + step * (lists - 1);
                        if info.quote_markers.iter().any(|marker| marker.0 == level) {
                            quote_markers.push((x, bars.len()));
                        }
                        x += self.governing_marker_pad_width(leaves, block_idx, level, ctx);
                        lists = 0;
                    }
                    bars.push(x + self.theme.quote_bar_offset);
                    x += self.theme.quote_indent;
                }
                PathSegment::ListEntry { .. } | PathSegment::ChecklistItem(_) => {
                    level += 1;
                    lists += 1;
                }
                // A definition body indents its contents; a term does not (it heads
                // the body rather than sitting inside it), matching `definition_depth`.
                PathSegment::DefinitionPara { .. } => x += self.theme.definition_indent,
                PathSegment::Paragraph(_) | PathSegment::DefinitionTerm { .. } => {}
            }
        }
        let label_x = x + if lists > 0 {
            font + step * (lists - 1)
        } else {
            0
        };
        let marker_width = if lists > 0 {
            self.governing_marker_pad_width(leaves, block_idx, level, ctx)
        } else {
            0
        };
        Indentation {
            start_x: x,
            label_x,
            interior_x: label_x + marker_width,
            bars,
            quote_markers,
        }
    }

    /// Vertical gap to leave *below* the in-list block at `block_idx` (i.e. before
    /// the next block). Items sit tight (`list_item_spacing`), but a paragraph break
    /// *within* an item — a further paragraph leaf still inside the list — reads as a
    /// real paragraph and takes the fuller `paragraph_spacing`; where the list ends
    /// and normal text resumes it likewise gets `paragraph_spacing`, so the list is
    /// set off from what follows as clearly as from what precedes. Only meaningful for
    /// a block that is itself inside a list (a list item or a continuation paragraph).
    fn list_interior_trailing(
        &self,
        blocks: &[Block],
        leaves: &[tree_walk::LeafInfo],
        block_idx: usize,
    ) -> i32 {
        match (leaves.get(block_idx + 1), blocks.get(block_idx + 1)) {
            // Next leaf is another paragraph still inside the list → it opens a new
            // paragraph of the same item; separate them the way paragraphs are.
            (Some(next), Some(nb))
                if next.list_levels > 0 && matches!(nb.block_type, BlockType::Paragraph) =>
            {
                self.theme.paragraph_spacing
            }
            // Next leaf is a further item/marker still inside the list → tight gap.
            (Some(next), _) if next.list_levels > 0 => self.theme.list_item_spacing,
            // The list ends (or nothing follows) → full paragraph gap.
            _ => self.theme.paragraph_spacing,
        }
    }

    /// Layout a single block. `blocks`/`leaves` are the full frame slices (for sibling
    /// scans such as ordered-list run detection); `block_idx` indexes them.
    /// See [`Self::indentation`] for where it goes.
    #[allow(clippy::too_many_arguments)]
    fn layout_block(
        &mut self,
        block: &Block,
        blocks: &[Block],
        leaves: &[tree_walk::LeafInfo],
        block_idx: usize,
        y: i32,
        width: i32,
        ctx: &mut dyn RenderContext,
    ) -> i32 {
        // Indentation is driven by the leaf's place in the tree, not its (flat) block type: a
        // continuation paragraph, code block, or list item nested inside a quote keeps both
        // its quote indent and its list indent even though its `BlockType` records only one.
        let list_levels = leaves[block_idx].list_levels;
        let Indentation {
            start_x,
            label_x,
            interior_x,
            ..
        } = self.indentation(leaves, block_idx, ctx);
        let full_width = width;
        let width = width - (start_x - self.theme.padding_horizontal);
        let default_line_height = self.theme.line_height;
        let interior_width = width - (interior_x - start_x);

        match &block.block_type {
            BlockType::Paragraph => {
                let y_after = self.layout_inline_block(
                    block,
                    block_idx,
                    y,
                    interior_x,
                    interior_width,
                    default_line_height,
                    ctx,
                );
                // A continuation paragraph inside a list item (a paragraph leaf that
                // still carries list depth) must trail like list content, not like a
                // free paragraph: tight before the next item marker, but a full gap
                // before another paragraph of the same item or where the list ends.
                // A plain top-level paragraph keeps the ordinary paragraph gap.
                let trailing = if list_levels > 0 {
                    self.list_interior_trailing(blocks, leaves, block_idx)
                } else {
                    self.theme.paragraph_spacing
                };
                y_after + trailing
            }
            BlockType::Heading { level } => {
                let header_font = match level {
                    1 => self.theme.header_level_1,
                    2 => self.theme.header_level_2,
                    3 => self.theme.header_level_3,
                    4 => self.theme.header_level_4,
                    5 => self.theme.header_level_5,
                    _ => self.theme.header_level_6,
                };
                let height =
                    (((header_font.font_size as f32) * 1.3) as i32).max(default_line_height);
                // Add top margin for headings (unless it's the first block)
                let top_margin = if block_idx > 0 {
                    self.theme.heading_top_margin
                } else {
                    0
                };
                let line_start = self.layout_lines.len();
                let y_after = self.layout_inline_block(
                    block,
                    block_idx,
                    y + top_margin,
                    interior_x,
                    interior_width,
                    height,
                    ctx,
                );
                if *level == 1 && self.theme.center_level1_headings {
                    self.center_layout_lines(line_start, interior_width);
                }
                // When an underline rule is drawn (H2/H3), reserve its own row so
                // it sits directly under the heading text instead of borrowing a
                // row from the following margin.
                let underline_row = if self.theme.heading_underline && (*level == 2 || *level == 3)
                {
                    default_line_height
                } else {
                    0
                };
                // `y_after` is the bottom of the heading text (no paragraph gap
                // folded in), so `heading_bottom_margin` is the whole gap below a
                // heading — sized to stand on its own rather than topping up the
                // paragraph spacing.
                y_after + self.theme.heading_bottom_margin + underline_row
            }
            BlockType::CodeBlock { .. } => {
                let text = block.to_plain_text();
                let lines: Vec<&str> = text.lines().collect();
                let f = self.theme.code_text;
                let mut current_y = y + self.theme.code_block_padding;
                let code_start_x = interior_x + self.theme.code_block_indent;
                let is_empty = lines.is_empty();

                // The code block is a single leaf whose plain text is the lines
                // joined by '\n'. Each visual line must carry its *cumulative*
                // byte range within that text (not 0..line_len), or vertical
                // cursor navigation can't tell the lines apart and gets stuck.
                let mut offset = 0usize;
                for line in &lines {
                    let line_width =
                        ctx.text_width(line, f.font_type, f.font_style, f.font_size) as i32;
                    let line_len = line.len();
                    let char_start = offset;
                    let char_end = offset + line_len;
                    let runs = vec![VisualRun {
                        text: (*line).into(),
                        x: code_start_x,
                        width: line_width,
                        font_type: f.font_type,
                        font_style: f.font_style,
                        font_size: f.font_size,
                        font_color: f.font_color,
                        background_color: f.background_color,
                        underline: false,
                        strikethrough: false,
                        block_index: block_idx,
                        char_range: (char_start, char_end),
                        table_cell: None,
                        inline_index: None,
                        replaced: false,
                        checklist: None,
                        reveal_tag: None,
                    }];
                    let visual_char_end = self.compute_visual_char_end(&runs, char_end, false);
                    self.layout_lines.push(LayoutLine {
                        y: current_y,
                        height: default_line_height,
                        base_x: code_start_x,
                        block_index: block_idx,
                        char_start,
                        char_end,
                        visual_char_end,
                        runs,
                    });
                    current_y += default_line_height;
                    // Advance past this line's text and the '\n' that follows it.
                    offset = char_end + 1;
                }

                if is_empty {
                    self.layout_lines.push(LayoutLine {
                        y: current_y,
                        height: default_line_height,
                        base_x: code_start_x,
                        block_index: block_idx,
                        char_start: 0,
                        char_end: 0,
                        visual_char_end: 0,
                        runs: Vec::new(),
                    });
                    current_y += default_line_height;
                }

                // With fences, the top fence lives in the leading `code_block_padding`
                // row and the bottom fence needs a single trailing row; without
                // fences the GUI keeps padding above and below.
                if self.theme.code_block_fence {
                    current_y + self.theme.code_block_padding
                } else {
                    current_y + self.theme.code_block_padding * 2
                }
            }
            BlockType::BlockQuote | BlockType::Alert { .. } => {
                // The quote indent is already folded into `start_x`/`interior_x`; the
                // vertical bar(s) are drawn per line in draw() from the leaf's quote depth.
                // A quote wraps paragraph-like content: it keeps the paragraph's
                // own `paragraph_spacing` and adds `quote_spacing` padding above
                // and below. (layout_inline_block no longer folds paragraph_spacing
                // in, so it is added explicitly here to preserve quote spacing.)
                self.layout_inline_block(
                    block,
                    block_idx,
                    y + self.theme.quote_spacing,
                    interior_x,
                    interior_width,
                    default_line_height,
                    ctx,
                ) + self.theme.paragraph_spacing
                    + self.theme.quote_spacing
            }
            BlockType::ListItem {
                ordered,
                number,
                checkbox,
                ..
            } => {
                let plain_font = self.theme.plain_text;

                let mut checklist_visual: Option<ChecklistVisual> = None;

                // Determine label text and padding width
                let (label_text, label_pad_width, content_start_x) = if let Some(checked) = checkbox
                {
                    if self.theme.checkbox_text {
                        // Cell backend: render the marker as bracketed text in the
                        // run itself (no drawn square), so it reads as `[✓] `/`[ ] `.
                        let marker = if *checked { "[✓] " } else { "[ ] " };
                        let w = ctx.text_width(
                            marker,
                            plain_font.font_type,
                            plain_font.font_style,
                            plain_font.font_size,
                        ) as i32;
                        let content_start_x = label_x + w;
                        (marker.to_string(), w, content_start_x)
                    } else {
                        let mut marker_box_size = (plain_font.font_size as i32).saturating_sub(4);
                        if marker_box_size < 8 {
                            marker_box_size = 8;
                        }
                        if marker_box_size > default_line_height {
                            marker_box_size = default_line_height;
                        }

                        let mut space_width = ctx.text_width(
                            " ",
                            plain_font.font_type,
                            plain_font.font_style,
                            plain_font.font_size,
                        ) as i32;
                        if space_width < 4 {
                            space_width = 4;
                        }

                        let label_pad_width = marker_box_size + space_width;
                        let content_start_x = label_x + label_pad_width;

                        checklist_visual = Some(ChecklistVisual {
                            checked: *checked,
                            box_size: marker_box_size,
                        });

                        (String::new(), label_pad_width, content_start_x)
                    }
                } else if *ordered {
                    // Pad all items to the width of the list's largest number so their text
                    // aligns; the run spans the whole list, skipping continuation paragraphs
                    // and nested content that would otherwise split a naive block run.
                    let max_num = self.ordered_run_max_number(leaves, block_idx, list_levels);
                    let label_pad_width = ctx.text_width(
                        &format!("{}. ", max_num),
                        plain_font.font_type,
                        plain_font.font_style,
                        plain_font.font_size,
                    ) as i32;
                    let label_text = format!("{}. ", number.unwrap_or(1));
                    let content_start_x = label_x + label_pad_width;

                    (label_text, label_pad_width, content_start_x)
                } else {
                    // Unordered bullet label and fixed width
                    let bullet_text = "• ".to_string();
                    let bullet_width = ctx.text_width(
                        &bullet_text,
                        plain_font.font_type,
                        plain_font.font_style,
                        plain_font.font_size,
                    ) as i32;
                    let content_start_x = label_x + bullet_width;
                    (bullet_text, bullet_width, content_start_x)
                };

                // Assemble label run(s). List markers (bullet, number, `[ ]`/
                // `[✓]`) are structural, so they take the structural color — a
                // no-op for the GUI (defaults to plain text) but tinted gray by a
                // cell backend to match classic Pure's faint markers.
                let plain = self.theme.plain_text;
                let marker_run =
                    |text: String, x: i32, width: i32, color: u32, style: FontStyle| VisualRun {
                        text: text.into(),
                        x,
                        width,
                        font_type: plain.font_type,
                        font_style: style,
                        font_size: plain.font_size,
                        font_color: color,
                        background_color: plain.background_color,
                        underline: false,
                        strikethrough: false,
                        block_index: block_idx,
                        char_range: (0, 0),
                        table_cell: None,
                        inline_index: None,
                        replaced: false,
                        checklist: None,
                        reveal_tag: None,
                    };
                let mut runs = if self.theme.checkbox_text
                    && matches!(checkbox, Some(true))
                    && label_text == "[✓] "
                {
                    // Split the checked marker so the tick can take the checkmark
                    // color (and bold) while the brackets stay structural — the
                    // way classic Pure styled it.
                    let lb = ctx.text_width("[", plain.font_type, plain.font_style, plain.font_size)
                        as i32;
                    let ck = ctx.text_width("✓", plain.font_type, plain.font_style, plain.font_size)
                        as i32;
                    vec![
                        marker_run(
                            "[".to_string(),
                            label_x,
                            lb,
                            self.theme.structural_color,
                            plain.font_style,
                        ),
                        marker_run(
                            "✓".to_string(),
                            label_x + lb,
                            ck,
                            self.theme.checkmark_color,
                            FontStyle::Bold,
                        ),
                        marker_run(
                            "] ".to_string(),
                            label_x + lb + ck,
                            label_pad_width - lb - ck,
                            self.theme.structural_color,
                            plain.font_style,
                        ),
                    ]
                } else {
                    let mut run = marker_run(
                        label_text,
                        label_x,
                        label_pad_width,
                        self.theme.structural_color,
                        plain.font_style,
                    );
                    run.checklist = checklist_visual;
                    vec![run]
                };

                // Layout the content with proper text indentation
                let layout = self.layout_inline_content(
                    &block.content,
                    &block.block_type,
                    block_idx,
                    y,
                    content_start_x,
                    width - (content_start_x - start_x),
                    default_line_height,
                    false,
                    true,
                    true,
                    ctx,
                );
                let (mut content_runs, content_ranges, content_wraps, _y_after) = (
                    layout.lines,
                    layout.line_ranges,
                    layout.line_wraps,
                    layout.y_after,
                );

                let mut current_y = y;

                // The marker shares the item's first visual line, which may legitimately be
                // empty — an item whose content opens with a hard break, or an empty item. The
                // remaining lines are laid out either way, so a leading blank line cannot swallow
                // the rest of the item.
                let first_range = content_ranges.first().copied().unwrap_or((0, 0));
                let first_wrap = content_wraps.first().copied().unwrap_or(false);
                if let Some(first_line) = content_runs.first_mut() {
                    runs.append(first_line);
                }
                // Char range from the content runs alone (the marker run is not text).
                let char_start = runs
                    .iter()
                    .skip(1)
                    .map(|r| r.char_range.0)
                    .min()
                    .unwrap_or(first_range.0);
                let char_end = runs
                    .iter()
                    .skip(1)
                    .map(|r| r.char_range.1)
                    .max()
                    .unwrap_or(first_range.1);
                let visual_char_end = self.compute_visual_char_end(&runs, char_end, first_wrap);
                self.layout_lines.push(LayoutLine {
                    y: current_y,
                    height: default_line_height,
                    base_x: content_start_x,
                    block_index: block_idx,
                    char_start,
                    char_end,
                    visual_char_end,
                    runs,
                });
                current_y += default_line_height;

                // Add remaining lines
                for (idx, line_runs) in content_runs.iter().enumerate().skip(1) {
                    let (char_start, char_end) = content_ranges.get(idx).copied().unwrap_or((0, 0));
                    let wrapped = content_wraps.get(idx).copied().unwrap_or(false);
                    let visual_char_end =
                        self.compute_visual_char_end(line_runs, char_end, wrapped);

                    self.layout_lines.push(LayoutLine {
                        y: current_y,
                        height: default_line_height,
                        base_x: content_start_x,
                        block_index: block_idx,
                        char_start,
                        char_end,
                        visual_char_end,
                        runs: line_runs.clone(),
                    });
                    current_y += default_line_height;
                }

                // Trailing space below this item. Between items the tight
                // `list_item_spacing` is right, but a paragraph break within the
                // item (a continuation paragraph following) reads as a paragraph and
                // takes `paragraph_spacing`; where the list ends and normal text
                // resumes it likewise gets the fuller gap, so the list is set off
                // from what follows as clearly as from what precedes.
                current_y + self.list_interior_trailing(blocks, leaves, block_idx)
            }
            BlockType::Table { rows } => {
                // At the start of a list item, take the marker from an empty one.
                let marker = tree_walk::marker_block_type(&leaves[block_idx]).and_then(|item| {
                    self.layout_block(
                        &Block::new(item),
                        blocks,
                        leaves,
                        block_idx,
                        y,
                        full_width,
                        ctx,
                    );
                    self.layout_lines.pop()
                });
                let first_line = self.layout_lines.len();
                let y_after =
                    self.layout_table(block_idx, rows, y, interior_x, interior_width, ctx);
                if let (Some(marker), Some(line)) = (marker, self.layout_lines.get_mut(first_line))
                {
                    line.runs.splice(0..0, marker.runs);
                }
                y_after
            }
            BlockType::HorizontalRule => {
                self.layout_horizontal_rule(block_idx, y, interior_x, interior_width)
            }
            // A term lays out like a paragraph in the term font; its own indentation is
            // already in `interior_x` (a term carries no definition indent of its own,
            // and `definition_indent` sets the definition below it apart). The gap that
            // follows is tight so the term stays visually attached to that definition.
            BlockType::DefinitionTerm { .. } => {
                self.layout_inline_block(
                    block,
                    block_idx,
                    y,
                    interior_x,
                    interior_width,
                    default_line_height,
                    ctx,
                ) + self.theme.definition_term_spacing
            }
        }
    }

    /// Lay out a horizontal rule. The rule owns one row of `line_height`, painted
    /// by `draw_horizontal_rules` from the [`RuleLayout`] recorded here; the
    /// matching `LayoutLine` is deliberately empty — it exists so the rule is a
    /// hit-testable cursor stop like any other block, not because there is text.
    ///
    /// `horizontal_rule_spacing` opens the same extra gap above and below. Above it
    /// stacks onto whatever trailing space the previous block left; below it is
    /// paired with `paragraph_spacing` so a rule between two paragraphs sits
    /// symmetrically between them.
    fn layout_horizontal_rule(&mut self, block_idx: usize, y: i32, x: i32, width: i32) -> i32 {
        let pad = self.theme.horizontal_rule_spacing;
        let height = self.theme.line_height;
        let row_y = y + pad;

        self.layout_lines.push(LayoutLine {
            y: row_y,
            height,
            base_x: x,
            block_index: block_idx,
            char_start: 0,
            char_end: 0,
            visual_char_end: 0,
            runs: Vec::new(),
        });
        self.rule_layouts.push(RuleLayout {
            x,
            width,
            y: row_y,
            height,
        });

        row_y + height + pad + self.theme.paragraph_spacing
    }

    /// Lay out a read-only table: compute column widths, wrap each cell, and
    /// emit one `LayoutLine` per physical text line plus a `TableLayout` holding
    /// the grid geometry for `draw`. Modeled on the tdoc CLI's bordered grid.
    fn layout_table(
        &mut self,
        block_idx: usize,
        rows: &[TableRow],
        y: i32,
        start_x: i32,
        width: i32,
        ctx: &mut dyn RenderContext,
    ) -> i32 {
        const BORDER: i32 = 1;
        let pad_h = self.theme.table_cell_padding_h; // horizontal padding inside each cell
        let pad_v = self.theme.table_cell_padding_v; // vertical padding inside each row
        let line_height = self.theme.line_height;

        let column_count = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        if rows.is_empty() || column_count == 0 {
            return y;
        }

        // Natural (single-line) content width per column, measured with the
        // cell's font (header cells are bold and thus a touch wider).
        let plain = self.theme.plain_text;
        let mut natural = vec![0i32; column_count];
        for row in rows {
            for (col, cell) in row.cells.iter().enumerate() {
                let style = if cell.is_header {
                    FontStyle::Bold
                } else {
                    plain.font_style
                };
                let text = self.shown_cell_text(&cell.content).replace('\n', " ");
                let w = ctx.text_width(&text, plain.font_type, style, plain.font_size) as i32;
                natural[col] = natural[col].max(w);
            }
        }

        // Fit the columns into the available width. Each column needs PAD_H on
        // both sides; vertical borders add BORDER around/between columns.
        let cols = column_count as i32;
        let structural = (cols + 1) * BORDER + cols * 2 * pad_h;
        let min_col = (plain.font_size as i32).max(8); // keep ~1 char visible
        let budget = (width - structural).max(cols * min_col);
        let total_natural: i32 = natural.iter().sum();

        let mut col_width = vec![0i32; column_count];
        if total_natural <= budget || total_natural == 0 {
            col_width.copy_from_slice(&natural);
        } else {
            // Shrink proportionally to fit, never below min_col.
            for (c, &nat) in natural.iter().enumerate() {
                let scaled = (nat as i64 * budget as i64 / total_natural as i64) as i32;
                col_width[c] = scaled.max(min_col);
            }
        }

        // Vertical grid-line positions: a border sits at each col_x; the cell
        // interior between consecutive lines is PAD_H + content + PAD_H.
        let mut col_x = vec![0i32; column_count + 1];
        col_x[0] = start_x;
        for c in 0..column_count {
            col_x[c + 1] = col_x[c] + BORDER + pad_h + col_width[c] + pad_h;
        }

        let mut row_y = Vec::with_capacity(rows.len() + 1);
        let mut current_y = y;

        for (row_idx, row) in rows.iter().enumerate() {
            row_y.push(current_y);

            // Wrap each cell to its column width, capturing its visual lines.
            let mut cell_lines: Vec<Vec<Vec<VisualRun>>> = Vec::with_capacity(column_count);
            for col in 0..column_count {
                let mut lines = match row.cells.get(col) {
                    Some(cell) if !cell.content.is_empty() => {
                        let content = if cell.is_header {
                            bolden_inline(&cell.content)
                        } else {
                            cell.content.clone()
                        };
                        let cell_x = col_x[col] + BORDER + pad_h;
                        self.layout_inline_content(
                            &content,
                            &BlockType::Paragraph,
                            block_idx,
                            0,
                            cell_x,
                            col_width[col],
                            line_height,
                            // Force-break tokens too wide for the column so cell
                            // content can't bleed into the next column.
                            true,
                            // Tables are read-only; never reveal codes in cells.
                            false,
                            // Every cell starts at offset 0 of the same block, so
                            // cells can't be told apart in the kept measures.
                            false,
                            ctx,
                        )
                        .lines
                    }
                    _ => Vec::new(),
                };
                for run in lines.iter_mut().flatten() {
                    run.table_cell = Some((row_idx, col));
                }
                let alignment = row.cells.get(col).and_then(|cell| cell.alignment);
                let right = col_x[col] + BORDER + pad_h + col_width[col];
                for line in &mut lines {
                    align_line(ctx, line, right, alignment);
                }
                cell_lines.push(lines);
            }

            let row_line_count = cell_lines.iter().map(Vec::len).max().unwrap_or(0).max(1);

            // One LayoutLine per physical text line, gathering the matching
            // wrapped line from every cell so the shared draw loop renders them.
            let content_top = current_y + BORDER + pad_v;
            for li in 0..row_line_count {
                let mut runs: Vec<VisualRun> = Vec::new();
                for cell in &cell_lines {
                    if let Some(line) = cell.get(li) {
                        runs.extend(line.iter().cloned());
                    }
                }
                self.layout_lines.push(LayoutLine {
                    y: content_top + li as i32 * line_height,
                    height: line_height,
                    base_x: start_x,
                    block_index: block_idx,
                    char_start: 0,
                    char_end: 0,
                    visual_char_end: 0,
                    runs,
                });
            }

            current_y = content_top + row_line_count as i32 * line_height + pad_v;
        }

        row_y.push(current_y); // bottom border

        self.table_layouts.push(TableLayout {
            block_index: block_idx,
            col_x,
            row_y,
        });

        current_y + BORDER + self.theme.table_spacing
    }

    /// Layout an inline block (paragraph, heading, etc.)
    #[allow(clippy::too_many_arguments)]
    fn layout_inline_block(
        &mut self,
        block: &Block,
        block_idx: usize,
        y: i32,
        start_x: i32,
        width: i32,
        line_height: i32,
        ctx: &mut dyn RenderContext,
    ) -> i32 {
        let layout = self.layout_inline_content(
            &block.content,
            &block.block_type,
            block_idx,
            y,
            start_x,
            width,
            line_height,
            false,
            true,
            true,
            ctx,
        );
        let (lines, line_ranges, line_wraps, _y_after) = (
            layout.lines,
            layout.line_ranges,
            layout.line_wraps,
            layout.y_after,
        );

        let mut current_y = y;

        if lines.is_empty() {
            // Empty block - create an empty layout line for cursor positioning
            self.layout_lines.push(LayoutLine {
                y: current_y,
                height: line_height,
                base_x: start_x,
                block_index: block_idx,
                char_start: 0,
                char_end: 0,
                visual_char_end: 0,
                runs: Vec::new(),
            });
            current_y += line_height;
        } else {
            for (line_runs, ((char_start, char_end), wrapped)) in lines
                .into_iter()
                .zip(line_ranges.into_iter().zip(line_wraps))
            {
                let base_x = line_runs
                    .iter()
                    .filter(|r| !(r.char_range.0 == r.char_range.1 && r.inline_index.is_none()))
                    .map(|r| r.x)
                    .min()
                    .unwrap_or(start_x);

                let visual_char_end = self.compute_visual_char_end(&line_runs, char_end, wrapped);

                self.layout_lines.push(LayoutLine {
                    y: current_y,
                    height: line_height,
                    base_x,
                    block_index: block_idx,
                    char_start,
                    char_end,
                    visual_char_end,
                    runs: line_runs,
                });
                current_y += line_height;
            }
        }

        // Return the y directly below the last laid-out line — the bottom of the
        // inline content, with NO trailing block gap. Each block type owns its own
        // trailing spacing at the call site (a paragraph adds `paragraph_spacing`,
        // a heading its `heading_bottom_margin`), so this helper stays neutral and
        // a heading's margin is never inflated by the paragraph gap.
        current_y
    }

    /// Horizontally center the layout lines `from..` within a column of `width`
    /// (the runs already begin at the column's left edge). Used for centered
    /// headings; shifts each line's runs (and `base_x`) by half its slack so
    /// cursor hit-testing follows the visible text.
    fn center_layout_lines(&mut self, from: usize, width: i32) {
        for line in self.layout_lines[from..].iter_mut() {
            // Visual span of the line: leftmost run start to rightmost run end,
            // ignoring empty placeholder runs.
            let mut min_x = i32::MAX;
            let mut max_x = i32::MIN;
            for run in &line.runs {
                if run.char_range.0 == run.char_range.1 && run.inline_index.is_none() {
                    continue;
                }
                min_x = min_x.min(run.x);
                max_x = max_x.max(run.x + run.width);
            }
            if min_x == i32::MAX {
                continue; // nothing to center
            }
            let span = max_x - min_x;
            let offset = ((width - span) / 2).max(0);
            if offset == 0 {
                continue;
            }
            for run in &mut line.runs {
                run.x += offset;
            }
            line.base_x += offset;
        }
    }

    fn resolve_text_run_style(
        &self,
        base_font: FontSettings,
        text_style: &TextStyle,
    ) -> ResolvedRunStyle {
        let settings = if text_style.code {
            self.theme.code_text
        } else {
            base_font
        };

        let base_is_bold = matches!(settings.font_style, FontStyle::Bold | FontStyle::BoldItalic);
        let base_is_italic = matches!(
            settings.font_style,
            FontStyle::Italic | FontStyle::BoldItalic
        );

        let final_bold = text_style.bold || base_is_bold;
        let final_italic = text_style.italic || base_is_italic;

        let font_style = match (final_bold, final_italic) {
            (true, true) => FontStyle::BoldItalic,
            (true, false) => FontStyle::Bold,
            (false, true) => FontStyle::Italic,
            (false, false) => FontStyle::Regular,
        };

        let highlight = text_style.highlight;
        let mut background_color = settings.background_color;
        if highlight {
            background_color = Some(self.theme.highlight_color);
        }

        ResolvedRunStyle {
            font_type: settings.font_type,
            font_style,
            font_size: settings.font_size,
            font_color: settings.font_color,
            background_color,
            underline: text_style.underline,
            strikethrough: text_style.strikethrough,
        }
    }

    /// The number of the footnote that `run` refers to, if it is shown below the text.
    fn footnote_number(&self, run: &TextRun) -> Option<usize> {
        let span = run.raw.as_ref()?;
        let label = footnotes::reference(span)?;
        self.footnote_numbers.get(&footnotes::key(label)).copied()
    }

    /// Place the number of a footnote, right behind the word in front of it.
    #[allow(clippy::too_many_arguments)]
    fn push_footnote_number(
        &self,
        ctx: &mut dyn RenderContext,
        lines: &mut Vec<Vec<VisualRun>>,
        line_ranges: &mut Vec<(usize, usize)>,
        line_wraps: &mut Vec<bool>,
        current_line: &mut Vec<VisualRun>,
        current_x: &mut i32,
        current_y: &mut i32,
        start_x: i32,
        width: i32,
        line_height: i32,
        number: usize,
        char_range: (usize, usize),
        inline_index: usize,
        block_idx: usize,
        style: ResolvedRunStyle,
    ) {
        let mut text = superscript(number);
        // Two superscript numbers in a row would look like a single one.
        let mut previous = current_line.iter().rev().filter(|run| !run.text.is_empty());
        if previous
            .next()
            .is_some_and(|run| run.text.ends_with(SUPERSCRIPTS))
        {
            text.insert(0, ',');
        }
        let (font, fstyle, size) = (style.font_type, style.font_style, style.font_size);
        let text_width = ctx.text_width(&text, font, fstyle, size) as i32;
        wrap_to_fit(
            lines,
            line_ranges,
            line_wraps,
            current_line,
            current_x,
            current_y,
            start_x,
            width,
            line_height,
            char_range.0,
            text_width,
        );
        let text = text.into();
        let mut run = run_from_style(
            text,
            *current_x,
            text_width,
            char_range,
            inline_index,
            block_idx,
            style,
        );
        run.replaced = true;
        current_line.push(run);
        *current_x += text_width;
    }

    /// The text of a table cell the way it is shown.
    fn shown_cell_text(&self, content: &[InlineContent]) -> String {
        let mut text = String::new();
        for item in content {
            match item {
                InlineContent::Text(run) => match self.footnote_number(run) {
                    Some(number) => {
                        if text.ends_with(SUPERSCRIPTS) {
                            text.push(',');
                        }
                        text.push_str(&superscript(number));
                    }
                    None => text.push_str(&run.text),
                },
                InlineContent::Link { content, .. } if self.theme.link_uses_content_style => {
                    text.push_str(&self.shown_cell_text(content));
                }
                _ => text.push_str(&item.to_plain_text()),
            }
        }
        text
    }

    /// The color of the raw unit that stands for the given span.
    fn raw_unit_color(&self, span: &tdoc::Span) -> u32 {
        match span.style {
            tdoc::InlineStyle::Link => self.theme.link_color,
            _ => self.theme.raw_color,
        }
    }

    fn resolve_link_run_style(&self, base_font: FontSettings) -> ResolvedRunStyle {
        let mut style = self.resolve_text_run_style(base_font, &TextStyle::plain());
        style.font_color = self.theme.link_color;
        style.underline = true;
        style
    }

    /// Resolved style of a reveal-codes tag: the theme's tag colors, plain weight.
    fn reveal_tag_style(&self) -> ResolvedRunStyle {
        let base = self.theme.plain_text;
        ResolvedRunStyle {
            font_type: base.font_type,
            font_style: FontStyle::Regular,
            font_size: base.font_size,
            font_color: self.theme.reveal_tag_fg,
            background_color: Some(self.theme.reveal_tag_bg),
            underline: false,
            strikethrough: false,
        }
    }

    /// Layout inline content with word wrapping
    /// Returns (lines of runs, final_y)
    #[allow(clippy::too_many_arguments)]
    fn layout_inline_content(
        &mut self,
        content: &[InlineContent],
        block_type: &BlockType,
        block_idx: usize,
        y: i32,
        start_x: i32,
        width: i32,
        line_height: i32,
        break_long_words: bool,
        allow_reveal: bool,
        keep_measures: bool,
        ctx: &mut dyn RenderContext,
    ) -> InlineContentLayout {
        // The block's text runs as measured by an earlier layout, and kept for
        // the next (see `measured_runs`) — unless the caller lays out content
        // that isn't the block's own text, as a table does each of its cells.
        let mut kept = keep_measures
            .then(|| self.measured_runs.get_mut(block_idx).map(std::mem::take))
            .flatten();
        let mut cache = RunCache {
            block: kept.as_mut(),
            next: 0,
            scratch: BlockMeasures::default(),
        };
        let mut lines: Vec<Vec<VisualRun>> = Vec::new();
        let mut line_wraps: Vec<bool> = Vec::new();
        let mut line_ranges: Vec<(usize, usize)> = Vec::new();
        let mut current_line: Vec<VisualRun> = Vec::new();
        let mut current_x = start_x;
        let mut current_y = y;
        let mut char_offset = 0;

        let base_font = match block_type {
            BlockType::Heading { level } => match level {
                1 => self.theme.header_level_1,
                2 => self.theme.header_level_2,
                3 => self.theme.header_level_3,
                4 => self.theme.header_level_4,
                5 => self.theme.header_level_5,
                _ => self.theme.header_level_6,
            },
            BlockType::BlockQuote | BlockType::Alert { .. } => self.theme.quote_text,
            BlockType::CodeBlock { .. } => self.theme.code_text,
            BlockType::DefinitionTerm { .. } => self.theme.definition_term,
            _ => self.theme.plain_text,
        };

        // Reveal codes: surface inline-style boundaries as opening/closing tags
        // interleaved with the text. The reconciler tracks the open tags so
        // a style stays open across an inner style's span (classic nesting). Off
        // unless the caller permits it (not for read-only table cells) and the
        // editor is in reveal mode.
        let reveal = allow_reveal && self.editor.reveal_codes();
        let reveal_style = self.reveal_tag_style();
        let mut reconciler = RevealReconciler::new();

        let mut pending_empty_line = false;

        for (inline_idx, item) in content.iter().enumerate() {
            if reveal && let Some(target) = item_reveal_styles(item) {
                let (closes, opens) = reconciler.reconcile(&target);
                emit_reveal_tags(
                    ctx,
                    &mut lines,
                    &mut line_ranges,
                    &mut line_wraps,
                    &mut current_line,
                    &mut current_x,
                    &mut current_y,
                    start_x,
                    width,
                    line_height,
                    char_offset,
                    block_idx,
                    reveal_style,
                    base_font.font_size as i32,
                    self.theme.reveal_tag_text,
                    &closes,
                    &opens,
                );
            }
            match item {
                InlineContent::Text(run) => {
                    pending_empty_line = false;
                    let mut style = self.resolve_text_run_style(base_font, &run.style);
                    // Only raw units can have more than one line.
                    let mut texts = vec![run.text.as_str()];
                    if let Some(span) = &run.raw {
                        style.font_color = self.raw_unit_color(span);
                        texts = run.text.split('\n').collect();
                    }
                    if let Some(number) = self.footnote_number(run) {
                        self.push_footnote_number(
                            ctx,
                            &mut lines,
                            &mut line_ranges,
                            &mut line_wraps,
                            &mut current_line,
                            &mut current_x,
                            &mut current_y,
                            start_x,
                            width,
                            line_height,
                            number,
                            (char_offset, char_offset + run.text.len()),
                            inline_idx,
                            block_idx,
                            style,
                        );
                        char_offset += run.text.len();
                        continue;
                    }
                    let mut line_offset = char_offset;
                    for (line_idx, text) in texts.into_iter().enumerate() {
                        if line_idx > 0 {
                            push_line(
                                &mut lines,
                                &mut line_ranges,
                                &mut line_wraps,
                                &mut current_line,
                                line_offset - 1,
                                false,
                            );
                            current_x = start_x;
                            current_y += line_height;
                        }
                        let measured = cache.measured(
                            ctx,
                            text,
                            line_offset,
                            &style,
                            self.theme.wrap_defer_trailing_space,
                        );
                        layout_styled_text(
                            ctx,
                            &mut lines,
                            &mut line_ranges,
                            &mut line_wraps,
                            &mut current_line,
                            &mut current_x,
                            &mut current_y,
                            start_x,
                            width,
                            line_height,
                            break_long_words,
                            measured,
                            line_offset,
                            inline_idx,
                            block_idx,
                            style,
                        );
                        line_offset += text.len() + 1;
                    }
                    char_offset += run.text.len();
                }
                InlineContent::Link {
                    link: _,
                    content: link_content,
                } => {
                    pending_empty_line = false;
                    if self.theme.link_uses_content_style {
                        // Lay out each inner span with its own weight/slant and
                        // paint the link color + underline over it — per-span,
                        // the way classic Pure merged the link style onto each
                        // span. Wrapping matches plain text (word by word).
                        for inner in link_content {
                            let inner_text = inner.to_plain_text();
                            let mut style = match inner {
                                InlineContent::Text(run) => {
                                    self.resolve_text_run_style(base_font, &run.style)
                                }
                                _ => self.resolve_text_run_style(base_font, &TextStyle::plain()),
                            };
                            style.font_color = match inner {
                                InlineContent::Text(TextRun {
                                    raw: Some(span), ..
                                }) => self.raw_unit_color(span),
                                _ => self.theme.link_color,
                            };
                            style.underline = true;
                            // Reveal codes: show the inner runs' style tags nested
                            // inside the link's `[Link>`…`<Link]`. The reconciler
                            // already holds `Link`; reconcile each inner run to
                            // `Link` + its own styles so e.g. a bold link shows
                            // `[Link>[Bold>…<Bold]<Link]`.
                            if reveal {
                                let mut target = vec![RevealStyle::Link];
                                if let InlineContent::Text(run) = inner {
                                    target.extend(reveal_styles(&run.style));
                                }
                                let (closes, opens) = reconciler.reconcile(&target);
                                emit_reveal_tags(
                                    ctx,
                                    &mut lines,
                                    &mut line_ranges,
                                    &mut line_wraps,
                                    &mut current_line,
                                    &mut current_x,
                                    &mut current_y,
                                    start_x,
                                    width,
                                    line_height,
                                    char_offset,
                                    block_idx,
                                    reveal_style,
                                    base_font.font_size as i32,
                                    self.theme.reveal_tag_text,
                                    &closes,
                                    &opens,
                                );
                            }
                            if let InlineContent::Text(run) = inner
                                && let Some(number) = self.footnote_number(run)
                            {
                                self.push_footnote_number(
                                    ctx,
                                    &mut lines,
                                    &mut line_ranges,
                                    &mut line_wraps,
                                    &mut current_line,
                                    &mut current_x,
                                    &mut current_y,
                                    start_x,
                                    width,
                                    line_height,
                                    number,
                                    (char_offset, char_offset + inner_text.len()),
                                    inline_idx,
                                    block_idx,
                                    style,
                                );
                                char_offset += inner_text.len();
                                continue;
                            }
                            let measured = cache.measured(
                                ctx,
                                &inner_text,
                                char_offset,
                                &style,
                                self.theme.wrap_defer_trailing_space,
                            );
                            layout_styled_text(
                                ctx,
                                &mut lines,
                                &mut line_ranges,
                                &mut line_wraps,
                                &mut current_line,
                                &mut current_x,
                                &mut current_y,
                                start_x,
                                width,
                                line_height,
                                break_long_words,
                                measured,
                                char_offset,
                                inline_idx,
                                block_idx,
                                style,
                            );
                            char_offset += inner_text.len();
                        }
                    } else {
                        // Flat link style (pixel backends): one run, plain weight.
                        let style = self.resolve_link_run_style(base_font);
                        let text = link_content
                            .iter()
                            .map(|c| c.to_plain_text())
                            .collect::<String>();

                        let measured = cache.measured_token(
                            ctx,
                            &text,
                            char_offset,
                            &style,
                            self.theme.wrap_defer_trailing_space,
                        );
                        push_token_wrapped(
                            ctx,
                            &mut lines,
                            &mut line_ranges,
                            &mut line_wraps,
                            &mut current_line,
                            &mut current_x,
                            &mut current_y,
                            start_x,
                            width,
                            line_height,
                            break_long_words,
                            measured.source,
                            0..text.len(),
                            measured.tokens[0].widths,
                            char_offset,
                            inline_idx,
                            block_idx,
                            style,
                        );
                        char_offset += text.len();
                    }
                }
                InlineContent::HardBreak => {
                    push_line(
                        &mut lines,
                        &mut line_ranges,
                        &mut line_wraps,
                        &mut current_line,
                        char_offset,
                        false,
                    );
                    current_x = start_x;
                    current_y += line_height;
                    char_offset += 1;
                    pending_empty_line = true;
                }
            }
        }

        // Close any reveal tags still open after the last run.
        if reveal {
            let closes = reconciler.finish();
            emit_reveal_tags(
                ctx,
                &mut lines,
                &mut line_ranges,
                &mut line_wraps,
                &mut current_line,
                &mut current_x,
                &mut current_y,
                start_x,
                width,
                line_height,
                char_offset,
                block_idx,
                reveal_style,
                base_font.font_size as i32,
                self.theme.reveal_tag_text,
                &closes,
                &[],
            );
        }

        let is_empty = lines.is_empty();

        if !current_line.is_empty() {
            push_line(
                &mut lines,
                &mut line_ranges,
                &mut line_wraps,
                &mut current_line,
                char_offset,
                false,
            );
        } else if pending_empty_line {
            // Preserve the trailing hard break by materializing an empty visual line.
            push_line(
                &mut lines,
                &mut line_ranges,
                &mut line_wraps,
                &mut current_line,
                char_offset,
                false,
            );
        }

        drop(cache);
        if let Some(runs) = kept {
            self.measured_runs[block_idx] = runs;
        }

        InlineContentLayout {
            lines,
            line_ranges,
            line_wraps,
            y_after: if is_empty { y } else { current_y },
        }
    }

    /// Check if a visual run intersects with the current selection
    /// Returns None if no selection, or Some((start_offset, end_offset)) relative to the run
    fn get_run_selection_range(&self, run: &VisualRun) -> Option<(usize, usize)> {
        let (a, b) = self.editor.selection()?;
        // Normalize selection so start <= end (document order).
        let (sel_start, sel_end) = if a <= b { (a, b) } else { (b, a) };
        let sel_start_idx = self.index_for_path(&sel_start.path)?;
        let sel_end_idx = self.index_for_path(&sel_end.path)?;

        // Check if this run's block is within the selection
        if run.block_index < sel_start_idx || run.block_index > sel_end_idx {
            return None;
        }

        // Determine the selection range within this run
        let run_start = run.char_range.0;
        let run_end = run.char_range.1;

        let sel_start_offset = if run.block_index == sel_start_idx {
            sel_start.offset
        } else {
            0
        };

        let sel_end_offset = if run.block_index == sel_end_idx {
            sel_end.offset
        } else {
            usize::MAX
        };

        // Check if run intersects with selection
        if run_end <= sel_start_offset || run_start >= sel_end_offset {
            return None;
        }

        // Calculate the intersection
        let start_in_run = sel_start_offset
            .saturating_sub(run_start)
            .min(run_end - run_start);
        let end_in_run = sel_end_offset
            .saturating_sub(run_start)
            .min(run_end - run_start);

        Some((start_in_run, end_in_run))
    }

    /// Draw the grid lines and header-cell backgrounds for every table block.
    /// Cell text itself is drawn by the normal `LayoutLine` run loop; this only
    /// paints the structural decoration around it.
    /// Draw a rule under each level-2/3 heading (`=` for H2, `-` for H3) when
    /// `theme.heading_underline` is set. The rule lands in the blank row directly
    /// below the heading — purely decorative, so it never enters the cursor model.
    fn draw_heading_underlines(&self, ctx: &mut dyn RenderContext) {
        if !self.theme.heading_underline {
            return;
        }
        let viewport_top = self.scroll_offset;
        let viewport_bottom = self.scroll_offset + self.h;
        for i in 0..self.layout_lines.len() {
            let line = &self.layout_lines[i];
            let ch = match self
                .layout_blocks
                .get(line.block_index)
                .map(|b| &b.block_type)
            {
                Some(BlockType::Heading { level: 2 }) => '=',
                Some(BlockType::Heading { level: 3 }) => '-',
                _ => continue,
            };
            if !self.is_last_visual_line_in_block(i) {
                continue;
            }
            // Span of the heading text on this line.
            let mut min_x = i32::MAX;
            let mut max_x = i32::MIN;
            for run in &line.runs {
                if run.char_range.0 == run.char_range.1 && run.inline_index.is_none() {
                    continue;
                }
                min_x = min_x.min(run.x);
                max_x = max_x.max(run.x + run.width);
            }
            if min_x == i32::MAX {
                continue;
            }
            let rule_y = line.y + line.height;
            if rule_y < viewport_top || rule_y > viewport_bottom {
                continue;
            }
            let count = (max_x - min_x).max(1) as usize;
            let rule: String = ch.to_string().repeat(count);
            let f = self.theme.plain_text;
            ctx.set_font(f.font_type, FontStyle::Regular, f.font_size);
            ctx.set_color(self.theme.structural_color);
            ctx.draw_text(&rule, self.x + min_x, self.y + rule_y - self.scroll_offset);
        }
    }

    /// Draw classic-Pure code fences: a full-content-width rule above the first
    /// and below the last line of every code block. The rule rows live in the
    /// block's `code_block_padding`, so they neither count as content lines nor
    /// collide with the code text. The upper one shows the language.
    fn draw_code_fences(&self, ctx: &mut dyn RenderContext) {
        if !self.theme.code_block_fence {
            return;
        }
        let viewport_top = self.scroll_offset;
        let viewport_bottom = self.scroll_offset + self.h;
        let f = self.theme.code_text;
        // Fence width is measured in cells via the code font's space width.
        let cell = (ctx.text_width("-", f.font_type, f.font_style, f.font_size) as i32).max(1);

        let mut block = usize::MAX;
        let mut first_y = 0;
        let mut last_y = 0;
        let flush = |display: &Self, block: usize, ctx: &mut dyn RenderContext, ys: [i32; 2]| {
            if ys.iter().all(|y| *y < viewport_top || *y > viewport_bottom) {
                return;
            }
            let mut content_left = display.theme.padding_horizontal;
            let content_right = display.w - display.theme.padding_horizontal;
            // In an alert, stay on the right of its bar.
            if !display.layout_leaf_alerts[block].is_empty() {
                let mut lines = display.layout_lines.iter();
                if let Some(line) = lines.find(|line| line.block_index == block) {
                    content_left = line.base_x - display.theme.code_block_indent;
                }
            }
            let count = ((content_right - content_left) / cell).max(1) as usize;
            let rule: String = "-".repeat(count);
            let language = match &display.layout_blocks[block].block_type {
                BlockType::CodeBlock { language } => language.as_deref(),
                _ => None,
            };
            let upper_rule = match language {
                Some(language) => {
                    let mut text = format!("-- {language} ");
                    let mut width = |text: &str| {
                        ctx.text_width(text, f.font_type, f.font_style, f.font_size) as i32
                    };
                    while width(&text) > content_right - content_left && text.pop().is_some() {}
                    let used = (width(&text) + cell - 1) / cell;
                    text + &"-".repeat(count.saturating_sub(used as usize))
                }
                None => rule.clone(),
            };
            for (rule_y, rule) in ys.into_iter().zip([&upper_rule, &rule]) {
                if rule_y < viewport_top || rule_y > viewport_bottom {
                    continue;
                }
                ctx.set_font(f.font_type, FontStyle::Regular, f.font_size);
                ctx.set_color(display.theme.structural_color);
                ctx.draw_text(
                    rule,
                    display.x + content_left,
                    display.y + rule_y - display.scroll_offset,
                );
            }
        };
        for line in &self.layout_lines {
            let is_code = matches!(
                self.layout_blocks
                    .get(line.block_index)
                    .map(|b| &b.block_type),
                Some(BlockType::CodeBlock { .. })
            );
            if !is_code {
                continue;
            }
            if line.block_index != block {
                if block != usize::MAX {
                    let ys = [
                        first_y - self.theme.line_height,
                        last_y + self.theme.line_height,
                    ];
                    flush(self, block, ctx, ys);
                }
                block = line.block_index;
                first_y = line.y;
            }
            last_y = line.y;
        }
        if block != usize::MAX {
            let ys = [
                first_y - self.theme.line_height,
                last_y + self.theme.line_height,
            ];
            flush(self, block, ctx, ys);
        }
    }

    /// Draw every horizontal rule: a line spanning the block's content column, or
    /// — when `theme.horizontal_rule_as_text` is set — the centered
    /// `───── • ─────` ornament `tdoc`'s terminal formatter uses. A rule's layout
    /// line carries no runs, so this pass is the only thing that paints it.
    fn draw_horizontal_rules(&self, ctx: &mut dyn RenderContext) {
        let viewport_top = self.scroll_offset;
        let viewport_bottom = self.scroll_offset + self.h;
        let f = self.theme.plain_text;

        for rule in &self.rule_layouts {
            if rule.y + rule.height < viewport_top || rule.y > viewport_bottom {
                continue;
            }
            ctx.set_color(self.theme.horizontal_rule_color);

            if self.theme.horizontal_rule_as_text {
                // Five box-drawing glyphs either side of a spaced bullet, centered
                // in the content column — the same ornament tdoc prints.
                const ORNAMENT: &str = "───── • ─────";
                let width =
                    ctx.text_width(ORNAMENT, f.font_type, FontStyle::Regular, f.font_size) as i32;
                let x = rule.x + (rule.width - width).max(0) / 2;
                ctx.set_font(f.font_type, FontStyle::Regular, f.font_size);
                ctx.draw_text(
                    ORNAMENT,
                    self.x + x,
                    self.y + rule.y - self.scroll_offset + f.font_size as i32,
                );
            } else {
                // A thin bar centered in the rule's row.
                let thickness = self.theme.horizontal_rule_thickness.max(1);
                let top = rule.y + (rule.height - thickness).max(0) / 2;
                ctx.draw_rect_filled(
                    self.x + rule.x,
                    self.y + top - self.scroll_offset,
                    rule.width.max(0),
                    thickness,
                );
            }
        }
    }

    fn draw_tables(&self, ctx: &mut dyn RenderContext) {
        let viewport_top = self.scroll_offset;
        let viewport_bottom = self.scroll_offset + self.h;
        let blocks = &self.layout_blocks;

        for table in &self.table_layouts {
            let (top, bottom) = match (table.row_y.first(), table.row_y.last()) {
                (Some(&t), Some(&b)) => (t, b),
                _ => continue,
            };
            // Skip tables entirely outside the viewport.
            if bottom < viewport_top || top > viewport_bottom {
                continue;
            }
            let left = *table.col_x.first().unwrap();
            let right = *table.col_x.last().unwrap();

            let sx = self.x;
            let sy = self.y - self.scroll_offset;

            // Header-cell backgrounds, drawn first so text and grid sit on top.
            if let Some(BlockType::Table { rows }) =
                blocks.get(table.block_index).map(|b| &b.block_type)
            {
                ctx.set_color(self.theme.table_header_background);
                for (r, row) in rows.iter().enumerate() {
                    if r + 1 >= table.row_y.len() {
                        break;
                    }
                    let cell_top = sy + table.row_y[r];
                    let cell_h = table.row_y[r + 1] - table.row_y[r];
                    for (c, cell) in row.cells.iter().enumerate() {
                        if cell.is_header && c + 1 < table.col_x.len() {
                            let cx = sx + table.col_x[c];
                            let cw = table.col_x[c + 1] - table.col_x[c];
                            ctx.draw_rect_filled(cx, cell_top, cw, cell_h);
                        }
                    }
                }
            }

            // Grid lines.
            ctx.set_color(self.theme.table_border_color);
            for &x in &table.col_x {
                ctx.draw_line(sx + x, sy + top, sx + x, sy + bottom);
            }
            for &yv in &table.row_y {
                ctx.draw_line(sx + left, sy + yv, sx + right, sy + yv);
            }
        }
    }

    /// Draw the markers of list items that start with a quote or alert.
    fn draw_quote_markers(&self, ctx: &mut dyn RenderContext) {
        let f = self.theme.plain_text;
        for marker in &self.quote_markers {
            let mut lines = self.layout_lines.iter();
            let line = lines.position(|line| line.block_index == marker.block_index);
            let Some(line) = line else {
                continue;
            };
            let top = self.top_of_titles(line, marker.level);
            let y = top.unwrap_or(self.layout_lines[line].y) - self.scroll_offset;
            if y + self.theme.line_height < 0 || y > self.h {
                continue;
            }
            ctx.set_font(f.font_type, f.font_style, f.font_size);
            ctx.set_color(self.theme.structural_color);
            let baseline = self.y + y + f.font_size as i32;
            ctx.draw_text(&marker.text, self.x + marker.x, baseline);
        }
    }

    fn draw_alert_titles(&self, ctx: &mut dyn RenderContext) {
        let f = self.theme.plain_text;
        for title in &self.alert_titles {
            let y = title.y - self.scroll_offset;
            if y + self.theme.line_height < 0 || y > self.h {
                continue;
            }
            ctx.set_font(f.font_type, FontStyle::Bold, f.font_size);
            ctx.set_color(f.font_color);
            let baseline = self.y + y + f.font_size as i32;
            ctx.draw_text(&title.text, self.x + title.x, baseline);
        }
    }

    /// Draw the vertical quote bars for every visible line.
    ///
    /// A bar is drawn from a line's top down to the *next* line's top whenever that
    /// next line carries the same bar (same nesting level, same column) — bridging the
    /// inter-paragraph / inter-block gaps so a multi-paragraph quote (or a quote broken
    /// up by list items and nested content) renders as one unbroken rule instead of a
    /// dashed stack of segments. When the next line drops the level, the bar stops at
    /// the current line's bottom. Columns come from `layout_leaf_bars`, which already
    /// shifts inner bars right to account for interleaved list nesting.
    fn draw_quote_bars(
        &self,
        ctx: &mut dyn RenderContext,
        viewport_top: i32,
        viewport_bottom: i32,
    ) {
        let lh = self.theme.line_height.max(1);
        for (i, line) in self.layout_lines.iter().enumerate() {
            let bars = match self.layout_leaf_bars.get(line.block_index) {
                Some(b) if !b.is_empty() => b,
                _ => continue,
            };
            let next = self.layout_lines.get(i + 1);
            let next_bars = next.and_then(|nl| self.layout_leaf_bars.get(nl.block_index));
            for (level, &bx) in bars.iter().enumerate() {
                let alert = self.alert_at_level(line.block_index, level);
                // Bridge the gap to the next line only when it shares this exact bar.
                let bottom_content = match (next, next_bars) {
                    (Some(nl), Some(nb))
                        if nb.get(level) == Some(&bx)
                            && self.alert_at_level(nl.block_index, level) == alert =>
                    {
                        nl.y
                    }
                    _ if alert.is_some() => self.bottom_of_block(line),
                    _ => line.y + line.height,
                };
                let top_content = self.top_of_titles(i, level).unwrap_or(line.y);
                if bottom_content < viewport_top || top_content > viewport_bottom {
                    continue;
                }
                let x = self.x + bx;
                let top_y = self.y + top_content - self.scroll_offset;
                let bottom_y = self.y + bottom_content - self.scroll_offset;
                ctx.set_color(alert.map_or(self.theme.quote_bar_color, |(color, _)| color));
                if self.theme.quote_bar_as_text {
                    let bar = if alert.is_some() { "▌" } else { "|" };
                    let mut ry = top_y;
                    while ry < bottom_y {
                        ctx.draw_text(bar, x, ry);
                        ry += lh;
                    }
                } else if alert.is_some() {
                    let width = self.theme.quote_bar_width as i32;
                    ctx.draw_rect_filled(x, top_y, width, bottom_y - top_y);
                } else {
                    ctx.draw_line(x, top_y, x, bottom_y);
                }
            }
        }
    }

    /// Draw the widget
    pub fn draw(&mut self, ctx: &mut dyn RenderContext) {
        self.layout(ctx);

        // Draw background
        ctx.set_color(self.theme.background_color);
        ctx.draw_rect_filled(self.x, self.y, self.w, self.h);

        // Set up clipping
        ctx.push_clip(self.x, self.y, self.w, self.h);
        self.draw_content(ctx);
        self.draw_footnotes(ctx);
        ctx.pop_clip();
    }

    fn draw_content(&mut self, ctx: &mut dyn RenderContext) {
        // Draw visible lines
        let viewport_top = self.scroll_offset;
        let viewport_bottom = self.scroll_offset + self.h;

        // Table grid lines and header fills sit behind the cell text.
        self.draw_tables(ctx);

        // Heading rules (`===`/`---` under H2/H3) and code fences when the
        // backend asks for them.
        self.draw_heading_underlines(ctx);
        self.draw_code_fences(ctx);

        // Horizontal rules — contentless blocks with nothing in the run loop to
        // paint them.
        self.draw_horizontal_rules(ctx);

        // Vertical quote bars run behind the text so a quote's paragraphs, list
        // items and nested content read as one continuous rule.
        self.draw_quote_bars(ctx, viewport_top, viewport_bottom);
        self.draw_alert_titles(ctx);
        self.draw_quote_markers(ctx);

        for line in &self.layout_lines {
            if line.y + line.height < viewport_top || line.y > viewport_bottom {
                continue;
            }

            // Resolve the hovered link (if any) to this frame's leaf index for comparison.
            let hovered_idx = self
                .hovered_link
                .as_ref()
                .and_then(|(path, inline)| self.index_for_path(path).map(|idx| (idx, *inline)));

            for run in &line.runs {
                // Check if this run is part of a hovered link
                let is_hovered = hovered_idx.is_some_and(|(idx, inline)| {
                    run.block_index == idx && run.inline_index == Some(inline)
                });

                let descent = ctx.text_descent(run.font_type, run.font_style, run.font_size);
                ctx.set_font(run.font_type, run.font_style, run.font_size);
                ctx.set_color(run.font_color);

                let line_top = self.y + line.y - self.scroll_offset;
                let draw_x = self.x + run.x;

                if let Some(checklist) = &run.checklist {
                    let mut box_size = checklist.box_size;
                    if box_size > line.height {
                        box_size = line.height;
                    }
                    if box_size <= 0 {
                        continue;
                    }

                    let box_y = line_top + (line.height - box_size) / 2 + descent / 2;
                    ctx.draw_checkbox(draw_x, box_y, box_size, checklist.checked);

                    continue;
                }

                let draw_y = line_top + run.font_size as i32;

                // Reveal-codes tags drawn as shapes: paint the pointed box, then
                // the bare label inside it. They carry no document text, so none
                // of the selection/hover/search decorations below apply.
                if let Some(RevealTagRun::Shape { kind, baseline }) = run.reveal_tag {
                    let (pad, point) = reveal_tag_metrics(run.font_size);
                    let (box_y, height) = reveal_tag_box(
                        line_top,
                        line.height,
                        baseline,
                        run.font_size as i32,
                        descent,
                    );
                    ctx.draw_reveal_tag(RevealTag {
                        x: draw_x,
                        y: box_y,
                        width: run.width,
                        height,
                        point,
                        kind,
                        fill: self.theme.reveal_tag_bg,
                        border: self.theme.reveal_tag_border,
                    });
                    let label_x = draw_x
                        + pad
                        + match kind {
                            RevealTagKind::Open => 0,
                            RevealTagKind::Close => point,
                        };
                    ctx.set_color(run.font_color);
                    // The label rides the line's baseline, not the tag's own
                    // top-aligned one (`draw_y`), so it lines up with the text.
                    ctx.draw_text(&run.text, label_x, line_top + baseline);
                    continue;
                }

                // Draw inline highlight background for styles that specify a bgcolor
                // (e.g., text highlight). Draw this first so selection can paint over it.
                {
                    let text_width =
                        ctx.text_width(&run.text, run.font_type, run.font_style, run.font_size)
                            as i32;
                    if let Some(col) = run.background_color {
                        ctx.set_color(col);
                        ctx.draw_rect_filled(draw_x, line_top, text_width, line.height);
                        ctx.set_color(run.font_color); // Restore text color for text drawing
                    }
                }

                // Draw background for hover (if link is hovered)
                // Draw this BEFORE selection so selection remains visible on top
                if is_hovered {
                    let text_width =
                        ctx.text_width(&run.text, run.font_type, run.font_style, run.font_size)
                            as i32;
                    ctx.set_color(self.theme.link_hover_background);
                    ctx.draw_rect_filled(draw_x, line_top, text_width, line.height);
                    ctx.set_color(run.font_color); // Restore text color
                }

                // Draw search highlights (if run contains search matches)
                // Draw BEFORE selection so selection takes priority
                for (range, is_current) in self.get_run_search_highlights(run) {
                    let mut width = |text: &str| {
                        ctx.text_width(text, run.font_type, run.font_style, run.font_size) as i32
                    };
                    let before_width = width(&run.text[..range.start]);
                    let match_width = width(&run.text[range]);

                    // Use different color for current match vs other matches
                    ctx.set_color(if is_current {
                        self.theme.search_current_highlight_color
                    } else {
                        self.theme.search_highlight_color
                    });
                    ctx.draw_rect_filled(draw_x + before_width, line_top, match_width, line.height);
                    ctx.set_color(run.font_color); // Restore text color
                }

                // Draw selection highlight (if run is selected)
                // Draw AFTER hover so the selection rectangle is on top
                if let Some((sel_start, sel_end)) = self.get_run_selection_range(run)
                    && sel_end > sel_start
                {
                    // Measure the text before and within selection
                    let selected = run.shown(sel_start..sel_end);
                    let text_before = &run.text[..selected.start];
                    let text_selected = &run.text[selected];

                    let before_width =
                        ctx.text_width(text_before, run.font_type, run.font_style, run.font_size)
                            as i32;
                    let sel_width =
                        ctx.text_width(text_selected, run.font_type, run.font_style, run.font_size)
                            as i32;

                    ctx.set_color(self.theme.selection_color);
                    ctx.draw_rect_filled(draw_x + before_width, line_top, sel_width, line.height);
                    ctx.set_color(run.font_color); // Restore text color
                }

                ctx.set_underline(run.underline);
                ctx.set_strikethrough(run.strikethrough);
                ctx.draw_text(&run.text, draw_x, draw_y);
                ctx.set_underline(false);
                ctx.set_strikethrough(false);

                let text_width =
                    ctx.text_width(&run.text, run.font_type, run.font_style, run.font_size) as i32;

                // Pixel backends draw decorations as separate lines; cell backends
                // fold them into the glyph attributes above instead.
                if self.theme.text_decoration_lines {
                    if run.underline {
                        ctx.draw_line(draw_x, draw_y + 2, draw_x + text_width, draw_y + 2);
                    }
                    if run.strikethrough {
                        // Line through the middle of the text (~half the font size).
                        let descent =
                            ctx.text_descent(run.font_type, run.font_style, run.font_size);
                        let strike_y = draw_y - (run.font_size as i32) / 2 + descent / 2 + 1;
                        ctx.set_color(0xaaaaaaff);
                        ctx.draw_rect_filled(draw_x, strike_y, text_width, 1);
                    }
                }
            }
        }

        // Draw cursor (only when widget has keyboard focus)
        if self.cursor_visible
            && ctx.has_focus()
            && self.blink_on
            && let Some((cx, cy, ch)) = self.get_cursor_visual_position(ctx)
        {
            let screen_y = self.y + cy - self.scroll_offset;
            let screen_x = self.x + cx;

            if screen_y >= self.y && screen_y < self.y + self.h {
                // At an inline-style boundary the caret leans toward the side whose
                // style newly typed text will take, so one logical offset reads as
                // two visually distinct caret positions even with reveal codes off.
                // Suppressed when a selection is active (the lean is about where
                // typing lands, which doesn't apply to a selection), under reveal
                // codes (which draws the tags themselves), and on a cell backend
                // that can't render the lean (folded into `affinity_active`). The
                // backend decides how to draw the lean; the default draws head and
                // foot ticks.
                let lean = if !self.reveal_codes()
                    && self.editor.selection().is_none()
                    && self.editor.affinity_active()
                    && self.editor.cursor_at_style_boundary()
                {
                    match self.editor.cursor_affinity() {
                        Affinity::Left => CaretLean::Left,
                        Affinity::Right => CaretLean::Right,
                    }
                } else {
                    CaretLean::None
                };
                ctx.set_color(self.theme.cursor_color);
                ctx.draw_caret(screen_x, screen_y, ch, lean);
            }
        }
    }

    /// The cursor's on-screen position in widget coordinates, scroll-adjusted:
    /// `(x, y)` where `y` is already offset by the scroll position. Returns
    /// `None` if the cursor isn't on a laid-out line or is scrolled out of view.
    ///
    /// Intended for frontends that drive a hardware caret (e.g. a terminal's
    /// real cursor) instead of the engine-drawn one — pair with
    /// [`Self::set_cursor_visible(false)`](Self::set_cursor_visible) so the two
    /// don't both render. Call after [`draw`](Self::draw) (or
    /// [`ensure_cursor_visible`](Self::ensure_cursor_visible)) so the layout is
    /// current.
    pub fn cursor_screen_position(&self, ctx: &mut dyn RenderContext) -> Option<(i32, i32)> {
        let (cx, cy, _h) = self.get_cursor_visual_position(ctx)?;
        let screen_x = self.x + cx;
        let screen_y = self.y + cy - self.scroll_offset;
        if screen_y < self.y || screen_y >= self.y + self.h {
            return None;
        }
        Some((screen_x, screen_y))
    }

    /// The cursor's content-space `y` (top of its visual line, before scroll is
    /// applied) and the line height, or `None` when there is no resolvable
    /// cursor. Unlike [`cursor_screen_position`](Self::cursor_screen_position)
    /// this is defined even when the cursor is scrolled out of view, so callers
    /// can measure how far the cursor moves across visual rows (e.g. paging by a
    /// fixed number of rows, counting the blank gaps between blocks).
    pub fn cursor_content_y(&self, ctx: &mut dyn RenderContext) -> Option<(i32, i32)> {
        let (_cx, cy, ch) = self.get_cursor_visual_position(ctx)?;
        Some((cy, ch))
    }

    /// The content-space `y` (top, before scroll is applied) and height of the
    /// visual line holding `pos`, or `None` when `pos` isn't in the layout: the
    /// counterpart of [`xy_to_position`](Self::xy_to_position), and of
    /// [`cursor_content_y`](Self::cursor_content_y) for any position, without
    /// moving the cursor there. Keeping the place shown in view while the width
    /// changes is one use: the position at the top before the layout, its line
    /// looked up again after. Call after [`draw`](Self::draw), so the layout is
    /// current.
    pub fn position_content_y(&self, pos: &DocumentPosition) -> Option<(i32, i32)> {
        let block = self.index_for_path(&pos.path)?;
        let in_block = || self.lines_of_block(block);
        // A position where a line wraps starts the next line: the line holding
        // it, rather than the one it ends, if there is one. Else — the end of
        // the block, an empty line — where the cursor would be.
        in_block()
            .find(|(_, line)| line.char_start <= pos.offset && pos.offset < line.char_end)
            .or_else(|| in_block().find(|&(i, _)| self.offset_belongs_to_line(i, pos.offset)))
            .map(|(_, line)| (line.y, line.height))
    }

    /// 1-based column of the cursor, measured from the start of its visual
    /// line's text. Unlike a column derived from the raw screen x, this stays
    /// natural when the line is centered or indented (the offset is relative to
    /// the line's leftmost content run, not the page origin).
    pub fn cursor_column(&self, ctx: &mut dyn RenderContext) -> Option<usize> {
        let (cx, _cy, _h) = self.get_cursor_visual_position(ctx)?;
        let cursor = self.editor.cursor();
        let line = &self.layout_lines[self.current_line_index_for_cursor()?];
        // In reveal-codes mode the inline tags inflate the visual x, so report a
        // character column relative to the line's text start instead — classic
        // Pure counted the document characters, not the on-screen tag glyphs.
        if self.reveal_codes() {
            return Some(cursor.offset.saturating_sub(line.char_start) + 1);
        }
        let left = line
            .runs
            .iter()
            .filter(|r| !(r.char_range.0 == r.char_range.1 && r.inline_index.is_none()))
            .map(|r| r.x)
            .min()
            .unwrap_or(line.base_x);
        Some(((cx - left).max(0) + 1) as usize)
    }

    /// Layout-line accounting for a status bar that reports "content lines" the
    /// way classic Pure did. Every laid-out visual line is a content row (block
    /// spacing is empty space, decorations like underlines/fences are overlays),
    /// so `total_lines` is just the layout-line count. `cursor_line_ordinal` is
    /// the zero-based index of the cursor's layout line among all lines, and
    /// `cursor_root_paragraph` is the index of the top-level `Document.paragraphs`
    /// entry the cursor sits in (needed to add the right number of inter-block
    /// margins). The margin arithmetic itself lives in the caller.
    pub fn content_line_metrics(&self) -> ContentLineMetrics {
        let cursor = self.editor.cursor();
        let cur_idx = self.index_for_path(&cursor.path);
        let cursor_line_ordinal = self.current_line_index_for_cursor();
        let cursor_root_paragraph = cursor_line_ordinal
            .and_then(|idx| self.layout_leaves.get(self.layout_lines[idx].block_index))
            .and_then(|info| info.path.segments().first())
            .map(|seg| match seg {
                PathSegment::Paragraph(p) => *p,
                _ => 0,
            });
        // A table emits LayoutLines only for its text rows; its horizontal grid
        // lines (top/separator/bottom — `row_y.len()` of them) are drawn from the
        // TableLayout and aren't LayoutLines. Classic Pure counted those border
        // rows as content lines, so fold them in: into the total, and into the
        // cursor's ordinal for any table that sits entirely above the cursor.
        let table_border_lines: usize = self.table_layouts.iter().map(|t| t.row_y.len()).sum();
        let cursor_line_ordinal = cursor_line_ordinal.map(|idx| {
            let borders_above: usize = self
                .table_layouts
                .iter()
                .filter(|t| cur_idx.is_some_and(|c| t.block_index < c))
                .map(|t| t.row_y.len())
                .sum();
            idx + borders_above
        });

        ContentLineMetrics {
            total_lines: self.layout_lines.len() + table_border_lines,
            cursor_line_ordinal,
            cursor_root_paragraph,
        }
    }

    /// Get visual position of cursor (x, y, height) relative to widget
    fn get_cursor_visual_position(&self, ctx: &mut dyn RenderContext) -> Option<(i32, i32, i32)> {
        let cursor = self.editor.cursor();

        // Find the layout line containing the cursor
        if let Some(line_index) = self.current_line_index_for_cursor() {
            let line = &self.layout_lines[line_index];

            // A table is a single unit, so the caret is at its corner.
            let mut tables = self.table_layouts.iter();
            if let Some(table) = tables.find(|table| table.block_index == line.block_index) {
                return Some((table.col_x[0], table.row_y[0], line.height));
            }

            let mut x = line.base_x;

            for run in &line.runs {
                // Skip non-content runs (like list bullets and reveal tags, with
                // an empty char_range and no inline index).
                if run.char_range.0 == run.char_range.1 && run.inline_index.is_none() {
                    continue;
                }

                if cursor.offset >= run.char_range.0 && cursor.offset <= run.char_range.1 {
                    // Cursor is in this run - measure actual text width
                    let offset_in_run = cursor.offset - run.char_range.0;
                    let (font, fstyle, size) = (run.font_type, run.font_style, run.font_size);

                    // Measure the text up to the cursor position
                    let text_before_cursor = &run.text[run.shown(0..offset_in_run)];

                    let width_before =
                        ctx.text_width(text_before_cursor, font, fstyle, size) as i32;
                    x = run.x + width_before;
                    break;
                }

                if cursor.offset > run.char_range.1 {
                    // Cursor is after this run - measure full run width
                    let (font, fstyle, size) = (run.font_type, run.font_style, run.font_size);
                    x = run.x + ctx.text_width(&run.text, font, fstyle, size) as i32;
                }
            }

            // Reveal codes: place the caret relative to the inline-style tags
            // rendered at this offset. They lay out consecutively, so anchor the
            // caret before the first one (the "before all tags" stop — important
            // when the paragraph *starts* with a tag, where the matched text run
            // already sits past it) and advance past the first `reveal_stop` of
            // them. With no tags here this leaves the text-based x untouched.
            if self.reveal_codes() {
                let stop = self
                    .editor
                    .cursor_reveal_stop()
                    .saturating_sub(self.reveal_tags_above(line_index, cursor.offset));
                let mut anchored = false;
                let mut passed = 0usize;
                for run in &line.runs {
                    if !(run.reveal_tag.is_some() && run.char_range.0 == cursor.offset) {
                        continue;
                    }
                    if !anchored {
                        x = run.x;
                        anchored = true;
                    }
                    if passed >= stop {
                        break;
                    }
                    // The laid-out width, not the label's: a drawn tag's box is
                    // wider than its text.
                    x = run.x + run.width;
                    passed += 1;
                }
            }

            return Some((x, line.y, line.height));
        }

        // Default: top-left
        if let Some(first_line) = self.layout_lines.first() {
            Some((first_line.base_x, first_line.y, first_line.height))
        } else {
            Some((
                self.theme.padding_horizontal,
                self.theme.padding_vertical,
                self.theme.line_height,
            ))
        }
    }

    /// Determine if a point (widget coordinates) hits a checklist marker
    pub fn checklist_marker_hit(&self, x: i32, y: i32) -> Option<TreePath> {
        let adjusted_y = y + self.scroll_offset;

        for line in &self.layout_lines {
            if adjusted_y < line.y || adjusted_y > line.y + line.height {
                continue;
            }

            for run in &line.runs {
                if let Some(checklist) = &run.checklist {
                    if checklist.box_size <= 0 {
                        continue;
                    }

                    let marker_start_x = run.x;
                    let marker_end_x = run.x + checklist.box_size;
                    // Allow a small tolerance around the marker for easier clicking
                    let tolerance = 2;
                    if x >= marker_start_x - tolerance
                        && x <= marker_end_x + tolerance
                        && let Some(block) = self.layout_blocks.get(line.block_index)
                        && matches!(
                            block.block_type,
                            BlockType::ListItem {
                                checkbox: Some(_),
                                ..
                            }
                        )
                    {
                        return Some(self.path_for_index(line.block_index));
                    }
                }
            }
        }

        None
    }

    /// Convert x,y screen coordinates to document position
    pub fn xy_to_position(&self, x: i32, y: i32) -> DocumentPosition {
        let adjusted_y = y + self.scroll_offset;

        if self.layout_lines.is_empty() {
            return DocumentPosition::start();
        }

        // Helper to compute offset within a specific line based on x
        fn offset_in_line(line: &LayoutLine, x: i32) -> usize {
            let mut offset = line.char_start;
            for run in &line.runs {
                let run_end_x = run.x + run.width;
                if x >= run.x && x < run_end_x {
                    let click_offset_in_run = x - run.x;
                    let chars_in_run = run.char_range.1 - run.char_range.0;
                    if run.width > 0 && chars_in_run > 0 {
                        let char_pos = ((click_offset_in_run * chars_in_run as i32) / run.width)
                            .clamp(0, chars_in_run as i32 - 1)
                            as usize;
                        return run.char_range.0 + char_pos;
                    } else {
                        return run.char_range.0;
                    }
                }
                if x >= run_end_x {
                    offset = run.char_range.1;
                }
            }
            offset
        }

        // First try: direct hit on a line
        for line in &self.layout_lines {
            if adjusted_y >= line.y && adjusted_y < line.y + line.height {
                let offset = offset_in_line(line, x);
                return self.pos_at_index(line.block_index, offset);
            }
        }

        // The title of an alert is not text, so take the start of the alert.
        for title in &self.alert_titles {
            let mut lines = self.layout_lines.iter();
            if adjusted_y >= title.y
                && let Some(line) = lines.find(|line| line.block_index == title.block_index)
                && adjusted_y < line.y
            {
                return self.pos_at_index(line.block_index, line.char_start);
            }
        }

        // No line directly under the cursor. Choose the nearest line vertically.
        // Find the previous line (the last line with y <= adjusted_y)
        let mut prev_idx: Option<usize> = None;
        for (i, line) in self.layout_lines.iter().enumerate() {
            if line.y <= adjusted_y {
                prev_idx = Some(i);
            } else {
                break;
            }
        }

        // Find the next line (first with y > adjusted_y)
        let next_idx = self
            .layout_lines
            .iter()
            .enumerate()
            .find(|(_, line)| line.y > adjusted_y)
            .map(|(i, _)| i);

        let target_idx = match (prev_idx, next_idx) {
            (Some(p), Some(n)) => {
                // Distance to bottom of previous vs top of next
                let prev_dist = adjusted_y - (self.layout_lines[p].y + self.layout_lines[p].height);
                let next_dist = self.layout_lines[n].y - adjusted_y;
                if prev_dist <= next_dist { p } else { n }
            }
            (Some(p), None) => p,
            (None, Some(n)) => n,
            (None, None) => 0,
        };

        let line = &self.layout_lines[target_idx];
        let offset = offset_in_line(line, x);
        self.pos_at_index(line.block_index, offset)
    }

    /// Set cursor visibility
    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
    }

    /// Get cursor visibility
    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// Update blink state based on elapsed ms. Returns true if visual state changed.
    pub fn tick(&mut self, ms_since_start: u64) -> bool {
        self.last_tick_ms = ms_since_start;
        // Compute a simple square-wave blink: 500ms on, 500ms off, measured
        // from the current blink anchor (reset whenever the cursor moves).
        let half_period = (self.blink_period_ms / 2).max(1);
        let elapsed = ms_since_start.saturating_sub(self.blink_anchor_ms);
        let new_on = (elapsed / half_period).is_multiple_of(2);
        if new_on != self.blink_on {
            self.blink_on = new_on;
            return true;
        }
        false
    }

    /// Restart the blink cycle so the caret is shown immediately and stays on
    /// for a full half-period. Call this whenever the cursor moves so it's
    /// always visible at its new position, regardless of the current blink
    /// phase (which might otherwise have the caret hidden right now).
    pub fn reset_blink(&mut self) {
        self.blink_anchor_ms = self.last_tick_ms;
        self.blink_on = true;
    }

    /// Find link at given widget coordinates (relative to widget, not screen)
    /// Returns ((block_index, inline_index), destination) if a link is found
    pub fn find_link_at(&self, x: i32, y: i32) -> Option<((TreePath, usize), String)> {
        let adjusted_y = y + self.scroll_offset;
        let adjusted_x = x;

        // Find the line at this y position
        for line in &self.layout_lines {
            if adjusted_y >= line.y && adjusted_y < line.y + line.height {
                // Find the run at this x position
                for run in &line.runs {
                    if adjusted_x >= run.x && adjusted_x < run.x + run.width {
                        // Check if this run has an inline_index pointing to a link
                        if let Some(inline_idx) = run.inline_index
                            && let Some(block) = self.layout_blocks.get(run.block_index)
                            && inline_idx < block.content.len()
                            && let InlineContent::Link { link, .. } = &block.content[inline_idx]
                        {
                            return Some((
                                (self.path_for_index(run.block_index), inline_idx),
                                link.destination.clone(),
                            ));
                        }
                    }
                }
            }
        }
        None
    }

    /// Set hovered link (for hover highlighting)
    pub fn set_hovered_link(&mut self, link: Option<(TreePath, usize)>) {
        if self.hovered_link != link {
            self.hovered_link = link;
            // Don't invalidate layout, just trigger redraw
        }
    }

    /// Get hovered link
    pub fn hovered_link(&self) -> Option<(TreePath, usize)> {
        self.hovered_link.clone()
    }

    /// Find a link at or adjacent to the current cursor position.
    ///
    /// Treats the cursor as "inside" the link when its offset lies within the
    /// link's text range, and also when it is exactly at the start (directly
    /// before) or exactly at the end (directly after) of the link.
    ///
    /// Returns ((block_index, inline_index), destination) if a link is found.
    /// Plain-text label (the text the link wraps) of the inline link at or
    /// adjacent to the cursor — for pre-filling an edit dialog's text field.
    /// `None` when the cursor is not on a link.
    pub fn link_label_near_cursor(&self) -> Option<String> {
        let cursor = self.editor.cursor();
        let cur_idx = self.index_for_path(&cursor.path)?;
        let block = self.layout_blocks.get(cur_idx)?;
        let mut pos = 0usize;
        for item in &block.content {
            let len = item.text_len();
            if matches!(item, InlineContent::Link { .. })
                && cursor.offset >= pos
                && cursor.offset <= pos + len
            {
                return Some(item.to_plain_text());
            }
            pos += len;
        }
        None
    }

    pub fn find_link_near_cursor(&self) -> Option<((TreePath, usize), String)> {
        let cursor = self.editor.cursor();
        let cur_idx = self.index_for_path(&cursor.path)?;
        let block = self.layout_blocks.get(cur_idx)?;
        let mut pos = 0usize;

        for (inline_idx, item) in block.content.iter().enumerate() {
            let len = item.text_len();
            if let InlineContent::Link { link, .. } = item {
                let start = pos;
                let end = pos + len; // end is exclusive for text, but we allow equality for adjacency

                // Cursor is within, or exactly at start/end (adjacent)
                if cursor.offset >= start && cursor.offset <= end {
                    return Some(((cursor.path.clone(), inline_idx), link.destination.clone()));
                }
            }
            pos += len;
        }

        None
    }

    // ==================== Search Methods ====================

    /// Perform a case-insensitive search for the given term.
    /// Updates the internal search state with all matches found.
    /// Returns the number of matches found.
    pub fn search(&mut self, term: &str) -> usize {
        self.search_term = term.to_string();
        self.search_matches.clear();
        self.search_current_index = None;

        if term.is_empty() {
            return 0;
        }

        let term_lower = term.to_lowercase();
        // `block_index` is the leaf's index in document order, matching layout frames.
        let leaves = tree_walk::enumerate_leaves(self.editor.document());
        let mut matches = Vec::new();
        for (block_idx, info) in leaves.iter().enumerate() {
            let text = tree_walk::leaf_plain_text(self.editor.document(), &info.path);
            let text_lower = text.to_lowercase();

            // Find all occurrences in this block
            let mut search_start = 0;
            while let Some(pos) = text_lower[search_start..].find(&term_lower) {
                let start_offset = search_start + pos;
                let end_offset = start_offset + term.len();
                matches.push(SearchMatch {
                    block_index: block_idx,
                    start_offset,
                    end_offset,
                    cell: None,
                });
                search_start = start_offset + 1; // Move past this match to find overlapping matches
            }
        }
        self.search_matches = matches;

        // If we found matches, set current index to 0
        if !self.search_matches.is_empty() {
            self.search_current_index = Some(0);
        }

        self.search_matches.len()
    }

    /// Highlight matches the frontend has found itself, instead of those of
    /// [`search`](Self::search), for example to tell letter case apart or to
    /// include tables. They have to be in document order, and set again when the
    /// document changes. `current` is the index of the current match.
    pub fn set_search_matches(&mut self, matches: Vec<SearchMatch>, current: Option<usize>) {
        self.search_term.clear();
        self.search_current_index = current.filter(|&index| index < matches.len());
        self.search_matches = matches;
    }

    /// Clear the search state
    pub fn clear_search(&mut self) {
        self.search_term.clear();
        self.search_matches.clear();
        self.search_current_index = None;
    }

    /// Get the current search term
    pub fn search_term(&self) -> &str {
        &self.search_term
    }

    /// Get all search matches
    pub fn search_matches(&self) -> &[SearchMatch] {
        &self.search_matches
    }

    /// Get the current match index (0-based)
    pub fn search_current_index(&self) -> Option<usize> {
        self.search_current_index
    }

    /// Get the current search match
    pub fn current_search_match(&self) -> Option<&SearchMatch> {
        self.search_current_index
            .and_then(|idx| self.search_matches.get(idx))
    }

    /// Move to the next search match. Returns true if moved.
    pub fn next_match(&mut self) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }

        let next_idx = match self.search_current_index {
            Some(idx) => (idx + 1) % self.search_matches.len(),
            None => 0,
        };

        self.search_current_index = Some(next_idx);
        true
    }

    /// Move to the previous search match. Returns true if moved.
    pub fn prev_match(&mut self) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }

        let prev_idx = match self.search_current_index {
            Some(idx) => {
                if idx == 0 {
                    self.search_matches.len() - 1
                } else {
                    idx - 1
                }
            }
            None => self.search_matches.len() - 1,
        };

        self.search_current_index = Some(prev_idx);
        true
    }

    /// Scroll to make the current search match visible.
    /// Should be called after search() or next_match()/prev_match().
    pub fn scroll_to_current_match(&mut self, ctx: &mut dyn RenderContext) {
        let Some(current_match) = self.current_search_match().cloned() else {
            return;
        };

        // Ensure layout is up to date
        self.layout(ctx);

        // Find the layout line containing this match
        for line in &self.layout_lines {
            if line.block_index == current_match.block_index
                && current_match.start_offset >= line.char_start
                && current_match.start_offset < line.char_end
            {
                // Calculate the target scroll position to center the match in the viewport
                let line_center_y = line.y + line.height / 2;
                let viewport_center = self.h / 2;
                let target_scroll = (line_center_y - viewport_center).max(0);

                // Clamp to valid scroll range
                let max_scroll = (self.content_height() - self.h).max(0);
                self.scroll_offset = target_scroll.min(max_scroll);
                return;
            }
        }
    }

    /// The parts of a visual run's text that are search matches, and whether they
    /// belong to the current one, which comes last to be drawn above the others.
    fn get_run_search_highlights(&self, run: &VisualRun) -> Vec<(Range<usize>, bool)> {
        let (run_start, run_end) = run.char_range;
        let first = self
            .search_matches
            .partition_point(|found| found.block_index < run.block_index);
        let mut highlights: Vec<_> = self
            .search_matches
            .iter()
            .enumerate()
            .skip(first)
            .take_while(|(_, found)| found.block_index == run.block_index)
            .filter(|(_, found)| found.cell == run.table_cell)
            .filter_map(|(idx, found)| {
                let start = found.start_offset.max(run_start);
                let end = found.end_offset.min(run_end);
                if start >= end {
                    return None;
                }
                let range = run.shown(start - run_start..end - run_start);
                // Outdated matches might be anywhere.
                run.text
                    .get(range.clone())
                    .filter(|text| !text.is_empty())?;
                Some((range, self.search_current_index == Some(idx)))
            })
            .collect();
        highlights.sort_by_key(|&(_, is_current)| is_current);
        highlights
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inline_convert::inline_to_spans;
    use crate::render_context::{FontStyle, FontType};
    use crate::structured_document::{
        Block, BlockType, InlineContent, TableCell, TableRow, TextRun,
    };
    use crate::tree_path::{DocumentPosition, TreePath};
    use crate::tree_walk;
    use tdoc::paragraph::{
        ChecklistItem, DefinitionItem, Paragraph, TableCell as TdocTableCell,
        TableRow as TdocTableRow,
    };
    use tdoc::{Document, InlineStyle, Span};

    /// Build a single tdoc paragraph from a transient `Block` (test convenience).
    fn block_to_paragraph(block: &Block) -> Paragraph {
        let spans = inline_to_spans(&block.content);
        match &block.block_type {
            BlockType::Paragraph => Paragraph::new_text().with_content(spans),
            BlockType::Heading { level } => Paragraph::new_header(*level).with_content(spans),
            BlockType::CodeBlock { language } => Paragraph::new_code_block()
                .with_language(language.as_deref())
                .with_content(spans),
            BlockType::BlockQuote => Paragraph::new_quote()
                .with_children(vec![Paragraph::new_text().with_content(spans)]),
            BlockType::Alert { kind } => Paragraph::new_alert(kind.clone())
                .with_children(vec![Paragraph::new_text().with_content(spans)]),
            BlockType::ListItem {
                ordered, checkbox, ..
            } => {
                if let Some(checked) = checkbox {
                    let item = ChecklistItem::new(*checked).with_content(spans);
                    Paragraph::new_checklist().with_checklist_items(vec![item])
                } else if *ordered {
                    Paragraph::new_ordered_list()
                        .with_entries(vec![vec![Paragraph::new_text().with_content(spans)]])
                } else {
                    Paragraph::new_unordered_list()
                        .with_entries(vec![vec![Paragraph::new_text().with_content(spans)]])
                }
            }
            BlockType::Table { rows } => Paragraph::Table {
                rows: rows
                    .iter()
                    .map(|r| TdocTableRow {
                        cells: r
                            .cells
                            .iter()
                            .map(|c| {
                                TdocTableCell::new(c.is_header)
                                    .with_alignment(c.alignment)
                                    .with_content(inline_to_spans(&c.content))
                            })
                            .collect(),
                    })
                    .collect(),
            },
            BlockType::HorizontalRule => Paragraph::new_horizontal_rule(),
            BlockType::DefinitionTerm { .. } => Paragraph::DefinitionList {
                items: vec![DefinitionItem::new().with_terms(vec![spans])],
            },
        }
    }

    /// Byte length of the first leaf's plain text.
    fn leaf0_len(display: &Renderer) -> usize {
        tree_walk::leaf_text_len(display.editor().document(), &TreePath::root(0))
    }

    #[derive(Default)]
    struct TestRenderContext {
        focus: bool,
        active: bool,
        /// Emulate a character-cell backend: report no caret-affinity support, so
        /// the engine should collapse the two boundary stops into one. Default
        /// `false` keeps the pixel-backend behavior the other tests expect.
        cell_backend: bool,
        /// Every filled rect drawn this pass, as `(x, y, w, h)` — lets tests
        /// observe the caret bar and its foot tick.
        rects: Vec<(i32, i32, i32, i32)>,
        /// Every text run drawn this pass, as `(text, x, y)`.
        texts: Vec<(String, i32, i32)>,
        /// How many times text was measured.
        measured: usize,
        /// Measure text half again as wide, as other fonts would.
        wide: bool,
    }

    impl TestRenderContext {
        fn new_with_focus() -> Self {
            Self {
                focus: true,
                active: true,
                ..Default::default()
            }
        }
    }

    impl RenderContext for TestRenderContext {
        fn set_color(&mut self, _color: u32) {}

        fn set_font(&mut self, _font: FontType, _style: FontStyle, _size: u8) {}

        fn draw_text(&mut self, text: &str, x: i32, y: i32) {
            self.texts.push((text.to_string(), x, y));
        }

        fn draw_rect_filled(&mut self, x: i32, y: i32, w: i32, h: i32) {
            self.rects.push((x, y, w, h));
        }

        fn draw_line(&mut self, _x1: i32, _y1: i32, _x2: i32, _y2: i32) {}

        fn supports_caret_affinity(&self) -> bool {
            !self.cell_backend
        }

        fn text_width(&mut self, text: &str, _font: FontType, _style: FontStyle, size: u8) -> f64 {
            self.measured += 1;
            // Simplistic width model: proportional to character count and font size
            let width = text.chars().count() as f64 * (size as f64) * 0.6;
            if self.wide { width * 1.5 } else { width }
        }

        fn text_height(&self, _font: FontType, _style: FontStyle, size: u8) -> i32 {
            size as i32
        }

        fn text_descent(&self, _font: FontType, _style: FontStyle, size: u8) -> i32 {
            ((size as f32) * 0.2).round() as i32
        }

        fn push_clip(&mut self, _x: i32, _y: i32, _w: i32, _h: i32) {}

        fn pop_clip(&mut self) {}

        fn color_average(&self, c1: u32, _c2: u32, _weight: f32) -> u32 {
            c1
        }

        fn color_contrast(&self, fg: u32, _bg: u32) -> u32 {
            fg
        }

        fn color_inactive(&self, c: u32) -> u32 {
            c
        }

        fn has_focus(&self) -> bool {
            self.focus
        }

        fn is_active(&self) -> bool {
            self.active
        }
    }

    /// Paragraphs with styled runs, a link, leading whitespace, a list and a
    /// table: text that wraps differently at every width.
    fn wrapping_document() -> Document {
        let mut link = Span::new_styled(InlineStyle::Link)
            .with_children(vec![Span::new_text("a link to follow")]);
        link.link_target = Some("https://example.com".into());
        let cell = |text: &str| TdocTableCell::new_data().with_content(vec![Span::new_text(text)]);
        Document::new().with_paragraphs(vec![
            Paragraph::new_text().with_content(vec![
                Span::new_text("  Leading space, then words "),
                Span::new_styled(InlineStyle::Bold)
                    .with_children(vec![Span::new_text("set in bold")]),
                Span::new_text(" and "),
                link,
                Span::new_text(", enough of them to wrap at a narrow width more than once."),
            ]),
            Paragraph::new_unordered_list().with_entries(vec![
                vec![
                    Paragraph::new_text()
                        .with_content(vec![Span::new_text("an item that wraps when narrow too")]),
                ],
                vec![Paragraph::new_text().with_content(vec![Span::new_text("another")])],
            ]),
            Paragraph::new_table().with_rows(vec![
                TdocTableRow::new().with_cells(vec![cell("one two three"), cell("four")]),
            ]),
            Paragraph::new_text().with_content(vec![Span::new_text("The end.")]),
        ])
    }

    fn display_at_width(width: i32, ctx: &mut TestRenderContext) -> Renderer {
        let mut display = Renderer::new(0, 0, width, 300);
        display.editor_mut().set_document(wrapping_document());
        display.draw(ctx);
        display
    }

    /// The layout, compared by its debug form for want of `PartialEq`.
    fn layout_of(display: &Renderer) -> String {
        format!("{:?}{:?}", display.layout_lines, display.table_layouts)
    }

    #[test]
    fn relayout_for_another_width_matches_a_fresh_layout() {
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = display_at_width(400, &mut ctx);
        let wide = layout_of(&display);

        for width in [157, 233, 400] {
            display.resize(0, 0, width, 300);
            display.draw(&mut ctx);
            let fresh = display_at_width(width, &mut TestRenderContext::new_with_focus());
            assert_eq!(layout_of(&display), layout_of(&fresh), "at width {width}");
        }
        assert_eq!(layout_of(&display), wide);
    }

    #[test]
    fn relayout_of_raw_units_matches_a_fresh_layout() {
        let source = "\
Text with an ![image of something](a.png), <kbd>Ctrl</kbd>, <!-- a\ncomment --> and
[a ![linked image](b.png) in a link](https://example.com).

<div class=\"some wide block\">
  <p>of HTML that wraps, with lines</p>
  <p>of HTML that wraps, with lines</p>
</div>

The end.
";
        let document = tdoc::markdown::parse(std::io::Cursor::new(source)).unwrap();
        let display_at = |width: i32, ctx: &mut TestRenderContext| {
            let mut display = Renderer::new(0, 0, width, 300);
            display.editor_mut().set_document(document.clone());
            display.layout(ctx);
            display
        };
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = display_at(400, &mut ctx);
        // Each line of a block of HTML starts a new one.
        let block = display.layout_leaves.len() - 2;
        let lines = display.layout_lines.iter();
        assert!(lines.filter(|line| line.block_index == block).count() >= 4);

        for width in [157, 233, 400] {
            display.resize(0, 0, width, 300);
            display.layout(&mut ctx);
            let fresh = display_at(width, &mut TestRenderContext::new_with_focus());
            assert_eq!(layout_of(&display), layout_of(&fresh), "at width {width}");
        }

        // Nothing is left to measure at a width where no word has to be broken.
        display.resize(0, 0, 2000, 300);
        display.layout(&mut ctx);
        let before = ctx.measured;
        display.resize(0, 0, 1000, 300);
        display.layout(&mut ctx);
        assert_eq!(ctx.measured, before);
    }

    #[test]
    fn relayout_for_another_width_measures_the_words_only_once() {
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = Renderer::new(0, 0, 400, 300);
        // The text paragraphs alone: list bullets and table cells are measured
        // at every layout.
        let mut doc = wrapping_document();
        doc.paragraphs
            .retain(|p| matches!(p, Paragraph::Text { .. }));
        display.editor_mut().set_document(doc);
        // Laid out alone, not drawn: drawing measures text of its own.
        display.layout(&mut ctx);
        let first = ctx.measured;
        assert!(first > 0);

        display.resize(0, 0, 157, 300);
        display.layout(&mut ctx);
        assert_eq!(ctx.measured, first);

        // An edit measures the document again.
        let _ = display.editor_mut();
        let before = ctx.measured;
        display.layout(&mut ctx);
        assert_eq!(ctx.measured - before, first);
    }

    #[test]
    fn moving_the_cursor_keeps_the_layout() {
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = display_at_width(157, &mut ctx);
        let layout = layout_of(&display);
        let revision = display.edit_revision();

        let mut cursor = display.cursor_mut();
        cursor.move_cursor_right();
        assert_eq!(cursor.cursor(), DocumentPosition::new(0, 1));
        cursor.move_word_right_extend();
        assert!(cursor.selection().is_some());
        cursor.select_all();
        cursor.set_cursor(DocumentPosition::new(3, 2));
        assert_eq!(cursor.selection(), None);

        assert!(display.layout_valid);
        assert_eq!(display.edit_revision(), revision);
        display.editor_mut();
        display.layout(&mut ctx);
        assert_eq!(layout_of(&display), layout);
    }

    #[test]
    fn all_leaves_and_their_lines_are_found() {
        let source = "\
# Title[^1]

- [ ] task
    - [x] nested
- [ ] other

1. one

   more

   > quoted
   >
   > - deep
2. two

> [!NOTE]
> An alert

| a | b |
|---|---|
| c | d |

---

[^1]: A footnote.
";
        let document = tdoc::markdown::parse(std::io::Cursor::new(source)).unwrap();
        let mut display = Renderer::new(0, 0, 157, 300);
        display.editor_mut().set_document(document);
        display.layout(&mut TestRenderContext::new_with_focus());

        assert!(display.layout_leaves.len() > 10);
        for (index, leaf) in display.layout_leaves.iter().enumerate() {
            assert_eq!(display.index_for_path(&leaf.path), Some(index));
            let lines = display.layout_lines.iter().enumerate();
            let expected = lines.filter(|(_, line)| line.block_index == index);
            let expected: Vec<usize> = expected.map(|(i, _)| i).collect();
            let found: Vec<usize> = display.lines_of_block(index).map(|(i, _)| i).collect();
            assert!(!found.is_empty());
            assert_eq!(found, expected);
            let found = tree_walk::leaf_at(display.editor().document(), &leaf.path);
            assert_eq!(format!("{found:?}"), format!("{:?}", Some(leaf)));
        }
        assert_eq!(display.index_for_path(&TreePath::root(99)), None);
    }

    #[test]
    fn position_content_y_finds_the_line_a_position_is_on() {
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = display_at_width(157, &mut ctx);
        let cursor = display.editor().cursor().clone();
        for line in display.layout_lines.clone() {
            // A table's lines all hold offset 0 of its block: any position in it
            // is on its first line.
            if display.block_is_table(line.block_index) {
                continue;
            }
            let pos = display.xy_to_position(line.base_x + 1, line.y - display.scroll_offset());
            assert_eq!(
                display.position_content_y(&pos),
                Some((line.y, line.height)),
                "{pos:?}"
            );
        }
        // Without moving the cursor.
        assert_eq!(display.editor().cursor(), cursor);

        // The same place, after laying out for another width.
        let pos = display.xy_to_position(0, display.layout_lines[3].y);
        display.resize(0, 0, 400, 300);
        display.draw(&mut ctx);
        let (y, _) = display.position_content_y(&pos).unwrap();
        let line = display
            .layout_lines
            .iter()
            .find(|line| line.y == y)
            .unwrap();
        assert!((line.char_start..=line.char_end).contains(&pos.offset));
    }

    #[test]
    fn invalidated_measurements_take_new_fonts() {
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = display_at_width(400, &mut ctx);

        ctx.wide = true;
        display.invalidate_measurements();
        display.resize(0, 0, 233, 300);
        display.draw(&mut ctx);

        let fresh = display_at_width(
            233,
            &mut TestRenderContext {
                wide: true,
                ..TestRenderContext::new_with_focus()
            },
        );
        assert_eq!(layout_of(&display), layout_of(&fresh));
    }

    fn make_display_with_block(block: Block) -> Renderer {
        make_display_with_blocks(vec![block])
    }

    fn make_display_with_blocks(blocks: Vec<Block>) -> Renderer {
        let mut display = Renderer::new(0, 0, 400, 300);
        let doc = Document::new().with_paragraphs(blocks.iter().map(block_to_paragraph).collect());
        {
            let editor = display.editor_mut();
            editor.set_document(doc);
            editor.set_cursor(DocumentPosition::new(0, 0));
        }
        display
    }

    #[test]
    fn default_caret_draws_direction_ticks_at_style_boundary() {
        // "Hello " (plain) + "World!" (bold); style boundary at byte offset 6.
        // The default draw_caret marks the lean with 6x2 head and foot ticks.
        let doc = crate::markdown_converter::markdown_to_document("Hello **World!**");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);

        // Draw, then return the direction-tick rects (w == 6, h == 2).
        fn ticks(display: &mut Renderer) -> Vec<(i32, i32, i32, i32)> {
            let mut ctx = TestRenderContext::new_with_focus();
            display.draw(&mut ctx);
            ctx.rects
                .iter()
                .copied()
                .filter(|(_, _, w, h)| *w == 6 && *h == 2)
                .collect()
        }

        // Mid-plain-text: not a boundary, so no ticks.
        display
            .editor_mut()
            .set_cursor(DocumentPosition::at(TreePath::root(0), 3));
        assert!(ticks(&mut display).is_empty());

        // At the boundary with (default) Left affinity: a head and a foot tick,
        // aligned in x and at distinct y's, both left of the caret.
        display
            .editor_mut()
            .set_cursor(DocumentPosition::at(TreePath::root(0), 6));
        let left = ticks(&mut display);
        assert_eq!(
            left.len(),
            2,
            "expected head and foot ticks at the boundary"
        );
        let left_x = left[0].0;
        assert!(left.iter().all(|t| t.0 == left_x), "ticks share an x");
        assert_ne!(
            left[0].1, left[1].1,
            "head and foot ticks sit at different y"
        );

        // Flip to Right affinity at the same offset: the ticks move to the right.
        display.editor_mut().move_cursor_right();
        assert_eq!(display.editor().cursor_affinity(), Affinity::Right);
        let right = ticks(&mut display);
        assert_eq!(right.len(), 2);
        assert!(
            right[0].0 > left_x,
            "Right-affinity ticks must sit right of the Left-affinity ticks"
        );
    }

    #[test]
    fn selection_suppresses_direction_ticks() {
        // Cursor resting on the style boundary, but with a selection active.
        let doc = crate::markdown_converter::markdown_to_document("Hello **World!**");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        {
            let editor = display.editor_mut();
            editor.set_cursor(DocumentPosition::at(TreePath::root(0), 5));
            editor.move_cursor_right_extend(); // active end lands on the boundary (6)
        }
        assert!(display.editor().selection().is_some());
        assert!(display.editor().cursor_at_style_boundary());

        let mut ctx = TestRenderContext::new_with_focus();
        display.draw(&mut ctx);
        let ticks = ctx
            .rects
            .iter()
            .filter(|(_, _, w, h)| *w == 6 && *h == 2)
            .count();
        assert_eq!(ticks, 0, "no direction ticks while a selection is active");
    }

    #[test]
    fn cell_backend_collapses_affinity() {
        // A backend that can't render the lean (a character cell) must get the
        // classic single-caret model: no extra stop, no lean, even at a boundary.
        let doc = crate::markdown_converter::markdown_to_document("Hello **World!**");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        // Land on the boundary and try to flip to Right affinity — before any draw
        // has synced the backend capability, so this momentarily takes.
        {
            let editor = display.editor_mut();
            editor.set_cursor(DocumentPosition::at(TreePath::root(0), 6));
            editor.move_cursor_right();
            assert_eq!(editor.cursor_affinity(), Affinity::Right);
        }

        // Draw through a cell backend: the layout pass syncs the capability, which
        // resets the affinity and makes it inert.
        let mut ctx = TestRenderContext {
            focus: true,
            active: true,
            cell_backend: true,
            ..Default::default()
        };
        display.draw(&mut ctx);

        assert!(!display.editor().affinity_active(), "affinity is inert");
        assert_eq!(display.editor().cursor_affinity(), Affinity::Left);
        let ticks = ctx
            .rects
            .iter()
            .filter(|(_, _, w, h)| *w == 6 && *h == 2)
            .count();
        assert_eq!(ticks, 0, "cell backend draws no direction ticks");

        // And Right stepping no longer pauses at the boundary: from just before it,
        // one press crosses the grapheme instead of flipping affinity in place.
        display
            .editor_mut()
            .set_cursor(DocumentPosition::at(TreePath::root(0), 6));
        display.editor_mut().move_cursor_right();
        assert!(
            !display.editor().cursor_at_style_boundary(),
            "no extra affinity stop on a cell backend"
        );
    }

    fn table_block(rows: usize) -> Block {
        let rows = (0..rows)
            .map(|r| {
                TableRow::new(vec![TableCell::new(
                    false,
                    vec![InlineContent::Text(TextRun::plain(format!("r{r}")))],
                )])
            })
            .collect();
        Block::table(rows)
    }

    #[test]
    fn tables_at_the_start_of_list_items_are_drawn_next_to_the_marker() {
        for (md, marker) in [
            ("- | a |\n  |---|\n  | b |\n- text\n", Some("• ")),
            ("1. | a |\n   |---|\n   | b |\n2. text\n", Some("1. ")),
            ("- text\n\n  | a |\n  |---|\n  | b |\n", None),
        ] {
            let doc = crate::markdown_converter::markdown_to_document(md);
            let mut display = Renderer::new(0, 0, 600, 400);
            display.editor_mut().set_document(doc);
            let mut ctx = TestRenderContext::new_with_focus();
            display.layout(&mut ctx);

            let find = |text: &str| {
                let mut runs = display
                    .layout_lines
                    .iter()
                    .flat_map(|line| line.runs.iter().map(move |run| (line.y, run)));
                runs.find(|(_, run)| &*run.text == text)
                    .unwrap_or_else(|| panic!("no {text:?} in {md:?}"))
            };
            let table = &display.table_layouts[0];
            // The table is aligned with the text of the list.
            assert_eq!(table.col_x[0], find("text").1.x, "{md:?}");
            assert!(find("b").0 > find("a").0);
            if let Some(marker) = marker {
                assert_eq!(find(marker).0, find("a").0, "{md:?}");
            }
        }
    }

    #[test]
    fn quote_nested_content_keeps_quote_and_list_indent() {
        // A quote containing a numbered list, a nested bullet, and a continuation
        // paragraph: every line must carry the quote indent/bar *and* its list indent.
        let md = "> Plain in quote\n>\n> 1. Numbered in quote\n>\n>    - Bullet in quote\n>\n>      Continuation in bullet";
        let doc = crate::markdown_converter::markdown_to_document(md);
        let mut display = Renderer::new(0, 0, 600, 400);
        display.editor_mut().set_document(doc);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        // Text is split into word runs; match each line by a unique first word.
        let x_of = |needle: &str| -> i32 {
            display
                .layout_lines
                .iter()
                .flat_map(|l| &l.runs)
                .find(|r| r.text.starts_with(needle))
                .map(|r| r.x)
                .unwrap_or_else(|| panic!("no run starting with {needle:?}"))
        };

        let pad = display.theme.padding_horizontal;
        let quote_indent = display.theme.quote_indent;
        // The plain quote paragraph sits at exactly the quote indent.
        assert_eq!(x_of("Plain"), pad + quote_indent);
        // Deeper list nesting indents further; each is still past the quote indent.
        assert!(x_of("Numbered") > pad + quote_indent);
        assert!(x_of("Bullet") > x_of("Numbered"));
        // The continuation paragraph aligns with its bullet item's content (not far left).
        assert_eq!(x_of("Continuation"), x_of("Bullet"));

        // Every leaf in the quote reports quote_depth 1, so each gets a vertical bar.
        for info in &display.layout_leaves {
            assert_eq!(
                info.quote_depth, 1,
                "leaf {:?} lost its quote depth",
                info.path
            );
        }
    }

    fn alerts(md: &str, theme: Theme, height: i32) -> Renderer {
        let document = tdoc::markdown::parse(std::io::Cursor::new(md)).unwrap();
        let mut display = Renderer::new(0, 0, 600, height);
        display.set_theme(Theme {
            alert_colors: Some([1, 2, 3, 4, 5]),
            ..theme
        });
        display.editor_mut().set_document(document);
        display.layout(&mut TestRenderContext::new_with_focus());
        display
    }

    #[test]
    fn alerts_have_a_title_and_a_colored_bar() {
        let md = "> [!TIP]\n> Text\n>\n> > Inner\n\n> [!other]\n> Second\n\n> Quote\n";
        let display = alerts(md, Theme::default(), 400);
        let index_of = |text: &str| {
            let mut lines = display.layout_lines.iter();
            lines
                .position(|line| line.runs.iter().any(|run| &*run.text == text))
                .unwrap_or_else(|| panic!("no {text:?}"))
        };
        let line_of = |text: &str| &display.layout_lines[index_of(text)];
        let [tip, other] = &display.alert_titles[..] else {
            panic!("{:?}", display.alert_titles);
        };
        assert_eq!((&*tip.text, &*other.text), ("Tip", "Other"));
        assert!(tip.y < line_of("Text").y);
        assert!(line_of("Inner").y < other.y && other.y < line_of("Second").y);
        assert_eq!(tip.x, line_of("Text").base_x);

        let colors = |text: &str| {
            let block = line_of(text).block_index;
            let bars = 0..display.layout_leaf_bars[block].len();
            bars.map(|level| Some(display.alert_at_level(block, level)?.0))
                .collect::<Vec<_>>()
        };
        assert_eq!(colors("Text"), [Some(2)]);
        assert_eq!(colors("Inner"), [Some(2), None]);
        assert_eq!(colors("Second"), [Some(1)]);
        assert_eq!(colors("Quote"), [None]);
        assert_eq!(display.top_of_titles(index_of("Second"), 0), Some(other.y));
        assert_eq!(display.top_of_titles(index_of("Quote"), 0), None);
    }

    #[test]
    fn list_items_that_start_with_a_quote_have_a_marker() {
        let md = "9. a\n10. > [!TIP]\n    > b\n    >\n    > - > c\n    >\n    > d\n\n    e\n";
        let display = alerts(md, Theme::default(), 400);
        let line_of = |text: &str| {
            let is_text = |run: &VisualRun| &*run.text == text;
            let mut lines = display.layout_lines.iter();
            lines.find(|line| line.runs.iter().any(is_text)).unwrap()
        };
        let [number, bullet] = &display.quote_markers[..] else {
            panic!("{:?}", display.quote_markers);
        };
        assert_eq!((&*number.text, &*bullet.text), ("2. ", "• "));
        assert_eq!(number.block_index, line_of("b").block_index);
        assert_eq!(bullet.block_index, line_of("c").block_index);
        assert_eq!((number.level, bullet.level), (0, 1));

        // The bar is where the text of the other items starts, for everything in the quote.
        let bars = |text: &str| &display.layout_leaf_bars[line_of(text).block_index];
        let offset = display.theme.quote_bar_offset;
        assert_eq!(bars("b"), &[line_of("a").base_x + offset]);
        assert_eq!(line_of("a").base_x, line_of("e").base_x);
        assert_eq!(bars("b"), bars("d"));
        assert_eq!(bars("b")[0], bars("c")[0]);
        assert!(number.x < bars("b")[0] && line_of("b").base_x < bullet.x);
        assert!(bullet.x < bars("c")[1] && bars("c")[1] < line_of("c").base_x);
    }

    #[test]
    fn titles_of_nested_alerts_are_above_each_other() {
        let display = alerts(
            "> > [!TIP]\n> > > [!NOTE]\n> > > a\n",
            Theme::default(),
            400,
        );
        let [tip, note] = &display.alert_titles[..] else {
            panic!("{:?}", display.alert_titles);
        };
        assert_eq!((tip.level, note.level), (1, 2));
        assert!(tip.x < note.x && tip.y < note.y && note.y < display.layout_lines[0].y);
        let tops = [0, 1, 2].map(|level| display.top_of_titles(0, level));
        assert_eq!(tops, [Some(tip.y), Some(tip.y), Some(note.y)]);
    }

    #[test]
    fn clicking_the_title_of_an_alert_goes_to_its_start() {
        let mut display = alerts("a\n\n> [!TIP]\n> Text\n", Theme::default(), 400);
        let title = display.alert_titles[0].clone();
        let position = display.xy_to_position(title.x + 20, title.y + 1);
        assert_eq!(position, display.pos_at_index(1, 0));
        display.set_scroll(10);
        let position = display.xy_to_position(title.x + 20, title.y - 9);
        assert_eq!(position, display.pos_at_index(1, 0));
    }

    #[test]
    fn scrolling_to_the_start_of_an_alert_shows_its_title() {
        let md = format!("> [!TIP]\n> Text\n\n{}", "word\n\n".repeat(50));
        let mut display = alerts(&md, Theme::default(), 200);
        display.set_scroll(300);
        display.ensure_cursor_visible(&mut TestRenderContext::new_with_focus());
        assert!(display.scroll_offset() <= display.alert_titles[0].y);
    }

    #[test]
    fn footnotes_are_shown_below_the_text() {
        let md = "a[^2] b[^1]\n\n[^1]: One\n\n    - x\n[^2]: Two[^3]\n[^3]: Three\n[^4]: Four\n";
        let hidden = alerts(md, Theme::default(), 100);
        let theme = Theme {
            footnote_color: Some(7),
            ..Theme::default()
        };
        let mut display = alerts(md, theme, 100);
        let area = display.footnotes.as_ref().unwrap();
        let shown: Vec<_> = area
            .renderer
            .layout_blocks
            .iter()
            .map(Block::to_plain_text)
            .collect();
        assert_eq!(shown, ["Two[^]", "One", "x", "Three", "Four"]);
        let runs = &area.renderer.layout_lines[0].runs;
        assert_eq!(&*runs.last().unwrap().text, "³");
        let run = &area.renderer.layout_lines[0].runs[1];
        assert_eq!((&*run.text, run.font_color), ("Two", 7));
        assert!(area.y > hidden.content_height() - Theme::default().padding_vertical);
        assert!(display.content_height() > area.y);

        // The caret and the mouse stay in the text.
        let (y, height) = (area.y, display.content_height());
        assert_eq!(display.layout_lines.len(), hidden.layout_lines.len());
        assert_eq!(display.xy_to_position(30, y + 5).path, TreePath::root(0));
        let mut ctx = TestRenderContext::new_with_focus();
        display.move_cursor_visual_down(false, &mut ctx);
        assert_eq!(display.editor().cursor().path, TreePath::root(0));

        // They come into view with the last line.
        assert!(height > 100);
        display.ensure_cursor_visible(&mut ctx);
        let scroll = display.scroll_offset();
        let (cursor_y, _) = display.cursor_content_y(&mut ctx).unwrap();
        assert!(cursor_y >= scroll);

        display.editor_mut().set_document(tdoc::Document::new());
        display.draw(&mut ctx);
        assert!(display.footnotes.is_none());
    }

    #[test]
    fn references_are_the_numbers_of_their_footnotes() {
        // The fourth number takes as many bytes as the text it replaces.
        let labels = 1..=12;
        let mut md: String = labels.clone().map(|i| format!("a[^{i}] ")).collect();
        md += "b[^1][^12]\n\n| c[^2] |\n|---|\n\n";
        md.extend(labels.map(|i| format!("[^{i}]: Text\n")));
        let theme = Theme {
            footnote_color: Some(7),
            ..Theme::default()
        };
        for width in [600, 100, 30, 1] {
            let mut display = alerts(&md, Theme::default(), 400);
            let hidden: String = display.layout_lines[0]
                .runs
                .iter()
                .map(|run| &*run.text)
                .collect();
            assert!(hidden.starts_with("a[^] a[^]"));
            display.set_theme(theme.clone());
            display.resize(0, 0, width, 400);
            let mut ctx = TestRenderContext::new_with_focus();
            display.layout(&mut ctx);
            let runs = || display.layout_lines.iter().flat_map(|line| &line.runs);
            let numbers: Vec<_> = runs().filter(|run| run.replaced).collect();
            let texts: Vec<_> = numbers.iter().map(|run| &*run.text).collect();
            let expected = [
                "¹", "²", "³", "⁴", "⁵", "⁶", "⁷", "⁸", "⁹", "¹⁰", "¹¹", "¹²",
            ];
            assert_eq!(texts[..12], expected);
            assert_eq!(texts[12..], ["¹", ",¹²", "²"]);

            // The caret is in front of a reference or behind it.
            let length = display.layout_blocks[0].text_len();
            for number in &numbers[..14] {
                let (start, end) = number.char_range;
                assert_eq!(end - start, 3);
                for offset in start..=end {
                    let shown = number.shown(0..offset - start).end;
                    assert_eq!(
                        shown,
                        if offset == start {
                            0
                        } else {
                            number.text.len()
                        }
                    );
                }
                assert_eq!(number.shown(1..2), 0..number.text.len());
            }

            // Moving, selecting, and searching work everywhere.
            display.search("^]");
            for offset in 0..=length {
                let editor = display.editor_mut();
                editor.set_cursor(DocumentPosition::new(0, offset));
                let start = DocumentPosition::new(0, 0);
                editor.set_selection(start, DocumentPosition::new(0, offset));
                display.draw(&mut ctx);
                display.move_cursor_visual_down(true, &mut ctx);
                display.move_cursor_visual_up(false, &mut ctx);
            }
        }
    }

    #[test]
    fn nested_quote_bar_aligns_with_list_content() {
        // Quote > unordered list > quote. The inner quote's bar must sit at the list
        // item's content column (not hug the outer bar), and the inner quote's text
        // must sit one quote-step past that inner bar.
        let md = "> Outer\n>\n> - Item\n>\n>   Cont\n>\n>   > Inner";
        let doc = crate::markdown_converter::markdown_to_document(md);
        let mut display = Renderer::new(0, 0, 600, 400);
        display.editor_mut().set_document(doc);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        let bars_of = |needle: &str| -> Vec<i32> {
            let idx = display
                .layout_lines
                .iter()
                .find(|l| l.runs.iter().any(|r| r.text.starts_with(needle)))
                .map(|l| l.block_index)
                .unwrap_or_else(|| panic!("no line starting with {needle:?}"));
            display.layout_leaf_bars[idx].clone()
        };
        let x_of = |needle: &str| -> i32 {
            display
                .layout_lines
                .iter()
                .flat_map(|l| &l.runs)
                .find(|r| r.text.starts_with(needle))
                .map(|r| r.x)
                .unwrap_or_else(|| panic!("no run starting with {needle:?}"))
        };

        let pad = display.theme.padding_horizontal;
        let qi = display.theme.quote_indent;
        let off = display.theme.quote_bar_offset;

        // Single-quote lines get one bar, flush at the outer quote column.
        assert_eq!(bars_of("Outer"), vec![pad + off]);
        assert_eq!(bars_of("Cont"), vec![pad + off]);

        // The nested-quote line gets two bars: the outer flush left, the inner shifted
        // right to sit at the list item's content column ("Cont").
        let inner_bars = bars_of("Inner");
        assert_eq!(inner_bars.len(), 2, "nested quote should have two bars");
        assert_eq!(inner_bars[0], pad + off, "outer bar stays flush left");
        assert_eq!(
            inner_bars[1],
            x_of("Cont") + off,
            "inner bar aligns with the list item's content column"
        );
        // The inner quote's own text sits one quote-step past the list content.
        assert_eq!(x_of("Inner"), x_of("Cont") + qi);
    }

    #[test]
    fn nested_list_item_is_more_indented() {
        // A list item nested under another should lay out further to the right.
        let inner = Paragraph::new_unordered_list().with_entries(vec![vec![
            Paragraph::new_text().with_content(vec![tdoc::inline::Span::new_text("bbb")]),
        ]]);
        let outer = Paragraph::new_unordered_list().with_entries(vec![vec![
            Paragraph::new_text().with_content(vec![tdoc::inline::Span::new_text("aaa")]),
            inner,
        ]]);
        let doc = Document::new().with_paragraphs(vec![outer]);
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        let x_of = |needle: &str| -> i32 {
            display
                .layout_lines
                .iter()
                .flat_map(|l| &l.runs)
                .find(|r| r.text.contains(needle))
                .map(|r| r.x)
                .unwrap_or_else(|| panic!("no run containing {needle:?}"))
        };
        assert!(
            x_of("bbb") > x_of("aaa"),
            "nested item ({}) should be more indented than its parent ({})",
            x_of("bbb"),
            x_of("aaa")
        );
    }

    #[test]
    fn vertical_nav_treats_table_as_single_stop() {
        // A multi-row table produces several layout lines; Up/Down must treat
        // the whole table as one stop instead of stepping through each line.
        let mut ctx = TestRenderContext::new_with_focus();
        let mut display = make_display_with_blocks(vec![
            Block::paragraph().with_plain_text("one"),
            table_block(3),
            Block::paragraph().with_plain_text("two"),
        ]);
        // Force layout so the table contributes multiple layout lines.
        display.draw(&mut ctx);
        assert_eq!(display.editor().cursor().path, TreePath::root(0));

        // Down: land on the table once.
        display.move_cursor_visual_down(false, &mut ctx);
        assert_eq!(display.editor().cursor().path, TreePath::root(1));

        // Down again: skip the entire table to the paragraph below it.
        display.move_cursor_visual_down(false, &mut ctx);
        assert_eq!(display.editor().cursor().path, TreePath::root(2));

        // Up: back onto the table once.
        display.move_cursor_visual_up(false, &mut ctx);
        assert_eq!(display.editor().cursor().path, TreePath::root(1));

        // Up again: skip the entire table to the first paragraph.
        display.move_cursor_visual_up(false, &mut ctx);
        assert_eq!(display.editor().cursor().path, TreePath::root(0));
    }

    #[test]
    fn reveal_codes_wrapped_inline_tag_does_not_trap_down() {
        // Regression: in reveal-codes mode a block's trailing inline tag (e.g. a
        // closing `<Bold]`) can wrap onto a line of its own. That line carries
        // zero document width, so its only offset coincides with the end of the
        // preceding content line — and `move_cursor_visual_down` used to keep
        // landing on it, freezing the caret partway through the document. (Found
        // via the ARCHITECTURE.md reveal-mode cursor-down benchmark, which stalled
        // at a bold list item ~94 paragraphs before the end.)
        let md = "- **bold words that should wrap across several lines in this one list item**\n\nAFTER\n";
        let doc = crate::markdown_converter::markdown_to_document(md);

        // The wrap window is only a few pixels wide and depends on font metrics,
        // so search narrow→wide for a width at which the trailing reveal tag wraps
        // onto its own zero-width line (the phantom) rather than hardcoding it.
        let is_phantom = |d: &Renderer| {
            d.layout_lines.iter().any(|l| {
                l.char_start == l.char_end
                    && !l.runs.is_empty()
                    && l.runs.iter().all(|r| r.reveal_tag.is_some())
            })
        };
        let phantom_width = (60..=400).step_by(2).find(|&w| {
            let mut d = Renderer::new(0, 0, w, 300);
            d.editor_mut().set_document(doc.clone());
            d.set_reveal_codes(true);
            let mut ctx = TestRenderContext::new_with_focus();
            d.layout(&mut ctx);
            is_phantom(&d)
        });
        let w = phantom_width.expect("no width wrapped a reveal tag onto its own line");

        let mut display = Renderer::new(0, 0, w, 300);
        display.editor_mut().set_document(doc.clone());
        display.set_reveal_codes(true);
        display.editor_mut().set_cursor(DocumentPosition::new(0, 0));
        let mut ctx = TestRenderContext::new_with_focus();

        // Press Down repeatedly: the caret must reach the trailing "AFTER"
        // paragraph (the last leaf), not freeze on the bold list item.
        let last_path = TreePath::root(1);
        // The caret can also move past a tag at the same offset, to the next line.
        let caret = |d: &Renderer| (d.editor().cursor(), d.editor().cursor_reveal_stop());
        let mut prev = caret(&display);
        let mut reached = false;
        for _ in 0..50 {
            display.move_cursor_visual_down(false, &mut ctx);
            let cur = caret(&display);
            if cur.0.path == last_path {
                reached = true;
                break;
            }
            if cur == prev {
                break; // stuck before the end
            }
            prev = cur;
        }
        assert!(
            reached,
            "Down stalled before the trailing paragraph at {:?} (phantom width {w})",
            display.editor().cursor(),
        );
    }

    /// The reveal-tag runs of the first layout line, as `(text, width)`.
    fn reveal_tag_runs(display: &Renderer) -> Vec<(String, i32)> {
        display.layout_lines[0]
            .runs
            .iter()
            .filter(|r| r.reveal_tag.is_some())
            .map(|r| (r.text.to_string(), r.width))
            .collect()
    }

    #[test]
    fn reveal_tag_box_rests_on_the_lines_baseline() {
        // A paragraph tag (label font == block font) boxes the line as before…
        let (top, height) = reveal_tag_box(100, 17, 14, 14, 4);
        assert_eq!((top, height), (101, 16));

        // …and in a heading, whose text is taller, the tag drops to the heading's
        // baseline instead of floating at the top of the line: the label sits on
        // it (line top + 24) with the box hugging the label, exactly as in the
        // paragraph above.
        let (top, height) = reveal_tag_box(100, 31, 24, 14, 4);
        assert_eq!(top, 100 + 24 - 14 + 1, "one pixel above the label's ascent");
        assert_eq!(height, 17);
        assert!(
            top + height <= 100 + 31,
            "the box stays inside its line: {top}+{height}",
        );
    }

    #[test]
    fn reveal_tags_in_a_heading_sit_lower_than_in_a_paragraph() {
        // The layout side of the same thing: a heading's tag run remembers the
        // heading's font size as its baseline, a paragraph's its own.
        let doc = crate::markdown_converter::markdown_to_document("# a **b**\n\nc **d**\n");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        display.set_reveal_codes(true);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        let baselines: Vec<i32> = display
            .layout_lines
            .iter()
            .map(|line| {
                line.runs
                    .iter()
                    .find_map(|r| match r.reveal_tag {
                        Some(RevealTagRun::Shape { baseline, .. }) => Some(baseline),
                        _ => None,
                    })
                    .expect("every line here carries a tag")
            })
            .collect();
        assert_eq!(
            baselines,
            vec![
                display.theme.header_level_1.font_size as i32,
                display.theme.plain_text.font_size as i32,
            ],
        );
    }

    #[test]
    fn default_reveal_tag_shape_tapers_to_its_tip() {
        // The fallback shape (used by any backend without a polygon primitive)
        // fills row by row: full width at the tip's row, pulled back by the
        // point width at the top and bottom edges — on the right for an opening
        // tag, on the left for a closing one.
        let tag = RevealTag {
            x: 10,
            y: 20,
            width: 40,
            height: 9,
            point: 4,
            kind: RevealTagKind::Open,
            fill: 0,
            border: 0,
        };

        let mut ctx = TestRenderContext::new_with_focus();
        ctx.draw_reveal_tag(tag);
        assert_eq!(ctx.rects.len(), 9, "one filled row per pixel of height");
        assert_eq!(
            ctx.rects[0],
            (10, 20, 36, 1),
            "top row, right side cut back"
        );
        assert_eq!(ctx.rects[4], (10, 24, 40, 1), "the tip's row spans it all");
        assert_eq!(ctx.rects[8], (10, 28, 36, 1), "bottom row, cut back again");

        let mut ctx = TestRenderContext::new_with_focus();
        ctx.draw_reveal_tag(RevealTag {
            kind: RevealTagKind::Close,
            ..tag
        });
        assert_eq!(ctx.rects[0], (14, 20, 36, 1), "top row, left side cut back");
        assert_eq!(ctx.rects[4], (10, 24, 40, 1));
    }

    #[test]
    fn reveal_tags_lay_out_as_boxed_labels() {
        // Drawn tags carry the bare style name — the brackets are the shape —
        // and reserve the box's padding and pointed end on top of the label.
        let doc = crate::markdown_converter::markdown_to_document("a **b** c");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        display.set_reveal_codes(true);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        let size = display.theme.plain_text.font_size;
        let (pad, point) = reveal_tag_metrics(size);
        let label_width =
            ctx.text_width("Bold", FontType::Content, FontStyle::Regular, size) as i32;
        assert_eq!(
            reveal_tag_runs(&display),
            vec![
                ("Bold".to_string(), label_width + 2 * pad + point),
                ("Bold".to_string(), label_width + 2 * pad + point),
            ],
        );
    }

    #[test]
    fn reveal_tags_stay_textual_for_cell_backends() {
        // With `reveal_tag_text` on, tags keep the classic bracketed form and
        // take exactly the width of that text — no box padding.
        let doc = crate::markdown_converter::markdown_to_document("a **b** c");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.theme.reveal_tag_text = true;
        display.editor_mut().set_document(doc);
        display.set_reveal_codes(true);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        let size = display.theme.plain_text.font_size;
        let open = ctx.text_width("[Bold>", FontType::Content, FontStyle::Regular, size) as i32;
        let close = ctx.text_width("<Bold]", FontType::Content, FontStyle::Regular, size) as i32;
        assert_eq!(
            reveal_tag_runs(&display),
            vec![("[Bold>".to_string(), open), ("<Bold]".to_string(), close)],
        );
    }

    #[test]
    fn caret_steps_over_the_whole_reveal_tag_box() {
        // Stepping onto the far side of an opening tag must clear the drawn box,
        // not just its label — otherwise the caret lands inside the shape.
        let doc = crate::markdown_converter::markdown_to_document("**b**");
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        display.set_reveal_codes(true);
        display.editor_mut().set_cursor(DocumentPosition::new(0, 0));
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        let (before, _) = display.cursor_screen_position(&mut ctx).unwrap();
        // Right once: past the opening tag, still at offset 0.
        display.editor_mut().move_cursor_right();
        assert_eq!(display.editor().cursor().offset, 0);
        let (after, _) = display.cursor_screen_position(&mut ctx).unwrap();

        let tag_width = reveal_tag_runs(&display)[0].1;
        assert_eq!(after - before, tag_width);
    }

    #[test]
    fn test_display_creation() {
        let display = Renderer::new(0, 0, 800, 600);
        assert_eq!(display.w(), 800);
        assert_eq!(display.h(), 600);
    }

    #[test]
    fn cursor_in_empty_blockquote_respects_indent() {
        let block = Block::new(BlockType::BlockQuote);
        let mut display = make_display_with_block(block);
        let mut ctx = TestRenderContext::new_with_focus();

        display.layout(&mut ctx);
        let (x, _, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(x, display.theme.padding_horizontal + 20);
    }

    #[test]
    fn cursor_in_empty_unordered_list_respects_content_indent() {
        let block = Block::new(BlockType::ListItem {
            ordered: false,
            number: None,
            checkbox: None,
            depth: 0,
        });
        let mut display = make_display_with_block(block);
        let mut ctx = TestRenderContext::new_with_focus();

        let bullet_width = ctx.text_width(
            "• ",
            display.theme.plain_text.font_type,
            display.theme.plain_text.font_style,
            display.theme.plain_text.font_size,
        ) as i32;
        let expected_x = display.theme.padding_horizontal
            + display.theme.plain_text.font_size as i32
            + bullet_width;

        display.layout(&mut ctx);
        let (x, _, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(x, expected_x);
    }

    #[test]
    fn cursor_in_empty_ordered_list_respects_content_indent() {
        // A single ordered item renders as "1." (ordinals are derived from tree position).
        let block = Block::new(BlockType::ListItem {
            ordered: true,
            number: Some(1),
            checkbox: None,
            depth: 0,
        });
        let mut display = make_display_with_block(block);
        let mut ctx = TestRenderContext::new_with_focus();

        let label_width = ctx.text_width(
            "1. ",
            display.theme.plain_text.font_type,
            display.theme.plain_text.font_style,
            display.theme.plain_text.font_size,
        ) as i32;
        let expected_x = display.theme.padding_horizontal
            + display.theme.plain_text.font_size as i32
            + label_width;

        display.layout(&mut ctx);
        let (x, _, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(x, expected_x);
    }

    #[test]
    fn cursor_in_empty_checklist_respects_content_indent() {
        let block = Block::new(BlockType::ListItem {
            ordered: false,
            number: None,
            checkbox: Some(false),
            depth: 0,
        });
        let mut display = make_display_with_block(block);
        let mut ctx = TestRenderContext::new_with_focus();

        let mut checkbox_size = (display.theme.plain_text.font_size as i32).saturating_sub(4);
        if checkbox_size < 8 {
            checkbox_size = 8;
        }
        if checkbox_size > display.theme.line_height {
            checkbox_size = display.theme.line_height;
        }

        let mut space_width = ctx.text_width(
            " ",
            display.theme.plain_text.font_type,
            display.theme.plain_text.font_style,
            display.theme.plain_text.font_size,
        ) as i32;
        if space_width < 4 {
            space_width = 4;
        }

        let expected_x = display.theme.padding_horizontal
            + display.theme.plain_text.font_size as i32
            + checkbox_size
            + space_width;

        display.layout(&mut ctx);
        let (x, _, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(x, expected_x);
    }

    #[test]
    fn cursor_in_empty_code_block_respects_indent() {
        let block = Block::new(BlockType::CodeBlock { language: None });
        let mut display = make_display_with_block(block);
        let mut ctx = TestRenderContext::new_with_focus();

        display.layout(&mut ctx);
        let (x, _, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(x, display.theme.padding_horizontal + 10);
    }

    #[test]
    fn upper_code_fence_shows_the_language() {
        let fences = |language: Option<&str>| {
            let mut block = Block::new(BlockType::CodeBlock {
                language: language.map(str::to_string),
            });
            block
                .content
                .push(InlineContent::Text(TextRun::plain("code")));
            let mut display = make_display_with_block(block);
            display.theme.code_block_fence = true;
            display.theme.code_block_padding = display.theme.line_height;
            // All characters have a width of 6 then.
            display.theme.code_text.font_size = 10;
            let mut ctx = TestRenderContext::new_with_focus();
            display.draw(&mut ctx);
            let mut fences: Vec<_> = ctx.texts.into_iter().filter(|t| t.0 != "code").collect();
            fences.sort_by_key(|text| text.2);
            let lines = fences.into_iter().map(|(text, _, _)| text);
            lines.collect::<Vec<_>>()
        };

        let plain = fences(None);
        assert_eq!(plain.len(), 2);
        assert_eq!(plain[0], plain[1]);
        assert!(plain[0].chars().all(|ch| ch == '-'));

        let named = fences(Some("rust"));
        assert!(named[0].starts_with("-- rust ---"), "{named:?}");
        assert_eq!(named[0].len(), plain[0].len());
        assert_eq!(named[1], plain[1]);

        // Never wider than the other one.
        let long = fences(Some(&"x".repeat(1000)));
        assert_eq!(long[0].len(), plain[0].len());
    }

    #[test]
    fn list_item_starting_with_hard_break_keeps_every_line() {
        // A list item whose content opens with a hard break has an empty first visual line —
        // the marker's line. Every following line must still be laid out; the leading blank
        // line used to make the whole item render as a bare bullet.
        let mut block = Block::new(BlockType::ListItem {
            ordered: false,
            number: None,
            checkbox: None,
            depth: 0,
        });
        block.content.push(InlineContent::HardBreak);
        block
            .content
            .push(InlineContent::Text(TextRun::plain("first line")));
        block.content.push(InlineContent::HardBreak);
        block
            .content
            .push(InlineContent::Text(TextRun::plain("second line")));

        let mut display = make_display_with_block(block);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        assert_eq!(
            display.layout_lines.len(),
            3,
            "expected the marker line plus both text lines, got {:?}",
            display
                .layout_lines
                .iter()
                .map(|l| l
                    .runs
                    .iter()
                    .map(|r| r.text.to_string())
                    .collect::<String>())
                .collect::<Vec<_>>()
        );
        let text_of = |i: usize| -> String {
            display.layout_lines[i]
                .runs
                .iter()
                .map(|r| r.text.to_string())
                .collect()
        };
        assert_eq!(text_of(0), "• ");
        assert_eq!(text_of(1), "first line");
        assert_eq!(text_of(2), "second line");
    }

    #[test]
    fn trailing_hard_break_creates_empty_visual_line() {
        let mut block = Block::paragraph();
        block
            .content
            .push(InlineContent::Text(TextRun::plain("Hello")));
        block.content.push(InlineContent::HardBreak);

        let mut display = make_display_with_block(block);

        let mut layout_ctx = TestRenderContext::new_with_focus();
        display.layout(&mut layout_ctx);

        assert_eq!(
            display.layout_lines.len(),
            2,
            "Trailing hard break should produce two visual lines"
        );

        let end_offset = leaf0_len(&display);
        {
            let editor = display.editor_mut();
            editor.set_cursor(DocumentPosition::new(0, end_offset));
        }

        let trailing_line = display
            .layout_lines
            .last()
            .expect("Expected trailing layout line for hard break");
        assert_eq!(trailing_line.char_start, end_offset);
        assert_eq!(trailing_line.char_end, end_offset);

        let mut ctx = TestRenderContext::new_with_focus();
        let (cursor_x, cursor_y, _) = display
            .get_cursor_visual_position(&mut ctx)
            .expect("Cursor position should resolve with trailing hard break");
        assert_eq!(cursor_x, trailing_line.base_x);
        assert_eq!(cursor_y, trailing_line.y);
    }

    #[test]
    fn lines_only_wrap_at_whitespace() {
        let doc = crate::markdown_converter::markdown_to_document(
            "The manager [Canoe](https://example.com), but **bold**, *it*alic and `code`.\n",
        );
        for reveal in [false, true] {
            for content_style in [false, true] {
                let mut display = Renderer::new(0, 0, 400, 300);
                display.theme.link_uses_content_style = content_style;
                display.editor_mut().set_document(doc.clone());
                display.set_reveal_codes(reveal);
                // From where the longest word, with its tags, fits on a line.
                for w in (if reveal { 234 } else { 130 })..600 {
                    display.resize(0, 0, w, 300);
                    display.layout(&mut TestRenderContext::new_with_focus());
                    let right = w - display.theme.padding_horizontal;
                    let lines = &display.layout_lines;
                    for (i, line) in lines.iter().enumerate() {
                        let mut x = display.theme.padding_horizontal;
                        for run in &line.runs {
                            assert_eq!(run.x, x, "gap in line {i} at width {w}");
                            x += run.width;
                        }
                        assert!(x <= right, "line {i} too long at width {w}");
                        let text = line.runs.iter().rfind(|r| r.char_range.0 < r.char_range.1);
                        assert!(
                            i + 1 == lines.len()
                                || text.is_none_or(|r| r.text.ends_with(char::is_whitespace)),
                            "line {i} breaks a word at width {w}, reveal codes: {reveal}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn vertical_moves_get_past_wrapped_raw_units() {
        let doc = crate::markdown_converter::markdown_to_document(
            "![A long description that takes a few lines](image.png)\n\nend\n",
        );
        let mut display = Renderer::new(0, 0, 200, 300);
        display.editor_mut().set_document(doc);
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);
        assert!(display.layout_lines.len() > 3);
        display.move_cursor_visual_down(false, &mut ctx);
        assert_eq!(display.editor().cursor(), DocumentPosition::new(1, 0));
        display.move_cursor_visual_up(false, &mut ctx);
        assert_eq!(display.editor().cursor(), DocumentPosition::new(0, 0));
    }

    /// A paragraph that wraps in a word too long for a line, where a link in it
    /// ends. Returns the offset of that, too.
    fn display_wrapped_behind_link(cell_backend: bool, reveal: bool) -> (Renderer, usize) {
        let doc = crate::markdown_converter::markdown_to_document(
            "[Unterstützé](https://example.com)ungen are here, on more lines\n",
        );
        let edge = "Unterstützé".len();
        let mut display = Renderer::new(0, 0, 400, 300);
        display.editor_mut().set_document(doc);
        display.set_reveal_codes(reveal);
        for w in 60..400 {
            display.resize(0, 0, w, 300);
            let mut ctx = TestRenderContext::new_with_focus();
            ctx.cell_backend = cell_backend;
            display.draw(&mut ctx);
            let lines = &display.layout_lines;
            let above = lines.iter().position(|l| {
                l.char_start < edge && l.char_end == edge && l.reveal_tags_at(edge) > 0
            });
            let wraps = lines.iter().any(|l| l.char_start == edge);
            if wraps && lines[0].char_end == edge && (!reveal || above.is_some()) {
                return (display, edge);
            }
        }
        panic!("no width wrapped the text behind the link");
    }

    #[test]
    fn cursor_at_wrap_without_whitespace_is_on_the_next_line() {
        let (mut display, edge) = display_wrapped_behind_link(true, false);
        let mut ctx = TestRenderContext::new_with_focus();
        ctx.cell_backend = true;
        let (first_y, second_y) = (display.layout_lines[0].y, display.layout_lines[1].y);
        let base_x = display.layout_lines[1].base_x;
        let caret = |d: &Renderer, ctx: &mut TestRenderContext| {
            let (x, y, _) = d.get_cursor_visual_position(ctx).unwrap();
            (d.editor().cursor().offset, x, y)
        };

        // In front of the rest of the word, the caret is where that is drawn.
        let pos = DocumentPosition::new(0, edge);
        display.editor_mut().set_cursor(pos.clone());
        assert_eq!(caret(&display, &mut ctx), (edge, base_x, second_y));
        assert_eq!(display.cursor_column(&mut ctx), Some(1));
        assert_eq!(display.content_line_metrics().cursor_line_ordinal, Some(1));

        // Home stays, End goes to the end of that line.
        display.move_cursor_visual_line_start(false, &mut ctx);
        assert_eq!(caret(&display, &mut ctx).0, edge);
        display.move_cursor_visual_line_end_precise(false, &mut ctx);
        assert_eq!(caret(&display, &mut ctx).2, second_y);

        // Up and down go one line each, in the first column…
        display.editor_mut().set_cursor(pos.clone());
        display.record_preferred_pos(pos);
        display.move_cursor_visual_up(false, &mut ctx);
        assert_eq!(caret(&display, &mut ctx).0, 0);
        display.move_cursor_visual_down(false, &mut ctx);
        assert_eq!(caret(&display, &mut ctx), (edge, base_x, second_y));

        // …and from one that is past the end of the line above. End on that line
        // stays on it, in front of its last character.
        display.cursor_preferred_line_offset = Some(100);
        display.move_cursor_visual_up(false, &mut ctx);
        let last = edge - "é".len();
        assert_eq!(caret(&display, &mut ctx).0, last);
        assert_eq!(caret(&display, &mut ctx).2, first_y);
        display.move_cursor_visual_line_end_precise(false, &mut ctx);
        assert_eq!(caret(&display, &mut ctx).0, last);
    }

    #[test]
    fn reveal_codes_cursor_at_wrap_without_whitespace() {
        let (mut display, edge) = display_wrapped_behind_link(true, true);
        let mut ctx = TestRenderContext::new_with_focus();
        ctx.cell_backend = true;
        let line = |d: &Renderer| d.current_line_index_for_cursor().unwrap();

        // In front of the closing tag the caret is on its line, behind it on the next.
        display
            .editor_mut()
            .set_cursor(DocumentPosition::new(0, edge));
        assert_eq!(line(&display), 0);
        display.editor_mut().move_cursor_right();
        assert_eq!(display.editor().cursor().offset, edge);
        assert_eq!(line(&display), 1);
        let (x, y, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        let second = &display.layout_lines[1];
        assert_eq!((x, y), (second.base_x, second.y));

        // Home and Down reach the start of the next line, and Down gets past it.
        display.move_cursor_visual_line_start(false, &mut ctx);
        assert_eq!(line(&display), 1);
        display.editor_mut().set_cursor(DocumentPosition::new(0, 0));
        display.record_preferred_pos(DocumentPosition::new(0, 0));
        display.move_cursor_visual_down(false, &mut ctx);
        assert_eq!(
            (display.editor().cursor().offset, line(&display)),
            (edge, 1)
        );
        if display.layout_lines.len() > 2 {
            display.move_cursor_visual_down(false, &mut ctx);
            assert_eq!(line(&display), 2);
        }
    }

    #[test]
    fn cursor_home_end_respect_visual_lines() {
        let block = Block::paragraph().with_plain_text(
            "This visual line wrapping test ensures Home and End stay within wraps.",
        );
        let mut display = make_display_with_block(block);
        display.resize(0, 0, 160, 200);

        let mut layout_ctx = TestRenderContext::new_with_focus();
        display.layout(&mut layout_ctx);

        assert!(
            display.layout_lines.len() >= 2,
            "Expected wrapped layout to produce multiple visual lines"
        );

        let first_line_start = display.layout_lines[0].char_start;
        let first_line_end = display.layout_lines[0].char_end;
        let second_line_start = display.layout_lines[1].char_start;
        let first_line_base_x = display.layout_lines[0].base_x;
        let first_line_y = display.layout_lines[0].y;
        let second_line_y = display.layout_lines[1].y;
        let second_line_base_x = display.layout_lines[1].base_x;

        {
            let editor = display.editor_mut();
            editor.set_cursor(DocumentPosition::new(0, first_line_start));
        }

        let mut ctx = TestRenderContext::new_with_focus();
        let mut expected_end_offset = first_line_end;
        while expected_end_offset > first_line_start
            && !display.offset_belongs_to_line(0, expected_end_offset)
        {
            expected_end_offset -= 1;
        }

        display.move_cursor_visual_line_end_precise(false, &mut ctx);
        assert_eq!(display.editor().cursor().offset, expected_end_offset);
        let (end_x, end_y, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(end_y, first_line_y);
        assert!(end_x > first_line_base_x);

        {
            let editor = display.editor_mut();
            editor.move_cursor_right();
        }
        let (wrapped_x, wrapped_y, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(display.editor().cursor().offset, second_line_start);
        assert_eq!(wrapped_y, second_line_y);
        assert_eq!(wrapped_x, second_line_base_x);

        let second_line_end = display.layout_lines[1].char_end;
        let sample_offset = (second_line_start + 3).min(second_line_end);
        {
            let editor = display.editor_mut();
            editor.set_cursor(DocumentPosition::new(0, sample_offset));
        }

        display.move_cursor_visual_line_start(false, &mut ctx);
        assert_eq!(display.editor().cursor().offset, second_line_start);
        let (start_x, start_y, _) = display.get_cursor_visual_position(&mut ctx).unwrap();
        assert_eq!(start_y, second_line_y);
        assert_eq!(start_x, second_line_base_x);
    }

    #[test]
    fn hard_break_blank_line_has_nonzero_offset() {
        let mut block = Block::paragraph();
        block
            .content
            .push(InlineContent::Text(TextRun::plain("Hello")));
        block.content.push(InlineContent::HardBreak);
        block.content.push(InlineContent::HardBreak);
        block
            .content
            .push(InlineContent::Text(TextRun::plain("World")));
        let mut display = make_display_with_block(block);

        let mut ctx = TestRenderContext::new_with_focus();
        display.layout_valid = false;
        display.layout(&mut ctx);

        assert!(
            display.layout_lines.len() >= 3,
            "expected at least three visual lines, got {}",
            display.layout_lines.len()
        );

        let zero_len_offsets: Vec<usize> = display
            .layout_lines
            .iter()
            .filter(|line| line.char_start == line.char_end)
            .map(|line| line.char_start)
            .collect();

        assert!(
            zero_len_offsets.iter().any(|&offset| offset > 0),
            "expected a zero-length line with non-zero offset, got offsets {:?}",
            zero_len_offsets
        );
    }

    // ----- Horizontal rules ----------------------------------------------------------

    /// `A` / rule / `B`, laid out in a 400x300 view with the default theme.
    fn rule_display() -> Renderer {
        make_display_with_blocks(vec![
            Block::paragraph().with_plain_text("A"),
            Block::new(BlockType::HorizontalRule),
            Block::paragraph().with_plain_text("B"),
        ])
    }

    #[test]
    fn horizontal_rule_lays_out_as_one_empty_stop() {
        let mut display = rule_display();
        let mut ctx = TestRenderContext::new_with_focus();
        display.layout(&mut ctx);

        // Exactly one line for the rule, carrying no runs: it exists so the rule
        // is a hit-testable caret stop, not because there is anything to paint.
        let lines: Vec<&LayoutLine> = display
            .layout_lines
            .iter()
            .filter(|l| l.block_index == 1)
            .collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].runs.is_empty());
        assert_eq!((lines[0].char_start, lines[0].char_end), (0, 0));

        // The rule's geometry spans the content column and sits on that line.
        assert_eq!(display.rule_layouts.len(), 1);
        let rule = &display.rule_layouts[0];
        assert_eq!(rule.x, display.theme.padding_horizontal);
        assert_eq!(rule.width, 400 - 2 * display.theme.padding_horizontal);
        assert_eq!(rule.y, lines[0].y);

        // `horizontal_rule_spacing` opens the same gap on both sides: paired with
        // the paragraph gap below, a rule between two paragraphs sits centered.
        let above = rule.y - (display.layout_lines[0].y + display.layout_lines[0].height);
        let below = display.layout_lines[2].y - (rule.y + rule.height);
        assert_eq!(
            above, below,
            "rule must be evenly spaced between paragraphs"
        );
    }

    #[test]
    fn horizontal_rule_draws_a_line_across_the_content_column() {
        let mut display = rule_display();
        let mut ctx = TestRenderContext::new_with_focus();
        display.draw(&mut ctx);

        let expected_w = 400 - 2 * display.theme.padding_horizontal;
        let thickness = display.theme.horizontal_rule_thickness;
        assert!(
            ctx.rects
                .iter()
                .any(|&(x, _, w, h)| x == display.theme.padding_horizontal
                    && w == expected_w
                    && h == thickness),
            "expected a {expected_w}x{thickness} rule bar, drew {:?}",
            ctx.rects
        );
        // Nothing was drawn as text in the default (pixel) mode.
        assert!(!ctx.texts.iter().any(|(t, ..)| t.contains('─')));
    }

    #[test]
    fn horizontal_rule_as_text_draws_a_centered_ornament() {
        let mut display = rule_display();
        display.theme.horizontal_rule_as_text = true;
        display.layout_valid = false;

        let mut ctx = TestRenderContext::new_with_focus();
        display.draw(&mut ctx);

        let (text, x, _) = ctx
            .texts
            .iter()
            .find(|(t, ..)| t.contains('─'))
            .expect("expected the text ornament");
        assert_eq!(text, "───── • ─────");

        // Centered in the content column. The test context measures 0.6 * size
        // per character, so the 13-glyph ornament is 13 * 14 * 0.6 wide.
        let ornament_w = (13.0 * 14.0 * 0.6) as i32;
        let content_w = 400 - 2 * display.theme.padding_horizontal;
        assert_eq!(
            *x,
            display.theme.padding_horizontal + (content_w - ornament_w) / 2
        );
        // The text form replaces the drawn bar rather than doubling up on it.
        assert!(!ctx.rects.iter().any(|&(_, _, w, _)| w == content_w));
    }

    /// What is highlighted, as the texts of the matches and whether they are current.
    fn highlighted(display: &Renderer) -> Vec<(String, bool)> {
        let runs = display.layout_lines.iter().flat_map(|line| &line.runs);
        runs.flat_map(|run| {
            let highlights = display.get_run_search_highlights(run).into_iter();
            highlights.map(|(range, is_current)| (run.text[range].to_string(), is_current))
        })
        .collect()
    }

    #[test]
    fn all_search_matches_of_a_run_are_highlighted() {
        let paragraph = Paragraph::new_text().with_content(vec![Span::new_text("one two one")]);
        let mut display = Renderer::new(0, 0, 600, 200);
        *display.editor_mut() = Editor::with_tdoc(Document::new().with_paragraphs(vec![paragraph]));
        assert_eq!(display.search("one"), 2);
        display.next_match();

        let mut ctx = TestRenderContext::default();
        display.draw(&mut ctx);
        let one = |is_current| ("one".to_string(), is_current);
        assert_eq!(highlighted(&display), [one(false), one(true)]);
        let mut fills = ctx.rects.iter().skip(1).map(|&(x, _, w, _)| (x, w));
        let (first, second) = (fills.next().unwrap(), fills.next().unwrap());
        assert_eq!(first.1, second.1);
        assert!(first.0 + first.1 < second.0);
    }

    #[test]
    fn table_cells_are_aligned() {
        let source = "| A | B | C | D |\n|---|:--|:-:|--:|\n\
            | a wide cell | a wide cell | a wide cell | a wide cell |\n\
            | x | x | x **y** | x **y** |\n";
        let document = tdoc::markdown::parse(std::io::Cursor::new(source)).unwrap();
        // With enough space, and with too little, so that the text is wrapped.
        for width in [2000, 300] {
            let mut display = Renderer::new(0, 0, width, 400);
            *display.editor_mut() = Editor::with_tdoc(document.clone());
            display.draw(&mut TestRenderContext::default());
            let table = &display.table_layouts[0];
            let pad = display.theme.table_cell_padding_h;
            let space = |line: &LayoutLine, col: usize| {
                let mut runs = line
                    .runs
                    .iter()
                    .filter(|run| run.table_cell.unwrap().1 == col);
                let first = runs.next()?;
                let last = runs.next_back().unwrap_or(first);
                let spaces = last.text.len() - last.text.trim_end().len();
                let char_width = last.width / last.text.len() as i32;
                let end = last.x + last.width - spaces as i32 * char_width;
                Some((
                    first.x - table.col_x[col] - 1 - pad,
                    table.col_x[col + 1] - pad - end,
                ))
            };
            for line in &display.layout_lines {
                for col in 0..4 {
                    let Some((left, right)) = space(line, col) else {
                        continue;
                    };
                    match col {
                        0 | 1 => assert_eq!(left, 0),
                        2 => assert!((left - right).abs() <= 2, "{left} {right}"),
                        _ => assert!(right.abs() <= 1, "{right}"),
                    }
                }
            }
            let last = display.layout_lines.last().unwrap();
            assert!(space(last, 2).unwrap().0 > 0);
            assert!(space(last, 3).unwrap().0 > 0);
        }
    }

    #[test]
    fn search_matches_can_be_set_and_be_in_tables() {
        let cell = |text: &str| TdocTableCell::new_data().with_content(vec![Span::new_text(text)]);
        let table = Paragraph::Table {
            rows: vec![
                TdocTableRow::new().with_cells(vec![cell("äb"), cell("äb")]),
                TdocTableRow::new().with_cells(vec![cell("äb"), cell("x äb")]),
            ],
        };
        let mut display = Renderer::new(0, 0, 600, 200);
        *display.editor_mut() = Editor::with_tdoc(Document::new().with_paragraphs(vec![table]));
        let found = |cell, start_offset, end_offset| SearchMatch {
            block_index: 0,
            start_offset,
            end_offset,
            cell: Some(cell),
        };
        // The last one isn't between two characters.
        let matches = vec![
            found((0, 1), 0, 3),
            found((1, 1), 2, 4),
            found((1, 1), 3, 4),
        ];
        display.set_search_matches(matches, Some(1));
        display.draw(&mut TestRenderContext::default());
        assert_eq!(
            highlighted(&display),
            [("äb".to_string(), false), ("ä".to_string(), true)]
        );
        display.clear_search();
        assert!(highlighted(&display).is_empty());
    }
}
