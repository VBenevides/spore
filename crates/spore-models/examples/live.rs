use spore_models::{auth::Secret, http::*, *};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let anthropic = std::env::args().nth(1).as_deref() == Some("anthropic");
    let (kind, variable, model) = if anthropic {
        (Kind::Anthropic, "ANTHROPIC_API_KEY", "claude-sonnet-4-6")
    } else {
        (Kind::OpenAi, "OPENAI_API_KEY", "gpt-4.1")
    };
    let key = std::env::var(variable)
        .map_err(|_| format!("Set {variable} before this opt-in network check"))?;
    let provider = HttpProvider::new(kind, model, Secret::new(key), None, None)?;
    let (tx, mut rx) = mpsc::channel(16);
    let printer = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                ModelEvent::Activity(activity) => println!("[{activity:?}]"),
                ModelEvent::Route { model, .. } => println!("[route {model}]"),
                ModelEvent::RequestSent => println!("[request sent]"),
                ModelEvent::ResponseHeaders {
                    status,
                    retries,
                    headers,
                } => println!("[response {status} retries={retries} headers={headers:?}]"),
                ModelEvent::FirstResponse => {}
                ModelEvent::TextDelta(text) => print!("{text}"),
                ModelEvent::ReasoningDelta(text) => print!("[thinking] {text}"),
                ModelEvent::ToolCallReady(call) => {
                    println!("\n[tool ready] {} {}", call.name, call.arguments)
                }
            }
        }
    });
    let result = provider
        .stream(
            Request {
                system: "Reply briefly.".into(),
                messages: vec![Message::user("Reply with the word ready.")].into(),
                tools: vec![],
                max_output_tokens: 32,
            },
            tx,
            CancellationToken::new(),
        )
        .await;
    printer.await?;
    println!();
    result?;
    Ok(())
}
