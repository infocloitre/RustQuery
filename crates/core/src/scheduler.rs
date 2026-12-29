//! Tâches planifiées : requête, export, sauvegarde, synchronisation (OUT-09).

use crate::secrets::Vault;
use crate::store::{Run, Store};
use crate::*;
use chrono::{DateTime, Local};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Action {
    Query { db: String, sql: String },
    /// `path` accepte `{date}` et `{heure}`.
    Export { db: String, sql: String, path: String },
    Backup { db: String, path: String, script: bool, keep: u32 },
    /// Aligne les données d'une table sur une autre connexion.
    Sync { db: String, schema: String, table: String, target_conn: String, target_db: String, target_schema: String, delete: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub conn_id: String,
    /// Minute, heure, jour, mois, jour de la semaine, comme `cron`.
    pub cron: String,
    pub enabled: bool,
    pub action: Action,
    /// Destinataire en cas d'échec ; vide : aucun courriel.
    pub email: String,
}

impl Default for Task {
    fn default() -> Self {
        Task { id: uuid::Uuid::new_v4().to_string(), name: String::new(), conn_id: String::new(), cron: "0 6 * * *".into(), enabled: true, action: Action::Query { db: String::new(), sql: String::new() }, email: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Smtp {
    pub host: String,
    pub port: u16,
    /// `starttls`, `tls` ou `none`.
    pub security: String,
    pub user: String,
    pub from: String,
}
impl Default for Smtp {
    fn default() -> Self {
        Smtp { host: String::new(), port: 587, security: "starttls".into(), user: String::new(), from: String::new() }
    }
}

/// Lit une planification à cinq champs. La bibliothèque compte les jours à partir du dimanche = 1 : on passe par leurs noms.
pub fn schedule(s: &str) -> Result<cron::Schedule> {
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() != 5 {
        return Err(Error::invalid(tr("Cinq champs attendus : minute heure jour mois jour-de-semaine", "Five fields expected: minute hour day month weekday")));
    }
    let day = |d: &str| d.parse::<usize>().ok().and_then(|n| ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].get(n).map(|s| s.to_string())).unwrap_or(d.to_string());
    let dow = f[4]
        .split(',')
        .map(|p| {
            let (r, step) = p.split_once('/').map_or((p, String::new()), |x| (x.0, format!("/{}", x.1)));
            // « 5-7 » finit sur dimanche, que la bibliothèque place en premier.
            match r.split_once('-') {
                Some((a, "7")) if step.is_empty() => format!("{}-Sat,Sun", day(a)),
                Some((a, b)) => format!("{}-{}{step}", day(a), day(b)),
                None => format!("{}{step}", day(r)),
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("0 {} {} {} {} {dow}", f[0], f[1], f[2], f[3]).parse().map_err(|e: cron::error::Error| Error::invalid(e.to_string()))
}

pub fn next(s: &str, after: DateTime<Local>) -> Option<DateTime<Local>> {
    schedule(s).ok()?.after(&after).next()
}

fn fill(p: &str) -> String {
    let n = Local::now();
    p.replace("{date}", &n.format("%Y-%m-%d").to_string()).replace("{heure}", &n.format("%H%M").to_string()).replace("{time}", &n.format("%H%M").to_string())
}

/// Ne garde que les `keep` dernières sauvegardes du même modèle de nom.
fn rotate(pattern: &str, keep: u32) {
    let Some((dir, file)) = Path::new(pattern).parent().zip(Path::new(pattern).file_name()) else { return };
    let file = file.to_string_lossy();
    if keep == 0 || !file.contains('{') {
        return;
    }
    let rx = regex::escape(&file).replace("\\{date\\}", r"\d{4}-\d{2}-\d{2}").replace("\\{heure\\}", r"\d{4}").replace("\\{time\\}", r"\d{4}");
    let Ok(rx) = regex::Regex::new(&format!("^{rx}$")) else { return };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.file_name().is_some_and(|n| rx.is_match(&n.to_string_lossy()))).collect();
    v.sort();
    let n = v.len().saturating_sub(keep as usize);
    v.into_iter().take(n).for_each(|p| drop(std::fs::remove_file(p)));
}

async fn act(st: &Store, vault: &Vault, t: &Task, log: &(dyn Fn(&str) + Send + Sync), cancel: &CancellationToken) -> Result<()> {
    let cfg = st.connection(&t.conn_id)?;
    let sec = entra::secrets(vault, &cfg).await?;
    match &t.action {
        Action::Query { db, sql } => {
            let s = Session::open(cfg, sec).await?;
            let r = session::Runner::new(s.clone(), db.clone(), "");
            let x = r.execute(session::statements(sql, s.engine(), 0), Default::default()).wait().await;
            x.messages.iter().for_each(|m| log(&m.text));
            log(&format!("{} {}", x.rows, tr("lignes lues", "rows read")));
            x.error.map_or(Ok(()), Err)
        }
        Action::Export { db, sql, path } => {
            let s = Session::open(cfg, sec).await?;
            let path = PathBuf::from(fill(path));
            let format = export::Format::from_path(&path).unwrap_or_default();
            let mut c = s.connect(db).await?;
            let o = export::Options { format, engine: s.engine(), ..Default::default() };
            let q = lexer::split(sql, s.engine()).into_iter().next().map(|r| sql[r].to_string()).unwrap_or_default();
            let n = export::query(&mut *c, s.engine(), &q.into(), &path, &o, &|_| {}, cancel).await?;
            log(&format!("{n} {} → {}", tr("lignes", "rows"), path.display()));
            Ok(())
        }
        Action::Backup { db, path, script, keep } => {
            let o = backup::Options { method: if *script { backup::Method::Script } else { backup::Method::Native }, tools: st.get("tools").unwrap_or_default(), ..Default::default() };
            let p = fill(path);
            backup::backup(&cfg, &sec, db, &p, &o, log, cancel).await?;
            log(&format!("→ {p}"));
            rotate(path, *keep);
            Ok(())
        }
        Action::Sync { db, schema, table, target_conn, target_db, target_schema, delete } => {
            let a = Session::open(cfg, sec).await?;
            let tc = st.connection(target_conn)?;
            let ts = entra::secrets(vault, &tc).await?;
            let b = Session::open(tc, ts).await?;
            let (n, same) = sync::sync_table(&a, &TableRef::new(db, schema, table), &b, &TableRef::new(target_db, target_schema, table), *delete, cancel).await?;
            log(&format!("{n} {}, {same} {}", tr("lignes modifiées", "rows changed"), tr("identiques", "identical")));
            Ok(())
        }
    }
}

/// Exécute une tâche, note le résultat au journal et prévient en cas d'échec.
pub async fn run_task(st: &Store, vault: &Vault, t: &Task, cancel: &CancellationToken) -> Result<Run> {
    let start = std::time::Instant::now();
    let log = Mutex::new(vec![]);
    let at = store::now();
    let r = act(st, vault, t, &|l| {
        let mut g = log.lock().unwrap();
        g.push(l.to_string());
        if g.len() > 500 {
            g.remove(0);
        }
    }, cancel)
    .await;
    let mut lines = log.into_inner().unwrap();
    if let Err(e) = &r {
        lines.push(e.full());
        if !t.email.is_empty() {
            let body = format!("{} « {} » {} {at}.\n\n{}", tr("La tâche", "Task"), t.name, tr("a échoué le", "failed on"), e.full());
            match send_mail(&st.get("smtp").unwrap_or_default(), &vault.get("smtp").unwrap_or_default(), &t.email, &format!("RustQuery : {} « {} »", tr("échec de la tâche", "task failed"), t.name), &body).await {
                Ok(()) => lines.push(format!("{} {}", tr("Courriel envoyé à", "E-mail sent to"), t.email)),
                Err(e) => lines.push(format!("{} {}", tr("Courriel non envoyé :", "E-mail not sent:"), e.message)),
            }
        }
    }
    let run = Run { id: 0, task_id: t.id.clone(), at, ms: start.elapsed().as_millis() as i64, ok: r.is_ok(), log: lines.join("\n") };
    st.add_run(&run)?;
    Ok(run)
}

pub async fn send_mail(c: &Smtp, password: &str, to: &str, subject: &str, body: &str) -> Result<()> {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
    init();
    let bad = |e: String| Error::new(ErrKind::Io, e);
    if c.host.is_empty() {
        return Err(bad(tr("serveur de courriel non réglé", "mail server not set").into()));
    }
    let from = if c.from.is_empty() { &c.user } else { &c.from };
    let m = Message::builder().from(from.parse().map_err(|_| bad(from.clone()))?).to(to.parse().map_err(|_| bad(to.into()))?).subject(subject).body(body.to_string()).map_err(|e| bad(e.to_string()))?;
    let b = match c.security.as_str() {
        "none" => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&c.host)),
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&c.host),
        _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&c.host),
    }
    .map_err(|e| bad(e.to_string()))?
    .port(c.port)
    .timeout(Some(std::time::Duration::from_secs(30)));
    let b = if c.user.is_empty() { b } else { b.credentials(Credentials::new(c.user.clone(), password.into())) };
    b.build().send(m).await.map_err(|e| bad(e.to_string()))?;
    Ok(())
}

/// Lance ce qui est dû entre deux instants. Chaque passage n'est exécuté qu'une fois, même avec plusieurs fenêtres.
pub async fn tick(st: &Arc<Store>, vault: &Arc<Vault>, from: DateTime<Local>, to: DateTime<Local>) -> Result<Vec<Run>> {
    let mut jobs = vec![];
    for t in st.tasks()?.into_iter().filter(|t| t.enabled) {
        let Some(at) = next(&t.cron, from).filter(|n| *n <= to) else { continue };
        if st.claim(&t.id, &at.to_utc().format("%Y-%m-%d %H:%M").to_string())? {
            let (s, v) = (st.clone(), vault.clone());
            jobs.push(tokio::spawn(async move { run_task(&s, &v, &t, &CancellationToken::new()).await }));
        }
    }
    let mut out = vec![];
    for j in jobs {
        out.push(j.await.map_err(|e| Error::new(ErrKind::Other, e.to_string()))??);
    }
    Ok(out)
}

/// Boucle sans fin : contrôle toutes les vingt secondes.
pub async fn serve(st: Arc<Store>, vault: Arc<Vault>, done: impl Fn(Run) + Send + Sync + 'static) {
    let done = Arc::new(done);
    let mut from = Local::now();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        let to = Local::now();
        // Après une mise en veille, on ne rattrape qu'une heure.
        let start = from.max(to - chrono::Duration::hours(1));
        from = to;
        let (s, v, d) = (st.clone(), vault.clone(), done.clone());
        // Une tâche longue ne retarde pas les suivantes.
        tokio::spawn(async move {
            for r in tick(&s, &v, start, to).await.unwrap_or_default() {
                d(r);
            }
        });
    }
}

