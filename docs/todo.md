# TODO: протоколы, backend, безопасность

Снимок на 2026-12-14. Источники: `docs/server/architecture.md`, `docs/backend/architecture.md`, аудит кода.
Протокольные автоматы закрыты (M9), производительность M10 и прикладной слой — нет.

Приоритеты: **P0** — безопасность или блокер, **P1** — обязательное закрытие этапа, **P2** — улучшение.

## 1. Протоколы и HTTP-семантика

- [x] **P1** Content negotiation: `Accept`, `406`, выбор формата ответа. Реализовано в `silent_http::negotiation` и интеграции `silent_httpd::content_negotiation`.
- [x] **P1** Conditional requests: `ETag`, `If-None-Match`, `If-Modified-Since`, `If-Match`, `If-Unmodified-Since`, `304`/`412`, `If-Range`. Реализовано в `silent_http::conditional`; интеграция `silent_httpd::response_semantics`.
- [x] **P1** Range-запросы: `Range`, `206`, `416`, multipart/byteranges, `If-Range`. Реализовано в `silent_http::range`.
- [x] **P1** HTTP caching RFC 9111: freshness, validation, `Age`, `Vary`, инвалидация, подключаемое shared-хранилище. Реализовано в `silent_http::cache` и `silent_httpd::cache_service` (`CacheService`).
- [ ] **P1** TLS tickets/resumption для TCP-TLS (`silent-tls`). В матриксе заявлено, API нет.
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

- [ ] **P1** B2: фабрика worker-состояния, hot reload.
- [ ] **P1** B3: content negotiation (см. §1).
- [ ] **P1** B4: формальный каталог DDD-модулей, кэш, спецификация репозиториев.
- [ ] **P1** B5: внешний брокер, межпроцессная доставка, таймеры handler'ов.
- [ ] **P1** B6: CSRF, Prometheus/OTLP-экспорт, внешний session store, распределённый rate limit.
- [ ] **P1** B7: внешний ticket store, LISTEN/NOTIFY в нескольких воркерах.
- [ ] **P1** B8: progressive SSR, production-бенчмарки SSR.
- [ ] **P2** Вести записи по backend-крейтам в `CHANGELOG.md` (сейчас их нет).

## 5. Безопасность

- [x] **P0** CSRF-middleware для cookie-сессий: токен в сессии, header/форма, constant-time сравнение, exempt-пути.
- [x] **P0** Postgres: `Require` для не-loopback хостов при неуказанном `sslmode`; `md5`/cleartext отклоняются без `allow_legacy_auth`.
- [x] **P0** Security headers middleware: HSTS, CSP, X-Frame-Options, X-Content-Type-Options, Referrer-Policy, Permissions-Policy.
- [x] **P1** CORS-middleware: allow-list, preflight, credentials, `Vary: Origin`.
- [x] **P1** AccessLog логирует шаблон маршрута (`/users/{id}`, `unmatched`) вместо сырого path.
- [ ] **P1** JWT: асимметричные алгоритмы (RS256/ES256), JWKS, ротация ключей, отзыв; fail-fast при пустом secret в production.
- [ ] **P1** Хэширование и проверка паролей (Argon2id/bcrypt) как публичный API; сейчас только извлечение `Basic`/`Bearer`.
- [ ] **P1** Сессии: обязательный явный secret, внешний store, ротация при смене привилегий, idle-timeout отдельно от TTL.
- [ ] **P1** Rate limit: подключаемое общее хранилище вместо per-process `HashMap`.
- [x] **P2** Request-timeout middleware (`Timeout`, `504`) на уровне `silent-app`.
- [ ] **P2** Лимиты глубины и числа полей JSON (сейчас только размер тела).
- [ ] **P2** Защита от brute force: lockout/backoff на неудачные попытки входа.
- [ ] **P2** OAuth2/OIDC/WebAuthn — решить, входят ли в объём фреймворка.

## 6. Документация и инфраструктура

- [x] **P2** Синхронизировать `docs/server/architecture.md` с фактическим объёмом HTTP-семантики (content negotiation, range, conditional, caching). Синхронизировано 2026-12-15.
- [ ] **P2** Добавить в CI прогон интеграционных тестов ORM с `postgres:16` (`SILENT_PG_*`), сейчас они `#[ignore]`.
- [x] **P2** Зафиксировать в README актуальные ограничения: TLS 1.2/OCSP/CRL, WebTransport interop, M10.
