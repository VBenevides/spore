fn main() {
    if std::env::args().nth(1).as_deref() == Some("--document-worker") {
        spore_policy::document_worker_main();
        return;
    }
    execution_main();
}

#[tokio::main]
async fn execution_main() {
    if let Err(error) = spore_policy::bubblewrap::worker_main().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
