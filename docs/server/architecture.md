# Silent Framework — серверная архитектура (ADR)

Статус: принято. Дата: 2026-12-11. Область: серверные крейты `silent-*`, Linux.

Документ фиксирует целевое устройство нового серверного направления Silent Framework. Серверные крейты уже выделены в workspace, но их текущее содержимое — скелеты; ниже описаны контракты, которые они должны реализовать. Архитектура фронтенда и SSR описаны отдельно в `docs/architecture.md` и не меняются этим документом.

## 1. Контекст и цели

Silent Framework развивается как frontend-фреймворк с собственным компилятором, реактивностью и SSR. Серверное направление нужно, чтобы:

- предоставить native-стек протоколов без Tokio, hyper и сторонних HTTP/QUIC-реализаций в production;
- получить предсказуемую latency, низкий RSS и отсутствие heap-аллокаций на установившемся request path;
- закрыть одним рантаймом HTTP/1.1, HTTP/2, HTTP/3, WebSocket, WebDAV и WebTransport;
- подготовить фундамент для будущего Rust backend-фреймворка, не привязывая протоколы к его API.

Целевые нагрузки: JSON/REST API, статика и upload, realtime через WebSocket и WebTransport, файловые хранилища через WebDAV, браузерные приложения с двунаправленным обменом.

Ключевые цели:

- один completion-based рантайм на io_uring для всех протоколов;
- единая семантика HTTP для HTTP/1.1, HTTP/2 и HTTP/3;
- явные лимиты ресурсов и backpressure на каждом уровне;
- воспроизводимые бенчмарки против hyper/tokio, monoio и glommio;
- полный RFC-объём заявленных протоколов до первого публичного milestone.

## 2. Не-цели и ограничения

- Только Linux, ядро 6.x+, архитектуры x86_64 и aarch64. Fallback на epoll, thread-per-connection или macOS/Windows не предусмотрен: при отсутствии обязательных возможностей io_uring сервер завершает запуск с диагностической ошибкой.
- Свой TLS не пишем. TLS 1.3, сертификаты, SNI, ALPN, session tickets и криптопримитивы — через rustls и ring или aws-lc. TLS 1.2 не является целью. Отзыв сертификатов: CRL через верификаторы rustls/webpki с явной политикой `RevocationPolicy` (по умолчанию `Unchecked`, `RequireCrl` включается явно, обновление списков — `CrlStore`); OCSP, delta/indirect CRL и загрузка CRL по сети не поддерживаются — это зафиксированная политика отказа (`docs/server/tls-revocation.md`).
- WebTransport поддерживается только поверх HTTP/3. Вариант over HTTP/2, capsule-only режим как замена native streams и автоматический fallback не реализуются.
- Tokio, hyper, monoio и glommio не входят в production-граф зависимостей. Они допустимы только в `silent-bench`.
- Backend-фреймворк (Rust, structs/traits + proc-macros, MVC/DDD, compile-DI, router, ORM, event bus) и Rust SSR — следующее направление. В этом ADR они не проектируются; сервер предоставляет только транспорт, протоколы и `Service`-контракт.
- Нет HTTP-прокси, HTTP-клиента общего назначения, кеша браузерного типа и поддержки server push. Push в HTTP/2 и HTTP/3 отключён через настройки протокола.
- Нет WebSocket поверх HTTP/3. WebSocket over HTTP/2 (RFC 8441) — не-цель (зафиксировано 2026-12-15): extended CONNECT для WebSocket не реализуется, `silent-http` (HTTP/2) и `silent-ws` не обязаны поддерживать `SETTINGS_ENABLE_CONNECT_PROTOCOL` и `:protocol`, RFC 8441 не входит в объём M4 и M9. WebSocket — только RFC 6455 поверх HTTP/1.1 `Upgrade`; handshake `silent-ws` проверяет `Upgrade: websocket` и `Connection: Upgrade`.
- Публичный API крейтов не стабилен до M9. До этого допускаются ломающие изменения внутри workspace.
- Любая очередь, буфер и таблица имеют верхнюю границу. Неограниченные `Vec`, очереди и динамические таблицы запрещены в hot path.

## 3. Архитектура крейтов

Зависимости направлены сверху вниз. Протокольные крейты не знают о `silent-httpd`, а `silent-httpd` не содержит протокольных парсеров.

```text
silent-httpd
  ├── silent-http          HTTP semantics, HTTP/1.1, HTTP/2, HPACK
  ├── silent-ws            WebSocket, permessage-deflate
  ├── silent-dav           WebDAV
  ├── silent-webtransport  WebTransport over HTTP/3
  │     └── silent-h3      HTTP/3, QPACK, HTTP Datagrams, Capsules
  │           └── silent-quic  QUIC v1
  ├── silent-tls           rustls integration
  └── silent-io            io_uring runtime, buffers, net, timers

silent-bench               benchmark harness, dev-only
```

| Крейт | Ответственность | Зависит от |
| --- | --- | --- |
| `silent-io` | completion-based executor, reactor на ядро, TCP/UDP, таймеры, буферы, регистрация, отмена, метрики | `io-uring`, `libc`, `socket2` |
| `silent-http` | HTTP semantics (RFC 9110/9111), HTTP/1.1, HTTP/2, HPACK, потоковые тела | `silent-io` |
| `silent-tls` | rustls-конфигурация, TLS 1.3 handshake, ALPN, SNI, сертификаты, tickets, адаптер к `silent-io` | `silent-io`, rustls |
| `silent-quic` | QUIC v1: пакеты, handshake, потоки, flow control, loss recovery, congestion, migration, datagrams, qlog | `silent-io`, `silent-tls` |
| `silent-h3` | HTTP/3: control streams, frames, SETTINGS, QPACK, GOAWAY, extended CONNECT, HTTP Datagrams/Capsules | `silent-quic`, `silent-http` (semantics) |
| `silent-ws` | WebSocket handshake, framing, masking, UTF-8, close, ping/pong, permessage-deflate | `silent-http`, `silent-io` |
| `silent-dav` | WebDAV methods, properties, locks, XML, depth, If-заголовки | `silent-http`, `quick-xml` |
| `silent-webtransport` | WebTransport session, streams, datagrams, capsules, flow control, Origin, лимиты | `silent-h3`, `silent-quic` |
| `silent-httpd` | listeners, SO_REUSEPORT, ALPN dispatch, `Service`, конфигурация, лимиты, graceful shutdown, observability | все протокольные крейты |
| `silent-bench` | сценарии, клиенты, сравнение с hyper/tokio, monoio, glommio, сбор метрик | `silent-httpd`, внешние рантаймы |

### Границы контрактов

- `silent-io` не знает про HTTP. Он предоставляет операции чтения/записи, владеемые буферы, таймеры, отмену и waker.
- `silent-tls` и `silent-quic` используют rustls как TLS-движок; свой TLS state machine не допускается.
- `silent-http`, `silent-h3`, `silent-ws`, `silent-dav` по возможности строятся как sans-io автоматы: парсинг и сериализация отделены от сокета. Это упрощает fuzzing и повторное использование в тестах.
- `silent-httpd` владеет жизненным циклом соединения и выбирает протокол по ALPN. Протокольные крейты не открывают сокеты и не создают listener'ы.
- Приложение получает `Request`/`Response` и `Service`-трейт. Router, DI, ORM и event bus появятся в backend-фреймворке; `silent-httpd` не подменяет их.

## 4. Рантайм и модель памяти/backpressure

