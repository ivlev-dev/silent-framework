use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{
    punctuated::Punctuated, Data, DeriveInput, Expr, Field, Fields, GenericArgument, Lit, LitStr,
    Meta, MetaList, MetaNameValue, PathArguments, Token, Type,
};

struct LengthBounds {
    min: Option<usize>,
    max: Option<usize>,
}

struct RangeBounds {
    min: Option<Expr>,
    max: Option<Expr>,
}

#[derive(Default)]
struct Rules {
    length: Option<LengthBounds>,
    range: Option<RangeBounds>,
    email: bool,
    required: bool,
    nested: bool,
    custom: Option<Expr>,
}

impl Rules {
    fn parse(field: &Field) -> syn::Result<Self> {
        let mut rules = Self::default();
        for attribute in &field.attrs {
            if !attribute.path().is_ident("validate") {
                continue;
            }
            let metas =
                attribute.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
            for meta in metas {
                rules.apply(meta)?;
            }
        }
        Ok(rules)
    }

    fn apply(&mut self, meta: Meta) -> syn::Result<()> {
        let name = meta
            .path()
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        match name.as_str() {
            "email" => {
                require_bare(&meta, "email")?;
                if self.email {
                    return Err(syn::Error::new_spanned(&meta, "правило `email` указано повторно"));
                }
                self.email = true;
                Ok(())
            }
            "required" => {
                require_bare(&meta, "required")?;
                if self.required {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `required` указано повторно",
                    ));
                }
                self.required = true;
                Ok(())
            }
            "nested" => {
                require_bare(&meta, "nested")?;
                if self.nested {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `nested` указано повторно",
                    ));
                }
                self.nested = true;
                Ok(())
            }
            "length" => {
                let Meta::List(list) = &meta else {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `length` требует параметры: length(min = 1, max = 64)",
                    ));
                };
                if self.length.is_some() {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `length` указано повторно",
                    ));
                }
                self.length = Some(parse_length(list)?);
                Ok(())
            }
            "range" => {
                let Meta::List(list) = &meta else {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `range` требует параметры: range(min = 0, max = 100)",
                    ));
                };
                if self.range.is_some() {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `range` указано повторно",
                    ));
                }
                self.range = Some(parse_range(list)?);
                Ok(())
            }
            "custom" => {
                let Meta::NameValue(value) = &meta else {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `custom` задаётся строкой: custom = \"path::to::function\"",
                    ));
                };
                if self.custom.is_some() {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        "правило `custom` указано повторно",
                    ));
                }
                let Expr::Lit(literal) = &value.value else {
                    return Err(syn::Error::new_spanned(
                        &value.value,
                        "custom задаётся строкой с путём функции: custom = \"path::to::function\"",
                    ));
                };
                let Lit::Str(path) = &literal.lit else {
                    return Err(syn::Error::new_spanned(
                        &literal.lit,
                        "custom задаётся строкой с путём функции: custom = \"path::to::function\"",
                    ));
                };
                let expr = path.parse::<Expr>().map_err(|error| {
                    syn::Error::new(
                        path.span(),
                        format!("не удалось разобрать путь функции custom: {error}"),
                    )
                })?;
                self.custom = Some(expr);
                Ok(())
            }
            other => Err(syn::Error::new_spanned(
                &meta,
                format!(
                    "неизвестное правило `{other}`: поддержаны length, range, email, required, nested, custom"
                ),
            )),
        }
    }
}

fn require_bare(meta: &Meta, rule: &str) -> syn::Result<()> {
    if matches!(meta, Meta::Path(_)) {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            meta,
            format!("правило `{rule}` не принимает аргументов"),
        ))
    }
}

fn parse_length(list: &MetaList) -> syn::Result<LengthBounds> {
    let entries = list.parse_args_with(Punctuated::<MetaNameValue, Token![,]>::parse_terminated)?;
    let mut min = None;
    let mut max = None;
    for entry in entries {
        if entry.path.is_ident("min") {
            if min.is_some() {
                return Err(syn::Error::new_spanned(
                    &entry.path,
                    "параметр `min` указан повторно",
                ));
            }
            min = Some(parse_usize(&entry.value)?);
        } else if entry.path.is_ident("max") {
            if max.is_some() {
                return Err(syn::Error::new_spanned(
                    &entry.path,
                    "параметр `max` указан повторно",
                ));
            }
            max = Some(parse_usize(&entry.value)?);
        } else {
            return Err(syn::Error::new_spanned(
                &entry.path,
                "length принимает только min и max",
            ));
        }
    }
    if min.is_none() && max.is_none() {
        return Err(syn::Error::new_spanned(
            list,
            "length требует хотя бы один параметр: min или max",
        ));
    }
    if let (Some(min), Some(max)) = (min, max) {
        if min > max {
            return Err(syn::Error::new_spanned(
                list,
                "length: min не может быть больше max",
            ));
        }
    }
    Ok(LengthBounds { min, max })
}

