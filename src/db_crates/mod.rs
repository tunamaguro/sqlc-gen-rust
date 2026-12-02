use syn::ext::IdentExt;

use crate::query::{self, DbEnum, DbTypeMap, Query, ReturningRows, TypeMapper};

mod postgres;
mod rusqlite;
mod sqlx;

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
pub enum SupportedDbCrate {
    Postgres(postgres::Postgres),
    Sqlx(sqlx::Sqlx),
    Rusqlite(rusqlite::Rusqlite),
}

pub(super) trait DbCrate {
    fn type_map(&self) -> Box<dyn TypeMapper>;

    // Generate DB type to Rust type mapping
    fn db_type_map(&self) -> DbTypeMap {
        DbTypeMap::from_dyn(self.type_map())
    }

    /// Generate top `use` or `fn`
    fn init(&self) -> proc_macro2::TokenStream {
        proc_macro2::TokenStream::new()
    }

    /// Generate crate specific implementation for `SliceParam`
    fn slice_param_impl(&self) -> proc_macro2::TokenStream {
        proc_macro2::TokenStream::new()
    }

    /// Generate enum
    fn defined_enum(&self, enum_type: &DbEnum) -> proc_macro2::TokenStream;
    /// Generate returning row and query fn
    fn generate_query(&self, row: &ReturningRows, query: &Query) -> proc_macro2::TokenStream;
}

impl DbCrate for SupportedDbCrate {
    fn type_map(&self) -> Box<dyn TypeMapper> {
        match self {
            Self::Postgres(postgres) => postgres.type_map(),
            Self::Sqlx(sqlx) => sqlx.type_map(),
            Self::Rusqlite(rusqlite) => rusqlite.type_map(),
        }
    }

    fn init(&self) -> proc_macro2::TokenStream {
        match self {
            Self::Postgres(postgres) => postgres.init(),
            Self::Sqlx(sqlx) => sqlx.init(),
            Self::Rusqlite(rusqlite) => rusqlite.init(),
        }
    }

    fn slice_param_impl(&self) -> proc_macro2::TokenStream {
        match self {
            Self::Postgres(postgres) => postgres.slice_param_impl(),
            Self::Sqlx(sqlx) => sqlx.slice_param_impl(),
            Self::Rusqlite(rusqlite) => rusqlite.slice_param_impl(),
        }
    }

    fn defined_enum(&self, enum_type: &DbEnum) -> proc_macro2::TokenStream {
        match self {
            Self::Postgres(postgres) => postgres.defined_enum(enum_type),
            Self::Sqlx(sqlx) => sqlx.defined_enum(enum_type),
            Self::Rusqlite(rusqlite) => rusqlite.defined_enum(enum_type),
        }
    }

    fn generate_query(&self, row: &ReturningRows, query: &Query) -> proc_macro2::TokenStream {
        match self {
            Self::Postgres(postgres) => postgres.generate_query(row, query),
            Self::Sqlx(sqlx) => sqlx.generate_query(row, query),
            Self::Rusqlite(rusqlite) => rusqlite.generate_query(row, query),
        }
    }
}

impl Default for SupportedDbCrate {
    fn default() -> Self {
        Self::Postgres(postgres::Postgres::Tokio)
    }
}

/// Max length of owned array (e.g. `&[String; N]`) accepted by `SliceParam` when owned != borrowed
const OWNED_ARRAY_MAX_LEN: usize = 32;

