# silent-bench

Стенд для сравнения будущего `silent-io` сервера с hyper/tokio, monoio и glommio на одинаковом hello-world сценарии.

## Бинарники

| Бинарник | Стек | Описание |
| --- | --- | --- |
| `hyper_tokio` | hyper 1 + tokio | HTTP/1.1 сервер на `hyper::server::conn::http1` |
| `monoio_server` | monoio | Минимальный HTTP/1.1 поверх `monoio::net::TcpListener` |
| `glommio_server` | glommio | Минимальный HTTP/1.1 поверх `glommio::net::TcpListener` |
| `silent_httpd` | silent-io + silent-http | HTTP/1.1 на собственном io_uring runtime |
| `loadgen` | std | Многопоточный keep-alive load generator без Tokio |
| `bench-report` | std | Оркестратор сравнительного отчёта: серверы, нагрузка, медианы, RSS |

Все серверы отвечают одинаково:

```http
HTTP/1.1 200 OK
content-type: text/plain
content-length: 5
connection: keep-alive

hello
```

Hyper добавляет заголовок `date`; на семантику ответа это не влияет.

## Параметры

Параметры задаются переменными окружения или CLI-флагами. CLI имеет приоритет над окружением.

| Переменная | Флаг | По умолчанию | Назначение |
| --- | --- | --- | --- |
| `ADDR` | `--addr` | `127.0.0.1` | Адрес прослушивания/подключения |
| `PORT` | `--port` | `0` у серверов, `8080` у loadgen | Порт; `0` означает выбрать свободный |
| `CONNECTIONS` | `--connections` | `16` у loadgen | Число keep-alive соединений |
| `REQUESTS` | `--requests` | `100000` у loadgen | Число измеряемых запросов |
| `WARMUP` | `--warmup` | `1000` у loadgen | Число прогревочных запросов |
| `WORKERS` | `--workers` | `1` | Число worker-потоков `silent_httpd` и `worker_threads` у `hyper_tokio`; остальные серверы одноточночные |
| `DURATION` | `--duration` | нет у loadgen | Длительность замера в секундах; у loadgen заменяет `REQUESTS` |

Серверы принимают тот же набор флагов, но `CONNECTIONS`, `REQUESTS` и `WARMUP` относятся только к `loadgen` и игнорируются. `WORKERS` учитывают `silent_httpd` и `hyper_tokio` (как `Builder::worker_threads` у tokio).

Сервер печатает фактический адрес в stdout:

```text
listening on 127.0.0.1:43127
```

## Запуск

```bash
cargo build -p silent-bench --release --bins

PORT=18080 ./target/release/hyper_tokio
./target/release/loadgen --addr 127.0.0.1 --port 18080 --connections 8 --requests 100000 --warmup 1000
```

Один сервер через переменные окружения:

```bash
ADDR=127.0.0.1 PORT=0 CONNECTIONS=8 REQUESTS=100000 WARMUP=1000 \
  ./target/release/monoio_server
```

`silent_httpd` на нескольких ядрах через `SO_REUSEPORT`:

```bash
ADDR=127.0.0.1 PORT=18080 WORKERS=4 ./target/release/silent_httpd
./target/release/loadgen --addr 127.0.0.1 --port 18080 --connections 64 --requests 200000 --warmup 2000
```

Каждый worker создаёт собственный `Runtime` и listener с `SO_REUSEPORT`; ядро распределяет входящие соединения по хешу адресов и портов. Для сравнения с `hyper_tokio` используйте одинаковые `CONNECTIONS`/`REQUESTS` и не привязывайте multi-worker сервер к одному CPU через `PIN_CPU`.

`loadgen` печатает:

```text
addr=127.0.0.1:18080
connections=8 requests=100000 warmup=1000
ok=100000 errors=0 duration_ms=812.44
rps=123086
latency_us p50=58.21 p99=141.03 p999=310.77
```

