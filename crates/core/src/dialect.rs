//! Différences d'écriture entre les moteurs SQL.

use crate::{Cell, Engine, Kind};

const RESERVED: &str = " all analyse analyze and any array as asc authorization between by case cast check collate column constraint create cross current current_date current_time current_timestamp current_user database default delete desc describe distinct drop else end except exec execute exists explain false fetch file for foreign from full function grant group groups having identity if in index inner insert intersect interval into is join key keys kill leading left like limit lines lock match merge natural not null offset on open option or order outer over partition percent plan primary print proc procedure range rank read references rename replace return revoke right row row_number rows save schema select session_user set show similar some system table tables then to top trailing trigger true truncate union unique update usage use user using values view when where while window with ";

impl Engine {
    /// Entoure toujours l'identifiant de délimiteurs.
    pub fn quote(self, id: &str) -> String {
        match self {
            Engine::Postgres => format!("\"{}\"", id.replace('"', "\"\"")),
            Engine::MySql => format!("`{}`", id.replace('`', "``")),
            Engine::SqlServer => format!("[{}]", id.replace(']', "]]")),
            Engine::Mongo => id.to_string(),
        }
    }

    /// N'ajoute des délimiteurs que si le nom l'exige : le SQL montré reste lisible.
    pub fn ident(self, id: &str) -> String {
        let plain = !id.is_empty()
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !id.starts_with(|c: char| c.is_ascii_digit())
            && (self != Engine::Postgres || !id.chars().any(|c| c.is_ascii_uppercase()))
            && !(self == Engine::SqlServer && id.eq_ignore_ascii_case("public"))
            && !RESERVED.contains(&format!(" {} ", id.to_ascii_lowercase()));
        if plain {
            id.to_string()
        } else {
            self.quote(id)
        }
    }

    pub fn table(self, schema: &str, name: &str) -> String {
        if schema.is_empty() || !self.has_schemas() {
            self.ident(name)
        } else {
            format!("{}.{}", self.ident(schema), self.ident(name))
        }
    }

    /// Nom complet, base comprise pour MySQL.
    pub fn full(self, t: &crate::TableRef) -> String {
        match self {
            Engine::MySql if !t.db.is_empty() => format!("{}.{}", self.ident(&t.db), self.ident(&t.name)),
            Engine::Mongo => t.name.clone(),
            _ => self.table(&t.schema, &t.name),
        }
    }

    pub fn string(self, s: &str) -> String {
        match self {
            Engine::MySql => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''")),
            Engine::SqlServer => format!("{}'{}'", if s.is_ascii() { "" } else { "N" }, s.replace('\'', "''")),
            _ => format!("'{}'", s.replace('\'', "''")),
        }
    }

    /// Valeur écrite dans un script (export SQL, aperçu). L'exécution, elle, passe par des paramètres.
    pub fn literal(self, c: &Cell, kind: Kind) -> String {
        match c {
            Cell::Null => "NULL".into(),
            Cell::Bool(b) => match self {
                Engine::SqlServer => (*b as u8).to_string(),
                _ => if *b { "TRUE" } else { "FALSE" }.into(),
            },
            Cell::Int(i) => i.to_string(),
            Cell::Float(f) if f.is_finite() => crate::value::fmt_float(*f),
            Cell::Float(f) => self.string(&f.to_string()),
            Cell::Text(s) if kind.numeric() && s.parse::<f64>().is_ok_and(|f| f.is_finite()) => s.clone(),
            Cell::Text(_) if kind == Kind::Bool && self == Engine::Postgres => if c.bool() { "TRUE" } else { "FALSE" }.into(),
            Cell::Text(s) if kind == Kind::Bit && self == Engine::Postgres => format!("B{}", self.string(s)),
            Cell::Text(s) => self.string(s),
            Cell::Bytes(b) => match self {
                Engine::Postgres => format!("'\\x{}'", hex::encode(b)),
                _ if b.is_empty() && self == Engine::MySql => "''".into(),
                _ => format!("0x{}", hex::encode_upper(b)),
            },
            Cell::Json(v) => v.to_string(),
        }
    }