/// Generate `SliceParam` enum and its `From` implementations.
///
/// `SliceParam` accepts both owned values (e.g. `&[String]`) and references (e.g. `&[&str]`)
/// so callers do not need to allocate when they only have references.
///
/// `pairs` is a list of `(owned, borrowed)` element types used in queries.
/// Returns empty tokens if no queries use array parameters.
pub(crate) fn make_slice_param<'a, I>(db_crate: &impl DbCrate, pairs: I) -> proc_macro2::TokenStream
where
    I: IntoIterator<Item = &'a (proc_macro2::TokenStream, proc_macro2::TokenStream)>,
{
    let ident = query::slice_param_ident();

    let pairs = pairs.into_iter().collect::<Vec<_>>();
    if pairs.is_empty() {
        return proc_macro2::TokenStream::new();
    }

    // `From` implementations for owned != borrowed (e.g. `String`/`str`) are generated per type pair.
    // owned == borrowed (e.g. `i64`, enums) is covered by generic implementations below,
    // so that the same type with different spellings (e.g. type aliases) does not conflict.
    let owned_array_macro = quote::format_ident!("__impl_slice_param_owned_array");
    let mut seen = std::collections::BTreeSet::new();
    let borrowed_from_impls = pairs
        .into_iter()
        .filter_map(|(owned, borrowed)| {
            let owned_key = owned.to_string();
            let borrowed_key = borrowed.to_string();
            (owned_key != borrowed_key && seen.insert((owned_key, borrowed_key)))
                .then_some((owned, borrowed))
        })
        .map(|(owned, borrowed)| {
            quote::quote! {
                impl<'a> From<&'a [&'a #borrowed]> for #ident<'a, #owned, #borrowed> {
                    fn from(value: &'a [&'a #borrowed]) -> Self {
                        Self::Borrowed(value)
                    }
                }
                impl<'a, const N: usize> From<&'a [&'a #borrowed; N]> for #ident<'a, #owned, #borrowed> {
                    fn from(value: &'a [&'a #borrowed; N]) -> Self {
                        Self::Borrowed(value.as_slice())
                    }
                }
                impl<'a> From<&'a Vec<&'a #borrowed>> for #ident<'a, #owned, #borrowed> {
                    fn from(value: &'a Vec<&'a #borrowed>) -> Self {
                        Self::Borrowed(value.as_slice())
                    }
                }
                #owned_array_macro!(#owned, #borrowed);
            }
        })
        .collect::<Vec<_>>();

    let owned_array_lens = (1..=OWNED_ARRAY_MAX_LEN).map(proc_macro2::Literal::usize_unsuffixed);

    let crate_impl = db_crate.slice_param_impl();
    let into_ident = query::into_slice_param_ident();

    quote::quote! {
        /// Array parameter which accepts both owned values (`&[String]`) and references (`&[&str]`).
        #[derive(Debug)]
        pub enum #ident<'a, O, B: ?Sized> {
            Owned(&'a [O]),
            Borrowed(&'a [&'a B]),
        }

        // `#[derive(Clone, Copy)]` requires `O: Copy, B: Copy`,
        // so `SliceParam<String, str>` would not be `Copy`.
        impl<'a, O, B: ?Sized> Clone for #ident<'a, O, B> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<'a, O, B: ?Sized> Copy for #ident<'a, O, B> {}

        impl<'a, O, B: ?Sized> From<&'a [O]> for #ident<'a, O, B> {
            fn from(value: &'a [O]) -> Self {
                Self::Owned(value)
            }
        }

        impl<'a, O, B: ?Sized> From<&'a Vec<O>> for #ident<'a, O, B> {
            fn from(value: &'a Vec<O>) -> Self {
                Self::Owned(value.as_slice())
            }
        }

        // `From<&[_; N]>` is implemented for only one of owned/borrowed,
        // otherwise `&[]` cannot be inferred.
        // - owned == borrowed (e.g. `i64`): `&[1, 2]`
        // - owned != borrowed (e.g. `String`/`str`): `&["a", "b"]`
        impl<'a, O, const N: usize> From<&'a [O; N]> for #ident<'a, O, O> {
            fn from(value: &'a [O; N]) -> Self {
                Self::Owned(value.as_slice())
            }
        }

        impl<'a, O> From<&'a [&'a O]> for #ident<'a, O, O> {
            fn from(value: &'a [&'a O]) -> Self {
                Self::Borrowed(value)
            }
        }

        impl<'a, O> From<&'a Vec<&'a O>> for #ident<'a, O, O> {
            fn from(value: &'a Vec<&'a O>) -> Self {
                Self::Borrowed(value.as_slice())
            }
        }

        // `From<&[O; N]>` for owned != borrowed (e.g. `&[String; N]`).
        // `N = 0` is excluded so that `&[]` is inferred as `&[&B; 0]`.
        macro_rules! #owned_array_macro {
            ($owned:ty, $borrowed:ty) => {
                #owned_array_macro!($owned, $borrowed; #(#owned_array_lens)*);
            };
            ($owned:ty, $borrowed:ty; $($n:literal)*) => {
                $(
                    impl<'a> From<&'a [$owned; $n]> for #ident<'a, $owned, $borrowed> {
                        fn from(value: &'a [$owned; $n]) -> Self {
                            Self::Owned(value.as_slice())
                        }
                    }
                )*
            };
        }

        #(#borrowed_from_impls)*

        /// Conversion from setter argument into array parameter.
        ///
        /// - `SliceParam`: pass `&[T]`, `&[&T]`, `&Vec<T>`, `&Vec<&T>`, `&[T; N]` or `&[&T; N]`.
        ///   For types like `String`/`str`, `&[String; N]` is accepted up to `N = 32`.
        /// - `Option<SliceParam>`: pass the same values for `Some`, or `None` for `NULL`.
        pub trait #into_ident<T> {
            fn into_slice_param(self) -> T;
        }

        impl<'a, O: 'a, B: ?Sized + 'a, T> #into_ident<#ident<'a, O, B>> for T
        where
            T: Into<#ident<'a, O, B>>,
        {
            fn into_slice_param(self) -> #ident<'a, O, B> {
                self.into()
            }
        }

        impl<'a, O: 'a, B: ?Sized + 'a, T> #into_ident<Option<#ident<'a, O, B>>> for T
        where
            T: Into<#ident<'a, O, B>>,
        {
            fn into_slice_param(self) -> Option<#ident<'a, O, B>> {
                Some(self.into())
            }
        }

        // Only one `Option` implementation exists so that `None` can be inferred.
        impl<'a, O: 'a, B: ?Sized + 'a> #into_ident<Option<#ident<'a, O, B>>> for Option<#ident<'a, O, B>> {
            fn into_slice_param(self) -> Option<#ident<'a, O, B>> {
                self
            }
        }

        #crate_impl
    }
}

