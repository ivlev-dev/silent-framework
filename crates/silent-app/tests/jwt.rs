mod support;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::hmac;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use silent_app::{
    controller, App, AppError, Audience, FromRequest, JwtAlgorithm, JwtClaims, JwtConfig, JwtError,
    JwtKey, JwtKeySet, JwtSigningKey, MemoryRevocationStore, Method, RequestContext,
    RevocationStore, Service, StatusCode, BEARER_INVALID_TOKEN,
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

const RSA1_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQC9zjC+BC8MjLK9
K6TcSv3UkRE2UrxiaKeT5Wwj7C1Hm5ffYzeLhr/el3tgBpfkKT4KvA52P/0uum+3
KG/BbNq7TkKPtTIgP88Vcu0UUVagymsxMPawuSvhMi7I0UMn4dtL6mbqNj3cqEGF
0nCmQAasvyzbNDc1BVzDy2rXXvcshkVvIG6JoN5BolP0Z+s+RRJ4pW5mB2NMCvQC
H2KEWQfQIBIW7UOCdM0BfrC2SfHmSyWa/mhVJOvbE4x/dp4E0yh5g7JrLFMLbpyk
XOSoRI2Ygv5y3yQkvtczLcTbNq/wA7b1Fyu8bsc2JsO8zFWwCEiomWeIjhDo5AmI
niVb/C0HAgMBAAECggEASg/dVB/kzfROwGL50t3OOvYaLcTN7mZg0WRptICxUGpF
siyQXXjIgI5CXX9lIGn5ZA3qZLjmTagA9IqqROL5XLIWZeXxt8S+ROPR36Y3c8lY
V1sAP4gZt6cxuzlwh2zpea9u1gAxVlsvKg0p2K1ODXURhz1SN3Wus1W6DGzpbO0R
gjX6XrrsbPbP3Sr3D5sDA5Rsdpmwm7MiXgJjBdGaJS5laXg0gjCRCYHLaa5h0cX5
KASZXJ0ZJ3pDhmrgeeJOUL2SckVkABsY8RL+XiqZSSpLBEv4odVTe29RoJGr8O9P
Pxy9uD25uM3HtrtOoPyMbfhjAMhh1TRtLmPHgdjqvQKBgQDoTzxa+N7uOBZ+1BoS
4ScxmfVTsGhdvPABCbsDmk9/1+GXUYBkHdyBJ353iBl3ha5kGCUa71pKgZr+lAlg
9wsP9SkjNTTH9kNUTcX3IdFmZkD9aaI2bIZXsO4ixpZrbtUKHcLxbk63rurNFjXd
RcRSA7qleh4Cv5P/GJGVAKAq0wKBgQDRKVOBXH+dZk75T20pWZtydJHNJVmD1Kwt
7+uhd/k0Nj7Isj0OdaXA5D0RzGGgNiOGwMr2j+1cImcPgISR0oFQD6tmPk1z7s/Y
B+fa9/ojeszKk6G80vRv0wb/JYvV5lVesq4FWTUrMAupUpKDNCkcRjXWOztjOM08
hLEPxwksfQKBgQCVimP0v51pxWsdq1U5b/w13sBgZf9Y0AXC9UuQTyX7yrDqIkm+
qMZH0W+EbHTQTppqzmwcQZVivrlSRWMgKwbQ9+TKSDa4vZqrywCzS+6qtwoA1p3X
4NY93qP8eM9dStQSlgPmPDap4Qw+hpyX2pA8py/f05M7+6y+Gkeknel8hwKBgQC6
Y9t4chd/CobiAPfEW4f9DQhJCjmlE0aEgUM31xQKhTSZ4MwsMIcPR9VsIPf2r4gl
M3UrF8Nr0XSKCfsZf7+guvYA3RBkebJaT2E8brNIHsyU0c7V2B/f7uxTPwBIE0SM
aSpOtdp9rAkYUO8jYL4p5h9f09TubNXoUk7/Ql1YeQKBgGLLYjvjAuMVTCjBtvnl
rs3DU+XTPA2b04qj4FZC45OpIQn+LPY1Y3PDHVMGm3ys/7yZeoSe27VS9wk3AAOW
n2vBAjlK9OiGpIKEs4j96L+8PGyd69JDPpM7XmvfHSdTBMNOXpC80VVZDXNBZpRl
4+v17XXvh7IlE9fSePWWM836
-----END PRIVATE KEY-----";

const EC1_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg37/yM4t56xatA1Dq
YZ9ItzcKmom6gDYbwPDVyRmDnLmhRANCAASVyYERr9A1HBSrFaJ8d4EoK2z88S8c
dOL5gVbMqDjN12fwYYCaeAHrpKk+/5BdVTaWMgvmekKueJnYjDiA6gPk
-----END PRIVATE KEY-----";

const RSA1_DER_B64: &str = "MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQC9zjC+BC8MjLK9K6TcSv3UkRE2UrxiaKeT5Wwj7C1Hm5ffYzeLhr/el3tgBpfkKT4KvA52P/0uum+3KG/BbNq7TkKPtTIgP88Vcu0UUVagymsxMPawuSvhMi7I0UMn4dtL6mbqNj3cqEGF0nCmQAasvyzbNDc1BVzDy2rXXvcshkVvIG6JoN5BolP0Z+s+RRJ4pW5mB2NMCvQCH2KEWQfQIBIW7UOCdM0BfrC2SfHmSyWa/mhVJOvbE4x/dp4E0yh5g7JrLFMLbpykXOSoRI2Ygv5y3yQkvtczLcTbNq/wA7b1Fyu8bsc2JsO8zFWwCEiomWeIjhDo5AmIniVb/C0HAgMBAAECggEASg/dVB/kzfROwGL50t3OOvYaLcTN7mZg0WRptICxUGpFsiyQXXjIgI5CXX9lIGn5ZA3qZLjmTagA9IqqROL5XLIWZeXxt8S+ROPR36Y3c8lYV1sAP4gZt6cxuzlwh2zpea9u1gAxVlsvKg0p2K1ODXURhz1SN3Wus1W6DGzpbO0RgjX6XrrsbPbP3Sr3D5sDA5Rsdpmwm7MiXgJjBdGaJS5laXg0gjCRCYHLaa5h0cX5KASZXJ0ZJ3pDhmrgeeJOUL2SckVkABsY8RL+XiqZSSpLBEv4odVTe29RoJGr8O9PPxy9uD25uM3HtrtOoPyMbfhjAMhh1TRtLmPHgdjqvQKBgQDoTzxa+N7uOBZ+1BoS4ScxmfVTsGhdvPABCbsDmk9/1+GXUYBkHdyBJ353iBl3ha5kGCUa71pKgZr+lAlg9wsP9SkjNTTH9kNUTcX3IdFmZkD9aaI2bIZXsO4ixpZrbtUKHcLxbk63rurNFjXdRcRSA7qleh4Cv5P/GJGVAKAq0wKBgQDRKVOBXH+dZk75T20pWZtydJHNJVmD1Kwt7+uhd/k0Nj7Isj0OdaXA5D0RzGGgNiOGwMr2j+1cImcPgISR0oFQD6tmPk1z7s/YB+fa9/ojeszKk6G80vRv0wb/JYvV5lVesq4FWTUrMAupUpKDNCkcRjXWOztjOM08hLEPxwksfQKBgQCVimP0v51pxWsdq1U5b/w13sBgZf9Y0AXC9UuQTyX7yrDqIkm+qMZH0W+EbHTQTppqzmwcQZVivrlSRWMgKwbQ9+TKSDa4vZqrywCzS+6qtwoA1p3X4NY93qP8eM9dStQSlgPmPDap4Qw+hpyX2pA8py/f05M7+6y+Gkeknel8hwKBgQC6Y9t4chd/CobiAPfEW4f9DQhJCjmlE0aEgUM31xQKhTSZ4MwsMIcPR9VsIPf2r4glM3UrF8Nr0XSKCfsZf7+guvYA3RBkebJaT2E8brNIHsyU0c7V2B/f7uxTPwBIE0SMaSpOtdp9rAkYUO8jYL4p5h9f09TubNXoUk7/Ql1YeQKBgGLLYjvjAuMVTCjBtvnlrs3DU+XTPA2b04qj4FZC45OpIQn+LPY1Y3PDHVMGm3ys/7yZeoSe27VS9wk3AAOWn2vBAjlK9OiGpIKEs4j96L+8PGyd69JDPpM7XmvfHSdTBMNOXpC80VVZDXNBZpRl4+v17XXvh7IlE9fSePWWM836";

const RSA2_DER_B64: &str = "MIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQC0jqHZLUfR7Q0KU4+F2NShfxl8eJGWKYsutPrC+xN9u1QKXJ3U25JHxf623u5WkJvr9ACXaPDRbTiLPGqwaWzdAjicVgj6lycS6L8UxPpcqDMcJcrKZbDIUTcsFPnMIMe/AHBNCx9MTpDF6N6a4HOMIZWewVkc0oiEC1SAGwDuQqR62zJ2HckDv9uV+ztlO8++Hquc0bhUrMuNTEFgGIyFcctOCf8UjEIVk23qTXiyQEmbxxEbHoHOV7JrU7EL6nICyPxnDQrOh+EtaPQeRcZfHAZfgUDuuWczh7XdlM9FSl5Jrca19ANZEiJ0At/vwFwK7ek0ifGjvJ/DAQrL1M75AgMBAAECggEACJX/w2QQSAXxTFxpUXJOKi4Nhm28cFsiRP82LXaNtPI8Z4G8ak9GqtFL8NR60rvfdV5GzHqhBzgBgTnx0bxqjxDNwFpP5MVdFIdVuXqrkLG9IAJsDrdnOZEjHoH2LTJavw39ZZAOR58YXDR4b6iHZFKCvnZTSEZByWk5Z+U2K3OSUZ/Zqd2d8/SvgKXDmZh24xs9r4JFzKFyon7LxIYchhbNdihsS7W/bGC6ji8lw184EoBnkgHpyeEYSWEvKaY/gtsqlnNluooB8dU9jgPMWztgm2XEhyct+2qDtLlttrY9GmVi4hCAk3/qtNE7PsbY2axzQ3LGl/7Hl2W1oBkeQQKBgQD03y0ZlsxjH9PNku6MUfrA5fXk59Hrn7qdJ2gdZN48wu2GahLF6V9tR5hByU7TQYh0wwB+hcTvLi//l16wEct4/viahyLNA54/jf4p88gi11enyDkzj5aVBtn4VEEAzZ96LZfcDPQt0N6VLGxsqpmV5dlBpYrPcctAQyqNDW2mswKBgQC8wzk3w46su/vVpGySgT/+/49fvsl5/q7F822OdeOgZDJX+o5QfKQalLkIcIRh6TnilCxDForXBhHoSu2VoJhOSChcC+QhMXN8SYrSXl5D9PNL7RCQnkipEkdLsP4HjkU6qBM4LVJF8U5seI0ZT8lE3FuWVbFZGIeIByRtM+spowKBgG5DvORD8l9EarSsUDzhgX+xTYu5E979OyQfJZPu4uALire3NiLmlrD3x0kAZD1eyhqB4MwYYnitnLGEMQAp0yz1625yIaqd0Xme7+9mNh3ySCdmUtOz+cO7pRVcozTAYuq6cyKEtsOWxVP5AA3iuGw2ZyFXcO0+uZ6DYDrJ7DFfAoGALmpGwIqKo7jZtO/obqHvjZFjvORaAHB6o1w3PUeJwF/C7VVD91CevZaCZSvdsYG65RcQRzLc0wDAGIGMKDXEHcOqgO+/mdXiEta2lwHzZfxucuYJI7Z4IXLIKzmLTWpTZZf8mdyzFVW/tfZyo5213QPeVXoe0MyyTuWKtHuGwMcCgYAuFHI54cvQea37VaOQKmsW0Er3uimDOnwakhStL5sZ+9fFoaIwlyxYSzyedpB/Cis8W2giiR15Glzus+NlQlZaXsR0G1HYvuYYszZsyo86RdbQXFaoP4F4Ktvd0KaMYzWYFYVTqHMk3APvh5otH4Y5IJ8ebuv63eZKV6E/6eKLUw==";

const ES1_DER_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg37/yM4t56xatA1DqYZ9ItzcKmom6gDYbwPDVyRmDnLmhRANCAASVyYERr9A1HBSrFaJ8d4EoK2z88S8cdOL5gVbMqDjN12fwYYCaeAHrpKk+/5BdVTaWMgvmekKueJnYjDiA6gPk";

const ES2_DER_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg+VctFLcTzo9oqKtZL7Bq8n/qeZollBfvvDDbuEM1l9ahRANCAAQIMCVwe4+cpTswro15qsEJnIIZwL2r5F1eHqZAte1D7gd6VFpjXTLJE5wo8cLaFDM+TxLF+M6GbWRZfCqg/GRH";

const RSA1024_DER_B64: &str = "MIICdQIBADANBgkqhkiG9w0BAQEFAASCAl8wggJbAgEAAoGBANroqKs3Cq5xiFx9fr/diOt3d5k5pGYP9hDssLrUt/jAVTPQUng9WYL3ZJZwSlH+IzUUfnLtwF5tZOINTbHF5t46xFEwGF/WLVfLQRQHZCVyNI5X+lcl7ldZ5gh6Q9yVoLDEn10D5sliSZo6PTMiHpbz2M7LCV6+QzFv8Y8Z02tNAgMBAAECgYAuEz49G06yPM84uGlPNO+2r+SKaamCmeVu1oK0MEWwo7rLNxPEnxUSDcQsLeJWs6jxaSjcQ9JzjY7oTWiG/GKFC/oyfvPB+FO0jj/eK8BRgrbmfnc56uxCOobD0exj78EXCdcp9FCYHj3MOuFPk5p3HLrKaLQLGAHhCKiUBpqg+QJBAPxWag9XG7fyooqrLqYMwvRUkNLhXWkLDtK2v3aQuJ30CY0ug2Ae9/C3B1mDvwlhnxAz0W0fdp4yxp/DsL9ve4sCQQDeFglnPI24fvztXCudIPJqHutYFEEmOWlv0b4SD3Rcin2EKLwHlF15COVXLNf2jVVKwkqeMWYjdf0e6au9aG+HAkBPzSxhiZTUicFpxVVNYj/NcWkTp/4YmEypyu2mG4KnQWQ75/fYUDLtR5TldErYNq1NPHYA4rBqu3ghUov1HtadAkBcaCTvfMWnP8dz6AcJsTzMpSLdmkflZLwXV9lTYHTVUJabV+us57Hg+6+Zj0IpB3O20JMFsZ5DIQP6SdY40GyfAkB1hpQfQrEB9gSLSsqjBVY6IvJhsFj2rerLv8UZhRkRRJvHAYSNOaVzYis98KmnXx/EN1TP0ioJH1bOTBL7Xwiv";

const RSA1_N: &str = "vc4wvgQvDIyyvSuk3Er91JERNlK8Ymink-VsI-wtR5uX32M3i4a_3pd7YAaX5Ck-CrwOdj_9LrpvtyhvwWzau05Cj7UyID_PFXLtFFFWoMprMTD2sLkr4TIuyNFDJ-HbS-pm6jY93KhBhdJwpkAGrL8s2zQ3NQVcw8tq1173LIZFbyBuiaDeQaJT9GfrPkUSeKVuZgdjTAr0Ah9ihFkH0CASFu1DgnTNAX6wtknx5kslmv5oVSTr2xOMf3aeBNMoeYOyayxTC26cpFzkqESNmIL-ct8kJL7XMy3E2zav8AO29RcrvG7HNibDvMxVsAhIqJlniI4Q6OQJiJ4lW_wtBw";
const RSA1_E: &str = "AQAB";
const RSA2_N: &str = "tI6h2S1H0e0NClOPhdjUoX8ZfHiRlimLLrT6wvsTfbtUClyd1NuSR8X-tt7uVpCb6_QAl2jw0W04izxqsGls3QI4nFYI-pcnEui_FMT6XKgzHCXKymWwyFE3LBT5zCDHvwBwTQsfTE6QxejemuBzjCGVnsFZHNKIhAtUgBsA7kKketsydh3JA7_blfs7ZTvPvh6rnNG4VKzLjUxBYBiMhXHLTgn_FIxCFZNt6k14skBJm8cRGx6Bzleya1OxC-pyAsj8Zw0KzofhLWj0HkXGXxwGX4FA7rlnM4e13ZTPRUpeSa3GtfQDWRIidALf78BcCu3pNInxo7yfwwEKy9TO-Q";
const ES1_X: &str = "lcmBEa_QNRwUqxWifHeBKCts_PEvHHTi-YFWzKg4zdc";
const ES1_Y: &str = "Z_BhgJp4AeukqT7_kF1VNpYyC-Z6Qq54mdiMOIDqA-Q";
const ES2_X: &str = "CDAlcHuPnKU7MK6NearBCZyCGcC9q-RdXh6mQLXtQ-4";
const ES2_Y: &str = "B3pUWmNdMskTnCjxwtoUMz5PEsX4zoZtZFl8KqD8ZEc";

fn b64(encoded: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("base64 constant")
}

fn rsa1_der() -> Vec<u8> {
    b64(RSA1_DER_B64)
}

fn rsa2_der() -> Vec<u8> {
    b64(RSA2_DER_B64)
}

fn es1_der() -> Vec<u8> {
    b64(ES1_DER_B64)
}

fn es2_der() -> Vec<u8> {
    b64(ES2_DER_B64)
}

fn b64u(encoded: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(encoded).expect("base64url constant")
}

fn jwks_rsa(entries: &[(&str, &str, &str)]) -> String {
    let keys = entries
        .iter()
        .map(|(kid, n, e)| json!({"kty": "RSA", "kid": kid, "alg": "RS256", "n": n, "e": e}))
        .collect::<Vec<_>>();
    json!({"keys": keys}).to_string()
}

fn jwks_ec(entries: &[(&str, &str, &str)]) -> String {
    let keys = entries
        .iter()
        .map(|(kid, x, y)| {
            json!({"kty": "EC", "kid": kid, "alg": "ES256", "crv": "P-256", "x": x, "y": y})
        })
        .collect::<Vec<_>>();
    json!({"keys": keys}).to_string()
}

fn header_of(token: &str) -> serde_json::Value {
    let header = token.split('.').next().expect("header");
    let json = URL_SAFE_NO_PAD.decode(header).expect("header base64");
    serde_json::from_slice(&json).expect("header json")
}

fn tamper_signature(token: &str) -> String {
    let (signing_input, signature) = token.rsplit_once('.').expect("token dots");
    let mut bytes = URL_SAFE_NO_PAD.decode(signature).expect("signature");
    bytes[0] ^= 1;
    format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(bytes))
}

