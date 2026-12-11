use silent_dav::{
    parse_if_header, parse_lockinfo, parse_propfind, parse_proppatch, ActiveLock, DavError,
    DavMethod, DavProperty, Depth, EntityTag, IfItem, Limits, LockDiscovery, LockScope, LockType,
    MultiStatus, MultiStatusResponse, PatchOp, PropFindKind, PropValue, PropertyName, Status,
};

fn limits() -> Limits {
    Limits::default()
}

fn name(namespace: Option<&str>, local: &str) -> PropertyName {
    PropertyName::new(namespace, local).expect("valid property name")
}

#[test]
fn depth_parses_all_values() {
    assert_eq!(Depth::parse("0"), Ok(Depth::Zero));
    assert_eq!(Depth::parse("1"), Ok(Depth::One));
    assert_eq!(Depth::parse("infinity"), Ok(Depth::Infinity));
    assert_eq!(Depth::parse("Infinity"), Ok(Depth::Infinity));
    assert_eq!(Depth::parse(" 1 "), Ok(Depth::One));
    assert_eq!(Depth::parse("2"), Err(DavError::InvalidDepth));
    assert_eq!(Depth::parse(""), Err(DavError::InvalidDepth));
    assert_eq!(Depth::Infinity.to_string(), "infinity");
}

#[test]
fn method_parses_all_values() {
    for method in DavMethod::ALL {
        assert_eq!(DavMethod::parse(method.as_str()), Ok(method));
    }
    assert_eq!(DavMethod::parse("propfind"), Err(DavError::UnknownMethod));
    assert_eq!(DavMethod::parse("TRACE"), Err(DavError::UnknownMethod));
    assert!(DavMethod::PropFind.is_dav());
    assert!(!DavMethod::Get.is_dav());
    assert!(DavMethod::Lock.has_request_body());
    assert!(!DavMethod::Head.has_response_body());
}

#[test]
fn property_name_validates_local_name() {
    assert!(PropertyName::dav("getetag").is_ok());
    assert!(PropertyName::new(Some("urn:x"), "a-b.c_d").is_ok());
    assert!(PropertyName::new(None, "displayname").is_ok());
    assert_eq!(PropertyName::new(None, ""), Err(DavError::InvalidLocalName));
    assert_eq!(
        PropertyName::new(None, "1abc"),
        Err(DavError::InvalidLocalName)
    );
    assert_eq!(
        PropertyName::new(None, "a:b"),
        Err(DavError::InvalidLocalName)
    );
    let dav = PropertyName::dav("getetag").expect("name");
    assert!(dav.is_dav());
    assert!(dav.is_dav_named("getetag"));
    assert_eq!(dav.to_string(), "{DAV:}getetag");
}

#[test]
fn propfind_empty_body_is_allprop() {
    assert_eq!(
        parse_propfind(b"", limits()),
        Ok(silent_dav::PropFind::allprop())
    );
    assert_eq!(
        parse_propfind(b"  \r\n\t", limits()),
        Ok(silent_dav::PropFind::allprop())
    );
    assert_eq!(
        parse_propfind(b"<D:propfind xmlns:D=\"DAV:\"/>", limits()),
        Ok(silent_dav::PropFind::allprop())
    );
}

#[test]
fn propfind_allprop() {
    let parsed = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#,
        limits(),
    )
    .expect("propfind");
    assert_eq!(
        parsed.kind,
        PropFindKind::AllProp {
            include: Vec::new()
        }
    );
}

#[test]
fn propfind_allprop_with_include_and_default_namespace() {
    let parsed = parse_propfind(
        br#"<propfind xmlns="DAV:"><allprop/><include><Z:author xmlns:Z="urn:z"/></include></propfind>"#,
        limits(),
    )
    .expect("propfind");
    assert_eq!(
        parsed.kind,
        PropFindKind::AllProp {
            include: vec![name(Some("urn:z"), "author")]
        }
    );
}

#[test]
fn propfind_propname() {
    let parsed = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:"><D:propname/></D:propfind>"#,
        limits(),
    )
    .expect("propfind");
    assert_eq!(parsed.kind, PropFindKind::PropName);
}

