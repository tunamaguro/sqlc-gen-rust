use super::DbCrate;
use crate::{
    query::{Annotation, DbEnum, Query, ReturningRows, RsType, SimpleTypeMap, TypeMapper},
    value_ident,
};

#[derive(Default)]
pub struct MySqlTypeMap {
    /// db_type to rust type
    type_map: std::collections::BTreeMap<String, RsType>,
}

impl TypeMapper for MySqlTypeMap {
    fn find_rs_type(&self, db_type_name: &str) -> Option<&RsType> {
        self.type_map.get(db_type_name)
    }

    fn find_column_type(&self, column: &crate::plugin::Column) -> Option<RsType> {
        let col_type = column
            .r#type
            .as_ref()
            .map(crate::query::make_column_type)?
            .to_lowercase();
        if let Some(rs_type) = self.find_rs_type(&col_type) {
            return Some(rs_type.clone());
        };

        match col_type.as_str() {
            "tinyint" => match (column.length, column.unsigned) {
                (1, _) => Some(RsType::new(syn::parse_str("bool").unwrap(), None, true)),
                (_, true) => Some(RsType::new(syn::parse_str("u8").unwrap(), None, true)),
                (_, false) => Some(RsType::new(syn::parse_str("i8").unwrap(), None, true)),
            },
            "smallint" => {
                if column.unsigned {
                    Some(RsType::new(syn::parse_str("u16").unwrap(), None, true))
                } else {
                    Some(RsType::new(syn::parse_str("i16").unwrap(), None, true))
                }
            }
            "int" | "integer" | "mediumint" => {
                if column.unsigned {
                    Some(RsType::new(syn::parse_str("u32").unwrap(), None, true))
                } else {
                    Some(RsType::new(syn::parse_str("i32").unwrap(), None, true))
                }
            }
            "bigint" => {
                if column.unsigned {
                    Some(RsType::new(syn::parse_str("u64").unwrap(), None, true))
                } else {
                    Some(RsType::new(syn::parse_str("i64").unwrap(), None, true))
                }
            }
            _ => None,
        }
    }

    fn insert_db_type(&mut self, db_type: &str, rs_type: RsType) {
        self.type_map.insert(db_type.to_string(), rs_type);
    }
}

#[derive(Default)]
pub struct SqliteTypeMap {
    /// db_type to rust type
    type_map: std::collections::BTreeMap<String, RsType>,
}

impl TypeMapper for SqliteTypeMap {
    fn find_rs_type(&self, db_type_name: &str) -> Option<&RsType> {
        self.type_map.get(db_type_name)
    }

    fn find_column_type(&self, column: &crate::plugin::Column) -> Option<RsType> {
        let col_type = column
            .r#type
            .as_ref()
            .map(crate::query::make_column_type)?
            .to_lowercase();
        if let Some(rs_type) = self.find_rs_type(&col_type) {
            return Some(rs_type.clone());
        };

        // Rust type determine by affinity
        // See https://www.sqlite.org/datatype3.html
        if col_type.contains("int") {
            return self.find_rs_type("int").cloned();
        }

        if col_type.contains("char") || col_type.contains("clob") || col_type.contains("text") {
            return self.find_rs_type("text").cloned();
        }

        if col_type.contains("blob") || col_type.is_empty() {
            return self.find_rs_type("blob").cloned();
        }

        if col_type.contains("real") || col_type.contains("floa") || col_type.contains("doub") {
            return self.find_rs_type("real").cloned();
        }

        self.find_rs_type("numeric").cloned()
    }

    fn insert_db_type(&mut self, db_type: &str, rs_type: RsType) {
        self.type_map.insert(db_type.to_string(), rs_type);
    }
}

struct CopyDataSink;

impl CopyDataSink {
    fn ident() -> syn::Ident {
        quote::format_ident!("CopyDataSink")
    }

    fn box_error() -> syn::Type {
        syn::parse_quote! {
            Box<dyn std::error::Error + Send + Sync>
        }
    }

    fn generic_constraint() -> syn::Type {
        syn::parse_quote! {
            std::ops::DerefMut<Target = sqlx::PgConnection>
        }
    }

