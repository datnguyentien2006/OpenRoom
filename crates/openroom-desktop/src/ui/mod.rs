//! The desktop client's shared UI building blocks.
//!
//! Today that is the embedded vector icon set ([`icons`]): every icon the
//! screens draw is compiled into the binary, so a control costs no file-system
//! lookup at runtime. Further shared pieces (composites, small widgets) land
//! here as the screens adopt them.

pub mod icons;
pub mod mercury;
