use silent_ssr::{HydrationError, HydrationManifest, MAX_STYLES};

const SIMPLE: &str = r#"{
  "src/main.tsx": {
    "file": "assets/main-abc123.js",
    "src": "src/main.tsx",
    "isEntry": true,
    "imports": ["_vendor"],
    "css": ["assets/main-def456.css"]
  },
  "_vendor": {
    "file": "assets/vendor-ghi789.js",
    "css": ["assets/vendor.css"]
  }
}"#;

fn simple_manifest(base: Option<&str>) -> HydrationManifest {
    HydrationManifest::from_vite(SIMPLE, "src/main.tsx", base).expect("vite manifest")
}

#[test]
fn maps_entry_preload_and_styles() {
    let manifest = simple_manifest(None);

    assert_eq!(manifest.entry(), "/assets/main-abc123.js");
    assert_eq!(manifest.preload(), ["/assets/vendor-ghi789.js"]);
    assert_eq!(
        manifest.styles(),
        ["/assets/main-def456.css", "/assets/vendor.css"]
    );
    assert!(manifest.modules().is_empty());
    assert_eq!(manifest.base(), None);
    assert_eq!(manifest.state_global(), silent_ssr::DEFAULT_STATE_GLOBAL);
}

#[test]
fn orders_modulepreload_stylesheet_and_module_script() {
    let tags = simple_manifest(None).resource_tags();

    assert_eq!(
        tags,
        concat!(
            r#"<link rel="modulepreload" href="/assets/vendor-ghi789.js">"#,
            r#"<link rel="stylesheet" href="/assets/main-def456.css">"#,
            r#"<link rel="stylesheet" href="/assets/vendor.css">"#,
            r#"<script type="module" src="/assets/main-abc123.js"></script>"#,
        )
    );

    let preload = tags.find("modulepreload").expect("modulepreload");
    let first_style = tags.find("stylesheet").expect("stylesheet");
    let script = tags.find("<script type=").expect("script");
    assert!(preload < first_style, "{tags}");
    assert!(first_style < script, "{tags}");
}

#[test]
fn applies_base_and_normalizes_duplicate_slashes() {
    let manifest = simple_manifest(Some("/app/"));

    assert_eq!(manifest.entry(), "/app/assets/main-abc123.js");
    assert_eq!(manifest.preload(), ["/app/assets/vendor-ghi789.js"]);
    assert_eq!(
        manifest.styles(),
        ["/app/assets/main-def456.css", "/app/assets/vendor.css"]
    );
    assert_eq!(manifest.base(), Some("/app"));

    let tags = manifest.resource_tags();
    assert!(
        tags.contains(r#"src="/app/assets/main-abc123.js""#),
        "{tags}"
    );

    let double = HydrationManifest::from_vite(SIMPLE, "src/main.tsx", Some("//app//"))
        .expect_err("protocol-relative base");
    assert!(matches!(double, HydrationError::InvalidBase { .. }));

    let nested = simple_manifest(Some("/app//ui/"));
    assert_eq!(nested.base(), Some("/app/ui"));
    assert_eq!(nested.entry(), "/app/ui/assets/main-abc123.js");
}

#[test]
fn root_base_is_treated_as_no_base() {
    for base in [Some("/"), Some(""), Some("./")] {
        let manifest = simple_manifest(base);
        assert_eq!(manifest.entry(), "/assets/main-abc123.js", "{base:?}");
        assert_eq!(manifest.base(), None, "{base:?}");
    }
}

#[test]
fn resolves_recursive_imports_without_duplicates() {
    let json = r#"{
      "src/main.tsx": {
        "file": "assets/main.js",
        "isEntry": true,
        "imports": ["_a", "_a", "_b"],
        "css": ["assets/main.css"]
      },
      "_a": {
        "file": "assets/a.js",
        "imports": ["_b"],
        "css": ["assets/a.css"]
      },
      "_b": {
        "file": "assets/b.js",
        "imports": ["_c"],
        "css": ["assets/b.css"]
      },
      "_c": {
        "file": "assets/c.js",
        "css": ["assets/c.css"]
      }
    }"#;

    let manifest = HydrationManifest::from_vite(json, "src/main.tsx", None).expect("vite manifest");

    assert_eq!(
        manifest.preload(),
        ["/assets/a.js", "/assets/b.js", "/assets/c.js"]
    );
    assert_eq!(
        manifest.styles(),
        [
            "/assets/main.css",
            "/assets/a.css",
            "/assets/b.css",
            "/assets/c.css"
        ]
    );
    assert!(manifest.modules().is_empty());
}

