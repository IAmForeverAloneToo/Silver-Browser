//! The bytes appended and not yet read, and a header's fields.

use crate::Error;

/// The stream's bytes not yet read, by their place in the stream.
#[derive(Debug, Default)]
pub(super) struct Held {
    bytes: Vec<u8>,
    /// Those before it are read.
    from: usize,
    /// The stream's place of `bytes[from]`.
    at: u64,
}

impl Held {
    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.bytes.drain(..self.from);
        self.from = 0;
        self.bytes.extend_from_slice(bytes);
    }

    /// The place read to.
    pub(super) fn at(&self) -> u64 {
        self.at
    }

    /// The place the bytes there are end at.
    pub(super) fn end(&self) -> u64 {
        self.at + self.unread().len() as u64
    }

    pub(super) fn unread(&self) -> &[u8] {
        &self.bytes[self.from..]
    }

    /// Reads on to `place`, or to the end of what there is; whether it
    /// got there.
    pub(super) fn pass_to(&mut self, place: u64) -> bool {
        let to = place.min(self.end()).max(self.at);
        // No more than the bytes there are.
        self.from += (to - self.at) as usize;
        self.at = to;
        to >= place
    }

    /// The next `len` bytes, read, when they are all there.
    pub(super) fn take(&mut self, len: usize) -> Option<&[u8]> {
        let start = self.from;
        let end = start.checked_add(len).filter(|&e| e <= self.bytes.len())?;
        self.from = end;
        self.at += len as u64;
        self.bytes.get(start..end)
    }

    pub(super) fn clear(&mut self) {
        *self = Held::default();
    }
}

/// A header's bytes, read field by field, big-endian.
#[derive(Debug, Clone, Copy)]
pub(super) struct Fields<'a>(pub(super) &'a [u8]);

impl<'a> Fields<'a> {
    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        let (taken, rest) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| Error::Malformed("a header cut short".to_owned()))?;
        self.0 = rest;
        Ok(taken)
    }

    /// An unsigned number of `len` bytes, at most 8.
    pub(super) fn number(&mut self, len: usize) -> Result<u64, Error> {
        Ok(self
            .take(len)?
            .iter()
            .fold(0, |n, &b| (n << 8) | u64::from(b)))
    }

    pub(super) fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn u16(&mut self) -> Result<u16, Error> {
        Ok(self.number(2)? as u16)
    }

    pub(super) fn u32(&mut self) -> Result<u32, Error> {
        Ok(self.number(4)? as u32)
    }

    pub(super) fn u64(&mut self) -> Result<u64, Error> {
        self.number(8)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