С `--duration` loadgen работает заданное время вместо фиксированного числа запросов:

```bash
./target/release/loadgen --port 18080 --connections 16 --duration 10 --warmup 1000
```

## Сравнительный отчёт `bench-report`

`bench-report` запускает серверы по очереди, чередует их по прогонам (A/B/A/B), снимает пиковый RSS и пишет `report.md` и `report.json`. Один прогон — это старт сервера, ожидание строки `listening on ...`, нагрузка, остановка по `SIGTERM` и `wait`.

```bash
cargo build --release -p silent-bench --bins

./target/release/bench-report \
  --bin silent_httpd=./target/release/silent_httpd \
  --bin hyper_tokio=./target/release/hyper_tokio \
  --bin monoio_server=./target/release/monoio_server \
  --bin glommio_server=./target/release/glommio_server \
  --runs 3 --connections 16 --duration 10 --workers 1 \
  --pin-server 2 --pin-client 4,5 \
  --out target/bench-$(date +%Y%m%d-%H%M%S)
```

| Флаг | По умолчанию | Назначение |
| --- | --- | --- |
| `--bin name=path` | обязателен | Сервер для замера; флаг повторяемый |
| `--runs N` | `3` | Число прогонов на каждый сервер |
| `--addr IP` | `127.0.0.1` | Адрес прослушивания серверов |
| `--port PORT` | `0` | Порт; `0` — свободный у каждого старта |
| `--connections N` | `16` | Keep-alive соединений у клиента |
| `--duration SECS` | `10` | Длительность одного замера |
| `--workers N` | `1` | `WORKERS` для сервера |
| `--warmup N` | `1000` | Warmup встроенного loadgen |
| `--pin-server CPUS` | нет | `taskset -c` для сервера, например `0` или `0-3` |
| `--pin-client CPUS` | нет | `taskset -c` для клиента нагрузки |
| `--client auto\|wrk\|loadgen` | `auto` | `auto` берёт `wrk`, если он есть в `PATH`, иначе `loadgen` |
| `--threads N` | `min(4, connections)` | Потоки `wrk` |
| `--loadgen PATH` | рядом с `bench-report` | Путь к встроенному клиенту |
| `--timeout SECS` | `10` | Ожидание `listening on ...` |
| `--out DIR` | `target/bench-<unix>` | Каталог отчёта |
| `--dry-run` | выключен | Только старт/стоп серверов, без нагрузки |

`wrk` вызывается с `--latency`; RPS и p50/p99 берутся из его вывода. Если `wrk` недоступен, `auto` переключается на `loadgen`: RPS и p50/p99 в микросекундах, p999 в отчёт не попадает. Если поля нет, в таблице будет `n/a`.

Пример `report.md` (числа зависят от машины):

```markdown
| binary | workers | rps median | rps min | rps max | p50, µs | p99, µs | rss_peak_kb | runs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| silent_httpd | 1 | 164547 | 131105 | 197989 | 94.5 | 492.5 | 3596 | 2/2 |
| hyper_tokio | 1 | 190445 | 161701 | 219190 | 62.5 | 1460.0 | 4688 | 2/2 |
| monoio_server | 1 | 142521 | 118244 | 166797 | 99.5 | 1501.5 | 2876 | 2/2 |
| glommio_server | 1 | 116218 | 107672 | 124764 | 130.0 | 978.5 | 13800 | 2/2 |
```

