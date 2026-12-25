//! How many pictures one request may carry, and how many bytes of them: a cap for a door that
//! refuses a request too rich in pictures, and the sentence that keeps what was dropped legible.
//! Off by default for a door we pay, and on at the server's own number for a door we host.

/// The most pictures one request to a `hosting = "self"` door carries, unless its entry says a
/// different number with `max_images`.
///
/// This one is not a guess of ours: a door the operator hosts is a llama.cpp server, and one of
/// those refuses the WHOLE request over its `--vision-max-images` (50, as every such server here is
/// started) instead of dropping what does not fit. A session that reads many screenshots would
/// otherwise end every turn on that refusal, so the cap is known before the door has to say it.
pub const SELF_HOSTED_IMAGES: usize = 50;

/// The most pictures, and the most decoded picture bytes, that one request may carry. `None` is no
/// cap at all, which is a metered door's: a byte cap is the operator's word (`[provider]
/// max_image_bytes`), a count cap that word or [`SELF_HOSTED_IMAGES`]. A number learned from a
/// refusal narrows this at the call site and is never folded back in here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Budget {
    pub images: Option<usize>,
    pub bytes: Option<u64>,
}

impl Budget {
    /// No cap.
    pub const NONE: Budget = Budget {
        images: None,
        bytes: None,
    };

    /// Whether this budget can drop anything at all.
    pub fn is_none(&self) -> bool {
        self.images.is_none() && self.bytes.is_none()
    }

    /// The same budget for ONE more try after a provider's generic parameter error, which names no
    /// field and so says only "something here". Half of what the refused request actually carried,
    /// because that is the one number the refusal is about: a count that halves to none is the
    /// smallest ask that can still be answered, and a request carrying no picture at all.
    pub fn half_of(&self, carried: usize) -> Budget {
        Budget {
            images: Some(carried / 2),
            bytes: self.bytes,
        }
    }

    /// Which of a request's pictures it KEEPS, in the order they arrive: the newest that fit both
    /// caps. A picture whose size cannot be read counts as nothing against the byte cap - the fate
    /// for those bytes is [`crate::messages::NOT_A_PICTURE`]'s, not the budget's.
    pub fn keeps(&self, sizes: &[Option<u64>]) -> Vec<bool> {
        let mut keep = vec![false; sizes.len()];
        if self.is_none() {
            keep.fill(true);
            return keep;
        }
        let (mut pictures, mut bytes) = (0usize, 0u64);
        for i in (0..sizes.len()).rev() {
            // A count cap is reached once and for all: everything older is out.
            if self.images.is_some_and(|max| pictures >= max) {
                break;
            }
            let size = sizes[i].unwrap_or(0);
            // A byte cap does not stop at the first picture too big for it: a smaller, older one
            // may fit, and what a model can still see is worth more than a strict newest-first run.
            if self.bytes.is_some_and(|max| bytes + size > max) {
                continue;
            }
            bytes += size;
            pictures += 1;
            keep[i] = true;
        }
        keep
    }

    /// The same budget, with a count cap learned from a refusal this session already met: the
    /// SMALLER of the two numbers wins, so a learned ceiling can only narrow what a request carries
    /// and never widen the operator's own cap. `None` leaves the budget as it is.
    pub fn tightened(&self, learned: Option<u32>) -> Budget {
        let Some(n) = learned else {
            return *self;
        };
        let n = n as usize;
        Budget {
            images: Some(self.images.map_or(n, |o| o.min(n))),
            bytes: self.bytes,
        }
    }

    /// The reason a dropped picture's placeholder carries: the cap and the policy, never THIS
    /// request's counts. Every dropped picture says the same words turn after turn, so a new picture
    /// moves the prompt prefix only where it flips from sent to stub, not across every stub already
    /// in the transcript. Deterministic, like every other reason a picture is not sent.
    pub fn said(&self) -> String {
        format!(
            "dropped from context ({} per request, newest first); re-read it if needed",
            self.why()
        )
    }

    /// The budget in the words the operator wrote it in.
    fn why(&self) -> String {
        let mut parts = Vec::new();
        if let Some(n) = self.images {
            parts.push(format!("at most {n} pictures"));
        }
        if let Some(b) = self.bytes {
            parts.push(format!("at most {} of picture data", size_said(b)));
        }
        if parts.is_empty() {
            return "no cap".to_string();
        }
        parts.join(" and ")
    }
}

/// The pictures one request to one door may carry, from the three places that can say it.
///
/// `stated` is the door's own `max_images` in providers.toml: a fact about that server, which the
/// operator's `[provider] max_images` may only make more cautious - a request over the door's count
/// is refused, not served. Where nothing is said and the door is one the operator hosts, the cap is
/// [`SELF_HOSTED_IMAGES`], and a number the operator wrote stands over that guess: theirs is the
/// word about their own hardware, and it is read per `preset/model`, finer than a door.
pub fn picture_budget(operator: Budget, stated: Option<u32>, self_hosted: bool) -> Budget {
    match (stated, operator.images) {
        (Some(cap), _) => operator.tightened(Some(cap)),
        (None, None) if self_hosted => operator.tightened(Some(SELF_HOSTED_IMAGES as u32)),
        _ => operator,
    }
}

