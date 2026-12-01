#[allow(warnings)]
mod queries;

#[cfg(test)]
mod tests {
    use super::queries::CreateItem;

    #[test]
    fn insert_and_read_keyword_columns() -> rusqlite::Result<()> {
        let conn = rusqlite::Connection::open_in_memory()?;
        conn.execute_batch(include_str!("../schema.sql"))?;

        let row = CreateItem::builder()
            .r#type("widget")
            .r#gen(2)
            .self_("owner")
            .column_("note")
            .build()
            .query_one(&conn)?;

        assert_eq!(row.r#type, "widget");
        assert_eq!(row.r#gen, 2);
        assert_eq!(row.self_, "owner");
        assert_eq!(row.column_, "note");
        Ok(())
    }
}
