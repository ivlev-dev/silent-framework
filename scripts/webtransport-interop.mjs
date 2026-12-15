import { launchBrowser } from "./lib/browser.mjs";

const USAGE = [
  "Usage: node scripts/webtransport-interop.mjs --url <https://host:port/> [options]",
  "",
  "  --url        WebTransport endpoint (env WT_URL)",
  "  --page       page URL used to get a secure context (env WT_PAGE_URL, defaults to --url)",
  "  --origin     origin the server is expected to allow (env WT_ORIGIN, default https://localhost)",
  "  --cert-hash  base64 SHA-256 of the server SPKI (env WT_CERT_HASH)",
  "  --timeout    per-step timeout in milliseconds (env WT_TIMEOUT_MS, default 10000)",
  "  --help       show this help",
  "",
  "Exit codes: 0 ok, 1 failure, 2 skipped (browser, playwright-core or WebTransport API unavailable).",
].join("\n");

function errorText(error) {
  return error instanceof Error ? error.message : String(error);
}

function parseArgs(argv, env) {
  const values = {
    help: false,
    url: env.WT_URL ?? "",
    page: env.WT_PAGE_URL ?? "",
    origin: env.WT_ORIGIN ?? "https://localhost",
    certHash: env.WT_CERT_HASH ?? "",
    timeout: Number(env.WT_TIMEOUT_MS ?? "10000"),
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--help" || arg === "-h") {
      values.help = true;
      continue;
    }
    index += 1;
    const value = argv[index];
    if (value === undefined) {
      throw new Error(`${arg}: отсутствует значение`);
    }
    if (arg === "--url") {
      values.url = value;
    } else if (arg === "--page") {
      values.page = value;
    } else if (arg === "--origin") {
      values.origin = value;
    } else if (arg === "--cert-hash") {
      values.certHash = value;
    } else if (arg === "--timeout") {
      values.timeout = Number(value);
    } else {
      throw new Error(`неизвестный аргумент: ${arg}`);
    }
  }
  if (!Number.isFinite(values.timeout) || values.timeout <= 0) {
    throw new Error(`--timeout/WT_TIMEOUT_MS должен быть положительным числом мс: ${String(values.timeout)}`);
  }
  return values;
}

function decodeCertHash(value) {
  const bytes = Buffer.from(value, "base64");
  if (bytes.length !== 32) {
    throw new Error(`WT_CERT_HASH/--cert-hash: ожидался base64 SHA-256 (32 байта), получено ${String(bytes.length)}`);
  }
  return Array.from(bytes);
}

async function runInPage({ target, hashes, timeoutMs }) {
  const warnings = [];
  if (typeof globalThis.WebTransport !== "function") {
    return {
      ok: false,
      stage: "api",
      error: "WebTransport недоступен в этом браузере (нужен Chromium)",
      origin: globalThis.location.origin,
    };
  }
  const withTimeout = (promise, label) =>
    Promise.race([
      promise,
      new Promise((_, reject) => {
        globalThis.setTimeout(
          () => reject(new Error(`${label}: таймаут ${String(timeoutMs)} мс`)),
          timeoutMs,
        );
      }),
    ]);
  const options =
    hashes.length > 0
      ? {
          serverCertificateHashes: [
            { algorithm: "sha-256", value: new Uint8Array(hashes) },
          ],
        }
      : {};
  const transport = new WebTransport(target, options);
  try {
    await withTimeout(transport.ready, "ready");
  } catch (error) {
    return {
      ok: false,
      stage: "ready",
      error: `сессия не открыта: ${error instanceof Error ? error.message : String(error)}`,
      origin: globalThis.location.origin,
    };
  }
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  let streamEcho = null;
  try {
    const stream = await withTimeout(
      transport.createBidirectionalStream(),
      "createBidirectionalStream",
    );
    const writer = stream.writable.getWriter();
    await withTimeout(writer.write(encoder.encode("silent-wt-stream")), "stream write");
    await withTimeout(writer.close(), "stream close");
    const reader = stream.readable.getReader();
    const chunks = [];
    let total = 0;
    while (total < 4096) {
      const read = await withTimeout(reader.read(), "stream read");
      if (read.done) {
        break;
      }
      chunks.push(...read.value);
      total += read.value.length;
    }
    streamEcho = decoder.decode(new Uint8Array(chunks));
  } catch (error) {
    return {
      ok: false,
      stage: "stream",
      error: `bidirectional stream echo: ${error instanceof Error ? error.message : String(error)}`,
      origin: globalThis.location.origin,
      warnings,
    };
  }
  let datagramEcho = null;
  try {
    const datagrams = transport.datagrams;
    const reader = datagrams.readable.getReader();
    const writer = datagrams.writable.getWriter();
    await withTimeout(
      writer.write(encoder.encode("silent-wt-datagram")),
      "datagram write",
    );
    const read = await withTimeout(reader.read(), "datagram read");
    if (read.done) {
      throw new Error("datagram-поток закрыт без ответа");
    }
    datagramEcho = decoder.decode(read.value);
  } catch (error) {
    warnings.push(`datagram echo не получен: ${error instanceof Error ? error.message : String(error)}`);
  }
  try {
    await withTimeout(
      (async () => {
        await transport.close();
        await transport.closed;
      })(),
      "close",
    );
  } catch (error) {
    warnings.push(`close: ${error instanceof Error ? error.message : String(error)}`);
  }
  const streamOk = streamEcho === "silent-wt-stream";
  const datagramOk = datagramEcho === "silent-wt-datagram";
  if (!datagramOk && warnings.length === 0) {
    warnings.push(`datagram echo вернул не тот ответ: ${String(datagramEcho)}`);
  }
  return {
    ok: streamOk,
    stage: "done",
    streamOk,
    streamEcho,
    datagramOk,
    datagramEcho,
    warnings,
    origin: globalThis.location.origin,
  };
}

