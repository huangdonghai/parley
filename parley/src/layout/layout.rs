// Copyright 2025 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::{InlineBox, InlineBoxKind};
use crate::layout::alignment::align;
use crate::layout::data::LayoutData;
use crate::layout::{
    ContentWidths, SpanMetrics, Style, alignment::Alignment, alignment::AlignmentOptions,
    line::Line, line_break::BreakLines,
};
use crate::style::Brush;
use crate::{IndentOptions, TextOrientation};

use core::cmp::Ordering;
use core::fmt;

/// Text layout.
///
/// The [`Debug`] implementation prints a compact summary by default.
/// The alternate form (`{:#?}`) formats the full underlying data.
///
/// [`Debug`]: core::fmt::Debug
#[derive(Clone)]
pub struct Layout<B: Brush> {
    pub(crate) data: LayoutData<B>,
}

impl<B: Brush> fmt::Debug for Layout<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            f.debug_struct("Layout").field("data", &self.data).finish()
        } else {
            f.debug_struct("Layout")
                .field("text_len", &self.data.text_len)
                .field("width", &self.data.width)
                .field("height", &self.data.height)
                .field("lines", &self.data.lines.len())
                .field("runs", &self.data.runs.len())
                .field("styles", &self.data.styles.len())
                .finish_non_exhaustive()
        }
    }
}

impl<B: Brush> Layout<B> {
    /// Creates an empty layout.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets whether the layout's block axis is the physical horizontal axis.
    ///
    /// Callers that transpose parley's output for vertical writing modes set this before breaking
    /// lines. It only changes how line boxes are sized: a line's block-axis size becomes the
    /// largest single box extent instead of `max(over) + max(under)`. See
    /// [`LayoutData::vertical`](crate::layout::data::LayoutData::vertical).
    pub fn set_vertical(&mut self, vertical: bool) {
        self.data.vertical = vertical;
        for run in &mut self.data.runs {
            run.spacing.vertical = vertical;
        }
    }

    /// Sets whether the writing mode is one of the `sideways-*` kinds.
    ///
    /// A sideways mode keeps vertical axes but uses the horizontal typographic
    /// mode: `text-orientation` has no effect, and every run is shaped
    /// horizontally. Call it before shaping, next to [`Layout::set_vertical`].
    pub fn set_sideways(&mut self, sideways: bool) {
        self.data.sideways = sideways;
    }

    /// Apply the compatibility rules to upright runs shaped vertically.
    ///
    /// Mark the layout vertical with [`Layout::set_vertical`] before shaping so
    /// upright runs carry advances and origins from HarfRust. Call this pass
    /// after shaping and before breaking lines.
    pub fn apply_vertical_shaping_compatibility(
        &mut self,
        text: &str,
        orientation: TextOrientation,
    ) {
        self.data
            .shaped_text
            .apply_vertical_shaping_compatibility(text, orientation);
    }

    /// Zero the advance of every cluster that starts inside one of `ranges`.
    ///
    /// Ruby annotations and other text that is drawn but does not take room in the line are
    /// laid out by zeroing their advances before breaking. Call this before the lines are broken.
    pub fn clear_advances(&mut self, text: &str, ranges: &[std::ops::Range<usize>]) {
        self.data.shaped_text.clear_advances(text, ranges);
    }

    /// Clears the layout while retaining capacity.
    ///
    /// This clears underlying strong references to fonts, which would otherwise
    /// prevent those fonts from being freed until dropping or reusing this layout.
    pub fn clear(&mut self) {
        self.data.clear();
    }

    /// Returns the scale factor provided when creating the layout.
    pub fn scale(&self) -> f32 {
        self.data.scale
    }

    /// Returns the style collection for the layout.
    pub fn styles(&self) -> &[Style<B>] {
        &self.data.styles
    }

    /// Number of runs shaped top-to-bottom as upright vertical text.
    ///
    /// Test and diagnostic aid: upright vertical text must take that shaping
    /// path, and a layout with none either is horizontal or only has sideways
    /// text.
    #[doc(hidden)]
    pub fn vertical_upright_runs(&self) -> usize {
        self.data
            .shaped_text
            .runs()
            .iter()
            .filter(|run| run.vertical_upright)
            .count()
    }

