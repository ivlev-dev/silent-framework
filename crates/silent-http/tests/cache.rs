use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use silent_http::cache::{
    current_age, freshness_lifetime, is_cacheable_method, is_default_cacheable_status, is_fresh,
    parse_http_date, parse_vary, vary_matches, CacheConfig, CacheControl, CacheEntry, CacheKey,
    CacheStore, HttpCache, LookupResult, MaxStale, MemoryCacheStore,
};
use silent_http::{Headers, Method, StatusCode};

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn headers(pairs: &[(&str, &str)]) -> Headers {
    let mut headers = Headers::new();
    for (name, value) in pairs {
        headers.append_str(name, value).expect("valid header");
    }
    headers
}

fn memory_cache(shared: bool) -> HttpCache<MemoryCacheStore> {
    HttpCache::new(
        MemoryCacheStore::new(16, 4096),
        CacheConfig {
            shared,
            max_entry_bytes: 4096,
            max_entries: 16,
        },
    )
}

fn store_get(
    cache: &mut HttpCache<MemoryCacheStore>,
    target: &str,
    response_headers: &Headers,
    body: &'static [u8],
    now: SystemTime,
) -> bool {
    cache.store(
        &Method::Get,
        target,
        &Headers::new(),
        StatusCode::OK,
        response_headers,
        Bytes::from_static(body),
        now,
        now,
    )
}

#[test]
fn parse_full_cache_control() {
    let cc = CacheControl::parse(
        "public, private=\"Set-Cookie, X-Foo\", no-cache=\"Authorization\", no-store, \
         max-age=120, s-maxage=60, min-fresh=5, max-stale=30, only-if-cached, \
         must-revalidate, proxy-revalidate, immutable, stale-while-revalidate=10, stale-if-error=20",
    );
    assert!(cc.public);
    assert!(cc.private);
    assert_eq!(cc.private_fields, vec!["set-cookie", "x-foo"]);
    assert!(cc.no_cache);
    assert_eq!(cc.no_cache_fields, vec!["authorization"]);
    assert!(cc.no_store);
    assert_eq!(cc.max_age, Some(120));
    assert_eq!(cc.s_maxage, Some(60));
    assert_eq!(cc.min_fresh, Some(5));
    assert_eq!(cc.max_stale, Some(MaxStale::Seconds(30)));
    assert!(cc.only_if_cached);
    assert!(cc.must_revalidate);
    assert!(cc.proxy_revalidate);
    assert!(cc.immutable);
    assert_eq!(cc.stale_while_revalidate, Some(10));
    assert_eq!(cc.stale_if_error, Some(20));
}

