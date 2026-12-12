use silent_ssr::{HydrationError, HydrationManifest, MAX_MODULES, MAX_URL_BYTES};

fn manifest() -> HydrationManifest {
    HydrationManifest::new("/assets/app.js").expect("entry")
}

#[test]
fn builds_manifest_with_accessors() {
    let manifest = manifest()
        .with_module("/assets/chunk.js")
        .expect("module")
        .with_preload("/assets/vendor.js")
        .expect("preload")
        .with_base("/assets")
        .expect("base")
        .with_state_global("APP_STATE")
        .expect("state global");

    assert_eq!(manifest.entry(), "/assets/app.js");
    assert_eq!(manifest.modules(), ["/assets/chunk.js"]);
    assert_eq!(manifest.preload(), ["/assets/vendor.js"]);
    assert_eq!(manifest.base(), Some("/assets"));
    assert_eq!(manifest.state_global(), "APP_STATE");
}

#[test]
fn json_roundtrip_preserves_manifest() {
    let manifest = manifest()
        .with_module("/assets/chunk.js")
        .expect("module")
        .with_preload("./vendor.js")
        .expect("preload")
        .with_base("/assets")
        .expect("base")
        .with_state_global("APP_STATE")
        .expect("state global");

    let json = manifest.to_json().expect("to_json");
    let parsed = HydrationManifest::from_json(&json).expect("from_json");

    assert_eq!(parsed, manifest);
}

