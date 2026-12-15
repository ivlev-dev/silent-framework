use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::hmac;
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, ECDSA_P256_SHA256_FIXED, ECDSA_P256_SHA256_FIXED_SIGNING,
    RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256,
};
use ring::signature::{KeyPair as _, RsaKeyPair};

use crate::jwt::JwtError;

const MAX_KEY_INPUT: usize = 64 * 1024;
const MIN_RSA_BITS: usize = 2048;
const MAX_RSA_BITS: usize = 8192;
const P256_FIELD_LEN: usize = 32;
const P256_POINT_LEN: usize = 65;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JwtAlgorithm {
    Hs256,
    Rs256,
    Es256,
}

impl JwtAlgorithm {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hs256 => "HS256",
            Self::Rs256 => "RS256",
            Self::Es256 => "ES256",
        }
    }
}

impl fmt::Display for JwtAlgorithm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for JwtAlgorithm {
    type Err = JwtError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "HS256" => Ok(Self::Hs256),
            "RS256" => Ok(Self::Rs256),
            "ES256" => Ok(Self::Es256),
            other => Err(JwtError::UnsupportedAlgorithm(other.to_owned())),
        }
    }
}

#[derive(Clone)]
pub struct JwtKey {
    inner: JwtKeyInner,
}

#[derive(Clone)]
enum JwtKeyInner {
    Hs256 {
        kid: Option<String>,
        secret: Vec<u8>,
    },
    Rs256 {
        kid: Option<String>,
        n: Vec<u8>,
        e: Vec<u8>,
    },
    Es256 {
        kid: Option<String>,
        x: Vec<u8>,
        y: Vec<u8>,
    },
}

impl fmt::Debug for JwtKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtKey")
            .field("algorithm", &self.algorithm())
            .field("kid", &self.kid())
            .field("material", &"<redacted>")
            .finish()
    }
}

impl JwtKey {
    pub fn hs256(secret: impl Into<Vec<u8>>) -> Result<Self, JwtError> {
        Self::hs256_with_kid_value(None, secret.into())
    }

    pub fn hs256_with_kid(
        kid: impl Into<String>,
        secret: impl Into<Vec<u8>>,
    ) -> Result<Self, JwtError> {
        Self::hs256_with_kid_value(Some(kid.into()), secret.into())
    }

    fn hs256_with_kid_value(kid: Option<String>, secret: Vec<u8>) -> Result<Self, JwtError> {
        if secret.is_empty() {
            return Err(JwtError::InvalidKey("HMAC secret is empty".to_owned()));
        }
        if secret.len() > MAX_KEY_INPUT {
            return Err(JwtError::InvalidKey("HMAC secret is too large".to_owned()));
        }
        validate_kid(kid.as_deref())?;
        Ok(Self {
            inner: JwtKeyInner::Hs256 { kid, secret },
        })
    }

    pub fn rs256(n: impl Into<Vec<u8>>, e: impl Into<Vec<u8>>) -> Result<Self, JwtError> {
        Self::rs256_with_kid_value(None, n.into(), e.into())
    }

    pub fn rs256_with_kid(
        kid: impl Into<String>,
        n: impl Into<Vec<u8>>,
        e: impl Into<Vec<u8>>,
    ) -> Result<Self, JwtError> {
        Self::rs256_with_kid_value(Some(kid.into()), n.into(), e.into())
    }

    fn rs256_with_kid_value(kid: Option<String>, n: Vec<u8>, e: Vec<u8>) -> Result<Self, JwtError> {
        validate_kid(kid.as_deref())?;
        validate_rsa_components(&n, &e)?;
        Ok(Self {
            inner: JwtKeyInner::Rs256 { kid, n, e },
        })
    }

    pub fn es256(x: impl Into<Vec<u8>>, y: impl Into<Vec<u8>>) -> Result<Self, JwtError> {
        Self::es256_with_kid_value(None, x.into(), y.into())
    }

    pub fn es256_with_kid(
        kid: impl Into<String>,
        x: impl Into<Vec<u8>>,
        y: impl Into<Vec<u8>>,
    ) -> Result<Self, JwtError> {
        Self::es256_with_kid_value(Some(kid.into()), x.into(), y.into())
    }

    fn es256_with_kid_value(kid: Option<String>, x: Vec<u8>, y: Vec<u8>) -> Result<Self, JwtError> {
        validate_kid(kid.as_deref())?;
        validate_ec_components(&x, &y)?;
        Ok(Self {
            inner: JwtKeyInner::Es256 { kid, x, y },
        })
    }

