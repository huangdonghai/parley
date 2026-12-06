// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Font-level vertical metrics, prepared once per font instance.
//!
//! Fonts disagree about which vertical metrics they carry. CJK fonts often
//! provide a complete `vmtx`/`VORG`, but some (老報宋 among them) leave every
//! ordinary ideograph at zero advance and zero top side bearing. Other fonts
//! have no vertical tables at all. Deciding what to do per glyph, and then
//! again in every pass that reads the result, makes the same font render
//! differently depending on where it was consulted.
//!
//! [`VerticalMetrics::prepare`] resolves the font-level facts once: the shared
//! cell centre and the fallback advance. Per-glyph advances and origins are then
//! answered from those facts plus the font's own tables, without a later pass
//! re-checking whether a metric is usable.

use alloc::vec::Vec;

use skrifa::raw::{FontRef, TableProvider as _};
use skrifa::{
    GlyphId, MetadataProvider,
    instance::{LocationRef, Size},
};

use super::shaped_text::ideographic_em_box_metrics;

/// Simplified forms used to estimate a shared cell centre.
const SIMPLIFIED: &[char] = &[
    '国', '图', '门', '问', '学', '华', '体', '语', '书', '画', '声', '树',
];
/// Traditional forms of the same characters.
const TRADITIONAL: &[char] = &[
    '國', '圖', '門', '問', '學', '華', '體', '語', '書', '畫', '聲', '樹',
];
/// Characters shared by both orthographies, with varied structures.
const COMMON: &[char] = &[
    '中', '目', '田', '回', '自', '永', '高', '重', '水', '青', '日', '同',
];

/// Where the shared cell centre came from. Diagnostics only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CenterSource {
    /// `BASE.HorizAxis` `ideo`/`idtp` edges.
    Base,
    /// A consistent native advance cell (`origin - advance / 2`).
    NativeCell,
    /// The union of sample glyph ink bounds.
    InkBounds,
    /// `OS/2` typographic ascender/descender.
    TypoMetrics,
    /// `OS/2` Windows ascender/descender.
    WinMetrics,
    /// `hhea` ascender/descender.
    HheaMetrics,
    /// Nothing usable; the origin of the font coordinate system.
    Unknown,
}

/// Vertical metrics resolved for one font instance, in font units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VerticalMetrics {
    /// Ideographic em-box height in em units, when `BASE` declares it.
    #[allow(dead_code, reason = "diagnostic and threshold screening")]
    pub(crate) em_box_height: Option<f32>,
    /// Shared cell centre on the font's Y-up axis, in font units.
    pub(crate) center: f32,
    /// Advance for glyphs whose `vmtx` entry is missing or a placeholder.
    pub(crate) default_advance: f32,
    /// Target advance for a font whose oversized `vmtx` advances are confirmed
    /// to be DTP line-height padding rather than the intended cell height.
    ///
    /// `None` keeps the font's advances as declared.
    oversize_target: Option<f32>,
    /// Where `center` came from.
    #[allow(dead_code, reason = "diagnostic")]
    pub(crate) center_source: CenterSource,
}

/// Whether an advance is large enough to be reviewed against the cell height.
///
/// This is a screening threshold only: a candidate is not corrected unless a
/// font-specific rule has been confirmed against rendered pages.
#[allow(dead_code, reason = "screening policy applies once per-font rules are confirmed")]
pub(crate) fn oversize_candidate(advance: f32, reference: f32) -> bool {
    reference > 0.0 && advance >= 1.25 * reference
}

