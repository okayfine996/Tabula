# Kerberos sign-in

Tabula signs in to PostgreSQL and MongoDB with the Kerberos ticket that the system already holds. It does not ask for the Kerberos password and does not store it.

First get a ticket, for example with `kinit alice@EXAMPLE.COM`, and check it with `klist`.

## PostgreSQL

Enter the host, the user name and the database, and leave the password empty. Tabula uses Kerberos when the server asks for it (`gss` in `pg_hba.conf`).

- The host must be the name in the server's service principal, `postgres/<host>`. An IP address does not work.
- An SSH tunnel is fine: the ticket still names the real host.
- Kerberos only signs in. Use TLS or an SSH tunnel to encrypt the connection.

## MongoDB

Use a connection URI. Write `@` in the user name as `%40`:

```text
mongodb://alice%40EXAMPLE.COM@db.example.com:27017/app?authMechanism=GSSAPI&authSource=$external
```

The service principal is `mongodb/<host>`. Other names can be set with `authMechanismProperties`, for example `SERVICE_NAME:mongo`. MongoDB supports Kerberos only in Enterprise Server and in Percona Server for MongoDB.

## Requirements

- macOS uses its built-in GSS framework.
- Linux needs the MIT Kerberos library (`libgssapi-krb5-2` on Debian and Ubuntu). Building Tabula needs `libkrb5-dev` and `libclang-dev`.
- On Windows, PostgreSQL refuses Kerberos sign-in with a clear error. MongoDB uses the driver's Windows support, which has not been tested here.

`python3 scripts/docker-tests.py --kerberos` tests both databases against a private KDC. It needs `kinit`.
