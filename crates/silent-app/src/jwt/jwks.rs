use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::Deserialize;

use crate::jwt::keys::{validate_rsa_components, JwtKey, JwtKeySet};
use crate::jwt::JwtError;

const MAX_JWKS_BYTES: usize = 256 * 1024;
const MAX_JWKS_KEYS: usize = 256;

#[derive(Deserialize)]
struct JwksDocument {
    keys: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct JwkEntry {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

impl JwtKeySet {
    pub fn from_jwks_json(json: &str) -> Result<Self, JwtError> {
        if json.is_empty() || json.len() > MAX_JWKS_BYTES {
            return Err(JwtError::InvalidJwks(
                "JWKS document is empty or too large".to_owned(),
            ));
        }
        let document: JwksDocument =
            serde_json::from_str(json).map_err(|error| JwtError::InvalidJwks(error.to_string()))?;
        if document.keys.len() > MAX_JWKS_KEYS {
            return Err(JwtError::InvalidJwks(
                "JWKS contains too many keys".to_owned(),
            ));
        }
        let mut set = Self::new();
        for (index, value) in document.keys.into_iter().enumerate() {
            let Some(object) = value.as_object() else {
                return Err(JwtError::InvalidJwks(format!(
                    "key at index {index} is not an object"
                )));
            };
            if !object.contains_key("kty") {
                return Err(JwtError::InvalidJwks(format!(
                    "key at index {index} has no kty"
                )));
            }
            let entry: JwkEntry = serde_json::from_value(value).map_err(|error| {
                JwtError::InvalidJwks(format!("key at index {index} is invalid: {error}"))
            })?;
            let Some(key) = parse_entry(&entry, index)? else {
                continue;
            };
            if let Some(kid) = key.kid() {
                if set.keys().iter().any(|existing| {
                    existing.algorithm() == key.algorithm() && existing.kid() == Some(kid)
                }) {
                    return Err(JwtError::InvalidJwks(format!(
                        "duplicate key id `{kid}` at index {index}"
                    )));
                }
            }
            set.insert(key);
        }
        Ok(set)
    }
}

fn parse_entry(entry: &JwkEntry, index: usize) -> Result<Option<JwtKey>, JwtError> {
    match entry.kty.as_str() {
        "RSA" => {
            if let Some(algorithm) = entry.alg.as_deref() {
                if algorithm != "RS256" {
                    return Ok(None);
                }
            }
            let n = decode_field(entry.n.as_deref(), "n", index)?;
            let e = decode_field(entry.e.as_deref(), "e", index)?;
            validate_rsa_components(&n, &e).map_err(|error| {
                JwtError::InvalidJwks(format!("key at index {index} is invalid: {error}"))
            })?;
            let key = match &entry.kid {
                Some(kid) => JwtKey::rs256_with_kid(kid.clone(), n, e),
                None => JwtKey::rs256(n, e),
            }
            .map_err(|error| wrap_key_error(error, index))?;
            Ok(Some(key))
        }
        "EC" => {
            if let Some(algorithm) = entry.alg.as_deref() {
                if algorithm != "ES256" {
                    return Ok(None);
                }
            }
            let Some(crv) = entry.crv.as_deref() else {
                return Err(JwtError::InvalidJwks(format!(
                    "key at index {index} has no crv"
                )));
            };
            if crv != "P-256" {
                return Ok(None);
            }
            let x = decode_field(entry.x.as_deref(), "x", index)?;
            let y = decode_field(entry.y.as_deref(), "y", index)?;
            let key = match &entry.kid {
                Some(kid) => JwtKey::es256_with_kid(kid.clone(), x, y),
                None => JwtKey::es256(x, y),
            }
            .map_err(|error| wrap_key_error(error, index))?;
            Ok(Some(key))
        }
        _ => Ok(None),
    }
}

fn decode_field(value: Option<&str>, field: &str, index: usize) -> Result<Vec<u8>, JwtError> {
    let Some(value) = value else {
        return Err(JwtError::InvalidJwks(format!(
            "key at index {index} is missing `{field}`"
        )));
    };
    if value.is_empty() || value.len() > 4096 {
        return Err(JwtError::InvalidJwks(format!(
            "key at index {index} field `{field}` has invalid length"
        )));
    }
    URL_SAFE_NO_PAD.decode(value).map_err(|_| {
        JwtError::InvalidJwks(format!(
            "key at index {index} field `{field}` is not valid base64url"
        ))
    })
}

fn wrap_key_error(error: JwtError, index: usize) -> JwtError {
    JwtError::InvalidJwks(format!(
        "key at index {index} is invalid: {}",
        error.message()
    ))
}
