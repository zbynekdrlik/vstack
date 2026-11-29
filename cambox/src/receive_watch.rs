//! Issue 1539: the pure "the intercom packets stopped" watch.
//!
//! Once per status window the intercom loop hands in the number of VBAN packets that arrived. One
//! whole window without a packet, after packets had been arriving, is one [`ReceiveEvent::Stopped`];
//! the first window with packets after that is one [`ReceiveEvent::Returned`]. A box that never
//! received a packet stays quiet (no hub yet), and so does every further empty window.
//!
//! No I/O here, so the tests run on default features.

/// A change the caller logs, once each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveEvent {
    Stopped,
    Returned,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    NeverReceived,
    Receiving,
    Stopped,
}

/// Keep ONE watch for the life of the process: after an intercom restart the packets that arrived
/// before it still count, so a restart that never receives again is reported too.
#[derive(Debug, Default)]
pub struct ReceiveWatch {
    state: State,
}

impl ReceiveWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one whole status window: the packets that arrived in it.
    pub fn observe(&mut self, packets: u64) -> Option<ReceiveEvent> {
        let (next, event) = match (self.state, packets > 0) {
            (State::NeverReceived | State::Receiving, true) => (State::Receiving, None),
            (State::Stopped, true) => (State::Receiving, Some(ReceiveEvent::Returned)),
            (State::Receiving, false) => (State::Stopped, Some(ReceiveEvent::Stopped)),
            (quiet, false) => (quiet, None),
        };
        self.state = next;
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(windows: &[u64]) -> Vec<Option<ReceiveEvent>> {
        let mut watch = ReceiveWatch::new();
        windows
            .iter()
            .map(|&packets| watch.observe(packets))
            .collect()
    }

    const STOPPED: Option<ReceiveEvent> = Some(ReceiveEvent::Stopped);
    const RETURNED: Option<ReceiveEvent> = Some(ReceiveEvent::Returned);

    #[test]
    fn no_warning_before_the_first_packet() {
        assert_eq!(events(&[0, 0, 0]), [None, None, None]);
        assert_eq!(events(&[0, 1875, 1875]), [None, None, None]);
    }

    #[test]
    fn one_warning_per_stop_and_no_repeat() {
        assert_eq!(events(&[1875, 0, 0, 0]), [None, STOPPED, None, None]);
    }

    #[test]
    fn a_window_with_any_packet_is_not_a_stop() {
        assert_eq!(events(&[1875, 1, 1875]), [None, None, None]);
    }

    #[test]
    fn the_return_is_reported_once_and_a_second_stop_warns_again() {
        assert_eq!(
            events(&[1875, 0, 0, 1, 1875, 0, 0, 1875]),
            [None, STOPPED, None, RETURNED, None, STOPPED, None, RETURNED]
        );
    }
}
