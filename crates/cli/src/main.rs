//! Ligne de commande de RustQuery : mêmes fonctions que l'application, sans interface.

use rustquery_core::secrets::Vault;
use rustquery_core::store::Store;
use rustquery_core::*;
use std::collections::HashMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;

const HELP: &str = "rustquery-cli — client PostgreSQL, MySQL, SQL Server et MongoDB

  connections                          liste les connexions enregistrées
  test <cnx>                           ouvre la connexion et montre la version
  query <cnx> <requête | @fichier>     exécute et affiche   [--db] [--param nom=valeur] [--yes]
  export <cnx> <requête> <fichier>     CSV, JSON, SQL, XLSX, XML ou Parquet   [--db]
  import <cnx> <table> <fichier>       avec correspondance automatique   [--db] [--schema] [--create]
  run <cnx> <fichier.sql>              exécute un gros fichier au fil de l'eau   [--db]
  shell <cnx>                          console interactive   [--db]
  backup <cnx> <base> <fichier>        [--script]
  restore <cnx> <base> <fichier>       [--script] --yes
  diff <cnx> <base> <cnx2> <base2>     script qui aligne la seconde base   [--schema] [--schema2]
  dictionary <cnx> <base> <fichier>    dictionnaire de données HTML ou PDF   [--schema]
  diagram <cnx> <base> <fichier>       diagramme SVG, PNG ou PDF   [--schema]
  tasks                                tâches planifiées et dernier passage
  run-task <nom | id>                  exécute une tâche maintenant
  scheduler                            exécute les tâches à l'heure, sans fin
  project save|load <dossier>          projet à suivre dans Git

<cnx> : nom d'une connexion enregistrée, ou URI. Le mot de passe vient de l'URI, du coffre
du système ou de la variable RUSTQUERY_PASSWORD.";

struct Args {
    pos: Vec<String>,
    opt: HashMap<String, Vec<String>>,
}
impl Args {
    fn parse() -> Args {
        let (mut pos, mut opt) = (vec![], HashMap::<String, Vec<String>>::new());
        let mut it = std::env::args().skip(1).peekable();
        while let Some(a) = it.next() {
            match a.strip_prefix("--") {
                Some(k) if matches!(k, "db" | "schema" | "schema2" | "param") => opt.entry(k.into()).or_default().extend(it.next()),
                Some(k) => drop(opt.entry(k.into()).or_default()),
                None => pos.push(a),
            }
        }
        Args { pos, opt }
    }
    fn get(&self, i: usize) -> Result<&str> {
        self.pos.get(i).map(|s| s.as_str()).ok_or_else(|| Error::invalid(HELP))
    }
    fn opt(&self, k: &str) -> Option<&str> {
        self.opt.get(k).and_then(|v| v.first()).map(|s| s.as_str())
    }
    fn has(&self, k: &str) -> bool {
        self.opt.contains_key(k)
    }
}

struct Ctx {
    st: Arc<Store>,
    vault: Arc<Vault>,
    a: Args,
}

impl Ctx {
    async fn target(&self, key: &str) -> Result<(Connection, Secrets)> {
        let (c, mut s) = if key.contains("://") {
            Connection::from_uri(key)?
        } else {
            let c = self.st.connection(key)?;
            let s = entra::secrets(&self.vault, &c).await?;
            (c, s)
        };
        if let Ok(p) = std::env::var("RUSTQUERY_PASSWORD") {
            s.password = p;
        }
        Ok((c, s))
    }
    async fn open(&self, i: usize) -> Result<Arc<Session>> {
        let (c, s) = self.target(self.a.get(i)?).await?;
        Session::open(c, s).await
    }
    fn db(&self, s: &Session) -> String {
        self.a.opt("db").map(String::from).unwrap_or_else(|| s.default_db())
    }
    fn schema(&self, s: &Session, k: &str) -> String {
        self.a.opt(k).unwrap_or(s.engine().default_schema()).to_string()
    }
}

fn cancel_on_ctrl_c() -> CancellationToken {
    let k = CancellationToken::new();
    let c = k.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            c.cancel();
        }
    });
    k
}