async function main() {
  let options;
  try {
    options = parseArgs(process.argv.slice(2), process.env);
  } catch (error) {
    console.error(`webtransport-interop: ${errorText(error)}`);
    console.error(USAGE);
    return 1;
  }
  if (options.help) {
    console.log(USAGE);
    return 0;
  }
  if (options.url === "") {
    console.error("webtransport-interop: требуется --url или WT_URL");
    console.error(USAGE);
    return 1;
  }
  let target;
  try {
    target = new URL(options.url);
  } catch {
    console.error(`webtransport-interop: некорректный URL: ${options.url}`);
    return 1;
  }
  if (target.protocol !== "https:") {
    console.error(`webtransport-interop: WebTransport требует https://, получено ${target.protocol}`);
    return 1;
  }
  let hashes = [];
  if (options.certHash !== "") {
    try {
      hashes = decodeCertHash(options.certHash);
    } catch (error) {
      console.error(`webtransport-interop: ${errorText(error)}`);
      return 1;
    }
  }
  const browserName = (process.env.SILENT_WT_BROWSER ?? "chromium").trim().toLowerCase();
  if (browserName !== "chromium") {
    console.log(
      `webtransport-interop: WebTransport поддерживается только Chromium, выбран "${browserName}" — результат может быть skip`,
    );
  }
  let launched;
  try {
    launched = await launchBrowser(browserName);
  } catch (error) {
    console.log(`webtransport-interop: браузер недоступен, пропуск: ${errorText(error)}`);
    return 2;
  }
  const pageUrl = options.page !== "" ? options.page : options.url;
  console.log(
    `webtransport-interop: ${browserName} (${launched.executablePath}), page ${pageUrl} -> ${target.href}, ожидаемый origin сервера: ${options.origin}`,
  );
  let exitCode = 1;
  try {
    const context = await launched.browser.newContext({ ignoreHTTPSErrors: true });
    const page = await context.newPage();
    const pageErrors = [];
    page.on("pageerror", (error) => pageErrors.push(error.message));
    const response = await page.goto(pageUrl, {
      waitUntil: "domcontentloaded",
      timeout: options.timeout,
    });
    if (response === null) {
      throw new Error(`страница ${pageUrl} не отвечает`);
    }
    if (response.status() >= 400) {
      console.log(`webtransport-interop: страница ответила ${String(response.status())} — продолжаем`);
    }
    const result = await page.evaluate(runInPage, {
      target: target.href,
      hashes,
      timeoutMs: options.timeout,
    });
    if (result.origin !== options.origin) {
      console.log(
        `webtransport-interop: фактический origin страницы ${result.origin} (не ${options.origin}) — сервер должен принимать именно его`,
      );
    }
    for (const warning of result.warnings ?? []) {
      console.log(`webtransport-interop: ${warning}`);
    }
    if (result.stage === "api") {
      console.log(`webtransport-interop: пропуск — ${result.error}`);
      exitCode = 2;
    } else if (result.ok) {
      console.log(
        `webtransport-interop: ok — stream echo ${result.streamOk ? "pass" : "fail"}, datagram echo ${result.datagramOk ? "pass" : "fail"}`,
      );
      exitCode = 0;
    } else if (result.stage === "ready") {
      console.error(
        `webtransport-interop: FAIL на этапе ready: ${result.error ?? ""}`,
      );
      console.error(
        "webtransport-interop: подсказка — свежие сборки Chromium могут игнорировать serverCertificateHashes и ignoreHTTPSErrors для QUIC; серверу нужен сертификат, доверенный системными корневыми сертификатами браузера",
      );
      exitCode = 1;
    } else {
      console.error(
        `webtransport-interop: FAIL на этапе ${result.stage}: ${result.error ?? ""} stream=${String(result.streamEcho)} datagram=${String(result.datagramEcho)}`,
      );
      exitCode = 1;
    }
    if (pageErrors.length > 0) {
      console.log(`webtransport-interop: ошибки страницы: ${pageErrors.join(" | ")}`);
    }
    await context.close();
  } catch (error) {
    console.error(`webtransport-interop: ${errorText(error)}`);
    exitCode = 1;
  } finally {
    await launched.browser.close();
  }
  return exitCode;
}

process.exit(await main());
