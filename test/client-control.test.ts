import { expect, test } from 'bun:test';
import { ClientControl } from '../src/clients/control';

test('client controls require an explicit live target and worker credential, hide credentials from discovery', () => {
  let now = 1000; const broker = new ClientControl(() => now);
  const worker = broker.enroll('app', 'main');
  expect(JSON.stringify(broker.targets())).not.toContain(worker.worker_token);
  expect(() => broker.request('missing', {type:'theme.set',value:'dark'})).toThrow();
  const request = broker.request(worker.client_id, {type:'theme.set',value:'dark'});
  expect(request.status).toBe('pending');
  expect(() => broker.request(worker.client_id, {type:'theme.set',value:'light'})).toThrow();
  expect(() => broker.claim(worker.client_id,'wrong')).toThrow();
  expect(broker.claim(worker.client_id,worker.worker_token)?.request_id).toBe(request.request_id);
  expect(broker.complete(request.request_id,worker.worker_token,{theme:'dark'}).status).toBe('complete');
  expect(() => broker.complete(request.request_id,worker.worker_token,{})).toThrow();
  now += 61000;
  expect(broker.targets()).toEqual([]);
});
test('requests time out honestly and cannot be acknowledged by another client', () => {
  let now = 0; const broker = new ClientControl(() => now);
  const a = broker.enroll('app','main'), b = broker.enroll('desktop','main');
  const request = broker.request(a.client_id,{type:'theme.get'});
  broker.claim(a.client_id,a.worker_token);
  expect(() => broker.complete(request.request_id,b.worker_token,{})).toThrow();
  now = 31000;
  expect(broker.result(request.request_id).status).toBe('failed');
  expect(broker.result(request.request_id).error).toBe('client_timeout');
  expect(() => broker.complete(request.request_id,a.worker_token,{})).toThrow();
});

test('tray navigation must target the main page so its unsaved-form guard and acknowledgment apply', () => {
  const broker = new ClientControl();
  for (const kind of ['app','desktop'] as const) {
    const tray = broker.enroll(kind,'tray');
    expect(() => broker.request(tray.client_id,{type:'navigate',route:'/settings'})).toThrow('main');
  }
});
test('canvas visits cannot fill the table: report workers have a cap of their own and the oldest gives way', () => {
  let now = 0; const broker = new ClientControl(() => now);
  const project = 'cnv_aaaaaaaaaa', first = broker.enroll('app', 'main', [`canvas.report:${project}`]);
  for (let i = 0; i < 200; i++) { now += 10; broker.enroll('app', 'main', [`canvas.report:${project}`]); }
  expect(broker.reportPages(project).length).toBeLessThanOrEqual(32);
  expect(() => broker.claim(first.client_id, first.worker_token)).toThrow();
  const ordinary = Array.from({ length: 64 }, () => broker.enroll('app', 'main'));
  expect(broker.targets()).toHaveLength(64);
  expect(() => broker.enroll('app', 'main')).toThrow();
  const last = broker.enroll('app', 'main', [`canvas.report:${project}`]);
  expect(broker.claim(last.client_id, last.worker_token)).toBeNull();
  expect(broker.claim(ordinary[0]!.client_id, ordinary[0]!.worker_token)).toBeNull();
});
test('a page last heard in the same millisecond a request began is silent too (the closed-tab report test flaked on this)', () => {
  let now = 5000; const broker = new ClientControl(() => now);
  const project = 'cnv_aaaaaaaaaa';
  broker.enroll('app', 'main', [`canvas.report:${project}`]);
  broker.dropSilent(project, now);
  expect(broker.reportPages(project)).toEqual([]);
  now += 1; broker.enroll('app', 'main', [`canvas.report:${project}`]);
  broker.dropSilent(project, now - 1);
  expect(broker.reportPages(project)).toHaveLength(1);
});
