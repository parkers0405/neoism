"""Real suspension + production SQL + shared Rust lookup, with fixture-only orchestration."""
import hashlib
import http.client
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from persistent_smoke import EXT, PIN, RAW, VERSION, provider
from store_smoke import run


def smoke(binary, generator, directory):
    snapshot = directory / 'snapshot'
    subprocess.run([generator, 'create', snapshot], check=True)
    with provider(directory) as (proc, port):
        endpoint = f'http://127.0.0.1:{port}/mcp'
        binding = {'provider': PIN, 'rawToolName': 'metadata', 'definitionSha256': list(hashlib.sha256(RAW.encode()).digest()),
                   'authoritySha256': [165] * 32}
        # Test policy provisioned independently on both sides; not a live agent's grants.
        scope = {'binding': binding, 'endpoint': endpoint, 'owner': 's', 'mode': 'fixture-only'}

        def observe(key, saved):
            assert not (directory / 'methods').exists()  # No provider request during save/SQL race.
            snapshot.write_bytes(saved)
            subprocess.run([generator, 'validate', snapshot], check=True)
            intent = directory / 'lookup-input'
            intent.write_text(json.dumps({'endpoint': endpoint, 'binding': binding, 'key': list(key)}))

            def lookup(success):
                result = subprocess.run([binary, '--persistent-fixture', 'observe', str(port), intent],
                                        timeout=10, capture_output=True)
                assert (result.returncode == 0) == success, result.stderr

            # The fixture owner models the independent FIRST submission, not a
            # recovery decision. The agent's Rust recovery has no submit method.
            conn = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
            headers = {'Content-Type': 'application/json'}
            def post(method, params):
                conn.request('POST', '/mcp', json.dumps({'jsonrpc':'2.0','id':1,'method':method,'params':params}), headers)
                return conn.getresponse()
            init = post('initialize', {})
            headers.update({'mcp-session-id': init.getheader('mcp-session-id'), 'mcp-protocol-version': VERSION})
            init.read()
            try:
                post(EXT + 'submit', {'key':list(key),'binding':binding,'arguments':{}})
            except http.client.RemoteDisconnected:
                pass
            else:
                raise AssertionError('expected lost response')
            finally:
                conn.close()
            assert proc.wait(timeout=5) == 23
            with provider(directory, port):
                lookup(True)
            with provider(directory, port, 'revoked'):
                lookup(False)
            methods = (directory / 'methods').read_text().splitlines()
            assert [m for m in methods if m not in ('initialize', 'notifications/initialized', 'tools/list', EXT+'describe')] == [
                EXT+'submit', EXT+'lookup', EXT+'lookup']

        run(directory / 'server.sqlite', snapshot.read_bytes(), scope, observe)


if __name__ == '__main__' and __debug__:
    with tempfile.TemporaryDirectory() as private:
        smoke(sys.argv[1], sys.argv[2], Path(private))
    print('combined smoke passed: validated suspension persisted before contact; SQL identity lookup after lost reply and provider restart')