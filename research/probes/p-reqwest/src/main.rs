use futures::StreamExt;

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        if std::env::var("RUN").is_ok() {
            let c = reqwest::Client::builder().build().unwrap();
            let resp = c
                .post("https://example.invalid/v1/chat/completions")
                .json(&serde_json::json!({"model": "probe"}))
                .send()
                .await
                .unwrap();
            println!("{}", resp.status());
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                println!("chunk {} bytes", chunk.map(|c| c.len()).unwrap_or(0));
            }
        } else {
            println!("reqwest ready");
        }
    });
}
