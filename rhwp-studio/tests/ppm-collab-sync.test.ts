import test from 'node:test';
import assert from 'node:assert/strict';
import { createCollabSync, type CollabSyncDeps, type Pos, type Place, type SyncEngine, type Tick } from '../src/ppm/collab-sync.ts';

const place = (charOffset: number): Place => ({ sectionIndex: 0, paragraphIndex: 0, charOffset });

/** 가짜 세션: 부른 순서를 적고, 위치는 본문 오프셋 그대로 쓴다. */
function fakeEngine(log: string[], opts: { readOnly: boolean }) {
  let tracked: Pos[] = [];
  const state = { resyncing: false, shift: 0, para: 0, out: [] as object[] };
  const tick = (extra: Partial<Tick> = {}): Tick => {
    const out = state.out;
    state.out = [];
    return { out, notices: [], changed: false, canUndo: true, canRedo: false, waiting: false, resyncing: state.resyncing, wakeIn: null, ...extra };
  };
  const engine: SyncEngine = {
    message: (m) => {
      log.push(`message:${(m as { type: string }).type}`);
      // 받은 변경이 앞에 글자를 넣었다고 치고 추적 위치를 민다.
      tracked = tracked.map((p) => ({ ...p, p: p.p + state.shift }));
      return tick({ changed: true });
    },
    edited: (merge) => {
      log.push(`edited:${merge}`);
      if (!opts.readOnly) state.out.push({ type: 'hwpcraft:collab-changed', seq: 1 });
      return tick({ result: 'sent' });
    },
    undo: (redo) => { log.push(`undo:${redo}`); return tick({ done: true, changed: true }); },
    pump: () => tick(),
    welcome: (f) => { log.push(`welcome:${f}`); },
    reset: (rev) => { log.push(`reset:${rev}`); state.resyncing = false; return tick({ lost: 0, changed: true }); },
    snapshot: () => { log.push('snapshot'); return { bytes: new Uint8Array([1]), meta: '{"ids":[]}', rev: 7 }; },
    posOf: (p) => (p.cellIndex === undefined ? { k: 'b:1', p: p.charOffset } : null),
    placeOf: (p) => ({ ...place(p.p), paragraphIndex: state.para }),
    setTracked: (l) => { tracked = l; },
    tracked: () => tracked,
    free: () => { log.push('free'); },
  };
  return { engine, state };
}

function setup(fails: unknown[] = []) {
  const log: string[] = [];
  const posted: any[] = [];
  const holds: boolean[] = [];
  let sel = { anchor: place(2), head: place(2) };
  const engines: ReturnType<typeof fakeEngine>[] = [];
  const drawn: any[] = [];
  const deps: CollabSyncDeps = {
    post: (m) => posted.push(m),
    create: (rev, _f, meta, readOnly) => {
      log.push(`create:${rev}:${meta}:${readOnly}`);
      if (fails.length > 0) throw fails.shift();
      const e = fakeEngine(log, { readOnly });
      engines.push(e);
      return e.engine;
    },
    now: () => 0,
    setTimer: () => 1,
    clearTimer: () => {},
    changed: () => log.push('changed'),
    selection: () => sel,
    setSelection: (s) => { sel = s; log.push(`caret:${s.head.charOffset}`); },
    drawCursors: (l) => drawn.push(l),
    setEditHold: (on) => holds.push(on),
  };
  const c = createCollabSync(deps);
  return { c, log, posted, holds, engines, drawn, sel: () => sel, setSel: (s: typeof sel) => { sel = s; } };
}

const state = (rev: number, reset = false) => ({ type: 'hwpcraft:collab-sync-state', rev, reset, meta: { ids: [] } });
const apply = { type: 'hwpcraft:collab-apply', changes: [] };

function openSync(c: ReturnType<typeof setup>['c'], flags = { sync: true, cursors: true, readOnly: false }) {
  c.opening();
  c.opened(true, flags);
}

