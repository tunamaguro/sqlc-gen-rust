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

    /// Database crate specific bounds required to bind an element of array parameters
    fn array_elem_bounds(&self) -> proc_macro2::TokenStream;

    /// Generate the sealed trait which constrains elements of array parameters
    ///
    /// `slice_pairs` are `(owned, slice)` pairs of array elements, `&slice` is also accepted for `owned`
    fn array_elem_trait(
        &self,
        slice_pairs: &[(proc_macro2::TokenStream, proc_macro2::TokenStream)],
    ) -> proc_macro2::TokenStream {
        array_elem_trait(self.array_elem_bounds(), slice_pairs)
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

    fn array_elem_bounds(&self) -> proc_macro2::TokenStream {
        match self {
            Self::Postgres(postgres) => postgres.array_elem_bounds(),
            Self::Sqlx(sqlx) => sqlx.array_elem_bounds(),
            Self::Rusqlite(rusqlite) => rusqlite.array_elem_bounds(),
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

/// Name of the sealed trait which constrains elements of array parameters
fn array_elem_trait_ident() -> syn::Ident {
    quote::format_ident!("ArrayElem")
}

/// Generate the sealed trait which constrains elements of array parameters.
///
/// `bounds` are the database crate specific bounds required to bind the element.
/// `slice_pairs` are `(owned, slice)` pairs of array elements, `&slice` is also accepted for `owned`.
///
/// Which types are accepted for an element type `T` is decided only from the type mapping,
/// because user specified types (e.g. overrides in `sqlc.yaml`) may not have relations such as `Borrow`.
fn array_elem_trait(
    bounds: proc_macro2::TokenStream,
    slice_pairs: &[(proc_macro2::TokenStream, proc_macro2::TokenStream)],
) -> proc_macro2::TokenStream {
    let trait_ident = array_elem_trait_ident();
    let doc = [
        " Element type accepted by array parameters whose element type is `T`.".to_string(),
        String::new(),
        " `T` itself and `&T` are always accepted.".to_string(),
        " If `T` has a slice type in the type mapping, a reference to it is also accepted."
            .to_string(),
        " For example, `&[String]`, `&[&String]` and `&[&str]` can be passed for `text[]`."
            .to_string(),
        String::new(),
        " This trait is sealed and cannot be implemented outside of this module.".to_string(),
    ];
    let slice_impls = slice_pairs.iter().map(|(owned, slice)| {
        quote::quote! {
            impl<'a> Sealed<#owned> for &'a #slice {}
        }
    });
    quote::quote! {
        mod __sqlc_gen_rust_sealed {
            pub trait Sealed<T> {}
            impl<T> Sealed<T> for T {}
            impl<'a, T> Sealed<T> for &'a T {}
            #(#slice_impls)*
        }

        #(#[doc = #doc])*
        pub trait #trait_ident<T>: __sqlc_gen_rust_sealed::Sealed<T> + #bounds {}
        impl<T, U> #trait_ident<T> for U where U: __sqlc_gen_rust_sealed::Sealed<T> + #bounds {}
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

    /// Generic type parameter ident for the element of an array field
    fn elem_generic(&self, field: &query::ColumnField) -> Option<syn::Ident> {
        field
            .typ
            .is_array()
            .then(|| crate::value_ident(&format!("{}_elem", field.name.unraw())))
    }

    fn has_array_field(&self) -> bool {
        self.fields().any(|f| f.typ.is_array())
    }

    /// Field type of the query struct. Array elements are replaced with generic parameters.
    fn field_type(&self, field: &query::ColumnField) -> proc_macro2::TokenStream {
        let elem = self.elem_generic(field);
        field.typ.to_param_tokens(&self.lifetime, elem.as_ref())
    }

    /// `Elem: ArrayElem<Owned>` bound for an array field
    fn elem_bound(&self, field: &query::ColumnField) -> Option<proc_macro2::TokenStream> {
        let elem = self.elem_generic(field)?;
        let owned = field.typ.array_elem_owned()?;
        let trait_ident = array_elem_trait_ident();
        Some(quote::quote! {#elem: #trait_ident<#owned>})
    }

    /// Generics for struct declaration. e.g. `<'a, TagsElem = String>`
    fn decl_generics(&self) -> proc_macro2::TokenStream {
        if !self.need_lifetime() {
            return quote::quote! {};
        }
        let lifetime = &self.lifetime;
        let elems = self.fields().filter_map(|f| {
            let elem = self.elem_generic(f)?;
            let owned = f.typ.array_elem_owned()?;
            Some(quote::quote! {#elem = #owned})
        });
        quote::quote! {<#lifetime #(,#elems)*>}
    }

    /// Generics for `impl`. e.g. `<'a, TagsElem: ArrayElem<String>>`
    fn impl_generics(&self) -> proc_macro2::TokenStream {
        if !self.need_lifetime() {
            return quote::quote! {};
        }
        let lifetime = &self.lifetime;
        let bounds = self.fields().filter_map(|f| self.elem_bound(f));
        quote::quote! {<#lifetime #(,#bounds)*>}
    }

    /// Generics for type. e.g. `<'a, TagsElem>`
    fn type_generics(&self) -> proc_macro2::TokenStream {
        if !self.need_lifetime() {
            return quote::quote! {};
        }
        let lifetime = &self.lifetime;
        let elems = self.fields().filter_map(|f| self.elem_generic(f));
        quote::quote! {<#lifetime #(,#elems)*>}
    }

    /// `impl<'a, TagsElem: ArrayElem<String>> Query<'a, TagsElem>`
    fn impl_header(&self) -> proc_macro2::TokenStream {
        let ident = &self.ident;
        let impl_generics = self.impl_generics();
        let type_generics = self.type_generics();
        quote::quote! {impl #impl_generics #ident #type_generics}
    }

    /// `impl` header for items which do not take `self` such as `QUERY`.
    /// When the query has array fields, these items are defined on the default element types
    /// so that `Query::QUERY` can be used without type annotations.
    fn static_impl_header(&self) -> proc_macro2::TokenStream {
        let ident = &self.ident;
        if self.need_lifetime() {
            let lifetime = &self.lifetime;
            quote::quote! {impl <#lifetime> #ident<#lifetime>}
        } else {
            quote::quote! {impl #ident}
        }
    }

    /// Path to `QUERY` constant usable inside any `impl` of the query struct
    fn query_const(&self) -> proc_macro2::TokenStream {
        if self.has_array_field() {
            let ident = &self.ident;
            quote::quote! {#ident::QUERY}
        } else {
            quote::quote! {Self::QUERY}
        }
    }

    fn need_expand_query(&self) -> bool {
        if matches!(self.kind, DataBaseKind::Postgres) {
            return false;
        }

        self.has_array_field()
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
            .map(|f| self.field_type(f))
            .collect::<Vec<_>>();
        let elem_bounds = self
            .fields()
            .map(|f| self.elem_bound(f))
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

            let mut result = quote::quote! {};
            for (idx, ((typ, name), elem_bound)) in typ_list
                .iter()
                .zip(field_list.iter())
                .zip(elem_bounds.iter())
                .enumerate()
            {
                let method_generics = elem_bound.as_ref().map(|bound| quote::quote! {<#bound>});
                let (generics_head, rest) = typ_generics.split_at(idx);
                let generics_tail = if rest.is_empty() { &[] } else { &rest[1..] };

                let (field_head, rest) = field_list.split_at(idx);
                let field_tail = if rest.is_empty() { &[] } else { &rest[1..] };

                let tt = quote::quote! {
                    impl <#lifetime,#(#generics_head,)* #(#generics_tail,)*> #builder_ident<#lifetime,(#(#generics_head,)* (), #(#generics_tail,)*)>{
                        pub fn #name #method_generics(self, #name:#typ)->#builder_ident<#lifetime,(#(#generics_head,)* #typ, #(#generics_tail,)*)>{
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
            .map(|f| self.field_type(f))
            .collect::<Vec<_>>();

        let type_generics = self.type_generics();
        let build_struct = quote::quote! {#struct_ident #type_generics};
        // builder always has a lifetime parameter
        let impl_generics = {
            let bounds = self.fields().filter_map(|f| self.elem_bound(f));
            quote::quote! {<#lifetime #(,#bounds)*>}
        };
        let query_const = self.query_const();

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
                  impl #impl_generics #builder_ident<#lifetime,(#(#typ_list,)*)>{
                    pub fn build(self)->#build_struct{
                        let (#(#field_list,)*) = self.fields;

                        let #query_ident = #query_const;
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
                  impl #impl_generics #builder_ident<#lifetime,(#(#typ_list,)*)>{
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
            let typ = self.field_type(f);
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
                let decl_generics = self.decl_generics();
                let expand_field = self
                    .need_expand_query()
                    .then(|| quote::quote! {__query: String});
                let query_str_body = if self.need_expand_query() {
                    quote::quote! {&self.__query}
                } else {
                    self.query_const()
                };
                let impl_tt = if self.has_array_field() {
                    let static_impl = self.static_impl_header();
                    let impl_header = self.impl_header();
                    quote::quote! {
                        #static_impl{
                            pub const QUERY : &'static str = #query_str;
                        }

                        #impl_header{
                            pub fn query_str(&self)->&str{
                                #query_str_body
                            }
                        }
                    }
                } else {
                    quote::quote! {
                        impl <#lifetime> #ident<#lifetime>{
                            pub const QUERY : &'static str = #query_str;
                            pub fn query_str(&self)->&str{
                                #query_str_body
                            }
                        }
                    }
                };
                quote::quote! {
                    #(#doc_attr)*
                    pub struct #ident #decl_generics{
                        #(#fields,)*
                        #expand_field
                    }

                    #impl_tt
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
