//! Fonctions et opérateurs intégrés de chaque moteur, avec leur signature (REQ-02).
//! Une ligne par fonction dans `functions/*.txt` ; « — PG 17 » signale une version minimale.

use crate::Engine;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Func {
    pub name: &'static str,
    /// `lpad(str, len, padstr)`
    pub signature: &'static str,
    /// Très employée : proposée avant les autres.
    pub common: bool,
}

/// Tous moteurs confondus ; un nom absent d'un moteur n'y est pas proposé.
const COMMON: &[&str] = &[
    "count", "sum", "avg", "min", "max", "coalesce", "nullif", "ifnull", "isnull", "if", "iif", "now", "getdate", "current_date", "current_timestamp", "curdate", "date_trunc", "date_part", "date_format", "date_add", "dateadd", "datediff", "datepart", "extract", "to_char", "to_date", "str_to_date", "format", "cast", "convert", "try_cast", "lower", "upper", "length", "len",
    "char_length", "substring", "trim", "replace", "concat", "concat_ws", "split_part", "left", "right", "round", "ceil", "ceiling", "floor", "abs", "year", "month", "day", "greatest", "least", "string_agg", "array_agg", "group_concat", "json_agg", "jsonb_agg", "json_extract", "json_value", "row_number", "rank", "dense_rank", "lag", "lead", "generate_series", "unnest",
    "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$not", "$exists", "$regex", "$expr", "$elemMatch", "$set", "$unset", "$inc", "$push", "$pull", "$addToSet", "$match", "$project", "$group", "$sort", "$limit", "$skip", "$unwind", "$lookup", "$addFields", "$count", "$facet", "$sum", "$avg", "$min", "$max", "$first", "$last", "$cond", "$ifNull",
    "$concat", "$dateToString", "$dateTrunc", "$multiply", "$divide", "$add", "$round", "$size", "$filter", "$map",
];

impl Func {
    /// Texte à insérer : la parenthèse reste ouverte s'il y a des arguments à donner.
    pub fn insert(&self) -> String {
        let args = &self.signature[self.name.len()..];
        if args.starts_with("()") {
            format!("{}()", self.name)
        } else if args.starts_with('(') {
            format!("{}(", self.name)
        } else {
            self.name.into()
        }
    }
}

fn func(name: &'static str, signature: &'static str) -> Func {
    Func { name, signature, common: COMMON.contains(&name) }
}

fn read(s: &'static str) -> Vec<Func> {
    s.lines().filter(|l| !l.is_empty()).map(|l| func(&l[..l.find(['(', ' ']).unwrap_or(l.len())], l)).collect()
}

/// Fonctions SQL du moteur, par ordre alphabétique ; vide pour MongoDB, qui a des opérateurs.
pub fn builtin(e: Engine) -> &'static [Func] {
    static ALL: [OnceLock<Vec<Func>>; 3] = [const { OnceLock::new() }; 3];
    match e {
        Engine::Postgres => ALL[0].get_or_init(|| read(include_str!("functions/postgres.txt"))),
        Engine::MySql => ALL[1].get_or_init(|| read(include_str!("functions/mysql.txt"))),
        Engine::SqlServer => ALL[2].get_or_init(|| read(include_str!("functions/sqlserver.txt"))),
        Engine::Mongo => &[],
    }
}

pub fn find(e: Engine, name: &str) -> Option<&'static Func> {
    builtin(e).iter().find(|f| f.name.eq_ignore_ascii_case(name))
}

