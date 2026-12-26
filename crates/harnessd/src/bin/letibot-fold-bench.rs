//! `letibot-fold-bench` - the tier-1 fidelity benchmark for rolling compaction. The work lives
//! in `letibot_harnessd::foldbench` so the library and this binary are one implementation.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(letibot_harnessd::foldbench::run(&args));
}
