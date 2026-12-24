# sqlc-gen-rust

sqlc plugin for Rust database crates.

## Usage

Add the following to your configuration file to use this plugin.

```yaml
version: "2"
plugins:
  - name: sqlc-gen-rust
    wasm:
      url: https://github.com/tunamaguro/sqlc-gen-rust/releases/download/v0.1.16/sqlc-gen-rust.wasm
      sha256: f99bcea970e412380c0e39fd1f98e7776dbae74f60da0a24a8b625331e633e9c 
sql:
  - schema: schema.sql
    queries: queries.sql
    engine: postgresql
    codegen:
      - plugin: sqlc-gen-rust
        out: src/
```

## Supported crates

- [postgres](https://crates.io/crates/postgres)
- [tokio-postgres](https://crates.io/crates/tokio-postgres)
- [deadpool-postgres](https://crates.io/crates/deadpool-postgres)
- [sqlx-postgres](https://docs.rs/sqlx/latest/sqlx/postgres/index.html)
- [sqlx-mysql](https://docs.rs/sqlx/latest/sqlx/mysql/index.html)
- [sqlx-sqlite](https://docs.rs/sqlx/latest/sqlx/sqlite/index.html)
- [rusqlite](https://docs.rs/rusqlite/latest/rusqlite/)

> [!NOTE]
> SQLite uses dynamic typing. Columns with **NUMERIC affinity** may store values as **INTEGER** when they can be represented exactly as integers.
> For example, `13.0` may be stored as `13`. The generated code always reads NUMERIC as `f64` (`REAL`), so decoding can fail with a type mismatch when SQLite returns an integer. See the [SQLite type affinity docs](https://www.sqlite.org/datatype3.html) and the [`sqlx` type mapping docs](https://docs.rs/sqlx/latest/sqlx/sqlite/types/index.html) for details.

## Example

### Schema

```sql
-- schema.sql
CREATE TABLE authors (
    id   BIGSERIAL PRIMARY KEY,
    name text      NOT NULL,
    bio  text
);
```

### Query

```sql
-- name: GetAuthor :one
SELECT * FROM authors
WHERE id = $1 LIMIT 1;

-- name: ListAuthors :many
SELECT * FROM authors
ORDER BY name;

-- name: CreateAuthor :one
INSERT INTO authors (
          name, bio
) VALUES (
  $1, $2
)
RETURNING *;

-- name: DeleteAuthor :exec
DELETE FROM authors
WHERE id = $1;
```

### Using generated code

```rust
mod queries;

use queries::{CreateAuthor, DeleteAuthor, ListAuthors};

#[tokio::main]
async fn main() {
    let (client, conn) = tokio_postgres::connect(
        &std::env::var("DATABASE_URL").unwrap(),
        tokio_postgres::NoTls,
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            panic!("connection error: {e}");
        }
    });

    // list authors
    let authors = ListAuthors.query_many(&client).await.unwrap();
    assert_eq!(authors.len(), 0);
    // let author_stream = ListAuthors.query_stream(&client).await.unwrap(); // stream of rows

    // crate and get an author (INSERT ... RETURNING ...)
    let author = {
        let binding = CreateAuthor::builder()
            .name("John")
            .bio(Some("Foo"))
            .build();

        // let binding = CreateAuthor::builder().name("John").build(); // missing field won't compile

        binding.query_one(&client).await.unwrap()
        //  binding.query_opt(&client).await.unwrap() // this returns Option<T>
    };
    assert_eq!(author.id, 0);

    // delete author
    let affected_row = DeleteAuthor::builder()
        .id(0)
        .build()
        .execute(&client)
        .await
        .unwrap();
    assert_eq!(affected_row, 1);
}
```

See below for examples with other supported crates.

- [`postgres` generated code](./examples/authors/postgres/src/lib.rs)
- [`tokio-postgres` generated code](./examples/authors/tokio-postgres/src/lib.rs)
- [`deadpool-postgres` generated code](./examples/authors/deadpool-postgres/src/lib.rs)
- [`sqlx-postgres` generated code](./examples/authors/sqlx-postgres/src/lib.rs)
- [`sqlx-mysql` generated code](./examples/authors/sqlx-mysql/src/lib.rs)
- [`sqlx-sqlite` generated code](./examples/authors/sqlx-sqlite/src/lib.rs)
- [`rusqlite` generated code](./examples/authors/rusqlite/src/lib.rs)

## Supported Features

### Query Annotations

| crate | `:exec` | `:execlastid` | `:many` | `:one` | `:copyfrom` |
| ----------------- | ------- | ------------- | ------- | ------ | ------------ |
| postgres | ✅ | ❌ | ✅ | ✅ | ❌ |
| tokio-postgres | ✅ | ❌ | ✅ | ✅ | ✅ |
| deadpool-postgres | ✅ | ❌ | ✅ | ✅ | ✅ |
| sqlx-postgres | ✅ | ❌ | ✅ | ✅ | ✅ |
| sqlx-mysql | ✅ | ❌ | ✅ | ✅ | ❌ |
| sqlx-sqlite | ✅ | ❌ | ✅ | ✅ | ❌ |

### Macros

| Macro | Status |
| ------------ | ------ |
| `sqlc.arg` | ✅ |
| `sqlc.embed` | ❌ |
| `sqlc.narg` | ✅ |
| `sqlc.slice` | ✅ |

### Array and `sqlc.slice` parameters

Elements of array parameters (PostgreSQL arrays and `sqlc.slice`) can be passed either as the owned type (`rs_type`) or as a reference to the borrowed type (`rs_slice`, or `rs_type` if it is not set). See [`overrides`](#overrides) for these options.

| Column type | Accepted arguments |
| ----------- | ------------------------- |
| `text[]` | `&[String]`, `&[&str]` |
| `bigint[]` | `&[i64]`, `&[&i64]` |

```rust
let names: Vec<String> = vec!["Alice".into(), "Bob".into()];
let query = ListAuthorsByNames::builder().names(&names).build();
let query = ListAuthorsByNames::builder().names(&["Alice", "Bob"]).build();
```

The query struct is generic over the element type, e.g. `ListAuthorsByNames<'a, __Names = String>`, and the generated `SliceElem` trait restricts it to the types above.
Since the element type is inferred from the argument, an empty slice literal or `None` needs a type annotation.

```rust
let query = ListAuthorsByIDs::builder().ids::<i64>(&[]).build();
let query = CreateVenue::builder()
    // ...
    .tags::<String>(None)
    .build();
```

## Options

### `db_crate`

The crate used in the generated code. Default is `tokio-postgres`. Available values are below.

- `postgres`
- `tokio-postgres`
- `deadpool-postgres`
- `sqlx-postgres`
- `sqlx-mysql`
- `sqlx-sqlite`
- `rusqlite`

### `overrides`

Customize Rust type mapping per column or database type. Each entry **must include exactly one** of the following: `column` or `db_type`.

- `column`: Override a specific table column (e.g. `users.metadata`)
- `db_type`: Override all columns of a given database type (e.g. `pg_catalog.varchar`)

When both are specified, it will result in an error. Furthermore, entries with a `column` key are always prioritized over `db_type` overrides.

The following is an example configuration:

```yaml
sql:
  - schema: examples/e-commerce/schema.sql
    queries: examples/e-commerce/queries.sql
    engine: postgresql
    codegen:
      - plugin: sqlc-gen-rust
        out: examples/e-commerce/src
        options:
          output: sqlx_query.rs
          db_crate: sqlx-postgres
          overrides:
            - db_type: pg_catalog.varchar # Database type to override
              rs_type: std::borrow::Cow<'static,str>  # Rust type to use in generated code
              rs_slice: str # Optional. If set, the argument of the generated code uses `&str` instead of `&std::borrow::Cow<'static,str>`
              copy_cheap: false # Optional. If true, the argument of the generated code uses `std::borrow::Cow<'static,str>` instead of `&std::borrow::Cow<'static,str>`.
            - column: .users.created_at # A column name to override. This will be searched for in the `.{TableName}.{ColumnName}` path. For details about matching columns see `row_attributes` / `column_attributes` below
              rs_type: serde_json::Value
```

### `row_attributes` / `column_attributes` / `enum_attributes`

Inserts an arbitrary sequence of tokens immediately **before** the generated item that matches the path.
Common usage includes adding Rust attributes (e.g. `#[derive(...)]`, `#[serde(...)]`, etc.).

The value accepts either a string or an array of strings. When using an array, items are concatenated with `\n`.

#### Match Rules

Keys are treated as path segments separated by `.` and searched in the following order:

1. Full match
1. Suffix match (e.g., `.authors.id` -> `.id`)
1. Fallback `.`

#### `row_attributes`

`row_attributes` are searched with `.{QueryName}` (e.g., `.GetAuthor`), then fallback to `.`.
Note that `row_attributes` effectively has only these two levels: `.{QueryName}` and `.`.

#### `column_attributes`

`column_attributes` are searched in two steps, and **Query-specific rules always win**:

1. Query scope: search with `.{QueryName}.{FieldName}`
1. Table scope (only if step 1 has no match): search with `.{TableName}.{ColumnName}`

Both steps use the same PathMap rules (full match -> suffix match -> `.`).

> `{FieldName}` is the **generated Rust field name** (snake_case), not necessarily the original SQL column name.
> For queries with duplicate column names (e.g. joins), generated fields may become `users_id`, `posts_id`, or even `id_1`, `id_2`.
> Check the generated `*Row` struct field names and use them in the key.

Examples

```yaml
sql:
    codegen:
      - plugin: sqlc-gen-rust
        out: examples/authors/tokio-postgres/src
        options:
          output: queries.rs
          db_crate: tokio-postgres
          row_attributes:
            .: "#[doc=\"apply to all row\"]"
            .GetAuthor: "#[doc=\"apply to only GetAuthorRow\"]"
          column_attributes:
            .: "#[doc=\"apply to all column\"]"
            .name: "#[doc=\"apply to all name column\"]"
            .author.id: "#[doc=\"apply to author table's id column\"]"
            .GetAuthor.id: "#[doc=\"apply to GetAuthor's id column\"]"
```

#### `enum_attributes`

Use the SQL enum name as the key (e.g., `.order_status` for `CREATE TYPE order_status AS ENUM`).
The generator uses the attributes at `.` when there is no enum-specific match.
To migrate from `enum_derives`, put the previous derive paths inside a `#[derive(...)]` attribute at `.`.

```yaml
sql:
  - codegen:
      - plugin: sqlc-gen-rust
        out: examples/e-commerce/src
        options:
          enum_attributes:
            .: "#[derive(serde::Serialize, serde::Deserialize)]"
            .order_status:
              - "#[derive(serde::Serialize, serde::Deserialize)]"
              - '#[serde(rename_all = "snake_case")]'
```

### `output`

Generated code destination. Default is `queries.rs`.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](./LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](./LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