    fn struct_tokens() -> proc_macro2::TokenStream {
        let ident = Self::ident();
        let constraint = Self::generic_constraint();
        quote::quote! {
           pub struct #ident<C: #constraint> {
                encode_buf: sqlx::postgres::PgArgumentBuffer,
                data_buf: Vec<u8>,
                copy_in: sqlx::postgres::PgCopyIn<C>,
            }
        }
    }

    fn impl_fn() -> proc_macro2::TokenStream {
        let ident = Self::ident();
        let constraint = Self::generic_constraint();
        let error_type = Self::box_error();
        quote::quote! {
                impl<C: #constraint> #ident<C> {
                    const BUFFER_SIZE: usize = 4096;

                    fn new(copy_in: sqlx::postgres::PgCopyIn<C>) -> Self {
                        let mut data_buf = Vec::with_capacity(Self::BUFFER_SIZE);
                        const COPY_SIGNATURE: &[u8] = &[
                            b'P', b'G', b'C', b'O', b'P', b'Y', b'\n',
                            0xFF,
                            b'\r', b'\n',
                            0x00,
                        ];

                        assert_eq!(COPY_SIGNATURE.len(), 11);
                        data_buf.extend_from_slice(COPY_SIGNATURE);
                        data_buf.extend(0_i32.to_be_bytes());
                        data_buf.extend(0_i32.to_be_bytes());

                        CopyDataSink {
                            encode_buf: Default::default(),
                            data_buf,
                            copy_in,
                        }
                    }

                    async fn send(&mut self) -> Result<(), #error_type> {
                        let _copy_in = self.copy_in.send(self.data_buf.as_slice()).await?;

                        self.data_buf.clear();
                        Ok(())
                    }

                    /// Complete copy process and return number of rows affected.
                    pub async fn finish(mut self) -> Result<u64, #error_type> {
                        const COPY_TRAILER: &[u8] = &(-1_i16).to_be_bytes();

                        self.data_buf.extend(COPY_TRAILER);
                        self.send().await?;
                        self.copy_in.finish().await.map_err(|e| e.into())
                    }

                    fn insert_row(&mut self) {
                        let num_col = self.copy_in.num_columns() as i16;
                        self.data_buf.extend(num_col.to_be_bytes());
                    }

                    async fn add<'q, T>(&mut self, value: &T) -> Result<(), #error_type>
                    where
                        T: sqlx::Encode<'q, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
                    {
                        let is_null = value.encode_by_ref(&mut self.encode_buf)?;

                        match is_null {
                            sqlx::encode::IsNull::Yes => {
                                self.data_buf.extend((-1_i32).to_be_bytes());
                            }
                            sqlx::encode::IsNull::No => {
                                self.data_buf
                                    .extend((self.encode_buf.len() as i32).to_be_bytes());
                                self.data_buf.extend_from_slice(self.encode_buf.as_slice());
                            }
                        }

                        self.encode_buf.clear();

                        if self.data_buf.len() > Self::BUFFER_SIZE {
                            self.send().await?;
                        }

                        Ok(())
                    }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum Sqlx {
    #[default]
    Postgres,
    MySql,
    Sqlite,
}

impl<'de> serde::Deserialize<'de> for Sqlx {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.trim() {
            "sqlx-postgres" => Ok(Self::Postgres),
            "sqlx-mysql" => Ok(Self::MySql),
            "sqlx-sqlite" => Ok(Self::Sqlite),
            _ => Err(serde::de::Error::custom(format!(
                "`{s}` is unsupported crate."
            ))),
        }
    }
}

impl From<Sqlx> for crate::db_crates::DataBaseKind {
    fn from(value: Sqlx) -> Self {
        match value {
            Sqlx::Postgres => Self::Postgres,
            Sqlx::MySql => Self::MySql,
            Sqlx::Sqlite => Self::Sqlite,
        }
    }
}

