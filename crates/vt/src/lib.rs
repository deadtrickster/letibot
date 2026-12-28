//! A terminal screen, modelled: a full-screen program's bytes, applied to a grid a head reads.
//!
//! ```text
//!     read bytes from the program ──▶ Screen::feed ──▶ rows()/line() ──▶ a frame
//! ```
//!
//! Deliberately self-contained: `Screen::feed` takes bytes and `Screen::rows` gives cells back,
//! with no file descriptor, thread, clock or session - every test is a `feed` and an assertion.

pub mod attr;
pub mod parser;
pub mod screen;
pub mod width;

pub use attr::{Attr, Hue, apply_sgr};
pub use parser::{Csi, Event, MAX_PARAMS, Parser};
pub use screen::{Cell, HISTORY_ROWS, MouseMode, MouseTracking, Screen};
pub use width::char_width;
