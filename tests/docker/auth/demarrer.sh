#!/bin/bash
set -e
mkdir -p /cles /run/slapd /etc/krb5kdc
# Secrets jetables, créés à chaque démarrage.
printf '[kdcdefaults]\n kdc_ports = "%s"\n kdc_tcp_ports = %s\n[realms]\n RQ.TEST = { }\n' "${KDC_UDP:-}" "${KDC_TCP:-50088}" > /etc/krb5kdc/kdc.conf
# Nom sous lequel les clients appellent les serveurs.
H=${HOTE:-localhost}
rm -f /var/lib/krb5kdc/principal* /cles/*
kdb5_util create -s -r RQ.TEST -P "$(head -c 24 /dev/urandom | base64)" >/dev/null
kadmin.local -q 'addprinc -pw Annuaire1! alice' >/dev/null
for s in postgres mongodb; do
  kadmin.local -q "addprinc -randkey $s/$H" >/dev/null
  kadmin.local -q "ktadd -k /cles/$s.keytab $s/$H" >/dev/null
done
cd /cles
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=$H" -addext "subjectAltName=DNS:$H" -keyout cle.pem -out ca.crt 2>/dev/null
cat cle.pem ca.crt > mongo.pem
chmod 644 /cles/*
krb5kdc
slapadd -f /etc/ldap/slapd.conf -l /etc/ldap/annuaire.ldif
slapd -f /etc/ldap/slapd.conf -h ldap:///
install -d -o postgres /var/run/postgresql
D=/var/lib/postgresql/essai
rm -rf $D && install -d -o postgres -m 700 $D
B=$(pg_config --bindir 2>/dev/null || ls -d /usr/lib/postgresql/*/bin)
runuser -u postgres -- "$B/initdb" -D $D -U postgres -A trust >/dev/null
cat > $D/pg_hba.conf <<'S'
local all all trust
host all alice all gss include_realm=0 krb_realm=RQ.TEST
host all alice_ldap all ldap ldapserver=127.0.0.1 ldapprefix="uid=" ldapsuffix=",ou=gens,dc=rq,dc=test"
S
printf 'CREATE ROLE alice LOGIN;\nCREATE ROLE alice_ldap LOGIN;\n' | runuser -u postgres -- "$B/postgres" --single -D $D postgres >/dev/null
exec runuser -u postgres -- "$B/postgres" -D $D -p "${PG_PORT:-5432}" -c listen_addresses='*' -c krb_server_keyfile=/cles/postgres.keytab