    /// The inherent metrics of the root span (in CSS terms, that is the metrics of the
    /// [root inline box](https://www.w3.org/TR/css-inline-3/#root-inline-box)).
    ///
    /// These are available once the layout is built, and will be `None` otherwise.
    /// The metric values come from the first available font and font size resolved
    /// from [`push_default`](crate::RangedBuilder::push_default).
    ///
    /// The motivating use case is placing bullet list markers - Blink uses the root
    /// span's ascent and descent for their location and size.
    pub fn root_span_metrics(&self) -> Option<SpanMetrics> {
        self.data.style_metrics.first().map(|it| SpanMetrics {
            ascent: it.ascent,
            descent: it.descent,
            x_height: it.x_height,
        })
    }

    /// The root span's used font size and line height, in layout units.
    pub fn root_span_size_and_line_height(&self) -> Option<(f32, f32)> {
        self.data.style_metrics.first().map(|metrics| {
            (
                metrics.font_size,
                metrics.over + metrics.under,
            )
        })
    }

    /// The root span's over/under line-box extents, in layout units.
    #[doc(hidden)]
    pub fn root_span_line_box_extents(&self) -> Option<(f32, f32)> {
        self.data
            .style_metrics
            .first()
            .map(|metrics| (metrics.over, metrics.under))
    }

    /// Whether this layout advances text in a vertical writing mode.
    #[doc(hidden)]
    pub fn is_vertical(&self) -> bool {
        self.data.vertical
    }

    /// Returns the length of the source text, in bytes.
    pub fn text_len(&self) -> usize {
        self.data.text_len
    }

    /// Returns the alignment that was applied to the layout by [`Layout::align`].
    ///
    /// Returns `None` if the layout has not been aligned since it was last built.
    pub fn alignment(&self) -> Option<Alignment> {
        self.data.alignment
    }

    /// The `max_advance` that was used to line break the `Layout`
    pub fn layout_max_advance(&self) -> f32 {
        self.data.layout_max_advance
    }

    /// Returns the computed width of the layout excluding the width of hanging whitespace.
    pub fn width(&self) -> f32 {
        self.data.width
    }

    /// Returns the computed width of the layout including the width of trailing whitespace.
    pub fn full_width(&self) -> f32 {
        self.data.full_width
    }

    /// Returns the y-offset of the baseline of the first line in the layout.
    /// Returns `None` if the layout is empty.
    pub fn first_baseline(&self) -> Option<f32> {
        self.lines().next().map(|line| line.metrics().baseline)
    }

    /// Returns the y-offset of the baseline of the last line in the layout.
    /// Returns `None` if the layout is empty.
    pub fn last_baseline(&self) -> Option<f32> {
        self.lines().next_back().map(|line| line.metrics().baseline)
    }

    /// Calculates the lower and upper bounds on the width of the layout. These
    /// are recalculated every time this method is called.
    ///
    /// This method currently may not return the correct results for
    /// mixed-direction text.
    pub fn calculate_content_widths(&self) -> ContentWidths {
        self.data.calculate_content_widths()
    }

    /// Returns the height of the layout.
    pub fn height(&self) -> f32 {
        self.data.height
    }

    /// Shift the block-axis position of each line by the matching offset.
    ///
    /// Horizontal writing modes use the vertical axis and vertical writing modes
    /// use the horizontal axis as Parley's block axis. A caller that inserts
    /// content between ordinary lines can adjust those positions after breaking
    /// so painting, hit testing and line extents all see the same geometry.
    #[doc(hidden)]
    pub fn shift_line_block_offsets(&mut self, offsets: &[f32]) {
        for (line, offset) in self.data.lines.iter_mut().zip(offsets.iter().copied()) {
            line.metrics.block_min_coord += offset;
            line.metrics.block_max_coord += offset;
            line.metrics.baseline += offset;
            line.metrics.content_block_min_coord += offset;
            line.metrics.content_block_max_coord += offset;
        }
    }

