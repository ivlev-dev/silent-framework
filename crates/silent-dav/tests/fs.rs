use std::fs;

use silent_dav::{
    DavBackend, DavError, DavLimits, DavMethod, DavPath, DavRequest, DavService, Depth, FsDav,
    LockRequest, LockScope, LockTokens, PropValue, PropertyName, Status,
};
use tempfile::TempDir;

fn p(path: &str) -> DavPath {
    DavPath::parse(path).expect("valid path")
}

fn tokens() -> LockTokens {
    LockTokens::new()
}

fn backend() -> (TempDir, FsDav) {
    let dir = TempDir::new().expect("tempdir");
    let dav = FsDav::new(dir.path()).expect("fs dav");
    (dir, dav)
}

fn backend_with(limits: DavLimits) -> (TempDir, FsDav) {
    let dir = TempDir::new().expect("tempdir");
    let dav = FsDav::with_limits(dir.path(), limits).expect("fs dav");
    (dir, dav)
}

fn setup() -> (TempDir, FsDav, LockTokens) {
    let (dir, mut dav) = backend();
    let tokens = tokens();
    dav.mkcol(&p("/docs"), &tokens).expect("mkcol");
    dav.put(&p("/docs/a.txt"), b"hello", &tokens).expect("put");
    dav.mkcol(&p("/docs/sub"), &tokens).expect("mkcol");
    dav.put(&p("/docs/sub/b.txt"), b"world", &tokens)
        .expect("put");
    (dir, dav, tokens)
}

#[test]
fn empty_root_is_collection() {
    let (dir, dav) = backend();
    let stat = dav.stat(&p("/")).expect("stat root");
    assert!(stat.is_collection);
    assert_eq!(stat.content_length, 0);
    assert!(stat.etag.starts_with('"'));
    assert!(dav.root().is_absolute());
    assert_eq!(dav.root(), fs::canonicalize(dir.path()).expect("canonical"));
    assert_eq!(dav.limits(), DavLimits::default());

    for depth in [Depth::Zero, Depth::One, Depth::Infinity] {
        let listing = dav.list(&p("/"), depth).expect("list root");
        assert_eq!(listing.len(), 1);
        assert_eq!(listing[0].path, p("/"));
    }
    assert_eq!(dav.stat(&p("/missing")), Err(DavError::NotFound));
    assert_eq!(dav.get(&p("/missing")), Err(DavError::NotFound));
    assert_eq!(
        dav.list(&p("/missing"), Depth::Zero),
        Err(DavError::NotFound)
    );
}

#[test]
fn mkcol_put_get_stat_and_list_depth() {
    let (_dir, mut dav) = backend();
    let tokens = tokens();

    dav.mkcol(&p("/docs"), &tokens).expect("mkcol");
    assert_eq!(
        dav.mkcol(&p("/missing/child"), &tokens),
        Err(DavError::Conflict)
    );
    assert_eq!(
        dav.mkcol(&p("/docs"), &tokens),
        Err(DavError::MethodNotAllowed)
    );
    let created = dav.put(&p("/docs/a.txt"), b"hello", &tokens).expect("put");
    assert!(created.created);
    assert_eq!(created.stat.content_length, 5);
    assert!(!created.stat.is_collection);
    assert_eq!(
        dav.put(&p("/missing/b.txt"), b"x", &tokens),
        Err(DavError::Conflict)
    );
    dav.mkcol(&p("/docs/sub"), &tokens).expect("mkcol");
    dav.put(&p("/docs/sub/b.txt"), b"world", &tokens)
        .expect("put");

    assert_eq!(dav.get(&p("/docs/a.txt")), Ok(b"hello".to_vec()));
    let stat = dav.stat(&p("/docs/a.txt")).expect("stat");
    assert!(!stat.is_collection);
    assert_eq!(stat.content_length, 5);

    let zero = dav.list(&p("/docs"), Depth::Zero).expect("list");
    assert_eq!(zero.len(), 1);
    assert_eq!(zero[0].path, p("/docs"));

    let one = dav.list(&p("/docs"), Depth::One).expect("list");
    let names: Vec<&str> = one
        .iter()
        .map(|stat| stat.path.name().unwrap_or("/"))
        .collect();
    assert_eq!(names, ["docs", "a.txt", "sub"]);

    let all = dav.list(&p("/docs"), Depth::Infinity).expect("list");
    assert_eq!(all.len(), 4);
    assert_eq!(all[0].path, p("/docs"));
    assert_eq!(all.iter().filter(|stat| stat.is_collection).count(), 2);

    let file = dav.list(&p("/docs/a.txt"), Depth::Infinity).expect("list");
    assert_eq!(file.len(), 1);
}

