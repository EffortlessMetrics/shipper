//! A loopback registry for CLI tests. Keep listening through the final
//! command, including when a refusal or no-op must make no requests.
use std::sync::Arc;
use std::thread;
use tiny_http::{Header, Response, Server, StatusCode};

#[must_use = "join the registry after the final CLI command to verify the request count"]
pub(super) struct TestRegistry {
    pub(super) base_url: String,
    server: Arc<Server>,
    worker: Option<thread::JoinHandle<Vec<String>>>,
    expected_requests: usize,
}

impl TestRegistry {
    pub(super) fn new(statuses: Vec<u16>, expected_requests: usize, body: &'static str) -> Self {
        let server = Arc::new(Server::http("127.0.0.1:0").expect("mock registry"));
        let base_url = format!("http://{}", server.server_addr());
        let listener = Arc::clone(&server);
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for request in listener.incoming_requests() {
                let status = statuses
                    .get(requests.len())
                    .or_else(|| statuses.last())
                    .copied()
                    .unwrap_or(404);
                requests.push(request.url().to_owned());
                let response = Response::from_string(body)
                    .with_status_code(StatusCode(status))
                    .with_header(
                        Header::from_bytes("Content-Type", "application/json").expect("header"),
                    );
                request.respond(response).expect("respond");
            }
            requests
        });
        Self {
            base_url,
            server,
            worker: Some(worker),
            expected_requests,
        }
    }

    #[track_caller]
    pub(super) fn join(mut self) -> Vec<String> {
        // All CLI processes have exited. Wake the listener even when the
        // scenario produced fewer requests than its test expected.
        self.server.unblock();
        let requests = self
            .worker
            .take()
            .unwrap()
            .join()
            .expect("mock registry worker");
        assert_eq!(
            requests.len(),
            self.expected_requests,
            "mock registry request count mismatch. Observed paths: {requests:?}"
        );
        requests
    }
}

impl Drop for TestRegistry {
    fn drop(&mut self) {
        // Do not leave a listener behind if a command assertion panics.
        if let Some(worker) = self.worker.take() {
            self.server.unblock();
            let _ = worker.join();
        }
    }
}
