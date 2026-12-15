use silent_app::password::{
    hash_password, verify_password, Argon2Params, PasswordAlgorithm, PasswordError, PasswordHasher,
    ARGON2ID_SALT_LEN, DEFAULT_ARGON2_M_COST, DEFAULT_ARGON2_OUTPUT_LEN, DEFAULT_ARGON2_P_COST,
    DEFAULT_ARGON2_T_COST, DEFAULT_BCRYPT_COST, MAX_ARGON2_OUTPUT_LEN, MAX_ARGON2_PASSWORD_LEN,
    MAX_BCRYPT_COST, MAX_BCRYPT_PASSWORD_LEN, MIN_ARGON2_OUTPUT_LEN, MIN_BCRYPT_COST,
};

const PASSWORD: &str = "correct horse battery staple";

fn bcrypt_hasher(cost: u32) -> PasswordHasher {
    PasswordHasher::bcrypt()
        .with_bcrypt_cost(cost)
        .expect("bcrypt cost")
}

fn argon_hasher(params: Argon2Params) -> PasswordHasher {
    PasswordHasher::argon2id()
        .with_argon2_params(params)
        .expect("argon2 params")
}

fn cheap_argon_hasher() -> PasswordHasher {
    argon_hasher(Argon2Params::new(8, 1, 1, DEFAULT_ARGON2_OUTPUT_LEN).expect("params"))
}

fn argon_salt(encoded: &str) -> String {
    encoded.split('$').nth(4).unwrap_or_default().to_string()
}

fn argon_digest(encoded: &str) -> String {
    encoded.split('$').nth(5).unwrap_or_default().to_string()
}

fn bcrypt_salt(encoded: &str) -> String {
    encoded.get(7..29).unwrap_or_default().to_string()
}

fn bytes_of(len: usize) -> String {
    "a".repeat(len)
}

fn bcrypt_tail() -> String {
    ".".repeat(53)
}

fn argon_salt_bytes(encoded: &str) -> usize {
    let salt = argon_salt(encoded);
    let parsed = password_hash::Salt::from_b64(&salt).expect("argon2 salt");
    let mut buffer = [0u8; 64];
    parsed.decode_b64(&mut buffer).expect("decode salt").len()
}

#[test]
fn argon2id_round_trip_verifies() {
    let hasher = cheap_argon_hasher();
    let hash = hasher.hash(PASSWORD).expect("argon2id hash");
    assert!(hasher.verify(PASSWORD, &hash).expect("verify"));
}

#[test]
fn argon2id_rejects_wrong_password() {
    let hasher = cheap_argon_hasher();
    let hash = hasher.hash(PASSWORD).expect("argon2id hash");
    assert_eq!(hasher.verify("wrong password", &hash), Ok(false));
    assert_eq!(hasher.verify("", &hash), Ok(false));
}

#[test]
fn argon2id_defaults_produce_phc_string() {
    let hasher = PasswordHasher::argon2id();
    assert_eq!(hasher.algorithm(), PasswordAlgorithm::Argon2id);
    let params = hasher.argon2_params();
    assert_eq!(params.m_cost, DEFAULT_ARGON2_M_COST);
    assert_eq!(params.t_cost, DEFAULT_ARGON2_T_COST);
    assert_eq!(params.p_cost, DEFAULT_ARGON2_P_COST);
    assert_eq!(params.output_len, DEFAULT_ARGON2_OUTPUT_LEN);

    let hash = hasher.hash(PASSWORD).expect("default argon2id hash");
    assert!(hash.starts_with(&format!(
        "$argon2id$v=19$m={DEFAULT_ARGON2_M_COST},t={DEFAULT_ARGON2_T_COST},p={DEFAULT_ARGON2_P_COST}$"
    )));
    assert_eq!(argon_salt(&hash).len(), 22);
    assert_eq!(argon_salt_bytes(&hash), ARGON2ID_SALT_LEN);
    assert_eq!(argon_digest(&hash).len(), 43);
    assert!(hasher.verify(PASSWORD, &hash).expect("verify default hash"));
}

