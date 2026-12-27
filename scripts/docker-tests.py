#!/usr/bin/env python3
"""Run Tabula's live Rust checks on private, disposable Docker databases.

python3 scripts/docker-tests.py
python3 scripts/docker-tests.py postgres mysql --pairs
python3 scripts/docker-tests.py --pair postgres:mysql --pair mysql:postgres
"""
import argparse
import contextlib
import json
import os
import re
import secrets
import signal
import socket
import subprocess
import sys
import time
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import urlencode, urlsplit
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DATABASE = "tabula_sandbox"
IMAGES = {
    "postgres": ("postgres:17-alpine", 5432),
    "mysql": ("mysql:8.4", 3306),
    "mariadb": ("mariadb:11.4", 3306),
    "mongodb": ("mongo:8.0", 27017),
    "mongodb-replica": ("mongo:8.0", 27017),
    "redis": ("redis:7-alpine", 6379),
    "redis-json": ("redis:8-alpine", 6379),
    "valkey": ("valkey/valkey:8-alpine", 6379),
    "clickhouse": ("clickhouse/clickhouse-server:24.8-alpine", 8123),
    "oracle": ("gvenzl/oracle-free:23-slim-faststart", 1521),
    "sqlserver": ("mcr.microsoft.com/mssql/server:2022-latest", 1433),
}
MAIL_IMAGE = "axllent/mailpit:v1.35.1"
RELATIONAL = ("postgres", "mysql", "mariadb", "oracle", "sqlserver")
# Engines whose accounts and direct grants Tabula can edit.
ACCOUNTS = ("postgres", "mysql", "mariadb")
DEFAULT = tuple(e for e in IMAGES if e != "sqlserver")
SQLCMD = "/opt/mssql-tools18/bin/sqlcmd"


# The suite that the current thread runs. Its lines carry the name when several run at once.
CURRENT = threading.local()


def say(*parts):
    label = getattr(CURRENT, "label", "")
    print("\n".join(f"{label}{line}" for line in " ".join(map(str, parts)).splitlines()), flush=True)


def docker(*args, env=None, timeout=120, check=True):
    return subprocess.run(
        ["docker", *args], env=env, text=True, capture_output=True, check=check, timeout=timeout
    )


def test_binary():
    build = subprocess.run(
        ["cargo", "test", "--locked", "--bin", "tabula", "--no-run", "--message-format=json"],
        cwd=ROOT, capture_output=True, text=True
    )
    binary = None
    for line in build.stdout.splitlines():
        item = json.loads(line)
        if item.get("executable") and item["target"]["name"] == "tabula":
            binary = item["executable"]
        if item.get("message", {}).get("level") == "error":
            print(item["message"]["rendered"], file=sys.stderr)
    if not binary or build.returncode:
        raise RuntimeError(build.stderr[-2000:] or "missing test binary")
    return binary


def configuration(engine, password):
    if engine == "postgres":
        return "postgresql", "qa", DATABASE, "?sslmode=disable", {
            "POSTGRES_USER": "qa", "POSTGRES_DB": DATABASE, "POSTGRES_PASSWORD": password,
        }, ["-c", "shared_preload_libraries=pg_stat_statements"], ["pg_isready", "-h", "127.0.0.1", "-U", "qa", "-d", DATABASE]
    if engine in ("mysql", "mariadb"):
        cli = "mysql" if engine == "mysql" else "mariadb"
        # A new caching_sha2_password account must perform full authentication
        # even when a prior readiness check has cached the root login.
        tls = "?sslmode=require" if engine == "mysql" else "?sslmode=disable"
        return engine, "root", DATABASE, tls, {
            "MYSQL_DATABASE": DATABASE, "MYSQL_ROOT_PASSWORD": password, "MYSQL_ROOT_HOST": "%",
        }, ["--log-bin-trust-function-creators=1"], [
            "sh", "-ec", 'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec ' + cli +
            ' --protocol=TCP -h127.0.0.1 -uroot "$MYSQL_DATABASE" -e "SELECT 1"'
        ]
    if engine == "mongodb":
        # Check the final mongod, not the localhost-only bootstrap process.
        return engine, "qa", DATABASE, "?authSource=admin", {
            "MONGO_INITDB_ROOT_USERNAME": "qa", "MONGO_INITDB_ROOT_PASSWORD": password,
        }, [], ["sh", "-ec", 'test "$(cat /proc/1/comm)" = mongod && exec mongosh --quiet --eval '
                "'db.getSiblingDB(\"admin\").auth(process.env.MONGO_INITDB_ROOT_USERNAME, "
                "process.env.MONGO_INITDB_ROOT_PASSWORD); db.adminCommand({listDatabases:1,nameOnly:true})'"]
    if engine == "mongodb-replica":
        # One member is enough for a primary. The key only authenticates members to each other.
        start = ("head -c 300 /dev/urandom | base64 -w0 > /tmp/member.key; chmod 400 /tmp/member.key; "
                 "chown mongodb /tmp/member.key; "
                 "exec docker-entrypoint.sh mongod --replSet rs0 --bind_ip_all --keyFile /tmp/member.key")
        probe = ("db.getSiblingDB('admin').auth(process.env.MONGO_INITDB_ROOT_USERNAME, "
                 "process.env.MONGO_INITDB_ROOT_PASSWORD); "
                 "try { rs.status() } catch (e) { if (e.codeName !== 'NotYetInitialized') throw e; "
                 "rs.initiate({_id: 'rs0', members: [{_id: 0, host: '127.0.0.1:27017'}]}) } "
                 "if (!db.hello().isWritablePrimary) quit(1)")
        return "mongodb", "qa", DATABASE, "?authSource=admin&directConnection=true", {
            "MONGO_INITDB_ROOT_USERNAME": "qa", "MONGO_INITDB_ROOT_PASSWORD": password,
        }, ["sh", "-ec", start], ["sh", "-ec", 'test "$(cat /proc/1/comm)" = mongod && exec mongosh --quiet --eval "$0"',
                                  probe]
    if engine in ("redis", "redis-json", "valkey"):
        modules = " --loadmodule /usr/local/lib/redis/modules/rejson.so" if engine == "redis-json" else ""
        return "redis", "default", "0", "", {
            "REDISCLI_AUTH": password
        }, ["sh", "-ec", "printf 'requirepass %s\\nsave \"\"\\n' \"$REDISCLI_AUTH\" | exec redis-server -" + modules], [
            "sh", "-ec", 'test "$(redis-cli ping)" = PONG']
    if engine == "clickhouse":
        return engine, "qa", DATABASE, "", {
            "CLICKHOUSE_USER": "qa", "CLICKHOUSE_DB": DATABASE, "CLICKHOUSE_PASSWORD": password,
            "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT": "1"
        }, [], ["sh", "-ec", 'exec clickhouse-client --database "$CLICKHOUSE_DB" --user "$CLICKHOUSE_USER" '
                '--password "$CLICKHOUSE_PASSWORD" --query "SELECT 1"']
    if engine == "oracle":
        # The probe signs in as the account that the image creates last.
        return engine, "qa", "FREEPDB1", "?mode=native", {
            "ORACLE_PASSWORD": password, "APP_USER": "qa", "APP_USER_PASSWORD": password,
        }, [], ["sh", "-ec", 'printf "whenever sqlerror exit 1\\nselect 1 from dual;\\n" | '
                'sqlplus -s -L "$APP_USER/$APP_USER_PASSWORD@//127.0.0.1/FREEPDB1"']
    if engine == "sqlserver":
        if os.environ.get("ACCEPT_EULA") != "Y":
            raise RuntimeError("SQL Server requires explicit ACCEPT_EULA=Y. See Microsoft's licensing terms.")
        return engine, "sa", DATABASE, "?sslmode=no-verify", {
            "ACCEPT_EULA": "Y", "MSSQL_PID": "Developer", "MSSQL_SA_PASSWORD": password,
            "SQLCMDPASSWORD": password,
        }, [], [SQLCMD, "-S", "localhost", "-U", "sa", "-C", "-b", "-Q", "SELECT 1"]
    raise ValueError(engine)


