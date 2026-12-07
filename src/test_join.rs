//! One owner for the test-join status check.
//!
//! The dialog, its target server/address, the in-flight request generation,
//! cancellation and the last result all live here. `App` only supplies the
//! current target after each frame and polls this owner.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use crate::status::{self, ServerStatus, StatusError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckResult {
    Online(ServerStatus),
    Offline(StatusError),
}

pub type Checker = dyn Fn(&str, &str) -> Result<ServerStatus, StatusError> + Send + Sync;

pub struct JoinCheck {
    /// Dialog target. Empty address means the target has no usable address.
    server: Option<String>,
    address: String,
    generation: u64,
    receiver: Option<Receiver<(u64, CheckResult)>>,
    result: Option<CheckResult>,
    checker: Arc<Checker>,
}

impl Default for JoinCheck {
    fn default() -> Self {
        Self {
            server: None,
            address: String::new(),
            generation: 0,
            receiver: None,
            result: None,
            checker: Arc::new(|_, address| status::check(address)),
        }
    }
}

impl JoinCheck {
    pub fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }

    pub fn is_running(&self) -> bool {
        self.receiver.is_some()
    }

    pub fn result(&self) -> Option<&CheckResult> {
        self.result.as_ref()
    }

    /// Test seam for a delayed or synthetic status response.
    pub fn set_checker(&mut self, checker: Arc<Checker>) {
        self.checker = checker;
    }

    /// Reconciles the owner with the dialog's current target and server state.
    ///
    /// A target change discards the old result and cancels the old worker's
    /// logical request. A stopped server invalidates the result: the status
    /// check describes the server's current readiness, not stale history.
    pub fn sync(&mut self, server: Option<&str>, address: Option<&str>, can_succeed: bool) {
        let next_server = server.map(str::to_string);
        let next_address = address.unwrap_or_default().to_string();
        if self.server != next_server || self.address != next_address {
            self.cancel_in_flight();
            self.result = None;
            self.server = next_server;
            self.address = next_address;
        }
        if self.server.is_none() {
            self.cancel_in_flight();
            self.result = None;
            return;
        }
        if !can_succeed {
            self.cancel_in_flight();
            self.result = None;
        }
    }

    /// Starts a fresh status ping. A previous worker may still be unwinding,
    /// but its generation can no longer publish a result.
    pub fn start(&mut self, server: &str, address: &str) {
        self.cancel_in_flight();
        self.server = Some(server.to_string());
        self.address = address.to_string();
        self.result = None;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let checker = self.checker.clone();
        let server_owned = server.to_string();
        let address_owned = address.to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = match checker(&server_owned, &address_owned) {
                Ok(status) => CheckResult::Online(status),
                Err(error) => CheckResult::Offline(error),
            };
            let _ = tx.send((generation, result));
        });
        self.receiver = Some(rx);
    }

    /// Records a local error without opening a socket (for example, no port).
    pub fn fail(&mut self, server: &str, error: StatusError) {
        self.cancel_in_flight();
        self.server = Some(server.to_string());
        self.address.clear();
        self.result = Some(CheckResult::Offline(error));
    }

    /// Takes a completed result. Returns whether the result changed.
    pub fn poll(&mut self) -> bool {
        let outcome = self
            .receiver
            .as_ref()
            .and_then(|receiver| match receiver.try_recv() {
                Ok((generation, result)) => Some(Some((generation, result))),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            });
        let Some(outcome) = outcome else {
            return false;
        };
        self.receiver = None;
        match outcome {
            Some((generation, result)) if generation == self.generation => {
                self.result = Some(result);
            }
            Some(_) => {
                // A worker from a superseded generation. It is already
                // unreachable through the generation check; never publish it.
            }
            None => {
                self.result = Some(CheckResult::Offline(StatusError::handshake(
                    "The status check stopped unexpectedly.",
                )));
            }
        }
        true
    }

    pub fn cancel(&mut self) {
        self.cancel_in_flight();
        self.result = None;
    }

    fn cancel_in_flight(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.receiver = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn status(name: &str) -> ServerStatus {
        ServerStatus {
            motd: name.to_string(),
            version_name: Some("1.21.4".to_string()),
            protocol: Some(769),
            players_online: Some(1),
            players_max: Some(20),
            latency_ms: 1,
        }
    }

    #[test]
    fn a_new_request_supersedes_a_slow_old_request() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut check = JoinCheck::default();
        let release_rx = std::sync::Mutex::new(release_rx);
        check.set_checker(Arc::new(move |_, _| {
            started_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            Ok(status("old"))
        }));
        check.start("server", "127.0.0.1:25565");
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        check.set_checker(Arc::new(|_, _| Ok(status("new"))));
        check.start("server", "127.0.0.1:25565");
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while check.is_running() && std::time::Instant::now() < deadline {
            check.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        check.poll();
        match check.result() {
            Some(CheckResult::Online(status)) => assert_eq!(status.motd, "new"),
            other => panic!("expected the newest status, got {other:?}"),
        }
    }

    #[test]
    fn a_target_change_clears_the_result_and_cancels_the_request() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut check = JoinCheck::default();
        let release_rx = std::sync::Mutex::new(release_rx);
        check.set_checker(Arc::new(move |_, _| {
            release_rx.lock().unwrap().recv().unwrap();
            Ok(status("old"))
        }));
        check.start("a", "127.0.0.1:25565");
        assert!(check.is_running());
        check.sync(Some("b"), Some("127.0.0.1:25566"), true);
        assert!(!check.is_running());
        assert!(check.result().is_none());
        release_tx.send(()).unwrap();
    }

    #[test]
    fn a_successful_result_survives_starting_but_not_stopping() {
        let mut check = JoinCheck::default();
        check.set_checker(Arc::new(|_, _| Ok(status("server"))));
        check.sync(Some("a"), Some("127.0.0.1:25565"), true);
        check.start("a", "127.0.0.1:25565");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while check.is_running() && std::time::Instant::now() < deadline {
            check.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        check.poll();
        assert!(check.result().is_some());
        check.sync(Some("a"), Some("127.0.0.1:25565"), false);
        assert!(check.result().is_none());
    }

    #[test]
    fn stopping_cancels_an_in_flight_request() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let mut check = JoinCheck::default();
        check.set_checker(Arc::new(move |_, _| {
            release_rx.lock().unwrap().recv().unwrap();
            Ok(status("stale"))
        }));
        check.sync(Some("a"), Some("127.0.0.1:25565"), true);
        check.start("a", "127.0.0.1:25565");
        assert!(check.is_running());
        check.sync(Some("a"), Some("127.0.0.1:25565"), false);
        assert!(!check.is_running());
        check.sync(Some("a"), Some("127.0.0.1:25565"), true);
        release_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        check.poll();
        assert!(
            check.result().is_none(),
            "a stopped request must stay stale"
        );

        // A fresh request after the restart must still work and publish.
        check.set_checker(Arc::new(|_, _| Ok(status("fresh"))));
        check.start("a", "127.0.0.1:25565");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while check.is_running() && std::time::Instant::now() < deadline {
            check.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        check.poll();
        match check.result() {
            Some(CheckResult::Online(status)) => assert_eq!(status.motd, "fresh"),
            other => panic!("a fresh request after restart should publish, got {other:?}"),
        }
    }
}
