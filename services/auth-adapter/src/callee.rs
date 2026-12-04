//! A service that keeps no database but is called through the gateway (the verification service).
//!
//! [`FromGateway`] is stricter than [`AuthedByGateway`](crate::AuthedByGateway): it needs BOTH a valid service token
//! of the gateway AND the gateway's signed identity assertion made for this service. There is no fallback to the
//! user's own token (that path needs the account database, which such a service must not have).

use std::sync::Arc;

use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use hmmly_auth_axum::ServiceAuth;
use hmmly_auth_core::{Forwarded, Service, Verifier};

use crate::{
    ASSERTION_HEADER, ApiRejection, AssertionExt, AuthError, GatewayIdentity,
    config::{AuthConfig, Role},
    header,
};

/// Verify-only keys of a service without a database: the service tokens it accepts and the gateway's assertions
/// (for its own name only). It can sign nothing.
#[derive(Clone)]
pub struct CalleeContext {
    service_verifier: Arc<Verifier<Service>>,
    assertion_verifier: Arc<Verifier<Forwarded>>,
}

impl CalleeContext {
    /// At start: the key variables (see `config.rs`) checked against the role. A missing or bad key stops the
    /// service with a clear message.
    pub fn configure(role: Role) -> Result<Self, String> {
        Self::with_config(&AuthConfig::from_env(role)?)
    }

    pub(crate) fn with_config(cfg: &AuthConfig) -> Result<Self, String> {
        if !(cfg.role.verifies_service_tokens && cfg.role.verifies_assertions) {
            return Err(format!("the {} service does not receive gateway calls", cfg.role.audience));
        }
        cfg.check_service_signing_key()?;
        Ok(Self {
            service_verifier: Arc::new(cfg.service_verifier()?),
            assertion_verifier: Arc::new(cfg.assertion_verifier(cfg.role.audience)?),
        })
    }
}

impl FromRef<CalleeContext> for Arc<Verifier<Service>> {
    fn from_ref(c: &CalleeContext) -> Self {
        c.service_verifier.clone()
    }
}

/// A valid service token of the gateway and nothing else: for calls that belong to no user (for example "which mode
/// are you in?"). No other service's token is accepted, and no identity is asked for.
pub struct GatewayService;

impl<S> FromRequestParts<S> for GatewayService
where
    CalleeContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        let ctx = CalleeContext::from_ref(state);
        let ServiceAuth(caller) = ServiceAuth::from_request_parts(parts, &ctx).await?;
        if caller.sub != "gateway" {
            return Err(ApiRejection(AuthError::Denied("CALLER_NOT_ALLOWED")));
        }
        Ok(Self)
    }
}

/// The identity the gateway vouches for (a guest or an account), for this service only.
pub struct FromGateway(pub GatewayIdentity);

impl<S> FromRequestParts<S> for FromGateway
where
    CalleeContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        let ctx = CalleeContext::from_ref(state);
        // 1. Only the gateway may call (a valid token of any other service is refused).
        let ServiceAuth(caller) = ServiceAuth::from_request_parts(parts, &ctx).await?;
        if caller.sub != "gateway" {
            return Err(ApiRejection(AuthError::Denied("CALLER_NOT_ALLOWED")));
        }
        // 2. The assertion is mandatory: no assertion, no identity (never a plain header, never the user's token).
        let token = header(parts, ASSERTION_HEADER).ok_or(ApiRejection(AuthError::Denied("ASSERTION_REQUIRED")))?;
        let claims = ctx.assertion_verifier.verify_assertion::<AssertionExt>(token).map_err(ApiRejection)?;
        Ok(Self(GatewayIdentity::from_claims(claims)))
    }
}
