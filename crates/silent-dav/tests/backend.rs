use silent_dav::{
    CopyOutcome, DavBackend, DavError, DavLimits, DavPath, Depth, LockRequest, LockScope,
    LockTokens, MemoryDav, PatchOp, PropPatch, PropValue, PropertyName, PropertyPatch, Status,
};

fn p(path: &str) -> DavPath {
    DavPath::parse(path).expect("valid path")
}

fn tokens() -> LockTokens {
    LockTokens::new()
}

fn setup() -> (MemoryDav, LockTokens) {
    let mut dav = MemoryDav::new();
    let tokens = LockTokens::new();
    dav.mkcol(&p("/docs"), &tokens).expect("mkcol");
    dav.put(&p("/docs/a.txt"), b"hello", &tokens).expect("put");
    dav.mkcol(&p("/docs/sub"), &tokens).expect("mkcol");
    dav.put(&p("/docs/sub/b.txt"), b"world", &tokens)
        .expect("put");
    (dav, tokens)
}

#[test]
fn put_get_delete_roundtrip() {
    let mut dav = MemoryDav::new();
    let tokens = tokens();
    assert!(dav.exists(&p("/")));

    dav.mkcol(&p("/docs"), &tokens).expect("mkcol");
    let outcome = dav.put(&p("/docs/a.txt"), b"hello", &tokens).expect("put");
    assert!(outcome.created);
    assert_eq!(outcome.stat.content_length, 5);
    assert!(!outcome.stat.is_collection);
    assert!(outcome.stat.etag.starts_with('"'));
    assert_eq!(dav.get(&p("/docs/a.txt")), Ok(b"hello".to_vec()));

    let stat = dav.stat(&p("/docs/a.txt")).expect("stat");
    let second = dav
        .put(&p("/docs/a.txt"), b"hello world", &tokens)
        .expect("put");
    assert!(!second.created);
    assert_ne!(stat.etag, second.stat.etag);
    assert_eq!(second.stat.content_length, 11);
    assert!(second.stat.last_modified > stat.last_modified);

    dav.delete(&p("/docs/a.txt"), Depth::Zero, &tokens)
        .expect("delete");
    assert!(!dav.exists(&p("/docs/a.txt")));
    assert_eq!(dav.get(&p("/docs/a.txt")), Err(DavError::NotFound));
    assert_eq!(dav.stat(&p("/docs/a.txt")), Err(DavError::NotFound));
}

#[test]
fn mkcol_requires_parent_and_absent_target() {
    let mut dav = MemoryDav::new();
    let tokens = tokens();
    assert_eq!(
        dav.mkcol(&p("/missing/child"), &tokens),
        Err(DavError::Conflict)
    );
    dav.mkcol(&p("/a"), &tokens).expect("mkcol");
    assert_eq!(
        dav.mkcol(&p("/a"), &tokens),
        Err(DavError::MethodNotAllowed)
    );
    dav.put(&p("/file"), b"x", &tokens).expect("put");
    assert_eq!(
        dav.mkcol(&p("/file/child"), &tokens),
        Err(DavError::Conflict)
    );
    assert_eq!(
        dav.put(&p("/file/child"), b"x", &tokens),
        Err(DavError::Conflict)
    );
}

#[test]
fn put_rejects_collection_target() {
    let mut dav = MemoryDav::new();
    let tokens = tokens();
    dav.mkcol(&p("/dir"), &tokens).expect("mkcol");
    assert_eq!(
        dav.put(&p("/dir"), b"body", &tokens),
        Err(DavError::MethodNotAllowed)
    );
    assert_eq!(dav.get(&p("/dir")), Err(DavError::MethodNotAllowed));
}

#[test]
fn list_honours_depth() {
    let (dav, _) = setup();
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
    assert_eq!(dav.list(&p("/nope"), Depth::Zero), Err(DavError::NotFound));
}

#[test]
fn delete_collection_rules() {
    let (mut dav, tokens) = setup();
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
    assert!(!dav.exists(&p("/docs/a.txt")));
    assert!(!dav.exists(&p("/docs/sub")));
    assert_eq!(
        dav.delete(&p("/"), Depth::Infinity, &tokens),
        Err(DavError::Forbidden)
    );
}

