//! Débogueur, console, tâches planifiées, IA, Entra ID, tunnel SSH et TLS.
mod common;
use common::*;
use rustquery_core::config::{Auth, Ssh, SshAuth, Tls, TlsMode};
use rustquery_core::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(flavor = "multi_thread")]
async fn deboguer() {
    use debugger::*;
    let s = open(Engine::Postgres).await;
    let (db, sc) = fresh(&s, "debug").await;
    match ready(&s, &db).await.unwrap() {
        Ready::Server(m) => return println!("Débogueur non testé : {m}"),
        Ready::Extension => exec(&s, &db, "CREATE EXTENSION pldbgapi").await,
        Ready::Yes => {}
    }
    exec(&s, &db, "CREATE FUNCTION double(n int) RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  RETURN n * 2;\nEND $$;
CREATE FUNCTION somme(n int) RETURNS int LANGUAGE plpgsql AS $$\nDECLARE\n  t int := 0;\nBEGIN\n  FOR i IN 1..n LOOP\n    t := t + double(i);\n    RAISE NOTICE 'tour %', i;\n  END LOOP;\n  RETURN t;\nEND $$").await;
    let o = DbObject::new(ObjectKind::Function, &sc, "somme");
    let (oid, args) = function(&s, &db, &o).await.unwrap();
    assert_eq!(args, [("n".to_string(), "integer".to_string())]);
    let (mut d, st) = Debugger::start(&s, &db, &o, &[Some("3".into())], &[7]).await.unwrap();
    let Stop::At(st) = st else { panic!("{st:?}") };
    assert_eq!(st.stack[0].function, "somme");
    assert!(st.source.contains("t := t + double(i)") && st.breakpoints == [7], "{st:?}");
    assert!(st.variables.iter().any(|v| v.name == "n" && v.argument && v.value == "3"));
    // Jusqu'au point d'arrêt, puis changement de variable.
    let Stop::At(st) = d.step(Step::Continue).await.unwrap() else { panic!() };
    assert_eq!(st.stack[0].line, 7);
    let t = st.variables.iter().find(|v| v.name == "t").unwrap().clone();
    assert_eq!(t.value, "2");
    d.set(&t, "100").await.unwrap();
    d.toggle(oid, 7, false).await.unwrap();
    // Entrer dans la fonction appelée.
    let mut deep = false;
    for _ in 0..6 {
        let Stop::At(st) = d.step(Step::Into).await.unwrap() else { panic!() };
        if st.stack.len() == 2 {
            assert_eq!(st.stack[0].function, "double");
            deep = true;
            break;
        }
    }
    assert!(deep);
    // Au retour d'une fonction visitée pas à pas, le serveur s'arrête encore chez l'appelant.
    let rows = loop {
        if let Stop::Finished(_, r) = d.step(Step::Continue).await.unwrap() {
            break r;
        }
    };
    assert_eq!(rows[0][0].str(), "110");
    assert!(d.messages.lock().unwrap().iter().any(|m| m.contains("tour 3")));
    // Abandon.
    let (d, _) = Debugger::start(&s, &db, &o, &[Some("3".into())], &[]).await.unwrap();
    d.abort().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn console_par_moteur() {
    for e in Engine::ALL {
        let s = open(e).await;
        let (db, sc) = seed(&s, "console").await;
        let mut c = console::Console::new(s.clone(), &db, &sc);
        assert!(c.line("\\dt").await.contains("clients"), "{e:?}");
        assert!(c.line("\\d clients").await.contains("nom"));
        assert!(c.line("\\l").await.contains("rq_console"));
        let out = if e == Engine::Mongo {
            assert_eq!(c.line("db.clients.find({").await, "");
            c.line("ville: 'Brest'})").await
        } else {
            assert_eq!(c.line("SELECT nom FROM clients").await, "");
            assert!(c.prompt().ends_with("-> "));
            c.line("WHERE ville = 'Brest';").await
        };
        assert!(out.contains("Client B") && out.contains("(1 "), "{e:?} {out}");
        assert!(!c.line(if e == Engine::Mongo { "db.clients.nimporte()" } else { "SELECT * FROM absente;" }).await.is_empty());
    }
}

/// Serveur de courriel minimal : garde ce qu'il reçoit.
async fn smtp() -> (u16, Arc<Mutex<String>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (port, got) = (l.local_addr().unwrap().port(), Arc::new(Mutex::new(String::new())));
    let g = got.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let g = g.clone();
            tokio::spawn(async move {
                s.write_all(b"220 test\r\n").await.unwrap();
                let (mut buf, mut data) = (vec![0; 65536], false);
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let t = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let r = if data { data = !t.ends_with("\r\n.\r\n"); g.lock().unwrap().push_str(&t); if data { continue } else { "250 ok\r\n" } } else if t.starts_with("DATA") { data = true; "354 go\r\n" } else if t.starts_with("QUIT") { "221 bye\r\n" } else { "250 ok\r\n" };
                    s.write_all(r.as_bytes()).await.unwrap();
                }
            });
        }
    });
    (port, got)
}