impl Sqlx {
    fn returning_row(&self, row: &ReturningRows) -> proc_macro2::TokenStream {
        let row_ident = row.struct_ident();

        let where_clause = row.fields.iter().map(|field| {
           let field_typ = field.typ.to_row_tokens();
            quote::quote! {#field_typ: sqlx::Decode<'r, <R as sqlx::Row>::Database> + sqlx::Type<<R as sqlx::Row>::Database>}
        });

        let try_from_field = row.fields.iter().enumerate().map(|(idx, field)| {
            let field_name = &field.name;
            quote::quote! {#field_name: row.try_get(#idx)?}
        });

        let from_row_impl = quote::quote! {
            impl <'r,R> sqlx::FromRow<'r,R> for #row_ident
            where
                R: sqlx::Row,
                usize: sqlx::ColumnIndex<R>,
                #(#where_clause,)*
            {
                fn from_row(row:&'r R) -> Result<Self,sqlx::Error>{
                    Ok(Self{
                         #(#try_from_field,)*
                    })
                }
            }
        };

        let struct_tt = super::make_return_row(row);
        quote::quote! {
            #struct_tt
            #from_row_impl
        }
    }

    fn copy_cheap_types(&self) -> &[(&str, &[&str])] {
        match self {
            Sqlx::Postgres => {
                const COPY_CHEAP: &[(&str, &[&str])] = &[
                    ("i8", &["char"]),
                    ("i16", &["smallint", "int2", "pg_catalog.int2"]),
                    ("i32", &["serial", "serial4", "pg_catalog.serial4"]),
                    ("i64", &["bigserial", "serial8", "pg_catalog.serial8"]),
                    ("i16", &["smallserial", "serial2", "pg_catalog.serial2"]),
                    ("i32", &["integer", "int", "int4", "pg_catalog.int4"]),
                    ("i64", &["bigint", "int8", "pg_catalog.int8"]),
                    (
                        "f64",
                        &["float", "double precision", "float8", "pg_catalog.float8"],
                    ),
                    ("f32", &["real", "float4", "pg_catalog.float4"]),
                    ("bool", &["boolean", "bool", "pg_catalog.bool"]),
                    ("sqlx::postgres::types::Oid", &["oid", "pg_catalog.oid"]),
                    ("uuid::Uuid", &["uuid"]),
                ];
                COPY_CHEAP
            }
            Sqlx::MySql => {
                const COPY_CHEAP: &[(&str, &[&str])] = &[
                    ("bool", &["bool", "boolean"]),
                    // int type is handle in `get_column_type`
                    ("int16", &["year"]),
                    ("f32", &["float"]),
                    ("f64", &["double", "double precision", "real"]),
                    ("sqlx::mysql::types::MySqlTime", &["time"]),
                ];
                COPY_CHEAP
            }
            Sqlx::Sqlite => {
                const COPY_CHEAP: &[(&str, &[&str])] = &[
                    ("bool", &["bool", "boolean"]),
                    ("i8", &["tinyint"]),
                    ("i16", &["smallint", "int2"]),
                    ("i32", &["mediumint", "int4"]),
                    ("i64", &["int", "integer", "bigint", "int8"]),
                    ("f64", &["real", "double", "doubleprecision", "float"]),
                    // NUMERIC affinity
                    ("f64", &["numeric"]),
                ];
                COPY_CHEAP
            }
        }
    }

    fn default_types(&self) -> &[(&str, Option<&str>, &[&'static str])] {
        match self {
            Sqlx::Postgres => {
                /// See below
                /// - https://github.com/sqlc-dev/sqlc/blob/v1.29.0/internal/codegen/golang/postgresql_type.go#L37-L605
                /// - https://docs.rs/sqlx/latest/sqlx/postgres/types/index.html
                const DEFAULT_TYPE: &[(&str, Option<&str>, &[&str])] = &[
                    (
                        "String",
                        Some("str"),
                        &[
                            "text",
                            "pg_catalog.varchar",
                            "pg_catalog.bpchar",
                            "string",
                            "citext",
                            "name",
                        ],
                    ),
                    (
                        "Vec<u8>",
                        Some("[u8]"),
                        &["bytea", "blob", "pg_catalog.bytea"],
                    ),
                    (
                        "sqlx::postgres::types::PgInterval",
                        None,
                        &["interval", "pg_catalog.interval"],
                    ),
                    // TODO: Add PgRange<T>
                    // https://github.com/sqlc-dev/sqlc/blob/v1.29.0/internal/codegen/golang/postgresql_type.go#L355-L461
                    ("sqlx::postgres::types::PgMoney", None, &["money"]),
                    ("sqlx::postgres::types::PgLTree", None, &["ltree"]),
                    ("sqlx::postgres::types::PgLQuery", None, &["lquery"]),
                    // `citext` is not added because `String` is usually sufficient.
                    ("sqlx::postgres::types::PgCube", None, &["cube"]),
                    ("sqlx::postgres::types::PgPoint", None, &["point"]),
                    ("sqlx::postgres::types::PgLine", None, &["line"]),
                    ("sqlx::postgres::types::PgLSeg", None, &["lseg"]),
                    ("sqlx::postgres::types::PgBox", None, &["box"]),
                    ("sqlx::postgres::types::PgPath", None, &["path"]),
                    ("sqlx::postgres::types::PgPolygon", None, &["polygon"]),
                    ("sqlx::postgres::types::PgCircle", None, &["circle"]),
                    ("sqlx::postgres::types::PgHstore", None, &["hstore"]),
                    (
                        "sqlx::postgres::types::PgTimeTz",
                        None,
                        &["pg_catalog.timetz"],
                    ),
                    ("std::net::IpAddr", None, &["inet"]),
                    (
                        "serde_json::Value",
                        None,
                        &["json", "pg_catalog.json", "jsonb", "pg_catalog.jsonb"],
                    ),
                ];
                DEFAULT_TYPE
            }
            Sqlx::MySql => {
                /// https://github.com/sqlc-dev/sqlc/blob/v1.29.0/internal/codegen/golang/mysql_type.go
                /// https://docs.rs/sqlx/0.8.6/sqlx/mysql/types/index.html
                const DEFAULT_TYPE: &[(&str, Option<&str>, &[&str])] = &[
                    (
                        "String",
                        Some("str"),
                        &[
                            "varchar",
                            "text",
                            "char",
                            "tinytext",
                            "mediumtext",
                            "longtext",
                        ],
                    ),
                    (
                        "Vec<u8>",
                        Some("[u8]"),
                        &[
                            "blob",
                            "binary",
                            "varbinary",
                            "tinyblob",
                            "mediumblob",
                            "longblob",
                        ],
                    ),
                    ("serde_json::Value", None, &["json"]),
                    ("String", Some("str"), &["decimal", "dec", "fixed", "enum"]),
                ];
                DEFAULT_TYPE
            }
            Sqlx::Sqlite => {
                /// https://github.com/sqlc-dev/sqlc/blob/v1.29.0/internal/codegen/golang/sqlite_type.go
                /// https://docs.rs/sqlx/latest/sqlx/sqlite/types/index.html
                const DEFAULT_TYPE: &[(&str, Option<&str>, &[&str])] = &[
                    ("String", Some("str"), &["text", "clob"]),
                    ("Vec<u8>", Some("[u8]"), &["blob"]),
                ];
                DEFAULT_TYPE
            }
        }
    }

    fn database_ident(&self) -> syn::Type {
        match self {
            Sqlx::Postgres => syn::parse_quote! {sqlx::Postgres},
            Sqlx::MySql => syn::parse_quote! {sqlx::MySql},
            Sqlx::Sqlite => syn::parse_quote! {sqlx::Sqlite},
        }
    }

    fn elem_dyn(&self) -> proc_macro2::TokenStream {
        let db = self.database_ident();
        quote::quote! {dyn for<'q> sqlx::Encode<'q, #db> + Sync}
    }

    /// Expression of the value bound for `self.#name`.
    ///
    /// One-dimensional list parameters are wrapped in `SqlcArray` on PostgreSQL.
    fn pg_value(field: &crate::query::ColumnField) -> proc_macro2::TokenStream {
        let name = &field.name;
        if field.typ.is_slice_param() {
            let owned = field.typ.owned_type();
            if field.typ.is_optional() {
                quote::quote! {self.#name.map(SqlcArray::<#owned>::new)}
            } else {
                quote::quote! {SqlcArray::<#owned>::new(self.#name)}
            }
        } else {
            quote::quote! {self.#name}
        }
    }

    fn query_bind(&self, query: &Query, query_ident: syn::Ident) -> proc_macro2::TokenStream {
        match self {
            Self::Postgres => query
                .fields
                .iter()
                .map(|f| {
                    let value = Self::pg_value(f);
                    quote::quote! {
                        let #query_ident =  #query_ident.bind(#value);
                    }
                })
                .collect(),
            Self::MySql | Self::Sqlite => query
                .fields
                .iter()
                .map(|f| {
                    let name = &f.name;

                    if f.typ.is_array() {
                        let owned = f.typ.owned_type();
                        quote::quote! {
                            let #query_ident =  self.#name.iter().fold(#query_ident, |q, item| q.bind(SqlcElem::<#owned>::new(*item)));
                        }
                    } else {
                        quote::quote! {
                            let #query_ident =  #query_ident.bind(self.#name);
                        }
                    }
                })
                .collect(),
        }
    }
}

impl DbCrate for Sqlx {
    /// Creates a new `DbTypeMap` with default types for PostgreSQL.
    fn type_map(&self) -> Box<dyn crate::query::TypeMapper> {
        let copy_cheap = self.copy_cheap_types();

        let default_types = self.default_types();

        let mut map: Box<dyn TypeMapper> = match self {
            Sqlx::Postgres => Box::new(SimpleTypeMap::default()),
            Sqlx::MySql => Box::new(MySqlTypeMap::default()),
            Sqlx::Sqlite => Box::new(SqliteTypeMap::default()),
        };

        for (owned_type, pg_types) in copy_cheap {
            let owned_type = syn::parse_str::<syn::Type>(owned_type).expect("Failed to parse type");

            for pg_type in pg_types.iter() {
                map.insert_db_type(pg_type, RsType::new(owned_type.clone(), None, true));
            }
        }

        for (owned_type, slice_type, pg_types) in default_types {
            let owned_type = syn::parse_str::<syn::Type>(owned_type).expect("Failed to parse type");
            let slice_type = slice_type
                .map(|s| syn::parse_str::<syn::Type>(s).expect("Failed to parse slice type"));

            for pg_type in pg_types.iter() {
                map.insert_db_type(
                    pg_type,
                    RsType::new(owned_type.clone(), slice_type.clone(), false),
                );
            }
        }
        map
    }

    fn slice_support(&self) -> proc_macro2::TokenStream {
        let db = self.database_ident();
        let elem_dyn = self.elem_dyn();

        let helper = match self {
            Sqlx::Postgres => quote::quote! {
                /// A list parameter encoded as a one-dimensional PostgreSQL array of `T`.
                ///
                /// Each element is encoded with its own `Encode` implementation, so borrowed
                /// values (e.g. `&str` for `text[]`) can be passed without converting them to `T`.
                pub struct SqlcArray<'a, T> {
                    elems: &'a [&'a (#elem_dyn)],
                    _marker: std::marker::PhantomData<fn() -> T>,
                }

                impl<'a, T> SqlcArray<'a, T> {
                    pub fn new(elems: &'a [&'a (#elem_dyn)]) -> Self {
                        Self {
                            elems,
                            _marker: std::marker::PhantomData,
                        }
                    }
                }

                impl<T: sqlx::postgres::PgHasArrayType> sqlx::Type<sqlx::Postgres> for SqlcArray<'_, T> {
                    fn type_info() -> sqlx::postgres::PgTypeInfo {
                        T::array_type_info()
                    }
                    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
                        T::array_compatible(ty)
                    }
                }

                impl<'q, T> sqlx::Encode<'q, sqlx::Postgres> for SqlcArray<'_, T>
                where
                    T: sqlx::Type<sqlx::Postgres> + sqlx::postgres::PgHasArrayType,
                {
                    fn encode_by_ref(
                        &self,
                        buf: &mut sqlx::postgres::PgArgumentBuffer,
                    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                        use sqlx::postgres::PgBindIterExt;
                        self.elems
                            .iter()
                            .map(|elem| SqlcElem::<T>::new(*elem))
                            .bind_iter()
                            .encode(buf)
                    }
                }

                impl<T: sqlx::postgres::PgHasArrayType> sqlx::postgres::PgHasArrayType for SqlcElem<'_, T> {
                    fn array_type_info() -> sqlx::postgres::PgTypeInfo {
                        T::array_type_info()
                    }
                    fn array_compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
                        T::array_compatible(ty)
                    }
                }
            },
            _ => quote::quote! {},
        };

        quote::quote! {
            /// An element of a list parameter, bound as type `T`.
            pub struct SqlcElem<'a, T> {
                elem: &'a (#elem_dyn),
                _marker: std::marker::PhantomData<fn() -> T>,
            }

            impl<'a, T> SqlcElem<'a, T> {
                pub fn new(elem: &'a (#elem_dyn)) -> Self {
                    Self {
                        elem,
                        _marker: std::marker::PhantomData,
                    }
                }
            }

            impl<T: sqlx::Type<#db>> sqlx::Type<#db> for SqlcElem<'_, T> {
                fn type_info() -> <#db as sqlx::Database>::TypeInfo {
                    T::type_info()
                }
                fn compatible(ty: &<#db as sqlx::Database>::TypeInfo) -> bool {
                    T::compatible(ty)
                }
            }

            impl<'q, T> sqlx::Encode<'q, #db> for SqlcElem<'_, T> {
                fn encode_by_ref(
                    &self,
                    buf: &mut <#db as sqlx::Database>::ArgumentBuffer,
                ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                    self.elem.encode_by_ref(buf)
                }
                fn produces(&self) -> Option<<#db as sqlx::Database>::TypeInfo> {
                    self.elem.produces()
                }
                fn size_hint(&self) -> usize {
                    self.elem.size_hint()
                }
            }

            #helper
        }
    }

