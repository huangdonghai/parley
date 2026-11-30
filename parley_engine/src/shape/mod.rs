// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Text shaping utilities.

pub(crate) mod atom;
mod cache;
mod cluster;
mod data;
mod orientation;
pub(crate) mod vertical_metrics;
pub(crate) mod shaped_text;
pub(crate) mod shaper;

pub use cluster::{Char, CharCluster, Coverage, SourceRange, Whitespace};
pub use data::{
    AutoSpaceClass, Character, CharacterFlags, HangingPunctuationClass, ShapedCluster,
    SpacingTrimClass,
};
pub use orientation::VerticalOrientationClassifier;
pub use shaped_text::{AutoSpaceStyle, SpacingTrimOverrides};

pub(crate) use data::ShapedClusterFlags;