#[test]
fn jwt_hs256_supports_kid_and_secret_rotation() {
    let old_key = JwtKey::hs256_with_kid("old", b"old-secret".to_vec()).expect("old key");
    let new_key = JwtSigningKey::hs256_with_kid("new", b"new-secret".to_vec()).expect("new key");
    let verifier = silent_app::Jwt::try_new(
        JwtConfig::default()
            .signing_key(new_key)
            .key(old_key.clone())
            .active_kid("new"),
    )
    .expect("verifier");
    let old_signer = silent_app::Jwt::try_new(JwtConfig::default().key(old_key)).expect("old");
    let old_token = old_signer
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("old token");
    assert_eq!(header_of(&old_token)["kid"], "old");
    assert_eq!(
        verifier
            .decode(&old_token)
            .expect("old token decode")
            .sub
            .as_deref(),
        Some("ada")
    );
    let new_token = verifier
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("new token");
    assert_eq!(header_of(&new_token)["kid"], "new");
    assert!(verifier.decode(&new_token).is_ok());
}

#[test]
fn jwt_rs256_roundtrip_and_claims_validation() {
    let jwks = jwks_rsa(&[("rsa-1", RSA1_N, RSA1_E)]);
    let jwt = silent_app::Jwt::try_new(
        JwtConfig::default()
            .issuer("silent")
            .audience("api")
            .leeway(Duration::ZERO)
            .signing_key(
                JwtSigningKey::rs256_pkcs8_der(Some("rsa-1".to_owned()), rsa1_der())
                    .expect("rsa key"),
            )
            .jwks_json(&jwks)
            .expect("jwks"),
    )
    .expect("jwt");
    let claims = JwtClaims::new("ada")
        .issuer("silent")
        .audience("api")
        .jwt_id("rsa-token")
        .expires_in(60);
    let token = jwt.encode(&claims).expect("encode");
    let header = header_of(&token);
    assert_eq!(header["alg"], "RS256");
    assert_eq!(header["kid"], "rsa-1");
    let decoded = jwt.decode(&token).expect("decode");
    assert_eq!(decoded.sub.as_deref(), Some("ada"));
    assert_eq!(decoded.jti.as_deref(), Some("rsa-token"));
    assert_eq!(
        jwt.decode(&tamper_signature(&token)),
        Err(JwtError::InvalidSignature)
    );

    let wrong_iss = jwt
        .encode(
            &JwtClaims::new("ada")
                .issuer("other")
                .audience("api")
                .expires_in(60),
        )
        .expect("encode");
    assert_eq!(jwt.decode(&wrong_iss), Err(JwtError::InvalidIssuer));

    let expired = jwt
        .encode(
            &JwtClaims::new("ada")
                .issuer("silent")
                .audience("api")
                .expires_at(now() - 10),
        )
        .expect("encode");
    assert_eq!(jwt.decode(&expired), Err(JwtError::Expired));

    let pem_signer = silent_app::Jwt::try_new(
        JwtConfig::default()
            .signing_key(
                JwtSigningKey::rs256_pem(Some("rsa-1".to_owned()), RSA1_PEM).expect("rsa pem"),
            )
            .algorithm(JwtAlgorithm::Rs256),
    )
    .expect("pem jwt");
    assert!(pem_signer
        .decode(
            &pem_signer
                .encode(&JwtClaims::new("ada").expires_in(60))
                .expect("pem token")
        )
        .is_ok());
}

