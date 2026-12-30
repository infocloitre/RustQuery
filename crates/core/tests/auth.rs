//! Authentification d'entreprise contre de vrais serveurs (CNX-09) : voir tests/docker/auth/compose.yml.
//! Sans RQ_AUTH, ces tests ne font rien et le disent.

use rustquery_core::config::{Auth, TlsMode};
use rustquery_core::*;

fn on() -> bool {
    init();
    let on = std::env::var("RQ_AUTH").is_ok();
    if !on {
        println!("RQ_AUTH absent : Kerberos et LDAP non testés");
    }
    on
}

fn conn(uri: &str, auth: Auth, tls: TlsMode) -> Connection {
    let (mut c, _) = Connection::from_uri(uri).unwrap();
    c.auth = auth;
    c.tls.mode = tls;
    c
}

/// Ouvre, puis demande au serveur qui est connecté.
async fn who(c: &Connection, password: &str) -> Result<String> {
    let s = Session::open(c.clone(), Secrets { password: password.into(), ..Default::default() }).await?;
    let sql = match c.engine {
        Engine::Postgres => "SELECT current_user::text",
        Engine::MySql => "SELECT CURRENT_USER()",
        _ => "db.runCommand({connectionStatus: 1})",
    };
    let r = s.rows(&c.database, sql).await?.1;
    Ok(r[0].iter().map(|v| v.str()).collect::<Vec<_>>().join(" "))
}

