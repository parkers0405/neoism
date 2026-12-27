import {test} from "node:test";
import assert from "node:assert/strict";
import {resolve} from "node:path";
import {spawnSync} from "node:child_process";

test("runner provisioning skips developer machines and self-hosted runners", () => {
  for (const overrides of [
    {GITHUB_ACTIONS:"false", RUNNER_ENVIRONMENT:"github-hosted", RUNNER_OS:"Linux"},
    {GITHUB_ACTIONS:"true", RUNNER_ENVIRONMENT:"self-hosted", RUNNER_OS:"Linux"},
    {GITHUB_ACTIONS:"true", RUNNER_ENVIRONMENT:"github-hosted", RUNNER_OS:"Windows"},
  ]) {
    const env = {...process.env, ...overrides};
    delete env.RUNNER_TEMP;
    const result = spawnSync("bash", [resolve("scripts/prepare-runner.sh")], {env, encoding:"utf8"});
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /only to GitHub-hosted Linux VMs/);
  }
});
