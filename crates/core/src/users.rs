//! Utilisateurs, rôles et droits (STR-06).

use crate::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Principal {
    pub name: String,
    /// MySQL : `'nom'@'hôte'` ; MongoDB : base d'authentification.
    pub host: String,
    pub role: bool,
    pub admin: bool,
    pub login: bool,
    pub member_of: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Grant {
    pub object: String,
    pub privileges: Vec<String>,
}

fn list(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

pub async fn principals(s: &Session, db: &str) -> Result<Vec<Principal>> {
    let b = |c: &Cell| c.bool();
    Ok(match s.engine() {
        Engine::Postgres => s
            .rows(db, "SELECT r.rolname::text, r.rolsuper, r.rolcanlogin, coalesce((SELECT string_agg(g.rolname, ',' ORDER BY g.rolname) FROM pg_auth_members m JOIN pg_roles g ON g.oid = m.roleid WHERE m.member = r.oid), '') FROM pg_roles r WHERE r.rolname NOT LIKE 'pg\\_%' ORDER BY r.rolcanlogin DESC, r.rolname")
            .await?
            .1
            .iter()
            .map(|r| Principal { name: r[0].str(), admin: b(&r[1]), login: b(&r[2]), role: !b(&r[2]), member_of: list(&r[3].str()), ..Default::default() })
            .collect(),
        Engine::MySql => s
            .rows(db, "SELECT u.User, u.Host, u.Super_priv, u.account_locked, u.authentication_string = '' AND u.password_expired = 'Y', coalesce((SELECT GROUP_CONCAT(CONCAT(e.FROM_USER, '@', e.FROM_HOST)) FROM mysql.role_edges e WHERE e.TO_USER = u.User AND e.TO_HOST = u.Host), '') FROM mysql.user u WHERE u.User NOT LIKE 'mysql.%' ORDER BY u.User, u.Host")
            .await?
            .1
            .iter()
            .map(|r| Principal { name: r[0].str(), host: r[1].str(), admin: r[2].str() == "Y", login: r[3].str() != "Y", role: b(&r[4]), member_of: list(&r[5].str()) })
            .collect(),
        Engine::SqlServer => s
            .rows(db, "SELECT p.name, p.type, IS_ROLEMEMBER('db_owner', p.name), COALESCE((SELECT STRING_AGG(CAST(g.name AS nvarchar(max)), ',') FROM sys.database_role_members m JOIN sys.database_principals g ON g.principal_id = m.role_principal_id WHERE m.member_principal_id = p.principal_id), '') FROM sys.database_principals p WHERE p.type IN ('S','U','G','R','E','X') AND p.name NOT IN ('sys','INFORMATION_SCHEMA','guest','public') ORDER BY CASE WHEN p.type = 'R' THEN 1 ELSE 0 END, p.name")
            .await?
            .1
            .iter()
            .map(|r| Principal { name: r[0].str(), role: r[1].str().trim() == "R", login: r[1].str().trim() != "R", admin: b(&r[2]), member_of: list(&r[3].str()), ..Default::default() })
            .collect(),
        Engine::Mongo => {
            let (_, r) = s.rows("admin", "{ usersInfo: { forAllDBs: true } }").await?;
            let Some(Cell::Json(j)) = r.first().and_then(|r| r.first()) else { return Ok(vec![]) };
            j["users"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|u| {
                    let m: Vec<String> = u["roles"].as_array().into_iter().flatten().map(|r| format!("{}@{}", r["role"].as_str().unwrap_or(""), r["db"].as_str().unwrap_or(""))).collect();
                    Principal { name: u["user"].as_str().unwrap_or("").into(), host: u["db"].as_str().unwrap_or("").into(), login: true, admin: m.iter().any(|r| r.starts_with("root@")), member_of: m, role: false }
                })
                .collect()
        }
    })
}

/// Rôles qu'on peut attribuer.
pub async fn roles(s: &Session, db: &str) -> Result<Vec<String>> {
    if s.engine() == Engine::Mongo {
        let mut v: Vec<String> = ["read", "readWrite", "dbAdmin", "userAdmin", "dbOwner"].iter().map(|r| format!("{r}@{db}")).collect();
        v.extend(["readAnyDatabase", "readWriteAnyDatabase", "userAdminAnyDatabase", "dbAdminAnyDatabase", "clusterMonitor", "backup", "restore", "root"].iter().map(|r| format!("{r}@admin")));
        return Ok(v);
    }
    if s.engine() == Engine::Postgres {
        return Ok(s.rows(db, "SELECT rolname::text FROM pg_roles ORDER BY rolcanlogin, rolname").await?.1.iter().map(|r| r[0].str()).collect());
    }
    Ok(principals(s, db).await?.into_iter().filter(|p| p.role).map(|p| if p.host.is_empty() { p.name } else { format!("{}@{}", p.name, p.host) }).collect())
}

pub async fn grants(s: &Session, db: &str, p: &Principal) -> Result<Vec<Grant>> {
    let e = s.engine();
    let group = |rows: Vec<Row>| {
        let mut v: Vec<Grant> = vec![];
        for r in rows {
            let (o, pr) = (r[0].str(), r[1].str());
            match v.iter_mut().find(|g| g.object == o) {
                Some(g) => g.privileges.push(pr),
                None => v.push(Grant { object: o, privileges: vec![pr] }),
            }
        }
        v
    };
    Ok(match e {
        Engine::Postgres => {
            let mut b = driver::SqlBuf::new(e);
            b.push("SELECT o, p FROM (SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname) o, a.privilege_type p, a.grantee FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace CROSS JOIN LATERAL aclexplode(coalesce(c.relacl, acldefault('r', c.relowner))) a WHERE c.relkind IN ('r','v','m','p') AND n.nspname NOT IN ('pg_catalog','information_schema') UNION ALL SELECT 'SCHEMA ' || quote_ident(n.nspname), a.privilege_type, a.grantee FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a WHERE n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' UNION ALL SELECT 'DATABASE ' || quote_ident(d.datname), a.privilege_type, a.grantee FROM pg_database d CROSS JOIN LATERAL aclexplode(d.datacl) a) x WHERE grantee = (SELECT oid FROM pg_roles WHERE rolname = ");
            b.bind(Cell::text(&p.name), Kind::Text, "").push(") ORDER BY 1, 2");
            group(s.rows(db, b.query()).await?.1)
        }
        Engine::MySql => {
            // `GRANT SELECT, INSERT ON `base`.`table` TO …`
            s.rows(db, format!("SHOW GRANTS FOR {}", account(p)))
                .await?
                .1
                .iter()
                .filter_map(|r| {
                    let t = r[0].str();
                    let (l, r) = t.strip_prefix("GRANT ")?.split_once(" ON ")?;
                    Some(Grant { object: r.split(" TO ").next()?.to_string(), privileges: list(l) })
                })
                .collect()
        }
        Engine::SqlServer => {
            let mut b = driver::SqlBuf::new(e);
            b.push("SELECT CASE d.class WHEN 0 THEN 'DATABASE' WHEN 3 THEN 'SCHEMA::' + QUOTENAME(SCHEMA_NAME(d.major_id)) ELSE QUOTENAME(OBJECT_SCHEMA_NAME(d.major_id)) + '.' + QUOTENAME(OBJECT_NAME(d.major_id)) END, CASE WHEN d.state = 'D' THEN 'DENY ' ELSE '' END + d.permission_name FROM sys.database_permissions d JOIN sys.database_principals p ON p.principal_id = d.grantee_principal_id WHERE d.class IN (0, 1, 3) AND p.name = ");
            b.bind(Cell::text(&p.name), Kind::Text, "").push(" ORDER BY 1, 2");
            group(s.rows(db, b.query()).await?.1)
        }
        Engine::Mongo => p.member_of.iter().filter_map(|m| m.split_once('@')).map(|(r, d)| Grant { object: d.into(), privileges: vec![r.into()] }).collect(),
    })
}

fn account(p: &Principal) -> String {
    let e = Engine::MySql;
    format!("{}@{}", e.string(&p.name), e.string(if p.host.is_empty() { "%" } else { &p.host }))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Create { who: Principal, password: String },
    Password { who: Principal, password: String },
    Drop(Principal),
    AddRole { who: Principal, role: String },
    RemoveRole { who: Principal, role: String },
    Grant { who: Principal, privileges: Vec<String>, on: String },
    Revoke { who: Principal, privileges: Vec<String>, on: String },
}

/// Droits proposés sur une table.
pub fn privileges(e: Engine) -> &'static [&'static str] {
    match e {
        Engine::Postgres => &["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER"],
        Engine::MySql => &["SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "INDEX", "REFERENCES", "TRIGGER", "CREATE VIEW", "SHOW VIEW", "EXECUTE"],
        Engine::SqlServer => &["SELECT", "INSERT", "UPDATE", "DELETE", "ALTER", "REFERENCES", "EXECUTE", "CONTROL", "VIEW DEFINITION"],
        Engine::Mongo => &[],
    }
}

/// Instructions du serveur. Avec `mask`, le mot de passe est caché pour l'aperçu.
pub fn sql(e: Engine, c: &Change, mask: bool) -> Vec<String> {
    let pass = |p: &str| if mask { "'********'".to_string() } else { e.string(p) };
    let js = |s: &str| serde_json::Value::String(s.into()).to_string();
    let jpass = |p: &str| if mask { "\"********\"".to_string() } else { js(p) };
    let id = |p: &Principal| if e == Engine::MySql { account(p) } else { e.quote(&p.name) };
    let role_id = |r: &str| match (e, r.split_once('@')) {
        (Engine::MySql, Some((n, h))) => format!("{}@{}", e.string(n), e.string(h)),
        (Engine::MySql, None) => format!("{}@'%'", e.string(r)),
        _ => e.quote(r),
    };
    let jrole = |r: &str| {
        let (n, d) = r.split_once('@').unwrap_or((r, "admin"));
        format!("{{ role: {}, db: {} }}", js(n), js(d))
    };
    // Un droit est une suite de mots : rien d'autre ne passe dans l'instruction.
    let privs = |v: &[String]| v.iter().filter(|p| p.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')).cloned().collect::<Vec<_>>().join(", ");
    match (e, c) {
        (Engine::Mongo, Change::Create { who, password }) => vec![format!("{{ createUser: {}, pwd: {}, roles: [{}] }}", js(&who.name), jpass(password), who.member_of.iter().map(|r| jrole(r)).collect::<Vec<_>>().join(", "))],
        (Engine::Mongo, Change::Password { who, password }) => vec![format!("{{ updateUser: {}, pwd: {} }}", js(&who.name), jpass(password))],
        (Engine::Mongo, Change::Drop(p)) => vec![format!("{{ dropUser: {} }}", js(&p.name))],
        (Engine::Mongo, Change::AddRole { who, role }) => vec![format!("{{ grantRolesToUser: {}, roles: [{}] }}", js(&who.name), jrole(role))],
        (Engine::Mongo, Change::RemoveRole { who, role }) => vec![format!("{{ revokeRolesFromUser: {}, roles: [{}] }}", js(&who.name), jrole(role))],
        (Engine::Mongo, _) => vec![],
        (_, Change::Create { who, password }) => {
            let mut v = match e {
                Engine::Postgres => vec![format!("CREATE ROLE {}{}{}", id(who), if who.login { " LOGIN" } else { " NOLOGIN" }, if password.is_empty() { String::new() } else { format!(" PASSWORD {}", pass(password)) })],
                Engine::MySql if who.role => vec![format!("CREATE ROLE {}", id(who))],
                Engine::MySql => vec![format!("CREATE USER {} IDENTIFIED BY {}", id(who), pass(password))],
                _ if who.role => vec![format!("CREATE ROLE {}", id(who))],
                _ => vec![format!("CREATE LOGIN {0} WITH PASSWORD = {1}", id(who), pass(password)), format!("CREATE USER {0} FOR LOGIN {0}", id(who))],
            };
            for r in &who.member_of {
                v.extend(sql(e, &Change::AddRole { who: who.clone(), role: r.clone() }, mask));
            }
            v
        }
        (_, Change::Password { who, password }) => vec![match e {
            Engine::Postgres => format!("ALTER ROLE {} PASSWORD {}", id(who), pass(password)),
            Engine::MySql => format!("ALTER USER {} IDENTIFIED BY {}", id(who), pass(password)),
            _ => format!("ALTER LOGIN {} WITH PASSWORD = {}", id(who), pass(password)),
        }],
        (_, Change::Drop(p)) => vec![match e {
            Engine::Postgres => format!("DROP ROLE {}", id(p)),
            Engine::MySql if p.role => format!("DROP ROLE {}", id(p)),
            Engine::SqlServer if p.role => format!("DROP ROLE {}", id(p)),
            _ => format!("DROP USER {}", id(p)),
        }],
        (Engine::SqlServer, Change::AddRole { who, role }) => vec![format!("ALTER ROLE {} ADD MEMBER {}", role_id(role), id(who))],
        (Engine::SqlServer, Change::RemoveRole { who, role }) => vec![format!("ALTER ROLE {} DROP MEMBER {}", role_id(role), id(who))],
        (_, Change::AddRole { who, role }) => {
            let mut v = vec![format!("GRANT {} TO {}", role_id(role), id(who))];
            if e == Engine::MySql {
                // Sans cela, le rôle attribué resterait inactif à la connexion.
                v.push(format!("SET DEFAULT ROLE ALL TO {}", id(who)));
            }
            v
        }
        (_, Change::RemoveRole { who, role }) => vec![format!("REVOKE {} FROM {}", role_id(role), id(who))],
        (_, Change::Grant { who, privileges, on }) => vec![format!("GRANT {} ON {on} TO {}", privs(privileges), id(who))],
        (_, Change::Revoke { who, privileges, on }) => vec![format!("REVOKE {} ON {on} FROM {}", privs(privileges), id(who))],
    }
}

pub async fn apply(s: &Session, db: &str, changes: &[Change]) -> Result<()> {
    s.writable()?;
    let mut c = s.connect(if s.engine() == Engine::Mongo { "admin" } else { db }).await?;
    for ch in changes {
        for q in sql(s.engine(), ch, false) {
            c.exec(q.into()).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn instructions() {
        let who = Principal { name: "o'neil".into(), login: true, ..Default::default() };
        let c = Change::Create { who: who.clone(), password: "p'w".into() };
        assert_eq!(sql(Engine::Postgres, &c, false)[0], "CREATE ROLE \"o'neil\" LOGIN PASSWORD 'p''w'");
        assert!(!sql(Engine::SqlServer, &c, true).join(";").contains("p''w"));
        let g = Change::Grant { who, privileges: vec!["SELECT".into(), "x; DROP".into()], on: "t".into() };
        assert_eq!(sql(Engine::MySql, &g, false)[0], "GRANT SELECT ON t TO 'o''neil'@'%'");
    }
}
