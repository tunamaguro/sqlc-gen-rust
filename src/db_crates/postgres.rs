use quote::ToTokens;

use super::DbCrate;
use crate::{
    query::{Annotation, DbEnum, Query, ReturningRows, RsType, TypeMapper},
    value_ident,
};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum Postgres {
    Sync,
    #[default]
    Tokio,
    DeadPool,
}

impl<'de> serde::Deserialize<'de> for Postgres {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.trim() {
            "postgres" => Ok(Self::Sync),
            "tokio-postgres" => Ok(Self::Tokio),
            "deadpool-postgres" => Ok(Self::DeadPool),
            _ => Err(serde::de::Error::custom(format!(
                "`{s}` is unsupported crate."
            ))),
        }
    }
}

impl Postgres {
    fn generic_client_type(&self, lifetime: Option<&syn::Lifetime>) -> syn::Type {
        let l = lifetime.map(|s| s.to_token_stream()).unwrap_or_default();
        match self {
            Postgres::Sync => syn::parse_quote! {&#l mut impl postgres::GenericClient},
            Postgres::Tokio => syn::parse_quote! {&#l impl tokio_postgres::GenericClient},
            Postgres::DeadPool => syn::parse_quote! {&#l impl deadpool_postgres::GenericClient},
        }
    }

    fn row_type(&self) -> syn::Type {
        match self {
            Postgres::Sync => syn::parse_quote! {postgres::Row},
            Postgres::Tokio => syn::parse_quote! {tokio_postgres::Row},
            Postgres::DeadPool => syn::parse_quote! {deadpool_postgres::tokio_postgres::Row},
        }
    }

    fn error_type(&self) -> syn::Type {
        match self {
            Postgres::Sync => syn::parse_quote! {postgres::Error},
            Postgres::Tokio => syn::parse_quote! {tokio_postgres::Error},
            Postgres::DeadPool => syn::parse_quote! { deadpool_postgres::tokio_postgres::Error},
        }
    }

    fn async_part(&self) -> proc_macro2::TokenStream {
        match self {
            Postgres::Sync => quote::quote! {},
            Postgres::Tokio => quote::quote! {async},
            Postgres::DeadPool => quote::quote! {async},
        }
    }

    fn await_part(&self) -> proc_macro2::TokenStream {
        match self {
            Postgres::Sync => quote::quote! {},
            Postgres::Tokio => quote::quote! {.await},
            Postgres::DeadPool => quote::quote! {.await},
        }
    }

    fn stmt_type(&self) -> syn::Type {
        match self {
            Postgres::Sync => syn::parse_quote! {postgres::Statement},
            Postgres::Tokio => syn::parse_quote! {tokio_postgres::Statement},
            Postgres::DeadPool => syn::parse_quote! {deadpool_postgres::tokio_postgres::Statement},
        }
    }

    fn types_path(&self) -> syn::Path {
        match self {
            Postgres::Sync => syn::parse_quote! {postgres::types},
            Postgres::Tokio => syn::parse_quote! {tokio_postgres::types},
            Postgres::DeadPool => syn::parse_quote! {deadpool_postgres::tokio_postgres::types},
        }
    }

    fn returning_row(&self, row: &ReturningRows) -> proc_macro2::TokenStream {
        let row_struct = super::make_return_row(row);

        let ident = row.struct_ident();
        let error_typ = self.error_type();
        let row_typ = self.row_type();
        let arg_ident = quote::format_ident!("row");
        let from_fields = row.fields.iter().enumerate().map(|(idx, field)| {
            let field_ident = &field.name;
            let literal = proc_macro2::Literal::usize_unsuffixed(idx);
            quote::quote! {#field_ident:#arg_ident.try_get(#literal)?}
        });
        let from_tt = quote::quote! {
            impl #ident {
                pub fn from_row(#arg_ident: &#row_typ)->Result<Self,#error_typ>{
                    Ok(Self{
                        #(#from_fields,)*
                    })
                }
            }
        };

        quote::quote! {
            #row_struct
            #from_tt
        }
    }
}

impl DbCrate for Postgres {
    /// Creates a new `DbTypeMap` with default types for PostgreSQL.
    ///
    /// See below
    /// -
    /// - https://github.com/sqlc-dev/sqlc/blob/v1.29.0/internal/codegen/golang/postgresql_type.go#L37-L605
    /// - https://docs.rs/postgres-types/0.2.9/postgres_types/trait.ToSql.html#types
    /// - https://www.postgresql.jp/document/17/html/datatype.html
    fn type_map(&self) -> Box<dyn TypeMapper> {
        let copy_cheap = [
            ("i8", vec!["char"]),
            ("i16", vec!["smallint", "int2", "pg_catalog.int2"]),
            ("i32", vec!["serial", "serial4", "pg_catalog.serial4"]),
            ("i64", vec!["bigserial", "serial8", "pg_catalog.serial8"]),
            ("i16", vec!["smallserial", "serial2", "pg_catalog.serial2"]),
            ("i32", vec!["integer", "int", "int4", "pg_catalog.int4"]),
            ("i64", vec!["bigint", "int8", "pg_catalog.int8"]),
            (
                "f64",
                vec!["float", "double precision", "float8", "pg_catalog.float8"],
            ),
            ("f32", vec!["real", "float4", "pg_catalog.float4"]),
            ("bool", vec!["boolean", "bool", "pg_catalog.bool"]),
            ("u32", vec!["oid", "pg_catalog.oid"]),
            ("uuid::Uuid", vec!["uuid"]),
        ];

        let default_types = [
            (
                ("String", Some("str")),
                vec![
                    "text",
                    "pg_catalog.varchar",
                    "pg_catalog.bpchar",
                    "string",
                    "citext",
                    "name",
                ],
            ),
            (
                ("Vec<u8>", Some("[u8]")),
                vec!["bytea", "blob", "pg_catalog.bytea"],
            ),
            (
                ("std::collections::HashMap<String, Option<String>>", None),
                vec!["hstore"],
            ),
            (
                ("std::time::SystemTime", None),
                vec![
                    "pg_catalog.timestamp",
                    "timestamp",
                    "pg_catalog.timestamptz",
                    "timestamptz",
                ],
            ),
            (("std::net::IpAddr", None), vec!["inet"]),
            (
                ("serde_json::Value", None),
                vec!["json", "pg_catalog.json", "jsonb", "pg_catalog.jsonb"],
            ),
        ];

        let mut map = crate::query::SimpleTypeMap::default();

        for (owned_type, pg_types) in copy_cheap {
            let owned_type = syn::parse_str::<syn::Type>(owned_type).expect("Failed to parse type");

            for pg_type in pg_types {
                map.insert_db_type(pg_type, RsType::new(owned_type.clone(), None, true));
            }
        }

        for ((owned_type, slice_type), pg_types) in default_types {
            let owned_type = syn::parse_str::<syn::Type>(owned_type).expect("Failed to parse type");
            let slice_type = slice_type
                .map(|s| syn::parse_str::<syn::Type>(s).expect("Failed to parse slice type"));

            for pg_type in pg_types {
                map.insert_db_type(
                    pg_type,
                    RsType::new(owned_type.clone(), slice_type.clone(), false),
                );
            }
        }
        Box::new(map)
    }

    fn init(&self) -> proc_macro2::TokenStream {
        let use_tosql = match self {
            Postgres::Sync => quote::quote! {use postgres::types::ToSql;},
            Postgres::Tokio => quote::quote! {use tokio_postgres::types::ToSql;},
            Postgres::DeadPool => {
                quote::quote! {use deadpool_postgres::tokio_postgres::types::ToSql;}
            }
        };

        quote::quote! {
            #use_tosql
        }
    }
    fn slice_support(&self) -> proc_macro2::TokenStream {
        let types = self.types_path();
        let elem_dyn = quote::quote! {dyn ToSql + Sync};
        let elem_bound = quote::quote! {ToSql + Sync};
        let slice_trait =
            super::make_slice_trait(&elem_dyn, &elem_bound, Some(quote::quote! {Sync}));

        quote::quote! {
            #slice_trait

            impl<'s, T, B: ?Sized> dyn SqlcSlice<T, B> + 's {
                /// Number of elements.
                pub fn len(&self) -> usize {
                    self.sqlc_len()
                }
                /// Returns `true` if there are no elements.
                pub fn is_empty(&self) -> bool {
                    self.sqlc_len() == 0
                }
                /// Iterate over the elements.
                pub fn iter(&'s self) -> impl Iterator<Item = &'s (dyn ToSql + Sync)> + 's {
                    (0..self.sqlc_len()).map(move |i| self.sqlc_get(i))
                }
            }

            impl<T, B: ?Sized> std::fmt::Debug for dyn SqlcSlice<T, B> + '_ {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.debug_list().entries(self.iter()).finish()
                }
            }

            /// Encodes the list as a one-dimensional PostgreSQL array.
            impl<T, B: ?Sized> ToSql for &(dyn SqlcSlice<T, B> + '_)
            where
                T: ToSql,
            {
                fn to_sql(
                    &self,
                    ty: &#types::Type,
                    out: &mut #types::private::BytesMut,
                ) -> Result<#types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
                    let member_type = match ty.kind() {
                        #types::Kind::Array(member) => member,
                        _ => return Err(format!("expected array type, got `{ty}`").into()),
                    };
                    // oidvector and int2vector require zero indexing
                    let lower_bound: i32 = match *ty {
                        #types::Type::OID_VECTOR | #types::Type::INT2_VECTOR => 0,
                        _ => 1,
                    };
                    let len = i32::try_from(self.sqlc_len())?;

                    out.extend_from_slice(&1_i32.to_be_bytes()); // number of dimensions
                    let flags_at = out.len();
                    out.extend_from_slice(&0_i32.to_be_bytes()); // has nulls
                    out.extend_from_slice(&member_type.oid().to_be_bytes());
                    out.extend_from_slice(&len.to_be_bytes());
                    out.extend_from_slice(&lower_bound.to_be_bytes());

                    let mut has_null = false;
                    for elem in self.iter() {
                        let len_at = out.len();
                        out.extend_from_slice(&0_i32.to_be_bytes());
                        let elem_len = match elem.to_sql_checked(member_type, out)? {
                            #types::IsNull::No => i32::try_from(out.len() - len_at - 4)?,
                            #types::IsNull::Yes => {
                                has_null = true;
                                -1
                            }
                        };
                        out[len_at..len_at + 4].copy_from_slice(&elem_len.to_be_bytes());
                    }
                    if has_null {
                        out[flags_at..flags_at + 4].copy_from_slice(&1_i32.to_be_bytes());
                    }

                    Ok(#types::IsNull::No)
                }

                fn accepts(ty: &#types::Type) -> bool {
                    match ty.kind() {
                        #types::Kind::Array(member) => <T as ToSql>::accepts(member),
                        _ => false,
                    }
                }

                #types::to_sql_checked!();
            }
        }
    }

    fn defined_enum(&self, enum_type: &DbEnum) -> proc_macro2::TokenStream {
        let fields = enum_type
            .values
            .iter()
            .map(|field| {
                let ident = value_ident(field);
                quote::quote! {
                    #[postgres(name = #field)]
                    #ident
                }
            })
            .collect::<Vec<_>>();

        let original_name = &enum_type.name;
        let enum_name = enum_type.ident();
        let attributes = &enum_type.attributes;
        quote::quote! {
            #attributes
            #[derive(Debug, Clone, Copy, postgres_types::ToSql, postgres_types::FromSql)]
            #[postgres(name = #original_name)]
            pub enum #enum_name {
                #(#fields,)*
            }
        }
    }
    fn generate_query(&self, row: &ReturningRows, query: &Query) -> proc_macro2::TokenStream {
        let query_ast = super::QueryAst::new(query, crate::db_crates::DataBaseKind::Postgres);

        let client_ident = quote::format_ident!("client");
        let client_typ = self.generic_client_type(None);
        let error_typ = self.error_type();
        let row_ident = row.struct_ident();
        let async_part = self.async_part();
        let await_part = self.await_part();

        let query_fns = match query.annotation {
            Annotation::One => {
                quote::quote! {
                    pub #async_part fn query_one(&self,#client_ident: #client_typ)->Result<#row_ident,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        let row = #client_ident.query_one(&stmt, &self.as_params()) #await_part?;
                        #row_ident::from_row(&row)
                    }

                    pub #async_part fn query_opt(&self,#client_ident: #client_typ)->Result<Option<#row_ident>,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        let row = #client_ident.query_opt(&stmt, &self.as_params()) #await_part?;
                        match row {
                            Some(row) => Ok(Some(#row_ident::from_row(&row)?)),
                            None => Ok(None)
                        }
                    }
                }
            }
            Annotation::Many => {
                let stream_fetch = {
                    match self {
                        Postgres::Sync => {
                            quote::quote! {
                                pub fn query_iter<'row_iter>(&self,#client_ident:&'row_iter mut  impl postgres::GenericClient)
                                ->Result<postgres::RowIter<'row_iter>,#error_typ>
                                {
                                    let stmt = self.prepare(#client_ident)?;
                                    #client_ident.query_raw(&stmt, self.as_params())
                                }
                            }
                        }
                        Postgres::Tokio => {
                            quote::quote! {
                                pub async fn query_stream(&self,#client_ident: #client_typ)
                                ->Result<tokio_postgres::RowStream,#error_typ>{
                                    let stmt = self.prepare(#client_ident).await?;
                                    let st = #client_ident.query_raw(&stmt, self.as_params()).await?;
                                    Ok(st)
                                }
                            }
                        }
                        Postgres::DeadPool => {
                            quote::quote! {
                                 pub async fn query_stream(&self,#client_ident: #client_typ)
                                ->Result<deadpool_postgres::tokio_postgres::RowStream,#error_typ>{
                                    let stmt = self.prepare(#client_ident).await?;
                                    let st = #client_ident.query_raw(&stmt, self.as_params()).await?;
                                    Ok(st)
                                }
                            }
                        }
                    }
                };

                let vec_fetch = quote::quote! {
                    pub #async_part fn query_many(&self,#client_ident: #client_typ)->Result<Vec<#row_ident>,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        let rows = #client_ident.query(&stmt, &self.as_params()) #await_part?;
                        rows.into_iter().map(|r|#row_ident::from_row(&r)).collect()
                    }
                };

                quote::quote! {
                    #stream_fetch
                    #vec_fetch
                }
            }
            Annotation::Exec | Annotation::ExecResult | Annotation::ExecRows => {
                quote::quote! {
                    pub #async_part fn execute(&self,#client_ident: #client_typ)->Result<u64,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        #client_ident.execute(&stmt, &self.as_params()) #await_part
                    }
                }
            }
            _ => quote::quote! {},
        };

        let fetch_tt = {
            let struct_ident = &query_ast.ident;
            let imp_ident = if query_ast.need_lifetime() {
                let lifetime = &query_ast.lifetime;
                quote::quote! {<#lifetime> #struct_ident<#lifetime>}
            } else {
                quote::quote! {#struct_ident}
            };

            let param_num = proc_macro2::Literal::usize_unsuffixed(query.fields.len());
            let params = query_ast.fields().map(|f| {
                let name = &f.name;
                quote::quote! {
                    &self.#name
                }
            });

            let stmt_typ = self.stmt_type();

            let prepare_fn = match self {
                Postgres::Sync => quote::quote! {
                    pub fn prepare(&self,#client_ident: #client_typ) -> Result<#stmt_typ, #error_typ> {
                        #client_ident.prepare(self.query_str())
                    }
                },
                Postgres::Tokio => quote::quote! {
                    pub async fn prepare(&self,#client_ident: #client_typ) -> Result<#stmt_typ, #error_typ> {
                        #client_ident.prepare(self.query_str()).await
                    }
                },
                Postgres::DeadPool => quote::quote! {
                    pub async fn prepare(&self,#client_ident: #client_typ) -> Result<#stmt_typ, #error_typ> {
                        #client_ident.prepare_cached(self.query_str()).await
                    }
                },
            };

            quote::quote! {
                impl #imp_ident {
                    #query_fns

                    #prepare_fn

                    pub fn as_params(&self) -> [&(dyn ToSql + Sync); #param_num] {
                        [ #(#params,)* ]
                    }
                }
            }
        };

        let returning_row = query
            .annotation
            .generates_returning_row()
            .then(|| self.returning_row(row));
        let builder = query_ast.make_builder();
        quote::quote! {
            #returning_row
            #query_ast
            #fetch_tt
            #builder
        }
    }
}