test('보기 전용: 커서는 보내고 편집·id 요청은 보내지 않는다', () => {
  const s = setup();
  openSync(s.c, { sync: true, cursors: true, readOnly: true });
  s.c.handle(state(3));
  assert.deepEqual(s.log, ['create:3:{"ids":[]}:true']);
  // 보기 전용은 편집을 막지 않는다(보기 옵션이 이미 막는다).
  assert.deepEqual(s.holds, []);
  assert.deepEqual(s.posted, [{ type: 'hwpcraft:collab-cursor', region: 'doc', pos: { anchor: { k: 'b:1', p: 2 }, head: { k: 'b:1', p: 2 } } }]);
  s.c.mutated();
  s.c.edited(false);
  s.engines[0].state.out.push({ type: 'hwpcraft:collab-id-lease', n: 4096 }, { type: 'hwpcraft:collab-changed' });
  s.c.handle(apply);
  assert.equal(s.c.active(), false);
  assert.equal(s.c.undo(false), false);
  assert.ok(!s.posted.some((m) => m.type === 'hwpcraft:collab-changed' || m.type === 'hwpcraft:collab-id-lease'));
  assert.ok(!s.log.includes('edited:false'));
  // 같은 자리면 다시 보내지 않고, 옮기면 보낸다.
  s.c.caretMoved();
  assert.equal(s.posted.length, 1);
  s.setSel({ anchor: place(5), head: place(5) });
  s.c.caretMoved();
  assert.equal(s.posted.length, 2);
});

test('첫 상태가 올 때까지 편집을 막는다', () => {
  const s = setup();
  openSync(s.c);
  assert.deepEqual(s.holds, [true]);
  s.c.handle(state(0));
  assert.deepEqual(s.holds, [true, false]);
  assert.equal(s.c.active(), true);
  // 재접속(reset 아님)은 세션을 그대로 둔다.
  s.c.handle({ ...state(4), floor: 2 });
  assert.ok(s.log.includes('welcome:2'));
  assert.equal(s.engines.length, 1);
});

test('조합 중 받은 메시지는 쥐었다가 조합 편집을 넘긴 뒤 처리한다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.log.length = 0;
  s.c.compositionStart();
  s.c.mutated();
  s.c.handle(apply);
  s.c.edited(false); // 조합 끝의 기록
  assert.deepEqual(s.log, []);
  s.c.compositionEnd();
  assert.deepEqual(s.log.slice(0, 2), ['edited:false', 'message:hwpcraft:collab-apply']);
});

test('받은 메시지 앞에서 미룬 편집을 넘긴다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.log.length = 0;
  s.c.mutated();
  s.c.handle(apply);
  assert.deepEqual(s.log.slice(0, 2), ['edited:false', 'message:hwpcraft:collab-apply']);
});

test('받은 변경은 내 캐럿과 남의 커서를 옮긴다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.c.handle({ type: 'hwpcraft:collab-cursors', cursors: [
    { conn: 'x', user: 'u', name: '갑', color: '#f00', role: 'edit', region: 'doc', pos: { anchor: { k: 'b:1', p: 4 }, head: { k: 'b:1', p: 4 } } },
  ] });
  assert.equal(s.drawn.at(-1)[0].head.charOffset, 4);
  s.engines[0].state.shift = 3;
  s.c.handle(apply);
  assert.ok(s.log.includes('caret:5'));
  assert.equal(s.drawn.at(-1)[0].head.charOffset, 7);
  assert.equal(s.drawn.at(-1)[0].name, '갑');
});

test('되돌리기는 세션이 맡는다', () => {
  const s = setup();
  openSync(s.c);
  assert.equal(s.c.undo(false), false); // 세션 전
  s.c.handle(state(0));
  s.c.mutated();
  assert.equal(s.c.undo(true), true);
  assert.deepEqual(s.log.slice(-4), ['edited:false', 'undo:true', 'caret:2', 'changed']);
});

test('reset이 다시 열기보다 먼저 오면 열린 뒤 얹는다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.c.handle(state(9, true));
  assert.ok(!s.log.includes('reset:9'));
  s.c.opening();
  s.c.opened(true, { sync: true, cursors: true, readOnly: false });
  assert.ok(s.log.includes('reset:9'));
  assert.equal(s.engines.length, 1);
  assert.ok(!s.log.includes('free'));
});

