//! Screen-space flexbox layout and post-upscale 2D vector HUD runtime for Ferrix.
//!
//! `ferrix_ui` solves declarative RON/JSON layout trees with `taffy`, resolves
//! deterministic localization catalogs and accessibility settings, and composites
//! anti-aliased rounded rectangles, borders, focus rings, and clipped containers
//! directly onto the native-resolution display target after spatial or temporal upscaling.

pub mod a11y;
#[cfg(feature = "dev-overlay")]
pub mod dev_overlay;
pub mod l10n;
mod layout;
mod render;
mod tree;
mod widgets;

pub use a11y::{
    A11yRole, A11ySettings, FocusDirection, FocusManager, FocusRingStyle, HighContrastPalette,
    MAX_UI_SCALE, MIN_UI_SCALE, WCAG_AA_LARGE_RATIO, WCAG_AA_NORMAL_RATIO, WCAG_AAA_LARGE_RATIO,
    WCAG_AAA_NORMAL_RATIO, WcagLevel, contrast_ratio, ensure_contrast, meets_wcag,
    relative_luminance,
};
pub use l10n::{
    L10nDiagnostic, L10nError, LocaleId, LocalizationCatalog, MessageEntry, PluralCategory,
    ResolvedText, StringTable,
};
pub use layout::{LayoutEngine, QuadInstance, Rect, SolvedNode};
pub use render::UiRenderer;
pub use tree::{
    Align, Dim, Direction, Edges, Justify, LayoutStyle, PaintStyle, Position, UiError, UiNode,
    UiTree,
};
pub use widgets::{Pointer, UiAction, UiState, Widget};
