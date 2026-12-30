//! Erreurs : message d'origine du serveur, précédé d'une explication simple (ERG-04).

use crate::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    Auth,
    Network,
    Tls,
    Ssh,
    /// Clé d'hôte SSH inconnue ; le message contient l'empreinte.
    SshHostKey,
    Syntax,
    NotFound,
    Denied,
    Constraint,
    ReadOnly,
    Cancelled,
    Timeout,
    Conflict,
    Unsupported,
    Invalid,
    Io,
    Other,
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub kind: ErrKind,
    pub message: String,
    pub code: Option<String>,
    /// Position de l'erreur dans l'instruction, en octets.
    pub position: Option<usize>,
    /// Ligne (à partir de 1) quand le serveur ne donne pas mieux.
    pub line: Option<u32>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(kind: ErrKind, message: impl Into<String>) -> Self {
        Error { kind, message: message.into(), code: None, position: None, line: None }
    }
    pub fn invalid(m: impl Into<String>) -> Self {
        Self::new(ErrKind::Invalid, m)
    }
    pub fn unsupported(m: impl Into<String>) -> Self {
        Self::new(ErrKind::Unsupported, m)
    }
    pub fn cancelled() -> Self {
        Self::new(ErrKind::Cancelled, tr("Requête annulée", "Query cancelled"))
    }

    /// Explication en langage courant, dans la langue de l'interface.
    pub fn explain(&self) -> &'static str {
        match self.kind {
            ErrKind::Auth => tr("Le serveur a refusé l'identifiant ou le mot de passe.", "The server rejected the user name or password."),
            ErrKind::Network => tr("Le serveur est injoignable ou la liaison a été coupée. Vérifiez l'adresse, le port et le pare-feu.", "The server is unreachable or the link was dropped. Check the address, port and firewall."),
            ErrKind::Tls => tr("La liaison chiffrée n'a pas pu être établie. Vérifiez le mode TLS et les certificats.", "The encrypted link could not be established. Check the TLS mode and certificates."),
            ErrKind::Ssh => tr("Le tunnel SSH n'a pas pu être ouvert.", "The SSH tunnel could not be opened."),
            ErrKind::SshHostKey => tr("Ce serveur SSH n'est pas encore connu. Vérifiez son empreinte avant de l'accepter.", "This SSH server is not known yet. Check its fingerprint before accepting it."),
            ErrKind::Syntax => tr("La requête contient une erreur de syntaxe.", "The query has a syntax error."),
            ErrKind::NotFound => tr("Un objet cité dans la requête n'existe pas, ou n'est pas visible avec ce compte.", "An object used in the query does not exist, or is not visible to this account."),
            ErrKind::Denied => tr("Ce compte n'a pas le droit de faire cette opération.", "This account is not allowed to do this."),
            ErrKind::Constraint => tr("La valeur ne respecte pas une règle de la base (clé, unicité, valeur obligatoire…).", "The value breaks a database rule (key, uniqueness, required value…)."),
            ErrKind::ReadOnly => tr("Cette connexion est en lecture seule : l'écriture est bloquée.", "This connection is read-only: writing is blocked."),
            ErrKind::Cancelled => tr("La requête a été annulée.", "The query was cancelled."),
            ErrKind::Timeout => tr("Le délai d'attente est dépassé.", "The operation timed out."),
            ErrKind::Conflict => tr("La ligne a changé ou disparu depuis sa lecture. Rien n'a été écrit.", "The row changed or disappeared since it was read. Nothing was written."),
            ErrKind::Unsupported => tr("Cette fonction n'existe pas pour ce moteur.", "This feature does not exist for this engine."),
            ErrKind::Invalid => tr("La saisie n'est pas valide.", "The input is not valid."),
            ErrKind::Io => tr("Le fichier n'a pas pu être lu ou écrit.", "The file could not be read or written."),
            ErrKind::Other => tr("Le serveur a signalé une erreur.", "The server reported an error."),
        }
    }

    pub fn full(&self) -> String {
        let code = self.code.as_deref().map(|c| format!(" [{c}]")).unwrap_or_default();
        format!("{}\n{}{}", self.explain(), self.message, code)
    }
}

