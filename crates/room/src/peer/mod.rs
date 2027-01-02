//! Coordinators peering across a LAN, the way Erlang nodes do: a cookie, a link that proves it
//! knows the cookie without sending it, and a tick that says a peer is there. Nothing opens without
//! a cookie file, so a box without one has no peer object and `crate::server` needs no switch.
//!
//! What crosses a link is deliberate and small: the handshake ([`handshake`]), the tick and the
//! seats a box holds ([`mesh`]), and chat messages addressed to a seat on the far side. What does
//! not cross is anything a box could derive: a message's `seq`, a room's ring, a nick.

pub mod announce;
pub mod beacon;
pub mod cookie;
pub mod frame;
pub mod handshake;
pub mod mesh;
pub mod profile;
mod run;

pub use cookie::{Cookie, CookieError};
pub use frame::{BLOB_CHUNK, BlobChunk, ConsentRow, MarkRow, PEER_PROTOCOL, PeerFrame};
pub use mesh::{Link, Mesh, PeerEvent, Tick};
pub use profile::{Introductions, PeerFacts, ProjectProfile, RepoIdentity, SeatProfile};
pub use run::{
    BlobSink, LinkWriter, Peer, PeerConfig, STOPPING, SeatsSink, fd_words, raise_fd_limit,
};

/// The default group, port and tick, for a caller that wants to say what it changed.
pub use announce::{BEACON, GROUP, PORT as GROUP_PORT};