test('다시 열기가 먼저면 세션을 쥐고 reset을 기다린다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.engines[0].state.resyncing = true;
  s.c.handle(apply); // 틈을 보고 다시 맞추기를 청했다
  s.c.opening();
  s.c.handle(state(9, true)); // 열기 중이라 쥔다
  s.c.opened(true, { sync: false, cursors: true, readOnly: false });
  assert.ok(s.log.includes('reset:9'));
  assert.ok(!s.log.includes('free'));
  assert.equal(s.c.active(), true);
});

test('다른 문서를 열면 세션을 버리고 내 커서를 지운다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  assert.equal(s.posted.at(-1).region, 'doc');
  s.c.opening();
  s.c.opened(true, { sync: false, cursors: false, readOnly: false });
  assert.ok(s.log.includes('free'));
  assert.deepEqual(s.posted.at(-1), { type: 'hwpcraft:collab-cursor', region: null });
  assert.equal(s.c.active(), false);
});

test('열기에 실패하면 앞 세션이 그대로다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.c.opening();
  s.c.handle(apply);
  assert.ok(!s.log.includes('message:hwpcraft:collab-apply'));
  s.c.opened(false, { sync: false, cursors: false, readOnly: false });
  assert.ok(s.log.includes('message:hwpcraft:collab-apply'));
  assert.ok(!s.log.includes('free'));
});

test('저장본: 세션이 없으면 not-sync, 있으면 확정 rev와 meta', () => {
  const s = setup();
  assert.throws(() => s.c.snapshot(), /not-sync/);
  openSync(s.c);
  s.c.handle(state(0));
  const snap = s.c.snapshot();
  assert.equal(snap.rev, 7);
  assert.deepEqual(snap.meta, { ids: [] });
  s.c.compositionStart();
  assert.throws(() => s.c.snapshot(), /busy/);
});

// ---- host-bridge 연결: 열기 순서·저장 표시

import { createHostBridge, type HostBridgeDeps } from '../src/ppm/host-bridge.ts';

const OLE = new Uint8Array([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1, 1, 2]);
const wait = () => new Promise((r) => setTimeout(r, 5));

function bridgeSetup(active: boolean, session = active) {
  const posted: any[] = [];
  const calls: string[] = [];
  const collab = {
    active: () => active,
    opening: () => calls.push('opening'),
    opened: (ok: boolean, f: { sync: boolean; cursors: boolean; readOnly: boolean }) => calls.push(`opened:${ok}:${f.sync}:${f.cursors}`),
    handle: (d: Record<string, unknown>) => calls.push(`handle:${d.type}`),
    snapshot: () => {
      if (!session) throw new Error('not-sync');
      return { bytes: new Uint8Array([7]), meta: { ids: [1] }, rev: 5 };
    },
  } as unknown as HostBridgeDeps['collab'];
  const deps: HostBridgeDeps = {
    post: (m) => posted.push(m),
    ready: async () => {},
    openDocument: async (n) => { calls.push(`open:${n}`); },
    setOverrides: () => {},
    exportCurrent: () => ({ format: 'hwp', name: 'a.hwp', bytes: new Uint8Array([9]), losses: [], lossCount: 0 }),
    markSaved: async (n) => { calls.push(`saved:${n}`); },
    addFonts: async () => ({ installed: [], failed: [] }),
    goto: () => ({ ok: true }),
    collab,
  };
  return { bridge: createHostBridge(deps), posted, calls };
}

test('bridge: open 은 받는 즉시 쥐기 시작하고, 열린 뒤 옵션과 함께 알린다', async () => {
  const s = bridgeSetup(false);
  s.bridge.handle({ type: 'hwpcraft:open', name: 'a.hwp', bytes: OLE, sync: true, cursors: true });
  s.bridge.handle({ type: 'hwpcraft:collab-sync-state', rev: 0, reset: false });
  await wait();
  assert.deepEqual(s.calls, ['opening', 'handle:hwpcraft:collab-sync-state', 'open:a.hwp', 'opened:true:true:true']);
  s.bridge.handle({ type: 'hwpcraft:open', name: 'b.pdf', bytes: new Uint8Array([1, 2, 3, 4]) });
  await wait();
  assert.equal(s.calls.at(-1), 'opened:false:false:false');
});

