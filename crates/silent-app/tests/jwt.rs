mod support;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::hmac;
use serde_json::json;
use silent_app::{
    controller, App, AppError, Audience, FromRequest, JwtClaims, JwtConfig, JwtError, Method,
    RequestContext, Service, StatusCode, BEARER_INVALID_TOKEN,
};
use support::{block_on, body_text, header, request};

const SECRET: &[u8] = b"jwt-test-secret";

fn config() -> JwtConfig {
    JwtConfig::new(SECRET.to_vec())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn sign_token(header_json: &str, payload_json: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(header_json.as_bytes());
    let payload = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
    let signing_input = format!("{header}.{payload}");
    let key = hmac::Key::new(hmac::HMAC_SHA256, SECRET);
    let signature = hmac::sign(&key, signing_input.as_bytes());
    format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature.as_ref())
    )
}

fn bearer_request(target: &str, token: &str) -> silent_app::Request {
    let mut headers = silent_app::Headers::new();
    headers
        .append_str("authorization", &format!("Bearer {token}"))
        .expect("authorization header");
    support::request_with_headers(Method::Get, target, b"", headers)
}

#[test]
fn jwt_roundtrip_preserves_claims() {
    let jwt = silent_app::Jwt::new(config());
    let claims = JwtClaims::new("ada")
        .issuer("silent")
        .audience("api")
        .jwt_id("token-1")
        .with_claim("role", "admin")
        .expect("custom claim");
    let token = jwt.encode(&claims).expect("encode");
    let decoded = jwt.decode(&token).expect("decode");
    assert_eq!(decoded.sub.as_deref(), Some("ada"));
    assert_eq!(decoded.iss.as_deref(), Some("silent"));
    assert_eq!(decoded.aud, Some(Audience::Single("api".to_owned())));
    assert_eq!(decoded.jti.as_deref(), Some("token-1"));
    assert_eq!(decoded.claim::<String>("role").as_deref(), Some("admin"));
    assert_eq!(decoded.exp, claims.exp);
    assert_eq!(decoded.iat, claims.iat);
}

#[test]
fn jwt_token_has_expected_structure() {
    let jwt = silent_app::Jwt::new(config());
    let token = jwt
        .encode(&JwtClaims::new("ada").with_claim("n", 1).expect("claim"))
        .expect("encode");
    let parts = token.split('.').collect::<Vec<_>>();
    assert_eq!(parts.len(), 3);
    assert!(!token.contains('='));
    let header_json = URL_SAFE_NO_PAD.decode(parts[0]).expect("header");
    let header: serde_json::Value = serde_json::from_slice(&header_json).expect("json");
    assert_eq!(header["alg"], "HS256");
    assert_eq!(header["typ"], "JWT");
}

#[test]
fn jwt_rejects_wrong_secret() {
    let issuer = silent_app::Jwt::new(config());
    let verifier = silent_app::Jwt::new(JwtConfig::new(b"other-secret".to_vec()));
    let token = issuer
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("encode");
    assert_eq!(verifier.decode(&token), Err(JwtError::InvalidSignature));
}

#[test]
fn jwt_rejects_malformed_tokens() {
    let jwt = silent_app::Jwt::new(config());
    for token in ["", "abc", "a.b", "a.b.c.d", "@@@.e30.@@@"] {
        assert!(
            jwt.decode(token).is_err(),
            "token `{token}` must be rejected"
        );
    }
    assert_eq!(jwt.decode("abc"), Err(JwtError::Malformed));
    assert_eq!(jwt.decode("a.b"), Err(JwtError::Malformed));
    assert_eq!(jwt.decode("a.b.c.d"), Err(JwtError::Malformed));
    assert_eq!(jwt.decode("@@@.e30.@@@"), Err(JwtError::InvalidBase64));
}

