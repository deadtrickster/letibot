//! A terminal screen, modelled: the bytes a full-screen program writes, applied to a grid a head
//! can read. Deliberately self-contained: no file descriptor, thread, clock or session, so every
//! test is a `feed` and an assertion; a cell carries the terminal's vocabulary only.
//!
//! ```text
//!     read bytes from the program ──▶ Screen::feed ──▶ rows()/line() ──▶ a frame
//! ```

pub mod attr;
pub mod parser;
pub mod screen;
pub mod width;

pub use attr::{Attr, Hue, apply_sgr};
pub use parser::{Csi, Event, MAX_PARAMS, Parser};
pub use screen::{Cell, HISTORY_ROWS, MouseMode, MouseTracking, Screen};
pub use width::char_width;