/// Sauvegarde puis restauration avec les outils officiels, sous la même identité.
async fn dump(c: &Connection, password: &str) {
    let tools = std::env::var("RQ_TOOLS").unwrap_or_default();
    if backup::find_tool(backup::tool_name(c.engine, false), &tools).is_none() {
        assert!(std::env::var("CI").is_err(), "outil absent : {}", backup::tool_name(c.engine, false));
        return println!("{:?} : outil absent, sauvegarde non testée", c.engine);
    }
    let sec = Secrets { password: password.into(), ..Default::default() };
    let o = backup::Options { tools, clean: true, ..Default::default() };
    let dir = std::env::temp_dir().join(format!("rq-auth-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("sauvegarde").display().to_string();
    let log = |m: &str| println!("  {m}");
    let k = Default::default();
    if c.engine == Engine::Mongo {
        let s = Session::open(c.clone(), sec.clone()).await.unwrap();
        for q in ["db.essai.drop()", "db.essai.insertMany([{n: 1}, {n: 2}])"] {
            s.rows("rq_auth", q).await.unwrap_or_else(|e| panic!("{q} : {}", e.full()));
        }
        backup::backup(c, &sec, "rq_auth", &f, &o, &log, &k).await.unwrap_or_else(|e| panic!("{}", e.full()));
        s.rows("rq_auth", "db.essai.drop()").await.unwrap();
        backup::restore(c, &sec, "rq_auth", &f, &o, &log, &k).await.unwrap_or_else(|e| panic!("{}", e.full()));
        assert_eq!(s.rows("rq_auth", "db.essai.find()").await.unwrap().1.len(), 2);
    } else {
        backup::backup(c, &sec, "postgres", &f, &o, &log, &k).await.unwrap_or_else(|e| panic!("{}", e.full()));
        assert!(std::fs::metadata(&f).unwrap().len() > 0);
    }
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn ldap() {
    if !on() {
        return;
    }
    for (uri, tls, name) in [
        ("postgres://alice_ldap@localhost:55433/postgres", TlsMode::Prefer, "alice_ldap"),
        ("mysql://alice@localhost:53307/mysql", TlsMode::Require, "alice@%"),
        ("mongodb://alice@localhost:57018/test", TlsMode::Require, "alice"),
    ] {
        let mut c = conn(uri, Auth::Ldap, tls);
        let w = who(&c, "Annuaire1!").await.unwrap_or_else(|e| panic!("{uri} : {}", e.full()));
        assert!(w.contains(name), "{uri} : {w}");
        let e = who(&c, "faux").await.unwrap_err();
        assert_eq!(e.kind, ErrKind::Auth, "{uri} : {}", e.full());
        if c.engine == Engine::Mongo {
            dump(&c, "Annuaire1!").await;
        }
        if c.engine != Engine::Postgres {
            // Le mot de passe de l'annuaire ne part jamais sur une liaison en clair.
            c.tls.mode = TlsMode::Prefer;
            assert_eq!(who(&c, "Annuaire1!").await.unwrap_err().kind, ErrKind::Tls);
        }
    }
}

#[cfg(any(windows, feature = "kerberos"))]
#[tokio::test(flavor = "multi_thread")]
async fn kerberos() {
    if !on() {
        return;
    }
    let uris = std::env::var("RQ_KRB").unwrap_or("postgres://alice@localhost:55433/postgres mongodb://alice%40RQ.TEST@localhost:57018/test".into());
    let all: Vec<_> = uris.split_whitespace().map(|u| conn(u, Auth::Integrated, if u.starts_with("mongodb") { TlsMode::Require } else { TlsMode::Prefer })).collect();
    // Sous Windows, le ticket vient de la session : le refus se vérifie depuis une session hors du domaine.
    if std::env::var("RQ_SANS_TICKET").is_ok() {
        for c in &all {
            let e = who(c, "").await.expect_err("ouvert sans ticket");
            // Un serveur éteint ne prouverait rien.
            assert_eq!(e.kind, ErrKind::Auth, "{:?} : {}", c.engine, e.full());
            println!("{:?} refuse sans ticket : {}", c.engine, e.full());
        }
        return;
    }
    for c in &all {
        // Aucun mot de passe : seul le ticket de la session ouvre la porte.
        let w = who(c, "").await.unwrap_or_else(|e| panic!("{:?} : {}", c.engine, e.full()));
        assert!(w.contains("alice"), "{w}");
        dump(c, "").await;
    }
    if cfg!(windows) {
        return println!("ouvert avec le ticket de la session");
    }
    std::env::set_var("KRB5CCNAME", "FILE:/nonexistent");
    for c in &all {
        let e = who(c, "").await.expect_err("ouvert sans ticket");
        assert_eq!(e.kind, ErrKind::Auth, "{:?} : {}", c.engine, e.full());
    }
}

/// SQL Server avec le compte Windows de la session, puis un compte Windows nommé (CNX-04).
/// RQ_MSSQL_WIN : serveur, par exemple `localhost\SQLEXPRESS`. RQ_WIN_USER : `MACHINE\compte:mot de passe`.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn compte_windows() {
    init();
    let Ok(server) = std::env::var("RQ_MSSQL_WIN") else { return println!("RQ_MSSQL_WIN absent : compte Windows non testé") };
    let mut c = Connection::new(Engine::SqlServer);
    c.auth = Auth::Integrated;
    match server.split_once('\\') {
        Some((h, i)) => (c.host, c.instance) = (h.into(), i.into()),
        None => c.host = server,
    }
    let me = |s: std::sync::Arc<Session>| async move { s.rows("master", "SELECT SUSER_SNAME()").await.unwrap().1[0][0].str() };
    let s = Session::open(c.clone(), Secrets::default()).await.unwrap_or_else(|e| panic!("{}", e.full()));
    let who = me(s.clone()).await;
    assert!(who.to_lowercase().ends_with(&std::env::var("USERNAME").unwrap().to_lowercase()), "{who}");
    println!("compte de la session : {who}");

    let Ok(v) = std::env::var("RQ_WIN_USER") else { return };
    let (user, password) = v.split_once(':').unwrap();
    s.connect("master").await.unwrap().exec(format!("IF SUSER_ID('{user}') IS NULL CREATE LOGIN [{user}] FROM WINDOWS").into()).await.unwrap();
    c.auth = Auth::Password;
    c.user = user.into();
    let open = |p: &str| Session::open(c.clone(), Secrets { password: p.into(), ..Default::default() });
    assert!(me(open(password).await.unwrap_or_else(|e| panic!("{}", e.full()))).await.eq_ignore_ascii_case(user));
    assert_eq!(open("faux").await.err().unwrap().kind, ErrKind::Auth);
}

/// Le vrai service de Microsoft accepte les demandes de l'application. Aller plus loin exige un compte.
#[tokio::test(flavor = "multi_thread")]
async fn entra_microsoft() {
    init();
    if std::env::var("RQ_ENTRA").is_err() {
        return println!("RQ_ENTRA absent : service de Microsoft non appelé");
    }
    for e in [Engine::SqlServer, Engine::Postgres, Engine::MySql] {
        let c = Connection { auth: Auth::Entra, ..Connection::new(e) };
        let d = entra::start(&c).await.unwrap_or_else(|x| panic!("{e:?} : {}", x.full()));
        assert!(!d.user_code.is_empty() && d.url.starts_with("https://"), "{d:?}");
        println!("{e:?} : code reçu, à saisir sur {}", d.url);
        // Tant que personne n'a saisi le code, Microsoft répond « en attente » et l'application patiente.
        let k = CancellationToken::new();
        let k2 = k.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            k2.cancel();
        });
        assert_eq!(entra::wait(&c, &d, &k).await.err().unwrap().kind, ErrKind::Cancelled);
        let x = entra::refresh(&c, "faux").await.err().unwrap();
        assert_eq!(x.kind, ErrKind::Auth);
        assert!(x.message.contains("AADSTS"), "{}", x.message);
    }
}

/// Le jeton ne part que sur une liaison chiffrée.
#[tokio::test(flavor = "multi_thread")]
async fn entra_exige_tls() {
    init();
    for e in [Engine::SqlServer, Engine::Postgres, Engine::MySql] {
        for m in [TlsMode::Disable, TlsMode::Prefer] {
            let mut c = Connection { auth: Auth::Entra, ..Connection::new(e) };
            c.tls.mode = m;
            let x = Session::open(c, Secrets { password: "jeton".into(), ..Default::default() }).await.err().expect("jeton envoyé en clair");
            assert_eq!(x.kind, ErrKind::Tls, "{e:?} : {}", x.full());
        }
    }
}
