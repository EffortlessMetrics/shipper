//! Loopback HTTP fixtures shared by both schedulers. Stop after all callers
//! have returned so we can check the entire request history, including zero
//! calls and any extra requests, without waiting for a socket timeout.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;
use tiny_http::{Header, Response, Server};

struct Listener<T> {
    server: Arc<Server>,
    worker: Option<JoinHandle<T>>,
}

impl<T> Listener<T> {
    fn start(serve: impl FnOnce(&Server) -> T + Send + 'static) -> (String, Self)
    where
        T: Send + 'static,
    {
        let server = Arc::new(Server::http("127.0.0.1:0").expect("bind loopback listener"));
        let url = format!("http://{}", server.server_addr());
        let listener = Arc::clone(&server);
        let worker = thread::spawn(move || serve(&listener));
        (
            url,
            Self {
                server,
                worker: Some(worker),
            },
        )
    }

    fn stop(&mut self) -> thread::Result<T> {
        self.server.unblock();
        self.worker.take().expect("HTTP worker").join()
    }
}

impl<T> Drop for Listener<T> {
    fn drop(&mut self) {
        // A failing assertion should neither leak a listener nor panic twice.
        if self.worker.is_some() {
            let _ = self.stop();
        }
    }
}

#[must_use = "join the registry to check the request count"]
pub(super) struct TestRegistryServer {
    pub(super) base_url: String,
    pub(super) seen: Arc<Mutex<Vec<String>>>,
    expected: usize,
    listener: Listener<()>,
}

impl TestRegistryServer {
    #[track_caller]
    pub(super) fn join(mut self) {
        self.listener.stop().expect("join test registry");
        let paths = self.seen.lock().expect("recorded requests");
        assert_eq!(paths.len(), self.expected, "registry requests: {paths:?}");
    }
}

pub(super) fn spawn_registry_server(
    mut routes: BTreeMap<String, Vec<(u16, String)>>,
    expected: usize,
) -> TestRegistryServer {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let paths = Arc::clone(&seen);
    // Retain the final response when a version is checked repeatedly.
    for responses in routes.values_mut() {
        responses.reverse();
    }
    let (base_url, listener) = Listener::start(move |server| {
        let json = Header::from_bytes("Content-Type", "application/json").expect("header");
        for request in server.incoming_requests() {
            paths
                .lock()
                .expect("record request")
                .push(request.url().to_owned());
            let (status, body) = match routes.get_mut(request.url()) {
                Some(responses) if responses.len() > 1 => responses.pop().expect("nonempty"),
                Some(responses) if !responses.is_empty() => responses[0].clone(),
                _ => (404, "{}".to_string()),
            };
            let response = Response::from_string(body)
                .with_status_code(status)
                .with_header(json.clone());
            request
                .respond(response)
                .expect("respond to registry request");
        }
    });
    TestRegistryServer {
        base_url,
        seen,
        expected,
        listener,
    }
}

pub(super) struct Webhooks {
    pub(super) url: String,
    listener: Listener<Vec<Value>>,
}

impl Webhooks {
    pub(super) fn listen() -> Self {
        Self::start(200, None)
    }

    /// Neither scheduler may need a response before returning. Start
    /// accepting only after the caller releases this failing endpoint.
    pub(super) fn deferred_failure() -> (Self, mpsc::Sender<()>) {
        let (release, ready) = mpsc::channel();
        (Self::start(503, Some(ready)), release)
    }

    fn start(status: u16, ready: Option<mpsc::Receiver<()>>) -> Self {
        let (url, listener) = Listener::start(move |server| {
            if let Some(ready) = ready {
                ready
                    .recv_timeout(Duration::from_secs(5))
                    .expect("publish schedulers must finish before webhook delivery");
            }
            let mut received = Vec::new();
            for mut request in server.incoming_requests() {
                assert_eq!(request.method(), &tiny_http::Method::Post);
                let mut payload: shipper_webhook::WebhookPayload =
                    serde_json::from_reader(request.as_reader()).expect("complete webhook payload");
                received.push(payload.extra.remove("legacy").expect("webhook event"));
                request
                    .respond(Response::empty(status))
                    .expect("respond to webhook");
            }
            received
        });
        Self { url, listener }
    }

    /// Both senders register a guard before spawning. The serial test owns
    /// the publishing operation, so no new deliveries can start after it
    /// returns. Wait only for the outstanding sends, then check the multiset.
    #[track_caller]
    pub(super) fn finish(mut self, expected: &[&str]) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::webhook::active_test_deliveries() != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            crate::webhook::active_test_deliveries(),
            0,
            "unfinished webhook deliveries"
        );
        let received = self.listener.stop().expect("join webhook worker");
        let mut actual: Vec<_> = received
            .iter()
            .map(|event| event["event"].as_str().expect("webhook name"))
            .collect();
        actual.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected, "webhook event names including duplicates");
        received
    }
}
