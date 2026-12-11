mod support;

use serde::{Deserialize, Serialize};
use silent_app::{
    controller, App, AppError, IntoResponse, Json, Method, Service, StatusCode, Validate,
    Validated, ValidatedQuery,
};
use support::{block_on, body_text, header, request, request_json};

#[derive(Debug, Deserialize, Serialize, Validate)]
struct CreateUser {
    #[validate(length(min = 2, max = 16))]
    name: String,
    #[validate(range(min = 18, max = 120))]
    age: u8,
    #[validate(email)]
    email: String,
}

#[derive(Debug, Deserialize, Validate)]
struct SearchQuery {
    #[validate(range(min = 1, max = 100))]
    limit: Option<u32>,
}

struct ValidationController;

#[controller("/validation")]
impl ValidationController {
    #[post("/users")]
    async fn create(
        &self,
        Validated(input): Validated<CreateUser>,
    ) -> Result<(StatusCode, Json<CreateUser>), AppError> {
        Ok((StatusCode::CREATED, Json(input)))
    }

    #[get("/search")]
    async fn search(
        &self,
        ValidatedQuery(query): ValidatedQuery<SearchQuery>,
    ) -> Result<String, AppError> {
        Ok(query.limit.unwrap_or(10).to_string())
    }
}

fn app() -> App {
    App::new().controller(ValidationController)
}

fn codes(errors: &silent_app::ValidationErrors) -> Vec<(&str, &str)> {
    errors
        .iter()
        .map(|error| (error.field.as_str(), error.code))
        .collect()
}

#[test]
fn derive_accepts_valid_struct() {
    let user = CreateUser {
        name: "Ada".to_owned(),
        age: 30,
        email: "ada@example.com".to_owned(),
    };
    user.validate().expect("valid");
}

#[test]
fn derive_reports_length_errors() {
    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(length(min = 2, max = 4))]
        name: String,
    }

    let too_short = Form {
        name: "a".to_owned(),
    }
    .validate()
    .expect_err("short");
    assert_eq!(codes(&too_short), vec![("name", "length")]);

    let too_long = Form {
        name: "abcdef".to_owned(),
    }
    .validate()
    .expect_err("long");
    assert_eq!(codes(&too_long), vec![("name", "length")]);

    let unicode = Form {
        name: "аб".to_owned(),
    };
    unicode.validate().expect("two characters");
}

#[test]
fn derive_supports_borrowed_strings() {
    #[derive(Debug, Validate)]
    struct Form<'a> {
        #[validate(length(min = 2, max = 4))]
        name: &'a str,
    }

    Form { name: "Ada" }.validate().expect("borrowed valid");

    let errors = Form { name: "A" }.validate().expect_err("borrowed short");
    assert_eq!(codes(&errors), vec![("name", "length")]);
}

#[test]
fn derive_reports_range_errors() {
    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(range(min = 18, max = 120))]
        age: u8,
        #[validate(range(min = 0.0, max = 5.0))]
        score: f64,
    }

    let low = Form {
        age: 17,
        score: 5.5,
    }
    .validate()
    .expect_err("out of range");
    assert_eq!(codes(&low), vec![("age", "range"), ("score", "range")]);

    let valid = Form {
        age: 18,
        score: 0.0,
    };
    valid.validate().expect("bounds are inclusive");
}

#[test]
fn derive_checks_email() {
    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(email)]
        email: String,
    }

    for invalid in [
        "plain",
        "@example.com",
        "user@",
        "user@host",
        "a b@example.com",
    ] {
        let errors = Form {
            email: invalid.to_owned(),
        }
        .validate()
        .expect_err(invalid);
        assert_eq!(codes(&errors), vec![("email", "email")]);
    }

    Form {
        email: "user.name+tag@example.co.uk".to_owned(),
    }
    .validate()
    .expect("valid email");
}

