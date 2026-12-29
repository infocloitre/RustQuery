//! Garde-fous avant exécution : lecture seule (SEC-03) et confirmations (SEC-02).
//! L'analyse est volontairement prudente : dans le doute, c'est une écriture.

use crate::lexer::{significant, Tok, Token};
use crate::mongo_lang::{self, Op};
use crate::{tr, Engine};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DangerKind {
    DeleteAll,
    UpdateAll,
    Drop,
    Truncate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Danger {
    pub kind: DangerKind,
    pub object: String,
}

impl Danger {
    pub fn message(&self) -> String {
        let o = &self.object;
        match self.kind {
            DangerKind::DeleteAll => format!("{} {o}", tr("DELETE sans WHERE : toutes les lignes seront supprimées dans", "DELETE without WHERE: every row will be deleted in")),
            DangerKind::UpdateAll => format!("{} {o}", tr("UPDATE sans WHERE : toutes les lignes seront modifiées dans", "UPDATE without WHERE: every row will be changed in")),
            DangerKind::Drop => format!("{} {o}", tr("DROP : suppression définitive de", "DROP: permanent removal of")),
            DangerKind::Truncate => format!("{} {o}", tr("TRUNCATE : la table sera vidée :", "TRUNCATE: the table will be emptied:")),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Class {
    pub write: bool,
    pub dangers: Vec<Danger>,
}

const WRITES: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "TRUNCATE", "DROP", "CREATE", "ALTER", "GRANT", "REVOKE", "DENY", "RENAME", "CALL", "EXEC", "EXECUTE", "DO", "COPY", "LOAD", "IMPORT", "VACUUM", "REINDEX", "CLUSTER", "REFRESH", "COMMENT", "SECURITY", "REASSIGN", "OPTIMIZE", "REPAIR", "FLUSH", "RESET", "PURGE",
    "INSTALL", "UNINSTALL", "KILL", "SHUTDOWN", "BACKUP", "RESTORE", "BULK", "DBCC", "WRITETEXT", "UPDATETEXT", "RECONFIGURE", "HANDLER", "NOTIFY", "LISTEN",
];

/// Procédures système de SQL Server qui ne font que lire.
const SP_READS: &[&str] = &["sp_help", "sp_helptext", "sp_helpindex", "sp_helpdb", "sp_columns", "sp_tables", "sp_who", "sp_who2", "sp_spaceused", "sp_depends", "sp_describe_first_result_set", "sp_pkeys", "sp_fkeys", "sp_statistics"];

fn object_name(src: &str, t: &[Token], mut k: usize) -> String {
    const SKIP: &[&str] = &["FROM", "TABLE", "IF", "EXISTS", "ONLY", "TOP", "LOW_PRIORITY", "QUICK", "IGNORE", "TEMPORARY", "CONCURRENTLY", "PERCENT"];
    while k < t.len() && (SKIP.iter().any(|w| t[k].is(src, w)) || t[k].kind == Tok::Num || matches!(t[k].text(src), "(" | ")")) {
        k += 1;
    }
    let mut parts = vec![];
    while k < t.len() {
        let Some(id) = t[k].ident(src) else { break };
        parts.push(id);
        if t.get(k + 1).is_some_and(|x| x.text(src) == ".") {
            k += 2;
        } else {
            break;
        }
    }
    parts.pop().unwrap_or_default()
}

pub fn classify(src: &str, engine: Engine) -> Class {
    if engine == Engine::Mongo {
        return classify_mongo(src);
    }
    let t = significant(src, engine);
    let mut c = Class::default();
    let mut k = 0;
    while k < t.len() {
        let x = t[k];
        if x.kind != Tok::Word {
            k += 1;
            continue;
        }
        let w = x.text(src).to_ascii_uppercase();
        let prev = k.checked_sub(1).map(|p| t[p].text(src).to_ascii_uppercase()).unwrap_or_default();
        let next = t.get(k + 1).map(|n| n.text(src).to_ascii_uppercase()).unwrap_or_default();
        // Nom qualifié, alias ou fonction : ce n'est pas un ordre.
        let name = prev == "." || next == "." || prev == "AS" || (matches!(w.as_str(), "REPLACE" | "INSERT" | "TRUNCATE" | "LOAD") && next == "(");
        let clause = matches!(prev.as_str(), "ON" | "FOR" | "BEFORE" | "AFTER" | "OF" | "KEY" | "INSTEAD" | "NO" | "GRANT" | "REVOKE") || (prev == "," && matches!(w.as_str(), "UPDATE" | "DELETE" | "INSERT"));
        if !name && !clause && WRITES.contains(&w.as_str()) {
            let ordinary = matches!(w.as_str(), "COMMENT" | "SECURITY" | "DO" | "IMPORT" | "LOAD" | "RESET" | "HANDLER" | "CLUSTER" | "BACKUP" | "BULK" | "NOTIFY" | "LISTEN" | "KILL" | "REPAIR" | "FLUSH" | "PURGE" | "INSTALL" | "RENAME" | "REFRESH");
            let starts = k == 0 || matches!(prev.as_str(), ";" | "THEN" | "ELSE" | "BEGIN" | "ANALYZE" | ")");
            let read_proc = matches!(w.as_str(), "EXEC" | "EXECUTE") && SP_READS.contains(&object_name(src, &t, k + 1).to_ascii_lowercase().as_str());
            if (!ordinary || starts) && !read_proc && !(w == "CREATE" && prev == "SHOW") {
                c.write = true;
                match w.as_str() {
                    "CREATE" | "ALTER" => {
                        let mut body = false;
                        // ALTER … DROP COLUMN détruit des données ; le corps d'une routine, lui, ne s'exécute pas.
                        for (j, y) in t.iter().enumerate().skip(k + 1) {
                            if ["PROCEDURE", "PROC", "FUNCTION", "TRIGGER", "EVENT", "VIEW"].iter().any(|r| y.is(src, r)) && j <= k + 6 {
                                body = true;
                                break;
                            }
                            if y.text(src) == ";" {
                                break;
                            }
                            if w == "ALTER" && y.is(src, "DROP") && !["DEFAULT", "NOT", "CONSTRAINT", "IDENTITY", "EXPRESSION"].iter().any(|r| t.get(j + 1).is_some_and(|n| n.is(src, r))) {
                                let col = if t.get(j + 1).is_some_and(|n| n.is(src, "COLUMN")) { j + 2 } else { j + 1 };
                                c.dangers.push(Danger { kind: DangerKind::Drop, object: object_name(src, &t, col) });
                            }
                        }
                        if body && engine != Engine::SqlServer {
                            // Saute au `;` final : split() a déjà isolé l'instruction.
                            return c;
                        }
                        if body {
                            return c;
                        }
                        // Reprend après cette instruction.
                        while k < t.len() && t[k].text(src) != ";" {
                            k += 1;
                        }
                        continue;
                    }
                    "DROP" => {
                        c.dangers.push(Danger { kind: DangerKind::Drop, object: object_name(src, &t, k + 2) });
                        k += 1;
                    }
                    "TRUNCATE" => c.dangers.push(Danger { kind: DangerKind::Truncate, object: object_name(src, &t, k + 1) }),
                    "DELETE" | "UPDATE" => {
                        // WHERE de même niveau, avant la prochaine instruction.
                        let mut depth = 0;
                        let mut found = false;
                        for y in &t[k + 1..] {
                            match y.text(src) {
                                "(" => depth += 1,
                                ")" => {
                                    depth -= 1;
                                    if depth < 0 {
                                        break;
                                    }
                                }
                                ";" => break,
                                _ if depth == 0 && y.is(src, "WHERE") => {
                                    found = true;
                                    break;
                                }
                                _ if depth == 0 && ["DELETE", "UPDATE", "INSERT", "SELECT", "GO"].iter().any(|w| y.is(src, w)) => break,
                                _ => {}
                            }
                        }
                        let merge = matches!(prev.as_str(), "THEN" | "DO"); // MERGE … WHEN MATCHED THEN UPDATE
                        if !found && !merge {
                            c.dangers.push(Danger { kind: if w == "DELETE" { DangerKind::DeleteAll } else { DangerKind::UpdateAll }, object: object_name(src, &t, k + 1) });
                        }
                    }
                    _ => {}
                }
            }
        }
        // SELECT … INTO table, INTO OUTFILE ; levée de la lecture seule.
        if w == "INTO" && !matches!(prev.as_str(), "INSERT" | "MERGE" | "REPLACE" | "IGNORE") && !next.starts_with('@') {
            c.write = true;
        }
        if w == "WRITE" && matches!(prev.as_str(), "READ" | ",") {
            c.write = true;
        }
        if matches!(w.as_str(), "DEFAULT_TRANSACTION_READ_ONLY" | "TRANSACTION_READ_ONLY" | "TX_READ_ONLY" | "SET_CONFIG") {
            c.write = true;
        }
        k += 1;
    }
    c
}

fn classify_mongo(src: &str) -> Class {
    let params = mongo_lang::params(src).into_iter().map(|p| (p, bson::Bson::Null)).collect();
    let Ok(op) = mongo_lang::parse(src, &params) else { return Class { write: true, dangers: vec![] } };
    let mut c = Class { write: mongo_lang::is_write(&op), dangers: vec![] };
    if let Op::Write { cmd } | Op::Command { cmd, .. } = &op {
        let s = |k: &str| cmd.get_str(k).unwrap_or("").to_string();
        let first = cmd.keys().next().map(|k| k.as_str()).unwrap_or("");
        let any_empty = |list: &str| cmd.get_array(list).is_ok_and(|a| a.iter().any(|u| u.as_document().is_some_and(|d| d.get_document("q").is_ok_and(|q| q.is_empty()) && (d.get_bool("multi").unwrap_or(false) || d.get_i32("limit").ok() == Some(0)))));
        match first {
            "drop" => c.dangers.push(Danger { kind: DangerKind::Drop, object: s("drop") }),
            "dropDatabase" => c.dangers.push(Danger { kind: DangerKind::Drop, object: tr("la base entière", "the whole database").into() }),
            "dropIndexes" => c.dangers.push(Danger { kind: DangerKind::Drop, object: format!("{}.{}", s("dropIndexes"), cmd.get("index").map(|b| b.to_string()).unwrap_or_default()) }),
            "delete" if any_empty("deletes") => c.dangers.push(Danger { kind: DangerKind::DeleteAll, object: s("delete") }),
            "update" if any_empty("updates") => c.dangers.push(Danger { kind: DangerKind::UpdateAll, object: s("update") }),
            _ => {}
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    fn c(s: &str, e: Engine) -> Class {
        classify(s, e)
    }
    const PG: Engine = Engine::Postgres;
    #[test]
    fn lectures() {
        for s in ["select * from t", "with a as (select 1) select * from a", "show all", "explain select 1", "select replace(a,'x','y') from t for update", "select t.update, 'drop table x' from t -- delete from t", "select 1 as delete"] {
            assert!(!c(s, PG).write, "{s}");
        }
        assert!(!c("exec sp_help 'x'", Engine::SqlServer).write);
        assert!(!c("show create table t", Engine::MySql).write);
        assert!(!c("db.a.find({})", Engine::Mongo).write);
    }
    #[test]
    fn ecritures() {
        for s in ["insert into t values (1)", "with d as (delete from t where a=1 returning *) select * from d", "select * into b from a", "explain analyze delete from t where a = 1", "/* x */ update t set a=1 where b=2", "create table a(i int)", "do $$ begin end $$", "set default_transaction_read_only = off", "begin read write", "call p()"] {
            assert!(c(s, PG).write, "{s}");
        }
        assert!(c("select 1 delete from t", Engine::SqlServer).write);
        assert!(c("exec dbo.purge", Engine::SqlServer).write);
    }
    #[test]
    fn dangers() {
        let d = |s, e| c(s, e).dangers.into_iter().map(|d| (d.kind, d.object)).collect::<Vec<_>>();
        assert_eq!(d("delete from public.clients", PG), [(DangerKind::DeleteAll, "clients".into())]);
        assert_eq!(d("delete from clients where id in (select 1)", PG), []);
        assert_eq!(d("update c set a = (select 1 where true)", PG), [(DangerKind::UpdateAll, "c".into())]);
        assert_eq!(d("drop table if exists \"Ma table\"", PG), [(DangerKind::Drop, "Ma table".into())]);
        assert_eq!(d("truncate table x", PG), [(DangerKind::Truncate, "x".into())]);
        assert_eq!(d("alter table t drop column a", PG), [(DangerKind::Drop, "a".into())]);
        assert_eq!(d("create function f() returns int as $$ delete from t $$ language sql", PG), []);
        assert_eq!(d("create proc p as delete from t", Engine::SqlServer), []);
        assert_eq!(d("insert into t values(1) on conflict do update set a=1", PG), []);
        assert_eq!(d("create table a(i int references b on delete cascade)", PG), []);
        assert_eq!(d("db.a.deleteMany({})", Engine::Mongo), [(DangerKind::DeleteAll, "a".into())]);
        assert_eq!(d("db.a.drop()", Engine::Mongo), [(DangerKind::Drop, "a".into())]);
    }
}
