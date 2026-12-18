use std::collections::HashSet;
use std::error::Error;
use std::fmt::Debug;
use std::fmt::{self, Display};
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use axum::body::Body;
use axum::extract::{self, Extension, FromRequestParts, Path, Query, State};
use axum::http::{
    Request, StatusCode,
    header::{self, HeaderMap},
    request::Parts,
};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{NaiveDate, Utc};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header,
};
use lambda_http::request::RequestContext;
use serde::de;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, error, warn};
use urlencoding::encode;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::calendar::{CalendarApi, GoogleCalendarApi};
use crate::email::RealEmailGateway;
use crate::error::{ConflictError, ValidationError};
use crate::logic::contact::{CaptchaVerifier, HcaptchaVerifier};
use crate::logic::jwks::{JwksFetcher, RealJwksFetcher};
use crate::logic::secrets::{SecretKey, SecretProvider};
use crate::logic::{calendar, contact, events, export, membership, news, tasks};
use crate::models::{
    Appointment, BookingResponse, ContactMessage, Email, Event, EventBooking, EventCounter,
    EventCustomField, EventEmail, EventId, EventType, LifecycleStatus, MembershipApplication,
    NewsSubscription, NewsTopic, PartialEvent, UnpaidEventBooking, VerifyPaymentResult,
};

pub(crate) struct ResponseError {
    err: anyhow::Error,
    response: Option<(StatusCode, String)>,
}

impl Error for ResponseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.err.source()
    }

    //TODO: what to do with backtrace
    // fn backtrace(&self) -> Option<&std::backtrace::Backtrace> {
    //    self.err.backtrace()
    // }

    fn description(&self) -> &str {
        #[allow(deprecated)]
        self.err.description()
    }

    fn cause(&self) -> Option<&dyn Error> {
        #[allow(deprecated)]
        self.err.cause()
    }
}

impl Debug for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.err)
    }
}

impl Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.err)
    }
}

impl From<anyhow::Error> for ResponseError {
    fn from(err: anyhow::Error) -> ResponseError {
        if let Some(message) = err
            .downcast_ref::<ValidationError>()
            .map(|v| v.message.clone())
        {
            return ResponseError {
                err,
                response: Some((StatusCode::BAD_REQUEST, message)),
            };
        }
        if let Some(message) = err
            .downcast_ref::<ConflictError>()
            .map(|v| v.message.clone())
        {
            return ResponseError {
                err,
                response: Some((StatusCode::CONFLICT, message)),
            };
        }
        ResponseError {
            err,
            response: None,
        }
    }
}

impl IntoResponse for ResponseError {
    fn into_response(self) -> Response {
        if self.response.is_some() {
            warn!("{:?}", self.err);
        } else {
            error!("{:?}", self);
        }

        self.response
            .unwrap_or_else(|| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "An internal error occurred. Please try again later.".to_string(),
                )
            })
            .into_response()
    }
}

pub(crate) struct ClientIp(pub(crate) Option<IpAddr>);

impl<S> FromRequestParts<S> for ClientIp
where
    S: Send + Sync,
{
    type Rejection = ResponseError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        if let Some(ctx) = parts.extensions.get::<RequestContext>() {
            let source_ip = match ctx {
                RequestContext::ApiGatewayV2(ctx) => ctx.http.source_ip.as_deref(),
                _ => None,
            };

            if let Some(ip_str) = source_ip
                && let Ok(ip) = ip_str.parse::<IpAddr>()
            {
                debug!("Extracted client IP: {}", ip);
                return Ok(ClientIp(Some(ip)));
            }
        }

        Ok(ClientIp(None))
    }
}

pub(crate) async fn router(pg_pool: PgPool, secrets: Arc<dyn SecretProvider>) -> Result<Router> {
    let jwks_fetcher: Arc<dyn JwksFetcher> = Arc::new(RealJwksFetcher::new());

    let email_sender = RealEmailGateway::new(secrets.clone());
    let calendar_api = Arc::new(GoogleCalendarApi::new(secrets.clone()));
    let captcha_secret = secrets.get(SecretKey::CaptchaSecret).await?;
    let captcha_verifier = Arc::new(HcaptchaVerifier::new(captcha_secret));

    let state = AppState {
        pg_pool,
        jwks_fetcher,
        allowed_emails: vec![
            "fitness@sv-eutingen.de".to_string(),
            "events@sv-eutingen.de".to_string(),
        ],
        allowed_domain: "sv-eutingen.de".to_string(),
        task_api_key: secrets.get(SecretKey::TaskApiKey).await?,
        session_secret: secrets.get(SecretKey::SessionSecret).await?,
        secrets,
        email_sender,
        calendar_api,
        captcha_verifier,
    };

    Ok(with_app_state(composed_routes(), state))
}

/// Attaches [`AppState`] to the composed routes.
///
/// This is the only supported way to attach state: it also installs the
/// `Extension<AppState>` layer that `from_fn` middleware reads at request
/// time. Calling [`Router::with_state`] directly skips that layer, so both
/// middlewares fail to extract the state and answer `500 Internal Server
/// Error`.
fn with_app_state(router: Router<AppState>, state: AppState) -> Router {
    router.layer(Extension(state.clone())).with_state(state)
}

