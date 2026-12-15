# TODO: протоколы, backend, безопасность

Снимок на 2026-12-15 (обновлён после волны 3: TLS resumption и безопасность `silent-app`; §4 B2–B7 и §5 brute force сверены с фактическим кодом). Источники: `docs/server/architecture.md`, `docs/backend/architecture.md`, аудит кода.
Протокольные автоматы закрыты (M9), производительность M10 и прикладной слой — нет.

Приоритеты: **P0** — безопасность или блокер, **P1** — обязательное закрытие этапа, **P2** — улучшение.

## 1. Протоколы и HTTP-семантика

- [x] **P1** Content negotiation: `Accept`, `406`, выбор формата ответа. Реализовано в `silent_http::negotiation` и интеграции `silent_httpd::content_negotiation`.
- [x] **P1** Conditional requests: `ETag`, `If-None-Match`, `If-Modified-Since`, `If-Match`, `If-Unmodified-Since`, `304`/`412`, `If-Range`. Реализовано в `silent_http::conditional`; интеграция `silent_httpd::response_semantics`.
- [x] **P1** Range-запросы: `Range`, `206`, `416`, multipart/byteranges, `If-Range`. Реализовано в `silent_http::range`.
- [x] **P1** HTTP caching RFC 9111: freshness, validation, `Age`, `Vary`, инвалидация, подключаемое shared-хранилище. Реализовано в `silent_http::cache` и `silent_httpd::cache_service` (`CacheService`).
- [x] **P1** TLS tickets/resumption для TCP-TLS (`silent-tls`). Закрыто 2026-12-15: серверная сторона — `TlsAcceptor::session_storage` (`Arc<dyn StoresServerSessions>`, внешнее shared-хранилище tickets), `session_cache_capacity` (по умолчанию `ServerSessionMemoryCache`), `disable_tickets` и `tls13_tickets` (пишутся в `send_tls13_tickets`); клиентская — `TlsConnector::with_session_store`, `session_store_capacity`, `disable_resumption`. Факт повторного использования виден из `handshake_kind` (сервер и клиент). Тесты: `crates/silent-tls/tests/resumption.rs` (7, включая внешнее `StoresServerSessions` и `ClientSessionStore`). Resumption stateful; 0-RTT policy — отдельный пункт ниже.
- [ ] **P1** OCSP/CRL: проверка отзыва сертификатов или явная документированная политика отказа.
- [ ] **P1** Решить судьбу RFC 8441 (WebSocket over HTTP/2): реализовать или зафиксировать как не-цель и убрать из открытых вопросов.
- [ ] **P1** Заморозить публичный API серверных крейтов и ввести semver (сейчас API нестабилен до M9).
- [ ] **P2** Зафиксировать политику 0-RTT для HTTP: разрешённые методы/пути, anti-replay, поведение при отказе.

## 2. WebTransport

