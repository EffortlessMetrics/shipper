//! Loopback fixtures for registry tests. Shut down explicitly after the last
//! blocking client call, including when a time budget changes the poll count.

use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tiny_http::{Request, Server};

const DEADLINE: Duration = Duration::from_secs(5);

pub(crate) fn with_server(
    handler: impl FnOnce(Request) + Send + 'static,
) -> (String, JoinHandle<()>) {
    let server = Server::http("127.0.0.1:0").expect("bind test registry");
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        let request = server
            .recv_timeout(DEADLINE)
            .expect("receive")
            .expect("registry request");
        handler(request);
    });
    (base, worker)
}

/// Hold the request until the client times out. The deadline also releases a
/// broken client with no timeout, so it fails instead of hanging the suite.
pub(crate) fn stalled_server(path: &'static str) -> (String, impl FnOnce()) {
    let (release, done) = mpsc::channel();
    let (base, worker) = with_server(move |request| {
        assert_eq!(request.method(), &tiny_http::Method::Get);
        assert_eq!(request.url(), path);
        done.recv_timeout(DEADLINE).expect("client should time out");
        drop(request);
    });
    (base, move || {
        let _ = release.send(());
        worker.join().expect("stalled registry");
    })
}

#[must_use = "check the requests after the final client call"]
pub(crate) struct RegistryServer {
    server: Arc<Server>,
    worker: Option<JoinHandle<Vec<String>>>,
}

impl RegistryServer {
    fn stop(&mut self) -> thread::Result<Vec<String>> {
        self.server.unblock();
        self.worker.take().expect("registry worker").join()
    }

    #[track_caller]
    pub(crate) fn paths(mut self) -> Vec<String> {
        self.stop().expect("registry handler failed")
    }

    #[track_caller]
    pub(crate) fn assert_requests(self, expected: usize) {
        let paths = self.paths();
        assert_eq!(paths.len(), expected, "registry requests: {paths:?}");
    }
}

impl Drop for RegistryServer {
    fn drop(&mut self) {
        if self.worker.is_some() {
            // Avoid leaking a listener or panicking twice during unwinding.
            let _ = self.stop();
        }
    }
}

pub(crate) fn with_multi_server(
    handler: impl Fn(usize, Request) + Send + Sync + 'static,
) -> (String, RegistryServer) {
    let server = Arc::new(Server::http("127.0.0.1:0").expect("bind test registry"));
    let base = format!("http://{}", server.server_addr());
    let listener = Arc::clone(&server);
    let worker = thread::spawn(move || {
        // Don't let one slow response block accepting concurrent clients.
        // Scope joins every handler and propagates assertion failures.
        thread::scope(|scope| {
            let mut paths = Vec::new();
            for (index, request) in listener.incoming_requests().enumerate() {
                let handler = &handler;
                paths.push(request.url().to_owned());
                scope.spawn(move || handler(index, request));
            }
            paths
        })
    });
    (
        base,
        RegistryServer {
            server,
            worker: Some(worker),
        },
    )
}

/// Return one status per request, repeating the last for time-bounded polls.
pub(crate) fn with_statuses<const N: usize>(statuses: [u16; N]) -> (String, RegistryServer) {
    let last = *statuses.last().expect("nonempty response script");
    with_multi_server(move |index, request| {
        let status = statuses.get(index).copied().unwrap_or(last);
        request
            .respond(tiny_http::Response::empty(status))
            .expect("respond");
    })
}

#[test]
fn handler_assertions_cannot_be_lost_after_a_successful_response() {
    let (base, mut server) = with_multi_server(|_, request| {
        request
            .respond(tiny_http::Response::empty(200))
            .expect("respond");
        panic!("handler assertion");
    });
    let response = reqwest::blocking::Client::builder()
        .timeout(DEADLINE)
        .no_proxy()
        .build()
        .expect("client")
        .get(base)
        .send()
        .expect("receive");
    assert!(response.status().is_success());
    assert!(server.stop().is_err(), "panic must reach the test");
}
