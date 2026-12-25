//! Messages of a renderer that wait for the browser's window to take them:
//! no more than so many, nor than so many bytes of them.

use crate::MAX_INSPECTED_MESSAGES;

/// The most bytes of a tab's DevTools messages of one kind that wait: as
/// many as of a renderer's own; fewer in the tests.
const MOST_BYTES: usize = if cfg!(test) {
    1 << 20
} else {
    super::process::MOST_UNTAKEN_BYTES
};

/// Messages waiting, in the order they came. One for which there is no
/// room is dropped, as nobody has taken those before it: an honest page's
/// answers can be large, so its renderer goes on.
#[derive(Default)]
pub(crate) struct Untaken<T> {
    messages: Vec<T>,
    bytes: usize,
    dropped: bool,
}

impl<T: Default> Untaken<T> {
    /// Keeps `message`, of `bytes` and renderer `number`'s, while there is
    /// room; the first dropped since they were taken is said on standard
    /// error.
    pub(crate) fn push(&mut self, message: T, bytes: usize, number: u32) {
        if self.messages.len() < MAX_INSPECTED_MESSAGES && bytes <= MOST_BYTES - self.bytes {
            self.messages.push(message);
            self.bytes += bytes;
        } else if !std::mem::replace(&mut self.dropped, true) {
            eprintln!(
                "renderer {number}: a message of {bytes} bytes for DevTools is dropped, and what \
                 comes until those waiting are taken: {} of {} bytes",
                self.messages.len(),
                self.bytes
            );
        }
    }

    /// Those waiting, and room again.
    pub(crate) fn take(&mut self) -> Vec<T> {
        std::mem::take(self).messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_many_wait_and_so_many_bytes_until_they_are_taken() {
        let mut untaken = Untaken::default();
        for n in 0..MAX_INSPECTED_MESSAGES + 5 {
            untaken.push(n, 1, 1);
        }
        let came: Vec<usize> = (0..MAX_INSPECTED_MESSAGES).collect();
        assert!(untaken.dropped);
        assert_eq!(untaken.take(), came);
        assert!(!untaken.dropped, "said again of the next");
        untaken.push(1, MOST_BYTES - 10, 1);
        untaken.push(2, 11, 1);
        untaken.push(3, 10, 1);
        untaken.push(4, 1, 1);
        assert_eq!(untaken.take(), [1, 3]);
        untaken.push(5, MOST_BYTES, 1);
        assert_eq!(untaken.take(), [5]);
        untaken.push(6, usize::MAX, 1);
        assert_eq!(untaken.take(), []);
    }
}