/// Fonctions qui rendent des lignes : elles ont leur place après FROM.
pub fn is_table(e: Engine, name: &str) -> bool {
    match e {
        Engine::Postgres => {
            matches!(name, "generate_series" | "generate_subscripts" | "unnest" | "string_to_table" | "regexp_matches" | "regexp_split_to_table" | "json_table" | "xmltable" | "aclexplode" | "ts_stat" | "ts_parse" | "ts_debug" | "ts_token_type" | "jsonb_path_query")
                || name.starts_with("json") && ["_each", "_each_text", "_array_elements", "_array_elements_text", "_object_keys", "_to_record", "_to_recordset", "_populate_record", "_populate_recordset"].iter().any(|s| name.ends_with(s))
                || name.starts_with("pg_ls_")
                || matches!(name, "pg_get_keywords" | "pg_partition_tree" | "pg_partition_ancestors")
        }
        Engine::MySql => name == "json_table",
        Engine::SqlServer => matches!(name, "containstable" | "freetexttable" | "generate_series" | "opendatasource" | "openjson" | "openquery" | "openrowset" | "openxml" | "string_split"),
        Engine::Mongo => false,
    }
}

/// Où se trouve le curseur dans une commande MongoDB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ops {
    /// Filtre d'un `find` ou d'un `$match`.
    Query = 0,
    /// Second argument d'un `update`.
    Update = 1,
    /// Nom d'une étape de pipeline.
    Stage = 2,
    /// Valeur calculée ou cumul dans une étape.
    Expression = 3,
}

pub const OPS: [Ops; 4] = [Ops::Query, Ops::Update, Ops::Stage, Ops::Expression];

/// Opérateurs MongoDB d'une famille.
pub fn operators(k: Ops) -> &'static [Func] {
    static ALL: OnceLock<[Vec<Func>; 4]> = OnceLock::new();
    &ALL.get_or_init(|| {
        // Ligne par ligne : sous Windows, Git écrit le fichier avec des fins de ligne CRLF.
        let src = include_str!("functions/mongodb.txt");
        ["[query]", "[update]", "[stage]", "[expression]"].map(|h| src.lines().skip_while(|l| *l != h).skip(1).take_while(|l| !l.starts_with('[')).filter_map(|l| l.split_once(' ')).map(|(n, s)| func(n, s)).collect())
    })[k as usize]
}

/// Méthodes d'une collection reconnues par RustQuery : nom, texte inséré, forme complète.
pub const MONGO_METHODS: &[(&str, &str, &str)] = &[
    ("find", "find({  })", "find(filtre, projection)"),
    ("findOne", "findOne({  })", "findOne(filtre, projection)"),
    ("aggregate", "aggregate([\n  { $match: {  } }\n])", "aggregate([étapes], options)"),
    ("countDocuments", "countDocuments({  })", "countDocuments(filtre)"),
    ("estimatedDocumentCount", "estimatedDocumentCount()", "estimatedDocumentCount()"),
    ("count", "count({  })", "count(filtre)"),
    ("distinct", "distinct(\"\")", "distinct(\"champ\", filtre)"),
    ("insertOne", "insertOne({  })", "insertOne(document)"),
    ("insertMany", "insertMany([{  }])", "insertMany([documents])"),
    ("updateOne", "updateOne({  }, { $set: { } })", "updateOne(filtre, modification, options)"),
    ("updateMany", "updateMany({  }, { $set: { } })", "updateMany(filtre, modification, options)"),
    ("replaceOne", "replaceOne({  }, { })", "replaceOne(filtre, document, options)"),
    ("deleteOne", "deleteOne({  })", "deleteOne(filtre)"),
    ("deleteMany", "deleteMany({  })", "deleteMany(filtre)"),
    ("createIndex", "createIndex({ : 1 })", "createIndex({ champ: 1 }, options)"),
    ("getIndexes", "getIndexes()", "getIndexes()"),
    ("dropIndex", "dropIndex(\"\")", "dropIndex(\"nom\")"),
    ("dropIndexes", "dropIndexes()", "dropIndexes()"),
    ("drop", "drop()", "drop()"),
    ("renameCollection", "renameCollection(\"\")", "renameCollection(\"base.nouveau\")"),
    ("stats", "stats()", "stats()"),
    ("validate", "validate()", "validate()"),
    ("explain", "explain()", "explain().find(filtre)"),
];

