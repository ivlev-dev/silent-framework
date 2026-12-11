use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{GenericArgument, Ident, PathArguments, PathSegment, Type, TypePath};

#[derive(Clone, Copy)]
enum Special {
    App,
    AppContext,
}

pub(crate) fn resolve(ty: &Type, span: Span) -> syn::Result<TokenStream2> {
    validate(ty, span)?;

    if let Some(special) = special(ty) {
        return Ok(match special {
            Special::App => {
                quote!(<::silent_app::App as ::silent_app::Injectable>::inject(
                    __ctx
                )?)
            }
            Special::AppContext => quote!(__ctx.clone()),
        });
    }

    if let Some(inner) = wrapper(ty, "Arc") {
        validate_nested(inner, span)?;
        if let Some(special) = special(inner) {
            return Ok(match special {
                Special::App => quote!(::std::sync::Arc::new(
                    <::silent_app::App as ::silent_app::Injectable>::inject(__ctx)?
                )),
                Special::AppContext => quote!(::std::sync::Arc::new(__ctx.clone())),
            });
        }
        if is_wrapper(inner, "Arc") || is_wrapper(inner, "Option") {
            return Err(syn::Error::new(
                span,
                "вложенные Arc/Option не поддерживаются",
            ));
        }
        return Ok(quote!(
            __ctx
                .resolve_arc::<#inner>()
                .or_else(|_| __ctx.resolve::<::std::sync::Arc<#inner>>())?
        ));
    }

    if let Some(inner) = wrapper(ty, "Option") {
        validate_nested(inner, span)?;
        if let Some(special) = special(inner) {
            return Ok(match special {
                Special::App => quote!(__ctx.app().cloned()),
                Special::AppContext => {
                    quote!(::core::option::Option::Some(__ctx.clone()))
                }
            });
        }
        if let Some(arc_inner) = wrapper(inner, "Arc") {
            if is_wrapper(arc_inner, "Arc") || is_wrapper(arc_inner, "Option") {
                return Err(syn::Error::new(
                    span,
                    "вложенные Arc/Option не поддерживаются",
                ));
            }
            return Ok(quote!(
                __ctx
                    .resolve_optional_arc::<#arc_inner>()
                    .or_else(|| __ctx.resolve_optional::<::std::sync::Arc<#arc_inner>>())
            ));
        }
        if is_wrapper(inner, "Option") {
            return Err(syn::Error::new(span, "вложенный Option не поддерживается"));
        }
        return Ok(quote!(__ctx.resolve_optional::<#inner>()));
    }

    Ok(quote!(__ctx.resolve::<#ty>()?))
}

pub(crate) fn reject_self_dependency(
    ty: &Type,
    target: Option<&Ident>,
    span: Span,
) -> syn::Result<()> {
    let Some(target) = target else {
        return Ok(());
    };
    if mentions(ty, &target.to_string()) {
        return Err(syn::Error::new(
            span,
            format!("обнаружен цикл зависимости: `{target}` зависит от самой себя"),
        ));
    }
    Ok(())
}

pub(crate) fn type_ident(ty: &Type) -> Option<&Ident> {
    match ty {
        Type::Path(path) => path.path.segments.last().map(|segment| &segment.ident),
        Type::Group(group) => type_ident(&group.elem),
        Type::Paren(paren) => type_ident(&paren.elem),
        _ => None,
    }
}

fn validate(ty: &Type, span: Span) -> syn::Result<()> {
    match ty {
        Type::Reference(_) => {
            return Err(syn::Error::new(
                span,
                "DI не поддерживает ссылки: используйте владеющий тип, Arc<T> или State<T>",
            ));
        }
        Type::TraitObject(_) => {
            return Err(syn::Error::new(
                span,
                "DI не поддерживает trait-объекты: предоставьте конкретный тип или Arc<Concrete>",
            ));
        }
        Type::ImplTrait(_) => {
            return Err(syn::Error::new(span, "DI не поддерживает impl Trait"));
        }
        Type::Ptr(_) => {
            return Err(syn::Error::new(span, "DI не поддерживает сырые указатели"));
        }
        Type::FnPtr(_) => {
            return Err(syn::Error::new(
                span,
                "DI не поддерживает function pointers: оберните их в новый тип",
            ));
        }
        Type::Infer(_) => {
            return Err(syn::Error::new(span, "DI требует явный тип зависимости"));
        }
        Type::Never(_) => {
            return Err(syn::Error::new(span, "DI не поддерживает тип `!`"));
        }
        Type::Slice(_) | Type::Array(_) | Type::Tuple(_) => {
            return Err(syn::Error::new(
                span,
                "DI поддерживает именованные типы, Arc<T> и Option<T>",
            ));
        }
        Type::Group(group) => validate(&group.elem, span)?,
        Type::Paren(paren) => validate(&paren.elem, span)?,
        Type::Path(path) => validate_path(path, span)?,
        _ => {}
    }
    Ok(())
}

fn validate_nested(ty: &Type, span: Span) -> syn::Result<()> {
    validate(ty, span)
}

fn validate_path(path: &TypePath, span: Span) -> syn::Result<()> {
    if path.qself.is_some() {
        return Err(syn::Error::new(
            span,
            "DI не поддерживает qualified paths как зависимости",
        ));
    }
    for segment in &path.path.segments {
        match &segment.arguments {
            PathArguments::AngleBracketed(arguments) => {
                for argument in &arguments.args {
                    match argument {
                        GenericArgument::Type(ty) => validate_nested(ty, span)?,
                        GenericArgument::Lifetime(_) => {
                            return Err(syn::Error::new(
                                span,
                                "DI не поддерживает зависимости с временем жизни",
                            ));
                        }
                        GenericArgument::Const(_) => {
                            return Err(syn::Error::new(
                                span,
                                "DI не поддерживает const-generic зависимости",
                            ));
                        }
                        _ => {}
                    }
                }
            }
            PathArguments::Parenthesized(_) => {
                return Err(syn::Error::new(
                    span,
                    "DI не поддерживает Fn-подобные зависимости",
                ));
            }
            PathArguments::None => {}
        }
    }
    Ok(())
}

fn special(ty: &Type) -> Option<Special> {
    let segment = last_segment(ty)?;
    match segment.ident.to_string().as_str() {
        "App" => Some(Special::App),
        "AppContext" => Some(Special::AppContext),
        _ => None,
    }
}

fn wrapper<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let segment = last_segment(ty)?;
    if segment.ident != name {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    arguments.args.iter().find_map(|argument| match argument {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

fn is_wrapper(ty: &Type, name: &str) -> bool {
    wrapper(ty, name).is_some()
}

fn last_segment(ty: &Type) -> Option<&PathSegment> {
    match ty {
        Type::Path(path) => path.path.segments.last(),
        Type::Group(group) => last_segment(&group.elem),
        Type::Paren(paren) => last_segment(&paren.elem),
        _ => None,
    }
}

fn mentions(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Path(path) => path.path.segments.iter().any(|segment| {
            if segment.ident == name || segment.ident == "Self" {
                return true;
            }
            match &segment.arguments {
                PathArguments::AngleBracketed(arguments) => {
                    arguments.args.iter().any(|argument| match argument {
                        GenericArgument::Type(ty) => mentions(ty, name),
                        _ => false,
                    })
                }
                _ => false,
            }
        }),
        Type::Group(group) => mentions(&group.elem, name),
        Type::Paren(paren) => mentions(&paren.elem, name),
        Type::Reference(reference) => mentions(&reference.elem, name),
        Type::Slice(slice) => mentions(&slice.elem, name),
        Type::Array(array) => mentions(&array.elem, name),
        Type::Tuple(tuple) => tuple.elems.iter().any(|ty| mentions(ty, name)),
        _ => false,
    }
}
