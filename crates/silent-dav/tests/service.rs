use silent_dav::{
    parse_if_header, DavBackend, DavLimits, DavMethod, DavPath, DavRequest, DavResponse,
    DavService, Depth, IfHeader, Limits, LockTokens, MemoryDav, PropValue, PropertyName, Status,
};

fn p(path: &str) -> DavPath {
    DavPath::parse(path).expect("valid path")
}

fn seed() -> MemoryDav {
    let mut backend = MemoryDav::new();
    let tokens = LockTokens::new();
    backend.mkcol(&p("/docs"), &tokens).expect("mkcol");
    backend
        .put(&p("/docs/a.txt"), b"hello", &tokens)
        .expect("put");
    backend.mkcol(&p("/docs/sub"), &tokens).expect("mkcol");
    backend
        .put(&p("/docs/sub/b.txt"), b"world", &tokens)
        .expect("put");
    backend
}

fn service() -> DavService<MemoryDav> {
    DavService::new(seed())
}

fn lock_body(scope: &str) -> Vec<u8> {
    format!(
        "<D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:{scope}/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:alice@example.com</D:href></D:owner></D:lockinfo>"
    )
    .into_bytes()
}

fn if_tokens(token: &str) -> IfHeader {
    parse_if_header(&format!("(<{token}>)"), Limits::default()).expect("if header")
}

fn if_tagged(path: &str, token: &str) -> IfHeader {
    parse_if_header(&format!("<{path}> (<{token}>)"), Limits::default()).expect("if header")
}

fn if_etag(etag: &str) -> IfHeader {
    parse_if_header(&format!("([\"{etag}\"])"), Limits::default()).expect("if header")
}

fn token_from(response: &DavResponse) -> String {
    response
        .header("Lock-Token")
        .expect("lock token")
        .trim_matches(|ch| ch == '<' || ch == '>')
        .to_string()
}

fn text(response: &DavResponse) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn options_advertises_dav_class_and_methods() {
    let mut service = service();
    let response = service.handle(DavRequest::new(DavMethod::Options, p("/docs")));
    assert_eq!(response.status, Status::ok());
    assert_eq!(response.header("DAV"), Some("1,2"));
    let allow = response.header("Allow").expect("allow header");
    for method in DavMethod::ALL {
        assert!(allow.contains(method.as_str()), "missing {}", method);
    }
    assert!(response.body.is_empty());
}

#[test]
fn get_and_head_return_headers_and_bodies() {
    let mut service = service();
    let get = service.handle(DavRequest::new(DavMethod::Get, p("/docs/a.txt")));
    assert_eq!(get.status, Status::ok());
    assert_eq!(get.body, b"hello");
    assert_eq!(get.header("Content-Length"), Some("5"));
    assert_eq!(
        get.header("Content-Type"),
        Some("text/plain; charset=utf-8")
    );
    assert!(get
        .header("ETag")
        .is_some_and(|value| value.starts_with('"')));
    assert!(get
        .header("Last-Modified")
        .is_some_and(|value| value.ends_with("GMT")));

    let head = service.handle(DavRequest::new(DavMethod::Head, p("/docs/a.txt")));
    assert_eq!(head.status, Status::ok());
    assert!(head.body.is_empty());
    assert_eq!(head.header("Content-Length"), Some("5"));
    assert_eq!(head.header("ETag"), get.header("ETag"));
}

#[test]
fn get_missing_and_collection_fail() {
    let mut service = service();
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/missing")))
            .status,
        Status::not_found()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/docs")))
            .status,
        Status::method_not_allowed()
    );
}

#[test]
fn put_creates_and_replaces() {
    let mut service = service();
    let created = service
        .handle(DavRequest::new(DavMethod::Put, p("/docs/new.txt")).with_body(b"first".to_vec()));
    assert_eq!(created.status, Status::created());
    let etag = created.header("ETag").expect("etag").to_string();

    let replaced = service
        .handle(DavRequest::new(DavMethod::Put, p("/docs/new.txt")).with_body(b"second".to_vec()));
    assert_eq!(replaced.status, Status::no_content());
    assert_ne!(replaced.header("ETag"), Some(etag.as_str()));

    let get = service.handle(DavRequest::new(DavMethod::Get, p("/docs/new.txt")));
    assert_eq!(get.body, b"second");
}