#[test]
fn parse_cache_control_case_spaces_quotes_and_escapes() {
    let cc = CacheControl::parse("  PUBLIC ,  Max-Age = 15 , No-Cache = \"X-A, X-B\" , max-stale ");
    assert!(cc.public);
    assert_eq!(cc.max_age, Some(15));
    assert!(cc.no_cache);
    assert_eq!(cc.no_cache_fields, vec!["x-a", "x-b"]);
    assert_eq!(cc.max_stale, Some(MaxStale::Unlimited));

    let escaped = CacheControl::parse(r#"no-cache="x-a", max-age=5"#);
    assert!(escaped.no_cache);
    assert_eq!(escaped.no_cache_fields, vec!["x-a"]);
    assert_eq!(escaped.max_age, Some(5));

    let with_commas = CacheControl::parse("private=\"a, b, a\", max-age=3");
    assert!(with_commas.private);
    assert_eq!(with_commas.private_fields, vec!["a", "b"]);
    assert_eq!(with_commas.max_age, Some(3));
}

#[test]
fn parse_cache_control_duplicates_use_smallest_numeric() {
    let cc = CacheControl::parse("max-age=100, max-age=30, max-age=60");
    assert_eq!(cc.max_age, Some(30));

    let smax = CacheControl::parse("s-maxage=90, s-maxage=10");
    assert_eq!(smax.s_maxage, Some(10));

    let max_stale = CacheControl::parse("max-stale, max-stale=12");
    assert_eq!(max_stale.max_stale, Some(MaxStale::Seconds(12)));

    let flags = CacheControl::parse("no-store, no-cache, public, no-cache=\"x\", public");
    assert!(flags.no_store);
    assert!(flags.public);
    assert_eq!(flags.no_cache_fields, vec!["x"]);
}

#[test]
fn parse_cache_control_ignores_invalid_values_and_garbage() {
    let cc = CacheControl::parse(
        "max-age=abc, s-maxage=-5, min-fresh=, max-stale=oops, stale-if-error=999999999999999999999999, \
         =, , unknown=1, no-cache=\"unterminated, max-age=10",
    );
    assert_eq!(cc.max_age, None);
    assert_eq!(cc.s_maxage, None);
    assert_eq!(cc.min_fresh, None);
    assert_eq!(cc.max_stale, None);
    assert_eq!(cc.stale_if_error, None);
    assert!(cc.no_cache);

    let partial = CacheControl::parse("max-age=20, max-age=bad, max-age=0x10");
    assert_eq!(partial.max_age, Some(20));
}

#[test]
fn parse_cache_control_from_multiple_headers() {
    let mut response = headers(&[("Cache-Control", "public, max-age=100")]);
    response
        .append_str("cache-control", "s-maxage=50, no-cache=\"x\"")
        .expect("header");
    let cc = CacheControl::from_headers(&response);
    assert!(cc.public);
    assert_eq!(cc.max_age, Some(100));
    assert_eq!(cc.s_maxage, Some(50));
    assert!(cc.no_cache);
    assert_eq!(cc.no_cache_fields, vec!["x"]);
}

#[test]
fn parse_http_dates() {
    let expected = at(784_111_777);
    assert_eq!(
        parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(expected)
    );
    assert_eq!(
        parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
        Some(expected)
    );
    assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(expected));
    assert_eq!(parse_http_date("not a date"), None);
    assert_eq!(parse_http_date("Sun, 31 Feb 1994 08:49:37 GMT"), None);
    assert_eq!(parse_http_date(""), None);
}

