# Info: (20261231 - Luphia) FR-OPS-48 Loopback HTTPS, disposable local CA, no live endpoint.
import contextlib
import http.server
import json
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

import select_gateway as gw


class Endpoint(http.server.BaseHTTPRequestHandler):
    def answer(self, data, status=200):
        body = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path != "/ready":
            return self.send_error(404)
        if not self.server.available:
            return self.answer({"status": "syncing"}, 503)
        self.answer(dict(role=self.server.role, height=11, ready=True, live=True, time=time.time(),
                         chainId=99432002, genesis="0x"+"1"*64, blockHash=self.server.digest,
                         stateRoot="0x"+"3"*64))

    def do_POST(self):
        query = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/rpc" or query.get("method") != "eth_getBlockByNumber":
            return self.send_error(403)
        self.answer(dict(result=dict(number="0xb", hash=self.server.digest, stateRoot="0x"+"3"*64)))

    def log_message(self, *args):
        pass


@contextlib.contextmanager
def endpoint(tls, role, name):
    with http.server.HTTPServer(("127.0.0.1", 0), Endpoint) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        server.available = True
        server.role = role
        server.digest = "0x"+"2"*64
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            yield server, f"https://{name}:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


class Failover(unittest.TestCase):
    def test_real_tls_handover_and_divergence(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            cert, key = path/"cert.pem", path/"key.pem"
            config = path/"cert.cnf"
            config.write_text("""[req]
distinguished_name = dn
prompt = no
x509_extensions = ext
[dn]
CN = localhost
[ext]
subjectAltName = DNS:localhost,IP:127.0.0.1
basicConstraints = critical,CA:TRUE
keyUsage = critical,digitalSignature,keyEncipherment,keyCertSign
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
""")
            subprocess.run(["openssl", "req", "-newkey", "rsa:2048", "-x509", "-days", "1",
                            "-nodes", "-config", config, "-keyout", key, "-out", cert],
                           capture_output=True, check=True)
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.load_cert_chain(cert, key)
            trusted = ssl.create_default_context(cafile=str(cert))
            with endpoint(tls, "gw-a", "localhost") as (a, first), endpoint(tls, "gw-b", "127.0.0.1") as (b, second), patch.object(ssl, "_create_default_https_context", return_value=trusted):
                def poll():
                    return next(gw.watch([first, second], dict(chainId=99432002, genesisHash="0x"+"1"*64), 1, path/"head"))
                self.assertEqual(poll(), first)
                a.available = False
                self.assertEqual(poll(), second)
                a.available = True
                self.assertEqual(poll(), second)
                b.available = False
                self.assertEqual(poll(), first)
                b.available = True
                b.digest = "0x"+"4"*64
                self.assertIsNone(poll())


if __name__ == "__main__":
    unittest.main()
