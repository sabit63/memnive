//! WebAssembly guest for projecting untrusted session history into JSON.
//!
//! On wasm32 the host calls `allocate`, fills the input in guest memory and
//! lends it to a parser. Each parser returns a fresh UTF-8 JSON buffer packed
//! into a `u64` with the pointer in the low 32 bits and byte length in the high
//! 32 bits. Copy the output before releasing it. The host owns both buffers
//! and must call `release` once per nonempty buffer in the same instance while
//! reusing it. Dropping the instance reclaims all remaining guest memory.

#[cfg(target_arch = "wasm32")]
mod input;
#[cfg(target_arch = "wasm32")]
mod projection;

#[cfg(target_arch = "wasm32")]
fn publish(bytes: Vec<u8>) -> u64 {
    let length = bytes.len() as u64;
    let pointer = Box::into_raw(bytes.into_boxed_slice()) as *mut u8 as u32;
    (length << 32) | u64::from(pointer)
}
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
/// Return a guest pointer to `length` zeroed bytes for the host to fill.
pub extern "C" fn allocate(length: u32) -> u32 {
    publish(vec![0; length as usize]) as u32
}
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
/// Borrow Codex history and return a packed JSON buffer as described at crate level.
///
/// # Safety
/// Nonempty input must be the allocation the host filled in this VM instance.
pub unsafe extern "C" fn parse(pointer: u32, length: u32) -> u64 {
    let bytes = if length == 0 {
        &[]
    } else {
        // SAFETY: the broker supplies its own checked nonempty input allocation.
        unsafe { std::slice::from_raw_parts(pointer as *const u8, length as usize) }
    };
    publish(serde_json::to_vec(&projection::project(bytes)).unwrap())
}

#[cfg(target_arch = "wasm32")]
mod claude;

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
/// Borrow Claude Code history and return a packed JSON buffer as described at crate level.
///
/// # Safety
/// Nonempty input must be the allocation the host filled in this VM instance.
pub unsafe extern "C" fn parse_claude(pointer: u32, length: u32) -> u64 {
    let bytes = if length == 0 {
        &[]
    } else {
        // SAFETY: the broker supplies its own checked nonempty input allocation.
        unsafe { std::slice::from_raw_parts(pointer as *const u8, length as usize) }
    };
    publish(serde_json::to_vec(&claude::project(bytes)).unwrap())
}

#[cfg(target_arch = "wasm32")]
mod agy;

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
/// Borrow Antigravity CLI history and return a packed JSON buffer as described at crate level.
///
/// # Safety
/// Nonempty input must be the allocation the host filled in this VM instance.
pub unsafe extern "C" fn parse_agy(pointer: u32, length: u32) -> u64 {
    let bytes = if length == 0 {
        &[]
    } else {
        // SAFETY: the broker supplies its own checked nonempty input allocation.
        unsafe { std::slice::from_raw_parts(pointer as *const u8, length as usize) }
    };
    publish(serde_json::to_vec(&agy::project(bytes)).unwrap())
}

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
/// Free an input or output buffer. A zero length is a no-op.
///
/// # Safety
/// For nonzero lengths, the pair must identify a live boxed slice returned by this guest.
pub unsafe extern "C" fn release(pointer: u32, length: u32) {
    // An empty boxed byte slice owns no allocation. The host may also pass null.
    if length == 0 {
        return;
    }
    let slice = std::ptr::slice_from_raw_parts_mut(pointer as *mut u8, length as usize);
    // SAFETY: publish transferred ownership of this exact slice to the caller.
    drop(unsafe { Box::from_raw(slice) });
}
