#!/usr/bin/env python3
# Tests for tools/hyclone-rootfs (fork fix F4: verified packages).
#
# usage: python3 -I test_rootfs.py <path to hyclone-rootfs>
#
# Runs a local HTTPS server with a throwaway CA (needs the openssl command)
# and checks that hyclone-rootfs installs only packages whose size and sha256
# match a manifest pinned by its own sha256, over HTTPS only, and that a
# failed download never leaves a file behind.

import hashlib
import http.server
import json
import os
import shutil
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading

TOOL = os.path.abspath(sys.argv[1])
failures = 0


def check(condition, what):
    global failures
    print("%s: %s" % ("PASS" if condition else "FAIL", what))
    if not condition:
        failures += 1


class Server:
    """HTTPS server whose answer for each path can be changed per test."""

    def __init__(self, workdir):
        self.routes = {}
        self.requests = []
        cert = os.path.join(workdir, "cert.pem")
        key = os.path.join(workdir, "key.pem")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                        "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
                        "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1"],
                       check=True, capture_output=True)
        self.cafile = cert
        server = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                server.requests.append(self.path)
                route = server.routes.get(self.path)
                if route is None:
                    self.send_error(404)
                    return
                kind, value = route
                if kind == "redirect":
                    self.send_response(302)
                    self.send_header("Location", value)
                    self.end_headers()
                    return
                if kind == "truncate":
                    # Promise the whole body, send half, then drop the connection.
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(value)))
                    self.end_headers()
                    self.wfile.write(value[: len(value) // 2])
                    self.wfile.flush()
                    self.connection.shutdown(2)
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(value)))
                self.end_headers()
                self.wfile.write(value)

        class ThreadingServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
            daemon_threads = True

        self.httpd = ThreadingServer(("127.0.0.1", 0), Handler)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        self.httpd.socket = context.wrap_socket(self.httpd.socket, server_side=True)
        self.base = "https://localhost:%d" % self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()


def make_packages():
    packages = {}
    for name in ("alpha", "beta", "gamma_lib"):
        data = os.urandom(200_000 + len(name))
        packages[name] = data
    return packages


def write_manifest(path, server, packages, overrides=None):
    entries = []
    for name, data in packages.items():
        entry = {"name": name, "version": "1.0-1", "file": "%s-1.0-1-x86_64.hpkg" % name,
                 "size": len(data), "sha256": hashlib.sha256(data).hexdigest(),
                 "url": "%s/pkg/%s.hpkg" % (server.base, name)}
        entry.update((overrides or {}).get(name, {}))
        entries.append(entry)
    manifest = {"format": 1, "id": "test", "haiku": {"commit": "0" * 40}, "packages": entries}
    with open(path, "w") as f:
        json.dump(manifest, f)
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def write_selection(path, include, exclude=()):
    with open(path, "w") as f:
        json.dump({"include": list(include), "exclude": list(exclude)}, f)


def run(prefix, manifest, sha, selection, cafile, extra=()):
    result = subprocess.run([sys.executable, "-I", TOOL, "install", "--prefix", prefix,
                             "--manifest", manifest, "--manifest-sha256", sha,
                             "--select", selection, "--cacert", cafile, *extra],
                            capture_output=True, text=True, timeout=120)
    return result.returncode, result.stdout + result.stderr


def package_dir(prefix):
    return os.path.join(prefix, "boot", "system", "packages")


def leftovers(prefix):
    directory = package_dir(prefix)
    if not os.path.isdir(directory):
        return []
    return [f for f in os.listdir(directory) if f.startswith(".partial-")]


