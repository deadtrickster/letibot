//! The vocabulary a harness is opened with. A `Harness` renders its stable prefix at open, so it
//! needs the GGUF even where no model is ever asked for a token. The operator's own file wins over
//! the box's default, because a box that is not the one this repository is developed on has none.

use std::path::PathBuf;

/// `None` in a build without `local`: only llama.cpp reads a GGUF, so such a build runs on the byte
/// vocabulary even where `LETIBOT_VOCAB_GGUF` names a file for the crates that can load it.
pub fn gguf() -> Option<PathBuf> {
    if !cfg!(feature = "local") {
        return None;
    }
    std::env::var("LETIBOT_VOCAB_GGUF")
        .ok()
        .map(PathBuf::from)
        .or_else(letibot_harnessd::vocab_gguf)
}