@contextlib.contextmanager
def instance(engine, *, debugger=False):
    """Use random loopback ports and new anonymous storage. No host mounts."""
    image, port = IMAGES[engine]
    password = "Qa7" + secrets.token_hex(20)
    scheme, user, db, opts, env, command, probe = configuration(engine, password)
    if debugger:
        if engine != "postgres":
            raise ValueError("only PostgreSQL supports the PL/pgSQL debugger")
        image = "postgres:17-trixie"
        # Install the PGDG package in this disposable container only. Require the
        # security update before starting the server or using the extension.
        command = ["sh", "-ec", """
export DEBIAN_FRONTEND=noninteractive
apt-get -qq -o Acquire::Retries=2 update
apt-get -qq -y install --no-install-recommends postgresql-17-pldebugger
version=$(dpkg-query -W -f='${Version}' postgresql-17-pldebugger)
dpkg --compare-versions "$version" ge '1:1.11'
exec docker-entrypoint.sh postgres -c shared_preload_libraries=plugin_debugger
"""]
    name = f"tabula-live-{engine}-{secrets.token_hex(6)}"
    docker_env = os.environ.copy()
    docker_env.update(env)
    args = ["run", "--rm", "--detach", "--name", name, "--label", "dev.tabula=integration",
            "--publish", f"127.0.0.1::{port}"]
    if engine == "sqlserver":
        args.extend(["--platform", "linux/amd64"])
    for k in env:
        args.extend(["--env", k])
    say(f"  Starting {image}")
    cid = docker(*args, image, *command, env=docker_env, timeout=600).stdout.strip()
    try:
        published = docker("port", cid, f"{port}/tcp").stdout.strip()
        match = re.fullmatch(r"127\.0\.0\.1:(\d+)", published)
        if not match:
            raise RuntimeError("expected exactly one loopback binding")
        endpoint = match[1]
        deadline = time.monotonic() + (180 if engine in ("sqlserver", "oracle") or debugger else 90)
        consecutive = 0
        while time.monotonic() < deadline:
            if docker("inspect", "-f", "{{.State.Running}}", cid).stdout.strip() != "true":
                raise RuntimeError(f"{engine} exited while starting")
            try:
                ready = docker("exec", cid, *probe, timeout=8, check=False).returncode == 0
            except subprocess.TimeoutExpired:
                ready = False
            consecutive = consecutive + 1 if ready else 0
            if consecutive >= (3 if engine == "clickhouse" else 2):
                break
            time.sleep(0.7)
        else:
            raise RuntimeError(f"{engine} did not become ready")
        if engine == "sqlserver":
            docker("exec", cid, *probe[:-1], "CREATE DATABASE [tabula_sandbox]")
        if engine == "oracle":
            grant = ("alter session set container = FREEPDB1;\n"
                     "grant dba, alter system, create type, create materialized view, execute any procedure to qa;\n")
            docker("exec", cid, "sh", "-ec",
                   f"printf '%s' '{grant}' | sqlplus -s -L / as sysdba")
        if debugger:
            docker("exec", cid, "psql", "-U", user, "-d", db, "-v", "ON_ERROR_STOP=1",
                   "-c", 'CREATE SCHEMA "debug kit"; CREATE EXTENSION pldbgapi SCHEMA "debug kit"')
        uri = f"{scheme}://{user}:{password}@127.0.0.1:{endpoint}/{db}{opts}"
        yield uri
    finally:
        # We own only the container id returned above. Never touch unrelated
        # volumes, cached images or other containers on the local daemon.
        stop_owned(cid, name)


