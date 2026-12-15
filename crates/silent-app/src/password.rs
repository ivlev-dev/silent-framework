use std::fmt;
use std::str::FromStr;

use argon2::{Algorithm, Argon2, Params, Version};
use password_hash::rand_core::OsRng;
use password_hash::{PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString};

pub const DEFAULT_ARGON2_M_COST: u32 = 19 * 1024;
pub const DEFAULT_ARGON2_T_COST: u32 = 2;
pub const DEFAULT_ARGON2_P_COST: u32 = 1;
pub const DEFAULT_ARGON2_OUTPUT_LEN: usize = 32;
pub const MIN_ARGON2_OUTPUT_LEN: usize = password_hash::Output::MIN_LENGTH;
pub const MAX_ARGON2_OUTPUT_LEN: usize = password_hash::Output::MAX_LENGTH;
pub const ARGON2ID_VERSION: u32 = 19;
pub const MAX_ARGON2_PASSWORD_LEN: usize = 1_024;
pub const ARGON2ID_SALT_LEN: usize = 16;

pub const DEFAULT_BCRYPT_COST: u32 = 12;
pub const MIN_BCRYPT_COST: u32 = 4;
pub const MAX_BCRYPT_COST: u32 = 31;
pub const MAX_BCRYPT_PASSWORD_LEN: usize = 71;

const ARGON2ID_IDENT: &str = "argon2id";
const BCRYPT_IDENTS: [&str; 4] = ["2a", "2b", "2x", "2y"];
const BCRYPT_CURRENT_PREFIX: &str = "$2b$";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordError {
    Hash(String),
    Verify(String),
    InvalidHash,
    PasswordTooLong { max: usize, actual: usize },
    UnsupportedAlgorithm(String),
    InvalidParams(String),
}

impl fmt::Display for PasswordError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hash(reason) => write!(formatter, "password hashing failed: {reason}"),
            Self::Verify(reason) => write!(formatter, "password verification failed: {reason}"),
            Self::InvalidHash => formatter.write_str("malformed password hash"),
            Self::PasswordTooLong { max, actual } => write!(
                formatter,
                "password is too long: {actual} bytes, at most {max} bytes are accepted"
            ),
            Self::UnsupportedAlgorithm(algorithm) => {
                write!(
                    formatter,
                    "unsupported password hashing algorithm: {algorithm}"
                )
            }
            Self::InvalidParams(reason) => {
                write!(formatter, "invalid password hashing parameters: {reason}")
            }
        }
    }
}

impl std::error::Error for PasswordError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PasswordAlgorithm {
    Argon2id,
    Bcrypt,
}

impl PasswordAlgorithm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Argon2id => ARGON2ID_IDENT,
            Self::Bcrypt => "bcrypt",
        }
    }

    pub fn identify(encoded_hash: &str) -> Result<Self, PasswordError> {
        let body = encoded_hash
            .strip_prefix('$')
            .ok_or(PasswordError::InvalidHash)?;
        let (ident, remainder) = body.split_once('$').ok_or(PasswordError::InvalidHash)?;
        if ident.is_empty() || remainder.is_empty() {
            return Err(PasswordError::InvalidHash);
        }
        if ident == ARGON2ID_IDENT {
            return Ok(Self::Argon2id);
        }
        if BCRYPT_IDENTS.contains(&ident) {
            return Ok(Self::Bcrypt);
        }
        Err(PasswordError::UnsupportedAlgorithm(ident.to_string()))
    }
}

impl fmt::Display for PasswordAlgorithm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Argon2Params {
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub output_len: usize,
}

impl Default for Argon2Params {
    fn default() -> Self {
        Self {
            m_cost: DEFAULT_ARGON2_M_COST,
            t_cost: DEFAULT_ARGON2_T_COST,
            p_cost: DEFAULT_ARGON2_P_COST,
            output_len: DEFAULT_ARGON2_OUTPUT_LEN,
        }
    }
}

impl Argon2Params {
    pub fn new(
        m_cost: u32,
        t_cost: u32,
        p_cost: u32,
        output_len: usize,
    ) -> Result<Self, PasswordError> {
        let params = Self {
            m_cost,
            t_cost,
            p_cost,
            output_len,
        };
        params.to_core()?;
        Ok(params)
    }