#[test]
fn jwt_rs256_rejects_wrong_key_unknown_kid_and_confusion() {
    let verifier_jwks = jwks_rsa(&[("rsa-1", RSA1_N, RSA1_E)]);
    let verifier = silent_app::Jwt::try_new(
        JwtConfig::default()
            .algorithm(JwtAlgorithm::Rs256)
            .jwks_json(&verifier_jwks)
            .expect("jwks"),
    )
    .expect("verifier");

    let wrong_signer = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::rs256_pkcs8_der(Some("rsa-1".to_owned()), rsa2_der()).expect("key"),
    ))
    .expect("wrong signer");
    let wrong = wrong_signer
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("token");
    assert_eq!(verifier.decode(&wrong), Err(JwtError::InvalidSignature));

    let unknown_signer = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::rs256_pkcs8_der(Some("rsa-2".to_owned()), rsa2_der()).expect("key"),
    ))
    .expect("unknown signer");
    let unknown = unknown_signer
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("token");
    assert_eq!(
        verifier.decode(&unknown),
        Err(JwtError::UnknownKid("rsa-2".to_owned()))
    );

    let hs_jwt = silent_app::Jwt::new(config());
    let hs_token = hs_jwt
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("hs token");
    assert_eq!(
        verifier.decode(&hs_token),
        Err(JwtError::UnsupportedAlgorithm("HS256".to_owned()))
    );

    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&JwtClaims::new("ada").expires_in(60)).expect("payload"));
    let signing_input = format!("{header}.{payload}");
    let hmac_key = hmac::Key::new(hmac::HMAC_SHA256, SECRET);
    let signature = hmac::sign(&hmac_key, signing_input.as_bytes());
    let confused = format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature.as_ref())
    );
    assert_eq!(verifier.decode(&confused), Err(JwtError::InvalidSignature));

    assert_eq!(
        silent_app::Jwt::new(config()).decode(
            &silent_app::Jwt::try_new(JwtConfig::default().signing_key(
                JwtSigningKey::rs256_pkcs8_der(Some("rsa-1".to_owned()), rsa1_der()).expect("key")
            ))
            .expect("rs signer")
            .encode(&JwtClaims::new("ada").expires_in(60))
            .expect("token")
        ),
        Err(JwtError::UnsupportedAlgorithm("RS256".to_owned()))
    );
}

