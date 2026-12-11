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

Серверы принимают тот же набор флагов, но `CONNECTIONS`, `REQUESTS` и `WARMUP` относятся только к `loadgen` и игнорируются.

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

`loadgen` печатает:

```text
addr=127.0.0.1:18080
connections=8 requests=100000 warmup=1000
ok=100000 errors=0 duration_ms=812.44
rps=123086
latency_us p50=58.21 p99=141.03 p999=310.77
```

## Методика

1. Замеры выполняются только по loopback (`127.0.0.1`), чтобы исключить сеть и NIC.
2. Сервер и loadgen запускаются на разных CPU через `taskset`, чтобы не конкурировать за одно ядро:
   ```bash
   taskset -c 0 ./target/release/hyper_tokio
   taskset -c 1 ./target/release/loadgen --port <port> ...
   ```
3. Перед измерением выполняется прогрев (`WARMUP`), чтобы прогреть код, аллокаторы, page cache и TCP-стеки.
4. Все серверы собираются одним `cargo build --release` с одинаковым профилем (`lto = "thin"`, `codegen-units = 1`).
5. Для каждого сервера делается несколько прогонов (`RUNS`) и берётся медиана RPS; единичный прогон на loopback шумный.
6. Частоты CPU фиксируются (например, `cpupower frequency-set -g performance`), hyper-threading и turbo по возможности отключаются.
7. RSS снимается с `/proc/<pid>/status`, поле `VmRSS`, и берётся максимум за время прогона. Это память всего процесса, включая общие страницы и стеки потоков.
8. Метрики: RPS (`ok / elapsed`), p50/p99/p999 latency в микросекундах, число ошибок, пиковый RSS.
9. Latency измеряется от записи запроса до полного чтения ответа, включая заголовки и тело. Время соединения не входит в latency, но входит в общий RPS.

## Скрипт

```bash
./crates/silent-bench/scripts/run-baseline.sh
```

Параметры скрипта:

```bash
CONNECTIONS=8 REQUESTS=200000 WARMUP=2000 RUNS=3 PIN_CPU=2 \
  ./crates/silent-bench/scripts/run-baseline.sh
```

Скрипт собирает release, по очереди поднимает `hyper_tokio`, `monoio_server` и `glommio_server`, запускает `loadgen`, снимает пиковый `VmRSS` и складывает логи в `crates/silent-bench/target/baseline-<timestamp>/`.

## Известные ограничения

- Канонический `glommio 0.9` не собирается на современных kernel headers: его vendored liburing использует `struct open_how` без `linux/openat2.h`. Поэтому зависимость подключена как `glommio = { package = "glommio-ng", version = "0.12" }` — это поддерживаемый форк с тем же API. На системах, где `glommio 0.9` собирается, достаточно заменить пакет.
- `monoio` и `glommio` требуют доступного `io_uring`. В контейнерах с запретом `io_uring` серверы завершатся при старте; скрипт пометит такой сервер как пропущенный.
- Упрощённые HTTP-серверы не поддерживают chunked body, `Expect: 100-continue`, TLS и лимиты на размер тела. Они рассчитаны на GET без тела.
- `loadgen` использует блокирующие потоки: одно соединение — один поток, запросы внутри соединения строго последовательные. Для насыщения нужного числа соединений может потребоваться больше потоков, чем ядер.
- Loopback упирается в CPU и копирование памяти задолго до сети, поэтому абсолютные RPS не переносятся на реальные сетевые условия.
- `VmRSS` включает общие страницы, thread stacks и page cache, который процесс успел коснуться; для сравнения аллокаторов нужен дополнительный анализ `smaps_rollup`.
