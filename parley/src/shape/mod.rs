// Copyright 2021 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Text shaping implementation using `harfrust`for shaping
//! and `icu` for text analysis.

use alloc::string::String;
use alloc::vec::Vec;
use parley_engine::shape::{AutoSpaceStyle, CharCluster, Coverage};
use parley_engine::{
    Analysis, AnalysisDataSources, FontInstance, FontInstanceRef, FontSelection, ShapeOptions,
    Shaper,
};
use smallvec::SmallVec;

use super::layout::Layout;
use super::resolve::{ResolveContext, ResolvedStyle};
use super::style::{Brush, FontFeature, TextOrientation};
use crate::inline_box::LayoutInlineBox;
use crate::util::{nearly_eq, nearly_zero};
use crate::{FontContext, FontData, Spacing};

use fontique::{self, Query, QueryFamily, QueryFont};
use parlance::{GenericFamily, Tag};
use parley_engine::shape::SpacingTrimClass;

/// If these font features are passed to the shaper, optional ligatures are not applied.
///
/// Required ligation such as is common in cursive scripts' fonts is still applied.
///
/// Following [CSS Text 3 § 7.2][css-letter-spacing], pass these features if you are going to apply
/// something like `letter-spacing`. Unfortunately, that specification doesn't say which font
/// features specifically should be disabled. Here, we disable the OpenType features for "common",
/// "discretionary" and "historic" ligatures as given by [CSS Fonts 4 § 6.4][css-fonts-ligatures].
///
/// As of writing, this list matches Gecko. Blink additionally disables contextual alternates
/// (`calt`), but that's perhaps not desirable: disabling contextual alternates potentially makes
/// text render wrong.
///
/// [css-letter-spacing]: https://www.w3.org/TR/css-text-3/#letter-spacing-property
/// [css-fonts-ligatures]: https://www.w3.org/TR/css-fonts-4/#font-variant-ligatures-prop
const OPTIONAL_LIGATURES_OFF: [FontFeature; 4] = [
    FontFeature::new(Tag::new(b"liga"), 0),
    FontFeature::new(Tag::new(b"clig"), 0),
    FontFeature::new(Tag::new(b"dlig"), 0),
    FontFeature::new(Tag::new(b"hlig"), 0),
];

