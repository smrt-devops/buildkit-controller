//! Request and response bodies of the HTTP API. JSON is camelCase.

use serde::{Deserialize, Serialize};

/// Largest accepted request body, in bytes.
pub const MAX_BODY_BYTES: usize = 16 * 1024;

/// The tunnel route, and the `endpoint` a client gets when the edge has no
/// `tcp://` endpoint: a path on the API base URL to open with `wss`.
pub const TUNNEL_PATH: &str = "/v1/tunnel";

/// `POST /v1/allocations` request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAllocationRequest {
    /// Pool namespace (DNS-1123 label).
    pub namespace: String,
    /// Pool name (DNS-1123 label, at most 52 characters).
    pub pool: String,
    /// Requested lifetime. Defaults to the pool's `allocation.defaultTTL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    /// Longest time to wait in the queue. Defaults to the pool's `allocation.queueTimeout` and may not exceed `maxQueueTimeout`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_timeout_seconds: Option<u64>,
    /// PEM SPKI ECDSA P-256 public key of a key pair the client generated. Required on the
    /// HTTP API (400 `invalid_request` without it), so the private key never leaves the
    /// client. Only the in-cluster `BuildKitClaim` controller allocates without one, and the
    /// server then generates the key. The key names the allocation: a repeated request
    /// with the same key from the same caller answers for the allocation the first one
    /// made, so a client that lost the answer sends it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// Tag of the cache in the caller's scope, so one caller can keep several caches. Defaults to the pool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub cache_key: Option<CacheKey>,
    /// Whether to use the cache. Defaults to `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheChoice>,
}

/// `cache` of `POST /v1/allocations`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum CacheChoice {
    /// The built-in cache registry, when the controller runs one.
    #[default]
    Auto,
    /// No cache.
    None,
}

/// `cache` of the `201` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CacheResponse {
    /// The effective cache key.
    pub key: String,
    /// buildx flags for the built-in cache registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistryCacheFlags>,
}

/// buildx flags for the built-in cache registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RegistryCacheFlags {
    /// `--cache-to` value: the shared cache for a trusted caller, else its branch
    /// cache. Absent when the caller may only read the cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// `--cache-from` values, in order.
    pub from: Vec<String>,
}

/// `cacheKey` of `POST /v1/allocations`: a Kubernetes label value of 1 to 63
/// characters (`^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$`), used as the cache tag.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CacheKey(String);

impl CacheKey {
    /// The key as sent.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CacheKey {
    type Error = crate::ApiError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        if crate::v1alpha1::is_cache_key(&s) {
            Ok(Self(s))
        } else {
            Err(crate::ApiError::Invalid {
                field: "cacheKey".into(),
                reason: "must be a label value: 1 to 63 of [A-Za-z0-9._-], starting and ending alphanumeric".into(),
            })
        }
    }
}

impl From<CacheKey> for String {
    fn from(k: CacheKey) -> Self {
        k.0
    }
}

/// `POST /v1/allocations` response (`201 Created`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AllocationResponse {
    /// Allocation id.
    pub id: String,
    /// Pool namespace.
    pub namespace: String,
    /// Pool name.
    pub pool: String,
    /// Caller identity: `sa:<ns>/<name>`, `claim:<ns>/<name>#<uid>`, or `oidc:<iss>#<sub>`
    /// followed by any run claims (see the allocation owner section of the architecture doc).
    pub owner: String,
    /// Edge endpoint, for example `tcp://bk.example.com:8444`, or
    /// [`TUNNEL_PATH`] when clients tunnel through the API.
    pub endpoint: String,
    /// TLS server name.
    pub server_name: String,
    /// The client CA certificate to trust for the edge. `null` means use public roots.
    pub ca_cert: Option<String>,
    /// Allocation client certificate (PEM, no chain).
    pub client_cert: String,
    /// PKCS#8 PEM private key the server generated. Never present on the HTTP API, which
    /// requires a `publicKey`; only the `BuildKitClaim` path fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<String>,
    /// RFC 3339 UTC expiry.
    pub expires_at: String,
    /// Cache flags; absent when the controller runs no cache or the request asked for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheResponse>,
}

/// The `202 Accepted` body of `POST /v1/allocations` and `GET /v1/allocations/{id}`
/// while the allocation waits in the pool's queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingAllocation {
    /// Allocation id. Poll `GET /v1/allocations/{id}?wait=25s` until it is bound.
    pub id: String,
    /// Always `pending`.
    pub state: AllocationState,
    /// 1-based place in the pool's queue, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
}

/// `state` of [`PendingAllocation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AllocationState {
    /// Waiting for a worker.
    Pending,
}

