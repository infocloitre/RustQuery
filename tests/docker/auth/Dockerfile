# PostgreSQL, contrôleur Kerberos (MIT) et annuaire OpenLDAP, pour les tests seulement.
FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends postgresql krb5-kdc krb5-admin-server slapd ldap-utils openssl && rm -rf /var/lib/apt/lists/* /etc/ldap/slapd.d /var/lib/ldap/*
COPY krb5.conf /etc/krb5.conf
COPY slapd.conf annuaire.ldif /etc/ldap/
COPY demarrer.sh /
CMD ["bash", "/demarrer.sh"]
