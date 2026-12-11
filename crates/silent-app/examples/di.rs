use silent_app::{controller, injectable, App};
use silent_httpd::HttpServer;
use silent_io::Runtime;

#[derive(Clone)]
struct Config {
    greeting: String,
}

#[derive(Clone)]
struct Greeter {
    message: String,
}

#[injectable]
impl Greeter {
    fn new(config: Config) -> Self {
        Self {
            message: format!("{} from compile-DI", config.greeting),
        }
    }
}

struct GreetController {
    greeter: Greeter,
}

#[controller("/greet")]
impl GreetController {
    fn new(greeter: Greeter) -> Self {
        Self { greeter }
    }

    #[get("/")]
    async fn index(&self) -> String {
        self.greeter.message.clone()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = "127.0.0.1:18082".parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;
    let app = App::new()
        .provide(Config {
            greeting: "Hello".to_owned(),
        })
        .provide_injectable::<Greeter>()?
        .inject_controller::<GreetController>()?;
    println!("silent DI demo: http://{address}");
    runtime.block_on(server.serve(app))??;
    Ok(())
}