# One isolated network namespace. PostgreSQL and MySQL listen on loopback
# inside it. Only the forwarding-only SSH listener is published to the host.
SECURE_BOOT = r"""
export DEBIAN_FRONTEND=noninteractive
apt-get -qq -o Acquire::Retries=2 update
apt-get -qq -y install --no-install-recommends openssh-server openssl
umask 077
mkdir -p /run/sshd /run/tabula/tls
cd /run/tabula
useradd -m -s /usr/sbin/nologin tabulassh
printf 'tabulassh:%s\n' "$SSH_TEST_PASSWORD" | chpasswd
ssh-keygen -q -t ed25519 -N "$SSH_TEST_PHRASE" -f id_encrypted
ssh-keygen -q -t ed25519 -N '' -f id_agent
install -d -m 700 -o tabulassh -g tabulassh /home/tabulassh/.ssh
cat id_agent.pub id_encrypted.pub > /home/tabulassh/.ssh/authorized_keys
chown tabulassh:tabulassh /home/tabulassh/.ssh/authorized_keys
unset SSH_TEST_PASSWORD SSH_TEST_PHRASE
cat > sshd.conf <<'CONF'
Port 22
ListenAddress 0.0.0.0
HostKey /etc/ssh/ssh_host_ed25519_key
UsePAM no
AllowUsers tabulassh
PermitRootLogin no
PasswordAuthentication yes
KbdInteractiveAuthentication no
PermitEmptyPasswords no
PubkeyAuthentication yes
AllowAgentForwarding no
AllowTcpForwarding local
AllowStreamLocalForwarding no
PermitOpen db.tabula.test:5432 wrong.tabula.test:5432 db.tabula.test:3306 wrong.tabula.test:3306
X11Forwarding no
PermitTTY no
MaxSessions 0
CONF
/usr/sbin/sshd -f /run/tabula/sshd.conf
openssl req -x509 -newkey rsa:2048 -noenc -days 2 -subj '/CN=Tabula disposable root' \
    -addext 'basicConstraints=critical,CA:TRUE' -keyout ca.key -out tls/ca.pem 2>/dev/null
openssl req -x509 -newkey rsa:2048 -noenc -days 2 -subj '/CN=Unrelated test root' \
    -addext 'basicConstraints=critical,CA:TRUE' -keyout other.key -out other.pem 2>/dev/null
printf 'subjectAltName=DNS:db.tabula.test\nextendedKeyUsage=serverAuth\n' > server.ext
printf 'extendedKeyUsage=clientAuth\n' > client.ext
for who in server client; do
    if [ "$who" = server ]; then cn=db.tabula.test; else cn=qa; fi
    openssl req -newkey rsa:2048 -noenc -subj "/CN=$cn" -keyout "$who.key" -out "$who.csr" 2>/dev/null
    openssl x509 -req -in "$who.csr" -CA tls/ca.pem -CAkey ca.key -CAcreateserial \
        -days 2 -extfile "$who.ext" -out "$who.pem" 2>/dev/null
done
mv server.key server.pem tls/
chmod 711 /run/tabula
chown -R postgres:postgres /run/tabula/tls
cd /
exec docker-entrypoint.sh postgres -c listen_addresses=127.0.0.1 -c ssl=on \
    -c ssl_ca_file=/run/tabula/tls/ca.pem -c ssl_cert_file=/run/tabula/tls/server.pem \
    -c ssl_key_file=/run/tabula/tls/server.key
"""


def stop_owned(cid, name):
    if docker("inspect", "-f", "{{.Name}}", cid, check=False).stdout.strip() == "/" + name:
        docker("stop", "-t", "8", cid, check=False)
        # Containers started with --rm are already being removed at this point,
        # and removing a large one takes a while.
        docker("rm", "-f", "-v", cid, check=False)
        deadline = time.monotonic() + 60
        while docker("inspect", cid, check=False).returncode == 0:
            if time.monotonic() > deadline:
                raise RuntimeError(f"test container {name} could not be removed")
            time.sleep(0.5)


def wait_ready(cid, probe, seconds=180):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if docker("inspect", "-f", "{{.State.Running}}", cid, check=False).stdout.strip() != "true":
            raise RuntimeError("secure test service exited while starting")
        if docker("exec", cid, *probe, timeout=8, check=False).returncode == 0:
            return
        time.sleep(0.7)
    raise RuntimeError("secure test service did not become ready")


@contextlib.contextmanager
def secure_instance(directory):
    name = "tabula-secure-" + secrets.token_hex(6)
    password = "Qa7" + secrets.token_hex(20)
    _, _, db, _, env, _, probe = configuration("postgres", password)
    env.update(SSH_TEST_PASSWORD="Qa7" + secrets.token_hex(20),
               SSH_TEST_PHRASE="Qa7" + secrets.token_hex(20),
               POSTGRES_INITDB_ARGS="--auth-host=scram-sha-256 --auth-local=trust")
    args = ["run", "--detach", "--name", name, "--label", "dev.tabula=integration",
            "--add-host=db.tabula.test:127.0.0.1", "--add-host=wrong.tabula.test:127.0.0.1",
            "--publish", "127.0.0.1::22"]
    for key in env:
        args.extend(["--env", key])
    say("  Starting PostgreSQL 17 with ephemeral CA and restricted OpenSSH")
    cid = docker(*args, "postgres:17-trixie", "sh", "-ec", SECURE_BOOT,
                 env={**os.environ, **env}, timeout=600).stdout.strip()
    try:
        try:
            wait_ready(cid, probe)
        except RuntimeError:
            diagnostic = docker("logs", "--tail", "12", cid, check=False)
            say(re.sub(r"Qa7[0-9a-f]{40}", "[redacted]", diagnostic.stdout + diagnostic.stderr))
            raise
        endpoint = docker("port", cid, "22/tcp").stdout.strip()
        match = re.fullmatch(r"127\.0\.0\.1:(\d+)", endpoint)
        if not match:
            raise RuntimeError("expected a loopback-only SSH listener")
        host_key = "/etc/ssh/ssh_host_ed25519_key"
        fingerprint = docker("exec", cid, "ssh-keygen", "-lf", host_key + ".pub").stdout.split()[1]
        public = docker("exec", cid, "cat", host_key + ".pub").stdout
        ssh = directory / ".ssh"
        ssh.mkdir(mode=0o700)
        (ssh / "known_hosts").write_text(f"[127.0.0.1]:{match[1]} " + public, encoding="ascii")
        for filename in ("tls/ca.pem", "other.pem", "client.pem", "client.key", "id_encrypted", "id_agent"):
            source = "/run/tabula/" + filename
            path = directory / Path(filename).name
            with path.open("x", encoding="ascii") as target:
                path.chmod(0o600)
                target.write(docker("exec", cid, "cat", source).stdout)
        fields = {"sshhost": "127.0.0.1", "sshport": match[1], "sshuser": "tabulassh",
                  "sshfingerprint": fingerprint, "sshauth": "password", "sshpassword": env["SSH_TEST_PASSWORD"],
                  "sslmode": "verify-full", "sslrootcert": directory / "ca.pem",
                  "sslcert": directory / "client.pem", "sslkey": directory / "client.key"}
        uri = f"postgresql://qa:{password}@db.tabula.test:5432/{db}?" + urlencode(fields)
        extra = {"TABULA_TEST_SSH_DIR": str(directory), "TABULA_TEST_SSH_PHRASE": env["SSH_TEST_PHRASE"],
                 "HOME": str(directory), "CFFIXED_USER_HOME": str(directory)}
        yield cid, uri, extra
    finally:
        stop_owned(cid, name)


