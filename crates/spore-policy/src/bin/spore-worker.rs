#[tokio::main]
async fn main() {
    if let Err(error) = spore_policy::bubblewrap::worker_main().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
