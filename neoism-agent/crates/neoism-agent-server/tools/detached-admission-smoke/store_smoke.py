"""Exercise the server's actual SQL constants on a disposable file-backed SQLite DB."""
import concurrent.futures
import json
from pathlib import Path
import re
import secrets
import sqlite3
import tempfile
import threading


SRC = Path(__file__).resolve().parents[2] / 'src'


def const(file, name):
    return re.search(rf'const {name}: &str =\s*"([^"]+)";', (SRC / file).read_text()).group(1)


def run(path, snapshot=b'opaque in SQL-only smoke', fixture_scope=None, observe=None):
    def sql(name):
        return const('state/reviewed_intents.rs', name)

    stamp = const('tool_composition_checkpoint.rs', 'SESSION_STAMP')
    fresh = const('state/run_recovery.rs', 'FRESH_INTERACTIVE_CLAIM')
    fence = f' AND ({stamp})=? AND EXISTS ({fresh})'
    match = ' AND ' + sql('MATCH')
    claim = sql('CLAIM') + match + fence
    lookup = sql('LOOKUP') + match + fence
    subtask = const('session_actions.rs', 'SUBTASK_COMPLETION_SYSTEM_MARKER')
    background = const('background_job.rs', 'BACKGROUND_TASK_COMPLETION_SYSTEM_MARKER')
    db = sqlite3.connect(path, isolation_level=None)
    db.executescript('''
        CREATE TABLE sessions(id TEXT PRIMARY KEY, info_json TEXT, tenant_id TEXT);
        CREATE TABLE hosted_chat_sessions(session_id TEXT, workspace_id TEXT);
        CREATE TABLE hosted_chat_revocations(session_id TEXT, workspace_id TEXT);
        CREATE TABLE hosted_chat_directories(workspace_id TEXT, directory TEXT);
        CREATE TABLE session_run_claims(session_id TEXT PRIMARY KEY, run_id TEXT, attempts INTEGER, request_json TEXT);
        CREATE TABLE session_runs(id TEXT PRIMARY KEY, session_id TEXT, status TEXT);
        INSERT INTO sessions VALUES ('s','{}','local');
        INSERT INTO session_runs VALUES ('origin','s','running'), ('fresh','s','running');
        INSERT INTO session_run_claims VALUES ('s','origin',0,'{"messageId":"interactive"}');
    ''')
    db.execute(sql('CREATE'))
    for table in ['CREATE_TABLE', 'CREATE_DETACHED_TABLE', 'CREATE_WAIT_CHECKPOINT_TABLE', 'CREATE_SESSION_CHECKPOINT_TABLE']:
        db.execute(const('tool_composition_checkpoint.rs', table))
    db.execute("INSERT INTO composition_detached_checkpoints VALUES ('s','legacy','/dir',x'1234')")
    stamp_value = db.execute(stamp, ('s',)).fetchone()[0]

    def guard(active):
        return ['s', stamp_value, 's', active, 'msg_workflow_', subtask, background]

    owner = ['s', 'checkpoint', '/dir']
    scope = {'owner': 's', 'rules': ['local_interactive', 'no_auth_remote', 'exact MCP allow'],
             'endpoint': 'https://reviewed.example/mcp', 'binding': ['fixture', 'rev1', 'tool', 'definition', 'authority']}
    scope = fixture_scope or scope
    exact = json.dumps(scope)
    save = sql('SAVE') + ' ' + const('tool_composition_checkpoint.rs', 'HAS_ROOM') + fence
    def save_params(row):
        return row + [exact, 'origin', snapshot] + ['s'] * 5 + guard('origin')
    assert db.execute(save, save_params(owner)).rowcount == 1
    for i in range(3):
        assert db.execute(save, save_params(['s', str(i), '/dir'])).rowcount == int(i < 2)

    def attempt(active='fresh', row=owner, metadata=exact, blob=snapshot):
        return db.execute(claim, [secrets.token_bytes(32), blob] + row + [metadata, active] + guard(active)).rowcount

    assert not attempt(active='origin')
    db.execute("UPDATE session_run_claims SET run_id='fresh'")
    for row in [['other', *owner[1:]], ['s', 'legacy', '/dir'], ['s', 'checkpoint', '/other']]:
        assert not attempt(row=row)
    for field in scope:
        assert not attempt(metadata=json.dumps(dict(scope, **{field: 'changed'})))
    assert not attempt(blob=b'different snapshot')
    db.execute("UPDATE sessions SET info_json='changed'")
    assert not attempt()
    db.execute("UPDATE sessions SET info_json='{}'")
    db.execute("INSERT INTO hosted_chat_sessions VALUES ('s','workspace')")
    assert not attempt()
    db.execute('DELETE FROM hosted_chat_sessions')

    for request in [{}, {'messageId': ''}, {'messageId': 12}, {'messageId': []}, {'messageId': {}},
                    {'messageId': 'msg_workflow_run'}, *[{'messageId': 'm', 'system': v} for v in
                    [12, [], {}, subtask + '\nextra', background + '\nextra']]]:
        db.execute('UPDATE session_run_claims SET request_json=?', (json.dumps(request),))
        assert not attempt(), request
    db.execute("UPDATE session_run_claims SET request_json='{\"messageId\":\"msgXworkflowYinteractive\"}', attempts=1")
    assert not attempt()
    db.execute('UPDATE session_run_claims SET attempts=0')
    db.execute("UPDATE session_runs SET status='suspended' WHERE id='fresh'")
    assert not attempt()
    db.execute("UPDATE session_runs SET status='running' WHERE id='fresh'")

    # Two separate connections that both saw the pending snapshot. Only one
    # may attach its key, even if neither receives any external provider reply.
    barrier = threading.Barrier(2)
    params = owner + [exact, 'fresh']
    assert db.execute(lookup, params + guard('fresh')).fetchone() == (None, snapshot)

    def race(_):
        conn = sqlite3.connect(path, isolation_level=None)
        try:
            assert conn.execute(sql('PENDING') + match + fence, params + guard('fresh')).fetchone() == (snapshot,)
            barrier.wait(timeout=5)
            key = secrets.token_bytes(32)
            return key, conn.execute(claim, [key, snapshot] + params + guard('fresh')).rowcount
        finally:
            conn.close()

    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        results = list(pool.map(race, range(2)))
    assert sorted(count for _, count in results) == [0, 1]
    winner = next(key for key, count in results if count)
    db.close()
    db = sqlite3.connect(path, isolation_level=None)
    assert not attempt()
    recovered = db.execute(lookup, params + guard('fresh')).fetchone()
    assert recovered == (winner, snapshot)
    if observe:
        observe(*recovered)
    assert db.execute(lookup, owner + ['changed', 'fresh'] + guard('fresh')).fetchone() is None
    db.execute('UPDATE session_run_claims SET attempts=1')
    assert db.execute(lookup, params + guard('fresh')).fetchone() is None
    assert db.execute('SELECT snapshot FROM composition_detached_checkpoints').fetchall() == [(b'\x12\x34',)]
    db.close()


if __name__ == '__main__' and __debug__:
    with tempfile.TemporaryDirectory() as directory:
        run(Path(directory) / 'server.sqlite')
    print('store SQL passed: mismatches preserve snapshot, fresh prompt fence, single winning identity, reopen + lookup, legacy isolation')