#[test]
fn jwt_es256_roundtrip_rotation_and_confusion() {
    let old_token_jwt = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::es256_pkcs8_der(Some("ec-old".to_owned()), es1_der()).expect("ec old"),
    ))
    .expect("old ec jwt");
    let jwks = jwks_ec(&[("ec-old", ES1_X, ES1_Y), ("ec-new", ES2_X, ES2_Y)]);
    let verifier = silent_app::Jwt::try_new(
        JwtConfig::default()
            .signing_key(
                JwtSigningKey::es256_pkcs8_der(Some("ec-new".to_owned()), es2_der())
                    .expect("ec new"),
            )
            .jwks_json(&jwks)
            .expect("jwks"),
    )
    .expect("es jwt");
    let old_token = old_token_jwt
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("old token");
    let old_header = header_of(&old_token);
    assert_eq!(old_header["alg"], "ES256");
    assert_eq!(old_header["kid"], "ec-old");
    assert!(verifier.decode(&old_token).is_ok());
    let new_token = verifier
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("new token");
    assert_eq!(header_of(&new_token)["kid"], "ec-new");
    assert!(verifier.decode(&new_token).is_ok());
    assert_eq!(
        verifier.decode(&tamper_signature(&new_token)),
        Err(JwtError::InvalidSignature)
    );

    let wrong_key = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::es256_pkcs8_der(Some("ec-old".to_owned()), es2_der()).expect("wrong key"),
    ))
    .expect("wrong ec");
    let wrong = wrong_key
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("wrong token");
    assert_eq!(verifier.decode(&wrong), Err(JwtError::InvalidSignature));

    let unknown_key = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::es256_pkcs8_der(Some("ec-missing".to_owned()), es1_der()).expect("unknown"),
    ))
    .expect("unknown ec");
    let unknown = unknown_key
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("unknown token");
    assert_eq!(
        verifier.decode(&unknown),
        Err(JwtError::UnknownKid("ec-missing".to_owned()))
    );

    let pem_jwt = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::es256_pem(Some("ec-pem".to_owned()), EC1_PEM).expect("ec pem"),
    ))
    .expect("pem ec jwt");
    let pem_token = pem_jwt
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("pem token");
    assert_eq!(header_of(&pem_token)["alg"], "ES256");
    assert!(pem_jwt.decode(&pem_token).is_ok());

    let rs_jwt = silent_app::Jwt::try_new(
        JwtConfig::default()
            .algorithm(JwtAlgorithm::Rs256)
            .key(JwtKey::rs256(b64u(RSA1_N), b64u(RSA1_E)).expect("rsa key")),
    )
    .expect("rs jwt");
    assert_eq!(
        rs_jwt.decode(&new_token),
        Err(JwtError::UnsupportedAlgorithm("ES256".to_owned()))
    );
    assert_eq!(
        pem_jwt.decode(
            &silent_app::Jwt::new(config())
                .encode(&JwtClaims::new("ada").expires_in(60))
                .expect("hs token")
        ),
        Err(JwtError::UnsupportedAlgorithm("HS256".to_owned()))
    );
}

