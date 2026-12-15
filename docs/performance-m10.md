# Производительность M10: профилирование и воспроизводимый отчёт

Дата: 2026-12-15. Область: `crates/silent-bench`, `scripts/bench-report.sh`, `.github/workflows/ci.yml`.
Production-крейты (`silent-io`, `silent-http`, `silent-httpd`) не изменялись.

## 1. Воспроизводимый bench-report в CI

Что добавлено:

- `crates/silent-bench/src/report/env.rs` — сбор окружения без новых зависимостей:
  - дата/время UTC (`generated_at_utc`);
  - kernel (`/proc/sys/kernel/osrelease`), `rustc --version`;
  - модель и число CPU (`/proc/cpuinfo`);
  - версии `hyper`, `hyper-util`, `tokio`, `monoio`, `glommio-ng`, `silent-io`, `silent-http`, `silent-httpd` из `Cargo.lock`;
  - loadavg и число running/total процессов на старте и в конце прогона;
  - `noise_status`: `isolated`, если max load1 ≤ max(1.0, 0.25 × cpu_count) на старте и конце, иначе `noisy` (добавляется предупреждение в отчёт), `unknown` если loadavg недоступен.
- `Report`/`report.json` получили поле `environment` (схема `schema_version` осталась 1, новые поля аддитивны); `report.md` — секцию `## Environment`.
- В `report.json` и `report.md` добавлены `rss_anon_start_kb`/`rss_anon_end_kb`/`rss_anon_peak_kb` (`RssAnon` из `/proc/<pid>/status`) рядом с прежним `VmRSS`; в `entries[].summary` добавлен `rss_anon_peak_kb`.
- `bench-report --env-only` — отчёт только с окружением и версиями, без `--bin` и запуска серверов.
- `scripts/bench-report.sh` — обёртка с режимами `MODE=smoke|dry-run|env-only`; в CI job `bench-report` собирает release-бинарники, запускает короткий smoke (`hyper_tokio`, 1 с, 8 соединений, встроенный `loadgen`, `CLIENT=loadgen`) с fallback на `--env-only` и прикладывает каталог отчёта через `actions/upload-artifact` (`bench-report`: `report.md`, `report.json`, логи серверов и вывод клиента).
- `hyper_tokio` теперь читает `WORKERS` (`tokio::runtime::Builder::worker_threads`), а не только число доступных CPU, поэтому сравнение при `--workers 1` честное.

## 2. Окружение и ограничения