#[test]
fn argon2id_hashes_are_salted_and_unique() {
    let hasher = cheap_argon_hasher();
    let first = hasher.hash(PASSWORD).expect("first hash");
    let second = hasher.hash(PASSWORD).expect("second hash");
    assert_ne!(first, second);
    assert_ne!(argon_salt(&first), argon_salt(&second));
    assert!(hasher.verify(PASSWORD, &first).expect("verify first"));
    assert!(hasher.verify(PASSWORD, &second).expect("verify second"));
}

#[test]
fn argon2id_respects_custom_output_len() {
    let short = argon_hasher(
        Argon2Params::new(8, 1, 1, MIN_ARGON2_OUTPUT_LEN).expect("short output params"),
    );
    let hash = short.hash(PASSWORD).expect("short hash");
    assert!(hash.contains("m=8,t=1,p=1$"));
    assert_eq!(argon_digest(&hash).len(), 14);
    assert!(short.verify(PASSWORD, &hash).expect("verify short"));
    assert!(!short.needs_rehash(&hash));
    assert!(short
        .with_argon2_params(Argon2Params::new(8, 1, 1, 32).expect("long output params"))
        .expect("swap params")
        .needs_rehash(&hash));
    assert!(matches!(
        Argon2Params::new(8, 1, 1, MIN_ARGON2_OUTPUT_LEN - 1),
        Err(PasswordError::InvalidParams(_))
    ));
    assert!(matches!(
        Argon2Params::new(8, 1, 1, MAX_ARGON2_OUTPUT_LEN + 1),
        Err(PasswordError::InvalidParams(_))
    ));
}

#[test]
fn argon2id_accepts_empty_unicode_and_max_length_passwords() {
    let hasher = cheap_argon_hasher();
    let long = bytes_of(MAX_ARGON2_PASSWORD_LEN);
    let long_variant = format!("b{}", &long[1..]);
    let unicode = "Пароль Привет 日本語 🦀";
    let unicode_variant = format!("{unicode}x");
    for (password, wrong_password) in [
        ("", "x"),
        (unicode, unicode_variant.as_str()),
        (long.as_str(), long_variant.as_str()),
    ] {
        let hash = hasher.hash(password).expect("hash password");
        assert!(hasher.verify(password, &hash).expect("verify password"));
        assert_eq!(hasher.verify(wrong_password, &hash), Ok(false));
    }
}

#[test]
fn argon2id_rejects_password_over_limit() {
    let hasher = cheap_argon_hasher();
    let too_long = bytes_of(MAX_ARGON2_PASSWORD_LEN + 1);
    let expected = PasswordError::PasswordTooLong {
        max: MAX_ARGON2_PASSWORD_LEN,
        actual: MAX_ARGON2_PASSWORD_LEN + 1,
    };
    assert_eq!(hasher.hash(&too_long), Err(expected.clone()));
    let hash = hasher.hash(PASSWORD).expect("hash");
    assert_eq!(hasher.verify(&too_long, &hash), Err(expected));
}

#[test]
fn argon2id_rejects_malformed_hashes() {
    let hasher = cheap_argon_hasher();
    for hash in [
        "",
        "garbage",
        "日本語",
        "$argon2id$",
        "$argon2id$v=19",
        "$argon2id$v=19$m=8,t=1,p=1",
        "$argon2id$v=19$m=8,t=1,p=1$c2FsdA",
        "$argon2id$v=19$m=8,t=1,p=1$c2FsdA$aGVsbG8",
        "$argon2id$v=19$m=bad,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0",
        "$$x",
        "argon2id$v=19$m=8,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0",
    ] {
        let result = hasher.verify(PASSWORD, hash);
        assert!(
            matches!(result, Err(PasswordError::InvalidHash)),
            "expected InvalidHash for {hash:?}, got {result:?}"
        );
    }
}

#[test]
fn argon2id_rejects_hashes_with_unusable_parameters() {
    let hasher = cheap_argon_hasher();
    assert_eq!(
        hasher.verify(
            PASSWORD,
            "$argon2id$v=19$m=1,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0"
        ),
        Err(PasswordError::InvalidHash)
    );
    assert_eq!(
        hasher.verify(
            PASSWORD,
            "$argon2id$v=99$m=8,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0"
        ),
        Err(PasswordError::InvalidHash)
    );
}