/// A byte count a person reads: `8 MiB`, `512 KiB`. The unit is binary, as the parse is.
fn size_said(bytes: u64) -> String {
    const K: u64 = 1024;
    if bytes >= K * K {
        format!("{:.1} MiB", bytes as f64 / (K * K) as f64)
    } else if bytes >= K {
        format!("{} KiB", bytes / K)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(images: usize, bytes: u64) -> Budget {
        Budget {
            images: Some(images),
            bytes: Some(bytes),
        }
    }

    /// No cap keeps everything, which is every door's default.
    #[test]
    fn no_budget_keeps_every_picture() {
        assert!(Budget::NONE.is_none());
        assert_eq!(
            Budget::NONE.keeps(&[Some(1), Some(2), None]),
            vec![true, true, true]
        );
    }

    /// A learned ceiling narrows and never widens: it does not touch a byte cap, and the operator's
    /// own count survives when it is the smaller of the two.
    #[test]
    fn a_learned_ceiling_only_narrows_the_budget() {
        assert_eq!(Budget::NONE.tightened(Some(25)).images, Some(25));
        assert_eq!(budget(40, 8_000).tightened(Some(25)).images, Some(25));
        assert_eq!(budget(20, 8_000).tightened(Some(25)).images, Some(20));
        assert_eq!(budget(20, 8_000).tightened(Some(25)).bytes, Some(8_000));
        assert_eq!(Budget::NONE.tightened(None), Budget::NONE);
    }

    /// The three places a cap comes from, in the order that decides: the door's own word, then the
    /// operator's, then - only where neither spoke and the door is one we host - the server's
    /// number.
    #[test]
    fn the_door_says_its_cap_and_the_operators_narrows_it() {
        // Nothing said anywhere: the door we host carries the number it refuses above; a metered
        // one carries every picture it is given.
        assert_eq!(picture_budget(Budget::NONE, None, true).images, Some(50));
        assert_eq!(picture_budget(Budget::NONE, None, false).images, None);
        // The operator's number stands over that guess in both directions: wider, because theirs is
        // the word about their own hardware, and narrower, because it is the more cautious one.
        let wide = Budget {
            images: Some(200),
            bytes: None,
        };
        assert_eq!(picture_budget(wide, None, true).images, Some(200));
        let tight = Budget {
            images: Some(10),
            bytes: None,
        };
        assert_eq!(picture_budget(tight, None, true).images, Some(10));
        // A count the DOOR stated is a fact about it: the operator's bigger number cannot widen
        // what the server refuses, and a smaller one still narrows it.
        assert_eq!(picture_budget(wide, Some(30), true).images, Some(30));
        assert_eq!(
            picture_budget(Budget::NONE, Some(30), false).images,
            Some(30)
        );
        assert_eq!(picture_budget(tight, Some(30), false).images, Some(10));
        // A byte cap is nobody's guess and rides through all three.
        assert_eq!(
            picture_budget(
                Budget {
                    images: None,
                    bytes: Some(8),
                },
                None,
                true
            )
            .bytes,
            Some(8)
        );
    }

    /// The cap keeps the NEWEST pictures: the conversation's tail is what the model is looking at.
    #[test]
    fn the_newest_pictures_are_the_ones_kept() {
        let keep = budget(2, 1_000).keeps(&[Some(10), Some(10), Some(10)]);
        assert_eq!(keep, vec![false, true, true]);
    }

    /// A byte cap is checked newest-first and skips one too big for it rather than stopping.
    #[test]
    fn a_byte_cap_skips_a_picture_too_big_for_it_and_keeps_a_smaller_one() {
        // 100 bytes of room: the newest is 90, the middle 50, the oldest 10.
        let keep = Budget {
            images: None,
            bytes: Some(100),
        }
        .keeps(&[Some(10), Some(50), Some(90)]);
        assert_eq!(keep, vec![true, false, true]);
    }

    /// A budget that fits still keeps everything, so a cap never drops a picture for being old.
    #[test]
    fn a_budget_that_fits_drops_nothing() {
        assert_eq!(
            budget(3, 1_000).keeps(&[Some(10), Some(10), Some(10)]),
            vec![true, true, true]
        );
    }

    /// The retry halves the count it actually carried, and a count of one halves to none.
    #[test]
    fn half_is_half_of_what_the_request_carried() {
        assert_eq!(budget(40, 500).half_of(51).images, Some(25));
        assert_eq!(budget(40, 500).half_of(51).bytes, Some(500));
        assert_eq!(Budget::NONE.half_of(1).images, Some(0));
        assert_eq!(Budget::NONE.half_of(60).images, Some(30));
    }

    /// The sentence names the cap and what to do about it, because a model told only "not sent"
    /// cannot tell a picture that was dropped from one that never arrived - and says nothing that
    /// changes as the conversation grows, so the stubs already in the prefix stay cached.
    #[test]
    fn the_sentence_names_the_cap_and_says_re_read_it() {
        assert_eq!(
            budget(40, 8 * 1024 * 1024).said(),
            "dropped from context (at most 40 pictures and at most 8.0 MiB of picture data per \
             request, newest first); re-read it if needed"
        );
        assert_eq!(
            Budget {
                images: Some(50),
                bytes: None,
            }
            .said(),
            "dropped from context (at most 50 pictures per request, newest first); re-read it if \
             needed"
        );
    }
}