#[test]
fn freshness_precedence_and_expires() {
    let h = headers(&[
        ("cache-control", "max-age=100, s-maxage=20"),
        ("expires", "Sun, 06 Nov 1994 08:51:17 GMT"),
        ("date", "Sun, 06 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        freshness_lifetime(&h, true, at(1000), None),
        Duration::from_secs(20)
    );
    assert_eq!(
        freshness_lifetime(&h, false, at(1000), None),
        Duration::from_secs(100)
    );

    let expires_only = headers(&[
        ("expires", "Sun, 06 Nov 1994 08:51:17 GMT"),
        ("date", "Sun, 06 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        freshness_lifetime(&expires_only, false, at(1_000_000), None),
        Duration::from_secs(100)
    );
    assert_eq!(
        freshness_lifetime(
            &expires_only,
            false,
            at(1_000_000),
            Some(at(784_111_777 + 40))
        ),
        Duration::from_secs(60)
    );

    let past_expires = headers(&[
        ("expires", "Sun, 06 Nov 1994 08:49:00 GMT"),
        ("date", "Sun, 06 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        freshness_lifetime(&past_expires, false, at(1000), None),
        Duration::ZERO
    );

    let invalid_expires = headers(&[("expires", "0")]);
    assert_eq!(
        freshness_lifetime(&invalid_expires, false, at(1000), None),
        Duration::ZERO
    );
}

#[test]
fn freshness_no_cache_and_no_store_are_zero() {
    let no_cache = headers(&[("cache-control", "no-cache, max-age=100")]);
    assert_eq!(
        freshness_lifetime(&no_cache, false, at(1000), None),
        Duration::ZERO
    );
    let no_store = headers(&[("cache-control", "no-store, max-age=100")]);
    assert_eq!(
        freshness_lifetime(&no_store, true, at(1000), None),
        Duration::ZERO
    );
}

#[test]
fn current_age_rfc_formula() {
    let base = 784_111_777u64;
    let mut h = headers(&[("age", "7")]);
    h.append_str("date", &format_date(base - 5))
        .expect("header");
    let request_time = at(base);
    let response_time = at(base + 5);
    let now = at(base + 10);
    let aged = current_age(&h, request_time, response_time, now);
    assert_eq!(aged, Duration::from_secs(17));
}

fn format_date(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs_of_day = unix % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let weekdays = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let weekday = weekdays[(days.rem_euclid(7)) as usize];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        weekday,
        day,
        months[(month - 1) as usize],
        year,
        hour,
        minute,
        second
    )
}

#[test]
fn current_age_uses_response_time_when_date_missing() {
    let base = 5000;
    let request_time = at(base);
    let response_time = at(base + 4);
    let h = headers(&[("age", "3")]);
    let aged = current_age(&h, request_time, response_time, at(base + 10));
    assert_eq!(aged, Duration::from_secs(3 + 4 + 6));
}

#[test]
fn current_age_clamps_clock_skew() {
    let base = 6000;
    let h = headers(&[("date", &format_date(base + 10))]);
    let aged = current_age(&h, at(base), at(base), at(base + 2));
    assert_eq!(aged, Duration::from_secs(2));
}

#[test]
fn is_fresh_respects_request_directives() {
    let base = 10_000;
    let response_headers = headers(&[
        ("cache-control", "max-age=10"),
        ("date", &format_date(base)),
    ]);
    let entry = CacheEntry::new(
        StatusCode::OK,
        response_headers,
        Bytes::new(),
        at(base),
        at(base),
    );

    assert!(is_fresh(&entry, &Headers::new(), false, at(base + 5)));
    assert!(!is_fresh(&entry, &Headers::new(), false, at(base + 10)));
    assert!(is_fresh(
        &entry,
        &headers(&[("cache-control", "max-age=6")]),
        false,
        at(base + 5)
    ));
    assert!(!is_fresh(
        &entry,
        &headers(&[("cache-control", "max-age=5")]),
        false,
        at(base + 5)
    ));
    assert!(!is_fresh(
        &entry,
        &headers(&[("cache-control", "max-age=4")]),
        false,
        at(base + 5)
    ));
    assert!(is_fresh(
        &entry,
        &headers(&[("cache-control", "min-fresh=4")]),
        false,
        at(base + 5)
    ));
    assert!(is_fresh(
        &entry,
        &headers(&[("cache-control", "min-fresh=5")]),
        false,
        at(base + 5)
    ));
    assert!(!is_fresh(
        &entry,
        &headers(&[("cache-control", "min-fresh=6")]),
        false,
        at(base + 5)
    ));
    assert!(!is_fresh(
        &entry,
        &headers(&[("cache-control", "min-fresh=1")]),
        false,
        at(base + 10)
    ));
    assert!(is_fresh(
        &entry,
        &headers(&[("cache-control", "max-stale=5")]),
        false,
        at(base + 15)
    ));
    assert!(!is_fresh(
        &entry,
        &headers(&[("cache-control", "max-stale=4")]),
        false,
        at(base + 15)
    ));
    assert!(is_fresh(
        &entry,
        &headers(&[("cache-control", "max-stale")]),
        false,
        at(base + 100)
    ));
}

#[test]
fn must_revalidate_and_proxy_revalidate_block_max_stale() {
    let base = 20_000;
    let request = headers(&[("cache-control", "max-stale")]);

    let must = CacheEntry::new(
        StatusCode::OK,
        headers(&[
            ("cache-control", "max-age=10, must-revalidate"),
            ("date", &format_date(base)),
        ]),
        Bytes::new(),
        at(base),
        at(base),
    );
    assert!(!is_fresh(&must, &request, true, at(base + 50)));

    let proxy = CacheEntry::new(
        StatusCode::OK,
        headers(&[
            ("cache-control", "max-age=10, proxy-revalidate"),
            ("date", &format_date(base)),
        ]),
        Bytes::new(),
        at(base),
        at(base),
    );
    assert!(!is_fresh(&proxy, &request, true, at(base + 50)));
    assert!(is_fresh(&proxy, &request, false, at(base + 50)));

    let no_cache = CacheEntry::new(
        StatusCode::OK,
        headers(&[
            ("cache-control", "no-cache, max-age=100"),
            ("date", &format_date(base)),
        ]),
        Bytes::new(),
        at(base),
        at(base),
    );
    assert!(!is_fresh(&no_cache, &Headers::new(), false, at(base)));
}

#[test]
fn vary_parse_match_and_star() {
    let response = headers(&[("vary", "Accept-Encoding, Accept-Language, accept-encoding")]);
    let vary = parse_vary(&response);
    assert!(!vary.star);
    assert_eq!(vary.fields, vec!["accept-encoding", "accept-language"]);

    let star = parse_vary(&headers(&[("vary", "*")]));
    assert!(star.star);
    assert_eq!(star.fields, Vec::<String>::new());

    let stored = headers(&[("accept-encoding", "gzip, br"), ("accept-language", "ru")]);
    assert!(vary_matches(
        &response,
        &stored,
        &headers(&[("accept-encoding", "  gzip,br "), ("accept-language", "ru")])
    ));
    assert!(!vary_matches(
        &response,
        &stored,
        &headers(&[("accept-encoding", "GZIP, br"), ("accept-language", "ru")])
    ));
    assert!(!vary_matches(
        &response,
        &stored,
        &headers(&[("accept-encoding", "gzip, br")])
    ));
    let mut split_headers = Headers::new();
    split_headers
        .append_str("accept-encoding", "gzip")
        .expect("header");
    split_headers
        .append_str("accept-encoding", "br")
        .expect("header");
    assert!(vary_matches(
        &response,
        &stored,
        &split_headers_with_lang(&split_headers)
    ));

    let star_response = headers(&[("vary", "*")]);
    assert!(!vary_matches(
        &star_response,
        &Headers::new(),
        &Headers::new()
    ));
}

fn split_headers_with_lang(base: &Headers) -> Headers {
    let mut result = base.clone();
    result.append_str("accept-language", "ru").expect("header");
    result
}

#[test]
fn cache_store_applies_vary_and_rejects_star() {
    let base = 30_000;
    let mut cache = memory_cache(false);
    let response = headers(&[
        ("vary", "Accept-Encoding"),
        ("cache-control", "max-age=100"),
        ("date", &format_date(base)),
    ]);
    let request_gzip = headers(&[("accept-encoding", "gzip")]);
    let request_br = headers(&[("accept-encoding", "br")]);
    assert!(cache.store(
        &Method::Get,
        "/res",
        &request_gzip,
        StatusCode::OK,
        &response,
        Bytes::from_static(b"gzip-body"),
        at(base),
        at(base),
    ));
    match cache.lookup(&Method::Get, "/res", &request_gzip, at(base + 10)) {
        LookupResult::Fresh(entry) => assert_eq!(&entry.body[..], b"gzip-body"),
        other => panic!("expected fresh, got {other:?}"),
    }
    assert!(matches!(
        cache.lookup(&Method::Get, "/res", &request_br, at(base + 10)),
        LookupResult::Miss
    ));

    let star_response = headers(&[("vary", "*"), ("cache-control", "max-age=100")]);
    assert!(!cache.store(
        &Method::Get,
        "/star",
        &Headers::new(),
        StatusCode::OK,
        &star_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(matches!(
        cache.lookup(&Method::Get, "/star", &Headers::new(), at(base + 10)),
        LookupResult::Miss
    ));
}

#[test]
fn lookup_only_if_cached_and_request_no_cache() {
    let base = 40_000;
    let mut cache = memory_cache(false);
    assert!(matches!(
        cache.lookup(
            &Method::Get,
            "/missing",
            &headers(&[("cache-control", "only-if-cached")]),
            at(base)
        ),
        LookupResult::OnlyIfCachedMiss
    ));

    let response = headers(&[
        ("cache-control", "max-age=100"),
        ("etag", "\"v1\""),
        ("date", &format_date(base)),
    ]);
    assert!(store_get(&mut cache, "/r", &response, b"body", at(base)));
    assert!(matches!(
        cache.lookup(
            &Method::Get,
            "/r",
            &headers(&[("cache-control", "only-if-cached")]),
            at(base + 10)
        ),
        LookupResult::Fresh(_)
    ));
    assert!(matches!(
        cache.lookup(
            &Method::Get,
            "/r",
            &headers(&[("cache-control", "only-if-cached, max-stale")]),
            at(base + 500)
        ),
        LookupResult::Fresh(_)
    ));
    assert!(matches!(
        cache.lookup(
            &Method::Get,
            "/r",
            &headers(&[("cache-control", "only-if-cached")]),
            at(base + 500)
        ),
        LookupResult::OnlyIfCachedMiss
    ));
    assert!(matches!(
        cache.lookup(
            &Method::Get,
            "/r",
            &headers(&[("cache-control", "no-cache")]),
            at(base + 10)
        ),
        LookupResult::Revalidate(_)
    ));
    assert!(matches!(
        cache.lookup(&Method::Put, "/r", &Headers::new(), at(base)),
        LookupResult::MethodNotCacheable
    ));
    assert!(matches!(
        cache.lookup(&Method::Delete, "/r", &Headers::new(), at(base)),
        LookupResult::MethodNotCacheable
    ));
}

#[test]
fn lookup_returns_revalidate_for_stale_with_validator() {
    let base = 50_000;
    let mut cache = memory_cache(false);
    let response = headers(&[
        ("cache-control", "max-age=10"),
        ("etag", "\"v1\""),
        ("date", &format_date(base)),
    ]);
    assert!(store_get(&mut cache, "/r", &response, b"body", at(base)));
    match cache.lookup(&Method::Get, "/r", &Headers::new(), at(base + 20)) {
        LookupResult::Revalidate(entry) => {
            assert_eq!(entry.status, StatusCode::OK);
            assert!(entry.has_validator());
            assert_eq!(&entry.body[..], b"body");
        }
        other => panic!("expected revalidate, got {other:?}"),
    }
}

#[test]
fn cacheability_methods_and_statuses() {
    assert!(is_cacheable_method(&Method::Get));
    assert!(is_cacheable_method(&Method::Head));
    assert!(!is_cacheable_method(&Method::Post));
    assert!(!is_cacheable_method(&Method::Put));

    for code in [200, 203, 204, 206, 300, 301, 404, 405, 410, 414, 501] {
        assert!(is_default_cacheable_status(
            StatusCode::from_u16(code).expect("status")
        ));
    }
    assert!(!is_default_cacheable_status(StatusCode::CREATED));
    assert!(!is_default_cacheable_status(StatusCode::FOUND));
    assert!(!is_default_cacheable_status(
        StatusCode::INTERNAL_SERVER_ERROR
    ));

    let base = 60_000;
    let mut cache = memory_cache(false);
    let no_hints = headers(&[("date", &format_date(base))]);
    assert!(cache.store(
        &Method::Get,
        "/default",
        &Headers::new(),
        StatusCode::NOT_FOUND,
        &no_hints,
        Bytes::from_static(b"nf"),
        at(base),
        at(base),
    ));
    assert!(!cache.store(
        &Method::Get,
        "/created",
        &Headers::new(),
        StatusCode::CREATED,
        &no_hints,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(cache.store(
        &Method::Get,
        "/created",
        &Headers::new(),
        StatusCode::CREATED,
        &headers(&[("cache-control", "public"), ("date", &format_date(base))]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(cache.store(
        &Method::Get,
        "/created-fresh",
        &Headers::new(),
        StatusCode::CREATED,
        &headers(&[
            ("cache-control", "max-age=60"),
            ("date", &format_date(base))
        ]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(!cache.store(
        &Method::Post,
        "/post",
        &Headers::new(),
        StatusCode::OK,
        &no_hints,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(cache.store(
        &Method::Post,
        "/post",
        &Headers::new(),
        StatusCode::OK,
        &headers(&[
            ("cache-control", "max-age=60"),
            ("date", &format_date(base))
        ]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(cache.store(
        &Method::Get,
        "/default",
        &Headers::new(),
        StatusCode::OK,
        &no_hints,
        Bytes::from_static(b"ok"),
        at(base),
        at(base),
    ));
    assert!(matches!(
        cache.lookup(&Method::Get, "/default", &Headers::new(), at(base + 1)),
        LookupResult::Revalidate(_)
    ));
    assert!(!cache.store(
        &Method::Put,
        "/put",
        &Headers::new(),
        StatusCode::OK,
        &headers(&[("cache-control", "max-age=60")]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(cache.store(
        &Method::Post,
        "/post-expires",
        &Headers::new(),
        StatusCode::OK,
        &headers(&[
            ("expires", &format_date(base + 30)),
            ("date", &format_date(base)),
        ]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(!cache.store(
        &Method::Post,
        "/post-no-store",
        &headers(&[("cache-control", "no-store")]),
        StatusCode::OK,
        &headers(&[("cache-control", "max-age=60")]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(!cache.store(
        &Method::Get,
        "/resp-no-store",
        &Headers::new(),
        StatusCode::OK,
        &headers(&[("cache-control", "no-store, max-age=60")]),
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
}

#[test]
fn shared_cache_private_and_authorization_rules() {
    let base = 70_000;
    let date_header = format_date(base);
    let mut shared = memory_cache(true);
    let mut private = memory_cache(false);
    let private_response = headers(&[
        ("cache-control", "private, max-age=60"),
        ("date", &date_header),
    ]);
    let public_response = headers(&[
        ("cache-control", "public, max-age=60"),
        ("date", &date_header),
    ]);
    let plain_response = headers(&[("cache-control", "max-age=60"), ("date", &date_header)]);
    assert!(!shared.store(
        &Method::Get,
        "/p",
        &Headers::new(),
        StatusCode::OK,
        &private_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(private.store(
        &Method::Get,
        "/p",
        &Headers::new(),
        StatusCode::OK,
        &private_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));

    let auth_request = headers(&[("authorization", "Bearer token")]);
    assert!(!shared.store(
        &Method::Get,
        "/auth",
        &auth_request,
        StatusCode::OK,
        &plain_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(shared.store(
        &Method::Get,
        "/auth-public",
        &auth_request,
        StatusCode::OK,
        &public_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    let smax_response = headers(&[("cache-control", "s-maxage=30"), ("date", &date_header)]);
    assert!(shared.store(
        &Method::Get,
        "/auth-smax",
        &auth_request,
        StatusCode::OK,
        &smax_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
    assert!(private.store(
        &Method::Get,
        "/auth-private",
        &auth_request,
        StatusCode::OK,
        &plain_response,
        Bytes::from_static(b"x"),
        at(base),
        at(base),
    ));
}

#[test]
fn update_on_not_modified_keeps_body_and_refreshes_headers() {
    let base = 80_000;
    let mut cache = memory_cache(false);
    let initial = headers(&[
        ("cache-control", "max-age=10"),
        ("etag", "\"v1\""),
        ("x-old", "keep"),
        ("date", &format_date(base)),
    ]);
    assert!(store_get(&mut cache, "/r", &initial, b"payload", at(base)));
    assert!(matches!(
        cache.lookup(&Method::Get, "/r", &Headers::new(), at(base + 20)),
        LookupResult::Revalidate(_)
    ));

    let not_modified = headers(&[
        ("cache-control", "max-age=120"),
        ("etag", "\"v2\""),
        ("x-new", "added"),
        ("content-length", "999"),
        ("date", &format_date(base + 20)),
    ]);
    let updated = cache
        .update_on_not_modified(
            &Method::Get,
            "/r",
            &Headers::new(),
            &not_modified,
            at(base + 20),
        )
        .expect("updated entry");
    assert_eq!(&updated.body[..], b"payload");
    assert_eq!(
        updated.headers.get_str("etag").expect("etag").as_bytes(),
        b"\"v2\""
    );
    assert_eq!(
        updated.headers.get_str("x-old").expect("x-old").as_bytes(),
        b"keep"
    );
    assert_eq!(
        updated.headers.get_str("x-new").expect("x-new").as_bytes(),
        b"added"
    );
    assert!(updated.headers.get_str("content-length").is_none());

    match cache.lookup(&Method::Get, "/r", &Headers::new(), at(base + 100)) {
        LookupResult::Fresh(entry) => assert_eq!(&entry.body[..], b"payload"),
        other => panic!("expected fresh after revalidation, got {other:?}"),
    }
    assert!(matches!(
        cache.lookup(&Method::Get, "/r", &Headers::new(), at(base + 200)),
        LookupResult::Revalidate(_)
    ));
}

#[test]
fn head_lookup_can_use_get_entry() {
    let base = 90_000;
    let mut cache = memory_cache(false);
    let response = headers(&[
        ("cache-control", "max-age=100"),
        ("etag", "\"v1\""),
        ("date", &format_date(base)),
    ]);
    assert!(store_get(&mut cache, "/h", &response, b"hello", at(base)));
    match cache.lookup(&Method::Head, "/h", &Headers::new(), at(base + 10)) {
        LookupResult::Fresh(entry) => {
            assert!(entry.body.is_empty());
            assert_eq!(entry.status, StatusCode::OK);
        }
        other => panic!("expected fresh HEAD from GET, got {other:?}"),
    }
    match cache.lookup(&Method::Get, "/h", &Headers::new(), at(base + 10)) {
        LookupResult::Fresh(entry) => assert_eq!(&entry.body[..], b"hello"),
        other => panic!("expected fresh GET, got {other:?}"),
    }
}

#[test]
fn invalidate_unsafe_methods_remove_target_and_related_uris() {
    let base = 100_000;
    let mut cache = memory_cache(false);
    let response = headers(&[
        ("cache-control", "max-age=100"),
        ("date", &format_date(base)),
    ]);
    for target in ["/a", "/b", "/c"] {
        assert!(store_get(&mut cache, target, &response, b"body", at(base)));
    }
    assert!(cache.store(
        &Method::Head,
        "/a",
        &Headers::new(),
        StatusCode::OK,
        &response,
        Bytes::new(),
        at(base),
        at(base),
    ));
    assert!(!cache.invalidate(&Method::Get, "/a", None));
    assert!(matches!(
        cache.lookup(&Method::Get, "/a", &Headers::new(), at(base + 5)),
        LookupResult::Fresh(_)
    ));

    let response_headers = headers(&[("location", "/b"), ("content-location", "/c")]);
    assert!(cache.invalidate(&Method::Post, "/a", Some(&response_headers)));
    for target in ["/a", "/b", "/c"] {
        assert!(matches!(
            cache.lookup(&Method::Get, target, &Headers::new(), at(base + 5)),
            LookupResult::Miss
        ));
    }
    assert!(cache.store_ref().is_empty());
}

#[test]
fn bounded_memory_store_evicts_least_recently_used() {
    let base = 110_000;
    let mut cache = HttpCache::new(
        MemoryCacheStore::new(2, 4096),
        CacheConfig {
            shared: false,
            max_entry_bytes: 4096,
            max_entries: 2,
        },
    );
    let response = headers(&[
        ("cache-control", "max-age=100"),
        ("date", &format_date(base)),
    ]);
    assert!(store_get(&mut cache, "/a", &response, b"a", at(base)));
    assert!(store_get(&mut cache, "/b", &response, b"b", at(base)));
    assert!(matches!(
        cache.lookup(&Method::Get, "/a", &Headers::new(), at(base + 1)),
        LookupResult::Fresh(_)
    ));
    assert!(store_get(&mut cache, "/c", &response, b"c", at(base)));
    assert_eq!(cache.store_ref().len(), 2);
    assert!(matches!(
        cache.lookup(&Method::Get, "/a", &Headers::new(), at(base + 2)),
        LookupResult::Fresh(_)
    ));
    assert!(matches!(
        cache.lookup(&Method::Get, "/b", &Headers::new(), at(base + 2)),
        LookupResult::Miss
    ));
    assert!(matches!(
        cache.lookup(&Method::Get, "/c", &Headers::new(), at(base + 2)),
        LookupResult::Fresh(_)
    ));

    let mut store = MemoryCacheStore::new(1, 100);
    let key_a = CacheKey::new(Method::Get, "/x".to_owned());
    let key_b = CacheKey::new(Method::Get, "/y".to_owned());
    store.put(
        key_a.clone(),
        CacheEntry::new(
            StatusCode::OK,
            Headers::new(),
            Bytes::from_static(b"x"),
            at(base),
            at(base),
        ),
    );
    store.put(
        key_b.clone(),
        CacheEntry::new(
            StatusCode::OK,
            Headers::new(),
            Bytes::from_static(b"y"),
            at(base),
            at(base),
        ),
    );
    assert_eq!(store.len(), 1);
    assert!(store.get(&key_a).is_none());
    assert!(store.get(&key_b).is_some());
    store.remove(&key_b);
    assert!(store.is_empty());
}

#[test]
fn max_entry_bytes_rejects_large_entries() {
    let base = 120_000;
    let response = headers(&[
        ("cache-control", "max-age=100"),
        ("date", &format_date(base)),
    ]);
    let mut cache = HttpCache::new(
        MemoryCacheStore::new(16, 4096),
        CacheConfig {
            shared: false,
            max_entry_bytes: 40,
            max_entries: 16,
        },
    );
    assert!(!cache.store(
        &Method::Get,
        "/too-big",
        &Headers::new(),
        StatusCode::OK,
        &response,
        Bytes::from(vec![b'x'; 1000]),
        at(base),
        at(base),
    ));
    assert!(matches!(
        cache.lookup(&Method::Get, "/too-big", &Headers::new(), at(base + 1)),
        LookupResult::Miss
    ));

    let small_headers = headers(&[("cache-control", "max-age=100")]);
    assert!(cache.store(
        &Method::Get,
        "/small",
        &Headers::new(),
        StatusCode::OK,
        &small_headers,
        Bytes::from_static(b"ok"),
        at(base),
        at(base),
    ));
    assert!(matches!(
        cache.lookup(&Method::Get, "/small", &Headers::new(), at(base + 1)),
        LookupResult::Fresh(_)
    ));

    let mut store = MemoryCacheStore::new(4, 10);
    let key = CacheKey::new(Method::Get, "/big".to_owned());
    store.put(
        key.clone(),
        CacheEntry::new(
            StatusCode::OK,
            Headers::new(),
            Bytes::from(vec![b'x'; 11]),
            at(base),
            at(base),
        ),
    );
    assert!(store.get(&key).is_none());
}
