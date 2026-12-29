// Premier passage : crée les comptes (exception locale, sans mot de passe). Ensuite : simple contrôle.
try {
  db.getSiblingDB("admin").createUser({ user: "root", pwd: "Rustquery1!", roles: ["root"] });
} catch (e) {}
db.getSiblingDB("admin").auth("root", "Rustquery1!");
for (const u of ["alice", "alice@RQ.TEST"]) {
  try {
    db.getSiblingDB("$external").runCommand({ createUser: u, roles: [{ role: "readWriteAnyDatabase", db: "admin" }] });
  } catch (e) {}
}
