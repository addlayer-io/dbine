// Tests for the AWS SSM and Kubernetes settings of a connection. Run: `node
// --test src/composables/networkForward.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { K8S_EMPTY, SSM_EMPTY, SSM_LOCAL_DOC, SSM_REMOTE_DOC, exclusive, isLoopback, networkWay, readK8s, readSsm, serverHost, ssmDocument, writeK8s, writeSsm } from './networkForward.ts';

test('the document follows the connection host, as the backend chooses it', () => {
  for (const h of ['', ' ', 'localhost', '127.0.0.1', '127.0.0.1:5432', 'localhost,1433', '::1', '[::1]:5432', 'postgres://u@localhost:5432/db']) {
    assert.equal(isLoopback(h), true, h);
    assert.equal(ssmDocument(h), SSM_LOCAL_DOC, h);
  }
  for (const h of ['db.internal', 'mydb.abc.us-east-1.rds.amazonaws.com:3306', 'sql.corp,1433', 'https://ch.internal:8443', '10.0.0.5']) {
    assert.equal(isLoopback(h), false, h);
    assert.equal(ssmDocument(h), SSM_REMOTE_DOC, h);
  }
  assert.equal(serverHost('https://user@ch.internal:8443/path'), 'ch.internal');
  assert.equal(serverHost('sql.corp,1433'), 'sql.corp');
});

test('settings round-trip through the options and nothing is left when off', () => {
  const o = {};
  writeSsm({ enabled: true, target: ' i-0abc ', profile: 'prod', region: '' }, o);
  assert.deepEqual(o, { 'ssm.enabled': 'true', 'ssm.target': 'i-0abc', 'ssm.profile': 'prod' });
  assert.deepEqual(readSsm(o), { enabled: true, target: 'i-0abc', profile: 'prod', region: '' });

  const k = {};
  writeK8s({ ...K8S_EMPTY, enabled: true, context: 'dev', kind: 'pod', name: 'pg-0', port: '5432' }, k);
  assert.deepEqual(k, { 'k8s.enabled': 'true', 'k8s.kind': 'pod', 'k8s.context': 'dev', 'k8s.name': 'pg-0', 'k8s.port': '5432' });
  assert.deepEqual(readK8s(k), { enabled: true, context: 'dev', namespace: '', kind: 'pod', name: 'pg-0', port: '5432' });

  const off = {};
  writeSsm({ ...SSM_EMPTY, target: 'i-1' }, off);
  writeK8s({ ...K8S_EMPTY, name: 'pg' }, off);
  assert.deepEqual(off, {});
  // An unknown kind (a newer version's) reads as a service.
  assert.equal(readK8s({ 'k8s.kind': 'statefulset' }).kind, 'service');
});

test('one way at a time, and the explorer chip says which', () => {
  const ways = { ssh: { enabled: true }, ssm: { enabled: true }, k8s: { enabled: false } };
  exclusive('ssm', ways);
  assert.deepEqual(ways, { ssh: { enabled: false }, ssm: { enabled: true }, k8s: { enabled: false } });
  assert.equal(networkWay({ 'ssh.enabled': 'true' }), 'ssh');
  assert.equal(networkWay({ 'ssm.enabled': 'true' }), 'ssm');
  assert.equal(networkWay({ 'k8s.enabled': 'true' }), 'k8s');
  assert.equal(networkWay({ 'k8s.enabled': 'false' }), null);
  assert.equal(networkWay(undefined), null);
});