    /// Override the layout's block-axis size, in the same units as
    /// [`Self::height`].
    #[doc(hidden)]
    pub fn set_block_size(&mut self, height: f32) {
        self.data.height = height;
    }

    /// Set the inline alignment range and natural advance of a positioned line fragment.
    #[doc(hidden)]
    pub fn set_line_inline_geometry(&mut self, index: usize, min: f32, max: f32, advance: f32) {
        if let Some(line) = self.data.lines.get_mut(index) {
            line.metrics.inline_min_coord = min;
            line.metrics.inline_max_coord = max;
            line.metrics.advance = advance;
        }
    }

    /// Prevent `text-align: justify` from stretching one line.
    ///
    /// A line that ends because the caller moved the flow to a later slot did
    /// not run out of room naturally, so it must keep its natural width.
    #[doc(hidden)]
    pub fn suppress_line_justification(&mut self, index: usize) {
        if let Some(line) = self.data.lines.get_mut(index) {
            line.suppress_justify = true;
        }
    }

    /// Force `text-align: justify` to stretch one line.
    ///
    /// This overrides both a non-justify layout alignment and the usual
    /// last-line exemption, for callers that own the line's full width.
    #[doc(hidden)]
    pub fn set_line_justify(&mut self, index: usize, force: bool) {
        if let Some(line) = self.data.lines.get_mut(index) {
            line.force_justify = force;
            if force && line.last_atom_justification {
                // The opportunity after the line's last atom has no following
                // glyph to separate. Counting it leaves that share of the free
                // space outside the run's advance, so the run stops short of
                // the line end.
                line.num_justification_opportunities =
                    line.num_justification_opportunities.saturating_sub(1);
                if let Some(end) = line.last_text_cluster {
                    line.justification.justification_end_cluster = line
                        .justification
                        .justification_end_cluster
                        .min(end.saturating_sub(1));
                }
                line.last_atom_justification = false;
            }
        }
    }

    /// Returns the number of lines in the layout.
    pub fn len(&self) -> usize {
        self.data.lines.len()
    }

    /// Returns `true` if the layout is empty.
    pub fn is_empty(&self) -> bool {
        self.data.lines.is_empty()
    }