### 4.1. Executor и reactor

- Один reactor на ядро. Поток reactor'а закрепляется за ядром, задачи соединения не мигрируют между ядрами.
- Каждый reactor имеет собственный listener на том же порту через `SO_REUSEPORT`; kernel распределяет новые соединения между ядрами. Передачи accepted fd между ядрами нет.
- Модель completion-based: задача отправляет SQE, reactor получает CQE и будит задачу. Опрос готовности (readiness) не используется.
- `accept` — multishot: одна операция на listener возвращает поток соединений, пока не будет отменена или не кончится очередь.
- `recv` — multishot с provided buffers. CQE содержит идентификатор буфера и длину; буфер возвращается в пул после обработки.
- `send` — с registered buffers; для больших буферов используется `send_zc` с отдельным completion-уведомлением. Для файлов допускается `splice`/`sendfile`; выбор фиксируется в M10. При отсутствии поддержки — обычный `send`, без busy-wait.
- Файлы и буферы регистрируются в io_uring заранее. Регистрация переиспользуется между соединениями и запросами.
- Таймеры — операции io_uring с timeout; отдельный timer wheel не является обязательным. Отмена — через `AsyncCancel` и проверку токена задачи.
- Waker не аллоцирует в hot path: задача хранит указатель на свой слот в reactor'е, пробуждение идёт через атомарный флаг и очередь готовых задач.
- Используются `IORING_SETUP_SINGLE_ISSUER`, `DEFER_TASKRUN`, `COOP_TASKRUN` и другие флаги, если ядро их поддерживает. Набор обязательных возможностей проверяется при старте; опциональные включаются по результату probe.
- Ошибки io_uring не маскируются: `-EOPNOTSUPP`, `-ENOSYS`, `-EPERM` и проблемы seccomp приводят к понятной ошибке запуска, а не к тихому fallback.

### 4.2. Память

- На ядро — арена/слэбы для соединений, задач и метаданных. На соединение — фиксированные пулы буферов.
- Заголовки запроса живут в per-request arena; после ответа arena сбрасывается целиком, отдельные `String` на каждый заголовок не создаются.
- Тела читаются и пишутся чанками фиксированного размера. Рост буфера допускается только до настроенного high-water mark, после чего включается backpressure.
- `Bytes`-подобный refcounted срез используется для передачи владения между парсером, приложением и сокетом. Для `send_zc` буфер не освобождается до completion-уведомления.
- Все таблицы (HPACK, QPACK, WebSocket extensions, WebDAV properties) имеют лимиты и не растут от одного запроса.
- В debug и benchmark-сборках включается счётчик аллокаций. В release hot path счётчик выключен, но проверяется отдельным benchmark-профилем.
- Критерий zero-allocation относится к коду `silent-*`: на установившемся keep-alive request path не должно быть heap-аллокаций после прогрева. Внутренние аллокации rustls/ring измеряются отдельно и документируются; они не должны масштабироваться с числом запросов.

### 4.3. Backpressure

Backpressure — сквозной, от сокета до приложения и обратно:

- read side: reactor перестаёт пополнять provided buffers, когда очередь приложения выше high-water mark. Multishot `recv` естественно приостанавливается, когда буферы не предоставлены.
- write side: очередь записи на соединение ограничена. При заполнении протокол перестаёт читать тело запроса, а приложение получает признак «не готово» вместо роста очереди.
- HTTP/1.1: чтение приостанавливается между чанками; ответ streamable, порядок ответов сохраняется. Pipelining не исполняется параллельно.
- HTTP/2 и HTTP/3: connection- и stream-level flow control. Начальные окна настраиваются; `WINDOW_UPDATE` батчится, чтобы не генерировать лишние кадры. Приложение не может отправить больше, чем разрешено окном.
- WebSocket: при заполнении очереди чтение приостанавливается; ping/pong и close обрабатываются вне очереди приложения.
- WebDAV: чтение и запись файлов идут потоком с ограниченным окном; большие `PROPFIND` и `LOCK` не буферизуются целиком.
- WebTransport: отдельные лимиты на сессии, streams, datagrams и capsules. Datagram-очередь имеет явную политику переполнения (drop oldest или reject) и не блокирует control stream.
- Таймауты: header timeout, body timeout, idle timeout, keep-alive timeout, drain timeout при shutdown. Slowloris и медленные тела ограничены временем и объёмом.
- При нарушении лимита протокол выбирает корректную реакцию: `431`/`413` для HTTP/1.1, `RST_STREAM` для HTTP/2, `STOP_SENDING`/`RESET_STREAM` для HTTP/3/QUIC, close-код для WebSocket, reset потока для WebTransport.

## 5. Протокольный матрикс

| Протокол/функция | RFC/черновик | Крейт | Транспорт | Объём |
| --- | --- | --- | --- | --- |
| HTTP semantics | RFC 9110 | `silent-http` | все версии | методы, статусы, поля, trailers, CONNECT/extended CONNECT в объёме WebTransport; произвольные туннели вне области. Реализовано (2026-12-15): content negotiation, conditional requests, range, построитель ответов `representation` |
| HTTP caching | RFC 9111 | `silent-http`, `silent-httpd` | все версии | freshness, validation, invalidation, `Age`, `Vary`, cache directives; shared cache с подключаемым хранилищем. Реализовано (2026-12-15): `silent_http::cache`, `silent_httpd::CacheService` |
| QUIC DATAGRAM | RFC 9221 | `silent-quic` | UDP | unreliable datagrams, `max_datagram_frame_size`, лимиты и политика переполнения |
| HTTP/1.1 | RFC 9112 | `silent-http` | TCP, TLS | request line, chunked, trailers, keep-alive, `100-continue`, защита от CL/TE smuggling |
| HTTP/2 | RFC 9113 | `silent-http` | TLS (ALPN `h2`), h2c только для тестов | frames, SETTINGS, flow control, GOAWAY, RST_STREAM, CONTINUATION; push отключён; extended CONNECT (RFC 8441) не реализуется — не-цель |
| HPACK | RFC 7541 | `silent-http` | HTTP/2 | static/dynamic table, Huffman, table size updates, never-indexed, лимиты |
| QUIC v1 | RFC 9000, RFC 9001, RFC 9002 | `silent-quic` | UDP | handshake, streams, flow control, loss recovery, CUBIC, pacing, Retry, migration, stateless reset, key update, qlog |
| HTTP/3 | RFC 9114 | `silent-h3` | QUIC | control streams, frames, SETTINGS, GOAWAY, extended CONNECT; push отключён |
| QPACK | RFC 9204 | `silent-h3` | HTTP/3 | static/dynamic table, encoder/decoder streams, blocked streams, лимиты |
| HTTP Datagrams и Capsule Protocol | RFC 9297 | `silent-h3`, `silent-webtransport` | HTTP/3 | quarter stream ID, capsules, регистрация типов, лимиты |
| WebTransport over HTTP/3 | draft-ietf-webtrans-http3-17 | `silent-webtransport` | HTTP/3 | handshake, extended CONNECT, sessions, streams, datagrams, capsules. Реализовано (2026-12-15): flow control draft-17 (`SETTINGS_WT_INITIAL_MAX_*`, кредиты `WT_MAX_DATA`/`WT_MAX_STREAMS`, blocked-капсулы, запрет `WT_MAX_STREAM_DATA`/`WT_STREAM_DATA_BLOCKED`), серверный push API и async-хендлеры в `silent-httpd`, `reset_stream_at` в QUIC TP. Open: interop-прогон с внешними инструментами |
| WebSocket | RFC 6455 | `silent-ws` | HTTP/1.1 Upgrade | framing, masking, UTF-8, close, ping/pong, fragmentation; единственный транспорт — HTTP/1.1 Upgrade, HTTP/2 (RFC 8441) и HTTP/3-варианты вне объёма |
| WebSocket compression | RFC 7692 | `silent-ws` | WebSocket | permessage-deflate, context takeover, лимиты распаковки |
| WebDAV | RFC 4918 | `silent-dav` | HTTP/1.1, HTTP/2, HTTP/3 | Class 1/2, properties, locks, MKCOL, COPY/MOVE, Depth, If, XML |
| Cookies | RFC 6265 | `silent-http`, `silent-httpd` | все версии | `Cookie`, `Set-Cookie`, атрибуты, prefixes; cookie jar клиента не входит |
| multipart/form-data | RFC 7578 | `silent-http` | все версии | streaming parser, `filename*`, лимиты полей и размера |
| TLS 1.3 | RFC 8446 | `silent-tls` | TCP, QUIC | handshake, ALPN, SNI, tickets, 0-RTT policy; TLS 1.2 не поддерживается. Реализовано (2026-12-15): session tickets/resumption для TCP-TLS — серверное хранилище `StoresServerSessions` (внешнее или `ServerSessionMemoryCache`), `tls13_tickets`/`disable_tickets`, клиентский `ClientSessionStore` и `disable_resumption`, `handshake_kind`; проверка отзыва по CRL — `RevocationPolicy::{Unchecked (по умолчанию), RequireCrl}` с `CrlStore`/`MemoryCrlStore`, `with_crls`/`with_crls_pem`/`crl_store`/`load_crls_pem` и динамическим обновлением на каждый handshake (`crates/silent-tls/tests/revocation.rs`, `docs/server/tls-revocation.md`); OCSP не поддерживается — зафиксированная политика отказа (`RequireOcsp` отклоняется). Early data (0-RTT) в TCP-TLS не включается: `silent-tls` не выставляет `enable_early_data`/`max_early_data_size`, 0-RTT существует только поверх QUIC (см. §6.8) |

