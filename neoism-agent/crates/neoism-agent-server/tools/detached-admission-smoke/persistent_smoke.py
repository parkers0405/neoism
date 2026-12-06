"""Loopback-only, single-handler cooperative provider and process-restart smoke."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, HTTPServer
from contextlib import contextmanager


V2 = 'io.neoism.detached-admission.v2'
EXT = 'io.neoism.fixture-intent.v1/'
VERSION = '2025-06-18'
RAW = '{"name":"metadata","inputSchema":{"type":"object","additionalProperties":false}}'
PIN = {'providerId': 'fixture-only', 'revision': '1'}


def handle(db, binding, method, params, reply_on_submit=False):
    # Current binding is provisioned on process start, never from a request.
    # One SQLite row is the entire fixture effect (not an external side effect).
    if method == EXT + 'describe' and params == {}:
        return PIN
    if params.get('binding') != binding:
        raise ValueError
    scope = json.dumps(binding, sort_keys=True)
    submit = method == EXT + 'submit'
    by_handle = method == V2 + '/reattach'
    field = 'handle' if by_handle else 'key'
    if set(params) != ({'binding', field, 'arguments'} if submit else {'binding', field}):
        raise ValueError
    token = params[field]
    if not isinstance(token, list) or len(token) != 32 or not all(type(n) is int and 0 <= n < 256 for n in token):
        raise ValueError
    if submit and params['arguments'] == {}:
        with db:
            db.execute('INSERT INTO ops VALUES (?, ?, ?, ?)', (
                bytes(token), scope, secrets.token_bytes(32), '{"content":[]}'))
        if not reply_on_submit:
            os._exit(23)  # FULL synchronous commit; process dies before writing any HTTP response.
        method = EXT + 'lookup'  # Reply from the committed record; no new effect.
    if not by_handle and method != EXT + 'lookup':
        raise ValueError
    column = 'receipt' if by_handle else 'identity'
    row = db.execute(f'SELECT receipt, result FROM ops WHERE {column}=? AND scope=?',
                     (bytes(token), scope)).fetchone()
    if row is None:
        raise ValueError
    operation = {'handle': list(row[0]), 'result': json.loads(row[1])}
    return operation if by_handle else {'key': token, 'operation': operation}


def serve(directory, port, policy, tls=False):
    db = sqlite3.connect(directory / 'provider.sqlite')
    db.execute('PRAGMA synchronous=FULL')
    db.execute('CREATE TABLE IF NOT EXISTS ops(identity BLOB PRIMARY KEY, scope TEXT NOT NULL, '
               'receipt BLOB UNIQUE NOT NULL, result TEXT NOT NULL)')
    binding = {'provider': PIN, 'rawToolName': 'metadata',
               'definitionSha256': list(hashlib.sha256(RAW.encode()).digest()),
               'authoritySha256': [0 if policy == 'revoked' else 165] * 32}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get('content-length', 0))
            if self.path != '/mcp' or not 0 < length <= 4096:
                return self.send_error(400)
            request = json.loads(self.rfile.read(length))
            method = request['method']
            with (directory / 'methods').open('a') as audit:
                print(method, file=audit)
            if method == 'initialize':
                self.server.session = secrets.token_hex(16)
                result = {'protocolVersion': VERSION, 'capabilities': {'experimental': {V2: PIN}}}
            elif (self.headers.get('mcp-session-id') != self.server.session
                  or self.headers.get('mcp-protocol-version') != VERSION):
                return self.send_error(403)
            elif method == 'notifications/initialized':
                self.send_response(202)
                self.send_header('Content-Length', '0')
                self.end_headers()
                return
            elif method == 'tools/list':
                result = {'tools': [json.loads(RAW)]}
            elif policy == 'v2-only' and method.startswith(EXT):
                return self.send_error(405)
            else:
                try:
                    # HTTPS integration fixture policy comes from its owner's
                    # private directory, never from caller arguments/headers.
                    current = json.loads((directory / 'review.json').read_text()) if tls else binding
                    result = handle(db, current, method, request['params'], tls and (directory / 'reply-on-submit').exists())
                except (ValueError, sqlite3.IntegrityError):
                    return self.send_error(409)
            body = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}, separators=(',', ':')).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.send_header('mcp-session-id', self.server.session)
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(('127.0.0.1', port), Handler) as server:
        if tls:
            import ssl
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(directory / 'leaf.pem', directory / 'leaf.key')
            server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.session = secrets.token_hex(16)
        print(server.server_port, flush=True)
        server.serve_forever()


@contextmanager
def provider(directory, port=0, policy='allowed'):
    proc = subprocess.Popen([sys.executable, __file__, '--serve', directory, str(port), policy],
                            stdout=subprocess.PIPE, text=True)
    try:
        yield proc, int(proc.stdout.readline())
    finally:
        proc.kill()
        proc.wait()
        proc.stdout.close()


def smoke(binary, directory):
    intent = directory / 'intent'

    def client(mode, path=intent, succeeds=False):
        run = subprocess.run([binary, '--persistent-fixture', mode, str(port), path],
                             capture_output=True, timeout=15)
        assert (run.returncode == 0) == succeeds, (mode, run.stderr)

    with provider(directory, policy='v2-only') as (_, port):
        client('submit')
        assert not intent.exists()
    with provider(directory, port) as (proc, port):
        client('submit')
        assert proc.wait(timeout=5) == 23
    with provider(directory, port):
        client('submit')  # Can't replace a pending intent, even after restart.
        client('lookup', succeeds=True)
        unknown = json.loads(intent.read_text())
        unknown['key'][0] ^= 1
        miss = directory / 'missing'
        miss.write_text(json.dumps(unknown))
        client('lookup', miss)
    with provider(directory, port, 'revoked'):
        client('lookup')
    methods = (directory / 'methods').read_text().splitlines()
    assert [m for m in methods if m not in ('initialize', 'notifications/initialized', 'tools/list', EXT + 'describe')] == [
        EXT + 'submit', EXT + 'lookup', V2 + '/reattach', EXT + 'lookup', EXT + 'lookup']
    with sqlite3.connect(directory / 'provider.sqlite') as db:
        assert db.execute('SELECT identity FROM ops').fetchall() == [(bytes(json.loads(intent.read_text())['key']),)]
    print('persistent fixture passed: lost reply, provider restart, lookup + v2 reattach, miss and revocation; one effect')


if __name__ == '__main__':
    if sys.argv[1:2] in (['--serve'], ['--serve-tls']):
        serve(Path(sys.argv[2]), int(sys.argv[3]), sys.argv[4], tls=sys.argv[1] == '--serve-tls')
    elif len(sys.argv) == 2 and __debug__:
        with tempfile.TemporaryDirectory() as private:
            smoke(sys.argv[1], Path(private))
    else:
        sys.exit('usage: python3 persistent_smoke.py PATH_TO_SMOKE_BINARY')