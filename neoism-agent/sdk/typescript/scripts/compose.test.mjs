import assert from "node:assert/strict";
import { createNeoismClient } from "../packages/core/dist/index.js";
import { createHttpTransport } from "../packages/http/dist/index.js";

const checkpointId = "a".repeat(32);
const checkpoint = { checkpointId, mode: "backgroundSession" };
const jobSummary = { jobId: "job/1", status: "suspended", startedAt: 1, finishedAt: 2 };
const job = { ...jobSummary, checkpointId, result: null, error: null, resultOmitted: true };
const pauseStatus = { active: true, requested: false, pendingTools: [{ id: "tool-1", path: "test.tool" }] };
const sessionPath = "/v2/sessions/session%2F1";
const calls = [
  ["GET", "/compose-checkpoints", [checkpointId]],
  ["GET", "/compose-checkpoints?details=false", [checkpointId]],
  ["GET", "/compose-checkpoints?details=true", [checkpoint]],
  ["DELETE", `/compose-checkpoints/${checkpointId}`, undefined],
  ["GET", "/compose-jobs", [jobSummary]],
  ["GET", "/compose-jobs/job%2F1", job],
  ["DELETE", "/compose-jobs/job%2F1", job],
  ["GET", "/compose/run%2F1/pause", pauseStatus],
  ["POST", "/compose/run%2F1/pause", undefined],
];
let index = 0;
const { compose } = createNeoismClient(createHttpTransport({
  baseUrl: "https://agent.test",
  fetch: async (url, options) => {
    const [method, suffix, result] = calls[index++];
    assert.equal(String(url), `https://agent.test${sessionPath}${suffix}`);
    assert.equal(options.method, method);
    assert.equal(options.body, undefined);
    return result === undefined ? new Response(null, { status: 204 }) : Response.json(result);
  },
})).sessions;

assert.deepEqual(await compose.listCheckpoints("session/1"), [checkpointId]);
assert.deepEqual(await compose.listCheckpoints("session/1", { details: false }), [checkpointId]);
assert.deepEqual(await compose.listCheckpoints("session/1", { details: true }), [checkpoint]);
assert.equal(await compose.discardCheckpoint("session/1", checkpointId), undefined);
assert.deepEqual(await compose.listJobs("session/1"), [jobSummary]);
assert.deepEqual(await compose.job("session/1", "job/1"), job);
assert.deepEqual(await compose.stopJob("session/1", "job/1"), job);
assert.deepEqual(await compose.pauseStatus("session/1", "run/1"), pauseStatus);
assert.equal(await compose.pause("session/1", "run/1"), undefined);
assert.equal(index, calls.length);