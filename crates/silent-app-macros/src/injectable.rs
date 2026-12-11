use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Attribute, Fields, FnArg, ImplItem, Item, ItemImpl, ItemStruct, ReturnType, Type};

use crate::di;

pub(crate) fn expand(args: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    if !args.is_empty() {
        return Err(syn::Error::new_spanned(
            args,
            "#[injectable] не принимает аргументы",
        ));
    }
    let item: Item = syn::parse2(item)?;
    match item {
        Item::Struct(item_struct) => expand_struct(item_struct),
        Item::Impl(item_impl) => expand_impl(item_impl),
        other => Err(syn::Error::new_spanned(
            other,
            "#[injectable] применяется к struct или impl с fn new",
        )),
    }
}

pub(crate) fn build_impl(
    item_impl: &ItemImpl,
    argument_types: &[Type],
) -> syn::Result<TokenStream2> {
    let self_ty = &item_impl.self_ty;
    let self_ident = di::type_ident(self_ty);
    let mut bindings = Vec::new();
    let mut arguments = Vec::new();
    for (index, ty) in argument_types.iter().enumerate() {
        di::reject_self_dependency(ty, self_ident, ty.span())?;
        let expression = di::resolve(ty, ty.span())?;
        let name = format_ident!("__di_arg_{index}");
        bindings.push(quote!(let #name: #ty = #expression;));
        arguments.push(name);
    }
    let (impl_generics, ty_generics, where_clause) = item_impl.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::silent_app::Injectable for #self_ty #ty_generics #where_clause {
            fn inject(
                __ctx: &::silent_app::AppContext,
            ) -> ::core::result::Result<Self, ::silent_app::DiError> {
                #(#bindings)*
                ::core::result::Result::Ok(<#self_ty>::new(#(#arguments),*))
            }
        }
    })
}

pub(crate) fn constructor_types(item_impl: &ItemImpl) -> syn::Result<Option<Vec<Type>>> {
    for entry in &item_impl.items {
        let ImplItem::Fn(method) = entry else {
            continue;
        };
        if method.sig.ident != "new" {
            continue;
        }
        if method.sig.receiver().is_some()
            || method.sig.asyncness.is_some()
            || !matches!(method.sig.safety, syn::Safety::Default)
            || !method.sig.generics.params.is_empty()
            || !returns_self(&method.sig.output, &item_impl.self_ty)
        {
            return Ok(None);
        }
        let mut types = Vec::new();
        for input in &method.sig.inputs {
            match input {
                FnArg::Typed(argument) => types.push((*argument.ty).clone()),
                FnArg::Receiver(_) => return Ok(None),
            }
        }
        return Ok(Some(types));
    }
    Ok(None)
}

fn expand_impl(item_impl: ItemImpl) -> syn::Result<TokenStream2> {
    if let Some((path, _)) = &item_impl.trait_ {
        return Err(syn::Error::new_spanned(
            path,
            "#[injectable] применяется к impl-блоку без trait",
        ));
    }
    if !item_impl.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item_impl.generics,
            "#[injectable] не поддерживает generic impl с конструктором",
        ));
    }
    let Some(types) = constructor_types(&item_impl)? else {
        return Err(syn::Error::new_spanned(
            &item_impl,
            "#[injectable] на impl требует ассоциированный `fn new(...) -> Self` без generics",
        ));
    };
    let injectable = build_impl(&item_impl, &types)?;
    Ok(quote! {
        #item_impl
        #injectable
    })
}

fn expand_struct(mut item_struct: ItemStruct) -> syn::Result<TokenStream2> {
    if !item_struct.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item_struct.generics,
            "#[injectable] не поддерживает generic struct",
        ));
    }
    let Fields::Named(fields) = &mut item_struct.fields else {
        return Err(syn::Error::new_spanned(
            &item_struct.fields,
            "#[injectable] поддерживает только struct с именованными полями",
        ));
    };

    let mut initializers = Vec::new();
    for field in fields.named.iter_mut() {
        let injected = take_inject(&mut field.attrs);
        let Some(name) = &field.ident else {
            return Err(syn::Error::new(field.span(), "поле должно иметь имя"));
        };
        if !injected {
            return Err(syn::Error::new(
                field.span(),
                format!("поле `{name}` должно быть помечено #[inject]"),
            ));
        }
        di::reject_self_dependency(&field.ty, Some(&item_struct.ident), field.ty.span())?;
        let expression = di::resolve(&field.ty, field.ty.span())?;
        initializers.push(quote!(#name: #expression));
    }

    if initializers.is_empty() {
        return Err(syn::Error::new_spanned(
            &item_struct,
            "#[injectable] требует хотя бы одно поле с #[inject]",
        ));
    }

    let name = &item_struct.ident;
    Ok(quote! {
        #item_struct

        impl ::silent_app::Injectable for #name {
            fn inject(
                __ctx: &::silent_app::AppContext,
            ) -> ::core::result::Result<Self, ::silent_app::DiError> {
                ::core::result::Result::Ok(Self {
                    #(#initializers),*
                })
            }
        }
    })
}

fn take_inject(attributes: &mut Vec<Attribute>) -> bool {
    let mut found = false;
    attributes.retain(|attribute| {
        if attribute.path().is_ident("inject") {
            found = true;
            false
        } else {
            true
        }
    });
    found
}

fn returns_self(output: &ReturnType, self_ty: &Type) -> bool {
    let ReturnType::Type(_, ty) = output else {
        return false;
    };
    let Some(ident) = di::type_ident(ty) else {
        return false;
    };
    if ident == "Self" {
        return true;
    }
    di::type_ident(self_ty).is_some_and(|name| name == ident)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn impl_item(tokens: TokenStream2) -> ItemImpl {
        syn::parse2(tokens).expect("impl")
    }

    #[test]
    fn detects_constructor_arguments() {
        let item = impl_item(quote! {
            impl Service {
                fn new(store: ::std::sync::Arc<Store>, name: String) -> Self {
                    Self { store, name }
                }
            }
        });
        let types = constructor_types(&item)
            .expect("types")
            .expect("constructor");
        assert_eq!(types.len(), 2);
    }

    #[test]
    fn ignores_constructors_with_receiver() {
        let item = impl_item(quote! {
            impl Service {
                fn new(&self) -> Self {
                    Self
                }
            }
        });
        assert!(constructor_types(&item).expect("types").is_none());
    }

    #[test]
    fn rejects_direct_self_dependency() {
        let item: ItemStruct = syn::parse_quote! {
            struct Service {
                #[inject]
                next: Arc<Service>,
            }
        };
        let error = expand_struct(item).expect_err("cycle");
        assert!(error.to_string().contains("цикл"));
    }

    #[test]
    fn rejects_reference_dependency() {
        let item: ItemStruct = syn::parse_quote! {
            struct Service {
                #[inject]
                store: &'static Store,
            }
        };
        let error = expand_struct(item).expect_err("reference");
        assert!(error.to_string().contains("ссылки"));
    }

    #[test]
    fn rejects_unmarked_field() {
        let item: ItemStruct = syn::parse_quote! {
            struct Service {
                store: Arc<Store>,
            }
        };
        let error = expand_struct(item).expect_err("unmarked");
        assert!(error.to_string().contains("#[inject]"));
    }
}
