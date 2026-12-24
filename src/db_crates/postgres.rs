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

    fn tosql_trait(&self) -> syn::Path {
        match self {
            Postgres::Sync => syn::parse_quote! {postgres::types::ToSql},
            Postgres::Tokio => syn::parse_quote! {tokio_postgres::types::ToSql},
            Postgres::DeadPool => {
                syn::parse_quote! {deadpool_postgres::tokio_postgres::types::ToSql}
            }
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
        let to_sql = self.tosql_trait();

        quote::quote! {
            use #to_sql;
        }
    }

    fn slice_elem_bounds(&self) -> crate::db_crates::slice_elem::Bounds {
        let to_sql = self.tosql_trait();
        syn::parse_quote! { #to_sql + Sync }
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
        let stmt_typ = self.stmt_type();
        let error_typ = self.error_type();
        let row_ident = row.struct_ident();
        let async_part = self.async_part();
        let await_part = self.await_part();

        let query_fns = match query.annotation {
            Annotation::One => {
                quote::quote! {
                    pub #async_part fn query_one(&self,#client_ident: #client_typ)->Result<#row_ident,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        self.query_one_prepared(#client_ident, &stmt) #await_part
                    }

                    pub #async_part fn query_one_prepared(&self,#client_ident: #client_typ, stmt: &#stmt_typ)->Result<#row_ident,#error_typ>{
                         let row = #client_ident.query_one(stmt, &self.as_params()) #await_part?;
                        #row_ident::from_row(&row)

                    }

                    pub #async_part fn query_opt(&self,#client_ident: #client_typ)->Result<Option<#row_ident>,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        self.query_opt_prepared(#client_ident, &stmt) #await_part
                    }
                    pub #async_part fn query_opt_prepared(&self,#client_ident: #client_typ, stmt: &#stmt_typ)->Result<Option<#row_ident>,#error_typ>{
                        let row = #client_ident.query_opt(stmt, &self.as_params()) #await_part?;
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
                                    self.query_iter_prepared(#client_ident,&stmt)
                                }
                                 pub fn query_iter_prepared<'row_iter>(&self,#client_ident:&'row_iter mut impl postgres::GenericClient, stmt: &#stmt_typ)
                                ->Result<postgres::RowIter<'row_iter>,#error_typ>
                                {
                                    #client_ident.query_raw(stmt, self.as_params())
                                }
                            }
                        }
                        Postgres::Tokio => {
                            quote::quote! {
                                pub async fn query_stream(&self,#client_ident: #client_typ)
                                ->Result<tokio_postgres::RowStream,#error_typ>{
                                    let stmt = self.prepare(#client_ident).await?;
                                    self.query_stream_prepared(#client_ident, &stmt).await
                                }
                                pub async fn query_stream_prepared(&self,#client_ident: #client_typ, stmt:&#stmt_typ)
                                ->Result<tokio_postgres::RowStream,#error_typ>{
                                    let st = #client_ident.query_raw(stmt, self.as_params()).await?;
                                    Ok(st)
                                }
                            }
                        }
                        Postgres::DeadPool => {
                            quote::quote! {
                                 pub async fn query_stream(&self,#client_ident: #client_typ)
                                ->Result<deadpool_postgres::tokio_postgres::RowStream,#error_typ>{
                                    let stmt = self.prepare(#client_ident).await?;
                                    self.query_stream_prepared(#client_ident, &stmt).await
                                }
                                pub async fn query_stream_prepared(&self,#client_ident: #client_typ, stmt:&#stmt_typ)
                                ->Result<deadpool_postgres::tokio_postgres::RowStream,#error_typ>{
                                    let st = #client_ident.query_raw(stmt, self.as_params()).await?;
                                    Ok(st)
                                }

                            }
                        }
                    }
                };

                let vec_fetch = quote::quote! {
                    pub #async_part fn query_many(&self,#client_ident: #client_typ)->Result<Vec<#row_ident>,#error_typ>{
                        let stmt = self.prepare(#client_ident) #await_part?;
                        self.query_many_prepared(#client_ident, &stmt) #await_part
                    }
                    pub #async_part fn query_many_prepared(&self,#client_ident: #client_typ, stmt:&#stmt_typ)->Result<Vec<#row_ident>,#error_typ>{
                        let rows = #client_ident.query(stmt, &self.as_params()) #await_part?;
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
                        self.execute_prepared(#client_ident, &stmt) #await_part
                    }
                     pub #async_part fn execute_prepared(&self,#client_ident: #client_typ, stmt: &#stmt_typ)->Result<u64,#error_typ>{
                        #client_ident.execute(stmt, &self.as_params()) #await_part
                    }
                }
            }
            _ => quote::quote! {},
        };

        let fetch_tt = {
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

            let impls = query_ast.impl_blocks(
                proc_macro2::TokenStream::new(),
                quote::quote! {
                    #query_fns

                    #prepare_fn

                    pub fn as_params(&self) -> [&(dyn ToSql + Sync); #param_num] {
                        [ #(#params,)* ]
                    }
                },
            );
            quote::quote! { #(#impls)* }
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
