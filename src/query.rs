use quote::ToTokens;
use syn::ext::IdentExt;

use crate::{StackError, StackErrorResult, field_ident, plugin, value_ident};

#[derive(Debug, Clone)]
pub enum QueryError {
    MissingColumnType {
        column_name: String,
        location: &'static std::panic::Location<'static>,
    },
    MissingParamColumn {
        param_number: i32,
        location: &'static std::panic::Location<'static>,
    },
    CannotMapType {
        message: String,
        location: &'static std::panic::Location<'static>,
    },
    UnknownAnnotation {
        annotation: String,
        location: &'static std::panic::Location<'static>,
    },
    Stacked {
        source: Box<Self>,
        location: &'static std::panic::Location<'static>,
    },
}

impl QueryError {
    #[track_caller]
    pub(crate) fn missing_column_type(column_name: String) -> Self {
        Self::MissingColumnType {
            column_name,
            location: std::panic::Location::caller(),
        }
    }

    #[track_caller]
    pub(crate) fn missing_param_column(param_number: i32) -> Self {
        Self::MissingParamColumn {
            param_number,
            location: std::panic::Location::caller(),
        }
    }

    #[track_caller]
    pub(crate) fn cannot_map_type(col_name: String, typ_name: String) -> Self {
        Self::CannotMapType {
            message: format!(
                "Cannot map type `{col_name}` of table `{typ_name}` to a Rust type. Consider add entry to overrides."
            ),
            location: std::panic::Location::caller(),
        }
    }

    #[track_caller]
    pub(crate) fn unknown_annotation(annotation: String) -> Self {
        Self::UnknownAnnotation {
            annotation,
            location: std::panic::Location::caller(),
        }
    }

    fn location(&self) -> &'static std::panic::Location<'static> {
        match self {
            QueryError::MissingColumnType { location, .. } => location,
            QueryError::MissingParamColumn { location, .. } => location,
            QueryError::CannotMapType { location, .. } => location,
            QueryError::UnknownAnnotation { location, .. } => location,
            QueryError::Stacked { location, .. } => location,
        }
    }
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::MissingColumnType { column_name, .. } => {
                write!(f, "Column type not found for column: `{column_name}`")
            }
            QueryError::MissingParamColumn { param_number, .. } => {
                write!(
                    f,
                    "Parameter column not found for parameter #{param_number}"
                )
            }
            QueryError::UnknownAnnotation { annotation, .. } => {
                write!(f, "Unknown annotation `{annotation}` found")
            }
            QueryError::CannotMapType { message, .. } => message.fmt(f),
            QueryError::Stacked { source, .. } => source.fmt(f),
        }
    }
}

impl StackError for QueryError {
    fn format_stack(&self, layer: usize, buf: &mut Vec<String>) {
        let location = self.location();
        match self {
            QueryError::Stacked { .. } => {
                buf.push(format!(
                    "{}: at {}:{}",
                    layer,
                    location.file(),
                    location.line()
                ));
            }
            _ => {
                buf.push(format!(
                    "{}:{} , at {}:{}",
                    layer,
                    self,
                    location.file(),
                    location.line()
                ));
            }
        }
    }