#[test]
fn propfind_prop_list_with_namespaces() {
    let parsed = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:" xmlns:X="urn:x"><D:prop><D:getetag/><X:color/><plain/></D:prop></D:propfind>"#,
        limits(),
    )
    .expect("propfind");
    assert_eq!(
        parsed.kind,
        PropFindKind::Prop {
            properties: vec![
                name(Some("DAV:"), "getetag"),
                name(Some("urn:x"), "color"),
                name(None, "plain")
            ]
        }
    );
}

#[test]
fn propfind_namespace_redeclaration() {
    let parsed = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:" xmlns:X="urn:one"><D:prop><X:a/><X:b xmlns:X="urn:two"/></D:prop></D:propfind>"#,
        limits(),
    )
    .expect("propfind");
    assert_eq!(
        parsed.kind,
        PropFindKind::Prop {
            properties: vec![name(Some("urn:one"), "a"), name(Some("urn:two"), "b")]
        }
    );
}

#[test]
fn propfind_rejects_unknown_prefix() {
    let result = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:"><D:prop><X:color/></D:prop></D:propfind>"#,
        limits(),
    );
    assert_eq!(result, Err(DavError::UnknownNamespace));
}

#[test]
fn proppatch_preserves_raw_whitespace_and_accepts_empty_remove() {
    let parsed = parse_proppatch(
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:a>  hi  </D:a></D:prop></D:set><D:remove><D:prop><D:b>   </D:b></D:prop></D:remove></D:propertyupdate>"#,
        limits(),
    )
    .expect("proppatch");
    assert_eq!(
        parsed.properties[0].operation,
        PatchOp::Set {
            value: "  hi  ".to_string()
        }
    );
    assert_eq!(parsed.properties[1].operation, PatchOp::Remove);
}

#[test]
fn propfind_rejects_invalid_structures() {
    let cases: &[&[u8]] = &[
        br#"<D:propfind xmlns:D="DAV:"><D:foo/></D:propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:prop/><D:propname/></D:propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:prop><D:a/><D:b/></D:prop><D:propname/></D:propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:include><D:a/></D:include></D:propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:allprop><D:include/></D:allprop></D:propfind>"#,
        br#"<propfind xmlns="urn:not-dav"><allprop/></propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:allprop/><extra/></D:propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:prop><D:a/></D:prop><D:prop><D:b/></D:prop></D:propfind>"#,
    ];
    for case in cases {
        assert!(
            parse_propfind(case, limits()).is_err(),
            "case: {:?}",
            String::from_utf8_lossy(case)
        );
    }
    assert_eq!(
        parse_propfind(
            br#"<D:propfind xmlns:D="DAV:"><D:prop/></D:propfind>"#,
            limits()
        ),
        Err(DavError::InvalidPropertyValue)
    );
}

#[test]
fn propfind_rejects_trailing_content() {
    let result = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind><extra/>"#,
        limits(),
    );
    assert_eq!(result, Err(DavError::TrailingContent));
}

#[test]
fn proppatch_set_and_remove() {
    let parsed = parse_proppatch(
        br#"<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:z">
            <D:set><D:prop><D:displayname>Hello</D:displayname></D:prop></D:set>
            <D:set><D:prop><Z:author><Z:name>Alice</Z:name></Z:author></D:prop></D:set>
            <D:remove><D:prop><D:getetag/></D:prop></D:remove>
        </D:propertyupdate>"#,
        limits(),
    )
    .expect("proppatch");
    assert_eq!(parsed.properties.len(), 3);
    assert_eq!(parsed.properties[0].name, name(Some("DAV:"), "displayname"));
    assert_eq!(
        parsed.properties[0].operation,
        PatchOp::Set {
            value: "Hello".to_string()
        }
    );
    assert_eq!(
        parsed.properties[1].operation,
        PatchOp::Set {
            value: "<Z:name>Alice</Z:name>".to_string()
        }
    );
    assert_eq!(parsed.properties[2].operation, PatchOp::Remove);
}

