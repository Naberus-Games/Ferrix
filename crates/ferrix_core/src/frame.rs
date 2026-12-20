//! Thread-local, scoped scratch storage. Each thread owns two alternating buffers.
use bumpalo::Bump;
use std::cell::RefCell;

const BUFFER_BYTES: usize = 1024 * 1024;

struct Buffers {
    arenas: [Bump; 2],
    next: usize,
}

thread_local! {
    static BUFFERS: RefCell<Buffers> = RefCell::new(Buffers {
        arenas: std::array::from_fn(|_| {
            let bump = Bump::with_capacity(BUFFER_BYTES);
            // Only use the initial chunk. Never grow on the frame path.
            bump.set_allocation_limit(Some(bump.allocated_bytes()));
            bump
        }),
        next: 0,
    });
}

/// Scratch space for a single frame. Copy-only values need no drop pass.
pub struct FrameArena<'a>(&'a Bump);

impl<'a> FrameArena<'a> {
    /// Allocate initialized scratch space, returning None on exhaustion.
    pub fn try_slice<T: Copy>(&self, len: usize, value: T) -> Option<&'a mut [T]> {
        let layout = std::alloc::Layout::array::<T>(len).ok()?;
        if layout.size().checked_add(layout.align() - 1)? > self.remaining() {
            return None;
        }
        self.0.try_alloc_slice_fill_copy(len, value).ok()
    }

    /// Bytes left in the current chunk before alignment padding.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.0.chunk_capacity()
    }
}

/// Call once per frame per worker. Reclaim the selected buffer before reuse.
///
/// # Panics
/// Panics on nested calls on the same thread.
///
/// Scratch references cannot escape the frame.
///
/// ```compile_fail
/// use ferrix_core::frame::with_frame;
/// let escaped = with_frame(|arena| arena.try_slice(4, 0_u32).unwrap());
/// ```
pub fn with_frame<R>(run: impl FnOnce(FrameArena<'_>) -> R) -> R {
    BUFFERS.with_borrow_mut(|buffers| {
        let bump = &mut buffers.arenas[buffers.next];
        buffers.next ^= 1;
        bump.reset();
        run(FrameArena(bump))
    })
}
