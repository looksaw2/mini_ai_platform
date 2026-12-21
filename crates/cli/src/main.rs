#[tokio::main]
async fn main() {
    if std::env::var_os("MINI_AI_DISABLE_DOTENV").is_none() {
        let _ = dotenvy::dotenv();
    }
    if let Err(error) = mini_ai_cli::run(std::env::args().skip(1)).await {
        eprintln!("mini-ai: {error}");
        std::process::exit(1);
    }
}
