//! Which of a replica's queues a request joins: llama-server's `X-Llama-Priority` header.

/// The class a request claims from a fleet of one model's replicas: `interactive` while a person
/// is waiting on the answer, `batch` for work nobody is watching. A request with no header at all
/// counts as `interactive` on the server, which is why a side call must say `batch` rather than say
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Interactive,
    Batch,
}

impl Priority {
    /// The word the wire carries.
    pub fn word(self) -> &'static str {
        match self {
            Priority::Interactive => "interactive",
            Priority::Batch => "batch",
        }
    }

    /// The word as `providers.toml` spells it.
    pub fn parse(s: &str) -> Option<Priority> {
        match s.trim() {
            "interactive" => Some(Priority::Interactive),
            "batch" => Some(Priority::Batch),
            _ => None,
        }
    }
}

/// Whether a person is waiting on a door's requests, read at every request rather than at build:
/// both halves of it move. A head attaches and detaches under a session that outlives it, and a
/// summary is a call nobody waits on inside a turn somebody is sitting in front of.
#[derive(Clone)]
pub struct Waiting(std::sync::Arc<dyn Fn() -> Priority + Send + Sync>);

impl Waiting {
    /// A reading the door takes at each request.
    pub fn new(read: impl Fn() -> Priority + Send + Sync + 'static) -> Self {
        Waiting(std::sync::Arc::new(read))
    }

    /// A door whose answer nobody is ever waiting on: a call asked about a session, not inside it.
    pub fn nobody() -> Self {
        Waiting::new(|| Priority::Batch)
    }

    /// What this door claims right now.
    pub fn read(&self) -> Priority {
        (self.0)()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_is_the_header_the_server_reads() {
        assert_eq!(Priority::Interactive.word(), "interactive");
        assert_eq!(Priority::Batch.word(), "batch");
    }

    /// The reading is a closure, not a value: a door built once must be able to answer differently
    /// on its next request, which is what a head attaching mid-session is.
    #[test]
    fn a_reading_is_taken_at_every_request() {
        let waiting = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flipped = waiting.clone();
        let door = Waiting::new(move || {
            if waiting.load(std::sync::atomic::Ordering::Relaxed) {
                Priority::Interactive
            } else {
                Priority::Batch
            }
        });
        assert_eq!(door.read(), Priority::Batch);
        flipped.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(door.read(), Priority::Interactive);
    }

    #[test]
    fn a_side_call_says_batch_and_says_it_always() {
        assert_eq!(Waiting::nobody().read(), Priority::Batch);
    }
}