`report.json` содержит `config`, `environment`, `warnings`, `entries[].runs[]` (включая `rss_start_kb`, `rss_end_kb`, `rss_peak_kb` и `rss_anon_start_kb`, `rss_anon_end_kb`, `rss_anon_peak_kb` из `/proc/<pid>/status`) и `entries[].summary` с `rps_median/min/max`, `p50_us_median`, `p99_us_median`, `rss_peak_kb`, `rss_anon_peak_kb`, `successful_runs`, `total_runs`. `environment` фиксирует время UTC, kernel (`/proc/sys/kernel/osrelease`), `rustc --version`, модель и число CPU (`/proc/cpuinfo`), версии hyper/hyper-util/tokio/monoio/glommio/silent-* из `Cargo.lock`, loadavg на старте и в конце и классификацию `noise_status` (`isolated`/`noisy`/`unknown`: max load1 ≤ 0.25 × cpu_count, но не меньше 1.0). Ошибки старта или нагрузки попадают в `message` и `## Notes` отчёта, а не роняют весь запуск; при этом сам процесс завершится с ненулевым кодом, если хотя бы один сервер упал или часть прогонов не удалась. Логи серверов и сырой вывод клиента сохраняются рядом с отчётом.

Отчёт с метаданными окружения без запуска серверов (для CI/аудита окружения):

```bash
./target/release/bench-report --env-only --out target/bench-env
```

Обёртка для CI и локальных smoke-прогонов (`MODE=smoke|dry-run|env-only`, `BINS`, `RUNS`, `DURATION`, `CONNECTIONS`, `OUT_DIR`):

```bash
MODE=smoke BINS="hyper_tokio" RUNS=1 DURATION=1 CONNECTIONS=8 CLIENT=loadgen \
  ./scripts/bench-report.sh
```

Проверка парсеров, статистики, форматов и жизненного цикла процессов:

```bash
cargo test -p silent-bench
```

## Методика

1. Замеры выполняются только по loopback (`127.0.0.1`), чтобы исключить сеть и NIC.
2. Сервер и loadgen запускаются на разных CPU через `taskset`, чтобы не конкурировать за одно ядро:
   ```bash
   taskset -c 0 ./target/release/hyper_tokio
   taskset -c 1 ./target/release/loadgen --port <port> ...
   ```
3. Перед измерением встроенный `loadgen` выполняет прогрев (`WARMUP`), чтобы прогреть код, аллокаторы, page cache и TCP-стеки; `wrk` прогревается первыми запросами внутри своего замера.
4. Все серверы собираются одним `cargo build --release` с одинаковым профилем (`lto = "thin"`, `codegen-units = 1`).
5. Для каждого сервера делается несколько прогонов (`RUNS`) и берётся медиана RPS; единичный прогон на loopback шумный. `bench-report` чередует серверы по прогонам, чтобы дрейф машины не накапливался на одном бинарнике.
6. Частоты CPU фиксируются (например, `cpupower frequency-set -g performance`), hyper-threading и turbo по возможности отключаются.
7. RSS снимается с `/proc/<pid>/status`, поле `VmRSS`, сэмплером каждые 50 мс; в отчёт попадают значение сразу после `listening on`, значение перед остановкой и максимум за прогон. Это память всего процесса, включая общие страницы и стеки потоков.
8. Метрики: RPS, p50/p99 latency в микросекундах, число ошибок, пиковый RSS; в отчёте — медиана и min/max по прогонам.
9. Latency измеряется от записи запроса до полного чтения ответа, включая заголовки и тело. Время соединения не входит в latency, но входит в общий RPS.

## Скрипты

Сравнительный отчёт с дефолтным набором (`silent_httpd`, `hyper_tokio`, `monoio_server`, `glommio_server`), `RUNS=3`:

```bash
./crates/silent-bench/scripts/compare.sh
```

Параметры через переменные окружения:

```bash
RUNS=5 DURATION=10 CONNECTIONS=64 WORKERS=4 \
PIN_SERVER=2 PIN_CLIENT=4,5 CLIENT=wrk \
  ./crates/silent-bench/scripts/compare.sh
```

Скрипт собирает release, передаёт бинарники в `bench-report` и складывает `report.md`, `report.json`, логи серверов и вывод клиента в `crates/silent-bench/target/bench-<timestamp>/` (каталог можно переопределить через `OUT_DIR`). `BINS` переопределяет список имён, `DRY_RUN=1` проверяет только старт/стоп.