#[test]
fn json_allows_missing_optional_fields() {
    let parsed = HydrationManifest::from_json(r#"{"entry":"/assets/app.js"}"#).expect("manifest");

    assert_eq!(parsed.entry(), "/assets/app.js");
    assert!(parsed.modules().is_empty());
    assert!(parsed.preload().is_empty());
    assert_eq!(parsed.state_global(), "__SILENT_STATE__");
    assert_eq!(parsed.base(), None);
}

#[test]
fn rejects_missing_and_empty_entry() {
    assert!(matches!(
        HydrationManifest::from_json("{}"),
        Err(HydrationError::Json(_))
    ));
    assert!(matches!(
        HydrationManifest::from_json(r#"{"entry":""}"#),
        Err(HydrationError::EmptyEntry)
    ));
    assert!(matches!(
        HydrationManifest::from_json(r#"{"entry":"   "}"#),
        Err(HydrationError::EmptyEntry)
    ));
    assert!(matches!(
        HydrationManifest::new(""),
        Err(HydrationError::EmptyEntry)
    ));
}

#[test]
fn rejects_unsafe_urls() {
    for url in [
        "javascript:alert(1)",
        "JavaScript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "http://example.com/app.js",
        "//example.com/app.js",
        "../app.js",
        "assets/../../app.js",
        "/assets/\u{0000}app.js",
        "/assets/app\n.js",
        "/assets/app.js\\",
    ] {
        let error = HydrationManifest::new(url).expect_err(url);
        assert!(
            matches!(
                error,
                HydrationError::InvalidUrl { .. } | HydrationError::EmptyUrl { .. }
            ),
            "{url}: {error}"
        );
    }
}

#[test]
fn rejects_urls_over_the_limit() {
    let url = format!("/{}", "a".repeat(MAX_URL_BYTES));

    let error = HydrationManifest::new(url).expect_err("too long");

    assert!(matches!(
        error,
        HydrationError::UrlTooLong {
            limit: MAX_URL_BYTES,
            ..
        }
    ));
}

#[test]
fn rejects_escaped_module_and_preload_urls() {
    assert!(matches!(
        manifest().with_module("../chunk.js"),
        Err(HydrationError::InvalidUrl { .. })
    ));
    assert!(matches!(
        manifest().with_preload("javascript:alert(1)"),
        Err(HydrationError::InvalidUrl { .. })
    ));
}

#[test]
fn resolves_relative_urls_against_base() {
    let manifest = HydrationManifest::new("./app.js")
        .expect("entry")
        .with_preload("./shared.js")
        .expect("preload")
        .with_base("/assets")
        .expect("base");

    let tags = manifest.resource_tags();

    assert!(tags.contains(r#"src="/assets/app.js""#), "{tags}");
    assert!(tags.contains(r#"href="/assets/shared.js""#), "{tags}");
}

#[test]
fn rejects_urls_that_escape_the_base() {
    let error = HydrationManifest::new("./app.js")
        .expect("entry")
        .with_base("/assets")
        .expect("base")
        .with_preload("../../app.js")
        .expect_err("escape");

    assert!(matches!(
        error,
        HydrationError::InvalidUrl {
            reason: "path escapes the base",
            ..
        }
    ));
}

#[test]
fn rejects_invalid_base() {
    assert!(matches!(
        manifest().with_base("https://example.com/assets"),
        Err(HydrationError::InvalidBase { .. })
    ));
    assert!(matches!(
        manifest().with_base("/assets?x=1"),
        Err(HydrationError::InvalidBase { .. })
    ));
    assert!(matches!(
        manifest().with_base("../assets"),
        Err(HydrationError::InvalidBase { .. })
    ));
}

#[test]
fn script_tags_order_dedup_and_empty_modules() {
    let manifest = manifest()
        .with_module("/assets/app.js")
        .expect("entry module")
        .with_module("/assets/chunk.js")
        .expect("module")
        .with_preload("/assets/vendor.js")
        .expect("preload")
        .with_preload("/assets/vendor.js")
        .expect("duplicate preload");

    let tags = manifest.script_tags(r#"{"route":"/"}"#, None);

    assert_eq!(
        tags,
        concat!(
            r#"<link rel="modulepreload" href="/assets/vendor.js">"#,
            r#"<link rel="modulepreload" href="/assets/chunk.js">"#,
            r#"<script type="module" src="/assets/app.js"></script>"#,
            r#"<script>globalThis.__SILENT_STATE__={"route":"/"};</script>"#,
        )
    );
    assert_eq!(tags.matches("/assets/vendor.js").count(), 1);
    assert_eq!(tags.matches("/assets/app.js").count(), 1);
}

#[test]
fn script_tags_escape_attributes_and_nonce() {
    let manifest = HydrationManifest::new("/assets/app.js?v=1&x=2")
        .expect("entry")
        .with_preload("/assets/a'b.js")
        .expect("preload");

    let tags = manifest.script_tags(
        r#"{"html":"</script><script>alert(1)</script>"}"#,
        Some("a&b"),
    );

    assert!(
        tags.contains(r#"src="/assets/app.js?v=1&amp;x=2""#),
        "{tags}"
    );
    assert!(tags.contains(r#"href="/assets/a&#39;b.js""#), "{tags}");
    assert!(
        tags.contains(r#"<script nonce="a&amp;b">globalThis.__SILENT_STATE__="#),
        "{tags}"
    );
    assert!(!tags.contains("</script><script>alert(1)"), "{tags}");
    assert!(tags.contains(r"\u003c/script\u003e"), "{tags}");
}

#[test]
fn custom_state_global_is_used() {
    let manifest = manifest()
        .with_state_global("APP_STATE")
        .expect("state global");

    let script = manifest.state_script("{}", Some("nonce"));

    assert_eq!(
        script,
        r#"<script nonce="nonce">globalThis.APP_STATE={};</script>"#
    );
}

#[test]
fn rejects_invalid_state_globals() {
    for value in ["", "1state", "state-name", "state.name", "state name"] {
        assert!(
            matches!(
                manifest().with_state_global(value),
                Err(HydrationError::InvalidStateGlobal { .. })
            ),
            "{value}"
        );
    }
}

#[test]
fn enforces_module_and_preload_limits() {
    let mut modules = manifest();
    for _ in 0..MAX_MODULES {
        modules = modules.with_module("/assets/chunk.js").expect("module");
    }
    assert!(matches!(
        modules.with_module("/assets/overflow.js"),
        Err(HydrationError::TooManyUrls {
            field: "module",
            limit: MAX_MODULES
        })
    ));

    let mut preloads = manifest();
    for _ in 0..silent_ssr::MAX_PRELOAD {
        preloads = preloads.with_preload("/assets/vendor.js").expect("preload");
    }
    assert!(matches!(
        preloads.with_preload("/assets/overflow.js"),
        Err(HydrationError::TooManyUrls {
            field: "preload",
            limit: silent_ssr::MAX_PRELOAD
        })
    ));
}

#[test]
fn https_urls_are_allowed() {
    let manifest = HydrationManifest::new("https://cdn.example.com/app.js")
        .expect("entry")
        .with_preload("https://cdn.example.com/vendor.js")
        .expect("preload");

    let tags = manifest.resource_tags();

    assert!(
        tags.contains(r#"src="https://cdn.example.com/app.js""#),
        "{tags}"
    );
    assert!(
        tags.contains(r#"href="https://cdn.example.com/vendor.js""#),
        "{tags}"
    );
}
