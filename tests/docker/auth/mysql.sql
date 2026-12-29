CREATE USER alice IDENTIFIED WITH authentication_ldap_simple BY 'uid=alice,ou=gens,dc=rq,dc=test';
GRANT ALL ON *.* TO alice;
