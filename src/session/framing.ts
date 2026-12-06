/** Session recording and socket v1. All multi-byte integers use network byte order. */
export interface LogHeader { cols: number; rows: number; startedAt: number; generation: number; outputOffset?: number }
export interface Frame { type: number; data: Buffer; ms?: number }
/**
 * focus, deliver, granted and delivered are session protocol 1.2 frames: a client never sends them to a 1.1 host, and a
 * host sends granted and delivered only to clients that negotiated 1.2.
 */
export const FrameType = { hello: 1, snapshot: 2, output: 3, resize: 4, control: 5, resync: 6, exit: 7, take: 8, release: 9, input: 10, size: 11, focus: 12, deliver: 13, granted: 14, delivered: 15 } as const;
export const MAX_FRAME = 16 * 1024 * 1024;
const MAGIC = Buffer.from("PACERTTY");
export function encodeHeader(header: LogHeader): Buffer {
  const json = Buffer.from(JSON.stringify(header)), b = Buffer.alloc(13);
  MAGIC.copy(b); b[8] = 1; b.writeUInt32BE(json.length, 9);
  return Buffer.concat([b, json]);
}
export function encodeRecord(type: number, ms: number, data: Uint8Array): Buffer {
  const b = Buffer.alloc(9); b[0] = type; b.writeUInt32BE(Math.min(0xffffffff, Math.max(0, Math.floor(ms))), 1); b.writeUInt32BE(data.length, 5);
  return Buffer.concat([b, data]);
}
export function decodeLog(b: Buffer): { header: LogHeader; frames: Frame[]; validBytes: number } {
  if (b.length < 13 || !b.subarray(0, 8).equals(MAGIC) || b[8] !== 1) throw Error("invalid session log header");
  const n = b.readUInt32BE(9);
  if (n > MAX_FRAME || b.length < 13 + n) throw Error("incomplete session log header");
  const header = JSON.parse(b.subarray(13, 13 + n).toString()) as LogHeader;
  let pos = 13 + n; const frames: Frame[] = [];
  while (pos + 9 <= b.length) {
    const len = b.readUInt32BE(pos + 5);
    if (len > MAX_FRAME) throw Error("session frame too large");
    if (pos + 9 + len > b.length) break;
    frames.push({ type:b[pos], ms:b.readUInt32BE(pos + 1), data:b.subarray(pos + 9, pos + 9 + len) }); pos += 9 + len;
  }
  return {header, frames, validBytes:pos};
}
export function wire(type: number, body: unknown): Buffer {
  const data = body instanceof Uint8Array ? Buffer.from(body) : Buffer.from(JSON.stringify(body));
  if (data.length > MAX_FRAME) throw Error("session frame too large");
  const h = Buffer.alloc(5); h[0] = type; h.writeUInt32BE(data.length, 1); return Buffer.concat([h, data]);
}
export class WireDecoder {
  private pending = Buffer.alloc(0);
  push(data: Uint8Array): Frame[] {
    this.pending = Buffer.concat([this.pending, data]); const frames: Frame[] = [];
    while (this.pending.length >= 5) {
      const n = this.pending.readUInt32BE(1);
      if (n > MAX_FRAME) throw Error("session frame too large");
      if (this.pending.length < 5 + n) break;
      frames.push({ type:this.pending[0], data:this.pending.subarray(5, 5 + n) }); this.pending = this.pending.subarray(5 + n);
    }
    return frames;
  }
}
const names=new Map<number,string>(Object.entries(FrameType).map(([k,v])=>[v,k]));
/**
 * Serialise a session frame for an external wire (WebSocket / long-poll) transport.
 * Output and input carry raw bytes; every other frame is a JSON envelope headed by
 * its named type plus the original body fields.
 */
export function socketFrameMessage(frame:Frame):string|Buffer{
 if(frame.type===FrameType.output||frame.type===FrameType.input)return wire(frame.type,frame.data);
 return JSON.stringify({type:names.get(frame.type),...JSON.parse(frame.data.toString())});
}
/**
 * Turn a WebSocket client message into complete wire frames. Text messages are a
 * single named JSON frame; binary messages must contain whole wire frames.
 * Browser clients are tagged as `app` and may never type through `deliver` (API-5, SEC-5).
 */
export function viewerMessageFrames(message:string|Buffer,from?:number,bridged=false):Buffer[]{
 let frames:Frame[];
 if(typeof message==='string'){
  const {type,...body}=JSON.parse(message);
  if(typeof type!=='string'||!Object.hasOwn(FrameType,type))throw Error('unknown session frame');
  frames=[{type:FrameType[type as keyof typeof FrameType],data:Buffer.from(JSON.stringify(body))}];
 }else{
  const decoder=new WireDecoder();frames=decoder.push(message);
  // Each binary WebSocket message must contain complete wire frames.
  if(frames.reduce((n,f)=>n+5+f.data.length,0)!==message.length)throw Error('incomplete session frame');
 }
 // Only pacer's own delivery path may type through deliver (API-5, SEC-5); browser clients never can.
 if(frames.some(f=>f.type===FrameType.deliver))throw Error('deliver is not accepted from WebSocket clients');
 // A viewer reaching a session through an SSH bridge is on a remote host; it is read-only. Paired-machine viewing is not implemented and needs its own check (ADR 0023, decision 2).
 return frames.map(f=>f.type===FrameType.hello
  ?wire(f.type,{...JSON.parse(f.data.toString()),client:'app',...(bridged?{readOnly:true}:{}),...(from===undefined?{}:{from})})
  :wire(f.type,f.data));
}