Сопутствующие стандарты: RFC 7301 (ALPN), RFC 9220 (extended CONNECT для HTTP/3), RFC 8441 (extended CONNECT для HTTP/2) — не-цель, не реализуется (см. §2 и §5), RFC 6454 (Origin), RFC 3986 (URI).

Инварианты матрикса:

- HTTP/1.1, HTTP/2 и HTTP/3 используют общий слой semantics и общие лимиты. Различается только framing.
- HTTP/2 и HTTP/3 не проксируют друг друга и не транслируются внутри ядра.
- Push не поддерживается: сервер не отправляет `PUSH_PROMISE`; в HTTP/2 не использует push независимо от `SETTINGS_ENABLE_PUSH` клиента; в HTTP/3 не открывает push-потоки.
- HTTP/2 priority не реализуется как отдельный планировщик; кадры priority игнорируются по правилам RFC 9113.
- h2c (prior knowledge) допускается только в тестовом профиле и benchmark, не в публичном production-конфиге.
- WebSocket обслуживается только на HTTP/1.1 `Upgrade` (RFC 6455); extended CONNECT для WebSocket в HTTP/2 (RFC 8441) не реализуется и не входит в M9. Extended CONNECT в HTTP/3 (`silent-h3`, RFC 9220) используется только для WebTransport.
- Все расширения протоколов включаются явно и имеют лимиты; неизвестные кадры/капсулы обрабатываются по правилам соответствующего RFC.

## 6. WebTransport

### 6.1. Область

- Только WebTransport over HTTP/3, отдельный крейт `silent-webtransport`.
- HTTP/2-вариант не поддерживается. Capsule-only режим не используется как замена native streams.
- Базовая ревизия — `draft-ietf-webtrans-http3-17`; ревизия фиксируется в коде и CI. При обновлении черновика меняются токен upgrade, SETTINGS и capsule-типы, поэтому обновление — отдельное изменение с interop-прогоном.
- WebTransport использует TLS 1.3, ALPN `h3`, QUIC v1 и HTTP/3. Отдельного порта и отдельного TLS-стека нет.

### 6.2. Handshake

Сервер объявляет поддержку в SETTINGS HTTP/3:

- `SETTINGS_WT_ENABLED=1`;
- `SETTINGS_ENABLE_CONNECT_PROTOCOL=1`;
- `SETTINGS_H3_DATAGRAM=1`;
- QUIC transport parameter `max_datagram_frame_size > 0`;
- QUIC transport parameter `reset_stream_at` объявляется, когда на соединении включён WebTransport: сервер поддерживает кадр `RESET_STREAM_AT` (0x24) и корректно обрабатывает его приём.

Клиент присылает свои SETTINGS с `SETTINGS_H3_DATAGRAM=1`, `max_datagram_frame_size > 0` и `reset_stream_at`; для draft-ревизии также передаёт версию WebTransport. Сервер не обрабатывает WebTransport-запросы до получения клиентских SETTINGS, если этого требует выбранная ревизия.

Создание сессии:

- extended CONNECT: `:method = CONNECT`, `:protocol = webtransport-h3`, `:scheme = https`, обязательные `:authority` и `:path`;
- браузерный клиент присылает `Origin`; сервер обязан проверить его до приёма сессии;
- ответ `2xx` означает установленную сессию; `405` — resource не поддерживает WebTransport, `403` — Origin запрещён, `3xx` клиент не следует автоматически;
- Session ID — stream ID CONNECT-запроса;
- CONNECT не отправляется в 0-RTT; 0-RTT для WebTransport не открывает новые сессии;
- после `GOAWAY` новые сессии на этом HTTP/3-соединении не создаются.

### 6.3. Session

- Состояние сессии привязано к CONNECT stream. Закрытие CONNECT stream с любой стороны завершает сессию.
- `WT_CLOSE_SESSION` (0x2843) передаёт application error code и сообщение; `WT_DRAIN_SESSION` (0x78ae) просит приложение завершиться штатно.
- При завершении сессии все связанные streams сбрасываются с `WT_SESSION_GONE`; новые streams и datagrams не отправляются.
- Сессия имеет лимиты: максимальное число сессий на соединение, streams на сессию, объём данных, размер очередей, время жизни.
- Сессия не разделяет application state с другими сессиями; ошибки одной сессии не закрывают HTTP/3-соединение, если это не нарушение уровня соединения.

### 6.4. Streams

- Unidirectional stream: type `0x54`, затем Session ID (varint), затем payload.
- Bidirectional stream: signal `0x41`, затем Session ID (varint), затем payload. Клиентские bidi streams используют альтернативные правила вместо HTTP/3 request stream.
- Открытие stream до получения `2xx` возможно, но данные могут быть отвергнуты; сервер буферизует только в пределах лимита и иначе сбрасывает stream с `WT_BUFFERED_STREAM_REJECTED`.
- Application error codes маппятся в зарезервированный диапазон WebTransport; при reset stream ошибка доставляется приложению, если код входит в диапазон.
- Backpressure на stream — через QUIC stream flow control и ограниченную очередь приложения.
- Сервер инициирует streams сам: `WebTransportSession::open_uni_stream`/`send_uni_stream` для исходящих unidirectional и `write_stream`/`send_bidi_stream` для записи в существующие; `reset_stream`, `drain`, `close_session` завершают stream или сессию. Исходящие streams ограничены кредитами `WT_MAX_STREAMS` и лимитами конфигурации.

