use silent_app::{controller, App, Html};
use silent_httpd::HttpServer;
use silent_io::Runtime;
use silent_ssr::{Document, Element, Head, If};

struct PageController;

#[controller("/")]
impl PageController {
    #[get("/")]
    async fn index(&self) -> Html<Document> {
        let body = Element::new("main")
            .attr("class", "page")
            .child(Element::new("h1").text("Silent backend"))
            .child(Element::new("p").text("Native Rust SSR без Node.js"))
            .child(If::new(
                true,
                Element::new("ul")
                    .child(Element::new("li").text("io_uring"))
                    .child(Element::new("li").text("HTTP/3 + WebTransport"))
                    .child(Element::new("li").text("MVC + DDD")),
            ));
        let head = Head::new()
            .meta_charset("utf-8")
            .meta("viewport", "width=device-width, initial-scale=1")
            .style("body{font-family:system-ui;margin:2rem}");
        Html::new(Document::new("Silent backend").head(head).body(body))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = "127.0.0.1:8081".parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;
    println!("silent SSR demo: http://{address}");
    runtime.block_on(server.serve(App::new().controller(PageController)))??;
    Ok(())
}