/// Declares the routes covered by the OpenAPI spec without attaching state.
/// Handlers are registered through [`routes!`] so the spec and the served
/// routes cannot drift apart.
fn spec_routes() -> OpenApiRouter<AppState> {
    let mut router = OpenApiRouter::new().nest(
        "/api",
        OpenApiRouter::new()
            .nest(
                "/events",
                OpenApiRouter::new()
                    .routes(routes!(events))
                    .routes(routes!(custom_fields))
                    .routes(routes!(counter))
                    .routes(routes!(booking))
                    .routes(routes!(prebooking))
                    .routes(routes!(prebooking_iban)),
            )
            .nest(
                "/news",
                OpenApiRouter::new()
                    .routes(routes!(subscribe))
                    .routes(routes!(unsubscribe)),
            )
            .nest("/contact", OpenApiRouter::new().routes(routes!(message)))
            .nest(
                "/calendar",
                OpenApiRouter::new()
                    .routes(routes!(appointments))
                    .routes(routes!(notifications)),
            )
            .nest(
                "/membership",
                OpenApiRouter::new().routes(routes!(membership_application)),
            )
            .nest(
                "/auth",
                OpenApiRouter::new().routes(routes!(exchange_session)),
            )
            .nest(
                "/admin",
                OpenApiRouter::new()
                    .nest(
                        "/events",
                        OpenApiRouter::new()
                            .routes(routes!(admin_events))
                            .routes(routes!(update))
                            .routes(routes!(delete_event))
                            .routes(routes!(export_sepa_xml))
                            .nest(
                                "/booking",
                                OpenApiRouter::new()
                                    .routes(routes!(update_event_booking))
                                    .routes(routes!(cancel_event_booking))
                                    .routes(routes!(export_event_bookings))
                                    .routes(routes!(export_event_participants_list)),
                            )
                            .nest(
                                "/payments",
                                OpenApiRouter::new()
                                    .routes(routes!(verify_payments))
                                    .routes(routes!(unpaid_bookings)),
                            ),
                    )
                    .nest("/contact", OpenApiRouter::new().routes(routes!(emails)))
                    .nest("/news", OpenApiRouter::new().routes(routes!(subscribers)))
                    .layer(axum::middleware::from_fn(auth_middleware_fn)),
            ),
    );
    // Contract version, independent of the crate version: the artifact only
    // changes when the published API changes.
    router.get_openapi_mut().info = utoipa::openapi::Info::new("SVE Backend API", "1.0.0");
    router
}

/// Builds the OpenAPI document without any state or I/O.
#[cfg(test)]
fn spec_openapi() -> utoipa::openapi::OpenApi {
    spec_routes().into_openapi()
}

/// Routes intentionally excluded from the spec: internal cron tasks.
fn non_spec_routes() -> Router<AppState> {
    Router::new()
        .nest("/api/tasks", task_routes())
        .nest("/api/admin/tasks", admin_task_routes())
}

fn task_routes() -> Router<AppState> {
    Router::new()
        .route("/check_email_connectivity", get(check_email_connectivity))
        .route("/renew_calendar_watch", get(renew_calendar_watch))
        .route("/send_event_reminders", get(send_event_reminders))
        .route(
            "/send_manager_event_reminders",
            get(send_manager_event_reminders),
        )
        .route("/close_finished_events", get(close_finished_events))
        .layer(axum::middleware::from_fn(api_key_middleware_fn))
}

fn admin_task_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/send_payment_reminders/{event_type}",
            get(send_payment_reminders),
        )
        .route(
            "/send_participation_confirmation/{event_id}",
            get(send_participation_confirmation),
        )
        .layer(axum::middleware::from_fn(auth_middleware_fn))
}

/// Declares every API route and middleware layer without attaching state.
///
/// The returned router is incomplete: attach [`AppState`] with
/// [`with_app_state`] before serving it.
fn composed_routes() -> Router<AppState> {
    let (spec, openapi) = spec_routes().split_for_parts();
    let openapi = Arc::new(openapi);

    spec.route(
        "/api/openapi.json",
        get(move || {
            let openapi = openapi.clone();
            async move { Json(openapi.as_ref().clone()) }
        }),
    )
    .merge(non_spec_routes())
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Claims {
    email: String,
    hd: Option<String>, // Hosted domain (Google Workspace domain)
    exp: usize,
    iat: usize,
}

#[derive(Clone)]
struct AppState {
    pg_pool: PgPool,
    jwks_fetcher: Arc<dyn JwksFetcher>,
    allowed_emails: Vec<String>,
    allowed_domain: String,
    task_api_key: String,
    session_secret: String,
    secrets: Arc<dyn SecretProvider>,
    email_sender: RealEmailGateway,
    calendar_api: Arc<dyn CalendarApi>,
    captcha_verifier: Arc<dyn CaptchaVerifier>,
}

async fn auth_middleware_fn(
    Extension(state): Extension<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let auth_header = match req
        .headers()
        .get("Authorization")
        .and_then(|h| h.to_str().ok())
    {
        Some(h) => h,
        None => return (StatusCode::UNAUTHORIZED, "Missing Authorization header").into_response(),
    };

    let token = match auth_header.strip_prefix("Bearer ") {
        Some(t) => t,
        None => return (StatusCode::UNAUTHORIZED, "Invalid Authorization header").into_response(),
    };

    let claims = match verify_session_jwt(token, &state.session_secret) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Session JWT verification failed: {:?}", e);
            return (StatusCode::UNAUTHORIZED, "Invalid session token").into_response();
        }
    };

    if !authorize(&claims, &state.allowed_emails, &state.allowed_domain) {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    next.run(req).await
}