#[test]
fn put_rejects_bad_targets_and_oversized_bodies() {
    let mut service = service();
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Put, p("/missing/a.txt")).with_body(b"x".to_vec()))
            .status,
        Status::conflict()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Put, p("/docs")).with_body(b"x".to_vec()))
            .status,
        Status::method_not_allowed()
    );

    let limits = DavLimits {
        max_resource_bytes: 4,
        ..DavLimits::default()
    };
    let mut limited = DavService::new(MemoryDav::with_limits(limits));
    assert_eq!(
        limited
            .handle(DavRequest::new(DavMethod::Put, p("/big")).with_body(b"12345".to_vec()))
            .status,
        Status::insufficient_storage()
    );
}

#[test]
fn delete_resource_collection_and_missing() {
    let mut service = service();
    service
        .handle(DavRequest::new(DavMethod::Put, p("/docs/temp.txt")).with_body(b"temp".to_vec()));
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Delete, p("/docs/temp.txt")))
            .status,
        Status::no_content()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/docs/temp.txt")))
            .status,
        Status::not_found()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Delete, p("/docs/temp.txt")))
            .status,
        Status::not_found()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Delete, p("/docs")).with_depth(Depth::Zero))
            .status,
        Status::conflict()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Delete, p("/docs")).with_depth(Depth::Infinity))
            .status,
        Status::no_content()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/docs/a.txt")))
            .status,
        Status::not_found()
    );
}

#[test]
fn mkcol_creates_and_validates_parent() {
    let mut service = service();
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::MkCol, p("/new")))
            .status,
        Status::created()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::MkCol, p("/new")))
            .status,
        Status::method_not_allowed()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::MkCol, p("/absent/child")))
            .status,
        Status::conflict()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::MkCol, p("/too/many/resources")))
            .status,
        Status::conflict()
    );
}

#[test]
fn propfind_allprop_depth_zero() {
    let mut service = service();
    let response = service
        .handle(DavRequest::new(DavMethod::PropFind, p("/docs/a.txt")).with_depth(Depth::Zero));
    assert_eq!(response.status, Status::multi_status());
    assert_eq!(
        response.header("Content-Type"),
        Some("application/xml; charset=utf-8")
    );
    let body = text(&response);
    assert_eq!(count(&body, "<D:response>"), 1);
    assert!(body.contains("<D:getetag>"));
    assert!(body.contains("<D:getcontentlength>5</D:getcontentlength>"));
    assert!(body.contains("<D:getlastmodified>"));
}

#[test]
fn propfind_depth_one_and_infinity() {
    let mut service = service();
    let one =
        service.handle(DavRequest::new(DavMethod::PropFind, p("/docs")).with_depth(Depth::One));
    assert_eq!(one.status, Status::multi_status());
    assert_eq!(count(&text(&one), "<D:response>"), 3);

    let infinity = service
        .handle(DavRequest::new(DavMethod::PropFind, p("/docs")).with_depth(Depth::Infinity));
    assert_eq!(infinity.status, Status::multi_status());
    assert_eq!(count(&text(&infinity), "<D:response>"), 4);

    let default_depth = service.handle(DavRequest::new(DavMethod::PropFind, p("/docs")));
    assert_eq!(default_depth.status, Status::multi_status());
    assert_eq!(count(&text(&default_depth), "<D:response>"), 4);
}