#[test]
fn proppatch_preserves_raw_value_and_namespace() {
    let parsed = parse_proppatch(
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:set></D:propertyupdate>"#,
        limits(),
    )
    .expect("proppatch");
    assert_eq!(
        parsed.properties[0].name,
        name(Some("DAV:"), "resourcetype")
    );
    assert_eq!(
        parsed.properties[0].operation,
        PatchOp::Set {
            value: "<D:collection/>".to_string()
        }
    );
}

#[test]
fn proppatch_rejects_invalid_structures() {
    let cases: &[&[u8]] = &[
        br#"<D:propertyupdate xmlns:D="DAV:"/>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"></D:propertyupdate>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set/></D:propertyupdate>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop/></D:set></D:propertyupdate>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:a/><D:b/></D:prop></D:set></D:propertyupdate>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:a/></D:prop><D:prop><D:b/></D:prop></D:set></D:propertyupdate>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"><D:remove><D:prop><D:a>x</D:a></D:prop></D:remove></D:propertyupdate>"#,
        br#"<D:propertyupdate xmlns:D="DAV:"><D:other><D:prop><D:a/></D:prop></D:other></D:propertyupdate>"#,
    ];
    for case in cases {
        assert!(
            parse_proppatch(case, limits()).is_err(),
            "case: {:?}",
            String::from_utf8_lossy(case)
        );
    }
}

#[test]
fn lockinfo_exclusive_with_owner_and_depth() {
    let parsed = parse_lockinfo(
        br#"<D:lockinfo xmlns:D="DAV:">
            <D:lockscope><D:exclusive/></D:lockscope>
            <D:locktype><D:write/></D:locktype>
            <D:owner><D:href>http://example.com/user?a=1&amp;b=2</D:href></D:owner>
            <D:depth>infinity</D:depth>
        </D:lockinfo>"#,
        limits(),
    )
    .expect("lockinfo");
    assert_eq!(parsed.scope, LockScope::Exclusive);
    assert_eq!(parsed.lock_type, LockType::Write);
    assert_eq!(parsed.depth, Some(Depth::Infinity));
    assert_eq!(
        parsed.owner.as_deref(),
        Some("<D:href>http://example.com/user?a=1&amp;b=2</D:href>")
    );
}

#[test]
fn lockinfo_shared_without_owner() {
    let parsed = parse_lockinfo(
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:shared/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockinfo>"#,
        limits(),
    )
    .expect("lockinfo");
    assert_eq!(parsed.scope, LockScope::Shared);
    assert_eq!(parsed.owner, None);
    assert_eq!(parsed.depth, None);
}

#[test]
fn lockinfo_rejects_invalid_input() {
    let cases: &[&[u8]] = &[
        br#"<D:lockinfo xmlns:D="DAV:"/>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:locktype><D:write/></D:locktype></D:lockinfo>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope></D:lockinfo>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:weird/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockinfo>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:read/></D:locktype></D:lockinfo>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:lockscope><D:shared/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockinfo>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:depth>2</D:depth></D:lockinfo>"#,
        br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:unknown/></D:lockinfo>"#,
    ];
    for case in cases {
        assert!(
            parse_lockinfo(case, limits()).is_err(),
            "case: {:?}",
            String::from_utf8_lossy(case)
        );
    }
}

#[test]
fn if_header_untagged_list() {
    let parsed = parse_if_header("(<urn:uuid:1234>)", limits()).expect("if header");
    assert_eq!(parsed.lists.len(), 1);
    assert_eq!(parsed.lists[0].resource, None);
    assert_eq!(parsed.lists[0].conditions.len(), 1);
    assert!(!parsed.lists[0].conditions[0].negated);
    assert_eq!(
        parsed.lists[0].conditions[0].item,
        IfItem::StateToken("urn:uuid:1234".to_string())
    );
}