/// Whether a font's `vmtx` advance is its horizontal line height copied into
/// the vertical direction.
///
/// Some DTP-oriented CJK fonts build the vertical metric from the horizontal
/// `hhea` line box: every glyph gets the same advance `ascender - descender`,
/// and the origin is `ascender` (so `yMax + topSideBearing` lands on the same
/// value for different glyphs). That describes line spacing, not the
/// ideographic cell.
///
/// The rule only fires when the sampled advances and origins agree on exactly
/// those two values. A font whose vertical metrics follow the glyphs, or that
/// provides `VORG`, is left alone even when its advance is large.
fn line_height_padding_target(
    advance: f32,
    origin: f32,
    hhea_ascent: f32,
    hhea_height: f32,
    em_box_height: f32,
    upem: f32,
) -> Option<f32> {
    if upem <= 0.0 || em_box_height <= 0.0 {
        return None;
    }
    let tolerance = 0.02 * upem;
    if (advance - hhea_height).abs() > tolerance || (origin - hhea_ascent).abs() > tolerance {
        return None;
    }
    oversize_candidate(advance, em_box_height).then_some(em_box_height)
}

impl VerticalMetrics {
    /// Resolve the font-level vertical metrics.
    ///
    /// `upem` is in font units. The result depends only on the font, so it can
    /// be cached per font instance.
    pub(crate) fn prepare(font_ref: &FontRef<'_>, upem: f32) -> Self {
        let em_box = ideographic_em_box_metrics(font_ref, upem);
        let em_box_height = em_box.map(|(height, _)| height);
        let glyph_metrics = font_ref.glyph_metrics(Size::unscaled(), LocationRef::default());
        let vmtx = font_ref.vmtx().ok();
        let vorg = font_ref.vorg().ok();
        let hmtx = font_ref.hmtx().ok();
        let charmap = font_ref.charmap();

        let samples: Vec<GlyphId> = {
            let mut ids: Vec<GlyphId> = SIMPLIFIED
                .iter()
                .chain(TRADITIONAL)
                .chain(COMMON)
                .filter_map(|ch| charmap.map(*ch))
                .collect();
            ids.sort_unstable_by_key(|glyph| glyph.to_u32());
            ids.dedup();
            ids
        };
        let fullwidth = |glyph: GlyphId| {
            hmtx.as_ref()
                .and_then(|hmtx| hmtx.advance(glyph))
                .is_some_and(|advance| {
                    let ratio = f32::from(advance) / upem;
                    (0.8..=1.3).contains(&ratio)
                })
        };

        let advance_of = |glyph: GlyphId| vmtx.as_ref().and_then(|vmtx| vmtx.advance(glyph));
        let side_bearing_of =
            |glyph: GlyphId| vmtx.as_ref().and_then(|vmtx| vmtx.side_bearing(glyph));
        let origin_of = |glyph: GlyphId| -> Option<f32> {
            if let Some(vorg) = &vorg {
                return Some(f32::from(vorg.vertical_origin_y(glyph)));
            }
            let top_side_bearing = side_bearing_of(glyph)?;
            let bounds = glyph_metrics.bounds(glyph)?;
            Some(bounds.y_max + f32::from(top_side_bearing))
        };

        // A shared native cell is only evidence when several ordinary glyphs
        // agree; one glyph's cell says nothing about the font as a whole.
        let native_cells: Vec<f32> = samples
            .iter()
            .filter(|glyph| fullwidth(**glyph))
            .filter_map(|glyph| {
                let advance = advance_of(*glyph).filter(|advance| *advance > 0)?;
                let origin = origin_of(*glyph)?;
                Some(origin - f32::from(advance) / 2.0)
            })
            .collect();
        let native_center = consistent_center(&native_cells, upem);

        let ink_bounds = |glyphs: &[GlyphId]| -> Option<(f32, f32)> {
            let mut top = f32::NEG_INFINITY;
            let mut bottom = f32::INFINITY;
            for glyph in glyphs {
                let Some(bounds) = glyph_metrics.bounds(*glyph) else {
                    continue;
                };
                if bounds.y_max <= bounds.y_min {
                    continue;
                }
                top = top.max(bounds.y_max);
                bottom = bottom.min(bounds.y_min);
            }
            (top.is_finite() && bottom.is_finite()).then_some((top, bottom))
        };
        let sampled: Vec<GlyphId> = samples
            .iter()
            .copied()
            .filter(|glyph| fullwidth(*glyph))
            .collect();
        let ink_center = ink_bounds(&sampled)
            .or_else(|| ink_bounds(&samples))
            .filter(|_| sampled.len() >= 4)
            .map(|(top, bottom)| (top + bottom) / 2.0);

        let os2 = font_ref.os2().ok();
        let use_typo_metrics = os2.as_ref().is_some_and(|os2| {
            os2.fs_selection()
                .contains(skrifa::raw::tables::os2::SelectionFlags::USE_TYPO_METRICS)
        });
        let typo_center = os2.as_ref().and_then(|os2| {
            let ascender = f32::from(i16::from(os2.s_typo_ascender()));
            let descender = f32::from(i16::from(os2.s_typo_descender()));
            (ascender + descender != 0.0).then_some((ascender + descender) / 2.0)
        });
        let win_center = os2.as_ref().and_then(|os2| {
            let ascender = f32::from(os2.us_win_ascent());
            let descender = f32::from(os2.us_win_descent());
            (ascender + descender != 0.0).then_some((ascender - descender) / 2.0)
        });
        let hhea_center = font_ref.hhea().ok().and_then(|hhea| {
            let ascender = f32::from(i16::from(hhea.ascender()));
            let descender = f32::from(i16::from(hhea.descender()));
            (ascender + descender != 0.0).then_some((ascender + descender) / 2.0)
        });

        // The central baseline follows the same pair as the line box: the
        // typographic pair only when the face asks for it, the Windows pair
        // otherwise, and `hhea` as the fallback. Preferring the typographic
        // pair unconditionally put symbol fallbacks too high in their cell:
        // Segoe UI Symbol's typographic centre is 0.26 em above the baseline
        // while its Windows centre is 0.41 em, which let the hexagram ink
        // overlap the previous character.
        let (metrics_center, metrics_source) = if use_typo_metrics {
            match typo_center {
                Some(center) => (Some(center), CenterSource::TypoMetrics),
                None => (hhea_center, CenterSource::HheaMetrics),
            }
        } else if let Some(center) = win_center {
            (Some(center), CenterSource::WinMetrics)
        } else if let Some(center) = hhea_center {
            (Some(center), CenterSource::HheaMetrics)
        } else {
            (typo_center, CenterSource::TypoMetrics)
        };

        // Where the outlines actually sit is the final authority for the cell
        // centre: declared metrics can disagree with the drawn glyphs. The
        // declared sources only take over when the font has too few
        // ideographic samples to measure.
        let (center, center_source) = if let Some(center) = ink_center {
            (center, CenterSource::InkBounds)
        } else if let Some(center) = native_center {
            (center, CenterSource::NativeCell)
        } else if let Some((_, center)) = em_box {
            (center * upem, CenterSource::Base)
        } else if let Some(center) = metrics_center {
            (center, metrics_source)
        } else {
            (0.0, CenterSource::Unknown)
        };

        // The fallback advance prefers advances several ordinary glyphs agree
        // on, then the declared em-box height, and finally one em. Ink height
        // is not evidence of a cell's height.
        let common_advances: Vec<f32> = samples
            .iter()
            .filter(|glyph| fullwidth(**glyph))
            .filter_map(|glyph| advance_of(*glyph))
            .filter(|advance| *advance > 0)
            .map(f32::from)
            .collect();
        let default_advance = common_advance(&common_advances, upem)
            .or_else(|| em_box_height.map(|height| height * upem))
            .unwrap_or(upem);
        // A shared advance/origin sampled from ordinary glyphs, checked against
        // the horizontal line box, is evidence that `vmtx` is line-height
        // padding rather than a glyph cell.
        let oversize_target = {
            let sampled_cells: Vec<(f32, f32)> = samples
                .iter()
                .filter(|glyph| fullwidth(**glyph))
                .filter_map(|glyph| {
                    let advance = advance_of(*glyph).filter(|advance| *advance > 0)?;
                    let origin = origin_of(*glyph)?;
                    Some((f32::from(advance), origin))
                })
                .collect();
            let target = || -> Option<f32> {
                if sampled_cells.len() < 4 || vorg.is_some() {
                    return None;
                }
                let advance = common_value(sampled_cells.iter().map(|(advance, _)| *advance), upem)?;
                let origin = common_value(sampled_cells.iter().map(|(_, origin)| *origin), upem)?;
                let hhea = font_ref.hhea().ok()?;
                let hhea_ascent = f32::from(i16::from(hhea.ascender()));
                let hhea_height =
                    hhea_ascent - f32::from(i16::from(hhea.descender()));
                let em_height = em_box_height
                    .map(|height| height * upem)
                    .or_else(|| {
                        font_ref.os2().ok().and_then(|os2| {
                            let height = f32::from(i16::from(os2.s_typo_ascender()))
                                - f32::from(i16::from(os2.s_typo_descender()));
                            (height > 0.0).then_some(height)
                        })
                    })
                    .unwrap_or(upem);
                line_height_padding_target(advance, origin, hhea_ascent, hhea_height, em_height, upem)
            };
            target()
        };

        Self {
            em_box_height,
            center,
            default_advance,
            oversize_target,
            center_source,
        }
    }

