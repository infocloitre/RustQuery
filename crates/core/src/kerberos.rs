//! Kerberos pour PostgreSQL : SSPI sous Windows, GSSAPI ailleurs (CNX-09).
//! Le ticket est celui de la session ; aucun mot de passe n'est demandé.

use cross_krb5::{ClientCtx, InitiateFlags, PendingClientCtx, Step};
use sqlx::postgres::GssStep;

struct Exchange(Option<PendingClientCtx>);

impl GssStep for Exchange {
    fn step(&mut self, token: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let Some(c) = self.0.take() else { return Err("échange déjà terminé".into()) };
        match blocking(|| c.step(token)).map_err(|e| format!("{e:#}"))? {
            Step::Finished((_, t)) => Ok(t.map(|t| t.to_vec())),
            Step::Continue((c, t)) => {
                let t = t.to_vec();
                self.0 = Some(c);
                Ok(Some(t))
            }
        }
    }
}

/// Obtenir un ticket interroge le contrôleur de domaine : les autres tâches ne doivent pas attendre.
fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

pub fn start(host: &str) -> Result<(Box<dyn GssStep>, Vec<u8>), String> {
    let (c, t) = blocking(|| ClientCtx::new(InitiateFlags::empty(), None, &format!("postgres/{host}"), None)).map_err(|e| format!("{e:#}"))?;
    let t = t.to_vec();
    Ok((Box::new(Exchange(Some(c))), t))
}