- Машина: Intel Core i5-10400 @ 2.90 GHz, 12 CPU (6 физических ядер + HT), Linux `7.3.8-1-cachyos-bore-lto`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`.
- Зависимости: `hyper 1.13.1`, `hyper-util 0.1.22`, `tokio 1.54.1`, `monoio 0.2.4`, `glommio-ng 0.12.0`, `silent-* 0.14.0`.
- Машина общая и шумная: `loadavg` в ходе замеров менялся от **~56** (начало) до **~2–9** (конец). Все замеры помечены `noise_status: noisy` (порог 3.0 для 12 CPU). Это главная причина разброса RPS/p99 между сериями (например, один и тот же код дал 391k и 584k RPS).
- `perf record` недоступен: `perf_event_paranoid=2` (EPERM на `perf_event_open`). Использованы `strace -c -f`, `/proc/<pid>/status`, `/proc/<pid>/task/*/stat`, `/proc/<pid>/smaps`, `perf stat -p` (software `task-clock`), замеры через `bench-report`/`wrk`/`loadgen` и анализ кода.
- `io_uring` доступен; замеры `monoio`/`glommio` не проводились (фокус на `silent_httpd` vs `hyper_tokio`), их сборка/запуск зависит от прав io_uring.

## 3. Результаты

### 3.1 Сравнительный прогон `bench-report`

Артефакт: `crates/silent-bench/target/bench-profile-m10/report.{md,json}`.
Параметры: `wrk`, 4 worker, 64 keep-alive соединения, 4 с, 3 прогона, `taskset` сервер 0–3, клиент 4–7, `wrk -t4 -c64 --latency`.

| binary | rps median | rps min/max | p50, µs | p99, µs | rss_peak_kb | rss_anon_peak_kb |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| silent_httpd | 584 327 | 579 086 / 588 643 | 68 | 1 500 | 4 540 | 1 224–1 236 |
| hyper_tokio | 442 625 | 408 970 / 452 312 | 130 | 900 | 4 644 | 1 408–1 452 |

- RPS: silent/hyper = **1.32×** (цель ≥ 1.5× не достигнута), p50 лучше в 1.9×.
- p99: silent хуже hyper (1 500 против 900 µs), хотя отдельные ранние прогоны давали 255–704 µs у silent; на шумной машине p99 не является стабильной метрикой.
- RSS: `VmRSS` 4 540 против 4 644 KB (0.98×), `RssAnon` 1 236 против 1 452 KB (0.85×). Цель ≤ 0.5× не достигнута.

### 3.2 Syscall-профиль (`strace -c -f`, 5 000 запросов + 500 warmup, 8 соединений)

| syscall | silent_httpd | hyper_tokio |
| --- | ---: | ---: |
| send/write | 5 500 `sendto` | 5 500 `writev` |
| recv | 0 (`io_uring` multishot + provided buffers) | 5 508 `recvfrom` |
| event loop | 696 `io_uring_enter` | 1 053 `epoll_wait` |
| синхронизация | 0 `futex` | 2 531 `futex` |
| всего syscalls на запрос (без accept/startup) | ~1.13 | ~2.65 |

Вывод: silent уже близок к теоретическому минимуму — 1 `sendto` на ответ (fast-path `TcpStream::try_send` в `crates/silent-io/src/tcp/stream.rs`) и ~0.13 `io_uring_enter` на запрос; чтение идёт через provided buffers без syscall. Дальнейшее сокращение syscalls в keep-alive HTTP/1.1 с последовательными запросами практически невозможно (каждый ответ требует отправки).

### 3.3 CPU-время и аллокации

- По `/proc/<pid>/task/*/stat` при 4 worker'ах на 3 с нагрузки: silent — 4 worker'а, utime ~40 тиков, stime ~150 тиков каждый (~79% kernel); hyper — utime ~62, stime ~141 (~69% kernel). Сервер потребляет ~2.5 из 4 выделенных CPU, то есть часть времени простаивает (клиент/сеть/очереди), а не упирается в 100% CPU.
- `crates/silent-httpd/tests/zero_alloc.rs` подтверждает 0 аллокаций на keep-alive request path; в `bench-report` рост `RssAnon` после нагрузки (196–252 KB → 1 224 KB у silent) — это в основном пулы/кольца/стеки/futures соединений, а не per-request аллокации.
- В `RecvSlot::push_data` (`crates/silent-io/src/tcp/recv.rs`) есть spill-ветка `buffer[..len].to_vec()` при переполнении очереди чанков (≥16 чанков); под burst-нагрузкой она может давать аллокации в обход zero-alloc теста. Spill ограничен 256 KB на соединение, но его стоит покрыть отдельным counting-allocator тестом под pipelining/большим телом.

### 3.4 Что реально измеряет RSS

`smaps` после нагрузки (4 worker, 64 соединения):

| компонент | silent_httpd | hyper_tokio |
| --- | ---: | ---: |
| `RssFile` (libc ~1.5 MB, бинарник, ld, ld.so.cache) | ~3.3 MB | ~3.2 MB |
| `RssAnon` (idle → loaded) | 292 → 1 244 KB | 360 → 2 012 KB |
| `VmRSS` (idle → loaded) | 3 544 → 4 544 KB | 3 276 → 5 180 KB |

- `bench-report` измеряет `VmRSS` (process-wide, включая file-backed страницы разделяемых библиотек и самого бинарника), сэмплером раз в 50 мс; `RssAnon` добавлен как вторая метрика.
- Критерий «RSS ≤ 0.5× hyper 4.6 MB» (≈2.3 MB) **недостижим при динамической линковке glibc**: только `RssFile` (libc + ld + бинарник `silent_httpd` 2.49 MB text против 0.79 MB у hyper) даёт ~3.3 MB > 2.3 MB. Даже при `RssAnon = 0` порог по `VmRSS` не выполняется.
- По `RssAnon` silent сейчас 0.62–0.85× hyper (цель ≤ 0.5× тоже не выполнена, но разрыв гораздо меньше и реалистичнее).
- Чтобы приблизиться к ≤ 0.5×: (а) статическая сборка (musl) и/или feature-gating `silent-httpd` (сейчас в бинарник hello-world попадает ~2.4 MB text из-за h2/h3/tls/webtransport/dav в одном крейте) уберут ~2–2.5 MB file/private pages; (б) уменьшить anon-память: provided-пул 16×2 KiB на worker, кольца io_uring (128 entries), стеки worker'ов; (в) в методике §8 зафиксировать, что RSS сравнивается по `RssAnon` либо на статически слинкованных бинарниках.

## 4. Узкие места и рекомендации (по убыванию вклада)

1. **Хвост p99: FIFO ready-queue планировщика (`crates/silent-io/src/runtime.rs`, `Scheduler::push_ready`/`pop_ready`).**
   Задачи, разбуженные I/O-завершением, встают в конец `VecDeque`. При 64 соединениях на 4 worker'а (~16 на worker) запрос соединения может ждать обработки до 15 других соединений: оценка `16 × 68 µs ≈ 1.1 ms`, что совпадает с наблюдаемым p99 ~1.2–1.5 ms при p50 68 µs. У tokio есть LIFO-slot, который снижает этот хвост.
   Рекомендация: добавить LIFO-слот (один «последний разбуженный» task) или `push_front` для задач, разбуженных I/O-completion, с защитой от starvation (через N итераций — в конец). Ожидаемый эффект: снижение p99 при 64+ соединениях без изменения RPS; проверить на 16/64/128 соединениях.

2. **Пул provided-буферов (`crates/silent-io/src/provided.rs`: `BUFFER_COUNT = 16`, `BUFFER_SIZE = 2 KiB`).**
   16 буферов на worker — ровно столько же, сколько соединений на worker при 64/4; при неравномерном распределении `SO_REUSEPORT` или всплеске очередь ждёт освобождения буфера (`pump_buffer_waiters`), что даёт tail-задержки и `ENOBUFS`. Запрос hello — 68 байт, 2 KiB на буфер избыточны.
   Рекомендация: сделать размер пула зависимым от числа соединений (например, 64 буфера) или динамически расширяемым; уменьшить `BUFFER_SIZE` до 512 B–1 KiB (с spill для крупных заголовков). Цена: ~128 KB anon на worker при 64×2 KiB, поэтому балансировать с RSS-целью (например, 64×1 KiB = 64 KB/worker). Ожидаемый эффект: стабильный p99 при ≥64 соединениях.

3. **Неравномерность `SO_REUSEPORT` между worker'ами (`crates/silent-httpd/src/server.rs`, `serve_workers_*`).**
   Каждый worker создаёт свой listener с `SO_REUSEPORT`; ядро хеширует 4-tuple, при 64 соединениях возможен перекос (часть worker'ов простаивает, часть держит 20+ соединений — усиливает п.1–2).
   Рекомендация: для сравнения фиксировать/логировать распределение соединений по worker'ам (добавить счётчик в отчёт/`ServerStats`) либо использовать один listener с multishot accept и балансировкой по worker'ам (например, round-robin через каналы/SQE).

4. **Планирование и цена мелких futures (`crates/silent-io/src/runtime.rs`, `http1.rs`).**
   `Core::spawn` аллоцирует `Box::pin(future)` на соединение и `Arc<Mutex<JoinState>>` (на соединение, не на запрос — ок), но `poll_task` делает несколько borrow/`take_for_poll`/`put`, а `wake_task` — `borrow_mut` на каждый wake. При ~1.1 syscall/req и ~0.9 µs user/req основной user-вклад — парсинг/сериализация и state machine, а не аллокации. Рекомендация: убрать промежуточный `Vec<WakeKey>`/повторные borrow в горячем цикле (например, локальный буфер готовых задач без `RefCell` на каждую итерацию), профилировать `silent-http` decode/encode микробенчмарком без syscalls (loopback-замеры этого не видят). Потенциал: 5–15% RPS.

5. **Размер бинарника и file-backed страницы (`silent-httpd`).**
   `silent_httpd` text 2.43 MB против 0.79 MB у `hyper_tokio`; основная часть RSS — `RssFile` (libc 1.5 MB + бинарник 1.2 MB). Рекомендация: feature-gating h2/h3/tls/webtransport/dav в `silent-httpd` (hello-world сборка без них) или вынос в отдельные крейты; это уменьшит `VmRSS` на ~0.5–1 MB и частично закроет RSS-разрыв.

6. **Методика замеров и шум.**
   На общей машине с loadavg 20–56 числа не воспроизводимы; `bench-report` теперь это фиксирует (`environment.noise_status`). Для приёмки M10 нужен прогон на изолированной машине (loadavg < 1 на 12 CPU), желательно с `cpupower frequency-set -g performance`, отключённым turbo/HT, 5 прогонов и 95% ДИ. Также стоит добавить в отчёт per-worker CPU/распределение соединений и `VmHWM`.

## 5. Проверка

- `cargo test -p silent-bench` — все тесты проходят (добавлены тесты парсинга loadavg, UTC-даты, версий `Cargo.lock`, классификации шума и `--env-only`).
- `cargo clippy -p silent-bench --all-targets -- -D warnings` — чисто.
- `cargo fmt -p silent-bench -- --check` — чисто.
- `.github/workflows/ci.yml` провалидирован `python3 -c "import yaml; yaml.safe_load(...)"`.