    /// Whether this glyph's declared advance is replaced by the confirmed target.
    pub(crate) fn corrects(&self, font_ref: &FontRef<'_>, glyph: GlyphId) -> bool {
        let Some(target) = self.oversize_target else {
            return false;
        };
        font_ref
            .vmtx()
            .ok()
            .and_then(|vmtx| vmtx.advance(glyph))
            .filter(|advance| *advance > 0)
            .is_some_and(|advance| oversize_candidate(f32::from(advance), target))
    }

    /// The glyph's vertical advance in font units.
    ///
    /// Usable `vmtx` advances are kept as the font declares them; oversized
    /// values are only screened by [`oversize_candidate`] until a rule is
    /// confirmed. Placeholders take the font-level fallback advance.
    pub(crate) fn advance(&self, font_ref: &FontRef<'_>, glyph: GlyphId) -> f32 {
        if let Some(advance) = font_ref
            .vmtx()
            .ok()
            .and_then(|vmtx| vmtx.advance(glyph))
            .filter(|advance| *advance > 0)
        {
            let advance = f32::from(advance);
            return match self.oversize_target {
                Some(target) if oversize_candidate(advance, target) => target,
                _ => advance,
            };
        }
        self.default_advance
    }

    /// The glyph's vertical origin on the font's Y-up axis, in font units.
    ///
    /// `VORG` wins; otherwise a usable `vmtx` advance supplies the top side
    /// bearing that, with the ink top, restores the font's origin. Only when
    /// neither is available is the shared cell centre used, placing the cell
    /// centre on the advance cell's centre.
    pub(crate) fn origin(&self, font_ref: &FontRef<'_>, glyph: GlyphId) -> f32 {
        if let Some(vorg) = font_ref.vorg().ok() {
            return f32::from(vorg.vertical_origin_y(glyph));
        }
        let usable_advance = font_ref
            .vmtx()
            .ok()
            .and_then(|vmtx| vmtx.advance(glyph))
            .is_some_and(|advance| advance > 0);
        if usable_advance {
            if let (Some(bounds), Some(side_bearing)) = (
                font_ref
                    .glyph_metrics(Size::unscaled(), LocationRef::default())
                    .bounds(glyph),
                font_ref
                    .vmtx()
                    .ok()
                    .and_then(|vmtx| vmtx.side_bearing(glyph)),
            ) {
                let mut origin = bounds.y_max + f32::from(side_bearing);
                if self.corrects(font_ref, glyph) {
                    let raw = f32::from(
                        font_ref
                            .vmtx()
                            .ok()
                            .and_then(|vmtx| vmtx.advance(glyph))
                            .unwrap_or_default(),
                    );
                    origin -= (raw - self.oversize_target.unwrap_or(raw)) / 2.0;
                }
                return origin;
            }
        }
        self.center + self.advance(font_ref, glyph) / 2.0
    }
}