    pub fn algorithm(&self) -> JwtAlgorithm {
        match &self.inner {
            JwtKeyInner::Hs256 { .. } => JwtAlgorithm::Hs256,
            JwtKeyInner::Rs256 { .. } => JwtAlgorithm::Rs256,
            JwtKeyInner::Es256 { .. } => JwtAlgorithm::Es256,
        }
    }

    pub fn kid(&self) -> Option<&str> {
        match &self.inner {
            JwtKeyInner::Hs256 { kid, .. }
            | JwtKeyInner::Rs256 { kid, .. }
            | JwtKeyInner::Es256 { kid, .. } => kid.as_deref(),
        }
    }

    pub(crate) fn to_signing_key(&self) -> Option<SigningKey> {
        match &self.inner {
            JwtKeyInner::Hs256 { kid, secret } => Some(SigningKey::Hs256 {
                kid: kid.clone(),
                key: hmac::Key::new(hmac::HMAC_SHA256, secret),
            }),
            _ => None,
        }
    }
}

impl From<JwtKey> for VerificationKey {
    fn from(key: JwtKey) -> Self {
        match key.inner {
            JwtKeyInner::Hs256 { kid, secret } => Self::Hs256 {
                kid,
                key: hmac::Key::new(hmac::HMAC_SHA256, &secret),
            },
            JwtKeyInner::Rs256 { kid, n, e } => Self::Rs256 { kid, n, e },
            JwtKeyInner::Es256 { kid, x, y } => {
                let mut point = Vec::with_capacity(P256_POINT_LEN);
                point.push(0x04);
                point.extend_from_slice(&x);
                point.extend_from_slice(&y);
                Self::Es256 { kid, point }
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct JwtKeySet {
    keys: Vec<JwtKey>,
}

impl fmt::Debug for JwtKeySet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let descriptions = self
            .keys
            .iter()
            .map(|key| (key.algorithm(), key.kid().map(str::to_owned)))
            .collect::<Vec<_>>();
        formatter
            .debug_struct("JwtKeySet")
            .field("keys", &descriptions)
            .finish()
    }
}

impl JwtKeySet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_keys<I>(keys: I) -> Self
    where
        I: IntoIterator<Item = JwtKey>,
    {
        Self {
            keys: keys.into_iter().collect(),
        }
    }

    pub fn with_key(mut self, key: JwtKey) -> Self {
        self.keys.push(key);
        self
    }

    pub fn insert(&mut self, key: JwtKey) {
        self.keys.push(key);
    }

    pub fn keys(&self) -> &[JwtKey] {
        &self.keys
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub(crate) fn keys_for(&self, algorithm: JwtAlgorithm) -> impl Iterator<Item = &JwtKey> {
        self.keys
            .iter()
            .filter(move |key| key.algorithm() == algorithm)
    }

    pub(crate) fn into_keys(self) -> Vec<JwtKey> {
        self.keys
    }
}

#[derive(Clone)]
pub struct JwtSigningKey {
    kid: Option<String>,
    algorithm: JwtAlgorithm,
    material: SigningMaterial,
}

#[derive(Clone)]
enum SigningMaterial {
    Hs256(Vec<u8>),
    Rs256 {
        key: Arc<RsaKeyPair>,
        n: Vec<u8>,
        e: Vec<u8>,
    },
    Es256 {
        key: Arc<EcdsaKeyPair>,
        point: Vec<u8>,
    },
}

impl fmt::Debug for JwtSigningKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtSigningKey")
            .field("algorithm", &self.algorithm)
            .field("kid", &self.kid)
            .field("material", &"<redacted>")
            .finish()
    }
}

impl JwtSigningKey {
    pub fn hs256(secret: impl Into<Vec<u8>>) -> Result<Self, JwtError> {
        Self::hs256_with_kid_value(None, secret.into())
    }

    pub fn hs256_with_kid(
        kid: impl Into<String>,
        secret: impl Into<Vec<u8>>,
    ) -> Result<Self, JwtError> {
        Self::hs256_with_kid_value(Some(kid.into()), secret.into())
    }