@contextlib.contextmanager
def secure_mysql(pg, uri, directory):
    name = "tabula-secure-my-" + secrets.token_hex(6)
    _, _, db, _, env, _, probe = configuration("mysql", urlsplit(uri).password)
    say("  Starting MySQL 8.4 behind the same SSH tunnel")
    args = ["create", "--name", name, "--label", "dev.tabula=integration", "--network", "container:" + pg]
    for key in env:
        args.extend(["--env", key])
    boot = """chown -R mysql:mysql /tmp/tls
exec docker-entrypoint.sh mysqld --bind-address=127.0.0.1 --require-secure-transport=ON \
--ssl-ca=/tmp/tls/ca.pem --ssl-cert=/tmp/tls/server.pem --ssl-key=/tmp/tls/server.key"""
    cid = docker(*args, IMAGES["mysql"][0], "sh", "-ec", boot,
                 env={**os.environ, **env}, timeout=600).stdout.strip()
    try:
        docker("cp", pg + ":/run/tabula/tls", str(directory / "tls"))
        docker("cp", str(directory / "tls"), cid + ":/tmp/tls")
        docker("start", cid)
        wait_ready(cid, probe)
        docker("exec", cid, "sh", "-ec", """MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mysql --protocol=SOCKET -uroot \
-e "ALTER USER 'root'@'localhost' REQUIRE X509; ALTER USER 'root'@'%' REQUIRE X509;" """)
        yield f"mysql://root:{urlsplit(uri).password}@db.tabula.test:3306/{db}?" + urlsplit(uri).query
    finally:
        stop_owned(cid, name)


@contextlib.contextmanager
def test_agent(directory):
    # Never access the caller's SSH agent. This socket and the new process
    # contain only an ephemeral identity authorized inside the test namespace.
    with tempfile.TemporaryDirectory(prefix="tabula-agent-") as folder:
        endpoint = Path(folder) / "sock"
        env = {**os.environ, "SSH_AUTH_SOCK": str(endpoint), "SSH_ASKPASS_REQUIRE": "never",
               "HOME": str(directory), "CFFIXED_USER_HOME": str(directory)}
        env.pop("SSH_AGENT_PID", None)
        agent = subprocess.Popen(["ssh-agent", "-D", "-a", str(endpoint)], env=env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + 5
            while not endpoint.is_socket():
                if agent.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("could not start the isolated SSH agent")
                time.sleep(0.05)
            subprocess.run(["ssh-add", str(directory / "id_agent")], env=env, check=True,
                           capture_output=True, text=True, timeout=5, stdin=subprocess.DEVNULL)
            yield str(endpoint)
        finally:
            agent.terminate()
            try:
                agent.wait(timeout=5)
            except subprocess.TimeoutExpired:
                agent.kill()
                agent.wait()


def secure_suite(binary):
    with tempfile.TemporaryDirectory(prefix="tabula-ssh-") as tmp:
        directory = Path(tmp)
        with secure_instance(directory) as (cid, uri, env):
            count = run_checks(binary, "postgres", uri, ["test_should_use_secure_postgres_"], extra_env=env)
            if os.name == "posix":
                with test_agent(directory) as sock:
                    count += run_checks(binary, "postgres", uri, ["test_should_use_isolated_ssh_agent"],
                                        extra_env={**env, "SSH_AUTH_SOCK": sock})
            with secure_mysql(cid, uri, directory) as mysql_uri:
                count += run_checks(binary, "mysql", mysql_uri, ["test_should_use_secure_mysql_"], extra_env=env)
            return count


def free_ports(count):
    # Cluster announces the same ports to clients and its peers. Stay below
    # 45k to leave room for the Redis cluster bus at port + 10000.
    ports = set()
    while len(ports) < count:
        port = 20000 + secrets.randbelow(9500)
        with socket.socket() as sock:
            try:
                sock.bind(("127.0.0.1", port))
            except OSError:
                continue
        ports.add(port)
    return list(ports)


# One private network namespace lets the test use identical addresses on
# the Docker host and inside the cluster, even on macOS Docker Desktop.
REDIS_SETUP = r"""
set -eu
umask 077
cd /data
trap 'kill $(jobs -p) 2>/dev/null || true; exit 0' TERM INT
for port in "$A" "$B" "$C"; do
    mkdir "$port"
    file="$port/redis.conf"
    printf 'port %s\nrequirepass %s\ndir /data/%s\n' "$port" "$REDISCLI_AUTH" "$port" > "$file"
    if [ "$MODE" = sentinel ] && [ "$port" = "$C" ]; then
        printf 'sentinel monitor tabula 127.0.0.1 %s 1\nsentinel auth-pass tabula %s\n' \
            "$A" "$REDISCLI_AUTH" >> "$file"
        printf 'sentinel down-after-milliseconds tabula 2000\nsentinel failover-timeout tabula 10000\n' >> "$file"
        redis-server "$file" --sentinel &
    else
        printf 'save ""\nmasterauth %s\nrepl-diskless-sync-delay 0\n' "$REDISCLI_AUTH" >> "$file"
        if [ "$MODE" = cluster ]; then
            printf 'cluster-enabled yes\ncluster-announce-ip 127.0.0.1\ncluster-node-timeout 3000\n' >> "$file"
        elif [ "$port" = "$B" ]; then
            printf 'replicaof 127.0.0.1 %s\n' "$A" >> "$file"
        fi
        redis-server "$file" &
    fi
done
for port in "$A" "$B" "$C"; do
    until [ "$(redis-cli -p "$port" ping)" = PONG ]; do sleep 0.1; done
done
if [ "$MODE" = cluster ]; then
    redis-cli --cluster create "127.0.0.1:$A" "127.0.0.1:$B" "127.0.0.1:$C" --cluster-replicas 0 --cluster-yes
fi
touch /data/configured
wait
"""

REDIS_READY = r"""
set -eu
test -e /data/configured
if [ "$MODE" = cluster ]; then
    for port in "$A" "$B" "$C"; do
        redis-cli -p "$port" cluster info | grep -q 'cluster_state:ok'
    done
else
    redis-cli -p "$B" info replication | grep -q 'master_link_status:up'
    # Sentinel promotes a replica only after it has read the state of the replica once.
    replica=$(redis-cli -p "$C" sentinel replicas tabula | tr -d '\r')
    echo "$replica" | grep -A 1 '^flags$' | grep -qx slave
    echo "$replica" | grep -A 1 '^master-link-status$' | grep -qx ok
fi
"""


@contextlib.contextmanager
def redis_topology(mode):
    if mode not in ("cluster", "sentinel"):
        raise ValueError(mode)
    image = IMAGES["redis"][0]
    ports = free_ports(3)
    a, b, c = ports
    password = "Qa7" + secrets.token_hex(20)
    name = f"tabula-live-{mode}-{secrets.token_hex(6)}"
    env = {"MODE": mode, "A": str(a), "B": str(b), "C": str(c), "REDISCLI_AUTH": password}
    args = ["run", "--rm", "--detach", "--name", name, "--label", "dev.tabula=integration",
            "--tmpfs", "/data:rw,noexec,nosuid,size=128m"]
    for key in env:
        args += ["--env", key]
    for port in ports:
        args += ["--publish", f"127.0.0.1:{port}:{port}"]
    say(f"  Starting {image} · {mode}")
    cid = docker(*args, image, "sh", "-ec", REDIS_SETUP, env={**os.environ, **env}, timeout=600).stdout.strip()
    try:
        deadline = time.monotonic() + 50
        while time.monotonic() < deadline:
            if docker("inspect", "-f", "{{.State.Running}}", cid).stdout.strip() != "true":
                raise RuntimeError(f"Redis {mode} exited while starting")
            if docker("exec", cid, "sh", "-ec", REDIS_READY, check=False).returncode == 0:
                break
            time.sleep(0.6)
        else:
            raise RuntimeError(f"Redis {mode} did not become ready")
        if mode == "cluster":
            port, options = a, f"cluster=true&node=127.0.0.1:{b}&node=127.0.0.1:{c}"
        else:
            port, options = c, "sentinel=tabula&sentinelAuth=same"
        yield f"redis://default:{password}@127.0.0.1:{port}/0?{options}"
    finally:
        stop_owned(cid, name)


def topology_suite(binary, mode):
    with redis_topology(mode) as uri:
        return run_checks(binary, "redis", uri, [f"live_redis_{mode}_topology"], topology=mode)


def odbc_config(driver, uri, directory):
    location = urlsplit(uri)
    if location.hostname != "127.0.0.1" or location.path != "/" + DATABASE:
        raise RuntimeError("ODBC tests require a disposable PostgreSQL database")
    # The manager and the driver get the same private configuration.
    # The password stays in the per-test environment and is passed via SQLConnect.
    base = Path(directory).resolve()
    (base / "odbcinst.ini").write_text(f"[PostgreSQL Unicode]\nDriver={driver}\n")
    config = base / "odbc.ini"
    config.write_text(f"""[TabulaDocker]
Driver=PostgreSQL Unicode
Servername=127.0.0.1
Port={location.port}
Database={DATABASE}
SSLmode=disable
ClientEncoding=UTF8
ByteaAsLongVarBinary=1
BoolsAsChar=0
UseDeclareFetch=1
""")
    # Drivers convert text with the process locale and fail on non-ASCII values in the C locale.
    locale = "UTF-8" if sys.platform == "darwin" else "C.UTF-8"
    return {"ODBCSYSINI": str(base), "ODBCINI": str(config), "ODBCINSTINI": "odbcinst.ini",
            "LC_ALL": "", "LC_CTYPE": locale,
            "TABULA_TEST_ODBC_DSN": "TabulaDocker"}


def odbc_suite(binary, driver):
    with instance("postgres") as uri, tempfile.TemporaryDirectory(prefix="tabula-dsn-") as home:
        return run_checks(binary, "postgres", uri, ["live_odbc_"],
                          extra_env=odbc_config(driver, uri, home))


def certificates(directory):
    """A private CA and a certificate for localhost, valid for this run only."""
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=directory, check=True, capture_output=True, text=True, timeout=30)
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=Tabula test CA",
            "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost", "-keyout", "server.key",
            "-out", "server.csr")
    (directory / "extensions").write_text(
        "basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
            "-days", "1", "-extfile", "extensions", "-out", "server.pem")