#[test]
fn etag_changes_on_put_and_is_stable_on_read() {
    let (_dir, mut dav) = backend();
    let tokens = tokens();

    let first = dav.put(&p("/a.txt"), b"one", &tokens).expect("put");
    assert!(first.created);
    assert!(first.stat.etag.starts_with('"'));
    let etag = first.stat.etag.clone();

    assert_eq!(dav.get(&p("/a.txt")), Ok(b"one".to_vec()));
    assert_eq!(dav.stat(&p("/a.txt")).expect("stat").etag, etag);
    assert_eq!(dav.get(&p("/a.txt")), Ok(b"one".to_vec()));
    assert_eq!(dav.stat(&p("/a.txt")).expect("stat").etag, etag);

    let second = dav.put(&p("/a.txt"), b"two!", &tokens).expect("put");
    assert!(!second.created);
    assert_ne!(second.stat.etag, etag);
    assert_eq!(second.stat.content_length, 4);
    assert_eq!(dav.get(&p("/a.txt")), Ok(b"two!".to_vec()));
}

#[test]
fn delete_respects_depth_and_root_protection() {
    let (_dir, mut dav, tokens) = setup();

    assert_eq!(
        dav.delete(&p("/docs"), Depth::Zero, &tokens),
        Err(DavError::Conflict)
    );
    assert_eq!(
        dav.delete(&p("/docs/sub"), Depth::Zero, &tokens),
        Err(DavError::Conflict)
    );
    dav.delete(&p("/docs"), Depth::Infinity, &tokens)
        .expect("delete");
    assert!(!dav.exists(&p("/docs")));
    assert!(!dav.exists(&p("/docs/a.txt")));
    assert!(!dav.exists(&p("/docs/sub/b.txt")));
    assert_eq!(
        dav.delete(&p("/docs"), Depth::Infinity, &tokens),
        Err(DavError::NotFound)
    );
    assert_eq!(
        dav.delete(&p("/"), Depth::Infinity, &tokens),
        Err(DavError::Forbidden)
    );

    dav.mkcol(&p("/empty"), &tokens).expect("mkcol");
    dav.delete(&p("/empty"), Depth::Zero, &tokens)
        .expect("delete empty");
    assert!(!dav.exists(&p("/empty")));
}

#[test]
fn copy_files_collections_and_overwrite() {
    let (_dir, mut dav, tokens) = setup();

    let outcome = dav
        .copy(&p("/docs"), &p("/copy"), Depth::Infinity, false, &tokens)
        .expect("copy");
    assert_eq!(outcome.resources, 4);
    assert!(!outcome.overwritten);
    assert_eq!(dav.get(&p("/copy/sub/b.txt")), Ok(b"world".to_vec()));
    assert_eq!(dav.stat(&p("/copy/a.txt")).expect("stat").content_length, 5);

    let zero = dav
        .copy(&p("/docs"), &p("/shallow"), Depth::Zero, false, &tokens)
        .expect("copy");
    assert_eq!(zero.resources, 1);
    assert_eq!(
        dav.list(&p("/shallow"), Depth::Infinity)
            .expect("list")
            .len(),
        1
    );

    assert_eq!(
        dav.copy(&p("/docs"), &p("/copy"), Depth::Infinity, false, &tokens),
        Err(DavError::PreconditionFailed)
    );
    dav.put(&p("/copy/stale.txt"), b"stale", &tokens)
        .expect("put");
    let overwrite = dav
        .copy(&p("/docs"), &p("/copy"), Depth::Infinity, true, &tokens)
        .expect("copy");
    assert!(overwrite.overwritten);
    assert!(!dav.exists(&p("/copy/stale.txt")));
    assert!(dav.exists(&p("/copy/a.txt")));

    assert_eq!(
        dav.copy(
            &p("/docs"),
            &p("/docs/inner"),
            Depth::Infinity,
            false,
            &tokens
        ),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.copy(
            &p("/docs/sub"),
            &p("/docs"),
            Depth::Infinity,
            false,
            &tokens
        ),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.copy(&p("/"), &p("/root-copy"), Depth::Infinity, false, &tokens),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.copy(&p("/docs"), &p("/x"), Depth::One, false, &tokens),
        Err(DavError::InvalidDepth)
    );
}