    fn hs256_with_kid_value(kid: Option<String>, secret: Vec<u8>) -> Result<Self, JwtError> {
        if secret.is_empty() {
            return Err(JwtError::InvalidKey("HMAC secret is empty".to_owned()));
        }
        if secret.len() > MAX_KEY_INPUT {
            return Err(JwtError::InvalidKey("HMAC secret is too large".to_owned()));
        }
        validate_kid(kid.as_deref())?;
        Ok(Self {
            kid,
            algorithm: JwtAlgorithm::Hs256,
            material: SigningMaterial::Hs256(secret),
        })
    }

    pub fn from_pkcs8(
        algorithm: JwtAlgorithm,
        kid: Option<String>,
        der: impl AsRef<[u8]>,
    ) -> Result<Self, JwtError> {
        validate_kid(kid.as_deref())?;
        let der = der.as_ref();
        if der.is_empty() {
            return Err(JwtError::InvalidKey("PKCS#8 key is empty".to_owned()));
        }
        if der.len() > MAX_KEY_INPUT {
            return Err(JwtError::InvalidKey("PKCS#8 key is too large".to_owned()));
        }
        match algorithm {
            JwtAlgorithm::Hs256 => Err(JwtError::InvalidKey(
                "HS256 keys are symmetric, use JwtSigningKey::hs256".to_owned(),
            )),
            JwtAlgorithm::Rs256 => {
                let key = RsaKeyPair::from_pkcs8(der)
                    .map_err(|error| JwtError::InvalidKey(error.to_string()))?;
                let components: ring::signature::RsaPublicKeyComponents<Vec<u8>> =
                    key.public().into();
                if components.n.len() < (MIN_RSA_BITS / 8) {
                    return Err(JwtError::InvalidKey(
                        "RSA key must be at least 2048 bits".to_owned(),
                    ));
                }
                Ok(Self {
                    kid,
                    algorithm,
                    material: SigningMaterial::Rs256 {
                        key: Arc::new(key),
                        n: components.n,
                        e: components.e,
                    },
                })
            }
            JwtAlgorithm::Es256 => {
                let rng = SystemRandom::new();
                let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &rng)
                    .map_err(|error| JwtError::InvalidKey(error.to_string()))?;
                let point = key.public_key().as_ref().to_vec();
                if point.len() != P256_POINT_LEN || point.first() != Some(&0x04) {
                    return Err(JwtError::InvalidKey(
                        "ES256 public key must be an uncompressed P-256 point".to_owned(),
                    ));
                }
                Ok(Self {
                    kid,
                    algorithm,
                    material: SigningMaterial::Es256 {
                        key: Arc::new(key),
                        point,
                    },
                })
            }
        }
    }

    pub fn from_pem(
        algorithm: JwtAlgorithm,
        kid: Option<String>,
        pem: &str,
    ) -> Result<Self, JwtError> {
        let der = decode_pem_private_key(pem)?;
        Self::from_pkcs8(algorithm, kid, der)
    }

    pub fn rs256_pkcs8_der(kid: Option<String>, der: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        Self::from_pkcs8(JwtAlgorithm::Rs256, kid, der)
    }

    pub fn rs256_pem(kid: Option<String>, pem: &str) -> Result<Self, JwtError> {
        Self::from_pem(JwtAlgorithm::Rs256, kid, pem)
    }

    pub fn es256_pkcs8_der(kid: Option<String>, der: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        Self::from_pkcs8(JwtAlgorithm::Es256, kid, der)
    }

    pub fn es256_pem(kid: Option<String>, pem: &str) -> Result<Self, JwtError> {
        Self::from_pem(JwtAlgorithm::Es256, kid, pem)
    }

    pub fn algorithm(&self) -> JwtAlgorithm {
        self.algorithm
    }

    pub fn kid(&self) -> Option<&str> {
        self.kid.as_deref()
    }

    pub fn verification_key(&self) -> JwtKey {
        match &self.material {
            SigningMaterial::Hs256(secret) => match &self.kid {
                Some(kid) => JwtKey {
                    inner: JwtKeyInner::Hs256 {
                        kid: Some(kid.clone()),
                        secret: secret.clone(),
                    },
                },
                None => JwtKey {
                    inner: JwtKeyInner::Hs256 {
                        kid: None,
                        secret: secret.clone(),
                    },
                },
            },
            SigningMaterial::Rs256 { n, e, .. } => JwtKey {
                inner: JwtKeyInner::Rs256 {
                    kid: self.kid.clone(),
                    n: n.clone(),
                    e: e.clone(),
                },
            },
            SigningMaterial::Es256 { point, .. } => JwtKey {
                inner: JwtKeyInner::Es256 {
                    kid: self.kid.clone(),
                    x: point[1..1 + P256_FIELD_LEN].to_vec(),
                    y: point[1 + P256_FIELD_LEN..].to_vec(),
                },
            },
        }
    }

    pub(crate) fn to_signing_key(&self) -> SigningKey {
        match &self.material {
            SigningMaterial::Hs256(secret) => SigningKey::Hs256 {
                kid: self.kid.clone(),
                key: hmac::Key::new(hmac::HMAC_SHA256, secret),
            },
            SigningMaterial::Rs256 { key, .. } => SigningKey::Rs256 {
                kid: self.kid.clone(),
                key: Arc::clone(key),
            },
            SigningMaterial::Es256 { key, .. } => SigningKey::Es256 {
                kid: self.kid.clone(),
                key: Arc::clone(key),
            },
        }
    }
}