#[test]
fn tolerates_cyclic_imports() {
    let json = r#"{
      "src/main.tsx": {
        "file": "assets/main.js",
        "isEntry": true,
        "imports": ["_a"]
      },
      "_a": {
        "file": "assets/a.js",
        "imports": ["_b"]
      },
      "_b": {
        "file": "assets/b.js",
        "imports": ["_a", "src/main.tsx"]
      }
    }"#;

    let manifest = HydrationManifest::from_vite(json, "src/main.tsx", None).expect("vite manifest");

    assert_eq!(manifest.preload(), ["/assets/a.js", "/assets/b.js"]);
}

#[test]
fn finds_entry_by_is_entry_flag_or_name() {
    let json = r#"{
      "src/app.tsx": {
        "file": "assets/app.js",
        "src": "src/app.tsx",
        "isEntry": true
      },
      "src/other.ts": {
        "file": "assets/other.js",
        "name": "other"
      }
    }"#;

    let by_flag =
        HydrationManifest::from_vite(json, "src/missing.tsx", None).expect("isEntry fallback");
    assert_eq!(by_flag.entry(), "/assets/app.js");

    let by_src = HydrationManifest::from_vite(json, "src/app.tsx", None).expect("src match");
    assert_eq!(by_src.entry(), "/assets/app.js");

    let by_name = HydrationManifest::from_vite(json, "other", None).expect("name match");
    assert_eq!(by_name.entry(), "/assets/other.js");

    let named_only = r#"{
      "src/main.tsx": {
        "file": "assets/main.js",
        "name": "main"
      }
    }"#;
    let by_named_chunk =
        HydrationManifest::from_vite(named_only, "main", None).expect("name fallback");
    assert_eq!(by_named_chunk.entry(), "/assets/main.js");
}

#[test]
fn reports_missing_entries() {
    let no_entry = r#"{
      "src/other.ts": { "file": "assets/other.js" }
    }"#;

    assert!(matches!(
        HydrationManifest::from_vite(no_entry, "src/main.tsx", None),
        Err(HydrationError::MissingEntry { .. })
    ));
    assert!(matches!(
        HydrationManifest::from_vite("{}", "src/main.tsx", None),
        Err(HydrationError::MissingEntry { .. })
    ));
    assert!(matches!(
        HydrationManifest::from_vite(r#"{"_vendor": {"file": "assets/vendor.js"}}"#, "", None),
        Err(HydrationError::MissingEntry { .. })
    ));
}

#[test]
fn reports_invalid_json() {
    assert!(matches!(
        HydrationManifest::from_vite("{not json", "src/main.tsx", None),
        Err(HydrationError::Json(_))
    ));
    assert!(matches!(
        HydrationManifest::from_vite("[]", "src/main.tsx", None),
        Err(HydrationError::Json(_))
    ));
}

