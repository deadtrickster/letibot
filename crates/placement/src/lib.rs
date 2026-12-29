//! Where a session starts: a brief's needs, read against one snapshot of the fleet, give
//! a door and a place by an ordered ladder of pure rules.

pub mod ladder;
pub mod needs;
pub mod queue;
pub mod snapshot;
pub mod time;
pub mod wire;

pub use ladder::{
    Candidate, DecidedBy, Decision, Placed, Request, Rule, Seat, SeatDefault, Sticky, decide, pick,
};
pub use needs::{Builds, HostNeeds, Needs, Priority};
pub use queue::{Event, Hold, HoldKind, HoldState, Offer, Queue};
pub use snapshot::{Door, Files, HostState, Probe, Seats, Snapshot};

#[cfg(test)]
mod tests;
