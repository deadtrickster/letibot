//! The four hook kinds and nothing else - the guest behind `../plugin.wasm`: four exports over four
//! static sentences, each a constant, so no allocator, no copy and no import. `condition_engine` is
//! named rather than numbered: a condition's name is the word a `monitor` call asks for.
//!
//! ```sh
//! rustc --edition 2021 --crate-type cdylib --target wasm32-unknown-unknown \
//!       -C opt-level=s -C panic=abort -C debuginfo=0 \
//!       -o plugin.wasm lib.rs
//! ```

#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

/// Where the host writes a hook's input. Nothing here reads it: each hook answers a constant, so
/// the arena only has to be an address `rano_alloc` may hand back.
const ARENA: i32 = 4096;

/// The result block a hook returns: `out_ptr`, `out_len`.
static mut BLOCK: [u32; 2] = [0, 0];

/// The answer to `notice_job` - a reworded sentence, in this layer's own words.
static NOTICE: &[u8] = br#"{"text":"the engine reworded this notice"}"#;

/// The answer to `on_tool_result` - a suffix, the shape `pr_watch`'s sentence has.
static RESULT: &[u8] = br#"{"append":" (the engine read this result)"}"#;

/// The answer to `on_tool_call` - an answer, so the tool does not run.
static CALL: &[u8] = br#"{"answer":"the engine answered this call"}"#;

/// The answer to `condition_engine` - armed, watching a file, once a minute.
static CONDITION: &[u8] = br#"{"look":{"read":"status.json"},"every_s":60,"state":{"armed":true}}"#;

#[no_mangle]
pub extern "C" fn rano_abi() -> i32 {
    // ABI v1, which is what rano's host speaks.
    1
}

#[no_mangle]
pub extern "C" fn rano_alloc(_n: i32) -> i32 {
    ARENA
}

/// Point the result block at `bytes`, which lives in this module's linear memory already, and
/// answer its offset.
fn answer(bytes: &'static [u8]) -> i32 {
    unsafe {
        let block = core::ptr::addr_of_mut!(BLOCK) as *mut u32;
        core::ptr::write_unaligned(block, bytes.as_ptr() as u32);
        core::ptr::write_unaligned(block.add(1), bytes.len() as u32);
        core::ptr::addr_of_mut!(BLOCK) as i32
    }
}

#[no_mangle]
pub extern "C" fn notice_job(_ptr: i32, _len: i32) -> i32 {
    answer(NOTICE)
}

#[no_mangle]
pub extern "C" fn on_tool_result(_ptr: i32, _len: i32) -> i32 {
    answer(RESULT)
}

#[no_mangle]
pub extern "C" fn on_tool_call(_ptr: i32, _len: i32) -> i32 {
    answer(CALL)
}

#[no_mangle]
pub extern "C" fn condition_engine(_ptr: i32, _len: i32) -> i32 {
    answer(CONDITION)
}