async fn api_key_middleware_fn(
    Extension(state): Extension<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let api_key = req.headers().get("x-api-key").and_then(|h| h.to_str().ok());

    match api_key {
        Some(key) if key == state.task_api_key => next.run(req).await,
        _ => (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
    }
}

// auth: session JWT exchange

#[derive(Deserialize, ToSchema)]
struct SessionExchangeRequest {
    google_token: String,
}

#[derive(Serialize, ToSchema)]
struct SessionExchangeResponse {
    token: String,
}

#[utoipa::path(
    post,
    path = "/session",
    tag = "auth",
    request_body = SessionExchangeRequest,
    responses(
        (status = 200, description = "Session token", body = SessionExchangeResponse),
        (status = 401, description = "Invalid Google token"),
        (status = 403, description = "Access denied")
    )
)]
async fn exchange_session(
    State(state): State<AppState>,
    Json(req): Json<SessionExchangeRequest>,
) -> Response {
    let claims = match verify_google_token(&req.google_token, &*state.jwks_fetcher).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Google token verification failed: {:?}", e);
            return (StatusCode::UNAUTHORIZED, "Invalid Google token").into_response();
        }
    };

    if !authorize(&claims, &state.allowed_emails, &state.allowed_domain) {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    match mint_session_jwt(&claims.email, claims.hd.as_deref(), &state.session_secret) {
        Ok(token) => Json(SessionExchangeResponse { token }).into_response(),
        Err(e) => {
            tracing::error!("Failed to mint session JWT: {:?}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, "Failed to issue session").into_response()
        }
    }
}

async fn verify_google_token(token: &str, fetcher: &dyn JwksFetcher) -> Result<Claims> {
    let header = decode_header(token)?;
    let kid = header.kid.ok_or_else(|| anyhow!("Missing kid in JWT"))?;

    let decoding_key = fetcher.fetch_certs(&kid).await?;

    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_aud = false;
    let token_data = decode::<Claims>(token, &decoding_key, &validation)?;
    Ok(token_data.claims)
}

fn mint_session_jwt(email: &str, hd: Option<&str>, secret: &str) -> Result<String> {
    let now = Utc::now().timestamp() as usize;
    let claims = Claims {
        email: email.to_string(),
        hd: hd.map(|s| s.to_string()),
        exp: now + 30 * 24 * 60 * 60,
        iat: now,
    };
    let encoding_key = EncodingKey::from_secret(secret.as_bytes())?;
    let token = jsonwebtoken::encode(&Header::new(Algorithm::HS256), &claims, &encoding_key)?;
    Ok(token)
}

fn verify_session_jwt(token: &str, secret: &str) -> Result<Claims> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_aud = false;
    validation.validate_exp = true;
    let token_data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes())?,
        &validation,
    )?;
    Ok(token_data.claims)
}

fn authorize(claims: &Claims, allowed_emails: &[String], allowed_domain: &str) -> bool {
    allowed_emails.contains(&claims.email) || claims.hd.as_deref() == Some(allowed_domain)
}

// events

pub(crate) fn deserialize_lifecycle_status_list<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<LifecycleStatus>>, D::Error>
where
    D: de::Deserializer<'de>,
{
    struct StringVecVisitor;

    impl de::Visitor<'_> for StringVecVisitor {
        type Value = Option<Vec<LifecycleStatus>>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter
                .write_str("a string containing a comma separated list of lifecycle status strings")
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            let mut list = Vec::new();
            for status in v.split(',') {
                list.push(LifecycleStatus::from_str(status).map_err(E::custom)?);
            }
            Ok(match list.len() {
                0 => None,
                _ => Some(list),
            })
        }
    }

    deserializer.deserialize_any(StringVecVisitor)
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct EventsQueryParams {
    beta: Option<bool>,
    /// Comma-separated lifecycle statuses
    #[serde(default, deserialize_with = "deserialize_lifecycle_status_list")]
    #[param(value_type = Option<String>)]
    status: Option<Vec<LifecycleStatus>>,
    subscribers: Option<bool>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EventCountersQueryParams {
    beta: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SubscribersQueryParams {
    topic: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct VerifyPaymentInput {
    csv: String,
    start_date: Option<NaiveDate>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct UpdateEventBookingQueryParams {
    update_payment: Option<bool>,
}

/// Binary file response used by the export endpoints.
#[allow(dead_code)]
#[derive(ToSchema)]
#[schema(value_type = String, format = Binary)]
struct BinaryResponse(Vec<u8>);

#[utoipa::path(
    get,
    path = "/",
    tag = "events",
    params(EventsQueryParams),
    responses((status = 200, description = "Public events", body = Vec<Event>))
)]
async fn events(
    State(state): State<AppState>,
    mut query: Query<EventsQueryParams>,
) -> Result<impl IntoResponse, ResponseError> {
    let events = events::get_events(
        &state.pg_pool,
        query.beta.take(),
        query.status.take(),
        Some(false), // Public endpoint never returns subscribers
        false,       // Public endpoint never returns private manager recipients
    )
    .await?;
    Ok(Json(events))
}

#[utoipa::path(
    get,
    path = "/",
    tag = "admin",
    params(EventsQueryParams),
    responses((status = 200, description = "All events", body = Vec<Event>))
)]
async fn admin_events(
    State(state): State<AppState>,
    query: Query<EventsQueryParams>,
) -> Result<impl IntoResponse, ResponseError> {
    let events = events::get_events(
        &state.pg_pool,
        query.beta,
        query.status.clone(),
        query.subscribers,
        true,
    )
    .await?;
    Ok(Json(events))
}

#[utoipa::path(
    get,
    path = "/custom_fields",
    tag = "events",
    responses((status = 200, description = "Event custom fields", body = Vec<EventCustomField>))
)]
async fn custom_fields(State(state): State<AppState>) -> Result<impl IntoResponse, ResponseError> {
    let custom_fields = events::get_all_custom_fields(&state.pg_pool).await?;
    Ok(Json(custom_fields))
}

#[utoipa::path(
    get,
    path = "/counter",
    tag = "events",
    params(EventCountersQueryParams),
    responses((status = 200, description = "Event booking counters", body = Vec<EventCounter>))
)]
async fn counter(
    State(state): State<AppState>,
    query: Query<EventCountersQueryParams>,
) -> Result<impl IntoResponse, ResponseError> {
    let event_counters = events::get_event_counters(&state.pg_pool, query.beta).await?;
    Ok(Json(event_counters))
}

#[utoipa::path(
    post,
    path = "/booking",
    tag = "events",
    request_body = EventBooking,
    responses(
        (status = 200, description = "Booking result", body = BookingResponse),
        (status = 400, description = "Invalid captcha token or booking data")
    )
)]
async fn booking(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    extract::Json(booking): extract::Json<EventBooking>,
) -> Result<impl IntoResponse, ResponseError> {
    validate_captcha_with_verifier(&booking.token, ip, &*state.captcha_verifier).await?;
    let response = events::booking(&state.pg_pool, booking, &state.email_sender).await;
    Ok(Json(response))
}

