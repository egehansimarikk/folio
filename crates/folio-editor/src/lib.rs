#![forbid(unsafe_code)]

pub mod attachments;
pub mod controller;
pub mod layout;
pub mod renderer;
pub mod table;
pub mod theme;

pub use attachments::{AttachmentHit, AttachmentPreviewPixels, AttachmentRenderData};
pub use controller::{
    EditorKey, EditorOutcome, KeyModifiers, RichEditor, ScrollMetrics,
};
pub use layout::{CaretRect, DocumentLayout, RectF};
pub use renderer::RenderedFrame;
pub use theme::{BlockMetrics, EditorPalette};
