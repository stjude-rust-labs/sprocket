"""Run the Caddy deployment test with a built Sprocket binary and Caddy 2.11.9."""

import argparse
import http.client
import json
import os
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import time

from contextlib import closing, contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

ROOT = Path(__file__).resolve().parents[2]
HOST = "127.0.0.1"
INFO = "/api/v1/info"
QUERY_SECRET = "deployment-query-sentinel"
AUTH_SECRET = "deployment-auth-sentinel"


def generate_certificates(directory):
    # A config file works with both OpenSSL and LibreSSL.
    (directory / "cert.cnf").write_text(
        """[req]
distinguished_name = dn
[dn]
[server]
subjectAltName = DNS:localhost,IP:127.0.0.1
extendedKeyUsage = serverAuth
[ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign
[client]
extendedKeyUsage = clientAuth
""",
        encoding="utf-8",
    )
    for name, extensions in (
        ("server", "server"),
        ("client-ca", "ca"),
        ("untrusted", "client"),
        ("client", None),
    ):
        command = [
            "openssl",
            "req",
            "-config",
            "cert.cnf",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            f"/CN={name}",
            "-keyout",
            f"{name}.key",
        ]
        if extensions is None:
            command += ["-out", "client.csr"]
        else:
            command += [
                "-x509",
                "-days",
                "1",
                "-extensions",
                extensions,
                "-out",
                f"{name}.pem",
            ]
        subprocess.run(
            command, cwd=directory, check=True, timeout=30, stderr=subprocess.PIPE
        )
    subprocess.run(
        [
            "openssl",
            "x509",
            "-req",
            "-in",
            "client.csr",
            "-CA",
            "client-ca.pem",
            "-CAkey",
            "client-ca.key",
            "-CAcreateserial",
            "-days",
            "1",
            "-out",
            "client.pem",
            "-extfile",
            "cert.cnf",
            "-extensions",
            "client",
        ],
        cwd=directory,
        check=True,
        timeout=30,
        stderr=subprocess.PIPE,
    )


@contextmanager
def daemon(args, directory, env, log):
    with log.open("wb") as output:
        process = subprocess.Popen(
            args,
            cwd=directory,
            env=env,
            stdout=output,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
        )
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


def request(port, path=INFO, *, tls=None, method="GET", headers=None, body=None):
    if tls is None:
        conn = http.client.HTTPConnection(HOST, port, timeout=2)
    else:
        conn = http.client.HTTPSConnection("localhost", port, context=tls, timeout=2)
    with closing(conn):
        conn.request(method, path, body=body, headers=headers or {})
        with conn.getresponse() as response:
            return response.status, response.headers, response.read(4096)


def tls_context(directory, client=None):
    context = ssl.create_default_context(cafile=str(directory / "server.pem"))
    # TLS 1.2 reports a missing client certificate during the handshake.
    context.maximum_version = ssl.TLSVersion.TLSv1_2
    if client is not None:
        context.load_cert_chain(
            directory / f"{client}.pem", directory / f"{client}.key"
        )
    return context


def wait_for(process, name, probe):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"{name} exited with status {process.returncode}")
        try:
            result = probe()
            if result is not None:
                return result
        except (ConnectionError, TimeoutError):
            pass
        time.sleep(0.1)
    raise RuntimeError(f"timed out waiting for {name}")


def require_tls_rejection(port, context, label):
    try:
        status, _, _ = request(port, tls=context)
    except ssl.SSLError as error:
        if error.reason in {
            "SSLV3_ALERT_BAD_CERTIFICATE",
            "SSLV3_ALERT_HANDSHAKE_FAILURE",
            "TLSV1_ALERT_UNKNOWN_CA",
        }:
            return
        raise RuntimeError(
            f"{label} failed with an unexpected TLS error: {error}"
        ) from error
    raise RuntimeError(f"{label} returned HTTP {status}; expected TLS rejection")


def backend_info(port, output):
    status, _, body = request(port)
    if status != 200:
        raise RuntimeError(f"direct Sprocket info returned HTTP {status}: {body!r}")
    info = json.loads(body)
    if info.get("state") != "running" or info.get("output_dir") != str(output):
        raise RuntimeError(f"unexpected Sprocket info: {info!r}")
    return info


def check_proxy(port, caddy, directory, backend):
    client = tls_context(directory, "client")
    status, headers, body = wait_for(
        caddy,
        "Caddy",
        lambda: request(
            port,
            f"{INFO}?token={QUERY_SECRET}",
            tls=client,
            headers={"Authorization": f"Bearer {AUTH_SECRET}"},
        ),
    )
    if status != 200 or json.loads(body) != backend:
        raise RuntimeError(f"proxied Sprocket info returned HTTP {status}: {body!r}")
    if "Access-Control-Allow-Origin" in headers:
        raise RuntimeError("Caddy added an Access-Control-Allow-Origin header")

    require_tls_rejection(
        port, tls_context(directory), "request without a client certificate"
    )
    require_tls_rejection(
        port, tls_context(directory, "untrusted"), "untrusted client certificate"
    )

    status, headers, body = request(
        port, tls=client, headers={"Origin": "https://other.example"}
    )
    if status != 403 or "Access-Control-Allow-Origin" in headers:
        raise RuntimeError(
            f"foreign Origin returned HTTP {status} with headers {headers!s}: {body!r}"
        )

    # A rejected submission must not log source credentials or workflow inputs.
    status, _, response = request(
        port,
        "/api/v1/runs",
        tls=client,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Origin": f"https://localhost:{port}",
        },
        body=json.dumps(
            {
                "source": f"https://blocked.invalid/workflow.wdl?token={QUERY_SECRET}",
                "inputs": {"secret": AUTH_SECRET},
            }
        ),
    )
    if status != 403 or json.loads(response).get("kind") != "Forbidden":
        raise RuntimeError(f"unexpected Sprocket rejection: HTTP {status} {response!r}")

    # Caddy should reject the declared size before asking for the body.
    status, _, response = request(
        port,
        f"/api/v1/runs?token={QUERY_SECRET}",
        tls=client,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {AUTH_SECRET}",
            "Content-Length": str(1024 * 1024 + 1),
            "Expect": "100-continue",
        },
    )
    if status != 413:
        raise RuntimeError(f"oversized POST returned HTTP {status}: {response!r}")