/// One entry of `GET /v1/pools`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PoolSummary {
    /// Pool namespace.
    pub namespace: String,
    /// Pool name.
    pub name: String,
    /// True when the `Ready` condition is True.
    pub ready: bool,
    /// Number of free pods that are Ready.
    pub warm: i32,
    /// Number of free pods that are not Ready.
    pub starting: i32,
    /// Number of allocated pods.
    pub allocated: i32,
    /// Number of allocations waiting in the pool's queue.
    pub waiting: i32,
    /// Value of `scaling.min`.
    pub min: i32,
    /// Value of `scaling.max`.
    pub max: i32,
    /// Value of `status.platforms`. Empty when unknown.
    pub platforms: Vec<String>,
    /// Edge endpoint: `edge.endpoint`, or [`TUNNEL_PATH`] when it is unset.
    pub endpoint: String,
    /// TLS server name.
    pub server_name: String,
    /// `allocation.queueTimeout` in seconds: the queue wait of a request that
    /// sends no `queueTimeoutSeconds`. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_timeout_seconds: Option<u64>,
    /// `allocation.maxQueueTimeout` in seconds. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queue_timeout_seconds: Option<u64>,
    /// `allocation.defaultTTL` in seconds. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ttl_seconds: Option<u64>,
    /// `allocation.maxTTL` in seconds. Absent from older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ttl_seconds: Option<u64>,
}

/// `GET /v1/pools` response.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PoolList {
    /// True when `edge.endpoint` is unset (each allocation gets its own local
    /// forwarder) or `edge.allocationDomain` is set. Multi-node builders require it.
    pub per_allocation_endpoints: bool,
    /// Pools visible to the caller, sorted by namespace then name.
    pub pools: Vec<PoolSummary>,
}

/// Machine-readable error codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// HTTP 400 for bad JSON, an unknown field, a TTL out of range, or a missing or bad `publicKey`.
    InvalidRequest,
    /// HTTP 401 for a missing or invalid token.
    Unauthenticated,
    /// HTTP 403. The allocation API no longer sends it: another caller's allocation, named by id
    /// or by `publicKey`, gets [`ErrorCode::NotFound`], and a caller that matches no access
    /// rule gets [`ErrorCode::PoolNotFound`], so callers cannot probe for either.
    Forbidden,
    /// HTTP 404 when the pool is not in the store, is outside the watched scope, or no access rule matches the caller.
    PoolNotFound,
    /// HTTP 404 for an unknown, released or expired allocation, another caller's
    /// allocation (by id, or by a `publicKey` it already uses), or an unknown path.
    NotFound,
    /// HTTP 413 when the body is over 16 KiB.
    PayloadTooLarge,
    /// HTTP 415 when `Content-Type` is not `application/json`.
    UnsupportedMediaType,
    /// HTTP 500 for an unexpected error.
    Internal,
    /// HTTP 503 when the allocation waited its whole queue timeout (at once with `0s`)
    /// without a worker.
    PoolExhausted,
    /// HTTP 503 when the worker pod of a bound allocation is gone.
    PodLost,
    /// HTTP 503 when pool `Ready` is not True for a reason other than the CA.
    NotReady,
    /// HTTP 503 when the CA never loaded or is invalid.
    CaUnavailable,
    /// HTTP 503 when a Kubernetes API call times out or returns 5xx. Retry after `Retry-After`.
    UpstreamError,
}

impl ErrorCode {
    /// HTTP status that the server returns for the code.
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Self::InvalidRequest => 400,
            Self::Unauthenticated => 401,
            Self::Forbidden => 403,
            Self::PoolNotFound | Self::NotFound => 404,
            Self::PayloadTooLarge => 413,
            Self::UnsupportedMediaType => 415,
            Self::Internal => 500,
            Self::PoolExhausted
            | Self::PodLost
            | Self::NotReady
            | Self::CaUnavailable
            | Self::UpstreamError => 503,
        }
    }

    /// The `Retry-After` the response carries, in seconds.
    #[must_use]
    pub const fn retry_after_seconds(self) -> Option<u64> {
        match self {
            Self::PoolExhausted => Some(5),
            Self::UpstreamError => Some(2),
            _ => None,
        }
    }
}

/// The `error` object of an error body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ErrorDetail {
    /// Machine-readable code.
    pub code: ErrorCode,
    /// Human-readable message.
    pub message: String,
}

/// Body of every non-2xx response, for example `{"error": {"code": ..., "message": ...}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ErrorBody {
    /// The error.
    pub error: ErrorDetail,
}

impl ErrorBody {
    /// Build an error body.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            error: ErrorDetail {
                code,
                message: message.into(),
            },
        }
    }
}

impl ErrorCode {
    /// Every code, in the order of the API error table.
    pub const ALL: [ErrorCode; 13] = [
        Self::InvalidRequest,
        Self::Unauthenticated,
        Self::Forbidden,
        Self::PoolNotFound,
        Self::NotFound,
        Self::PayloadTooLarge,
        Self::UnsupportedMediaType,
        Self::Internal,
        Self::PoolExhausted,
        Self::PodLost,
        Self::NotReady,
        Self::CaUnavailable,
        Self::UpstreamError,
    ];

    /// The stable wire string. It is also the metrics `result` label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Unauthenticated => "unauthenticated",
            Self::Forbidden => "forbidden",
            Self::PoolNotFound => "pool_not_found",
            Self::NotFound => "not_found",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::Internal => "internal",
            Self::PoolExhausted => "pool_exhausted",
            Self::PodLost => "pod_lost",
            Self::NotReady => "not_ready",
            Self::CaUnavailable => "ca_unavailable",
            Self::UpstreamError => "upstream_error",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
