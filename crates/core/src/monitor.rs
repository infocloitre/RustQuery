//! Suivi du serveur : activité, compteurs, tailles (OUT-11).

use crate::driver::ServerSession;
use crate::*;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Metric {
    pub label: String,
    pub value: String,
    /// Compteur qui ne fait que croître : l'écran affiche alors le débit.
    pub counter: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub metrics: Vec<Metric>,
    pub sessions: Vec<ServerSession>,
}

pub fn bytes(n: f64) -> String {
    let u = if english() { ["B", "KB", "MB", "GB", "TB"] } else { ["o", "Ko", "Mo", "Go", "To"] };
    let mut x = n;
    let mut i = 0;
    while x >= 1024.0 && i < 4 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{x:.0} {}", u[0]) } else { format!("{x:.1} {}", u[i]) }
}

pub async fn overview(s: &Session) -> Result<Overview> {
    let mut m = s.meta("").await?;
    let c = &mut **m;
    let sessions = s.driver.activity(&mut **c).await?;
    let mut v = vec![];
    let mut put = |l: &str, value: String, counter: Option<f64>| v.push(Metric { label: l.into(), value, counter });
    put("Version", s.version.clone(), None);
    put(tr("Sessions", "Sessions"), sessions.len().to_string(), None);
    put(tr("Sessions actives", "Active sessions"), sessions.iter().filter(|x| !matches!(x.state.to_lowercase().as_str(), "idle" | "sleep" | "sleeping" | "")).count().to_string(), None);
    put(tr("Sessions bloquées", "Blocked sessions"), sessions.iter().filter(|x| !x.blocked_by.is_empty()).count().to_string(), None);
    match s.engine() {
        Engine::Postgres => {
            if let Some(r) = c.rows("SELECT sum(xact_commit + xact_rollback)::float8, sum(tup_returned)::float8, sum(tup_inserted + tup_updated + tup_deleted)::float8, (100.0 * sum(blks_hit) / nullif(sum(blks_hit + blks_read), 0))::float8, extract(epoch FROM now() - pg_postmaster_start_time())::float8, current_setting('max_connections'), sum(deadlocks)::float8, sum(temp_bytes)::float8 FROM pg_stat_database".into()).await?.first() {
                let f = |i: usize| r[i].f64().unwrap_or(0.0);
                put(tr("Transactions", "Transactions"), format!("{:.0}", f(0)), Some(f(0)));
                put(tr("Lignes lues", "Rows read"), format!("{:.0}", f(1)), Some(f(1)));
                put(tr("Lignes écrites", "Rows written"), format!("{:.0}", f(2)), Some(f(2)));
                put(tr("Lectures servies par le cache", "Reads served by cache"), format!("{:.1} %", f(3)), None);
                put(tr("Démarré depuis", "Uptime"), duration(f(4)), None);
                put(tr("Connexions permises", "Allowed connections"), r[5].str(), None);
                put(tr("Interblocages", "Deadlocks"), format!("{:.0}", f(6)), Some(f(6)));
                put(tr("Fichiers temporaires", "Temporary files"), bytes(f(7)), None);
            }
        }
        Engine::MySql => {
            let rows = c.rows("SHOW GLOBAL STATUS WHERE Variable_name IN ('Questions','Uptime','Threads_running','Innodb_rows_read','Innodb_rows_inserted','Innodb_rows_updated','Innodb_rows_deleted','Slow_queries','Innodb_buffer_pool_reads','Innodb_buffer_pool_read_requests','Bytes_sent','Bytes_received')".into()).await?;
            let f = |k: &str| rows.iter().find(|r| r[0].str() == k).and_then(|r| r[1].f64()).unwrap_or(0.0);
            put(tr("Requêtes", "Queries"), format!("{:.0}", f("Questions")), Some(f("Questions")));
            put(tr("Lignes lues", "Rows read"), format!("{:.0}", f("Innodb_rows_read")), Some(f("Innodb_rows_read")));
            let w = f("Innodb_rows_inserted") + f("Innodb_rows_updated") + f("Innodb_rows_deleted");
            put(tr("Lignes écrites", "Rows written"), format!("{w:.0}"), Some(w));
            put(tr("Requêtes lentes", "Slow queries"), format!("{:.0}", f("Slow_queries")), Some(f("Slow_queries")));
            put(tr("Lectures servies par le cache", "Reads served by cache"), format!("{:.1} %", 100.0 * (1.0 - f("Innodb_buffer_pool_reads") / f("Innodb_buffer_pool_read_requests").max(1.0))), None);
            put(tr("Octets envoyés", "Bytes sent"), bytes(f("Bytes_sent")), Some(f("Bytes_sent")));
            put(tr("Démarré depuis", "Uptime"), duration(f("Uptime")), None);
        }
        Engine::SqlServer => {
            if let Ok(r) = c.rows("SELECT RTRIM(counter_name), CAST(cntr_value AS float) FROM sys.dm_os_performance_counters WHERE (counter_name IN ('Batch Requests/sec','Page life expectancy','User Connections','SQL Compilations/sec','Total Server Memory (KB)','Processes blocked') OR (counter_name = 'Number of Deadlocks/sec' AND instance_name = '_Total')) AND object_name NOT LIKE '%Buffer Node%'".into()).await {
                let f = |k: &str| r.iter().find(|r| r[0].str() == k).and_then(|r| r[1].f64()).unwrap_or(0.0);
                put(tr("Requêtes", "Queries"), format!("{:.0}", f("Batch Requests/sec")), Some(f("Batch Requests/sec")));
                put(tr("Compilations", "Compilations"), format!("{:.0}", f("SQL Compilations/sec")), Some(f("SQL Compilations/sec")));
                put(tr("Mémoire utilisée", "Memory used"), bytes(f("Total Server Memory (KB)") * 1024.0), None);
                put(tr("Durée de vie des pages", "Page life expectancy"), duration(f("Page life expectancy")), None);
                put(tr("Interblocages", "Deadlocks"), format!("{:.0}", f("Number of Deadlocks/sec")), Some(f("Number of Deadlocks/sec")));
            }
            if let Ok(r) = c.rows("SELECT CAST(DATEDIFF(second, sqlserver_start_time, SYSDATETIME()) AS float) FROM sys.dm_os_sys_info".into()).await {
                put(tr("Démarré depuis", "Uptime"), duration(r.first().and_then(|r| r[0].f64()).unwrap_or(0.0)), None);
            }
        }
        Engine::Mongo => {
            if let Some(Cell::Json(j)) = c.rows("db.serverStatus()".into()).await?.first().and_then(|r| r.first()) {
                let f = |p: &str| {
                    let x = &j.pointer(p).cloned().unwrap_or_default();
                    x.as_f64().or(x["$numberLong"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
                };
                let q = f("/opcounters/query") + f("/opcounters/command") + f("/opcounters/getmore");
                put(tr("Requêtes", "Queries"), format!("{q:.0}"), Some(q));
                let w = f("/opcounters/insert") + f("/opcounters/update") + f("/opcounters/delete");
                put(tr("Écritures", "Writes"), format!("{w:.0}"), Some(w));
                put(tr("Connexions", "Connections"), format!("{:.0} / {:.0}", f("/connections/current"), f("/connections/current") + f("/connections/available")), None);
                put(tr("Mémoire utilisée", "Memory used"), bytes(f("/mem/resident") * 1048576.0), None);
                put(tr("Cache WiredTiger", "WiredTiger cache"), bytes(f("/wiredTiger/cache/bytes currently in the cache")), None);
                put(tr("Démarré depuis", "Uptime"), duration(f("/uptime")), None);
            }
        }
    }
    Ok(Overview { metrics: v, sessions })
}

pub fn duration(s: f64) -> String {
    let s = s.max(0.0) as u64;
    let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{s} s"),
        (0, 0, _) => format!("{m} min {:02} s", s % 60),
        (0, _, _) => format!("{h} h {m:02}"),
        _ => format!("{d} {} {h} h", tr("j", "d")),
    }
}

/// Taille et nombre estimé de lignes des tables d'une base, les plus grosses d'abord.
pub async fn sizes(s: &Session, db: &str) -> Result<Vec<(String, u64, u64)>> {
    let q = match s.engine() {
        Engine::Postgres => "SELECT n.nspname || '.' || c.relname, pg_total_relation_size(c.oid), greatest(c.reltuples, 0)::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','m','p') AND n.nspname NOT IN ('pg_catalog','information_schema') ORDER BY 2 DESC LIMIT 200".to_string(),
        Engine::MySql => format!("SELECT table_name, CAST(coalesce(data_length + index_length, 0) AS UNSIGNED), CAST(coalesce(table_rows, 0) AS UNSIGNED) FROM information_schema.tables WHERE table_schema = {} AND table_type = 'BASE TABLE' ORDER BY 2 DESC LIMIT 200", Engine::MySql.string(db)),
        Engine::SqlServer => "SELECT TOP 200 s.name + '.' + t.name, CAST(SUM(p.reserved_page_count) * 8192 AS bigint), CAST(SUM(CASE WHEN p.index_id < 2 THEN p.row_count ELSE 0 END) AS bigint) FROM sys.dm_db_partition_stats p JOIN sys.tables t ON t.object_id = p.object_id JOIN sys.schemas s ON s.schema_id = t.schema_id GROUP BY s.name, t.name ORDER BY 2 DESC".into(),
        Engine::Mongo => {
            let mut v = vec![];
            for o in s.objects(db, "", ObjectKind::Collection).await?.iter() {
                let (_, r) = s.rows(db, format!("db.getCollection({}).stats()", serde_json::Value::String(o.name.clone()))).await?;
                if let Some(Cell::Json(j)) = r.first().and_then(|r| r.first()) {
                    let f = |k: &str| j[k].as_f64().or(j[k]["$numberLong"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0) as u64;
                    v.push((o.name.clone(), f("storageSize") + f("totalIndexSize"), f("count")));
                }
            }
            v.sort_by_key(|x| std::cmp::Reverse(x.1));
            return Ok(v);
        }
    };
    Ok(s.rows(db, q).await?.1.iter().map(|r| (r[0].str(), r[1].i64().unwrap_or(0) as u64, r[2].i64().unwrap_or(0) as u64)).collect())
}

pub async fn kill(s: &Session, id: &str) -> Result<()> {
    let mut m = s.meta("").await?;
    s.driver.kill(&mut *m.conn, id).await
}
