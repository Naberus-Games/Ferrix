//! Screen-space flexbox layout and post-upscale 2D vector HUD runtime for Ferrix.
//!
//! `ferrix_ui` solves declarative RON/JSON layout trees with `taffy` and composites
//! anti-aliased rounded rectangles, borders, and clipped containers directly onto
//! the native-resolution display target after spatial or temporal upscaling.

mod layout;
mod render;
mod tree;

pub use layout::{LayoutEngine, QuadInstance, Rect, SolvedNode};
pub use render::UiRenderer;
pub use tree::{
    Align, Dim, Direction, Edges, Justify, LayoutStyle, PaintStyle, Position, UiError, UiNode,
    UiTree,
};
mod widgets;
pub use widgets::{Pointer, UiAction, UiState, Widget};