    /// Returns the line at the specified index.
    ///
    /// Returns `None` if the index is out of bounds, i.e. if it's
    /// not less than [`self.len()`](Self::len).
    pub fn get(&self, index: usize) -> Option<Line<'_, B>> {
        Some(Line {
            index: index as u32,
            layout: self,
            data: self.data.lines.get(index)?,
        })
    }

    /// Returns `true` if the dominant direction of the layout is right-to-left.
    pub fn is_rtl(&self) -> bool {
        self.data.base_level.is_rtl()
    }

    /// Iterator over inline boxes in text index order.
    pub fn inline_boxes(&self) -> impl ExactSizeIterator<Item = &InlineBox> + '_ {
        self.data.inline_boxes.iter().map(|b| &b.inline_box)
    }

    /// Mutable iterator over the inline boxes in text index order.
    pub fn inline_boxes_mut(&mut self) -> impl ExactSizeIterator<Item = &mut InlineBox> + '_ {
        self.data.inline_boxes.iter_mut().map(|b| &mut b.inline_box)
    }

    /// Sets the min/max content-width contribution of an inline box when its
    /// intrinsic width differs from its measured inline-box width.
    #[doc(hidden)]
    pub fn set_inline_box_intrinsic_widths(&mut self, index: usize, min: f32, max: f32) {
        if let Some(layout_box) = self.data.inline_boxes.get_mut(index) {
            layout_box.intrinsic_widths = Some((min, max.max(min)));
        }
    }

    /// Sets the natural row widths and per-row justification-opportunity counts
    /// for a custom composition.
    #[doc(hidden)]
    pub fn set_inline_box_justification_profile(
        &mut self,
        index: usize,
        first_width: f32,
        first_opportunities: u32,
        second_width: f32,
        second_opportunities: u32,
    ) {
        if let Some(layout_box) = self.data.inline_boxes.get_mut(index) {
            layout_box.justification_profile = Some((
                first_width,
                first_opportunities,
                second_width,
                second_opportunities,
                layout_box.inline_box.width,
            ));
        }
    }

    /// Resets a custom in-flow placeholder before a new line-breaking pass.
    #[doc(hidden)]
    pub fn reset_custom_inline_box(&mut self, index: usize) {
        if let Some(layout_box) = self.data.inline_boxes.get_mut(index) {
            layout_box.inline_box.kind = InlineBoxKind::CustomInFlow;
            layout_box.inline_box.width = 0.0;
            layout_box.inline_box.height = 0.0;
            layout_box.inline_box.baseline = None;
            layout_box.justification_profile = None;
        }
    }

    /// Returns an iterator over the lines in the layout.
    pub fn lines(
        &self,
    ) -> impl ExactSizeIterator<Item = Line<'_, B>> + DoubleEndedIterator + '_ + Clone {
        self.data
            .lines
            .iter()
            .enumerate()
            .map(move |(index, data)| Line {
                index: index as u32,
                layout: self,
                data,
            })
    }

    /// Sets the text-indent for the layout.
    ///
    /// The indent is applied as a margin on the start edge of indented lines, reducing the
    /// available width for line breaking and offsetting content during alignment. Negative
    /// values cause the line to protrude beyond the start edge.
    ///
    /// This must be called before [`Layout::break_all_lines`] or [`Layout::break_lines`],
    /// and before [`Layout::align`].
    pub fn set_text_indent(&mut self, amount: f32, options: IndentOptions) {
        self.data.indent_amount = amount;
        self.data.indent_options = options;
    }

    /// Returns line breaker to compute lines for the layout.
    pub fn break_lines(&mut self) -> BreakLines<'_, B> {
        BreakLines::new(self)
    }

    /// Breaks all lines with the specified maximum advance.
    pub fn break_all_lines(&mut self, max_advance: Option<f32>) {
        self.break_lines()
            .break_remaining(max_advance.unwrap_or(f32::MAX));
    }

    /// Apply alignment to the layout.
    ///
    /// You must perform line breaking prior to aligning, through [`Layout::break_lines`] or
    /// [`Layout::break_all_lines`].
    ///
    /// If a finite `max_advance` is supplied to `Layout::break_all_lines` then that width will be applied
    /// relative to that width. Otherwise alignment will be applied relative to the width of the
    /// longest line as computed by line breaking.
    ///
    /// If line-specific `offset` and `max_advance` are set using the advanced methods on the `BreakLines`
    /// struct then each line will be aligned individually within its line box.
    pub fn align(&mut self, alignment: Alignment, options: AlignmentOptions) {
        align(self, alignment, options);
    }

    /// Returns the index and `Line` object for the line containing the
    /// given byte `index` in the source text.
    pub(crate) fn line_for_byte_index(&self, index: usize) -> Option<(usize, Line<'_, B>)> {
        let line_index = self
            .data
            .lines
            .binary_search_by(|line| {
                if index < line.text_range.start {
                    Ordering::Greater
                } else if index >= line.text_range.end {
                    Ordering::Less
                } else {
                    Ordering::Equal
                }
            })
            .ok()?;
        Some((line_index, self.get(line_index)?))
    }

    /// Returns the index and `Line` object for the line containing the
    /// given `offset`.
    ///
    /// The offset is specified in the direction orthogonal to line direction.
    /// For horizontal text, this is a vertical or y offset. If the offset is
    /// on a line boundary, it is considered to be contained by the later line.
    pub(crate) fn line_for_offset(&self, offset: f32) -> Option<(usize, Line<'_, B>)> {
        if offset < 0.0 {
            return Some((0, self.get(0)?));
        }
        let maybe_line_index = self.data.lines.binary_search_by(|line| {
            if offset < line.metrics.block_min_coord {
                Ordering::Greater
            } else if offset >= line.metrics.block_max_coord {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        });
        let line_index = match maybe_line_index {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        };
        Some((line_index, self.get(line_index)?))
    }
}

impl<B: Brush> Default for Layout<B> {
    fn default() -> Self {
        Self {
            data: LayoutData::default(),
        }
    }
}