/// `SliceParam::len` used to expand query placeholders (MySQL / SQLite)
fn slice_param_len_impl() -> proc_macro2::TokenStream {
    let ident = query::slice_param_ident();
    quote::quote! {
        impl<'a, O, B: ?Sized> #ident<'a, O, B> {
            const fn len(&self) -> usize {
                match self {
                    Self::Owned(v) => v.len(),
                    Self::Borrowed(v) => v.len(),
                }
            }
        }
    }
}

fn make_return_row(row: &query::ReturningRows) -> proc_macro2::TokenStream {
    let ident = &row.struct_ident();
    let row_attribute = &row.attributes;
    let fields = row.fields.iter().map(|field| {
        let field_name = &field.name;
        let field_typ = field.typ.to_row_tokens();
        let attribute = &field.attribute;
        quote::quote! {
            #attribute
            pub #field_name:#field_typ
        }
    });
    quote::quote! {
        #row_attribute
        pub struct #ident {
            #(#fields,)*
        }
    }
}

enum DataBaseKind {
    Postgres,
    MySql,
    Sqlite,
}

struct QueryAst<'a> {
    pub ident: syn::Ident,
    pub lifetime: syn::Lifetime,
    query: &'a Query,
    kind: DataBaseKind,
}

impl<'a> QueryAst<'a> {
    fn new(query: &'a Query, kind: DataBaseKind) -> Self {
        let ident = crate::value_ident(&query.query_name);
        let lifetime = syn::Lifetime::new("'a", proc_macro2::Span::call_site());
        Self {
            ident,
            lifetime,
            query,
            kind,
        }
    }

    fn fields(&self) -> impl Iterator<Item = &query::ColumnField> {
        self.query.fields.iter()
    }

    fn need_lifetime(&self) -> bool {
        self.fields().any(|f| f.typ.need_lifetime())
    }

    fn need_expand_query(&self) -> bool {
        if matches!(self.kind, DataBaseKind::Postgres) {
            return false;
        }

        self.fields().any(|f| f.typ.is_array())
    }