#[test]
fn argon2id_rejects_other_argon2_variants() {
    let hasher = cheap_argon_hasher();
    for hash in [
        "$argon2i$v=19$m=8,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0",
        "$argon2d$v=19$m=8,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0",
    ] {
        let result = hasher.verify(PASSWORD, hash);
        assert!(
            matches!(result, Err(PasswordError::UnsupportedAlgorithm(_))),
            "expected UnsupportedAlgorithm for {hash:?}, got {result:?}"
        );
    }
}

#[test]
fn argon2id_valid_but_unrelated_hash_is_false() {
    let hasher = cheap_argon_hasher();
    let salt = argon_salt(&hasher.hash(PASSWORD).expect("hash"));
    let hash = format!("$argon2id$v=19$m=8,t=1,p=1${salt}${}", "A".repeat(43));
    assert_eq!(hasher.verify(PASSWORD, &hash), Ok(false));
}

#[test]
fn needs_rehash_tracks_algorithm_and_argon2_params() {
    let hash = cheap_argon_hasher().hash(PASSWORD).expect("hash");
    assert!(!cheap_argon_hasher().needs_rehash(&hash));
    assert!(PasswordHasher::argon2id().needs_rehash(&hash));
    assert!(argon_hasher(Argon2Params::new(16, 1, 1, 32).expect("params")).needs_rehash(&hash));
    assert!(argon_hasher(Argon2Params::new(8, 2, 1, 32).expect("params")).needs_rehash(&hash));
    assert!(argon_hasher(Argon2Params::new(16, 1, 2, 32).expect("params")).needs_rehash(&hash));
    assert!(argon_hasher(Argon2Params::new(8, 1, 1, 16).expect("params")).needs_rehash(&hash));
    assert!(bcrypt_hasher(MIN_BCRYPT_COST).needs_rehash(&hash));
    assert!(PasswordHasher::argon2id().needs_rehash("not-a-hash"));
}

#[test]
fn argon2id_with_cost_changes_time_cost() {
    let hasher = cheap_argon_hasher()
        .with_cost(3)
        .expect("argon2 iterations");
    assert_eq!(hasher.argon2_params().t_cost, 3);
    let hash = hasher.hash(PASSWORD).expect("hash");
    assert!(hash.contains("t=3"));
    assert!(hasher.verify(PASSWORD, &hash).expect("verify"));
    assert_eq!(
        cheap_argon_hasher().with_cost(0),
        Err(PasswordError::InvalidParams(
            "time cost is too small".to_string()
        ))
    );
}

#[test]
fn bcrypt_round_trip_and_hash_format() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    let hash = hasher.hash(PASSWORD).expect("bcrypt hash");
    assert!(hash.starts_with("$2b$04$"));
    assert_eq!(hash.len(), 60);
    assert_eq!(bcrypt_salt(&hash).len(), 22);
    assert!(hasher.verify(PASSWORD, &hash).expect("verify bcrypt"));
    assert_eq!(hasher.verify("wrong password", &hash), Ok(false));
    assert_eq!(hasher.verify("", &hash), Ok(false));
}

#[test]
fn bcrypt_cost_setting_is_reflected_in_hash() {
    let cheap = bcrypt_hasher(5).hash(PASSWORD).expect("cost 5 hash");
    assert!(cheap.starts_with("$2b$05$"));

    let default = PasswordHasher::bcrypt();
    assert_eq!(default.bcrypt_cost(), DEFAULT_BCRYPT_COST);
    let hash = default.hash(PASSWORD).expect("default bcrypt hash");
    assert!(hash.starts_with(&format!("$2b${DEFAULT_BCRYPT_COST:02}$")));
    assert!(default
        .verify(PASSWORD, &hash)
        .expect("verify default cost"));
    assert!(!default.needs_rehash(&hash));
    assert!(default.needs_rehash(&cheap));
}

