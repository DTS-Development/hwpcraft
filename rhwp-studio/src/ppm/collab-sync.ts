/**
 * PPM host 모드 동시 편집(open 옵션 `sync`)의 편집기 쪽 진행자.
 *
 * 순수 로직만 둔다(DOM·wasm 의존 없음). 문서와 같이 움직이는 wasm `HwpSync`는 `SyncEngine`으로 감싸 주입받는다
 * (주입하는 쪽이 지금 문서를 넘긴다). 하는 일:
 * - 열기·`collab-sync-state` 순서 맞추기: 첫 상태에서 세션을 만들고, reset은 다시 연 문서에 얹는다
 *   (reset이 다시 열기보다 먼저 와도, 나중에 와도 같다).
 * - 열기 중·한글 조합 중에 온 collab-* 메시지는 쥐고 있다가 끝난 뒤 차례대로 처리한다.
 * - 편집 묶음(`edited`)·되돌리기(`undo`)·저장본(`snapshot`)을 세션으로 보낸다.
 * - 커서(open 옵션 `cursors`): 내 자리를 `collab-cursor`로 보내고(바뀐 때만), 남의 자리를 받은 변경에 맞춰 옮긴다.
 * - 세션이 부탁한 시각(`wakeIn`)에 다시 깨운다.
 */
import { PREFIX } from './host-bridge.ts';

/** 편집기 위치(rhwp-studio `DocumentPosition`의 본문·표 칸 부분). */
export interface Place {
  sectionIndex: number;
  paragraphIndex: number;
  charOffset: number;
  parentParaIndex?: number;
  controlIndex?: number;
  cellIndex?: number;
  cellParaIndex?: number;
}

/** 동시 편집 위치: 스토리 열쇠와 그 스토리 안 오프셋. */
export interface Pos { k: string; p: number }

/** `HwpSync` 메서드가 돌려주는 값(JSON을 푼 것). */
export interface Tick {
  out: object[];
  notices: string[];
  changed: boolean;
  canUndo: boolean;
  canRedo: boolean;
  waiting: boolean;
  resyncing: boolean;
  wakeIn: number | null;
  result?: string;
  done?: boolean;
  lost?: number;
}

/** 지금 문서에 묶인 `HwpSync`. */
export interface SyncEngine {
  message(msg: object, now: number): Tick;
  edited(merge: boolean, now: number): Tick;
  undo(redo: boolean, now: number): Tick;
  pump(now: number): Tick;
  welcome(floor: number | undefined): void;
  /** 새 저장본으로 다시 연 문서에 미확정 편집을 다시 얹는다. */
  reset(rev: number, floor: number | undefined, meta: string, now: number): Tick;
  snapshot(): { bytes: Uint8Array; meta: string; rev: number };
  posOf(place: Place): Pos | null;
  placeOf(pos: Pos): Place | null;
  setTracked(list: Pos[]): void;
  tracked(): Pos[];
  free(): void;
}

export interface Selection { anchor: Place; head: Place }

/** 다른 사람 커서 하나(그릴 자리). 자리를 잃었으면 head가 null. */
export interface RemoteCursor { conn: string; name: string; color: string; anchor: Place | null; head: Place | null }

export interface CollabSyncDeps {
  post(message: object): void;
  /** 지금 문서로 세션을 만든다. */
  create(rev: number, floor: number | undefined, meta: string, readOnly: boolean): SyncEngine;
  now(): number;
  setTimer(ms: number, fn: () => void): unknown;
  clearTimer(handle: unknown): void;
  /** 세션이 문서를 바꿨다(받은 변경·되돌리기·보정). 화면을 다시 그린다. */
  changed(): void;
  /** 내 캐럿·선택. 동시 편집 위치로 실을 수 없는 곳(머리말·각주·글상자 등)이면 null. */
  selection(): Selection | null;
  setSelection(sel: Selection): void;
  drawCursors(list: RemoteCursor[]): void;
  /** 편집을 잠시 막는다(첫 상태를 기다리는 중·다시 맞추는 중). */
  setEditHold(on: boolean): void;
  notice?(text: string): void;
}