    fn make_builder_setter(&self) -> proc_macro2::TokenStream {
        use quote::ToTokens;
        let num_params = self.query.fields.len();
        let fields_tuple = (0..num_params)
            .map(|_| quote::quote! {()})
            .collect::<Vec<_>>();

        let lifetime = &self.lifetime;
        let struct_ident = &self.ident;
        let builder_ident = crate::value_ident(&format!("{}Builder", struct_ident));

        let field_list = self
            .fields()
            .map(|f| &f.name)
            .map(|n| n.to_token_stream())
            .collect::<Vec<_>>();

        let typ_list = self
            .fields()
            .map(|f| &f.typ)
            .map(|typ| typ.to_param_tokens(lifetime))
            .collect::<Vec<_>>();

        // implement `GetXXX::builder`
        let impl_struct_tt = if self.need_lifetime() {
            quote::quote! {
                impl <#lifetime> #struct_ident<#lifetime>{
                    pub const fn builder()->#builder_ident<#lifetime, (#(#fields_tuple,)*)>{
                        #builder_ident{
                            fields: (#(#fields_tuple,)*),
                            _phantom: std::marker::PhantomData
                        }
                    }
                }
            }
        } else {
            quote::quote! {
                impl #struct_ident{
                    pub const fn builder()->#builder_ident<'static, (#(#fields_tuple,)*)>{
                        #builder_ident{
                            fields: (#(#fields_tuple,)*),
                            _phantom: std::marker::PhantomData
                        }
                    }
                }
            }
        };

        // implement `GetXXXBuilder`
        let builder_tt = quote::quote! {
            pub struct #builder_ident<#lifetime, Fields = (#(#fields_tuple,)*)>{
                fields: Fields,
                _phantom: std::marker::PhantomData<&#lifetime ()>
            }
        };

        // implement `GetXXXBuilder`
        let builder_setter_tt = {
            let typ_generics = self
                .fields()
                .map(|field| {
                    let ident = crate::value_ident(&field.name.unraw().to_string());
                    if ident == "Self" {
                        quote::format_ident!("Self_")
                    } else {
                        ident
                    }
                })
                .collect::<Vec<_>>();

            let setter_list = self
                .fields()
                .map(|f| {
                    let name = &f.name;
                    let arg_typ = f.typ.to_setter_tokens(lifetime);
                    let convert = f.typ.setter_conversion(name);
                    (arg_typ, convert)
                })
                .collect::<Vec<_>>();

            let mut result = quote::quote! {};
            for (idx, ((typ, name), (arg_typ, convert))) in typ_list
                .iter()
                .zip(field_list.iter())
                .zip(setter_list.iter())
                .enumerate()
            {
                let (generics_head, rest) = typ_generics.split_at(idx);
                let generics_tail = if rest.is_empty() { &[] } else { &rest[1..] };

                let (field_head, rest) = field_list.split_at(idx);
                let field_tail = if rest.is_empty() { &[] } else { &rest[1..] };

                let tt = quote::quote! {
                    impl <#lifetime,#(#generics_head,)* #(#generics_tail,)*> #builder_ident<#lifetime,(#(#generics_head,)* (), #(#generics_tail,)*)>{
                        pub fn #name(self, #name:#arg_typ)->#builder_ident<#lifetime,(#(#generics_head,)* #typ, #(#generics_tail,)*)>{
                            #convert
                            let (#(#field_head,)* (), #(#field_tail,)*) = self.fields;
                            let _phantom = self._phantom;

                            #builder_ident{
                                fields: (#(#field_head,)* #name, #(#field_tail,)*),
                                _phantom
                            }
                        }
                    }
                };

                result.extend(tt);
            }

            result
        };

        quote::quote! {
            #impl_struct_tt
            #builder_tt
            #builder_setter_tt
        }
    }

    fn make_builder_build(&self) -> proc_macro2::TokenStream {
        use quote::ToTokens;

        let lifetime = &self.lifetime;
        let struct_ident = &self.ident;
        let builder_ident = crate::value_ident(&format!("{}Builder", struct_ident));

        let field_list = self
            .fields()
            .map(|f| &f.name)
            .map(|n| n.to_token_stream())
            .collect::<Vec<_>>();

        let typ_list = self
            .fields()
            .map(|f| &f.typ)
            .map(|typ| typ.to_param_tokens(lifetime))
            .collect::<Vec<_>>();

        let build_struct = if self.need_lifetime() {
            quote::quote! {#struct_ident<#lifetime>}
        } else {
            quote::quote! {#struct_ident}
        };

        if self.need_expand_query() {
            let query_ident = quote::format_ident!("__query");

            let query_builder =
                    self.query
                        .fields
                        .iter()
                        .filter(|f| f.typ.is_array())
                        .map(|f| {
                            let name = &f.name;
                            let marker = format!("/*SLICE:{}*/?", name);
                            quote::quote! {
                                let #query_ident = match #name.len(){
                                    0 => {
                                        #query_ident.replace(#marker, "NULL")
                                    }
                                    1 => {
                                        #query_ident.replace(#marker, "?")
                                    }
                                    n => {
                                        let to = core::iter::once("?").chain(core::iter::repeat(",?").take(n - 1)).collect::<String>();
                                        #query_ident.replace(#marker, &to)
                                    }
                                };
                            }
                        });

            quote::quote! {
                  impl <#lifetime> #builder_ident<#lifetime,(#(#typ_list,)*)>{
                    pub fn build(self)->#build_struct{
                        let (#(#field_list,)*) = self.fields;

                        let #query_ident = #struct_ident::QUERY;
                        #(#query_builder)*

                        #struct_ident{
                            #(#field_list,)*
                            __query: #query_ident.into()
                        }
                    }
                }
            }
        } else {
            quote::quote! {
                  impl <#lifetime> #builder_ident<#lifetime,(#(#typ_list,)*)>{
                    pub fn build(self)->#build_struct{
                        let (#(#field_list,)*) = self.fields;
                        #struct_ident{
                            #(#field_list,)*
                        }
                    }
                }
            }
        }
    }

    fn make_builder(&self) -> proc_macro2::TokenStream {
        let setter_tt = self.make_builder_setter();
        let build_tt = self.make_builder_build();

        quote::quote! {
            #setter_tt
            #build_tt
        }
    }
}