#[test]
fn bcrypt_hashes_are_salted_and_unique() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    let first = hasher.hash(PASSWORD).expect("first bcrypt hash");
    let second = hasher.hash(PASSWORD).expect("second bcrypt hash");
    assert_ne!(first, second);
    assert_ne!(bcrypt_salt(&first), bcrypt_salt(&second));
    assert!(hasher.verify(PASSWORD, &first).expect("verify first"));
    assert!(hasher.verify(PASSWORD, &second).expect("verify second"));
}

#[test]
fn bcrypt_rejects_passwords_at_or_over_the_72_byte_window() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    let longest = bytes_of(MAX_BCRYPT_PASSWORD_LEN);
    let hash = hasher.hash(&longest).expect("71 byte password hash");
    assert!(hasher
        .verify(&longest, &hash)
        .expect("verify 71 byte password"));

    for password in [
        bytes_of(MAX_BCRYPT_PASSWORD_LEN + 1),
        bytes_of(MAX_BCRYPT_PASSWORD_LEN + 100),
    ] {
        let expected = PasswordError::PasswordTooLong {
            max: MAX_BCRYPT_PASSWORD_LEN,
            actual: password.len(),
        };
        assert_eq!(hasher.hash(&password), Err(expected.clone()));
        assert_eq!(hasher.verify(&password, &hash), Err(expected));
    }
}

#[test]
fn bcrypt_rejects_malformed_hashes() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    for hash in [
        "",
        "garbage",
        "$2b$04$",
        "$2b$04$short",
        "$2b$04$.short",
        &format!("$2b$04$..{}", bcrypt_tail()),
        &format!("$2b$ab${}", bcrypt_tail()),
    ] {
        let result = hasher.verify(PASSWORD, hash);
        assert!(
            matches!(result, Err(PasswordError::InvalidHash)),
            "expected InvalidHash for {hash:?}, got {result:?}"
        );
    }
}

#[test]
fn bcrypt_rejects_cost_outside_supported_range() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    assert!(matches!(
        hasher.verify(PASSWORD, &format!("$2b$99${}", bcrypt_tail())),
        Err(PasswordError::InvalidParams(_))
    ));
    assert_eq!(
        PasswordHasher::bcrypt().with_bcrypt_cost(MIN_BCRYPT_COST - 1),
        Err(PasswordError::InvalidParams(
            "bcrypt cost must be between 4 and 31, got 3".to_string()
        ))
    );
    assert!(matches!(
        PasswordHasher::bcrypt().with_bcrypt_cost(MAX_BCRYPT_COST + 1),
        Err(PasswordError::InvalidParams(_))
    ));
    assert!(matches!(
        PasswordHasher::argon2id().with_bcrypt_cost(0),
        Err(PasswordError::InvalidParams(_))
    ));
}

#[test]
fn bcrypt_verifies_legacy_version_prefixes() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    let hash = hasher.hash(PASSWORD).expect("bcrypt hash");
    assert!(!hasher.needs_rehash(&hash));
    for prefix in ["$2a$", "$2x$", "$2y$"] {
        let legacy = format!("{prefix}{}", &hash[4..]);
        assert_eq!(
            PasswordAlgorithm::identify(&legacy),
            Ok(PasswordAlgorithm::Bcrypt)
        );
        assert!(hasher.verify(PASSWORD, &legacy).expect("verify legacy"));
        assert_eq!(hasher.verify("wrong password", &legacy), Ok(false));
        assert!(hasher.needs_rehash(&legacy));
    }
}

#[test]
fn bcrypt_wellformed_foreign_hash_is_false() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    let foreign = format!("$2b${MIN_BCRYPT_COST:02}${}", bcrypt_tail());
    assert_eq!(hasher.verify(PASSWORD, &foreign), Ok(false));
}

