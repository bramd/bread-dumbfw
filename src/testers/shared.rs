// SPDX-License-Identifier: MIT
//! What both testers use: the SoC's registers, and the kernel's log on the stick.

use dumbfw::{append_file, sys};
use std::io;

/// Reads PIO controller registers (bank 0 = PIOA at 0xfffff200, 1 = PIOB) at the
/// given offsets. Only pass status registers without read side effects: reading
/// ISR (0x4c) would clear pending GPIO interrupts.
pub fn read_pio(bank: usize, offsets: &[usize]) -> io::Result<Vec<u32>> {
    let base = 0x200 + bank * 0x200;
    read_page(0xfffff000, &offsets.iter().map(|off| base + off).collect::<Vec<_>>())
}

/// Reads 32-bit registers at the given offsets in one page of physical memory.
pub fn read_page(page: u32, offsets: &[usize]) -> io::Result<Vec<u32>> {
    let p = sys::map_page(page)?;
    let values = offsets.iter().map(|off| unsafe { p.add(off / 4).read_volatile() }).collect();
    unsafe { libc::munmap(p.cast(), 4096) };
    Ok(values)
}

pub fn dump_kernel_log(path: &str) {
    if let Some(log) = sys::kernel_log() {
        let _ = append_file(path, b"--- dmesg\n");
        let _ = append_file(path, &log);
    }
}
