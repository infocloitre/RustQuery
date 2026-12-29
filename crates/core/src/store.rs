//! Données locales (SQLite) : connexions, historique, requêtes, extraits,
//! onglets, favoris, tâches et réglages. Aucun secret n'y est écrit.

use crate::*;
use rusqlite::{params, OptionalExtension};
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Store {
    db: Mutex<rusqlite::Connection>,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct HistoryItem {
    pub id: i64,
    pub conn_id: String,
    pub conn_name: String,
    pub db: String,
    pub sql: String,
    pub at: String,
    pub ms: i64,
    pub rows: i64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct SavedQuery {
    pub id: String,
    pub conn_id: String,
    pub db: String,
    pub schema: String,
    pub name: String,
    pub sql: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct Snippet {
    pub id: String,
    /// Vide : tous les moteurs.
    pub engine: String,
    pub name: String,
    pub body: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Favorite {
    pub conn_id: String,
    pub db: String,
    pub object: DbObject,
    /// Groupe virtuel ; vide pour les favoris simples.
    pub group: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Run {
    pub id: i64,
    pub task_id: String,
    pub at: String,
    pub ms: i64,
    pub ok: bool,
    pub log: String,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS connections(id TEXT PRIMARY KEY, pos INTEGER, json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY, conn_id TEXT, conn_name TEXT, db TEXT, sql TEXT, at TEXT, ms INTEGER, rows INTEGER, error TEXT);
CREATE INDEX IF NOT EXISTS history_at ON history(at);
CREATE TABLE IF NOT EXISTS queries(id TEXT PRIMARY KEY, conn_id TEXT, db TEXT, schema TEXT, name TEXT, sql TEXT);
CREATE TABLE IF NOT EXISTS snippets(id TEXT PRIMARY KEY, engine TEXT, name TEXT, body TEXT);
CREATE TABLE IF NOT EXISTS favorites(conn_id TEXT, db TEXT, object TEXT, grp TEXT, PRIMARY KEY(conn_id, db, object, grp));
CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY, json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runs(id INTEGER PRIMARY KEY, task_id TEXT, at TEXT, ms INTEGER, ok INTEGER, log TEXT);
CREATE TABLE IF NOT EXISTS models(id TEXT PRIMARY KEY, name TEXT, json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS claims(task_id TEXT, slot TEXT, PRIMARY KEY(task_id, slot));
CREATE TABLE IF NOT EXISTS settings(k TEXT PRIMARY KEY, v TEXT);
";

pub fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

impl Store {
    /// Dossier des données de l'utilisateur, ou `RUSTQUERY_HOME`.
    pub fn default_dir() -> PathBuf {
        std::env::var_os("RUSTQUERY_HOME").map(PathBuf::from).unwrap_or_else(|| dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("RustQuery"))
    }
    pub fn open_default() -> Result<Store> {
        Self::open(&Self::default_dir().join("rustquery.db"))
    }
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let db = rusqlite::Connection::open(path)?;
        db.execute_batch(&format!("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000; {SCHEMA}"))?;
        let s = Store { db: Mutex::new(db), path: path.into() };
        s.seed()?;
        Ok(s)
    }

    fn seed(&self) -> Result<()> {
        if self.get::<bool>("seeded").is_some() {
            return Ok(());
        }
        for (e, n, b) in [
            ("", "SELECT", "SELECT *\nFROM $1\nWHERE $2;"),
            ("", "INSERT", "INSERT INTO $1 ($2)\nVALUES ($3);"),
            ("", "UPDATE", "UPDATE $1\nSET $2\nWHERE $3;"),
            ("", "JOIN", "SELECT a.*, b.*\nFROM $1 a\nJOIN $2 b ON b.id = a.id;"),
            ("", "CASE", "CASE\n  WHEN $1 THEN $2\n  ELSE $3\nEND"),
            ("postgres", "UPSERT", "INSERT INTO $1 ($2)\nVALUES ($3)\nON CONFLICT ($4) DO UPDATE SET $5;"),
            ("mysql", "UPSERT", "INSERT INTO $1 ($2)\nVALUES ($3)\nON DUPLICATE KEY UPDATE $4;"),
            ("sqlserver", "TRY / CATCH", "BEGIN TRY\n  $1\nEND TRY\nBEGIN CATCH\n  THROW;\nEND CATCH;"),
            ("mongo", "Agrégation", "db.$1.aggregate([\n  { $match: { $2 } },\n  { $group: { _id: \"$$3\", total: { $sum: 1 } } }\n])"),
        ] {
            self.save_snippet(&Snippet { id: uuid::Uuid::new_v4().to_string(), engine: e.into(), name: n.into(), body: b.into() })?;
        }
        self.set("seeded", &true)
    }

    // ------------------------------------------------ réglages
    pub fn get<T: DeserializeOwned>(&self, k: &str) -> Option<T> {
        let v: String = self.db.lock().unwrap().query_row("SELECT v FROM settings WHERE k = ?", [k], |r| r.get(0)).optional().ok()??;
        serde_json::from_str(&v).ok()
    }
    pub fn set<T: Serialize>(&self, k: &str, v: &T) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO settings VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v", params![k, serde_json::to_string(v)?])?;
        Ok(())
    }

    // ------------------------------------------------ connexions
    pub fn connections(&self) -> Result<Vec<Connection>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT json FROM connections ORDER BY pos, rowid")?;
        let v = s.query_map([], |r| r.get::<_, String>(0))?.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect();
        Ok(v)
    }
    pub fn save_connection(&self, c: &Connection) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO connections VALUES (?1, (SELECT coalesce(max(pos), 0) + 1 FROM connections), ?2) ON CONFLICT(id) DO UPDATE SET json = excluded.json", params![c.id, serde_json::to_string(c)?])?;
        Ok(())
    }
    pub fn delete_connection(&self, id: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM connections WHERE id = ?", [id])?;
        db.execute("DELETE FROM favorites WHERE conn_id = ?", [id])?;
        Ok(())
    }
    /// Retrouve une connexion par identifiant ou par nom.
    pub fn connection(&self, key: &str) -> Result<Connection> {
        self.connections()?.into_iter().find(|c| c.id == key || c.name.eq_ignore_ascii_case(key)).ok_or_else(|| Error::new(ErrKind::NotFound, format!("{} « {key} »", tr("Connexion inconnue", "Unknown connection"))))
    }

    // ------------------------------------------------ historique
    pub fn add_history(&self, h: &HistoryItem) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("INSERT INTO history(conn_id, conn_name, db, sql, at, ms, rows, error) VALUES (?,?,?,?,?,?,?,?)", params![h.conn_id, h.conn_name, h.db, h.sql, h.at, h.ms, h.rows, h.error])?;
        db.execute("DELETE FROM history WHERE id <= (SELECT max(id) - 20000 FROM history)", [])?;
        Ok(())
    }
    pub fn history(&self, search: &str, conn: Option<&str>, limit: usize) -> Result<Vec<HistoryItem>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT id, conn_id, conn_name, db, sql, at, ms, rows, error FROM history WHERE instr(lower(sql), lower(?1)) > 0 AND (?2 IS NULL OR conn_id = ?2) ORDER BY id DESC LIMIT ?3")?;
        let v = s.query_map(params![search, conn, limit as i64], |r| Ok(HistoryItem { id: r.get(0)?, conn_id: r.get(1)?, conn_name: r.get(2)?, db: r.get(3)?, sql: r.get(4)?, at: r.get(5)?, ms: r.get(6)?, rows: r.get(7)?, error: r.get(8)? }))?.flatten().collect();
        Ok(v)
    }
    pub fn clear_history(&self) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM history", [])?;
        Ok(())
    }

    // ------------------------------------------------ requêtes enregistrées
    pub fn queries(&self, conn: Option<&str>) -> Result<Vec<SavedQuery>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT id, conn_id, db, schema, name, sql FROM queries WHERE ?1 IS NULL OR conn_id = ?1 ORDER BY name")?;
        let v = s.query_map(params![conn], |r| Ok(SavedQuery { id: r.get(0)?, conn_id: r.get(1)?, db: r.get(2)?, schema: r.get(3)?, name: r.get(4)?, sql: r.get(5)? }))?.flatten().collect();
        Ok(v)
    }
    pub fn save_query(&self, q: &SavedQuery) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO queries VALUES (?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET conn_id = excluded.conn_id, db = excluded.db, schema = excluded.schema, name = excluded.name, sql = excluded.sql", params![q.id, q.conn_id, q.db, q.schema, q.name, q.sql])?;
        Ok(())
    }
    pub fn delete_query(&self, id: &str) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM queries WHERE id = ?", [id])?;
        Ok(())
    }

    // ------------------------------------------------ extraits
    pub fn snippets(&self, engine: Option<Engine>) -> Result<Vec<Snippet>> {
        let e = engine.map(|e| serde_json::to_value(e).unwrap().as_str().unwrap().to_string());
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT id, engine, name, body FROM snippets WHERE ?1 IS NULL OR engine = '' OR engine = ?1 ORDER BY name")?;
        let v = s.query_map(params![e], |r| Ok(Snippet { id: r.get(0)?, engine: r.get(1)?, name: r.get(2)?, body: r.get(3)? }))?.flatten().collect();
        Ok(v)
    }
    pub fn save_snippet(&self, s: &Snippet) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO snippets VALUES (?,?,?,?) ON CONFLICT(id) DO UPDATE SET engine = excluded.engine, name = excluded.name, body = excluded.body", params![s.id, s.engine, s.name, s.body])?;
        Ok(())
    }
    pub fn delete_snippet(&self, id: &str) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM snippets WHERE id = ?", [id])?;
        Ok(())
    }

    // ------------------------------------------------ favoris et groupes virtuels
    pub fn favorites(&self, conn: &str) -> Result<Vec<Favorite>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT conn_id, db, object, grp FROM favorites WHERE conn_id = ? ORDER BY grp, object")?;
        let v = s.query_map([conn], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?.flatten().filter_map(|(conn_id, db, o, group)| Some(Favorite { conn_id, db, object: serde_json::from_str(&o).ok()?, group })).collect();
        Ok(v)
    }
    pub fn add_favorite(&self, f: &Favorite) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO favorites VALUES (?,?,?,?)", params![f.conn_id, f.db, serde_json::to_string(&f.object)?, f.group])?;
        Ok(())
    }
    pub fn remove_favorite(&self, f: &Favorite) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM favorites WHERE conn_id = ? AND db = ? AND object = ? AND grp = ?", params![f.conn_id, f.db, serde_json::to_string(&f.object)?, f.group])?;
        Ok(())
    }

    // ------------------------------------------------ tâches planifiées
    pub fn tasks(&self) -> Result<Vec<scheduler::Task>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT json FROM tasks ORDER BY rowid")?;
        let v = s.query_map([], |r| r.get::<_, String>(0))?.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect();
        Ok(v)
    }
    pub fn save_task(&self, t: &scheduler::Task) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO tasks VALUES (?,?) ON CONFLICT(id) DO UPDATE SET json = excluded.json", params![t.id, serde_json::to_string(t)?])?;
        Ok(())
    }
    pub fn delete_task(&self, id: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM tasks WHERE id = ?", [id])?;
        db.execute("DELETE FROM runs WHERE task_id = ?", [id])?;
        Ok(())
    }
    /// Réserve un passage : une seule fenêtre ou un seul service l'exécute.
    pub fn claim(&self, task: &str, slot: &str) -> Result<bool> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM claims WHERE task_id = ? AND slot < datetime('now', '-3 days')", [task])?;
        Ok(db.execute("INSERT OR IGNORE INTO claims VALUES (?, ?)", [task, slot])? == 1)
    }
    pub fn add_run(&self, r: &Run) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO runs(task_id, at, ms, ok, log) VALUES (?,?,?,?,?)", params![r.task_id, r.at, r.ms, r.ok, r.log])?;
        Ok(())
    }
    pub fn runs(&self, task: Option<&str>) -> Result<Vec<Run>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT id, task_id, at, ms, ok, log FROM runs WHERE ?1 IS NULL OR task_id = ?1 ORDER BY id DESC LIMIT 200")?;
        let v = s.query_map(params![task], |r| Ok(Run { id: r.get(0)?, task_id: r.get(1)?, at: r.get(2)?, ms: r.get(3)?, ok: r.get(4)?, log: r.get(5)? }))?.flatten().collect();
        Ok(v)
    }

    // ------------------------------------------------ modèles
    pub fn models(&self) -> Result<Vec<model::Model>> {
        let db = self.db.lock().unwrap();
        let mut s = db.prepare("SELECT json FROM models ORDER BY name")?;
        let v = s.query_map([], |r| r.get::<_, String>(0))?.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect();
        Ok(v)
    }
    pub fn save_model(&self, m: &model::Model) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO models VALUES (?,?,?) ON CONFLICT(id) DO UPDATE SET name = excluded.name, json = excluded.json", params![m.id, m.name, serde_json::to_string(m)?])?;
        Ok(())
    }
    pub fn delete_model(&self, id: &str) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM models WHERE id = ?", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stockage() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&d.path().join("a/b.db")).unwrap();
        let mut c = Connection::new(Engine::MySql);
        c.name = "x".into();
        s.save_connection(&c).unwrap();
        c.host = "h".into();
        s.save_connection(&c).unwrap();
        assert_eq!(s.connections().unwrap(), [c.clone()]);
        assert_eq!(s.connection("X").unwrap().id, c.id);
        s.add_history(&HistoryItem { sql: "SELECT 1".into(), conn_id: "a".into(), ..Default::default() }).unwrap();
        assert_eq!(s.history("select", None, 10).unwrap().len(), 1);
        assert_eq!(s.history("", Some("b"), 10).unwrap().len(), 0);
        assert!(s.snippets(Some(Engine::Mongo)).unwrap().len() < s.snippets(None).unwrap().len());
        let f = Favorite { conn_id: c.id.clone(), db: "d".into(), object: DbObject::new(ObjectKind::Table, "", "t"), group: "g".into() };
        s.add_favorite(&f).unwrap();
        assert_eq!(s.favorites(&c.id).unwrap(), [f]);
    }
}
