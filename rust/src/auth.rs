use anyhow::{Result, bail, ensure};
use axum::http::HeaderMap;
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone)]
pub struct Jwt {
    secret: DecodingKey,
    signing_key: EncodingKey,
    issuer: String,
    audience: String,
}

impl Jwt {
    pub fn new(secret: &str, issuer: String, audience: String) -> Result<Self> {
        ensure!(
            !secret.is_empty(),
            "JWT_SECRET is not defined in environment variables"
        );
        Ok(Self {
            secret: DecodingKey::from_secret(secret.as_bytes()),
            signing_key: EncodingKey::from_secret(secret.as_bytes()),
            issuer,
            audience,
        })
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }
    pub fn audience(&self) -> &str {
        &self.audience
    }
    pub fn sign(&self, mut payload: Value) -> Result<String> {
        ensure!(payload.is_object(), "Expected user claims");
        let now = chrono::Utc::now().timestamp();
        payload["iat"] = now.into();
        payload["exp"] = (now + 86_400).into();
        payload["iss"] = self.issuer.clone().into();
        payload["aud"] = self.audience.clone().into();
        Ok(encode(&Header::default(), &payload, &self.signing_key)?)
    }

    pub fn verify(&self, raw: &str, management: bool) -> Result<Value> {
        let alg = decode_header(raw)?.alg;
        ensure!(
            matches!(alg, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512),
            "Invalid signing algorithm"
        );
        let mut validation = Validation::new(alg);
        validation.required_spec_claims.clear();
        validation.leeway = 0;
        validation.validate_nbf = true;
        if management {
            validation.set_issuer(&[&self.issuer]);
            validation.set_audience(&[&self.audience]);
            validation.set_required_spec_claims(&["iss", "aud"]);
        } else {
            validation.validate_aud = false;
        }
        let data = decode::<Value>(raw, &self.secret, &validation)?;
        Ok(data.claims)
    }

    pub fn owner(&self, headers: &HeaderMap) -> Result<Uuid> {
        let bearer = headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| {
                let mut words = s.split_whitespace();
                let scheme = words.next()?;
                let token = words.next()?;
                (scheme.eq_ignore_ascii_case("Bearer") && words.next().is_none()).then_some(token)
            });
        let cookie = headers
            .get("cookie")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| {
                s.split(';')
                    .find_map(|p| p.trim().strip_prefix("access_token="))
            });
        let Some(token) = bearer.or(cookie) else {
            bail!("Missing access token")
        };
        let claims = self.verify(token, true)?;
        ensure!(claims["type"] == "access", "Expected access token");
        let raw = claims["id"].as_str().unwrap_or_default();
        ensure!(raw.len() == 36, "Invalid owner identifier");
        let id = Uuid::parse_str(raw)?;
        ensure!(
            id.is_nil()
                || id.is_max()
                || (id.get_variant() == uuid::Variant::RFC4122
                    && (1..=8).contains(&id.get_version_num())),
            "Invalid owner identifier"
        );
        Ok(id)
    }
}