- [x] **P0** Origin по умолчанию: `OriginPolicy::Deny`, разрешение только явно (`any_origin`/allow-list).
- [ ] **P1** Interop с внешними инструментами — реальный прогон не выполнен. Харнес добавлен (2026-12-15): `scripts/webtransport-interop.mjs` и секция WebTransport в `scripts/server-conformance.sh`, которые опционально прогоняют `webtransport-go` (`WEBTRANSPORT_GO`), `quic-go` interop (`QUIC_GO_INTEROP`), WPT (`WPT_DIR`, `WPT_BROWSER`) и Chromium через Playwright, пропускают проверку при отсутствии инструмента и фейлят CI при `SILENT_WT_STRICT=1`. Проверка Chromium упирается в доверие к локальному TLS-сертификату сервера, а не в протокол. Осталось: прогон в CI с доверенным CA и установленными `webtransport-go`/`quic-go`/WPT.
- [x] **P1** Объявлять `reset_stream_at` в QUIC transport parameters — закрыто 2026-12-15: кадр `RESET_STREAM_AT` (0x24) реализован в `silent-quic` (`frame`, приём и `Connection::reset_stream_at`, TP `reset_stream_at` с валидацией), `silent-httpd` объявляет параметр при включённом WebTransport. Тесты: `crates/silent-quic/tests/reset_stream_at.rs`.
- [x] **P1** Полный flow control по draft-17 — закрыто 2026-12-15: `silent_webtransport::FlowControl`/`FlowControlSettings` (`flow.rs`), `SETTINGS_WT_INITIAL_MAX_DATA`/`_STREAMS_BIDI`/`_STREAMS_UNI` объявляются в `silent-httpd` при WebTransport, кредиты `WT_MAX_DATA`/`WT_MAX_STREAMS` учитываются, отправляются `WT_DATA_BLOCKED`/`WT_STREAMS_BLOCKED`, `WT_MAX_STREAM_DATA` и `WT_STREAM_DATA_BLOCKED` трактуются как нарушение с `WT_FLOW_CONTROL_ERROR`; при несогласованном flow control капсулы игнорируются. Тесты: `crates/silent-webtransport/tests/flow_control.rs`.
- [x] **P1** Ограничить исходящую очередь datagrams: `max_queued_datagrams` + `DropOldest`/`DropNewest` + счётчик dropped.
- [x] **P1** Лимиты частоты: сессии/streams/datagrams в секунду (token bucket), `429`/reset/drop при превышении.
- [x] **P1** Буферизация streams/datagrams до `2xx` с лимитами и `WT_BUFFERED_STREAM_REJECTED`.
- [x] **P1** WebTransport CONNECT из 0-RTT отклоняется с `425 Too Early`.
- [x] **P1** API серверного push — закрыто 2026-12-15: `WebTransportSession::{send_datagram, open_uni_stream, send_uni_stream, write_stream, send_bidi_stream, reset_stream, drain, close_session}` в `silent-httpd`, асинхронные хендлеры `WebTransportService::{on_session, on_stream_async, on_datagram_async}`, лимиты и backpressure через `WebTransportPushError` (`DatagramQueueFull`, `StreamBufferFull`, `StreamLimit`, `RateLimited`, `FlowControlBlocked`). Тесты: `crates/silent-httpd/tests/webtransport_push.rs`.
- [ ] **P2** Интеграция в `silent-app`: `App::webtransport`/маршруты и общий `Service`-контракт.
- [ ] **P2** Бенчмарк WebTransport: echo stream/datagram, p99, лимиты.

## 3. Производительность M10

- [ ] **P1** Достичь цели ≥ 1.5× RPS против hyper/tokio: сейчас 1.26× (573k против 454k).
- [ ] **P1** Вернуть p99 не хуже hyper/tokio: сейчас 300 µs против 255 µs в последней серии.
- [ ] **P1** Снизить накладные waker/Completion и submit-write в executor'е (~27k циклов на запрос).
- [ ] **P1** COW-заголовки и перекрытие write completion с чтением следующего запроса.
- [ ] **P2** Фиксировать `bench-report` как артефакт CI с версиями ядра/rustc/окружения.

## 4. Backend B2–B8

