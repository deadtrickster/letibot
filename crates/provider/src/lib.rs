//! Cloud providers as a messages backend: one client per protocol ([`openai`], [`anthropic`],
//! [`responses`], [`gemini`]) and one preset per door. The seam carries the transcript
//! ([`messages::convert`]). Cost is `None` for an unpriced model.

pub mod agent;
pub mod anthropic;
pub(crate) mod beat;
pub mod budget;
pub mod cache_rules;
pub mod catalogue;
pub mod clock;
pub mod delta_turns;
pub mod dialect;
pub mod doors;
pub mod effort;
pub mod gemini;
pub mod keys;
pub mod kimi;
pub mod liveness;
pub mod marks;
pub mod messages;
pub mod mid_system;
pub mod name;
pub mod openai;
pub mod presets;
pub mod pricing;
pub mod priority;
pub mod queue_position;
pub mod reach;
pub mod refresh;
pub mod refusals;
pub mod registry;
pub mod responses;
pub mod seats;
pub mod special_tokens;
pub mod usage;
pub mod usage_poll;
pub mod usage_warn;
pub(crate) mod vitals;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use anthropic::AnthropicProvider;
pub use keys::{Credentials, Gatekeeper, KeyError, MemorySection, gatekeeper, memory};
pub use mid_system::MidSystem;
pub use openai::OpenAiProvider;
pub use presets::{Preset, Prices, Protocol};
pub use priority::{Priority, Waiting};
pub use responses::ResponsesProvider;