#[test]
fn move_files_collections_and_overwrite() {
    let (_dir, mut dav, tokens) = setup();

    let outcome = dav
        .move_resource(&p("/docs"), &p("/moved"), Depth::Infinity, false, &tokens)
        .expect("move");
    assert_eq!(outcome.resources, 4);
    assert!(!dav.exists(&p("/docs")));
    assert_eq!(dav.get(&p("/moved/sub/b.txt")), Ok(b"world".to_vec()));

    dav.mkcol(&p("/target"), &tokens).expect("mkcol");
    dav.put(&p("/target/old.txt"), b"old", &tokens)
        .expect("put");
    assert_eq!(
        dav.move_resource(&p("/moved"), &p("/target"), Depth::Infinity, false, &tokens),
        Err(DavError::PreconditionFailed)
    );
    assert!(dav.exists(&p("/target/old.txt")));
    let overwrite = dav
        .move_resource(&p("/moved"), &p("/target"), Depth::Infinity, true, &tokens)
        .expect("move");
    assert!(overwrite.overwritten);
    assert!(!dav.exists(&p("/target/old.txt")));
    assert_eq!(dav.get(&p("/target/a.txt")), Ok(b"hello".to_vec()));

    dav.put(&p("/single.txt"), b"one", &tokens).expect("put");
    dav.move_resource(
        &p("/target"),
        &p("/target/inner"),
        Depth::Infinity,
        false,
        &tokens,
    )
    .expect_err("cycle");
    dav.move_resource(
        &p("/single.txt"),
        &p("/renamed.txt"),
        Depth::Zero,
        false,
        &tokens,
    )
    .expect("move file");
    assert_eq!(dav.get(&p("/renamed.txt")), Ok(b"one".to_vec()));
    assert_eq!(
        dav.move_resource(&p("/target"), &p("/other"), Depth::Zero, false, &tokens),
        Err(DavError::InvalidDepth)
    );
}

#[test]
fn dead_properties_roundtrip_and_travel() {
    let (_dir, mut dav, tokens) = setup();
    let color = PropertyName::new(Some("urn:test"), "color").expect("name");
    let value = PropValue::Text(String::from("blue"));

    dav.set_dead_property(&p("/docs"), color.clone(), value.clone(), &tokens)
        .expect("set");
    dav.set_dead_property(&p("/docs/a.txt"), color.clone(), value.clone(), &tokens)
        .expect("set");
    assert_eq!(
        dav.get_dead_property(&p("/docs"), &color),
        Ok(Some(value.clone()))
    );
    assert_eq!(
        dav.get_dead_properties(&p("/docs")).expect("get"),
        vec![silent_dav::DavProperty::new(color.clone(), value.clone())]
    );

    assert!(dav
        .remove_dead_property(&p("/docs/a.txt"), &color, &tokens)
        .expect("remove"));
    assert!(!dav
        .remove_dead_property(&p("/docs/a.txt"), &color, &tokens)
        .expect("remove"));

    dav.set_dead_property(&p("/docs/a.txt"), color.clone(), value.clone(), &tokens)
        .expect("set");
    dav.move_resource(&p("/docs"), &p("/moved"), Depth::Infinity, false, &tokens)
        .expect("move");
    assert_eq!(
        dav.get_dead_property(&p("/moved"), &color),
        Ok(Some(value.clone()))
    );
    assert_eq!(
        dav.get_dead_property(&p("/moved/a.txt"), &color),
        Ok(Some(value.clone()))
    );
    assert_eq!(
        dav.get_dead_property(&p("/docs"), &color),
        Err(DavError::NotFound)
    );

    dav.copy(
        &p("/moved/a.txt"),
        &p("/copied.txt"),
        Depth::Zero,
        false,
        &tokens,
    )
    .expect("copy");
    assert_eq!(
        dav.get_dead_property(&p("/copied.txt"), &color),
        Ok(Some(value))
    );

    dav.delete(&p("/copied.txt"), Depth::Zero, &tokens)
        .expect("delete");
    assert_eq!(
        dav.get_dead_properties(&p("/copied.txt")),
        Err(DavError::NotFound)
    );
}