fn from_code(code: &str) -> ErrKind {
    match code {
        "28P01" | "28000" => ErrKind::Auth,
        "42601" => ErrKind::Syntax,
        "42P01" | "42703" | "42883" | "3D000" | "3F000" | "42704" => ErrKind::NotFound,
        "42501" => ErrKind::Denied,
        "57014" => ErrKind::Cancelled,
        "25006" => ErrKind::ReadOnly,
        "57P01" | "57P03" => ErrKind::Network,
        c if c.starts_with("23") => ErrKind::Constraint,
        _ => ErrKind::Other,
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::Database(d) => {
                let mut err = Error::new(ErrKind::Other, d.message());
                err.code = d.code().map(|c| c.into_owned());
                if let Some(pg) = d.try_downcast_ref::<sqlx::postgres::PgDatabaseError>() {
                    err.kind = from_code(pg.code());
                    if let Some(x) = pg.detail() {
                        err.message += &format!("\n{x}");
                    }
                    if let Some(x) = pg.hint() {
                        err.message += &format!("\n{x}");
                    }
                    if let Some(sqlx::postgres::PgErrorPosition::Original(p)) = pg.position() {
                        // Caractères à partir de 1 ; converti en octets par le pilote.
                        err.position = Some(p.saturating_sub(1));
                    }
                } else if let Some(my) = d.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
                    err.code = Some(my.number().to_string());
                    err.kind = match my.number() {
                        1045 | 1698 => ErrKind::Auth,
                        1064 | 1149 => ErrKind::Syntax,
                        1146 | 1049 | 1054 | 1305 | 1051 => ErrKind::NotFound,
                        1142 | 1143 | 1044 | 1227 | 1370 => ErrKind::Denied,
                        1048 | 1062 | 1216 | 1217 | 1364 | 1451 | 1452 | 3819 | 1406 | 1264 | 1366 => ErrKind::Constraint,
                        1317 | 3024 => ErrKind::Cancelled,
                        1792 | 1290 | 1836 => ErrKind::ReadOnly,
                        1205 => ErrKind::Timeout,
                        _ => ErrKind::Other,
                    };
                    if let Some(i) = err.message.rfind(" at line ") {
                        err.line = err.message[i + 9..].trim().parse().ok();
                    }
                }
                err
            }
            sqlx::Error::Protocol(m) if m.contains("GSSAPI") => Error::new(ErrKind::Auth, format!("{}\n{m}", tr("Kerberos : pas de ticket utilisable. Ouvrez une session du domaine, et vérifiez que l'adresse du serveur est bien son nom complet dans le domaine.", "Kerberos: no usable ticket. Sign in to the domain, and check that the server address is its full domain name."))),
            sqlx::Error::Tls(e) => Error::new(ErrKind::Tls, chain(&*e)),
            sqlx::Error::Io(e) => Error::new(ErrKind::Network, e.to_string()),
            sqlx::Error::PoolTimedOut => Error::new(ErrKind::Timeout, "timeout"),
            e => Error::new(ErrKind::Other, e.to_string()),
        }
    }
}

fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut c = e.source();
    while let Some(x) = c {
        s += &format!(" : {x}");
        c = x.source();
    }
    s
}

impl From<tiberius::error::Error> for Error {
    fn from(e: tiberius::error::Error) -> Self {
        use tiberius::error::Error as T;
        match &e {
            T::Server(t) => {
                let mut err = Error::new(
                    match t.code() {
                        18456 | 18452 | 4060 => ErrKind::Auth,
                        102 | 156 | 105 | 319 | 170 => ErrKind::Syntax,
                        208 | 207 | 2812 | 911 | 3701 | 4121 => ErrKind::NotFound,
                        229 | 230 | 262 | 916 | 297 | 300 => ErrKind::Denied,
                        515 | 547 | 2601 | 2627 | 2628 | 8152 | 220 | 245 | 8114 => ErrKind::Constraint,
                        3906 => ErrKind::ReadOnly,
                        1222 => ErrKind::Timeout,
                        _ => ErrKind::Other,
                    },
                    t.message(),
                );
                err.code = Some(t.code().to_string());
                err.line = Some(t.line());
                err
            }
            T::Io { .. } => Error::new(ErrKind::Network, e.to_string()),
            T::Tls(_) => Error::new(ErrKind::Tls, e.to_string()),
            _ => Error::new(ErrKind::Other, e.to_string()),
        }
    }
}

impl From<mongodb::error::Error> for Error {
    fn from(e: mongodb::error::Error) -> Self {
        use mongodb::error::ErrorKind as K;
        let (kind, code) = match e.kind.as_ref() {
            K::Authentication { .. } => (ErrKind::Auth, None),
            K::ServerSelection { .. } | K::DnsResolve { .. } | K::ConnectionPoolCleared { .. } => (ErrKind::Network, None),
            K::Io(_) => (ErrKind::Network, None),
            K::InvalidTlsConfig { .. } => (ErrKind::Tls, None),
            K::InvalidArgument { .. } => (ErrKind::Invalid, None),
            K::Command(c) => (
                match c.code {
                    18 => ErrKind::Auth,
                    13 => ErrKind::Denied,
                    26 | 59 => ErrKind::NotFound,
                    9 | 40324 | 2 | 14 => ErrKind::Syntax,
                    11601 | 11600 => ErrKind::Cancelled,
                    50 => ErrKind::Timeout,
                    121 | 11000 => ErrKind::Constraint,
                    _ => ErrKind::Other,
                },
                Some(c.code.to_string()),
            ),
            K::Write(_) | K::InsertMany(_) | K::BulkWrite(_) => (ErrKind::Constraint, None),
            _ => (ErrKind::Other, None),
        };
        let message = match e.kind.as_ref() {
            K::Command(c) => c.message.clone(),
            k => k.to_string(),
        };
        Error { code, ..Error::new(kind, message) }
    }
}

macro_rules! from_err {
    ($($t:ty => $k:ident),* $(,)?) => { $(impl From<$t> for Error { fn from(e: $t) -> Self { Error::new(ErrKind::$k, e.to_string()) } })* };
}
from_err! {
    std::io::Error => Io,
    serde_json::Error => Invalid,
    rusqlite::Error => Io,
    russh::Error => Ssh,
    russh::keys::Error => Ssh,
    csv::Error => Invalid,
    calamine::Error => Invalid,
    rust_xlsxwriter::XlsxError => Io,
    parquet::errors::ParquetError => Invalid,
    quick_xml::Error => Invalid,
    url::ParseError => Invalid,
    reqwest::Error => Network,
    tokio::task::JoinError => Other,
    std::num::ParseIntError => Invalid,
    std::num::ParseFloatError => Invalid,
}