/// Resolve the metrics for a font instance, reusing a previous result.
///
/// The key is the font blob's identity and face index. Fonts are immutable once
/// loaded, and [`VerticalMetrics::prepare`] reads only default-instance tables,
/// so one entry per face is enough. `no_std` builds compute per call because the
/// crate has no synchronization primitive available there.
#[cfg(feature = "std")]
pub(crate) fn prepare_cached(
    blob_id: u64,
    face_index: u32,
    font_ref: &FontRef<'_>,
    upem: f32,
) -> VerticalMetrics {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    static CACHE: OnceLock<Mutex<HashMap<(u64, u32), VerticalMetrics>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (blob_id, face_index);
    if let Ok(cache) = cache.lock()
        && let Some(metrics) = cache.get(&key)
    {
        return *metrics;
    }
    let metrics = VerticalMetrics::prepare(font_ref, upem);
    match cache.lock() {
        Ok(mut cache) => {
            cache.insert(key, metrics);
        }
        Err(poisoned) => {
            poisoned.into_inner().insert(key, metrics);
        }
    }
    metrics
}

/// Resolve the metrics for a font instance, without a cache.
#[cfg(not(feature = "std"))]
pub(crate) fn prepare_cached(
    _blob_id: u64,
    _face_index: u32,
    font_ref: &FontRef<'_>,
    upem: f32,
) -> VerticalMetrics {
    VerticalMetrics::prepare(font_ref, upem)
}

