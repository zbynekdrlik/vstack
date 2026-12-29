//! Whether the server of a page is there. A page that is shown does not see that its server was away: it stays
//! as it was, often without what it shows. So it is loaded again when the server comes back.

use std::net::TcpStream;
use std::time::Duration;

use url::Url;

/// How often the server of each page that is shown is tried.
pub const TURN: Duration = Duration::from_secs(5);
/// How long it has to take a connection.
const PATIENCE: Duration = Duration::from_secs(5);
/// So many attempts in a row have to fail before it is away. One may be only a busy network.
const AWAY: u32 = 2;

/// What is known of the server of a page.
#[derive(Debug, Default)]
pub(crate) struct Server {
    /// The attempts in a row that failed.
    failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    WentAway,
    CameBack,
}

impl Server {
    /// Takes in one attempt to reach it.
    pub(crate) fn tried(&mut self, is_there: bool) -> Option<Change> {
        let before = self.failures;
        self.failures = if is_there {
            0
        } else {
            before.saturating_add(1)
        };
        if is_there && before >= AWAY {
            Some(Change::CameBack)
        } else if self.failures == AWAY {
            Some(Change::WentAway)
        } else {
            None
        }
    }
}

/// Whether the server at this address takes a connection. It is not asked for anything.
pub fn is_there(address: &str) -> bool {
    let Ok(url) = Url::parse(address) else {
        return false;
    };
    let all = url.socket_addrs(|| None).unwrap_or_default();
    all.iter()
        .any(|at| TcpStream::connect_timeout(at, PATIENCE).is_ok())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn a_server_is_away_after_two_attempts_and_back_at_the_first() {
        let mut server = Server::default();
        let mut tried = |is_there| server.tried(is_there);
        assert_eq!([true, false, true, false].map(&mut tried), [None; 4]);
        assert_eq!(tried(false), Some(Change::WentAway));
        assert_eq!([false, false].map(&mut tried), [None; 2]);
        assert_eq!(tried(true), Some(Change::CameBack));
        assert_eq!([true, false, true].map(&mut tried), [None; 3]);
    }

    #[test]
    fn a_server_that_takes_a_connection_is_there() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        assert!(is_there(&format!("http://{at}/a/page?with=more#here")));
        assert!(is_there(&format!("http://localhost:{}/", at.port())));
        drop(server);
        assert!(!is_there(&format!("http://{at}/")));
        for nowhere in ["", "a page", "http://nobody.invalid/"] {
            assert!(!is_there(nowhere), "{nowhere}");
        }
    }
}