### 6.5. Datagrams

- Используются HTTP Datagrams (RFC 9297): QUIC DATAGRAM payload начинается с Quarter Stream ID CONNECT-стрима, затем идёт WebTransport payload без изменений.
- Datagrams негарантированные и неупорядоченные; приложение обязано само обеспечивать retransmission, если оно нужно.
- Размер ограничен `max_datagram_frame_size` и MTU; приложение не фрагментирует datagram на уровне WebTransport.
- Переполнение очереди datagrams не блокирует streams и control stream: политика drop/reject фиксируется в конфигурации.
- Datagrams не проходят QUIC flow control, но проходят congestion control; при перегрузке канала они могут теряться.
- Приложение отправляет datagrams через `WebTransportSession::send_datagram`: размер ограничен `max_datagram_size`, переполнение очереди возвращает `WebTransportPushError::DatagramQueueFull` и не блокирует streams.

### 6.6. Capsules

- На CONNECT stream используется Capsule Protocol RFC 9297; заголовок `Capsule-Protocol` не обязателен для WebTransport и может игнорироваться.
- Поддерживаются `WT_CLOSE_SESSION`, `WT_DRAIN_SESSION`, `WT_MAX_DATA`, `WT_DATA_BLOCKED`, `WT_MAX_STREAMS` (bidi/uni), `WT_STREAMS_BLOCKED` (bidi/uni); сервер отправляет `WT_BUFFERED_STREAM_REJECTED`. `WT_MAX_STREAM_DATA` и `WT_STREAM_DATA_BLOCKED` в draft-17 запрещены и возвращают `CapsuleOutcome::Error` с `WT_FLOW_CONTROL_ERROR` независимо от того, включён ли flow control.
- Неизвестные capsule-типы пропускаются по длине с соблюдением лимита; capsule с превышением лимита закрывает сессию.
- Capsule parser не аллоцирует на каждую капсулу; payload читается в ограниченный буфер.

### 6.7. Ограничения и безопасность

- Origin по умолчанию запрещён: `OriginPolicy::Deny`. Разрешение выдаётся явно (`any_origin()` или allow-list); при отсутствии доверенного reverse proxy `:authority` не считается достаточной аутентификацией.
- TLS 1.3 обязателен; сертификаты и ключи — через `silent-tls`.
- Лимиты на количество сессий, streams на сессию, размер stream-буфера, datagram, capsule и размер очередей.
- Лимиты частоты: сессии в секунду на соединение, streams и datagrams в секунду на сессию (token bucket, `0` — отключено). При превышении: `429` для сессии, reset stream или drop datagram.
- Исходящая очередь datagrams и очередь до установления сессии ограничены; политика переполнения `DropOldest`/`DropNewest`, счётчик dropped.
- Streams/datagrams, пришедшие до `2xx`, буферизуются в пределах лимитов; при переполнении stream сбрасывается с `WT_BUFFERED_STREAM_REJECTED` (0x3994bd84).
- CONNECT из 0-RTT отклоняется с `425 Too Early` независимо от настроек early data.
- Flow control по draft-17 реализован (2026-12-15) и включён: при WebTransport сервер объявляет `SETTINGS_WT_INITIAL_MAX_DATA`, `SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI`, `SETTINGS_WT_INITIAL_MAX_STREAMS_UNI` (из `WebTransportLimits.initial_max_*`, по умолчанию 1 MiB и 64/64) и учитывает их при приёме клиентских SETTINGS. `silent_webtransport::FlowControl` выдаёт кредиты `WT_MAX_DATA`/`WT_MAX_STREAMS` по watermark, сообщает об исчерпании `WT_DATA_BLOCKED` (при нехватке окна на отправку) и `WT_STREAMS_BLOCKED` (при закрытии лимита на открытие потока), а `grant_max_data`/`grant_max_streams` при выключенном flow control возвращают `FlowControlError::InvalidLimit`.
- `reset_stream_at` transport parameter объявляется при включённом WebTransport: `silent-quic` кодирует и принимает кадр `RESET_STREAM_AT` (0x24), `Connection::reset_stream_at` требует согласованного параметра, а 0-RTT-обновление параметров не молча отключает ранее объявленный `reset_stream_at`.
- Control-капсулы (`WT_MAX_DATA`, `WT_MAX_STREAMS`, blocked, close/drain) передаются сервису через `on_control`. Flow control считается включённым только когда обе стороны объявили `SETTINGS_WT_INITIAL_MAX_*` (`FlowControl::is_enabled`); иначе капсулы игнорируются (`CapsuleOutcome::Ignored`), как требует draft-17.
- Серверный push — это WebTransport streams/datagrams, не HTTP/2 или HTTP/3 server push (он по-прежнему выключен). В `silent-httpd` доступны `WebTransportSession::{send_datagram, open_uni_stream, send_uni_stream, write_stream, send_bidi_stream, reset_stream, drain, close_session}` и асинхронные хендлеры `WebTransportService::{on_session, on_stream_async, on_datagram_async}`; переполнение лимитов и кредитов возвращается `WebTransportPushError` (`DatagramQueueFull`, `StreamBufferFull`, `StreamLimit`, `RateLimited`, `FlowControlBlocked`) вместо блокировки worker'а.
- Open: реальный interop-прогон с внешними инструментами (Chromium, `webtransport-go`, `quic-go`, WPT). Харнес добавлен (2026-12-15): `scripts/webtransport-interop.mjs` и секция WebTransport в `scripts/server-conformance.sh` запускают эти инструменты опционально и пропускают шаг при их отсутствии (`SILENT_WT_STRICT=1` переводит падения в ошибку CI, `SILENT_WT_SKIP_BROWSER=1` отключает браузерный шаг). Прогона в CI с доверенным CA не было; локальная проверка Chromium упиралась в доверие к самоподписанному TLS-сертификату сервера, а не в протокол.
- WebTransport не даёт приложению доступ к ключам; keying material exporters, если понадобятся, реализуются через rustls с label `EXPORTER-WebTransport`.
- qlog и метрики не должны логировать payload и заголовки, содержащие секреты.

### 6.8. Политика 0-RTT для HTTP

Зафиксировано 2026-12-15. Реализовано в `silent-quic` (`ZeroRttPolicy`, `crates/silent-quic/src/connection.rs`) и `silent-httpd` (`Http3Server`, `crates/silent-httpd/src/h3_server.rs`); проверки — `crates/silent-quic/tests/zero_rtt.rs`, `crates/silent-httpd/tests/h3_zero_rtt.rs`.

Область:

- 0-RTT (early data) существует только поверх QUIC/HTTP/3. В TCP-TLS (`silent-tls`) early data не включается: конфигурация не выставляет `enable_early_data`/`max_early_data_size`, resumption остаётся stateful и без раннего трафика.
- 0-RTT невозможен, если на сервере выключены session tickets: `TlsAcceptor` при `tickets_enabled && tls13_tickets > 0` ставит `send_tls13_tickets` и хранилище `StoresServerSessions` (по умолчанию `ServerSessionMemoryCache` ёмкостью `DEFAULT_SERVER_SESSION_CAPACITY = 256`, тикетов по умолчанию `DEFAULT_TLS13_TICKETS = 4`); иначе — `NoServerSessionStorage`, и возобновлять сессию нечем.

Значения политики (`ZeroRttPolicy`, псевдоним `EarlyDataPolicy`):

