# Run Sprocket behind Caddy

Keep Sprocket on `127.0.0.1:8080` and expose only Caddy. The [Caddyfile](Caddyfile) terminates TLS
and requires a client certificate for every request, including Swagger UI and the OpenAPI document.
It forwards requests over HTTP on loopback.
**Private-network placement alone is not authentication.**

## Who can use the server

Sprocket has no built-in authentication, per-user permissions, or tenant isolation. Anyone who can
reach its listener can submit workflows, inspect runs and task logs, and cancel other people's runs.
Workflows can use the files, credentials, and compute resources available to the execution backend.
Grant client certificates only to people and services you trust with all of these capabilities.

Use a dedicated host or network namespace. Other processes on the same loopback network can bypass
Caddy, including local tasks that share the host network. Keep untrusted workloads off that network.
Run Sprocket with the least privileges it needs. Restrict workflow sources to reviewed, read-only
directories or URL prefixes you control. Source allowlists do not sandbox workflow commands.

If your deployment requires a separate proxy host, `sprocket dev server start` requires
`--allow-non-loopback` for any host that resolves to a non-loopback address. The flag acknowledges
the risk and adds no access control. Restrict the listener to the proxy and protect the link between
the hosts. The single-host example below needs no opt-in.

## Test the example

From the repository root, with Rust, Python 3.10 or later, OpenSSL and Caddy 2.11.9 on `PATH`, run

```shell
cargo build --locked --bin sprocket
python3 tests/deployment/caddy.py
```

The test creates temporary certificates and starts both processes on loopback. It checks the
authenticated response against the running server, rejects missing and untrusted certificates,
verifies header removal and origin and size limits, and checks the logs for test secrets. It prints
`Caddy deployment test passed` on success.

## Deploy on one host

1. Start Sprocket from a trusted working directory with a configured execution backend. For example,
   with the default Docker backend and reviewed workflows in `/srv/workflows`, run

   ```shell
   sprocket dev server start --skip-config-search --allowed-file-paths /srv/workflows
   ```

2. Copy the [Caddyfile](Caddyfile) to a separate directory readable by Caddy. Put the server
   certificate chain in `server.pem`, its private key in `server.key`, and the public certificate of
   a dedicated client certificate authority (CA) in `client-ca.pem`. Keep the CA signing key off the
   host. Protect private keys from other users and workflows. Caddy accepts every valid client
   certificate from this CA.

3. In that directory, set `SITE_HOST` to the DNS name on the server certificate and `BIND_ADDRESS`
   to the interface address Caddy should listen on. Both default to local access. Replace the
   example values with your own and expose only the HTTPS port.

   ```shell
   export SITE_HOST=workflows.example.org BIND_ADDRESS=192.0.2.10
   caddy validate --config Caddyfile
   caddy run --config Caddyfile
   ```

4. On the client, use the CA that issued the server certificate and a client certificate and key.
   The Sprocket CLI client uses plain HTTP, so use an HTTPS client that supports mutual TLS here.

   ```shell
   curl --fail --cacert server-ca.pem --cert client.pem --key client.key \
     https://workflows.example.org:8443/api/v1/info
   ```

   Expect JSON with `state` set to `running`. Repeat without `--cert` and `--key` and verify TLS
   fails. Confirm that remote clients cannot connect directly to port 8080.

## Proxy settings

- **Ports.** `HTTPS_PORT` defaults to `8443`. If you change Sprocket's `--port`, set `SPROCKET_PORT`
  to match. Keep both processes on the same host so the upstream HTTP connection stays on loopback.
- **Identity and CORS.** Sprocket trusts no identity headers. The proxy strips `Authorization`,
  `Proxy-Authorization`, `Cookie`, `Forwarded`, `Remote-User`, and `X-*` headers. It rejects
  requests with a foreign `Origin` with HTTP 403. Leave `--allowed-origins` unset. CORS cannot
  authenticate clients, which may omit `Origin` entirely.
- **Limits.** The proxy limits request bodies to 1 MiB (HTTP 413). It allows 5 seconds to read
  headers, 30 seconds to read the request, 2 minutes to write the response, and 1 minute of idle
  time. It allows 3 seconds to connect to Sprocket and 1 minute for response headers. An HTTP
  timeout does not cancel a submitted workflow. Check run status before retrying.
- **Logs.** The example leaves access logging off and removes request and response header details
  from Caddy's error logs. Sprocket traces route templates without query strings. Keep credentials
  out of URLs and workflow output. Restrict access to logs and run artifacts, and redact
  credentials, cookies, query strings, and request bodies before exporting logs.