def mail_suite(binary):
    count = 0
    for security, option in (("tls", "--smtp-require-tls"), ("starttls", "--smtp-require-starttls")):
        name = "tabula-live-mail-" + secrets.token_hex(6)
        password = "Qa7" + secrets.token_hex(20)
        say(f"  Starting {MAIL_IMAGE} · {security}")
        with tempfile.TemporaryDirectory(prefix="tabula-mail-") as tmp:
            directory = Path(tmp)
            certificates(directory)
            mount = directory / "mail"
            mount.mkdir()
            for file in ("server.pem", "server.key"):
                (directory / file).rename(mount / file)
            (mount / "users").write_text(f"tabula:{password}\n")
            cid = docker("create", "--name", name, "--label", "dev.tabula=integration",
                         "--publish", "127.0.0.1::1025", "--publish", "127.0.0.1::8025", MAIL_IMAGE,
                         "--smtp-auth-file", "/mail/users", "--smtp-tls-cert", "/mail/server.pem",
                         "--smtp-tls-key", "/mail/server.key", option, "--smtp-disable-rdns",
                         timeout=600).stdout.strip()
            try:
                docker("cp", str(mount), cid + ":/mail")
                docker("start", cid)
                wait_ready(cid, ["/mailpit", "readyz"], 60)
                port = {p: docker("port", cid, f"{p}/tcp").stdout.strip().rsplit(":", 1)[1] for p in (1025, 8025)}
                count += run_checks(binary, "mail", "", ["live_job_mail_notification"], extra_env={
                    "TABULA_TEST_SMTP_PORT": port[1025], "TABULA_TEST_SMTP_API": port[8025],
                    "TABULA_TEST_SMTP_SECURITY": security, "TABULA_TEST_SMTP_PASSWORD": password,
                    "TABULA_TEST_SMTP_CA": str(directory / "ca.pem")})
            finally:
                stop_owned(cid, name)
    return count


# PostgreSQL asks a private OpenLDAP server for one account and PAM for the other.
LDAP_BOOT = r"""
export DEBIAN_FRONTEND=noninteractive
apt-get -qq -o Acquire::Retries=2 update
apt-get -qq -y install --no-install-recommends slapd ldap-utils
mkdir -p /run/tabula /srv/ldap
cat > /run/tabula/slapd.conf <<CONF
include /etc/ldap/schema/core.schema
modulepath /usr/lib/ldap
moduleload back_mdb
database mdb
maxsize 10485760
suffix "dc=qa"
rootdn "cn=admin,dc=qa"
rootpw $POSTGRES_PASSWORD
directory /srv/ldap
CONF
slapd -f /run/tabula/slapd.conf -h ldap://127.0.0.1:389
ldapadd -x -H ldap://127.0.0.1 -D cn=admin,dc=qa -w "$POSTGRES_PASSWORD" <<LDIF
dn: dc=qa
objectClass: dcObject
objectClass: organization
o: qa
dc: qa

dn: cn=ldapuser,dc=qa
objectClass: person
cn: ldapuser
sn: ldapuser
userPassword: $POSTGRES_PASSWORD
LDIF
useradd -M pamuser
printf 'pamuser:%s\n' "$POSTGRES_PASSWORD" | chpasswd
usermod -aG shadow postgres
printf 'auth required pam_unix.so\naccount required pam_unix.so\n' > /etc/pam.d/tabula
cat > /docker-entrypoint-initdb.d/accounts.sh <<'INIT'
psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c 'CREATE ROLE ldapuser LOGIN' -c 'CREATE ROLE pamuser LOGIN'
cat > "$PGDATA/pg_hba.conf" <<'HBA'
local all all trust
host all ldapuser all ldap ldapserver=127.0.0.1 ldapprefix="cn=" ldapsuffix=",dc=qa"
host all pamuser all pam pamservice=tabula
host all all all scram-sha-256
HBA
INIT
exec docker-entrypoint.sh postgres
"""

