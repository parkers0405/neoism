// Launched by compose_job_smoke --sdk-http with two isolated, granted sessions.
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { createNeoismClient } from '../packages/core/dist/index.js';
import { createHttpTransport } from '../packages/http/dist/index.js';

const [baseUrl, owner, other] = process.argv.slice(2);
const { sessions } = createNeoismClient(createHttpTransport({ baseUrl, token: process.env.NEOISM_AGENT_TOKEN }));
const { compose } = sessions;
const missing = operation => assert.rejects(operation, { name: 'NeoismApiError', status: 404 });
async function until(read) {
  const end = Date.now() + 20_000;
  do {
    const value = await read();
    if (value) return value;
    await delay(50);
  } while (Date.now() < end);
  throw new Error('Timed out waiting for compose job transition');
}
const prompt = text => sessions.prompt(owner, { model: { providerId: 'compose-smoke', modelId: 'fixture' }, parts: [{ type: 'text', text }] });
await prompt(`Start a background wait until ${Date.now() + 60_000}`);
const [{ jobId }] = await until(async () => {
  const jobs = await compose.listJobs(owner);
  return jobs.length && jobs;
});
await until(async () => (await compose.pauseStatus(owner, jobId)).active);
await missing(compose.stopJob(other, jobId));
assert.equal(await compose.pause(owner, jobId), undefined);
const suspended = await until(async () => {
  const job = await compose.job(owner, jobId);
  return job.status === 'suspended' && job;
});
const { checkpointId } = suspended;
assert.deepEqual(await compose.listCheckpoints(owner, { details: true }), [{ checkpointId, mode: 'backgroundWait' }]);
await missing(compose.discardCheckpoint(other, checkpointId));
assert.equal(await compose.discardCheckpoint(owner, checkpointId), undefined);
assert.deepEqual(await compose.listCheckpoints(owner), []);
await prompt('SDK retained result budget');
const large = await until(async () => {
  const item = (await compose.listJobs(owner)).find(x => x.jobId !== jobId && x.finishedAt);
  return item && compose.job(owner, item.jobId);
});
assert.equal(large.status, 'completed', JSON.stringify(large).slice(0, 500));
assert.equal(large.resultOmitted, true);
assert.equal(large.result, null);
await missing(compose.pause(owner, large.jobId));
console.log('PASS SDK HTTP: owner controls, checkpoint details/discard, omitted terminal result, late pause');