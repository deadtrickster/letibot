//! The turn engine: one turn, from a transcript to a transcript. It assembles `transcript`,
//! `dialect`, `tokencore` and `backend` and re-implements none of them. Rendering is behind
//! [`renderer::PromptRenderer`]; stream ids follow the rules in [`stream`].

pub mod capture;
pub mod chunks;
pub mod compaction;
pub mod completion;
pub mod engine;
pub mod events;
pub mod evict;
pub mod fidelity;
pub mod guards;
pub mod http;
pub mod items;
pub mod length;
pub mod metrics;
pub mod prefix;
pub mod prompt_cache;
pub mod renderer;
pub mod resume;
pub mod serving;
pub mod session_facts;
pub mod steering;
pub mod stream;

pub use capture::{CaptureSession, FrameCapture};
pub use compaction::{
    CARRIED_RECORD_LEAD, CARRY_ROOM, CHARS_PER_TOKEN, CompactionOutcome, FoldPass, Harvest,
    LOCAL_TAIL_PER_MILLE, MAX_PASS_REPLANS, MAX_SUMMARY_TOKENS, MIN_SUMMARY_TOKENS, OverrunPlan,
    PINNED_PER_MILLE, PROGRESS_EVERY_MS, RollingDoor, RollingFailure, RollingFold, RollingPlan,
    RollingSay, SELF_HOSTED_TAIL_PER_MILLE, SUMMARY_FIDELITY_PER_MILLE, SUMMARY_INSTRUCTION,
    SUMMARY_REASONING_TOKENS, SUMMARY_SECTIONS, Section, SummaryAsk, SummaryBudget, TAIL_BECAUSE,
    TailPlan, TailSplit, Template, UNFINISHED_REASONING_NOTICE, WIRE_SECTIONS, WRITE_ROOM,
    carried_text, dropped_for_nothing, fold_item_ceiling, fold_rolling, fold_seams, fold_tail_room,
    instruction_with, local_no_tail_because, local_tail_budget, parse_summary_sections,
    pass_reserve, plan_cut, plan_fold, plan_fold_split, plan_overrun, plan_overrun_beside,
    plan_rolling, plan_tail, reasoning_spent, record_in_thought, rolling_output_tokens,
    rolling_room, run_compaction, run_compaction_as_progress, summarise_first_half, summary_budget,
    summary_instruction, summary_output_tokens, tail_because, tail_budget, tail_budget_with_share,
    tail_split_of, undo_refused_summary, whole_calls_from,
};
pub use completion::{Chunk, CompletionRequest, FinalChunk, FinishReason, PromptProgress, Timings};
pub use engine::{EngineError, RoundOutcome, Session, TurnEngine, TurnFailure, TurnOk};
pub use events::{DeltaTarget, EventSink, NullSink, PromptSize, RecordingSink, TurnEvent};
pub use fidelity::{Facts, Fidelity, Level};
pub use guards::{GuardSet, Trip};
pub use http::{Endpoint, HttpError};
pub use items::{Produced, ProducedItem};
pub use length::{
    ContextLengthRefusal, EmptyReason, LengthVerdict, SalvageBudget, TurnShape,
    context_length_refusal,
};
pub use metrics::TurnMetrics;
pub use prefix::{PrefixCheck, PrefixWitness};
pub use renderer::PromptRenderer;
pub use resume::RestoreError;
pub use session_facts::{FACTS_CAP_CHARS, FACTS_HEADER, SessionFacts};
pub use steering::{ChannelSteering, NoSteering, PREFILL_STEERED, SteeringMessage, SteeringSource};
pub use stream::{AbortCause, IdAccumulator, StreamError, StreamOutcome};