fn parse_range(list: &MetaList) -> syn::Result<RangeBounds> {
    let entries = list.parse_args_with(Punctuated::<MetaNameValue, Token![,]>::parse_terminated)?;
    let mut min = None;
    let mut max = None;
    for entry in entries {
        if entry.path.is_ident("min") {
            if min.is_some() {
                return Err(syn::Error::new_spanned(
                    &entry.path,
                    "параметр `min` указан повторно",
                ));
            }
            require_number(&entry.value)?;
            min = Some(entry.value);
        } else if entry.path.is_ident("max") {
            if max.is_some() {
                return Err(syn::Error::new_spanned(
                    &entry.path,
                    "параметр `max` указан повторно",
                ));
            }
            require_number(&entry.value)?;
            max = Some(entry.value);
        } else {
            return Err(syn::Error::new_spanned(
                &entry.path,
                "range принимает только min и max",
            ));
        }
    }
    if min.is_none() && max.is_none() {
        return Err(syn::Error::new_spanned(
            list,
            "range требует хотя бы один параметр: min или max",
        ));
    }
    Ok(RangeBounds { min, max })
}

fn parse_usize(expr: &Expr) -> syn::Result<usize> {
    let Expr::Lit(literal) = expr else {
        return Err(syn::Error::new_spanned(
            expr,
            "ожидается неотрицательное целое число",
        ));
    };
    let Lit::Int(value) = &literal.lit else {
        return Err(syn::Error::new_spanned(
            &literal.lit,
            "ожидается неотрицательное целое число",
        ));
    };
    value
        .base10_parse::<usize>()
        .map_err(|_| syn::Error::new_spanned(expr, "ожидается неотрицательное целое число"))
}

fn require_number(expr: &Expr) -> syn::Result<()> {
    let valid = match expr {
        Expr::Lit(literal) => matches!(literal.lit, Lit::Int(_) | Lit::Float(_)),
        Expr::Unary(unary) => match &*unary.expr {
            Expr::Lit(literal) => matches!(literal.lit, Lit::Int(_) | Lit::Float(_)),
            _ => false,
        },
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            expr,
            "ожидается числовой литерал, например 0, 1.5 или -10",
        ))
    }
}

fn option_inner(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Path(path) => {
            let segment = path.path.segments.last()?;
            if segment.ident != "Option" {
                return None;
            }
            let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
                return None;
            };
            arguments.args.iter().find_map(|argument| match argument {
                GenericArgument::Type(inner) => Some(inner),
                _ => None,
            })
        }
        Type::Group(group) => option_inner(&group.elem),
        Type::Paren(paren) => option_inner(&paren.elem),
        _ => None,
    }
}

fn is_string(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => path.path.is_ident("String"),
        Type::Reference(reference) => {
            matches!(&*reference.elem, Type::Path(path) if path.path.is_ident("str"))
                || is_string(&reference.elem)
        }
        Type::Group(group) => is_string(&group.elem),
        Type::Paren(paren) => is_string(&paren.elem),
        _ => false,
    }
}

fn is_numeric(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    let Some(segment) = path.path.segments.last() else {
        return false;
    };
    matches!(
        segment.ident.to_string().as_str(),
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
    )
}

fn is_primitive(ty: &Type) -> bool {
    is_string(ty)
        || is_numeric(ty)
        || matches!(
            ty,
            Type::Path(path) if path.path.is_ident("bool") || path.path.is_ident("char")
        )
}

fn check_target<'a>(field: &'a Field, rules: &Rules) -> syn::Result<Option<&'a Type>> {
    let ty = &field.ty;
    let inner = option_inner(ty);
    let value_ty = inner.unwrap_or(ty);
    if rules.length.is_some() && !is_string(value_ty) {
        return Err(syn::Error::new_spanned(
            ty,
            "правило `length` применимо только к String и &str",
        ));
    }
    if rules.email && !is_string(value_ty) {
        return Err(syn::Error::new_spanned(
            ty,
            "правило `email` применимо только к String и &str",
        ));
    }
    if rules.range.is_some() && !is_numeric(value_ty) {
        return Err(syn::Error::new_spanned(
            ty,
            "правило `range` применимо только к числам",
        ));
    }
    if rules.required && inner.is_none() && !is_string(ty) {
        return Err(syn::Error::new_spanned(
            ty,
            "правило `required` применимо только к Option, String и &str",
        ));
    }
    if rules.nested && is_primitive(value_ty) {
        return Err(syn::Error::new_spanned(
            ty,
            "правило `nested` применимо только к структурам, Option и Vec",
        ));
    }
    Ok(inner)
}

