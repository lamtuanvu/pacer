CREATE TABLE IF NOT EXISTS canvas_threads(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,view TEXT NOT NULL,file TEXT NOT NULL,board TEXT NOT NULL,
 anchor TEXT NOT NULL,state TEXT NOT NULL,delivery TEXT NOT NULL,addressed_by TEXT,addressed_revision TEXT,sent_to TEXT,batch_id TEXT,addressed_batch TEXT,
 rev INTEGER NOT NULL DEFAULT 0,published_rev INTEGER NOT NULL DEFAULT -1,created_at REAL NOT NULL,updated_at REAL NOT NULL);
CREATE INDEX IF NOT EXISTS canvas_threads_project ON canvas_threads(project_id,created_at);
CREATE TABLE IF NOT EXISTS canvas_comments(
 id TEXT PRIMARY KEY,thread_id TEXT NOT NULL,author TEXT NOT NULL,text TEXT NOT NULL,at REAL NOT NULL,revision TEXT,seq INTEGER NOT NULL,
 sent INTEGER NOT NULL DEFAULT 0,delivered INTEGER NOT NULL DEFAULT 0,batch_id TEXT,request_id TEXT);
CREATE INDEX IF NOT EXISTS canvas_comments_request ON canvas_comments(request_id) WHERE request_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS canvas_comments_thread ON canvas_comments(thread_id,seq);
CREATE TABLE IF NOT EXISTS canvas_batches(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,view TEXT NOT NULL,thread_ids TEXT NOT NULL,path TEXT,target TEXT,sender TEXT NOT NULL,state TEXT NOT NULL,error TEXT,
 at REAL NOT NULL,delivered_at REAL,claimed_at REAL,handed_to TEXT,handed_at REAL);
CREATE TABLE IF NOT EXISTS canvas_attachments(
 project_id TEXT NOT NULL,view TEXT NOT NULL,lease TEXT NOT NULL,participant TEXT NOT NULL,task_id TEXT,hook_family TEXT,kind TEXT NOT NULL DEFAULT 'session',ref TEXT NOT NULL DEFAULT '',
 attached_at REAL NOT NULL,last_seen_at REAL NOT NULL,waiting_until REAL,PRIMARY KEY(project_id,view));
-- Native stdio doors live in separate processes, unlike the TypeScript core.
-- Share the four-wait bound and renewable wait marks across those doors.
CREATE TABLE IF NOT EXISTS canvas_native_waits(
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,lease TEXT NOT NULL,until REAL NOT NULL,last_seen_at REAL NOT NULL);
CREATE INDEX IF NOT EXISTS canvas_native_waits_lease ON canvas_native_waits(project_id,lease);