#[test]
fn jwks_parses_valid_keys_and_skips_unsupported_entries() {
    let document = json!({
        "keys": [
            {"kty": "RSA", "kid": "rsa-1", "alg": "RS256", "n": RSA1_N, "e": RSA1_E},
            {"kty": "EC", "kid": "ec-1", "alg": "ES256", "crv": "P-256", "x": ES1_X, "y": ES1_Y},
            {"kty": "oct", "kid": "hmac-1", "k": "c2VjcmV0"},
            {"kty": "EC", "kid": "p384", "crv": "P-384", "x": ES1_X, "y": ES1_Y},
            {"kty": "RSA", "kid": "rsa-512", "alg": "RS512", "n": RSA1_N, "e": RSA1_E},
            {"kty": "OKP", "kid": "ed-1", "crv": "Ed25519", "x": "AAAA"}
        ]
    })
    .to_string();
    let set = JwtKeySet::from_jwks_json(&document).expect("jwks");
    assert_eq!(set.len(), 2);
    let algorithms = set
        .keys()
        .iter()
        .map(|key| (key.algorithm(), key.kid().map(str::to_owned)))
        .collect::<Vec<_>>();
    assert_eq!(
        algorithms,
        vec![
            (JwtAlgorithm::Rs256, Some("rsa-1".to_owned())),
            (JwtAlgorithm::Es256, Some("ec-1".to_owned()))
        ]
    );
}