test('bridge: 동시 편집 중 저장은 확정본과 rev·meta, 저장본 요청은 저장됨 표시를 안 바꾼다', async () => {
  const s = bridgeSetup(true);
  s.bridge.handle({ type: 'hwpcraft:open', name: 'a.hwp', bytes: OLE, sync: true });
  await wait();
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r1', purpose: 'save', snapshot: true });
  await wait();
  assert.deepEqual(s.posted[0], { type: 'hwpcraft:collab-meta', meta: { ids: [1] } });
  assert.equal(s.posted[1].type, 'hwpcraft:bytes');
  assert.deepEqual(s.posted[1].collab, { rev: 5, meta: { ids: [1] } });
  assert.deepEqual([...new Uint8Array(s.posted[1].bytes)], [7]);
  assert.ok(!s.calls.some((c) => c.startsWith('saved:')));
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r2', purpose: 'save' });
  await wait();
  assert.deepEqual(s.posted[3].collab, { rev: 5, meta: { ids: [1] } });
  assert.equal(s.calls.at(-1), 'saved:a.hwp');
  // local: 화면 그대로, 저장됨 표시 없음.
  const n = s.calls.length;
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r3', purpose: 'save', local: true });
  await wait();
  assert.equal(s.posted.at(-1).collab, undefined);
  assert.deepEqual([...new Uint8Array(s.posted.at(-1).bytes)], [9]);
  assert.equal(s.calls.length, n);
});

test('bridge: 저장본 요청 거절(둘 다 표시, 동시 편집 아님)', async () => {
  const s = bridgeSetup(false);
  s.bridge.handle({ type: 'hwpcraft:open', name: 'a.hwp', bytes: OLE });
  await wait();
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r1', purpose: 'save', snapshot: true, local: true });
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r2', purpose: 'save', snapshot: true });
  await wait();
  assert.deepEqual(s.posted.map((m) => m.reason), ['invalid-argument', 'not-sync']);
});

test('같은 Pos라도 바뀐 문서에서는 캐럿을 다시 놓는다(위에 문단이 생겼다)', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.engines[0].state.para = 1;
  s.c.handle(apply);
  assert.ok(s.log.includes('caret:2'));
  assert.equal(s.sel().head.paragraphIndex, 1);
});

test('조합 중 미룬 기록의 합치기 여부를 지킨다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.log.length = 0;
  s.c.compositionStart();
  s.c.edited(true);
  s.c.compositionEnd();
  assert.deepEqual(s.log, ['edited:true']);
  s.c.compositionStart();
  s.c.edited(false);
  s.c.edited(true);
  s.c.compositionEnd();
  assert.equal(s.log.at(-1), 'edited:false');
});

test('열기가 둘 겹치면 둘 다 끝난 뒤 쥔 메시지를 처리한다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.c.opening();
  s.c.opening();
  s.c.handle(apply);
  s.c.opened(false, { sync: true, cursors: true, readOnly: false });
  assert.ok(!s.log.includes('message:hwpcraft:collab-apply'));
  s.c.opened(false, { sync: true, cursors: true, readOnly: false });
  assert.ok(s.log.includes('message:hwpcraft:collab-apply'));
});