    pub(crate) fn to_core(self) -> Result<Params, PasswordError> {
        if !(MIN_ARGON2_OUTPUT_LEN..=MAX_ARGON2_OUTPUT_LEN).contains(&self.output_len) {
            return Err(PasswordError::InvalidParams(format!(
                "output length must be between {MIN_ARGON2_OUTPUT_LEN} and {MAX_ARGON2_OUTPUT_LEN} bytes, got {}",
                self.output_len
            )));
        }
        Params::new(self.m_cost, self.t_cost, self.p_cost, Some(self.output_len))
            .map_err(|error| PasswordError::InvalidParams(error.to_string()))
    }

    pub(crate) fn to_instance(self) -> Result<Argon2<'static>, PasswordError> {
        Ok(Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            self.to_core()?,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordHasher {
    algorithm: PasswordAlgorithm,
    argon2: Argon2Params,
    bcrypt_cost: u32,
}

impl Default for PasswordHasher {
    fn default() -> Self {
        Self::argon2id()
    }
}

impl PasswordHasher {
    pub fn argon2id() -> Self {
        Self {
            algorithm: PasswordAlgorithm::Argon2id,
            argon2: Argon2Params::default(),
            bcrypt_cost: DEFAULT_BCRYPT_COST,
        }
    }

    pub fn bcrypt() -> Self {
        Self {
            algorithm: PasswordAlgorithm::Bcrypt,
            argon2: Argon2Params::default(),
            bcrypt_cost: DEFAULT_BCRYPT_COST,
        }
    }

    pub fn with_algorithm(algorithm: PasswordAlgorithm) -> Self {
        match algorithm {
            PasswordAlgorithm::Argon2id => Self::argon2id(),
            PasswordAlgorithm::Bcrypt => Self::bcrypt(),
        }
    }

    pub const fn algorithm(&self) -> PasswordAlgorithm {
        self.algorithm
    }

    pub const fn argon2_params(&self) -> Argon2Params {
        self.argon2
    }

    pub const fn bcrypt_cost(&self) -> u32 {
        self.bcrypt_cost
    }

    pub fn with_argon2_params(mut self, params: Argon2Params) -> Result<Self, PasswordError> {
        params.to_core()?;
        self.argon2 = params;
        Ok(self)
    }

    pub fn with_bcrypt_cost(mut self, cost: u32) -> Result<Self, PasswordError> {
        check_bcrypt_cost(cost)?;
        self.bcrypt_cost = cost;
        Ok(self)
    }

    pub fn with_cost(self, cost: u32) -> Result<Self, PasswordError> {
        match self.algorithm {
            PasswordAlgorithm::Argon2id => {
                let mut params = self.argon2;
                params.t_cost = cost;
                self.with_argon2_params(params)
            }
            PasswordAlgorithm::Bcrypt => self.with_bcrypt_cost(cost),
        }
    }

    pub fn hash(&self, password: &str) -> Result<String, PasswordError> {
        match self.algorithm {
            PasswordAlgorithm::Argon2id => self.hash_argon2id(password),
            PasswordAlgorithm::Bcrypt => hash_bcrypt(password, self.bcrypt_cost),
        }
    }

    pub fn verify(&self, password: &str, encoded_hash: &str) -> Result<bool, PasswordError> {
        match PasswordAlgorithm::identify(encoded_hash)? {
            PasswordAlgorithm::Argon2id => verify_argon2id(password, encoded_hash),
            PasswordAlgorithm::Bcrypt => verify_bcrypt(password, encoded_hash),
        }
    }

    pub fn needs_rehash(&self, encoded_hash: &str) -> bool {
        match PasswordAlgorithm::identify(encoded_hash) {
            Err(_) => true,
            Ok(PasswordAlgorithm::Argon2id) => self.needs_argon2_rehash(encoded_hash),
            Ok(PasswordAlgorithm::Bcrypt) => self.needs_bcrypt_rehash(encoded_hash),
        }
    }

    fn hash_argon2id(&self, password: &str) -> Result<String, PasswordError> {
        check_password_len(password, MAX_ARGON2_PASSWORD_LEN)?;
        let instance = self.argon2.to_instance()?;
        let salt = SaltString::generate(&mut OsRng);
        let hash = instance
            .hash_password(password.as_bytes(), &salt)
            .map_err(|error| PasswordError::Hash(error.to_string()))?;
        Ok(hash.to_string())
    }

    fn needs_argon2_rehash(&self, encoded_hash: &str) -> bool {
        if self.algorithm != PasswordAlgorithm::Argon2id {
            return true;
        }
        let Ok(parsed) = parse_argon2_hash(encoded_hash) else {
            return true;
        };
        if parsed.version != Some(ARGON2ID_VERSION) {
            return true;
        }
        let Ok(params) = Params::try_from(&parsed) else {
            return true;
        };
        params.m_cost() != self.argon2.m_cost
            || params.t_cost() != self.argon2.t_cost
            || params.p_cost() != self.argon2.p_cost
            || params.output_len().unwrap_or(DEFAULT_ARGON2_OUTPUT_LEN) != self.argon2.output_len
    }

    fn needs_bcrypt_rehash(&self, encoded_hash: &str) -> bool {
        if self.algorithm != PasswordAlgorithm::Bcrypt {
            return true;
        }
        if encoded_hash.get(..BCRYPT_CURRENT_PREFIX.len()) != Some(BCRYPT_CURRENT_PREFIX) {
            return true;
        }
        match bcrypt::HashParts::from_str(encoded_hash) {
            Ok(parts) => parts.get_cost() != self.bcrypt_cost,
            Err(_) => true,
        }
    }
}

fn verify_argon2id(password: &str, encoded_hash: &str) -> Result<bool, PasswordError> {
    check_password_len(password, MAX_ARGON2_PASSWORD_LEN)?;
    let parsed = parse_argon2_hash(encoded_hash)?;
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(password_hash::Error::Password) => Ok(false),
        Err(password_hash::Error::Algorithm) => Err(PasswordError::UnsupportedAlgorithm(
            parsed.algorithm.to_string(),
        )),
        Err(_) => Err(PasswordError::InvalidHash),
    }
}

fn parse_argon2_hash(encoded_hash: &str) -> Result<PasswordHash<'_>, PasswordError> {
    let parsed = PasswordHash::new(encoded_hash).map_err(|_| PasswordError::InvalidHash)?;
    if parsed.algorithm.as_str() != ARGON2ID_IDENT {
        return Err(PasswordError::UnsupportedAlgorithm(
            parsed.algorithm.to_string(),
        ));
    }
    if parsed.salt.is_none() || parsed.hash.is_none() {
        return Err(PasswordError::InvalidHash);
    }
    Ok(parsed)
}

