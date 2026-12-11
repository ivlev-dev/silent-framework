use std::cell::RefCell;
use std::error::Error;

use silent_http::StatusCode;
use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;
use silent_ssr::{TsxOptions, TsxProject};

const PAGE: &str = r#"
import { For, Show } from "@ivlev-dev/silent-core";

function Card(props: { text: string }) {
    return <li class="card">{props.text}</li>;
}

export function render(props: { title: string; items: string[]; empty: boolean }) {
    return (
        <main class="page">
            <h1>{props.title}</h1>
            <Show when={props.empty}>
                <p class="empty">Nothing to render</p>
            </Show>
            <ul>
                <For each={props.items}>{(item: string) => <Card text={item} />}</For>
            </ul>
        </main>
    );
}
"#;

struct TsxService {
    bundle: RefCell<silent_ssr::TsxBundle>,
}

impl Service for TsxService {
    async fn call(&self, request: Request) -> Response {
        if request.path() != b"/" {
            return Response::not_found();
        }
        let props = r#"{"title":"Silent TSX over io_uring","items":["Rust","QuickJS","SWC","io_uring"],"empty":false}"#;
        let state = r#"{"route":"/","hydrated":true}"#;
        match self.bundle.borrow_mut().render_page("render", props, state) {
            Ok(page) => {
                let mut html = page.html().to_owned();
                if let Some(index) = html.rfind("</main>") {
                    html.insert_str(index + "</main>".len(), page.hydration_script());
                } else {
                    html.push_str(page.hydration_script());
                }
                Response::html(html)
            }
            Err(error) => Response::text(format!("SSR error: {error}"))
                .status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let bundle = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_options(TsxOptions::new().with_markers(true))
        .with_file("src/page.tsx", PAGE)
        .compile()?;
    let service = TsxService {
        bundle: RefCell::new(bundle),
    };
    let address = "127.0.0.1:18084".parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;
    println!("silent TSX server: http://{address}");
    runtime.block_on(server.serve(service))??;
    Ok(())
}
