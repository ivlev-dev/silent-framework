use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;

mod controller;
mod di;
mod injectable;
mod validation;

#[proc_macro_attribute]
pub fn controller(args: TokenStream, item: TokenStream) -> TokenStream {
    match controller::expand(args.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[proc_macro_derive(Validate, attributes(validate))]
pub fn derive_validate(item: TokenStream) -> TokenStream {
    match syn::parse::<syn::DeriveInput>(item).and_then(validation::expand) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[proc_macro_attribute]
pub fn injectable(args: TokenStream, item: TokenStream) -> TokenStream {
    match injectable::expand(args.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn standalone_error(item: TokenStream) -> TokenStream {
    let item: TokenStream2 = item.into();
    let error = syn::Error::new(
        Span::call_site(),
        "атрибут маршрута (get/post/put/delete/patch/options/ws) можно использовать только внутри #[controller]",
    )
    .to_compile_error();
    quote!(#item #error).into()
}

macro_rules! http_attribute {
    ($name:ident) => {
        #[proc_macro_attribute]
        pub fn $name(_args: TokenStream, item: TokenStream) -> TokenStream {
            standalone_error(item)
        }
    };
}

http_attribute!(get);
http_attribute!(post);
http_attribute!(put);
http_attribute!(delete);
http_attribute!(patch);
http_attribute!(options);
http_attribute!(ws);