fn build_field(field: &Field, rules: &Rules) -> syn::Result<TokenStream2> {
    let name = field
        .ident
        .as_ref()
        .ok_or_else(|| syn::Error::new_spanned(field, "поле должно иметь имя"))?;
    let field_name = LitStr::new(&name.to_string(), name.span());
    let inner = check_target(field, rules)?;
    let value_ty = inner.unwrap_or(&field.ty);

    let mut checks = Vec::new();
    if let Some(length) = &rules.length {
        let min = option_tokens(length.min.map(|value| quote!(#value)));
        let max = option_tokens(length.max.map(|value| quote!(#value)));
        checks.push(quote! {
            ::silent_app::validation::check_length(
                &mut __errors,
                #field_name,
                __value,
                #min,
                #max,
            );
        });
    }
    if rules.email {
        checks.push(quote! {
            ::silent_app::validation::check_email(&mut __errors, #field_name, __value);
        });
    }
    if let Some(range) = &rules.range {
        let (condition, message) = range_check(range, field)?;
        checks.push(quote! {
            if #condition {
                __errors.push(#field_name, "range", #message);
            }
        });
    }
    if rules.nested {
        checks.push(quote! {
            if let ::core::result::Result::Err(__nested) =
                <#value_ty as ::silent_app::Validate>::validate(__value)
            {
                __errors.merge(__nested.prefixed(#field_name));
            }
        });
    }
    if let Some(custom) = &rules.custom {
        checks.push(quote! {
            if let ::core::result::Result::Err(__message) = (#custom)(__value) {
                __errors.push(#field_name, "custom", __message);
            }
        });
    }

    if inner.is_some() {
        let required = if rules.required {
            if is_string(value_ty) {
                quote! {
                    if ::core::option::Option::as_ref(&self.#name)
                        .is_none_or(|__item| __item.is_empty())
                    {
                        __errors.push(#field_name, "required", "field is required");
                    }
                }
            } else {
                quote! {
                    if ::core::option::Option::is_none(&self.#name) {
                        __errors.push(#field_name, "required", "field is required");
                    }
                }
            }
        } else {
            quote!()
        };
        let guarded = if checks.is_empty() {
            quote!()
        } else {
            quote! {
                if let ::core::option::Option::Some(__value) =
                    ::core::option::Option::as_ref(&self.#name)
                {
                    #(#checks)*
                }
            }
        };
        Ok(quote! {
            #required
            #guarded
        })
    } else {
        let required = if rules.required {
            quote! {
                if __value.is_empty() {
                    __errors.push(#field_name, "required", "field is required");
                }
            }
        } else {
            quote!()
        };
        Ok(quote! {
            {
                let __value = &self.#name;
                #required
                #(#checks)*
            }
        })
    }
}

fn option_tokens(value: Option<TokenStream2>) -> TokenStream2 {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
}

fn range_check(range: &RangeBounds, field: &Field) -> syn::Result<(TokenStream2, TokenStream2)> {
    match (&range.min, &range.max) {
        (Some(min), Some(max)) => Ok((
            quote!(*__value < #min || *__value > #max),
            quote!(::std::format!("must be between {} and {}", #min, #max)),
        )),
        (Some(min), None) => Ok((
            quote!(*__value < #min),
            quote!(::std::format!("must be at least {}", #min)),
        )),
        (None, Some(max)) => Ok((
            quote!(*__value > #max),
            quote!(::std::format!("must not exceed {}", #max)),
        )),
        (None, None) => Err(syn::Error::new_spanned(
            field,
            "range требует хотя бы один параметр: min или max",
        )),
    }
}

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            name,
            "#[derive(Validate)] поддерживается только для структур",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            name,
            "#[derive(Validate)] требует структуру с именованными полями",
        ));
    };

    let mut checks = Vec::new();
    for field in &fields.named {
        let rules = Rules::parse(field)?;
        checks.push(build_field(field, &rules)?);
    }

    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::silent_app::Validate for #name #ty_generics #where_clause {
            fn validate(&self) -> ::core::result::Result<(), ::silent_app::ValidationErrors> {
                let mut __errors = ::silent_app::ValidationErrors::new();
                #(#checks)*
                __errors.into_result()
            }
        }
    })
}