#[test]
fn rejects_unsafe_asset_paths() {
    let cases = [
        (
            r#"{"src/main.tsx": {"file": "javascript:alert(1)", "isEntry": true}}"#,
            "entry scheme",
        ),
        (
            r#"{"src/main.tsx": {"file": "../assets/main.js", "isEntry": true}}"#,
            "entry traversal",
        ),
        (
            r#"{"src/main.tsx": {"file": "assets/../../main.js", "isEntry": true}}"#,
            "entry nested traversal",
        ),
        (
            r#"{"src/main.tsx": {"file": "//cdn/main.js", "isEntry": true}}"#,
            "protocol relative",
        ),
        (
            r#"{"src/main.tsx": {"file": "https://cdn/main.js", "isEntry": true}}"#,
            "absolute https",
        ),
        (
            r#"{
              "src/main.tsx": {"file": "assets/main.js", "isEntry": true, "imports": ["_v"]},
              "_v": {"file": "../vendor.js"}
            }"#,
            "preload traversal",
        ),
        (
            r#"{
              "src/main.tsx": {"file": "assets/main.js", "isEntry": true, "css": ["../main.css"]}
            }"#,
            "style traversal",
        ),
    ];

    for (json, label) in cases {
        let error = HydrationManifest::from_vite(json, "src/main.tsx", None).expect_err(label);
        assert!(
            matches!(
                error,
                HydrationError::InvalidUrl { .. } | HydrationError::EmptyUrl { .. }
            ),
            "{label}: {error}"
        );
    }
}

#[test]
fn rejects_unknown_imports_and_invalid_base() {
    let missing_import = r#"{
      "src/main.tsx": {"file": "assets/main.js", "isEntry": true, "imports": ["_missing"]}
    }"#;

    assert!(matches!(
        HydrationManifest::from_vite(missing_import, "src/main.tsx", None),
        Err(HydrationError::InvalidManifest { .. })
    ));

    for base in [
        "https://cdn.example.com",
        "//cdn.example.com",
        "/app?x=1",
        "/../app",
    ] {
        assert!(
            matches!(
                HydrationManifest::from_vite(SIMPLE, "src/main.tsx", Some(base)),
                Err(HydrationError::InvalidBase { .. })
            ),
            "{base}"
        );
    }
}

#[test]
fn from_vite_file_reads_manifest_from_disk() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("manifest.json");
    std::fs::write(&path, SIMPLE).expect("write manifest");

    let manifest = HydrationManifest::from_vite_file(&path, "src/main.tsx", Some("/app/"))
        .expect("from_vite_file");

    assert_eq!(manifest.entry(), "/app/assets/main-abc123.js");
    assert_eq!(manifest.preload(), ["/app/assets/vendor-ghi789.js"]);
    assert_eq!(
        manifest.styles(),
        ["/app/assets/main-def456.css", "/app/assets/vendor.css"]
    );

    let missing = directory.path().join("absent.json");
    assert!(matches!(
        HydrationManifest::from_vite_file(&missing, "src/main.tsx", None),
        Err(HydrationError::Io(_))
    ));
}

#[test]
fn styles_are_additive_and_serializable() {
    let manifest = HydrationManifest::new("/assets/app.js")
        .expect("entry")
        .with_style("/assets/app.css")
        .expect("style")
        .with_style("/assets/app.css")
        .expect("duplicate style");

    assert_eq!(manifest.styles(), ["/assets/app.css", "/assets/app.css"]);

    let json = manifest.to_json().expect("to_json");
    assert!(json.contains(r#""styles":["/assets/app.css","/assets/app.css"]"#));

    let parsed = HydrationManifest::from_json(&json).expect("from_json");
    assert_eq!(parsed.styles(), manifest.styles());
    assert_eq!(parsed, manifest);

    let legacy = HydrationManifest::from_json(r#"{"entry":"/assets/app.js"}"#).expect("legacy");
    assert!(legacy.styles().is_empty());
}

#[test]
fn enforces_style_limit() {
    let mut manifest = HydrationManifest::new("/assets/app.js").expect("entry");
    for _ in 0..MAX_STYLES {
        manifest = manifest.with_style("/assets/app.css").expect("style");
    }

    assert!(matches!(
        manifest.with_style("/assets/overflow.css"),
        Err(HydrationError::TooManyUrls {
            field: "style",
            limit: MAX_STYLES
        })
    ));
}