impl<'a> quote::ToTokens for QueryAst<'a> {
    fn to_tokens(&self, tokens: &mut proc_macro2::TokenStream) {
        let fields = self.fields().map(|f| {
            let name = &f.name;
            let typ = f.typ.to_param_tokens(&self.lifetime);
            quote::quote! {#name:#typ}
        });
        let ident = &self.ident;
        let lifetime = &self.lifetime;

        let query_str = self.query.query_str();

        let comments = &self.query.comments;
        let doc_attr = comments.iter().enumerate().map(|(idx, c)| {
            let suffix = if idx == (comments.len() - 1) {
                ""
            } else {
                "\\"
            };
            let c = format!("{c}{suffix}");
            quote::quote! {#[doc = #c]}
        });

        let tt = match (self.need_lifetime(), !self.query.fields.is_empty()) {
            (true, _) => {
                if self.need_expand_query() {
                    quote::quote! {
                        #(#doc_attr)*
                        pub struct #ident<#lifetime>{
                            #(#fields,)*
                            __query: String
                        }

                        impl <#lifetime> #ident<#lifetime>{
                            pub const QUERY : &'static str = #query_str;
                            pub fn query_str(&self)->&str{
                                &self.__query
                            }
                        }
                    }
                } else {
                    quote::quote! {
                        #(#doc_attr)*
                        pub struct #ident<#lifetime>{
                            #(#fields,)*
                        }

                        impl <#lifetime> #ident<#lifetime>{
                            pub const QUERY : &'static str = #query_str;
                            pub fn query_str(&self)->&str{
                                Self::QUERY
                            }
                        }
                    }
                }
            }
            (false, true) => {
                quote::quote! {
                        #(#doc_attr)*
                    pub struct #ident{
                        #(#fields,)*
                    }

                    impl #ident {
                        pub const QUERY : &'static str = #query_str;
                        pub fn query_str(&self)->&str{
                            Self::QUERY
                        }
                    }
                }
            }
            (false, false) => {
                quote::quote! {
                        #(#doc_attr)*
                    pub struct #ident;

                    impl #ident {
                        pub const QUERY : &'static str = #query_str;
                        pub fn query_str(&self)->&str{
                            Self::QUERY
                        }
                    }
                }
            }
        };

        tokens.extend(tt);
    }
}