def main():
    work = tempfile.mkdtemp(prefix="hcrootfs.")
    try:
        server = Server(work)
        packages = make_packages()
        for name, data in packages.items():
            server.routes["/pkg/%s.hpkg" % name] = ("ok", data)

        manifest = os.path.join(work, "update.json")
        sha = write_manifest(manifest, server, packages)
        selection = os.path.join(work, "select.json")
        write_selection(selection, ["alpha", "beta", "gamma_lib"], ["*_drm"])

        # 1. A good install.
        prefix = os.path.join(work, "good")
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        files = sorted(os.listdir(package_dir(prefix))) if status == 0 else []
        check(status == 0 and len(files) == 3, "a good manifest installs every selected package")
        ok = all(hashlib.sha256(open(os.path.join(package_dir(prefix), "%s-1.0-1-x86_64.hpkg" % n),
                                     "rb").read()).hexdigest() == hashlib.sha256(d).hexdigest()
                 for n, d in packages.items()) if status == 0 else False
        check(ok, "installed files match their sha256")
        check(os.path.isfile(os.path.join(prefix, ".hyclone-release")), ".hyclone-release is written")

        # 2. A second run downloads nothing.
        before = len(server.requests)
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        check(status == 0 and len(server.requests) == before,
              "a second run reuses verified files without downloading")

        # 3. The manifest's own hash must match before anything is fetched.
        before = len(server.requests)
        status, out = run(os.path.join(work, "badsha"), manifest, "1" * 64, selection, server.cafile)
        check(status != 0 and "sha256" in out and len(server.requests) == before,
              "a manifest with the wrong sha256 is refused before any download")

        # 4. One flipped byte.
        corrupt = bytearray(packages["beta"])
        corrupt[1000] ^= 0xFF
        server.routes["/pkg/beta.hpkg"] = ("ok", bytes(corrupt))
        prefix = os.path.join(work, "flip")
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        beta = os.path.join(package_dir(prefix), "beta-1.0-1-x86_64.hpkg")
        check(status != 0 and "sha256 mismatch" in out, "a package with one flipped byte is refused")
        check(not os.path.exists(beta) and not leftovers(prefix),
              "nothing is left behind for the refused package")

        # 5. Too many bytes.
        server.routes["/pkg/beta.hpkg"] = ("ok", packages["beta"] + b"x")
        prefix = os.path.join(work, "big")
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        check(status != 0 and "larger than" in out, "a package larger than listed is refused")

        # 6. An interrupted download, then a retry.
        server.routes["/pkg/beta.hpkg"] = ("truncate", packages["beta"])
        prefix = os.path.join(work, "cut")
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        check(status != 0 and not os.path.exists(os.path.join(package_dir(prefix),
                                                              "beta-1.0-1-x86_64.hpkg"))
              and not leftovers(prefix), "an interrupted download leaves no file")
        server.routes["/pkg/beta.hpkg"] = ("ok", packages["beta"])
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        check(status == 0, "the retry after an interrupted download succeeds")

        # 7. A redirect to plain HTTP.
        server.routes["/pkg/gamma_lib.hpkg"] = ("redirect", "http://localhost:1/gamma.hpkg")
        prefix = os.path.join(work, "redir")
        status, out = run(prefix, manifest, sha, selection, server.cafile)
        check(status != 0 and "non-HTTPS" in out, "a redirect to plain HTTP is refused")
        server.routes["/pkg/gamma_lib.hpkg"] = ("ok", packages["gamma_lib"])

        # 8. A plain-HTTP URL in the manifest.
        manifest_http = os.path.join(work, "update-http.json")
        sha_http = write_manifest(manifest_http, server, packages,
                                  {"alpha": {"url": "http://localhost/alpha.hpkg"}})
        status, out = run(os.path.join(work, "http"), manifest_http, sha_http, selection, server.cafile)
        check(status != 0 and "non-HTTPS" in out, "a plain-HTTP package URL is refused")

        # 9. A certificate the client does not trust.
        status, out = run(os.path.join(work, "untrusted"), manifest, sha, selection,
                          "/etc/ssl/certs/ca-certificates.crt")
        check(status != 0, "a server certificate outside the trusted CAs is refused")

        # 10. Selecting an excluded package.
        excluded = os.path.join(work, "excluded.json")
        write_selection(excluded, ["alpha", "gamma_lib"], ["gamma_*"])
        status, out = run(os.path.join(work, "excl"), manifest, sha, excluded, server.cafile)
        check(status != 0 and "exclusion" in out, "selecting an excluded package is an error")

        # 11. A package dropped from the selection is removed; others are kept.
        prefix = os.path.join(work, "good")
        stranger = os.path.join(package_dir(prefix), "installed_by_hand-1-x86_64.hpkg")
        open(stranger, "wb").write(b"hand")
        smaller = os.path.join(work, "smaller.json")
        write_selection(smaller, ["alpha", "beta"])
        status, out = run(prefix, manifest, sha, smaller, server.cafile)
        files = set(os.listdir(package_dir(prefix)))
        check(status == 0 and "gamma_lib-1.0-1-x86_64.hpkg" not in files,
              "a package dropped from the selection is removed")
        check(os.path.exists(stranger), "a package the tool did not install is left alone")

        # 12. A local package replaces the manifest's.
        local = os.path.join(work, "beta-2.0-1-x86_64.hpkg")
        open(local, "wb").write(b"locally built")
        status, out = run(prefix, manifest, sha, smaller, server.cafile, ["--local", "beta=" + local])
        files = set(os.listdir(package_dir(prefix)))
        release = open(os.path.join(prefix, ".hyclone-release")).read()
        check(status == 0 and "beta-2.0-1-x86_64.hpkg" in files
              and "beta-1.0-1-x86_64.hpkg" not in files and "local beta" in release,
              "--local installs a locally built package instead and records its hash")
    finally:
        shutil.rmtree(work, ignore_errors=True)

    print("%s (%d failed)" % ("ALL PASSED" if failures == 0 else "FAILURES", failures))
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