#[utoipa::path(
    get,
    path = "/prebooking/{hash}",
    tag = "events",
    params(("hash" = String, Path, description = "Prebooking link hash")),
    responses((status = 200, description = "Prebooking result", body = BookingResponse))
)]
async fn prebooking(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<impl IntoResponse, ResponseError> {
    let response = events::prebooking(&state.pg_pool, hash, &state.email_sender).await;
    Ok(Json(response))
}

#[derive(Deserialize, ToSchema)]
struct IbanPayload {
    #[schema(pattern = "^[A-Z]{2}[0-9]{2}[A-Z0-9]{1,30}$")]
    iban: String,
}

#[utoipa::path(
    post,
    path = "/prebooking/{hash}/iban",
    tag = "events",
    params(("hash" = String, Path, description = "Prebooking link hash")),
    request_body = IbanPayload,
    responses((status = 200, description = "Prebooking with IBAN result", body = BookingResponse))
)]
async fn prebooking_iban(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(payload): Json<IbanPayload>,
) -> Result<impl IntoResponse, ResponseError> {
    let response =
        events::prebook_with_iban(&state.pg_pool, &hash, payload.iban, &state.email_sender).await?;
    Ok(Json(response))
}

#[utoipa::path(
    post,
    path = "/update",
    tag = "admin",
    request_body = PartialEvent,
    responses((status = 200, description = "Updated event", body = Event))
)]
async fn update(
    State(state): State<AppState>,
    extract::Json(partial_event): extract::Json<PartialEvent>,
) -> Result<impl IntoResponse, ResponseError> {
    let event = events::update(&state.pg_pool, partial_event, &state.email_sender).await?;
    Ok(Json(event))
}

#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "admin",
    params(("id" = String, Path, description = "Hashid event id")),
    responses((status = 200, description = "Event deleted"))
)]
async fn delete_event(
    State(state): State<AppState>,
    Path(path): Path<EventId>,
) -> Result<impl IntoResponse, ResponseError> {
    events::delete(&state.pg_pool, path).await?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/verify",
    tag = "admin",
    request_body = VerifyPaymentInput,
    responses((status = 200, description = "Payment verification result", body = Vec<VerifyPaymentResult>))
)]
async fn verify_payments(
    State(state): State<AppState>,
    extract::Json(input): extract::Json<VerifyPaymentInput>,
) -> Result<impl IntoResponse, ResponseError> {
    Ok(Json(
        events::verify_payments(&state.pg_pool, input.csv, input.start_date).await?,
    ))
}

#[utoipa::path(
    get,
    path = "/unpaid/{event_type}",
    tag = "admin",
    params(("event_type" = EventType, Path, description = "Event type")),
    responses((status = 200, description = "Unpaid bookings", body = Vec<UnpaidEventBooking>))
)]
async fn unpaid_bookings(
    State(state): State<AppState>,
    Path(event_type): Path<EventType>,
) -> Result<impl IntoResponse, ResponseError> {
    Ok(Json(
        events::get_unpaid_bookings(&state.pg_pool, event_type).await?,
    ))
}

#[utoipa::path(
    patch,
    path = "/{id}",
    tag = "admin",
    params(
        ("id" = i32, Path, description = "Booking id"),
        UpdateEventBookingQueryParams
    ),
    responses(
        (status = 200, description = "Booking updated"),
        (status = 400, description = "Cannot update payment for SEPA bookings")
    )
)]
async fn update_event_booking(
    State(state): State<AppState>,
    Path(booking_id): Path<i32>,
    query: Query<UpdateEventBookingQueryParams>,
) -> Result<impl IntoResponse, ResponseError> {
    if let Some(update_payment) = query.update_payment {
        match events::update_payment(&state.pg_pool, booking_id, update_payment).await {
            Ok(()) => {}
            Err(e) => {
                if e.downcast_ref::<crate::models::SepaPaymentNotAllowed>()
                    .is_some()
                {
                    return Err(ResponseError {
                        err: e,
                        response: Some((
                            StatusCode::BAD_REQUEST,
                            "Cannot update payment for SEPA bookings".to_string(),
                        )),
                    });
                }
                return Err(e.into());
            }
        }
    }
    Ok(StatusCode::OK)
}

#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "admin",
    params(("id" = i32, Path, description = "Booking id")),
    responses((status = 200, description = "Booking cancelled"))
)]
async fn cancel_event_booking(
    State(state): State<AppState>,
    Path(booking_id): Path<i32>,
) -> Result<impl IntoResponse, ResponseError> {
    events::cancel_booking(&state.pg_pool, booking_id, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    get,
    path = "/export/{event_id}",
    tag = "admin",
    params(("event_id" = String, Path, description = "Hashid event id")),
    responses((
        status = 200,
        description = "Bookings export",
        body = BinaryResponse,
        content_type = "application/octet-stream"
    ))
)]
async fn export_event_bookings(
    State(state): State<AppState>,
    Path(event_id): Path<EventId>,
) -> Result<impl IntoResponse, ResponseError> {
    let (filename, bytes) = export::event_bookings(&state.pg_pool, event_id).await?;
    Ok(into_file_response(filename, bytes))
}

#[utoipa::path(
    get,
    path = "/participants_list/{event_id}",
    tag = "admin",
    params(("event_id" = String, Path, description = "Hashid event id")),
    responses((
        status = 200,
        description = "Participants list export",
        body = BinaryResponse,
        content_type = "application/octet-stream"
    ))
)]
async fn export_event_participants_list(
    State(state): State<AppState>,
    Path(event_id): Path<EventId>,
) -> Result<impl IntoResponse, ResponseError> {
    let (filename, bytes) = export::event_participants_list(&state.pg_pool, event_id).await?;
    Ok(into_file_response(filename, bytes))
}

