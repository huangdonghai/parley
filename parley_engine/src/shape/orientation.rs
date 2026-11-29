// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! UAX #50 classification for `text-orientation: mixed`.

use icu_properties::{CodePointMapDataBorrowed, props::VerticalOrientation};

/// Classifies characters as upright or rotated in vertical `mixed` text.
///
/// The data is loaded once and reused for every character of an itemization
/// pass, because the classifier is consulted per character.
#[derive(Debug)]
pub struct VerticalOrientationClassifier {
    map: CodePointMapDataBorrowed<'static, VerticalOrientation>,
}

impl VerticalOrientationClassifier {
    /// Load the Unicode vertical-orientation property.
    pub fn new() -> Self {
        Self {
            map: icu_properties::CodePointMapData::new(),
        }
    }

    /// Whether `ch` is set upright rather than rotated (UAX #50 `U`/`Tu` versus `R`).
    pub fn is_upright(&self, ch: char) -> bool {
        self.map.get(ch) != VerticalOrientation::Rotated
    }
}

impl Default for VerticalOrientationClassifier {
    fn default() -> Self {
        Self::new()
    }
}
