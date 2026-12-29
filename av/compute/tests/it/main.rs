//! The crate on the Vulkan that computes on the processor (Ubuntu's `mesa-vulkan-drivers`). Without
//! it these tests fail. `.claude/rules/card-compute.md` says how to run them under the validation
//! layer.

mod common;

mod fault;
mod in_use;
mod kit;
mod lanes;
mod open;
mod pass;
mod shader;
