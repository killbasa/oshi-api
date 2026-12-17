mod api;
mod colors;
mod config;
mod pages;
mod scheduler;
mod sqlite;
mod time;
mod utils;
mod youtube;

use anyhow::Result;
use axum::{
    Router,
    extract::Query,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Redirect,
    routing::get,
};
use config::CONFIG;
use dotenvy::dotenv;
use pages::{PageContext, Pages, Render};
use reqwest::{
    Method,
    header::{ACCEPT, USER_AGENT},
};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    str::FromStr,
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};
use tower_http::cors;
use utils::is_term;

enum ResponseFormat {
    Text,
    Json,
    Browser,
}

fn negotiate(headers: &HeaderMap) -> ResponseFormat {
    let user_agent = headers.get(USER_AGENT);

    if let Some(val) = headers.get(ACCEPT)
        && let Ok(s) = val.to_str()
    {
        if s.contains("application/json") {
            return ResponseFormat::Json;
        }
        if s.contains("text/plain") || is_term(user_agent) {
            return ResponseFormat::Text;
        }
    }

    if is_term(user_agent) {
        return ResponseFormat::Text;
    }

    ResponseFormat::Browser
}

const CACHE_CONTROL_VALUE: HeaderValue = HeaderValue::from_static("public, max-age=60");
const VARY_VALUE: HeaderValue = HeaderValue::from_static("accept, user-agent");
const JSON_HEADER: HeaderValue = HeaderValue::from_static("application/json");
const TEXT_HEADER: HeaderValue = HeaderValue::from_static("text/plain; charset=utf-8");

#[tokio::main]
async fn main() -> Result<()> {
    dotenv().ok();
    tracing_subscriber::fmt().with_max_level(CONFIG.server.log_level).init();

    sqlite::init_db();
    scheduler::init_scheduler().await.expect("failed to init scheduler");

    let cors = cors::CorsLayer::new() //
        .allow_methods([Method::GET])
        .allow_origin(cors::Any);

    let router = Router::new()
        .fallback(Redirect::temporary(&CONFIG.browser_redirect))
        .route("/health", get(get_health))
        .route("/", get(get_root))
        .route("/list", get(get_list))
        .layer(cors);

    let host = IpAddr::from_str(&CONFIG.server.host).expect("invalid host");
    let socket = SocketAddr::from((host, CONFIG.server.port));
    let listener = TcpListener::bind(&socket).await?;

    tracing::info!("listening on http://{}", &socket);

    axum::serve(
        listener, //
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    tracing::info!("shut down");

    Ok(())
}

async fn shutdown_signal() {
    let mut terminate = signal(SignalKind::terminate()).expect("failed to listen for SIGTERM");

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = terminate.recv() => {},
    }

    tracing::info!("shutting down");
}

async fn render(
    page: Pages,
    format: ResponseFormat,
    ctx: PageContext,
    mut res_headers: HeaderMap,
) -> (StatusCode, HeaderMap, String) {
    let (content, content_type) = match format {
        ResponseFormat::Json => (page.render_json(ctx).await, JSON_HEADER),
        _ => (page.render_text(ctx).await, TEXT_HEADER),
    };

    match content {
        Ok(content) => {
            res_headers.insert(header::CACHE_CONTROL, CACHE_CONTROL_VALUE);
            res_headers.insert(header::CONTENT_TYPE, content_type);

            (StatusCode::OK, res_headers, content)
        }
        Err(e) => {
            tracing::error!("failed to render {:?}: {:#}", page, e);

            (StatusCode::INTERNAL_SERVER_ERROR, res_headers, "internal server error".to_string())
        }
    }
}

// GET /health
async fn get_health() -> StatusCode {
    StatusCode::OK
}

// GET /
async fn get_root(
    query: Query<HashMap<String, String>>,
    req_headers: HeaderMap,
) -> impl axum::response::IntoResponse {
    let mut res_headers = HeaderMap::new();
    res_headers.insert(header::VARY, VARY_VALUE);

    match negotiate(&req_headers) {
        ResponseFormat::Browser => {
            res_headers.insert(header::LOCATION, CONFIG.browser_redirect.parse().unwrap());
            (StatusCode::TEMPORARY_REDIRECT, res_headers, "Redirecting to GitHub...".to_string())
        }
        format => {
            let channel_id = match query.get("oshi") {
                None => "all".to_string(),
                Some(alias) => match CONFIG.oshi.get(alias) {
                    Some(id) => id.clone(),
                    None => {
                        let (content, content_type) = match format {
                            ResponseFormat::Json => (
                                serde_json::json!({"error": "that channel is not tracked"})
                                    .to_string(),
                                JSON_HEADER,
                            ),
                            _ => ("that channel is not tracked\n".to_string(), TEXT_HEADER),
                        };

                        res_headers.insert(header::CACHE_CONTROL, CACHE_CONTROL_VALUE);
                        res_headers.insert(header::CONTENT_TYPE, content_type);

                        return (StatusCode::NOT_FOUND, res_headers, content);
                    }
                },
            };

            let ctx = PageContext { channel_id: Some(channel_id) };

            render(Pages::Root, format, ctx, res_headers).await
        }
    }
}

// GET /list
async fn get_list(req_headers: HeaderMap) -> impl axum::response::IntoResponse {
    let mut res_headers = HeaderMap::new();
    res_headers.insert(header::VARY, VARY_VALUE);

    match negotiate(&req_headers) {
        ResponseFormat::Browser => {
            res_headers.insert(header::LOCATION, CONFIG.browser_redirect.parse().unwrap());
            (StatusCode::TEMPORARY_REDIRECT, res_headers, "Redirecting to GitHub...".to_string())
        }
        format => {
            let ctx = PageContext { channel_id: None };

            render(Pages::List, format, ctx, res_headers).await
        }
    }
}