#[test]
fn derive_checks_required_option_and_strings() {
    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(required)]
        nickname: Option<String>,
        #[validate(required)]
        name: String,
    }

    let errors = Form {
        nickname: None,
        name: String::new(),
    }
    .validate()
    .expect_err("required");
    assert_eq!(
        codes(&errors),
        vec![("nickname", "required"), ("name", "required")]
    );

    Form {
        nickname: Some("ada".to_owned()),
        name: "Ada".to_owned(),
    }
    .validate()
    .expect("present");

    let empty_option = Form {
        nickname: Some(String::new()),
        name: "Ada".to_owned(),
    }
    .validate()
    .expect_err("empty option");
    assert_eq!(codes(&empty_option), vec![("nickname", "required")]);
}

#[test]
fn derive_validates_nested_structs_and_vectors() {
    #[derive(Debug, Deserialize, Validate)]
    struct Address {
        #[validate(length(min = 2))]
        city: String,
    }

    #[derive(Debug, Deserialize, Validate)]
    struct Item {
        #[validate(length(min = 2))]
        name: String,
    }

    #[derive(Debug, Deserialize, Validate)]
    struct Order {
        #[validate(nested)]
        address: Address,
        #[validate(nested)]
        items: Vec<Item>,
        #[validate(nested)]
        shipping: Option<Address>,
    }

    let errors = Order {
        address: Address {
            city: "X".to_owned(),
        },
        items: vec![
            Item {
                name: "ok".to_owned(),
            },
            Item {
                name: "x".to_owned(),
            },
        ],
        shipping: Some(Address {
            city: String::new(),
        }),
    }
    .validate()
    .expect_err("nested");
    assert_eq!(
        codes(&errors),
        vec![
            ("address.city", "length"),
            ("items[1].name", "length"),
            ("shipping.city", "length"),
        ]
    );

    Order {
        address: Address {
            city: "Paris".to_owned(),
        },
        items: Vec::new(),
        shipping: None,
    }
    .validate()
    .expect("nested valid");
}

#[test]
fn derive_calls_custom_validators() {
    fn check_slug(value: &str) -> Result<(), String> {
        if value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            Ok(())
        } else {
            Err("slug may contain only letters, digits and hyphens".to_owned())
        }
    }

    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(custom = "check_slug")]
        slug: String,
    }

    let errors = Form {
        slug: "bad slug".to_owned(),
    }
    .validate()
    .expect_err("custom");
    assert_eq!(codes(&errors), vec![("slug", "custom")]);
    assert_eq!(
        errors.iter().next().map(|error| error.message.as_str()),
        Some("slug may contain only letters, digits and hyphens")
    );

    Form {
        slug: "good-slug".to_owned(),
    }
    .validate()
    .expect("custom valid");
}

#[test]
fn derive_supports_multiple_attributes_and_errors() {
    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(length(min = 3, max = 8))]
        #[validate(email)]
        contact: String,
        #[validate(length(min = 2))]
        name: String,
        #[validate(required)]
        token: Option<String>,
    }

    let errors = Form {
        contact: "not-an-email-at-all".to_owned(),
        name: "x".to_owned(),
        token: None,
    }
    .validate()
    .expect_err("multiple");
    assert_eq!(
        codes(&errors),
        vec![
            ("contact", "length"),
            ("contact", "email"),
            ("name", "length"),
            ("token", "required"),
        ]
    );
}

#[test]
fn derive_applies_length_only_to_present_option() {
    #[derive(Debug, Deserialize, Validate)]
    struct Form {
        #[validate(length(min = 3))]
        bio: Option<String>,
    }

    Form { bio: None }.validate().expect("absent");

    let errors = Form {
        bio: Some("ab".to_owned()),
    }
    .validate()
    .expect_err("short");
    assert_eq!(codes(&errors), vec![("bio", "length")]);
}

#[test]
fn container_validation_builds_indexed_paths() {
    #[derive(Debug, Deserialize, Validate)]
    struct Item {
        #[validate(length(min = 2))]
        name: String,
    }

    let errors = vec![Item {
        name: "x".to_owned(),
    }]
    .validate()
    .expect_err("vector");
    assert_eq!(codes(&errors), vec![("[0].name", "length")]);

    let none: Option<Item> = None;
    none.validate().expect("none");
}

