#[macro_use]
extern crate base64_serde;

mod api;
mod calendar;
mod db;
mod email;
mod error;
mod logging;
mod logic;
mod models;
#[cfg(test)]
mod test_utils;
mod hashids {
    use std::sync::LazyLock;

    use harsh::{Error, Harsh};

    static HARSH: LazyLock<Harsh> = LazyLock::new(|| {
        Harsh::builder()
            .salt("#mehralseinverein")
            .length(10)
            .alphabet("abcdefghijklmnopqrstuvwxyz")
            .build()
            .unwrap()
    });

    pub(crate) fn encode(values: &[u64]) -> String {
        HARSH.encode(values)
    }

    pub(crate) fn decode<T: AsRef<str>>(input: T) -> Result<Vec<u64>, Error> {
        HARSH.decode(input)
    }
}

use std::{future::Future, pin::Pin, sync::Arc};

use axum::{http::HeaderValue, response::IntoResponse};
use http_body_util::BodyExt;
use lambda_http::Error;
use tower::{Layer, ServiceBuilder};
use tower_http::{
    cors::{Any, CorsLayer},
    trace::{DefaultOnRequest, DefaultOnResponse, MakeSpan, TraceLayer},
};
use tower_service::Service;
use tracing::{Level, Span};

use crate::logic::secrets::{ConsolidatedAwsSecretProvider, SecretProvider};

#[tokio::main]
async fn main() -> Result<(), Error> {
    dotenvy::dotenv().ok();

    logging::init();

    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Failed to install rustls crypto provider");

    let secrets: Arc<dyn SecretProvider> = Arc::new(ConsolidatedAwsSecretProvider::new());
    let pool = db::init_pool(&*secrets).await?;

    let app = api::router(pool, secrets).await?.layer(
        ServiceBuilder::new().layer(
            TraceLayer::new_for_http()
                .make_span_with(RequestSpan)
                .on_request(DefaultOnRequest::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        ),
    );

    if cfg!(debug_assertions) {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 8080));
        let listener = tokio::net::TcpListener::bind(&addr).await?;
        Ok(axum::serve(
            listener,
            app.layer(
                CorsLayer::new()
                    .allow_origin([
                        "http://localhost:4321".parse::<HeaderValue>().unwrap(),
                        "http://localhost:5173".parse::<HeaderValue>().unwrap(),
                    ])
                    .allow_methods(Any)
                    .allow_headers(Any),
            )
            .into_make_service(),
        )
        .await?)
    } else {
        let app = ServiceBuilder::new().layer(LambdaLayer).service(app);

        Ok(lambda_http::run(app).await?)
    }
}

/// Request span for the HTTP trace layer.
///
/// Replaces the default span so only the path is logged: query strings add
/// noise, and the path is where the prebooking capability hash travels.
#[derive(Clone, Copy, Debug)]
struct RequestSpan;

impl<B> MakeSpan<B> for RequestSpan {
    fn make_span(&mut self, request: &axum::http::Request<B>) -> Span {
        tracing::info_span!(
            "request",
            method = %request.method(),
            uri = %loggable_path(request.uri().path()),
        )
    }
}

/// Path without query string, with the prebooking hash masked.
fn loggable_path(path: &str) -> String {
    let Some((prefix, rest)) = path.split_once("/prebooking/") else {
        return path.to_string();
    };

    let suffix = rest.find('/').map_or("", |index| &rest[index..]);
    format!("{prefix}/prebooking/{{hash}}{suffix}")
}

#[derive(Clone, Copy)]
pub struct LambdaLayer;

impl<S> Layer<S> for LambdaLayer {
    type Service = LambdaService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        LambdaService { inner }
    }
}

pub struct LambdaService<S> {
    inner: S,
}

impl<S> Service<lambda_http::Request> for LambdaService<S>
where
    S: Service<axum::http::Request<axum::body::Body>>,
    S::Response: axum::response::IntoResponse + Send + 'static,
    S::Error: std::error::Error + Send + Sync + 'static,
    S::Future: Send + 'static,
{
    type Response = lambda_http::Response<lambda_http::Body>;
    type Error = lambda_http::Error;
    type Future =
        Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, req: lambda_http::Request) -> Self::Future {
        let (parts, body) = req.into_parts();
        let body = match body {
            lambda_http::Body::Empty => axum::body::Body::default(),
            lambda_http::Body::Text(t) => t.into(),
            lambda_http::Body::Binary(v) => v.into(),
            _ => axum::body::Body::default(),
        };

        let request = axum::http::Request::from_parts(parts, body);

        let fut = self.inner.call(request);
        let fut = async move {
            let resp = fut.await?;
            let (parts, body) = resp.into_response().into_parts();
            let bytes = body.collect().await?.to_bytes();
            let bytes: &[u8] = &bytes;
            let resp: hyper::Response<lambda_http::Body> = match std::str::from_utf8(bytes) {
                Ok(s) => hyper::Response::from_parts(parts, s.into()),
                Err(_) => hyper::Response::from_parts(parts, bytes.into()),
            };
            Ok(resp)
        };

        Box::pin(fut)
    }
}

#[cfg(test)]
mod tests {
    use super::loggable_path;

    #[test]
    fn keeps_plain_paths() {
        assert_eq!(loggable_path("/api/events/counter"), "/api/events/counter");
        assert_eq!(loggable_path("/"), "/");
    }

    #[test]
    fn masks_the_prebooking_capability_hash() {
        assert_eq!(
            loggable_path("/api/events/prebooking/kbgpotgeav"),
            "/api/events/prebooking/{hash}"
        );
        assert_eq!(
            loggable_path("/api/events/prebooking/kbgpotgeav/iban"),
            "/api/events/prebooking/{hash}/iban"
        );
    }
}
