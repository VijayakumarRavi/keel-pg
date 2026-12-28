"""Isolated failure drills. Only disposable, labelled Docker resources are used."""
import os
import re
import secrets
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

IMAGE = os.getenv("KEEL_TEST_IMAGE", "keel-pg:test")
LABEL = "dev.keel-pg.test=1"


def docker(*args, check=True, timeout=120):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} failed: {result.stderr[-1200:]}")
    return result.stdout.strip()


def eventually(test, seconds=90):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if test():
            return
        time.sleep(0.5)
    raise AssertionError(f"condition unmet after {seconds}s")


class Cluster(unittest.TestCase):
    def setUp(self):
        self.name = "keel-" + secrets.token_hex(5)
        self.options = []
        self.data = self.volume()
        self.repo = self.volume()
        self.addCleanup(self.remove)

    def volume(self):
        name = docker("volume", "create", "--label", LABEL)
        self.addCleanup(docker, "volume", "rm", name, check=False)
        return name

    def remove(self):
        docker("rm", "-fv", self.name, check=False)

    def start(self, *extra, wait=True, cron=None):
        docker("create", "--name", self.name, "--label", LABEL,
               "-e", "POSTGRES_PASSWORD=disposable", "-e", "PGDATA=/var/lib/postgresql/data",
               "-v", self.data + ":/var/lib/postgresql/data", "-v", self.repo + ":/var/lib/pgbackrest",
               *self.options, *extra, IMAGE)
        if cron:
            docker("cp", str(cron), self.name + ":/tmp/keel-cron")
        docker("start", self.name)
        if wait:
            self.ready()

    def ready(self):
        def probe():
            if docker("inspect", "-f", "{{.State.Running}}", self.name) != "true":
                self.fail(docker("logs", "--tail", "15", self.name))
            return self.http("readyz") == "ready"
        eventually(probe, 180)

    def http(self, path):
        return docker("exec", self.name, "curl", "-sf", "--max-time", "4",
                      "http://127.0.0.1:9000/" + path, check=False)

    def pg(self, *args):
        return docker("exec", "-u", "postgres", self.name, *args)

    def sql(self, query):
        return self.pg("psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-c", query)

    def backup(self, repo=1):
        self.pg("pgbackrest", "--stanza=production", f"--repo={repo}", "--type=full", "backup")

    def stop(self):
        docker("stop", "-t", "60", self.name)
        self.assertEqual(docker("inspect", "-f", "{{.State.ExitCode}}", self.name), "0")
        self.remove()

    def rejected(self):
        self.assertEqual(docker("wait", self.name, timeout=90), "1")
        self.assertIn("SAFETY ABORT", docker("logs", self.name))
        self.remove()


class Compatibility(Cluster):
    def test_backup_restore(self):
        self.start()
        self.sql("CREATE TABLE marker AS SELECT 42 AS id")
        self.backup()
        self.stop()
        self.data = self.volume()
        self.start()
        self.assertEqual(self.sql("SELECT id FROM marker"), "42")
        self.assertEqual(self.sql("SELECT pg_is_in_recovery()"), "f")
        self.stop()