MARIADB_PAM_BOOT = r"""
useradd -M pamuser
printf 'pamuser:%s\n' "$MYSQL_ROOT_PASSWORD" | chpasswd
printf 'auth required pam_unix.so\naccount required pam_unix.so\n' > /etc/pam.d/tabula
cat > /docker-entrypoint-initdb.d/accounts.sql <<'INIT'
CREATE USER pamuser IDENTIFIED VIA pam USING 'tabula';
GRANT SELECT ON tabula_sandbox.* TO pamuser;
INIT
exec docker-entrypoint.sh mariadbd --plugin-load-add=auth_pam --pam-use-cleartext-plugin=ON
"""


def accounts_suite(binary):
    count = 0
    for engine, image, boot, users, options in (
            ("postgres", "postgres:17-trixie", LDAP_BOOT, "ldapuser,pamuser", ""),
            # The server signs its own certificate, so only encryption can be required.
            ("mariadb", IMAGES["mariadb"][0], MARIADB_PAM_BOOT, "pamuser", "?sslmode=no-verify")):
        password = "Qa7" + secrets.token_hex(20)
        scheme, user, db, _, env, _, probe = configuration(engine, password)
        name = "tabula-live-accounts-" + secrets.token_hex(6)
        say(f"  Starting {image} · {users}")
        port = IMAGES[engine][1]
        args = ["run", "--detach", "--name", name, "--label", "dev.tabula=integration",
                "--publish", f"127.0.0.1::{port}"]
        for key in env:
            args.extend(["--env", key])
        cid = docker(*args, image, "sh", "-ec", boot, env={**os.environ, **env}, timeout=600).stdout.strip()
        try:
            try:
                wait_ready(cid, probe)
            except RuntimeError:
                log = docker("logs", "--tail", "20", cid, check=False)
                say(re.sub(r"Qa7[0-9a-f]{40}", "[redacted]", log.stdout + log.stderr))
                raise
            endpoint = docker("port", cid, f"{port}/tcp").stdout.strip().rsplit(":", 1)[1]
            count += run_checks(binary, engine, "", ["live_external_sign_in"], extra_env={
                "TABULA_TEST_EXTERNAL_URI": f"{scheme}://{user}:{password}@127.0.0.1:{endpoint}/{db}{options}",
                "TABULA_TEST_EXTERNAL_USERS": users})
        finally:
            stop_owned(cid, name)
    return count


# A private KDC next to PostgreSQL. Only its two loopback ports are published.
KERBEROS_BOOT = r"""
export DEBIAN_FRONTEND=noninteractive
apt-get -qq -o Acquire::Retries=2 update
apt-get -qq -y install --no-install-recommends krb5-kdc krb5-admin-server
cat > /etc/krb5.conf <<CONF
[libdefaults]
default_realm = QA.TEST
dns_lookup_kdc = false
rdns = false
[realms]
QA.TEST = { kdc = 127.0.0.1 }
CONF
mkdir -p /etc/krb5kdc /srv/keys
printf '%s\n%s\n' "$POSTGRES_PASSWORD" "$POSTGRES_PASSWORD" | kdb5_util create -s -r QA.TEST
kadmin.local -q "addprinc -pw $POSTGRES_PASSWORD alice@QA.TEST" > /dev/null
for service in postgres mongodb; do
  kadmin.local -q "addprinc -randkey $service/localhost@QA.TEST"
  kadmin.local -q "ktadd -k /srv/keys/$service $service/localhost@QA.TEST"
done
chown postgres /srv/keys/postgres
krb5kdc
cat > /docker-entrypoint-initdb.d/kerberos.sh <<'INIT'
psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c 'CREATE ROLE alice LOGIN' -c 'CREATE ROLE bob LOGIN'
cat > "$PGDATA/pg_hba.conf" <<'HBA'
local all all trust
host all qa all scram-sha-256
host all all all gss include_realm=0 krb_realm=QA.TEST
HBA
INIT
exec docker-entrypoint.sh postgres -c krb_server_keyfile=/srv/keys/postgres
"""

# MongoDB's community server has no Kerberos. Percona's build of the same server does.
KERBEROS_MONGO_IMAGE = "percona/percona-server-mongodb:8.0"
KERBEROS_MONGO_BOOT = r"""
printf '%s' "$SERVICE_KEYS" | base64 -d > /tmp/mongodb.keytab
chmod 600 /tmp/mongodb.keytab
export KRB5_KTNAME=/tmp/mongodb.keytab
exec /entrypoint.sh mongod --bind_ip_all --setParameter authenticationMechanisms=GSSAPI,SCRAM-SHA-256 --setParameter saslHostName=localhost
"""


@contextlib.contextmanager
def service(label, image, ports, env, boot, probe):
    name = f"tabula-live-{label}-" + secrets.token_hex(6)
    args = ["run", "--detach", "--name", name, "--label", "dev.tabula=integration"]
    for port in ports:
        args.extend(["--publish", f"127.0.0.1::{port}"])
    for key in env:
        args.extend(["--env", key])
    say(f"  Starting {image}")
    cid = docker(*args, image, "sh", "-ec", boot, env={**os.environ, **env}, timeout=600).stdout.strip()
    try:
        try:
            wait_ready(cid, probe)
        except RuntimeError:
            log = docker("logs", "--tail", "20", cid, check=False)
            say(re.sub(r"Qa7[0-9a-f]{40}", "[redacted]", log.stdout + log.stderr))
            raise
        yield cid, [docker("port", cid, f"{p}/tcp").stdout.strip().rsplit(":", 1)[1] for p in ports]
    finally:
        stop_owned(cid, name)