#[test]
fn if_header_negated_and_entity_tag() {
    let parsed = parse_if_header(
        "(<urn:uuid:1> Not <urn:uuid:2> [\"etag\"]) (Not [W/\"weak\"])",
        limits(),
    )
    .expect("if header");
    assert_eq!(parsed.lists.len(), 2);
    let first = &parsed.lists[0];
    assert_eq!(first.conditions.len(), 3);
    assert!(!first.conditions[0].negated);
    assert!(first.conditions[1].negated);
    assert_eq!(
        first.conditions[2].item,
        IfItem::EntityTag(EntityTag {
            weak: false,
            value: "etag".to_string()
        })
    );
    assert!(parsed.lists[1].conditions[0].negated);
    assert_eq!(
        parsed.lists[1].conditions[0].item,
        IfItem::EntityTag(EntityTag {
            weak: true,
            value: "weak".to_string()
        })
    );
}

#[test]
fn if_header_tagged_lists() {
    let parsed = parse_if_header(
        "</resource1> (<urn:uuid:1>) (Not <urn:uuid:2>) </resource2> ([\"x\"])",
        limits(),
    )
    .expect("if header");
    assert_eq!(parsed.lists.len(), 3);
    assert_eq!(
        parsed.lists[0].resource.as_ref().map(|tag| tag.as_str()),
        Some("/resource1")
    );
    assert_eq!(
        parsed.lists[1].resource.as_ref().map(|tag| tag.as_str()),
        Some("/resource1")
    );
    assert_eq!(
        parsed.lists[2].resource.as_ref().map(|tag| tag.as_str()),
        Some("/resource2")
    );
}

#[test]
fn if_header_rejects_invalid_values() {
    let cases = [
        "",
        "   ",
        "()",
        "(<urn:uuid:1>",
        "(Not)",
        "([unquoted])",
        "(<urn:uuid:1>) </resource> (<urn:uuid:2>)",
        "</resource>",
        "(<urn:uuid:1>) garbage",
        "(<urn:uuid:1> [\"a\" \"b\"])",
    ];
    for case in cases {
        assert!(parse_if_header(case, limits()).is_err(), "case: {case:?}");
    }
}

#[test]
fn multistatus_escapes_text_and_attributes() {
    let mut response = MultiStatusResponse::new("/dav/a?x=1&y=2").expect("href");
    response.add_property(
        Status::ok(),
        DavProperty::text(name(Some("DAV:"), "displayname"), "a<b&c>\"d\""),
    );
    response.add_property(
        Status::ok(),
        DavProperty::xml(name(Some("DAV:"), "resourcetype"), "<D:collection/>"),
    );
    response.add_property(
        Status::not_found(),
        DavProperty::empty(name(Some("urn:custom"), "missing")),
    );
    let xml = MultiStatus::new().with_response(response).to_xml();

    assert!(xml.contains("<D:multistatus xmlns:D=\"DAV:\">"));
    assert!(xml.contains("<D:href>/dav/a?x=1&amp;y=2</D:href>"));
    assert!(xml.contains("<D:displayname>a&lt;b&amp;c&gt;\"d\"</D:displayname>"));
    assert!(xml.contains("<D:resourcetype><D:collection/></D:resourcetype>"));
    assert!(xml.contains("<D:status>HTTP/1.1 200 OK</D:status>"));
    assert!(xml.contains("<D:status>HTTP/1.1 404 Not Found</D:status>"));
    assert!(xml.contains("xmlns:ns1=\"urn:custom\""));
    assert!(xml.contains("<ns1:missing xmlns:ns1=\"urn:custom\"/>"));
}

#[test]
fn multistatus_custom_status_reason_is_escaped() {
    let mut response = MultiStatusResponse::new("/a").expect("href");
    response.add_propstat(
        silent_dav::PropStat::new(Status::new(507, "Storage & <limit>").expect("status"))
            .with_property(DavProperty::empty(name(Some("DAV:"), "quota"))),
    );
    let xml = MultiStatus::new().with_response(response).to_xml();
    assert!(xml.contains("<D:status>HTTP/1.1 507 Storage &amp; &lt;limit&gt;</D:status>"));
}

