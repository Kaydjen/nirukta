//! Popup user interface: the Slint scene (software renderer), its content
//! model, the smoked-glass pipeline and the reveal geometry. Platform-neutral:
//! a host owns the window, takes the screen snapshot and pushes the pixels.

pub mod content;
pub mod geometry;
pub mod glass;
mod scene;
pub mod settings;

pub use content::{BlockSpec, Content, ErrorView, FollowTurn, View, error_view, language_name};
pub use geometry::{Dwell, Edge, Form, Frame, GROUPS, Group, Rf, Slide};
pub use glass::{Shape, build_glass, compose, union};
pub use scene::{MenuEntry, Px, Scene, SceneEvent, SceneKey, SlotView};