pub(crate) fn shape_text<'a, B: Brush>(
    rcx: &'a ResolveContext,
    fcx: &'a mut FontContext,
    styles: &'a [ResolvedStyle<B>],
    inline_boxes: &[LayoutInlineBox],
    analysis: &Analysis,
    char_style_indices: &[u16],
    scx: &mut Shaper,
    mut text: &str,
    layout: &mut Layout<B>,
    analysis_data_sources: &AnalysisDataSources,
) {
    // If we have both empty text and no inline boxes, shape with a fake space
    // to generate metrics that can be used to size a cursor.
    if text.is_empty() && inline_boxes.is_empty() {
        text = " ";
    }

    // Inline boxes take part in the bidi algorithm as an object replacement character (U+FFFC), so
    // their level is resolved separately from the text runs they sit between. Taking the level of
    // the preceding run instead misplaces boxes at the boundary of an LTR run inside RTL text.
    let box_bidi_levels = if inline_boxes.is_empty() {
        Vec::new()
    } else {
        let base_direction = if analysis.paragraph_level().is_rtl() {
            parley_engine::BaseDirection::Rtl
        } else {
            parley_engine::BaseDirection::Ltr
        };
        let offsets: Vec<usize> = inline_boxes.iter().map(|b| b.inline_box.index).collect();
        parley_engine::object_replacement_levels(text, base_direction, &offsets)
    };

    // Do nothing if there is no text or styles (there should always be a default style)
    if text.is_empty() || styles.is_empty() {
        // Process any remaining inline boxes whose index is greater than the length of the text
        for box_idx in 0..inline_boxes.len() {
            // Push the box to the list of items
            layout
                .data
                .push_inline_box(box_idx, box_bidi_levels[box_idx]);
        }
        return;
    }

    // Upright characters in a vertical layout are shaped top-to-bottom, so they
    // are itemized separately from the characters that keep horizontal shaping.
    // The orientation is constant over a grapheme: only a grapheme start may
    // begin a new run.
    let vertical = layout.data.vertical;
    // `sideways-*` uses the horizontal typographic mode, so `text-orientation`
    // must not turn any run upright there.
    let sideways = layout.data.sideways;
    let upright_chars: Vec<bool> = if vertical {
        let classifier = parley_engine::VerticalOrientationClassifier::new();
        let char_info = analysis.char_info();
        let mut upright = false;
        text.chars()
            .enumerate()
            .map(|(char_index, ch)| {
                if char_info
                    .get(char_index)
                    .is_none_or(|info| info.is_grapheme_start())
                {
                    upright = if sideways {
                        false
                    } else {
                        match char_style_indices
                            .get(char_index)
                            .and_then(|&style_index| styles.get(usize::from(style_index)))
                            .map(|style| style.text_orientation)
                        {
                            Some(TextOrientation::Sideways) => false,
                            Some(TextOrientation::Upright) => true,
                            _ => classifier.is_upright(ch),
                        }
                    };
                }
                upright
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut fq = fcx.collection.query(&mut fcx.source_cache);

    let mut inline_box_iter = inline_boxes.iter().map(|b| &b.inline_box).peekable();

    // Merge font features with letter-spacing ligature suppression.
    //
    // TODO: This allocation is slightly unfortunate (though solvable). It's required currently,
    // because the iterator providing `ShapeOptions` has to provide a borrowed `&'a [FontFeature]`,
    // which cannot be tied to the lifetime of the call to `Iterator::next`. What we'd need is a
    // lending iterator (i.e., we probably just need to let `parley_engine` take some trait
    // providing the items).
    let style_features: &'_ Vec<SmallVec<[FontFeature; 8]>> = &styles
        .iter()
        .map(|style| {
            let style_features = rcx.features(style.font_features).unwrap_or(&[]);
            if !nearly_zero(style.letter_spacing) {
                // Later values override earlier values.
                OPTIONAL_LIGATURES_OFF
                    .into_iter()
                    .chain(style_features.iter().copied())
                    .collect()
            } else {
                style_features.iter().copied().collect()
            }
        })
        .collect();

    // Split when shaping-relevant style properties change and at inline boxes.
    let items = {
        // TODO: we currently walk characters here, but we could instead just walk boundaries of
        // styles and inline boxes.
        let char_count = char_style_indices.len();

        // The first character of the item currently being built.
        let mut item_start_char = 0_usize;

        // Positioned at `item_start_char`, i.e., the first character not yet covered by an item.
        let mut chars = text.char_indices().enumerate().peekable();
        core::iter::from_fn(move || {
            if item_start_char == char_count {
                return None;
            }

            let item_style_index = char_style_indices[item_start_char];
            let item_style = &styles[usize::from(item_style_index)];
            let item_upright = vertical
                && upright_chars
                    .get(item_start_char)
                    .copied()
                    .unwrap_or(false);

            // Items are at least one character long, therefore the item's own first character is
            // never a split point.
            chars.next();

            let char_end = loop {
                let Some(&(char_index, (byte_index, _))) = chars.peek() else {
                    // End of text.
                    break char_count;
                };

                // Split at inlines boxes, so each box falls on a shaping boundary.
                //
                // We loop because there may be multiple boxes at this index.
                let mut split = false;
                if vertical
                    && upright_chars
                        .get(char_index)
                        .copied()
                        .unwrap_or(false)
                        != item_upright
                {
                    break char_index;
                }
                while let Some(inline_box) = inline_box_iter.peek() {
                    if inline_box.index < byte_index {
                        // Inline boxes *before* this index are popped (this occurs if the itemizer
                        // split a run and we were not called, such as at a bidi boundary).
                        inline_box_iter.next();
                    } else if inline_box.index == byte_index {
                        inline_box_iter.next();
                        split = true;
                    } else {
                        break;
                    }
                }

                if split {
                    break char_index;
                }

                let style_index = char_style_indices[char_index];
                if style_index != item_style_index {
                    let style = &styles[usize::from(style_index)];
                    split = !nearly_eq(style.font_size, item_style.font_size)
                        || style.locale != item_style.locale
                        || style.font_variations != item_style.font_variations
                        || style.font_features != item_style.font_features
                        || !nearly_eq(style.letter_spacing, item_style.letter_spacing)
                        || !nearly_eq(style.word_spacing, item_style.word_spacing);
                }

                if split {
                    break char_index;
                }

                chars.next();
            };

            item_start_char = char_end;
            Some(parley_engine::itemize::Item {
                char_end: char_end as u32,
                options: ShapeOptions {
                    language: item_style.locale,
                    font_size: item_style.font_size,
                    features: &style_features[item_style_index as usize],
                    variations: rcx.variations(item_style.font_variations).unwrap_or(&[]),
                    vertical_upright: item_upright,
                },
            })
        })
    };

    let font_selector = FontSelector::new(&mut fq, rcx, styles, analysis_data_sources);

    scx.shape_text(
        text,
        analysis,
        char_style_indices,
        items,
        font_selector,
        &mut layout.data.shaped_text,
    );

    // Resolve language-dependent `text-spacing-trim` classes for ambiguous
    // characters (colon/dot punctuation and quotes), whose classification
    // cannot be decided from the character alone (CSS Text 4 8.5.3).
    {
        let characters = layout.data.shaped_text.characters_mut();
        if characters.len() == char_style_indices.len() {
            for ((char_index, ch), (character, style_index)) in text
                .chars()
                .enumerate()
                .zip(characters.iter_mut().zip(char_style_indices.iter()))
            {
                let _ = char_index;
                let Some(class) =
                    locale_trim_class(ch, styles[usize::from(*style_index)].locale.as_ref())
                else {
                    continue;
                };
                character.flags.set_spacing_trim_class(class);
            }
        }
    }

    // The class of ambiguous dot and colon punctuation also follows from the
    // shaped glyph itself: centred ink means middle-dot punctuation even
    // without a `lang` to consult. That pass runs after the locale one so the
    // font's own design wins wherever the glyph has outline bounds.
    layout
        .data
        .shaped_text
        .resolve_trim_classes(text, layout.data.vertical);

    // `text-autospace` reads one class per typographic unit; classify it once
    // here so line breaking and painting pay only packed-flag reads.
    let auto_space_styles: Vec<AutoSpaceStyle> = styles
        .iter()
        .map(|style| AutoSpaceStyle {
            enabled: matches!(style.text_autospace, crate::TextAutospace::Normal),
            orientation: style.text_orientation,
            combined: style.text_combine_upright,
            hanging: !style.hanging_punctuation.is_none(),
        })
        .collect();
    layout
        .data
        .shaped_text
        .set_text_spacing_classes(text, &auto_space_styles);

    let mut inline_box_iter = inline_boxes
        .iter()
        .map(|b| &b.inline_box)
        .enumerate()
        .peekable();
    for shaped_run_idx in 0..layout.data.shaped_text.runs().len() {
        let shaped_run = &layout.data.shaped_text.runs()[shaped_run_idx];
        let run_text_byte_start = shaped_run.range.byte_range.start;
        let run_style_index = char_style_indices[shaped_run.range.char_range.start];
        let run_style = &styles[usize::from(run_style_index)];
        let spacing_trim_overrides = shaped_run.spacing_trim_overrides;
        let (autospace_horizontal, autospace_vertical) =
            if run_style.text_autospace == crate::TextAutospace::Normal {
                layout
                    .data
                    .shaped_text
                    .ideograph_advance(shaped_run.font_index, shaped_run.font_size)
            } else {
                (0.0, 0.0)
            };

        // Push inline boxes positioned before the start of this item.
        while let Some((box_idx, inline_box)) = inline_box_iter.peek() {
            if inline_box.index <= run_text_byte_start {
                layout
                    .data
                    .push_inline_box(*box_idx, box_bidi_levels[*box_idx]);
                inline_box_iter.next();
            } else {
                break;
            }
        }

        layout.data.process_shaped_run(
            shaped_run_idx,
            // TODO: should we get the *item's* style here?
            //
            // Using the run's style for word and letter spacing is probably correct (and in fact,
            // we probably shouldn't itemize on them; we should just ensure we don't ligate if
            // they're non-zero).
            run_style,
            Spacing::new(
                run_style.word_spacing,
                run_style.letter_spacing,
                run_style.text_spacing_trim,
                run_style.font_size,
            )
            .with_autospace(
                run_style.text_autospace,
                autospace_horizontal * 0.125,
                autospace_vertical * 0.125,
            )
            .with_hanging(run_style.hanging_punctuation)
            .with_width_features(
                spacing_trim_overrides.horizontal,
                spacing_trim_overrides.vertical,
            ),
            char_style_indices,
        );
    }

    // Process any remaining inline boxes whose index is greater than the length of the text.
    for (box_idx, _inline_box) in inline_box_iter {
        layout
            .data
            .push_inline_box(box_idx, box_bidi_levels[box_idx]);
    }
}

/// Language-dependent `text-spacing-trim` class override, if any.
///
/// Returns `None` when the character's default classification applies.
fn locale_trim_class(ch: char, locale: Option<&parlance::Language>) -> Option<SpacingTrimClass> {
    let lang = locale.map(|l| l.language());
    let is_hant = locale.is_some_and(|l| l.language() == "zh" && l.script() == Some("Hant"));
    match ch {
        // Fullwidth colon/semicolon: closing for Simplified Chinese,
        // middle-dot for Traditional Chinese, Korean, and Japanese.
        '\u{FF1A}' | '\u{FF1B}' => Some(if lang == Some("ja") || lang == Some("ko") || is_hant {
            SpacingTrimClass::MiddleDot
        } else {
            SpacingTrimClass::Closing
        }),
        // Fullwidth dot punctuation: closing except for Traditional Chinese.
        '\u{3001}' | '\u{3002}' | '\u{FF0C}' | '\u{FF0E}' => Some(if is_hant {
            SpacingTrimClass::MiddleDot
        } else {
            SpacingTrimClass::Closing
        }),
        _ => None,
    }
}

/// The font to use if a font query doesn't return any font candidates at all.
#[derive(Debug)]
enum LastResortFont {
    Unresolved,
    Resolved(FontInstance),
    Unavailable,
}

struct FontSelector<'a, 'b, B: Brush> {
    query: &'b mut Query<'a>,
    fonts_id: Option<usize>,
    rcx: &'a ResolveContext,
    styles: &'a [ResolvedStyle<B>],
    style_index: u16,
    attrs: fontique::Attributes,

    /// Whether [`Self::query`] yields any font, cached.
    query_yields_font: Option<bool>,

    /// The font to use if [`Self::query`] doesn't return any font.
    last_resort_font: LastResortFont,

    /// The font chosen by the last [`Self::select_font`] call.
    ///
    /// Held here so the returned [`FontSelection`] can borrow from it even when
    /// a text-fallback retry needed to mutate the query between passes.
    chosen_font: Option<QueryFont>,

    analysis_data_sources: &'a AnalysisDataSources,
}

impl<'a, 'b, B: Brush> FontSelector<'a, 'b, B> {
    /// Construct a new `FontSelector`.
    ///
    /// If `query` ends up not returning a font for a query, the `last_resort_font` is returned
    /// instead.
    fn new(
        query: &'b mut Query<'a>,
        rcx: &'a ResolveContext,
        styles: &'a [ResolvedStyle<B>],
        analysis_data_sources: &'a AnalysisDataSources,
    ) -> Self {
        let attrs = fontique::Attributes::default();

        Self {
            query,
            fonts_id: None,
            rcx,
            styles,
            style_index: 0,
            attrs,
            query_yields_font: None,
            last_resort_font: LastResortFont::Unresolved,
            chosen_font: None,

            analysis_data_sources,
        }
    }
}

/// Records `font` as the best candidate when it covers more of `cluster` than
/// the current best.
///
/// Parley chooses one face for a shaping cluster. Treat the face's effective
/// cmap as the intersection of its cmap and `unicode-range`: if any shaping
/// character in the cluster is outside the descriptor, leave the whole cluster
/// to font fallback.
fn consider_font(
    font: &QueryFont,
    cluster: &mut CharCluster,
    analysis_data_sources: &AnalysisDataSources,
    selected: &mut Option<QueryFont>,
    best: &mut Coverage,
) -> fontique::QueryStatus {
    let Some(charmap) = font.charmap() else {
        return fontique::QueryStatus::Continue;
    };
    let range_covers_cluster = cluster.chars().iter().all(|character| {
        !character.contributes_to_shaping || font.matches_unicode_range(character.ch as u32)
    });
    if !range_covers_cluster {
        return fontique::QueryStatus::Continue;
    }
    let coverage = cluster.calculate_coverage(
        |ch| {
            charmap
                .map(ch)
                .map(|glyph| {
                    // Any non-zero value indicates the existence of a glyph.
                    glyph != 0
                })
                .unwrap_or_default()
        },
        analysis_data_sources,
    );
    if coverage > *best {
        *selected = Some(font.clone());
        *best = coverage;
        if coverage.is_complete() {
            return fontique::QueryStatus::Stop;
        }
    } else if selected.is_none() {
        *selected = Some(font.clone());
    }
    fontique::QueryStatus::Continue
}

impl<'a, 'b, B: Brush> parley_engine::FontSelector for FontSelector<'a, 'b, B> {
    fn begin_segment(
        &mut self,
        segment: &parley_engine::itemize::Segment,
        options: &ShapeOptions<'_>,
    ) {
        self.query.set_fallbacks(fontique::FallbackKey::new(
            segment.script,
            options.language.as_ref(),
        ));
        self.query_yields_font = None;
    }

    fn select_font(
        &mut self,
        _segment: &parley_engine::itemize::Segment,
        options: &ShapeOptions<'_>,
        cluster: &mut CharCluster,
    ) -> Option<FontSelection<'_>> {
        let style_index = cluster.style_index();
        let is_emoji = cluster.is_emoji();

        if style_index != self.style_index || is_emoji || self.fonts_id.is_none() {
            self.style_index = style_index;
            let style = &self.styles[style_index as usize];

            let fonts_id = style.font_family.id();
            let fonts = self.rcx.stack(style.font_family).unwrap_or(&[]);
            let fonts = fonts.iter().copied().map(QueryFamily::Id);
            if is_emoji {
                use core::iter::once;
                let emoji_family = QueryFamily::Generic(GenericFamily::Emoji);
                self.query.set_families(fonts.chain(once(emoji_family)));
                self.fonts_id = None;
                self.query_yields_font = None;
            } else if self.fonts_id != Some(fonts_id) {
                self.query.set_families(fonts);
                self.fonts_id = Some(fonts_id);
                self.query_yields_font = None;
            }

            let attrs = fontique::Attributes {
                width: style.font_width,
                weight: style.font_weight,
                style: style.font_style,
            };
            if self.attrs != attrs {
                self.query.set_attributes(attrs);
                self.attrs = attrs;
                self.query_yields_font = None;
            }
        }

        // Fall back to the last-resort font if the query doesn't yield a font (with a charmap) at
        // all. This is checked before the actual query below due to lifetime issues. While this is
        // not *too* expensive, once the new borrow checker (Polonius) is stable, we could remove
        // this check and do the last-resort scan after the failed query:
        // <https://blog.rust-lang.org/2026/08/04/enabling-polonius-alpha-on-nightly/>.
        let query = &mut *self.query;
        let query_yields_font = *self.query_yields_font.get_or_insert_with(|| {
            let mut yields_font = false;
            query.matches_with(|font| {
                if font.charmap().is_some() {
                    yields_font = true;
                    fontique::QueryStatus::Stop
                } else {
                    fontique::QueryStatus::Continue
                }
            });
            yields_font
        });
        if !query_yields_font {
            if matches!(self.last_resort_font, LastResortFont::Unresolved) {
                if let Some(font) = any_font(self.query) {
                    self.last_resort_font = LastResortFont::Resolved(FontInstance {
                        font: FontData {
                            data: font.blob,
                            index: font.index,
                        },
                        synthesis: font.synthesis,
                    });
                } else {
                    self.last_resort_font = LastResortFont::Unavailable;
                }

                self.fonts_id = None;
            }

            return match &self.last_resort_font {
                LastResortFont::Resolved(font) => Some(font.as_ref().into()),
                LastResortFont::Unresolved | LastResortFont::Unavailable => None,
            };
        }

        let mut selected_font = None;
        let mut best_coverage = Coverage::NONE;

        self.query.matches_with(|font| {
            consider_font(
                font,
                cluster,
                self.analysis_data_sources,
                &mut selected_font,
                &mut best_coverage,
            )
        });

        // Script-based fallback cannot name a font for characters in the Common
        // script: a symbol like the Yijing hexagram U+4DC2 gets a Han fallback
        // that does not contain it, and the cluster shapes to .notdef. When no
        // candidate covers the cluster, ask the platform backend about the
        // actual characters and retry with the family it names.
        if !best_coverage.is_complete() {
            let mut text = String::new();
            for character in cluster.chars() {
                if character.contributes_to_shaping {
                    text.push(character.ch);
                }
            }
            if !text.is_empty() {
                self.query
                    .append_fallback_families_for_text(&text, options.language.as_ref());
                self.query.matches_with(|font| {
                    consider_font(
                        font,
                        cluster,
                        self.analysis_data_sources,
                        &mut selected_font,
                        &mut best_coverage,
                    )
                });
            }
        }

        self.chosen_font = selected_font;
        self.chosen_font.as_ref().map(|font| FontSelection {
            font: FontInstanceRef {
                data: &font.blob,
                index: font.index,
                synthesis: &font.synthesis,
            },
            face_features: font.font_features(),
        })
    }
}

/// Just query for any generic family's font from the font collection.
///
/// This sets generic families on `query`, so callers need to make sure to set families back again.
/// This returns `None` if it doesn't find any fonts, but note this only checks generic families.
///
/// This can be used to have a font at hand for shaping, in case more sophisticated font querying
/// returns no fonts.
fn any_font(query: &mut Query<'_>) -> Option<QueryFont> {
    let mut found = None;

    // Try the system's generic text families.
    //
    // At this point, the font itself doesn't really matter: we mostly just need any font to work
    // with. This has a cost, as it extends our query's candidate font families with all the generic
    // families registered on the system. A better future may be to allow users to register some
    // last resort in `fontique`, or pass it directly to `parley`.
    query.set_families([
        QueryFamily::Generic(GenericFamily::SansSerif),
        QueryFamily::Generic(GenericFamily::Serif),
        QueryFamily::Generic(GenericFamily::Monospace),
    ]);
    query.matches_with(
        #[inline]
        |font: &QueryFont| {
            found = Some(font.clone());
            fontique::QueryStatus::Stop
        },
    );

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_features_override_only_their_axis() {
        let enabled = |tag| FontFeature::new(tag, 1);
        let vhal = [enabled(Tag::new(b"vhal"))];
        let halt = [enabled(Tag::new(b"halt"))];
        let vhal_overrides = parley_engine::shape::SpacingTrimOverrides::from_features(&vhal);
        let halt_overrides = parley_engine::shape::SpacingTrimOverrides::from_features(&halt);
        assert!(!vhal_overrides.horizontal);
        assert!(vhal_overrides.vertical);
        assert!(halt_overrides.horizontal);
        assert!(!halt_overrides.vertical);
        assert!(
            !parley_engine::shape::SpacingTrimOverrides::from_features(&[FontFeature::new(
                Tag::new(b"vhal"),
                0
            ),])
            .vertical
        );
    }
}