test('시작 실패: 오류 문자열 그대로 collab-start-failed를 보내고, 다음 reset·다시 열기에서 다시 만든다', () => {
  const s = setup(['show-failed: 저장본의 보이는 차이를 반영하지 못했다']);
  openSync(s.c);
  s.c.handle(state(3));
  assert.deepEqual(s.posted, [{ type: 'hwpcraft:collab-start-failed', error: 'show-failed: 저장본의 보이는 차이를 반영하지 못했다' }]);
  // 세션이 없으니 편집은 막힌 채이고 받은 변경은 버린다.
  assert.deepEqual(s.holds, [true]);
  assert.equal(s.c.active(), false);
  s.c.handle(apply);
  assert.ok(!s.log.some((l) => l.startsWith('message:')));
  // 브리지: resync → reset 상태(hidden 뺀 meta) → 다시 열기 → 뒤 변경.
  s.c.handle({ type: 'hwpcraft:collab-sync-state', rev: 3, reset: true, meta: { ids: [] } });
  assert.equal(s.engines.length, 0);
  s.c.opening();
  s.c.handle(apply);
  s.c.opened(true, { sync: true, cursors: true, readOnly: false });
  assert.equal(s.engines.length, 1);
  assert.deepEqual(s.log.filter((l) => l.startsWith('create:')), ['create:3:{"ids":[]}:false', 'create:3:{"ids":[]}:false']);
  assert.equal(s.c.active(), true);
  assert.equal(s.holds.at(-1), false);
  assert.ok(s.log.includes('message:hwpcraft:collab-apply'));
});

test('시작 실패: Error는 message를, 두 번째 실패도 다시 알린다', () => {
  const s = setup([new Error('meta: 틀린 JSON'), 'show-failed: again']);
  openSync(s.c);
  s.c.handle(state(1));
  s.c.handle(state(2, true));
  s.c.opening();
  s.c.opened(true, { sync: true, cursors: false, readOnly: false });
  assert.deepEqual(s.posted.map((m) => m.error), ['meta: 틀린 JSON', 'show-failed: again']);
  assert.equal(s.c.active(), false);
});

test('bridge: 보기 전용도 저장본 요청(snapshot)에는 답하고 사용자 저장은 read-only로 거절한다', async () => {
  // 보기 전용 세션: active()는 false지만 세션은 있다.
  const s = bridgeSetup(false, true);
  s.bridge.handle({ type: 'hwpcraft:open', name: 'a.hwp', bytes: OLE, sync: true, readOnly: true });
  await wait();
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r1', purpose: 'save', snapshot: true });
  await wait();
  assert.deepEqual(s.posted[0], { type: 'hwpcraft:collab-meta', meta: { ids: [1] } });
  assert.equal(s.posted[1].type, 'hwpcraft:bytes');
  assert.equal(s.posted[1].id, 'r1');
  assert.deepEqual(s.posted[1].collab, { rev: 5, meta: { ids: [1] } });
  assert.deepEqual([...new Uint8Array(s.posted[1].bytes)], [7]);
  assert.ok(!s.calls.some((c) => c.startsWith('saved:')));
  s.posted.length = 0;
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r2', purpose: 'save' });
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r3', purpose: 'save', local: true });
  await wait();
  assert.deepEqual(s.posted.map((m) => [m.type, m.reason]), [['hwpcraft:bytes-failed', 'read-only'], ['hwpcraft:bytes-failed', 'read-only']]);
  assert.ok(!s.calls.some((c) => c.startsWith('saved:')));
});

test('bridge: 보기 전용인데 세션이 없으면 저장본 요청은 not-sync', async () => {
  const s = bridgeSetup(false, false);
  s.bridge.handle({ type: 'hwpcraft:open', name: 'a.hwp', bytes: OLE, readOnly: true });
  await wait();
  s.bridge.handle({ type: 'hwpcraft:request-bytes', id: 'r1', purpose: 'save', snapshot: true });
  await wait();
  assert.deepEqual(s.posted.map((m) => m.reason), ['not-sync']);
});