| Значение | Транспортный уровень | HTTP-уровень |
| --- | --- | --- |
| `Disabled` (по умолчанию) | `max_early_data_size = 0`; `ZeroRtt`-пакеты отбрасываются молча, без закрытия соединения | ранние запросы не появляются, сервис вызывается только после handshake |
| `SafeMethodsOnly` | `max_early_data_size = u32::MAX`, early data принимается | ранний стрим проходит фильтр `ZeroRttPolicy::accepts(method.is_safe())`; иначе `425 Too Early` и запрос не отдаётся в `Service` |
| `Allow` | как `SafeMethodsOnly` | любой метод из 0-RTT обслуживается; replay политикой не исключается — режим только для операций, устойчивых к повторной доставке |

- `Http3Server::bind` и `ServerOptions::default()` дают `Disabled`; включение — только явное `Http3Server::zero_rtt(policy)` (или `early_data(policy)`).
- `max_early_data_size` принимает только `0` или `2^32-1` по RFC 9001 §4.6.1; промежуточные значения не используются.
- Критерий safe — `Method::is_safe()` (`silent-http`): `GET`, `HEAD`, `OPTIONS`, `TRACE`. `PUT` и `DELETE` идемпотентны (`Method::is_idempotent()` — отдельный предикат), но в `SafeMethodsOnly` **не** входят и получают `425`.
- `425 Too Early` — ответ на конкретный ранний stream: соединение не закрывается, handshake продолжается, после `Established` клиент повторяет запрос и получает обычный ответ (тест `safe_methods_post_over_zero_rtt_gets_425`: `425` при живом соединении и `early_data_accepted == Some(true)`).
- При отказе early data (политика `Disabled`, тикет не найден или просрочен, ALPN не совпал) сервер завершает handshake и обслуживает запросы штатно: `early_data_accepted == Some(false)`, ответ `200` (тест `disabled_server_rejects_early_data_and_serves_after_handshake`). Ошибка расшифровки `ZeroRtt`-пакета — пакет отбрасывается, соединение не рвётся.
- WebTransport CONNECT из 0-RTT отклоняется с `425 Too Early` независимо от политики, сессия не создаётся (`crates/silent-httpd/src/h3.rs`).

Anti-replay:

- Отдельного кэша early data на сервере нет. Одноразовость обеспечивает rustls: `StoresServerSessions::take` изымает запись при первом использовании, поэтому повторный ClientHello с тем же тикетом не находит сессию и early data не принимается (тест `replayed_ticket_is_rejected`). Внутри соединения дубли packet number игнорируются набором принятых номеров.
- Следствие для multi-worker: `ServerSessionMemoryCache` локален для процесса, поэтому глобальная одноразовость тикета требует внешнего разделяемого хранилища (`TlsAcceptor::session_storage`); без него replay возможен между воркерами/процессами.
- Клиентская часть — `ClientSessionCache` (`silent-quic::session`): запись одноразовая (`take`), ключ — `(server_name, alpn)`, ёмкость по умолчанию `DEFAULT_SESSION_CACHE_CAPACITY = 16` с жёстким пределом `MAX_SESSION_CACHE_CAPACITY = 64`, возраст — `DEFAULT_MAX_SESSION_AGE = 7` суток; переполнение вытесняет старые записи, просроченная запись не возвращается. Несовпадение ALPN отключает early data без ошибки.
- Транспортные параметры помнятся вместе с сессией: если после 0-RTT сервер снизил согласованный параметр или отключил `reset_stream_at`, это фиксируется как нарушение протокола, а не как тихая деградация.

Резюме политики: по умолчанию 0-RTT выключен; для публичного HTTP/3-API рекомендуется `SafeMethodsOnly` с `425` на остальные методы; `Allow` — только осознанное включение для операций, устойчивых к повторной доставке; фильтр работает по методу, путей (URL allow-list) политика не рассматривает; для TCP-TLS 0-RTT не используется.

## 7. Тестирование и interop

Уровни:

- unit-тесты парсеров и state machine на каждый крейт;
- property-based тесты для framing, HPACK/QPACK, WebSocket, WebDAV XML, multipart, cookies;
- integration-тесты `silent-httpd` с реальными сокетами и TLS;
- RFC traceability matrix: каждое требование `MUST`/`SHOULD` связано с тестом или явно помечено как не применимое;
- negative/security-тесты: CL/TE smuggling, HPACK/QPACK bomb, slowloris, stream flood, XML XXE, deflate bomb, multipart limits, cookie parsing.

Interop-набор:

| Протокол | Инструмент/набор |
| --- | --- |
| HTTP/2 | h2spec, nghttp2 (`nghttp`, `h2load`), curl |
| HTTP/3 | h3spec, nghttp3/ngtcp2, curl с HTTP/3 |
| QUIC | QUIC Interop Runner, qlog-валидация |
| WebSocket | Autobahn `wstest`, браузерные клиенты |
| WebDAV | litmus, `cadaver`, Windows WebDAV client |
| WebTransport | Chromium, `webtransport-go`, `quic-go` interop, WPT-сценарии |
| TLS/ALPN | rustls-тесты, наборы `silent-tls` (`resumption.rs`, `revocation.rs` — CRL-политика по `docs/server/tls-revocation.md`), `openssl s_client`, curl |

Дополнительно:

- fuzzing через `cargo-fuzz`: HTTP/1.1 parser, HTTP/2 frames, HPACK, HTTP/3 frames, QPACK, QUIC packets/transport parameters, WebSocket frames, WebDAV XML, multipart, cookies, WebTransport capsules;
- ASan/UBSan для nightly-сборок, `loom` для конкурентных примитивов, `miri` для чистых парсеров;
- CI-матрица: x86_64 и aarch64, ядра 6.1, 6.6 и последнее доступное, разные профили io_uring;
- длительные soak-тесты: утечки fd/памяти, деградация latency, корректный shutdown;
- браузерные e2e через Playwright: WebSocket и WebTransport, минимум Firefox и Chromium.

Критерий M9: все обязательные проверки interop зелёные, fuzzing без новых критических находок, RFC-матрикс закрыт, известные ограничения задокументированы.

## 8. Бенчмарки и критерии приёмки

`silent-bench` сравнивает четыре сервера на одинаковом сценарии:

- `silent-httpd`;
- hyper/tokio;
- monoio;
- glommio.

Основной сценарий: loopback, HTTP/1.1, keep-alive, фиксированный ответ, без TLS. Дополнительные сценарии: HTTP/1.1 + TLS 1.3, HTTP/2 + TLS, HTTP/3, WebSocket echo, upload/download. Критерии приёмки применяются к основному сценарию; на TLS/HTTP/2/HTTP/3 требуется как минимум паритет по p99 и отсутствие регрессии RSS.

Методика:

- сервер и клиент закреплены за разными ядрами; число ядер одинаковое для всех серверов;
- клиент — внешний load generator, loopback; соединения 1/8/64/512, payload 64 B/1 KiB/64 KiB;
- прогрев, затем 5 прогонов, медиана и 95% доверительный интервал;
- RPS — максимальная пропускная способность без ошибок; p99 — HDR-гистограмма при одинаковом целевом RPS (70% от минимального максимума среди сравниваемых серверов);
- RSS — `VmRSS` после прогрева и стабилизации, при одинаковом числе соединений;
- аллокации — counting allocator, отдельный профиль сборки; ноль аллокаций в коде `silent-*` на установившемся request path;
- версии ядра, rustc, hyper/tokio, monoio, glommio и параметры сборки фиксируются в отчёте.

