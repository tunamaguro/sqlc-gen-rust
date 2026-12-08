use quote::ToTokens as _;
use syn::ext::IdentExt;

use crate::query::{self, DbEnum, DbTypeMap, Query, ReturningRows, TypeMapper};

mod postgres;
mod rusqlite;
mod slice_elem;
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

    /// Bounds which the element type of a slice (array) parameter must satisfy
    /// to be bound by this crate, e.g. `ToSql + Sync`.
    ///
    /// They become supertraits of the generated `SliceElem` trait, so they must hold
    /// for `&T` whenever they hold for `T`. See [`slice_elem`] for details.
    fn slice_elem_bounds(&self) -> slice_elem::Bounds;

    /// Generate the `SliceElem` trait for element types of all slice parameters in the output.
    fn slice_elem_definitions(&self, elems: &[query::SliceElemType]) -> Vec<syn::Item> {
        slice_elem::definitions(&self.slice_elem_bounds(), elems)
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

    fn slice_elem_bounds(&self) -> slice_elem::Bounds {
        match self {
            Self::Postgres(postgres) => postgres.slice_elem_bounds(),
            Self::Sqlx(sqlx) => sqlx.slice_elem_bounds(),
            Self::Rusqlite(rusqlite) => rusqlite.slice_elem_bounds(),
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
        let field_typ = field.typ.to_row_type();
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

/// `#ident` as a type
fn ident_type(ident: &syn::Ident) -> syn::Type {
    syn::parse_quote! { #ident }
}

/// Tuple type of `elems`. A single element tuple keeps its trailing comma, e.g. `(T,)`.
fn tuple_type(elems: impl IntoIterator<Item = syn::Type>) -> syn::Type {
    let mut elems: syn::punctuated::Punctuated<syn::Type, syn::Token![,]> =
        elems.into_iter().collect();
    if elems.len() == 1 {
        elems.push_punct(Default::default());
    }
    syn::Type::Tuple(syn::TypeTuple {
        attrs: Vec::new(),
        paren_token: Default::default(),
        elems,
    })
}

/// `()`
fn unit_type() -> syn::Type {
    tuple_type([])
}

fn make_generics(
    lifetime: Option<&syn::Lifetime>,
    type_params: impl IntoIterator<Item = syn::TypeParam>,
) -> syn::Generics {
    let params = lifetime
        .map(|lt| syn::GenericParam::Lifetime(syn::LifetimeParam::new(lt.clone())))
        .into_iter()
        .chain(type_params.into_iter().map(syn::GenericParam::Type))
        .collect();
    syn::Generics {
        params,
        ..Default::default()
    }
}

enum DataBaseKind {
    Postgres,
    MySql,
    Sqlite,
}

/// A parameter of a query and the generic type parameter assigned to it
struct ParamField<'a> {
    field: &'a query::ColumnField,
    /// Generic type parameter of this field.
    ///
    /// Used as the type-state of the builder, and as the element type of a slice parameter.
    /// Prefixed with `__` so that it never shadows user-defined types
    /// (e.g. an enum `Status` for a field `status`).
    generic: syn::Ident,
}

impl<'a> ParamField<'a> {
    fn new(field: &'a query::ColumnField) -> Self {
        let pascal = crate::value_ident(&field.name.unraw().to_string());
        Self {
            field,
            generic: quote::format_ident!("__{}", pascal),
        }
    }

    fn name(&self) -> &syn::Ident {
        &self.field.name
    }

    fn generic_type(&self) -> syn::Type {
        ident_type(&self.generic)
    }

    /// Type of this field in the query struct.
    /// The element type of a slice parameter is the generic parameter, e.g. `&'a [__Ids]`.
    fn ty(&self, lifetime: &syn::Lifetime) -> syn::Type {
        self.field
            .typ
            .to_param_type(lifetime, Some(&self.generic_type()))
    }

    /// Bounded generic parameter for a slice element: `__Tags: SliceElem<String, str>`
    fn slice_type_param(&self) -> Option<syn::TypeParam> {
        let elem = self.field.typ.slice_elem()?;
        let mut param = syn::TypeParam::from(self.generic.clone());
        param.colon_token = Some(Default::default());
        param.bounds.push(slice_elem::bound(&elem));
        Some(param)
    }

    /// Generic parameter for a slice element with its default: `__Ids = i64`
    fn slice_type_param_with_default(&self) -> Option<syn::TypeParam> {
        let elem = self.field.typ.slice_elem()?;
        let mut param = syn::TypeParam::from(self.generic.clone());
        param.default = Some((Default::default(), elem.owned));
        Some(param)
    }
}

struct QueryAst<'a> {
    pub ident: syn::Ident,
    pub lifetime: syn::Lifetime,
    query: &'a Query,
    params: Vec<ParamField<'a>>,
    kind: DataBaseKind,
}

impl<'a> QueryAst<'a> {
    fn new(query: &'a Query, kind: DataBaseKind) -> Self {
        let ident = crate::value_ident(&query.query_name);
        let lifetime = syn::Lifetime::new("'a", proc_macro2::Span::call_site());
        let params = query.fields.iter().map(ParamField::new).collect();
        Self {
            ident,
            lifetime,
            query,
            params,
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

    fn struct_lifetime(&self) -> Option<&syn::Lifetime> {
        self.need_lifetime().then_some(&self.lifetime)
    }

    /// Generics of the struct definition: `<'a, __Ids = i64>`
    fn struct_generics(&self) -> syn::Generics {
        make_generics(
            self.struct_lifetime(),
            self.params
                .iter()
                .filter_map(ParamField::slice_type_param_with_default),
        )
    }

    /// Generics of impl blocks generic over slice element types: `<'a, __Ids: SliceElem<i64, i64>>`
    fn impl_generics(&self) -> syn::Generics {
        make_generics(
            self.struct_lifetime(),
            self.params.iter().filter_map(ParamField::slice_type_param),
        )
    }

    /// Generics of the impl block for the default slice element types: `<'a>`
    fn default_impl_generics(&self) -> syn::Generics {
        make_generics(self.struct_lifetime(), [])
    }

    /// Query struct generic over slice element types: `Query<'a, __Ids>`
    fn self_type(&self) -> syn::Type {
        let ident = &self.ident;
        let generics = self.impl_generics();
        let (_, ty_generics, _) = generics.split_for_impl();
        syn::parse_quote! { #ident #ty_generics }
    }

    /// Wrap associated items of the query struct in impl blocks.
    ///
    /// - `default_items` go to `impl<'a> Query<'a>`, i.e. the default slice element types.
    ///   Associated items without `self` (constants, constructors) must be here,
    ///   otherwise `Query::item` cannot infer the element types.
    /// - `generic_items` go to `impl<'a, __Ids: SliceElem<i64, i64>> Query<'a, __Ids>`.
    ///   Use [`Self::query_const`] to refer `QUERY` from them.
    ///
    /// Both are merged into a single block when the query has no slice parameters.
    fn impl_blocks(
        &self,
        default_items: proc_macro2::TokenStream,
        generic_items: proc_macro2::TokenStream,
    ) -> Vec<syn::ItemImpl> {
        let (default_items, generic_items) = if self.query.has_slice_param() {
            (default_items, generic_items)
        } else {
            let merged = quote::quote! { #default_items #generic_items };
            (merged, proc_macro2::TokenStream::new())
        };

        let ident = &self.ident;
        [
            (self.default_impl_generics(), default_items),
            (self.impl_generics(), generic_items),
        ]
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(generics, items)| {
            let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
            syn::parse_quote! {
                impl #impl_generics #ident #ty_generics #where_clause {
                    #items
                }
            }
        })
        .collect()
    }

    /// Path to `QUERY` usable from `generic_items` of [`Self::impl_blocks`]
    fn query_const(&self) -> syn::ExprPath {
        if self.query.has_slice_param() {
            let ident = &self.ident;
            syn::parse_quote! { #ident::QUERY }
        } else {
            syn::parse_quote! { Self::QUERY }
        }
    }

    fn builder_ident(&self) -> syn::Ident {
        crate::value_ident(&format!("{}Builder", self.ident))
    }

    /// `Query::builder()` and the builder struct
    fn make_builder_struct(&self) -> proc_macro2::TokenStream {
        let lifetime = &self.lifetime;
        let builder_ident = self.builder_ident();
        let empty_state = tuple_type(self.params.iter().map(|_| unit_type()));
        let empty_fields = self.params.iter().map(|_| quote::quote! { () });

        let builder_lifetime = self
            .struct_lifetime()
            .cloned()
            .unwrap_or_else(|| syn::Lifetime::new("'static", proc_macro2::Span::call_site()));
        let constructor = self.impl_blocks(
            quote::quote! {
                pub const fn builder() -> #builder_ident<#builder_lifetime, #empty_state> {
                    #builder_ident {
                        fields: (#(#empty_fields,)*),
                        _phantom: std::marker::PhantomData,
                    }
                }
            },
            proc_macro2::TokenStream::new(),
        );

        quote::quote! {
            #(#constructor)*
            pub struct #builder_ident<#lifetime, Fields = #empty_state> {
                fields: Fields,
                _phantom: std::marker::PhantomData<&#lifetime ()>,
            }
        }
    }

    /// A setter of the builder for each parameter
    fn make_builder_setters(&self) -> proc_macro2::TokenStream {
        let lifetime = &self.lifetime;
        let builder_ident = self.builder_ident();

        self.params
            .iter()
            .enumerate()
            .map(|(target_idx, target)| {
                let others = self
                    .params
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| *idx != target_idx)
                    .map(|(_, param)| syn::TypeParam::from(param.generic.clone()));
                let impl_generics = make_generics(Some(lifetime), others);
                let (impl_generics, _, _) = impl_generics.split_for_impl();

                // type-state where only the target field is replaced by `target_type`
                let state = |target_type: syn::Type| {
                    tuple_type(self.params.iter().enumerate().map(|(idx, param)| {
                        if idx == target_idx {
                            target_type.clone()
                        } else {
                            param.generic_type()
                        }
                    }))
                };
                let field_type = target.ty(lifetime);
                let state_in = state(unit_type());
                let state_out = state(field_type.clone());

                let method_generics = make_generics(None, target.slice_type_param());
                let name = target.name();
                let fields_in = self.params.iter().enumerate().map(|(idx, param)| {
                    if idx == target_idx {
                        quote::quote! { () }
                    } else {
                        param.name().to_token_stream()
                    }
                });
                let fields_out = self.params.iter().map(ParamField::name);

                quote::quote! {
                    impl #impl_generics #builder_ident<#lifetime, #state_in> {
                        pub fn #name #method_generics (self, #name: #field_type) -> #builder_ident<#lifetime, #state_out> {
                            let (#(#fields_in,)*) = self.fields;
                            let _phantom = self._phantom;

                            #builder_ident {
                                fields: (#(#fields_out,)*),
                                _phantom,
                            }
                        }
                    }
                }
            })
            .collect()
    }

    /// `build()` of the builder, available once every parameter is set
    fn make_builder_build(&self) -> proc_macro2::TokenStream {
        let lifetime = &self.lifetime;
        let struct_ident = &self.ident;
        let builder_ident = self.builder_ident();

        let generics = make_generics(
            Some(lifetime),
            self.params.iter().filter_map(ParamField::slice_type_param),
        );
        let (impl_generics, _, _) = generics.split_for_impl();
        let complete_state = tuple_type(self.params.iter().map(|param| param.ty(lifetime)));
        let self_type = self.self_type();
        let field_list = self.params.iter().map(ParamField::name).collect::<Vec<_>>();

        let construct = if self.need_expand_query() {
            let query_ident = quote::format_ident!("__query");

            let query_builder = self.fields().filter(|f| f.typ.is_array()).map(|f| {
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
                let #query_ident = #struct_ident::QUERY;
                #(#query_builder)*

                #struct_ident{
                    #(#field_list,)*
                    __query: #query_ident.into()
                }
            }
        } else {
            quote::quote! {
                #struct_ident{
                    #(#field_list,)*
                }
            }
        };

        quote::quote! {
            impl #impl_generics #builder_ident<#lifetime, #complete_state> {
                pub fn build(self) -> #self_type {
                    let (#(#field_list,)*) = self.fields;
                    #construct
                }
            }
        }
    }

    fn make_builder(&self) -> proc_macro2::TokenStream {
        let struct_tt = self.make_builder_struct();
        let setters_tt = self.make_builder_setters();
        let build_tt = self.make_builder_build();

        quote::quote! {
            #struct_tt
            #setters_tt
            #build_tt
        }
    }
}

impl<'a> quote::ToTokens for QueryAst<'a> {
    fn to_tokens(&self, tokens: &mut proc_macro2::TokenStream) {
        let ident = &self.ident;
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

        let struct_tt = if self.params.is_empty() {
            quote::quote! {
                #(#doc_attr)*
                pub struct #ident;
            }
        } else {
            let generics = self.struct_generics();
            let fields = self.params.iter().map(|param| {
                let name = param.name();
                let ty = param.ty(&self.lifetime);
                quote::quote! {#name: #ty}
            });
            let query_field = self
                .need_expand_query()
                .then(|| quote::quote! { __query: String });
            quote::quote! {
                #(#doc_attr)*
                pub struct #ident #generics {
                    #(#fields,)*
                    #query_field
                }
            }
        };

        let query_str_body = if self.need_expand_query() {
            quote::quote! { &self.__query }
        } else {
            self.query_const().to_token_stream()
        };
        let impls = self.impl_blocks(
            quote::quote! {
                pub const QUERY : &'static str = #query_str;
            },
            quote::quote! {
                pub fn query_str(&self)->&str{
                    #query_str_body
                }
            },
        );

        tokens.extend(quote::quote! {
            #struct_tt
            #(#impls)*
        });
    }
}
