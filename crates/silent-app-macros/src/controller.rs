use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{
    parse_quote, Attribute, FnArg, GenericArgument, ImplItem, ImplItemFn, ItemImpl, LitStr, Meta,
    Pat, PathArguments, ReturnType, Type,
};

use crate::injectable;

struct RouteMethod {
    attribute: String,
    path: LitStr,
    method: ImplItemFn,
}

struct Argument {
    pat: Pat,
    ty: Type,
    span: Span,
}

#[derive(Clone, Copy)]
enum Receiver {
    RefSelf,
    Static,
}

pub fn expand(args: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let prefix = parse_prefix(args)?;
    let mut item_impl: ItemImpl = syn::parse2(item)?;
    if let Some((path, _)) = &item_impl.trait_ {
        return Err(syn::Error::new_spanned(
            path,
            "#[controller] применяется к impl-блоку без trait",
        ));
    }

    let mut routes = Vec::new();
    for entry in item_impl.items.iter_mut() {
        let ImplItem::Fn(method) = entry else {
            continue;
        };
        let mut keep = Vec::new();
        for attribute in std::mem::take(&mut method.attrs) {
            match http_attribute(&attribute)? {
                Some((http_method, path)) => {
                    if http_method != "ws" && method.sig.asyncness.is_none() {
                        return Err(syn::Error::new(
                            method.sig.ident.span(),
                            format!(
                                "метод `{}` должен быть async для маршрута {http_method}",
                                method.sig.ident
                            ),
                        ));
                    }
                    routes.push(RouteMethod {
                        attribute: http_method,
                        path,
                        method: method.clone(),
                    });
                }
                None => keep.push(attribute),
            }
        }
        method.attrs = keep;
    }

    let self_ty = (*item_impl.self_ty).clone();
    let mut generic_params = item_impl.generics.clone();
    generic_params
        .make_where_clause()
        .predicates
        .push(parse_quote!(#self_ty: ::core::marker::Send + ::core::marker::Sync + 'static));
    let (impl_generics, _, where_clause) = generic_params.split_for_impl();
    let (_, ty_generics, _) = item_impl.generics.split_for_impl();

    let mut registrations = Vec::new();
    for route in &routes {
        registrations.push(build_route(route, &self_ty, &prefix)?);
    }

    let injectable_impl = if item_impl.generics.params.is_empty() {
        match injectable::constructor_types(&item_impl)? {
            Some(types) => Some(injectable::build_impl(&item_impl, &types)?),
            None => None,
        }
    } else {
        None
    };

    Ok(quote! {
        #item_impl

        impl #impl_generics ::silent_app::Controller for #self_ty #ty_generics #where_clause {
            fn register(self, app: ::silent_app::App) -> ::silent_app::App {
                let __this = ::std::sync::Arc::new(self);
                let _ = &__this;
                let app = app;
                #(#registrations)*
                app
            }
        }

        #injectable_impl
    })
}

fn parse_prefix(args: TokenStream2) -> syn::Result<String> {
    if args.is_empty() {
        return Ok("/".to_owned());
    }
    syn::parse2::<LitStr>(args).map(|literal| literal.value())
}

fn http_attribute(attribute: &Attribute) -> syn::Result<Option<(String, LitStr)>> {
    let Some(ident) = attribute
        .path()
        .segments
        .last()
        .map(|segment| &segment.ident)
    else {
        return Ok(None);
    };
    let name = ident.to_string();
    if !matches!(
        name.as_str(),
        "get" | "post" | "put" | "delete" | "patch" | "options" | "ws"
    ) {
        return Ok(None);
    }
    let path = match &attribute.meta {
        Meta::Path(_) => LitStr::new("/", attribute.span()),
        Meta::List(list) => syn::parse2::<LitStr>(list.tokens.clone())?,
        Meta::NameValue(value) => {
            return Err(syn::Error::new_spanned(
                value,
                "маршрут задаётся строкой: #[get(\"/path\")]",
            ));
        }
    };
    Ok(Some((name, path)))
}

fn build_route(route: &RouteMethod, self_ty: &Type, prefix: &str) -> syn::Result<TokenStream2> {
    if route.attribute == "ws" {
        return build_ws_route(route, self_ty, prefix);
    }
    let method_name = &route.method.sig.ident;
    let full_path = join_route_path(prefix, &route.path.value());
    let route_path = LitStr::new(&full_path, route.path.span());
    let app_method = format_ident!("{}", route.attribute);
    let param_names = path_param_names(&full_path);

    let (typed_arguments, receiver) = analyze_arguments(&route.method)?;

    let mut bindings = Vec::new();
    let mut call_arguments = Vec::new();
    for argument in &typed_arguments {
        bindings.push(build_binding(argument, &param_names)?);
        let Some(expression) = pat_expression(&argument.pat) else {
            return Err(syn::Error::new(
                argument.span,
                "неподдерживаемый шаблон аргумента, используйте имя или Path(value)/Json(value)/Form(value)/Query(value)/Auth(value)/State(value)",
            ));
        };
        call_arguments.push(expression);
    }

    let call = match receiver {
        Receiver::RefSelf => quote!(__this.#method_name(#(#call_arguments),*).await),
        Receiver::Static => quote!(#self_ty::#method_name(#(#call_arguments),*).await),
    };

    let invoke = match receiver {
        Receiver::RefSelf => quote! {{
            let __this = ::std::sync::Arc::clone(&__this);
            move |__ctx: ::silent_app::RequestContext| {
                let __this = ::std::sync::Arc::clone(&__this);
                async move {
                    #(#bindings)*
                    #call
                }
            }
        }},
        Receiver::Static => quote! {{
            move |__ctx: ::silent_app::RequestContext| {
                async move {
                    #(#bindings)*
                    #call
                }
            }
        }},
    };

    Ok(quote! {
        let app = app.#app_method(#route_path, #invoke);
    })
}

fn analyze_arguments(method: &ImplItemFn) -> syn::Result<(Vec<Argument>, Receiver)> {
    let mut typed_arguments = Vec::new();
    let mut receiver = Receiver::Static;
    for (index, input) in method.sig.inputs.iter().enumerate() {
        match input {
            FnArg::Receiver(receiver_arg) => {
                if index != 0 {
                    return Err(syn::Error::new_spanned(
                        receiver_arg,
                        "self должен быть первым аргументом",
                    ));
                }
                let is_shared = matches!(
                    &receiver_arg.kind,
                    syn::ReceiverKind::Reference(_, _, mutability) if mutability.is_none()
                );
                if !is_shared {
                    return Err(syn::Error::new_spanned(
                        receiver_arg,
                        "#[controller] поддерживает только `&self`",
                    ));
                }
                receiver = Receiver::RefSelf;
            }
            FnArg::Typed(argument) => typed_arguments.push(Argument {
                pat: (*argument.pat).clone(),
                ty: (*argument.ty).clone(),
                span: argument.span(),
            }),
        }
    }
    Ok((typed_arguments, receiver))
}

fn build_ws_route(route: &RouteMethod, self_ty: &Type, prefix: &str) -> syn::Result<TokenStream2> {
    let (typed_arguments, receiver) = analyze_arguments(&route.method)?;
    if typed_arguments
        .iter()
        .any(|argument| type_head(&argument.ty).is_some_and(|head| head == "Message"))
        || returns_option_message(&route.method.sig.output)
    {
        return build_ws_message_route(route, self_ty, prefix, &typed_arguments, receiver);
    }

    let method_name = &route.method.sig.ident;
    let full_path = join_route_path(prefix, &route.path.value());
    let route_path = LitStr::new(&full_path, route.path.span());
    let param_names = path_param_names(&full_path);

    let mut bindings = Vec::new();
    let mut call_arguments = Vec::new();
    for argument in &typed_arguments {
        bindings.push(build_binding(argument, &param_names)?);
        let Some(expression) = pat_expression(&argument.pat) else {
            return Err(syn::Error::new(
                argument.span,
                "неподдерживаемый шаблон аргумента, используйте имя или Path(value)/State(value)/Auth(value)",
            ));
        };
        call_arguments.push(expression);
    }

    let invocation = match receiver {
        Receiver::RefSelf => quote!(__this.#method_name(#(#call_arguments),*)),
        Receiver::Static => quote!(#self_ty::#method_name(#(#call_arguments),*)),
    };
    let invocation = if route.method.sig.asyncness.is_some() {
        quote!((#invocation).await)
    } else {
        invocation
    };
    let result = if returns_result(&route.method.sig.output) {
        invocation
    } else {
        quote!(::core::result::Result::<_, ::silent_app::AppError>::Ok(#invocation))
    };

    let invoke = match receiver {
        Receiver::RefSelf => quote! {{
            let __this = ::std::sync::Arc::clone(&__this);
            move |__ctx: ::silent_app::RequestContext| {
                let __this = ::std::sync::Arc::clone(&__this);
                async move {
                    #(#bindings)*
                    #result
                }
            }
        }},
        Receiver::Static => quote! {{
            move |__ctx: ::silent_app::RequestContext| {
                async move {
                    #(#bindings)*
                    #result
                }
            }
        }},
    };

    Ok(quote! {
        let app = app.get(#route_path, #invoke);
    })
}

fn build_ws_message_route(
    route: &RouteMethod,
    self_ty: &Type,
    prefix: &str,
    typed_arguments: &[Argument],
    receiver: Receiver,
) -> syn::Result<TokenStream2> {
    let method_name = &route.method.sig.ident;
    let full_path = join_route_path(prefix, &route.path.value());
    let route_path = LitStr::new(&full_path, route.path.span());
    let param_names = path_param_names(&full_path);

    if !returns_option_message(&route.method.sig.output) {
        return Err(syn::Error::new_spanned(
            &route.method.sig.output,
            "#[ws] с аргументом Message должен возвращать Option<Message>",
        ));
    }

    let mut bindings = Vec::new();
    let mut call_arguments = Vec::new();
    let mut message_pattern: Option<Pat> = None;
    for argument in typed_arguments {
        if type_head(&argument.ty).is_some_and(|head| head == "Message") {
            if message_pattern.is_some() {
                return Err(syn::Error::new(
                    argument.span,
                    "допустим только один аргумент Message",
                ));
            }
            let Pat::Ident(_) = &argument.pat else {
                return Err(syn::Error::new(
                    argument.span,
                    "аргумент Message должен быть простым именем",
                ));
            };
            let Some(expression) = pat_expression(&argument.pat) else {
                return Err(syn::Error::new(
                    argument.span,
                    "неподдерживаемый шаблон Message",
                ));
            };
            message_pattern = Some(argument.pat.clone());
            call_arguments.push(expression);
            continue;
        }
        bindings.push(build_binding(argument, &param_names)?);
        let Some(expression) = pat_expression(&argument.pat) else {
            return Err(syn::Error::new(
                argument.span,
                "неподдерживаемый шаблон аргумента, используйте имя или Path(value)/State(value)/Auth(value)",
            ));
        };
        call_arguments.push(expression);
    }

    let Some(message_pattern) = message_pattern else {
        return Err(syn::Error::new(
            route.method.sig.ident.span(),
            "не найден аргумент Message",
        ));
    };

    let invocation = match receiver {
        Receiver::RefSelf => quote!(__this.#method_name(#(#call_arguments),*)),
        Receiver::Static => quote!(#self_ty::#method_name(#(#call_arguments),*)),
    };
    let invocation = if route.method.sig.asyncness.is_some() {
        quote!((#invocation).await)
    } else {
        invocation
    };

    let handler = match receiver {
        Receiver::RefSelf => quote! {
            move |__message: ::silent_app::Message| {
                let __ctx = __ctx.clone();
                let __this = ::std::sync::Arc::clone(&__this);
                async move {
                    let __result = async move {
                        #(#bindings)*
                        let #message_pattern = __message;
                        ::core::result::Result::<_, ::silent_app::AppError>::Ok(#invocation)
                    }
                    .await;
                    __result.ok().flatten()
                }
            }
        },
        Receiver::Static => quote! {
            move |__message: ::silent_app::Message| {
                let __ctx = __ctx.clone();
                async move {
                    let __result = async move {
                        #(#bindings)*
                        let #message_pattern = __message;
                        ::core::result::Result::<_, ::silent_app::AppError>::Ok(#invocation)
                    }
                    .await;
                    __result.ok().flatten()
                }
            }
        },
    };

    let invoke = match receiver {
        Receiver::RefSelf => quote! {{
            let __this = ::std::sync::Arc::clone(&__this);
            move |__ctx: ::silent_app::RequestContext| {
                let __this = ::std::sync::Arc::clone(&__this);
                async move {
                    let __handler = #handler;
                    ::core::result::Result::<_, ::silent_app::AppError>::Ok(
                        ::silent_app::WebSocket::new_async(__handler)
                    )
                }
            }
        }},
        Receiver::Static => quote! {{
            move |__ctx: ::silent_app::RequestContext| {
                async move {
                    let __handler = #handler;
                    ::core::result::Result::<_, ::silent_app::AppError>::Ok(
                        ::silent_app::WebSocket::new_async(__handler)
                    )
                }
            }
        }},
    };

    Ok(quote! {
        let app = app.get(#route_path, #invoke);
    })
}

fn returns_option_message(output: &ReturnType) -> bool {
    let ReturnType::Type(_, ty) = output else {
        return false;
    };
    type_head(ty).is_some_and(|head| head == "Option")
        && single_generic_type(ty)
            .and_then(type_head)
            .is_some_and(|head| head == "Message")
}

fn returns_result(output: &ReturnType) -> bool {
    match output {
        ReturnType::Type(_, ty) => type_head(ty).is_some_and(|ident| ident == "Result"),
        ReturnType::Default => false,
    }
}

fn join_route_path(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim().trim_end_matches('/');
    let path = path.trim().trim_start_matches('/');
    match (prefix.is_empty(), path.is_empty()) {
        (true, true) => "/".to_owned(),
        (true, false) => format!("/{path}"),
        (false, true) => prefix.to_owned(),
        (false, false) => format!("{prefix}/{path}"),
    }
}

fn build_binding(argument: &Argument, param_names: &[String]) -> syn::Result<TokenStream2> {
    let pat = &argument.pat;
    let ty = &argument.ty;
    let head = type_head(ty).ok_or_else(|| {
        syn::Error::new(
            argument.span,
            "тип аргумента должен быть Path<T>, Json<T>, Form<T>, Validated<T>, ValidatedQuery<T>, Query<T>, State<T>, Header<T>, HeaderValue, Cookies, Bearer, Basic, Auth<T>, Authenticated<T>, Session, JwtClaims или RequestContext",
        )
    })?;

    let expression = match head.to_string().as_str() {
        "Path" => {
            let inner = single_generic_type(ty)
                .ok_or_else(|| syn::Error::new(argument.span, "Path должен иметь тип Path<T>"))?;
            let key = path_key(&argument.pat, param_names).ok_or_else(|| {
                syn::Error::new(
                    argument.span,
                    "не удалось сопоставить Path<T> с параметром маршрута: укажите имя параметра, например Path(id): Path<u64>",
                )
            })?;
            quote!(::silent_app::Path(__ctx.path_param::<#inner>(#key)?))
        }
        "Json" => {
            let inner = single_generic_type(ty)
                .ok_or_else(|| syn::Error::new(argument.span, "Json должен иметь тип Json<T>"))?;
            quote!(
                <::silent_app::Json<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "Validated" => {
            let inner = single_generic_type(ty).ok_or_else(|| {
                syn::Error::new(argument.span, "Validated должен иметь тип Validated<T>")
            })?;
            quote!(
                <::silent_app::Validated<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "ValidatedQuery" => {
            let inner = single_generic_type(ty).ok_or_else(|| {
                syn::Error::new(
                    argument.span,
                    "ValidatedQuery должен иметь тип ValidatedQuery<T>",
                )
            })?;
            quote!(
                <::silent_app::ValidatedQuery<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "Query" => {
            let inner = single_generic_type(ty)
                .ok_or_else(|| syn::Error::new(argument.span, "Query должен иметь тип Query<T>"))?;
            quote!(
                <::silent_app::Query<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "Form" => {
            let inner = single_generic_type(ty)
                .ok_or_else(|| syn::Error::new(argument.span, "Form должен иметь тип Form<T>"))?;
            quote!(
                <::silent_app::Form<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "Cookies" => {
            quote!(<::silent_app::Cookies as ::silent_app::FromRequest>::from_request(&__ctx)?)
        }
        "Session" => {
            quote!(<::silent_app::Session as ::silent_app::FromRequest>::from_request(&__ctx)?)
        }
        "JwtClaims" => {
            quote!(<::silent_app::JwtClaims as ::silent_app::FromRequest>::from_request(&__ctx)?)
        }
        "Bearer" => {
            quote!(<::silent_app::Bearer as ::silent_app::FromRequest>::from_request(&__ctx)?)
        }
        "Basic" => {
            quote!(<::silent_app::Basic as ::silent_app::FromRequest>::from_request(&__ctx)?)
        }
        "Auth" => {
            let inner = single_generic_type(ty)
                .ok_or_else(|| syn::Error::new(argument.span, "Auth должен иметь тип Auth<T>"))?;
            quote!(
                <::silent_app::Auth<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "Authenticated" => {
            let inner = single_generic_type(ty).ok_or_else(|| {
                syn::Error::new(
                    argument.span,
                    "Authenticated должен иметь тип Authenticated<T>",
                )
            })?;
            quote!(
                <::silent_app::Authenticated<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "State" => {
            let inner = single_generic_type(ty)
                .ok_or_else(|| syn::Error::new(argument.span, "State должен иметь тип State<T>"))?;
            quote!(
                <::silent_app::State<#inner> as ::silent_app::FromRequest>::from_request(&__ctx)?
            )
        }
        "Header" => {
            let inner = single_generic_type(ty).ok_or_else(|| {
                syn::Error::new(argument.span, "Header должен иметь тип Header<T>")
            })?;
            let name = header_name(&argument.pat).ok_or_else(|| {
                syn::Error::new(
                    argument.span,
                    "для Header<T> нужно имя аргумента, например authorization: Header<String>",
                )
            })?;
            quote!(::silent_app::Header(__ctx.header_param::<#inner>(#name)?))
        }
        "HeaderValue" => {
            let name = header_name(&argument.pat).ok_or_else(|| {
                syn::Error::new(
                    argument.span,
                    "для HeaderValue нужно имя аргумента, например authorization: HeaderValue",
                )
            })?;
            quote!(
                __ctx.header_value(#name).ok_or_else(|| {
                    ::silent_app::AppError::bad_request(
                        ::std::format!("missing header `{}`", #name)
                    )
                })?
            )
        }
        "RequestContext" => quote!(__ctx.clone()),
        other => {
            return Err(syn::Error::new(
                argument.span,
                format!(
                    "неизвестный экстрактор `{other}`: поддержаны Path<T>, Json<T>, Form<T>, Validated<T>, ValidatedQuery<T>, Query<T>, State<T>, Header<T>, HeaderValue, Cookies, Bearer, Basic, Auth<T>, Authenticated<T>, Session, JwtClaims, RequestContext"
                ),
            ));
        }
    };

    Ok(quote!(let #pat = #expression;))
}

fn type_head(ty: &Type) -> Option<&syn::Ident> {
    match ty {
        Type::Path(path) => path.path.segments.last().map(|segment| &segment.ident),
        Type::Group(group) => type_head(&group.elem),
        Type::Paren(paren) => type_head(&paren.elem),
        _ => None,
    }
}

fn single_generic_type(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Path(path) => {
            let segment = path.path.segments.last()?;
            let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
                return None;
            };
            arguments.args.iter().find_map(|argument| match argument {
                GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
        }
        Type::Group(group) => single_generic_type(&group.elem),
        Type::Paren(paren) => single_generic_type(&paren.elem),
        _ => None,
    }
}

fn first_ident(pat: &Pat) -> Option<&syn::Ident> {
    match pat {
        Pat::Ident(ident) => Some(&ident.ident),
        Pat::Type(typed) => first_ident(&typed.pat),
        Pat::Paren(paren) => first_ident(&paren.pat),
        Pat::Reference(reference) => first_ident(&reference.pat),
        Pat::TupleStruct(tuple) => tuple.elems.iter().find_map(first_ident),
        Pat::Tuple(tuple) => tuple.elems.iter().find_map(first_ident),
        _ => None,
    }
}

fn header_name(pat: &Pat) -> Option<LitStr> {
    first_ident(pat).map(|ident| LitStr::new(&ident.to_string().replace('_', "-"), ident.span()))
}

fn path_key(pat: &Pat, param_names: &[String]) -> Option<LitStr> {
    if let Some(ident) = first_ident(pat) {
        let name = ident.to_string();
        if param_names.iter().any(|param| param == &name) {
            return Some(LitStr::new(&name, ident.span()));
        }
    }
    match param_names {
        [only] => Some(LitStr::new(only, Span::call_site())),
        _ => None,
    }
}

fn path_param_names(path: &str) -> Vec<String> {
    path.split('/')
        .filter_map(|segment| {
            let name = segment.strip_prefix('{')?.strip_suffix('}')?;
            let name = name.strip_prefix('*').unwrap_or(name);
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

fn pat_expression(pat: &Pat) -> Option<TokenStream2> {
    match pat {
        Pat::Ident(ident) => {
            let name = &ident.ident;
            Some(quote!(#name))
        }
        Pat::Type(typed) => pat_expression(&typed.pat),
        Pat::Paren(paren) => {
            let inner = pat_expression(&paren.pat)?;
            Some(quote!((#inner)))
        }
        Pat::Reference(reference) => {
            let inner = pat_expression(&reference.pat)?;
            Some(quote!(&#inner))
        }
        Pat::TupleStruct(tuple) => {
            let path = &tuple.path;
            let elements = tuple
                .elems
                .iter()
                .map(pat_expression)
                .collect::<Option<Vec<_>>>()?;
            Some(quote!(#path(#(#elements),*)))
        }
        Pat::Tuple(tuple) => {
            let elements = tuple
                .elems
                .iter()
                .map(pat_expression)
                .collect::<Option<Vec<_>>>()?;
            Some(quote!((#(#elements),*)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_path_params() {
        assert_eq!(
            path_param_names("/users/{id}/posts/{post_id}"),
            vec!["id".to_owned(), "post_id".to_owned()]
        );
        assert_eq!(path_param_names("/files/{*rest}"), vec!["rest".to_owned()]);
    }

    #[test]
    fn header_name_uses_underscores() {
        let pat: Pat = syn::parse_quote!(user_agent);
        assert_eq!(
            header_name(&pat).map(|name| name.value()),
            Some("user-agent".to_owned())
        );
    }
}