#[test]
fn verify_password_detects_algorithm_from_hash() {
    let argon = cheap_argon_hasher().hash(PASSWORD).expect("argon2id hash");
    let bcrypt = bcrypt_hasher(MIN_BCRYPT_COST)
        .hash(PASSWORD)
        .expect("bcrypt hash");
    assert!(argon.starts_with("$argon2id$"));
    assert!(bcrypt.starts_with("$2b$"));
    assert!(verify_password(PASSWORD, &argon).expect("verify argon2id"));
    assert!(verify_password(PASSWORD, &bcrypt).expect("verify bcrypt"));
    assert!(!verify_password("wrong", &argon).expect("verify wrong argon2id"));
    assert!(!verify_password("wrong", &bcrypt).expect("verify wrong bcrypt"));
    assert_eq!(
        verify_password(
            PASSWORD,
            "$argon2i$v=19$m=8,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0"
        ),
        Err(PasswordError::UnsupportedAlgorithm("argon2i".to_string()))
    );
    assert_eq!(
        verify_password(PASSWORD, &format!("$scrypt$v=11${}", bcrypt_tail())),
        Err(PasswordError::UnsupportedAlgorithm("scrypt".to_string()))
    );
    assert_eq!(
        verify_password(PASSWORD, "not-a-hash"),
        Err(PasswordError::InvalidHash)
    );
}

#[test]
fn hash_password_defaults_to_argon2id() {
    let hasher = PasswordHasher::default();
    assert_eq!(hasher.algorithm(), PasswordAlgorithm::Argon2id);
    let hash = hash_password(PASSWORD).expect("default hash");
    assert!(hash.starts_with("$argon2id$v=19$"));
    assert!(verify_password(PASSWORD, &hash).expect("verify default hash"));
    assert!(!verify_password("wrong", &hash).expect("verify wrong default hash"));

    let empty_hash = hash_password("").expect("empty password hash");
    assert!(verify_password("", &empty_hash).expect("verify empty password"));
    assert!(!verify_password("x", &empty_hash).expect("verify wrong empty password"));
}

#[test]
fn hashers_with_different_params_still_verify_encoded_hash() {
    let strict = argon_hasher(Argon2Params::new(64, 2, 1, 32).expect("strict params"));
    let relaxed = argon_hasher(Argon2Params::new(8, 1, 1, 32).expect("relaxed params"));
    let hash = relaxed.hash(PASSWORD).expect("relaxed hash");
    assert!(strict
        .verify(PASSWORD, &hash)
        .expect("strict verifies relaxed hash"));
    assert!(strict.needs_rehash(&hash));
    assert!(!relaxed.needs_rehash(&hash));
    assert_eq!(
        strict.verify("wrong password", &hash),
        Ok(false),
        "verification must not report success for a wrong password"
    );

    let cheap = bcrypt_hasher(MIN_BCRYPT_COST);
    let strong = bcrypt_hasher(MIN_BCRYPT_COST + 1);
    let bcrypt_hash = cheap.hash(PASSWORD).expect("cheap bcrypt hash");
    assert!(strong
        .verify(PASSWORD, &bcrypt_hash)
        .expect("cost mismatch still verifies"));
    assert!(strong.needs_rehash(&bcrypt_hash));
}

#[test]
fn algorithm_identification() {
    assert_eq!(
        PasswordAlgorithm::identify("$argon2id$v=19$m=8,t=1,p=1$c2FsdA$ZGlnZXN0ZGlnZXN0"),
        Ok(PasswordAlgorithm::Argon2id)
    );
    assert_eq!(
        PasswordAlgorithm::identify("$2b$12$abcdefghijklmnopqrstuv"),
        Ok(PasswordAlgorithm::Bcrypt)
    );
    assert_eq!(
        PasswordAlgorithm::identify(""),
        Err(PasswordError::InvalidHash)
    );
    assert_eq!(
        PasswordAlgorithm::identify("$argon2id"),
        Err(PasswordError::InvalidHash)
    );
    assert_eq!(
        PasswordAlgorithm::identify("$md5$x"),
        Err(PasswordError::UnsupportedAlgorithm("md5".to_string()))
    );
    assert_eq!(PasswordAlgorithm::Argon2id.to_string(), "argon2id");
    assert_eq!(PasswordAlgorithm::Bcrypt.to_string(), "bcrypt");
    assert_eq!(
        PasswordHasher::with_algorithm(PasswordAlgorithm::Bcrypt).algorithm(),
        PasswordAlgorithm::Bcrypt
    );
}

