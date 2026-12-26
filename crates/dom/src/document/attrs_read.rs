//! The names of the attributes read on a thread, for the tests: what
//! reads the document is held to the list of what it reads, by which a
//! change is known to matter to it.

use std::cell::RefCell;
use std::collections::BTreeSet;

thread_local! {
    static READ: RefCell<Option<BTreeSet<String>>> = const { RefCell::new(None) };
}

/// Notes that [`super::Document::attr`] was asked for `name`.
pub(super) fn note(name: &str) {
    READ.with_borrow_mut(|read| {
        if let Some(read) = read
            && !read.contains(name)
        {
            read.insert(name.to_owned());
        }
    });
}

/// What `work` gives, and the names of the attributes it read. One
/// within another keeps its names from the outer.
pub fn attrs_read_in<T>(work: impl FnOnce() -> T) -> (T, BTreeSet<String>) {
    let outer = READ.replace(Some(BTreeSet::new()));
    let done = work();
    let read = READ.replace(outer).unwrap_or_default();
    (done, read)
}

/// What `work` gives; the attributes it reads are not named.
pub fn attrs_unread_in<T>(work: impl FnOnce() -> T) -> T {
    let outer = READ.take();
    let done = work();
    READ.set(outer);
    done
}