#[test]
fn controller_validated_body_returns_json_errors() {
    let app = app();
    let response = block_on(app.call(request_json(
        Method::Post,
        "/validation/users",
        r#"{"name":"x","age":12,"email":"bad"}"#,
    )));
    assert_eq!(response.status, StatusCode::UNPROCESSABLE_CONTENT);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );

    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    let errors = value["errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 3);
    assert_eq!(errors[0]["field"], "name");
    assert_eq!(errors[0]["code"], "length");
    assert!(errors[0]["message"].as_str().is_some());
    assert_eq!(errors[1]["field"], "age");
    assert_eq!(errors[1]["code"], "range");
    assert_eq!(errors[2]["field"], "email");
    assert_eq!(errors[2]["code"], "email");
}

#[test]
fn controller_validated_body_accepts_valid_payload() {
    let app = app();
    let response = block_on(app.call(request_json(
        Method::Post,
        "/validation/users",
        r#"{"name":"Ada","age":36,"email":"ada@example.com"}"#,
    )));
    assert_eq!(response.status, StatusCode::CREATED);
    let user: CreateUser = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(user.name, "Ada");
    assert_eq!(user.age, 36);
}

#[test]
fn controller_validated_body_keeps_malformed_json_as_bad_request() {
    let app = app();
    let response = block_on(app.call(request_json(Method::Post, "/validation/users", "{")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
}

#[test]
fn controller_validated_nested_paths_in_json() {
    #[derive(Debug, Deserialize, Validate)]
    struct Address {
        #[validate(length(min = 2))]
        city: String,
    }

    #[derive(Debug, Deserialize, Validate)]
    struct Item {
        #[validate(length(min = 2))]
        name: String,
    }

    #[derive(Debug, Deserialize, Validate)]
    struct Order {
        #[validate(nested)]
        address: Address,
        #[validate(nested)]
        items: Vec<Item>,
    }

    struct OrderController;

    #[controller("/orders")]
    impl OrderController {
        #[post("/")]
        async fn create(
            &self,
            Validated(_order): Validated<Order>,
        ) -> Result<StatusCode, AppError> {
            Ok(StatusCode::CREATED)
        }
    }

    let app = App::new().controller(OrderController);
    let response = block_on(app.call(request_json(
        Method::Post,
        "/orders/",
        r#"{"address":{"city":"X"},"items":[{"name":"ok"},{"name":"x"}]}"#,
    )));
    assert_eq!(response.status, StatusCode::UNPROCESSABLE_CONTENT);
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    let fields = value["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .map(|error| error["field"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(fields, vec!["address.city", "items[1].name"]);
}

#[test]
fn controller_validated_query_returns_unprocessable() {
    let app = app();

    let valid = block_on(app.call(request(Method::Get, "/validation/search?limit=25")));
    assert_eq!(valid.status, StatusCode::OK);
    assert_eq!(body_text(&valid), "25");

    let missing = block_on(app.call(request(Method::Get, "/validation/search")));
    assert_eq!(missing.status, StatusCode::OK);
    assert_eq!(body_text(&missing), "10");

    let invalid = block_on(app.call(request(Method::Get, "/validation/search?limit=0")));
    assert_eq!(invalid.status, StatusCode::UNPROCESSABLE_CONTENT);
    let value: serde_json::Value = serde_json::from_slice(&invalid.body).expect("json");
    assert_eq!(value["errors"][0]["field"], "limit");
    assert_eq!(value["errors"][0]["code"], "range");
}

#[test]
fn app_error_validation_serializes_errors() {
    let mut errors = silent_app::ValidationErrors::new();
    errors.push("email", "email", "must be a valid email address");
    let response = AppError::from(errors).into_response();
    assert_eq!(response.status, StatusCode::UNPROCESSABLE_CONTENT);
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["errors"][0]["field"], "email");
}