#[test]
fn jwt_rejects_unsupported_algorithms() {
    let jwt = silent_app::Jwt::new(config());
    let payload = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&JwtClaims::new("ada").expires_in(60)).expect("payload"));
    let none_header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let none = format!("{none_header}.{payload}.c2ln");
    assert_eq!(
        jwt.decode(&none),
        Err(JwtError::UnsupportedAlgorithm("none".to_owned()))
    );

    let rs_header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let rs = format!("{rs_header}.{payload}.c2ln");
    assert_eq!(
        jwt.decode(&rs),
        Err(JwtError::UnsupportedAlgorithm("RS256".to_owned()))
    );

    let hs_json = format!(r#"{{"sub":"ada","exp":{}}}"#, now().saturating_add(60));
    let unknown = sign_token(r#"{"alg":"HS512","typ":"JWT"}"#, &hs_json);
    assert_eq!(
        jwt.decode(&unknown),
        Err(JwtError::UnsupportedAlgorithm("HS512".to_owned()))
    );
}

#[test]
fn jwt_rejects_bad_payload_json_and_signature() {
    let jwt = silent_app::Jwt::new(config());
    let invalid_json = sign_token(r#"{"alg":"HS256","typ":"JWT"}"#, "not-json");
    assert_eq!(jwt.decode(&invalid_json), Err(JwtError::InvalidJson));

    let valid = jwt
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("encode");
    let (signing_input, signature) = valid.rsplit_once('.').expect("token dots");
    let mut signature_bytes = URL_SAFE_NO_PAD.decode(signature).expect("signature");
    signature_bytes[0] ^= 1;
    let tampered = format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature_bytes)
    );
    assert_eq!(jwt.decode(&tampered), Err(JwtError::InvalidSignature));
}

#[test]
fn jwt_enforces_exp_with_leeway() {
    let strict = silent_app::Jwt::new(config().leeway(Duration::ZERO));
    let current = now();
    let expired = strict
        .encode(&JwtClaims::new("ada").expires_at(current - 1))
        .expect("encode");
    assert_eq!(strict.decode(&expired), Err(JwtError::Expired));

    let valid = strict
        .encode(&JwtClaims::new("ada").expires_at(current + 60))
        .expect("encode");
    assert!(strict.decode(&valid).is_ok());

    let lenient = silent_app::Jwt::new(config().leeway(Duration::from_secs(30)));
    let recently_expired = lenient
        .encode(&JwtClaims::new("ada").expires_at(current - 10))
        .expect("encode");
    assert!(lenient.decode(&recently_expired).is_ok());

    let long_expired = lenient
        .encode(&JwtClaims::new("ada").expires_at(current - 100))
        .expect("encode");
    assert_eq!(lenient.decode(&long_expired), Err(JwtError::Expired));
}

#[test]
fn jwt_enforces_nbf_and_iat_with_leeway() {
    let current = now();
    let strict = silent_app::Jwt::new(config().leeway(Duration::ZERO));
    let future_nbf = strict
        .encode(
            &JwtClaims::new("ada")
                .expires_in(120)
                .not_before(current + 60),
        )
        .expect("encode");
    assert_eq!(strict.decode(&future_nbf), Err(JwtError::NotYetValid));

    let future_iat = strict
        .encode(
            &JwtClaims::new("ada")
                .expires_in(120)
                .issued_at(current + 60),
        )
        .expect("encode");
    assert_eq!(strict.decode(&future_iat), Err(JwtError::IssuedInFuture));

    let lenient = silent_app::Jwt::new(config().leeway(Duration::from_secs(90)));
    let near_future = lenient
        .encode(
            &JwtClaims::new("ada")
                .expires_in(120)
                .not_before(current + 30)
                .issued_at(current + 30),
        )
        .expect("encode");
    assert!(lenient.decode(&near_future).is_ok());
}

#[test]
fn jwt_validates_issuer_and_audience() {
    let jwt = silent_app::Jwt::new(config().issuer("silent").audience("api"));
    let valid = jwt
        .encode(
            &JwtClaims::new("ada")
                .issuer("silent")
                .audience("api")
                .expires_in(60),
        )
        .expect("encode");
    assert!(jwt.decode(&valid).is_ok());

    let wrong_issuer = jwt
        .encode(
            &JwtClaims::new("ada")
                .issuer("other")
                .audience("api")
                .expires_in(60),
        )
        .expect("encode");
    assert_eq!(jwt.decode(&wrong_issuer), Err(JwtError::InvalidIssuer));

    let missing_issuer = jwt
        .encode(&JwtClaims::new("ada").audience("api").expires_in(60))
        .expect("encode");
    assert_eq!(jwt.decode(&missing_issuer), Err(JwtError::InvalidIssuer));

    let wrong_audience = jwt
        .encode(
            &JwtClaims::new("ada")
                .issuer("silent")
                .audience("web")
                .expires_in(60),
        )
        .expect("encode");
    assert_eq!(jwt.decode(&wrong_audience), Err(JwtError::InvalidAudience));

    let multiple = jwt
        .encode(
            &JwtClaims::new("ada")
                .issuer("silent")
                .audiences(["web", "api"])
                .expires_in(60),
        )
        .expect("encode");
    assert!(jwt.decode(&multiple).is_ok());
}