    /// Emplacement du paramètre n° `n`, converti vers le type de la colonne visée.
    pub fn placeholder(self, n: usize, type_name: &str, kind: Kind) -> String {
        let ty = type_name.trim();
        let base = ty.split('(').next().unwrap_or("").trim().to_ascii_lowercase();
        match self {
            Engine::Postgres => {
                // Sans la longueur : une conversion explicite tronquerait en silence.
                if ty.is_empty() || matches!(base.as_str(), "text" | "character varying" | "varchar" | "character" | "char" | "bpchar" | "name") {
                    format!("${n}::text")
                } else if base == "bit" || base == "bit varying" {
                    format!("${n}::text::bit varying")
                } else if kind == Kind::Array && ty.contains('(') {
                    let cut = ty.find('(').unwrap();
                    format!("${n}::text::{}[]", &ty[..cut])
                } else {
                    format!("${n}::text::{ty}")
                }
            }
            Engine::MySql => match kind {
                Kind::Decimal => "CAST(? AS DECIMAL(65,30))".into(),
                Kind::Bit => "CAST(? AS UNSIGNED)".into(),
                _ => "?".into(),
            },
            Engine::SqlServer => match base.as_str() {
                "" | "varchar" | "nvarchar" | "char" | "nchar" | "text" | "ntext" | "sysname" | "varbinary" | "binary" | "image" | "sql_variant" => format!("@P{n}"),
                "datetime" | "smalldatetime" => format!("CONVERT({base}, @P{n}, 121)"),
                _ => format!("CAST(@P{n} AS {ty})"),
            },
            Engine::Mongo => String::new(),
        }
    }

    /// Ajoute une limite et un décalage à un SELECT. `ordered` : la requête a déjà un ORDER BY.
    pub fn paginate(self, sql: &str, limit: u64, offset: u64, ordered: bool) -> String {
        match self {
            Engine::SqlServer => {
                let order = if ordered { "" } else { " ORDER BY (SELECT NULL)" };
                format!("{sql}{order} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
            }
            _ if offset == 0 => format!("{sql} LIMIT {limit}"),
            _ => format!("{sql} LIMIT {limit} OFFSET {offset}"),
        }
    }

    /// Types proposés par le concepteur de tables.
    pub fn types(self) -> &'static [&'static str] {
        match self {
            Engine::Postgres => &["integer", "bigint", "smallint", "numeric(12,2)", "real", "double precision", "boolean", "text", "varchar(255)", "char(10)", "date", "time", "timestamp", "timestamptz", "interval", "uuid", "json", "jsonb", "bytea", "inet", "xml", "text[]", "integer[]"],
            Engine::MySql => &["int", "bigint", "smallint", "tinyint", "tinyint(1)", "decimal(12,2)", "float", "double", "varchar(255)", "char(10)", "text", "mediumtext", "longtext", "date", "time", "datetime", "timestamp", "year", "json", "enum('a','b')", "bit(1)", "blob", "longblob", "binary(16)", "varbinary(255)"],
            Engine::SqlServer => &["int", "bigint", "smallint", "tinyint", "bit", "decimal(12,2)", "money", "real", "float", "nvarchar(255)", "nvarchar(max)", "varchar(255)", "nchar(10)", "date", "time", "datetime2", "datetimeoffset", "datetime", "uniqueidentifier", "xml", "varbinary(max)", "varbinary(255)"],
            Engine::Mongo => &["string", "int", "long", "double", "decimal", "bool", "date", "objectId", "object", "array", "binData"],
        }
    }