- [ ] **P1** B2: фабрика worker-состояния, hot reload. Фабрика worker-состояния закрыта 2026-12-15: `HttpServer::serve_workers_with_factory` / `serve_workers_with_factory_and_shutdown` / `serve_workers_with_factory_signals` в `silent-httpd` создают сервис per-worker из фабрики; тесты `crates/silent-httpd/tests/workers_factory.rs`. Hot reload worker-состояния остаётся открытым — пункт целиком не закрывается.
- [ ] **P1** B3: content negotiation (см. §1).
- [ ] **P1** B4: формальный каталог DDD-модулей, кэш, спецификация репозиториев. Добавлен 2026-12-15 кэширующий декоратор репозитория `CachedRepository` и спецификация `RepositorySpec` в `silent-app-orm::cache` (кэш только успешных чтений, инвалидация на записях, `CacheConfig`/`CacheStats`, ограничение `capacity`/`ttl`, `invalidate`/`invalidate_entity`/`invalidate_all`, poison-safe; тесты `crates/silent-app-orm/tests/cache.rs`). Формальный каталог DDD-модулей и общая спецификация репозиториев не закрыты — пункт остаётся открытым.
- [x] **P1** B5: внешний брокер, межпроцессная доставка, таймеры handler'ов. Закрыто 2026-12-15: `EventScheduler` (таймеры/отложенные события, `due_at`/`next_attempt_at`, экспоненциальный `Backoff`, `max_attempts`, bounded-очередь с `SchedulerError::Full`, отмена) и `EventBroker`/`MemoryBroker`/`BrokerBridge` (контракт внешнего брокера publish/subscribe/poll/ack/nack с bounded-очередью и межпроцессная at-least-once доставка с дедупликацией по `silent-origin` и интеграцией outbox через `publish_persistent`) в `silent-app-events`; тесты `crates/silent-app-events/tests/scheduler_broker.rs`. NATS/Redis/Kafka-адаптеры не входят в ядро (ADR §6.3: ядро не зависит от брокера) и реализуются поверх трейта `EventBroker` без новых зависимостей.
- [x] **P1** B6: CSRF, Prometheus/OTLP-экспорт, внешний session store, распределённый rate limit. Закрыто 2026-12-15: Prometheus text 0.0.4 (`render_prometheus`, `PROMETHEUS_CONTENT_TYPE`) и OTLP JSON-экспорт метрик (`otlp_metrics_value`, `render_otlp_metrics_json`, `OtlpResource`) в `crates/silent-app/src/observability.rs`; тесты `crates/silent-app/tests/observability_export.rs`. Ранее в этой волне закрыты CSRF (§5), внешний session store (`SessionStore`) и подключаемый rate limit (`RateLimitStore`/`MemoryRateLimitStore`); распределённый backend для rate limit — внешняя реализация трейта, в ядро не входит.
- [x] **P1** B7: внешний ticket store, LISTEN/NOTIFY в нескольких воркерах. Закрыто 2026-12-15: `PgNotifyHub` (bounded fan-out-шина уведомлений: `NotifyHubConfig`/`OverflowPolicy`/`NotifyHubStats`, лимиты подписок/каналов/очереди) подключён к `PgListener` (`poll_to_hub`), поэтому LISTEN/NOTIFY из одного соединения разводится по подписчикам нескольких воркеров; тесты `crates/silent-app-orm/tests/notify.rs`. Внешний ticket store для TLS закрыт ранее в `silent-tls` (`TlsAcceptor::session_storage` принимает `Arc<dyn StoresServerSessions>`).
- [ ] **P1** B8: progressive SSR, production-бенчмарки SSR.
- [ ] **P2** Вести записи по backend-крейтам в `CHANGELOG.md` (сейчас их нет).

## 5. Безопасность

