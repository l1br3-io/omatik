use rmcp::service::{serve_client, RoleClient};

fn main() {
    let _tool = rmcp::model::Tool::new(
        "ping".to_string(),
        "probe",
        std::sync::Arc::new(rmcp::model::JsonObject::new()),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        if std::env::var("RUN").is_ok() {
            let transport = rmcp::transport::StreamableHttpClientTransport::from_uri("http://127.0.0.1:9");
            let svc = serve_client((), transport).await.expect("connect");
            let _peer: rmcp::service::Peer<RoleClient> = svc.peer().clone();
        } else {
            println!("rmcp types ready");
        }
    });
}
