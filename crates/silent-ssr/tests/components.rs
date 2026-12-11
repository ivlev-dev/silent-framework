use silent_ssr::{
    render_with_limits, Component, Element, For, Fragment, If, Match, RenderError, RenderLimits,
    View,
};

#[derive(Clone)]
struct Item {
    id: String,
    label: String,
    done: bool,
}

struct ItemView {
    item: Item,
}

impl Component for ItemView {
    fn render(&self) -> impl View {
        Element::new("li")
            .class("item")
            .class_if("done", self.item.done)
            .text(self.item.label.clone())
    }
}

struct Layout {
    children: Fragment,
}

impl Component for Layout {
    fn render(&self) -> impl View {
        Element::new("section")
            .attr("class", "layout")
            .child(Element::new("header").text("Layout"))
            .child(self.children.clone())
    }
}

struct Page {
    items: Vec<Item>,
    signed_in: bool,
}

impl Component for Page {
    fn render(&self) -> impl View {
        Layout {
            children: Fragment::new()
                .child(Element::new("h1").text("Items"))
                .child(If::new(
                    self.signed_in,
                    Element::new("p").class("welcome").text("Welcome"),
                ))
                .child(
                    Element::new("ul").child(For::new(self.items.iter().cloned(), |item| {
                        ItemView { item: item.clone() }
                    })),
                ),
        }
    }
}

#[test]
fn renders_nested_components() {
    let page = Page {
        items: vec![
            Item {
                id: "a".to_owned(),
                label: "First".to_owned(),
                done: true,
            },
            Item {
                id: "b".to_owned(),
                label: "Second".to_owned(),
                done: false,
            },
        ],
        signed_in: true,
    };

    assert_eq!(
        page.render_to_string(),
        "<section class=\"layout\"><header>Layout</header><h1>Items</h1><p class=\"welcome\">Welcome</p><ul><li class=\"item done\">First</li><li class=\"item\">Second</li></ul></section>"
    );

    assert_eq!(
        Page {
            items: Vec::new(),
            signed_in: true,
        }
        .render_to_string(),
        "<section class=\"layout\"><header>Layout</header><h1>Items</h1><p class=\"welcome\">Welcome</p><ul></ul></section>"
    );
}

#[test]
fn renders_plain_for() {
    let html =
        For::new(["a", "b", "c"], |value| Element::new("li").text(*value)).render_to_string();

    assert_eq!(html, "<li>a</li><li>b</li><li>c</li>");
}

#[test]
fn renders_keyed_for() {
    let items = vec![
        Item {
            id: "a".to_owned(),
            label: "First".to_owned(),
            done: false,
        },
        Item {
            id: "b".to_owned(),
            label: "Second".to_owned(),
            done: false,
        },
    ];

    let html = For::keyed(
        items,
        |item| item.id.clone(),
        |item| Element::new("li").text(item.label.clone()),
    )
    .render_to_string();

    assert_eq!(html, "<li>First</li><li>Second</li>");
}

#[test]
fn rejects_duplicate_keys() {
    let view = For::keyed(
        ["same", "same"],
        |key| (*key).to_owned(),
        |key| Element::new("li").text(*key),
    );

    let result = render_with_limits(&view, RenderLimits::unlimited());

    assert_eq!(
        result,
        Err(RenderError::DuplicateKey {
            key: "same".to_owned()
        })
    );
}

#[test]
fn renders_conditional_branches() {
    assert_eq!(
        If::new(true, Element::new("b").text("yes"))
            .otherwise(Element::new("i").text("no"))
            .render_to_string(),
        "<b>yes</b>"
    );

    assert_eq!(
        If::new(false, Element::new("b").text("yes"))
            .otherwise(Element::new("i").text("no"))
            .render_to_string(),
        "<i>no</i>"
    );

    assert_eq!(
        If::new(false, Element::new("b").text("yes")).render_to_string(),
        ""
    );
}

#[test]
fn renders_match_arms() {
    let view = Match::new(2)
        .arm(|value| *value == 1, Element::new("span").text("one"))
        .arm(|value| *value == 2, Element::new("span").text("two"))
        .otherwise(Element::new("span").text("many"));

    assert_eq!(view.render_to_string(), "<span>two</span>");

    let fallback = Match::new(9)
        .arm(|value| *value == 1, Element::new("span").text("one"))
        .otherwise(Element::new("span").text("many"));

    assert_eq!(fallback.render_to_string(), "<span>many</span>");
}

#[test]
fn renders_fragment_roots() {
    let html = Fragment::new()
        .child(Element::new("p").text("one"))
        .child(Element::new("p").text("two"))
        .render_to_string();

    assert_eq!(html, "<p>one</p><p>two</p>");
}

#[test]
fn renders_optional_children() {
    let some = Element::new("div")
        .child(Some(Element::new("span").text("x")))
        .render_to_string();
    let none = Element::new("div")
        .child(Option::<Element>::None)
        .render_to_string();

    assert_eq!(some, "<div><span>x</span></div>");
    assert_eq!(none, "<div></div>");
}

#[test]
fn renders_components_without_shared_state() {
    let first = Page {
        items: vec![Item {
            id: "a".to_owned(),
            label: "First".to_owned(),
            done: false,
        }],
        signed_in: false,
    };
    let second = Page {
        items: Vec::new(),
        signed_in: true,
    };

    let first_once = first.render_to_string();
    let first_twice = first.render_to_string();
    let second_output = second.render_to_string();

    assert_eq!(first_once, first_twice);
    assert!(!first_once.contains("welcome"));
    assert!(second_output.contains("welcome"));
    assert!(second_output.contains("<ul></ul>"));
}