#[test]
fn propfind_propname_and_prop_selection() {
    let mut service = service();
    let propname = service.handle(
        DavRequest::new(DavMethod::PropFind, p("/docs/a.txt"))
            .with_body(br#"<D:propfind xmlns:D="DAV:"><D:propname/></D:propfind>"#.to_vec()),
    );
    assert_eq!(propname.status, Status::multi_status());
    let propname_body = text(&propname);
    assert!(propname_body.contains("<D:getetag/>"));
    assert!(!propname_body.contains("</D:getetag>"));

    let prop = service.handle(
        DavRequest::new(DavMethod::PropFind, p("/docs/a.txt")).with_body(
            br#"<D:propfind xmlns:D="DAV:" xmlns:X="urn:x"><D:prop><D:getetag/><X:missing/></D:prop></D:propfind>"#.to_vec(),
        ),
    );
    assert_eq!(prop.status, Status::multi_status());
    let prop_body = text(&prop);
    assert!(prop_body.contains("<D:getetag>"));
    assert!(prop_body.contains("HTTP/1.1 404 Not Found"));
    assert!(prop_body.contains("<ns1:missing"));
    assert!(prop_body.contains("xmlns:ns1=\"urn:x\""));
}

#[test]
fn propfind_allprop_include_and_malformed_body() {
    let mut service = service();
    let include = service.handle(
        DavRequest::new(DavMethod::PropFind, p("/docs")).with_body(
            br#"<D:propfind xmlns:D="DAV:" xmlns:X="urn:x"><D:allprop/><D:include><X:missing/></D:include></D:propfind>"#.to_vec(),
        ),
    );
    assert_eq!(include.status, Status::multi_status());
    assert!(text(&include).contains("HTTP/1.1 404 Not Found"));

    let malformed = service.handle(
        DavRequest::new(DavMethod::PropFind, p("/docs")).with_body(b"<D:propfind".to_vec()),
    );
    assert_eq!(malformed.status, Status::bad_request());

    let mut limited = DavService::with_limits(
        MemoryDav::new(),
        Limits {
            max_body_bytes: 8,
            ..Limits::default()
        },
    );
    let response = limited.handle(
        DavRequest::new(DavMethod::PropFind, p("/"))
            .with_body(br#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#.to_vec()),
    );
    assert_eq!(response.status, Status::bad_request());
}

#[test]
fn propfind_missing_resource() {
    let mut service = service();
    let response = service.handle(DavRequest::new(DavMethod::PropFind, p("/missing")));
    assert_eq!(response.status, Status::not_found());
}

#[test]
fn proppatch_sets_properties() {
    let mut service = service();
    let response = service.handle(
        DavRequest::new(DavMethod::PropPatch, p("/docs")).with_body(
            br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>Docs</D:displayname></D:prop></D:set></D:propertyupdate>"#.to_vec(),
        ),
    );
    assert_eq!(response.status, Status::multi_status());
    assert!(text(&response).contains("HTTP/1.1 200 OK"));
    let name = PropertyName::dav("displayname").expect("name");
    assert_eq!(
        service.backend().get_dead_property(&p("/docs"), &name),
        Ok(Some(PropValue::Text(String::from("Docs"))))
    );
}

#[test]
fn proppatch_is_atomic_on_failure() {
    let limits = DavLimits {
        max_property_bytes: 4,
        ..DavLimits::default()
    };
    let mut service = DavService::new(MemoryDav::with_limits(limits));
    service.handle(DavRequest::new(DavMethod::MkCol, p("/d")));
    let response = service.handle(
        DavRequest::new(DavMethod::PropPatch, p("/d")).with_body(
            br#"<D:propertyupdate xmlns:D="DAV:" xmlns:X="urn:x"><D:set><D:prop><D:a>ok</D:a></D:prop></D:set><D:set><D:prop><X:big>too-long</X:big></D:prop></D:set></D:propertyupdate>"#.to_vec(),
        ),
    );
    assert_eq!(response.status, Status::multi_status());
    let body = text(&response);
    assert!(body.contains("HTTP/1.1 424 Failed Dependency"));
    assert!(body.contains("HTTP/1.1 507 Insufficient Storage"));
    assert_eq!(
        service.backend().get_dead_properties(&p("/d")),
        Ok(Vec::new())
    );
}

#[test]
fn proppatch_requires_lock_token() {
    let mut service = service();
    let lock = service.handle(
        DavRequest::new(DavMethod::Lock, p("/docs/a.txt")).with_body(lock_body("exclusive")),
    );
    let token = token_from(&lock);
    let patch = br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>Locked</D:displayname></D:prop></D:set></D:propertyupdate>"#.to_vec();

    assert_eq!(
        service
            .handle(
                DavRequest::new(DavMethod::PropPatch, p("/docs/a.txt")).with_body(patch.clone())
            )
            .status,
        Status::locked()
    );
    let allowed = service.handle(
        DavRequest::new(DavMethod::PropPatch, p("/docs/a.txt"))
            .with_body(patch)
            .with_if_header(if_tokens(&token)),
    );
    assert_eq!(allowed.status, Status::multi_status());
}

#[test]
fn proppatch_missing_resource_and_malformed_body() {
    let mut service = service();
    let body = br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:a>x</D:a></D:prop></D:set></D:propertyupdate>"#.to_vec();
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::PropPatch, p("/missing")).with_body(body.clone()))
            .status,
        Status::not_found()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::PropPatch, p("/docs")).with_body(b"<".to_vec()))
            .status,
        Status::bad_request()
    );
}

