import { expect, test } from "bun:test";

test("wire types typecheck", () => {
  expect(true).toBe(true);
});

const _taskDetail: import("@pacer/view-model/wire/core").TaskDetail = null as unknown as import("../src/core/task-detail").TaskDetail;
const _session: import("@pacer/view-model/wire/session").SessionInfo = null as unknown as Awaited<ReturnType<typeof import("../src/session/service").sessionInfo>>;
const _host: import("@pacer/view-model/wire/remote").HostDetail = null as unknown as Awaited<ReturnType<typeof import("../src/remote/hosts").detail>>;
const _status: import("@pacer/view-model/wire/engine").Status = null as unknown as Awaited<ReturnType<typeof import("../src/engine/status").computeStatus>>;
void _taskDetail;
void _session;
void _host;
void _status;