#[test]
fn delete_empty_collection_allows_any_depth() {
    let mut dav = MemoryDav::new();
    let tokens = tokens();
    dav.mkcol(&p("/empty"), &tokens).expect("mkcol");
    dav.delete(&p("/empty"), Depth::Zero, &tokens)
        .expect("delete");
    assert!(!dav.exists(&p("/empty")));
}

#[test]
fn dead_properties_roundtrip() {
    let (mut dav, tokens) = setup();
    let name = PropertyName::new(Some("urn:test"), "color").expect("name");
    let value = PropValue::Text(String::from("blue"));

    dav.set_dead_property(&p("/docs"), name.clone(), value.clone(), &tokens)
        .expect("set");
    assert_eq!(
        dav.get_dead_property(&p("/docs"), &name),
        Ok(Some(value.clone()))
    );
    let all = dav.get_dead_properties(&p("/docs")).expect("get");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name(), &name);
    assert_eq!(all[0].value(), &value);

    dav.set_dead_property(&p("/docs"), name.clone(), PropValue::Empty, &tokens)
        .expect("set");
    assert_eq!(dav.get_dead_properties(&p("/docs")).expect("get").len(), 1);

    assert!(dav
        .remove_dead_property(&p("/docs"), &name, &tokens)
        .expect("remove"));
    assert!(!dav
        .remove_dead_property(&p("/docs"), &name, &tokens)
        .expect("remove"));
    assert_eq!(dav.get_dead_properties(&p("/docs")), Ok(Vec::new()));
    assert_eq!(
        dav.get_dead_property(&p("/nope"), &name),
        Err(DavError::NotFound)
    );
}