fn hash_bcrypt(password: &str, cost: u32) -> Result<String, PasswordError> {
    check_bcrypt_cost(cost)?;
    check_password_len(password, MAX_BCRYPT_PASSWORD_LEN)?;
    bcrypt::non_truncating_hash(password, cost).map_err(bcrypt_error)
}

fn verify_bcrypt(password: &str, encoded_hash: &str) -> Result<bool, PasswordError> {
    check_password_len(password, MAX_BCRYPT_PASSWORD_LEN)?;
    bcrypt::non_truncating_verify(password, encoded_hash).map_err(bcrypt_error)
}

fn check_password_len(password: &str, max: usize) -> Result<(), PasswordError> {
    let actual = password.len();
    if actual > max {
        return Err(PasswordError::PasswordTooLong { max, actual });
    }
    Ok(())
}

fn check_bcrypt_cost(cost: u32) -> Result<(), PasswordError> {
    if (MIN_BCRYPT_COST..=MAX_BCRYPT_COST).contains(&cost) {
        return Ok(());
    }
    Err(PasswordError::InvalidParams(format!(
        "bcrypt cost must be between {MIN_BCRYPT_COST} and {MAX_BCRYPT_COST}, got {cost}"
    )))
}

fn bcrypt_error(error: bcrypt::BcryptError) -> PasswordError {
    match error {
        bcrypt::BcryptError::CostNotAllowed(cost) => PasswordError::InvalidParams(format!(
            "bcrypt cost must be between {MIN_BCRYPT_COST} and {MAX_BCRYPT_COST}, got {cost}"
        )),
        bcrypt::BcryptError::InvalidCost(_)
        | bcrypt::BcryptError::InvalidPrefix(_)
        | bcrypt::BcryptError::InvalidHash(_)
        | bcrypt::BcryptError::InvalidSaltLen(_)
        | bcrypt::BcryptError::InvalidBase64(_) => PasswordError::InvalidHash,
        bcrypt::BcryptError::Truncation(actual) => PasswordError::PasswordTooLong {
            max: MAX_BCRYPT_PASSWORD_LEN,
            actual,
        },
        other => PasswordError::Verify(other.to_string()),
    }
}

pub fn hash_password(password: &str) -> Result<String, PasswordError> {
    PasswordHasher::default().hash(password)
}

pub fn verify_password(password: &str, encoded_hash: &str) -> Result<bool, PasswordError> {
    PasswordHasher::default().verify(password, encoded_hash)
}