#[tokio::test(flavor = "multi_thread")]
async fn taches_planifiees() {
    use scheduler::*;
    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(store::Store::open(&dir.path().join("s.db")).unwrap());
    let v = Arc::new(secrets::Vault::memory());
    let (c, sec) = config(Engine::Postgres);
    st.save_connection(&c).unwrap();
    v.set(&format!("{}/password", c.id), &sec.password, false).unwrap();
    let s = open(Engine::Postgres).await;
    let (db, sc) = seed(&s, "taches").await;
    exec(&s, &db, "CREATE SCHEMA copie; CREATE TABLE copie.clients (LIKE public.clients INCLUDING ALL); INSERT INTO copie.clients (nom) VALUES ('ancien')").await;
    let k = CancellationToken::new();
    let p = |x: &str| dir.path().join(x).to_string_lossy().into_owned();
    let run = |a: Action| {
        let (st, v, k, id) = (st.clone(), v.clone(), k.clone(), c.id.clone());
        async move { run_task(&st, &v, &Task { name: "essai".into(), conn_id: id, action: a, email: "equipe@example.org".into(), ..Default::default() }, &k).await.unwrap() }
    };
    let r = run(Action::Export { db: db.clone(), sql: "SELECT * FROM clients".into(), path: p("c-{date}.csv") }).await;
    assert!(r.ok && r.log.contains("4"), "{}", r.log);
    let r = run(Action::Sync { db: db.clone(), schema: sc.clone(), table: "clients".into(), target_conn: c.id.clone(), target_db: db.clone(), target_schema: "copie".into(), delete: true }).await;
    assert!(r.ok, "{}", r.log);
    let q = "SELECT count(*) FROM (SELECT nom, ville FROM clients EXCEPT SELECT nom, ville FROM copie.clients) x";
    assert_eq!(s.rows(&db, q).await.unwrap().1[0][0].str(), "0");
    let r = run(Action::Backup { db: db.clone(), path: p("b-{date}.sql"), script: true, keep: 2 }).await;
    assert!(r.ok, "{}", r.log);
    // Échec : journal et courriel.
    let (port, got) = smtp().await;
    st.set("smtp", &Smtp { host: "127.0.0.1".into(), port, security: "none".into(), from: "rustquery@example.org".into(), ..Default::default() }).unwrap();
    let r = run(Action::Query { db: db.clone(), sql: "SELECT * FROM absente".into() }).await;
    assert!(!r.ok && r.log.contains("absente"), "{}", r.log);
    let m = got.lock().unwrap().clone();
    assert!(m.contains("To: equipe@example.org") && m.contains("Subject:"), "{m} / {}", r.log);
    assert_eq!(st.runs(None).unwrap().len(), 4);
    // Passage planifié : une seule fois par minute due, même appelé deux fois.
    st.save_task(&Task { name: "minute".into(), conn_id: c.id.clone(), cron: "* * * * *".into(), action: Action::Query { db, sql: "SELECT 1".into() }, ..Default::default() }).unwrap();
    let now = chrono::Local::now();
    let (a, b) = tokio::join!(tick(&st, &v, now - chrono::Duration::seconds(60), now), tick(&st, &v, now - chrono::Duration::seconds(60), now));
    assert_eq!(a.unwrap().len() + b.unwrap().len(), 1);
}

