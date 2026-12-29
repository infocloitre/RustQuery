//! Console d'une connexion : saisie ligne à ligne, résultats en texte (REQ-14).

use crate::session::{statements, Runner};
use crate::*;
use std::collections::HashMap;
use std::sync::Arc;

pub struct Console {
    pub session: Arc<Session>,
    pub db: String,
    pub schema: String,
    runner: Arc<Runner>,
    buf: String,
    /// Arrêt de l'instruction en cours, accessible pendant son exécution.
    pub current: Arc<std::sync::Mutex<Option<CancellationToken>>>,
}

/// Dessine un tableau en texte.
pub fn table(cols: &[Column], rows: &[Row], max: usize) -> String {
    let clip = |c: &Cell| c.display().map_or("NULL".into(), |_| c.preview(max));
    let data: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(clip).collect()).collect();
    let w: Vec<usize> = cols.iter().enumerate().map(|(i, c)| data.iter().filter_map(|r| r.get(i)).map(|s| s.chars().count()).max().unwrap_or(0).max(c.name.chars().count())).collect();
    let line = |v: Vec<(&str, bool)>| v.iter().zip(&w).map(|((s, right), w)| { let p = " ".repeat(w - s.chars().count().min(*w)); if *right { format!(" {p}{s} ") } else { format!(" {s}{p} ") } }).collect::<Vec<_>>().join("|").trim_end().to_string();
    let mut o = line(cols.iter().map(|c| (c.name.as_str(), false)).collect()) + "\n" + &w.iter().map(|w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+");
    for r in &data {
        o += "\n";
        o += &line(r.iter().zip(cols).map(|(s, c)| (s.as_str(), c.kind.numeric())).collect());
    }
    o
}

impl Console {
    pub fn new(session: Arc<Session>, db: &str, schema: &str) -> Console {
        let runner = Runner::new(session.clone(), db, schema);
        runner.max_rows.store(1000, std::sync::atomic::Ordering::Relaxed);
        Console { session, db: db.into(), schema: schema.into(), runner, buf: String::new(), current: Default::default() }
    }
    /// Invite : `base=>`, ou `base->` au milieu d'une instruction.
    pub fn prompt(&self) -> String {
        format!("{}{}", self.db, if self.buf.trim().is_empty() { "=> " } else { "-> " })
    }
    pub fn cancel(&mut self) {
        if let Some(c) = self.current.lock().unwrap().take() {
            c.cancel();
        }
        self.buf.clear();
    }

    /// Traite une ligne ; rend le texte à afficher, vide si l'instruction n'est pas finie.
    pub async fn line(&mut self, l: &str) -> String {
        let t = l.trim();
        if self.buf.trim().is_empty() {
            if let Some(cmd) = t.strip_prefix('\\') {
                return self.meta(cmd).await.unwrap_or_else(|e| e.full());
            }
            let e = self.session.engine();
            if (e == Engine::Mongo || e == Engine::MySql) && t.starts_with("use ") {
                let db = t[4..].trim().trim_end_matches(';').trim_matches('`').to_string();
                return self.meta(&format!("c {db}")).await.unwrap_or_else(|e| e.full());
            }
        }
        self.buf += l;
        self.buf.push('\n');
        let e = self.session.engine();
        let done = match e {
            Engine::SqlServer => t.eq_ignore_ascii_case("go") || t.ends_with(';'),
            Engine::Mongo => balanced(&self.buf),
            _ => t.ends_with(';'),
        };
        if !done || self.buf.trim().is_empty() {
            return String::new();
        }
        let src = std::mem::take(&mut self.buf);
        self.execute(&src).await
    }

    pub async fn execute(&mut self, src: &str) -> String {
        let ex = self.runner.execute(statements(src, self.session.engine(), 0), HashMap::new());
        *self.current.lock().unwrap() = Some(ex.cancel.clone());
        let st = ex.wait().await;
        self.current.lock().unwrap().take();
        let mut o = vec![];
        for r in &st.results {
            o.push(table(&r.columns(), &r.rows(0..1000).unwrap_or_default(), 60));
            o.push(format!("({} {}{})", r.len(), tr("lignes", "rows"), if r.truncated() { tr(", résultat coupé", ", truncated") } else { "" }));
        }
        o.extend(st.messages.iter().map(|m| m.text.clone()));
        o.push(format!("{} ms", st.elapsed.as_millis()));
        o.join("\n")
    }

