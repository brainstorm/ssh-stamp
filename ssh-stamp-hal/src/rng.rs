// SPDX-FileCopyrightText: 2026 Marko Malenic <mmalenic1@gmail.com>
// SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the ports' `getrandom` backends have in common.

use core::mem::MaybeUninit;

use zeroize::Zeroizing;

/// Fills the uninitialised `dest` through `fill`, which takes initialised
/// memory as hardware drivers do.
///
/// `getrandom`'s `fill_uninit` hook hands out uninitialised memory, which
/// cannot be passed on as `&mut [u8]` without `unsafe`. This goes through a
/// block on the stack instead, wiped afterwards.
///
/// # Errors
///
/// The first error from `fill`, leaving the rest of `dest` uninitialised.
pub fn fill_uninit<E>(
    dest: &mut [MaybeUninit<u8>],
    mut fill: impl FnMut(&mut [u8]) -> Result<(), E>,
) -> Result<(), E> {
    let mut block = Zeroizing::new([0u8; 64]);
    for chunk in dest.chunks_mut(block.len()) {
        let random = &mut block[..chunk.len()];
        fill(random)?;
        chunk.write_copy_of_slice(random);
    }
    Ok(())
}