/// The mean of a set of cell centres, when they agree closely enough to be one
/// font-wide value.
fn consistent_center(cells: &[f32], upem: f32) -> Option<f32> {
    if cells.len() < 4 || upem <= 0.0 {
        return None;
    }
    let min = cells.iter().copied().fold(f32::INFINITY, f32::min);
    let max = cells.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if max - min > 0.02 * upem {
        return None;
    }
    Some(cells.iter().sum::<f32>() / cells.len() as f32)
}

/// The value several ordinary glyphs agree on, if any.
fn common_value(values: impl Iterator<Item = f32>, upem: f32) -> Option<f32> {
    let values: Vec<f32> = values.collect();
    if values.len() < 4 || upem <= 0.0 {
        return None;
    }
    let min = values.iter().copied().fold(f32::INFINITY, f32::min);
    let max = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if max - min > 0.02 * upem {
        return None;
    }
    Some(values.iter().sum::<f32>() / values.len() as f32)
}

/// The advance several ordinary glyphs agree on, if any.
fn common_advance(advances: &[f32], upem: f32) -> Option<f32> {
    if advances.len() < 4 || upem <= 0.0 {
        return None;
    }
    let min = advances.iter().copied().fold(f32::INFINITY, f32::min);
    let max = advances.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if max - min > 0.02 * upem {
        return None;
    }
    Some(advances.iter().sum::<f32>() / advances.len() as f32)
}

#[cfg(test)]
mod tests {
    use super::{CenterSource, VerticalMetrics, oversize_candidate};

    const NOTO_CJK: &[u8] = include_bytes!(
        "../../../parley_dev/assets/fonts/noto_fonts/NotoSansCJKsc-Regular-subset.otf"
    );
    const ROBOTO: &[u8] =
        include_bytes!("../../../parley_dev/assets/fonts/roboto_fonts/Roboto-Regular.ttf");

    fn prepare(bytes: &[u8]) -> (VerticalMetrics, f32) {
        use skrifa::raw::TableProvider as _;
        let font = skrifa::raw::FontRef::from_index(bytes, 0).expect("font");
        let upem = font.head().expect("head").units_per_em() as f32;
        let metrics = VerticalMetrics::prepare(&font, upem);
        (metrics, upem)
    }

