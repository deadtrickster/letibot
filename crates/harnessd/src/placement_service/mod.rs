//! The fleet placement service (R743): readers that build a snapshot of doors and hosts, and the
//! box-socket service that answers `placement.start` with the ladder's decision.

pub mod readers;
pub mod service;

pub use service::{Service, socket_path};