#[test]
fn locks_guard_writes_and_can_be_refreshed() {
    let (_dir, mut dav, tokens) = setup();
    let lock = dav
        .lock(
            &p("/docs/a.txt"),
            &LockRequest::exclusive(Depth::Zero)
                .with_owner("alice")
                .with_timeout(60),
        )
        .expect("lock");
    assert!(lock.token.starts_with("opaquelocktoken:"));
    assert_eq!(lock.scope, LockScope::Exclusive);
    assert_eq!(lock.owner.as_deref(), Some("alice"));
    assert_eq!(lock.timeout, Some(60));
    assert_eq!(lock.path, p("/docs/a.txt"));

    assert_eq!(
        dav.put(&p("/docs/a.txt"), b"blocked", &tokens),
        Err(DavError::Locked)
    );
    assert_eq!(
        dav.check_lock(&p("/docs/a.txt"), &tokens),
        Err(DavError::Locked)
    );
    let allowed = LockTokens::new().with(format!("<{}>", lock.token));
    dav.put(&p("/docs/a.txt"), b"changed", &allowed)
        .expect("put");

    let locks = dav.locks(&p("/docs/a.txt")).expect("locks");
    assert_eq!(locks.len(), 1);
    assert!(dav.locks(&p("/docs/sub/b.txt")).expect("locks").is_empty());

    let refreshed = dav
        .refresh_lock(&p("/docs/a.txt"), &lock.token, Some(120))
        .expect("refresh");
    assert_eq!(refreshed.timeout, Some(120));
    assert!(refreshed.refreshed > lock.refreshed);
    assert_eq!(
        dav.refresh_lock(&p("/docs/a.txt"), &lock.token, Some(0)),
        Err(DavError::InvalidTimeout)
    );
    assert_eq!(
        dav.refresh_lock(&p("/docs/sub"), &lock.token, None),
        Err(DavError::Conflict)
    );

    assert_eq!(
        dav.unlock(&p("/docs/sub"), &lock.token),
        Err(DavError::Conflict)
    );
    dav.unlock(&p("/docs/a.txt"), &lock.token).expect("unlock");
    assert!(dav.locks(&p("/docs/a.txt")).expect("locks").is_empty());
    dav.put(&p("/docs/a.txt"), b"free", &tokens).expect("put");
}

#[test]
fn locks_on_collection_cover_descendants() {
    let (_dir, mut dav, tokens) = setup();
    let lock = dav
        .lock(
            &p("/docs"),
            &LockRequest::exclusive(Depth::Infinity).with_timeout(60),
        )
        .expect("lock");
    assert_eq!(
        dav.put(&p("/docs/a.txt"), b"x", &tokens),
        Err(DavError::Locked)
    );
    assert_eq!(
        dav.delete(&p("/docs/sub/b.txt"), Depth::Zero, &tokens),
        Err(DavError::Locked)
    );
    assert_eq!(
        dav.lock(&p("/docs/sub"), &LockRequest::shared(Depth::Zero)),
        Err(DavError::Locked)
    );
    let allowed = LockTokens::new().with(lock.token.clone());
    dav.put(&p("/docs/a.txt"), b"x", &allowed).expect("put");
}

