//! Description d'une connexion. Aucun secret n'y figure (SEC-01).

use crate::{Engine, Error, Result};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Env {
    #[default]
    None,
    Production,
    Test,
    Dev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    /// Identifiant et mot de passe du moteur.
    #[default]
    Password,
    /// Compte Windows de la session, ou ticket Kerberos.
    Integrated,
    Ldap,
    /// Microsoft Entra ID par code d'appareil.
    Entra,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Tls {
    pub mode: TlsMode,
    pub ca: String,
    pub cert: String,
    pub key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SshAuth {
    #[default]
    Password,
    Key,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ssh {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    pub key_path: String,
    /// Empreinte SHA256 acceptée par l'utilisateur.
    pub fingerprint: String,
}

impl Default for Ssh {
    fn default() -> Self {
        Ssh { enabled: false, host: String::new(), port: 22, user: String::new(), auth: SshAuth::Password, key_path: String::new(), fingerprint: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub engine: Engine,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: String,
    pub auth: Auth,
    pub tls: Tls,
    pub ssh: Ssh,
    pub group: String,
    /// Couleur `#rrggbb`, vide pour aucune.
    pub color: String,
    pub env: Env,
    pub read_only: bool,
    /// SQL Server : instance nommée. MongoDB : base d'authentification.
    pub instance: String,
    pub auth_source: String,
    pub replica_set: String,
    pub srv: bool,
    /// Taille de l'échantillon de documents MongoDB.
    pub sample_size: u32,
    pub entra_tenant: String,
    pub entra_client: String,
    pub save_password: bool,
}

impl Default for Connection {
    fn default() -> Self {
        Connection {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            engine: Engine::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: String::new(),
            database: String::new(),
            auth: Auth::Password,
            tls: Tls::default(),
            ssh: Ssh::default(),
            group: String::new(),
            color: String::new(),
            env: Env::None,
            read_only: false,
            instance: String::new(),
            auth_source: String::new(),
            replica_set: String::new(),
            srv: false,
            sample_size: 200,
            entra_tenant: String::new(),
            entra_client: String::new(),
            save_password: true,
        }
    }
}

/// Secrets d'une connexion, gardés dans le coffre du système.
#[derive(Clone, Default, PartialEq)]
pub struct Secrets {
    pub password: String,
    pub ssh: String,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secrets(***)")
    }
}

impl Connection {
    pub fn new(engine: Engine) -> Self {
        Connection { engine, port: engine.default_port(), ..Default::default() }
    }

    /// Copie avec un nouvel identifiant.
    pub fn duplicate(&self) -> Self {
        let mut c = self.clone();
        c.id = uuid::Uuid::new_v4().to_string();
        c.name = format!("{} {}", self.name, crate::tr("(copie)", "(copy)"));
        c
    }

    pub fn label(&self) -> String {
        if self.name.is_empty() {
            format!("{} · {}", self.engine.label(), self.host)
        } else {
            self.name.clone()
        }
    }

    /// Lit une URI, une chaîne JDBC ou une chaîne ADO, et renvoie aussi le mot de passe.
    pub fn from_uri(uri: &str) -> Result<(Connection, Secrets)> {
        let uri = uri.trim();
        let uri = uri.strip_prefix("jdbc:").unwrap_or(uri);
        let bad = || Error::invalid(crate::tr("URI non reconnue", "Unrecognized URI"));
        if let Some(rest) = uri.strip_prefix("sqlserver://").or_else(|| uri.strip_prefix("mssql://")) {
            if !rest.contains('@') || rest.contains(";") {
                return ado(rest, true);
            }
        }
        if !uri.contains("://") {
            return if uri.contains('=') { ado(uri, false) } else { Err(bad()) };
        }
        let (scheme, rest) = uri.split_once("://").ok_or_else(bad)?;
        let (engine, srv) = match scheme {
            "postgres" | "postgresql" => (Engine::Postgres, false),
            "mysql" | "mariadb" => (Engine::MySql, false),
            "mssql" | "sqlserver" => (Engine::SqlServer, false),
            "mongodb" => (Engine::Mongo, false),
            "mongodb+srv" => (Engine::Mongo, true),
            _ => return Err(bad()),
        };
        let dec = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
        let mut c = Connection::new(engine);
        let mut s = Secrets::default();
        c.srv = srv;
        let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (auth, db) = main.split_once('/').unwrap_or((main, ""));
        let hosts = match auth.rsplit_once('@') {
            Some((cred, h)) => {
                let (u, p) = cred.split_once(':').unwrap_or((cred, ""));
                c.user = dec(u);
                s.password = dec(p);
                h
            }
            None => auth,
        };
        c.database = dec(db);
        if hosts.contains(',') {
            c.host = hosts.to_string(); // jeu de réplicas MongoDB
        } else if let Some((h, p)) = hosts.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty()) {
            c.host = h.trim_matches(['[', ']']).to_string();
            c.port = p.parse().map_err(|_| bad())?;
        } else {
            c.host = hosts.trim_matches(['[', ']']).to_string();
        }
        if c.host.is_empty() {
            c.host = "localhost".into();
        }
        for (k, v) in query.split('&').filter_map(|p| p.split_once('=')) {
            let v = dec(v);
            match k.to_ascii_lowercase().replace('_', "-").as_str() {
                "sslmode" | "ssl-mode" => {
                    c.tls.mode = match v.to_ascii_lowercase().replace('_', "-").as_str() {
                        "disable" | "disabled" => TlsMode::Disable,
                        "require" | "required" => TlsMode::Require,
                        "verify-ca" => TlsMode::VerifyCa,
                        "verify-full" | "verify-identity" => TlsMode::VerifyFull,
                        _ => TlsMode::Prefer,
                    }
                }
                "tls" | "ssl" | "encrypt" => c.tls.mode = if v == "true" { TlsMode::VerifyFull } else { TlsMode::Disable },
                "sslrootcert" | "ssl-ca" | "tlscafile" => c.tls.ca = v,
                "sslcert" | "ssl-cert" | "tlscertificatekeyfile" => c.tls.cert = v,
                "sslkey" | "ssl-key" => c.tls.key = v,
                "authsource" => c.auth_source = v,
                "replicaset" => c.replica_set = v,
                "authmechanism" if v == "PLAIN" => c.auth = Auth::Ldap,
                "authmechanism" if v == "GSSAPI" => c.auth = Auth::Integrated,
                _ => {}
            }
        }
        if srv && !query.contains("tls=") {
            c.tls.mode = TlsMode::VerifyFull;
        }
        if c.user.is_empty() && engine == Engine::Mongo {
            c.auth = Auth::None;
        }
        c.name = format!("{}{}", c.host.split(',').next().unwrap_or(""), if c.database.is_empty() { String::new() } else { format!("/{}", c.database) });
        Ok((c, s))
    }

    /// Règle CNX-06 : la production s'ouvre en lecture seule par défaut.
    pub fn set_env(&mut self, env: Env) {
        if env == Env::Production && self.env != Env::Production {
            self.read_only = true;
        }
        self.env = env;
    }
}

fn ado(s: &str, jdbc: bool) -> Result<(Connection, Secrets)> {
    let mut c = Connection::new(Engine::SqlServer);
    let mut sec = Secrets::default();
    let mut parts = s.split(';');
    let host = |c: &mut Connection, v: &str| {
        let v = v.trim().trim_start_matches("tcp:");
        let (h, p) = v.rsplit_once([',', ':']).unwrap_or((v, ""));
        let (h, inst) = h.split_once('\\').unwrap_or((h, ""));
        c.host = if matches!(h, "." | "(local)") { "localhost".into() } else { h.to_string() };
        c.instance = inst.to_string();
        if let Ok(p) = p.parse() {
            c.port = p;
        }
    };
    if jdbc {
        host(&mut c, parts.next().unwrap_or("").trim_end_matches('/'));
    }
    let mut encrypt = None;
    let mut trust = false;
    for (k, v) in parts.filter_map(|p| p.split_once('=')) {
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "server" | "data source" | "address" | "servername" => host(&mut c, v),
            "database" | "initial catalog" | "databasename" => c.database = v.into(),
            "user" | "user id" | "uid" | "username" => c.user = v.into(),
            "password" | "pwd" => sec.password = v.into(),
            "integrated security" | "trusted_connection" | "integratedsecurity" => {
                if matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "sspi") {
                    c.auth = Auth::Integrated;
                }
            }
            "encrypt" => encrypt = Some(!matches!(v.to_ascii_lowercase().as_str(), "false" | "no" | "optional")),
            "trustservercertificate" => trust = matches!(v.to_ascii_lowercase().as_str(), "true" | "yes"),
            _ => {}
        }
    }
    c.tls.mode = match (encrypt, trust) {
        (Some(false), _) => TlsMode::Disable,
        (Some(true), false) => TlsMode::VerifyFull,
        (Some(true), true) => TlsMode::Require,
        _ => TlsMode::Prefer,
    };
    c.name = c.host.clone();
    Ok((c, sec))
}

/// Export des connexions, sans mots de passe (CNX-07).
#[derive(Serialize, Deserialize)]
pub struct ExportFile {
    pub format: String,
    pub version: u32,
    pub connections: Vec<Connection>,
}

pub fn export_connections(list: &[Connection]) -> Result<String> {
    Ok(serde_json::to_string_pretty(&ExportFile { format: "rustquery-connections".into(), version: 1, connections: list.to_vec() })?)
}

pub fn import_connections(text: &str) -> Result<Vec<Connection>> {
    let mut f: ExportFile = serde_json::from_str(text)?;
    if f.format != "rustquery-connections" {
        return Err(Error::invalid(crate::tr("Ce fichier ne contient pas de connexions RustQuery", "This file does not contain RustQuery connections")));
    }
    for c in &mut f.connections {
        c.id = uuid::Uuid::new_v4().to_string();
    }
    Ok(f.connections)
}

/// Import d'un export Navicat `.ncx` (CNX-08). Les mots de passe ne sont pas repris.
/// Renvoie aussi le nom des connexions ignorées (moteur non géré).
pub fn import_navicat(xml: &str) -> Result<(Vec<Connection>, Vec<String>)> {
    use quick_xml::events::Event;
    let mut r = quick_xml::Reader::from_str(xml);
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    loop {
        match r.read_event()? {
            Event::Eof => break,
            Event::Empty(e) | Event::Start(e) if e.name().as_ref().eq_ignore_ascii_case("Connection") => {
                let mut a = std::collections::HashMap::new();
                for at in e.attributes().flatten() {
                    let k = at.key.as_ref().to_ascii_lowercase();
                    let raw = at.value.to_string();
                    a.insert(k, quick_xml::escape::unescape(&raw).map(|v| v.into_owned()).unwrap_or(raw));
                }
                let g = |k: &str| a.get(k).cloned().unwrap_or_default();
                let yes = |k: &str| matches!(g(k).to_ascii_lowercase().as_str(), "true" | "1");
                let name = g("connectionname");
                let engine = match g("conntype").to_ascii_uppercase().as_str() {
                    "POSTGRESQL" => Engine::Postgres,
                    "MYSQL" | "MARIADB" => Engine::MySql,
                    "SQLSERVER" | "MSSQL" => Engine::SqlServer,
                    "MONGODB" => Engine::Mongo,
                    _ => {
                        skipped.push(name);
                        continue;
                    }
                };
                let mut c = Connection::new(engine);
                c.name = name;
                let host = g("host");
                let (h, inst) = host.split_once('\\').unwrap_or((&host, ""));
                c.instance = inst.into();
                if let Some((h, p)) = h.split_once(',').filter(|_| engine == Engine::SqlServer) {
                    c.host = h.into();
                    c.port = p.trim().parse().unwrap_or(c.port);
                } else {
                    c.host = h.into();
                }
                if let Ok(p) = g("port").parse() {
                    c.port = p;
                }
                c.user = g("username");
                c.database = g("database");
                if engine == Engine::SqlServer && g("mssqlauthenmode").to_ascii_lowercase().contains("windows") {
                    c.auth = Auth::Integrated;
                }
                if engine == Engine::Mongo {
                    c.auth_source = g("authsource");
                    if c.user.is_empty() {
                        c.auth = Auth::None;
                    }
                }
                if yes("ssl") {
                    c.tls = Tls { mode: if g("ssl_cacert").is_empty() { TlsMode::Require } else { TlsMode::VerifyCa }, ca: g("ssl_cacert"), cert: g("ssl_clientcert"), key: g("ssl_clientkey") };
                }
                if yes("ssh") {
                    c.ssh = Ssh {
                        enabled: true,
                        host: g("ssh_host"),
                        port: g("ssh_port").parse().unwrap_or(22),
                        user: g("ssh_username"),
                        auth: if g("ssh_authenmethod").to_ascii_uppercase().contains("KEY") { SshAuth::Key } else { SshAuth::Password },
                        key_path: g("ssh_privatekey"),
                        fingerprint: String::new(),
                    };
                }
                out.push(c);
            }
            _ => {}
        }
    }
    Ok((out, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uris() {
        let (c, s) = Connection::from_uri("postgres://jo%40x:p%3Aw@db.local:5433/ventes?sslmode=verify-full").unwrap();
        assert_eq!((c.user.as_str(), s.password.as_str(), c.host.as_str(), c.port, c.database.as_str()), ("jo@x", "p:w", "db.local", 5433, "ventes"));
        assert_eq!(c.tls.mode, TlsMode::VerifyFull);
        let (c, _) = Connection::from_uri("jdbc:sqlserver://srv:1444;databaseName=paie;user=sa;password=x;encrypt=false").unwrap();
        assert_eq!((c.port, c.database.as_str(), c.tls.mode), (1444, "paie", TlsMode::Disable));
        let (c, _) = Connection::from_uri("Server=.\\SQLEXPRESS;Database=a;Trusted_Connection=True").unwrap();
        assert_eq!((c.instance.as_str(), c.auth), ("SQLEXPRESS", Auth::Integrated));
        let (c, _) = Connection::from_uri("mongodb://u:p@a:1,b:2/logs?replicaSet=rs0").unwrap();
        assert_eq!((c.host.as_str(), c.replica_set.as_str()), ("a:1,b:2", "rs0"));
        assert!(Connection::from_uri("oracle://x").is_err());
    }
    #[test]
    fn navicat() {
        let x = r#"<?xml version="1.0"?><Connections Ver="1.5"><Connection ConnectionName="Prod &amp; co" ConnType="POSTGRESQL" Host="h" Port="5432" UserName="u" Password="AB12" SSH="true" SSH_Host="b" SSH_Port="2222" SSH_UserName="t" SSH_AuthenMethod="PUBLICKEY"/><Connection ConnectionName="o" ConnType="ORACLE"/></Connections>"#;
        let (c, s) = import_navicat(x).unwrap();
        assert_eq!((c.len(), c[0].name.as_str(), c[0].ssh.port, s.len()), (1, "Prod & co", 2222, 1));
        let e = export_connections(&c).unwrap();
        assert!(!e.contains("AB12"));
        assert_eq!(import_connections(&e).unwrap()[0].name, "Prod & co");
    }
    #[test]
    fn production_lecture_seule() {
        let mut c = Connection::default();
        c.set_env(Env::Production);
        assert!(c.read_only);
    }
}