#[test]
fn argon2_params_validation() {
    assert!(Argon2Params::new(8, 1, 1, 32).is_ok());
    assert!(matches!(
        Argon2Params::new(4, 1, 1, 32),
        Err(PasswordError::InvalidParams(_))
    ));
    assert!(matches!(
        Argon2Params::new(8, 0, 1, 32),
        Err(PasswordError::InvalidParams(_))
    ));
    assert!(matches!(
        Argon2Params::new(8, 1, 0, 32),
        Err(PasswordError::InvalidParams(_))
    ));
    assert!(matches!(
        Argon2Params::new(8, 1, 1, 2),
        Err(PasswordError::InvalidParams(_))
    ));
    assert_eq!(
        argon_hasher(Argon2Params::default()).argon2_params(),
        Argon2Params::default()
    );
}

#[test]
fn password_errors_are_displayable_std_errors() {
    let errors: Vec<PasswordError> = vec![
        cheap_argon_hasher()
            .hash(&bytes_of(MAX_ARGON2_PASSWORD_LEN + 1))
            .unwrap_err(),
        cheap_argon_hasher()
            .verify(PASSWORD, "garbage")
            .unwrap_err(),
        cheap_argon_hasher()
            .verify(PASSWORD, "$argon2i$v=19$m=8,t=1,p=1$c2FsdA$ZGlnZXN0")
            .unwrap_err(),
        PasswordHasher::argon2id().with_cost(0).unwrap_err(),
        PasswordError::Hash("inner failure".to_string()),
        PasswordError::Verify("inner failure".to_string()),
    ];
    for error in &errors {
        assert!(!error.to_string().is_empty());
        let as_trait: &dyn std::error::Error = error;
        assert!(!as_trait.to_string().is_empty());
    }
    assert_eq!(
        errors[0].to_string(),
        format!(
            "password is too long: {} bytes, at most {MAX_ARGON2_PASSWORD_LEN} bytes are accepted",
            MAX_ARGON2_PASSWORD_LEN + 1
        )
    );
    assert_eq!(errors[1].to_string(), "malformed password hash");
    assert_eq!(
        errors[2].to_string(),
        "unsupported password hashing algorithm: argon2i"
    );
    assert_eq!(
        PasswordError::InvalidHash.to_string(),
        "malformed password hash"
    );
}

#[test]
fn debug_output_does_not_expose_passwords() {
    let hasher = bcrypt_hasher(MIN_BCRYPT_COST);
    assert!(!format!("{hasher:?}").contains(PASSWORD));
    let hash = hasher.hash(PASSWORD).expect("bcrypt hash");
    assert!(!hash.contains(PASSWORD));
    let argon_hash = cheap_argon_hasher().hash(PASSWORD).expect("argon hash");
    assert!(!argon_hash.contains(PASSWORD));
    assert!(!format!("{:?}", cheap_argon_hasher()).contains(PASSWORD));
}

#[test]
fn argon2id_default_parameters_complete_quickly() {
    let started = std::time::Instant::now();
    let hasher = PasswordHasher::argon2id();
    let hash = hasher.hash(PASSWORD).expect("default argon2id hash");
    assert!(hasher.verify(PASSWORD, &hash).expect("default verify"));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "default argon2id parameters are too slow: {:?}",
        started.elapsed()
    );
}

#[test]
fn verify_never_panics_on_pathological_input() {
    let hashers = [
        PasswordHasher::argon2id(),
        PasswordHasher::default(),
        bcrypt_hasher(MIN_BCRYPT_COST),
    ];
    for hasher in &hashers {
        for candidate in [
            "$",
            "$$",
            "$$$",
            "$argon2id$v=",
            "$argon2id$$",
            "$2b$$",
            "$2$",
            "$2b$04$!",
            "🙂🙂🙂",
            &format!("${}$", "x".repeat(200)),
        ] {
            assert!(hasher.verify(PASSWORD, candidate).is_err());
            assert!(verify_password(PASSWORD, candidate).is_err());
            assert!(hasher.needs_rehash(candidate));
        }
    }
}
