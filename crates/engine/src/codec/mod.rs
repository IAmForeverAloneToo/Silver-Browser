//! H.264 and AAC, decoded by the system's decoders in a process of their
//! own (docs/design/video.md, "The decoder process"): the messages with
//! it, and what each side of them holds the other to.

pub mod client;
#[cfg(test)]
pub(crate) mod client_tests;
pub mod process;
#[cfg(test)]
mod process_tests;
pub mod relay;
#[cfg(test)]
mod relay_tests;
pub mod setup;
#[cfg(test)]
mod setup_tests;
pub mod streams;
#[cfg(test)]
mod tests;
pub mod wire;

pub use net::transport::reaches_this_machine;

/// The memory a decoder process may commit: past it, its allocations
/// fail.
pub const MAX_CODEC_MEMORY: u64 = 1 << 30;