pub(crate) enum SigningKey {
    Hs256 {
        kid: Option<String>,
        key: hmac::Key,
    },
    Rs256 {
        kid: Option<String>,
        key: Arc<RsaKeyPair>,
    },
    Es256 {
        kid: Option<String>,
        key: Arc<EcdsaKeyPair>,
    },
}

impl SigningKey {
    pub(crate) fn kid(&self) -> Option<&str> {
        match self {
            Self::Hs256 { kid, .. } | Self::Rs256 { kid, .. } | Self::Es256 { kid, .. } => {
                kid.as_deref()
            }
        }
    }

    pub(crate) fn algorithm(&self) -> JwtAlgorithm {
        match self {
            Self::Hs256 { .. } => JwtAlgorithm::Hs256,
            Self::Rs256 { .. } => JwtAlgorithm::Rs256,
            Self::Es256 { .. } => JwtAlgorithm::Es256,
        }
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Result<Vec<u8>, JwtError> {
        match self {
            Self::Hs256 { key, .. } => Ok(hmac::sign(key, message).as_ref().to_vec()),
            Self::Rs256 { key, .. } => {
                let mut signature = vec![0u8; key.public().modulus_len()];
                let rng = SystemRandom::new();
                key.sign(&RSA_PKCS1_SHA256, &rng, message, &mut signature)
                    .map_err(|_| JwtError::SigningFailed)?;
                Ok(signature)
            }
            Self::Es256 { key, .. } => {
                let rng = SystemRandom::new();
                let signature = key
                    .sign(&rng, message)
                    .map_err(|_| JwtError::SigningFailed)?;
                Ok(signature.as_ref().to_vec())
            }
        }
    }
}

pub(crate) enum VerificationKey {
    Hs256 {
        kid: Option<String>,
        key: hmac::Key,
    },
    Rs256 {
        kid: Option<String>,
        n: Vec<u8>,
        e: Vec<u8>,
    },
    Es256 {
        kid: Option<String>,
        point: Vec<u8>,
    },
}

impl VerificationKey {
    pub(crate) fn algorithm(&self) -> JwtAlgorithm {
        match self {
            Self::Hs256 { .. } => JwtAlgorithm::Hs256,
            Self::Rs256 { .. } => JwtAlgorithm::Rs256,
            Self::Es256 { .. } => JwtAlgorithm::Es256,
        }
    }

    pub(crate) fn kid(&self) -> Option<&str> {
        match self {
            Self::Hs256 { kid, .. } | Self::Rs256 { kid, .. } | Self::Es256 { kid, .. } => {
                kid.as_deref()
            }
        }
    }

    pub(crate) fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), JwtError> {
        match self {
            Self::Hs256 { key, .. } => {
                hmac::verify(key, message, signature).map_err(|_| JwtError::InvalidSignature)
            }
            Self::Rs256 { n, e, .. } => {
                let components = ring::signature::RsaPublicKeyComponents {
                    n: n.as_slice(),
                    e: e.as_slice(),
                };
                components
                    .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
                    .map_err(|_| JwtError::InvalidSignature)
            }
            Self::Es256 { point, .. } => {
                let public_key =
                    ring::signature::UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point);
                public_key
                    .verify(message, signature)
                    .map_err(|_| JwtError::InvalidSignature)
            }
        }
    }
}

