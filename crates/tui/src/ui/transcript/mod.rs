//! The conversation: its rows, its cards, and the markers for what it is hiding.

pub mod asked_card;
pub mod assistant;
pub mod background;
pub mod blocks;
pub mod call;
pub mod child_page;
pub mod cite;
pub mod diagram_pick;
// The edit card's row budget: which lines a folded diff draws when the rows run short.
pub mod diff_budget;
pub mod item;
pub mod job_card;
pub mod line_cards;
pub mod live;
pub mod markdown_card;
pub mod markers;
pub mod media;
pub mod mermaid;
pub mod notice_card;
pub mod offer_card;
pub mod payload_code;
pub mod pdf;
pub mod proposal;
pub mod reasoning;
pub mod red_card;
pub mod restart_card;
pub mod review_card;
pub mod stale_card;
pub mod tool_result;
pub mod turn;
pub mod user;
pub mod walls;
pub mod window;