#[utoipa::path(
    post,
    path = "/{id}/sepa_xml",
    tag = "admin",
    params(("id" = String, Path, description = "Hashid event id")),
    responses(
        (status = 200, description = "SEPA XML export", body = BinaryResponse, content_type = "application/xml"),
        (status = 400, description = "Event does not support SEPA direct debit"),
        (status = 409, description = "No bookings available for SEPA export"),
        (status = 422, description = "BIC lookup failed"),
        (status = 500, description = "SEPA configuration incomplete")
    )
)]
async fn export_sepa_xml(
    State(state): State<AppState>,
    Path(event_id): Path<EventId>,
) -> Result<impl IntoResponse, ResponseError> {
    use crate::models::SepaExportError;

    let (filename, xml) =
        match events::export_sepa_xml(&state.pg_pool, event_id, &*state.secrets).await {
            Ok(result) => result,
            Err(e) => {
                if let Some(sepa_err) = e.downcast_ref::<SepaExportError>() {
                    let status = match sepa_err {
                        SepaExportError::NotASepaEvent => StatusCode::BAD_REQUEST,
                        SepaExportError::NoBookingsAvailable => StatusCode::CONFLICT,
                        SepaExportError::BicLookupFailed(_) => StatusCode::UNPROCESSABLE_ENTITY,
                        SepaExportError::ConfigIncomplete => StatusCode::INTERNAL_SERVER_ERROR,
                    };
                    let message = e.to_string();
                    return Err(ResponseError {
                        err: e,
                        response: Some((status, message)),
                    });
                }
                return Err(e.into());
            }
        };

    Ok(Response::builder()
        .header("Content-Type", "application/xml")
        .header(
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", filename),
        )
        .body(Body::from(xml))
        .unwrap())
}

// news

#[utoipa::path(
    post,
    path = "/subscribe",
    tag = "news",
    request_body = NewsSubscription,
    responses(
        (status = 200, description = "Subscribed"),
        (status = 400, description = "Invalid captcha token or subscription data")
    )
)]
async fn subscribe(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    extract::Json(subscription): extract::Json<NewsSubscription>,
) -> Result<impl IntoResponse, ResponseError> {
    validate_captcha_with_verifier(&subscription.token, ip, &*state.captcha_verifier).await?;
    news::subscribe(&state.pg_pool, subscription, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/unsubscribe",
    tag = "news",
    request_body = NewsSubscription,
    responses(
        (status = 200, description = "Unsubscribed"),
        (status = 400, description = "Invalid captcha token or subscription data")
    )
)]
async fn unsubscribe(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    extract::Json(subscription): extract::Json<NewsSubscription>,
) -> Result<impl IntoResponse, ResponseError> {
    validate_captcha_with_verifier(&subscription.token, ip, &*state.captcha_verifier).await?;
    news::unsubscribe(&state.pg_pool, subscription).await?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    get,
    path = "/subscribers",
    tag = "admin",
    params(SubscribersQueryParams),
    responses((status = 200, description = "Subscriber email addresses", body = Vec<String>))
)]
async fn subscribers(
    State(state): State<AppState>,
    query: Query<SubscribersQueryParams>,
) -> Result<impl IntoResponse, ResponseError> {
    let topics: HashSet<NewsTopic> = query
        .topic
        .split(',')
        .filter_map(|s| NewsTopic::from_str(s).ok())
        .collect();
    let subscriptions = news::get_subscriptions(&state.pg_pool).await?;
    let emails: HashSet<_> = subscriptions
        .into_iter()
        .filter(|(topic, _)| topics.contains(topic))
        .flat_map(|(_, emails)| emails)
        .collect();
    Ok(Json(emails))
}

// calendar

#[utoipa::path(
    get,
    path = "/appointments",
    tag = "calendar",
    responses((status = 200, description = "Public calendar appointments", body = Vec<Appointment>))
)]
async fn appointments(State(state): State<AppState>) -> Result<impl IntoResponse, ResponseError> {
    let result = calendar::appointments(&*state.calendar_api).await?;
    Ok(Json(result))
}

#[utoipa::path(
    post,
    path = "/notifications",
    tag = "calendar",
    responses((status = 200, description = "Notification accepted"))
)]
async fn notifications(
    State(_state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ResponseError> {
    let header_key = "X-Goog-Channel-Id";
    let channel_id = headers.get(header_key);
    if let Some(channel_id) = channel_id {
        let hook = calendar::NetlifyDeployHook::new();
        match channel_id.to_str() {
            Ok(channel_id) => calendar::notifications(channel_id, &hook).await?,
            Err(e) => error!(
                "Could not parse header '{}' into a str: {:?}",
                header_key, e
            ),
        }
    } else {
        error!("Header '{}' has not been found in the request", header_key);
    }
    Ok(StatusCode::OK)
}

// contact

#[derive(Deserialize, Debug, ToSchema)]
struct EmailsBody {
    emails: Option<Vec<Email>>,
    event: Option<EventEmail>,
}

#[utoipa::path(
    post,
    path = "/message",
    tag = "contact",
    request_body = ContactMessage,
    responses(
        (status = 200, description = "Message sent"),
        (status = 400, description = "Invalid captcha token or message data")
    )
)]
async fn message(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(message): Json<ContactMessage>,
) -> Result<impl IntoResponse, ResponseError> {
    validate_captcha_with_verifier(&message.token, ip, &*state.captcha_verifier).await?;
    contact::message(message, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/emails",
    tag = "admin",
    request_body = EmailsBody,
    responses((status = 200, description = "Emails sent"))
)]
async fn emails(
    State(state): State<AppState>,
    extract::Json(body): extract::Json<EmailsBody>,
) -> Result<impl IntoResponse, ResponseError> {
    if let Some(emails) = body.emails {
        contact::emails(emails, &state.email_sender).await?;
    } else if let Some(event) = body.event {
        events::notifications::send_event_email(&state.pg_pool, event, &state.email_sender).await?;
    }
    Ok(StatusCode::OK)
}

// membership