@contextmanager
def proxy(directory, env, backend_port, log):
    with socket.socket() as listener:
        listener.bind((HOST, 0))
        port = listener.getsockname()[1]
    caddy_env = dict(
        env,
        BIND_ADDRESS=HOST,
        SITE_HOST="localhost",
        SPROCKET_PORT=str(backend_port),
        HTTPS_PORT=str(port),
    )
    command = ["caddy", "run", "--config", str(ROOT / "examples/caddy/Caddyfile")]
    with daemon(command, directory, caddy_env, log) as caddy:
        yield port, caddy


class HeaderProbe(BaseHTTPRequestHandler):
    """Report which headers arrived without adding a test endpoint to Sprocket."""

    def do_GET(self):
        self.send_response_only(200)
        self.end_headers()
        self.wfile.write(json.dumps([name.lower() for name in self.headers]).encode())


def check_headers(directory, env, log):
    names = {
        "Authorization",
        "Cookie",
        "Proxy-Authorization",
        "Forwarded",
        "Remote-User",
        "X-Forwarded-For",
        "X-Forwarded-User",
        "X-Real-IP",
        "X-Auth-Request-User",
    }
    client = tls_context(directory, "client")
    with HTTPServer((HOST, 0), HeaderProbe) as upstream:
        upstream.timeout = 20
        Thread(target=upstream.handle_request, daemon=True).start()
        with proxy(directory, env, upstream.server_port, log) as (port, caddy):
            status, _, body = wait_for(
                caddy,
                "Caddy header check",
                lambda: request(
                    port, tls=client, headers=dict.fromkeys(names, AUTH_SECRET)
                ),
            )
            if status != 200 or {name.lower() for name in names}.intersection(
                json.loads(body)
            ):
                raise RuntimeError(
                    f"unexpected upstream headers: HTTP {status} {body!r}"
                )


def run_test(sprocket, directory):
    generate_certificates(directory)
    (directory / "server.toml").write_text(
        '[server.engine]\nbackend = "local"\n[server.engine.backends.local]\ntype = "local"\n',
        encoding="utf-8",
    )
    output = directory / "runs"
    output.mkdir()
    env = dict(
        os.environ,
        RUST_LOG="info,sprocket::system::v1::exec::svc::run_manager=trace",
        XDG_CONFIG_HOME=str(directory / "config"),
        XDG_DATA_HOME=str(directory / "data"),
        XDG_CACHE_HOME=str(directory / "cache"),
    )
    backend_log = directory / "sprocket.log"
    caddy_log = directory / "caddy.log"
    probe_log = directory / "probe.log"
    command = [
        str(sprocket),
        "dev",
        "server",
        "start",
        "--port",
        "0",
        "--skip-config-search",
        "--config",
        "server.toml",
        "--output-dir",
        str(output),
        "--allowed-urls",
        f"https://example.invalid/workflows/?token={QUERY_SECRET}",
        "--color",
        "never",
    ]
    try:
        with daemon(command, directory, env, backend_log) as process:
            listening = re.compile(r"server listening on 127\.0\.0\.1:(\d+)")
            match = wait_for(
                process,
                "Sprocket loopback listener",
                lambda: listening.search(backend_log.read_text(encoding="utf-8")),
            )
            backend_port = int(match[1])
            info = wait_for(
                process, "Sprocket HTTP API", lambda: backend_info(backend_port, output)
            )
            with proxy(directory, env, backend_port, caddy_log) as (caddy_port, caddy):
                check_proxy(caddy_port, caddy, directory, info)

        check_headers(directory, env, probe_log)
        for log in (backend_log, caddy_log, probe_log):
            contents = log.read_text(encoding="utf-8")
            if log == backend_log and INFO not in contents:
                raise RuntimeError(f"{log.name} did not log the info request")
            if QUERY_SECRET in contents or AUTH_SECRET in contents:
                raise RuntimeError(f"{log.name} logged a request secret")
    except Exception:
        for log in (backend_log, caddy_log, probe_log):
            if log.exists():
                print(
                    f"--- {log.name} ---\n{log.read_text(encoding='utf-8')}",
                    file=sys.stderr,
                )
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "sprocket", type=Path, nargs="?", default=ROOT / "target/debug/sprocket"
    )
    args = parser.parse_args()
    sprocket = args.sprocket.resolve()
    if not sprocket.is_file():
        parser.error(f"build Sprocket or provide a path to the binary: {sprocket}")
    try:
        with tempfile.TemporaryDirectory(prefix="sprocket-caddy-") as directory:
            run_test(sprocket, Path(directory).resolve())
    except subprocess.CalledProcessError as error:
        sys.exit(f"OpenSSL failed: {error.stderr.decode(errors='replace')}")
    except (
        OSError,
        ValueError,
        RuntimeError,
        http.client.HTTPException,
        subprocess.TimeoutExpired,
    ) as error:
        sys.exit(f"Caddy deployment test failed: {error}")
    print("Caddy deployment test passed")


if __name__ == "__main__":
    main()
