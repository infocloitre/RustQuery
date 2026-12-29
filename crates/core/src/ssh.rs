//! Tunnel SSH (CNX-03) : un port local relayé vers le serveur, ou un proxy
//! SOCKS5 local pour MongoDB, dont le pilote découvre lui-même les nœuds.

use crate::config::{Ssh, SshAuth};
use crate::{tr, ErrKind, Error, Result};
use russh::client::{self, Handle};
use russh::keys::agent::client::AgentClient;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct Client {
    host: String,
    port: u16,
    accepted: String,
    seen: Arc<Mutex<Option<Error>>>,
}

fn fingerprint(k: &PublicKey) -> String {
    k.fingerprint(HashAlg::Sha256).to_string()
}

impl client::Handler for Client {
    type Error = russh::Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        let fp = fingerprint(key);
        if fp == self.accepted {
            return Ok(true);
        }
        let changed = match russh::keys::check_known_hosts(&self.host, self.port, key) {
            Ok(true) => return Ok(true),
            Ok(false) => !self.accepted.is_empty(),
            Err(russh::keys::Error::KeyChanged { .. }) => true,
            Err(_) => !self.accepted.is_empty(),
        };
        let e = if changed {
            Error::new(ErrKind::Ssh, format!("{} {fp}", tr("La clé du serveur SSH a changé. Possible interception. Nouvelle empreinte :", "The SSH server key has changed. Possible interception. New fingerprint:")))
        } else {
            Error::new(ErrKind::SshHostKey, fp)
        };
        *self.seen.lock().unwrap() = Some(e);
        Ok(false)
    }
}

pub struct Tunnel {
    pub port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn open(cfg: &Ssh, secret: &str) -> Result<Handle<Client>> {
    let seen = Arc::new(Mutex::new(None));
    let mut conf = client::Config::default();
    conf.keepalive_interval = Some(std::time::Duration::from_secs(30));
    conf.nodelay = true;
    let conf = Arc::new(conf);
    let h = Client { host: cfg.host.clone(), port: cfg.port, accepted: cfg.fingerprint.clone(), seen: seen.clone() };
    let conn = tokio::time::timeout(std::time::Duration::from_secs(15), client::connect(conf, (cfg.host.as_str(), cfg.port), h));
    let mut s = match conn.await {
        Err(_) => return Err(Error::new(ErrKind::Timeout, format!("SSH {}:{}", cfg.host, cfg.port))),
        Ok(Err(e)) => return Err(seen.lock().unwrap().take().unwrap_or_else(|| e.into())),
        Ok(Ok(s)) => s,
    };
    let ok = match cfg.auth {
        SshAuth::Password => {
            let mut ok = s.authenticate_password(&cfg.user, secret).await?.success();
            if !ok {
                // Certains serveurs n'acceptent que « keyboard-interactive ».
                use client::KeyboardInteractiveAuthResponse as K;
                if let Ok(mut r) = s.authenticate_keyboard_interactive_start(&cfg.user, None::<String>).await {
                    for _ in 0..4 {
                        match r {
                            K::Success => {
                                ok = true;
                                break;
                            }
                            K::InfoRequest { ref prompts, .. } => {
                                let a = prompts.iter().map(|_| secret.to_string()).collect();
                                match s.authenticate_keyboard_interactive_respond(a).await {
                                    Ok(x) => r = x,
                                    Err(_) => break,
                                }
                            }
                            _ => break,
                        }
                    }
                }
            }
            ok
        }
        SshAuth::Key => {
            let key = russh::keys::load_secret_key(&cfg.key_path, (!secret.is_empty()).then_some(secret))?;
            let hash = s.best_supported_rsa_hash().await?.flatten();
            s.authenticate_publickey(&cfg.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?.success()
        }
        SshAuth::Agent => agent(&mut s, &cfg.user).await?,
    };
    if ok {
        Ok(s)
    } else {
        Err(Error::new(ErrKind::Ssh, tr("Authentification SSH refusée", "SSH authentication rejected")))
    }
}

#[cfg(unix)]
async fn agent(s: &mut Handle<Client>, user: &str) -> Result<bool> {
    let mut a = AgentClient::connect_env().await?;
    try_agent(s, user, &mut a).await
}

/// Agent OpenSSH de Windows, puis Pageant.
#[cfg(windows)]
async fn agent(s: &mut Handle<Client>, user: &str) -> Result<bool> {
    if let Ok(mut a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
        if try_agent(s, user, &mut a).await.unwrap_or(false) {
            return Ok(true);
        }
    }
    let mut a = AgentClient::connect_pageant().await?;
    try_agent(s, user, &mut a).await
}

async fn try_agent<S>(s: &mut Handle<Client>, user: &str, a: &mut AgentClient<S>) -> Result<bool>
where
    S: russh::keys::agent::client::AgentStream + Send + Unpin + 'static,
{
    let hash = s.best_supported_rsa_hash().await?.flatten();
    for id in a.request_identities().await? {
        let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id else { continue };
        if let Ok(r) = s.authenticate_publickey_with(user, key, hash, a).await {
            if r.success() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

impl Tunnel {
    /// `target` : hôte et port vus depuis le serveur SSH ; `None` ouvre un proxy SOCKS5.
    pub async fn start(cfg: &Ssh, secret: &str, target: Option<(String, u16)>) -> Result<Tunnel> {
        let session = Arc::new(open(cfg, secret).await?);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(async move {
            while let Ok((sock, peer)) = listener.accept().await {
                let session = session.clone();
                let target = target.clone();
                tokio::spawn(async move {
                    let _ = relay(sock, peer.port(), &session, target).await;
                });
            }
        });
        Ok(Tunnel { port, task })
    }
}

async fn relay(mut sock: TcpStream, peer: u16, session: &Handle<Client>, target: Option<(String, u16)>) -> Result<()> {
    let socks = target.is_none();
    let (host, port) = match target {
        Some(t) => t,
        None => socks5(&mut sock).await?,
    };
    let ch = session.channel_open_direct_tcpip(host, port as u32, "127.0.0.1", peer as u32).await;
    if socks {
        let code = if ch.is_ok() { 0 } else { 5 };
        sock.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    }
    let mut stream = ch?.into_stream();
    tokio::io::copy_bidirectional(&mut sock, &mut stream).await?;
    Ok(())
}

async fn socks5(s: &mut TcpStream) -> Result<(String, u16)> {
    let bad = || Error::new(ErrKind::Ssh, "SOCKS5");
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await?;
    let mut methods = vec![0; h[1] as usize];
    s.read_exact(&mut methods).await?;
    s.write_all(&[5, 0]).await?;
    let mut r = [0u8; 4];
    s.read_exact(&mut r).await?;
    if r[1] != 1 {
        return Err(bad());
    }
    let host = match r[3] {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let n = s.read_u8().await?;
            let mut a = vec![0; n as usize];
            s.read_exact(&mut a).await?;
            String::from_utf8(a).map_err(|_| bad())?
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a).await?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => return Err(bad()),
    };
    Ok((host, s.read_u16().await?))
}