#[test]
fn copy_creates_and_overwrites() {
    let mut service = service();
    let created =
        service.handle(DavRequest::new(DavMethod::Copy, p("/docs")).with_destination(p("/copy")));
    assert_eq!(created.status, Status::created());
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/copy/a.txt")))
            .body,
        b"hello"
    );

    let overwritten =
        service.handle(DavRequest::new(DavMethod::Copy, p("/docs")).with_destination(p("/copy")));
    assert_eq!(overwritten.status, Status::no_content());

    let precondition = service.handle(
        DavRequest::new(DavMethod::Copy, p("/docs"))
            .with_destination(p("/copy"))
            .with_overwrite(false),
    );
    assert_eq!(precondition.status, Status::precondition_failed());

    let missing = service.handle(DavRequest::new(DavMethod::Copy, p("/docs")));
    assert_eq!(missing.status, Status::bad_gateway());
}

#[test]
fn copy_depth_zero_copies_only_collection() {
    let mut service = service();
    let response = service.handle(
        DavRequest::new(DavMethod::Copy, p("/docs"))
            .with_destination(p("/shallow"))
            .with_depth(Depth::Zero),
    );
    assert_eq!(response.status, Status::created());
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/shallow/a.txt")))
            .status,
        Status::not_found()
    );
    let listing = service
        .handle(DavRequest::new(DavMethod::PropFind, p("/shallow")).with_depth(Depth::Infinity));
    assert_eq!(count(&text(&listing), "<D:response>"), 1);
}

#[test]
fn move_renames_and_validates() {
    let mut service = service();
    let moved =
        service.handle(DavRequest::new(DavMethod::Move, p("/docs")).with_destination(p("/moved")));
    assert_eq!(moved.status, Status::created());
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/docs/a.txt")))
            .status,
        Status::not_found()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/moved/a.txt")))
            .body,
        b"hello"
    );

    service.handle(DavRequest::new(DavMethod::MkCol, p("/target")));
    service
        .handle(DavRequest::new(DavMethod::Put, p("/target/old.txt")).with_body(b"old".to_vec()));
    let precondition = service.handle(
        DavRequest::new(DavMethod::Move, p("/moved"))
            .with_destination(p("/target"))
            .with_overwrite(false),
    );
    assert_eq!(precondition.status, Status::precondition_failed());
    let overwritten = service.handle(
        DavRequest::new(DavMethod::Move, p("/moved"))
            .with_destination(p("/target"))
            .with_overwrite(true),
    );
    assert_eq!(overwritten.status, Status::no_content());
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Get, p("/target/a.txt")))
            .body,
        b"hello"
    );

    let cycle = service.handle(
        DavRequest::new(DavMethod::Move, p("/target")).with_destination(p("/target/inner")),
    );
    assert_eq!(cycle.status, Status::conflict());

    let depth = service.handle(
        DavRequest::new(DavMethod::Move, p("/target"))
            .with_destination(p("/other"))
            .with_depth(Depth::Zero),
    );
    assert_eq!(depth.status, Status::bad_request());
}