def kerberos_suite(binary):
    password = "Qa7" + secrets.token_hex(20)
    _, _, db, _, pg_env, _, pg_probe = configuration("postgres", password)
    _, _, _, _, mongo_env, _, mongo_probe = configuration("mongodb", password)
    count = 0
    with tempfile.TemporaryDirectory(prefix="tabula-krb-") as home, \
            service("kdc", "postgres:17-trixie", (5432, 88), pg_env, KERBEROS_BOOT, pg_probe) as (kdc, ports):
        keys = docker("exec", kdc, "base64", "-w0", "/srv/keys/mongodb").stdout.strip()
        home = Path(home)
        # Heimdal, which macOS uses, needs the transport in the address. MIT reads the limit below.
        transport = "tcp/" if sys.platform == "darwin" else ""
        (home / "krb5.conf").write_text(
            "[libdefaults]\ndefault_realm = QA.TEST\ndns_lookup_kdc = false\nrdns = false\n"
            "dns_canonicalize_hostname = false\nudp_preference_limit = 1\n"
            f"[realms]\nQA.TEST = {{\n  kdc = {transport}127.0.0.1:{ports[1]}\n}}\n"
            "[domain_realm]\nlocalhost = QA.TEST\n")
        env = {"KRB5_CONFIG": str(home / "krb5.conf"), "KRB5CCNAME": f"FILE:{home / 'tickets'}"}
        stdin = ["--password-file=STDIN"] if sys.platform == "darwin" else []
        subprocess.run(["kinit", *stdin, "alice@QA.TEST"], input=password + "\n", text=True,
                       capture_output=True, check=True, timeout=30, env={**os.environ, **env})
        with service("mongo", KERBEROS_MONGO_IMAGE, (27017,), {**mongo_env, "SERVICE_KEYS": keys},
                     KERBEROS_MONGO_BOOT, mongo_probe) as (mongo, mongo_ports):
            docker("exec", mongo, "sh", "-ec", "exec mongosh --quiet --eval '"
                   'db.getSiblingDB("admin").auth(process.env.MONGO_INITDB_ROOT_USERNAME, '
                   "process.env.MONGO_INITDB_ROOT_PASSWORD); "
                   'db.getSiblingDB("$external").createUser({user: "alice@QA.TEST", '
                   'roles: [{role: "read", db: "tabula_sandbox"}]})\'')
            env.update({
                "TABULA_TEST_KERBEROS_POSTGRES":
                    f"postgresql://alice@localhost:{ports[0]}/{db}?sslmode=disable",
                "TABULA_TEST_KERBEROS_MONGODB":
                    f"mongodb://alice%40QA.TEST@localhost:{mongo_ports[0]}/{db}"
                    "?authMechanism=GSSAPI&authSource=$external"})
            for ticket in ("yes", "no"):
                if ticket == "no":
                    env["KRB5CCNAME"] = f"FILE:{home / 'empty'}"
                say(f"  Ticket: {ticket}")
                count += run_checks(binary, "kerberos", "", ["live_kerberos_"],
                                    extra_env={**env, "TABULA_TEST_KERBEROS_TICKET": ticket})
    return count


def run_checks(binary, engine, uri, filters, destination=None, topology=None, extra_env=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith("TABULA_TEST_")}
    key = "TABULA_TEST_" + engine.upper()
    env.update({"TABULA_TEST_STUDIO_URI": uri, key + "_URI": uri, key + "_DUMP_URI": uri})
    if extra_env:
        env.update(extra_env)
    if topology:
        env["TABULA_TEST_REDIS_TOPOLOGY"] = topology
    if destination:
        env["TABULA_TEST_DESTINATION_URI"] = destination
    count = 0
    for test in filters:
        # One filter per process so a renamed or ignored check cannot look
        # like a pass. Follow-up checks run only after a clean teardown.
        result = subprocess.run(
            [binary, "--ignored", "--test-threads=1", test],
            cwd=ROOT, env=env, text=True, capture_output=True, timeout=300
        )
        output = re.sub(r"Qa7[0-9a-f]{40}", "[redacted]", result.stdout + result.stderr)
        passed = re.findall(r"^test ([\w:]+) \.\.\. ok$", output, re.M)
        if result.returncode or not passed:
            raise RuntimeError(f"{test} did not pass\n{output[-3000:]}")
        for name in passed:
            say(f"    OK {name}")
        count += len(passed)
    return count


def suite(binary, engine):
    image = engine
    if engine in ("redis-json", "valkey"):
        engine = "redis"
    if engine == "mongodb-replica":
        with instance(image) as uri:
            return run_checks(binary, "mongodb", uri, ["live_admin_metrics_and_directory",
                                                       "live_monitor_reads_statements_and_replication"],
                              extra_env={"TABULA_TEST_REPLICA_SET": "rs0"})
    filters = ["live_admin_metrics_and_directory"]
    if engine != "redis":
        filters.append("live_monitor_reads_statements_and_replication")
    if engine in RELATIONAL or engine == "clickhouse":
        filters.extend(["live_admin_disposable_role_and_table", "live_assistant_metadata_excludes",
                        "live_column_comments_change_nothing_else",
                        "live_new_table_from_a_file", "live_model_table_from_scratch"])
    if engine in RELATIONAL:
        filters.extend(["live_file_exchange_and_masking",
                        "live_model_reverse_forward_and_difference",
                        "live_sql_editing_equivalence", "live_stale_grid_writes", "live_cell_files",
                        "test_should_match_live_dashboard_with_grouped_sql",
                        "test_should_match_advanced_charts_to_live_sql"])
    # Oracle covers the same ground with its own dialect under `oracle_driver_live_`.
    if engine in ACCOUNTS or engine == "sqlserver":
        filters.extend(["live_relational_object_designer", "live_selected_structure_synchronization",
                        "live_column_changes_keep_defaults_and_comments"])
    if engine in ACCOUNTS or engine == "clickhouse":
        filters.append("live_large_results")
    if engine in ACCOUNTS:
        filters.extend(["live_connection_options", "live_copy_in_the_same_engine",
                        "live_assistant_compares_names",
                        "test_should_manage_live_sql_logins_and_direct_grants",
                        "test_should_release_live_sql_sessions_on_a_non_tokio_ui_thread"])
    if engine in ("oracle", "sqlserver"):
        filters.append("live_server_backup_round_trip")
    if engine in RELATIONAL:
        filters.extend(["live_extended_object_kinds", "live_identical_tables_need_no_changes"])
    if engine == "oracle":
        filters.append("live_oracle_logins_grants_and_system_privileges")
        filters.extend(["live_oracle_debugger_steps_through_packages", "live_oracle_debugger_stops_targets"])
    if engine in ("mysql", "mariadb"):
        filters.append("live_mysql_statement_profile")
    if engine in ("postgres", "mysql", "mariadb", "clickhouse"):
        filters.append("live_read_only_")
    if engine in ("postgres", "mysql", "mariadb"):
        filters.append("live_writes_")
    if engine == "postgres":
        filters.extend(["test_should_enforce_live_postgres_row_security", "live_references_to_other_schemas"])
    if engine in ("redis", "mongodb"):
        filters.extend([f"engine::{engine}::reading::tests::live_", "live_agent_reads_without_sql"])
    if engine == "redis":
        filters.extend(["live_redis_odd_set_pages_and_binary_values", "live_redis_typed_edits_and_expiration",
                        "live_redis_pubsub_roundtrip", "live_redis_backup_restore_and_corruption",
                        "live_redis_private_session", "test_should_edit_live_bitmaps_sketches_geo_and_groups",
                        "test_should_measure_live_redis_memory_and_capture_metadata",
                        "test_should_manage_live_redis_users_and_permissions"])
        if image == "redis-json":
            filters.append("test_should_edit_and_inspect_live_redis_json")
    if engine == "mongodb":
        filters.extend(["live_mongodb_queries_documents_and_concurrent_changes",
                        "live_mongodb_files_backup_and_restore",
                        "test_should_manage_live_gridfs_revisions_and_verify_binary_integrity",
                        "test_should_execute_live_mongosh_shorthand_and_preserve_bson",
                        "test_should_manage_live_mongo_indexes_validators_and_views",
                        "test_should_manage_live_mongo_users_and_roles"])
    if engine != "oracle":
        filters.append("live_connects_through_a_proxy")
    filters.append(f"{engine}_driver_live_")
    filters.append("live_job_steps_and_artifacts")
    if engine in ("postgres", "mysql"):
        # The last one, because it clears the database and leaves its own tables.
        filters.append("live_agent_questions_have_these_answers")
    with instance(image) as uri:
        return run_checks(binary, engine, uri, filters,
                          extra_env={"TABULA_TEST_ACCOUNT_FIXTURE": engine,
                                     **({"TABULA_TEST_REDIS_TOPOLOGY": "standalone"} if engine == "redis" else {})})