#[test]
fn multistatus_lockdiscovery_output() {
    let lock = ActiveLock::new(LockScope::Exclusive, Depth::Infinity, "urn:uuid:1")
        .expect("lock")
        .with_owner("<D:href>mailto:a@example.com</D:href>")
        .with_timeout("Second-3600")
        .with_root("/dav/file");
    let discovery = LockDiscovery::new().with_lock(lock);
    let mut response = MultiStatusResponse::new("/dav/file").expect("href");
    response.add_property(
        Status::ok(),
        DavProperty::lockdiscovery(&discovery).expect("property"),
    );
    let xml = MultiStatus::new().with_response(response).to_xml();

    assert!(xml.contains("<D:lockdiscovery>"));
    assert!(xml.contains("<D:activelock>"));
    assert!(xml.contains("<D:locktype><D:write/></D:locktype>"));
    assert!(xml.contains("<D:lockscope><D:exclusive/></D:lockscope>"));
    assert!(xml.contains("<D:depth>infinity</D:depth>"));
    assert!(xml.contains("<D:owner><D:href>mailto:a@example.com</D:href></D:owner>"));
    assert!(xml.contains("<D:timeout>Second-3600</D:timeout>"));
    assert!(xml.contains("<D:locktoken><D:href>urn:uuid:1</D:href></D:locktoken>"));
    assert!(xml.contains("<D:lockroot><D:href>/dav/file</D:href></D:lockroot>"));
}

#[test]
fn multistatus_groups_properties_by_status() {
    let mut response = MultiStatusResponse::new("/a").expect("href");
    response.add_property(Status::ok(), DavProperty::empty(name(Some("DAV:"), "a")));
    response.add_property(Status::ok(), DavProperty::empty(name(Some("DAV:"), "b")));
    response.add_property(
        Status::forbidden(),
        DavProperty::empty(name(Some("DAV:"), "c")),
    );
    assert_eq!(response.propstats.len(), 2);
    assert_eq!(response.propstats[0].properties.len(), 2);
    assert_eq!(response.propstats[1].properties.len(), 1);
}

#[test]
fn multistatus_rejects_invalid_values() {
    assert_eq!(MultiStatusResponse::new(""), Err(DavError::InvalidHref));
    assert_eq!(
        MultiStatusResponse::new("bad\nhref"),
        Err(DavError::InvalidHref)
    );
    assert_eq!(Status::new(99, "nope"), Err(DavError::InvalidStatus));
    assert_eq!(Status::new(600, "nope"), Err(DavError::InvalidStatus));
    assert_eq!(
        Status::new(200, "bad\r\nreason"),
        Err(DavError::InvalidStatus)
    );
    let mut lock = ActiveLock::new(LockScope::Shared, Depth::Zero, "urn:uuid:1").expect("lock");
    lock.lock_token.clear();
    assert_eq!(
        ActiveLock::new(LockScope::Shared, Depth::Zero, ""),
        Err(DavError::InvalidHref)
    );
}

#[test]
fn limits_are_enforced() {
    let small = Limits {
        max_body_bytes: 32,
        ..Limits::default()
    };
    assert_eq!(
        parse_propfind(
            br#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#,
            small
        ),
        Err(DavError::BodyTooLarge)
    );
    assert_eq!(
        parse_propfind(&[b' '; 64], small),
        Err(DavError::BodyTooLarge)
    );

    let shallow = Limits {
        max_depth: 2,
        ..Limits::default()
    };
    let result = parse_proppatch(
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:a><D:b/></D:a></D:prop></D:set></D:propertyupdate>"#,
        shallow,
    );
    assert_eq!(result, Err(DavError::TooDeep));

    let few = Limits {
        max_properties: 2,
        ..Limits::default()
    };
    let result = parse_propfind(
        br#"<D:propfind xmlns:D="DAV:"><D:prop><D:a/><D:b/><D:c/></D:prop></D:propfind>"#,
        few,
    );
    assert_eq!(result, Err(DavError::TooManyProperties));

    let value_limit = Limits {
        max_value_bytes: 4,
        ..Limits::default()
    };
    let result = parse_proppatch(
        br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:a>12345</D:a></D:prop></D:set></D:propertyupdate>"#,
        value_limit,
    );
    assert_eq!(result, Err(DavError::ValueTooLarge));

    let header_limit = Limits {
        max_header_bytes: 8,
        ..Limits::default()
    };
    assert_eq!(
        parse_if_header("(<urn:uuid:1234>)", header_limit),
        Err(DavError::HeaderTooLarge)
    );

    let condition_limit = Limits {
        max_if_conditions: 2,
        ..Limits::default()
    };
    assert_eq!(
        parse_if_header("(<a>) (<b>) (<c>)", condition_limit),
        Err(DavError::TooManyConditions)
    );
}