#[test]
fn copy_to_locked_destination_requires_token() {
    let mut service = service();
    service.handle(DavRequest::new(DavMethod::MkCol, p("/target")));
    let lock = service
        .handle(DavRequest::new(DavMethod::Lock, p("/target")).with_body(lock_body("exclusive")));
    let token = token_from(&lock);
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Copy, p("/docs")).with_destination(p("/target")))
            .status,
        Status::locked()
    );
    let allowed = service.handle(
        DavRequest::new(DavMethod::Copy, p("/docs"))
            .with_destination(p("/target"))
            .with_if_header(if_tokens(&token)),
    );
    assert_eq!(allowed.status, Status::no_content());
}

#[test]
fn lock_writes_require_token_and_unlock_releases() {
    let mut service = service();
    let lock = service.handle(
        DavRequest::new(DavMethod::Lock, p("/docs/a.txt")).with_body(lock_body("exclusive")),
    );
    assert_eq!(lock.status, Status::ok());
    assert!(lock.header("Lock-Token").is_some());
    let body = text(&lock);
    assert!(body.contains("<D:lockdiscovery>"));
    assert!(body.contains("<D:lockscope><D:exclusive/></D:lockscope>"));
    assert!(body.contains("<D:locktype><D:write/></D:locktype>"));
    assert!(body.contains("<D:depth>infinity</D:depth>"));
    assert!(body.contains("<D:owner><D:href>mailto:alice@example.com</D:href></D:owner>"));
    assert!(body.contains("<D:timeout>Infinite</D:timeout>"));
    let token = token_from(&lock);

    assert_eq!(
        service
            .handle(
                DavRequest::new(DavMethod::Put, p("/docs/a.txt")).with_body(b"blocked".to_vec())
            )
            .status,
        Status::locked()
    );
    let allowed = service.handle(
        DavRequest::new(DavMethod::Put, p("/docs/a.txt"))
            .with_body(b"changed".to_vec())
            .with_if_header(if_tagged("/docs/a.txt", &token)),
    );
    assert_eq!(allowed.status, Status::no_content());

    let unlock = service.handle(
        DavRequest::new(DavMethod::Unlock, p("/docs/a.txt")).with_if_header(if_tokens(&token)),
    );
    assert_eq!(unlock.status, Status::no_content());
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Put, p("/docs/a.txt")).with_body(b"free".to_vec()))
            .status,
        Status::no_content()
    );
}

#[test]
fn lock_creates_missing_resource() {
    let mut service = service();
    let lock = service.handle(
        DavRequest::new(DavMethod::Lock, p("/docs/new.txt")).with_body(lock_body("exclusive")),
    );
    assert_eq!(lock.status, Status::created());
    let get = service.handle(DavRequest::new(DavMethod::Get, p("/docs/new.txt")));
    assert_eq!(get.status, Status::ok());
    assert!(get.body.is_empty());
}

#[test]
fn lock_conflict_and_refresh() {
    let mut service = service();
    let first = service.handle(
        DavRequest::new(DavMethod::Lock, p("/docs/a.txt"))
            .with_body(lock_body("exclusive"))
            .with_timeout(60),
    );
    assert_eq!(first.status, Status::ok());
    assert!(text(&first).contains("<D:timeout>Second-60</D:timeout>"));
    let token = token_from(&first);

    let conflict = service
        .handle(DavRequest::new(DavMethod::Lock, p("/docs/a.txt")).with_body(lock_body("shared")));
    assert_eq!(conflict.status, Status::locked());

    let refreshed = service.handle(
        DavRequest::new(DavMethod::Lock, p("/docs/a.txt"))
            .with_if_header(if_tokens(&token))
            .with_timeout(120),
    );
    assert_eq!(refreshed.status, Status::ok());
    assert!(text(&refreshed).contains("<D:timeout>Second-120</D:timeout>"));
}