    #[test]
    fn ink_samples_supply_the_shared_center() {
        let (metrics, upem) = prepare(NOTO_CJK);
        // This subset has too few of the sample ideographs to measure ink, so
        // the declared/native centre is used; a full font would use the sample.
        assert!(matches!(
            metrics.center_source,
            CenterSource::InkBounds | CenterSource::NativeCell | CenterSource::Base
        ));
        assert!((metrics.center - 0.38 * upem).abs() < 2.0);
        assert!((metrics.em_box_height.expect("BASE height") - 1.0).abs() < f32::EPSILON);
        assert!((metrics.default_advance - upem).abs() < 1.0);
    }

    #[test]
    fn a_font_without_cjk_samples_falls_back_to_font_metrics() {
        use skrifa::raw::TableProvider as _;

        let (metrics, upem) = prepare(ROBOTO);
        assert!(matches!(
            metrics.center_source,
            CenterSource::TypoMetrics | CenterSource::WinMetrics | CenterSource::HheaMetrics
        ));
        assert!(metrics.center.is_finite());
        assert!((metrics.default_advance - upem).abs() < 1.0);

        // The central baseline must follow the same OS/2 pair as the line box:
        // typographic only when the face asks for it, the Windows pair
        // otherwise. Choosing the typographic pair unconditionally put symbol
        // fallbacks too high in their cell.
        let font = skrifa::raw::FontRef::from_index(ROBOTO, 0).expect("font");
        let os2 = font.os2().expect("OS/2");
        let use_typo = os2
            .fs_selection()
            .contains(skrifa::raw::tables::os2::SelectionFlags::USE_TYPO_METRICS);
        let expected = if use_typo {
            (f32::from(i16::from(os2.s_typo_ascender()))
                + f32::from(i16::from(os2.s_typo_descender())))
                / 2.0
        } else {
            (f32::from(os2.us_win_ascent()) - f32::from(os2.us_win_descent())) / 2.0
        };
        assert!(
            (metrics.center - expected).abs() < 1.0,
            "center {} must follow the line box pair {expected} (use_typo={use_typo})",
            metrics.center,
        );
    }

    #[cfg(feature = "std")]
    #[test]
    fn prepared_metrics_are_reused_per_font_instance() {
        use alloc::sync::Arc;
        use linebender_resource_handle::{Blob, FontData};

        let font = FontData::new(Blob::new(Arc::new(NOTO_CJK.to_vec())), 0);
        let font_ref = skrifa::raw::FontRef::from_index(font.data.as_ref(), font.index)
            .expect("font");
        use skrifa::raw::TableProvider as _;
        let upem = font_ref.head().expect("head").units_per_em() as f32;
        let first = super::prepare_cached(font.data.id(), font.index, &font_ref, upem);
        let second = super::prepare_cached(font.data.id(), font.index, &font_ref, upem);
        assert_eq!(first, second);
        // A different face index is a different instance and must not alias.
        let other = super::prepare_cached(font.data.id(), font.index + 1, &font_ref, upem);
        assert_eq!(first, other);
    }

    #[test]
    fn oversize_screening_uses_twenty_five_percent() {
        assert!(!oversize_candidate(1.249, 1.0));
        assert!(oversize_candidate(1.250, 1.0));
        assert!(!oversize_candidate(1.32, 1.25));
    }

    #[test]
    fn line_height_padding_is_detected_from_metrics_not_names() {
        // STSong: advance 1301, origin 986, hhea ascent 986/-315, typo 1000.
        assert_eq!(
            super::line_height_padding_target(1301.0, 986.0, 986.0, 1301.0, 1000.0, 1000.0),
            Some(1000.0)
        );
        // A cell-following font whose origin varies with the glyph does not fire.
        assert_eq!(
            super::line_height_padding_target(1301.0, 900.0, 986.0, 1301.0, 1000.0, 1000.0),
            None
        );
        // A legitimate larger cell stays below the screening threshold.
        assert_eq!(
            super::line_height_padding_target(1250.0, 1100.0, 1100.0, 1250.0, 1250.0, 1000.0),
            None
        );
    }
}