#[test]
fn jwks_rejects_malformed_documents_and_keys() {
    assert!(matches!(
        JwtKeySet::from_jwks_json(""),
        Err(JwtError::InvalidJwks(_))
    ));
    assert!(matches!(
        JwtKeySet::from_jwks_json("not-json"),
        Err(JwtError::InvalidJwks(_))
    ));
    assert!(matches!(
        JwtKeySet::from_jwks_json(r#"{"keys":"nope"}"#),
        Err(JwtError::InvalidJwks(_))
    ));
    assert!(matches!(
        JwtKeySet::from_jwks_json(r#"{"keys":[{"kid":"x"}]}"#),
        Err(JwtError::InvalidJwks(_))
    ));
    assert!(matches!(
        JwtKeySet::from_jwks_json(r#"{"keys":[42]}"#),
        Err(JwtError::InvalidJwks(_))
    ));
    assert!(matches!(
        JwtKeySet::from_jwks_json(r#"{"keys":[{"kty":"RSA","kid":"x","n":"!!!","e":"AQAB"}]}"#),
        Err(JwtError::InvalidJwks(_))
    ));
    let small_n = URL_SAFE_NO_PAD.encode([1u8; 128]);
    let small =
        json!({"keys": [{"kty": "RSA", "kid": "small", "n": small_n, "e": RSA1_E}]}).to_string();
    assert!(matches!(
        JwtKeySet::from_jwks_json(&small),
        Err(JwtError::InvalidJwks(_))
    ));
    let short_x = URL_SAFE_NO_PAD.encode([1u8; 16]);
    let bad_ec =
        json!({"keys": [{"kty": "EC", "kid": "ec", "crv": "P-256", "x": short_x, "y": ES1_Y}]})
            .to_string();
    assert!(matches!(
        JwtKeySet::from_jwks_json(&bad_ec),
        Err(JwtError::InvalidJwks(_))
    ));
    let missing_crv =
        json!({"keys": [{"kty": "EC", "kid": "ec", "x": ES1_X, "y": ES1_Y}]}).to_string();
    assert!(matches!(
        JwtKeySet::from_jwks_json(&missing_crv),
        Err(JwtError::InvalidJwks(_))
    ));
    let duplicate = json!({"keys": [
        {"kty": "RSA", "kid": "same", "n": RSA1_N, "e": RSA1_E},
        {"kty": "RSA", "kid": "same", "n": RSA2_N, "e": RSA1_E}
    ]})
    .to_string();
    assert!(matches!(
        JwtKeySet::from_jwks_json(&duplicate),
        Err(JwtError::InvalidJwks(_))
    ));
    let too_large = format!(
        r#"{{"keys":[{{"kty":"RSA","n":"{}","e":"AQAB"}}]}}"#,
        "A".repeat(300 * 1024)
    );
    assert!(matches!(
        JwtKeySet::from_jwks_json(&too_large),
        Err(JwtError::InvalidJwks(_))
    ));
    assert!(matches!(
        JwtKey::rs256(vec![1u8; 128], b64u(RSA1_E)),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtKey::rs256(vec![0u8; 257], b64u(RSA1_E)),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtKey::es256(vec![0u8; 32], vec![0u8; 32]),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtKey::hs256(Vec::new()),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtKeySet::from_jwks_json(r#"{"keys":[]}"#).map(|set| set.is_empty()),
        Ok(true)
    ));
}

#[test]
fn jwt_selects_single_key_without_kid_and_rejects_ambiguous_set() {
    let signer = silent_app::Jwt::try_new(
        JwtConfig::default()
            .signing_key(JwtSigningKey::rs256_pkcs8_der(None, rsa1_der()).expect("key")),
    )
    .expect("signer");
    let token = signer
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("token");
    assert!(header_of(&token).get("kid").is_none());
    let single = silent_app::Jwt::try_new(
        JwtConfig::default()
            .algorithm(JwtAlgorithm::Rs256)
            .key(JwtKey::rs256(b64u(RSA1_N), b64u(RSA1_E)).expect("key")),
    )
    .expect("single verifier");
    assert!(single.decode(&token).is_ok());
    assert_eq!(
        single.encode(&JwtClaims::new("ada").expires_in(60)),
        Err(JwtError::MissingKey)
    );
    let ambiguous = silent_app::Jwt::try_new(
        JwtConfig::default()
            .algorithm(JwtAlgorithm::Rs256)
            .key(JwtKey::rs256(b64u(RSA1_N), b64u(RSA1_E)).expect("key 1"))
            .key(JwtKey::rs256(b64u(RSA2_N), b64u(RSA1_E)).expect("key 2")),
    )
    .expect("ambiguous verifier");
    assert_eq!(ambiguous.decode(&token), Err(JwtError::MissingKid));
}

#[test]
fn jwt_jwks_rsa_rotation_verifies_old_and_new_tokens() {
    let jwks = jwks_rsa(&[("rsa-old", RSA1_N, RSA1_E), ("rsa-new", RSA2_N, RSA1_E)]);
    let verifier = silent_app::Jwt::try_new(
        JwtConfig::default()
            .signing_key(
                JwtSigningKey::rs256_pkcs8_der(Some("rsa-new".to_owned()), rsa2_der())
                    .expect("new key"),
            )
            .jwks_json(&jwks)
            .expect("jwks"),
    )
    .expect("verifier");
    let old_signer = silent_app::Jwt::try_new(JwtConfig::default().signing_key(
        JwtSigningKey::rs256_pkcs8_der(Some("rsa-old".to_owned()), rsa1_der()).expect("old key"),
    ))
    .expect("old signer");
    let old_token = old_signer
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("old token");
    let new_token = verifier
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("new token");
    assert_eq!(header_of(&old_token)["kid"], "rsa-old");
    assert_eq!(header_of(&new_token)["kid"], "rsa-new");
    assert!(verifier.decode(&old_token).is_ok());
    assert!(verifier.decode(&new_token).is_ok());
}

#[test]
fn jwt_revokes_tokens_with_jti_and_ignores_expired_entries() {
    let jwt = silent_app::Jwt::new(config());
    let claims = JwtClaims::new("ada").expires_in(60).jwt_id("rev-1");
    let token = jwt.encode(&claims).expect("encode");
    assert!(jwt.decode(&token).is_ok());
    jwt.revoke(&claims).expect("revoke");
    assert_eq!(jwt.decode(&token), Err(JwtError::Revoked));

    let no_jti = JwtClaims::new("ada").expires_in(60);
    let no_jti_token = jwt.encode(&no_jti).expect("encode");
    jwt.revoke(&no_jti).expect("revoke without jti");
    assert!(jwt.decode(&no_jti_token).is_ok());

    let current = now();
    let expired = JwtClaims::new("ada")
        .expires_at(current - 120)
        .jwt_id("rev-expired");
    let expired_token = jwt.encode(&expired).expect("encode");
    jwt.revoke_jti("rev-expired", expired.exp)
        .expect("revoke expired");
    jwt.revoke_jti("rev-expired", expired.exp)
        .expect("idempotent revoke");
    assert_eq!(jwt.decode(&expired_token), Err(JwtError::Expired));

    let claims2 = JwtClaims::new("ada").expires_in(60).jwt_id("rev-2");
    let token2 = jwt.encode(&claims2).expect("encode");
    jwt.revoke_jti("rev-2", current + 60).expect("revoke jti");
    assert_eq!(jwt.decode(&token2), Err(JwtError::Revoked));
}

#[test]
fn memory_revocation_store_is_bounded_and_cleans_up() {
    let current = now();
    let store = MemoryRevocationStore::with_max_entries(2);
    store.revoke("a", current + 300);
    store.revoke("b", current + 100);
    store.revoke("c", current + 200);
    assert!(store.len() <= 2);
    assert!(!store.is_revoked("b", current));
    assert!(store.is_revoked("a", current));
    assert!(store.is_revoked("c", current));
    assert!(!store.is_revoked("a", current + 400));
    assert_eq!(store.cleanup(current + 400), 1);
    assert_eq!(store.len(), 0);

    store.revoke("expired", current - 10);
    assert!(!store.is_revoked("expired", current));
    store.revoke("short", current + 5);
    assert_eq!(store.cleanup(current + 6), 1);
    assert!(store.is_empty());
    assert_eq!(store.max_entries(), 2);
    let default_store = MemoryRevocationStore::new();
    assert_eq!(
        default_store.max_entries(),
        MemoryRevocationStore::DEFAULT_MAX_ENTRIES
    );
}

#[derive(Default)]
struct TestRevocationStore {
    entries: Mutex<HashMap<String, i64>>,
}

impl RevocationStore for TestRevocationStore {
    fn revoke(&self, jti: &str, expires_at: i64) {
        self.entries
            .lock()
            .expect("lock")
            .insert(jti.to_owned(), expires_at);
    }

    fn is_revoked(&self, jti: &str, now: i64) -> bool {
        self.entries
            .lock()
            .expect("lock")
            .get(jti)
            .is_some_and(|expires_at| *expires_at > now)
    }
}

#[test]
fn jwt_supports_external_revocation_store_and_maps_error_to_401() {
    let store = Arc::new(TestRevocationStore::default());
    let jwt = silent_app::Jwt::try_new(config().revocation_store(store.clone())).expect("jwt");
    let claims = JwtClaims::new("ada").expires_in(60).jwt_id("external-1");
    let token = jwt.encode(&claims).expect("encode");
    assert!(jwt.decode(&token).is_ok());
    jwt.revoke(&claims).expect("revoke");
    assert!(store
        .entries
        .lock()
        .expect("lock")
        .contains_key("external-1"));
    assert_eq!(jwt.decode(&token), Err(JwtError::Revoked));

    let app = App::new().with_jwt(jwt);
    let revoked = block_on(app.call(bearer_request("/me", &token)));
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&revoked, "www-authenticate").as_deref(),
        Some(BEARER_INVALID_TOKEN)
    );
    assert_eq!(
        AppError::from(JwtError::Revoked).status_code(),
        StatusCode::UNAUTHORIZED
    );
    assert!(JwtError::Revoked.message().contains("revoked"));
}

#[test]
fn jwt_fail_fast_rejects_missing_keys_and_strict_empty_config() {
    assert_eq!(
        silent_app::Jwt::try_new(JwtConfig::default()).err(),
        Some(JwtError::MissingKey)
    );
    assert_eq!(JwtConfig::default().validate(), Err(JwtError::MissingKey));
    assert_eq!(
        silent_app::Jwt::try_new(JwtConfig::default().strict()).err(),
        Some(JwtError::MissingKey)
    );
    assert_eq!(
        silent_app::Jwt::try_new(JwtConfig::new(Vec::new()).strict()).err(),
        Some(JwtError::MissingKey)
    );
    let strict = silent_app::Jwt::new(JwtConfig::default().strict());
    assert_eq!(
        strict.encode(&JwtClaims::new("ada").expires_in(60)),
        Err(JwtError::MissingKey)
    );
    assert_eq!(strict.decode("a.b.c"), Err(JwtError::MissingKey));

    let legacy = silent_app::Jwt::new(JwtConfig::default());
    let token = legacy
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("ephemeral secret");
    assert!(legacy.decode(&token).is_ok());
    assert!(legacy.config().secret.len() >= 32);

    let strict_secret = silent_app::Jwt::try_new(JwtConfig::new(SECRET).strict()).expect("strict");
    let token = strict_secret
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("encode");
    assert!(strict_secret.decode(&token).is_ok());

    let strict_rsa = silent_app::Jwt::try_new(
        JwtConfig::default()
            .strict()
            .algorithm(JwtAlgorithm::Rs256)
            .signing_key(
                JwtSigningKey::rs256_pkcs8_der(Some("rsa-1".to_owned()), rsa1_der()).expect("key"),
            ),
    )
    .expect("strict rsa");
    let token = strict_rsa
        .encode(&JwtClaims::new("ada").expires_in(60))
        .expect("encode");
    assert!(strict_rsa.decode(&token).is_ok());

    let mismatch = JwtConfig::default()
        .signing_key(JwtSigningKey::es256_pkcs8_der(Some("ec".to_owned()), es1_der()).expect("ec"))
        .algorithm(JwtAlgorithm::Rs256);
    assert_eq!(
        mismatch.validate(),
        Err(JwtError::AlgorithmMismatch {
            expected: JwtAlgorithm::Rs256,
            actual: JwtAlgorithm::Es256
        })
    );

    let multiple_signing = JwtConfig::default()
        .signing_key(JwtSigningKey::hs256_with_kid("one", b"one".to_vec()).expect("one"))
        .signing_key(JwtSigningKey::hs256_with_kid("two", b"two".to_vec()).expect("two"));
    assert_eq!(multiple_signing.validate(), Err(JwtError::MissingKid));
    assert_eq!(
        multiple_signing.active_kid("ghost").validate(),
        Err(JwtError::UnknownKid("ghost".to_owned()))
    );
}

#[test]
fn jwt_rejects_invalid_keys_pem_and_oversized_inputs() {
    assert!(matches!(
        JwtSigningKey::rs256_pkcs8_der(None, b64(RSA1024_DER_B64)),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::rs256_pkcs8_der(None, Vec::new()),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::rs256_pem(None, "not a pem"),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::rs256_pem(
            None,
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----"
        ),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::es256_pem(
            None,
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----"
        ),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::es256_pem(
            None,
            "-----BEGIN PRIVATE KEY-----\nMIGHAgEA\n-----END PRIVATE KEY-----"
        ),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::hs256(Vec::new()),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::from_pkcs8(JwtAlgorithm::Hs256, None, Vec::new()),
        Err(JwtError::InvalidKey(_))
    ));
    assert!(matches!(
        JwtSigningKey::es256_pkcs8_der(Some(String::new()), es1_der()),
        Err(JwtError::InvalidKey(_))
    ));
    let jwt = silent_app::Jwt::new(config());
    assert_eq!(jwt.decode(&"a".repeat(70 * 1024)), Err(JwtError::Malformed));
}

#[test]
fn jwt_config_and_keys_debug_redact_secrets() {
    let secret = b"super-secret-value-that-must-not-leak";
    let cfg = JwtConfig::new(secret.to_vec())
        .issuer("silent")
        .active_kid("kid")
        .strict();
    let debug = format!("{cfg:?}");
    assert!(!debug.contains("super-secret-value"));
    assert!(debug.contains("<redacted>"));

    let signing =
        JwtSigningKey::rs256_pkcs8_der(Some("rsa".to_owned()), rsa1_der()).expect("rsa key");
    let cfg = JwtConfig::default().signing_key(signing.clone());
    let debug = format!("{cfg:?}");
    assert!(!debug.contains("PRIVATE KEY"));
    assert!(!debug.contains("MIIEvg"));
    assert!(debug.contains("<redacted>"));
    let signing_debug = format!("{signing:?}");
    assert!(!signing_debug.contains("MIIEvg"));
    assert!(!signing_debug.contains("PRIVATE KEY"));
    assert!(signing_debug.contains("<redacted>"));

    let jwt = silent_app::Jwt::new(config());
    let jwt_debug = format!("{jwt:?}");
    assert!(!jwt_debug.contains("jwt-test-secret"));
    let hs_key = JwtKey::hs256(secret.to_vec()).expect("hs key");
    let key_debug = format!("{hs_key:?}");
    assert!(!key_debug.contains("super-secret-value"));
    assert!(key_debug.contains("<redacted>"));
    let set = JwtKeySet::new().with_key(hs_key);
    let set_debug = format!("{set:?}");
    assert!(!set_debug.contains("super-secret-value"));
    let signing_debug = format!("{:?}", JwtSigningKey::hs256(secret.to_vec()).expect("hs"));
    assert!(!signing_debug.contains("super-secret-value"));
}
