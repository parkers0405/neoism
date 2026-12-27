"""Select an upstream stable tag run, never a fork, PR, manual run or branch build."""
import json
import os
import re
import subprocess


def previous(repo, commit, api):
    tag = api('releases/latest')['tag_name']
    if not re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag):
        return None
    sha = api(f'commits/tags/{tag}')['sha']
    if api(f'compare/{sha}...{commit}?per_page=1')['status'] != 'ahead':
        return None
    runs = api(f'actions/workflows/release-neoism.yml/runs?event=push&status=success&head_sha={sha}')
    for run in runs['workflow_runs']:
        if (run['head_repository']['full_name'] == repo and run['head_sha'] == sha
                and run['head_branch'] == tag and run['event'] == 'push'
                and run['conclusion'] == 'success' and run['path'] == '.github/workflows/release-neoism.yml'):
            return int(run['id'])
    return None


if __name__ == '__main__':
    repo = os.environ['GITHUB_REPOSITORY']
    commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
    run = previous(repo, commit, lambda path: json.loads(subprocess.check_output(['gh', 'api', f'repos/{repo}/{path}'])))
    if run:
        with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
            print(f'run={run}', file=output)