async fn run(x: &Ctx) -> Result<bool> {
    let a = &x.a;
    let k = CancellationToken::new();
    let log = |l: &str| eprintln!("{l}");
    match a.pos.first().map(|s| s.as_str()) {
        Some("connections") => {
            for c in x.st.connections()? {
                println!("{}\t{}\t{}:{}{}", c.label(), c.engine.label(), c.host, c.port, if c.read_only { tr("\tlecture seule", "\tread-only") } else { "" });
            }
        }
        Some("test") => {
            let (c, s) = x.target(a.get(1)?).await?;
            println!("{}", Session::test(c, s).await?);
        }
        Some("query") => {
            let s = x.open(1).await?;
            let mut q = a.get(2)?.to_string();
            if let Some(f) = q.strip_prefix('@') {
                q = std::fs::read_to_string(f)?;
            }
            let risks: Vec<_> = lexer::split(&q, s.engine()).into_iter().flat_map(|r| safety::classify(&q[r], s.engine()).dangers).collect();
            if !risks.is_empty() && !a.has("yes") {
                return Err(Error::invalid(format!("{} : {} (--yes)", tr("Instruction dangereuse à confirmer", "Dangerous statement to confirm"), risks.iter().map(|r| r.message()).collect::<Vec<_>>().join(", "))));
            }
            let params = a.opt.get("param").into_iter().flatten().filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), Some(v.to_string()))).collect();
            let r = session::Runner::new(s.clone(), x.db(&s), a.opt("schema").unwrap_or(""));
            let ex = r.execute(session::statements(&q, s.engine(), 0), params);
            let stop = cancel_on_ctrl_c();
            let st = tokio::select! {
                st = ex.wait() => st,
                _ = stop.cancelled() => { ex.cancel.cancel(); ex.wait().await }
            };
            for r in &st.results {
                let mut head = true;
                r.for_each(&mut |rows| {
                    let t = console::table(&r.columns(), rows, 60);
                    let t = if head { t.as_str() } else { t.splitn(3, '\n').nth(2).unwrap_or("") };
                    head = false;
                    println!("{t}");
                    Ok(())
                })?;
                if head {
                    println!("{}", console::table(&r.columns(), &[], 60));
                }
            }
            st.messages.iter().for_each(|m| eprintln!("{}", m.text));
            eprintln!("{} ms", st.elapsed.as_millis());
            return st.error.map_or(Ok(true), Err);
        }
        Some("export") => {
            let s = x.open(1).await?;
            let path = Path::new(a.get(3)?);
            let o = export::Options { format: export::Format::from_path(path).unwrap_or_default(), engine: s.engine(), ..Default::default() };
            let n = export::query(&mut *s.connect(&x.db(&s)).await?, s.engine(), &a.get(2)?.into(), path, &o, &|_| {}, &cancel_on_ctrl_c()).await?;
            println!("{n} {}", tr("lignes", "rows"));
        }
        Some("import") => {
            let s = x.open(1).await?;
            let (db, sc) = (x.db(&s), x.schema(&s, "schema"));
            let path = Path::new(a.get(3)?);
            let o = import::Options::default();
            let t = TableRef::new(&db, &sc, a.get(2)?);
            if a.has("create") {
                let mut r = import::open(path, &o)?;
                let sample = r.by_ref().take(1000).collect::<Result<Vec<_>>>()?;
                let def = import::guess_table(s.engine(), &sc, a.get(2)?, &r.columns, &sample);
                s.apply(&db, &design::create_table(s.engine(), &def)).await?;
            }
            let def = s.table(&t).await?;
            let r = import::open(path, &o)?;
            let map = import::auto_map(&def, &r.columns);
            let rep = import::run(&s, &t, &def, r, &map, true, &|_| {}, &cancel_on_ctrl_c()).await?;
            println!("{} / {}", rep.written, rep.read);
            rep.errors.iter().take(20).for_each(|e| eprintln!("{} {} : {}", tr("ligne", "line"), e.line, e.message));
            return Ok(rep.failed == 0);
        }
        Some("run") => {
            let s = x.open(1).await?;
            let r = script::run(&s, &x.db(&s), Path::new(a.get(2)?), &Default::default(), &|_| {}, &cancel_on_ctrl_c()).await?;
            println!("{} {}, {} {}", r.done, tr("instructions", "statements"), r.errors.len(), tr("erreurs", "errors"));
            r.errors.iter().take(20).for_each(|e| eprintln!("{} {} : {}\n    {}", tr("ligne", "line"), e.0, e.1, e.2));
            return Ok(r.errors.is_empty());
        }
        Some("shell") => {
            let s = x.open(1).await?;
            let mut c = console::Console::new(s.clone(), &x.db(&s), &x.schema(&s, "schema"));
            let tty = std::io::stdin().is_terminal();
            if tty {
                println!("{} — \\? {}, \\q {}", s.version, tr("aide", "help"), tr("quitter", "quit"));
            }
            loop {
                if tty {
                    print!("{}", c.prompt());
                    std::io::stdout().flush()?;
                }
                let l = tokio::task::spawn_blocking(|| { let mut l = String::new(); std::io::stdin().lock().read_line(&mut l).map(|n| (n, l)) }).await.map_err(|e| Error::new(ErrKind::Io, e.to_string()))??;
                if l.0 == 0 || matches!(l.1.trim(), "\\q" | "exit" | "quit") {
                    break;
                }
                let o = c.line(l.1.trim_end_matches(['\r', '\n'])).await;
                if !o.is_empty() {
                    println!("{o}");
                }
            }
        }
        Some(m @ ("backup" | "restore")) => {
            let (c, s) = x.target(a.get(1)?).await?;
            let o = backup::Options { method: if a.has("script") { backup::Method::Script } else { backup::Method::Native }, ..Default::default() };
            let k = cancel_on_ctrl_c();
            if m == "backup" {
                backup::backup(&c, &s, a.get(2)?, a.get(3)?, &o, &log, &k).await?;
            } else if a.has("yes") {
                backup::restore(&c, &s, a.get(2)?, a.get(3)?, &o, &log, &k).await?;
            } else {
                return Err(Error::invalid(tr("La restauration remplace la base : ajoutez --yes", "Restoring replaces the database: add --yes")));
            }
        }
        Some("diff") => {
            let (s, t) = (x.open(1).await?, x.open(3).await?);
            let (sa, sb) = (sync::snapshot(&s, a.get(2)?, &x.schema(&s, "schema")).await?, sync::snapshot(&t, a.get(4)?, &x.schema(&t, "schema2")).await?);
            let d = sync::compare(&sa, &sb);
            sync::script(t.engine(), &d.iter().collect::<Vec<_>>()).iter().for_each(|l| println!("{l};"));
            return Ok(d.is_empty());
        }
        Some(m @ ("dictionary" | "diagram")) => {
            let s = x.open(1).await?;
            let sc = x.schema(&s, "schema");
            let snap = sync::snapshot(&s, a.get(2)?, &sc).await?;
            let p = Path::new(a.get(3)?);
            if m == "dictionary" { dictionary::save(p, a.get(2)?, s.engine(), &snap)? } else { model::Model::from_tables(a.get(2)?, s.engine(), &sc, snap.tables).save(p)? }
        }
        Some("tasks") => {
            for t in x.st.tasks()? {
                let last = x.st.runs(Some(&t.id))?.into_iter().next();
                println!("{}\t{}\t{}\t{}", t.name, t.cron, if t.enabled { tr("active", "on") } else { tr("arrêtée", "off") }, last.map(|r| format!("{} {}", r.at, if r.ok { "ok" } else { tr("échec", "failed") })).unwrap_or_default());
            }
        }
        Some("run-task") => {
            let n = a.get(1)?;
            let t = x.st.tasks()?.into_iter().find(|t| t.id == n || t.name == n).ok_or_else(|| Error::new(ErrKind::NotFound, n.to_string()))?;
            let r = scheduler::run_task(&x.st, &x.vault, &t, &k).await?;
            println!("{}", r.log);
            return Ok(r.ok);
        }
        Some("scheduler") => scheduler::serve(x.st.clone(), x.vault.clone(), |r| println!("{} {} {} ms", r.at, if r.ok { "ok" } else { tr("échec", "failed") }, r.ms)).await,
        Some("project") => {
            let d = Path::new(a.get(2)?);
            let n = if a.get(1)? == "load" { project::load(&x.st, d)? } else { project::save(&x.st, d)? };
            println!("{n}");
        }
        _ => println!("{HELP}"),
    }
    Ok(true)
}

fn main() -> std::process::ExitCode {
    init();
    set_english(std::env::var("RUSTQUERY_LANG").is_ok_and(|l| l == "en"));
    let r = runtime().block_on(async {
        let x = Ctx { st: Arc::new(Store::open_default()?), vault: Arc::new(Vault::system()), a: Args::parse() };
        run(&x).await
    });
    match r {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::from(1),
        Err(e) => {
            eprintln!("{}", e.full());
            std::process::ExitCode::from(2)
        }
    }
}