/// Suites possibles après `find(…)`.
pub const MONGO_CURSOR: &[(&str, &str, &str)] = &[
    ("sort", "sort({ ", "sort({ champ: 1 })"),
    ("limit", "limit(", "limit(n)"),
    ("skip", "skip(", "skip(n)"),
    ("projection", "projection({ ", "projection({ champ: 1 })"),
    ("count", "count()", "count()"),
    ("size", "size()", "size()"),
    ("explain", "explain()", "explain()"),
    ("toArray", "toArray()", "toArray()"),
    ("pretty", "pretty()", "pretty()"),
    ("hint", "hint(", "hint({ champ: 1 })"),
    ("collation", "collation({ locale: ", "collation({ locale: \"fr\" })"),
    ("maxTimeMS", "maxTimeMS(", "maxTimeMS(ms)"),
    ("batchSize", "batchSize(", "batchSize(n)"),
    ("allowDiskUse", "allowDiskUse()", "allowDiskUse()"),
];

/// Méthodes de la base, après `db.`.
pub const MONGO_DB: &[(&str, &str, &str)] = &[
    ("getCollection", "getCollection(\"", "getCollection(\"nom\")"),
    ("getCollectionNames", "getCollectionNames()", "getCollectionNames()"),
    ("getSiblingDB", "getSiblingDB(\"", "getSiblingDB(\"base\")"),
    ("createCollection", "createCollection(\"", "createCollection(\"nom\", options)"),
    ("createView", "createView(\"", "createView(\"nom\", \"source\", [étapes])"),
    ("aggregate", "aggregate([{ ", "aggregate([étapes])"),
    ("runCommand", "runCommand({ ", "runCommand({ commande: 1 })"),
    ("adminCommand", "adminCommand({ ", "adminCommand({ commande: 1 })"),
    ("stats", "stats()", "stats()"),
    ("version", "version()", "version()"),
    ("serverStatus", "serverStatus()", "serverStatus()"),
    ("currentOp", "currentOp()", "currentOp()"),
    ("dropDatabase", "dropDatabase()", "dropDatabase()"),
];

/// Valeurs typées.
pub const MONGO_VALUES: &[(&str, &str, &str)] = &[
    ("ObjectId", "ObjectId(\"", "ObjectId(\"24 chiffres hexadécimaux\")"),
    ("ISODate", "ISODate(\"", "ISODate(\"2025-01-31T00:00:00Z\")"),
    ("NumberInt", "NumberInt(", "NumberInt(n)"),
    ("NumberLong", "NumberLong(", "NumberLong(n)"),
    ("NumberDecimal", "NumberDecimal(\"", "NumberDecimal(\"1.50\")"),
    ("Double", "Double(", "Double(n)"),
    ("UUID", "UUID(\"", "UUID(\"…\")"),
    ("BinData", "BinData(0, \"", "BinData(type, \"base64\")"),
    ("Timestamp", "Timestamp(", "Timestamp(secondes, incrément)"),
    ("RegExp", "RegExp(\"", "RegExp(\"motif\", \"i\")"),
    ("MinKey", "MinKey", "MinKey"),
    ("MaxKey", "MaxKey", "MaxKey"),
    ("true", "true", ""),
    ("false", "false", ""),
    ("null", "null", ""),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listes() {
        for (e, n) in [(Engine::Postgres, 500), (Engine::MySql, 300), (Engine::SqlServer, 200)] {
            let v = builtin(e);
            assert!(v.len() > n, "{e:?} : {}", v.len());
            assert!(v.iter().all(|f| !f.name.is_empty() && f.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')));
            assert!(v.windows(2).all(|w| w[0].name != w[1].name), "{e:?}");
        }
        assert_eq!(find(Engine::Postgres, "NOW").unwrap().insert(), "now()");
        assert_eq!(find(Engine::Postgres, "current_date").unwrap().insert(), "current_date");
        assert_eq!(find(Engine::MySql, "lpad").unwrap().insert(), "lpad(");
        assert!(OPS.iter().all(|k| operators(*k).len() > 15 && operators(*k).iter().all(|f| f.name.starts_with('$') && f.signature.starts_with('{'))));
    }
}
