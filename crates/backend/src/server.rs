use axum::{Router, routing};
use tokio::net::TcpListener;
use tower_http::services::ServeDir;

use crate::{Result, state::AppState};

pub async fn run(state: AppState) -> Result<()> {
    // Web Server
    let api_routes = Router::new()
        .route("/", routing::get(|| async { "Hello, World!" }))
        .with_state(state.clone());
    let server = Router::new()
        .nest("/api", api_routes)
        .fallback_service(ServeDir::new("crates/frontend/dist"));
    let listener = TcpListener::bind("0.0.0.0:3400").await.unwrap();
    axum::serve(listener, server.into_make_service())
        .await
        .unwrap();

    Ok(())
}