class Recovery(Cluster):
    def test_corruption_and_encryption(self):
        key = "PGBACKREST_REPO1_CIPHER_PASS="
        password = secrets.token_hex(24)
        self.start("-e", key + password)
        self.sql("CREATE TABLE marker AS SELECT 42 AS id")
        self.backup()
        self.stop()
        docker("run", "--rm", "-v", self.data + ":/data", IMAGE, "sh", "-ec",
               "printf short > /data/global/pg_control")
        self.start("-e", key + password, wait=False)
        self.rejected()
        docker("run", "--rm", "-v", self.data + ":/data:ro", IMAGE, "sh", "-ec",
               'test "$(cat /data/global/pg_control)" = short')
        self.data = self.volume()
        self.start("-e", key + "wrong", wait=False)
        self.rejected()
        self.start("-e", key + password)
        self.assertEqual(self.sql("SELECT id FROM marker"), "42")

    def test_wal_outage_interrupted_restore(self):
        self.start()
        self.sql("CREATE TABLE witness AS SELECT 1 AS id")
        self.backup()
        before = int(self.sql("SELECT failed_count FROM pg_stat_archiver"))
        docker("exec", self.name, "chmod", "000", "/var/lib/pgbackrest")
        self.sql("INSERT INTO witness VALUES (2)")
        self.sql("SELECT pg_switch_wal()")
        eventually(lambda: int(self.sql("SELECT failed_count FROM pg_stat_archiver")) > before)
        docker("exec", self.name, "chmod", "750", "/var/lib/pgbackrest")
        self.pg("pgbackrest", "--stanza=production", "check")
        self.stop()
        self.data = self.volume()
        self.start("--cpus", "0.15", wait=False)
        docker("exec", self.name, "sh", "-ec",
               'until test -s "$PGDATA/backup.manifest"; do sleep 0.01; done', timeout=45)
        docker("kill", self.name)
        self.remove()
        self.start()
        self.assertIn("interrupted restore detected", docker("logs", self.name))
        self.assertEqual(self.sql("SELECT array_agg(id ORDER BY id) FROM witness"), "{1,2}")

    def test_catch_up_after_downtime(self):
        self.start()
        self.stop()
        # Miss one whole-minute boundary with a known, matching repository.
        time.sleep(62 - time.time() % 60)
        with tempfile.TemporaryDirectory() as work:
            cron = Path(work) / "cron"
            cron.write_text("* * * * * pgbackrest --type=incr backup\n")
            self.start("-e", "CRONFILE=/tmp/keel-cron", cron=cron)
            eventually(lambda: "catching up missed backup" in docker("logs", self.name), 30)
            eventually(lambda: "incr" in self.pg("pgbackrest", "--stanza=production",
                                                "--output=json", "info"), 45)
            self.assertEqual(self.sql("SELECT 1"), "1")

    def test_reload(self):
        self.start()
        for _ in range(6):
            self.pg("sh", "-ec", "echo '* * * * * pgbackrest --type=incr backup' > /etc/pgbackrest/cronjob")
            time.sleep(0.5)
        self.pg("sh", "-ec", "echo '0 1 * * *' > /etc/pgbackrest/cronjob")
        eventually(lambda: "keel_config_reload_success 0" in self.http("metrics"))
        before = docker("logs", self.name).count("cron-triggered backup starting")
        time.sleep(65 - time.time() % 60)
        self.assertEqual(docker("logs", self.name).count("cron-triggered backup starting"), before + 1)

    def test_disk_full(self):
        self.start("--tmpfs", "/scratch:rw,size=32m", "-e", "PGBACK_DATA=/scratch",
                   "-e", "PGBACKREST_REPO1_PATH=/scratch")
        self.pg("sh", "-c", "dd if=/dev/zero of=/scratch/fill bs=1M count=40 2>/dev/null || true")
        self.assertEqual(self.pg("df", "--output=avail", "-B1", "/scratch").split()[-1], "0")
        with self.assertRaises(RuntimeError):
            self.pg("pgbackrest", "--stanza=production", "--archive-timeout=5", "--type=full", "backup")
        self.assertEqual(self.sql("SELECT 1"), "1")
        self.pg("rm", "/scratch/fill")
        self.backup()

    def test_large_backup_shutdown(self):
        self.start()
        rows = int(os.environ.get("KEEL_DRILL_ROWS", "1000000"))
        self.sql(f"CREATE TABLE bulk AS SELECT i, md5(i::text) AS payload FROM generate_series(1,{rows}) i")
        self.backup()
        with subprocess.Popen(["docker","exec","-u","postgres",self.name,"pgbackrest",
                               "--stanza=production","--type=full","backup"],
                              stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL) as job:
            eventually(lambda: self.sql("SELECT count(*) FROM pg_stat_activity WHERE application_name LIKE 'pgBackRest%'") != "0", 30)
            self.stop()
            job.wait(timeout=30)
        self.data = self.volume()
        self.start()
        self.assertEqual(self.sql("SELECT count(*) FROM bulk WHERE payload=md5(i::text)"), str(rows))


