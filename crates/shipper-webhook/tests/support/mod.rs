//! A real POST that cannot complete until the client times out.
use std::net::SocketAddr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(5);

pub fn stalled_server() -> (SocketAddr, impl FnOnce()) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("local webhook");
    let addr = server.server_addr().to_ip().expect("socket");
    let (release, done) = mpsc::channel();
    let worker = thread::spawn(move || {
        let request = server
            .recv_timeout(DEADLINE)
            .expect("receive")
            .expect("webhook request");
        assert_eq!(request.method(), &tiny_http::Method::Post);
        // Fail and release the socket if a regression disables the client timeout.
        done.recv_timeout(DEADLINE).expect("client should time out");
        drop(request);
    });
    (addr, move || {
        let _ = release.send(());
        worker.join().expect("stalled webhook");
    })
}
