//! `SliceElem` trait which lets a slice parameter accept both owned and borrowed elements.
//!
//! A query struct with array parameters is generic over the element type of each slice:
//!
//! ```ignore
//! pub struct BooksByTags<'a, __Tags = String> {
//!     tags: &'a [__Tags],
//! }
//! impl<'a, __Tags: SliceElem<String, str>> BooksByTags<'a, __Tags> { /* ... */ }
//! ```
//!
//! `SliceElem<T, B>` is sealed. It is implemented only for the owned type `T` (`rs_type`)
//! and the borrowed type `&B` (`&rs_slice`, or `&rs_type` if `rs_slice` is not set),
//! so `tags` above accepts `&[String]` and `&[&str]` but not `&[&String]`.
//! The borrowed type is a parameter of the trait, so columns sharing the owned type
//! but having different `rs_slice` never accept each other's borrowed type.
//!
//! Each database crate supplies the bounds which an element must satisfy to be bound
//! as a parameter via [`super::DbCrate::slice_elem_bounds`]. They become supertraits of
//! `SliceElem`, so generic code can bind `&[E]` knowing only `E: SliceElem<T, B>`.
//!
//! The generated code looks like below:
//!
//! ```ignore
//! mod __sealed {
//!     pub trait Sealed<T, B: ?Sized> {}
//!     impl<T, B: ?Sized> Sealed<T, B> for T {}
//! }
//! pub trait SliceElem<T, B: ?Sized>: __sealed::Sealed<T, B> + ToSql + Sync {}
//! impl<T, B: ?Sized, E: __sealed::Sealed<T, B> + ToSql + Sync> SliceElem<T, B> for E {}
//! impl __sealed::Sealed<String, str> for &str {}
//! ```

use quote::ToTokens as _;
use syn::{Token, punctuated::Punctuated};

use crate::query::SliceElemType;

/// Bounds of a type parameter, e.g. `ToSql + Sync`
pub(crate) type Bounds = Punctuated<syn::TypeParamBound, Token![+]>;

/// Name of the trait bounding element types of slice parameters
fn trait_ident() -> syn::Ident {
    quote::format_ident!("SliceElem")
}

/// Name of the private module which holds the sealing trait
fn sealed_mod_ident() -> syn::Ident {
    quote::format_ident!("__sealed")
}

/// `SliceElem<#owned, #borrowed>`
pub(crate) fn bound(elem: &SliceElemType) -> syn::TypeParamBound {
    let ident = trait_ident();
    let SliceElemType { owned, borrowed } = elem;
    syn::parse_quote! { #ident<#owned, #borrowed> }
}

/// Items defining `SliceElem` for `elems`. Returns nothing if `elems` is empty.
///
/// The owned type is covered by a blanket implementation. The borrowed type needs
/// a concrete implementation for each `(owned, borrowed)` pair, because a blanket over
/// `&B` would overlap with the one over `T` when `T = &B`. Duplicated implementations
/// are removed by comparing their tokens, so the same type must be spelled the same way
/// (e.g. not mixing `String` and `std::string::String`).
pub(crate) fn definitions(bounds: &Bounds, elems: &[SliceElemType]) -> Vec<syn::Item> {
    if elems.is_empty() {
        return Vec::new();
    }

    let trait_ident = trait_ident();
    let sealed = sealed_mod_ident();

    let supertraits: Bounds = std::iter::once::<syn::TypeParamBound>(syn::parse_quote! {
        #sealed::Sealed<T, B>
    })
    .chain(bounds.iter().cloned())
    .collect();

    let mut items: Vec<syn::Item> = vec![
        syn::parse_quote! {
            mod #sealed {
                pub trait Sealed<T, B: ?Sized> {}
                impl<T, B: ?Sized> Sealed<T, B> for T {}
            }
        },
        syn::parse_quote! {
            /// Element type of slice parameters.
            ///
            /// Implemented for the owned type `T` and the borrowed type `&B`, i.e. `rs_type` and `rs_slice`
            /// in the config. e.g. a slice parameter bounded by `SliceElem<String, str>` accepts both
            /// `&[String]` and `&[&str]`.
            pub trait #trait_ident<T, B: ?Sized>: #supertraits {}
        },
        syn::parse_quote! {
            impl<T, B: ?Sized, E: #supertraits> #trait_ident<T, B> for E {}
        },
    ];

    let mut seen = std::collections::HashSet::new();
    for SliceElemType { owned, borrowed } in elems {
        let borrowed_impl: syn::ItemImpl = syn::parse_quote! {
            impl #sealed::Sealed<#owned, #borrowed> for &#borrowed {}
        };
        if seen.insert(borrowed_impl.to_token_stream().to_string()) {
            items.push(syn::Item::Impl(borrowed_impl));
        }
    }

    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elem(owned: &str, borrowed: &str) -> SliceElemType {
        SliceElemType {
            owned: syn::parse_str(owned).unwrap(),
            borrowed: syn::parse_str(borrowed).unwrap(),
        }
    }

    fn unparse(items: Vec<syn::Item>) -> String {
        prettyplease::unparse(&syn::File {
            shebang: None,
            frontmatter: None,
            attrs: vec![],
            items,
        })
    }

    #[test]
    fn test_definitions() {
        let bounds: Bounds = syn::parse_quote! { ToSql + Sync };
        let elems = [
            elem("String", "str"),
            elem("i64", "i64"),
            // duplicated element types are generated once
            elem("String", "str"),
        ];
        let code = unparse(definitions(&bounds, &elems));

        assert!(code.contains(
            "pub trait SliceElem<T, B: ?Sized>: __sealed::Sealed<T, B> + ToSql + Sync {}"
        ));
        assert!(code.contains("impl<T, B: ?Sized> Sealed<T, B> for T {}"));
        assert_eq!(
            code.matches("impl __sealed::Sealed<String, str> for &str {}")
                .count(),
            1
        );
        assert!(code.contains("impl __sealed::Sealed<i64, i64> for &i64 {}"));
    }

    #[test]
    fn test_definitions_keyed_by_borrowed_type() {
        // columns sharing the owned type must not accept each other's borrowed type
        let bounds: Bounds = syn::parse_quote! { ToSql + Sync };
        let elems = [elem("String", "str"), elem("String", "String")];
        let code = unparse(definitions(&bounds, &elems));

        assert!(code.contains("impl __sealed::Sealed<String, str> for &str {}"));
        assert!(code.contains("impl __sealed::Sealed<String, String> for &String {}"));
        assert!(!code.contains("Sealed<String, str> for &String"));
        assert!(!code.contains("Sealed<String, String> for &str"));
    }

    #[test]
    fn test_definitions_without_elems() {
        let bounds: Bounds = syn::parse_quote! { ToSql + Sync };
        assert!(definitions(&bounds, &[]).is_empty());
    }

    #[test]
    fn test_bound() {
        let expected: syn::TypeParamBound = syn::parse_quote! { SliceElem<String, str> };
        assert_eq!(
            bound(&elem("String", "str")).to_token_stream().to_string(),
            expected.to_token_stream().to_string()
        );
    }
}