class Garage(Cluster):
    def test_secondary_loss_and_restore(self):
        network = self.name + "-network"
        garage = self.name + "-garage"
        proxy = self.name + "-proxy"
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        path = Path(work.name)
        docker("network", "create", "--label", LABEL, network)
        self.addCleanup(docker, "network", "rm", network, check=False)
        self.options = ["--network", network]
        (path / "garage.toml").write_text(f"""
metadata_dir = "/tmp/meta"
data_dir = "/tmp/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "0.0.0.0:3901"
rpc_public_addr = "127.0.0.1:3901"
rpc_secret = "{secrets.token_hex(32)}"
[s3_api]
s3_region = "garage"
api_bind_addr = "0.0.0.0:3900"
""")
        docker("create", "--label", LABEL, "--name", garage, *self.options,
               "--network-alias", "garage",
               "dxflrs/garage:v2.1.0")
        self.addCleanup(docker, "rm", "-fv", garage, check=False)

        docker("cp", str(path / "garage.toml"), garage + ":/etc/garage.toml")
        docker("start", garage)

        def cli(*args, **kwargs):
            return docker("exec", garage, "/garage", *args, **kwargs)

        eventually(lambda: "HEALTHY" in cli("status", check=False), 30)
        node = cli("node", "id", "-q").split("@")[0]
        cli("layout", "assign", "-z", "test", "-c", "1G", node)
        cli("layout", "apply", "--version", "1")
        cli("bucket", "create", "keel-backups")
        key = cli("key", "create", "test")
        access = re.search(r"GK[0-9a-f]{24}", key).group()
        secret = re.search(r"[0-9a-f]{64}", key).group()
        cli("bucket", "allow", "--read", "--write", "--owner", "keel-backups", "--key", access)
        subprocess.run(["openssl","req","-x509","-newkey","rsa:2048","-nodes","-days","1",
                        "-subj","/CN=s3","-keyout",str(path/"key"),"-out",str(path/"cert")],
                       check=True,stderr=subprocess.DEVNULL)
        (path/"nginx.conf").write_text("""
events {}
http {
  server {
    listen 443 ssl;
    ssl_certificate /test/cert;
    ssl_certificate_key /test/key;
    client_max_body_size 0;
    location / {
      proxy_set_header Host $http_host;
      proxy_pass http://garage:3900;
    }
  }
}
""")
        docker("create","--label",LABEL,"--name",proxy,*self.options,"--network-alias","s3",
               "nginx:alpine","nginx","-g","daemon off;","-c","/test/nginx.conf")
        self.addCleanup(docker,"rm","-fv",proxy,check=False)
        docker("cp", str(path), proxy + ":/test")
        docker("start", proxy)
        self.addCleanup(self.remove)
        def settings(repo):
            values = dict(TYPE="s3", PATH="/keel", S3_URI_STYLE="path", S3_ENDPOINT="s3",
                          S3_REGION="garage", S3_BUCKET="keel-backups", S3_KEY=access,
                          S3_KEY_SECRET=secret, S3_VERIFY_TLS="n")
            return [arg for k,v in values.items() for arg in ("-e",f"PGBACKREST_REPO{repo}_{k}={v}")]
        self.start(*settings(2),"-e","KEEL_RECONCILE_SECS=3")
        self.sql("CREATE TABLE offsite AS SELECT 42 AS id")
        self.backup(2)
        eventually(lambda: 'keel_repo_available{repo="2"} 1' in self.http("metrics"))
        docker("stop", proxy)
        eventually(lambda: 'keel_repo_available{repo="2"} 0' in self.http("metrics"))
        self.assertEqual(self.sql("SELECT 1"), "1")
        docker("start",proxy)
        eventually(lambda: 'keel_repo_available{repo="2"} 1' in self.http("metrics"))
        self.stop()
        self.data, self.repo = self.volume(), self.volume()
        self.start(*settings(1))
        self.assertEqual(self.sql("SELECT id FROM offsite"), "42")


if __name__ == "__main__":
    unittest.main(verbosity=2)