pub(crate) fn validate_rsa_components(n: &[u8], e: &[u8]) -> Result<(), JwtError> {
    if n.is_empty() || n.len() > MAX_RSA_BITS / 8 {
        return Err(JwtError::InvalidKey(
            "RSA modulus must be between 2048 and 8192 bits".to_owned(),
        ));
    }
    if n[0] == 0 {
        return Err(JwtError::InvalidKey(
            "RSA modulus has a leading zero byte".to_owned(),
        ));
    }
    let bits = (n.len() - 1) * 8 + (8 - n[0].leading_zeros() as usize);
    if !(MIN_RSA_BITS..=MAX_RSA_BITS).contains(&bits) {
        return Err(JwtError::InvalidKey(
            "RSA modulus must be between 2048 and 8192 bits".to_owned(),
        ));
    }
    if e.is_empty() || e.len() > 8 || e[0] == 0 {
        return Err(JwtError::InvalidKey("RSA exponent is malformed".to_owned()));
    }
    if e.len() == 1 && e[0] < 3 {
        return Err(JwtError::InvalidKey(
            "RSA exponent must be at least 3".to_owned(),
        ));
    }
    if e[e.len() - 1] & 1 == 0 {
        return Err(JwtError::InvalidKey("RSA exponent must be odd".to_owned()));
    }
    Ok(())
}

pub(crate) fn validate_ec_components(x: &[u8], y: &[u8]) -> Result<(), JwtError> {
    if x.len() != P256_FIELD_LEN || y.len() != P256_FIELD_LEN {
        return Err(JwtError::InvalidKey(
            "P-256 coordinates must be 32 bytes".to_owned(),
        ));
    }
    if x.iter().all(|byte| *byte == 0) && y.iter().all(|byte| *byte == 0) {
        return Err(JwtError::InvalidKey(
            "P-256 point must not be the point at infinity".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_kid(kid: Option<&str>) -> Result<(), JwtError> {
    if let Some(kid) = kid {
        if kid.is_empty() {
            return Err(JwtError::InvalidKey("key id must not be empty".to_owned()));
        }
        if kid.len() > 256 {
            return Err(JwtError::InvalidKey("key id is too long".to_owned()));
        }
        if kid.chars().any(char::is_control) {
            return Err(JwtError::InvalidKey(
                "key id contains control characters".to_owned(),
            ));
        }
    }
    Ok(())
}

fn decode_pem_private_key(pem: &str) -> Result<Vec<u8>, JwtError> {
    if pem.is_empty() || pem.len() > MAX_KEY_INPUT {
        return Err(JwtError::InvalidKey(
            "PEM input is empty or too large".to_owned(),
        ));
    }
    let mut begin_label: Option<String> = None;
    let mut base64 = String::new();
    for line in pem.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(rest) = line.strip_prefix("-----BEGIN ") {
            if begin_label.is_some() {
                return Err(JwtError::InvalidKey(
                    "PEM contains multiple blocks".to_owned(),
                ));
            }
            let Some(label) = rest.strip_suffix("-----") else {
                return Err(JwtError::InvalidKey("malformed PEM header".to_owned()));
            };
            if label != "PRIVATE KEY" {
                return Err(JwtError::InvalidKey(format!(
                    "unsupported PEM label `{label}`"
                )));
            }
            begin_label = Some(label.to_owned());
            continue;
        }
        if let Some(rest) = line.strip_prefix("-----END ") {
            let Some(label) = rest.strip_suffix("-----") else {
                return Err(JwtError::InvalidKey("malformed PEM footer".to_owned()));
            };
            match &begin_label {
                Some(begin) if begin == label => {
                    let bytes = STANDARD
                        .decode(base64.as_bytes())
                        .map_err(|_| JwtError::InvalidKey("invalid PEM base64".to_owned()))?;
                    if bytes.is_empty() || bytes.len() > MAX_KEY_INPUT {
                        return Err(JwtError::InvalidKey(
                            "PEM body is empty or too large".to_owned(),
                        ));
                    }
                    return Ok(bytes);
                }
                Some(_) => {
                    return Err(JwtError::InvalidKey(
                        "PEM header and footer do not match".to_owned(),
                    ))
                }
                None => return Err(JwtError::InvalidKey("PEM footer without header".to_owned())),
            }
        }
        if begin_label.is_none() {
            return Err(JwtError::InvalidKey(
                "unexpected PEM content before header".to_owned(),
            ));
        }
        if !line.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/' || byte == b'='
        }) {
            return Err(JwtError::InvalidKey(
                "invalid character in PEM body".to_owned(),
            ));
        }
        base64.push_str(line);
    }
    Err(JwtError::InvalidKey("PEM footer is missing".to_owned()))
}