test('서버가 준 숫자 conn 커서도 그린다', () => {
  const s = setup();
  openSync(s.c);
  s.c.handle(state(0));
  s.c.handle({ type: 'hwpcraft:collab-cursors', cursors: [
    { conn: 7, user: 'u', name: '을', color: '#0a0', role: 'edit', region: 'doc', pos: { anchor: { k: 'b:1', p: 3 }, head: { k: 'b:1', p: 3 } } },
    { conn: 1.5, user: 'v', name: '틀림', color: '#000', role: 'edit', region: 'doc', pos: { head: { k: 'b:1', p: 1 } } },
    { conn: -1, user: 'w', name: '음수', color: '#000', role: 'edit', region: 'doc', pos: { head: { k: 'b:1', p: 1 } } },
    { conn: 2 ** 53, user: 'x', name: '범위 밖', color: '#000', role: 'edit', region: 'doc', pos: { head: { k: 'b:1', p: 1 } } },
    { conn: Number.NaN, user: 'y', name: 'NaN', color: '#000', role: 'edit', region: 'doc', pos: { head: { k: 'b:1', p: 1 } } },
  ] });
  assert.equal(s.drawn.at(-1).length, 1);
  assert.deepEqual({ ...s.drawn.at(-1)[0], anchor: undefined }, { conn: '7', name: '을', color: '#0a0', anchor: undefined, head: { sectionIndex: 0, paragraphIndex: 0, charOffset: 3 } });
});

// 늦은 참가(F1): 원본을 여는 중에 welcome(reset)이 오면 bridge는 sync-state(reset)·다시 열기(저장본)·apply 순서로 보낸다.
// 쥐어 둔 메시지는 그보다 앞선 열기가 끝나면 바로 풀어야 reset이 다시 열기 앞에 놓인다(모든 열기가 끝날 때까지 미루면 엔진을 영영 만들지 않는다).
const syncOn = { sync: true, cursors: false, readOnly: false };

test('늦은 참가: 첫 열기 중에 온 reset은 그 뒤 다시 열기(저장본)에 얹고, 뒤따른 변경을 적용한다', () => {
  const s = setup();
  s.c.opening(); // open#1 원본
  s.c.handle(state(4, true));
  s.c.opening(); // open#2 저장본(reload)
  s.c.handle({ ...apply, changes: [{ rev: 5 }] });
  s.c.opened(true, syncOn); // open#1 끝: reset만 풀려 다시 열기를 기다린다
  assert.deepEqual(s.log, []);
  s.c.opened(true, syncOn); // open#2 끝: 저장본으로 엔진을 만들고 쥐어 둔 변경을 넣는다
  assert.deepEqual(s.log.slice(0, 2), ['create:4:{"ids":[]}:false', 'message:hwpcraft:collab-apply']);
  assert.equal(s.c.active(), true);
  assert.equal(s.holds.at(-1), false);
});

test('늦은 참가: 쥔 메시지는 도착 순서를 지키고, 앞선 열기가 끝난 것만 푼다', () => {
  const s = setup();
  s.c.opening(); // open#1
  s.c.handle(state(4, true));
  s.c.opening(); // open#2
  s.c.handle({ ...apply, changes: [{ rev: 5 }] });
  s.c.handle({ ...apply, changes: [{ rev: 6 }] });
  s.c.opened(true, syncOn);
  // open#2가 아직이면 그 뒤에 온 apply는 쥔 채로 둔다(엔진이 없어 버려지지 않게).
  assert.deepEqual(s.log, []);
  s.c.opened(true, syncOn);
  assert.deepEqual(s.log.filter((l) => !l.startsWith('caret') && l !== 'changed'), ['create:4:{"ids":[]}:false', 'message:hwpcraft:collab-apply', 'message:hwpcraft:collab-apply']);
});

test('늦은 참가: 다시 열기가 실패해도(opened(false)) 쥔 메시지를 풀어 쌓아 두지 않는다', () => {
  const s = setup();
  s.c.opening(); // open#1
  s.c.handle(state(4, true));
  s.c.opening(); // open#2
  s.c.handle(apply);
  s.c.opened(true, syncOn);
  s.c.opened(false, syncOn); // 다시 열기 실패: 앞 문서 그대로, reset은 다음 다시 열기를 기다린다
  assert.deepEqual(s.log, []);
  // 다음 다시 열기가 성공하면 기다리던 reset으로 엔진을 만든다(쥔 것이 남아 있지 않아 바로 처리된다).
  s.c.opening();
  s.c.opened(true, syncOn);
  assert.deepEqual(s.log.slice(0, 1), ['create:4:{"ids":[]}:false']);
  s.c.handle(apply);
  assert.ok(s.log.includes('message:hwpcraft:collab-apply'));
});
