use serde::Serialize;
use silent_ssr::{TsxOptions, TsxRenderer};

const PAGE: &str = r#"
interface Item {
    label: string;
}

interface Props {
    title: string;
    items: Item[];
}

function Card(props: { text: string }) {
    return <b class="card-title">{props.text}</b>;
}

export function render(props: Props) {
    return (
        <main class="page" data-count={props.items.length}>
            <h1>{props.title}</h1>
            <Card text={props.title} />
            <ul>{props.items.map((item) => <li>{item.label}</li>)}</ul>
        </main>
    );
}
"#;

#[derive(Serialize)]
struct Item {
    label: String,
}

#[derive(Serialize)]
struct PageProps {
    title: String,
    items: Vec<Item>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let renderer = TsxRenderer::with_options(TsxOptions::new().with_filename("page.tsx"));
    let mut bundle = renderer.compile(PAGE)?;
    let html = bundle.render_export_typed(&PageProps {
        title: "Silent SSR & TSX".to_owned(),
        items: vec![
            Item {
                label: "Rust".to_owned(),
            },
            Item {
                label: "QuickJS".to_owned(),
            },
            Item {
                label: "SWC".to_owned(),
            },
        ],
    })?;
    println!("{html}");
    Ok(())
}
