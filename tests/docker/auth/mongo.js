// Premier passage : crée les comptes (exception locale, sans mot de passe). Ensuite : simple contrôle.
const admin = db.getSiblingDB("admin");
try {
  admin.createUser({ user: "root", pwd: "Rustquery1!", roles: ["root"] });
} catch (e) {
  // Déjà créé.
}
admin.auth("root", "Rustquery1!");
const ext = db.getSiblingDB("$external");
for (const u of ["alice", "alice@RQ.TEST"]) {
  if (!ext.getUser(u)) ext.runCommand({ createUser: u, roles: [{ role: "readWriteAnyDatabase", db: "admin" }] });
  if (!ext.getUser(u)) throw new Error("compte absent : " + u);
}