def pair(binary, a, b):
    with instance(a) as uri, instance(b) as destination:
        return run_checks(binary, a, uri, ["live_cross_engine_transfer_and_sync",
                                             "live_multitable_copy_sync_and_conflict",
                                             "live_job_cross_server_sequence",
                                             "test_should_stream_large_cross_engine_copy", "live_paste_picks_a_free_name"], destination)


def run_job(binary, job, args, label=""):
    """The number of checks that passed, or None after a failure."""
    CURRENT.label = label
    name = " → ".join(job)
    say(name)
    try:
        if name == "secure":
            return secure_suite(binary)
        if name == "mail":
            return mail_suite(binary)
        if name == "accounts":
            return accounts_suite(binary)
        if name == "kerberos":
            return kerberos_suite(binary)
        if name == "pg-debugger":
            with instance("postgres", debugger=True) as uri:
                return run_checks(binary, "postgres", uri, ["live_pg_debugger_"],
                                  extra_env={"TABULA_TEST_DEBUGGER_URI": uri})
        if name == "odbc":
            return odbc_suite(binary, args.odbc_postgres_driver)
        if name in ("cluster", "sentinel"):
            return topology_suite(binary, name)
        return suite(binary, *job) if len(job) == 1 else pair(binary, *job)
    except (RuntimeError, subprocess.SubprocessError) as err:
        msg = err.stderr if isinstance(err, subprocess.CalledProcessError) else str(err)
        say("  FAIL", name, re.sub(r"Qa7[0-9a-f]{40}", "[redacted]", msg))
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engines", nargs="*", help=", ".join(IMAGES))
    parser.add_argument("--pairs", action="store_true", help="also test both transfer directions between all selected relational servers")
    parser.add_argument("--pair", action="append", default=[], metavar="FROM:TO", help="run a specific pair")
    parser.add_argument("--topologies", action="store_true", help="test Redis Cluster and Sentinel, optionally with other suites")
    parser.add_argument("--secure", action="store_true", help="test SSH forwarding, host validation and TLS against PostgreSQL and MySQL")
    parser.add_argument("--mail", action="store_true", help="test job notifications against a private SMTP server")
    parser.add_argument("--accounts", action="store_true", help="test LDAP and PAM accounts of PostgreSQL and MariaDB")
    parser.add_argument("--kerberos", action="store_true", help="test Kerberos tickets with PostgreSQL and MongoDB")
    parser.add_argument("--pg-debugger", action="store_true", help="run PL/pgSQL tests with a temporary Debian PostgreSQL + PGDG pldebugger")
    parser.add_argument("--odbc-postgres-driver", type=Path, metavar="PATH", help="test ODBC with a trusted psqlodbc driver library (unixODBC)")
    parser.add_argument("--jobs", type=int, default=1, choices=range(1, 9), metavar="N",
                        help="run up to N suites at the same time (each starts its own servers)")
    args = parser.parse_args()
    if args.odbc_postgres_driver:
        args.odbc_postgres_driver = args.odbc_postgres_driver.resolve()
        if not args.odbc_postgres_driver.is_file() or any(c in str(args.odbc_postgres_driver) for c in "\r\n"):
            parser.error("expected path to a psqlodbc shared library")
    optional = args.secure or args.topologies or args.odbc_postgres_driver or args.pg_debugger or args.mail or args.accounts or args.kerberos
    engines = list(dict.fromkeys(args.engines or ([] if args.pair or (optional and not args.pairs) else DEFAULT)))
    if not set(engines).issubset(IMAGES):
        parser.error("unknown engine")
    pairs = [tuple(p.split(":")) for p in args.pair]
    if args.pairs:
        pairs += [(a, b) for a in engines for b in engines if a != b and a in RELATIONAL and b in RELATIONAL]
    if any(len(p) != 2 or not set(p).issubset(RELATIONAL) for p in pairs):
        parser.error("use a relational engine pair, e.g. postgres:mysql")
    docker("version", "--format", "{{.Server.Version}}")
    binary = test_binary()
    jobs = [(e,) for e in engines] + list(dict.fromkeys(pairs))
    if args.topologies:
        jobs += [("cluster",), ("sentinel",)]
    if args.odbc_postgres_driver:
        jobs += [("odbc",)]
    if args.mail:
        jobs += [("mail",)]
    if args.accounts:
        jobs += [("accounts",)]
    if args.kerberos:
        jobs += [("kerberos",)]
    if args.secure:
        jobs += [("secure",)]
    if args.pg_debugger:
        jobs += [("pg-debugger",)]
    if args.jobs > 1:
        with ThreadPoolExecutor(args.jobs) as pool:
            results = list(pool.map(lambda job: run_job(binary, job, args, f"[{' → '.join(job)}] "), jobs))
    else:
        results = [run_job(binary, job, args) for job in jobs]
    passed = sum(count or 0 for count in results)
    failed = [" → ".join(job) for job, count in zip(jobs, results) if count is None]
    print(f"{passed} checks passed in completed suites. {len(failed)} failed suites.", flush=True)
    if failed:
        print("Failures:", ", ".join(failed))
        return 1
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    sys.exit(main())
