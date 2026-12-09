use clap::Parser;
use rmcp::service::{serve_client, RoleClient};
use rusqlite::Connection;

#[derive(Parser, Debug)]
struct Args {
    #[arg(default_value = "hi")]
    prompt: String,
}

async fn mcp_probe() -> Option<()> {
    let transport = rmcp::transport::StreamableHttpClientTransport::from_uri("http://127.0.0.1:9");
    let svc = serve_client((), transport).await.ok()?;
    let _peer: rmcp::service::Peer<RoleClient> = svc.peer().clone();
    Some(())
}

fn sqlite_probe() -> i64 {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT);
         INSERT INTO events (kind) VALUES ('turn_start');",
    )
    .unwrap();
    conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _cfg: toml::Value = toml::from_str("a = 1\n")?;
    let _tool = rmcp::model::Tool::new(
        "ping".to_string(),
        "probe",
        std::sync::Arc::new(rmcp::model::JsonObject::new()),
    );
    let n = sqlite_probe();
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
    touch_acp();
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
            println!("full stack ready: prompt={} events={n}", args.prompt);
        }
    });
    Ok(())
}

fn touch_acp() {
    use agent_client_protocol::{Error, Stdio};
    let _e = Error::new(-32702, "bad request");
    let _t: Option<Stdio> = None;
}