Старый одиночный прогон оставлен без изменений:

```bash
./crates/silent-bench/scripts/run-baseline.sh
CONNECTIONS=8 REQUESTS=200000 WARMUP=2000 RUNS=3 PIN_CPU=2 \
  ./crates/silent-bench/scripts/run-baseline.sh
```

`run-baseline.sh` использует `loadgen` с фиксированным `REQUESTS` и пишет сырые логи в `crates/silent-bench/target/baseline-<timestamp>/`.

## Известные ограничения

- Канонический `glommio 0.9` не собирается на современных kernel headers: его vendored liburing использует `struct open_how` без `linux/openat2.h`. Поэтому зависимость подключена как `glommio = { package = "glommio-ng", version = "0.12" }` — это поддерживаемый форк с тем же API. На системах, где `glommio 0.9` собирается, достаточно заменить пакет.
- `monoio` и `glommio` требуют доступного `io_uring`. В контейнерах с запретом `io_uring` серверы завершатся при старте; скрипт пометит такой сервер как пропущенный.
- Упрощённые HTTP-серверы не поддерживают chunked body, `Expect: 100-continue`, TLS и лимиты на размер тела. Они рассчитаны на GET без тела.
- `loadgen` использует блокирующие потоки: одно соединение — один поток, запросы внутри соединения строго последовательные. Для насыщения нужного числа соединений может потребоваться больше потоков, чем ядер.
- Loopback упирается в CPU и копирование памяти задолго до сети, поэтому абсолютные RPS не переносятся на реальные сетевые условия.
- `VmRSS` включает общие страницы, thread stacks и page cache, который процесс успел коснуться; `RssAnon` отражает только приватные анонимные страницы. На динамически слинкованном glibc-бинарнике `RssFile` (libc, ld, сам бинарник) занимает ~3 МБ у обоих серверов, поэтому порог RSS ≤ 0.5× по `VmRSS` сравним с общей памятью динамического линкера; анализируйте в паре с `rss_anon_peak_kb` (см. `docs/performance-m10.md`).
- `bench-report` снимает `VmRSS`/`RssAnon` сэмплером каждые 50 мс, поэтому пик короче 50 мс может не попасть в отчёт; для точного пика смотрите `VmHWM`/`RssAnon` в `/proc/<pid>/status`.
- `SO_REUSEPORT` распределяет соединения по хешу четвёрки адресов и портов, а не по нагрузке. При малом числе долгоживущих keep-alive соединений (`CONNECTIONS < WORKERS`) часть worker'ов может простаивать; для равномерной загрузки нужно заметно больше соединений, чем worker'ов.
- При `WORKERS > 1` не используйте `PIN_CPU` для сервера: `taskset` прижмёт все worker-потоки к одному ядру и обесценит замер масштабирования.
- `bench-report` использует `wrk`, если он установлен; иначе — встроенный `loadgen`. Это разные клиенты с разной моделью соединений и разным числом потоков, поэтому сравнивайте только отчёты, снятые одним клиентом. У `wrk` латентность считается по гистограмме самих потоков нагрузки, у `loadgen` — от записи запроса до полного чтения ответа.
- `--pin-server`/`--pin-client` работают только при наличии `taskset`; при `WORKERS > 1` пиннинг сервера, как и в `run-baseline.sh`, прижимает все worker-потоки к указанным CPU. Не пинните сервер и клиент на одни и те же ядра.
- Loopback-замеры чувствительны к частотам CPU, turbo, соседним процессам и версии ядра. Абсолютные RPS и p99 не переносятся на реальную сеть; для сравнения используйте медианы и разброс min/max из одного отчёта.
- Порт `0` даёт каждому прогону новый порт. При фиксированном порте повторный старт может упереться в `TIME_WAIT` или в ещё не освобождённый сокет; `bench-report` сообщит ошибку старта в отчёт, но не будет ждать бесконечно.
