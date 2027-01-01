//! What asks Windows and the graphics card. What is decided is in the modules beside this one.

mod live;
mod look;
mod reader;
mod shader;
#[cfg(test)]
mod tests;

pub use live::{Live, LiveError, Seen};
