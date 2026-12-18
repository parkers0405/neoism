"""Local scripted tool round trip, not an LLM quality benchmark."""
import json
import errno
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from contextlib import contextmanager


@contextmanager
def workspace():
    tmp = tempfile.TemporaryDirectory()
    try:
        yield tmp.name
    finally:
        # Hermes can still be flushing its home after the CLI exits.
        for attempt in range(6):
            try:
                tmp.cleanup()
                break
            except OSError as exc:
                if exc.errno != errno.ENOTEMPTY or attempt == 5:
                    raise
                time.sleep(0.5)

NEO = os.getenv('NEOISM_BIN', '/Applications/Neoism.app/Contents/MacOS/neoism-agent')
PROMPT = 'Read sales.csv and return only the invoice ID for Acme.'
ID = 'INV-79824'


class Replay(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        raw = self.rfile.read(int(self.headers['Content-Length']))
        req = json.loads(raw)
        if 'model' not in req:
            self.send_error(404)
            return
        tools = {t['function']['name']: t['function'] for t in req.get('tools', [])}
        read = next((k for k in ('read_file', 'read') if k in tools), None)
        if not tools and b'interactive coding agent' in raw:
            read = 'read'
        msg = {'role': 'assistant', 'content': 'unavailable'}
        reason = 'stop'
        if read and PROMPT.encode() in raw:
            found = any(m.get('role') == 'tool' and ID in str(m) for m in req['messages'])
            self.server.events.append((time.perf_counter(), len(raw), len(tools), found))
            if found:
                msg['content'] = ID
            elif len(self.server.events) == 1:
                key = 'filePath' if read == 'read' else 'path'
                args = json.dumps({key: str(self.server.csv)})
                call = dict(id='call_sales', type='function', function=dict(name=read, arguments=args))
                if req.get('stream'):
                    call['index'] = 0
                msg.update(content=None, tool_calls=[call])
                reason = 'tool_calls'
        meta = dict(id='chatcmpl-sales', model=req['model'], created=int(time.time()))
        if req.get('stream'):
            mime = 'text/event-stream'
            body = ''
            for delta, finish in [(msg, None), ({}, reason)]:
                chunk = dict(meta, object='chat.completion.chunk', choices=[dict(index=0, delta=delta, finish_reason=finish)])
                body += 'data: ' + json.dumps(chunk) + '\n\n'
            body += 'data: [DONE]\n\n'
        else:
            mime = 'application/json'
            body = json.dumps(dict(meta, object='chat.completion', choices=[dict(index=0, message=msg, finish_reason=reason)]))
        self.send_response(200)
        self.send_header('Content-Type', mime)
        self.end_headers()
        self.wfile.write(body.encode())


def trial(name, root, server, prompt=PROMPT):
    work = root / 'work'
    work.mkdir()
    server.csv = work / 'sales.csv'
    server.csv.write_text(f'customer,invoice\nAcme,{ID}\n')
    server.events = []
    base = f'http://127.0.0.1:{server.server_port}/v1'
    env = dict(PATH=os.environ['PATH'], HOME=str(root), HERMES_HOME=str(root/'hermes'),
               NEOISM_AGENT_CONFIG_DIR=str(root/'config'), NEOISM_AGENT_STATE_DIR=str(root/'state'),
               NEOISM_AGENT_DISABLE_MODELS_FETCH='true', OPENAI_API_KEY='local-only')
    config = root/'config'/'agent'/'agent.json'
    config.parent.mkdir(parents=True)
    provider = dict(npm='@ai-sdk/openai-compatible', options=dict(baseURL=base, apiKey='local-only'),
                    models={'replay': dict(name='replay', limit=dict(context=128000, output=4096))})
    config.write_text(json.dumps(dict(provider=dict(localbench=provider))))
    catalog = root/'models.json'
    provider.update(id='localbench', api=base, name='localbench', env=['OPENAI_API_KEY'])
    provider['models']['replay'].update(id='replay', tool_call=True, toolCall=True)
    catalog.write_text(json.dumps(dict(localbench=provider)))
    env.update(NEOISM_AGENT_MODELS_PATH=str(catalog), RUST_LOG='error', XDG_CONFIG_HOME=str(root/'config'))
    daemon = None
    start = time.perf_counter()
    try:
        if name == 'Neoism':
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', 0))
                port = sock.getsockname()[1]
            daemon = subprocess.Popen([NEO, 'serve', '--port', str(port)], cwd=work, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            while time.perf_counter() - start < 5:
                with socket.socket() as sock:
                    if sock.connect_ex(('127.0.0.1', port)) == 0:
                        break
                time.sleep(.005)
            cmd = [NEO, 'run', '--server', f'http://127.0.0.1:{port}', '--dir', str(work), '--provider', 'localbench', '--model', 'replay']
        else:
            cmd = ['hermes', 'chat', '-Q', '--provider', 'custom', '--base-url', base, '--api-key', 'local-only', '-m', 'replay', '-q']
        result = subprocess.run(cmd+[prompt], cwd=work, env=env, timeout=90, capture_output=True, text=True)
        end = time.perf_counter()
        if prompt != PROMPT:
            result.check_returncode()
            text = result.stdout.strip()
            if name == 'Neoism':
                parts = json.loads(text)['message']['parts']
                text = ''.join(p['text'] for p in parts if p['type'] == 'text')
            return text, round(end-start, 2)
        events = server.events
        if result.returncode or ID not in result.stdout or [e[3] for e in events] != [False, True]:
            raise RuntimeError((events, result.stdout[-400:], result.stderr[-400:]))
        first, second = events
        print(name, *(round(1000*t, 2) for t in (first[0]-start, second[0]-first[0], end-start)), first[1], second[1], first[2], flush=True)
    finally:
        if daemon:
            daemon.terminate()
            daemon.wait(timeout=5)


if __name__ == '__main__':
    print('agent first_ms read_loop_ms total_ms first_bytes second_bytes tools')
    for i in range(int(sys.argv[1]) if len(sys.argv)>1 else 1):
        for name in ('Neoism', 'Hermes')[::(-1)**i]:
            with workspace() as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Replay) as server:
                threading.Thread(target=server.serve_forever, daemon=True).start()
                try:
                    trial(name, Path(tmp).resolve(), server)
                finally:
                    server.shutdown()