/// Commande Windows qui lance le planificateur à l'ouverture de session, sans fenêtre.
pub fn windows_autostart(exe: &Path, on: bool) -> std::process::Command {
    let mut c = std::process::Command::new("schtasks");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, crate::NO_CONSOLE);
    if on {
        c.args(["/Create", "/F", "/SC", "ONLOGON", "/TN", "RustQuery", "/RL", "LIMITED", "/TR", &format!("\"{}\" --scheduler", exe.display())]);
    } else {
        c.args(["/Delete", "/F", "/TN", "RustQuery"]);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, TimeZone, Timelike};
    #[test]
    fn calendrier() {
        let d = |y, m, j, h, mi| Local.with_ymd_and_hms(y, m, j, h, mi, 0).unwrap();
        // 6 janvier 2026 : mardi
        let n = next("30 6 * * 1", d(2026, 1, 6, 12, 0)).unwrap();
        assert_eq!((n.weekday(), n.hour(), n.minute(), n.day()), (chrono::Weekday::Mon, 6, 30, 12));
        assert_eq!(next("0 0 * * 0", d(2026, 1, 6, 12, 0)).unwrap().day(), 11);
        assert_eq!(next("0 0 * * 6-7", d(2026, 1, 10, 12, 0)).unwrap().day(), 11);
        assert_eq!(next("*/15 * * * *", d(2026, 1, 6, 12, 1)).unwrap().minute(), 15);
        assert!(schedule("x").is_err() && schedule("99 * * * *").is_err());
    }
    #[test]
    fn rotation() {
        let d = tempfile::tempdir().unwrap();
        for i in 1..=5 {
            std::fs::write(d.path().join(format!("b-2026-01-0{i}.dump")), "x").unwrap();
        }
        std::fs::write(d.path().join("autre.dump"), "x").unwrap();
        rotate(d.path().join("b-{date}.dump").to_str().unwrap(), 2);
        let mut v: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).collect();
        v.sort();
        assert_eq!(v, ["autre.dump", "b-2026-01-04.dump", "b-2026-01-05.dump"]);
    }
}