    /// Nature d'un type d'après son nom.
    pub fn kind_of(self, type_name: &str) -> Kind {
        let t = type_name.to_ascii_lowercase();
        let t = t.trim();
        if t.ends_with("[]") || t.starts_with('_') {
            return Kind::Array;
        }
        if self == Engine::MySql && (t.starts_with("tinyint(1)") || t == "boolean") {
            return Kind::Bool;
        }
        if self == Engine::SqlServer && t == "bit" {
            return Kind::Bool;
        }
        let base = t.split(['(', ' ']).next().unwrap_or("");
        match base {
            "int" | "integer" | "bigint" | "smallint" | "tinyint" | "mediumint" | "int2" | "int4" | "int8" | "serial" | "bigserial" | "smallserial" | "oid" | "year" | "long" => Kind::Int,
            "real" | "float" | "float4" | "float8" | "double" => Kind::Float,
            "numeric" | "decimal" | "money" | "smallmoney" => Kind::Decimal,
            "bool" | "boolean" => Kind::Bool,
            "date" => Kind::Date,
            "time" | "timetz" => Kind::Time,
            "datetime" | "datetime2" | "smalldatetime" | "datetimeoffset" | "timestamptz" => Kind::DateTime,
            "timestamp" if self == Engine::SqlServer => Kind::Binary,
            "timestamp" => Kind::DateTime,
            "json" | "jsonb" => Kind::Json,
            "xml" => Kind::Xml,
            "bytea" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "binary" | "varbinary" | "image" | "rowversion" => Kind::Binary,
            "uuid" | "uniqueidentifier" => Kind::Uuid,
            "enum" | "set" => Kind::Enum,
            "bit" => Kind::Bit,
            "text" | "varchar" | "char" | "character" | "bpchar" | "nvarchar" | "nchar" | "ntext" | "name" | "sysname" | "tinytext" | "mediumtext" | "longtext" | "citext" | "string" => Kind::Text,
            "array" => Kind::Array,
            "objectid" => Kind::ObjectId,
            "object" => Kind::Document,
            _ => Kind::Other,
        }
    }

    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Engine::Mongo => &["db", "find", "findOne", "aggregate", "insertOne", "insertMany", "updateOne", "updateMany", "replaceOne", "deleteOne", "deleteMany", "countDocuments", "estimatedDocumentCount", "distinct", "createIndex", "dropIndex", "getIndexes", "drop", "sort", "limit", "skip", "projection", "runCommand", "adminCommand", "ObjectId", "ISODate", "NumberLong", "NumberDecimal", "UUID", "$match", "$group", "$project", "$sort", "$limit", "$skip", "$unwind", "$lookup", "$addFields", "$set", "$unset", "$count", "$facet", "$bucket", "$sum", "$avg", "$min", "$max", "$first", "$last", "$push", "$addToSet", "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$not", "$exists", "$regex", "$type", "$expr", "$elemMatch", "$dateToString", "$cond", "$ifNull", "$concat"],
            Engine::Postgres => &["SELECT", "FROM", "WHERE", "JOIN", "INNER JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN", "LATERAL", "ON", "USING", "GROUP BY", "ORDER BY", "HAVING", "LIMIT", "OFFSET", "FETCH FIRST", "DISTINCT", "DISTINCT ON", "AS", "AND", "OR", "NOT", "NULL", "IS NULL", "IS NOT NULL", "IN", "EXISTS", "BETWEEN", "LIKE", "ILIKE", "SIMILAR TO", "CASE", "WHEN", "THEN", "ELSE", "END", "UNION", "UNION ALL", "INTERSECT", "EXCEPT", "WITH", "RECURSIVE", "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE FROM", "RETURNING", "ON CONFLICT", "DO NOTHING", "DO UPDATE", "MERGE INTO", "CREATE TABLE", "ALTER TABLE", "DROP TABLE", "CREATE INDEX", "CREATE VIEW", "CREATE MATERIALIZED VIEW", "CREATE FUNCTION", "TRUNCATE", "BEGIN", "COMMIT", "ROLLBACK", "EXPLAIN", "ANALYZE", "VACUUM", "GRANT", "REVOKE", "ASC", "DESC", "NULLS FIRST", "NULLS LAST", "TRUE", "FALSE", "OVER", "PARTITION BY", "INTERVAL", "CAST", "FILTER", "PRIMARY KEY", "FOREIGN KEY", "REFERENCES", "DEFAULT", "CHECK", "UNIQUE"],
            Engine::MySql => &["SELECT", "FROM", "WHERE", "JOIN", "INNER JOIN", "LEFT JOIN", "RIGHT JOIN", "CROSS JOIN", "ON", "USING", "GROUP BY", "ORDER BY", "HAVING", "LIMIT", "OFFSET", "DISTINCT", "AS", "AND", "OR", "NOT", "NULL", "IS NULL", "IS NOT NULL", "IN", "EXISTS", "BETWEEN", "LIKE", "REGEXP", "CASE", "WHEN", "THEN", "ELSE", "END", "UNION", "UNION ALL", "WITH", "RECURSIVE", "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE FROM", "ON DUPLICATE KEY UPDATE", "REPLACE INTO", "CREATE TABLE", "ALTER TABLE", "DROP TABLE", "CREATE INDEX", "CREATE VIEW", "CREATE PROCEDURE", "CREATE FUNCTION", "TRUNCATE TABLE", "START TRANSACTION", "COMMIT", "ROLLBACK", "EXPLAIN", "SHOW TABLES", "SHOW CREATE TABLE", "DESCRIBE", "CALL", "ASC", "DESC", "TRUE", "FALSE", "OVER", "PARTITION BY", "INTERVAL", "CAST", "PRIMARY KEY", "FOREIGN KEY", "REFERENCES", "DEFAULT", "AUTO_INCREMENT", "UNIQUE", "DELIMITER"],
            Engine::SqlServer => &["SELECT", "TOP", "FROM", "WHERE", "JOIN", "INNER JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN", "CROSS APPLY", "OUTER APPLY", "ON", "GROUP BY", "ORDER BY", "HAVING", "OFFSET", "FETCH NEXT", "ROWS ONLY", "DISTINCT", "AS", "AND", "OR", "NOT", "NULL", "IS NULL", "IS NOT NULL", "IN", "EXISTS", "BETWEEN", "LIKE", "CASE", "WHEN", "THEN", "ELSE", "END", "UNION", "UNION ALL", "INTERSECT", "EXCEPT", "WITH", "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE FROM", "OUTPUT", "MERGE INTO", "CREATE TABLE", "ALTER TABLE", "DROP TABLE", "CREATE INDEX", "CREATE VIEW", "CREATE PROCEDURE", "CREATE FUNCTION", "CREATE OR ALTER", "TRUNCATE TABLE", "BEGIN TRANSACTION", "COMMIT", "ROLLBACK", "DECLARE", "EXEC", "PRINT", "GO", "USE", "TRY", "CATCH", "THROW", "ASC", "DESC", "OVER", "PARTITION BY", "CAST", "CONVERT", "PRIMARY KEY", "FOREIGN KEY", "REFERENCES", "DEFAULT", "IDENTITY", "UNIQUE", "NOLOCK"],
        }
    }

    pub fn functions(self) -> &'static [&'static str] {
        match self {
            Engine::Postgres => &["count", "sum", "avg", "min", "max", "coalesce", "nullif", "now", "current_date", "date_trunc", "date_part", "extract", "age", "to_char", "to_date", "to_timestamp", "to_number", "lower", "upper", "initcap", "length", "substring", "trim", "ltrim", "rtrim", "replace", "split_part", "concat", "concat_ws", "position", "left", "right", "lpad", "rpad", "regexp_replace", "regexp_matches", "round", "ceil", "floor", "abs", "mod", "power", "random", "greatest", "least", "string_agg", "array_agg", "json_agg", "jsonb_agg", "json_build_object", "jsonb_build_object", "jsonb_set", "unnest", "generate_series", "row_number", "rank", "dense_rank", "lag", "lead", "first_value", "last_value", "ntile", "gen_random_uuid", "md5"],
            Engine::MySql => &["count", "sum", "avg", "min", "max", "coalesce", "ifnull", "nullif", "if", "now", "curdate", "curtime", "date_format", "str_to_date", "date_add", "date_sub", "datediff", "timestampdiff", "year", "month", "day", "hour", "lower", "upper", "length", "char_length", "substring", "trim", "replace", "concat", "concat_ws", "group_concat", "locate", "left", "right", "lpad", "rpad", "round", "ceil", "floor", "abs", "mod", "power", "rand", "greatest", "least", "json_extract", "json_object", "json_arrayagg", "json_unquote", "row_number", "rank", "dense_rank", "lag", "lead", "uuid", "md5", "last_insert_id"],
            Engine::SqlServer => &["count", "sum", "avg", "min", "max", "coalesce", "isnull", "nullif", "iif", "getdate", "sysdatetime", "dateadd", "datediff", "datepart", "datename", "year", "month", "day", "eomonth", "format", "convert", "cast", "try_cast", "try_convert", "lower", "upper", "len", "substring", "trim", "ltrim", "rtrim", "replace", "concat", "concat_ws", "string_agg", "string_split", "charindex", "left", "right", "round", "ceiling", "floor", "abs", "power", "rand", "newid", "row_number", "rank", "dense_rank", "lag", "lead", "json_value", "json_query", "openjson", "object_id", "scope_identity"],
            Engine::Mongo => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn litteraux() {
        assert_eq!(Engine::MySql.string("a'\\b"), "'a''\\\\b'");
        assert_eq!(Engine::SqlServer.string("é"), "N'é'");
        assert_eq!(Engine::Postgres.ident("Nom"), "\"Nom\"");
        assert_eq!(Engine::SqlServer.ident("a]b"), "[a]]b]");
        assert_eq!(Engine::Postgres.literal(&Cell::text("f"), Kind::Bool), "FALSE");
        assert_eq!(Engine::Postgres.placeholder(2, "varchar(3)", Kind::Text), "$2::text");
        assert_eq!(Engine::SqlServer.paginate("SELECT 1", 10, 0, false), "SELECT 1 ORDER BY (SELECT NULL) OFFSET 0 ROWS FETCH NEXT 10 ROWS ONLY");
    }
}
