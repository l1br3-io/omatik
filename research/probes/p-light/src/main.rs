use clap::Parser;

#[derive(Parser, Debug)]
struct Args {
    #[arg(default_value = "hi")]
    prompt: String,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _cfg: toml::Value = toml::from_str("a = 1\n")?;
    let agent: ureq::Agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().build());
    let app = axum::Router::new().route(
        "/events",
        axum::routing::get(|| async {
            axum::response::Sse::new(futures::stream::iter(vec![Ok::<
                axum::response::sse::Event,
                std::convert::Infallible,
            >(
                axum::response::sse::Event::default().data("x"),
            )]))
        }),
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        if std::env::var("RUN").is_ok() {
            let _ = agent.get("https://example.invalid/v1").call();
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            axum::serve(l, app).await.unwrap();
        } else {
            println!("light stack ready: prompt={}", args.prompt);
        }
    });
    Ok(())
}