    fn next(&self) -> Option<&dyn StackError> {
        match self {
            Self::Stacked { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueryError::Stacked { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl<T> StackErrorResult<T, QueryError> for Result<T, QueryError> {
    #[track_caller]
    fn stacked(self) -> Self {
        match self {
            Ok(v) => Ok(v),
            Err(err) => Err(QueryError::Stacked {
                source: err.into(),
                location: std::panic::Location::caller(),
            }),
        }
    }
}

#[derive(Clone)]
pub(crate) struct RsType {
    owned: syn::Type,
    slice: Option<syn::Type>,
    copy_cheap: bool,
}

impl RsType {
    pub(crate) fn new(owned: syn::Type, slice: Option<syn::Type>, copy_cheap: bool) -> Self {
        RsType {
            owned,
            slice,
            copy_cheap,
        }
    }

    /// 自己所有の型を返す
    pub(crate) fn owned(&self) -> &syn::Type {
        &self.owned
    }

    /// スライスの型を返す。これに`&`をつけると参照になる
    pub(crate) fn slice(&self) -> &syn::Type {
        self.slice.as_ref().unwrap_or(&self.owned)
    }
}

pub(crate) struct RsColType {
    rs_type: RsType,
    /// maybe dim
    dim: usize,
    /// col is optional
    optional: bool,
}
pub(crate) fn make_column_type(db_type: &plugin::Identifier) -> String {
    if !db_type.schema.is_empty() {
        format!("{}.{}", db_type.schema, db_type.name)
    } else {
        db_type.name.to_string()
    }
}

pub(crate) fn make_column_name(column: &plugin::Column) -> String {
    if let Some(table) = &column.table {
        format!(".{}.{}", table.name, column.name)
    } else {
        format!(".{}", column.name)
    }
}

impl RsColType {
    pub(crate) fn is_array(&self) -> bool {
        self.dim != 0
    }

    pub(crate) fn new_with_type(
        db_type: &DbTypeMap,
        column: &plugin::Column,
    ) -> Result<Self, QueryError> {
        let rs_type = db_type.get_column_type(column).stacked()?;
        let dim = if column.is_sqlc_slice {
            1
        } else {
            usize::try_from(column.array_dims).unwrap_or_default()
        };

        // sqlc.slice parameters are never optional.
        // https://docs.sqlc.dev/en/latest/howto/select.html#mysql-and-sqlite
        let optional = !column.is_sqlc_slice && !column.not_null;

        Ok(Self {
            rs_type,
            dim,
            optional,
        })
    }

    /// Type of the field in the returning row struct
    pub(crate) fn to_row_type(&self) -> syn::Type {
        // 配列の次元数に応じてVecでラップ
        let wrapped = wrap_vec(self.rs_type.owned().clone(), self.dim);

        // optionalの場合はOptionでラップ
        if self.optional {
            syn::parse_quote! { Option<#wrapped> }
        } else {
            wrapped
        }
    }

    pub(crate) fn need_lifetime(&self) -> bool {
        let is_slice = self.dim != 0;
        let copy_expensive = !self.rs_type.copy_cheap;

        is_slice || copy_expensive
    }

    /// Element type of an array parameter, or `None` if the column is not an array.
    pub(crate) fn slice_elem(&self) -> Option<SliceElemType> {
        match self.dim {
            0 => None,
            1 => Some(SliceElemType {
                owned: self.rs_type.owned().clone(),
                borrowed: self.rs_type.slice().clone(),
            }),
            // An element of a nested array is `Vec<..>`, which has no `rs_slice`
            dim => {
                let owned = wrap_vec(self.rs_type.owned().clone(), dim - 1);
                Some(SliceElemType {
                    borrowed: owned.clone(),
                    owned,
                })
            }
        }
    }

    /// Type of the field in the parameter struct.
    ///
    /// For an array column, `slice_elem` replaces the element type of the slice
    /// (e.g. with a generic parameter). It defaults to the owned element type
    /// and is ignored for non-array columns.
    pub(crate) fn to_param_type(
        &self,
        lifetime: &syn::Lifetime,
        slice_elem: Option<&syn::Type>,
    ) -> syn::Type {
        let base: syn::Type = match self.slice_elem() {
            Some(concrete) => {
                let elem = slice_elem.unwrap_or(&concrete.owned);
                syn::parse_quote! { [#elem] }
            }
            None => self.rs_type.slice().clone(),
        };

        let borrowed: syn::Type = if self.need_lifetime() {
            syn::parse_quote! { &#lifetime #base }
        } else {
            base
        };

        if self.optional {
            syn::parse_quote! { Option<#borrowed> }
        } else {
            borrowed
        }
    }
}

/// Element type of an array parameter.
///
/// A slice parameter accepts elements of either form, i.e. both `&[owned]` and `&[&borrowed]`.
#[derive(Clone)]
pub(crate) struct SliceElemType {
    /// Owned type, i.e. `rs_type` in the config
    pub(crate) owned: syn::Type,
    /// Type accepted as `&borrowed`, i.e. `rs_slice` (or `rs_type` if not set) in the config
    pub(crate) borrowed: syn::Type,
}

/// Wrap `ty` with `Vec` `depth` times
fn wrap_vec(ty: syn::Type, depth: usize) -> syn::Type {
    (0..depth).fold(ty, |inner, _| syn::parse_quote! { Vec<#inner> })
}

pub trait TypeMapper {
    fn find_rs_type(&self, db_type_name: &str) -> Option<&RsType>;
    fn find_column_type(&self, column: &plugin::Column) -> Option<RsType> {
        let col_type = column.r#type.as_ref().map(make_column_type)?;
        self.find_rs_type(&col_type).cloned()
    }
    fn insert_db_type(&mut self, db_type: &str, rs_type: RsType);
}

#[derive(Default)]
pub(crate) struct SimpleTypeMap {
    /// db_type to rust type
    map: std::collections::BTreeMap<String, RsType>,
}

impl TypeMapper for SimpleTypeMap {
    fn find_rs_type(&self, db_type_name: &str) -> Option<&RsType> {
        self.map.get(db_type_name)
    }

    fn insert_db_type(&mut self, db_type: &str, rs_type: RsType) {
        self.map.insert(db_type.to_string(), rs_type);
    }
}

#[derive(Default)]
pub(crate) struct ColumnTypeMap {
    /// column name to rust type
    column_map: crate::path_map::PathMap<RsType>,
}

impl ColumnTypeMap {
    pub(crate) fn insert(&mut self, column_name: &str, rs_type: RsType) {
        self.column_map.insert(column_name.to_string(), rs_type);
    }

    pub(crate) fn find_type(&self, column_name: &str) -> Option<&RsType> {
        self.column_map.find_best_match(column_name)
    }
}

pub(crate) struct DbTypeMap {
    type_map: Box<dyn TypeMapper>,
    column_map: ColumnTypeMap,
}

impl DbTypeMap {
    pub(crate) fn from_dyn(type_map: Box<dyn TypeMapper>) -> Self {
        Self {
            type_map,
            column_map: Default::default(),
        }
    }
}

impl DbTypeMap {
    pub(crate) fn get_column_type(&self, column: &plugin::Column) -> Result<RsType, QueryError> {
        let db_col_name = make_column_name(column);
        if let Some(rs_type) = self.column_map.find_type(&db_col_name) {
            return Ok(rs_type.clone());
        };

        let db_col_type = column
            .r#type
            .as_ref()
            .map(make_column_type)
            .ok_or_else(|| QueryError::missing_column_type(db_col_name.clone()))?
            .to_lowercase();

        self.type_map
            .find_column_type(column)
            .ok_or_else(|| QueryError::cannot_map_type(db_col_type, db_col_name))
    }

    pub(crate) fn insert_db_type(&mut self, db_type: &str, rs_type: RsType) {
        self.type_map.insert_db_type(db_type, rs_type);
    }

    pub(crate) fn insert_column_type(&mut self, column_name: &str, rs_type: RsType) {
        self.column_map.insert(column_name, rs_type);
    }
}

#[derive(Clone)]
pub(crate) struct DbEnum {
    /// name of enum
    ///
    /// ```sql
    /// CREATE TYPE book_type AS ENUM (
    ///             ^^^^^^^^^
    ///           'FICTION',
    ///           'NONFICTION'
    /// );
    /// ```
    pub(crate) name: String,

    /// values of enum
    ///
    /// ```sql
    /// CREATE TYPE book_type AS ENUM (
    ///           'FICTION',
    ///            ^^^^^^^
    ///           'NONFICTION'
    ///            ^^^^^^^^^^
    /// );
    /// ```
    pub(crate) values: Vec<String>,

    /// Additional attributes for the generated enum.
    pub(crate) attributes: Option<proc_macro2::TokenStream>,
}

impl DbEnum {
    pub(crate) fn ident(&self) -> syn::Ident {
        value_ident(&self.name)
    }
}

pub(crate) fn collect_enums(
    catalog: &plugin::Catalog,
    enum_attributes: &crate::path_map::PathMap<proc_macro2::TokenStream>,
) -> Vec<DbEnum> {
    let mut res = vec![];

    for schema in &catalog.schemas {
        for s_enum in &schema.enums {
            let db_enum = DbEnum {
                name: s_enum.name.clone(),
                values: s_enum.vals.clone(),
                attributes: enum_attributes
                    .find_best_match(&format!(".{}", s_enum.name))
                    .cloned(),
            };
            res.push(db_enum);
        }
    }

    res
}

pub(crate) struct ColumnField {
    /// normalized field name
    pub(crate) name: syn::Ident,
    /// original column name supplied by sqlc
    name_original: String,
    pub(crate) typ: RsColType,
    pub(crate) attribute: Option<proc_macro2::TokenStream>,
}

pub(crate) fn deserialize_path_map<'de, D>(
    deserializer: D,
) -> Result<crate::path_map::PathMap<proc_macro2::TokenStream>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;

    #[derive(Debug, serde::Deserialize)]
    #[serde(untagged)]
    enum SingleOrMany {
        Single(String),
        Many(Vec<String>),
    }

    impl SingleOrMany {
        fn into_token(self) -> Result<proc_macro2::TokenStream, syn::Error> {
            let s = match self {
                SingleOrMany::Single(v) => v,
                SingleOrMany::Many(items) => items.join("\n"),
            };

            syn::parse_str::<proc_macro2::TokenStream>(&s)
        }
    }

    let m = std::collections::BTreeMap::<String, SingleOrMany>::deserialize(deserializer)?;
    let mut map = crate::path_map::PathMap::default();
    for (k, v) in m.into_iter() {
        let v = v.into_token().map_err(serde::de::Error::custom)?;
        map.insert(k, v);
    }
    Ok(map)
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(default)]
pub(crate) struct ReturnRowAttributes {
    #[serde(deserialize_with = "deserialize_path_map")]
    row_attributes: crate::path_map::PathMap<proc_macro2::TokenStream>,
    #[serde(deserialize_with = "deserialize_path_map")]
    column_attributes: crate::path_map::PathMap<proc_macro2::TokenStream>,
}

pub(crate) struct ReturningRows {
    pub(crate) fields: Vec<ColumnField>,
    pub(crate) query_name: String,
    pub(crate) attributes: Option<proc_macro2::TokenStream>,
}

impl ReturningRows {
    pub(crate) fn from_query(
        db_type: &DbTypeMap,
        attribute_map: &ReturnRowAttributes,
        query: &plugin::Query,
    ) -> Result<Self, QueryError> {
        let column_names = generate_column_names(&query.columns)
            .into_iter()
            .map(|s| field_ident(&s))
            .collect::<Vec<_>>();

        let column_attributes = query
            .columns
            .iter()
            .zip(column_names.iter())
            .map(|(col, name)| {
                let name = name.unraw();
                let query_att = attribute_map
                    .column_attributes
                    .find_best_match(&format!(".{}.{name}", query.name));
                let table_att = attribute_map
                    .column_attributes
                    .find_best_match(&make_column_name(col));
                query_att.or(table_att)
            })
            .collect::<Vec<_>>();

        let column_types = query
            .columns
            .iter()
            .map(|col| RsColType::new_with_type(db_type, col).stacked())
            .collect::<Result<Vec<_>, _>>()?;

        let fields = column_names
            .into_iter()
            .zip(&query.columns)
            .zip(column_types)
            .zip(column_attributes)
            .map(|(((col_name, col), col_type), col_attribute)| ColumnField {
                name: col_name,
                name_original: col.name.clone(),
                typ: col_type,
                attribute: col_attribute.cloned(),
            })
            .collect::<Vec<_>>();

        let row_attributes = attribute_map
            .row_attributes
            .find_best_match(&format!(".{}", query.name));

        Ok(Self {
            fields,
            query_name: query.name.to_string(),
            attributes: row_attributes.cloned(),
        })
    }

    pub(crate) fn struct_ident(&self) -> syn::Ident {
        value_ident(&format!("{}Row", self.query_name))
    }
}

/// sqlc annotation
/// See https://docs.sqlc.dev/en/stable/reference/query-annotations.html
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Annotation {
    Exec,
    ExecResult,
    ExecRows,
    ExecLastId,
    Many,
    One,
    BatchExec,
    BatchMany,
    BatchOne,
    CopyFrom,
}

impl Annotation {
    pub(crate) fn generates_returning_row(self) -> bool {
        (self != Self::Exec) && (self != Self::CopyFrom)
    }
}

impl std::fmt::Display for Annotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let txt = match self {
            Annotation::Exec => ":exec",
            Annotation::ExecResult => ":execresult",
            Annotation::ExecRows => ":execrows",
            Annotation::ExecLastId => ":execlastid",
            Annotation::Many => ":many",
            Annotation::One => ":one",
            Annotation::BatchExec => ":batch",
            Annotation::BatchMany => ":batchmany",
            Annotation::BatchOne => ":batchone",
            Annotation::CopyFrom => ":copyfrom",
        };
        f.write_str(txt)
    }
}

impl std::str::FromStr for Annotation {
    type Err = QueryError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let annotation = match s {
            ":exec" => Annotation::Exec,
            ":execresult" => Annotation::ExecResult,
            ":execrows" => Annotation::ExecRows,
            ":execlastid" => Annotation::ExecLastId,
            ":many" => Annotation::Many,
            ":one" => Annotation::One,
            ":batch" => Annotation::BatchExec,
            ":batchmany" => Annotation::BatchMany,
            ":batchone" => Annotation::BatchOne,
            ":copyfrom" => Annotation::CopyFrom,
            _ => return Err(QueryError::unknown_annotation(s.to_string())),
        };
        Ok(annotation)
    }
}
fn make_raw_string_literal(s: &str) -> proc_macro2::TokenStream {
    // 文字列内の"#の組み合わせを検出して、必要なハッシュ数を決定
    let mut hash_count = 0;
    let mut current_hashes = 0;
    let mut in_quote = false;

    for ch in s.chars() {
        match ch {
            '"' => {
                if in_quote {
                    hash_count = hash_count.max(current_hashes + 1);
                }
                in_quote = !in_quote;
                current_hashes = 0;
            }
            '#' if in_quote => {
                current_hashes += 1;
            }
            _ => {
                current_hashes = 0;
            }
        }
    }

    // raw string literalを構築
    let hashes = "#".repeat(hash_count);
    let raw_str = format!("r{hashes}\"{s}\"{hashes}");

    raw_str
        .parse::<proc_macro2::TokenStream>()
        .unwrap_or_else(|_| proc_macro2::Literal::string(s).to_token_stream())
}

pub(crate) struct Query {
    pub(crate) fields: Vec<ColumnField>,

    pub(crate) annotation: Annotation,
    pub(crate) insert_table: Option<String>,
    /// ```sql
    /// -- name: GetAuthor :one
    ///          ^^^^^^^^^
    /// SELECT * FROM authors
    /// WHERE id = $1 LIMIT 1;
    /// ```
    pub(crate) query_name: String,
    /// ```sql
    /// -- name: GetAuthor :one
    /// SELECT * FROM authors
    /// ^^^^^^^^^^^^^^^^^^^^^
    /// WHERE id = $1 LIMIT 1;
    /// ^^^^^^^^^^^^^^^^^^^^^^
    /// ```
    query_str: String,
    pub(crate) comments: Vec<String>,
}

impl Query {
    pub(crate) fn from_query(
        db_type: &DbTypeMap,
        query: &plugin::Query,
    ) -> Result<Self, QueryError> {
        let columns = query
            .params
            .iter()
            .map(|p| {
                p.column
                    .as_ref()
                    .ok_or_else(|| QueryError::missing_param_column(p.number))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let param_names = generate_column_names(columns.iter().copied())
            .into_iter()
            .map(|s| field_ident(&s));

        let fields = param_names
            .zip(columns.iter().copied())
            .map(|(name, col)| {
                let typ = RsColType::new_with_type(db_type, col)?;
                Ok(ColumnField {
                    name,
                    name_original: col.name.clone(),
                    typ,
                    attribute: None,
                })
            })
            .collect::<Result<Vec<_>, QueryError>>()?;

        let annotation = query.cmd.parse::<Annotation>().stacked()?;
        let query_name = query.name.to_string();

        let query_str = query.text.clone();
        let insert_table = query.insert_into_table.as_ref().map(|t| t.name.clone());

        Ok(Self {
            fields,
            annotation,
            insert_table,
            query_name,
            query_str,
            comments: query.comments.clone(),
        })
    }

    /// Whether the query has any array (slice) parameter
    pub(crate) fn has_slice_param(&self) -> bool {
        self.fields.iter().any(|f| f.typ.is_array())
    }

    pub(crate) fn query_str(&self) -> proc_macro2::TokenStream {
        match self.annotation {
            Annotation::CopyFrom => {
                let params = self
                    .fields
                    .iter()
                    .map(|field| {
                        let sql_name = &field.name_original;
                        if field.name == sql_name.as_str() {
                            sql_name.clone()
                        } else {
                            format!("\"{}\"", sql_name.replace('"', "\"\""))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                let table = self.insert_table.as_deref().unwrap_or("table");

                let q = format!("COPY {table} ({params}) FROM STDIN (FORMAT BINARY)");
                make_raw_string_literal(&q)
            }
            _ => make_raw_string_literal(&self.query_str),
        }
    }
}

/// 次の命名規則で、カラム名を生成する
///
/// 1. テーブル名とカラム名が両方とも空の時: column_1, column_2...
/// 2. 同じカラム名が存在しないとき: column_name
/// 3. 同じカラム名が存在し、テーブル名が異なる時: table_column
/// 4. テーブル名もカラム名も同一の時: table_column_1, table_column_2
fn generate_column_names<'a, I>(columns: I) -> Vec<String>
where
    I: IntoIterator<Item = &'a plugin::Column>,
{
    // Step 1: カラム情報を収集
    let column_info: Vec<_> = columns
        .into_iter()
        .map(|column| {
            let table_name = column.table.as_ref().map(|t| t.name.as_str()).unwrap_or("");
            let column_name = column.name.as_str();
            (table_name, column_name)
        })
        .collect();

    // Step 2: 空でないカラム名の出現回数をカウント
    let mut column_name_counts = std::collections::HashMap::new();
    for &(_, column_name) in &column_info {
        if !column_name.is_empty() {
            *column_name_counts.entry(column_name).or_insert(0) += 1;
        }
    }

    // Step 3: 各カラムの基本名を決定
    let mut base_names = Vec::new();
    for (i, &(table_name, column_name)) in column_info.iter().enumerate() {
        let base_name = match (table_name.is_empty(), column_name.is_empty()) {
            (true, true) => {
                // Rule 1: テーブル名とカラム名が両方とも空
                format!("column_{}", i + 1)
            }
            (_, true) => {
                // カラム名が空の場合（テーブル名の有無は関係なし）
                format!("column_{}", i + 1)
            }
            (_, false) => {
                // カラム名が存在する場合
                let count = column_name_counts.get(column_name).unwrap_or(&0);
                if *count == 1 {
                    // Rule 2: 同じカラム名が存在しない
                    column_name.to_string()
                } else {
                    // Rule 3: 同じカラム名が存在する
                    if table_name.is_empty() {
                        column_name.to_string()
                    } else {
                        format!("{table_name}_{column_name}")
                    }
                }
            }
        };
        base_names.push(base_name);
    }

    // Step 4: 最終的な名前の重複を解決（Rule 4）
    // まず重複する基本名を特定
    let mut base_name_counts = std::collections::HashMap::new();
    for base_name in &base_names {
        *base_name_counts.entry(base_name.clone()).or_insert(0) += 1;
    }

    let mut final_names = Vec::new();
    let mut name_occurrence_counts = std::collections::HashMap::new();

    for base_name in base_names {
        let total_count = base_name_counts.get(&base_name).unwrap_or(&1);
        let occurrence_count = name_occurrence_counts.entry(base_name.clone()).or_insert(0);
        *occurrence_count += 1;

        let final_name = if *total_count == 1 {
            // 重複がない場合はそのまま
            base_name
        } else {
            // 重複がある場合は最初から連番を付ける
            format!("{base_name}_{occurrence_count}")
        };
        final_names.push(final_name);
    }

    final_names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_column(table_name: Option<&str>, column_name: &str) -> plugin::Column {
        plugin::Column {
            name: column_name.to_string(),
            table: table_name.map(|name| plugin::Identifier {
                name: name.to_string(),
                schema: String::new(),
                catalog: String::new(),
            }),
            not_null: false,
            is_array: false,
            comment: String::new(),
            length: 0,
            is_named_param: false,
            is_func_call: false,
            scope: String::new(),
            table_alias: String::new(),
            r#type: None,
            is_sqlc_slice: false,
            embed_table: None,
            original_name: String::new(),
            unsigned: false,
            array_dims: 0,
        }
    }

    fn col_type(
        owned: &str,
        slice: Option<&str>,
        copy_cheap: bool,
        dim: usize,
        optional: bool,
    ) -> RsColType {
        RsColType {
            rs_type: RsType::new(
                syn::parse_str(owned).unwrap(),
                slice.map(|s| syn::parse_str(s).unwrap()),
                copy_cheap,
            ),
            dim,
            optional,
        }
    }

    /// Normalize spacing of type tokens by round-tripping through syn
    fn normalized(ty: &str) -> String {
        syn::parse_str::<syn::Type>(ty)
            .unwrap()
            .to_token_stream()
            .to_string()
    }

    fn assert_type(actual: &syn::Type, expected: &str) {
        assert_eq!(actual.to_token_stream().to_string(), normalized(expected));
    }

    #[test]
    fn test_col_type_scalar() {
        let lifetime: syn::Lifetime = syn::parse_quote! { 'a };
        let generic: syn::Type = syn::parse_quote! { __T };

        let int = col_type("i64", None, true, 0, false);
        assert_type(&int.to_param_type(&lifetime, Some(&generic)), "i64");
        assert_type(&int.to_row_type(), "i64");
        assert!(int.slice_elem().is_none());

        let text = col_type("String", Some("str"), false, 0, true);
        assert_type(&text.to_param_type(&lifetime, None), "Option<&'a str>");
        assert_type(&text.to_row_type(), "Option<String>");
    }

    #[test]
    fn test_col_type_slice_type_is_not_array() {
        // `bytea` is passed as `&[u8]`, but it is not an array parameter
        let lifetime: syn::Lifetime = syn::parse_quote! { 'a };
        let generic: syn::Type = syn::parse_quote! { __T };

        let bytea = col_type("Vec<u8>", Some("[u8]"), false, 0, false);
        assert!(bytea.slice_elem().is_none());
        assert_type(&bytea.to_param_type(&lifetime, Some(&generic)), "&'a [u8]");
    }

    #[test]
    fn test_col_type_array() {
        let lifetime: syn::Lifetime = syn::parse_quote! { 'a };
        let generic: syn::Type = syn::parse_quote! { __T };

        let array = col_type("i64", None, true, 1, false);
        let elem = array.slice_elem().unwrap();
        assert_type(&elem.owned, "i64");
        assert_type(&elem.borrowed, "i64");
        assert_type(&array.to_param_type(&lifetime, None), "&'a [i64]");
        assert_type(&array.to_param_type(&lifetime, Some(&generic)), "&'a [__T]");
        assert_type(&array.to_row_type(), "Vec<i64>");

        // `rs_slice` is used as the borrowed element type
        let text_array = col_type("String", Some("str"), false, 1, false);
        let elem = text_array.slice_elem().unwrap();
        assert_type(&elem.owned, "String");
        assert_type(&elem.borrowed, "str");
        assert_type(&text_array.to_param_type(&lifetime, None), "&'a [String]");

        // an element of a nested array is `Vec<..>`, which has no `rs_slice`
        let nested = col_type("String", Some("str"), false, 2, true);
        let elem = nested.slice_elem().unwrap();
        assert_type(&elem.owned, "Vec<String>");
        assert_type(&elem.borrowed, "Vec<String>");
        assert_type(
            &nested.to_param_type(&lifetime, None),
            "Option<&'a [Vec<String>]>",
        );
        assert_type(
            &nested.to_param_type(&lifetime, Some(&generic)),
            "Option<&'a [__T]>",
        );
        assert_type(&nested.to_row_type(), "Option<Vec<Vec<String>>>");
    }

    #[test]
    fn test_empty_columns() {
        let columns = vec![create_test_column(None, ""), create_test_column(None, "")];

        let names = generate_column_names(&columns);
        assert_eq!(names, vec!["column_1", "column_2"]);
    }

    #[test]
    fn test_unique_column_names() {
        let columns = vec![
            create_test_column(None, "id"),
            create_test_column(None, "name"),
        ];

        let names = generate_column_names(&columns);
        assert_eq!(names, vec!["id", "name"]);
    }

    #[test]
    fn test_duplicate_column_names_different_tables() {
        let columns = vec![
            create_test_column(Some("users"), "id"),
            create_test_column(Some("posts"), "id"),
        ];

        let names = generate_column_names(&columns);
        assert_eq!(names, vec!["users_id", "posts_id"]);
    }

    #[test]
    fn test_duplicate_table_and_column() {
        let columns = vec![
            create_test_column(Some("users"), "id"),
            create_test_column(Some("users"), "id"),
        ];

        let names = generate_column_names(&columns);
        assert_eq!(names, vec!["users_id_1", "users_id_2"]);
    }

    #[test]
    fn test_mixed_scenarios() {
        let columns = vec![
            create_test_column(None, ""),            // column_1
            create_test_column(None, "name"),        // name (unique)
            create_test_column(Some("users"), "id"), // users_id_1 (重複するので連番)
            create_test_column(Some("posts"), "id"), // posts_id (重複しないのでそのまま)
            create_test_column(None, "id"),          // id (重複しないのでそのまま)
            create_test_column(Some("users"), "id"), // users_id_2 (重複するので連番)
        ];

        let names = generate_column_names(&columns);
        assert_eq!(
            names,
            vec![
                "column_1",
                "name",
                "users_id_1",
                "posts_id",
                "id",
                "users_id_2"
            ]
        );
    }

    #[test]
    fn test_complex_scenario_with_multiple_duplicates() {
        let columns = vec![
            create_test_column(Some("users"), "name"), // users_name_1
            create_test_column(Some("posts"), "name"), // posts_name
            create_test_column(Some("users"), "name"), // users_name_2
            create_test_column(None, "name"),          // name_1
            create_test_column(None, "name"),          // name_2
        ];

        let names = generate_column_names(&columns);
        assert_eq!(
            names,
            vec![
                "users_name_1",
                "posts_name",
                "users_name_2",
                "name_1",
                "name_2"
            ]
        );
    }
}
