import type { Action } from '../../../../src/api/read-model/types';
import type { SessionInfo } from '../../../../src/session/service';
import type { SessionFileRequest, SessionFileResult } from '../../../../src/session/files';
export type { Action };
export interface Resource<T> { data?:T|null; loading?:boolean; error?:unknown }
export interface RetryOption { id:string; agent:string; label:string; reason?:string; available:boolean; action:Action }
/** Presentation data supplied by task.get/task.session and the shell's action runner. */
export interface SessionData {
 reviewRequest?:{note:string;at:number}; dismissed?:boolean; resolved?:string; retriedBy?:string; review?:{accepted:boolean}|null;
 id:string; title?:string; goal:string; state:string; executor:string|null; agent:string; repo:string; branch?:string|null; machine?:string|null; started?:string; phase?:string; changesSummary?:string; elapsed?:string;
 session?:SessionInfo|null; sessionLoading?:boolean; /** Typed so reconnect `connecting` errors keep the terminal mounted. */ sessionError?:unknown;
 briefSections?:{label:string;text:string}[]; report?:string|null;
 brief?:Resource<string>; doneWhen?:Resource<string>; changes?:Resource<string>; log?:Resource<string>;
 timeline?:Resource<{at:string;text:string;raw?:string}[]>;
 stop?:Action|null; retryOptions?:RetryOption[]; retryLoading?:boolean; retryError?:string;
}
export interface SessionActions { onAction?:(action:Action)=>void|Promise<unknown>; onAttach?:(id:string,target:'orca'|'terminal')=>void|Promise<{opened:boolean;command?:string}|void>; onReadFile?:(request:SessionFileRequest)=>Promise<SessionFileResult> }
