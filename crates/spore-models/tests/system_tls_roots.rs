//! Linux corporate-CA regression. Requires Python 3 and the OpenSSL command.
#![cfg(target_os = "linux")]

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn system_certificate_roots_are_trusted_without_disabling_validation() {
    // Each probe runs in a fresh process. Do not mutate global TLS environment
    // variables in the parallel test runner or reuse its cached certificate set.
    if let Ok(url) = std::env::var("SPORE_TEST_TLS_URL") {
        let trusted = std::env::var("SPORE_TEST_TLS_TRUSTED").unwrap() == "true";
        let result = tokio::runtime::Runtime::new().unwrap().block_on(async {
            reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap()
                .get(url)
                .send()
                .await
        });
        if trusted {
            assert_eq!(result.unwrap().status(), reqwest::StatusCode::OK);
        } else {
            assert!(result.unwrap_err().is_connect());
        }
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let cert = root.path().join("ca.pem");
    let key = root.path().join("key.pem");
    let output = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args([
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
        ])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("OpenSSL is required for the TLS fixture");
    assert!(output.status.success());
    let mut server = Server(
        Command::new("python3")
            .arg("-c")
            .arg(
                r#"import socket, ssl, sys
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[1], sys.argv[2])
listener = socket.socket()
listener.bind(('127.0.0.1', 0))
listener.listen()
listener.settimeout(15)
print(listener.getsockname()[1], flush=True)
for _ in range(2):
    connection, _ = listener.accept()
    try:
        with context.wrap_socket(connection, server_side=True) as stream:
            stream.recv(65536)
            stream.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
    except ssl.SSLError:
        connection.close()
"#,
            )
            .arg(&cert)
            .arg(&key)
            .stdout(Stdio::piped())
            .spawn()
            .expect("Python 3 is required for the TLS fixture"),
    );
    let mut port = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let url = format!("https://localhost:{}/", port.trim());
    let empty = root.path().join("empty.pem");
    std::fs::write(&empty, "").unwrap();
    let empty_dir = root.path().join("empty-roots");
    std::fs::create_dir(&empty_dir).unwrap();
    for trusted in [true, false] {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "system_certificate_roots_are_trusted_without_disabling_validation",
            ])
            .env("SPORE_TEST_TLS_URL", &url)
            .env("SPORE_TEST_TLS_TRUSTED", trusted.to_string())
            .env("SSL_CERT_FILE", if trusted { &cert } else { &empty })
            .env("SSL_CERT_DIR", &empty_dir)
            .status()
            .unwrap();
        assert!(status.success(), "TLS probe failed: trusted={trusted}");
    }
}
