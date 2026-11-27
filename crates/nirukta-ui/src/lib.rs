//! Popup user interface: the Slint scene (software renderer), its content
//! model, the smoked-glass pipeline and the reveal geometry. Platform-neutral:
//! a host owns the window, takes the screen snapshot and pushes the pixels.

pub mod content;
pub mod geometry;
pub mod glass;
mod scene;

pub use content::{BlockSpec, Content, ErrorView, View, error_view};
pub use geometry::{Dwell, Frame, GROUPS, Group, Rf, Slide};
pub use glass::{Shape, build_glass, compose, union};
pub use scene::{Px, Scene, SceneEvent};