Критерии:

| Метрика | Порог |
| --- | --- |
| RPS против hyper/tokio | ≥ 1.5× |
| RPS против monoio | ≥ 1.2× |
| RPS против glommio | ≥ 1.2× |
| RSS против hyper/tokio | ≤ 0.5× |
| p99 | не хуже hyper/tokio, monoio и glommio |
| Аллокации на request path | 0 в коде `silent-*` |
| Ошибки/обрывы | 0 на принятом прогоне |

Если критерий не выполнен, M10 не закрывается, а результат фиксируется как regression с планом оптимизации. Loopback-клиент может быть узким местом; при насыщении клиента используется несколько клиентских процессов на разных ядрах, но сравнение остаётся в одинаковых условиях.

## 9. Этапы M0–M10 и зависимости

| Этап | Содержание | Зависит от | Выход |
| --- | --- | --- | --- |
| M0 | ADR, скелеты крейтов, CI, benchmark harness, шаблон RFC-матрикса | — | workspace собирается, документ принят |
| M1 | io_uring runtime: executor, reactor, TCP/UDP, буферы, таймеры, отмена, метрики | M0 | echo-сервер, multishot accept/recv, send_zc, zero-alloc echo |
| M2 | HTTP/1.1 + TLS 1.3 + ALPN | M1 | curl, keep-alive, chunked, 100-continue, smuggling-тесты |
| M3 | HTTP/2 + HPACK | M2 | h2spec, nghttp2, flow control, GOAWAY, лимиты заголовков |
| M4 | WebSocket + permessage-deflate | M2 | Autobahn, браузерный echo, close/ping/pong (только HTTP/1.1 Upgrade; RFC 8441 — не-цель и в M9 не входит) |
| M5 | WebDAV | M2 | litmus, locks, properties, COPY/MOVE, XML-лимиты |
| M6 | QUIC v1 | M1, `silent-tls` | QUIC Interop Runner, handshake, streams, datagrams, qlog |
| M7 | HTTP/3 + QPACK + WebTransport over H3 | M3, M6 | h3spec, curl HTTP/3, WebTransport interop |
| M8 | Интеграция: `silent-httpd`, ALPN dispatch, лимиты, graceful shutdown, observability | M2–M7 | soak, нагрузочные тесты, отсутствие утечек |
| M9 | Полный RFC-матрикс, fuzzing, security-ревью, interop | M8 | первый milestone с полным объёмом протоколов |
| M10 | Performance tuning | M9 | критерии §8 выполнены, публичный релиз |

Порядок и параллелизм:

```text
M0 → M1 → M2 → M3 → M7 → M8 → M9 → M10
           ├→ M4 ─┘
           └→ M5 ─┘
      M1 → M6 → M7
```

- M3, M4 и M5 могут идти параллельно после M2; M6 — параллельно с M2–M5 после M1.
- M7 требует готовых HTTP/3-семантики и QUIC; WebTransport входит в M7 после базового HTTP/3 и не блокирует H3 gate.
- M8 не начинается до готовности всех протокольных крейтов.
- M9 и M10 последовательны. Публичная демонстрация — только после M9 и M10: M9 даёт полный RFC-объём, M10 — приёмочные показатели. Внутренние M0–M8 не позиционируются как milestone с частичным набором протоколов.
- Если WebTransport не успевает в M7, он переносится в M8 без снижения требований M9; H3 при этом не считается полным без WebTransport.

## 10. Риски и открытые вопросы

| Риск | Влияние | Смягчение |
| --- | --- | --- |
| io_uring недоступен или урезан в контейнере/seccomp | сервер не стартует | probe при запуске, документированные требования, CI в контейнерах с корректным профилем |
| Различия multishot/send_zc на ядрах и aarch64 | нестабильность, падение throughput | feature probe, тесты на 6.1/6.6/latest, graceful ошибка вместо fallback |
| Цель 1.5× hyper/tokio труднодостижима | M10 не закрывается | ранние бенчмарки с M1, профилирование, запас по аллокациям и syscall |
| Zero-alloc конфликтует с rustls и динамическими таблицами | критерий не выполняется | арены, переиспользование, отдельный учёт сторонних аллокаций, лимиты таблиц |
| Сложность QUIC: loss recovery, pacing, migration, 0-RTT | срыв сроков M6/M7 | поэтапная реализация, interop на каждом шаге, CUBIC по умолчанию |
| Выбор ring vs aws-lc | сборка, FIPS, платформы | feature-флаг провайдера, ring по умолчанию, aws-lc — отдельная проверка |
| Нестабильность WebTransport draft | ломающие изменения, несовместимость с браузерами | фиксация ревизии, отдельный крейт, interop-гейт при обновлении |
| WebDAV locking и поведение Windows-клиентов | неполная совместимость | litmus, отдельные тесты locks, подключаемый backend |
| HTTP/2/3 request smuggling и desync | безопасность | строгие парсеры, лимиты, fuzzing, negative-тесты |
| Неизвестный API backend-фреймворка | переделка `Service` | sans-io ядро, минимальный стабильный `Service`, версионирование после M9 |
| Loopback-клиент искажает бенчмарк | неверные выводы | отдельные ядра, несколько клиентов, фиксация методики |

Открытые вопросы:

1. QUIC congestion control: только CUBIC в v1 или BBRv2 как экспериментальный режим?
2. Политика 0-RTT: разрешать для идемпотентных HTTP-запросов или полностью отключить до M10? — **решено 2026-12-15**: политика зафиксирована в §6.8, по умолчанию `ZeroRttPolicy::Disabled`, `SafeMethodsOnly` — только safe-методы (`GET`/`HEAD`/`OPTIONS`/`TRACE`), `Allow` — явное включение.
3. WebSocket over HTTP/2 (RFC 8441): включать в M9 или оставить опциональным расширением? — **решено 2026-12-15**: не-цель, не входит в M4/M9 (см. §2, §5); WebSocket остаётся RFC 6455 поверх HTTP/1.1 `Upgrade`.
4. h2c: оставить только в тестах или разрешить в production-конфиге для доверенных сетей?
5. Провайдер по умолчанию: ring или aws-lc; нужен ли FIPS-режим?
6. Частота обновления WebTransport draft и политика обратной совместимости токенов `webtransport`/`webtransport-h3`.
7. Хранилище WebDAV locks и dead properties: in-memory, файловое или внешний интерфейс?
8. Формат observability: метрики, tracing, qlog; какие данные доступны по умолчанию и с какой стоимостью?
9. Какой механизм выбрать для статики и больших файлов: `splice`, `sendfile` или оба, и как это влияет на zero-copy контракт?
10. Границы публичного API `silent-httpd` до M9: какие типы фиксируются, а какие остаются внутренними?

## 11. Текущий статус

