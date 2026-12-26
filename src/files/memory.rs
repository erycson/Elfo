//! `/proc/<pid>/mem`: the memory of a process, at the position (`mem_rw` of fs/proc/base.c).

use super::O_ACCMODE;
use crate::sys::errno::{EBADF, EINVAL, EIO};
use crate::{tree, vmaccess};
use std::sync::Mutex;

pub struct Memory {
    real: u32,
    name: String,
    /// `O_ACCMODE` it was opened with.
    mode: u64,
    pos: Mutex<u64>,
}

impl Memory {
    pub fn new(real: u32, name: String, flags: u64) -> Self {
        Self {
            real,
            name,
            mode: flags & O_ACCMODE,
            pos: Mutex::new(0),
        }
    }

    pub fn export(&self) -> (u64, u64) {
        (self.mode, u64::from(self.real))
    }

    pub fn import(mode: u64, real: u64) -> Self {
        let real = real as u32;
        Self::new(real, format!("/proc/{}/mem", tree::virt(real)), mode)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn access(&self) -> (bool, bool) {
        (self.mode != 1, self.mode != 0)
    }

    fn position(&self) -> std::sync::MutexGuard<'_, u64> {
        self.pos.lock().expect("position mutex poisoned")
    }

    pub fn read_at(&self, at: u64, buf: &mut [u8]) -> Result<usize, i64> {
        if !self.access().0 {
            return Err(-EBADF);
        }
        // Of a process that is no more there is nothing to read.
        if buf.is_empty() || !tree::exist(self.real) {
            return Ok(0);
        }
        // Not straight to the guest's memory, which may have to be made ready by what reads it.
        let mut copy = vec![0; buf.len()];
        match vmaccess::peek(self.real, at, &mut copy) {
            0 => Err(-EIO),
            n => {
                buf[..n].copy_from_slice(&copy[..n]);
                Ok(n)
            }
        }
    }

    pub fn write_at(&self, at: u64, data: &[u8]) -> Result<usize, i64> {
        if !self.access().1 {
            return Err(-EBADF);
        }
        if data.is_empty() || !tree::exist(self.real) {
            return Ok(0);
        }
        match vmaccess::poke(self.real, at, data) {
            0 => Err(-EIO),
            n => Ok(n),
        }
    }

    pub fn read(&self, buf: &mut [u8]) -> i64 {
        let mut pos = self.position();
        self.read_at(*pos, buf).map_or_else(
            |e| e,
            |n| {
                *pos = pos.wrapping_add(n as u64);
                n as i64
            },
        )
    }

    pub fn write(&self, data: &[u8]) -> i64 {
        let mut pos = self.position();
        self.write_at(*pos, data).map_or_else(
            |e| e,
            |n| {
                *pos = pos.wrapping_add(n as u64);
                n as i64
            },
        )
    }

    /// The whole range of addresses can be given, even those that are negative.
    pub fn seek(&self, off: i64, whence: u64) -> i64 {
        let mut pos = self.position();
        *pos = match whence {
            0 => off as u64,
            1 => pos.wrapping_add_signed(off),
            _ => return -EINVAL,
        };
        *pos as i64
    }
}
