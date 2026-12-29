#!/bin/bash
# Active TLS sur le PostgreSQL de test et lance un serveur SSH local, avec des secrets jetables.
# Usage : tls-ssh.sh <dossier>    puis  export RQ_NET=<dossier>
set -e
D=$(mkdir -p "$1" && cd "$1" && pwd)
docker exec -i rq-pg bash -e <<'S'
cd /var/lib/postgresql/data && rm -rf tls && mkdir tls && cd tls
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=RustQuery test CA" -keyout ca.key -out ca.crt 2>/dev/null
for n in localhost certuser; do
  openssl req -newkey rsa:2048 -nodes -subj "/CN=$n" -keyout $n.key -out $n.csr 2>/dev/null
  printf "subjectAltName=DNS:$n\nbasicConstraints=CA:FALSE" > ext
  openssl x509 -req -in $n.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 30 -extfile ext -out $n.crt 2>/dev/null
done
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=Autre CA" -keyout /dev/null -out autre.crt 2>/dev/null
chown -R postgres:postgres . && chmod 600 *.key
sed -i '/certuser/d' ../pg_hba.conf && sed -i '1i hostssl all certuser all cert' ../pg_hba.conf
psql -qU postgres -c "ALTER SYSTEM SET ssl_cert_file='tls/localhost.crt'" -c "ALTER SYSTEM SET ssl_key_file='tls/localhost.key'" -c "ALTER SYSTEM SET ssl_ca_file='tls/ca.crt'" -c "ALTER SYSTEM SET ssl=on" -c "SELECT pg_reload_conf()" >/dev/null
psql -qU postgres -c "DO \$\$ BEGIN CREATE ROLE certuser LOGIN; EXCEPTION WHEN duplicate_object THEN NULL; END \$\$"
S
for f in ca.crt autre.crt certuser.crt certuser.key; do docker exec rq-pg cat /var/lib/postgresql/data/tls/$f > "$D/$f"; done

SUDO=$([ "$(id -u)" = 0 ] || echo sudo)
rm -f "$D"/id "$D"/id.pub "$D"/hostkey*
ssh-keygen -qt ed25519 -N 'phrase' -f "$D/id"
ssh-keygen -qt ed25519 -N '' -f "$D/hostkey"
id rqssh >/dev/null 2>&1 || $SUDO useradd -m -s /bin/sh rqssh
echo 'rqssh:Tunnel1!' | $SUDO chpasswd
$SUDO mkdir -p /home/rqssh/.ssh /run/sshd
$SUDO cp "$D/id.pub" /home/rqssh/.ssh/authorized_keys
$SUDO chown -R rqssh /home/rqssh/.ssh
# sshd refuse la clé si le groupe peut écrire dans ces dossiers.
$SUDO chmod go-w /home/rqssh && $SUDO chmod 700 /home/rqssh/.ssh && $SUDO chmod 600 /home/rqssh/.ssh/authorized_keys
$SUDO cp "$D/hostkey" /etc/ssh/rq_hostkey && $SUDO chown root /etc/ssh/rq_hostkey && $SUDO chmod 600 /etc/ssh/rq_hostkey
printf 'Port 52222\nListenAddress 127.0.0.1\nHostKey /etc/ssh/rq_hostkey\nPidFile %s/sshd.pid\nPasswordAuthentication yes\nKbdInteractiveAuthentication no\nUsePAM yes\nAllowTcpForwarding yes\n' "$D" > "$D/sshd_config"
[ -f "$D/sshd.pid" ] && $SUDO kill "$(cat "$D/sshd.pid")" 2>/dev/null || true
sleep 0.5
$SUDO /usr/sbin/sshd -f "$D/sshd_config"