/// Service HTTP minimal : `f` reçoit la demande et rend du JSON.
async fn http(f: impl Fn(&str) -> String + Send + Sync + 'static) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let f = Arc::new(f);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let f = f.clone();
            tokio::spawn(async move {
                let (mut all, mut buf) = (vec![], vec![0; 65536]);
                loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    all.extend_from_slice(&buf[..n]);
                    let t = String::from_utf8_lossy(&all).into_owned();
                    let len = t.to_lowercase().split("content-length: ").nth(1).and_then(|x| x.split("\r\n").next()?.parse::<usize>().ok()).unwrap_or(0);
                    let head = t.find("\r\n\r\n").map(|i| i + 4);
                    if n == 0 || head.is_some_and(|h| all.len() >= h + len) {
                        let b = f(&t);
                        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes()).await;
                        return;
                    }
                }
            });
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn intelligence_artificielle() {
    let s = open(Engine::Postgres).await;
    let (db, sc) = seed(&s, "ia").await;
    let cat = complete::Catalog::load(&s, &db, &sc).await.unwrap();
    let seen = Arc::new(Mutex::new(String::new()));
    let g = seen.clone();
    let url = http(move |r| {
        g.lock().unwrap().push_str(r);
        if r.starts_with("GET") { return r#"{"models":[{"name":"qwen3-coder"}]}"#.into(); }
        serde_json::json!({ "message": { "content": "```sql\nSELECT c.nom, sum(o.montant) FROM clients c JOIN commandes o ON o.client_id = c.id GROUP BY c.nom\n```\nTotal par client." } }).to_string()
    })
    .await;
    let cfg = ai::Config { provider: ai::Provider::Ollama, url, model: "qwen3-coder".into(), allow_values: false };
    assert_eq!(ai::models(&cfg, "").await.unwrap(), ["qwen3-coder"]);
    let p = ai::prompt(&cfg, &cat, &ai::Task::Generate("montant total par client".into()));
    let a = ai::ask(&cfg, "", &p, &CancellationToken::new()).await.unwrap();
    assert_eq!(s.rows(&db, a.sql.unwrap()).await.unwrap().1.len(), 3);
    let sent = seen.lock().unwrap().clone();
    // La structure part, les données non.
    assert!(sent.contains("client_id") && !sent.contains("Quimper") && !sent.contains("Client A"));
    assert!(ai::ask(&ai::Config::default(), "", &p, &CancellationToken::new()).await.is_err());
}

/// Requête écrite par un vrai modèle local, puis exécutée (critère du lot 5). RQ_OLLAMA : nom du modèle.
#[tokio::test(flavor = "multi_thread")]
async fn ollama_reel() {
    let Ok(model) = std::env::var("RQ_OLLAMA") else { return println!("RQ_OLLAMA absent : vrai modèle non testé") };
    let s = open(Engine::Postgres).await;
    let (db, sc) = seed(&s, "ollama").await;
    let cat = complete::Catalog::load(&s, &db, &sc).await.unwrap();
    let cfg = ai::Config { provider: ai::Provider::Ollama, model: model.clone(), ..Default::default() };
    assert!(cfg.local());
    assert!(ai::models(&cfg, "").await.unwrap().contains(&model));
    let mut task = ai::Task::Generate("le nom de chaque client avec le montant total de ses commandes".into());
    // Un petit modèle se trompe parfois : comme dans l'application, l'erreur du serveur lui est alors renvoyée.
    let mut log = vec![];
    for _ in 0..4 {
        let p = ai::prompt(&cfg, &cat, &task);
        let a = ai::ask(&cfg, "", &p, &CancellationToken::new()).await.unwrap();
        let sql = a.sql.unwrap_or_default();
        println!("{sql}\n");
        match s.rows(&db, sql.trim_end().trim_end_matches(';')).await {
            Ok((_, r)) if r.iter().any(|r| r.iter().any(|v| v.str() == "Client A") && r.iter().any(|v| v.str() == "12410.50")) => return,
            Ok((_, r)) => log.push(format!("{sql}\n→ {r:?}")),
            Err(e) => {
                println!("→ {}\n", e.message);
                log.push(format!("{sql}\n→ {}", e.message));
                task = ai::Task::Fix(sql, e.message);
            }
        }
    }
    panic!("{}", log.join("\n\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn code_appareil_entra() {
    let n = Arc::new(Mutex::new(0));
    let url = http(move |r| {
        let mut n = n.lock().unwrap();
        *n += 1;
        if r.contains("/devicecode") { r#"{"device_code":"d","user_code":"ABC","verification_uri":"https://example.org","interval":0,"expires_in":60}"#.into() }
        else if r.contains("refresh_token=r1") { r#"{"access_token":"a2","refresh_token":"r2"}"#.into() }
        else if *n < 4 { r#"{"error":"authorization_pending"}"#.into() }
        else { r#"{"access_token":"a1","refresh_token":"r1"}"#.into() }
    })
    .await;
    unsafe { std::env::set_var("RUSTQUERY_ENTRA_HOST", url) };
    let c = Connection { auth: Auth::Entra, ..Connection::new(Engine::SqlServer) };
    let d = entra::start(&c).await.unwrap();
    assert_eq!(d.user_code, "ABC");
    let t = entra::wait(&c, &d, &CancellationToken::new()).await.unwrap();
    assert_eq!(t.access, "a1");
    let v = secrets::Vault::memory();
    assert!(entra::secrets(&v, &c).await.is_err());
    entra::remember(&v, &c, &t).unwrap();
    assert_eq!(entra::secrets(&v, &c).await.unwrap().password, "a2");
    assert_eq!(v.get(&format!("{}/entra", c.id)).unwrap(), "r2");
}

fn net() -> Option<String> {
    let d = std::env::var("RQ_NET").ok();
    if d.is_none() {
        println!("RQ_NET absent : TLS et SSH non testés");
    }
    d
}

#[tokio::test(flavor = "multi_thread")]
async fn tunnel_ssh() {
    let Some(d) = net() else { return };
    for e in Engine::ALL {
        let (mut c, mut s) = config(e);
        c.ssh = Ssh { enabled: true, host: "127.0.0.1".into(), port: 52222, user: "rqssh".into(), ..Default::default() };
        s.ssh = "Tunnel1!".into();
        // Première rencontre : l'empreinte est à accepter.
        let err = Session::open(c.clone(), s.clone()).await.err().unwrap();
        assert_eq!(err.kind, ErrKind::SshHostKey, "{err:?}");
        c.ssh.fingerprint = err.message.clone();
        assert!(c.ssh.fingerprint.starts_with("SHA256:"), "{err:?}");
        Session::open(c.clone(), s.clone()).await.unwrap_or_else(|x| panic!("{e:?} {}", x.full())).databases().await.unwrap();
        c.ssh.auth = SshAuth::Key;
        c.ssh.key_path = format!("{d}/id");
        s.ssh = "phrase".into();
        Session::open(c.clone(), s.clone()).await.unwrap_or_else(|x| panic!("{e:?} clé {}", x.full())).databases().await.unwrap();
        s.ssh = "faux".into();
        assert!(Session::open(c.clone(), s.clone()).await.is_err());
        if std::env::var("SSH_AUTH_SOCK").is_ok() {
            c.ssh.auth = SshAuth::Agent;
            Session::open(c.clone(), s.clone()).await.unwrap_or_else(|x| panic!("{e:?} agent {}", x.full()));
            println!("{e:?} : agent SSH ok");
        }
        c.ssh.fingerprint = "SHA256:autre".into();
        // Une clé qui a changé n'est jamais proposée à l'acceptation.
        assert_eq!(Session::open(c, s).await.err().unwrap().kind, ErrKind::Ssh);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tls() {
    let Some(d) = net() else { return };
    let (mut c, s) = config(Engine::Postgres);
    c.host = "localhost".into();
    let tls = |m, ca: &str| Tls { mode: m, ca: format!("{d}/{ca}"), ..Default::default() };
    let on = async |c: &Connection, s: &Secrets| -> Result<String> { Ok(Session::open(c.clone(), s.clone()).await?.rows("postgres", "SELECT ssl::text FROM pg_stat_ssl WHERE pid = pg_backend_pid()").await?.1[0][0].str()) };
    c.tls = tls(TlsMode::VerifyFull, "ca.crt");
    assert_eq!(on(&c, &s).await.unwrap(), "true");
    c.tls = tls(TlsMode::VerifyFull, "autre.crt");
    assert!(on(&c, &s).await.is_err());
    c.tls = tls(TlsMode::VerifyFull, "ca.crt");
    c.host = "127.0.0.1".into();
    assert!(on(&c, &s).await.is_err(), "nom de serveur non vérifié");
    c.tls = tls(TlsMode::VerifyCa, "ca.crt");
    assert_eq!(on(&c, &s).await.unwrap(), "true");
    c.tls.mode = TlsMode::Disable;
    assert_eq!(on(&c, &s).await.unwrap(), "false");
    // Certificat client, sans mot de passe.
    c.host = "localhost".into();
    c.user = "certuser".into();
    c.tls = Tls { cert: format!("{d}/certuser.crt"), key: format!("{d}/certuser.key"), ..tls(TlsMode::VerifyFull, "ca.crt") };
    assert_eq!(on(&c, &Secrets::default()).await.unwrap(), "true");
    c.tls.cert.clear();
    c.tls.key.clear();
    assert!(on(&c, &Secrets::default()).await.is_err());
}
