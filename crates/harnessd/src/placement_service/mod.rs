//! The fleet placement service (R743): readers that build a snapshot of doors and hosts, and the
//! box-socket service that answers `placement.start` with the ladder's decision.

pub mod brain;
pub mod journal;
pub mod readers;
pub mod relay;
pub mod service;
pub mod watch;

pub use service::{Inner, LogTell, Service, Tell, socket_path};
