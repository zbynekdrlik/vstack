//! The genlock grid by numbers: every picture has its place on it ([`Grid`], [`Slot`]), and whoever makes
//! pictures wakes up once for each slot ([`Ticks`]). It comes from vswitcher (vstack#192).
//!
//! The arithmetic is that of [`crate::genlock_grid`], so a slot starts exactly at the stamp the senders write.
//! The box's clock is only read here: dsync sets it, and a clock that is set does not stop the ticks.

mod grid;
mod ticks;

pub use grid::{Grid, Slot};
pub use ticks::{Tick, Ticks};
