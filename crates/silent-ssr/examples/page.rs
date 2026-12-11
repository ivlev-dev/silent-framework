use silent_ssr::{
    render_with_limits, Component, Document, Element, For, Fragment, Head, If, Match, RenderLimits,
    View,
};

#[derive(Clone)]
struct Todo {
    label: String,
    done: bool,
}

struct Layout {
    children: Fragment,
}

impl Component for Layout {
    fn render(&self) -> impl View {
        Element::new("div")
            .attr("class", "layout")
            .child(Element::new("header").text("Silent SSR"))
            .child(self.children.clone())
    }
}

struct TodoItem {
    todo: Todo,
}

impl Component for TodoItem {
    fn render(&self) -> impl View {
        Element::new("li")
            .class("todo")
            .class_if("done", self.todo.done)
            .child(Element::new("span").text(self.todo.label.clone()))
            .child(If::new(
                self.todo.done,
                Element::new("strong").class("badge").text("done"),
            ))
    }
}

struct TodoList {
    todos: Vec<Todo>,
}

impl Component for TodoList {
    fn render(&self) -> impl View {
        Element::new("ul")
            .attr("class", "todos")
            .child(For::new(self.todos.iter().cloned(), |todo| TodoItem {
                todo: todo.clone(),
            }))
    }
}

struct Page {
    title: String,
    todos: Vec<Todo>,
    signed_in: bool,
}

impl Component for Page {
    fn render(&self) -> impl View {
        Layout {
            children: Fragment::new()
                .child(Element::new("h1").text(self.title.clone()))
                .child(If::new(
                    self.signed_in,
                    Element::new("p").class("welcome").text("Welcome back"),
                ))
                .child(If::new(
                    self.todos.is_empty(),
                    Element::new("p").class("empty").text("No tasks"),
                ))
                .child(TodoList {
                    todos: self.todos.clone(),
                })
                .child(
                    Match::new(self.todos.len())
                        .arm(|count| *count == 0, Element::new("small").text("empty"))
                        .arm(|count| *count < 3, Element::new("small").text("small list"))
                        .otherwise(Element::new("small").text("long list")),
                ),
        }
    }
}

fn main() {
    let page = Page {
        title: "Today".to_owned(),
        todos: vec![
            Todo {
                label: "Write the renderer".to_owned(),
                done: true,
            },
            Todo {
                label: "Add components".to_owned(),
                done: false,
            },
        ],
        signed_in: true,
    };

    let head = Head::new()
        .meta_charset("utf-8")
        .meta("viewport", "width=device-width, initial-scale=1")
        .style("body{font-family:system-ui;margin:2rem}");

    let document = Document::new("Silent SSR")
        .head(head)
        .body(Element::new("body").attr("class", "page").child(page));

    match render_with_limits(&document, RenderLimits::default()) {
        Ok(html) => println!("{html}"),
        Err(error) => eprintln!("render failed: {error}"),
    }
}