#[utoipa::path(
    post,
    path = "/application",
    tag = "membership",
    request_body = MembershipApplication,
    responses(
        (status = 200, description = "Application submitted"),
        (status = 400, description = "Invalid captcha token or application data")
    )
)]
async fn membership_application(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    extract::Json(application): extract::Json<MembershipApplication>,
) -> Result<impl IntoResponse, ResponseError> {
    validate_captcha_with_verifier(&application.token, ip, &*state.captcha_verifier).await?;
    membership::application(&state.pg_pool, application, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

// tasks

async fn check_email_connectivity(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::check_email_connectivity(&state.email_sender).await;
    Ok(StatusCode::OK)
}

async fn renew_calendar_watch(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::renew_calendar_watch(&*state.calendar_api).await;
    Ok(StatusCode::OK)
}

async fn send_event_reminders(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::send_event_reminders(&state.pg_pool, &state.email_sender).await;
    Ok(StatusCode::OK)
}

async fn send_manager_event_reminders(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::send_manager_event_reminders(&state.pg_pool, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

async fn close_finished_events(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::close_finished_events(&state.pg_pool, &state.email_sender).await;
    Ok(StatusCode::OK)
}

async fn send_payment_reminders(
    State(state): State<AppState>,
    Path(event_type): Path<EventType>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::send_payment_reminders(&state.pg_pool, event_type, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

async fn send_participation_confirmation(
    State(state): State<AppState>,
    Path(event_id): Path<EventId>,
) -> Result<impl IntoResponse, ResponseError> {
    tasks::send_participation_confirmation(&state.pg_pool, event_id, &state.email_sender).await?;
    Ok(StatusCode::OK)
}

fn into_file_response(filename: String, bytes: Vec<u8>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", encode(&filename)),
        )],
        bytes,
    )
}

fn require_captcha_token(token: &Option<String>) -> Result<&str, ResponseError> {
    token.as_deref().ok_or_else(|| ResponseError {
        err: anyhow::anyhow!("No captcha token provided"),
        response: Some((StatusCode::BAD_REQUEST, "Captcha token is required.".into())),
    })
}

/// Validates the provided captcha token using the supplied verifier.
/// Returns Ok(()) if the captcha is valid, or a ResponseError if validation fails.
async fn validate_captcha_with_verifier(
    token: &Option<String>,
    client_ip: Option<IpAddr>,
    verifier: &dyn CaptchaVerifier,
) -> Result<(), ResponseError> {
    let token = require_captcha_token(token)?;

    verifier
        .verify(token, client_ip)
        .await
        .map_err(|e| match e {
            contact::CaptchaError::Invalid(err) => ResponseError {
                err,
                response: Some((StatusCode::BAD_REQUEST, "Invalid captcha token.".into())),
            },
            contact::CaptchaError::Internal(err) => ResponseError {
                err,
                response: Some((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Captcha validation failed.".into(),
                )),
            },
        })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use pretty_assertions::assert_eq;
    use serde::Serialize;
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    use crate::logic::contact::{CaptchaError, MockCaptchaVerifier};
    use crate::logic::jwks::FakeJwksFetcher;
    use crate::logic::jwks::generate_test_rsa_key;
    use crate::logic::secrets::MockSecretProvider;

    #[derive(Debug, Serialize)]
    struct GoogleClaimsForTest {
        email: String,
        hd: Option<String>,
        exp: usize,
        iat: usize,
    }

    fn test_secret() -> String {
        "test-secret-key-that-is-at-least-32-bytes!".to_string()
    }

    fn mint_google_token(
        encoding_key: &EncodingKey,
        email: &str,
        hd: Option<&str>,
        kid: &str,
    ) -> String {
        let now = Utc::now().timestamp() as usize;
        let claims = GoogleClaimsForTest {
            email: email.to_string(),
            hd: hd.map(|s| s.to_string()),
            exp: now + 3600,
            iat: now,
        };
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        jsonwebtoken::encode(&header, &claims, encoding_key).unwrap()
    }

    #[test]
    fn test_session_jwt_round_trip() {
        let secret = test_secret();
        let token =
            mint_session_jwt("admin@sv-eutingen.de", Some("sv-eutingen.de"), &secret).unwrap();
        let claims = verify_session_jwt(&token, &secret).unwrap();
        assert_eq!(claims.email, "admin@sv-eutingen.de");
        assert_eq!(claims.hd.as_deref(), Some("sv-eutingen.de"));
        assert!(claims.exp > claims.iat);
        assert_eq!(claims.exp - claims.iat, 30 * 24 * 60 * 60);
    }

    #[test]
    fn test_verify_rejects_expired_session_jwt() {
        let secret = test_secret();
        let claims = Claims {
            email: "admin@sv-eutingen.de".to_string(),
            hd: Some("sv-eutingen.de".to_string()),
            exp: 1,
            iat: 0,
        };
        let token = jsonwebtoken::encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(secret.as_bytes()).unwrap(),
        )
        .unwrap();
        assert!(verify_session_jwt(&token, &secret).is_err());
    }

    #[test]
    fn test_verify_rejects_bad_signature() {
        let secret = test_secret();
        let wrong_secret = "a-completely-different-secret-key!".to_string();
        let token =
            mint_session_jwt("admin@sv-eutingen.de", Some("sv-eutingen.de"), &secret).unwrap();
        assert!(verify_session_jwt(&token, &wrong_secret).is_err());
    }

    #[test]
    fn test_authorize_allows_allowlisted_email() {
        let claims = Claims {
            email: "fitness@sv-eutingen.de".to_string(),
            hd: None,
            exp: 0,
            iat: 0,
        };
        let allowed_emails = vec!["fitness@sv-eutingen.de".to_string()];
        assert!(authorize(&claims, &allowed_emails, "sv-eutingen.de"));
    }

    #[test]
    fn test_authorize_allows_matching_hosted_domain() {
        let claims = Claims {
            email: "someone@sv-eutingen.de".to_string(),
            hd: Some("sv-eutingen.de".to_string()),
            exp: 0,
            iat: 0,
        };
        let allowed_emails = vec!["fitness@sv-eutingen.de".to_string()];
        assert!(authorize(&claims, &allowed_emails, "sv-eutingen.de"));
    }

    #[test]
    fn test_authorize_rejects_unknown_email_and_mismatched_domain() {
        let claims = Claims {
            email: "random@example.com".to_string(),
            hd: Some("example.com".to_string()),
            exp: 0,
            iat: 0,
        };
        let allowed_emails = vec!["fitness@sv-eutingen.de".to_string()];
        assert!(!authorize(&claims, &allowed_emails, "sv-eutingen.de"));
    }

    #[tokio::test]
    async fn validate_captcha_with_verifier_returns_ok_when_verifier_accepts() {
        let mut mock = MockCaptchaVerifier::new();
        mock.expect_verify()
            .withf(|token, ip| {
                token == "valid-token" && ip == &Some("127.0.0.1".parse::<IpAddr>().unwrap())
            })
            .times(1)
            .returning(|_, _| Ok(()));

        let result = validate_captcha_with_verifier(
            &Some("valid-token".to_string()),
            Some("127.0.0.1".parse().unwrap()),
            &mock,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn validate_captcha_with_verifier_returns_bad_request_when_verifier_says_invalid() {
        let mut mock = MockCaptchaVerifier::new();
        mock.expect_verify()
            .withf(|token, ip| {
                token == "invalid-token" && ip == &Some("127.0.0.1".parse::<IpAddr>().unwrap())
            })
            .times(1)
            .returning(|_, _| Err(CaptchaError::Invalid(anyhow::anyhow!("captcha invalid"))));

        let result = validate_captcha_with_verifier(
            &Some("invalid-token".to_string()),
            Some("127.0.0.1".parse().unwrap()),
            &mock,
        )
        .await;
        let err = result.expect_err("expected error");
        assert_eq!(
            err.response,
            Some((StatusCode::BAD_REQUEST, "Invalid captcha token.".into()))
        );
    }

    #[tokio::test]
    async fn validate_captcha_with_verifier_returns_internal_error_on_verifier_internal_failure() {
        let mut mock = MockCaptchaVerifier::new();
        mock.expect_verify()
            .withf(|token, ip| {
                token == "any-token" && ip == &Some("127.0.0.1".parse::<IpAddr>().unwrap())
            })
            .times(1)
            .returning(|_, _| {
                Err(CaptchaError::Internal(anyhow::anyhow!(
                    "request build failed"
                )))
            });

        let result = validate_captcha_with_verifier(
            &Some("any-token".to_string()),
            Some("127.0.0.1".parse().unwrap()),
            &mock,
        )
        .await;
        let err = result.expect_err("expected error");
        assert_eq!(
            err.response,
            Some((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Captcha validation failed.".into()
            ))
        );
    }

    #[tokio::test]
    async fn validate_captcha_with_verifier_returns_bad_request_when_token_missing() {
        let mock = MockCaptchaVerifier::new();

        let result = validate_captcha_with_verifier(&None, None, &mock).await;
        let err = result.expect_err("expected error");
        assert_eq!(
            err.response,
            Some((StatusCode::BAD_REQUEST, "Captcha token is required.".into()))
        );
    }

    #[tokio::test]
    async fn verify_google_token_valid_token_succeeds() {
        let (decoding_key, encoding_key) = generate_test_rsa_key();
        let kid = "test-kid-1";
        let token = mint_google_token(
            &encoding_key,
            "admin@sv-eutingen.de",
            Some("sv-eutingen.de"),
            kid,
        );

        let fetcher = FakeJwksFetcher::new();
        fetcher.add_key(kid, decoding_key).await;

        let claims = verify_google_token(&token, &fetcher).await.unwrap();
        assert_eq!(claims.email, "admin@sv-eutingen.de");
        assert_eq!(claims.hd.as_deref(), Some("sv-eutingen.de"));
    }

    #[tokio::test]
    async fn verify_google_token_unknown_kid_returns_error() {
        let (_decoding_key, encoding_key) = generate_test_rsa_key();
        let token = mint_google_token(&encoding_key, "admin@sv-eutingen.de", None, "known-kid");

        let fetcher = FakeJwksFetcher::new();

        let result = verify_google_token(&token, &fetcher).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Unknown kid"),
            "expected 'Unknown kid' in error, got: {err}"
        );
    }

    #[tokio::test]
    async fn verify_google_token_cache_refresh_simulated_by_fake_recovery() {
        let (decoding_key, encoding_key) = generate_test_rsa_key();
        let kid = "refreshed-kid";
        let token = mint_google_token(&encoding_key, "admin@sv-eutingen.de", None, kid);

        let fetcher = FakeJwksFetcher::new();

        let result = verify_google_token(&token, &fetcher).await;
        assert!(result.is_err(), "first call should fail (cache miss)");

        fetcher.add_key(kid, decoding_key).await;

        let claims = verify_google_token(&token, &fetcher).await.unwrap();
        assert_eq!(claims.email, "admin@sv-eutingen.de");
    }

    #[tokio::test]
    async fn verify_google_token_fetcher_error_propagates() {
        let (_decoding_key, encoding_key) = generate_test_rsa_key();
        let token = mint_google_token(&encoding_key, "admin@sv-eutingen.de", None, "some-kid");

        let fetcher = FakeJwksFetcher::new();
        fetcher
            .set_next_call_error("simulated network failure")
            .await;

        let result = verify_google_token(&token, &fetcher).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("simulated network failure"),
            "expected network failure in error, got: {err}"
        );
    }

    fn placeholder_state() -> AppState {
        let secrets: Arc<dyn SecretProvider> = Arc::new(MockSecretProvider::new());

        AppState {
            pg_pool: PgPoolOptions::new()
                .connect_lazy("postgres://placeholder@localhost/placeholder")
                .expect("placeholder database URL should parse"),
            jwks_fetcher: Arc::new(FakeJwksFetcher::new()),
            allowed_emails: vec!["fitness@sv-eutingen.de".to_string()],
            allowed_domain: "sv-eutingen.de".to_string(),
            task_api_key: "placeholder-task-api-key".to_string(),
            session_secret: test_secret(),
            secrets: secrets.clone(),
            email_sender: RealEmailGateway::new(secrets.clone()),
            calendar_api: Arc::new(GoogleCalendarApi::new(secrets)),
            captcha_verifier: Arc::new(MockCaptchaVerifier::new()),
        }
    }

    async fn status(app: &Router, path: &str) -> StatusCode {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn composed_router_has_expected_routes_without_live_state() {
        let app = with_app_state(composed_routes(), placeholder_state());

        // The spec is served without state.
        assert_eq!(status(&app, "/api/openapi.json").await, StatusCode::OK);

        // API-key middleware resolves state at request time.
        assert_eq!(
            status(&app, "/api/tasks/check_email_connectivity").await,
            StatusCode::UNAUTHORIZED
        );

        // Admin routes are behind the auth middleware.
        assert_eq!(
            status(&app, "/api/admin/news/subscribers").await,
            StatusCode::UNAUTHORIZED
        );

        // A known public route is registered even for an unsupported method.
        assert_eq!(
            status(&app, "/api/contact/message").await,
            StatusCode::METHOD_NOT_ALLOWED
        );

        // Unknown paths still do not match.
        assert_eq!(
            status(&app, "/api/does-not-exist").await,
            StatusCode::NOT_FOUND
        );
    }

    const OPENAPI_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/openapi.json");

    fn serialize_openapi() -> String {
        let json = serde_json::to_string_pretty(&spec_openapi())
            .expect("generated OpenAPI spec should serialize");
        format!("{json}\n")
    }

    #[test]
    fn openapi_spec_matches_committed_artifact() {
        let generated = serialize_openapi();

        if std::env::var("UPDATE_OPENAPI").as_deref() == Ok("1") {
            std::fs::write(OPENAPI_PATH, generated).expect("openapi.json should be writable");
            return;
        }

        let committed =
            std::fs::read_to_string(OPENAPI_PATH).expect("committed openapi.json should exist");
        assert_eq!(
            committed, generated,
            "openapi.json is stale; regenerate it with `UPDATE_OPENAPI=1 cargo test openapi`"
        );
    }

    #[test]
    fn openapi_spec_covers_public_and_admin_routes() {
        let spec = spec_openapi();
        let paths = spec
            .paths
            .paths
            .keys()
            .map(String::as_str)
            .collect::<HashSet<_>>();

        let expected = [
            "/api/events",
            "/api/events/custom_fields",
            "/api/events/counter",
            "/api/events/booking",
            "/api/events/prebooking/{hash}",
            "/api/events/prebooking/{hash}/iban",
            "/api/news/subscribe",
            "/api/news/unsubscribe",
            "/api/contact/message",
            "/api/calendar/appointments",
            "/api/calendar/notifications",
            "/api/membership/application",
            "/api/auth/session",
            "/api/admin/events",
            "/api/admin/events/update",
            "/api/admin/events/{id}",
            "/api/admin/events/{id}/sepa_xml",
            "/api/admin/events/booking/{id}",
            "/api/admin/events/booking/export/{event_id}",
            "/api/admin/events/booking/participants_list/{event_id}",
            "/api/admin/events/payments/verify",
            "/api/admin/events/payments/unpaid/{event_type}",
            "/api/admin/contact/emails",
            "/api/admin/news/subscribers",
        ];
        assert_eq!(paths.len(), expected.len());
        for path in expected {
            assert!(paths.contains(path), "missing path {path}");
        }

        assert!(
            !paths.iter().any(|path| path.contains("/tasks")),
            "internal task routes leaked into the spec"
        );
    }

    #[test]
    fn openapi_spec_encodes_wire_formats() {
        let spec = serde_json::to_value(spec_openapi()).expect("spec should serialize");

        for path in [
            "/api/events",
            "/api/events/counter",
            "/api/admin/news/subscribers",
        ] {
            let params = spec["paths"][path]["get"]["parameters"]
                .as_array()
                .unwrap_or_else(|| panic!("{path} should have query parameters"));
            for param in params {
                assert_eq!(
                    param["in"], "query",
                    "{} on {path} must be a query parameter",
                    param["name"]
                );
            }
        }

        assert_eq!(
            spec["paths"]["/api/events"]["get"]["parameters"][1]["name"],
            "status"
        );
        assert_eq!(
            spec["paths"]["/api/events"]["get"]["parameters"][1]["schema"]["type"],
            "string"
        );

        assert_eq!(spec["components"]["schemas"]["EventId"]["type"], "string");
        assert_eq!(
            spec["components"]["schemas"]["Event"]["properties"]["price_member"]["type"],
            "string"
        );
        assert!(
            spec["components"]["schemas"]["MembershipApplication"]["properties"]
                .get("start_date")
                .is_none(),
            "start_date must stay out of the schema"
        );
        assert_eq!(
            spec["components"]["schemas"]["BinaryResponse"]["format"],
            "binary"
        );
    }

    #[test]
    fn openapi_spec_pins_enforced_wire_formats() {
        let spec = serde_json::to_value(spec_openapi()).expect("spec should serialize");
        let schemas = &spec["components"]["schemas"];

        // These pin the canonical forms consumers should send, not full
        // validity: calendar dates and IBAN checksums stay in parse_birthday
        // and validate_iban, whose parsers are more lenient on input.
        let birthday = r"^\d{2}\.\d{2}\.\d{4}$";
        assert_eq!(
            schemas["MembershipApplication"]["properties"]["birthday"]["pattern"], birthday,
            "applicant birthday must carry the TT.MM.JJJJ wire format"
        );
        assert_eq!(
            schemas["MembershipFamilyMember"]["properties"]["birthday"]["pattern"], birthday,
            "family member birthday must carry the TT.MM.JJJJ wire format"
        );

        let iban = r"^[A-Z]{2}[0-9]{2}[A-Z0-9]{1,30}$";
        for (schema, property) in [
            ("MembershipApplication", "iban"),
            ("EventBooking", "iban"),
            ("IbanPayload", "iban"),
        ] {
            assert_eq!(
                schemas[schema]["properties"][property]["pattern"], iban,
                "{schema}.{property} must carry the electronic IBAN wire format"
            );
        }
    }
}
