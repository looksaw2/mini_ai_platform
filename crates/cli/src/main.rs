#[tokio::main]
async fn main() {
    if std::env::var_os("MINI_AI_DISABLE_DOTENV").is_none() {
        let _ = dotenvy::dotenv();
    }
    if let Err(error) = mini_ai_cli::run(std::env::args().skip(1)).await {
        if let Some(exit) = error.downcast_ref::<mini_ai_cli::RemoteCommandExit>() {
            std::process::exit(exit.0.clamp(1, 255));
        }
        eprintln!("mini-ai: {error}");
        std::process::exit(1);
    }
}
