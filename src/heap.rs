// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The global heap, for ports whose HAL does not bring an allocator.
//!
//! `linked_list_allocator` because it takes its memory without `unsafe`
//! ([`init_from_slice`](linked_list_allocator::Heap::init_from_slice)). Its
//! spinlock is fine as long as no interrupt handler allocates, and none do.

use core::mem::MaybeUninit;

use linked_list_allocator::LockedHeap;
use static_cell::ConstStaticCell;

use crate::settings::HEAP_SIZE;

#[global_allocator]
static HEAP: LockedHeap = LockedHeap::empty();

/// Handed to [`HEAP`] once at boot; `ConstStaticCell` so it never passes
/// through the stack.
static MEMORY: ConstStaticCell<[MaybeUninit<u8>; HEAP_SIZE]> =
    ConstStaticCell::new([MaybeUninit::uninit(); HEAP_SIZE]);

/// Gives the allocator its [`HEAP_SIZE`] bytes. Call once at boot, before
/// anything allocates.
///
/// # Panics
///
/// If called a second time.
pub fn init() {
    HEAP.lock().init_from_slice(MEMORY.take());
}