export interface OpenFlags { sync: boolean; cursors: boolean; readOnly: boolean }

interface PendingReset { rev: number; floor?: number; meta: string }

const num = (v: unknown): number | undefined => (typeof v === 'number' && Number.isInteger(v) && v >= 0 ? v : undefined);
const metaText = (v: unknown): string => (typeof v === 'object' && v !== null && !Array.isArray(v) ? JSON.stringify(v) : '');
const samePos = (a: Pos | null, b: Pos | null) => a === b || (!!a && !!b && a.k === b.k && a.p === b.p);

/** 받는 collab-* 메시지(접두 뒤 이름). 나머지(ack·role·locks 등)는 쓰지 않는다. */
/** 보기 전용이 세션 결과에서 내보내지 않는 메시지(저장본 요청의 collab-meta는 host-bridge가 바이트와 함께 따로 보낸다). */
const WRITES = new Set([`${PREFIX}:collab-changed`, `${PREFIX}:collab-id-lease`, `${PREFIX}:collab-meta`]);

const HANDLED = new Set(['collab-sync-state', 'collab-apply', 'collab-ids', 'collab-reject', 'collab-cursors']);

export function createCollabSync(deps: CollabSyncDeps) {
  let on = false;
  let cursorsOn = false;
  let readOnly = false;
  let engine: SyncEngine | null = null;
  let pendingReset: PendingReset | null = null;
  /** 세션을 쥔 채 다시 열었다: 다음 reset을 지금 문서에 얹는다. */
  let reloaded = false;
  let resyncing = false;
  let canUndo = false;
  let canRedo = false;
  /** 끝나지 않은 열기 수(열기는 차례로 돈다). */
  let opening = 0;
  let composing = false;
  /** 조합 중 미룬 편집 묶음이 있다. */
  let editLate = false;
  /** 미룬 묶음을 앞 단계에 합칠지(미룬 기록이 모두 합치기였을 때만). */
  let lateMerge = false;
  /** 세션에 아직 알리지 않은 문서 변경이 있을 수 있다. */
  let dirty = false;
  /** 열기·조합 중에 쥔 메시지. after: 그 메시지가 올 때까지 시작된 열기 수(그 열기들이 끝나야 푼다). */
  let held: Array<{ d: Record<string, unknown>; after: number }> = [];
  /** 시작·끝난 열기 수. 다시 열기(reload) 앞에 온 reset이 그 다시 열기보다 먼저 처리되게 쥔 메시지를 열기 단위로 푼다. */
  let started = 0;
  let done = 0;
  let timer: unknown = null;
  let hold = false;
  /** 마지막으로 보낸 내 커서(region null이면 null). 보낸 적 없으면 undefined. */
  let sent: { anchor: Pos; head: Pos } | null | undefined;
  /** 남의 커서: conn → 보기 정보와 동시 편집 위치. */
  let remote = new Map<string, { name: string; color: string; anchor: Pos | null; head: Pos | null }>();

  const setHold = () => {
    const next = on && !readOnly && (!engine || resyncing);
    if (next !== hold) { hold = next; deps.setEditHold(next); }
  };

  const arm = (wakeIn: number | null) => {
    if (timer !== null) { deps.clearTimer(timer); timer = null; }
    if (wakeIn === null || !engine) return;
    timer = deps.setTimer(Math.max(0, wakeIn), () => {
      timer = null;
      if (engine) take(engine.pump(deps.now()));
    });
  };

  /** 세션 결과를 내보낸다. */
  function take(t: Tick): Tick {
    for (const m of t.out) {
      // 보기 전용은 편집·id 요청·저장본 메타를 내보내지 않는다(세션도 만들지 않지만 한 번 더 거른다).
      if (readOnly && WRITES.has(String((m as { type?: unknown }).type))) continue;
      deps.post(m);
    }
    for (const n of t.notices) deps.notice?.(n);
    canUndo = t.canUndo;
    canRedo = t.canRedo;
    resyncing = t.resyncing;
    setHold();
    arm(t.wakeIn);
    if (t.changed) deps.changed();
    return t;
  }

  /** 세션이 문서를 바꿀 일 앞뒤로 커서 위치를 옮긴다. */
  function tracking(run: () => Tick): Tick {
    if (!engine) return run();
    // 내 캐럿은 커서 옵션과 상관없이 받은 변경을 따라 옮긴다.
    const mine = deps.selection();
    const myPos = mine ? [engine.posOf(mine.anchor), engine.posOf(mine.head)] : [null, null];
    const list: Pos[] = [];
    const slots: Array<(p: Pos) => void> = [];
    const push = (p: Pos | null, put: (p: Pos) => void) => { if (p) { list.push(p); slots.push(put); } };
    const moved: { anchor?: Pos; head?: Pos } = {};
    push(myPos[0], (p) => { moved.anchor = p; });
    push(myPos[1], (p) => { moved.head = p; });
    for (const c of remote.values()) {
      push(c.anchor, (p) => { c.anchor = p; });
      push(c.head, (p) => { c.head = p; });
    }
    engine.setTracked(list);
    const r = run();
    if (!engine) return r;
    engine.tracked().forEach((p, i) => slots[i]?.(p));
    // 문서가 바뀌었으면 같은 Pos라도 편집기 위치(문단·칸 번호)가 달라질 수 있다: 늘 다시 구해 놓는다.
    // 편집기는 이어지는 화면 갱신에서 이 선택을 되살린다(갱신이 선택을 지우므로 같은 값이어도 넘긴다).
    if (r.changed && mine && moved.anchor && moved.head) {
      const anchor = engine.placeOf(moved.anchor);
      const head = engine.placeOf(moved.head);
      if (anchor && head) deps.setSelection({ anchor, head });
    }
    draw();
    return r;
  }

  /** 미룬 편집 묶음을 세션에 넘긴다(받은 변경·되돌리기·저장본 앞에서). */
  function flush(): void {
    if (!engine || readOnly || composing || !dirty) return;
    dirty = false;
    take(engine.edited(false, deps.now()));
  }

  function startOrReset(r: PendingReset): void {
    let fresh = !engine;
    if (engine) {
      try {
        take(tracking(() => engine!.reset(r.rev, r.floor, r.meta, deps.now())));
      } catch (e) {
        // 새 저장본에 얹지 못했다: 미확정 편집을 버리고 새 저장본에서 다시 시작한다.
        console.error('[hwpcraft] 동시 편집 다시 맞추기 실패', e);
        deps.notice?.('확정되지 않은 편집을 새 문서에 다시 얹지 못했습니다');
        drop();
        fresh = true;
      }
    }
    if (fresh) {
      try {
        engine = deps.create(r.rev, r.floor, r.meta, readOnly);
      } catch (e) {
        // 이 문서로는 동시 편집을 시작하지 못한다. 편집은 막힌 채로 둔다(따로 고친 내용이 서버와 갈라지지 않게).
        // 호스트에 오류 문자열 그대로 알린다(show-failed면 호스트가 숨은 자료 없이 다시 연다). 세션이 없으므로
        // 그 뒤 reset 상태가 오면 다시 열기를 기다렸다가(pendingReset) 새 문서로 다시 만든다.
        console.error('[hwpcraft] 동시 편집 시작 실패', e);
        deps.notice?.('동시 편집을 시작하지 못했습니다');
        const error = typeof e === 'string' ? e : e instanceof Error ? e.message : String(e);
        deps.post({ type: `${PREFIX}:collab-start-failed`, error });
        return;
      }
      take(engine.pump(deps.now()));
    }
    reloaded = false;
    resyncing = false;
    setHold();
    sendCursor();
  }

  function drop(): void {
    if (timer !== null) { deps.clearTimer(timer); timer = null; }
    engine?.free();
    engine = null;
    reloaded = false;
    resyncing = false;
    canUndo = canRedo = false;
    remote = new Map();
    draw();
  }

  function handleNow(d: Record<string, unknown>): void {
    const kind = (d.type as string).slice(PREFIX.length + 1);
    if (kind === 'collab-cursors') return onCursors(d.cursors);
    if (!on) return;
    if (kind === 'collab-sync-state') {
      const rev = num(d.rev);
      if (rev === undefined) return;
      const r: PendingReset = { rev, floor: num(d.floor), meta: metaText(d.meta) };
      if (d.reset === true) {
        // 다시 연 문서가 이미 떠 있으면 바로 얹고, 아니면 다시 열기(새 저장본)를 기다린다.
        if (reloaded) startOrReset(r);
        else pendingReset = r;
        return;
      }
      if (resyncing) return;
      if (!engine) startOrReset(r);
      else engine.welcome(r.floor);
      return;
    }
    if (!engine) return;
    flush();
    take(tracking(() => engine!.message(d, deps.now())));
  }

  function release(): void {
    // 모든 열기가 끝날 때까지 미루면 첫 열기 중에 온 reset이 다시 열기 뒤로 밀려 엔진을 만들지 못한다(늦은 참가 멈춤).
    while (!composing && held.length > 0 && held[0]!.after <= done) handleNow(held.shift()!.d);
  }

  function onCursors(list: unknown): void {
    if (!cursorsOn || !Array.isArray(list)) return;
    const next = new Map<string, { name: string; color: string; anchor: Pos | null; head: Pos | null }>();
    for (const c of list as Array<Record<string, unknown>>) {
      // 서버(doc-sync)는 conn을 1부터 늘어나는 정수로 준다. 안전한 정수 범위의 0 이상 정수나 문자열만 받고, 키는 문자열로 맞춘다.
      const raw = c?.conn;
      const conn = typeof raw === 'string' ? raw : typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0 ? String(raw) : null;
      if (conn === null || c.region !== 'doc') continue;
      const pos = (c.pos ?? {}) as Record<string, unknown>;
      const asPos = (v: unknown): Pos | null => {
        const o = v as Record<string, unknown> | null;
        return o && typeof o.k === 'string' && num(o.p) !== undefined ? { k: o.k, p: o.p as number } : null;
      };
      next.set(conn, {
        name: typeof c.name === 'string' ? c.name : '',
        color: typeof c.color === 'string' ? c.color : '#888',
        anchor: asPos(pos.anchor),
        head: asPos(pos.head),
      });
    }
    remote = next;
    draw();
  }

  function draw(): void {
    if (!cursorsOn) return;
    const list: RemoteCursor[] = [];
    for (const [conn, c] of remote) {
      const head = engine && c.head ? engine.placeOf(c.head) : null;
      const anchor = engine && c.anchor ? engine.placeOf(c.anchor) : null;
      list.push({ conn, name: c.name, color: c.color, anchor, head });
    }
    deps.drawCursors(list);
  }

  /** 내 커서를 보낸다(켜져 있고 바뀐 때만). 조합 중에는 보내지 않는다. */
  function sendCursor(): void {
    if (!on || !cursorsOn || composing || opening > 0 || !engine) return;
    const sel = deps.selection();
    const anchor = sel ? engine.posOf(sel.anchor) : null;
    const head = sel ? engine.posOf(sel.head) : null;
    const next = anchor && head ? { anchor, head } : null;
    if (sent !== undefined && (sent === next || (sent && next && samePos(sent.anchor, next.anchor) && samePos(sent.head, next.head)))) return;
    if (sent === undefined && next === null) return;
    sent = next;
    deps.post(next
      ? { type: `${PREFIX}:collab-cursor`, region: 'doc', pos: next }
      : { type: `${PREFIX}:collab-cursor`, region: null });
  }

  return {
    /** 동시 편집 중인가(되돌리기를 세션으로 보낸다). */
    active: (): boolean => on && engine !== null && !readOnly,
    canUndo: (): boolean => canUndo,
    canRedo: (): boolean => canRedo,

    /** open 메시지를 받은 순간(문서를 바꾸기 전). 그 뒤 collab-* 는 열기가 끝날 때까지 쥔다. */
    opening(): void {
      opening += 1;
      started += 1;
    },

    /** 열기가 끝났다. 실패면 앞 문서와 세션이 그대로다. */
    opened(ok: boolean, flags: OpenFlags): void {
      opening = Math.max(0, opening - 1);
      done += 1;
      if (ok) {
        const had = engine !== null || pendingReset !== null;
        on = flags.sync || had;
        cursorsOn = flags.cursors;
        readOnly = flags.readOnly;
        dirty = false;
        const r = pendingReset;
        pendingReset = null;
        if (r && on) {
          startOrReset(r);
        } else if (engine && resyncing) {
          // 다시 맞추는 중의 다시 열기: 세션을 쥐고 reset을 기다린다.
          reloaded = true;
        } else {
          // 다른 문서: 앞 문서의 세션·미확정 편집을 가져오지 않는다. 앞 문서의 내 커서는 지운다.
          drop();
          if (sent) deps.post({ type: `${PREFIX}:collab-cursor`, region: null });
          sent = undefined;
        }
        setHold();
      }
      release();
      sendCursor();
    },

    /** 부모가 보낸 collab-* 메시지. */
    handle(d: Record<string, unknown>): void {
      const kind = typeof d.type === 'string' ? d.type.slice(PREFIX.length + 1) : '';
      if (!HANDLED.has(kind)) return;
      if (opening > 0 || composing) { held.push({ d, after: started }); return; }
      handleNow(d);
    },

    /** 문서가 바뀌었을 수 있다(편집 이벤트). 다음 묶음·메시지 앞에서 세션에 넘긴다. */
    mutated(): void {
      if (engine && !readOnly) dirty = true;
    },

    /** 명령 하나가 기록됐다. `merge`면 바로 앞 되돌리기 단계에 합친다. */
    edited(merge: boolean): void {
      if (!engine || readOnly) return;
      if (composing) { lateMerge = editLate ? lateMerge && merge : merge; editLate = true; dirty = true; return; }
      dirty = false;
      take(engine.edited(merge, deps.now()));
      sendCursor();
    },

    /** 되돌리기·다시 하기. 세션이 맡으면 true(편집기 기록은 쓰지 않는다). */
    undo(redo: boolean): boolean {
      if (!engine || readOnly || composing) return false;
      flush();
      const t = take(tracking(() => engine!.undo(redo, deps.now())));
      sendCursor();
      return t.done === true;
    },

    compositionStart(): void {
      composing = true;
    },

    compositionEnd(): void {
      composing = false;
      if (editLate) {
        editLate = false;
        dirty = false;
        if (engine && !readOnly) take(engine.edited(lateMerge, deps.now()));
      }
      release();
      sendCursor();
    },

    /** 캐럿·선택이 움직였다. */
    caretMoved(): void {
      sendCursor();
    },

    /** 화면을 다시 그린 뒤(확대·문서 조판) 남의 커서를 다시 놓는다. */
    redraw(): void {
      draw();
    },

    /**
     * 서버 저장본 바이트(request-bytes `snapshot`·동시 편집 중 save). 세션이 없으면 `not-sync`,
     * 조합 중이면 `busy`를 던진다.
     */
    snapshot(): { bytes: Uint8Array; meta: Record<string, unknown>; rev: number } {
      if (!engine) throw new Error('not-sync');
      if (composing) throw new Error('busy');
      flush();
      let s: ReturnType<SyncEngine['snapshot']>;
      try {
        s = engine.snapshot();
      } catch (e) {
        // wasm은 문자열을 던진다. 서버 사본을 기다리는 중이면 `busy`로 넘겨 호스트가 다시 하게 한다.
        if (e === 'busy') throw new Error('busy');
        throw e;
      }
      let meta: Record<string, unknown> = {};
      try { meta = s.meta ? JSON.parse(s.meta) : {}; } catch { meta = {}; }
      return { bytes: s.bytes, meta, rev: s.rev };
    },
  };
}

export type CollabSync = ReturnType<typeof createCollabSync>;
