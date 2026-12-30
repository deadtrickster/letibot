//! Coordinators peering across a LAN, the way Erlang nodes do: one cookie of the operator's, a link
//! that proves it knows the cookie without sending it, and a tick that says a peer is still there.
//! Nothing opens without a cookie file; what crosses is the handshake, the tick, seats and chat.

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
