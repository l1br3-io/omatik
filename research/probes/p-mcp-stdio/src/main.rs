use clap::Parser;
use rmcp::service::{RoleClient, serve_client};

#[derive(Parser, Debug)]
struct Args {
    #[arg(default_value = "hi")]
    prompt: String,
}

async fn mcp_probe() -> Option<()> {
    let transport =
        rmcp::transport::TokioChildProcess::new(tokio::process::Command::new("cat")).ok()?;
    let svc = serve_client((), transport).await.ok()?;
    let _peer: rmcp::service::Peer<RoleClient> = svc.peer().clone();
    Some(())
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _cfg: toml::Value = toml::from_str("a = 1\n")?;
    let _tool = rmcp::model::Tool::new(
        "ping".to_string(),
        "probe",
        std::sync::Arc::new(rmcp::model::JsonObject::new()),
    );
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
            let _ = mcp_probe().await;
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            axum::serve(l, app).await.unwrap();
        } else {
            println!("light stack + MCP over child processes ready: prompt={}", args.prompt);
        }
    });
    Ok(())
}
