// A deterministic home with one task per state and one alert, for API tests. A fixed temporary home
// keeps serialized repo paths deterministic. Never run concurrently.
import { mkdirSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { fakeCtx } from '../helpers';
import { writeJsonAtomic } from '../../src/fsutil';
import { publish } from '../../src/link/publish';
import type { TaskRecord, TaskState } from '../../src/tasks/types';
import type { Status } from '../../src/engine/status';

export const root = '/tmp/pacer-api-fixture';
export const taskId = (n: number) => `t-20261010-190000-${String(n).padStart(4, '0')}`;
export async function fixture() {
 rmSync(root,{recursive:true,force:true}); mkdirSync(root,{recursive:true});
 const ctx=fakeCtx({home:root,pacerHome:join(root,'.pacer'),now:1791633600,which:()=>null,
 run:async()=>({code:0,stdout:'',stderr:''})});
 mkdirSync(ctx.pacerHome,{recursive:true});
 await Bun.write(join(ctx.pacerHome,'strategy.yaml'),'name: default\nplanner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\nhosts:\n  build:\n    ssh: builder\n');
 // Pin the persisted RepoRef too: /tmp resolves differently on macOS and Linux.
 const states:TaskState[]=['queued','running','done','partial','failed','limit','stopped','needs_input'];
 states.forEach((state,i)=>{
 const t:TaskRecord={id:taskId(i),rev:1,createdAt:ctx.now-i,brief:{goal:`Fixture ${state}`,repo:root},repo:{key:'local:fa5472fa3a53',label:'pacer-api-fixture',path:'/private/tmp/pacer-api-fixture'},kind:null,requestedExecutor:null,timeoutS:60,state,attempts:[]};
 if(state==='needs_input')t.question={text:'Which approach?',at:ctx.now};
 writeJsonAtomic(join(ctx.pacerHome,'tasks',`${t.id}.json`),t);
 });
 await publish(ctx,[{type:'alert',data:{key:'fixture',level:'warn',title:'Fixture attention',body:'Check the build',at:ctx.now}}]);
 const status:Status={generatedAt:ctx.now,strategy:'default',planner:'claude-code',mode:'normal',disabled:false,calendarPace:false,providers:[],executors:{ranked:[],excluded:[]}};
 return {ctx,status};
}
