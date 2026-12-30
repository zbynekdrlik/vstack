//! The card of NVIDIA. Only a computer with one can try it: `tests/this_computer.rs` does on dev1.

use std::path::Path;

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;
use tracing::warn;

use crate::Load;

/// The first one.
#[derive(Debug, Default)]
pub(crate) struct Card {
    open: Option<Nvml>,
    /// Whether the log says already that nobody answers.
    is_told: bool,
}

impl Card {
    /// `None` without NVIDIA's driver. Where it is, another maker's card is not the one that works, so
    /// what this one does not say stays unknown.
    pub fn now(&mut self, root: &Path) -> Option<Load> {
        if !root.join("proc/driver/nvidia/version").exists() {
            return None;
        }
        if self.open.is_none() {
            match Nvml::init() {
                Ok(open) => self.open = Some(open),
                Err(why) if !self.is_told => {
                    warn!("nobody says how busy the graphics card is: {why}");
                    self.is_told = true;
                }
                Err(_) => {}
            }
        }
        let card = self
            .open
            .as_ref()
            .and_then(|open| open.device_by_index(0).ok());
        Some(Load {
            percent: card
                .as_ref()
                .and_then(|card| Some(card.utilization_rates().ok()?.gpu)),
            celsius: card.and_then(|card| card.temperature(TemperatureSensor::Gpu).ok()),
        })
    }
}