#[test]
fn copy_and_move_do_not_carry_locks() {
    let (_dir, mut dav, tokens) = setup();
    let lock = dav
        .lock(&p("/docs/a.txt"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");

    dav.copy(
        &p("/docs/a.txt"),
        &p("/copied.txt"),
        Depth::Zero,
        false,
        &tokens,
    )
    .expect("copy");
    assert!(dav.locks(&p("/copied.txt")).expect("locks").is_empty());

    let with_token = LockTokens::new().with(lock.token);
    dav.move_resource(
        &p("/docs/a.txt"),
        &p("/moved.txt"),
        Depth::Zero,
        false,
        &with_token,
    )
    .expect("move");
    assert!(dav.locks(&p("/moved.txt")).expect("locks").is_empty());
    assert_eq!(dav.check_lock(&p("/moved.txt"), &tokens), Ok(()));
    assert_eq!(dav.get(&p("/moved.txt")), Ok(b"hello".to_vec()));
}

#[test]
fn live_properties_include_filesystem_values() {
    let (_dir, mut dav, _tokens) = setup();
    let lock = dav
        .lock(&p("/docs/a.txt"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");

    let properties = dav.live_properties(&p("/docs/a.txt")).expect("live");
    let by_name = |local: &str| {
        let expected = PropertyName::dav(local).expect("name");
        properties
            .iter()
            .find(|property| property.name() == &expected)
            .map(|property| property.value().clone())
    };
    assert_eq!(
        by_name("getcontentlength"),
        Some(PropValue::Text(String::from("5")))
    );
    let etag = dav.stat(&p("/docs/a.txt")).expect("stat").etag;
    assert_eq!(by_name("getetag"), Some(PropValue::Text(etag)));
    assert!(by_name("getlastmodified").is_some());
    assert!(by_name("creationdate").is_some());
    assert_eq!(
        by_name("displayname"),
        Some(PropValue::Text(String::from("a.txt")))
    );
    assert!(by_name("supportedlock").is_some());
    let Some(PropValue::Xml(discovery)) = by_name("lockdiscovery") else {
        panic!("lockdiscovery xml");
    };
    assert!(discovery.contains(&lock.token));

    let collection = dav.live_properties(&p("/docs")).expect("live");
    let resourcetype = PropertyName::dav("resourcetype").expect("name");
    let value = collection
        .iter()
        .find(|property| property.name() == &resourcetype)
        .map(|property| property.value().clone());
    assert_eq!(value, Some(PropValue::Xml(String::from("<D:collection/>"))));
}

#[test]
fn path_traversal_is_rejected() {
    for attempt in [
        "/../etc/passwd",
        "/docs/../../etc/passwd",
        "//etc/passwd",
        "/%2e%2e/escape",
        "/docs/%2E%2E/escape",
        "/a/../../b",
        "\\..\\escape",
        "etc/passwd",
        "/a//b",
        "/a/",
        "/a\0b",
        "/a%00b",
        "/a\nb",
    ] {
        assert_eq!(
            DavPath::parse(attempt),
            Err(DavError::InvalidPath),
            "{attempt:?}"
        );
    }

    let (_dir, mut dav) = backend();
    let tokens = tokens();
    dav.put(&p("/safe"), b"x", &tokens).expect("put");
    assert!(!dav.exists(&p("/etc")));
    assert!(!dav.exists(&p("/escape")));
}

#[cfg(unix)]
#[test]
fn symlinks_inside_root_work_and_escapes_are_rejected() {
    use std::os::unix::fs::symlink;

    let (_dir, mut dav) = backend();
    let tokens = tokens();
    dav.put(&p("/inside.txt"), b"inside", &tokens).expect("put");

    let inside_link = dav.root().join("link.txt");
    symlink(dav.root().join("inside.txt"), &inside_link).expect("symlink");
    let stat = dav.stat(&p("/link.txt")).expect("stat link");
    assert!(!stat.is_collection);
    assert_eq!(stat.content_length, 6);
    assert_eq!(dav.get(&p("/link.txt")), Ok(b"inside".to_vec()));
    assert_eq!(
        dav.list(&p("/link.txt"), Depth::Infinity)
            .expect("list")
            .len(),
        1
    );

    let outside = TempDir::new().expect("outside");
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, b"secret").expect("write secret");
    symlink(&secret, dav.root().join("escape.txt")).expect("symlink");
    symlink(outside.path(), dav.root().join("escape-dir")).expect("symlink");

    assert_eq!(dav.stat(&p("/escape.txt")), Err(DavError::Forbidden));
    assert_eq!(dav.get(&p("/escape.txt")), Err(DavError::Forbidden));
    assert_eq!(
        dav.list(&p("/escape.txt"), Depth::Zero),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.put(&p("/escape.txt"), b"x", &tokens),
        Err(DavError::Forbidden)
    );
    assert_eq!(dav.stat(&p("/escape-dir")), Err(DavError::Forbidden));
    assert_eq!(
        dav.stat(&p("/escape-dir/secret.txt")),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.put(&p("/escape-dir/new.txt"), b"x", &tokens),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.mkcol(&p("/escape-dir/sub"), &tokens),
        Err(DavError::Forbidden)
    );

    let entries = dav.list(&p("/"), Depth::One).expect("list");
    let names: Vec<&str> = entries.iter().filter_map(|stat| stat.path.name()).collect();
    assert!(names.contains(&"link.txt"));
    assert!(!names.contains(&"escape.txt"));
    assert!(!names.contains(&"escape-dir"));
}

#[test]
fn size_and_count_limits_are_enforced() {
    let limits = DavLimits {
        max_resource_bytes: 4,
        ..DavLimits::default()
    };
    let (_dir, mut dav) = backend_with(limits);
    let tokens = tokens();
    assert_eq!(
        dav.put(&p("/big"), b"12345", &tokens),
        Err(DavError::ResourceTooLarge)
    );
    dav.put(&p("/ok"), b"1234", &tokens).expect("put");
    fs::write(dav.root().join("external"), b"12345").expect("write");
    assert_eq!(dav.get(&p("/external")), Err(DavError::ResourceTooLarge));
    assert!(dav.stat(&p("/external")).is_ok());

    let limits = DavLimits {
        max_resource_bytes: 100,
        max_total_bytes: 6,
        ..DavLimits::default()
    };
    let (_dir, mut dav) = backend_with(limits);
    dav.put(&p("/a"), b"1234", &tokens).expect("put");
    assert_eq!(
        dav.put(&p("/b"), b"5678", &tokens),
        Err(DavError::StorageFull)
    );
    assert_eq!(
        dav.put(&p("/a"), b"1234567", &tokens),
        Err(DavError::StorageFull)
    );
    dav.put(&p("/a"), b"123456", &tokens).expect("put");

    let limits = DavLimits {
        max_resources: 3,
        ..DavLimits::default()
    };
    let (_dir, mut dav) = backend_with(limits);
    dav.put(&p("/a"), b"", &tokens).expect("put");
    dav.put(&p("/b"), b"", &tokens).expect("put");
    assert_eq!(
        dav.put(&p("/c"), b"", &tokens),
        Err(DavError::TooManyResources)
    );
    assert_eq!(
        dav.mkcol(&p("/dir"), &tokens),
        Err(DavError::TooManyResources)
    );
}

#[test]
fn property_path_and_listing_limits_are_enforced() {
    let limits = DavLimits {
        max_dead_properties: 1,
        max_property_bytes: 4,
        max_path_bytes: 8,
        ..DavLimits::default()
    };
    let (_dir, mut dav) = backend_with(limits);
    let tokens = tokens();
    assert_eq!(
        dav.put(&p("/toolongname"), b"x", &tokens),
        Err(DavError::PathTooLong)
    );
    assert_eq!(
        dav.mkcol(&p("/toolongdir"), &tokens),
        Err(DavError::PathTooLong)
    );
    dav.put(&p("/a"), b"x", &tokens).expect("put");

    let first = PropertyName::new(Some("urn:x"), "first").expect("name");
    let second = PropertyName::new(Some("urn:x"), "second").expect("name");
    dav.set_dead_property(&p("/a"), first.clone(), PropValue::Empty, &tokens)
        .expect("set");
    assert_eq!(
        dav.set_dead_property(&p("/a"), second.clone(), PropValue::Empty, &tokens),
        Err(DavError::TooManyDeadProperties)
    );
    assert_eq!(
        dav.set_dead_property(
            &p("/a"),
            first.clone(),
            PropValue::Text(String::from("toolong")),
            &tokens
        ),
        Err(DavError::ValueTooLarge)
    );
    dav.set_dead_property(
        &p("/a"),
        first,
        PropValue::Text(String::from("ok")),
        &tokens,
    )
    .expect("overwrite");

    let limits = DavLimits {
        max_resources: 2,
        ..DavLimits::default()
    };
    let (_dir, dav) = backend_with(limits);
    fs::write(dav.root().join("one"), b"1").expect("write");
    fs::write(dav.root().join("two"), b"2").expect("write");
    assert_eq!(
        dav.list(&p("/"), Depth::One),
        Err(DavError::TooManyResources)
    );
}

#[test]
fn service_smoke_put_get_propfind() {
    let (_dir, dav) = backend();
    let mut service = DavService::new(dav);

    let created = service.handle(DavRequest::new(DavMethod::MkCol, p("/docs")));
    assert_eq!(created.status, Status::created());

    let put = service
        .handle(DavRequest::new(DavMethod::Put, p("/docs/a.txt")).with_body(b"hello".to_vec()));
    assert_eq!(put.status, Status::created());
    assert!(put.header("ETag").is_some());

    let get = service.handle(DavRequest::new(DavMethod::Get, p("/docs/a.txt")));
    assert_eq!(get.status, Status::ok());
    assert_eq!(get.body, b"hello");

    let propfind = service
        .handle(DavRequest::new(DavMethod::PropFind, p("/docs")).with_depth(Depth::Infinity));
    assert_eq!(propfind.status, Status::multi_status());
    let body = String::from_utf8_lossy(&propfind.body);
    assert_eq!(body.matches("<D:response>").count(), 2);
    assert!(body.contains("<D:getcontentlength>5</D:getcontentlength>"));
    assert!(body.contains("<D:getetag>"));
}

#[test]
fn fuzz_like_paths_do_not_panic() {
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() >> 33) as usize % bound
        }
    }

    let alphabet = [
        'a', 'Z', '0', '9', ' ', '_', '-', '.', '~', '%', ';', '=', '&', '+', 'ж', '日', 'ß', '(',
        ')',
    ];
    let mut rng = Lcg(42);
    let (_dir, mut dav) = backend();
    let tokens = tokens();

    for index in 0..150 {
        let mut path = String::new();
        let depth = 1 + rng.below(3);
        for _ in 0..depth {
            let length = 1 + rng.below(8);
            let mut segment = String::new();
            for _ in 0..length {
                segment.push(alphabet[rng.below(alphabet.len())]);
            }
            path.push('/');
            path.push_str(&segment);
        }

        let parsed = match DavPath::parse(&path) {
            Ok(parsed) => parsed,
            Err(DavError::InvalidPath) => continue,
            Err(other) => panic!("unexpected error {other:?} for {path:?}"),
        };

        let segments: Vec<String> = parsed.segments().map(str::to_string).collect();
        let mut parent = String::new();
        for segment in segments.iter().take(segments.len().saturating_sub(1)) {
            parent.push('/');
            parent.push_str(segment);
            if let Ok(directory) = DavPath::parse(&parent) {
                let _ = dav.mkcol(&directory, &tokens);
            }
        }

        let body = format!("body-{index}");
        match dav.put(&parsed, body.as_bytes(), &tokens) {
            Ok(outcome) => {
                assert_eq!(outcome.stat.content_length, body.len() as u64);
                assert_eq!(dav.get(&parsed), Ok(body.into_bytes()));
                assert!(dav.stat(&parsed).is_ok());
                let _ = dav.list(&parsed, Depth::Infinity);
                let _ = dav.delete(&parsed, Depth::Infinity, &tokens);
            }
            Err(DavError::Conflict) | Err(DavError::MethodNotAllowed) => {}
            Err(other) => panic!("unexpected put error {other:?} for {path:?}"),
        }
    }
}
