//! The room: one project's agents, one queue per tag, and a claim that is a lease with a beat.
//! A tag is a lock, not a list of claimable items. The state machine reads no clock and opens no socket.

pub mod agent;
pub mod blob;
pub mod budget;
pub mod chat;
pub mod claim;
pub mod client;
pub mod id;
pub mod item;
pub mod lease;
pub mod own;
pub mod peer;
pub mod restart;
pub mod room;
pub mod scope;
pub mod seat;
pub mod server;
pub mod signal;
pub mod store;
pub mod tree;
pub mod watch;
pub mod wire;

pub use agent::{AgentLedger, TagAgent};
pub use blob::Blobs;
pub use chat::{
    ASK_SETTLED_KEEP_MS, AskState, AskView, Attachment, Attention, Chat, DM_ROOM, EVIDENCE,
    FLEET_ROOM, HOST_ROOM, History, MAX_ATTACHMENTS, MAX_TEXT, MarkView, Marks, Message, NICK,
    OPERATOR, Pinned, Presence, RELAYS, RING, Ref, RoomInfo, SEATS, Seat, claims_operator,
    is_member_handle, project_room, valid_handle,
};
pub use claim::{Checked, Fact, StateClaim, Verdict, check, sha_in, state_claim, unbacked};
pub use id::{SeatId, short_name};
pub use item::{Abandonment, Claim, Item, Speaker, State, Wait, Why, duration};
pub use lease::{
    Acquired, COORDINATOR_LEASE_TTL_MS, CoordinatorLease, Held, Holder, LEASE_BEAT_EVERY_MS,
    SUN_PATH_MAX, Takeover, coordinator_session, dir_digest, ensure_room_dir, host_key, host_name,
    lease_path, named_session, operator_token_path, pid_alive, room_dir, short_root, socket_path,
    socket_path_fits, tag_of_session, tag_session,
};
pub use restart::{Cause, Marker, marker_path, read_marker, room_running, room_started_ms};
pub use room::{
    ABANDON_THRESHOLD, About, DEFAULT_BEAT_EVERY_MS, DEFAULT_LEASE_MS, Decision, Event, Facts,
    Holding, Outcome, Question, REPLAY_WINDOW, Refused, Reminder, Room, Ruling, Waiting,
    normalise_tag,
};
pub use scope::{OWNERS_MAX, Placement, Rule, Scope};
pub use seat::{SeatFacts, SeatState, SeatView};
pub use server::{Schedules, SeatRow, Server};
pub use signal::{Act, Ledger, SIGNAL_WINDOW_MS, Scorecard, SignalRow};
pub use store::Store;
pub use tree::{
    DEFAULT_PROJECT, Group, Member, PROJECT_KEY_LEN, is_project_key, project_key, project_labels,
    room_name, room_of_name, subtree_key, tree_order,
};
pub use watch::{Matcher, Meaning, Watch, Watches};
pub use wire::{
    Answer, MissedMention, PromptBasis, ROOM_PROTOCOL_VERSION, Request, Response,
    SCHEDULE_BASIS_PREFIX, SayKind, missed_sentence, schedule_basis_refusal,
};
