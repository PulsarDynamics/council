//! Binary entry point for Council Desktop (`cargo run -p council-desktop`).

#![forbid(unsafe_code)]

fn main() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    council_desktop::run_app();
}