#[test]
fn jwt_extractor_returns_401_with_challenge() {
    let app = App::new()
        .jwt(config())
        .get("/me", |ctx: RequestContext| async move {
            let claims = JwtClaims::from_request(&ctx)?;
            Ok::<_, AppError>(claims.sub.unwrap_or_default())
        });

    let missing = block_on(app.call(request(Method::Get, "/me")));
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&missing, "www-authenticate").as_deref(),
        Some(BEARER_INVALID_TOKEN)
    );

    let invalid = block_on(app.call(bearer_request("/me", "not-a-token")));
    assert_eq!(invalid.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&invalid, "www-authenticate").as_deref(),
        Some(BEARER_INVALID_TOKEN)
    );

    let jwt = silent_app::Jwt::new(config());
    let token = jwt
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("encode");
    let valid = block_on(app.call(bearer_request("/me", &token)));
    assert_eq!(valid.status, StatusCode::OK);
    assert_eq!(body_text(&valid), "ada");
}

#[test]
fn jwt_extractor_uses_state_without_middleware() {
    let jwt = silent_app::Jwt::new(config());
    let token = jwt
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("encode");
    let app = App::new()
        .with_state(jwt)
        .get("/me", |ctx: RequestContext| async move {
            let claims = JwtClaims::from_request(&ctx)?;
            Ok::<_, AppError>(claims.sub.unwrap_or_default())
        });

    let response = block_on(app.call(bearer_request("/me", &token)));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "ada");
}

#[test]
fn jwt_middleware_inserts_auth_state() {
    let jwt = silent_app::Jwt::new(config());
    let token = jwt
        .encode(
            &JwtClaims::new("ada")
                .with_claim("role", "admin")
                .expect("claim")
                .expires_in(60),
        )
        .expect("encode");
    let app = App::new()
        .with_jwt(jwt)
        .get("/me", |ctx: RequestContext| async move {
            let claims = JwtClaims::from_request(&ctx)?;
            let role: Option<String> = claims.claim("role");
            Ok::<_, AppError>(format!(
                "{}:{}",
                claims.sub.unwrap_or_default(),
                role.unwrap_or_default()
            ))
        });

    let response = block_on(app.call(bearer_request("/me", &token)));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "ada:admin");

    let rejected = block_on(app.call(bearer_request("/me", "not-a-token")));
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
}

struct JwtController;

#[controller("/api")]
impl JwtController {
    #[get("/me")]
    async fn me(&self, claims: JwtClaims) -> Result<silent_app::Json<serde_json::Value>, AppError> {
        Ok(silent_app::Json(json!({
            "sub": claims.sub,
            "role": claims.claim::<String>("role"),
        })))
    }
}

#[test]
fn controller_supports_jwt_claims_extractor() {
    let jwt = silent_app::Jwt::new(config());
    let token = jwt
        .encode(
            &JwtClaims::new("ada")
                .with_claim("role", "admin")
                .expect("claim")
                .expires_in(60),
        )
        .expect("encode");
    let app = App::new().with_jwt(jwt).controller(JwtController);

    let response = block_on(app.call(bearer_request("/api/me", &token)));
    assert_eq!(response.status, StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["sub"], "ada");
    assert_eq!(body["role"], "admin");
}

#[test]
fn jwt_claims_default_audience_variants() {
    let single: Audience = serde_json::from_value(json!("api")).expect("single audience");
    let multiple: Audience = serde_json::from_value(json!(["api", "web"])).expect("multiple");
    assert!(single.contains("api"));
    assert!(multiple.contains("web"));
    assert_eq!(single.iter().collect::<Vec<_>>(), vec!["api"]);
    assert_eq!(multiple.iter().collect::<Vec<_>>(), vec!["api", "web"]);
}
