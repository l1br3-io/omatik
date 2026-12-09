use axum::{
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use futures::stream::Stream;
use std::convert::Infallible;

#[derive(serde::Deserialize)]
struct RunReq {
    prompt: String,
}

async fn events() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = futures::stream::iter(vec![
        Ok(Event::default().event("turn_started").data("{}")),
        Ok(Event::default().event("tool_call").data("{}")),
        Ok(Event::default().event("turn_completed").data("{}")),
    ]);
    Sse::new(s)
}

async fn run(Json(_r): Json<RunReq>) -> Json<serde_json::Value> {
    Json(serde_json::json!({"accepted": true}))
}

fn main() {
    let app = Router::new()
        .route("/events", get(events))
        .route("/run", post(run));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        if std::env::var("RUN").is_ok() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            axum::serve(listener, app).await.unwrap();
        } else {
            println!("router ready, routes=2");
        }
    });
}