#[test]
fn unlock_and_lock_validation() {
    let mut service = service();
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Unlock, p("/docs/a.txt")))
            .status,
        Status::bad_request()
    );
    let malformed =
        service.handle(DavRequest::new(DavMethod::Lock, p("/docs/a.txt")).with_body(b"<".to_vec()));
    assert_eq!(malformed.status, Status::bad_request());
    let missing = service.handle(
        DavRequest::new(DavMethod::Lock, p("/absent/new.txt")).with_body(lock_body("exclusive")),
    );
    assert_eq!(missing.status, Status::conflict());
}

#[test]
fn if_header_entity_tags_guard_writes() {
    let mut service = service();
    let get = service.handle(DavRequest::new(DavMethod::Get, p("/docs/a.txt")));
    let etag = get
        .header("ETag")
        .expect("etag")
        .trim_matches('"')
        .to_string();

    let allowed = service.handle(
        DavRequest::new(DavMethod::Put, p("/docs/a.txt"))
            .with_body(b"guarded".to_vec())
            .with_if_header(if_etag(&etag)),
    );
    assert_eq!(allowed.status, Status::no_content());

    let denied = service.handle(
        DavRequest::new(DavMethod::Put, p("/docs/a.txt"))
            .with_body(b"stale".to_vec())
            .with_if_header(if_etag("stale")),
    );
    assert_eq!(denied.status, Status::precondition_failed());
}

#[test]
fn lock_blocks_subtree_without_token() {
    let mut service = service();
    let lock = service.handle(
        DavRequest::new(DavMethod::Lock, p("/docs"))
            .with_body(lock_body("exclusive"))
            .with_depth(Depth::Infinity),
    );
    let token = token_from(&lock);
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Delete, p("/docs/a.txt")))
            .status,
        Status::locked()
    );
    let allowed = service.handle(
        DavRequest::new(DavMethod::Delete, p("/docs/a.txt")).with_if_header(if_tokens(&token)),
    );
    assert_eq!(allowed.status, Status::no_content());
}

#[test]
fn unknown_method_returns_405() {
    let mut service = service();
    let response = service.handle_named("TRACE", DavRequest::new(DavMethod::Get, p("/")));
    assert_eq!(response.status, Status::method_not_allowed());
    assert!(response.header("Allow").is_some());
}

#[test]
fn limits_and_path_errors_are_mapped() {
    let limits = DavLimits {
        max_resources: 2,
        ..DavLimits::default()
    };
    let mut service = DavService::new(MemoryDav::with_limits(limits));
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::MkCol, p("/a")))
            .status,
        Status::created()
    );
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::MkCol, p("/b")))
            .status,
        Status::insufficient_storage()
    );

    let path_limits = DavLimits {
        max_path_bytes: 4,
        ..DavLimits::default()
    };
    let mut service = DavService::new(MemoryDav::with_limits(path_limits));
    assert_eq!(
        service
            .handle(DavRequest::new(DavMethod::Put, p("/long-name")).with_body(b"x".to_vec()))
            .status,
        Status::from_code(414).expect("status")
    );
}

#[test]
fn backend_accessors_expose_state() {
    let mut service = service();
    assert!(service.backend().exists(&p("/docs/a.txt")));
    service
        .backend_mut()
        .put(&p("/docs/c.txt"), b"c", &LockTokens::new())
        .expect("put");
    assert!(service.backend().exists(&p("/docs/c.txt")));
    assert_eq!(service.limits(), Limits::default());
    assert!(service.into_backend().exists(&p("/docs/c.txt")));
}