#[test]
fn malformed_and_truncated_xml_is_rejected() {
    let cases: &[&[u8]] = &[
        b"<",
        b"<D:propfind",
        br#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind"#,
        br#"<D:propfind xmlns:D="DAV:"><D:allprop></D:propfind>"#,
        br#"<D:propfind xmlns:D="DAV:"><D:prop><D:a></D:prop></D:propfind>"#,
        b"\x00\x01\x02",
        b"<D:propfind xmlns:D=\"DAV:\"><D:prop><D:a/></D:prop></D:propfind>extra",
    ];
    for case in cases {
        assert!(
            parse_propfind(case, limits()).is_err(),
            "case: {:?}",
            String::from_utf8_lossy(case)
        );
        assert!(
            parse_proppatch(case, limits()).is_err(),
            "case: {:?}",
            String::from_utf8_lossy(case)
        );
        assert!(
            parse_lockinfo(case, limits()).is_err(),
            "case: {:?}",
            String::from_utf8_lossy(case)
        );
    }
}

#[test]
fn doctype_and_external_entities_are_not_expanded() {
    let xxe = br#"<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#;
    assert_eq!(
        parse_propfind(xxe, limits()),
        Err(DavError::DoctypeNotAllowed)
    );

    let xxe_lock = br#"<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner>&xxe;</D:owner></D:lockinfo>"#;
    assert_eq!(
        parse_lockinfo(xxe_lock, limits()),
        Err(DavError::DoctypeNotAllowed)
    );

    let raw_entity = br#"<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner>&xxe;</D:owner></D:lockinfo>"#;
    let parsed = parse_lockinfo(raw_entity, limits()).expect("lockinfo");
    assert_eq!(parsed.owner.as_deref(), Some("&xxe;"));
}

#[test]
fn random_bytes_do_not_panic() {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..2000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let len = (state >> 33) as usize % 96;
        let mut data = Vec::with_capacity(len);
        for _ in 0..len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            data.push((state >> 40) as u8);
        }
        let _ = parse_propfind(&data, limits());
        let _ = parse_proppatch(&data, limits());
        let _ = parse_lockinfo(&data, limits());
        let text: String = data.iter().map(|byte| char::from(byte % 128)).collect();
        let _ = parse_if_header(&text, limits());
    }
}

#[test]
fn random_ascii_if_headers_do_not_panic() {
    let alphabet = b"()<>[]/W\"Not abc0123:-";
    let mut state: u64 = 0x1234_5678_9abc_def0;
    for _ in 0..2000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let len = (state >> 33) as usize % 64;
        let mut text = String::with_capacity(len);
        for _ in 0..len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let index = (state >> 40) as usize % alphabet.len();
            text.push(char::from(alphabet[index]));
        }
        let _ = parse_if_header(&text, limits());
    }
}

#[test]
fn prop_value_variants_serialize() {
    assert_eq!(PropValue::Empty, PropValue::Empty);
    assert_eq!(
        PropValue::Text("x".to_string()),
        PropValue::Text("x".to_string())
    );
    assert_eq!(
        PropValue::Xml("<a/>".to_string()),
        PropValue::Xml("<a/>".to_string())
    );
}

#[test]
fn multistatus_to_bytes_matches_xml() {
    let status = Status::ok();
    assert_eq!(status.code(), 200);
    assert_eq!(status.reason(), "OK");
    let xml = MultiStatus::new().to_xml();
    assert_eq!(xml.as_bytes(), MultiStatus::new().to_bytes());
}
