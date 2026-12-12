use std::error::Error;
use std::num::NonZeroUsize;
use std::sync::Arc;

use serde_json::json;
use silent_app::{App, Json, RequestContext, SsrOptions};
use silent_httpd::HttpServer;
use silent_io::Runtime;
use silent_ssr::{HydrationManifest, JsLimits, SsrEngine, TsxProject};

const PAGE: &str = r#"
import { For } from "@ivlev-dev/silent-core";
import { Card } from "./components/card";

export function render(props: { title: string; items: string[] }) {
    return (
        <main class="page" data-count={props.items.length}>
            <header class="hero">
                <h1>{props.title}</h1>
                <p>QuickJS + io_uring SSR without Node.js</p>
            </header>
            <ul class="items">
                <For each={props.items}>
                    {(item: string, index: number) => <Card label={item} index={index} />}
                </For>
            </ul>
        </main>
    );
}
"#;

const CARD: &str = r#"
export function Card(props: { label: string; index: number }) {
    return (
        <li class="card">
            <span class="index">{props.index}</span>
            <span class="label">{props.label}</span>
        </li>
    );
}
"#;

fn items(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("Item {index}")).collect()
}

fn build_app(engine: SsrEngine, options: SsrOptions) -> App {
    App::new()
        .with_ssr(engine.clone())
        .ssr_stream_with_options(
            "/",
            engine.clone(),
            options.clone(),
            |_ctx: &RequestContext| {
                let items = items(2000);
                let state = json!({ "route": "/", "count": items.len() });
                Ok((
                    json!({ "title": "Silent SSR streaming", "items": items }).to_string(),
                    state.to_string(),
                ))
            },
        )
        .ssr_with_options("/buffered", engine, options, |_ctx: &RequestContext| {
            let items = items(5);
            let state = json!({ "route": "/buffered", "count": items.len() });
            Ok((
                json!({ "title": "Silent SSR buffered", "items": items }).to_string(),
                state.to_string(),
            ))
        })
        .get("/json", |_ctx: RequestContext| async move {
            Json(json!({
                "runtime": "quickjs",
                "server": "silent-httpd",
                "transport": "io_uring",
            }))
        })
        .health("/health")
        .on_startup(|| async {
            println!("startup: compiling SSR project per worker thread on first request");
            Ok(())
        })
        .on_shutdown(|| async {
            println!("shutdown: releasing worker isolates");
            Ok(())
        })
}

fn main() -> Result<(), Box<dyn Error>> {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", PAGE)
        .with_file("src/components/card.tsx", CARD);
    let engine = SsrEngine::new(Arc::new(project))
        .with_limits(JsLimits::default().with_timeout(Some(std::time::Duration::from_secs(2))));

    let manifest = HydrationManifest::new("/assets/app.js")?
        .with_module("/assets/app.js")?
        .with_module("/assets/chunk-vendor.js")?
        .with_preload("/assets/vendor.js")?
        .with_state_global("__SILENT_STATE__")?;
    let options = SsrOptions::new()
        .with_manifest(manifest)
        .with_csp_nonce("ssr-example-nonce");

    let app = build_app(engine, options);
    let address = std::env::var("SILENT_SSR_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18085".to_owned())
        .parse()?;
    let workers = std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(2)
        .clamp(2, 4);
    let server = HttpServer::bind(address)?;
    let runtime = Runtime::new()?;

    runtime.block_on(app.startup())??;
    println!("silent SSR example: http://{address} ({workers} workers)");
    println!("  curl -sN http://{address}/ | head -c 400");
    println!("  curl -s  http://{address}/ | grep -o '<script type=\"module\"[^>]*>'");
    println!("  curl -s  http://{address}/buffered | grep -o 'rel=\"modulepreload\"'");
    println!("  curl -s  http://{address}/json");
    println!("  curl -s  http://{address}/health");

    let served = runtime.block_on(server.serve_workers_signals(app.clone(), workers));
    let shutdown = runtime.block_on(app.shutdown());
    served??;
    shutdown??;
    Ok(())
}