    async fn meta(&mut self, cmd: &str) -> Result<String> {
        let (c, arg) = cmd.split_once(char::is_whitespace).unwrap_or((cmd, ""));
        let arg = arg.trim();
        let s = &self.session;
        let names = |v: &[DbObject]| v.iter().map(|o| if o.detail.is_empty() { o.name.clone() } else { format!("{} ({})", o.name, o.detail) }).collect::<Vec<_>>().join("\n");
        let kind = if s.engine() == Engine::Mongo { ObjectKind::Collection } else { ObjectKind::Table };
        Ok(match c {
            "l" => s.databases().await?.join("\n"),
            "dn" => s.schemas(&self.db).await?.join("\n"),
            "dt" | "d" if arg.is_empty() => names(&s.objects(&self.db, &self.schema, kind).await?),
            "dv" => names(&s.objects(&self.db, &self.schema, ObjectKind::View).await?),
            "df" => names(&s.objects(&self.db, &self.schema, ObjectKind::Function).await?),
            "d" => {
                let (sc, n) = arg.split_once('.').unwrap_or((&self.schema, arg));
                let t = s.table(&TableRef::new(&self.db, sc, n)).await?;
                let rows: Vec<Row> = t.columns.iter().map(|c| vec![Cell::text(&c.name), Cell::text(&c.type_name), Cell::text(if c.nullable { "" } else { "NOT NULL" }), Cell::text(c.default.clone().unwrap_or_default())]).collect();
                let h: Vec<Column> = [tr("Colonne", "Column"), "Type", "Null", tr("Défaut", "Default")].iter().map(|n| Column::new(*n, "", Kind::Text)).collect();
                let mut o = table(&h, &rows, 60);
                t.indexes.iter().for_each(|i| o += &format!("\n{} {} ({})", if i.unique { "UNIQUE INDEX" } else { "INDEX" }, i.name, i.columns.join(", ")));
                t.foreign_keys.iter().for_each(|f| o += &format!("\nFK ({}) → {} ({})", f.columns.join(", "), f.ref_table, f.ref_columns.join(", ")));
                o
            }
            "c" if !arg.is_empty() => {
                if !s.databases().await?.iter().any(|d| d == arg) && s.engine() != Engine::Mongo {
                    return Err(Error::new(ErrKind::NotFound, arg.to_string()));
                }
                self.db = arg.into();
                self.runner = Runner::new(s.clone(), arg, &self.schema);
                format!("→ {arg}")
            }
            "sn" if !arg.is_empty() => {
                self.schema = arg.into();
                self.runner = Runner::new(s.clone(), &self.db, arg);
                format!("→ {arg}")
            }
            _ => tr("\\l bases · \\c base · \\dn schémas · \\sn schéma · \\dt tables · \\dv vues · \\df fonctions · \\d table · une instruction finit par « ; » (ou GO)", "\\l databases · \\c database · \\dn schemas · \\sn schema · \\dt tables · \\dv views · \\df functions · \\d table · end a statement with \";\" (or GO)").into(),
        })
    }
}

/// Toutes les parenthèses et accolades sont refermées.
fn balanced(s: &str) -> bool {
    let mut n = 0i32;
    for t in lexer::significant(s, Engine::Mongo) {
        match t.text(s) {
            "(" | "{" | "[" => n += 1,
            ")" | "}" | "]" => n -= 1,
            _ => {}
        }
    }
    n <= 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tableau() {
        let c = [Column::new("id", "", Kind::Int), Column::new("nom", "", Kind::Text)];
        assert_eq!(table(&c, &[vec![Cell::Int(7), Cell::Null], vec![Cell::Int(12), Cell::text("é")]], 20), " id | nom\n----+------\n  7 | NULL\n 12 | é");
        assert!(balanced("db.a.find({})") && !balanced("db.a.find({"));
    }
}