- [x] **P0** CSRF-middleware для cookie-сессий: токен в сессии, header/форма, constant-time сравнение, exempt-пути.
- [x] **P0** Postgres: `Require` для не-loopback хостов при неуказанном `sslmode`; `md5`/cleartext отклоняются без `allow_legacy_auth`.
- [x] **P0** Security headers middleware: HSTS, CSP, X-Frame-Options, X-Content-Type-Options, Referrer-Policy, Permissions-Policy.
- [x] **P1** CORS-middleware: allow-list, preflight, credentials, `Vary: Origin`.
- [x] **P1** AccessLog логирует шаблон маршрута (`/users/{id}`, `unmatched`) вместо сырого path.
- [x] **P1** JWT: асимметричные алгоритмы (RS256/ES256), JWKS, ротация ключей, отзыв; fail-fast при пустом secret в production. Закрыто 2026-12-15: `JwtAlgorithm::{Hs256, Rs256, Es256}`, `JwtKey`/`JwtSigningKey` (`rs256`/`es256`, `*_with_kid`, `rs256_pem`/`es256_pem`, `from_pkcs8`/`from_pem`), `JwtKeySet` + JWKS (`from_jwks_json`, `JwtConfig::jwks`/`jwks_json`), ротация по `kid` (`keys`, `active_kid`, `verification_key`), отзыв по `jti` (`RevocationStore`/`MemoryRevocationStore`, `revoke`, `revoke_jti`, `revocation_store`, `cleanup`), fail-fast (`JwtConfig::strict`/`require_key` + `Jwt::try_new`/`validate` против генерации эфемерного secret). Код: `crates/silent-app/src/jwt.rs`, `src/jwt/{keys,jwks,revocation}.rs`; тесты: `tests/jwt.rs` (28).
- [x] **P1** Хэширование и проверка паролей (Argon2id/bcrypt) как публичный API; раньше было только извлечение `Basic`/`Bearer`. Закрыто 2026-12-15: `silent_app::password` — `PasswordHasher` (`argon2id`/`bcrypt`/`with_algorithm`, `with_argon2_params`, `with_bcrypt_cost`, `hash`, `verify`, `needs_rehash`), `PasswordAlgorithm::identify` по PHC-префиксу, функции `hash_password`/`verify_password`; `PasswordError` покрывает слишком длинный пароль, битый хэш, неподдерживаемый алгоритм и недопустимые параметры. Код: `crates/silent-app/src/password.rs`; тесты: `tests/password.rs` (30).
- [x] **P1** Сессии: обязательный явный secret, внешний store, ротация при смене привилегий, idle-timeout отдельно от TTL. Закрыто 2026-12-15: `SessionConfig::new`/`secret` с `min_secret_len` и ошибкой `MissingSecret` (+ `SessionConfig::validate`), `SessionStore` как трейт (`MemorySessionStore` либо внешний `SessionMiddleware::with_shared_store(Arc<dyn SessionStore>)`), `idle_timeout` независимо от TTL (`idle_deadline`, `PolicySnapshot`), `Session::rotate_for_privilege_change`. Тесты: `tests/session.rs` (24).
- [x] **P1** Rate limit: подключаемое общее хранилище вместо per-process `HashMap`. Закрыто 2026-12-15: `RateLimitStore` (`check(key, config, now)` + `reset`) и `MemoryRateLimitStore` (`Clone`, `len`/`is_empty`/`cleanup`, bounded по `max_keys`/`ttl`), `RateLimitMiddleware::{with_store, with_shared_store, store_arc, check_key, reset}`; общий `Arc<dyn RateLimitStore>` делит лимиты между middleware и приложениями, время берётся из `Clock` middleware, поэтому внешний стор не привязан к системным часам. Атомарность read-modify-write для внешнего стора обеспечивает его реализация. Код: `crates/silent-app/src/ratelimit.rs`; тесты: `tests/ratelimit.rs` (17).
- [x] **P2** Request-timeout middleware (`Timeout`, `504`) на уровне `silent-app`.
- [x] **P2** Лимиты глубины и числа полей JSON (раньше — только размер тела). Закрыто 2026-12-15: `JsonLimits` (`new`/`unlimited`/`with_max_depth`/`with_max_fields`, дефолты `DEFAULT_JSON_MAX_DEPTH = 64` и `DEFAULT_JSON_MAX_FIELDS = 1024`, `0` = без лимита) и функции `validate_json_limits` (предварительный сканер тела), `parse_json_limited`, `deserialize_json_with_limits`; `deserialize_json` в `response.rs` применяет лимиты по умолчанию, превышение даёт `413 Payload Too Large`, структурно битый JSON — `400`. Код: `crates/silent-app/src/json_limits.rs`; тесты: `tests/json_limits.rs`.
- [x] **P2** Защита от brute force: lockout/backoff на неудачные попытки входа. Закрыто 2026-12-15: `silent_app::brute_force::{BruteForceProtector, BruteForceConfig, BruteForceDecision, BruteForceStore, MemoryBruteForceStore}` — `check` перед проверкой пароля, `record_failure` при неверных данных (счётчик в пределах `failure_window`, lockout `base_lockout * 2^(lockout_level-1)` ≤ `max_lockout` с экспоненциальным backoff, во время блокировки счётчик не растёт), `record_success`/`reset` сбрасывают состояние; bounded по `max_keys`/`attempt_ttl` с вытеснением и `cleanup`, инжектируемый `Clock` (`Send + Sync + Clone`, общее состояние через `Arc`). Код: `crates/silent-app/src/brute_force.rs`; тесты: `crates/silent-app/tests/brute_force.rs` (23). OAuth2/OIDC/WebAuthn остаются отдельным открытым пунктом.
- [ ] **P2** OAuth2/OIDC/WebAuthn — решить, входят ли в объём фреймворка.

## 6. Документация и инфраструктура

- [x] **P2** Синхронизировать `docs/server/architecture.md` с фактическим объёмом HTTP-семантики (content negotiation, range, conditional, caching). Синхронизировано 2026-12-15.
- [ ] **P2** Добавить в CI прогон интеграционных тестов ORM с `postgres:16` (`SILENT_PG_*`), сейчас они `#[ignore]`.
- [x] **P2** Зафиксировать в README актуальные ограничения: TLS 1.2/OCSP/CRL, WebTransport interop, M10.