#[test]
fn live_properties_describe_resources() {
    let (dav, _) = setup();
    let file = dav.live_properties(&p("/docs/a.txt")).expect("live");
    let by_name = |local: &str| {
        let expected = PropertyName::dav(local).expect("name");
        file.iter()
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
    assert_eq!(by_name("resourcetype"), Some(PropValue::Empty));

    let collection = dav.live_properties(&p("/docs")).expect("live");
    let resourcetype = PropertyName::dav("resourcetype").expect("name");
    let value = collection
        .iter()
        .find(|property| property.name() == &resourcetype)
        .map(|property| property.value().clone());
    assert_eq!(value, Some(PropValue::Xml(String::from("<D:collection/>"))));
}

#[test]
fn proppatch_applies_atomically() {
    let (mut dav, tokens) = setup();
    let display = PropertyName::dav("displayname").expect("name");
    let patch = PropPatch {
        properties: vec![
            PropertyPatch {
                name: display.clone(),
                operation: PatchOp::Set {
                    value: String::from("Docs"),
                },
            },
            PropertyPatch {
                name: PropertyName::new(Some("urn:x"), "gone").expect("name"),
                operation: PatchOp::Remove,
            },
        ],
    };
    let statuses = dav
        .apply_proppatch(&p("/docs"), &patch, &tokens)
        .expect("patch");
    assert_eq!(statuses.len(), 2);
    assert!(statuses.iter().all(|(_, status)| *status == Status::ok()));
    assert_eq!(
        dav.get_dead_property(&p("/docs"), &display),
        Ok(Some(PropValue::Text(String::from("Docs"))))
    );

    let limited = DavLimits {
        max_property_bytes: 4,
        ..DavLimits::default()
    };
    let mut small = MemoryDav::with_limits(limited);
    small.mkcol(&p("/d"), &tokens).expect("mkcol");
    let patch = PropPatch {
        properties: vec![
            PropertyPatch {
                name: display.clone(),
                operation: PatchOp::Set {
                    value: String::from("ok"),
                },
            },
            PropertyPatch {
                name: PropertyName::new(Some("urn:x"), "big").expect("name"),
                operation: PatchOp::Set {
                    value: String::from("too-long"),
                },
            },
        ],
    };
    let statuses = small
        .apply_proppatch(&p("/d"), &patch, &tokens)
        .expect("patch");
    assert_eq!(statuses[0].1, Status::failed_dependency());
    assert_eq!(statuses[1].1, Status::insufficient_storage());
    assert_eq!(small.get_dead_properties(&p("/d")), Ok(Vec::new()));
}

#[test]
fn lock_blocks_untokened_writes() {
    let (mut dav, tokens) = setup();
    let lock = dav
        .lock(
            &p("/docs"),
            &LockRequest::exclusive(Depth::Infinity).with_owner("alice"),
        )
        .expect("lock");
    assert!(lock.token.starts_with("opaquelocktoken:"));
    assert_eq!(lock.scope, LockScope::Exclusive);
    assert_eq!(lock.owner.as_deref(), Some("alice"));
    assert_eq!(dav.lock_count(), 1);

    assert_eq!(
        dav.put(&p("/docs/a.txt"), b"changed", &tokens),
        Err(DavError::Locked)
    );
    assert_eq!(dav.mkcol(&p("/docs/new"), &tokens), Err(DavError::Locked));
    assert_eq!(
        dav.delete(&p("/docs/a.txt"), Depth::Zero, &tokens),
        Err(DavError::Locked)
    );
    assert_eq!(
        dav.check_lock(&p("/docs/a.txt"), &tokens),
        Err(DavError::Locked)
    );

    let with_token = LockTokens::new().with(format!("<{}>", lock.token));
    dav.put(&p("/docs/a.txt"), b"changed", &with_token)
        .expect("put");
    assert_eq!(dav.get(&p("/docs/a.txt")), Ok(b"changed".to_vec()));

    assert_eq!(dav.locks(&p("/docs/a.txt")).expect("locks").len(), 1);
    assert!(dav.locks(&p("/")).expect("locks").is_empty());
    let active = lock.to_active_lock().expect("active");
    assert_eq!(active.depth, Depth::Infinity);
    assert_eq!(active.lock_token, lock.token);
}

#[test]
fn lock_tokens_normalize_brackets() {
    let (mut dav, tokens) = setup();
    let lock = dav
        .lock(&p("/docs/a.txt"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    let bracket = format!("<{}>", lock.token);
    let padded = format!("  {bracket}  ");
    let with_token = LockTokens::new().with(padded);
    assert!(with_token.contains(&lock.token));
    dav.put(&p("/docs/a.txt"), b"x", &with_token).expect("put");
    assert_eq!(
        dav.put(&p("/docs/a.txt"), b"y", &tokens),
        Err(DavError::Locked)
    );
}

#[test]
fn shared_locks_coexist_exclusive_conflicts() {
    let (mut dav, _) = setup();
    let first = dav
        .lock(&p("/docs/a.txt"), &LockRequest::shared(Depth::Zero))
        .expect("shared");
    let second = dav
        .lock(&p("/docs/a.txt"), &LockRequest::shared(Depth::Zero))
        .expect("shared");
    assert_ne!(first.token, second.token);
    assert_eq!(
        dav.lock(&p("/docs/a.txt"), &LockRequest::exclusive(Depth::Zero)),
        Err(DavError::Locked)
    );
    assert_eq!(dav.lock_count(), 2);
    assert_eq!(
        dav.put(&p("/docs/a.txt"), b"x", &tokens()),
        Err(DavError::Locked)
    );
}

#[test]
fn overwrite_destination_requires_lock_token() {
    let (mut dav, tokens) = setup();
    dav.mkcol(&p("/target"), &tokens).expect("mkcol");
    dav.put(&p("/target/keep.txt"), b"keep", &tokens)
        .expect("put");
    let lock = dav
        .lock(
            &p("/target"),
            &LockRequest::exclusive(Depth::Infinity).with_timeout(60),
        )
        .expect("lock");
    assert_eq!(lock.timeout_value(), "Second-60");

    assert_eq!(
        dav.copy(&p("/docs"), &p("/target"), Depth::Infinity, true, &tokens),
        Err(DavError::Locked)
    );
    assert!(dav.exists(&p("/target/keep.txt")));

    let with_token = LockTokens::new().with(lock.token.clone());
    dav.copy(
        &p("/docs"),
        &p("/target"),
        Depth::Infinity,
        true,
        &with_token,
    )
    .expect("copy");
    assert!(!dav.exists(&p("/target/keep.txt")));
    assert!(dav.exists(&p("/target/a.txt")));
    assert_eq!(dav.lock_count(), 0);

    dav.mkcol(&p("/src"), &tokens).expect("mkcol");
    dav.put(&p("/src/file"), b"file", &tokens).expect("put");
    let destination = dav
        .lock(&p("/target"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    assert_eq!(
        dav.move_resource(&p("/src"), &p("/target"), Depth::Infinity, true, &tokens),
        Err(DavError::Locked)
    );
    let with_token = LockTokens::new().with(destination.token);
    dav.move_resource(
        &p("/src"),
        &p("/target"),
        Depth::Infinity,
        true,
        &with_token,
    )
    .expect("move");
    assert_eq!(dav.get(&p("/target/file")), Ok(b"file".to_vec()));
}

#[test]
fn locks_conflict_across_depth() {
    let (mut dav, _) = setup();
    dav.lock(&p("/docs"), &LockRequest::exclusive(Depth::Infinity))
        .expect("lock");
    assert_eq!(
        dav.lock(&p("/docs/sub"), &LockRequest::exclusive(Depth::Zero)),
        Err(DavError::Locked)
    );
    assert_eq!(
        dav.lock(&p("/docs/sub"), &LockRequest::shared(Depth::Zero)),
        Err(DavError::Locked)
    );

    let mut other = MemoryDav::new();
    other.mkcol(&p("/a"), &tokens()).expect("mkcol");
    other.mkcol(&p("/a/b"), &tokens()).expect("mkcol");
    other
        .lock(&p("/a/b"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    assert_eq!(
        other.lock(&p("/a"), &LockRequest::exclusive(Depth::Infinity)),
        Err(DavError::Locked)
    );
    assert_eq!(
        other.lock(&p("/a"), &LockRequest::shared(Depth::Infinity)),
        Err(DavError::Locked)
    );
}

#[test]
fn refresh_and_unlock() {
    let (mut dav, _) = setup();
    let lock = dav
        .lock(
            &p("/docs"),
            &LockRequest::exclusive(Depth::Infinity).with_timeout(100),
        )
        .expect("lock");
    assert_eq!(lock.timeout, Some(100));
    let refreshed = dav
        .refresh_lock(&p("/docs"), &lock.token, Some(200))
        .expect("refresh");
    assert_eq!(refreshed.timeout, Some(200));
    assert!(refreshed.refreshed > lock.refreshed);
    assert_eq!(
        dav.refresh_lock(&p("/docs"), &lock.token, Some(0)),
        Err(DavError::InvalidTimeout)
    );
    assert_eq!(
        dav.refresh_lock(&p("/docs/sub"), &lock.token, None),
        Err(DavError::Conflict)
    );
    assert_eq!(
        dav.refresh_lock(&p("/docs"), "opaquelocktoken:missing", None),
        Err(DavError::Conflict)
    );

    assert_eq!(
        dav.unlock(&p("/docs/sub"), &lock.token),
        Err(DavError::Conflict)
    );
    assert_eq!(dav.unlock(&p("/docs"), ""), Err(DavError::InvalidLockToken));
    dav.unlock(&p("/docs"), &lock.token).expect("unlock");
    assert_eq!(dav.lock_count(), 0);
    assert_eq!(
        dav.unlock(&p("/docs"), &lock.token),
        Err(DavError::Conflict)
    );
    dav.put(&p("/docs/a.txt"), b"free", &tokens()).expect("put");
}

#[test]
fn lock_requires_existing_resource_and_valid_depth() {
    let (mut dav, _) = setup();
    assert_eq!(
        dav.lock(&p("/nope"), &LockRequest::exclusive(Depth::Zero)),
        Err(DavError::NotFound)
    );
    assert_eq!(
        dav.lock(&p("/docs"), &LockRequest::exclusive(Depth::One)),
        Err(DavError::InvalidDepth)
    );
    assert_eq!(
        dav.lock(
            &p("/docs"),
            &LockRequest::exclusive(Depth::Zero).with_timeout(0)
        ),
        Err(DavError::InvalidTimeout)
    );
}

#[test]
fn copy_depth_and_overwrite() {
    let (mut dav, tokens) = setup();
    let outcome = dav
        .copy(&p("/docs"), &p("/copy"), Depth::Infinity, false, &tokens)
        .expect("copy");
    assert_eq!(
        outcome,
        CopyOutcome {
            overwritten: false,
            resources: 4
        }
    );
    assert_eq!(dav.get(&p("/copy/sub/b.txt")), Ok(b"world".to_vec()));
    assert_eq!(dav.stat(&p("/copy/a.txt")).expect("stat").content_length, 5);

    let zero = dav
        .copy(&p("/docs"), &p("/shallow"), Depth::Zero, false, &tokens)
        .expect("copy");
    assert_eq!(zero.resources, 1);
    let listed = dav.list(&p("/shallow"), Depth::Infinity).expect("list");
    assert_eq!(listed.len(), 1);
    assert!(listed[0].is_collection);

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
        dav.copy(&p("/"), &p("/root-copy"), Depth::Infinity, false, &tokens),
        Err(DavError::Forbidden)
    );
    assert_eq!(
        dav.copy(&p("/docs"), &p("/x"), Depth::One, false, &tokens),
        Err(DavError::InvalidDepth)
    );
}

#[test]
fn move_subtree_and_overwrite() {
    let (mut dav, tokens) = setup();
    let outcome = dav
        .move_resource(&p("/docs"), &p("/moved"), Depth::Infinity, false, &tokens)
        .expect("move");
    assert_eq!(outcome.resources, 4);
    assert!(!dav.exists(&p("/docs")));
    assert_eq!(dav.get(&p("/moved/sub/b.txt")), Ok(b"world".to_vec()));
    assert_eq!(dav.lock_count(), 0);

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
}

#[test]
fn move_depth_and_cycles() {
    let (mut dav, tokens) = setup();
    assert_eq!(
        dav.move_resource(&p("/docs"), &p("/moved"), Depth::Zero, false, &tokens),
        Err(DavError::InvalidDepth)
    );
    assert_eq!(
        dav.move_resource(
            &p("/docs"),
            &p("/docs/child"),
            Depth::Infinity,
            false,
            &tokens
        ),
        Err(DavError::Conflict)
    );
    assert_eq!(
        dav.move_resource(&p("/docs/sub"), &p("/docs"), Depth::Infinity, true, &tokens),
        Err(DavError::Conflict)
    );
    dav.put(&p("/single.txt"), b"one", &tokens).expect("put");
    dav.move_resource(
        &p("/single.txt"),
        &p("/renamed.txt"),
        Depth::Zero,
        false,
        &tokens,
    )
    .expect("move");
    assert_eq!(dav.get(&p("/renamed.txt")), Ok(b"one".to_vec()));
}

#[test]
fn copy_and_move_carry_properties_but_not_locks() {
    let (mut dav, tokens) = setup();
    let name = PropertyName::new(Some("urn:test"), "color").expect("name");
    let value = PropValue::Text(String::from("red"));
    dav.set_dead_property(&p("/docs/a.txt"), name.clone(), value.clone(), &tokens)
        .expect("set");
    let lock = dav
        .lock(&p("/docs/a.txt"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    let with_token = LockTokens::new().with(lock.token.clone());

    dav.copy(
        &p("/docs/a.txt"),
        &p("/copied.txt"),
        Depth::Zero,
        false,
        &tokens,
    )
    .expect("copy");
    assert_eq!(
        dav.get_dead_property(&p("/copied.txt"), &name),
        Ok(Some(value.clone()))
    );
    assert!(dav.locks(&p("/copied.txt")).expect("locks").is_empty());

    dav.move_resource(
        &p("/docs/a.txt"),
        &p("/moved.txt"),
        Depth::Zero,
        false,
        &with_token,
    )
    .expect("move");
    assert_eq!(
        dav.get_dead_property(&p("/moved.txt"), &name),
        Ok(Some(value))
    );
    assert!(dav.locks(&p("/moved.txt")).expect("locks").is_empty());
    assert_eq!(dav.lock_count(), 0);
}

#[test]
fn path_normalization() {
    assert_eq!(p("/"), DavPath::root());
    assert_eq!(p("/a/b"), DavPath::parse("/a/b").expect("path"));
    for invalid in [
        "",
        "a",
        "a/b",
        "//a",
        "/a/",
        "/a//b",
        "/a/../b",
        "/..",
        "/.",
        "/a/./b",
        "/a\\b",
        "/a\nb",
        "/a/%2e%2e/b",
        "/%2F",
        "/%00",
    ] {
        assert_eq!(
            DavPath::parse(invalid),
            Err(DavError::InvalidPath),
            "{invalid:?}"
        );
    }
    for valid in ["/a b", "/a/%41", "/a.b", "/..a", "/a..", "/жизнь/日"] {
        assert!(DavPath::parse(valid).is_ok(), "{valid:?}");
    }

    let path = p("/a/b/c");
    assert_eq!(path.parent(), Some(p("/a/b")));
    assert_eq!(path.name(), Some("c"));
    assert_eq!(path.depth(), 3);
    assert_eq!(path.segments().collect::<Vec<_>>(), ["a", "b", "c"]);
    assert!(p("/a").is_ancestor_of(&path));
    assert!(p("/").is_ancestor_of(&path));
    assert!(!path.is_ancestor_of(&path));
    assert!(path.is_descendant_of(&p("/a")));
    assert_eq!(p("/a").join("d").expect("join"), p("/a/d"));
    assert_eq!(DavPath::root().join("d").expect("join"), p("/d"));
    assert!(p("/a").join("..").is_err());
    assert!(p("/a").join("x/y").is_err());
    assert_eq!(DavPath::root().parent(), None);
    assert_eq!(DavPath::root().name(), None);
    assert_eq!(path.to_string(), "/a/b/c");
}

#[test]
fn path_traversal_rejected_by_backend() {
    let mut dav = MemoryDav::new();
    let tokens = tokens();
    for attempt in [
        "/../escape",
        "/docs/../../etc/passwd",
        "//etc/passwd",
        "/%2e%2e/escape",
        "/docs/%2E%2E/escape",
        "\\..\\escape",
    ] {
        assert_eq!(
            DavPath::parse(attempt),
            Err(DavError::InvalidPath),
            "{attempt:?}"
        );
    }
    dav.put(&p("/safe"), b"x", &tokens).expect("put");
    assert_eq!(dav.resource_count(), 2);
    assert!(!dav.exists(&p("/etc")));
    assert!(!dav.exists(&p("/escape")));
}

#[test]
fn limits_reject_oversized_resources() {
    let limits = DavLimits {
        max_resource_bytes: 4,
        ..DavLimits::default()
    };
    let mut dav = MemoryDav::with_limits(limits);
    let tokens = tokens();
    assert_eq!(
        dav.put(&p("/big"), b"12345", &tokens),
        Err(DavError::ResourceTooLarge)
    );
    dav.put(&p("/ok"), b"1234", &tokens).expect("put");
    assert_eq!(dav.total_bytes(), 4);
}

#[test]
fn limits_reject_excess_resources() {
    let limits = DavLimits {
        max_resources: 3,
        ..DavLimits::default()
    };
    let mut dav = MemoryDav::with_limits(limits);
    let tokens = tokens();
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
fn limits_reject_total_storage_overflow() {
    let limits = DavLimits {
        max_resource_bytes: 100,
        max_total_bytes: 6,
        ..DavLimits::default()
    };
    let mut dav = MemoryDav::with_limits(limits);
    let tokens = tokens();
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
    assert_eq!(dav.total_bytes(), 6);
}

#[test]
fn limits_dead_properties_and_locks() {
    let limits = DavLimits {
        max_dead_properties: 1,
        max_locks: 1,
        ..DavLimits::default()
    };
    let mut dav = MemoryDav::with_limits(limits);
    let tokens = tokens();
    dav.mkcol(&p("/d"), &tokens).expect("mkcol");
    dav.put(&p("/d/x"), b"x", &tokens).expect("put");
    dav.put(&p("/d/y"), b"y", &tokens).expect("put");

    let first = PropertyName::new(Some("urn:x"), "first").expect("name");
    let second = PropertyName::new(Some("urn:x"), "second").expect("name");
    dav.set_dead_property(&p("/d"), first.clone(), PropValue::Empty, &tokens)
        .expect("set");
    assert_eq!(
        dav.set_dead_property(&p("/d"), second.clone(), PropValue::Empty, &tokens),
        Err(DavError::TooManyDeadProperties)
    );
    dav.set_dead_property(&p("/d"), first, PropValue::Empty, &tokens)
        .expect("overwrite");

    dav.lock(&p("/d/x"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    assert_eq!(
        dav.lock(&p("/d/y"), &LockRequest::exclusive(Depth::Zero)),
        Err(DavError::TooManyLocks)
    );
}

#[test]
fn limits_path_and_property_size() {
    let limits = DavLimits {
        max_path_bytes: 8,
        max_property_bytes: 3,
        ..DavLimits::default()
    };
    let mut dav = MemoryDav::with_limits(limits);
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
    let name = PropertyName::new(Some("urn:x"), "p").expect("name");
    assert_eq!(
        dav.set_dead_property(
            &p("/a"),
            name.clone(),
            PropValue::Text(String::from("toolong")),
            &tokens
        ),
        Err(DavError::ValueTooLarge)
    );
    dav.set_dead_property(&p("/a"), name, PropValue::Text(String::from("ok")), &tokens)
        .expect("set");
}

#[test]
fn etags_and_tokens_are_deterministic() {
    let mut first = MemoryDav::with_seed(7);
    let mut second = MemoryDav::with_seed(7);
    let tokens = tokens();
    let a = first.put(&p("/x"), b"body", &tokens).expect("put");
    let b = second.put(&p("/x"), b"body", &tokens).expect("put");
    assert_eq!(a.stat.etag, b.stat.etag);
    assert_eq!(a.stat.last_modified, b.stat.last_modified);

    let lock_a = first
        .lock(&p("/x"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    let lock_b = second
        .lock(&p("/x"), &LockRequest::exclusive(Depth::Zero))
        .expect("lock");
    assert_eq!(lock_a.token, lock_b.token);

    let mut other = MemoryDav::with_seed(8);
    let c = other.put(&p("/x"), b"body", &tokens).expect("put");
    assert_ne!(a.stat.etag, c.stat.etag);
}

#[test]
fn error_status_mapping() {
    assert_eq!(DavError::NotFound.status_code(), Some(404));
    assert_eq!(DavError::Forbidden.status_code(), Some(403));
    assert_eq!(DavError::Conflict.status_code(), Some(409));
    assert_eq!(DavError::PreconditionFailed.status_code(), Some(412));
    assert_eq!(DavError::Locked.status_code(), Some(423));
    assert_eq!(DavError::FailedDependency.status_code(), Some(424));
    assert_eq!(DavError::PathTooLong.status_code(), Some(414));
    assert_eq!(DavError::TooManyResources.status_code(), Some(507));
    assert_eq!(DavError::MalformedXml.status_code(), None);
    assert_eq!(DavError::Locked.status(), Some(Status::locked()));
    assert_eq!(
        DavError::FailedDependency.status(),
        Some(Status::failed_dependency())
    );
    assert_eq!(Status::from_code(207), Some(Status::multi_status()));
    assert_eq!(Status::from_code(999), None);
    assert_eq!(Status::method_not_allowed().code(), 405);
    assert_eq!(Status::insufficient_storage().code(), 507);
}

#[test]
fn backend_is_object_safe() {
    let mut dav = MemoryDav::new();
    let backend: &mut dyn DavBackend = &mut dav;
    backend.mkcol(&p("/dyn"), &tokens()).expect("mkcol");
    backend
        .put(&p("/dyn/file"), b"data", &tokens())
        .expect("put");
    assert!(backend.exists(&p("/dyn/file")));
    assert_eq!(backend.get(&p("/dyn/file")), Ok(b"data".to_vec()));
    assert_eq!(backend.list(&p("/dyn"), Depth::One).expect("list").len(), 2);
}

#[test]
fn lock_tokens_collect_and_deduplicate() {
    let tokens: LockTokens = [
        String::from("opaquelocktoken:a"),
        String::from("<opaquelocktoken:a>"),
        String::from("opaquelocktoken:b"),
        String::new(),
    ]
    .into_iter()
    .collect();
    assert_eq!(tokens.len(), 2);
    assert!(tokens.contains("<opaquelocktoken:a>"));
    assert!(!tokens.is_empty());
    assert_eq!(tokens.as_slice().len(), 2);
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
    let mut dav = MemoryDav::new();
    let tokens = LockTokens::new();

    for index in 0..300 {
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
        assert_eq!(parsed.as_str(), path);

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
            }
            Err(DavError::Conflict) | Err(DavError::MethodNotAllowed) => {}
            Err(other) => panic!("unexpected put error {other:?} for {path:?}"),
        }
    }

    assert!(dav.resource_count() > 1);
}