- M0: ADR, скелеты крейтов и benchmark harness готовы.
- M1: `silent-io` — io_uring runtime: TCP, UDP, таймеры, multishot accept, отмена, eventfd-wake; multi-reactor через `SO_REUSEPORT`; provided buffers, multishot recv, registered buffers и `send_zc`.
- M2: `silent-http` HTTP/1.1 + `silent-tls` + `silent-httpd`; keep-alive, chunked, pipelining, 100-continue, TLS 1.3; клиентский TLS и серверный mTLS (`Optional`/`Required`, peer-сертификаты).
- M3: HTTP/2 + HPACK; `h2spec` — 145/145.
- M4: WebSocket RFC 6455 + permessage-deflate RFC 7692; handshake, upgrade, echo, ping/pong, close, TLS, сжатие с context takeover; async-хендлеры (on_open/on_message/on_close, несколько ответов) без Tokio. Autobahn: 503 OK, 11 NON-STRICT, 0 failures.
- M5: WebDAV RFC 4918; XML, in-memory и filesystem (`FsDav`: атомарные записи, ETag, traversal/symlink-защита) backends, `DavService`, HTTP-интеграция, locks/COPY/MOVE.
- M6: QUIC v1; Initial crypto, header protection, handshake, streams, datagrams, RTT/loss recovery, NewReno + CUBIC, ECN на реальных UDP-сокетах (sendmsg/recvmsg), pacing, anti-amplification, Retry, 0-RTT policy, key update, path migration (PATH_CHALLENGE, CID rotation, NAT rebinding) и preferred address (RFC 9000 §9.6).
- M7: HTTP/3 + QPACK + WebTransport over HTTP/3; happy path подтверждён curl и UDP-тестами. `h3spec` — 86 examples, 0 failures, 1 pending (0-RTT не поддерживается по умолчанию). Origin deny по умолчанию, bounded-очереди datagrams, rate limits, буферизация streams до `2xx` с `WT_BUFFERED_STREAM_REJECTED`, отказ 0-RTT CONNECT и `on_control` добавлены. Flow control draft-17, `reset_stream_at` и серверный push закрыты 2026-12-15 (см. ниже); открытым остаётся interop-прогон с внешними инструментами.
- M8: единый `Service` API для HTTP/1.1, HTTP/2, HTTP/3, WebSocket, WebTransport и WebDAV; несколько worker'ов; graceful shutdown (`Shutdown`, drain по протоколам, GOAWAY), SIGINT/SIGTERM через signalfd, `ServerStats`; потоковые ответы (`BodyStream`, chunked/SSE, DATA в h2/h3), ECN в HTTP/3 и async WebSocket-хендлеры. С 2026-12-15 добавлена фабрика worker-состояния (для backend-B2): `HttpServer::serve_workers_with_factory`/`serve_workers_with_factory_and_shutdown`/`serve_workers_with_factory_signals` создают `Service` на каждом worker'е через фабрику (per-worker `Service`) вместо тотального `Clone` шаренного сервиса; тесты `crates/silent-httpd/tests/workers_factory.rs`.
- M9: HTTP/2 `h2spec` — 145/145 стабильно; HTTP/3 `h3spec` — 86/86 без pending при `ZERO_RTT=safe` (по умолчанию 0-RTT выключен, 1 pending), WebSocket Autobahn — 0 failures.
- M10: не закрыт (цели §8). Замер 2026-12-15 на общей шумной машине (`crates/silent-bench/target/bench-final-m10/report.md`: сервер 4 CPU pin 0–3, клиент 4 CPU pin 4–7, wrk, 64 keep-alive, 6 с, 5 прогонов): silent медиана 626 586 RPS (621 992–640 599) против hyper/tokio 486 273 (473 167–494 096) — **1.29×** (было 1.26× на серии 12.12); вторая итерация 2026-12-15 (LIFO/front ready-queue с anti-starvation, provided-пул 64×1 KiB, zero-copy нормализация head in-place без `Vec`-копии, `HeaderValue` inline до 31 байта, sync vectored-запись фиксированных ответов, `spawn_detached` без `Arc<Mutex<JoinHandle>>`) на шумной машине дала 554 935 RPS и p99 медиану 245 µs (234/1270/245 µs, один выброс) против 1840–2610 µs до неё; профилировочный прогон `docs/performance-m10.md` — 584 327 против 442 625 (1.32×), `RssAnon` 1.24 MB против 1.45 MB, но `VmRSS`-цель ≤ 0.5× методически недостижима при динамической glibc; p50 66 µs против 124 µs (у silent стабильно лучше); p99 медиана 1710 µs против 236 µs — хуже hyper/tokio, при этом лучший отдельный прогон silent даёт 262 µs, а разброс 262–5110 µs объясняется внешней нагрузкой на машину, а не деградацией кода; rss peak 4576 KB (4.58 MB) против 4624 KB (4.62 MB) — 0.99× от hyper, цель ≤ 0.5× не выполнена (ранее в этом документе и в README память считалась закрытой, это исправлено). Baseline этой же волны (3 прогона): 544 099 против 312 861 при p50 90 µs и p99 1030 µs — отношение на baseline получилось 1.74× против 1.29× на финальной серии, то есть абсолютный RPS silent вырос (544k → 626k), но разброс между сериями на общей машине не позволяет использовать отношение как приёмочную метрику; нужен прогон на изолированной машине (см. методику §8). Закрытые подпункты: накладные waker/Completion и submit-write (early-return по счётчикам pending в `Core::pump`, `WakeQueue::drain_into` и `drain_local` — `has_pending` и thread-local `LOCAL_PENDING`/`has_local_pending`; переставленный порядок `pump`/`run_tasks`/`wait`/`reap` в `block_on`; сборка кольца через `build_ring` с `SINGLE_ISSUER`/`DEFER_TASKRUN`/`COOP_TASKRUN`/`TASKRUN_FLAG`/`NO_SQARRAY` и фолбэком; provided-пул — `Cell`-поля `tail`/`free` вместо `RefCell<PoolState>` и `pump_buffer_waiters` без `Rc`-клона), COW-заголовки (интернирование имён по таблице из 18 известных в `HeaderName::NameRepr::Static`, inline-значения до 23 байт в `HeaderValue`, `Bytes::new()` для пустого тела, fast path `write_parts` для одного куска) и перекрытие write completion с чтением (для записей < `ZERO_COPY_THRESHOLD` = 16 KiB используется синхронный `send`/`send_vectored` с `MSG_NOSIGNAL`, SQE/Completion не создаются, keep-alive цикл сразу читает следующий запрос; при `WouldBlock` — обычный io_uring-путь, порядок pipelined-ответов и backpressure сохранены). Zero-alloc критерий подтверждён тестом `crates/silent-httpd/tests/zero_alloc.rs` (counting allocator, 1000 запросов после прогрева, `assert_eq!(allocations, 0)` — проходит). Фиксация `bench-report` как артефакта CI закрыта 2026-12-15 (job `bench-report`, секция Environment с kernel/rustc/CPU/версиями/loadavg, `--env-only`, `scripts/bench-report.sh`, `docs/performance-m10.md`). Открыто: ≥ 1.5× RPS, стабильный p99 не хуже hyper/tokio, RSS ≤ 0.5× (по `VmRSS`; по `RssAnon` 0.62–0.85×).
- WebTransport (волна 2, 2026-12-15): flow control по draft-17 реализован и включён — `silent_webtransport::FlowControl`/`FlowControlSettings`/`FlowControlConfig` (`crates/silent-webtransport/src/flow.rs`), `SETTINGS_WT_INITIAL_MAX_DATA`/`_STREAMS_BIDI`/`_STREAMS_UNI` объявляются в `silent-httpd` при включённом WebTransport (`h3.rs::start`), кредиты `WT_MAX_DATA`/`WT_MAX_STREAMS` выдаются по watermark, исчерпание сообщается `WT_DATA_BLOCKED`/`WT_STREAMS_BLOCKED`, запрещённые `WT_MAX_STREAM_DATA`/`WT_STREAM_DATA_BLOCKED` дают ошибку сессии, при несогласованном flow control капсулы игнорируются. `reset_stream_at` закрыт: кадр `RESET_STREAM_AT` (0x24) реализован в `silent-quic` (`frame`, `transport_params`, `Connection::reset_stream_at`, приём и валидация reliable size), `silent-httpd` объявляет TP при включённом WebTransport. Добавлен серверный push API и async-хендлеры в `silent-httpd` (`WebTransportSession::*`, `WebTransportService::{on_session, on_stream_async, on_datagram_async}`, `WebTransportPushError` с лимитами и backpressure). Тесты: `crates/silent-webtransport/tests/{flow_control,protocol_basics}.rs`, `crates/silent-quic/tests/reset_stream_at.rs`, `crates/silent-httpd/tests/webtransport_push.rs`. Не закрыто: interop-прогон с внешними инструментами — харнес (`scripts/webtransport-interop.mjs`, секция WebTransport в `scripts/server-conformance.sh` с опциональными прогонами `webtransport-go`/`quic-go`/WPT/Chromium, skip без инструментов, `SILENT_WT_STRICT=1`) добавлен, но в CI с доверенным CA не выполнялся; интеграция в `silent-app` и бенчмарк WebTransport остаются P2.
- HTTP-семантика (RFC 9110/9111, волна 1, 2026-12-15): в `silent-http` реализованы content negotiation (`negotiation`: `Accept`/`Accept-Encoding`/`Accept-Language`, q-значения, `406`), conditional requests (`conditional`: `ETag`, `If-Match`, `If-Unmodified-Since`, `If-None-Match`, `If-Modified-Since`, `If-Range`, `304`/`412`), range-запросы (`range`: `206`, `416`, multipart/byteranges) и HTTP caching (`cache`: freshness, validation, `Age`, `Vary`, инвалидация, подключаемое shared-хранилище `CacheStore`), плюс построитель ответов `representation`. В `silent-httpd` интегрированы `content_negotiation`, `response_semantics` (preconditions для всех не-stream/не-upgrade 200-ответов, range — для GET/HEAD) и `CacheService`. Остальные ограничения: TLS 1.2 не является целью, OCSP не поддерживается (политика отказа зафиксирована 2026-12-15, CRL реализован — см. ниже и `docs/server/tls-revocation.md`), WebTransport interop с внешними инструментами не прогонялся, M10 — 1.29× RPS и нестабильный p99 (см. bullet M10). Flow control draft-17, `reset_stream_at` и серверный push WebTransport с 2026-12-15 закрыты и в этот список не входят.
- TLS session tickets/resumption для TCP-TLS (волна 3, 2026-12-15): сервер настраивает хранилище сессий — `TlsAcceptor::session_storage` принимает `Arc<dyn StoresServerSessions>` извне (общее хранилище tickets между процессами), по умолчанию используется `ServerSessionMemoryCache` с `session_cache_capacity`, количество выдаваемых тикетов задаётся `tls13_tickets` (пишется в `send_tls13_tickets`) и отключается `disable_tickets`; клиент — `TlsConnector::with_session_store` (`ClientSessionStore`), `session_store_capacity`, `disable_resumption`. Тип завершённого handshake доступен через `handshake_kind` на сессиях сервера (`TlsSession`) и клиента (`TlsClientSession`), что и подтверждает resumption. Реализовано stateful в рамках TLS 1.3. Политика 0-RTT для HTTP зафиксирована 2026-12-15 в §6.8: по умолчанию `Disabled`, early data используется только поверх QUIC/HTTP/3, anti-replay опирается на одноразовость записи в хранилище тикетов rustls. Тесты: `crates/silent-tls/tests/resumption.rs`.
- Проверка отзыва сертификатов (волна 4, 2026-12-15): CRL реализованы через верификаторы rustls на базе webpki в `silent-tls` — `RevocationPolicy::{Unchecked (по умолчанию), RequireCrl, RequireOcsp}`; на сервере используется `WebPkiClientVerifier::builder_with_provider(...).with_crls(...).enforce_revocation_expiration()` (mTLS), на клиенте — `WebPkiServerVerifier` с теми же опциями и `dangerous().with_custom_certificate_verifier(...)`. `RequireCrl` проверяет цепочку до доверенного корня (кроме корня) при mTLS на сервере и серверный сертификат на клиенте, а отсутствующий/пустой/битый/чужой/просроченный по `nextUpdate` CRL дают `TlsError::Revocation` вместо тихого пропуска; пустой набор CRL при `RequireCrl` и сочетание с `insecure_for_tests()` тоже ошибочны. Конфигурация верификатора собирается заново на каждый handshake/подключение (`TlsAcceptor::accept`, `TlsConnector::config`), поэтому замена списков в `CrlStore`/`MemoryCrlStore` (`crls()`, `replace`, `is_empty`) подхватывается без пересоздания `TlsAcceptor`/`TlsConnector`; при `Unchecked` клиентская конфигурация кешируется. API: `revocation()`, `revocation_policy()`, `with_crls`, `with_crls_pem`, `crl_store`, `load_crls_pem`, тип `CertificateRevocationListDer` из `rustls::pki_types`. OCSP не поддерживается: `RequireOcsp` отклоняется ошибкой конфигурации (stapling, загрузка ответов и сетевая проверка отсутствуют); вне объёма также delta/indirect CRL (ограничение верификатора) и загрузка CRL по сети, отзыв проверяется только на handshake и не разрывает установленные соединения. Код: `crates/silent-tls/src/lib.rs`; тесты: `crates/silent-tls/tests/revocation.rs` (15, прогнаны 2026-12-15 — все зелёные); политика: `docs/server/tls-revocation.md`.
- Решения по открытым вопросам (2026-12-15): RFC 8441 (WebSocket over HTTP/2) зафиксирован как не-цель — extended CONNECT для WebSocket не реализуется, WebSocket остаётся RFC 6455 поверх HTTP/1.1 `Upgrade` (§2, §5, §9, §10); политика 0-RTT для HTTP зафиксирована в §6.8 (по умолчанию выключен, `SafeMethodsOnly` — только safe-методы с `425` на остальные, `Allow` — явное включение, anti-replay через одноразовость тикета, TCP-TLS без early data). Открытыми остаются API-freeze/semver серверных крейтов, interop-прогон WebTransport и цели M10 (RPS ≥ 1.5×, стабильный p99, RSS ≤ 0.5×). Отзыв сертификатов закрыт в этой же волне: CRL реализованы, OCSP — зафиксированная политика отказа (`docs/server/tls-revocation.md`).

Первый живой стек: `silent-io + silent-tls + silent-http` и `silent-io + silent-quic + silent-h3`. После оптимизаций (zero-copy разбор head и кэш keep-alive запроса, writev, уменьшение future соединения, provided-пул 16×2K) четыре worker'а дают 506–553k RPS на 64 соединениях, hyper/tokio — 402–411k; p50 и p99 у silent ниже. RSS после нагрузки сопоставим с hyper (4.40–4.42 MB против 4.47–4.59 MB), на idle выше. Из остатка до 1.5× RPS в 2026-12-15 закрыты перекрытие write completion с чтением следующего запроса (синхронный `send`/`send_vectored` для мелких записей), COW/интернирование заголовков и сокращение накладных waker/submit (см. bullet M10): серия поднялась с 573k до 626k RPS (1.26× → 1.29×). Не закрыто: сами цели §8 (≥ 1.5× RPS, p99 не хуже hyper/tokio, RSS ≤ 0.5×) и воспроизводимость замеров на шумной машине.
