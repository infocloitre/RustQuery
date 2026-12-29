//! Connexion Microsoft Entra ID par code d'appareil (CNX-09).
//! L'utilisateur ouvre une page, saisit un code ; le jeton obtenu sert de mot de passe.

use crate::config::Auth;
use crate::*;
use std::time::Duration;

/// Application publique « Azure CLI », prévue pour ce flux ; remplaçable dans la connexion.
const CLIENT: &str = "04b07795-8ddb-461a-bbee-02f9e1bf7b46";

#[derive(Clone, Debug)]
pub struct DeviceCode {
    pub url: String,
    pub user_code: String,
    device_code: String,
    interval: u64,
    expires: u64,
}

#[derive(Clone, Default)]
pub struct Token {
    pub access: String,
    pub refresh: String,
}

fn base(c: &Connection) -> String {
    let host = std::env::var("RUSTQUERY_ENTRA_HOST").unwrap_or("https://login.microsoftonline.com".into());
    format!("{host}/{}/oauth2/v2.0", if c.entra_tenant.is_empty() { "organizations" } else { &c.entra_tenant })
}
fn client(c: &Connection) -> &str {
    if c.entra_client.is_empty() { CLIENT } else { &c.entra_client }
}
fn scope(e: Engine) -> &'static str {
    match e {
        Engine::SqlServer => "https://database.windows.net/.default offline_access",
        _ => "https://ossrdbms-aad.database.windows.net/.default offline_access",
    }
}
fn net(e: reqwest::Error) -> Error {
    Error::new(ErrKind::Network, e.without_url().to_string())
}

async fn post(url: String, form: &[(&str, &str)]) -> Result<serde_json::Value> {
    init();
    let r = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().map_err(net)?.post(url).form(form).send().await.map_err(net)?;
    r.json().await.map_err(net)
}

pub async fn start(c: &Connection) -> Result<DeviceCode> {
    let v = post(format!("{}/devicecode", base(c)), &[("client_id", client(c)), ("scope", scope(c.engine))]).await?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    if s("device_code").is_empty() {
        return Err(Error::new(ErrKind::Auth, s("error_description")));
    }
    Ok(DeviceCode { url: s("verification_uri"), user_code: s("user_code"), device_code: s("device_code"), interval: v["interval"].as_u64().unwrap_or(5), expires: v["expires_in"].as_u64().unwrap_or(900) })
}

/// Attend que l'utilisateur ait validé le code.
pub async fn wait(c: &Connection, d: &DeviceCode, cancel: &CancellationToken) -> Result<Token> {
    let end = std::time::Instant::now() + Duration::from_secs(d.expires);
    let mut pause = d.interval;
    while std::time::Instant::now() < end {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(pause)) => {}
            _ = cancel.cancelled() => return Err(Error::cancelled()),
        }
        let v = post(format!("{}/token", base(c)), &[("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("client_id", client(c)), ("device_code", &d.device_code)]).await?;
        match v["error"].as_str() {
            None => return Ok(token(&v)),
            Some("authorization_pending") => {}
            Some("slow_down") => pause += 5,
            Some(_) => return Err(Error::new(ErrKind::Auth, v["error_description"].as_str().unwrap_or("").to_string())),
        }
    }
    Err(Error::new(ErrKind::Timeout, d.user_code.clone()))
}

/// Renouvelle le jeton sans redemander de code.
pub async fn refresh(c: &Connection, refresh: &str) -> Result<Token> {
    let v = post(format!("{}/token", base(c)), &[("grant_type", "refresh_token"), ("client_id", client(c)), ("refresh_token", refresh), ("scope", scope(c.engine))]).await?;
    if let Some(e) = v["error_description"].as_str() {
        return Err(Error::new(ErrKind::Auth, e.to_string()));
    }
    Ok(token(&v))
}

/// Secrets prêts pour une connexion : avec Entra ID, le jeton gardé au coffre est renouvelé.
pub async fn secrets(v: &secrets::Vault, c: &Connection) -> Result<Secrets> {
    let get = |k: &str| v.get(&format!("{}/{k}", c.id)).unwrap_or_default();
    let mut s = Secrets { password: get("password"), ssh: get("ssh") };
    // Là où aucun coffre n'existe : application, ligne de commande et tâches planifiées.
    if s.password.is_empty() && c.auth == Auth::Password {
        s.password = std::env::var("RUSTQUERY_PASSWORD").unwrap_or_default();
    }
    if c.auth == Auth::Entra {
        let t = get("entra");
        if t.is_empty() {
            return Err(Error::new(ErrKind::Auth, tr("Connexion Entra ID à faire dans l'application", "Sign in to Entra ID in the application first")));
        }
        let n = refresh(c, &t).await?;
        s.password = n.access.clone();
        remember(v, c, &n)?;
    }
    Ok(s)
}

/// Garde le jeton de renouvellement au coffre, jamais le jeton d'accès.
pub fn remember(v: &secrets::Vault, c: &Connection, t: &Token) -> Result<()> {
    if t.refresh.is_empty() { Ok(()) } else { v.set(&format!("{}/entra", c.id), &t.refresh, c.save_password) }
}

fn token(v: &serde_json::Value) -> Token {
    Token { access: v["access_token"].as_str().unwrap_or("").into(), refresh: v["refresh_token"].as_str().unwrap_or("").into() }
}