    fn init(&self) -> proc_macro2::TokenStream {
        match self {
            Sqlx::Postgres => {
                let copy_data_sync = {
                    let struct_tt = CopyDataSink::struct_tokens();
                    let impl_fn = CopyDataSink::impl_fn();
                    quote::quote! {
                        #struct_tt
                        #impl_fn
                    }
                };
                quote::quote! {
                    #copy_data_sync
                }
            }
            _ => quote::quote! {},
        }
    }

    fn defined_enum(&self, enum_type: &DbEnum) -> proc_macro2::TokenStream {
        let fields = enum_type.values.iter().map(|field| {
            let ident = value_ident(field);
            quote::quote! {
                #[sqlx(rename = #field)]
                #ident
            }
        });

        let original_name = &enum_type.name;
        let enum_name = enum_type.ident();
        let attributes = &enum_type.attributes;
        quote::quote! {
            #attributes
            #[derive(Debug, Clone, Copy, sqlx::Type)]
            #[sqlx(type_name = #original_name)]
            pub enum #enum_name {
                #(#fields,)*
            }
        }
    }

    fn generate_query(&self, row: &ReturningRows, query: &Query) -> proc_macro2::TokenStream {
        let query_ast = super::QueryAst::new(query, (*self).into(), self.elem_dyn());
        let struct_ident = &query_ast.ident;

        let query_fns = {
            let database_ident = self.database_ident();
            let row_ident = row.struct_ident();

            let query_lifetime = if query_ast.need_lifetime() {
                query_ast.lifetime.clone()
            } else {
                syn::Lifetime::new("'static", proc_macro2::Span::call_site())
            };
            let query_str = if query_ast.need_expand_query() {
                quote::quote! {sqlx::AssertSqlSafe(self.__query)}
            } else {
                quote::quote! {Self::QUERY}
            };

            let query_bind = self.query_bind(query, quote::format_ident!("q"));
            let query_cache = if query_ast.need_expand_query() {
                // expanded queries are likely to differ each time, so we disable query cache
                Some(quote::quote! {
                    let q = q.persistent(false);
                })
            } else {
                None
            };

            let prepare_fn = (query.annotation != Annotation::CopyFrom).then(|| {
                quote::quote! {
                    pub fn prepare(self)->sqlx::query::Query<
                        'static,
                        #database_ident,
                        <#database_ident as sqlx::Database>::Arguments,
                        >{
                            let q = sqlx::query(#query_str);
                            #query_bind
                            #query_cache
                            q
                        }
                }
            });

            // `sqlx::query_as(QUERY).fetch` returns `Stream` trait directly, but we do not add other dependencies
            let query_as_fn = query.annotation.generates_returning_row().then(|| {
                quote::quote! {
                    pub fn query_as(self)->sqlx::query::QueryAs<
                    #query_lifetime,
                    #database_ident,
                    #row_ident,
                    <#database_ident as sqlx::Database>::Arguments,
                    >{
                        let q = sqlx::query_as(#query_str);
                        #query_bind
                        #query_cache
                        q
                    }
                }
            });

            let lifetime_executor = syn::Lifetime::new("'e", proc_macro2::Span::call_site());

            let fn_tt = match (self, query.annotation) {
                (_, Annotation::One) => {
                    // See https://docs.rs/sqlx/latest/sqlx/trait.Acquire.html
                    quote::quote! {
                        pub async fn query_one<#lifetime_executor,E>(self,executor:E)
                        ->Result<#row_ident,sqlx::Error>
                        where E: sqlx::Executor<#lifetime_executor, Database = #database_ident>,
                        {
                            self.query_as().fetch_one(executor).await
                        }

                        pub async fn query_opt<#lifetime_executor,E>(self,executor:E)
                        ->Result<Option<#row_ident>,sqlx::Error>
                        where E: sqlx::Executor<#lifetime_executor, Database = #database_ident>,
                        {
                            self.query_as().fetch_optional(executor).await
                        }
                    }
                }
                (_, Annotation::Many) => {
                    let row_ident = row.struct_ident();

                    quote::quote! {
                        pub async fn query_many<#lifetime_executor,E>(self,executor:E)
                        ->Result<Vec<#row_ident>,sqlx::Error>
                        where E: sqlx::Executor<#lifetime_executor, Database = #database_ident>,
                        {
                            self.query_as().fetch_all(executor).await
                        }

                    }
                }
                (_, Annotation::Exec | Annotation::ExecResult | Annotation::ExecRows) => {
                    quote::quote! {
                        pub async fn execute<#lifetime_executor,E>(self,executor:E)
                        ->Result<<#database_ident as sqlx::Database>::QueryResult,sqlx::Error>
                        where E: sqlx::Executor<#lifetime_executor, Database = #database_ident>,
                        {
                            self.prepare().execute(executor).await
                        }
                    }
                }
                (Sqlx::Postgres, Annotation::CopyFrom) => {
                    let add_row = query.fields.iter().map(|x| {
                        let value = Self::pg_value(x);
                        quote::quote! {sink.add(&#value).await?;}
                    });
                    let sink_ident = CopyDataSink::ident();
                    let sink_error = CopyDataSink::box_error();
                    let constraint = CopyDataSink::generic_constraint();

                    quote::quote! {
                        pub async fn copy_in<PgCopy>(
                            conn: &PgCopy,
                        ) -> Result<CopyDataSink<sqlx::pool::PoolConnection<#database_ident>>, sqlx::Error>
                        where
                            PgCopy: sqlx::postgres::PgPoolCopyExt,
                        {
                            let copy_in = conn.copy_in_raw(Self::QUERY).await?;
                            Ok(CopyDataSink::new(copy_in))
                        }
                        pub async fn copy_in_tx(
                            conn: &mut sqlx::postgres::PgConnection,
                        ) -> Result<CopyDataSink<&mut sqlx::postgres::PgConnection>, sqlx::Error> {
                            let copy_in = conn.copy_in_raw(Self::QUERY).await?;
                            Ok(CopyDataSink::new(copy_in))
                        }

                        pub async fn write<C: #constraint>(&self, sink: &mut #sink_ident<C>) -> Result<(), #sink_error> {
                            sink.insert_row();
                            #(#add_row)*
                            Ok(())
                        }
                    }
                }
                _ => {
                    // not supported
                    quote::quote! {}
                }
            };

            quote::quote! {
                #prepare_fn
                #query_as_fn
                #fn_tt
            }
        };
        let fetch_tt = {
            let ast_lifetime = &query_ast.lifetime;
            let imp_ident = if query_ast.need_lifetime() {
                quote::quote! {<#ast_lifetime> #struct_ident<#ast_lifetime>}
            } else {
                quote::quote! {#struct_ident}
            };
            quote::quote! {
                impl #imp_ident {
                    #query_fns
                }
            }
        };

        let returning_row = query
            .annotation
            .generates_returning_row()
            .then(|| self.returning_row(row));
        let builder_tt = query_ast.make_builder();
        quote::quote! {
            #returning_row
            #query_ast
            #fetch_tt
            #builder_tt
        }
    }
}
