//! Loopback axum + reqwest: the transport shape Phases 1+ depend on.
//!
//! Binds an ephemeral port, serves one route, calls it with a TLS-capable HTTP
//! client, and prints the round-trip time. Exits non-zero if anything is wrong,
//! so a script can use it as a gate.

use std::time::Instant;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "ok" }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::builder().build()?;
    let started = Instant::now();
    let body = client
        .get(format!("http://{addr}/health"))
        .send()
        .await?
        .text()
        .await?;
    let elapsed = started.elapsed();

    if body != "ok" {
        eprintln!("unexpected body: {body:?}");
        std::process::exit(1);
    }
    println!("loopback ok in {:.2} ms", elapsed.as_secs_f64() * 1000.0);

    server.abort();
    Ok(())
}