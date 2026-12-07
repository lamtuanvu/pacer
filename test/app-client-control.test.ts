import { expect, test } from 'bun:test';
import { applyClientAction } from '../app/src/data/control';

test('page action applies appearance on this device and rejects unsupported native commands', async () => {
  let value = 'light'; const routes: string[] = [];
  const host = { getTheme:()=>value, setTheme:(next:string)=>{value=next;}, navigate:async(route:string)=>{routes.push(route); return true;} };
  expect(await applyClientAction({type:'theme.set',value:'dark'},host)).toEqual({theme:'dark'});
  expect(value).toBe('dark');
  expect(await applyClientAction({type:'theme.get'},host)).toEqual({theme:'dark'});
  await applyClientAction({type:'navigate',route:'/settings'},host);
  expect(routes).toEqual(['/settings']);
  await expect(applyClientAction({type:'quit'},host)).rejects.toThrow('unsupported');
});
test('navigation cancellation does not report success', async () => {
  await expect(applyClientAction({type:'navigate',route:'/settings'},{getTheme:()=> 'system',setTheme:()=>{},navigate:async()=>false})).rejects.toThrow('navigation_cancelled');
});

/** A page's control worker against a fake service; `queue` is what its next claims return. */
async function worker(reports?: (request: any, token: string) => Promise<unknown>) {
  const { startClientControl } = await import('../app/src/data/control');
  const queue: any[] = [], calls: [string, any][] = [];
  const call = async (op: string, params: any) => { calls.push([op, params]); return op === 'client.control.enroll' ? {client_id:'c',worker_token:'t'} : op === 'client.control.claim' ? queue.shift() ?? null : {}; };
  const control = startClientControl({hello:async()=>({ops:['client.control.enroll']}),call} as any, 'main', async()=>true, () => () => {}, reports);
  const settle = () => Bun.sleep(5);
  await settle();
  return {control, queue, calls, settle, of: (op: string) => calls.filter(c => c[0] === op).map(c => c[1])};
}
const action = {type:'canvas.report'};
test('a page that can report enrolls with the feature, and looks for work at once when told to', async () => {
  let release!: () => void;
  const seen: any[] = [];
  const w = await worker((request, token) => { seen.push([request.request_id, token]); return new Promise<void>(r => { release = r; }); });
  expect(w.of('client.control.enroll')).toEqual([{kind:'app',window:'main',features:['canvas.report']}]);
  expect(w.of('client.control.claim')).toHaveLength(1);
  w.queue.push({request_id:'r1',action});
  w.control.poke();
  await w.settle();
  expect(seen).toEqual([['r1','t']]);
  // Told again while busy: one look when the work is done, never two at a time.
  w.queue.push({request_id:'r2',action});
  w.control.poke(); w.control.poke();
  await w.settle();
  expect(w.of('client.control.claim')).toHaveLength(2);
  release();
  await w.settle();
  expect(seen.map(s => s[0])).toEqual(['r1','r2']);
  release();
  await w.settle();
  expect(w.of('client.control.complete').map(c => [c.request_id, c.error])).toEqual([['r1',undefined],['r2',undefined]]);
  w.control();
  w.control.poke();
  await w.settle();
  expect(w.of('client.control.claim')).toHaveLength(3);
});
test('a report that fails says so, and a page that cannot report does not enroll for it', async () => {
  const failing = await worker(async () => { throw Error('token in here'); });
  failing.queue.push({request_id:'r1',action});
  failing.control.poke();
  await failing.settle();
  expect(failing.of('client.control.complete')).toEqual([{request_id:'r1',worker_token:'t',error:'client_failed'}]);
  const tray = await worker();
  expect(tray.of('client.control.enroll')).toEqual([{kind:'app',window:'main'}]);
  tray.queue.push({request_id:'r1',action});
  tray.control.poke();
  await tray.settle();
  expect(tray.of('client.control.complete')[0].error).toBe('unsupported');
  failing.control(); tray.control();
});
