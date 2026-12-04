import { expect, test } from 'bun:test';
import { createApi } from '../app/src/data/api';

test('task history requests a cursor page rather than a legacy summary array',async()=>{
 const original=globalThis.fetch;
 const paths:string[]=[];
 globalThis.fetch=(async(input)=>{paths.push(String(input));return Response.json(String(input).endsWith('/hello')?{protocol:'3.0.0',pacer:'0.2.3',ops:['task.list'],events:[]}:{result:{tasks:[],next:null}});}) as typeof fetch;
 try {
  await createApi().call('task.list',{all:true,limit:20});
  expect(paths).toEqual(['/v3/hello','/v3/ops/task.list']);
 }finally{globalThis.fetch=original;}
});

test('an older service is refused for history rather than read through /v2',async()=>{
 const original=globalThis.fetch;
 const calls:{path:string}[]=[];
 globalThis.fetch=(async(input)=>{
  const path=String(input);
  calls.push({path});
  return Response.json({error:{code:'not_found',message:'Unknown version'}},{status:404});
 }) as typeof fetch;
 try {
  await expect(createApi().call('task.list',{all:true,limit:20})).rejects.toThrow('This service protocol is not supported.');
  expect(calls.map(call=>call.path)).toEqual(['/v3/hello']);
 }finally{globalThis.fetch=original;}
});
